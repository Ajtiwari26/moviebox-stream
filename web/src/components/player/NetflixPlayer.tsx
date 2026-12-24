import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import shaka from "shaka-player";
import {
  AlertTriangle,
  ArrowLeft,
  Gauge,
  Loader2,
  Maximize,
  Minimize,
  Pause,
  Play,
  RotateCcw,
  RotateCw,
  Scan,
  Settings,
  SkipBack,
  SkipForward,
  Subtitles,
  Volume2,
  VolumeX,
} from "lucide-react";
import { API_BASE, api, apiUrl, subscribeThumbJobEvents } from "../../api/client";
import { useSubtitleStyles } from "../../hooks/useSubtitleStyles";
import type {
  AudioDubOption,
  Episode,
  PreparePlayResponse,
  StreamOption,
  SubtitleOption,
} from "../../types/api";
import { formatTime } from "../../utils/format";
import { parseThumbnailSpritesVtt, type ThumbnailCue } from "../../utils/vttParser";
import { AudioSubtitleMenu, type UnifiedAudioOption } from "./AudioSubtitleMenu";
import { bufferedAhead, nextCeiling } from "./playbackPolicy";
import { getDisplayTierHeight, QualitySelectorList } from "./QualityMenu";
import { SeekbarWithPreview } from "./SeekbarWithPreview";
import { SubtitleOverlay } from "./SubtitleOverlay";
import { UpNextOverlay } from "./UpNextOverlay";
import {
  computeVideoScale,
  detectFrameMargins,
  nextVideoFitMode,
  videoFitLabel,
  type FrameMargins,
  type VideoFitMode,
} from "./videoFit";

let shakaPolyfillsInstalled = false;

type PreparePlaySession = PreparePlayResponse & {
  resume_position_secs?: number | null;
  generation?: number | null;
  processing_mode?: string | null;
};

function getAudioTrackKey(t: shaka.extern.AudioTrack): string {
  return `${t.language}|${t.label ?? ""}|${(t.roles ?? []).join(",")}|${t.channelsCount ?? 0}`;
}

interface ShakaErrorDetail {
  severity?: number;
  code?: number;
  message?: string;
}

const STALL_WATCHDOG_MS = 20_000;

interface NetflixPlayerProps {
  title: string;
  subtitleLabel?: string;
  provider: string;
  subjectId: string;
  coverUrl?: string | null;
  isSeries: boolean;
  releaseYear?: string | null;
  season: number;
  episode: number;
  initialTimeSecs?: number;
  session: PreparePlayResponse;
  subtitles: SubtitleOption[];
  streams?: StreamOption[];
  activeReleaseKey?: string | null;
  switchingStream?: boolean;
  onSelectStream?: (stream: StreamOption, resumeAtSecs?: number) => void;
  onSelectQualityMode?: (
    mode: "adaptive" | "original",
    ceilingHeight: number | null,
    resumeAtSecs: number,
  ) => void;
  dubOptions?: AudioDubOption[];
  activeDubSubjectId?: string;
  onSelectDubSubject?: (subjectId: string, resumeAtSecs: number) => void;
  prevEpisode?: Episode | null;
  nextEpisode?: Episode | null;
  onSwitchEpisode?: (ep: Episode) => void;
  selectedHeight: number | null;
  setSelectedHeight: (value: number | null) => void;
  onBack: () => void;
}

const SPEEDS = [0.5, 0.75, 1, 1.25, 1.5, 2];

