import { useEffect, useMemo, useRef, useState } from "react";
import { Loader2 } from "lucide-react";
import { apiUrl } from "../../api/client";
import {
  findNearestThumbnail,
  findThumbnailAtTime,
  type ThumbnailCue,
} from "../../utils/vttParser";
import { formatTime } from "../../utils/format";
import type { SkipSegment } from "./skipSegments";

interface SeekbarWithPreviewProps {
  currentTime: number;
  duration: number;
  bufferedPct: number;
  thumbnails: ThumbnailCue[];
  thumbJobId?: string | null;
  skipSegments?: SkipSegment[];
  onSeek: (seconds: number) => void;
}

const PREVIEW_BUCKET_SECS = 5;
const PREVIEW_WIDTH_PX = 192;
const PREVIEW_HEIGHT_PX = 108;
const NEAREST_THUMB_MAX_DELTA_SECS = 12;
const MAX_FRAME_CACHE_ENTRIES = 40;

function SpritePreviewFrame({ cue }: { cue: ThumbnailCue }) {
  const safeW = Math.max(cue.w, 1);
  const safeH = Math.max(cue.h, 1);
  const scale = Math.min(PREVIEW_WIDTH_PX / safeW, PREVIEW_HEIGHT_PX / safeH);

  return (
    <div className="flex h-[108px] w-[192px] items-center justify-center overflow-hidden bg-[#111218]">
      <div
        style={{
          width: `${Math.round(safeW * scale)}px`,
          height: `${Math.round(safeH * scale)}px`,
        }}
        className="overflow-hidden"
      >
        <div
          style={{
            width: `${safeW}px`,
            height: `${safeH}px`,
            backgroundImage: `url(${apiUrl(cue.imageUrl)})`,
            backgroundPosition: `-${cue.x}px -${cue.y}px`,
            backgroundRepeat: "no-repeat",
            transform: `scale(${scale})`,
            transformOrigin: "top left",
          }}
        />
      </div>
    </div>
  );
}

