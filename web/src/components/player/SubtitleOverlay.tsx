import { useEffect, useMemo, useRef, useState } from "react";
import JASSUB from "jassub";
import { apiUrl } from "../../api/client";
import type { SubtitleOption, SubtitleStyleSettings } from "../../types/api";
import { parseWebVttCues, type VttCue } from "../../utils/vttParser";

interface SubtitleOverlayProps {
  videoRef: React.RefObject<HTMLVideoElement | null>;
  activeSubtitle: SubtitleOption | null;
  currentTime: number;
  startOffsetSecs?: number;
  styles: SubtitleStyleSettings;
  controlsVisible?: boolean;
  bottomClearancePx?: number;
  onAssFallback?: () => void;
  onCuesLoaded?: (cues: VttCue[]) => void;
}

function findActiveCues(
  cues: VttCue[],
  prefixMaxEnd: number[],
  effectiveTime: number,
): VttCue[] {
  if (!cues.length || !Number.isFinite(effectiveTime)) return [];
  let lo = 0;
  let hi = cues.length - 1;
  let right = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (cues[mid].startSecs <= effectiveTime) {
      right = mid;
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }
  if (right === -1) return [];

  const matches: VttCue[] = [];
  for (let i = right; i >= 0; i -= 1) {
    if (prefixMaxEnd[i] < effectiveTime) break;
    const c = cues[i];
    if (effectiveTime >= c.startSecs && effectiveTime <= c.endSecs) {
      matches.push(c);
    }
  }
  matches.reverse();
  return matches;
}

