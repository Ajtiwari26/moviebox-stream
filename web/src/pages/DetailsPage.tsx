import { useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowLeft,
  Bookmark,
  Check,
  Download,
  Heart,
  Loader2,
  Play,
  Plus,
  Star,
  Subtitles,
} from "lucide-react";
import { useNavigate, useParams } from "react-router-dom";
import { api, apiUrl } from "../api/client";
import type { StreamOption, SubtitleOption, TitleDetailsResponse, UserWatchlist } from "../types/api";
import { formatBytes, formatTime, providerLabel } from "../utils/format";

export function DetailsPage({ viewer }: { viewer: boolean }) {
  const { provider = "moviebox", id = "" } = useParams();
  const navigate = useNavigate();

  const [activeSubjectId, setActiveSubjectId] = useState(id);
  const [titleData, setTitleData] = useState<TitleDetailsResponse | null>(null);
  const [loadingDetails, setLoadingDetails] = useState(true);
  const [detailsError, setDetailsError] = useState<string | null>(null);

  const [selectedSeason, setSelectedSeason] = useState(1);
  const [selectedEpisode, setSelectedEpisode] = useState(1);

  const [streams, setStreams] = useState<StreamOption[]>([]);
  const [subtitles, setSubtitles] = useState<SubtitleOption[]>([]);
  const [loadingStreams, setLoadingStreams] = useState(false);
  const [streamsError, setStreamsError] = useState<string | null>(null);
  const [downloadToast, setDownloadToast] = useState<string | null>(null);
  const [downloadPickerOpen, setDownloadPickerOpen] = useState(false);
  const [favoriteError, setFavoriteError] = useState<string | null>(null);
  const [togglingFavorite, setTogglingFavorite] = useState(false);
  const [listPickerOpen, setListPickerOpen] = useState(false);
  const [watchlists, setWatchlists] = useState<UserWatchlist[]>([]);
  const [newListName, setNewListName] = useState("");
  const streamReqSeqRef = useRef(0);
  const favInFlightRef = useRef(false);

  useEffect(() => {
    setActiveSubjectId(id);
  }, [id]);

  // Fetch title metadata + initial season/episode
  useEffect(() => {
    if (!activeSubjectId) return;
    let cancelled = false;
    setLoadingDetails(true);
    setDetailsError(null);
    setFavoriteError(null);
    setStreams([]);
    setSubtitles([]);
    api
      .getTitle(provider, activeSubjectId)
      .then((res) => {
        if (cancelled) return;
        setTitleData(res);
        const firstSeason = res.details.seasons[0]?.number ?? 1;
        const resumeSeason = res.resume?.season && res.resume.season > 0 ? res.resume.season : firstSeason;
        const resumeEp = res.resume?.episode && res.resume.episode > 0 ? res.resume.episode : 1;
        setSelectedSeason(resumeSeason);
        setSelectedEpisode(resumeEp);
        // Instant cross-device resume check (mirrors Knot's /user-knot/:sourceKey)
        api
          .getResumeForTitle(provider, activeSubjectId)
          .then((fresh) => {
            if (cancelled || !fresh.item) return;
            const r = fresh.item;
            setTitleData((prev) =>
              prev
                ? {
                    ...prev,
                    resume: {
                      season: r.season,
                      episode: r.episode,
                      progress_seconds: r.progress_seconds,
                      duration_seconds: r.duration_seconds,
                      progress_pct: r.duration_seconds
                        ? Math.min(100, (r.progress_seconds / r.duration_seconds) * 100)
                        : null,
                      completed: r.completed,
                    },
                  }
                : prev,
            );
            if (r.season > 0) setSelectedSeason(r.season);
            if (r.episode > 0) setSelectedEpisode(r.episode);
          })
          .catch(() => undefined);
      })
      .catch((err) => {
        if (!cancelled) setDetailsError(err instanceof Error ? err.message : "Failed loading details");
      })
      .finally(() => {
        if (!cancelled) setLoadingDetails(false);
      });
    return () => {
      cancelled = true;
    };
  }, [provider, activeSubjectId]);

  const details = titleData?.details ?? null;
  const isSeries = Boolean(
    details && (details.media_type.toLowerCase() === "series" || details.seasons.length > 0),
  );

  const siblingIds = useMemo(() => {
    if (!details?.dubs?.length) return [];
    return details.dubs.map((d) => d.subject_id).filter(Boolean);
  }, [details]);

  // Fetch streams & subtitles for selected movie or S:E
  useEffect(() => {
    if (!details) {
      setStreams([]);
      setSubtitles([]);
      return;
    }
    const seq = ++streamReqSeqRef.current;
    let cancelled = false;
    setStreams([]);
    setSubtitles([]);
    setLoadingStreams(true);
    setStreamsError(null);
    api
      .getStreams(provider, activeSubjectId, {
        season: isSeries ? selectedSeason : 0,
        episode: isSeries ? selectedEpisode : 0,
        siblingIds,
        isSeries,
      })
      .then((res) => {
        if (cancelled || seq !== streamReqSeqRef.current) return;
        setStreams(res.streams);
        setSubtitles(res.subtitles);
        if (res.warning) setStreamsError(res.warning);
      })
      .catch((err) => {
        if (!cancelled && seq === streamReqSeqRef.current) {
          setStreams([]);
          setStreamsError(err instanceof Error ? err.message : "Failed loading streams");
        }
      })
      .finally(() => {
        if (!cancelled && seq === streamReqSeqRef.current) {
          setLoadingStreams(false);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [provider, activeSubjectId, details, isSeries, selectedSeason, selectedEpisode, siblingIds]);

  const currentSeasonObj = useMemo(
    () => details?.seasons.find((s) => s.number === selectedSeason) ?? details?.seasons[0] ?? null,
    [details, selectedSeason],
  );

  const matchesResumeSelection = Boolean(
    titleData?.resume &&
      !titleData.resume.completed &&
      titleData.resume.progress_seconds > 30 &&
      (!isSeries ||
        (titleData.resume.season === selectedSeason &&
          titleData.resume.episode === selectedEpisode)),
  );

  const launchStream = (resumeAtSecs?: number) => {
    const qs = new URLSearchParams({
      season: String(isSeries ? selectedSeason : 0),
      episode: String(isSeries ? selectedEpisode : 0),
    });
    if (details) qs.set("title", details.title);
    if (resumeAtSecs && resumeAtSecs > 0) {
      qs.set("t", String(Math.floor(resumeAtSecs)));
    }
    navigate(
      `/watch/${encodeURIComponent(provider)}/${encodeURIComponent(activeSubjectId)}?${qs.toString()}`,
    );
  };

  const handleToggleFavorite = async () => {
    if (!details || !titleData || favInFlightRef.current) return;
    favInFlightRef.current = true;
    setTogglingFavorite(true);
    setFavoriteError(null);
    try {
      const res = await api.toggleFavorite({
        provider,
        subject_id: details.id.value,
        title: details.title,
        cover_url: details.poster_url,
        is_series: isSeries,
        release_year: details.year,
      });
      setTitleData((prev) => (prev ? { ...prev, is_favorite: res.is_favorite } : prev));
    } catch (err) {
      setFavoriteError(
        err instanceof Error
          ? `Could not update favorites: ${err.message}. Please try again.`
          : "Could not update favorites. Please try again.",
      );
    } finally {
      favInFlightRef.current = false;
      setTogglingFavorite(false);
    }
  };

  const handleQueueDownload = async (stream: StreamOption) => {
    if (!details) return;
    try {
      await api.startDownload({
        release_key: stream.release_key,
        title: details.title,
        is_series: isSeries,
        season: isSeries ? selectedSeason : 0,
        episode: isSeries ? selectedEpisode : 0,
      });
      setDownloadToast(`Download started: ${stream.quality} ${details.title}`);
      window.setTimeout(() => setDownloadToast(null), 3500);
    } catch (err) {
      setDownloadToast(err instanceof Error ? err.message : "Download failed");
    }
  };

  if (loadingDetails) {
    return (
      <div className="flex min-h-[60vh] items-center justify-center">
        <Loader2 className="h-8 w-8 animate-spin text-[#E50914]" />
      </div>
    );
  }

  if (detailsError || !details) {
    return (
      <div className="mx-auto max-w-3xl px-5 py-16 text-center">
        <p className="text-lg font-semibold text-white">{detailsError ?? "Title not found"}</p>
        <button
          type="button"
          onClick={() => navigate(-1)}
          className="mt-4 inline-flex items-center gap-2 rounded-xl bg-white/10 px-4 py-2 text-sm text-white"
        >
          <ArrowLeft className="h-4 w-4" />
          Go Back
        </button>
      </div>
    );
  }

  return (
    <div className="relative min-h-screen pb-16">
      {/* Blurred Ambient Backdrop */}
      {titleData?.poster_proxy_url && (
        <div className="pointer-events-none absolute inset-x-0 top-0 h-[520px] overflow-hidden opacity-30">
          <img
            src={apiUrl(titleData.poster_proxy_url)}
            alt=""
            className="h-full w-full scale-110 object-cover blur-2xl"
          />
          <div className="absolute inset-0 bg-gradient-to-b from-[#0B0B0F]/30 via-[#0B0B0F]/80 to-[#0B0B0F]" />
        </div>
      )}

      <div className="relative z-10 mx-auto max-w-[1440px] px-5 pt-6">
        <button
          type="button"
          onClick={() => navigate(-1)}
          className="mb-6 inline-flex items-center gap-2 rounded-full border border-white/15 bg-black/50 px-4 py-2 text-xs font-semibold text-white backdrop-blur-md hover:bg-white/15"
        >
          <ArrowLeft className="h-4 w-4" />
          Back to Browse
        </button>

        {downloadToast && (
          <div className="mb-5 flex items-center gap-2 rounded-xl border border-emerald-500/40 bg-emerald-500/15 px-4 py-3 text-sm text-emerald-200">
            <Check className="h-4 w-4" />
            {downloadToast}
          </div>
        )}

        {/* Hero Meta Split */}
        <div className="flex flex-col gap-8 md:flex-row">
          <div className="w-48 shrink-0 overflow-hidden rounded-2xl border border-white/15 bg-[#131317] shadow-2xl md:w-64">
            {titleData?.poster_proxy_url ? (
              <img
                src={apiUrl(titleData.poster_proxy_url)}
                alt={details.title}
                className="aspect-[2/3] w-full object-cover"
              />
            ) : (
              <div className="flex aspect-[2/3] items-center justify-center text-sm text-[#71717A]">
                No Poster
              </div>
            )}
          </div>

          <div className="flex-1 space-y-5">
            <div className="flex flex-wrap items-center gap-2">
              <span className="rounded-md bg-[#E50914] px-2.5 py-0.5 font-mono-tech text-xs font-bold uppercase text-white">
                {providerLabel(provider)}
              </span>
              {details.year && (
                <span className="rounded-md border border-white/15 bg-white/5 px-2.5 py-0.5 font-mono-tech text-xs text-[#D4D4D8]">
                  {details.year}
                </span>
              )}
              {details.duration && (
                <span className="rounded-md border border-white/15 bg-white/5 px-2.5 py-0.5 font-mono-tech text-xs text-[#D4D4D8]">
                  {details.duration}
                </span>
              )}
              {details.imdb_rating && (
                <span className="inline-flex items-center gap-1 rounded-md border border-amber-400/30 bg-amber-400/10 px-2.5 py-0.5 font-mono-tech text-xs font-semibold text-amber-300">
                  <Star className="h-3.5 w-3.5 fill-amber-400 text-amber-400" />
                  {details.imdb_rating}
                </span>
              )}
            </div>

            <h1 className="font-display text-3xl font-extrabold tracking-tight text-white md:text-5xl">
              {details.title}
            </h1>

            {details.genres.length > 0 && (
              <div className="flex flex-wrap gap-2">
                {details.genres.map((g) => (
                  <span
                    key={g}
                    className="rounded-full border border-[#26262E] bg-[#131317] px-3 py-1 text-xs text-[#D4D4D8]"
                  >
                    {g}
                  </span>
                ))}
              </div>
            )}

            {details.description && (
              <p className="max-w-3xl text-sm leading-relaxed text-[#D4D4D8] md:text-base">
                {details.description}
              </p>
            )}

            {(details.director || details.stars) && (
              <div className="space-y-1 text-xs text-[#A1A1AA]">
                {details.director && (
                  <p>
                    <span className="font-semibold text-white">Director:</span> {details.director}
                  </p>
                )}
                {details.stars && (
                  <p>
                    <span className="font-semibold text-white">Cast:</span> {details.stars}
                  </p>
                )}
              </div>
            )}

            {/* Action Cluster */}
            <div className="flex flex-wrap items-center gap-3 pt-2">
              <button
                type="button"
                onClick={() =>
                  launchStream(
                    matchesResumeSelection ? titleData?.resume?.progress_seconds : undefined,
                  )
                }
                className="inline-flex items-center gap-2 rounded-xl bg-[#E50914] px-6 py-3 text-sm font-bold text-white shadow-lg shadow-[#E50914]/35 transition-transform hover:scale-[1.02] hover:bg-[#f4121e] disabled:opacity-50"
              >
                <Play className="h-4 w-4 fill-current" />
                {matchesResumeSelection && titleData?.resume
                  ? `Resume (${formatTime(titleData.resume.progress_seconds)})`
                  : isSeries
                    ? `Play S${selectedSeason}:E${selectedEpisode}`
                    : "Play Movie"}
              </button>

              <button
                type="button"
                disabled={togglingFavorite}
                onClick={handleToggleFavorite}
                className={`inline-flex items-center gap-2 rounded-xl border px-5 py-3 text-sm font-semibold transition-colors disabled:opacity-60 ${
                  titleData?.is_favorite
                    ? "border-[#E50914] bg-[#E50914]/15 text-white"
                    : "border-white/20 bg-white/5 text-white hover:bg-white/15"
                }`}
              >
                {togglingFavorite ? (
                  <Loader2 className="h-4 w-4 animate-spin" />
                ) : (
                  <Heart className={`h-4 w-4 ${titleData?.is_favorite ? "fill-[#E50914] text-[#E50914]" : ""}`} />
                )}
                {titleData?.is_favorite ? "In Favorites" : "Add to Favorites"}
              </button>

              <div className="relative">
                <button
                  type="button"
                  onClick={() => {
                    const next = !listPickerOpen;
                    setListPickerOpen(next);
                    if (next) {
                      api.getLists().then((r) => setWatchlists(r.lists)).catch(() => undefined);
                    }
                  }}
                  className="inline-flex items-center gap-2 rounded-xl border border-white/20 bg-white/5 px-4 py-3 text-sm font-semibold text-white transition-colors hover:bg-white/15"
                >
                  <Bookmark className="h-4 w-4" />
                  + List
                </button>
                {listPickerOpen && (
                  <div className="absolute left-0 top-14 z-30 w-64 rounded-2xl border border-[#26262E] bg-[#131317] p-3 shadow-2xl">
                    <p className="mb-2 text-xs font-semibold text-[#A1A1AA]">Save to Watchlist</p>
                    <div className="max-h-48 space-y-1 overflow-y-auto">
                      {watchlists.map((wl) => {
                        const saved = wl.items.some(
                          (i) => i.provider === provider && i.subject_id === details.id.value,
                        );
                        return (
                          <button
                            key={wl.id}
                            type="button"
                            onClick={async () => {
                              const updated = saved
                                ? await api.removeListItem(wl.id, provider, details.id.value)
                                : await api.addListItem(wl.id, {
                                    provider,
                                    subject_id: details.id.value,
                                    title: details.title,
                                    cover_url: details.poster_url,
                                    stype: isSeries ? 2 : 1,
                                    release_year: details.year ?? "",
                                    added_at_ms: Date.now(),
                                  });
                              setWatchlists((prev) => prev.map((l) => (l.id === wl.id ? updated : l)));
                              setDownloadToast(saved ? `Removed from ${wl.title}` : `Saved to ${wl.title}`);
                              setTimeout(() => setDownloadToast(null), 2200);
                            }}
                            className="flex w-full items-center justify-between rounded-lg px-2.5 py-2 text-left text-xs text-white hover:bg-white/10"
                          >
                            <span className="truncate">{wl.title}</span>
                            {saved && <Check className="h-3.5 w-3.5 text-[#E50914]" />}
                          </button>
                        );
                      })}
                    </div>
                    <form
                      className="mt-2 flex gap-1.5 border-t border-[#1F1F23] pt-2"
                      onSubmit={async (e) => {
                        e.preventDefault();
                        const name = newListName.trim();
                        if (!name) return;
                        const created = await api.createList({
                          title: name,
                          items: [
                            {
                              provider,
                              subject_id: details.id.value,
                              title: details.title,
                              cover_url: details.poster_url,
                              stype: isSeries ? 2 : 1,
                              release_year: details.year ?? "",
                              added_at_ms: Date.now(),
                            },
                          ],
                        });
                        setWatchlists((prev) => [created, ...prev]);
                        setNewListName("");
                        setDownloadToast(`Created "${created.title}"`);
                        setTimeout(() => setDownloadToast(null), 2200);
                      }}
                    >
                      <input
                        value={newListName}
                        onChange={(e) => setNewListName(e.target.value)}
                        placeholder="New list…"
                        className="min-w-0 flex-1 rounded-lg border border-[#26262E] bg-[#0B0B0F] px-2.5 py-1.5 text-xs text-white outline-none focus:border-[#E50914]"
                      />
                      <button
                        type="submit"
                        className="rounded-lg bg-[#E50914] px-2.5 py-1.5 text-xs font-semibold text-white"
                      >
                        <Plus className="h-3.5 w-3.5" />
                      </button>
                    </form>
                  </div>
                )}
              </div>

              {subtitles.length > 0 && (
                <span className="inline-flex items-center gap-1.5 rounded-xl border border-white/10 bg-[#131317] px-3.5 py-2.5 text-xs text-[#D4D4D8]">
                  <Subtitles className="h-4 w-4 text-[#E50914]" />
                  {subtitles.length} Subtitle{subtitles.length === 1 ? "" : "s"} Ready
                </span>
              )}
            </div>

            {favoriteError && (
              <div className="flex items-center justify-between gap-3 rounded-xl border border-red-500/35 bg-red-500/10 px-4 py-2.5 text-xs text-red-200">
                <span>{favoriteError}</span>
                <button
                  type="button"
                  onClick={() => setFavoriteError(null)}
                  className="shrink-0 font-semibold text-red-100 hover:underline"
                >
                  Dismiss
                </button>
              </div>
            )}

            {/* MovieBox Audio Dubs */}
            {details.dubs.length > 0 && (
              <div className="pt-2">
                <p className="mb-2 text-xs font-semibold uppercase tracking-wider text-[#A1A1AA]">
                  Audio Dubs ({details.dubs.length})
                </p>
                <div className="flex flex-wrap gap-2">
                  {details.dubs.map((dub) => {
                    const active = dub.subject_id === activeSubjectId;
                    return (
                      <button
                        key={dub.subject_id}
                        type="button"
                        onClick={() => {
                          if (dub.subject_id !== activeSubjectId) {
                            streamReqSeqRef.current += 1;
                            setStreams([]);
                            setSubtitles([]);
                            setActiveSubjectId(dub.subject_id);
                          }
                        }}
                        className={`rounded-xl border px-4 py-2 text-xs font-semibold transition-colors ${
                          active
                            ? "border-[#E50914] bg-[#E50914] text-white"
                            : "border-[#26262E] bg-[#131317] text-[#D4D4D8] hover:border-white/30"
                        }`}
                      >
                        {dub.label}
                      </button>
                    );
                  })}
                </div>
              </div>
            )}
          </div>
        </div>

        {streamsError && <p className="mt-4 text-sm text-amber-200">{streamsError}</p>}
        {!viewer && !loadingStreams && streams.some((s) => !s.is_preview_sample) && (
          <div className="relative mt-4 inline-block">
            <button
              type="button"
              onClick={() => setDownloadPickerOpen((open) => !open)}
              className="flex items-center gap-2 rounded-lg border border-white/15 bg-white/5 px-4 py-2 text-sm font-medium text-white transition-colors hover:bg-white/12"
            >
              <Download className="h-4 w-4" />
              Download {isSeries ? `S${selectedSeason} E${selectedEpisode}` : "movie"}
            </button>
            {downloadPickerOpen && (
              <div className="absolute left-0 top-[calc(100%+0.5rem)] z-30 w-80 max-w-[calc(100vw-2.5rem)] rounded-2xl border border-white/15 bg-[#121216]/95 p-2 shadow-2xl backdrop-blur-2xl">
                <p className="px-2.5 py-1.5 text-[11px] font-semibold uppercase tracking-wider text-white/50">
                  Choose download quality
                </p>
                <div className="max-h-64 space-y-0.5 overflow-y-auto">
                  {streams
                    .filter((s) => !s.is_preview_sample)
                    .map((stream) => {
                      const meta = [
                        stream.codec,
                        formatBytes(stream.size_bytes),
                        stream.language,
                      ]
                        .filter(Boolean)
                        .join(" · ");
                      return (
                        <button
                          key={stream.release_key}
                          type="button"
                          onClick={() => {
                            setDownloadPickerOpen(false);
                            void handleQueueDownload(stream);
                          }}
                          className="flex w-full items-center justify-between gap-3 rounded-xl px-2.5 py-2 text-left text-xs text-white/85 transition-colors hover:bg-white/10 hover:text-white"
                        >
                          <div className="min-w-0 flex-1">
                            <span className="font-mono-tech text-xs font-semibold text-white">
                              {stream.quality}
                            </span>
                            {meta && (
                              <p className="mt-0.5 truncate font-mono-tech text-[10px] text-white/50">
                                {meta}
                              </p>
                            )}
                          </div>
                          <Download className="h-3.5 w-3.5 shrink-0 text-white/60" />
                        </button>
                      );
                    })}
                </div>
              </div>
            )}
          </div>
        )}

        {/* Seasons & Episodes Picker */}
        {isSeries && details.seasons.length > 0 && (
          <section className="mt-8 rounded-2xl border border-[#1F1F23] bg-[#131317] p-6">
            <div className="mb-5 flex flex-wrap items-center justify-between gap-4">
              <h2 className="font-display text-xl font-bold text-white">Episodes</h2>
              <div className="flex flex-wrap gap-2">
                {details.seasons.map((s) => (
                  <button
                    key={s.number}
                    type="button"
                    onClick={() => {
                      const nextEp = s.episodes[0]?.number ?? 1;
                      if (s.number !== selectedSeason || nextEp !== selectedEpisode) {
                        streamReqSeqRef.current += 1;
                        setStreams([]);
                        setSubtitles([]);
                        setSelectedSeason(s.number);
                        setSelectedEpisode(nextEp);
                      }
                    }}
                    className={`rounded-xl px-4 py-2 text-xs font-semibold transition-colors ${
                      selectedSeason === s.number
                        ? "bg-[#E50914] text-white"
                        : "bg-[#0B0B0F] text-[#A1A1AA] hover:text-white"
                    }`}
                  >
                    Season {s.number}
                  </button>
                ))}
              </div>
            </div>

            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
              {currentSeasonObj?.episodes.map((ep) => {
                const isSelected = ep.number === selectedEpisode;
                return (
                  <div
                    key={`${ep.season}-${ep.number}`}
                    className={`flex items-center justify-between gap-3 rounded-xl border p-4 transition-all ${
                      isSelected
                        ? "border-[#E50914] bg-[#E50914]/10"
                        : "border-[#26262E] bg-[#0B0B0F] hover:border-white/25"
                    }`}
                  >
                    <button
                      type="button"
                      onClick={() => {
                        if (ep.number !== selectedEpisode) {
                          streamReqSeqRef.current += 1;
                          setStreams([]);
                          setSubtitles([]);
                          setSelectedEpisode(ep.number);
                        }
                      }}
                      className="min-w-0 flex-1 text-left"
                    >
                      <span className="font-mono-tech text-xs font-bold text-[#E50914]">
                        EPISODE {ep.number}
                      </span>
                      <p className="mt-0.5 line-clamp-1 text-sm font-semibold text-white">
                        {ep.title || `Episode ${ep.number}`}
                      </p>
                      {ep.overview && (
                        <p className="mt-1 line-clamp-2 text-xs text-[#71717A]">{ep.overview}</p>
                      )}
                    </button>

                    <button
                      type="button"
                      onClick={() => {
                        setSelectedEpisode(ep.number);
                        const qs = new URLSearchParams({
                          season: String(ep.season),
                          episode: String(ep.number),
                        });
                        if (details.title) qs.set("title", details.title);
                        navigate(
                          `/watch/${encodeURIComponent(provider)}/${encodeURIComponent(activeSubjectId)}?${qs.toString()}`,
                        );
                      }}
                      aria-label={`Play S${ep.season} E${ep.number}`}
                      className="flex h-10 w-10 shrink-0 items-center justify-center rounded-full bg-white/10 text-white transition-colors hover:bg-[#E50914]"
                    >
                      <Play className="h-4 w-4 fill-current pl-0.5" />
                    </button>
                  </div>
                );
              })}
            </div>
          </section>
        )}
      </div>
    </div>
  );
}
