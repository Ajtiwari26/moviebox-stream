import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ArrowLeft, Loader2 } from "lucide-react";
import { useNavigate, useParams, useSearchParams } from "react-router-dom";
import { api } from "../api/client";
import type {
  Episode,
  PreparePlayResponse,
  SkipSegment,
  StreamOption,
  SubtitleOption,
  TitleDetailsResponse,
} from "../types/api";
import { NetflixPlayer } from "../components/player/NetflixPlayer";
import { pickExactTitleMatches } from "../components/player/sourceFallback";
import { providerLabel } from "../utils/format";

function parseQualityHeight(quality: string): number {
  const q = quality.toLowerCase();
  if (q.includes("2160") || q.includes("4k") || q.includes("uhd")) return 2160;
  const m = q.match(/(\d{3,4})p?/);
  return m ? Number(m[1]) : 0;
}

function isH264Stream(s: StreamOption): boolean {
  const c = `${s.codec ?? ""} ${s.filename}`.toLowerCase();
  return c.includes("h.264") || c.includes("h264") || c.includes("x264") || c.includes("avc");
}

function rankStreams(streams: StreamOption[]): StreamOption[] {
  return streams
    .filter((s) => !s.is_preview_sample)
    .sort((a, b) => {
    const ha = parseQualityHeight(a.quality);
    const hb = parseQualityHeight(b.quality);
    // Prefer 720p-1080p H.264 for fast cold-start Auto playback; explicit 2160p picks stay available.
    const tier = (h: number) => h >= 720 && h <= 1080 ? 0 : h > 0 && h < 720 ? 1 : h === 0 ? 2 : 3;
    const tierDiff = tier(ha) - tier(hb);
    if (tierDiff) return tierDiff;
    if (ha !== hb) return Math.abs(ha - 720) - Math.abs(hb - 720);
    const h264Diff = Number(!isH264Stream(a)) - Number(!isH264Stream(b));
    if (h264Diff !== 0) return h264Diff;
    return (a.size_bytes ?? Number.MAX_SAFE_INTEGER) - (b.size_bytes ?? Number.MAX_SAFE_INTEGER);
  });
}

function sortFallbackKeys(streams: StreamOption[], target: StreamOption): string[] {
  const targetH = parseQualityHeight(target.quality) || 1080;
  return streams
    .filter((s) => !s.is_preview_sample && s.release_key !== target.release_key)
    .sort((a, b) => {
      const ha = parseQualityHeight(a.quality) || 1080;
      const hb = parseQualityHeight(b.quality) || 1080;
      // Never jump UP to a higher resolution (e.g. 2160p) before trying <= targetHeight releases.
      const aAbove = ha > targetH ? 1 : 0;
      const bAbove = hb > targetH ? 1 : 0;
      if (aAbove !== bAbove) return aAbove - bAbove;
      const distDiff = Math.abs(ha - targetH) - Math.abs(hb - targetH);
      if (distDiff !== 0) return distDiff;
      const h264Diff = Number(!isH264Stream(a)) - Number(!isH264Stream(b));
      if (h264Diff !== 0) return h264Diff;
      return (a.size_bytes ?? Number.MAX_SAFE_INTEGER) - (b.size_bytes ?? Number.MAX_SAFE_INTEGER);
    })
    .map((s) => s.release_key);
}