export function SeekbarWithPreview({
  currentTime,
  duration,
  bufferedPct,
  thumbnails,
  thumbJobId,
  skipSegments = [],
  onSeek,
}: SeekbarWithPreviewProps) {
  const barRef = useRef<HTMLDivElement>(null);
  const frameCacheRef = useRef<Map<number, string>>(new Map());
  const failedSpriteUrlsRef = useRef<Set<string>>(new Set());
  const loadedSpriteUrlsRef = useRef<Set<string>>(new Set());
  const inflightSpriteUrlsRef = useRef<Set<string>>(new Set());
  const [failedSpriteRev, setFailedSpriteRev] = useState(0);
  const [hoverX, setHoverX] = useState<number | null>(null);
  const [hoverTime, setHoverTime] = useState<number | null>(null);
  const [barWidth, setBarWidth] = useState<number>(0);
  const [dragging, setDragging] = useState(false);
  const [liveFrameUrl, setLiveFrameUrl] = useState<string | null>(null);
  const [frameLoading, setFrameLoading] = useState(false);
  const [frameFailed, setFrameFailed] = useState(false);

  const safeDuration = Math.max(duration, 0.01);
  const displayTime = dragging && hoverTime !== null ? hoverTime : currentTime;
  const progressPct = Math.min(100, Math.max(0, (displayTime / safeDuration) * 100));
  const markers = useMemo(
    () =>
      duration > 0
        ? skipSegments
            .filter((s) => (s.kind === "intro" || s.kind === "recap") && s.end_secs > s.start_secs)
            .map((s) => ({
              key: `${s.kind}-${Math.round(s.start_secs)}`,
              left: Math.max(0, Math.min(100, (s.start_secs / safeDuration) * 100)),
              width: Math.max(0.4, Math.min(100, ((s.end_secs - s.start_secs) / safeDuration) * 100)),
            }))
        : [],
    [duration, safeDuration, skipSegments],
  );

  useEffect(() => {
    for (const objectUrl of frameCacheRef.current.values()) {
      URL.revokeObjectURL(objectUrl);
    }
    frameCacheRef.current.clear();
    failedSpriteUrlsRef.current.clear();
    loadedSpriteUrlsRef.current.clear();
    inflightSpriteUrlsRef.current.clear();
    setFailedSpriteRev((r) => r + 1);
    setLiveFrameUrl(null);
    setFrameLoading(false);
    setFrameFailed(false);
  }, [thumbJobId]);

  useEffect(() => {
    const cache = frameCacheRef.current;
    return () => {
      for (const objectUrl of cache.values()) {
        URL.revokeObjectURL(objectUrl);
      }
      cache.clear();
    };
  }, []);

  const validThumbnails = useMemo(
    () => thumbnails.filter((cue) => !failedSpriteUrlsRef.current.has(apiUrl(cue.imageUrl))),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [thumbnails, failedSpriteRev],
  );

  const thumb = hoverTime !== null ? findThumbnailAtTime(validThumbnails, hoverTime) : null;
  const nearestThumb =
    hoverTime !== null && !thumb
      ? findNearestThumbnail(validThumbnails, hoverTime, NEAREST_THUMB_MAX_DELTA_SECS)
      : null;

  const activeSpriteUrl = thumb?.imageUrl
    ? apiUrl(thumb.imageUrl)
    : nearestThumb?.imageUrl
      ? apiUrl(nearestThumb.imageUrl)
      : null;

  // Preload and decode hovered sprite sheets so broken sprites fail cleanly and fall back to frame/nearest.
  useEffect(() => {
    if (!activeSpriteUrl) return;
    if (
      loadedSpriteUrlsRef.current.has(activeSpriteUrl) ||
      failedSpriteUrlsRef.current.has(activeSpriteUrl) ||
      inflightSpriteUrlsRef.current.has(activeSpriteUrl)
    ) {
      return;
    }

    let cancelled = false;
    inflightSpriteUrlsRef.current.add(activeSpriteUrl);
    const img = new Image();
    img.src = activeSpriteUrl;

    const markFailed = () => {
      inflightSpriteUrlsRef.current.delete(activeSpriteUrl);
      if (cancelled) return;
      failedSpriteUrlsRef.current.add(activeSpriteUrl);
      setFailedSpriteRev((r) => r + 1);
    };

    const markLoaded = () => {
      inflightSpriteUrlsRef.current.delete(activeSpriteUrl);
      if (cancelled) return;
      loadedSpriteUrlsRef.current.add(activeSpriteUrl);
    };

    img.onload = () => {
      if (typeof img.decode === "function") {
        img.decode().then(markLoaded).catch(markFailed);
      } else {
        markLoaded();
      }
    };
    img.onerror = markFailed;

    return () => {
      cancelled = true;
      inflightSpriteUrlsRef.current.delete(activeSpriteUrl);
    };
  }, [activeSpriteUrl]);

  const hoverBucket =
    hoverTime !== null && !thumb && thumbJobId
      ? Math.floor(hoverTime / PREVIEW_BUCKET_SECS) * PREVIEW_BUCKET_SECS
      : null;

  // Debounce and abort superseded preview requests so stale seeks never saturate the backend extractor.
  useEffect(() => {
    if (hoverBucket === null || !thumbJobId) {
      setLiveFrameUrl(null);
      setFrameLoading(false);
      setFrameFailed(false);
      return;
    }

    const cache = frameCacheRef.current;
    const cached = cache.get(hoverBucket);
    if (cached) {
      // Refresh LRU insertion order.
      cache.delete(hoverBucket);
      cache.set(hoverBucket, cached);
      setLiveFrameUrl(cached);
      setFrameLoading(false);
      setFrameFailed(false);
      return;
    }

    const controller = new AbortController();
    let cancelled = false;
    setLiveFrameUrl(null);
    setFrameLoading(true);
    setFrameFailed(false);
    const timer = window.setTimeout(async () => {
      const url = apiUrl(`/api/thumbs/frame/${encodeURIComponent(thumbJobId)}?t=${hoverBucket}`);
      try {
        const res = await fetch(url, { credentials: "include", signal: controller.signal });
        if (res.status === 204) {
          if (!cancelled) {
            setLiveFrameUrl(null);
            setFrameLoading(false);
            setFrameFailed(true);
          }
          return;
        }
        if (!res.ok) {
          throw new Error(`HTTP ${res.status}`);
        }
        const blob = await res.blob();
        if (cancelled || blob.size === 0) {
          if (!cancelled) {
            setFrameLoading(false);
            setFrameFailed(true);
          }
          return;
        }
        const objectUrl = URL.createObjectURL(blob);
        const existing = cache.get(hoverBucket);
        if (existing) {
          cache.delete(hoverBucket);
          URL.revokeObjectURL(existing);
        }
        while (cache.size >= MAX_FRAME_CACHE_ENTRIES) {
          const oldestKey = cache.keys().next().value;
          if (oldestKey === undefined) break;
          const oldestUrl = cache.get(oldestKey);
          cache.delete(oldestKey);
          if (oldestUrl) {
            URL.revokeObjectURL(oldestUrl);
          }
        }
        cache.set(hoverBucket, objectUrl);
        setLiveFrameUrl(objectUrl);
        setFrameLoading(false);
        setFrameFailed(false);
      } catch {
        if (cancelled || controller.signal.aborted) return;
        setLiveFrameUrl(null);
        setFrameLoading(false);
        setFrameFailed(true);
      }
    }, 180);

    return () => {
      cancelled = true;
      window.clearTimeout(timer);
      controller.abort();
    };
  }, [hoverBucket, thumbJobId]);

  const computeFromPointer = (clientX: number) => {
    const rect = barRef.current?.getBoundingClientRect();
    if (!rect || rect.width <= 0) return null;
    const ratio = Math.min(1, Math.max(0, (clientX - rect.left) / rect.width));
    return {
      pct: ratio * 100,
      time: ratio * safeDuration,
      width: rect.width,
    };
  };

  const resetPointerState = () => {
    setDragging(false);
    setHoverX(null);
    setHoverTime(null);
  };

  const previewLeftStyle = (() => {
    if (hoverX === null) return "50%";
    const halfCard = PREVIEW_WIDTH_PX / 2 + 4;
    if (barWidth > halfCard * 2) {
      const rawPx = (hoverX / 100) * barWidth;
      const clampedPx = Math.min(barWidth - halfCard, Math.max(halfCard, rawPx));
      return `${clampedPx}px`;
    }
    return `${Math.min(90, Math.max(10, hoverX))}%`;
  })();

  const showPreviewBox = Boolean(thumb || nearestThumb || thumbJobId);

  return (
    <div className="relative min-w-0 flex-1 select-none">
      {hoverTime !== null && hoverX !== null && (
        <div
          style={{ left: previewLeftStyle }}
          className="pointer-events-none absolute bottom-6 z-30 -translate-x-1/2"
        >
          <div className="overflow-hidden rounded-xl border border-white/25 bg-[#131317] shadow-2xl shadow-black/90">
            {showPreviewBox && (
              <div className="relative h-[108px] w-[192px] overflow-hidden bg-gradient-to-br from-[#1B1D26] to-[#111218]">
                {thumb ? (
                  <SpritePreviewFrame cue={thumb} />
                ) : liveFrameUrl ? (
                  <img
                    src={liveFrameUrl}
                    alt={`Preview at ${formatTime(hoverTime)}`}
                    onError={() => {
                      setLiveFrameUrl(null);
                      setFrameFailed(true);
                    }}
                    className="h-full w-full object-cover"
                  />
                ) : nearestThumb ? (
                  <>
                    <SpritePreviewFrame cue={nearestThumb} />
                    <div className="absolute right-1.5 top-1.5 flex items-center gap-1 rounded-md border border-white/15 bg-black/70 px-1.5 py-0.5 text-[10px] font-medium tracking-wide text-white/85 backdrop-blur-sm">
                      {frameLoading && <Loader2 className="h-2.5 w-2.5 animate-spin text-white/80" />}
                      <span>Nearby</span>
                    </div>
                  </>
                ) : (
                  <div className="flex h-full w-full flex-col items-center justify-center gap-1.5 bg-gradient-to-br from-[#1B1D26] to-[#111218] px-3 text-center backdrop-blur-md">
                    {frameLoading && <Loader2 className="h-4 w-4 animate-spin text-white/75" />}
                    <span className="text-[11px] font-medium tracking-wide text-white/70">
                      {frameLoading
                        ? "Fetching preview…"
                        : frameFailed
                          ? "Play to cache preview"
                          : "Fetching preview…"}
                    </span>
                  </div>
                )}
              </div>
            )}
            <div className="bg-black/90 px-3 py-1 text-center font-mono-tech text-xs font-semibold text-white">
              {formatTime(hoverTime)}
            </div>
          </div>
        </div>
      )}

      <div
        ref={barRef}
        role="slider"
        aria-label="Seek timeline"
        aria-valuemin={0}
        aria-valuemax={Math.round(safeDuration)}
        aria-valuenow={Math.round(currentTime)}
        tabIndex={0}
        onPointerMove={(e) => {
          const calc = computeFromPointer(e.clientX);
          if (!calc) return;
          setBarWidth(calc.width);
          setHoverX(calc.pct);
          setHoverTime(calc.time);
        }}
        onPointerLeave={() => {
          if (!dragging) {
            setHoverX(null);
            setHoverTime(null);
          }
        }}
        onPointerDown={(e) => {
          e.currentTarget.setPointerCapture(e.pointerId);
          setDragging(true);
          const calc = computeFromPointer(e.clientX);
          if (calc) {
            setBarWidth(calc.width);
            setHoverX(calc.pct);
            setHoverTime(calc.time);
          }
        }}
        onPointerUp={(e) => {
          try {
            if (e.currentTarget.hasPointerCapture(e.pointerId)) {
              e.currentTarget.releasePointerCapture(e.pointerId);
            }
          } catch {
            // ignore release errors
          }
          if (dragging) {
            const calc = computeFromPointer(e.clientX);
            if (calc) {
              onSeek(calc.time);
            }
          }
          resetPointerState();
        }}
        onPointerCancel={resetPointerState}
        onLostPointerCapture={resetPointerState}
        className="group/bar relative flex touch-none h-6 cursor-pointer items-center"
      >
        <div className="relative h-[3px] w-full overflow-hidden rounded-full bg-white/25 transition-all group-hover/bar:h-[5px]">
          <div
            className="absolute inset-y-0 left-0 bg-white/35"
            style={{ width: `${Math.min(100, Math.max(0, bufferedPct))}%` }}
          />
          {hoverX !== null && (
            <div
              className="absolute inset-y-0 left-0 bg-white/25"
              style={{ width: `${hoverX}%` }}
            />
          )}
          {markers.map((m) => (
            <div
              key={m.key}
              className="pointer-events-none absolute inset-y-0 bg-amber-300/75"
              style={{ left: `${m.left}%`, width: `${m.width}%` }}
            />
          ))}
          <div
            className="absolute inset-y-0 left-0 bg-[#E50914]"
            style={{ width: `${progressPct}%` }}
          />
        </div>

        <div
          style={{ left: `${progressPct}%` }}
          className="absolute h-3.5 w-3.5 -translate-x-1/2 rounded-full bg-[#E50914] shadow-md shadow-black/80 transition-transform group-hover/bar:scale-125"
        />
      </div>
    </div>
  );
}
