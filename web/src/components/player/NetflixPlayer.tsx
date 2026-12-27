import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import shaka from "shaka-player";
import {
  AlertTriangle,
  ArrowLeft,
  Gauge,
  Layers,
  Loader2,
  Lock,
  Maximize,
  Minimize,
  Pause,
  Play,
  RotateCcw,
  RotateCw,
  Scan,
  Settings,
  SkipForward,
  SlidersHorizontal,
  Subtitles,
  Sun,
  Unlock,
  Volume2,
  VolumeX,
} from "lucide-react";
import { API_BASE, api, apiUrl, subscribeThumbJobEvents } from "../../api/client";
import { useSubtitleStyles } from "../../hooks/useSubtitleStyles";
import { markPrefsDirtyAndSync, schedulePrefsSync } from "../../services/syncClient";
import type {
  AudioDubOption,
  Episode,
  PreparePlayResponse,
  Season,
  StreamOption,
  SubtitleOption,
  SubtitleStyleSettings,
} from "../../types/api";
import { formatTime } from "../../utils/format";
import { parseThumbnailSpritesVtt, type ThumbnailCue, type VttCue } from "../../utils/vttParser";
import { AudioSubtitleMenu, type UnifiedAudioOption } from "./AudioSubtitleMenu";
import { EpisodesDrawer } from "./EpisodesDrawer";
import {
  bufferedAhead,
  nextCeiling,
  resolvedReloadCeiling,
  shouldClearBufferForSwitch,
  shouldResetStabilityOnWaiting,
} from "./playbackPolicy";
import { getDisplayTierHeight, QualitySelectorList } from "./QualityMenu";
import { SeekbarWithPreview } from "./SeekbarWithPreview";
import {
  activeSkipSegment,
  detectSubtitleSkipSegments,
  mergeSkipSegments,
  skipLabel,
  type SkipSegment,
} from "./skipSegments";
import { SubtitleOverlay } from "./SubtitleOverlay";
import {
  getAudioTrackCompositeKey,
  isDuplicateSubtitleTrack,
  resolveShakaAudioTrack,
} from "./trackUtils";
import { UpNextOverlay } from "./UpNextOverlay";
import {
  computeVideoScale,
  detectFrameMargins,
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
  seasons?: Season[];
  skipSegments?: SkipSegment[];
  viewer?: boolean;
  onQueueDownload?: (stream: StreamOption) => void;
  selectedHeight: number | null;
  setSelectedHeight: (value: number | null) => void;
  qualityLocked?: boolean;
  setQualityLocked?: (locked: boolean) => void;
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
  seasons = [],
  skipSegments: skipSegmentsProp = [],
  viewer = false,
  onQueueDownload,
  selectedHeight,
  setSelectedHeight,
  qualityLocked: qualityLockedProp,
  setQualityLocked: setQualityLockedProp,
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
  sessionIdRef.current = session.session_id;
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
  const preferredAudioLabelRef = useRef<string | null>(null);
  const userPickedSubRef = useRef(false);
  const triedReleaseKeysRef = useRef<Set<string>>(new Set());
  const pendingSeekRef = useRef<number | null>(null);
  const initialTimeRef = useRef(effectiveResumeSecs);
  const sessionOffsetRef = useRef(session.start_offset_secs);
  const autoFailoverCountRef = useRef(0);
  const seekingTranscodeRef = useRef(false);
  const switchingStreamRef = useRef(switchingStream);
  const wasSwitchingRef = useRef(false);
  switchingStreamRef.current = switchingStream;
  const reconnectStateRef = useRef<{ count: number; windowStart: number }>({
    count: 0,
    windowStart: 0,
  });
  const hiddenAtRef = useRef<number | null>(null);
  const needsReconnectOnVisibleRef = useRef(false);
  const reconnectCurrentStreamRef = useRef<(reason?: string) => boolean>(() => false);
  const [reconnecting, setReconnecting] = useState(false);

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
  const [episodesOpen, setEpisodesOpen] = useState(false);
  const [screenLocked, setScreenLocked] = useState(false);
  const [unlockHintVisible, setUnlockHintVisible] = useState(false);
  const [downloadQueuedKey, setDownloadQueuedKey] = useState<string | null>(null);
  const [internalQualityLocked, setInternalQualityLocked] = useState(false);
  const [subtitleCues, setSubtitleCues] = useState<VttCue[]>([]);
  const [doubleTapRipple, setDoubleTapRipple] = useState<{ side: "left" | "right"; label: string } | null>(null);
  const [brightness, setBrightness] = useState(1);
  const [gestureHud, setGestureHud] = useState<{ kind: "brightness" | "volume"; value: number } | null>(null);
  const [volumeHover, setVolumeHover] = useState(false);

  const qualityLocked = qualityLockedProp ?? internalQualityLocked;
  const setQualityLocked = useCallback(
    (next: boolean) => {
      if (setQualityLockedProp) setQualityLockedProp(next);
      else setInternalQualityLocked(next);
    },
    [setQualityLockedProp],
  );

  const qualityLockedRef = useRef(qualityLocked);
  qualityLockedRef.current = qualityLocked;
  const selectedHeightRef = useRef(selectedHeight);
  selectedHeightRef.current = selectedHeight;
  const pendingLockConfirmRef = useRef<number | null>(null);
  const lockTimerRef = useRef<number | null>(null);
  const rippleTimerRef = useRef<number | null>(null);
  const rippleAccumRef = useRef<{ side: "left" | "right"; total: number; at: number } | null>(null);
  const gestureHudTimerRef = useRef<number | null>(null);
  const brightnessRef = useRef(1);
  brightnessRef.current = brightness;
  const touchGestureRef = useRef<{
    pointerId: number;
    startX: number;
    startY: number;
    relX: number;
    startVal: number;
    mode: "pending" | "brightness" | "volume" | "cancel";
  } | null>(null);
  const touchTapTimerRef = useRef<number | null>(null);
  const lastTouchTapRef = useRef<{ at: number; x: number } | null>(null);
  const lastTouchPointerAtRef = useRef(0);
  const downloadTimerRef = useRef<number | null>(null);

  const [shakaAudioTracks, setShakaAudioTracks] = useState<shaka.extern.AudioTrack[]>([]);
  const [shakaTextTracks, setShakaTextTracks] = useState<shaka.extern.TextTrack[]>([]);
  const [variantTracks, setVariantTracks] = useState<shaka.extern.Track[]>([]);
  const ceilingRef = useRef(360);
  const stableSinceRef = useRef(0);
  const seekPreserveRef = useRef<{
    sessionId: string;
    ceiling: number;
    bandwidth: number | null;
  } | null>(null);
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
  const activeSubtitleIdRef = useRef<string | null>(activeSubtitleId);
  activeSubtitleIdRef.current = activeSubtitleId;

  const [thumbCues, setThumbCues] = useState<ThumbnailCue[]>([]);
  const [feedbackBadge, setFeedbackBadge] = useState<string | null>(null);
  const [upNextDismissed, setUpNextDismissed] = useState(false);
  const [upNextCountdown, setUpNextCountdown] = useState(5);
  const [playerError, setPlayerError] = useState<string | null>(null);
  const [fatalError, setFatalError] = useState<string | null>(null);

  const { styles, updateStyle: rawUpdateStyle, resetStyles: rawResetStyles } = useSubtitleStyles();
  const updateStyle = useCallback(
    <K extends keyof SubtitleStyleSettings>(key: K, value: SubtitleStyleSettings[K]) => {
      rawUpdateStyle(key, value);
      schedulePrefsSync();
    },
    [rawUpdateStyle],
  );
  const resetStyles = useCallback(() => {
    rawResetStyles();
    schedulePrefsSync();
  }, [rawResetStyles]);

  useEffect(() => {
    const onSynced = () => {
      try {
        const saved = localStorage.getItem("moviebox_video_fit_mode");
        if (saved === "auto" || saved === "fit" || saved === "fill") {
          setVideoFitMode(saved);
        }
      } catch {
        // ignore storage errors
      }
    };
    window.addEventListener("moviebox:synced", onSynced);
    return () => window.removeEventListener("moviebox:synced", onSynced);
  }, []);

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
      if (lockTimerRef.current !== null) {
        window.clearTimeout(lockTimerRef.current);
        lockTimerRef.current = null;
      }
      if (rippleTimerRef.current !== null) {
        window.clearTimeout(rippleTimerRef.current);
        rippleTimerRef.current = null;
      }
      if (touchTapTimerRef.current !== null) {
        window.clearTimeout(touchTapTimerRef.current);
        touchTapTimerRef.current = null;
      }
      if (downloadTimerRef.current !== null) {
        window.clearTimeout(downloadTimerRef.current);
        downloadTimerRef.current = null;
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

  // Reset tried failover mirror set and subtitle pick state when switching episode/title
  useEffect(() => {
    triedReleaseKeysRef.current.clear();
    autoFailoverCountRef.current = 0;
    userPickedSubRef.current = false;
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
    setReconnecting(false);
    needsReconnectOnVisibleRef.current = false;
    setTapToStart(false);
    lastProgressRef.current = { time: nextResume, at: Date.now() };

    if (isNewSession) {
      seekPreserveRef.current = null;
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
          seenKeys.has(norm) || isDuplicateSubtitleTrack(rewritten, tr);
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

  // Keep Shaka's native text track selection/visibility aligned with activeSubtitleId
  // across auto-selection, user selection, and HLS generation reloads.
  useEffect(() => {
    const player = shakaRef.current;
    if (!player) return;
    if (activeSubtitleId && activeSubtitleId.startsWith("shaka-text-")) {
      const rawId = Number(activeSubtitleId.slice("shaka-text-".length));
      const match = player.getTextTracks().find((t) => t.id === rawId);
      if (match) {
        player.selectTextTrack(match);
        player.setTextTrackVisibility(true);
      } else {
        player.setTextTrackVisibility(false);
      }
    } else {
      player.setTextTrackVisibility(false);
    }
  }, [activeSubtitleId, shakaTextTracks, playUrl]);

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
          clearBufferSwitch: false,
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
          // For server-generated HLS sessions, feeding a dead/expired master.m3u8 JSON 404
          // into Chrome's native <video> triggers DEMUXER_ERROR_COULD_NOT_PARSE. Reconnect instead.
          if (isGeneratedHls && reconnectCurrentStreamRef.current("Session expired — reconnecting…")) {
            return;
          }
          setPlayerError(
            errDetail?.message ??
              (code !== undefined ? `Shaka error ${code}` : "Playback error"),
          );
          if (!isGeneratedHls) {
            loadDirectFallback(apiUrl(playUrlRef.current));
          } else {
            setFatalError("Stream session expired. Tap Reconnect to resume where you left off.");
          }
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
        // Explicitly pass 0 for cold hls_transcode starts so Shaka avoids the EVENT live edge;
        // on warm reused sessions, jump straight to (resume - start_offset) inside the live reservoir.
        const resolvedPlayUrl = apiUrl(playUrl);
        const warmOffset = Math.max(0, initialTimeRef.current - sessionOffsetRef.current);
        const loadStartTime =
          session.mode === "hls_transcode"
            ? (pendingSeekRef.current ?? (warmOffset > 1 ? warmOffset : 0))
            : (seekTarget ?? undefined);
        const mimeType = resolvedPlayUrl.includes(".m3u8") ? "application/vnd.apple.mpegurl" : undefined;
        const preserved =
          seekPreserveRef.current?.sessionId === session.session_id
            ? seekPreserveRef.current
            : null;
        seekPreserveRef.current = null;
        const loadMaxHeight = resolvedReloadCeiling(
          Boolean(preserved),
          initialAbrMaxHeight,
          preserved?.ceiling ?? null,
        );
        bufferExpandedRef.current = false;
        lastStepRef.current = 0;
        ceilingRef.current = Number.isFinite(loadMaxHeight) ? loadMaxHeight : 2160;
        stableSinceRef.current =
          preserved && loadMaxHeight > initialAbrMaxHeight ? performance.now() - 1500 : 0;
        player.configure({
          preferredAudioLanguage: preferredAudioLangRef.current ?? "",
          preferredAudioLabel: preferredAudioLabelRef.current ?? "",
          abr: {
            restrictions: { maxHeight: loadMaxHeight },
            ...(preserved?.bandwidth ? { defaultBandwidthEstimate: preserved.bandwidth } : {}),
          },
          streaming: { bufferingGoal: 6, rebufferingGoal: 0.5 },
        });
        await player.load(resolvedPlayUrl, loadStartTime, mimeType);
        if (cancelled || myLoadGen !== loadGenRef.current || loadEpoch !== seekSeqRef.current) return;

        pendingSeekRef.current = null;
        applyMediaPrefs();

        // Re-apply explicit locked quality rung immediately after a reload/seek.
        if (qualityLockedRef.current && selectedHeightRef.current !== null) {
          const lockedH = selectedHeightRef.current;
          const tracks = player.getVariantTracks();
          const activeT = tracks.find((t) => t.active);
          const lockedTarget =
            tracks.find(
              (t) =>
                t.height === lockedH &&
                (!activeT || (t.audioId === activeT.audioId && t.language === activeT.language)),
            ) ?? tracks.find((t) => t.height === lockedH);
          player.configure({ abr: { enabled: false, restrictions: { maxHeight: Infinity } } });
          if (lockedTarget && !lockedTarget.active) {
            player.selectVariantTrack(lockedTarget, true, 0.5);
          }
          ceilingRef.current = lockedH;
        }

        // Re-apply preferred composite audio track identity (fallback to label, then language match).
        if (preferredAudioIdRef.current || preferredAudioLabelRef.current || preferredAudioLangRef.current) {
          const tracks = player.getAudioTracks();
          const exactMatch = preferredAudioIdRef.current
            ? tracks.find((t) => getAudioTrackCompositeKey(t) === preferredAudioIdRef.current)
            : undefined;
          const labelMatch =
            !exactMatch && preferredAudioLabelRef.current
              ? tracks.find((t) => t.label === preferredAudioLabelRef.current)
              : undefined;
          const langMatch =
            !exactMatch && !labelMatch && preferredAudioLangRef.current
              ? tracks.find(
                  (t) =>
                    t.language === preferredAudioLangRef.current ||
                    t.label === preferredAudioLangRef.current,
                )
              : undefined;
          const targetTrack = exactMatch ?? labelMatch ?? langMatch;
          if (targetTrack && !targetTrack.active) {
            player.selectAudioTrack(targetTrack, 2);
          }
        }

        const currentSubId = activeSubtitleIdRef.current;
        if (currentSubId && currentSubId.startsWith("shaka-text-")) {
          const rawId = Number(currentSubId.slice("shaka-text-".length));
          const textMatch = player.getTextTracks().find((t) => t.id === rawId);
          if (textMatch) {
            player.selectTextTrack(textMatch);
            player.setTextTrackVisibility(true);
          } else {
            player.setTextTrackVisibility(false);
          }
        } else {
          player.setTextTrackVisibility(false);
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
    } else {
      v.pause();
      persistProgress(false);
    }
    revealHud();
  }, [persistProgress, revealHud]);

  const reconnectCurrentStream = useCallback(
    (reason = "Reconnecting stream…"): boolean => {
      if (switchingStreamRef.current || seekingTranscodeRef.current || !onSelectStream) {
        return false;
      }
      if (document.hidden) {
        needsReconnectOnVisibleRef.current = true;
        return true;
      }
      const now = Date.now();
      const state = reconnectStateRef.current;
      if (now - state.windowStart > 30_000) {
        state.count = 0;
        state.windowStart = now;
      }
      if (state.count >= 2) {
        return false;
      }
      const targetStream =
        streams.find((s) => s.release_key === activeReleaseKey) ??
        streams.find((s) => !s.is_preview_sample);
      if (!targetStream) return false;
      state.count += 1;
      needsReconnectOnVisibleRef.current = false;
      setFatalError(null);
      setPlayerError(null);
      setReconnecting(true);
      flashBadge(reason);
      onSelectStream(targetStream, currentTimeRef.current);
      return true;
    },
    [activeReleaseKey, flashBadge, onSelectStream, streams],
  );
  reconnectCurrentStreamRef.current = reconnectCurrentStream;

  useEffect(() => {
    if (wasSwitchingRef.current && !switchingStream) {
      setReconnecting(false);
    }
    wasSwitchingRef.current = switchingStream;
  }, [switchingStream]);

  // Recover gracefully when returning to a tab/screen after pausing or backgrounding.
  useEffect(() => {
    const onVisibilityChange = () => {
      if (document.visibilityState === "hidden") {
        hiddenAtRef.current = Date.now();
        return;
      }
      const hiddenMs = hiddenAtRef.current !== null ? Date.now() - hiddenAtRef.current : 0;
      hiddenAtRef.current = null;
      if (needsReconnectOnVisibleRef.current) {
        needsReconnectOnVisibleRef.current = false;
        reconnectCurrentStreamRef.current("Reconnecting stream…");
        return;
      }
      if (session.mode === "hls_transcode" && hiddenMs >= 45_000 && !switchingStreamRef.current) {
        const sid = session.session_id;
        void api.getPlayerStatus(sid).catch(() => {
          if (sessionIdRef.current === sid) {
            reconnectCurrentStreamRef.current("Reconnecting stream…");
          }
        });
      }
    };
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => document.removeEventListener("visibilitychange", onVisibilityChange);
  }, [session.mode, session.session_id]);

  const triggerMirrorFailover = useCallback(
    (reason: string): boolean => {
      if (switchingStream || seekingTranscodeRef.current) return false;
      // On single-mirror streams or expired HLS sessions, reconnect the same stream first.
      if (session.mode === "hls_transcode" && reconnectCurrentStream("Reconnecting stream…")) {
        return true;
      }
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
      if (reconnectCurrentStream("Reconnecting stream…")) {
        return true;
      }
      setFatalError(reason);
      return false;
    },
    [activeReleaseKey, flashBadge, onSelectStream, reconnectCurrentStream, session.mode, streams, switchingStream],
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
          currentTimeRef.current = clamped;
          setCurrentTime(clamped);
          return;
        }

        // Optimistic seek indicator + coalesce rapid keyboard/click seeks (150ms) before spawning FFmpeg.
        setSeekingLabel(`Seeking to ${formatTime(clamped)}...`);
        currentTimeRef.current = clamped;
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
            if (res.action === "local" && res.generation === activeGeneration && !awaitingNewFrameRef.current) {
              if (bufferedAhead(v.seekable, relativeTarget) > 0) {
                v.currentTime = relativeTarget;
                return;
              }
              // EVENT playlist refresh can lag FFmpeg on disk by 1-2s; wait briefly
              // before falling back to player.load() so we keep the MSE buffer intact.
              const waitDeadline = Date.now() + 2500;
              while (Date.now() < waitDeadline) {
                await new Promise((resolve) => window.setTimeout(resolve, 100));
                if (stale()) return;
                if (bufferedAhead(v.seekable, relativeTarget) > 0) {
                  v.currentTime = relativeTarget;
                  return;
                }
              }
            }
            const statsBw = shakaRef.current?.getStats()?.estimatedBandwidth;
            seekPreserveRef.current = {
              sessionId: activeSessionId,
              ceiling: ceilingRef.current,
              bandwidth: statsBw && Number.isFinite(statsBw) && statsBw > 350_000 ? statsBw : null,
            };
            pendingSeekRef.current = relativeTarget;
            awaitingNewFrameRef.current = true;
            switchedGeneration = true;
            setActiveGeneration(res.generation ?? activeGeneration);
            setStartOffset(res.start_offset_secs);
            setBufferedPct(0);
            // Reload only when switching generations or if EVENT playlist refresh missed the target.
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
      currentTimeRef.current = clamped;
      setCurrentTime(clamped);
    },
    [duration, flashBadge, revealHud, session.mode, session.session_id, startOffset, activeGeneration],
  );

  const skipBy = useCallback(
    (delta: number) => {
      handleSeek(currentTimeRef.current + delta);
      flashBadge(delta > 0 ? `+${delta}s` : `${delta}s`);
    },
    [flashBadge, handleSeek],
  );

  const toggleMute = useCallback(() => {
    const v = videoRef.current;
    if (!v) return;
    v.muted = !v.muted;
    setMuted(v.muted);
    flashBadge(v.muted ? "Muted" : "Unmuted");
  }, [flashBadge]);

  const setExplicitVideoFitMode = useCallback(
    (mode: VideoFitMode) => {
      setVideoFitMode(mode);
      try {
        localStorage.setItem("moviebox_video_fit_mode", mode);
      } catch {
        // ignore storage errors
      }
      markPrefsDirtyAndSync();
      flashBadge(
        mode === "auto"
          ? "Smart Fit"
          : mode === "fill"
            ? "Fill Screen"
            : "Original Fit",
      );
    },
    [flashBadge],
  );

  const cycleVideoFitMode = useCallback(() => {
    const next: VideoFitMode =
      videoFitMode === "auto" ? "fill" : videoFitMode === "fill" ? "fit" : "auto";
    setExplicitVideoFitMode(next);
  }, [setExplicitVideoFitMode, videoFitMode]);

  const handleQueueDownloadClick = useCallback(
    (stream: StreamOption) => {
      if (!onQueueDownload) return;
      onQueueDownload(stream);
      setDownloadQueuedKey(stream.release_key);
      if (downloadTimerRef.current !== null) window.clearTimeout(downloadTimerRef.current);
      downloadTimerRef.current = window.setTimeout(() => {
        downloadTimerRef.current = null;
        setDownloadQueuedKey(null);
      }, 2200);
    },
    [onQueueDownload],
  );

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
    const orientation = (typeof screen !== "undefined" ? screen.orientation : undefined) as
      | (ScreenOrientation & { lock?: (o: string) => Promise<void>; unlock?: () => void })
      | undefined;
    if (document.fullscreenElement) {
      document.exitFullscreen().catch(() => undefined);
      try {
        orientation?.unlock?.();
      } catch {
        // ignore unsupported orientation unlock
      }
    } else {
      const video = videoRef.current as (HTMLVideoElement & { webkitEnterFullscreen?: () => void }) | null;
      const nativeFullscreen = () => {
        if (video?.webkitEnterFullscreen) video.webkitEnterFullscreen();
        else flashBadge("Fullscreen is unavailable in this browser");
      };
      if (el.requestFullscreen && document.fullscreenEnabled) {
        const isMobile =
          window.innerWidth < 768 || (window.innerHeight <= 520 && window.innerWidth < 1024);
        void el
          .requestFullscreen()
          .then(() => {
            if (isMobile) {
              orientation?.lock?.("landscape")?.catch(() => undefined);
            }
          })
          .catch(nativeFullscreen);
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

  const anyMenuOpen = qualityMenuOpen || speedMenuOpen || audioMenuOpen || episodesOpen;

  // Knot Stage 2 subtitle-gap skip segments merged behind Stage 1 (IntroDB / chapters).
  const subtitleSkipFallback = useMemo(
    () => detectSubtitleSkipSegments(subtitleCues, duration, isSeries),
    [subtitleCues, duration, isSeries],
  );

  const allSkipSegments = useMemo(
    () =>
      mergeSkipSegments(
        [...(session.skip_segments ?? []), ...skipSegmentsProp],
        subtitleSkipFallback,
      ),
    [session.skip_segments, skipSegmentsProp, subtitleSkipFallback],
  );

  const activeSkip = useMemo(
    () => activeSkipSegment(allSkipSegments, currentTime),
    [allSkipSegments, currentTime],
  );

  const triggerSkip = useCallback(() => {
    if (!activeSkip) return;
    if (activeSkip.kind === "outro" && nextEpisode && onSwitchEpisode) {
      persistProgress(true);
      onSwitchEpisode(nextEpisode);
      return;
    }
    handleSeek(activeSkip.end_secs);
    flashBadge(skipLabel(activeSkip.kind));
  }, [activeSkip, flashBadge, handleSeek, nextEpisode, onSwitchEpisode, persistProgress]);

  const handleCuesLoaded = useCallback((cues: VttCue[]) => {
    setSubtitleCues(cues);
  }, []);

  const revealUnlockHint = useCallback(() => {
    setUnlockHintVisible(true);
    if (lockTimerRef.current !== null) window.clearTimeout(lockTimerRef.current);
    lockTimerRef.current = window.setTimeout(() => {
      lockTimerRef.current = null;
      setUnlockHintVisible(false);
    }, 2500);
  }, []);

  const isCompact =
    viewportSize.w < 768 || (viewportSize.h > 0 && viewportSize.h <= 520 && viewportSize.w < 1024);
  const remainingSecs = duration > 0 ? Math.max(0, duration - currentTime) : 0;

  // Global keyboard shortcuts (Netflix + pro player feel)
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      if (target && ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName)) return;
      if (screenLocked && e.key !== "Escape") return;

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
        case "s":
        case "S":
          if (activeSkip) {
            e.preventDefault();
            triggerSkip();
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
          setEpisodesOpen(false);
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
          setEpisodesOpen(false);
          break;
      }
    };

    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    activeSkip,
    flashBadge,
    nextEpisode,
    onSwitchEpisode,
    prevEpisode,
    revealHud,
    screenLocked,
    skipBy,
    styles.syncOffsetSecs,
    toggleFullscreen,
    toggleMute,
    togglePlay,
    triggerSkip,
    updateStyle,
  ]);

  // Unified Audio Options merging Shaka manifest tracks + backend ffprobe audio + Flix dubs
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
          trackKey: getAudioTrackCompositeKey(tr),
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
          sublabel: a.codec ? `${a.codec} · fixed` : "fixed",
          active: idx === 0,
          disabled: true,
          kind: "shaka",
        });
      });
    }

    if (dubOptions.length > 1) {
      dubOptions.forEach((d) => {
        if (!d.subject_id) return;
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

  const applyQualitySelection = useCallback(
    (height: number | null, locked: boolean) => {
      setSelectedHeight(height);
      setQualityLocked(locked);
      setQualityMenuOpen(false);

      const player = shakaRef.current;
      const video = videoRef.current;
      if (!player) return;

      if (locked && height !== null) {
        const tracks = player.getVariantTracks();
        const current = tracks.find((t) => t.active);
        const target =
          tracks.find(
            (t) =>
              t.height === height &&
              (!current || (t.audioId === current.audioId && t.language === current.language)),
          ) ?? tracks.find((t) => t.height === height);
        const tier = getDisplayTierHeight(height, tracks);
        const tierLabel = tier >= 2160 ? "4K" : `${tier}p`;

        pendingLockConfirmRef.current = height;
        ceilingRef.current = height;
        lastStepRef.current = performance.now();
        player.configure({ abr: { enabled: false, restrictions: { maxHeight: Infinity } } });
        if (target && !target.active) {
          flashBadge(`Switching to ${tierLabel}…`);
          player.selectVariantTrack(target, true, 0.5);
        } else if (video && video.videoWidth > 0 && video.videoHeight > 0) {
          pendingLockConfirmRef.current = null;
          flashBadge(`${tierLabel} (${video.videoWidth}×${video.videoHeight})`);
        } else {
          flashBadge(`${tierLabel} locked`);
        }
        return;
      }

      // Return smoothly to adaptive Auto mode
      pendingLockConfirmRef.current = null;
      player.configure({ abr: { enabled: true } });
      if (uniqueHeights.length > 0 && video) {
        const ahead = bufferedAhead(video.buffered, video.currentTime) / Math.max(0.1, video.playbackRate);
        const stable = stableSinceRef.current ? (performance.now() - stableSinceRef.current) / 1000 : 0;
        const cap = nextCeiling(uniqueHeights, ceilingRef.current, null, ahead, stable);
        ceilingRef.current = cap;
        player.configure({ abr: { restrictions: { maxHeight: cap } } });
      }
      flashBadge("Auto quality");
    },
    [flashBadge, setQualityLocked, setSelectedHeight, uniqueHeights],
  );

  // Confirm locked quality switch once decoded frame matches the requested rung.
  useEffect(() => {
    const targetH = pendingLockConfirmRef.current;
    if (targetH === null || !qualityLocked) return;
    const matchesNative = nativeHeight !== null && Math.abs(nativeHeight - targetH) <= 24;
    const matchesActive = activeVariantHeight !== null && activeVariantHeight === targetH;
    if (matchesNative && matchesActive && nativeSize.w > 0 && nativeSize.h > 0) {
      pendingLockConfirmRef.current = null;
      const tier = getDisplayTierHeight(targetH, variantTracks);
      const tierLabel = tier >= 2160 ? "4K" : `${tier}p`;
      flashBadge(`${tierLabel} (${nativeSize.w}×${nativeSize.h})`);
    }
  }, [activeVariantHeight, flashBadge, nativeHeight, nativeSize.h, nativeSize.w, qualityLocked, variantTracks]);

  useEffect(() => {
    const video = videoRef.current;
    const player = shakaRef.current;
    if (!video || !player || !uniqueHeights.length) return;
    const update = () => {
      if (player !== shakaRef.current || seekingTranscodeRef.current) return;
      const ahead = bufferedAhead(video.buffered, video.currentTime) / Math.max(0.1, video.playbackRate);
      const now = performance.now();
      const stable = stableSinceRef.current ? (now - stableSinceRef.current) / 1000 : 0;
      if (stable >= 1.5 && !bufferExpandedRef.current) {
        bufferExpandedRef.current = true;
        player.configure({
          streaming: { bufferingGoal: 90, rebufferingGoal: 3.0, bufferBehind: 90 },
        });
      }
      // Respect explicit quality lock: never re-enable ABR or overwrite the user's chosen rung.
      if (qualityLocked && selectedHeight !== null) {
        player.configure({ abr: { enabled: false, restrictions: { maxHeight: Infinity } } });
        const tracks = player.getVariantTracks();
        const current = tracks.find((t) => t.active);
        if (current?.height !== selectedHeight) {
          const target =
            tracks.find(
              (t) =>
                t.height === selectedHeight &&
                (!current || (t.audioId === current.audioId && t.language === current.language)),
            ) ?? tracks.find((t) => t.height === selectedHeight);
          if (target) {
            ceilingRef.current = selectedHeight;
            player.selectVariantTrack(target, true, 0.5);
          }
        }
        return;
      }

      const cap = nextCeiling(uniqueHeights, ceilingRef.current, selectedHeight, ahead, stable);
      if (cap === ceilingRef.current || (cap > ceilingRef.current && now - lastStepRef.current < 1200)) return;
      ceilingRef.current = cap;
      lastStepRef.current = now;
      player.configure({ abr: { enabled: true, restrictions: { maxHeight: cap } } });
      const tracks = player.getVariantTracks();
      const current = tracks.find((t) => t.active);
      if (!current?.height || current.height === cap) return;
      const target = tracks.find(
        (t) => t.height === cap && t.audioId === current.audioId && t.language === current.language,
      );
      if (!target) return;
      const canUpgrade =
        target.bandwidth > 0 &&
        target.bandwidth * video.playbackRate <= player.getStats().estimatedBandwidth * 0.72;
      if (current.height > cap || canUpgrade) {
        const clearBuffer = shouldClearBufferForSwitch(
          current.height,
          target.height ?? cap,
          canUpgrade,
          ahead,
        );
        player.configure({ abr: { enabled: false } });
        try {
          player.selectVariantTrack(target, clearBuffer, 3);
        } finally {
          player.configure({ abr: { enabled: true } });
        }
      }
    };
    update();
    const timer = window.setInterval(update, 500);
    return () => window.clearInterval(timer);
  }, [uniqueHeights, selectedHeight, qualityLocked, playUrl]);

  const selectAutoQuality = () => applyQualitySelection(null, false);
  const selectLockedQuality = (height: number) => applyQualitySelection(height, true);

  const handleSelectAudio = (opt: UnifiedAudioOption) => {
    if (opt.disabled) return;
    if (opt.kind === "dub") {
      const dubId = opt.id.replace(/^dub-/, "");
      if (dubId === activeDubSubjectId) {
        setAudioMenuOpen(false);
        return;
      }
      onSelectDubSubject?.(dubId, currentTimeRef.current);
      setAudioMenuOpen(false);
      return;
    }
    const player = shakaRef.current;
    if (!player) {
      flashBadge("Audio track unavailable on this stream");
      return;
    }
    const liveTracks = player.getAudioTracks();
    const track = resolveShakaAudioTrack(liveTracks, opt);
    if (track) {
      preferredAudioIdRef.current = getAudioTrackCompositeKey(track);
      preferredAudioLangRef.current = track.language || track.label || null;
      preferredAudioLabelRef.current = track.label || null;
      player.configure({
        preferredAudioLanguage: track.language ?? "",
        preferredAudioLabel: track.label ?? "",
      });
      if (!track.active) player.selectAudioTrack(track, 2);
      setAudioMenuOpen(false);
      setShakaAudioTracks(player.getAudioTracks());
      window.setTimeout(() => {
        if (shakaRef.current === player) {
          setShakaAudioTracks(player.getAudioTracks());
        }
      }, 150);
      flashBadge(`Audio: ${opt.label}`);
    } else {
      flashBadge("Audio track unavailable on this stream");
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

  const triggerDoubleTapRipple = useCallback((side: "left" | "right", deltaSecs = 10) => {
    const now = performance.now();
    const prev = rippleAccumRef.current;
    const total = prev && prev.side === side && now - prev.at < 750 ? prev.total + deltaSecs : deltaSecs;
    rippleAccumRef.current = { side, total, at: now };
    setDoubleTapRipple({ side, label: side === "left" ? `-${total}s` : `+${total}s` });
    if (rippleTimerRef.current !== null) window.clearTimeout(rippleTimerRef.current);
    rippleTimerRef.current = window.setTimeout(() => {
      rippleTimerRef.current = null;
      rippleAccumRef.current = null;
      setDoubleTapRipple(null);
    }, 650);
  }, []);

  const showGestureHud = useCallback((kind: "brightness" | "volume", value: number, hold = false) => {
    setGestureHud({ kind, value });
    if (gestureHudTimerRef.current !== null) {
      window.clearTimeout(gestureHudTimerRef.current);
      gestureHudTimerRef.current = null;
    }
    if (!hold) {
      gestureHudTimerRef.current = window.setTimeout(() => {
        gestureHudTimerRef.current = null;
        setGestureHud(null);
      }, 650);
    }
  }, []);

  const closeAllMenus = useCallback(() => {
    setQualityMenuOpen(false);
    setSpeedMenuOpen(false);
    setAudioMenuOpen(false);
    setEpisodesOpen(false);
  }, []);

  const qualityPanelContent = (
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
      qualityLocked={qualityLocked}
      activeAbrHeight={activeVariantHeight}
      nativeHeight={nativeHeight}
      nativeSize={nativeSize}
      sessionSourceHeight={sessionSourceHeight}
      sessionQualityMode={sessionQualityMode}
      isHlsTranscode={session.mode === "hls_transcode"}
      onSelectAutoAbr={selectAutoQuality}
      onSelectAbrHeight={selectLockedQuality}
      onSelectQualityMode={
        onSelectQualityMode
          ? (mode, ceilingHeight) => {
              setQualityMenuOpen(false);
              setQualityLocked(mode === "original" || ceilingHeight !== null);
              onSelectQualityMode(mode, ceilingHeight, currentTimeRef.current);
            }
          : undefined
      }
      videoFitMode={videoFitMode}
      onSetVideoFitMode={setExplicitVideoFitMode}
      viewer={viewer}
      onQueueDownload={onQueueDownload ? handleQueueDownloadClick : undefined}
      downloadQueuedKey={downloadQueuedKey}
    />
  );

  const showControls = !screenLocked && (hudVisible || !playing || anyMenuOpen);
  const showCenterTransport =
    !screenLocked &&
    !fatalError &&
    !showSpinner &&
    !switchingStream &&
    !seekingLabel &&
    !tapToStart &&
    !anyMenuOpen &&
    (isCompact ? showControls : !playing);

  return (
    <div
      ref={containerRef}
      onMouseMove={(e) => {
        if (!screenLocked && e.movementX !== 0) revealHud();
      }}
      onPointerDown={(e) => {
        if (e.pointerType !== "touch" || screenLocked || anyMenuOpen) return;
        const target = e.target as HTMLElement | null;
        if (target?.closest("button, a, input, select, [role='slider'], [data-no-gesture]")) {
          touchGestureRef.current = null;
          return;
        }
        const rect = containerRef.current?.getBoundingClientRect();
        const relX = rect && rect.width > 0 ? (e.clientX - rect.left) / rect.width : 0.5;
        touchGestureRef.current = {
          pointerId: e.pointerId,
          startX: e.clientX,
          startY: e.clientY,
          relX,
          startVal: relX < 0.5 ? brightnessRef.current : mutedRef.current ? 0 : volumeRef.current,
          mode: "pending",
        };
      }}
      onPointerMove={(e) => {
        if (e.pointerType !== "touch") return;
        const g = touchGestureRef.current;
        if (!g || g.pointerId !== e.pointerId || g.mode === "cancel") return;
        const dx = e.clientX - g.startX;
        const dy = e.clientY - g.startY;
        if (g.mode === "pending") {
          if (Math.abs(dx) > 18 && Math.abs(dx) >= Math.abs(dy)) {
            g.mode = "cancel";
            return;
          }
          if (Math.abs(dy) >= 14 && Math.abs(dy) > Math.abs(dx) * 1.3) {
            g.mode = g.relX < 0.5 ? "brightness" : "volume";
            if (touchTapTimerRef.current !== null) {
              window.clearTimeout(touchTapTimerRef.current);
              touchTapTimerRef.current = null;
            }
          } else {
            return;
          }
        }
        const rect = containerRef.current?.getBoundingClientRect();
        const span = Math.max(160, (rect?.height ?? 360) * 0.55);
        const delta = -dy / span;
        if (g.mode === "brightness") {
          const nb = Math.max(0.25, Math.min(1.25, g.startVal + delta));
          setBrightness(nb);
          showGestureHud("brightness", (nb - 0.25) / 1.0, true);
        } else if (g.mode === "volume") {
          const nv = Math.max(0, Math.min(1, g.startVal + delta));
          setVolume(nv);
          setMuted(nv === 0);
          if (videoRef.current) {
            videoRef.current.volume = nv;
            videoRef.current.muted = nv === 0;
          }
          showGestureHud("volume", nv, true);
        }
      }}
      onPointerCancel={() => {
        const g = touchGestureRef.current;
        touchGestureRef.current = null;
        if (g && (g.mode === "brightness" || g.mode === "volume")) {
          showGestureHud(
            g.mode,
            g.mode === "brightness"
              ? (brightnessRef.current - 0.25) / 1.0
              : mutedRef.current
                ? 0
                : volumeRef.current,
            false,
          );
        }
      }}
      onPointerUp={(e) => {
        if (e.pointerType !== "touch") return;
        lastTouchPointerAtRef.current = performance.now();
        const g = touchGestureRef.current;
        touchGestureRef.current = null;
        if (g && (g.mode === "brightness" || g.mode === "volume")) {
          showGestureHud(
            g.mode,
            g.mode === "brightness"
              ? (brightnessRef.current - 0.25) / 1.0
              : mutedRef.current
                ? 0
                : volumeRef.current,
            false,
          );
          return;
        }
        if (screenLocked) {
          revealUnlockHint();
          return;
        }
        if (anyMenuOpen) {
          closeAllMenus();
          return;
        }
        const rect = containerRef.current?.getBoundingClientRect();
        const relX = rect && rect.width > 0 ? (e.clientX - rect.left) / rect.width : 0.5;
        const now = performance.now();
        const prev = lastTouchTapRef.current;
        if (prev && now - prev.at < 320 && Math.abs(prev.x - relX) < 0.28 && (relX < 0.38 || relX > 0.62)) {
          lastTouchTapRef.current = { at: now, x: relX };
          if (touchTapTimerRef.current !== null) {
            window.clearTimeout(touchTapTimerRef.current);
            touchTapTimerRef.current = null;
          }
          if (relX < 0.38) {
            skipBy(-10);
            triggerDoubleTapRipple("left", 10);
          } else {
            skipBy(10);
            triggerDoubleTapRipple("right", 10);
          }
          return;
        }
        lastTouchTapRef.current = { at: now, x: relX };
        if (touchTapTimerRef.current !== null) window.clearTimeout(touchTapTimerRef.current);
        touchTapTimerRef.current = window.setTimeout(() => {
          touchTapTimerRef.current = null;
          setHudVisible((v) => {
            const next = !v;
            if (next) {
              if (idleTimerRef.current !== null) window.clearTimeout(idleTimerRef.current);
              idleTimerRef.current = window.setTimeout(() => {
                idleTimerRef.current = null;
                setHudVisible(false);
              }, 3500);
            }
            return next;
          });
        }, 230);
      }}
      onClick={() => {
        // Ignore synthetic click emitted immediately after a touch tap.
        if (performance.now() - lastTouchPointerAtRef.current < 450) return;
        if (screenLocked) {
          revealUnlockHint();
          return;
        }
        if (anyMenuOpen) {
          closeAllMenus();
          return;
        }
        togglePlay();
      }}
      onDoubleClick={(e) => {
        if (screenLocked) return;
        if (e.target === videoRef.current) toggleFullscreen();
      }}
      className="stream-player fixed inset-0 flex touch-none select-none items-center justify-center overflow-hidden bg-black"
    >
      <video
        ref={videoRef}
        playsInline
        crossOrigin={API_BASE ? "use-credentials" : "anonymous"}
        className="absolute inset-0 h-full w-full object-contain transition-transform duration-200 ease-out"
        style={
          videoTransformScale > 1.005 || Math.abs(brightness - 1) > 0.01
            ? {
                ...(videoTransformScale > 1.005
                  ? {
                      transform: `scale(${videoTransformScale.toFixed(4)})`,
                      transformOrigin: "center center",
                    }
                  : {}),
                ...(Math.abs(brightness - 1) > 0.01
                  ? { filter: `brightness(${brightness.toFixed(2)})` }
                  : {}),
              }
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
        onWaiting={(e) => {
          const v = e.currentTarget;
          if (shouldResetStabilityOnWaiting(v.seeking, bufferedAhead(v.buffered, v.currentTime))) {
            stableSinceRef.current = 0;
          }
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
            const nextDur = session.duration_secs ? session.duration_secs : Math.max(durationRef.current, v.duration);
            durationRef.current = nextDur;
            setDuration(nextDur);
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
            currentTimeRef.current = target;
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
          currentTimeRef.current = abs;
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
        controlsVisible={showControls}
        bottomClearancePx={bottomClearancePx}
        onAssFallback={() => flashBadge("ASS renderer unavailable — using VTT fallback")}
        onCuesLoaded={handleCuesLoaded}
      />

      {gestureHud && (
        <div
          className={`pointer-events-none absolute top-1/2 z-30 flex -translate-y-1/2 flex-col items-center gap-2 rounded-2xl border border-white/15 bg-black/70 px-3 py-3.5 text-white shadow-2xl backdrop-blur-md ${
            gestureHud.kind === "brightness" ? "left-5" : "right-5"
          }`}
        >
          {gestureHud.kind === "brightness" ? (
            <Sun className="h-4 w-4 text-amber-300" />
          ) : gestureHud.value <= 0.01 ? (
            <VolumeX className="h-4 w-4 text-zinc-300" />
          ) : (
            <Volume2 className="h-4 w-4 text-white" />
          )}
          <div className="relative h-28 w-1.5 overflow-hidden rounded-full bg-white/20">
            <div
              className={`absolute inset-x-0 bottom-0 rounded-full transition-[height] duration-75 ${
                gestureHud.kind === "brightness" ? "bg-amber-300" : "bg-[#E50914]"
              }`}
              style={{ height: `${Math.round(Math.max(0, Math.min(1, gestureHud.value)) * 100)}%` }}
            />
          </div>
          <span className="font-mono-tech text-[11px] font-semibold">
            {Math.round(Math.max(0, Math.min(1, gestureHud.value)) * 100)}%
          </span>
        </div>
      )}

      {doubleTapRipple && (
        <div
          className={`pointer-events-none absolute inset-y-0 z-20 flex w-1/3 items-center justify-center ${
            doubleTapRipple.side === "left" ? "left-0" : "right-0"
          }`}
        >
          <div className="flex flex-col items-center gap-1 rounded-full bg-black/35 px-6 py-5 text-white backdrop-blur-sm">
            {doubleTapRipple.side === "left" ? (
              <RotateCcw className="h-7 w-7" />
            ) : (
              <RotateCw className="h-7 w-7" />
            )}
            <span className="font-mono-tech text-xs font-semibold">{doubleTapRipple.label}</span>
          </div>
        </div>
      )}

      {tapToStart && !fatalError && (
        <button
          type="button"
          aria-label="Start playback"
          onClick={(e) => {
            e.stopPropagation();
            if (videoRef.current) startPlayback(videoRef.current);
          }}
          className="absolute z-20 rounded-full bg-black/65 p-5 text-white backdrop-blur-sm"
        >
          <Play className="h-10 w-10 fill-current pl-0.5" />
        </button>
      )}

      {/* Minimal Netflix Center Transport (naked white glyphs, subtle drop shadow) */}
      {showCenterTransport && (
        <div
          onClick={(e) => e.stopPropagation()}
          onPointerUp={(e) => e.stopPropagation()}
          className="pointer-events-none absolute inset-0 z-20 flex items-center justify-center gap-12 sm:gap-16"
        >
          <button
            type="button"
            aria-label="Rewind 10 seconds"
            onClick={() => skipBy(-10)}
            className="pointer-events-auto relative flex h-16 w-16 items-center justify-center text-white/90 drop-shadow-[0_2px_10px_rgba(0,0,0,0.85)] transition-transform active:scale-90 hover:scale-105 hover:text-white"
          >
            <RotateCcw className="h-11 w-11 stroke-[1.5]" />
            <span className="absolute mt-1 font-mono-tech text-[11px] font-bold">10</span>
          </button>

          <button
            type="button"
            aria-label={playing ? "Pause" : "Play"}
            onClick={togglePlay}
            className="pointer-events-auto flex h-20 w-20 items-center justify-center text-white drop-shadow-[0_4px_14px_rgba(0,0,0,0.9)] transition-transform active:scale-90 hover:scale-105"
          >
            {playing ? (
              <Pause className="h-14 w-14 fill-white stroke-[1]" />
            ) : (
              <Play className="h-14 w-14 fill-white stroke-[1] pl-1" />
            )}
          </button>

          <button
            type="button"
            aria-label="Forward 10 seconds"
            onClick={() => skipBy(10)}
            className="pointer-events-auto relative flex h-16 w-16 items-center justify-center text-white/90 drop-shadow-[0_2px_10px_rgba(0,0,0,0.85)] transition-transform active:scale-90 hover:scale-105 hover:text-white"
          >
            <RotateCw className="h-11 w-11 stroke-[1.5]" />
            <span className="absolute mt-1 font-mono-tech text-[11px] font-bold">10</span>
          </button>
        </div>
      )}

      {/* Screen Lock Unlock Pill */}
      {screenLocked && unlockHintVisible && (
        <div
          onClick={(e) => e.stopPropagation()}
          onPointerUp={(e) => e.stopPropagation()}
          className="absolute bottom-8 left-1/2 z-40 -translate-x-1/2"
        >
          <button
            type="button"
            onClick={() => {
              setScreenLocked(false);
              setUnlockHintVisible(false);
              revealHud();
            }}
            className="inline-flex items-center gap-2 rounded-full bg-white px-5 py-2.5 text-sm font-semibold text-black shadow-2xl transition-transform active:scale-95"
          >
            <Unlock className="h-4 w-4" />
            Tap to Unlock
          </button>
        </div>
      )}

      {/* Buffering Indicator */}
      {(showSpinner || switchingStream || reconnecting || seekingLabel) && !fatalError && (
        <div className="pointer-events-none absolute inset-0 z-20 flex items-center justify-center">
          <div className="flex items-center gap-2.5 rounded-full bg-black/65 px-5 py-2.5 text-sm font-medium text-white backdrop-blur-md">
            <Loader2 className="h-5 w-5 animate-spin text-[#E50914]" />
            {reconnecting
              ? "Reconnecting…"
              : switchingStream
                ? "Switching quality…"
                : seekingLabel ?? "Buffering…"}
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
                {streams.some((s) => s.release_key === activeReleaseKey) && (
                  <button
                    type="button"
                    onClick={() => {
                      const active = streams.find((s) => s.release_key === activeReleaseKey);
                      if (!active) return;
                      reconnectStateRef.current = { count: 0, windowStart: 0 };
                      setFatalError(null);
                      setReconnecting(true);
                      onSelectStream(active, currentTimeRef.current);
                    }}
                    className="mb-2 flex w-full items-center justify-center gap-2 rounded-xl bg-[#E50914] px-4 py-2.5 text-xs font-semibold text-white hover:bg-[#f4121e]"
                  >
                    Reconnect &amp; Resume
                  </button>
                )}
                {streams.some((s) => s.release_key !== activeReleaseKey) && (
                  <>
                    <p className="text-xs font-semibold uppercase tracking-wider text-[#71717A]">
                      Try Another Mirror
                    </p>
                    {streams
                      .filter((s) => s.release_key !== activeReleaseKey)
                      .map((s) => (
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
                  </>
                )}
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
        <div className="pointer-events-none absolute left-1/2 top-14 z-30 -translate-x-1/2">
          <div className="rounded-full bg-black/70 px-4 py-1.5 text-xs font-medium tracking-wide text-white shadow-lg backdrop-blur-md">
            {feedbackBadge}
          </div>
        </div>
      )}

      {/* Up Next Countdown Card */}
      {nextEpisode && onSwitchEpisode && (
        <UpNextOverlay
          visible={nearEnd && !screenLocked}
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

      {/* Top Whisper Scrim HUD (naked icons, zero boxes) */}
      <div
        onClick={(e) => e.stopPropagation()}
        onPointerUp={(e) => e.stopPropagation()}
        className={`stream-top absolute inset-x-0 top-0 z-30 flex items-center justify-between bg-gradient-to-b from-black/65 via-black/25 to-transparent pb-8 transition-opacity duration-300 ${
          showControls ? "opacity-100" : "pointer-events-none opacity-0"
        }`}
      >
        <div className="flex min-w-0 flex-1 items-center gap-2 pr-3">
          <button
            type="button"
            aria-label="Back"
            onClick={() => {
              persistProgress(false);
              onBack();
            }}
            className="flex h-10 w-10 shrink-0 items-center justify-center rounded-full text-white/95 drop-shadow transition-transform active:scale-90 hover:bg-white/10 hover:text-white"
          >
            <ArrowLeft className="h-6 w-6 stroke-[1.8]" />
          </button>
          <div className="min-w-0 flex-1 text-left">
            <h1 className="truncate font-display text-sm font-semibold leading-tight text-white drop-shadow md:text-base">
              {title}
            </h1>
            {subtitleLabel && (
              <p className="truncate text-[11px] leading-tight text-white/70 md:text-xs">
                {subtitleLabel}
              </p>
            )}
          </div>
        </div>

        <div className="flex shrink-0 items-center gap-1">
          {isCompact && (
            <>
              <button
                type="button"
                aria-label={`Screen Fit: ${videoFitLabel(videoFitMode)}`}
                title={`Screen Fit: ${videoFitLabel(videoFitMode)} (tap to switch Smart / Fill / Fit)`}
                onClick={cycleVideoFitMode}
                className="flex h-10 w-10 items-center justify-center rounded-full text-white/95 drop-shadow transition-transform active:scale-90 hover:bg-white/10"
              >
                <Scan className="h-5 w-5 stroke-[1.8]" />
              </button>
              <button
                type="button"
                aria-label={isFullscreen ? "Exit Fullscreen" : "Fullscreen"}
                title={isFullscreen ? "Exit Fullscreen" : "Fullscreen"}
                onClick={toggleFullscreen}
                className="flex h-10 w-10 items-center justify-center rounded-full text-white/95 drop-shadow transition-transform active:scale-90 hover:bg-white/10"
              >
                {isFullscreen ? (
                  <Minimize className="h-5 w-5 stroke-[1.8]" />
                ) : (
                  <Maximize className="h-5 w-5 stroke-[1.8]" />
                )}
              </button>
              <button
                type="button"
                aria-label={`Quality & settings (${qualityButtonLabel})`}
                title={`Quality & settings (${qualityButtonLabel})`}
                onClick={() => {
                  setQualityMenuOpen((p) => !p);
                  setSpeedMenuOpen(false);
                  setAudioMenuOpen(false);
                  setEpisodesOpen(false);
                }}
                className="flex h-10 w-10 items-center justify-center rounded-full text-white/95 drop-shadow transition-transform active:scale-90 hover:bg-white/10"
              >
                <SlidersHorizontal className="h-5 w-5 stroke-[1.8]" />
              </button>
            </>
          )}
        </div>
      </div>

      {/* Non-blocking Fallback Notice */}
      {playerError && (
        <div className="pointer-events-none absolute left-6 top-16 z-20 rounded-md bg-black/75 px-3 py-1 text-xs text-amber-300 backdrop-blur-sm">
          Direct stream fallback ({playerError})
        </div>
      )}

      {/* Floating Quality / Sources / Screen Fit / Download Popover (Slide-over drawer on mobile) */}
      {qualityMenuOpen && !screenLocked && (
        <div
          onClick={(e) => e.stopPropagation()}
          onPointerUp={(e) => e.stopPropagation()}
          className={
            isCompact
              ? "fixed inset-y-0 right-0 z-50 flex w-[min(320px,86vw)] flex-col border-l border-white/10 bg-[#0d0d11]/95 text-white shadow-2xl backdrop-blur-2xl"
              : "stream-quality fixed z-40 w-72 max-w-[calc(100vw-24px)] overflow-y-auto rounded-2xl border border-white/12 bg-[#101014]/94 p-3 shadow-2xl backdrop-blur-2xl"
          }
        >
          {isCompact ? (
            <>
              <div className="flex items-center justify-between border-b border-white/10 px-4 py-3">
                <h2 className="font-display text-sm font-semibold text-white">
                  Playback &amp; Quality
                </h2>
                <button
                  type="button"
                  aria-label="Close quality menu"
                  onClick={() => setQualityMenuOpen(false)}
                  className="rounded-full px-2.5 py-1 text-xs font-medium text-white/70 hover:bg-white/10 hover:text-white"
                >
                  Done
                </button>
              </div>
              <div className="flex-1 overflow-y-auto p-3">{qualityPanelContent}</div>
            </>
          ) : (
            qualityPanelContent
          )}
        </div>
      )}

      {/* Speed Popover */}
      {speedMenuOpen && !screenLocked && (
        <div
          onClick={(e) => e.stopPropagation()}
          onPointerUp={(e) => e.stopPropagation()}
          className="fixed bottom-[4.75rem] left-1/2 z-40 w-44 -translate-x-1/2 rounded-2xl border border-white/12 bg-[#101014]/94 p-2 shadow-2xl backdrop-blur-2xl md:left-auto md:right-[max(12px,env(safe-area-inset-right))] md:translate-x-0"
        >
          <p className="px-2.5 pb-1 text-[11px] font-semibold uppercase tracking-wider text-white/50">
            Playback Speed
          </p>
          <div className="grid grid-cols-3 gap-1">
            {SPEEDS.map((sp) => (
              <button
                key={sp}
                type="button"
                onClick={() => {
                  setPlaybackRate(sp);
                  if (videoRef.current) videoRef.current.playbackRate = sp;
                  setSpeedMenuOpen(false);
                }}
                className={`rounded-lg py-2 font-mono-tech text-xs transition-colors ${
                  playbackRate === sp
                    ? "bg-white font-semibold text-black"
                    : "text-white/80 hover:bg-white/10"
                }`}
              >
                {sp}x
              </button>
            ))}
          </div>
        </div>
      )}

      {/* Subtitles / Audio Popover */}
      <AudioSubtitleMenu
        open={audioMenuOpen && !screenLocked}
        onClose={() => setAudioMenuOpen(false)}
        isCompact={isCompact}
        audioOptions={unifiedAudioOptions}
        onSelectAudio={handleSelectAudio}
        subtitles={mergedSubtitles}
        activeSubtitleId={activeSubtitleId}
        onSelectSubtitle={handleSelectSubtitleOption}
        styles={styles}
        onUpdateStyle={updateStyle}
        onResetStyles={resetStyles}
      />

      {/* In-Player Episodes Slide-Over Drawer */}
      <EpisodesDrawer
        open={episodesOpen && !screenLocked}
        onClose={() => setEpisodesOpen(false)}
        title={title}
        seasons={seasons}
        currentSeason={season}
        currentEpisode={episode}
        onSelectEpisode={(ep) => {
          persistProgress(false);
          onSwitchEpisode?.(ep);
        }}
      />

      {/* Skip Intro / Recap Pill (hidden when any drawer/popover or Up Next is visible) */}
      {activeSkip && !anyMenuOpen && !screenLocked && !fatalError && !nearEnd && (
        <button
          type="button"
          onClick={(e) => {
            e.stopPropagation();
            triggerSkip();
          }}
          onPointerUp={(e) => e.stopPropagation()}
          style={{
            right: "max(16px, env(safe-area-inset-right))",
            bottom: `${Math.max(88, bottomClearancePx + 8)}px`,
          }}
          className="absolute z-30 rounded-md bg-white px-4 py-2 text-sm font-semibold tracking-tight text-black shadow-xl transition-transform hover:scale-[1.02] hover:bg-white/95 active:scale-95"
        >
          {skipLabel(activeSkip.kind)}
        </button>
      )}

      {/* Bottom Whisper Scrim HUD */}
      <div
        ref={bottomBarRef}
        onClick={(e) => e.stopPropagation()}
        onPointerUp={(e) => e.stopPropagation()}
        className={`stream-bottom absolute inset-x-0 bottom-0 z-30 bg-gradient-to-t from-black/82 via-black/38 to-transparent pt-10 transition-opacity duration-300 ${
          showControls ? "opacity-100" : "pointer-events-none opacity-0"
        }`}
      >
        {/* Thin Red/Grey Scrubber Row */}
        <div className="mb-2 flex items-center gap-3">
          <SeekbarWithPreview
            currentTime={currentTime}
            duration={duration}
            bufferedPct={bufferedPct}
            thumbnails={thumbCues}
            thumbJobId={session.thumb_job_id}
            skipSegments={allSkipSegments}
            onSeek={handleSeek}
          />
          <span className="shrink-0 font-mono-tech text-xs text-white/85">
            {isCompact
              ? formatTime(remainingSecs)
              : `${formatTime(currentTime)} / ${formatTime(duration)}`}
          </span>
        </div>

        {isCompact ? (
          /* Mobile Landscape & Portrait: 5 evenly spaced naked icons with tiny 1-word captions */
          <div className="flex items-center justify-around pt-1">
            <button
              type="button"
              onClick={() => {
                setSpeedMenuOpen((p) => !p);
                setQualityMenuOpen(false);
                setAudioMenuOpen(false);
                setEpisodesOpen(false);
              }}
              className="flex flex-col items-center gap-1 px-2 py-1 text-white/90 transition-transform active:scale-90 hover:text-white"
            >
              <Gauge className="h-5 w-5 stroke-[1.6]" />
              <span className="text-[11px] font-medium">
                {playbackRate === 1 ? "Speed" : `${playbackRate}x`}
              </span>
            </button>

            <button
              type="button"
              onClick={() => {
                closeAllMenus();
                setScreenLocked(true);
                revealUnlockHint();
              }}
              className="flex flex-col items-center gap-1 px-2 py-1 text-white/90 transition-transform active:scale-90 hover:text-white"
            >
              <Lock className="h-5 w-5 stroke-[1.6]" />
              <span className="text-[11px] font-medium">Lock</span>
            </button>

            {isSeries && seasons.length > 0 && onSwitchEpisode ? (
              <button
                type="button"
                onClick={() => {
                  setEpisodesOpen((p) => !p);
                  setQualityMenuOpen(false);
                  setAudioMenuOpen(false);
                  setSpeedMenuOpen(false);
                }}
                className="flex flex-col items-center gap-1 px-2 py-1 text-white/90 transition-transform active:scale-90 hover:text-white"
              >
                <Layers className="h-5 w-5 stroke-[1.6]" />
                <span className="text-[11px] font-medium">Episodes</span>
              </button>
            ) : (
              <button
                type="button"
                onClick={() =>
                  setExplicitVideoFitMode(
                    videoFitMode === "auto" ? "fill" : videoFitMode === "fill" ? "fit" : "auto",
                  )
                }
                className="flex flex-col items-center gap-1 px-2 py-1 text-white/90 transition-transform active:scale-90 hover:text-white"
              >
                <Scan className="h-5 w-5 stroke-[1.6]" />
                <span className="text-[11px] font-medium">{videoFitLabel(videoFitMode)}</span>
              </button>
            )}

            <button
              type="button"
              onClick={() => {
                setAudioMenuOpen((p) => !p);
                setQualityMenuOpen(false);
                setSpeedMenuOpen(false);
                setEpisodesOpen(false);
              }}
              className="flex flex-col items-center gap-1 px-2 py-1 text-white/90 transition-transform active:scale-90 hover:text-white"
            >
              <Subtitles className="h-5 w-5 stroke-[1.6]" />
              <span className="whitespace-nowrap text-[10px] font-medium sm:text-[11px]">Audio &amp; Subs</span>
            </button>

            {isSeries && nextEpisode && onSwitchEpisode ? (
              <button
                type="button"
                onClick={() => {
                  persistProgress(false);
                  onSwitchEpisode(nextEpisode);
                }}
                className="flex flex-col items-center gap-1 px-2 py-1 text-white/90 transition-transform active:scale-90 hover:text-white"
              >
                <SkipForward className="h-5 w-5 stroke-[1.6]" />
                <span className="text-[11px] font-medium">Next Ep.</span>
              </button>
            ) : (
              <button
                type="button"
                onClick={toggleFullscreen}
                className="flex flex-col items-center gap-1 px-2 py-1 text-white/90 transition-transform active:scale-90 hover:text-white"
              >
                {isFullscreen ? (
                  <Minimize className="h-5 w-5 stroke-[1.6]" />
                ) : (
                  <Maximize className="h-5 w-5 stroke-[1.6]" />
                )}
                <span className="text-[11px] font-medium">
                  {isFullscreen ? "Exit" : "Fullscreen"}
                </span>
              </button>
            )}
          </div>
        ) : (
          /* Desktop Web: single minimal bottom bar matching approved mockup */
          <div className="flex items-center justify-between gap-4 pt-0.5">
            <div className="flex items-center gap-3">
              <button
                type="button"
                onClick={togglePlay}
                aria-label={playing ? "Pause" : "Play"}
                className="flex h-10 w-10 items-center justify-center rounded-full text-white transition-transform hover:scale-105 hover:bg-white/10 active:scale-95"
              >
                {playing ? (
                  <Pause className="h-6 w-6 fill-white stroke-[1]" />
                ) : (
                  <Play className="h-6 w-6 fill-white stroke-[1] pl-0.5" />
                )}
              </button>

              <button
                type="button"
                onClick={() => skipBy(-10)}
                aria-label="Rewind 10 seconds"
                title="Rewind 10s (J / Left Arrow)"
                className="relative flex h-9 w-9 items-center justify-center rounded-full text-white/90 hover:bg-white/10 hover:text-white"
              >
                <RotateCcw className="h-[26px] w-[26px] stroke-[1.5]" />
                <span className="absolute mt-[1px] font-mono-tech text-[8px] font-bold leading-none">10</span>
              </button>

              <button
                type="button"
                onClick={() => skipBy(10)}
                aria-label="Forward 10 seconds"
                title="Forward 10s (L / Right Arrow)"
                className="relative flex h-9 w-9 items-center justify-center rounded-full text-white/90 hover:bg-white/10 hover:text-white"
              >
                <RotateCw className="h-[26px] w-[26px] stroke-[1.5]" />
                <span className="absolute mt-[1px] font-mono-tech text-[8px] font-bold leading-none">10</span>
              </button>

              <div
                onMouseEnter={() => setVolumeHover(true)}
                onMouseLeave={() => setVolumeHover(false)}
                className="flex items-center gap-1.5"
              >
                <button
                  type="button"
                  onClick={toggleMute}
                  aria-label={muted ? "Unmute" : "Mute"}
                  className="flex h-9 w-9 items-center justify-center rounded-full text-white/90 hover:bg-white/10 hover:text-white"
                >
                  {muted || volume === 0 ? (
                    <VolumeX className="h-5 w-5 stroke-[1.7]" />
                  ) : (
                    <Volume2 className="h-5 w-5 stroke-[1.7]" />
                  )}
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
                  className={`crimson-slider transition-all duration-200 ${
                    volumeHover ? "w-20 opacity-100" : "w-0 opacity-0 pointer-events-none"
                  }`}
                />
              </div>
            </div>



            <div className="flex items-center gap-2">
              {isSeries && nextEpisode && onSwitchEpisode && (
                <button
                  type="button"
                  onClick={() => {
                    persistProgress(false);
                    onSwitchEpisode(nextEpisode);
                  }}
                  aria-label="Next Episode"
                  title={`Next: S${nextEpisode.season}E${nextEpisode.number} ${nextEpisode.title ?? ""}`}
                  className="flex h-9 w-9 items-center justify-center rounded-full text-white/90 hover:bg-white/10 hover:text-white"
                >
                  <SkipForward className="h-5 w-5 stroke-[1.7]" />
                </button>
              )}

              {isSeries && seasons.length > 0 && onSwitchEpisode && (
                <button
                  type="button"
                  onClick={() => {
                    setEpisodesOpen((p) => !p);
                    setQualityMenuOpen(false);
                    setSpeedMenuOpen(false);
                    setAudioMenuOpen(false);
                  }}
                  aria-label="Episodes"
                  title="Episodes"
                  className={`flex h-9 w-9 items-center justify-center rounded-full transition-colors ${
                    episodesOpen ? "bg-white/15 text-white" : "text-white/90 hover:bg-white/10 hover:text-white"
                  }`}
                >
                  <Layers className="h-5 w-5 stroke-[1.7]" />
                </button>
              )}

              <button
                type="button"
                onClick={() => {
                  setAudioMenuOpen((p) => !p);
                  setSpeedMenuOpen(false);
                  setQualityMenuOpen(false);
                  setEpisodesOpen(false);
                }}
                aria-label="Audio & Subtitles"
                title="Audio & Subtitles (C)"
                className={`flex h-9 w-9 items-center justify-center rounded-full transition-colors ${
                  audioMenuOpen ? "bg-white/15 text-white" : "text-white/90 hover:bg-white/10 hover:text-white"
                }`}
              >
                <Subtitles className="h-5 w-5 stroke-[1.7]" />
              </button>

              <button
                type="button"
                aria-label={`Quality & Settings (${qualityButtonLabel})`}
                title={`Quality, Screen Fit, Sources & Download (${qualityButtonLabel})`}
                onClick={() => {
                  setQualityMenuOpen((p) => !p);
                  setSpeedMenuOpen(false);
                  setAudioMenuOpen(false);
                  setEpisodesOpen(false);
                }}
                className={`flex h-9 w-9 items-center justify-center rounded-full transition-colors ${
                  qualityMenuOpen ? "bg-white/15 text-white" : "text-white/90 hover:bg-white/10 hover:text-white"
                }`}
              >
                <Settings className="h-5 w-5 stroke-[1.7]" />
              </button>

              <button
                type="button"
                aria-label={`Screen Fit: ${videoFitLabel(videoFitMode)}`}
                title={`Screen Fit: ${videoFitLabel(videoFitMode)} (Smart / Fill / Fit)`}
                onClick={cycleVideoFitMode}
                className={`flex h-9 items-center gap-1 rounded-full px-2 font-mono-tech text-xs font-medium transition-colors ${
                  videoFitMode === "fill" || videoTransformScale > 1.01
                    ? "bg-white/15 text-white"
                    : "text-white/90 hover:bg-white/10 hover:text-white"
                }`}
              >
                <Scan className="h-[18px] w-[18px] stroke-[1.7]" />
                <span className="hidden lg:inline">{videoFitLabel(videoFitMode)}</span>
              </button>

              <button
                type="button"
                aria-label="Playback Speed"
                title="Playback Speed"
                onClick={() => {
                  setSpeedMenuOpen((p) => !p);
                  setQualityMenuOpen(false);
                  setAudioMenuOpen(false);
                  setEpisodesOpen(false);
                }}
                className={`flex h-9 items-center justify-center rounded-full px-2 font-mono-tech text-xs font-semibold transition-colors ${
                  speedMenuOpen ? "bg-white/15 text-white" : "text-white/90 hover:bg-white/10 hover:text-white"
                }`}
              >
                {playbackRate === 1 ? <Gauge className="h-5 w-5 stroke-[1.7]" /> : `${playbackRate}x`}
              </button>

              <button
                type="button"
                onClick={toggleFullscreen}
                aria-label="Toggle Fullscreen"
                title="Fullscreen (F)"
                className="flex h-9 w-9 items-center justify-center rounded-full text-white/90 hover:bg-white/10 hover:text-white"
              >
                {isFullscreen ? (
                  <Minimize className="h-5 w-5 stroke-[1.7]" />
                ) : (
                  <Maximize className="h-5 w-5 stroke-[1.7]" />
                )}
              </button>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
