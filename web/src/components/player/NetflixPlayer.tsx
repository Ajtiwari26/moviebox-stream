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
  Settings,
  SkipBack,
  SkipForward,
  Sparkles,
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
import { QualitySelectorList } from "./QualityMenu";
import { SeekbarWithPreview } from "./SeekbarWithPreview";
import { SubtitleOverlay } from "./SubtitleOverlay";
import { UpNextOverlay } from "./UpNextOverlay";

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
  dubOptions?: AudioDubOption[];
  activeDubSubjectId?: string;
  onSelectDubSubject?: (subjectId: string, resumeAtSecs: number) => void;
  prevEpisode?: Episode | null;
  nextEpisode?: Episode | null;
  onSwitchEpisode?: (ep: Episode) => void;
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
  dubOptions = [],
  activeDubSubjectId,
  onSelectDubSubject,
  prevEpisode,
  nextEpisode,
  onSwitchEpisode,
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
  const seekStatusAbortRef = useRef<AbortController | null>(null);
  const queuedTranscodeSeekRef = useRef<number | null>(null);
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
  const [abrEnabled, setAbrEnabled] = useState(true);
  const [selectedHeight, setSelectedHeight] = useState<number | null>(null);
  const [nativeHeight, setNativeHeight] = useState<number | null>(null);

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

  // Clear timers and pending seek status requests on unmount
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
      if (seekStatusAbortRef.current) {
        seekStatusAbortRef.current.abort();
        seekStatusAbortRef.current = null;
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

    if (seekStatusAbortRef.current) {
      seekStatusAbortRef.current.abort();
      seekStatusAbortRef.current = null;
    }
    if (seekDebounceTimerRef.current !== null) {
      window.clearTimeout(seekDebounceTimerRef.current);
      seekDebounceTimerRef.current = null;
    }
    queuedTranscodeSeekRef.current = null;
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
    setAbrEnabled(true);
    setSelectedHeight(null);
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
      video.play().catch(() => undefined);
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
      player.configure({
        streaming: isGeneratedHls
          ? {
              bufferingGoal: 20,
              rebufferingGoal: 0.5,
              bufferBehind: 60,
              segmentPrefetchLimit: 2,
              retryParameters: { maxAttempts: 4, baseDelay: 250, backoffFactor: 1.6 },
            }
          : {
              bufferingGoal: 45,
              rebufferingGoal: 1.5,
              bufferBehind: 45,
              segmentPrefetchLimit: 3,
              retryParameters: { maxAttempts: 4, baseDelay: 500, backoffFactor: 1.8 },
            },
        abr: {
          enabled: true,
          defaultBandwidthEstimate: 450_000,
          switchInterval: 2,
          bandwidthUpgradeTarget: 0.8,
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
          loadDirectFallback(video.currentSrc || apiUrl(session.play_url));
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
  }, [session.session_id, session.mode]);

  // Effect 2: Load each generation URL onto the EXISTING attached Shaka instance (no teardown/reattach).
  useEffect(() => {
    const video = videoRef.current;
    if (!video) return;
    const isPlainProgressive =
      !playUrl.includes(".m3u8") && !playUrl.includes(".mpd") && session.mode === "shaka";
    if (!shaka.Player.isBrowserSupported() || isPlainProgressive) return;

    let cancelled = false;
    const myLoadGen = ++loadGenRef.current;
    const seekTarget =
      session.mode === "shaka" && initialTimeRef.current > 1 && sessionOffsetRef.current === 0
        ? initialTimeRef.current
        : null;

    const completeFreezeReveal = () => {
      if (cancelled || myLoadGen !== loadGenRef.current) return;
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
      if (!player || cancelled || myLoadGen !== loadGenRef.current) return;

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
        const loadStartTime = session.mode === "hls_transcode" ? 0 : (seekTarget ?? undefined);
        const mimeType = resolvedPlayUrl.includes(".m3u8") ? "application/vnd.apple.mpegurl" : undefined;
        await player.load(resolvedPlayUrl, loadStartTime, mimeType);
        if (cancelled || myLoadGen !== loadGenRef.current) return;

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
          if (targetTrack) {
            player.selectAudioTrack(targetTrack);
          }
        }

        syncTracks();
        if (wasPlayingBeforeSeekRef.current) {
          video.play().catch(() => undefined);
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
        if (cancelled || myLoadGen !== loadGenRef.current) return;
        const code = (err as { code?: number })?.code;
        if (code === 7000) return;
        completeFreezeReveal();
        video.src = apiUrl(playUrl);
        video.load();
        applyMediaPrefs();
        if (wasPlayingBeforeSeekRef.current) {
          video.play().catch(() => undefined);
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
  }, [playUrl, session.mode, session.session_id]);

  // Keep fullscreen listener synced
  useEffect(() => {
    const onFs = () => setIsFullscreen(Boolean(document.fullscreenElement));
    document.addEventListener("fullscreenchange", onFs);
    return () => document.removeEventListener("fullscreenchange", onFs);
  }, []);

  // Periodic watch progress sync to MovieBox-Tui history (uses refs so timeupdate never thrashes HTTP/disk)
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
      if (seekStatusAbortRef.current) {
        seekStatusAbortRef.current.abort();
        seekStatusAbortRef.current = null;
      }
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
        if (inBrowserBuffer) {
          queuedTranscodeSeekRef.current = null;
          v.currentTime = relative;
          setCurrentTime(clamped);
          return;
        }

        // Optimistic seek indicator + coalesce rapid keyboard/click seeks (150ms) before spawning FFmpeg.
        setSeekingLabel(`Seeking to ${formatTime(clamped)}...`);
        setCurrentTime(clamped);

        if (seekingTranscodeRef.current) {
          // Latest-target-wins queue for rapid scrubbing while FFmpeg restarts.
          queuedTranscodeSeekRef.current = clamped;
          return;
        }

        const commitRemoteSeek = async (initialTarget: number, initialEpoch: number) => {
          if (initialEpoch !== seekSeqRef.current || sessionIdRef.current !== activeSessionId) {
            return;
          }
          let nextTarget: number | null = initialTarget;
          let nextEpoch = initialEpoch;
          wasPlayingBeforeSeekRef.current = !v.paused;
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
            while (nextTarget !== null && sessionIdRef.current === activeSessionId) {
              const seekTarget = nextTarget;
              const epoch = nextEpoch;
              queuedTranscodeSeekRef.current = null;
              setSeekingLabel(`Seeking to ${formatTime(seekTarget)}...`);
              const res = await api.seekTranscode(activeSessionId, seekTarget, epoch);
              if (sessionIdRef.current !== activeSessionId) return;

              const queued = queuedTranscodeSeekRef.current as number | null;
              if (queued !== null && Math.abs(queued - seekTarget) > 1) {
                nextTarget = queued;
                nextEpoch = seekSeqRef.current;
                continue;
              }
              queuedTranscodeSeekRef.current = null;

              if (res.action === "local" && typeof res.target_relative_secs === "number") {
                setStartOffset(res.start_offset_secs);
                if (typeof res.generation === "number") {
                  setActiveGeneration(res.generation);
                }
                v.currentTime = res.target_relative_secs;
                setCurrentTime(res.start_offset_secs + res.target_relative_secs);
                currentTimeRef.current = res.start_offset_secs + res.target_relative_secs;
                if (wasPlayingBeforeSeekRef.current) {
                  v.play().catch(() => undefined);
                }
                switchedGeneration = false;
                break;
              }

              awaitingNewFrameRef.current = true;
              switchedGeneration = true;
              if (typeof res.generation === "number") {
                setActiveGeneration(res.generation);
              }
              setStartOffset(res.start_offset_secs);
              setPlayUrl(res.master_url);
              setCurrentTime(res.start_offset_secs);
              currentTimeRef.current = res.start_offset_secs;
              lastProgressRef.current = { time: 0, at: Date.now() };
              nextTarget = null;
            }
          } catch (err) {
            if (sessionIdRef.current === activeSessionId) {
              const msg = err instanceof Error ? err.message : "Seek timed out";
              if (!msg.toLowerCase().includes("superseded")) {
                flashBadge(`Seek failed: ${msg}`);
              }
            }
          } finally {
            queuedTranscodeSeekRef.current = null;
            if (!switchedGeneration) {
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
          void commitRemoteSeek(clamped, seq);
        }, 150);
        return;
      }

      v.currentTime = clamped;
      setCurrentTime(clamped);
    },
    [duration, flashBadge, revealHud, session.mode, session.session_id, startOffset],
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

  const toggleFullscreen = useCallback(() => {
    const el = containerRef.current;
    if (!el) return;
    if (document.fullscreenElement) {
      document.exitFullscreen().catch(() => undefined);
    } else {
      el.requestFullscreen().catch(() => undefined);
    }
  }, []);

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
        const probeMatch = session.audio_tracks[idx];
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
          sublabel: [probeMatch?.language?.toUpperCase(), tr.codecs ?? tr.mimeType]
            .filter(Boolean)
            .join(" · ") || undefined,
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

  const activeStream = useMemo(
    () => streams.find((s) => s.release_key === activeReleaseKey) ?? null,
    [streams, activeReleaseKey],
  );

  const activeVariantHeight = useMemo(
    () => variantTracks.find((t) => t.active)?.height ?? null,
    [variantTracks],
  );

  const qualityButtonLabel = useMemo(() => {
    if (uniqueHeights.length === 1) {
      return `Source · ${uniqueHeights[0]}p`;
    }
    if (uniqueHeights.length > 1) {
      if (abrEnabled) {
        return activeVariantHeight ? `Auto · ${activeVariantHeight}p` : "Auto";
      }
      return selectedHeight ? `${selectedHeight}p` : "Quality";
    }
    if (activeStream?.quality) return activeStream.quality;
    if (nativeHeight) return `${nativeHeight}p`;
    return "Quality";
  }, [
    uniqueHeights,
    abrEnabled,
    activeVariantHeight,
    selectedHeight,
    activeStream,
    nativeHeight,
  ]);

  const modeBadgeLabel = useMemo(() => {
    const pm = sessionExt.processing_mode?.toLowerCase() ?? "";
    if (pm.includes("copy") || pm === "remux") return "FFmpeg HLS Copy";
    if (pm.includes("transcode")) return "FFmpeg HLS Transcode";
    if (session.mode === "hls_transcode") return "FFmpeg HLS Transcode";
    return "Shaka Direct";
  }, [session.mode, sessionExt.processing_mode]);

  const handleSelectAutoAbr = useCallback(() => {
    shakaRef.current?.configure({ abr: { enabled: true } });
    setAbrEnabled(true);
    setSelectedHeight(null);
    setQualityMenuOpen(false);
  }, []);

  const handleSelectAbrHeight = useCallback(
    (h: number) => {
      const player = shakaRef.current;
      const activeAudio = shakaAudioTracks.find((t) => t.active);
      const heightMatches = variantTracks.filter((t) => t.height === h);
      const match =
        (activeAudio
          ? heightMatches.find(
              (t) =>
                t.language === activeAudio.language &&
                (t.label ?? "") === (activeAudio.label ?? ""),
            ) ?? heightMatches.find((t) => t.language === activeAudio.language)
          : undefined) ??
        (preferredAudioLangRef.current
          ? heightMatches.find(
              (t) =>
                t.language === preferredAudioLangRef.current ||
                t.label === preferredAudioLangRef.current,
            )
          : undefined) ??
        heightMatches[0];
      if (player && match) {
        player.configure({ abr: { enabled: false } });
        player.selectVariantTrack(match, true);
        setAbrEnabled(false);
        setSelectedHeight(h);
      }
      setQualityMenuOpen(false);
    },
    [shakaAudioTracks, variantTracks],
  );

  const handleSelectQualityStream = useCallback(
    (s: StreamOption) => {
      setQualityMenuOpen(false);
      setAudioMenuOpen(false);
      if (s.release_key === activeReleaseKey || !onSelectStream) return;
      flashBadge(`Switching to ${s.quality}...`);
      onSelectStream(s, currentTimeRef.current);
    },
    [activeReleaseKey, flashBadge, onSelectStream],
  );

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
      player.selectAudioTrack(track);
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
      onClick={() => {
        if (qualityMenuOpen || speedMenuOpen || audioMenuOpen) {
          setQualityMenuOpen(false);
          setSpeedMenuOpen(false);
          setAudioMenuOpen(false);
          return;
        }
        togglePlay();
      }}
      onDoubleClick={toggleFullscreen}
      className="relative flex h-screen w-screen select-none items-center justify-center overflow-hidden bg-black"
    >
      <video
        ref={videoRef}
        playsInline
        crossOrigin={API_BASE ? "use-credentials" : "anonymous"}
        className="h-full w-full object-contain"
        onPlay={() => {
          setPlaying(true);
          setFatalError(null);
        }}
        onPause={() => setPlaying(false)}
        onWaiting={() => setBuffering(true)}
        onPlaying={() => {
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
          if (seekingTranscodeRef.current) return;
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

      {/* Buffering & Fatal Mirror Failover Card */}
      {(buffering || switchingStream || seekingLabel) && !fatalError && (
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
        className={`absolute inset-x-0 top-0 z-30 flex items-center justify-between bg-gradient-to-b from-black/90 via-black/45 to-transparent px-6 py-5 transition-opacity duration-300 ${
          hudVisible || !playing || audioMenuOpen || qualityMenuOpen || speedMenuOpen
            ? "opacity-100"
            : "pointer-events-none opacity-0"
        }`}
      >
        <div className="flex items-center gap-4">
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

          <div>
            <h1 className="font-display text-lg font-bold text-white drop-shadow md:text-xl">
              {title}
            </h1>
            {subtitleLabel && (
              <p className="font-mono-tech text-xs text-[#D4D4D8]">{subtitleLabel}</p>
            )}
          </div>
        </div>

        <div className="flex items-center gap-2">
          {session.is_preview_sample && (
            <span className="inline-flex items-center gap-1.5 rounded-full border border-amber-500/40 bg-amber-500/15 px-3 py-1 font-mono-tech text-xs font-semibold text-amber-300 backdrop-blur-md">
              <AlertTriangle className="h-3.5 w-3.5" />
              15m Upstream Sample
            </span>
          )}
          <span className="inline-flex items-center gap-1.5 rounded-full border border-white/15 bg-black/60 px-3 py-1 font-mono-tech text-xs text-[#D4D4D8] backdrop-blur-md">
            <Sparkles className="h-3 w-3 text-[#E50914]" />
            {modeBadgeLabel}
          </span>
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
        qualitySlot={
          (streams.length > 0 || uniqueHeights.length > 0 || nativeHeight !== null) && (
            <QualitySelectorList
              compact
              streams={streams}
              activeReleaseKey={activeReleaseKey}
              switchingStream={switchingStream}
              onSelectStream={handleSelectQualityStream}
              uniqueHeights={uniqueHeights}
              variantTracks={variantTracks}
              abrEnabled={abrEnabled}
              selectedHeight={selectedHeight}
              activeAbrHeight={activeVariantHeight}
              nativeHeight={nativeHeight}
              onSelectAutoAbr={handleSelectAutoAbr}
              onSelectAbrHeight={handleSelectAbrHeight}
            />
          )
        }
      />

      {/* Bottom Netflix HUD Bar */}
      <div
        ref={bottomBarRef}
        onClick={(e) => e.stopPropagation()}
        className={`absolute inset-x-0 bottom-0 z-30 bg-gradient-to-t from-black via-black/80 to-transparent px-6 pb-5 pt-10 transition-opacity duration-300 ${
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

        <div className="flex flex-wrap items-center justify-between gap-4">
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
              <span>10s</span>
            </button>

            <button
              type="button"
              onClick={() => skipBy(10)}
              aria-label="Forward 10 seconds"
              title="Forward 10s (L / Right Arrow)"
              className="flex h-9 items-center gap-1 rounded-full px-2.5 text-xs font-semibold text-white hover:bg-white/10"
            >
              <span>10s</span>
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
                <span className="hidden sm:inline">Prev Ep</span>
              </button>
            )}

            {isSeries && nextEpisode && onSwitchEpisode && (
              <button
                type="button"
                onClick={() => onSwitchEpisode(nextEpisode)}
                title={`Next: S${nextEpisode.season}E${nextEpisode.number} ${nextEpisode.title ?? ""}`}
                className="flex items-center gap-1.5 rounded-full border border-white/15 bg-white/10 px-3 py-1.5 text-xs font-semibold text-white hover:bg-[#E50914] hover:border-[#E50914]"
              >
                <span className="hidden sm:inline">Next Ep</span>
                <SkipForward className="h-3.5 w-3.5" />
              </button>
            )}

            <div className="hidden items-center gap-2 pl-2 sm:flex">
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

            <span className="ml-2 font-mono-tech text-xs text-[#D4D4D8]">
              {formatTime(currentTime)} <span className="text-[#71717A]">/ {formatTime(duration)}</span>
            </span>
          </div>

          <div className="flex items-center gap-2">
            {/* Quality Selector (shown for ABR variants, provider stream releases, and native height) */}
            {(streams.length > 0 || uniqueHeights.length > 0 || nativeHeight !== null) && (
              <div className="relative">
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
                  <div className="absolute bottom-11 right-0 z-40 w-72 overflow-hidden rounded-2xl border border-white/15 bg-[#131317]/95 p-3 shadow-2xl backdrop-blur-2xl sm:w-80">
                    <QualitySelectorList
                      streams={streams}
                      activeReleaseKey={activeReleaseKey}
                      switchingStream={switchingStream}
                      onSelectStream={handleSelectQualityStream}
                      uniqueHeights={uniqueHeights}
                      variantTracks={variantTracks}
                      abrEnabled={abrEnabled}
                      selectedHeight={selectedHeight}
                      activeAbrHeight={activeVariantHeight}
                      nativeHeight={nativeHeight}
                      onSelectAutoAbr={handleSelectAutoAbr}
                      onSelectAbrHeight={handleSelectAbrHeight}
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
                <div className="absolute bottom-11 right-0 w-24 overflow-hidden rounded-xl border border-white/15 bg-[#131317] p-1 shadow-2xl">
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
              <span className="hidden sm:inline">Audio &amp; Subs</span>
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