export function NetflixPlayer({
  title,
  subtitleLabel,
  provider,
  subjectId,
  coverUrl,
  isSeries,
  releaseYear,
  season,
  episode,
  initialTimeSecs = 0,
  session,
  subtitles,
  streams = [],
  activeReleaseKey,
  switchingStream = false,
  onSelectStream,
  onSelectQualityMode,
  dubOptions = [],
  activeDubSubjectId,
  onSelectDubSubject,
  prevEpisode,
  nextEpisode,
  onSwitchEpisode,
  selectedHeight,
  setSelectedHeight,
  onBack,
}: NetflixPlayerProps) {
  const containerRef = useRef<HTMLDivElement>(null);
  const bottomBarRef = useRef<HTMLDivElement>(null);
  const videoRef = useRef<HTMLVideoElement>(null);
  const freezeCanvasRef = useRef<HTMLCanvasElement>(null);
  const shakaRef = useRef<shaka.Player | null>(null);
  const shakaAttachPromiseRef = useRef<Promise<shaka.Player | null>>(Promise.resolve(null));
  const previousDestroyRef = useRef<Promise<void>>(Promise.resolve());
  const mountGenRef = useRef(0);
  const loadGenRef = useRef(0);
  const idleTimerRef = useRef<number | null>(null);
  const feedbackTimerRef = useRef<number | null>(null);
  const seekSeqRef = useRef(0);
  const seekDebounceTimerRef = useRef<number | null>(null);
  const wasPlayingBeforeSeekRef = useRef(true);
  const awaitingNewFrameRef = useRef(false);
  const frameCallbackIdRef = useRef<number | null>(null);
  const sessionIdRef = useRef(session.session_id);
  const prevSessionIdRef = useRef<string | null>(session.session_id);
  const startedThumbJobIdsRef = useRef<Set<string>>(new Set());
  const thumbCuesRef = useRef<ThumbnailCue[]>([]);
  const maxThumbTileCountRef = useRef(-1);
  const maxThumbReadySpritesRef = useRef(-1);
  const lastProgressRef = useRef<{ time: number; at: number }>({
    time: initialTimeSecs,
    at: Date.now(),
  });
  const upNextTriggeredRef = useRef(false);

  const sessionExt = session as PreparePlaySession;
  const effectiveResumeSecs = sessionExt.resume_position_secs ?? initialTimeSecs;
  const sessionSourceHeight = sessionExt.source_height ?? null;
  const sessionHlsHeights = sessionExt.hls_heights;
  const sessionQualityMode = sessionExt.quality_mode ?? null;
  const isMultiRenditionHls =
    session.mode === "hls_transcode" && (sessionHlsHeights?.length ?? 0) > 1;
  const initialAbrMaxHeight =
    isMultiRenditionHls && sessionHlsHeights
      ? Math.min(...sessionHlsHeights)
      : Infinity;

  const currentTimeRef = useRef(effectiveResumeSecs);
  const durationRef = useRef(session.duration_secs ?? 0);
  const volumeRef = useRef(1);
  const mutedRef = useRef(false);
  const playbackRateRef = useRef(1);
  const preferredAudioIdRef = useRef<string | null>(null);
  const preferredAudioLangRef = useRef<string | null>(null);
  const userPickedSubRef = useRef(false);
  const triedReleaseKeysRef = useRef<Set<string>>(new Set());
  const pendingSeekRef = useRef<number | null>(null);
  const initialTimeRef = useRef(effectiveResumeSecs);
  const sessionOffsetRef = useRef(session.start_offset_secs);
  const autoFailoverCountRef = useRef(0);
  const seekingTranscodeRef = useRef(false);

  const [playUrl, setPlayUrl] = useState(session.play_url);
  const playUrlRef = useRef(playUrl);
  playUrlRef.current = playUrl;
  const [startOffset, setStartOffset] = useState(session.start_offset_secs);
  const [activeGeneration, setActiveGeneration] = useState(sessionExt.generation ?? 1);
  const [freezeVisible, setFreezeVisible] = useState(false);
  const [playing, setPlaying] = useState(false);
  const [buffering, setBuffering] = useState(true);
  const [seekingLabel, setSeekingLabel] = useState<string | null>(null);
  const [currentTime, setCurrentTime] = useState(effectiveResumeSecs);
  const [duration, setDuration] = useState(session.duration_secs ?? 0);
  const [bufferedPct, setBufferedPct] = useState(0);
  const [volume, setVolume] = useState(1);
  const [muted, setMuted] = useState(false);
  const [playbackRate, setPlaybackRate] = useState(1);
  const [isFullscreen, setIsFullscreen] = useState(false);
  const [hudVisible, setHudVisible] = useState(true);
  const [bottomClearancePx, setBottomClearancePx] = useState(108);

  const [audioMenuOpen, setAudioMenuOpen] = useState(false);
  const [speedMenuOpen, setSpeedMenuOpen] = useState(false);
  const [qualityMenuOpen, setQualityMenuOpen] = useState(false);

  const [shakaAudioTracks, setShakaAudioTracks] = useState<shaka.extern.AudioTrack[]>([]);
  const [shakaTextTracks, setShakaTextTracks] = useState<shaka.extern.TextTrack[]>([]);
  const [variantTracks, setVariantTracks] = useState<shaka.extern.Track[]>([]);
  const ceilingRef = useRef(360);
  const stableSinceRef = useRef(0);
  const [showSpinner, setShowSpinner] = useState(false);
  const [tapToStart, setTapToStart] = useState(false);
  const bufferExpandedRef = useRef(false);
  const lastStepRef = useRef(0);
  const [nativeHeight, setNativeHeight] = useState<number | null>(null);
  const [nativeSize, setNativeSize] = useState<{ w: number; h: number }>({ w: 0, h: 0 });
  const [viewportSize, setViewportSize] = useState<{ w: number; h: number }>({
    w: typeof window !== "undefined" ? window.innerWidth : 0,
    h: typeof window !== "undefined" ? window.innerHeight : 0,
  });
  const [videoFitMode, setVideoFitMode] = useState<VideoFitMode>(() => {
    try {
      const saved = localStorage.getItem("moviebox_video_fit_mode");
      if (saved === "auto" || saved === "fit" || saved === "fill") return saved;
    } catch {
      // ignore storage errors
    }
    return "auto";
  });
  const [detectedMargins, setDetectedMargins] = useState<FrameMargins | null>(null);
  const cropSamplesRef = useRef<FrameMargins[]>([]);
  const cropCanvasRef = useRef<HTMLCanvasElement | null>(null);

  const [activeSubtitleId, setActiveSubtitleId] = useState<string | null>(() => {
    const english = subtitles.find((s) => s.name.toLowerCase().includes("english"));
    return english?.id ?? subtitles[0]?.id ?? null;
  });

  const [thumbCues, setThumbCues] = useState<ThumbnailCue[]>([]);
  const [feedbackBadge, setFeedbackBadge] = useState<string | null>(null);
  const [upNextDismissed, setUpNextDismissed] = useState(false);
  const [upNextCountdown, setUpNextCountdown] = useState(5);
  const [playerError, setPlayerError] = useState<string | null>(null);
  const [fatalError, setFatalError] = useState<string | null>(null);

  const { styles, updateStyle, resetStyles } = useSubtitleStyles();

  // Keep latest mutable refs synced without invalidating timers/callbacks
  sessionIdRef.current = session.session_id;
  currentTimeRef.current = currentTime;
  durationRef.current = duration;
  volumeRef.current = volume;
  mutedRef.current = muted;
  playbackRateRef.current = playbackRate;
  initialTimeRef.current = effectiveResumeSecs;
  sessionOffsetRef.current = session.start_offset_secs;
  thumbCuesRef.current = thumbCues;

  const flashBadge = useCallback((msg: string) => {
    if (feedbackTimerRef.current !== null) {
      window.clearTimeout(feedbackTimerRef.current);
    }
    setFeedbackBadge(msg);
    feedbackTimerRef.current = window.setTimeout(() => {
      feedbackTimerRef.current = null;
      setFeedbackBadge((curr) => (curr === msg ? null : curr));
    }, 950);
  }, []);

  const revealHud = useCallback(() => {
    setHudVisible(true);
    if (idleTimerRef.current !== null) window.clearTimeout(idleTimerRef.current);
    idleTimerRef.current = window.setTimeout(() => {
      idleTimerRef.current = null;
      setHudVisible(false);
    }, 3000);
  }, []);

  const startPlayback = useCallback((video: HTMLVideoElement) => {
    void video.play().catch((err: unknown) => {
      if (err instanceof DOMException && err.name === "NotAllowedError") {
        setBuffering(false);
        setTapToStart(true);
      }
    });
  }, []);

  // Clear pending timers on unmount
  useEffect(() => {
    return () => {
      if (idleTimerRef.current !== null) {
        window.clearTimeout(idleTimerRef.current);
        idleTimerRef.current = null;
      }
      if (feedbackTimerRef.current !== null) {
        window.clearTimeout(feedbackTimerRef.current);
        feedbackTimerRef.current = null;
      }
      if (seekDebounceTimerRef.current !== null) {
        window.clearTimeout(seekDebounceTimerRef.current);
        seekDebounceTimerRef.current = null;
      }
    };
  }, []);

  // Measure bottom controls bar height dynamically so subtitles stay clear on short/wrapped screens.
  useEffect(() => {
    const el = bottomBarRef.current;
    if (!el) return;
    const measure = () => {
      const h = Math.ceil(el.getBoundingClientRect().height);
      if (h > 0) setBottomClearancePx(h + 10);
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  // Reset tried failover mirror set when switching episode/title
  useEffect(() => {
    triedReleaseKeysRef.current.clear();
    autoFailoverCountRef.current = 0;
  }, [subjectId, season, episode]);

  // Reset per-session URL/offset when session prop switches (and hard-reset playback state on new session_id)
  useEffect(() => {
    const isNewSession = prevSessionIdRef.current !== session.session_id;
    prevSessionIdRef.current = session.session_id;
    const nextResume = (session as PreparePlaySession).resume_position_secs ?? initialTimeRef.current;

    if (seekDebounceTimerRef.current !== null) {
      window.clearTimeout(seekDebounceTimerRef.current);
      seekDebounceTimerRef.current = null;
    }
    seekSeqRef.current += 1;
    awaitingNewFrameRef.current = false;
    setFreezeVisible(false);

    setPlayUrl(session.play_url);
    setStartOffset(session.start_offset_secs);
    setActiveGeneration((session as PreparePlaySession).generation ?? 1);
    setUpNextDismissed(false);
    setUpNextCountdown(5);
    upNextTriggeredRef.current = false;
    setPlayerError(null);
    setFatalError(null);
    setNativeHeight(null);
    setVariantTracks([]);
    setShakaAudioTracks([]);
    setShakaTextTracks([]);
    seekingTranscodeRef.current = false;
    setSeekingLabel(null);
    setTapToStart(false);
    userPickedSubRef.current = false;
    lastProgressRef.current = { time: nextResume, at: Date.now() };

    if (isNewSession) {
      setDuration(session.duration_secs ?? 0);
      setCurrentTime(nextResume);
      currentTimeRef.current = nextResume;
      setBufferedPct(0);
      setThumbCues([]);
      maxThumbTileCountRef.current = -1;
      maxThumbReadySpritesRef.current = -1;
      pendingSeekRef.current = null;
    } else if (session.duration_secs) {
      setDuration(session.duration_secs);
    }

    if (session.active_release_key) {
      triedReleaseKeysRef.current.add(session.active_release_key);
    }
    if (session.fallback_notice) {
      flashBadge(session.fallback_notice);
    }
  }, [session, flashBadge]);

  // Merge server subtitles with non-duplicate embedded Shaka text tracks,
  // rewriting generation-scoped embedded subtitle URLs after HLS seeks so subtitles never 404.
  const mergedSubtitles = useMemo(() => {
    const genPrefix = `/api/player/${session.session_id}/g${activeGeneration}/`;
    const rewritten: SubtitleOption[] = subtitles.map((s) => {
      if (!s.vtt_url.startsWith("/api/player/")) return s;
      const updated = s.vtt_url.replace(/\/api\/player\/[^/]+\/g\d+\/(sub_\d+\.vtt)$/, `${genPrefix}$1`);
      return updated === s.vtt_url ? s : { ...s, vtt_url: updated };
    });
    const items: SubtitleOption[] = [...rewritten];
    if (shakaTextTracks.length > 0) {
      const seenKeys = new Set(
        rewritten.map((s) => s.name.trim().toLowerCase()),
      );
      for (const tr of shakaTextTracks) {
        const langLabel =
          tr.label?.trim() ||
          (tr.language && tr.language !== "und" ? tr.language.toUpperCase() : "Captions");
        const norm = langLabel.toLowerCase();
        const duplicate =
          seenKeys.has(norm) ||
          rewritten.some(
            (s) =>
              tr.language &&
              tr.language !== "und" &&
              s.name.toLowerCase().includes(tr.language.toLowerCase()),
          );
        if (duplicate) continue;
        seenKeys.add(norm);
        items.push({
          id: `shaka-text-${tr.id}`,
          name: langLabel,
          format: tr.mimeType?.includes("vtt") ? "vtt" : "cc",
          vtt_url: "",
          ass_url: null,
        });
      }
    }
    return items;
  }, [subtitles, shakaTextTracks, session.session_id, activeGeneration]);

  // Auto-select English subtitle only once per session unless the user explicitly turned subtitles Off
  useEffect(() => {
    if (!userPickedSubRef.current && mergedSubtitles.length > 0) {
      setActiveSubtitleId((curr) => {
        if (curr && mergedSubtitles.some((s) => s.id === curr)) return curr;
        const english = mergedSubtitles.find((s) => s.name.toLowerCase().includes("english"));
        return english?.id ?? mergedSubtitles[0].id;
      });
    }
  }, [mergedSubtitles]);

  const activeSubtitle = useMemo(
    () => mergedSubtitles.find((s) => s.id === activeSubtitleId) ?? null,
    [mergedSubtitles, activeSubtitleId],
  );

  // Only pass file/URL-backed subtitles to SubtitleOverlay (embedded Shaka text tracks render natively).
  const overlaySubtitle = useMemo(() => {
    if (!activeSubtitle) return null;
    if (activeSubtitle.id.startsWith("shaka-text-")) return null;
    if (!activeSubtitle.vtt_url && !activeSubtitle.ass_url) return null;
    return activeSubtitle;
  }, [activeSubtitle]);

  // Load initial thumbnail sprites & subscribe specifically to this job's SSE stream with monotonic revisions.
  useEffect(() => {
    let cancelled = false;
    let activeVttController: AbortController | null = null;
    let vttSeq = 0;
    let lastSignature = "";
    maxThumbTileCountRef.current = -1;
    maxThumbReadySpritesRef.current = -1;

    const loadThumbVtt = async (url: string, tileCount?: number, readySprites?: number) => {
      if (activeVttController) {
        activeVttController.abort();
      }
      const controller = new AbortController();
      activeVttController = controller;
      const seq = ++vttSeq;

      try {
        const res = await fetch(apiUrl(url), {
          credentials: "include",
          cache: "no-store",
          signal: controller.signal,
        });
        if (!res.ok || cancelled || seq !== vttSeq) return;
        const txt = await res.text();
        if (cancelled || seq !== vttSeq) return;
        const incomingTileCount = tileCount ?? -1;
        const incomingReadySprites = readySprites ?? -1;
        if (
          incomingTileCount >= 0 &&
          maxThumbTileCountRef.current >= 0 &&
          incomingTileCount < maxThumbTileCountRef.current
        ) {
          return;
        }
        const parsed = parseThumbnailSpritesVtt(txt);
        if (incomingTileCount >= maxThumbTileCountRef.current) {
          maxThumbTileCountRef.current = incomingTileCount;
        }
        if (incomingReadySprites >= maxThumbReadySpritesRef.current) {
          maxThumbReadySpritesRef.current = incomingReadySprites;
        }
        setThumbCues((prev) => (parsed.length >= prev.length || prev.length === 0 ? parsed : prev));
      } catch {
        // ignore if aborted or not generated yet
      }
    };

    if (session.thumbnails_vtt_url) {
      void loadThumbVtt(session.thumbnails_vtt_url);
    } else {
      setThumbCues([]);
    }

    const unsub = session.thumb_job_id
      ? subscribeThumbJobEvents(session.thumb_job_id, (ev) => {
          if (ev.job_id !== session.thumb_job_id) return;
          if ((ev.status === "generating" || ev.status === "ready") && ev.vtt_url) {
            const tileCount = ev.tile_count ?? 0;
            const readySprites = ev.ready_sprites ?? 0;
            if (
              maxThumbTileCountRef.current >= 0 &&
              tileCount < maxThumbTileCountRef.current
            ) {
              return;
            }
            if (
              maxThumbTileCountRef.current === tileCount &&
              maxThumbReadySpritesRef.current >= 0 &&
              readySprites < maxThumbReadySpritesRef.current
            ) {
              return;
            }
            const signature = `${ev.status}|${ev.vtt_url}|${readySprites}|${tileCount}`;
            if (signature === lastSignature) return;
            lastSignature = signature;
            void loadThumbVtt(ev.vtt_url, tileCount, readySprites);
          }
        })
      : () => undefined;

    return () => {
      cancelled = true;
      vttSeq += 1;
      if (activeVttController) activeVttController.abort();
      unsub();
    };
  }, [session.thumb_job_id, session.thumbnails_vtt_url]);

  // Serialize Shaka destroy() -> attach() -> load() lifecycle so overlapping source switches never conflict.
  useEffect(() => {
    const video = videoRef.current;
    if (!video) return;

    let mounted = true;
    const myGen = ++mountGenRef.current;
    let localPlayer: shaka.Player | null = null;
    let cleanupListeners: (() => void) | null = null;

    if (!shakaPolyfillsInstalled) {
      shaka.polyfill.installAll();
      shakaPolyfillsInstalled = true;
    }

    const applyMediaPrefs = () => {
      video.volume = volumeRef.current;
      video.muted = mutedRef.current;
      video.playbackRate = playbackRateRef.current;
    };

    const syncTracks = (player: shaka.Player) => {
      if (!mounted || myGen !== mountGenRef.current) return;
      setShakaAudioTracks(player.getAudioTracks());
      setVariantTracks(player.getVariantTracks());
      setShakaTextTracks(player.getTextTracks());
    };

    const seekTarget =
      session.mode === "shaka" && initialTimeRef.current > 1 && sessionOffsetRef.current === 0
        ? initialTimeRef.current
        : null;

    const loadDirectFallback = (targetUrl: string) => {
      if (!mounted || myGen !== mountGenRef.current) return;
      pendingSeekRef.current = seekTarget;
      video.src = targetUrl;
      video.load();
      applyMediaPrefs();
      startPlayback(video);
    };

    const isPlainProgressive =
      !session.play_url.includes(".m3u8") &&
      !session.play_url.includes(".mpd") &&
      session.mode === "shaka";

    const run = async () => {
      await previousDestroyRef.current.catch(() => undefined);
      if (!mounted || myGen !== mountGenRef.current) return null;

      if (!shaka.Player.isBrowserSupported() || isPlainProgressive) {
        loadDirectFallback(apiUrl(session.play_url));
        return null;
      }

      const player = new shaka.Player();
      localPlayer = player;
      shakaRef.current = player;

      const isGeneratedHls = session.mode === "hls_transcode";
      // fMP4 timestamps already align all generated renditions. Appending by
      // arrival order can move replacement audio past the retained video.
      if (isGeneratedHls) player.configure({ manifest: { hls: { sequenceMode: false } } });
      player.configure({
        streaming: isGeneratedHls
          ? {
              bufferingGoal: 6,
              rebufferingGoal: 0.5,
              bufferBehind: 60,
              segmentPrefetchLimit: 2,
              retryParameters: { maxAttempts: 4, baseDelay: 250, backoffFactor: 1.6 },
            }
          : {
              bufferingGoal: 6,
              rebufferingGoal: 0.5,
              bufferBehind: 45,
              segmentPrefetchLimit: 3,
              retryParameters: { maxAttempts: 4, baseDelay: 500, backoffFactor: 1.8 },
            },
        abr: {
          enabled: true,
          defaultBandwidthEstimate: 350_000,
          useNetworkInformation: false,
          advanced: { fastHalfLife: 1.5, slowHalfLife: 3 },
          clearBufferSwitch: isGeneratedHls,
          safeMarginSwitch: 4,
          restrictions: { maxHeight: initialAbrMaxHeight },
          switchInterval: 2,
          bandwidthUpgradeTarget: 0.72,
          bandwidthDowngradeTarget: 0.9,
        },
      });

      // Mark segments served from the Service Worker cache so ABR bandwidth estimates stay accurate.
      player.getNetworkingEngine()?.registerRequestFilter((_type, request) => {
        const expectedPrefix = API_BASE || window.location.origin;
        if (
          request.uris?.some(
            (u) => u.includes("/api/") && (u.startsWith(expectedPrefix) || u.startsWith("/")),
          )
        ) {
          request.allowCrossSiteCredentials = true;
        }
      });

      player.getNetworkingEngine()?.registerResponseFilter((_type, response) => {
        if (!response?.headers) return;
        const cacheHeader = Object.entries(response.headers).find(
          ([key]) => key.toLowerCase() === "x-shaka-from-cache",
        );
        if (cacheHeader && String(cacheHeader[1]).toLowerCase() === "true") {
          response.fromCache = true;
        }
      });

      const onTracksChanged = () => syncTracks(player);
      const onError = (ev: Event) => {
        const errDetail = (ev as CustomEvent<ShakaErrorDetail>).detail;
        const severity = errDetail?.severity;
        const code = errDetail?.code;
        // Ignore superseded generation loads (LOAD_INTERRUPTED = 7000) and active HLS seek restarts.
        if (code === 7000 || seekingTranscodeRef.current) return;
        // Only fall back to native playback on fatal Shaka errors (severity === 2 / CRITICAL).
        if (mounted && myGen === mountGenRef.current && severity === 2) {
          setPlayerError(
            errDetail?.message ??
              (code !== undefined ? `Shaka error ${code}` : "Playback error"),
          );
          loadDirectFallback(apiUrl(playUrlRef.current));
        }
      };

      player.addEventListener("trackschanged", onTracksChanged);
      player.addEventListener("variantchanged", onTracksChanged);
      player.addEventListener("adaptation", onTracksChanged);
      player.addEventListener("error", onError);

      cleanupListeners = () => {
        player.removeEventListener("trackschanged", onTracksChanged);
        player.removeEventListener("variantchanged", onTracksChanged);
        player.removeEventListener("adaptation", onTracksChanged);
        player.removeEventListener("error", onError);
      };

      try {
        await player.attach(video);
        if (!mounted || myGen !== mountGenRef.current) return null;
        return player;
      } catch {
        if (mounted && myGen === mountGenRef.current) {
          loadDirectFallback(apiUrl(session.play_url));
        }
        return null;
      }
    };

    shakaAttachPromiseRef.current = run();

    return () => {
      mounted = false;
      mountGenRef.current += 1;
      cleanupListeners?.();
      cleanupListeners = null;
      if (localPlayer) {
        const playerToDestroy = localPlayer;
        localPlayer = null;
        if (shakaRef.current === playerToDestroy) {
          shakaRef.current = null;
        }
        previousDestroyRef.current = playerToDestroy.destroy().catch(() => undefined);
      } else if (isPlainProgressive) {
        video.pause();
        video.removeAttribute("src");
        video.load();
      }
    };
  }, [session.session_id, session.mode, startPlayback]);

  // Effect 2: Load each generation URL onto the EXISTING attached Shaka instance (no teardown/reattach).
  useEffect(() => {
    const video = videoRef.current;
    if (!video) return;
    const isPlainProgressive =
      !playUrl.includes(".m3u8") && !playUrl.includes(".mpd") && session.mode === "shaka";
    if (isPlainProgressive) return;

    let cancelled = false;
    const myLoadGen = ++loadGenRef.current;
    const seekTarget =
      session.mode === "shaka" && initialTimeRef.current > 1 && sessionOffsetRef.current === 0
        ? initialTimeRef.current
        : null;

    const loadEpoch = seekSeqRef.current;
    const completeFreezeReveal = () => {
      if (cancelled || myLoadGen !== loadGenRef.current || loadEpoch !== seekSeqRef.current) return;
      awaitingNewFrameRef.current = false;
      seekingTranscodeRef.current = false;
      setFreezeVisible(false);
      setSeekingLabel(null);
      setBuffering(false);
    };

    const scheduleFirstFrameReveal = () => {
      if (!awaitingNewFrameRef.current) return;
      const vidWithRvfc = video as HTMLVideoElement & {
        requestVideoFrameCallback?: (cb: () => void) => number;
        cancelVideoFrameCallback?: (handle: number) => void;
      };
      if (typeof vidWithRvfc.requestVideoFrameCallback === "function") {
        if (frameCallbackIdRef.current !== null && vidWithRvfc.cancelVideoFrameCallback) {
          vidWithRvfc.cancelVideoFrameCallback(frameCallbackIdRef.current);
        }
        frameCallbackIdRef.current = vidWithRvfc.requestVideoFrameCallback(() => {
          frameCallbackIdRef.current = null;
          completeFreezeReveal();
        });
      } else {
        completeFreezeReveal();
      }
    };

    const loadIntoPlayer = async () => {
      const player = await shakaAttachPromiseRef.current;
      if (cancelled || myLoadGen !== loadGenRef.current) return;
      if (!player) {
        // iPhone Safari without MediaSource uses native HLS for every generation.
        if (awaitingNewFrameRef.current) {
          video.src = apiUrl(playUrl);
          video.load();
          if (wasPlayingBeforeSeekRef.current) startPlayback(video);
          scheduleFirstFrameReveal();
          window.setTimeout(completeFreezeReveal, 1500);
        }
        return;
      }

      const applyMediaPrefs = () => {
        video.volume = volumeRef.current;
        video.muted = mutedRef.current;
        video.playbackRate = playbackRateRef.current;
      };

      const syncTracks = () => {
        if (cancelled || myLoadGen !== loadGenRef.current) return;
        setShakaAudioTracks(player.getAudioTracks());
        setVariantTracks(player.getVariantTracks());
        setShakaTextTracks(player.getTextTracks());
      };

      try {
        // Explicitly pass 0 for hls_transcode so Shaka starts at segment 0 instead of an EVENT live edge.
        const resolvedPlayUrl = apiUrl(playUrl);
        const loadStartTime = session.mode === "hls_transcode" ? (pendingSeekRef.current ?? 0) : (seekTarget ?? undefined);
        const mimeType = resolvedPlayUrl.includes(".m3u8") ? "application/vnd.apple.mpegurl" : undefined;
        bufferExpandedRef.current = false;
        lastStepRef.current = 0;
        ceilingRef.current = Number.isFinite(initialAbrMaxHeight) ? initialAbrMaxHeight : 2160;
        stableSinceRef.current = 0;
        player.configure({
          preferredAudioLanguage: preferredAudioLangRef.current ?? "",
          abr: { restrictions: { maxHeight: initialAbrMaxHeight } },
          streaming: { bufferingGoal: 6, rebufferingGoal: 0.5 },
        });
        await player.load(resolvedPlayUrl, loadStartTime, mimeType);
        if (cancelled || myLoadGen !== loadGenRef.current || loadEpoch !== seekSeqRef.current) return;

        pendingSeekRef.current = null;
        applyMediaPrefs();

        // Re-apply preferred composite audio track identity (fallback to language match).
        if (preferredAudioIdRef.current || preferredAudioLangRef.current) {
          const tracks = player.getAudioTracks();
          const exactMatch = preferredAudioIdRef.current
            ? tracks.find((t) => getAudioTrackKey(t) === preferredAudioIdRef.current)
            : undefined;
          const langMatch =
            !exactMatch && preferredAudioLangRef.current
              ? tracks.find(
                  (t) =>
                    t.language === preferredAudioLangRef.current ||
                    t.label === preferredAudioLangRef.current,
                )
              : undefined;
          const targetTrack = exactMatch ?? langMatch;
          if (targetTrack && !targetTrack.active) {
            player.selectAudioTrack(targetTrack);
          }
        }

        syncTracks();
        if (wasPlayingBeforeSeekRef.current) {
          startPlayback(video);
        }
        if (awaitingNewFrameRef.current) {
          if (wasPlayingBeforeSeekRef.current) {
            scheduleFirstFrameReveal();
            window.setTimeout(completeFreezeReveal, 1200);
          } else {
            window.setTimeout(completeFreezeReveal, 250);
          }
        }
      } catch (err) {
        if (cancelled || myLoadGen !== loadGenRef.current || loadEpoch !== seekSeqRef.current) return;
        const code = (err as { code?: number })?.code;
        if (code === 7000) return;
        completeFreezeReveal();
        video.src = apiUrl(playUrl);
        video.load();
        applyMediaPrefs();
        if (wasPlayingBeforeSeekRef.current) {
          startPlayback(video);
        }
      }
    };

    void loadIntoPlayer();

    return () => {
      cancelled = true;
      const vidWithRvfc = video as HTMLVideoElement & {
        cancelVideoFrameCallback?: (handle: number) => void;
      };
      if (frameCallbackIdRef.current !== null && vidWithRvfc.cancelVideoFrameCallback) {
        vidWithRvfc.cancelVideoFrameCallback(frameCallbackIdRef.current);
        frameCallbackIdRef.current = null;
      }
    };
  }, [playUrl, session.mode, session.session_id, startPlayback]);

  useEffect(() => {
    if (!buffering) {
      setShowSpinner(false);
      return;
    }
    const timer = window.setTimeout(() => setShowSpinner(true), 350);
    return () => window.clearTimeout(timer);
  }, [buffering]);

  useEffect(() => {
    const video = videoRef.current;
    const onFs = () => setIsFullscreen(Boolean(document.fullscreenElement));
    const onNativeStart = () => setIsFullscreen(true);
    const onNativeEnd = () => setIsFullscreen(false);
    document.addEventListener("fullscreenchange", onFs);
    video?.addEventListener("webkitbeginfullscreen", onNativeStart);
    video?.addEventListener("webkitendfullscreen", onNativeEnd);
    return () => {
      document.removeEventListener("fullscreenchange", onFs);
      video?.removeEventListener("webkitbeginfullscreen", onNativeStart);
      video?.removeEventListener("webkitendfullscreen", onNativeEnd);
    };
  }, []);

  const persistProgress = useCallback(
    (forceCompleted = false) => {
      if (!subjectId) return;
      const absTime = Math.round(currentTimeRef.current);
      const dur = durationRef.current > 0 ? Math.round(durationRef.current) : null;
      if (!forceCompleted && absTime < 5) return;
      api
        .updateProgress({
          provider,
          subject_id: subjectId,
          title,
          cover_url: coverUrl,
          is_series: isSeries,
          release_year: releaseYear,
          season,
          episode,
          progress_seconds: absTime,
          duration_seconds: dur,
          completed: forceCompleted || (dur !== null && absTime >= dur * 0.9),
        })
        .catch(() => undefined);
    },
    [subjectId, provider, title, coverUrl, isSeries, releaseYear, season, episode],
  );

  useEffect(() => {
    const timer = window.setInterval(() => {
      if (playing) persistProgress(false);
    }, 10000);
    return () => {
      window.clearInterval(timer);
    };
  }, [playing, persistProgress]);

  useEffect(() => {
    return () => {
      persistProgress(false);
    };
  }, [persistProgress]);

  const togglePlay = useCallback(() => {
    const v = videoRef.current;
    if (!v) return;
    if (v.paused) {
      v.play().catch(() => undefined);
      flashBadge("Play");
    } else {
      v.pause();
      persistProgress(false);
      flashBadge("Paused");
    }
    revealHud();
  }, [flashBadge, persistProgress, revealHud]);

  const triggerMirrorFailover = useCallback(
    (reason: string): boolean => {
      if (switchingStream || seekingTranscodeRef.current) return false;
      if (activeReleaseKey) {
        triedReleaseKeysRef.current.add(activeReleaseKey);
      }
      const nextAlt =
        autoFailoverCountRef.current < 2
          ? streams.find(
              (s) =>
                !s.is_preview_sample &&
                s.release_key !== activeReleaseKey &&
                !triedReleaseKeysRef.current.has(s.release_key),
            )
          : undefined;
      if (nextAlt && onSelectStream) {
        autoFailoverCountRef.current += 1;
        triedReleaseKeysRef.current.add(nextAlt.release_key);
        flashBadge(`Switching mirror: ${nextAlt.source_label}`);
        onSelectStream(nextAlt, currentTimeRef.current);
        return true;
      }
      setFatalError(reason);
      return false;
    },
    [activeReleaseKey, flashBadge, onSelectStream, streams, switchingStream],
  );

  // Bounded 20s no-progress stall watchdog while expecting playback.
  useEffect(() => {
    if (!playing || !buffering || fatalError || switchingStream) return;
    lastProgressRef.current.at = Date.now();
    const timer = window.setInterval(() => {
      if (seekingTranscodeRef.current || switchingStream || fatalError) {
        lastProgressRef.current.at = Date.now();
        return;
      }
      if (Date.now() - lastProgressRef.current.at >= STALL_WATCHDOG_MS) {
        window.clearInterval(timer);
        setBuffering(false);
        triggerMirrorFailover("Playback stalled waiting for upstream stream.");
      }
    }, 1000);
    return () => window.clearInterval(timer);
  }, [playing, buffering, fatalError, switchingStream, triggerMirrorFailover]);

  const handleSeek = useCallback(
    (targetSecs: number) => {
      const v = videoRef.current;
      if (!v) return;
      const seq = ++seekSeqRef.current;
      if (seekDebounceTimerRef.current !== null) {
        window.clearTimeout(seekDebounceTimerRef.current);
        seekDebounceTimerRef.current = null;
      }

      const clamped = Math.max(0, duration > 0 ? Math.min(targetSecs, duration) : targetSecs);
      revealHud();

      if (session.mode === "hls_transcode") {
        const activeSessionId = session.session_id;
        const relative = clamped - startOffset;
        let inBrowserBuffer = false;
        if (relative >= 0) {
          for (let i = 0; i < v.buffered.length; i++) {
            if (relative >= v.buffered.start(i) - 0.5 && relative <= v.buffered.end(i) - 0.5) {
              inBrowserBuffer = true;
              break;
            }
          }
        }
        if (!seekingTranscodeRef.current && (inBrowserBuffer ||
            (relative >= 0 && bufferedAhead(v.seekable, relative) > 1.5))) {
          setSeekingLabel(null);
          v.currentTime = relative;
          setCurrentTime(clamped);
          return;
        }

        // Optimistic seek indicator + coalesce rapid keyboard/click seeks (150ms) before spawning FFmpeg.
        setSeekingLabel(`Seeking to ${formatTime(clamped)}...`);
        setCurrentTime(clamped);

        // A newer epoch interrupts the older FFmpeg readiness wait on the server.
        // Ignore its eventual response and retain the original play/pause intent.
        const commitRemoteSeek = async () => {
          const stale = () => seq !== seekSeqRef.current || sessionIdRef.current !== activeSessionId;
          if (stale()) return;
          if (!seekingTranscodeRef.current) wasPlayingBeforeSeekRef.current = !v.paused;
          seekingTranscodeRef.current = true;
          setBuffering(true);
          setPlayerError(null);

          // Freeze the current video frame above <video> to avoid a black flash during MediaSource swap.
          const canvas = freezeCanvasRef.current;
          if (canvas && v.readyState >= 2 && v.videoWidth > 0) {
            try {
              const w = Math.min(v.videoWidth, 1280);
              const h = Math.round((w * v.videoHeight) / v.videoWidth);
              canvas.width = w;
              canvas.height = h;
              canvas.getContext("2d")?.drawImage(v, 0, 0, w, h);
              setFreezeVisible(true);
            } catch {
              setFreezeVisible(false);
            }
          }
          v.pause();

          let switchedGeneration = false;
          try {
            const res = await api.seekTranscode(activeSessionId, clamped, seq);
            if (stale()) return;
            const relativeTarget = res.target_relative_secs ?? 0;
            const absoluteTarget = res.start_offset_secs + relativeTarget;
            setCurrentTime(absoluteTarget);
            currentTimeRef.current = absoluteTarget;
            lastProgressRef.current = { time: relativeTarget, at: Date.now() };
            if (res.action === "local" && res.generation === activeGeneration &&
                !awaitingNewFrameRef.current && bufferedAhead(v.seekable, relativeTarget) > 0) {
              v.currentTime = relativeTarget;
              return;
            }
            pendingSeekRef.current = relativeTarget;
            awaitingNewFrameRef.current = true;
            switchedGeneration = true;
            setActiveGeneration(res.generation ?? activeGeneration);
            setStartOffset(res.start_offset_secs);
            setBufferedPct(0);
            // A local result can be ahead of our last EVENT playlist refresh.
            // Reload that generation at the target instead of seeking past its edge.
            setPlayUrl(`${res.master_url}${res.master_url.includes("?") ? "&" : "?"}epoch=${seq}`);
          } catch (err) {
            if (!stale()) {
              const msg = err instanceof Error ? err.message : "Seek timed out";
              if (!msg.toLowerCase().includes("superseded")) {
                flashBadge(`Seek failed: ${msg}`);
              }
            }
          } finally {
            if (!stale() && !switchedGeneration) {
              if (wasPlayingBeforeSeekRef.current && v.paused) void v.play().catch(() => undefined);
              awaitingNewFrameRef.current = false;
              seekingTranscodeRef.current = false;
              setFreezeVisible(false);
              setSeekingLabel(null);
              setBuffering(false);
            }
          }
        };

        seekDebounceTimerRef.current = window.setTimeout(() => {
          seekDebounceTimerRef.current = null;
          void commitRemoteSeek();
        }, 150);
        return;
      }

      v.currentTime = clamped;
      setCurrentTime(clamped);
    },
    [duration, flashBadge, revealHud, session.mode, session.session_id, startOffset, activeGeneration],
  );

  const skipBy = useCallback(
    (delta: number) => {
      handleSeek(currentTime + delta);
      flashBadge(delta > 0 ? `+${delta}s` : `${delta}s`);
    },
    [currentTime, flashBadge, handleSeek],
  );

  const toggleMute = useCallback(() => {
    const v = videoRef.current;
    if (!v) return;
    v.muted = !v.muted;
    setMuted(v.muted);
    flashBadge(v.muted ? "Muted" : "Unmuted");
  }, [flashBadge]);

  const cycleVideoFitMode = useCallback(() => {
    setVideoFitMode((prev) => {
      const next = nextVideoFitMode(prev);
      try {
        localStorage.setItem("moviebox_video_fit_mode", next);
      } catch {
        // ignore storage errors
      }
      flashBadge(
        next === "auto"
          ? "Smart Fit"
          : next === "fill"
            ? "Fill Screen"
            : "Original Fit",
      );
      return next;
    });
  }, [flashBadge]);

  // Track player viewport dimensions for exact windowbox Smart Fit & Fill scaling.
  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;
    const syncSize = () => {
      setViewportSize({
        w: el.clientWidth || window.innerWidth,
        h: el.clientHeight || window.innerHeight,
      });
    };
    syncSize();
    const ro = typeof ResizeObserver !== "undefined" ? new ResizeObserver(syncSize) : null;
    ro?.observe(el);
    window.addEventListener("resize", syncSize);
    document.addEventListener("fullscreenchange", syncSize);
    return () => {
      ro?.disconnect();
      window.removeEventListener("resize", syncSize);
      document.removeEventListener("fullscreenchange", syncSize);
    };
  }, []);

  // Reset baked-in black bar detection when switching video source/episode.
  useEffect(() => {
    cropSamplesRef.current = [];
    setDetectedMargins(null);
  }, [session.session_id]);

  // Sample bright frames on a tiny offscreen canvas to detect baked-in letterbox/pillarbox bars.
  useEffect(() => {
    if (videoFitMode === "fit" || !playing) return;
    if (detectedMargins && cropSamplesRef.current.length >= 2) return;
    const sample = () => {
      const v = videoRef.current;
      if (!v || v.readyState < 2 || v.videoWidth < 64 || v.videoHeight < 64) return;
      if (cropSamplesRef.current.length >= 3) return;
      try {
        let canvas = cropCanvasRef.current;
        if (!canvas) {
          canvas = document.createElement("canvas");
          canvas.width = 160;
          canvas.height = 90;
          cropCanvasRef.current = canvas;
        }
        const ctx = canvas.getContext("2d", { willReadFrequently: true });
        if (!ctx) return;
        ctx.drawImage(v, 0, 0, 160, 90);
        const img = ctx.getImageData(0, 0, 160, 90);
        const m = detectFrameMargins(img.data, 160, 90);
        if (!m) return;
        const nextSamples = [...cropSamplesRef.current, m];
        cropSamplesRef.current = nextSamples;
        if (nextSamples.length >= 2) {
          // Use the minimum detected bar across agreed bright frames so dark edges never over-crop.
          const agreedTop = Math.min(...nextSamples.map((s) => s.top));
          const agreedBottom = Math.min(...nextSamples.map((s) => s.bottom));
          const agreedLeft = Math.min(...nextSamples.map((s) => s.left));
          const agreedRight = Math.min(...nextSamples.map((s) => s.right));
          const topSpread = Math.max(...nextSamples.map((s) => s.top)) - agreedTop;
          const leftSpread = Math.max(...nextSamples.map((s) => s.left)) - agreedLeft;
          if (topSpread <= 0.04 && leftSpread <= 0.04) {
            setDetectedMargins({
              top: agreedTop,
              bottom: agreedBottom,
              left: agreedLeft,
              right: agreedRight,
              meanLuma: m.meanLuma,
            });
          } else if (nextSamples.length >= 3) {
            cropSamplesRef.current = [m];
          }
        }
      } catch {
        // Ignore CORS-tainted canvas frames; Fill mode still works via video dimensions.
      }
    };
    const timer = window.setInterval(sample, 1800);
    const first = window.setTimeout(sample, 600);
    return () => {
      window.clearInterval(timer);
      window.clearTimeout(first);
    };
  }, [detectedMargins, playing, videoFitMode]);

  const videoTransformScale = useMemo(
    () =>
      computeVideoScale(
        viewportSize.w,
        viewportSize.h,
        nativeSize.w,
        nativeSize.h,
        detectedMargins,
        videoFitMode,
      ),
    [detectedMargins, nativeSize.h, nativeSize.w, videoFitMode, viewportSize.h, viewportSize.w],
  );

  const toggleFullscreen = useCallback(() => {
    const el = containerRef.current;
    if (!el) return;
    if (document.fullscreenElement) {
      document.exitFullscreen().catch(() => undefined);
    } else {
      const video = videoRef.current as (HTMLVideoElement & { webkitEnterFullscreen?: () => void }) | null;
      const nativeFullscreen = () => {
        if (video?.webkitEnterFullscreen) video.webkitEnterFullscreen();
        else flashBadge("Fullscreen is unavailable in this browser");
      };
      if (el.requestFullscreen && document.fullscreenEnabled) {
        void el.requestFullscreen().catch(nativeFullscreen);
      } else nativeFullscreen();
    }
  }, [flashBadge]);

  // Up Next auto-play countdown trigger near end of episode
  const nearEnd = Boolean(
    isSeries &&
      nextEpisode &&
      duration > 30 &&
      duration - currentTime <= 15 &&
      !upNextDismissed,
  );

  // Pause Up Next countdown while paused or buffering, and trigger episode switch outside state updater.
  useEffect(() => {
    if (!nearEnd || !nextEpisode || !onSwitchEpisode) {
      setUpNextCountdown(5);
      upNextTriggeredRef.current = false;
      return;
    }
    if (!playing || buffering) {
      return;
    }
    const iv = window.setInterval(() => {
      setUpNextCountdown((prev) => (prev <= 1 ? 0 : prev - 1));
    }, 1000);
    return () => window.clearInterval(iv);
  }, [nearEnd, nextEpisode, onSwitchEpisode, playing, buffering]);

  useEffect(() => {
    if (!nearEnd || !nextEpisode || !onSwitchEpisode || !playing || buffering) return;
    if (upNextCountdown > 0 || upNextTriggeredRef.current) return;
    upNextTriggeredRef.current = true;
    persistProgress(true);
    onSwitchEpisode(nextEpisode);
  }, [upNextCountdown, nearEnd, nextEpisode, onSwitchEpisode, persistProgress, playing, buffering]);

  // Global keyboard shortcuts (Netflix + pro player feel)
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      if (target && ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName)) return;

      switch (e.key) {
        case " ":
        case "k":
        case "K":
          e.preventDefault();
          togglePlay();
          break;
        case "ArrowLeft":
        case "j":
        case "J":
          e.preventDefault();
          skipBy(-10);
          break;
        case "ArrowRight":
        case "l":
        case "L":
          e.preventDefault();
          skipBy(10);
          break;
        case "ArrowUp":
          e.preventDefault();
          if (videoRef.current) {
            const nv = Math.min(1, videoRef.current.volume + 0.1);
            videoRef.current.volume = nv;
            setVolume(nv);
            flashBadge(`Vol ${Math.round(nv * 100)}%`);
          }
          break;
        case "ArrowDown":
          e.preventDefault();
          if (videoRef.current) {
            const nv = Math.max(0, videoRef.current.volume - 0.1);
            videoRef.current.volume = nv;
            setVolume(nv);
            flashBadge(`Vol ${Math.round(nv * 100)}%`);
          }
          break;
        case "m":
        case "M":
          e.preventDefault();
          toggleMute();
          break;
        case "f":
        case "F":
          e.preventDefault();
          toggleFullscreen();
          break;
        case "c":
        case "C":
          e.preventDefault();
          setAudioMenuOpen((p) => !p);
          setSpeedMenuOpen(false);
          setQualityMenuOpen(false);
          revealHud();
          break;
        case "[":
          e.preventDefault();
          {
            const next = Number((styles.syncOffsetSecs - 0.5).toFixed(2));
            updateStyle("syncOffsetSecs", next);
            flashBadge(`Sub Offset ${next >= 0 ? `+${next}s` : `${next}s`}`);
          }
          break;
        case "]":
          e.preventDefault();
          {
            const next = Number((styles.syncOffsetSecs + 0.5).toFixed(2));
            updateStyle("syncOffsetSecs", next);
            flashBadge(`Sub Offset ${next >= 0 ? `+${next}s` : `${next}s`}`);
          }
          break;
        case "N":
          if (e.shiftKey && nextEpisode && onSwitchEpisode) {
            e.preventDefault();
            onSwitchEpisode(nextEpisode);
          }
          break;
        case "P":
          if (e.shiftKey && prevEpisode && onSwitchEpisode) {
            e.preventDefault();
            onSwitchEpisode(prevEpisode);
          }
          break;
        case "Escape":
          setAudioMenuOpen(false);
          setSpeedMenuOpen(false);
          setQualityMenuOpen(false);
          break;
      }
    };

    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    flashBadge,
    nextEpisode,
    onSwitchEpisode,
    prevEpisode,
    revealHud,
    skipBy,
    styles.syncOffsetSecs,
    toggleFullscreen,
    toggleMute,
    togglePlay,
    updateStyle,
  ]);

  // Unified Audio Options merging Shaka manifest tracks + backend ffprobe audio + MovieBox dubs
  const unifiedAudioOptions: UnifiedAudioOption[] = useMemo(() => {
    const items: UnifiedAudioOption[] = [];
    if (shakaAudioTracks.length > 0) {
      shakaAudioTracks.forEach((tr, idx) => {
        const sourceIndex = tr.label?.match(/^audio_(\d+)$/i)?.[1];
        const probeMatch = session.audio_tracks[sourceIndex === undefined ? idx : Number(sourceIndex)];
        const rawLabel = tr.label && !/^audio_\d+$/i.test(tr.label) ? tr.label : "";
        const label =
          rawLabel ||
          probeMatch?.title ||
          (tr.language && tr.language !== "und" ? tr.language.toUpperCase() : "") ||
          `Track ${idx + 1}`;
        items.push({
          id: `shaka-${idx}-${tr.language}`,
          trackKey: getAudioTrackKey(tr),
          trackIndex: idx,
          label,
          sublabel: probeMatch?.language?.toUpperCase(),
          active: tr.active,
          kind: "shaka",
        });
      });
    } else if (session.audio_tracks.length > 0) {
      session.audio_tracks.forEach((a, idx) => {
        items.push({
          id: `probe-${a.index}`,
          label: a.title || a.language.toUpperCase(),
          sublabel: a.codec,
          active: idx === 0,
          kind: "shaka",
        });
      });
    }

    if (dubOptions.length > 1) {
      dubOptions.forEach((d) => {
        items.push({
          id: `dub-${d.subject_id}`,
          label: `${d.label} (Provider Dub)`,
          sublabel: d.language,
          active: d.subject_id === activeDubSubjectId,
          kind: "dub",
        });
      });
    }
    return items;
  }, [shakaAudioTracks, session.audio_tracks, dubOptions, activeDubSubjectId]);

  const uniqueHeights = useMemo(() => {
    const hs = new Set<number>();
    variantTracks.forEach((t) => {
      if (t.height) hs.add(t.height);
    });
    return Array.from(hs).sort((a, b) => b - a);
  }, [variantTracks]);

  const activeVariantHeight = useMemo(
    () => variantTracks.find((t) => t.active)?.height ?? null,
    [variantTracks],
  );

  const playingTierHeight = useMemo(() => {
    const raw = nativeHeight ?? activeVariantHeight;
    return raw ? getDisplayTierHeight(raw, variantTracks) : null;
  }, [nativeHeight, activeVariantHeight, variantTracks]);

  const qualityButtonLabel = useMemo(() => {
    if (sessionQualityMode === "original" && session.mode === "hls_transcode") {
      const tier = sessionSourceHeight ?? playingTierHeight;
      if (tier && tier >= 2160) return "4K";
      return tier ? `${tier}p` : "Original";
    }
    if (uniqueHeights.length > 1) {
      if (selectedHeight) {
        const tier = getDisplayTierHeight(selectedHeight, variantTracks);
        return tier >= 2160 ? "≤ 4K" : `≤ ${tier}p`;
      }
      if (playingTierHeight) {
        return playingTierHeight >= 2160 ? "Auto · 4K" : `Auto · ${playingTierHeight}p`;
      }
      return "Auto";
    }
    if (playingTierHeight) {
      return playingTierHeight >= 2160 ? "4K" : `${playingTierHeight}p`;
    }
    return "Quality";
  }, [
    playingTierHeight,
    selectedHeight,
    session.mode,
    sessionQualityMode,
    sessionSourceHeight,
    uniqueHeights.length,
    variantTracks,
  ]);

  useEffect(() => {
    const video = videoRef.current;
    const player = shakaRef.current;
    if (!video || !player || !uniqueHeights.length) return;
    const update = () => {
      if (player !== shakaRef.current || seekingTranscodeRef.current) return;
      const ahead = bufferedAhead(video.buffered, video.currentTime) / Math.max(0.1, video.playbackRate);
      const now = performance.now();
      const stable = stableSinceRef.current ? (now - stableSinceRef.current) / 1000 : 0;
      const cap = nextCeiling(uniqueHeights, ceilingRef.current, selectedHeight, ahead, stable);
      // Keep the opening queue short so low-resolution frames do not delay
      // the first upgrade, then aggressively buffer 30-40s ahead and require
      // a 2.5s cushion after any rebuffer to prevent stop-and-play oscillation.
      if (stable >= 1.5 && !bufferExpandedRef.current) {
        bufferExpandedRef.current = true;
        player.configure({ streaming: { bufferingGoal: 40, rebufferingGoal: 2.5 } });
      }
      if (cap === ceilingRef.current || (cap > ceilingRef.current && now - lastStepRef.current < 1200)) return;
      ceilingRef.current = cap;
      lastStepRef.current = now;
      player.configure({ abr: { restrictions: { maxHeight: cap } } });
      // Apply a new cap immediately when safe. Keep the active language
      // and a few seconds of playable frames while the next segments arrive.
      const tracks = player.getVariantTracks();
      const current = tracks.find(t => t.active);
      if (!current?.height || current.height === cap) return;
      const target = tracks.find(t => t.height === cap && t.audioId === current.audioId &&
        t.language === current.language);
      if (!target) return;
      const canUpgrade = target.bandwidth > 0 &&
        target.bandwidth * video.playbackRate <= player.getStats().estimatedBandwidth * 0.72;
      if (current.height > cap || canUpgrade) {
        player.configure({ abr: { enabled: false } });
        try {
          player.selectVariantTrack(target, ahead > 4, 3);
        } finally {
          player.configure({ abr: { enabled: true } });
        }
      }
    };
    update();
    const timer = window.setInterval(update, 500);
    return () => window.clearInterval(timer);
  }, [uniqueHeights, selectedHeight, playUrl]);

  const selectQuality = (height: number | null) => {
    setSelectedHeight(height);
    setQualityMenuOpen(false);
  };

  const handleSelectAudio = (opt: UnifiedAudioOption) => {
    if (opt.kind === "dub") {
      const dubId = opt.id.replace(/^dub-/, "");
      onSelectDubSubject?.(dubId, currentTime);
      setAudioMenuOpen(false);
      return;
    }
    const player = shakaRef.current;
    if (!player) return;
    const matchIdx = opt.trackIndex ?? Number(opt.id.split("-")[1]);
    const track = shakaAudioTracks[matchIdx];
    if (track) {
      preferredAudioIdRef.current = getAudioTrackKey(track);
      preferredAudioLangRef.current = track.language || track.label || null;
      if (!track.active) player.selectAudioTrack(track, 2);
      setAudioMenuOpen(false);
      setShakaAudioTracks(player.getAudioTracks());
      flashBadge(`Audio: ${opt.label}`);
    }
  };

  const handleSelectSubtitleOption = useCallback((s: SubtitleOption | null) => {
    userPickedSubRef.current = true;
    setActiveSubtitleId(s?.id ?? null);
    const player = shakaRef.current;
    if (!player) return;
    if (s && s.id.startsWith("shaka-text-")) {
      const rawId = Number(s.id.slice("shaka-text-".length));
      const match = player.getTextTracks().find((t) => t.id === rawId);
      if (match) {
        player.selectTextTrack(match);
        player.setTextTrackVisibility(true);
      }
    } else {
      player.setTextTrackVisibility(false);
    }
  }, []);

  return (
    <div
      ref={containerRef}
      onMouseMove={revealHud}
      onTouchStart={revealHud}
      onClick={() => {
        if (qualityMenuOpen || speedMenuOpen || audioMenuOpen) {
          setQualityMenuOpen(false);
          setSpeedMenuOpen(false);
          setAudioMenuOpen(false);
          return;
        }
        togglePlay();
      }}
      onDoubleClick={e => {
        if (e.target === videoRef.current) toggleFullscreen();
      }}
      className="stream-player fixed inset-0 flex select-none items-center justify-center overflow-hidden bg-black"
    >
      <video
        ref={videoRef}
        playsInline
        crossOrigin={API_BASE ? "use-credentials" : "anonymous"}
        className="absolute inset-0 h-full w-full object-contain transition-transform duration-200 ease-out"
        style={
          videoTransformScale > 1.005
            ? { transform: `scale(${videoTransformScale.toFixed(4)})`, transformOrigin: "center center" }
            : undefined
        }
        onResize={(e) => {
          const v = e.currentTarget;
          setNativeHeight(v.videoHeight || null);
          if (v.videoWidth > 0 && v.videoHeight > 0) {
            setNativeSize({ w: v.videoWidth, h: v.videoHeight });
          }
        }}
        onPlay={() => {
          setTapToStart(false);
          setPlaying(true);
          setFatalError(null);
        }}
        onPause={() => setPlaying(false)}
        onWaiting={() => {
          stableSinceRef.current = 0;
          setBuffering(true);
        }}
        onPlaying={() => {
          if (!stableSinceRef.current) stableSinceRef.current = performance.now();
          if (shakaRef.current && shakaRef.current.getVariantTracks().length < 2) {
            shakaRef.current.configure({ streaming: { bufferingGoal: 40, rebufferingGoal: 3 } });
          }
          setBuffering(false);
          setFatalError(null);
          lastProgressRef.current.at = Date.now();
        }}
        onCanPlay={() => {
          setBuffering(false);
          lastProgressRef.current.at = Date.now();
        }}
        onError={() => {
          setBuffering(false);
          if (switchingStream || seekingTranscodeRef.current) return;
          const vErr = videoRef.current?.error;
          triggerMirrorFailover(
            vErr?.message
              ? `Stream playback failed (${vErr.message})`
              : "Upstream CDN rejected or throttled this stream.",
          );
        }}
        onLoadedMetadata={(e) => {
          const v = e.currentTarget;
          if (v.videoHeight > 0) {
            setNativeHeight(v.videoHeight);
          }
          if (v.videoWidth > 0 && v.videoHeight > 0) {
            setNativeSize({ w: v.videoWidth, h: v.videoHeight });
          }
          if (Number.isFinite(v.duration) && v.duration > 0) {
            setDuration((prev) => (session.duration_secs ? session.duration_secs : Math.max(prev, v.duration)));
          }
          if (
            session.mode === "shaka" &&
            Number.isFinite(v.duration) &&
            v.duration > 10 &&
            session.thumb_job_id &&
            thumbCuesRef.current.length === 0 &&
            !startedThumbJobIdsRef.current.has(session.thumb_job_id)
          ) {
            startedThumbJobIdsRef.current.add(session.thumb_job_id);
            api.startThumbJob(session.thumb_job_id, v.duration).catch(() => undefined);
          }
          if (pendingSeekRef.current !== null && session.mode === "shaka") {
            const target = pendingSeekRef.current;
            pendingSeekRef.current = null;
            v.currentTime = target;
            setCurrentTime(target);
          }
          setBuffering(false);
        }}
        onTimeUpdate={(e) => {
          if (seekingTranscodeRef.current || seekDebounceTimerRef.current !== null) return;
          const v = e.currentTarget;
          if (Math.abs(v.currentTime - lastProgressRef.current.time) > 0.05) {
            lastProgressRef.current = { time: v.currentTime, at: Date.now() };
          }
          const abs = startOffset + v.currentTime;
          setCurrentTime(abs);
          const totalDur = session.duration_secs ?? (Number.isFinite(v.duration) ? v.duration : 0);
          if (totalDur > 0 && v.buffered.length > 0) {
            const bufEnd = startOffset + v.buffered.end(v.buffered.length - 1);
            setBufferedPct((bufEnd / totalDur) * 100);
          }
        }}
        onEnded={() => {
          persistProgress(true);
          if (isSeries && nextEpisode && onSwitchEpisode) {
            setUpNextDismissed(false);
            setUpNextCountdown(5);
          }
        }}
      />

      <canvas
        ref={freezeCanvasRef}
        className={`pointer-events-none absolute inset-0 h-full w-full object-contain transition-opacity duration-100 ${
          freezeVisible ? "opacity-100" : "opacity-0"
        }`}
        style={
          videoTransformScale > 1.005
            ? { transform: `scale(${videoTransformScale.toFixed(4)})`, transformOrigin: "center center" }
            : undefined
        }
      />

      <SubtitleOverlay
        videoRef={videoRef}
        activeSubtitle={overlaySubtitle}
        currentTime={currentTime}
        startOffsetSecs={startOffset}
        styles={styles}
        controlsVisible={hudVisible || !playing || audioMenuOpen || qualityMenuOpen || speedMenuOpen}
        bottomClearancePx={bottomClearancePx}
        onAssFallback={() => flashBadge("ASS renderer unavailable — using VTT fallback")}
      />

      {tapToStart && !fatalError && (
        <button type="button" aria-label="Start playback" onClick={e => {
          e.stopPropagation();
          if (videoRef.current) startPlayback(videoRef.current);
        }} className="absolute z-20 rounded-full bg-black/75 p-5 text-white">
          <Play className="h-9 w-9 fill-current" />
        </button>
      )}

      {/* Buffering & Fatal Mirror Failover Card */}
      {(showSpinner || switchingStream || seekingLabel) && !fatalError && (
        <div className="pointer-events-none absolute inset-0 z-20 flex items-center justify-center">
          <div className="flex items-center gap-2.5 rounded-full bg-black/70 px-5 py-3 text-sm font-medium text-white backdrop-blur-md">
            <Loader2 className="h-5 w-5 animate-spin text-[#E50914]" />
            {switchingStream ? "Switching quality..." : seekingLabel ?? "Buffering stream..."}
          </div>
        </div>
      )}

      {fatalError && (
        <div
          onClick={(e) => e.stopPropagation()}
          className="absolute inset-0 z-30 flex items-center justify-center bg-black/80 px-6 backdrop-blur-md"
        >
          <div className="w-full max-w-md rounded-2xl border border-white/15 bg-[#131317] p-6 text-center shadow-2xl">
            <AlertTriangle className="mx-auto h-10 w-10 text-amber-400" />
            <h2 className="mt-3 font-display text-lg font-bold text-white">Stream Unavailable</h2>
            <p className="mt-1.5 text-sm text-[#A1A1AA]">{fatalError}</p>
            {streams.length > 0 && onSelectStream && (
              <div className="mt-4 space-y-2 text-left">
                <p className="text-xs font-semibold uppercase tracking-wider text-[#71717A]">
                  Try Another Mirror
                </p>
                {streams.map((s) => (
                  <button
                    key={s.release_key}
                    type="button"
                    onClick={() => onSelectStream(s, currentTimeRef.current)}
                    className="flex w-full items-center justify-between rounded-xl border border-white/10 bg-[#0B0B0F] px-3.5 py-2 text-xs text-white hover:border-[#E50914]"
                  >
                    <span className="truncate pr-2 font-medium">{s.source_label}</span>
                    <span className="rounded bg-[#E50914] px-2 py-0.5 font-mono-tech text-[10px] font-bold">
                      {s.quality}
                    </span>
                  </button>
                ))}
              </div>
            )}
            <button
              type="button"
              onClick={onBack}
              className="mt-5 inline-flex items-center gap-2 rounded-xl bg-white/10 px-4 py-2 text-xs font-semibold text-white hover:bg-white/20"
            >
              <ArrowLeft className="h-3.5 w-3.5" />
              Back to Streams
            </button>
          </div>
        </div>
      )}

      {feedbackBadge && (
        <div className="pointer-events-none absolute inset-0 z-20 flex items-center justify-center">
          <div className="rounded-2xl border border-white/15 bg-black/75 px-5 py-2.5 font-display text-lg font-bold text-white shadow-2xl backdrop-blur-md">
            {feedbackBadge}
          </div>
        </div>
      )}

      {/* Up Next Countdown Card */}
      {nextEpisode && onSwitchEpisode && (
        <UpNextOverlay
          visible={nearEnd}
          countdownSecs={upNextCountdown}
          nextEpisode={nextEpisode}
          posterUrl={coverUrl}
          onPlayNow={() => {
            persistProgress(true);
            onSwitchEpisode(nextEpisode);
          }}
          onDismiss={() => setUpNextDismissed(true)}
        />
      )}

      {/* Top Gradient HUD */}
      <div
        onClick={(e) => e.stopPropagation()}
        className={`stream-top absolute inset-x-0 top-0 z-30 flex items-center justify-between bg-gradient-to-b from-black/90 via-black/45 to-transparent px-6 py-5 transition-opacity duration-300 ${
          hudVisible || !playing || audioMenuOpen || qualityMenuOpen || speedMenuOpen
            ? "opacity-100"
            : "pointer-events-none opacity-0"
        }`}
      >
        <div className="flex min-w-0 items-center gap-3">
          <button
            type="button"
            onClick={() => {
              persistProgress(false);
              onBack();
            }}
            className="flex items-center gap-2 rounded-full border border-white/15 bg-black/55 px-4 py-2 text-sm font-medium text-white backdrop-blur-md transition-colors hover:bg-white/15"
          >
            <ArrowLeft className="h-4 w-4" />
            Back
          </button>

          <div className="min-w-0">
            <h1 className="truncate font-display text-base font-bold text-white drop-shadow md:text-xl">
              {title}
            </h1>
            {subtitleLabel && (
              <p className="truncate font-mono-tech text-xs text-[#D4D4D8]">{subtitleLabel}</p>
            )}
          </div>
        </div>

        <div className="flex items-center gap-2">
          {session.is_preview_sample && (
            <span className="inline-flex items-center gap-1.5 rounded-full border border-amber-500/40 bg-amber-500/15 px-3 py-1 font-mono-tech text-xs font-semibold text-amber-300 backdrop-blur-md">
              <AlertTriangle className="h-3.5 w-3.5" />
              Preview
            </span>
          )}
        </div>
      </div>

      {/* Non-blocking Fallback Notice */}
      {playerError && (
        <div className="pointer-events-none absolute left-6 top-20 z-20 rounded-lg border border-amber-500/30 bg-black/80 px-3 py-1.5 text-xs text-amber-300">
          Switched to direct stream fallback ({playerError})
        </div>
      )}

      {/* Subtitles / Audio Popover */}
      <AudioSubtitleMenu
        open={audioMenuOpen}
        onClose={() => setAudioMenuOpen(false)}
        audioOptions={unifiedAudioOptions}
        onSelectAudio={handleSelectAudio}
        subtitles={mergedSubtitles}
        activeSubtitleId={activeSubtitleId}
        onSelectSubtitle={handleSelectSubtitleOption}
        styles={styles}
        onUpdateStyle={updateStyle}
        onResetStyles={resetStyles}
      />

      {/* Bottom Netflix HUD Bar */}
      <div
        ref={bottomBarRef}
        onClick={(e) => e.stopPropagation()}
        className={`stream-bottom absolute inset-x-0 bottom-0 z-30 bg-gradient-to-t from-black via-black/80 to-transparent px-6 pb-5 pt-10 transition-opacity duration-300 ${
          hudVisible || !playing || audioMenuOpen || qualityMenuOpen || speedMenuOpen
            ? "opacity-100"
            : "pointer-events-none opacity-0"
        }`}
      >
        <SeekbarWithPreview
          currentTime={currentTime}
          duration={duration}
          bufferedPct={bufferedPct}
          thumbnails={thumbCues}
          thumbJobId={session.thumb_job_id}
          onSeek={handleSeek}
        />

        <div className="stream-actions flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2 sm:gap-3">
            <button
              type="button"
              onClick={togglePlay}
              aria-label={playing ? "Pause" : "Play"}
              className="flex h-10 w-10 items-center justify-center rounded-full bg-[#E50914] text-white shadow-lg shadow-[#E50914]/30 hover:bg-[#f4121e]"
            >
              {playing ? <Pause className="h-5 w-5 fill-current" /> : <Play className="h-5 w-5 fill-current pl-0.5" />}
            </button>

            <button
              type="button"
              onClick={() => skipBy(-10)}
              aria-label="Rewind 10 seconds"
              title="Rewind 10s (J / Left Arrow)"
              className="flex h-9 items-center gap-1 rounded-full px-2.5 text-xs font-semibold text-white hover:bg-white/10"
            >
              <RotateCcw className="h-4 w-4" />
              <span className="hidden lg:inline">10s</span>
            </button>

            <button
              type="button"
              onClick={() => skipBy(10)}
              aria-label="Forward 10 seconds"
              title="Forward 10s (L / Right Arrow)"
              className="flex h-9 items-center gap-1 rounded-full px-2.5 text-xs font-semibold text-white hover:bg-white/10"
            >
              <span className="hidden lg:inline">10s</span>
              <RotateCw className="h-4 w-4" />
            </button>

            {isSeries && prevEpisode && onSwitchEpisode && (
              <button
                type="button"
                onClick={() => onSwitchEpisode(prevEpisode)}
                title={`Previous: S${prevEpisode.season}E${prevEpisode.number} ${prevEpisode.title ?? ""}`}
                className="flex items-center gap-1.5 rounded-full border border-white/15 bg-white/5 px-3 py-1.5 text-xs font-medium text-white hover:bg-white/15"
              >
                <SkipBack className="h-3.5 w-3.5" />
                <span className="hidden lg:inline">Prev Ep</span>
              </button>
            )}

            {isSeries && nextEpisode && onSwitchEpisode && (
              <button
                type="button"
                onClick={() => onSwitchEpisode(nextEpisode)}
                title={`Next: S${nextEpisode.season}E${nextEpisode.number} ${nextEpisode.title ?? ""}`}
                className="flex items-center gap-1.5 rounded-full border border-white/15 bg-white/10 px-3 py-1.5 text-xs font-semibold text-white hover:bg-[#E50914] hover:border-[#E50914]"
              >
                <span className="hidden lg:inline">Next Ep</span>
                <SkipForward className="h-3.5 w-3.5" />
              </button>
            )}

            <div className="hidden items-center gap-2 pl-2 lg:flex">
              <button
                type="button"
                onClick={toggleMute}
                aria-label={muted ? "Unmute" : "Mute"}
                className="rounded-full p-1.5 text-white hover:bg-white/10"
              >
                {muted || volume === 0 ? <VolumeX className="h-4 w-4" /> : <Volume2 className="h-4 w-4" />}
              </button>
              <input
                type="range"
                min={0}
                max={1}
                step={0.05}
                value={muted ? 0 : volume}
                onChange={(e) => {
                  const nv = Number(e.target.value);
                  setVolume(nv);
                  if (videoRef.current) {
                    videoRef.current.volume = nv;
                    videoRef.current.muted = nv === 0;
                    setMuted(nv === 0);
                  }
                }}
                aria-label="Volume"
                className="crimson-slider w-20"
              />
            </div>

            <span className="stream-time font-mono-tech text-xs text-[#D4D4D8]">
              {formatTime(currentTime)} <span className="text-[#71717A]">/ {formatTime(duration)}</span>
            </span>
          </div>

          <div className="flex items-center gap-2">
            {/* Quality Selector (shown for ABR variants, provider stream releases, and native height) */}
            {(uniqueHeights.length > 0 || nativeHeight !== null || streams.length > 0 || (sessionSourceHeight ?? 0) > 0) && (
              <div>
                <button
                  type="button"
                  aria-label="Video Quality"
                  onClick={() => {
                    setQualityMenuOpen((p) => !p);
                    setSpeedMenuOpen(false);
                    setAudioMenuOpen(false);
                  }}
                  className={`flex items-center gap-1.5 rounded-lg border px-3 py-1.5 font-mono-tech text-xs font-semibold transition-colors ${
                    qualityMenuOpen
                      ? "border-[#E50914] bg-[#E50914] text-white"
                      : "border-white/15 bg-white/5 text-white hover:bg-white/15"
                  }`}
                >
                  <Settings className="h-3.5 w-3.5" />
                  <span>{qualityButtonLabel}</span>
                </button>
                {qualityMenuOpen && (
                  <div className="stream-quality absolute z-40 w-72 max-w-[calc(100vw-24px)] overflow-y-auto rounded-2xl border border-white/15 bg-[#131317]/95 p-3 shadow-2xl backdrop-blur-2xl">
                    <QualitySelectorList
                      streams={streams}
                      activeReleaseKey={activeReleaseKey}
                      switchingStream={switchingStream}
                      onSelectStream={
                        onSelectStream
                          ? (stream) => {
                              setQualityMenuOpen(false);
                              onSelectStream(stream, currentTimeRef.current);
                            }
                          : undefined
                      }
                      uniqueHeights={uniqueHeights}
                      variantTracks={variantTracks}
                      selectedHeight={selectedHeight}
                      activeAbrHeight={activeVariantHeight}
                      nativeHeight={nativeHeight}
                      sessionSourceHeight={sessionSourceHeight}
                      sessionQualityMode={sessionQualityMode}
                      isHlsTranscode={session.mode === "hls_transcode"}
                      onSelectAutoAbr={() => selectQuality(null)}
                      onSelectAbrHeight={selectQuality}
                      onSelectQualityMode={
                        onSelectQualityMode
                          ? (mode, ceilingHeight) => {
                              setQualityMenuOpen(false);
                              onSelectQualityMode(mode, ceilingHeight, currentTimeRef.current);
                            }
                          : undefined
                      }
                    />
                  </div>
                )}
              </div>
            )}

            {/* Playback Speed */}
            <div className="relative">
              <button
                type="button"
                onClick={() => {
                  setSpeedMenuOpen((p) => !p);
                  setQualityMenuOpen(false);
                  setAudioMenuOpen(false);
                }}
                className="flex items-center gap-1 rounded-lg border border-white/15 bg-white/5 px-3 py-1.5 font-mono-tech text-xs font-semibold text-white hover:bg-white/15"
              >
                <Gauge className="h-3.5 w-3.5" />
                {playbackRate}x
              </button>
              {speedMenuOpen && (
                <div className="absolute bottom-[calc(100%+2.5rem)] right-0 z-40 w-24 overflow-hidden rounded-xl border border-white/15 bg-[#131317] p-1 shadow-2xl">
                  {SPEEDS.map((sp) => (
                    <button
                      key={sp}
                      type="button"
                      onClick={() => {
                        setPlaybackRate(sp);
                        if (videoRef.current) videoRef.current.playbackRate = sp;
                        setSpeedMenuOpen(false);
                      }}
                      className={`block w-full rounded-lg px-3 py-1.5 text-left font-mono-tech text-xs ${
                        playbackRate === sp ? "bg-[#E50914] text-white" : "text-[#D4D4D8] hover:bg-white/10"
                      }`}
                    >
                      {sp}x
                    </button>
                  ))}
                </div>
              )}
            </div>

            {/* Audio & Subtitles Button */}
            <button
              type="button"
              onClick={() => {
                setAudioMenuOpen((p) => !p);
                setSpeedMenuOpen(false);
                setQualityMenuOpen(false);
              }}
              aria-label="Audio & Subtitles"
              className={`flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-semibold transition-colors ${
                audioMenuOpen
                  ? "border-[#E50914] bg-[#E50914] text-white"
                  : "border-white/15 bg-white/5 text-white hover:bg-white/15"
              }`}
            >
              <Subtitles className="h-4 w-4" />
              <span className="hidden lg:inline">Audio &amp; Subs</span>
            </button>

            <button
              type="button"
              onClick={cycleVideoFitMode}
              aria-label={`Screen Fit: ${videoFitLabel(videoFitMode)}`}
              title={`Aspect Fit: ${videoFitLabel(videoFitMode)} (tap to switch Smart / Fill / Fit)`}
              className={`flex items-center gap-1 rounded-lg border px-2.5 py-1.5 font-mono-tech text-xs font-semibold transition-colors ${
                videoFitMode === "fill" || videoTransformScale > 1.01
                  ? "border-[#E50914]/70 bg-[#E50914]/20 text-white hover:bg-[#E50914]/30"
                  : "border-white/15 bg-white/5 text-white hover:bg-white/15"
              }`}
            >
              <Scan className="h-3.5 w-3.5" />
              <span className="hidden lg:inline">{videoFitLabel(videoFitMode)}</span>
            </button>

            <button
              type="button"
              onClick={toggleFullscreen}
              aria-label="Toggle Fullscreen"
              className="flex h-9 w-9 items-center justify-center rounded-lg border border-white/15 bg-white/5 text-white hover:bg-white/15"
            >
              {isFullscreen ? <Minimize className="h-4 w-4" /> : <Maximize className="h-4 w-4" />}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
