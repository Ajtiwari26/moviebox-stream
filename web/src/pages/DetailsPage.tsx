import { useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  ArrowLeft,
  Check,
  Download,
  Heart,
  Loader2,
  Play,
  Star,
  Subtitles,
} from "lucide-react";
import { useNavigate, useParams } from "react-router-dom";
import { api, apiUrl } from "../api/client";
import type { StreamOption, SubtitleOption, TitleDetailsResponse } from "../types/api";
import { formatBytes, formatTime, providerLabel } from "../utils/format";

export function DetailsPage() {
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
  const [favoriteError, setFavoriteError] = useState<string | null>(null);
  const [togglingFavorite, setTogglingFavorite] = useState(false);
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
      titleData.resume.progress_seconds > 30 &&
      (!isSeries ||
        (titleData.resume.season === selectedSeason &&
          titleData.resume.episode === selectedEpisode)),
  );

  const launchStream = (stream?: StreamOption, resumeAtSecs?: number) => {
    const picked = stream ?? streams.find((s) => !s.is_preview_sample) ?? streams[0];
    const qs = new URLSearchParams({
      season: String(isSeries ? selectedSeason : 0),
      episode: String(isSeries ? selectedEpisode : 0),
    });
    if (picked) {
      qs.set("release_key", picked.release_key);
    }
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
                disabled={loadingStreams || streams.length === 0}
                onClick={() =>
                  launchStream(
                    undefined,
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

        {/* Streams / Resolutions Section */}
        <section className="mt-10 rounded-2xl border border-[#1F1F23] bg-[#131317] p-6">
          <div className="mb-4 flex items-center justify-between">
            <h2 className="font-display text-xl font-bold text-white">
              Available Streams {isSeries ? `— S${selectedSeason}:E${selectedEpisode}` : ""}
            </h2>
            {loadingStreams && <Loader2 className="h-4 w-4 animate-spin text-[#E50914]" />}
          </div>

          {streamsError && (
            <div className="mb-4 rounded-xl border border-amber-500/30 bg-amber-500/10 px-4 py-3 text-sm text-amber-200">
              {streamsError}
            </div>
          )}

          {!loadingStreams && streams.length === 0 ? (
            <p className="text-sm text-[#71717A]">No playable mirrors found for this selection.</p>
          ) : (
            <div className="grid grid-cols-1 gap-3 md:grid-cols-2 lg:grid-cols-3">
              {streams.map((st) => (
                <div
                  key={st.release_key}
                  className="flex flex-col justify-between gap-3 rounded-xl border border-[#26262E] bg-[#0B0B0F] p-4 transition-colors hover:border-white/25"
                >
                  <div>
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="rounded bg-[#E50914] px-2 py-0.5 font-mono-tech text-xs font-bold text-white">
                        {st.quality}
                      </span>
                      {st.codec && (
                        <span className="rounded bg-white/10 px-2 py-0.5 font-mono-tech text-[11px] text-[#D4D4D8]">
                          {st.codec}
                        </span>
                      )}
                      {st.size_bytes && (
                        <span className="font-mono-tech text-xs text-[#A1A1AA]">
                          {formatBytes(st.size_bytes)}
                        </span>
                      )}
                      {st.is_preview_sample && (
                        <span
                          title="Upstream CDN returned a 15-minute /preview/ sample stream"
                          className="inline-flex items-center gap-1 rounded bg-amber-500/15 px-2 py-0.5 font-mono-tech text-[10px] font-semibold text-amber-300"
                        >
                          <AlertTriangle className="h-3 w-3" />
                          15m Sample
                        </span>
                      )}
                    </div>
                    <p className="mt-2 line-clamp-1 text-sm font-medium text-white">{st.filename}</p>
                    <p className="mt-0.5 font-mono-tech text-xs text-[#71717A]">
                      Source: {st.source_label}
                      {st.language ? ` · ${st.language}` : ""}
                    </p>
                  </div>

                  <div className="flex items-center gap-2">
                    <button
                      type="button"
                      onClick={() => launchStream(st)}
                      className="flex flex-1 items-center justify-center gap-1.5 rounded-lg bg-[#E50914] py-2 text-xs font-bold text-white hover:bg-[#f4121e]"
                    >
                      <Play className="h-3.5 w-3.5 fill-current" />
                      Stream Now
                    </button>
                    <button
                      type="button"
                      onClick={() => handleQueueDownload(st)}
                      aria-label={`Download ${st.quality}`}
                      className="flex items-center justify-center rounded-lg border border-white/15 bg-white/5 px-3 py-2 text-xs font-medium text-white hover:bg-white/15"
                    >
                      <Download className="h-3.5 w-3.5" />
                    </button>
                  </div>
                </div>
              ))}
            </div>
          )}
        </section>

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
                        navigate(
                          `/watch/${encodeURIComponent(provider)}/${encodeURIComponent(activeSubjectId)}?season=${ep.season}&episode=${ep.number}`,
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