export function SubtitleOverlay({
  videoRef,
  activeSubtitle,
  currentTime,
  startOffsetSecs = 0,
  styles,
  controlsVisible = false,
  bottomClearancePx,
  onAssFallback,
  onCuesLoaded,
}: SubtitleOverlayProps) {
  const [cues, setCues] = useState<VttCue[]>([]);
  const [assFailedUrl, setAssFailedUrl] = useState<string | null>(null);
  const canvasContainerRef = useRef<HTMLDivElement | null>(null);
  const jassubRef = useRef<JASSUB | null>(null);
  const vttSeqRef = useRef(0);
  const onAssFallbackRef = useRef(onAssFallback);
  const onCuesLoadedRef = useRef(onCuesLoaded);
  const syncOffsetRef = useRef(styles.syncOffsetSecs);
  const startOffsetRef = useRef(startOffsetSecs);

  onAssFallbackRef.current = onAssFallback;
  onCuesLoadedRef.current = onCuesLoaded;
  syncOffsetRef.current = styles.syncOffsetSecs;
  startOffsetRef.current = startOffsetSecs;

  const wantsAss = Boolean(
    activeSubtitle &&
      activeSubtitle.ass_url &&
      (activeSubtitle.format === "ass" || activeSubtitle.format === "ssa"),
  );
  const isAssMode = Boolean(
    wantsAss && activeSubtitle?.ass_url && assFailedUrl !== activeSubtitle.ass_url,
  );
  const vttUrl = activeSubtitle?.vtt_url ?? "";
  const isSessionRelative = Boolean(
    activeSubtitle && !isAssMode && vttUrl.startsWith("/api/player/"),
  );

  useEffect(() => {
    onCuesLoadedRef.current?.(cues);
  }, [cues]);

  // Reset ASS failure state whenever the selected subtitle changes
  useEffect(() => {
    setAssFailedUrl(null);
  }, [activeSubtitle?.id, activeSubtitle?.ass_url]);

  // Load VTT cues with AbortController + monotonic sequence guard so older polls never overwrite newer cues.
  useEffect(() => {
    if (!activeSubtitle || isAssMode || !vttUrl) {
      vttSeqRef.current += 1;
      setCues([]);
      return;
    }

    let cancelled = false;
    let activeController: AbortController | null = null;
    setCues([]);

    const load = () => {
      if (activeController) {
        activeController.abort();
      }
      const controller = new AbortController();
      activeController = controller;
      const seq = ++vttSeqRef.current;

      fetch(apiUrl(vttUrl), {
        credentials: "include",
        cache: isSessionRelative ? "no-store" : "default",
        signal: controller.signal,
      })
        .then(async (res) => {
          if (cancelled || seq !== vttSeqRef.current) return;
          if (res.status === 404) {
            setCues([]);
            return;
          }
          if (!res.ok) return;
          const text = await res.text();
          if (cancelled || seq !== vttSeqRef.current) return;
          setCues(parseWebVttCues(text));
        })
        .catch(() => {
          if (cancelled || controller.signal.aborted || seq !== vttSeqRef.current) return;
          if (!isSessionRelative) setCues([]);
        });
    };

    load();
    const timer = isSessionRelative ? window.setInterval(load, 2000) : null;
    return () => {
      cancelled = true;
      vttSeqRef.current += 1;
      if (activeController) activeController.abort();
      if (timer !== null) window.clearInterval(timer);
    };
  }, [activeSubtitle?.id, vttUrl, isAssMode, isSessionRelative, startOffsetSecs]);

  // Mount or teardown JASSUB using a freshly created <canvas> per mount (never reuse a transferred canvas).
  useEffect(() => {
    const video = videoRef.current;
    const container = canvasContainerRef.current;
    const assUrl = activeSubtitle?.ass_url ?? null;

    if (!isAssMode || !assUrl || !video || !container) {
      if (jassubRef.current) {
        const prev = jassubRef.current;
        jassubRef.current = null;
        prev.destroy().catch(() => undefined);
      }
      container?.replaceChildren();
      return;
    }

    let disposed = false;
    container.replaceChildren();
    const canvas = document.createElement("canvas");
    canvas.style.position = "absolute";
    canvas.style.pointerEvents = "none";
    container.appendChild(canvas);

    let instance: JASSUB | null = null;

    const triggerFallback = (err: unknown) => {
      console.warn("JASSUB initialization failed; falling back to VTT:", err);
      if (disposed) return;
      disposed = true;
      if (instance) {
        const failing = instance;
        instance = null;
        if (jassubRef.current === failing) {
          jassubRef.current = null;
        }
        failing
          .destroy()
          .catch(() => undefined)
          .finally(() => {
            canvas.remove();
          });
      } else {
        canvas.remove();
      }
      setAssFailedUrl(assUrl);
      onAssFallbackRef.current?.();
    };

    try {
      // Omit workerUrl/wasmUrl/modernWasmUrl overrides so Vite bundles JASSUB's worker & assets cleanly.
      instance = new JASSUB({
        video,
        canvas,
        subUrl: apiUrl(assUrl),
        timeOffset: startOffsetRef.current - syncOffsetRef.current,
      });
      jassubRef.current = instance;
      instance.ready.catch((err) => {
        if (!disposed) {
          triggerFallback(err);
        }
      });
    } catch (err) {
      triggerFallback(err);
    }

    return () => {
      if (disposed) return;
      disposed = true;
      const current = instance;
      instance = null;
      if (current) {
        if (jassubRef.current === current) {
          jassubRef.current = null;
        }
        current
          .destroy()
          .catch(() => undefined)
          .finally(() => {
            canvas.remove();
          });
      } else {
        canvas.remove();
      }
    };
  }, [isAssMode, activeSubtitle?.ass_url, videoRef]);

  useEffect(() => {
    if (jassubRef.current) {
      jassubRef.current.timeOffset = startOffsetSecs - styles.syncOffsetSecs;
    }
  }, [startOffsetSecs, styles.syncOffsetSecs]);

  const prefixMaxEnd = useMemo(() => {
    const maxEnds = new Array<number>(cues.length);
    let maxSoFar = -Infinity;
    for (let i = 0; i < cues.length; i += 1) {
      if (cues[i].endSecs > maxSoFar) {
        maxSoFar = cues[i].endSecs;
      }
      maxEnds[i] = maxSoFar;
    }
    return maxEnds;
  }, [cues]);

  const activeCues = useMemo(() => {
    if (!cues.length || isAssMode) return [];
    const baseTime = isSessionRelative ? currentTime - startOffsetSecs : currentTime;
    const effective = baseTime - styles.syncOffsetSecs;
    return findActiveCues(cues, prefixMaxEnd, effective);
  }, [cues, prefixMaxEnd, currentTime, startOffsetSecs, styles.syncOffsetSecs, isAssMode, isSessionRelative]);

  if (!activeSubtitle) return null;

  const textShadow =
    styles.edgeStyle === "drop-shadow"
      ? "0 2px 6px rgba(0,0,0,0.95), 0 0 2px rgba(0,0,0,0.9)"
      : styles.edgeStyle === "outline"
        ? "-1.5px -1.5px 0 #000, 1.5px -1.5px 0 #000, -1.5px 1.5px 0 #000, 1.5px 1.5px 0 #000"
        : "none";

  const resolvedClearancePx = controlsVisible ? Math.max(bottomClearancePx ?? 108, 0) : 0;
  const bottomValue = controlsVisible
    ? `max(${styles.verticalOffsetPct}%, calc(${resolvedClearancePx}px + env(safe-area-inset-bottom, 0px)))`
    : `max(${styles.verticalOffsetPct}%, env(safe-area-inset-bottom, 0px))`;

  const alignStyle: React.CSSProperties =
    styles.verticalAlign === "top"
      ? { top: `max(${styles.verticalOffsetPct}%, env(safe-area-inset-top, 0px))` }
      : styles.verticalAlign === "center"
        ? { top: "50%", transform: "translateY(-50%)" }
        : { bottom: bottomValue };

  return (
    <div className="pointer-events-none absolute inset-0 z-10 overflow-hidden">
      <div
        ref={canvasContainerRef}
        className={`relative h-full w-full ${isAssMode ? "block" : "hidden"}`}
      />

      {!isAssMode && activeCues.length > 0 && (
        <div
          style={alignStyle}
          className="absolute left-0 right-0 flex flex-col items-center justify-center px-6 text-center transition-all duration-150"
        >
          <div
            style={{
              fontSize: `${styles.fontSizePx}px`,
              lineHeight: 1.32,
              color: styles.textColor,
              backgroundColor:
                styles.bgOpacity > 0.01 ? `rgba(11, 11, 15, ${styles.bgOpacity})` : "transparent",
              textShadow,
            }}
            className="max-w-4xl whitespace-pre-line rounded-lg px-4 py-1.5 font-medium tracking-wide"
          >
            {activeCues.map((c, idx) => (
              <div key={`${c.startSecs}-${idx}`}>{c.text.replace(/<[^>]+>/g, "")}</div>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}