export function WatchPage({ viewer = false }: { viewer?: boolean }) {
  const { provider = "moviebox", id = "" } = useParams();
  const [searchParams, setSearchParams] = useSearchParams();
  const navigate = useNavigate();

  const tvRelayKey = searchParams.get("tv");
  const dlId = searchParams.get("dl");
  const initialTitleParam = searchParams.get("title") ?? "";
  const releaseKeyParam = searchParams.get("release_key");
  const seasonParam = Number(searchParams.get("season") ?? searchParams.get("s") ?? "0") || 0;
  const episodeParam = Number(searchParams.get("episode") ?? searchParams.get("e") ?? "0") || 0;
  const resumeAtParam = Number(searchParams.get("t") ?? "0") || 0;

  const [titleData, setTitleData] = useState<TitleDetailsResponse | null>(null);
  const [session, setSession] = useState<PreparePlayResponse | null>(null);
  const [loadedRouteKey, setLoadedRouteKey] = useState<string>("");
  const [externalSubtitles, setExternalSubtitles] = useState<SubtitleOption[]>([]);
  const [embeddedSubtitles, setEmbeddedSubtitles] = useState<SubtitleOption[]>([]);
  const subtitles = useMemo(
    () => [...externalSubtitles, ...embeddedSubtitles],
    [externalSubtitles, embeddedSubtitles],
  );
  const [availableStreams, setAvailableStreams] = useState<StreamOption[]>([]);
  const [skipSegments, setSkipSegments] = useState<SkipSegment[]>([]);
  const [selectedHeight, setSelectedHeight] = useState<number | null>(null);
  const [qualityLocked, setQualityLocked] = useState(false);
  const [loading, setLoading] = useState(true);
  const [loadingStatus, setLoadingStatus] = useState<string | null>(null);
  const [switchingStream, setSwitchingStream] = useState(false);
  const [switchNotice, setSwitchNotice] = useState<string | null>(null);
  const [resumeOverrideSecs, setResumeOverrideSecs] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  const lastSkipKeyRef = useRef<string>("");
  const activeSessionIdRef = useRef<string | null>(null);
  const activeStreamSourceRef = useRef<{ provider: string; subjectId: string } | null>(null);
  const routeGenRef = useRef(0);
  const switchNoticeTimerRef = useRef<number | null>(null);
  const searchParamsRef = useRef(searchParams);
  searchParamsRef.current = searchParams;

  const showSwitchNotice = useCallback((msg: string) => {
    setSwitchNotice(msg);
    if (switchNoticeTimerRef.current !== null) {
      window.clearTimeout(switchNoticeTimerRef.current);
    }
    switchNoticeTimerRef.current = window.setTimeout(() => {
      setSwitchNotice(null);
      switchNoticeTimerRef.current = null;
    }, 5000);
  }, []);

  useEffect(() => {
    return () => {
      if (switchNoticeTimerRef.current !== null) {
        window.clearTimeout(switchNoticeTimerRef.current);
      }
    };
  }, []);

  const routeKey = `${provider}::${id}::${tvRelayKey ?? ""}::${dlId ?? ""}::${seasonParam}::${episodeParam}`;
  const titleDataRef = useRef<TitleDetailsResponse | null>(titleData);
  titleDataRef.current = titleData;

  useEffect(() => {
    let cancelled = false;
    routeGenRef.current += 1;
    setLoading(true);
    setLoadingStatus(null);
    setError(null);
    activeStreamSourceRef.current = null;
    setSwitchingStream(false);
    setSwitchNotice(null);
    setResumeOverrideSecs(null);
    setSession(null);
    setLoadedRouteKey("");
    setAvailableStreams([]);
    setSkipSegments([]);
    setQualityLocked(false);
    setExternalSubtitles([]);
    setEmbeddedSubtitles([]);
    const matchingExistingTitle =
      titleDataRef.current &&
      titleDataRef.current.details.id.provider === provider &&
      titleDataRef.current.details.id.value === id
        ? titleDataRef.current
        : null;
    setTitleData(matchingExistingTitle);

    const qs = searchParamsRef.current;
    const initReleaseKey = qs.get("release_key");
    const initStreamFilename = qs.get("stream");
    const initResumeAt = Number(qs.get("t") ?? "0") || 0;
    const initTitle = matchingExistingTitle?.details.title || qs.get("title") || "";

    const bootstrap = async () => {
      // Case 1: Live TV stream
      if (tvRelayKey) {
        const prep = await api.preparePlay({
          tv_relay_key: tvRelayKey,
          title: initTitle || "Live TV",
        });
        if (cancelled) {
          api.stopPlayerSession(prep.session_id);
          return;
        }
        activeSessionIdRef.current = prep.session_id;
        setLoadedRouteKey(routeKey);
        setSession(prep);
        setAvailableStreams([]);
        setExternalSubtitles([]);
        setEmbeddedSubtitles([]);
        return;
      }

      // Case 2: Downloaded offline media
      if (dlId) {
        const prep = await api.preparePlay({
          download_id: dlId,
          title: initTitle || "Offline Playback",
          start_secs: initResumeAt,
        });
        if (cancelled) {
          api.stopPlayerSession(prep.session_id);
          return;
        }
        activeSessionIdRef.current = prep.session_id;
        setLoadedRouteKey(routeKey);
        setSession(prep);
        setAvailableStreams([]);
        setExternalSubtitles([]);
        setEmbeddedSubtitles(prep.embedded_subtitles);
        return;
      }

      // Case 3: Catalog Movie or Series Episode — fire preparePlay & getTitle in parallel
      const titlePromise = api.getTitle(provider, id).then((td) => {
        if (!cancelled) setTitleData(td);
        return td;
      });
      // Prevent unhandled rejection if fast path succeeds or falls through first
      titlePromise.catch(() => undefined);

      let fastPrep: PreparePlayResponse | null = null;
      try {
        const prep = await api.preparePlay({
          release_key: initReleaseKey ?? undefined,
          preferred_stream_filename: initStreamFilename ?? undefined,
          provider,
          subject_id: id,
          title: initTitle || undefined,
          cover_url: matchingExistingTitle?.details.poster_url,
          release_year: matchingExistingTitle?.details.year,
          is_series:
            seasonParam > 0 ||
            episodeParam > 0 ||
            Boolean(
              matchingExistingTitle &&
                (matchingExistingTitle.details.media_type.toLowerCase() === "series" ||
                  matchingExistingTitle.details.seasons.length > 0),
            ),
          season: seasonParam,
          episode: episodeParam,
          start_secs: initResumeAt,
        });
        if (cancelled) {
          api.stopPlayerSession(prep.session_id);
          return;
        }
        fastPrep = prep;
        activeSessionIdRef.current = prep.session_id;
        setLoadedRouteKey(routeKey);
        setSession(prep);
        setEmbeddedSubtitles(prep.embedded_subtitles);
        setLoading(false);
      } catch {
        // Fast path failed (e.g., series needing default season 1 or dub sibling resolution).
        // Fall back cleanly to full getTitle -> getStreams -> preparePlay flow below.
        if (cancelled) return;
      }

      if (fastPrep) {
        // Defer background dub/streams refresh briefly so Shaka gets full bandwidth
        // for manifest + init segments first (cuts Continue Watching startup latency).
        window.setTimeout(() => {
          if (cancelled) return;
          void titlePromise
            .then(async (td) => {
              if (cancelled) return;
              const isSeriesBg = Boolean(
                td.details.media_type.toLowerCase() === "series" || td.details.seasons.length > 0,
              );
              const effSeasonBg = isSeriesBg ? (seasonParam || td.details.seasons[0]?.number || 1) : 0;
              const effEpisodeBg = isSeriesBg ? (episodeParam || 1) : 0;
              const sibsBg = td.details.dubs.map((d) => d.subject_id).filter(Boolean);

              const streamRes = await api.getStreams(provider, id, {
                season: effSeasonBg,
                episode: effEpisodeBg,
                siblingIds: sibsBg,
                isSeries: isSeriesBg,
              });
              if (cancelled) return;
              setAvailableStreams(rankStreams(streamRes.streams));
              setExternalSubtitles(streamRes.subtitles);
            })
            .catch(() => undefined);
        }, 1200);
        return;
      }

      // Full fallback flow
      const td = await titlePromise;
      if (cancelled) return;
      setTitleData(td);

      const isSeriesFb = Boolean(
        td.details.media_type.toLowerCase() === "series" || td.details.seasons.length > 0,
      );
      const effSeasonFb = isSeriesFb ? (seasonParam || td.details.seasons[0]?.number || 1) : 0;
      const effEpisodeFb = isSeriesFb ? (episodeParam || 1) : 0;
      const sibsFb = td.details.dubs.map((d) => d.subject_id).filter(Boolean);

      const streamRes = await api.getStreams(provider, id, {
        season: effSeasonFb,
        episode: effEpisodeFb,
        siblingIds: sibsFb,
        isSeries: isSeriesFb,
      });
      if (cancelled) return;
      const rankedStreams = rankStreams(streamRes.streams);
      setAvailableStreams(rankedStreams);

      const targetStream =
        rankedStreams.find((s) => s.release_key === initReleaseKey) ??
        rankedStreams.find((s) => s.filename === initStreamFilename) ??
        rankedStreams[0];

      if (!targetStream) {
        // Auto-resolve full episode/movie from alternate sources when the primary provider
        // only has a short preview sample or no playable releases.
        const searchTitle = td.details.title.trim();
        if (!tvRelayKey && !dlId && searchTitle) {
          const altProviders = ["fourkhdhub", "dramachi"].filter((p) => p !== provider);
          for (const altProvider of altProviders) {
            if (cancelled) return;
            setLoadingStatus(`Finding full ${isSeriesFb ? "episode" : "movie"} on ${providerLabel(altProvider)}…`);
            try {
              const searchRes = await api.search(altProvider, searchTitle);
              if (cancelled) return;
              const matches = pickExactTitleMatches(
                searchRes.items,
                searchTitle,
                td.details.year,
                isSeriesFb,
              ).slice(0, 3);
              for (const match of matches) {
                if (cancelled) return;
                const altStreamsRes = await api.getStreams(altProvider, match.id, {
                  season: effSeasonFb,
                  episode: effEpisodeFb,
                  isSeries: isSeriesFb,
                });
                if (cancelled) return;
                const altRanked = rankStreams(altStreamsRes.streams);
                const altTarget = altRanked[0];
                if (!altTarget) continue;
                try {
                  const resumeSecsAlt =
                    initResumeAt > 0
                      ? initResumeAt
                      : td.resume &&
                          !td.resume.completed &&
                          td.resume.season === effSeasonFb &&
                          td.resume.episode === effEpisodeFb &&
                          td.resume.progress_seconds > 10
                        ? td.resume.progress_seconds
                        : 0;
                  const altPrep = await api.preparePlay({
                    release_key: altTarget.release_key,
                    fallback_release_keys: sortFallbackKeys(altRanked, altTarget),
                    provider: altProvider,
                    subject_id: match.id,
                    title: td.details.title,
                    cover_url: td.details.poster_url,
                    is_series: isSeriesFb,
                    release_year: td.details.year,
                    season: effSeasonFb,
                    episode: effEpisodeFb,
                    start_secs: resumeSecsAlt,
                  });
                  if (cancelled) {
                    api.stopPlayerSession(altPrep.session_id);
                    return;
                  }
                  activeSessionIdRef.current = altPrep.session_id;
                  activeStreamSourceRef.current = { provider: altProvider, subjectId: match.id };
                  setAvailableStreams(altRanked);
                  setLoadedRouteKey(routeKey);
                  setSession(altPrep);
                  setExternalSubtitles(
                    streamRes.subtitles.length > 0 ? streamRes.subtitles : altStreamsRes.subtitles,
                  );
                  setEmbeddedSubtitles(altPrep.embedded_subtitles);
                  showSwitchNotice(
                    `Playing full ${isSeriesFb ? "episode" : "movie"} from ${providerLabel(altProvider)}`,
                  );
                  return;
                } catch {
                  // Mirror failed on this alternate source; try next candidate or provider.
                }
              }
            } catch {
              // Alternate provider search unavailable; continue fallback chain.
            }
          }
        }
        throw new Error(
          streamRes.warning ??
            "Full stream is not available from this source yet. Try switching to another source.",
        );
      }

      const fallbackKeys = sortFallbackKeys(rankedStreams, targetStream);

      const resumeSecs =
        initResumeAt > 0
          ? initResumeAt
          : td.resume &&
              !td.resume.completed &&
              td.resume.season === effSeasonFb &&
              td.resume.episode === effEpisodeFb &&
              td.resume.progress_seconds > 10
            ? td.resume.progress_seconds
            : 0;

      const prep = await api.preparePlay({
        release_key: targetStream.release_key,
        fallback_release_keys: fallbackKeys,
        preferred_stream_filename: initStreamFilename ?? undefined,
        provider,
        subject_id: td.details.id.value,
        title: td.details.title,
        cover_url: td.details.poster_url,
        is_series: isSeriesFb,
        release_year: td.details.year,
        season: effSeasonFb,
        episode: effEpisodeFb,
        start_secs: resumeSecs,
      });
      if (cancelled) {
        api.stopPlayerSession(prep.session_id);
        return;
      }

      activeSessionIdRef.current = prep.session_id;
      setLoadedRouteKey(routeKey);
      setSession(prep);
      setExternalSubtitles(streamRes.subtitles);
      setEmbeddedSubtitles(prep.embedded_subtitles);
    };

    // A cancelled StrictMode mount must never start a second FFmpeg worker.
    Promise.resolve().then(() => cancelled ? undefined : bootstrap())
      .catch((err) => {
        if (!cancelled) setError(err instanceof Error ? err.message : "Playback preparation failed");
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });

    const handlePageHide = (ev: PageTransitionEvent) => {
      // Keep the backend HLS session alive across mobile app-switches / bfcache suspends.
      if (ev.persisted) return;
      if (activeSessionIdRef.current) {
        api.stopPlayerSession(activeSessionIdRef.current);
        activeSessionIdRef.current = null;
      }
    };
    window.addEventListener("pagehide", handlePageHide);

    return () => {
      cancelled = true;
      window.removeEventListener("pagehide", handlePageHide);
      routeGenRef.current += 1;
      if (activeSessionIdRef.current) {
        api.stopPlayerSession(activeSessionIdRef.current);
        activeSessionIdRef.current = null;
      }
    };
  }, [routeKey, provider, id, tvRelayKey, dlId, seasonParam, episodeParam]);

  // Switch stream quality / mirror in-place without unmounting player or dropping subtitles/volume
  const handleSelectStream = useCallback(
    async (nextStream: StreamOption, atSecs = 0) => {
      const td = titleData;
      if (!td || availableStreams.length === 0) {
        const qs = new URLSearchParams(searchParamsRef.current);
        qs.set("release_key", nextStream.release_key);
        setSearchParams(qs, { replace: true });
        return;
      }

      const myGen = routeGenRef.current;
      const isSeriesNow = Boolean(
        td.details.media_type.toLowerCase() === "series" || td.details.seasons.length > 0,
      );
      const effSeasonNow = isSeriesNow ? (seasonParam || td.details.seasons[0]?.number || 1) : 0;
      const effEpisodeNow = isSeriesNow ? (episodeParam || 1) : 0;
      const fallbackKeys = sortFallbackKeys(availableStreams, nextStream);
      const targetSecs = atSecs > 1 ? Math.floor(atSecs) : 0;
      const targetHeight = parseQualityHeight(nextStream.quality);
      const nextQualityMode: "adaptive" | "original" = targetHeight >= 2160 ? "original" : "adaptive";

      setSwitchingStream(true);
      try {
        const prep = await api.preparePlay({
          release_key: nextStream.release_key,
          fallback_release_keys: fallbackKeys,
          provider: activeStreamSourceRef.current?.provider ?? provider,
          subject_id: activeStreamSourceRef.current?.subjectId ?? td.details.id.value,
          title: td.details.title,
          cover_url: td.details.poster_url,
          is_series: isSeriesNow,
          release_year: td.details.year,
          season: effSeasonNow,
          episode: effEpisodeNow,
          start_secs: targetSecs,
          quality_mode: nextQualityMode,
        });
        if (myGen !== routeGenRef.current) {
          api.stopPlayerSession(prep.session_id);
          return;
        }
        if (activeSessionIdRef.current && activeSessionIdRef.current !== prep.session_id) {
          api.stopPlayerSession(activeSessionIdRef.current);
        }
        activeSessionIdRef.current = prep.session_id;
        setSelectedHeight((prev) =>
          targetHeight >= 2160 || (prev !== null && targetHeight > 0 && prev < targetHeight)
            ? null
            : prev,
        );
        setQualityLocked(false);
        setEmbeddedSubtitles(prep.embedded_subtitles);
        setResumeOverrideSecs((prep.resume_position_secs ?? prep.start_offset_secs) || targetSecs);
        setSession(prep);

        const qs = new URLSearchParams(searchParamsRef.current);
        qs.set("release_key", prep.active_release_key ?? nextStream.release_key);
        qs.delete("stream");
        if (targetSecs > 0) qs.set("t", String(targetSecs));
        else qs.delete("t");
        setSearchParams(qs, { replace: true });
      } catch (err) {
        if (myGen !== routeGenRef.current) return;
        const msg = err instanceof Error ? err.message : "Failed to switch quality";
        if (activeSessionIdRef.current) {
          showSwitchNotice(`Could not switch quality (${msg}) — keeping current stream`);
        } else {
          setError(msg);
        }
      } finally {
        if (myGen === routeGenRef.current) {
          setSwitchingStream(false);
        }
      }
    },
    [availableStreams, episodeParam, provider, seasonParam, setSearchParams, showSwitchNotice, titleData],
  );

  const handleSelectQualityMode = useCallback(
    async (mode: "adaptive" | "original", ceilingHeight: number | null, atSecs = 0) => {
      const activeKey = session?.active_release_key ?? releaseKeyParam;
      if (!activeKey) {
        setSelectedHeight(ceilingHeight);
        setQualityLocked(ceilingHeight !== null);
        return;
      }
      const myGen = routeGenRef.current;
      const td = titleData;
      const isSeriesNow = td
        ? Boolean(td.details.media_type.toLowerCase() === "series" || td.details.seasons.length > 0)
        : seasonParam > 0 || episodeParam > 0;
      const effSeasonNow = isSeriesNow ? (seasonParam || td?.details.seasons[0]?.number || 1) : 0;
      const effEpisodeNow = isSeriesNow ? (episodeParam || 1) : 0;
      const targetSecs = atSecs > 1 ? Math.floor(atSecs) : 0;
      const activeStream = availableStreams.find((s) => s.release_key === activeKey);
      const fallbackKeys = activeStream ? sortFallbackKeys(availableStreams, activeStream) : undefined;

      setSwitchingStream(true);
      try {
        const prep = await api.preparePlay({
          release_key: activeKey,
          fallback_release_keys: fallbackKeys,
          provider: activeStreamSourceRef.current?.provider ?? provider,
          subject_id: activeStreamSourceRef.current?.subjectId ?? td?.details.id.value ?? id,
          title: td?.details.title ?? (initialTitleParam || undefined),
          cover_url: td?.details.poster_url,
          is_series: isSeriesNow,
          release_year: td?.details.year,
          season: effSeasonNow,
          episode: effEpisodeNow,
          start_secs: targetSecs,
          quality_mode: mode,
        });
        if (myGen !== routeGenRef.current) {
          api.stopPlayerSession(prep.session_id);
          return;
        }
        if (activeSessionIdRef.current && activeSessionIdRef.current !== prep.session_id) {
          api.stopPlayerSession(activeSessionIdRef.current);
        }
        activeSessionIdRef.current = prep.session_id;
        setSelectedHeight(ceilingHeight);
        setQualityLocked(ceilingHeight !== null);
        setEmbeddedSubtitles(prep.embedded_subtitles);
        setResumeOverrideSecs((prep.resume_position_secs ?? prep.start_offset_secs) || targetSecs);
        setSession(prep);
      } catch (err) {
        if (myGen !== routeGenRef.current) return;
        const msg = err instanceof Error ? err.message : "Failed to switch quality mode";
        showSwitchNotice(`Could not switch quality (${msg}) — keeping current stream`);
      } finally {
        if (myGen === routeGenRef.current) {
          setSwitchingStream(false);
        }
      }
    },
    [
      availableStreams,
      episodeParam,
      id,
      initialTitleParam,
      provider,
      releaseKeyParam,
      seasonParam,
      session?.active_release_key,
      showSwitchNotice,
      titleData,
    ],
  );

  const details = titleData?.details ?? null;
  const isSeries = details
    ? details.media_type.toLowerCase() === "series" || details.seasons.length > 0
    : !tvRelayKey && !dlId && (seasonParam > 0 || episodeParam > 0);
  const effSeason = isSeries ? (seasonParam || details?.seasons[0]?.number || 1) : 0;
  const effEpisode = isSeries ? (episodeParam || 1) : 0;

  // Non-blocking Knot Stage 1 skip-segments fetch (deduped + deferred behind initial playback).
  useEffect(() => {
    if (tvRelayKey || dlId || loading) return;
    const lookupTitle = (details?.title ?? initialTitleParam).trim();
    if (!lookupTitle && !id) return;
    const skipKey = `${lookupTitle.toLowerCase()}|${id}|${isSeries ? effSeason : 0}|${isSeries ? effEpisode : 0}|${!isSeries}`;
    if (lastSkipKeyRef.current === skipKey) return;
    lastSkipKeyRef.current = skipKey;
    let cancelled = false;
    const timer = window.setTimeout(() => {
      api
        .getSkipSegments({
          title: lookupTitle || undefined,
          subject_id: id || undefined,
          season: isSeries ? effSeason : 0,
          episode: isSeries ? effEpisode : 0,
          is_movie: !isSeries,
        })
        .then((res) => {
          if (!cancelled && Array.isArray(res.segments)) {
            setSkipSegments(res.segments);
          }
        })
        .catch(() => undefined);
    }, 600);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [details?.title, dlId, effEpisode, effSeason, id, initialTitleParam, isSeries, loading, tvRelayKey]);

  const handleQueueDownload = useCallback(
    async (stream: StreamOption) => {
      if (viewer) return;
      const dlTitle = details?.title ?? (initialTitleParam || "Video");
      try {
        await api.startDownload({
          release_key: stream.release_key,
          title: dlTitle,
          is_series: isSeries,
          season: isSeries ? effSeason : 0,
          episode: isSeries ? effEpisode : 0,
        });
        showSwitchNotice(`Download started: ${stream.quality} ${dlTitle}`);
      } catch (err) {
        showSwitchNotice(err instanceof Error ? err.message : "Download failed");
      }
    },
    [details?.title, effEpisode, effSeason, initialTitleParam, isSeries, showSwitchNotice, viewer],
  );

  const flatEpisodes: Episode[] = useMemo(() => {
    if (!details) return [];
    return details.seasons.flatMap((s) => s.episodes);
  }, [details]);

  const { prevEpisode, nextEpisode, currentEpObj } = useMemo(() => {
    if (!flatEpisodes.length) return { prevEpisode: null, nextEpisode: null, currentEpObj: null };
    const idx = flatEpisodes.findIndex((e) => e.season === effSeason && e.number === effEpisode);
    if (idx === -1) return { prevEpisode: null, nextEpisode: flatEpisodes[0] ?? null, currentEpObj: null };
    return {
      prevEpisode: idx > 0 ? flatEpisodes[idx - 1] : null,
      nextEpisode: idx + 1 < flatEpisodes.length ? flatEpisodes[idx + 1] : null,
      currentEpObj: flatEpisodes[idx],
    };
  }, [flatEpisodes, effSeason, effEpisode]);

  const sessionMatchesRoute = loadedRouteKey === routeKey;

  if (loading || (!error && session && !sessionMatchesRoute)) {
    return (
      <div className="flex h-screen w-screen flex-col items-center justify-center gap-4 bg-black text-white">
        <Loader2 className="h-10 w-10 animate-spin text-[#E50914]" />
        <p className="font-mono-tech text-sm text-[#A1A1AA]">
          {loadingStatus || initialTitleParam || "Starting playback…"}
        </p>
      </div>
    );
  }

  if (error || !session || !sessionMatchesRoute) {
    const searchQuery = (details?.title ?? initialTitleParam).trim();
    const canTryFourK = !tvRelayKey && !dlId && provider !== "fourkhdhub" && Boolean(searchQuery);
    return (
      <div className="flex h-screen w-screen flex-col items-center justify-center gap-4 bg-[#0B0B0F] px-6 text-center text-white">
        {switchNotice && (
          <div className="rounded-xl border border-amber-500/40 bg-black/85 px-4 py-2 text-xs font-medium text-amber-200">
            {switchNotice}
          </div>
        )}
        <p className="max-w-lg text-lg font-semibold text-red-400">{error ?? "Stream unavailable"}</p>
        <div className="flex flex-wrap items-center justify-center gap-3">
          {canTryFourK && (
            <button
              type="button"
              onClick={async () => {
                try {
                  const res = await api.search("fourkhdhub", searchQuery);
                  const first = res.items.find(
                    (it) => it.title.toLowerCase() === searchQuery.toLowerCase(),
                  ) ?? res.items[0];
                  if (first) {
                    navigate(
                      `/details/fourkhdhub/${encodeURIComponent(first.id)}`,
                    );
                  } else {
                    showSwitchNotice(`No match for "${searchQuery}" on 4KHDHub`);
                  }
                } catch {
                  showSwitchNotice("Could not search 4KHDHub right now");
                }
              }}
              className="inline-flex items-center gap-2 rounded-xl bg-[#E50914] px-5 py-2.5 text-sm font-semibold text-white hover:bg-[#f4121e]"
            >
              Find on 4KHDHub
            </button>
          )}
          <button
            type="button"
            onClick={() => navigate(-1)}
            className="inline-flex items-center gap-2 rounded-xl bg-white/10 px-5 py-2.5 text-sm font-medium text-white hover:bg-white/20"
          >
            <ArrowLeft className="h-4 w-4" />
            Back
          </button>
        </div>
      </div>
    );
  }

  const displayTitle = details?.title ?? (initialTitleParam || (dlId ? "Offline Video" : "Live Stream"));
  const subLabel = isSeries
    ? `Season ${effSeason} · Episode ${effEpisode}${currentEpObj?.title ? ` — ${currentEpObj.title}` : ""}`
    : tvRelayKey
      ? "Live Broadcast"
      : undefined;

  return (
    <div className="relative">
      {switchNotice && (
        <div className="pointer-events-none fixed left-1/2 top-20 z-50 -translate-x-1/2 rounded-xl border border-amber-500/40 bg-black/85 px-4 py-2 text-xs font-medium text-amber-200 shadow-2xl backdrop-blur-md">
          {switchNotice}
        </div>
      )}
      <NetflixPlayer
        key={`${provider}::${id}::${tvRelayKey ?? ""}::${dlId ?? ""}::${effSeason}::${effEpisode}`}
        selectedHeight={selectedHeight}
        setSelectedHeight={setSelectedHeight}
        qualityLocked={qualityLocked}
        setQualityLocked={setQualityLocked}
        seasons={details?.seasons ?? []}
        skipSegments={skipSegments}
        viewer={viewer}
        onQueueDownload={viewer ? undefined : handleQueueDownload}
        title={displayTitle}
        subtitleLabel={subLabel}
        provider={provider}
        subjectId={details?.id.value ?? (dlId ? `dl:${dlId}` : tvRelayKey ? "" : id)}
        coverUrl={details?.poster_url ?? titleData?.poster_proxy_url}
        isSeries={isSeries}
        releaseYear={details?.year}
        season={effSeason}
        episode={effEpisode}
        initialTimeSecs={
          resumeOverrideSecs ??
          ((session.resume_position_secs ?? session.start_offset_secs) || resumeAtParam)
        }
        session={session}
        subtitles={subtitles}
        streams={availableStreams}
        activeReleaseKey={session.active_release_key ?? releaseKeyParam}
        switchingStream={switchingStream}
        onSelectStream={handleSelectStream}
        onSelectQualityMode={handleSelectQualityMode}
        dubOptions={details?.dubs.filter((d) => Boolean(d.subject_id)) ?? []}
        activeDubSubjectId={id}
        onSelectDubSubject={(newSubjectId, atSecs) => {
          const qs = new URLSearchParams(searchParams);
          qs.delete("release_key");
          qs.delete("stream");
          qs.set("t", String(Math.floor(atSecs)));
          navigate(`/watch/${encodeURIComponent(provider)}/${encodeURIComponent(newSubjectId)}?${qs.toString()}`);
        }}
        prevEpisode={prevEpisode}
        nextEpisode={nextEpisode}
        onSwitchEpisode={(ep) => {
          const qs = new URLSearchParams();
          qs.set("season", String(ep.season));
          qs.set("episode", String(ep.number));
          const title = details?.title ?? initialTitleParam;
          if (title) qs.set("title", title);
          setSearchParams(qs);
        }}
        onBack={() => navigate(-1)}
      />
    </div>
  );
}
