import { Check, Download, Loader2 } from "lucide-react";
import type shaka from "shaka-player";
import type { StreamOption } from "../../types/api";
import { formatBytes } from "../../utils/format";
import type { VideoFitMode } from "./videoFit";

interface QualitySelectorListProps {
  streams?: StreamOption[];
  activeReleaseKey?: string | null;
  switchingStream?: boolean;
  onSelectStream?: (stream: StreamOption) => void;
  uniqueHeights: number[];
  variantTracks?: shaka.extern.Track[];
  selectedHeight: number | null;
  qualityLocked?: boolean;
  activeAbrHeight: number | null;
  nativeHeight: number | null;
  nativeSize?: { w: number; h: number };
  sessionSourceHeight?: number | null;
  sessionQualityMode?: string | null;
  isHlsTranscode?: boolean;
  onSelectAutoAbr: () => void;
  onSelectAbrHeight: (height: number) => void;
  onSelectQualityMode?: (mode: "adaptive" | "original", ceilingHeight: number | null) => void;
  videoFitMode?: VideoFitMode;
  onSetVideoFitMode?: (mode: VideoFitMode) => void;
  viewer?: boolean;
  onQueueDownload?: (stream: StreamOption) => void;
  downloadQueuedKey?: string | null;
}

export function getDisplayTierHeight(height: number, tracks: shaka.extern.Track[] = []): number {
  const maxWidth = tracks
    .filter((t) => t.height === height && typeof t.width === "number")
    .reduce((acc, t) => Math.max(acc, t.width ?? 0), 0);
  if (maxWidth >= 3200 || height >= 1800) return 2160;
  if (maxWidth >= 1600 || height >= 900) return 1080;
  if (maxWidth >= 1000 || height >= 600) return 720;
  if (maxWidth >= 760 || height >= 420) return 480;
  if (maxWidth >= 500 || height >= 300) return 360;
  return height;
}

function formatTierLabel(tier: number): string {
  return tier >= 2160 ? "2160p (4K)" : `${tier}p`;
}

function formatMbps(tracks: shaka.extern.Track[], height: number): string | null {
  const maxBps = tracks
    .filter((t) => t.height === height && typeof t.bandwidth === "number")
    .reduce((acc, t) => Math.max(acc, t.bandwidth ?? 0), 0);
  if (maxBps <= 0) return null;
  return `${(maxBps / 1_000_000).toFixed(1)} Mbps`;
}

function formatStreamDetails(s: StreamOption): string {
  const qualityNorm = s.quality.trim().toLowerCase();
  const codecNorm = (s.codec ?? "").trim().toLowerCase();
  const srcNorm = s.source_label.trim().toLowerCase();
  const redundant =
    srcNorm === qualityNorm ||
    srcNorm === `${qualityNorm} ${codecNorm}`.trim() ||
    srcNorm === `${qualityNorm} · ${codecNorm}`.trim();

  const parts: string[] = [];
  if (s.codec) parts.push(s.codec);
  const bytesLabel = formatBytes(s.size_bytes);
  if (bytesLabel) parts.push(bytesLabel);
  if (s.source_label && !redundant) parts.push(s.source_label);
  if (s.is_preview_sample) parts.push("Sample");
  return parts.join(" · ");
}

const FIT_OPTIONS: { value: VideoFitMode; label: string }[] = [
  { value: "auto", label: "Smart" },
  { value: "fill", label: "Fill" },
  { value: "fit", label: "Fit" },
];

export function QualitySelectorList({
  streams = [],
  activeReleaseKey,
  switchingStream = false,
  onSelectStream,
  uniqueHeights,
  variantTracks = [],
  selectedHeight,
  qualityLocked = false,
  activeAbrHeight,
  nativeHeight,
  nativeSize,
  sessionSourceHeight,
  sessionQualityMode,
  isHlsTranscode = false,
  onSelectAutoAbr,
  onSelectAbrHeight,
  onSelectQualityMode,
  videoFitMode = "auto",
  onSetVideoFitMode,
  viewer = false,
  onQueueDownload,
  downloadQueuedKey = null,
}: QualitySelectorListProps) {
  const playingRaw = nativeHeight ?? activeAbrHeight;
  const playingTier = playingRaw ? getDisplayTierHeight(playingRaw, variantTracks) : null;
  const has4kRung = uniqueHeights.some((h) => getDisplayTierHeight(h, variantTracks) >= 2160);
  const canSwitchTo4kOriginal =
    Boolean(onSelectQualityMode) &&
    isHlsTranscode &&
    (sessionSourceHeight ?? 0) >= 2160 &&
    sessionQualityMode !== "original" &&
    !has4kRung;
  const isOriginalHlsLocked =
    Boolean(onSelectQualityMode) &&
    isHlsTranscode &&
    sessionQualityMode === "original" &&
    (sessionSourceHeight ?? 0) >= 720 &&
    uniqueHeights.length <= 1;
  const canSwitchToAdaptive = isOriginalHlsLocked;
  const autoSelected = !isOriginalHlsLocked && (!qualityLocked || selectedHeight === null);
  const downloadableStreams = streams.filter((s) => !s.is_preview_sample);
  const dimsLabel =
    nativeSize && nativeSize.w > 0 && nativeSize.h > 0
      ? `${nativeSize.w}×${nativeSize.h}`
      : playingTier
        ? formatTierLabel(playingTier)
        : null;

  return (
    <div className="space-y-3 text-white">
      <div>
        <div className="mb-1.5 flex items-baseline justify-between px-2">
          <h2 className="text-[11px] font-semibold uppercase tracking-wider text-white/50">
            Quality
          </h2>
          {dimsLabel && (
            <span className="font-mono-tech text-[10px] text-white/45">{dimsLabel}</span>
          )}
        </div>
        {uniqueHeights.length > 1 || canSwitchTo4kOriginal || canSwitchToAdaptive ? (
          <div className="space-y-0.5">
            <button
              type="button"
              disabled={switchingStream}
              aria-pressed={autoSelected}
              onClick={() => {
                if (canSwitchToAdaptive && onSelectQualityMode) {
                  onSelectQualityMode("adaptive", null);
                } else {
                  onSelectAutoAbr();
                }
              }}
              className={`flex min-h-9 w-full items-center justify-between rounded-lg px-2.5 text-left text-[13px] transition-colors disabled:opacity-50 ${
                autoSelected ? "bg-white/10 font-medium text-white" : "text-white/80 hover:bg-white/8"
              }`}
            >
              <span>
                Auto
                <span className="ml-1.5 text-[11px] font-normal text-white/45">Adaptive</span>
              </span>
              {autoSelected && <Check className="h-4 w-4 shrink-0 text-[#E50914]" />}
            </button>

            {canSwitchTo4kOriginal && (
              <button
                type="button"
                disabled={switchingStream}
                aria-pressed={false}
                onClick={() => onSelectQualityMode?.("original", null)}
                className="flex min-h-9 w-full items-center justify-between rounded-lg px-2.5 text-left text-[13px] text-white/80 transition-colors hover:bg-white/8 disabled:opacity-50"
              >
                <span>
                  2160p (4K)
                  <span className="ml-1.5 text-[11px] text-white/45">Original</span>
                </span>
              </button>
            )}

            {isOriginalHlsLocked && (
              <button
                type="button"
                disabled={switchingStream}
                aria-pressed
                onClick={() => onSelectQualityMode?.("original", null)}
                className="flex min-h-9 w-full items-center justify-between rounded-lg bg-white/10 px-2.5 text-left text-[13px] font-medium text-white transition-colors disabled:opacity-50"
              >
                <span>
                  {formatTierLabel(sessionSourceHeight ?? playingTier ?? 2160)}
                  <span className="ml-1.5 text-[11px] font-normal text-white/45">Original</span>
                </span>
                <Check className="h-4 w-4 shrink-0 text-[#E50914]" />
              </button>
            )}

            {uniqueHeights.length > 1 &&
              uniqueHeights.map((height) => {
                const tier = getDisplayTierHeight(height, variantTracks);
                const mbps = formatMbps(variantTracks, height);
                const lockedActive = !isOriginalHlsLocked && qualityLocked && selectedHeight === height;
                return (
                  <button
                    key={height}
                    type="button"
                    disabled={switchingStream}
                    aria-pressed={lockedActive}
                    onClick={() => onSelectAbrHeight(height)}
                    className={`flex min-h-9 w-full items-center justify-between rounded-lg px-2.5 text-left text-[13px] transition-colors disabled:opacity-50 ${
                      lockedActive ? "bg-white/10 font-medium text-white" : "text-white/80 hover:bg-white/8"
                    }`}
                  >
                    <span>
                      {formatTierLabel(tier)}
                      {mbps && (
                        <span className="ml-1.5 font-mono-tech text-[10px] font-normal text-white/40">
                          {mbps}
                        </span>
                      )}
                    </span>
                    {lockedActive && <Check className="h-4 w-4 shrink-0 text-[#E50914]" />}
                  </button>
                );
              })}
          </div>
        ) : (
          <p className="px-2 text-[13px] text-white/75">
            {playingTier
              ? formatTierLabel(playingTier)
              : sessionSourceHeight
                ? formatTierLabel(sessionSourceHeight)
                : "Default"}
          </p>
        )}
      </div>

      {onSetVideoFitMode && (
        <div className="border-t border-white/10 pt-2.5">
          <p className="mb-1.5 px-2 text-[11px] font-semibold uppercase tracking-wider text-white/50">
            Screen Fit
          </p>
          <div className="grid grid-cols-3 gap-1 px-1">
            {FIT_OPTIONS.map((opt) => {
              const active = videoFitMode === opt.value;
              return (
                <button
                  key={opt.value}
                  type="button"
                  onClick={() => onSetVideoFitMode(opt.value)}
                  className={`rounded-lg py-1.5 text-xs font-medium transition-colors ${
                    active
                      ? "bg-white text-black"
                      : "bg-white/6 text-white/75 hover:bg-white/12 hover:text-white"
                  }`}
                >
                  {opt.label}
                </button>
              );
            })}
          </div>
        </div>
      )}

      {streams.length > 0 && onSelectStream && (
        <div className="border-t border-white/10 pt-2.5">
          <div className="mb-1.5 flex items-center justify-between px-2 text-[11px] font-semibold uppercase tracking-wider text-white/50">
            <span>Sources ({streams.length})</span>
            {switchingStream && <Loader2 className="h-3.5 w-3.5 animate-spin text-[#E50914]" />}
          </div>
          <div className="max-h-36 space-y-0.5 overflow-y-auto pr-0.5">
            {streams.map((stream) => {
              const isActive = Boolean(activeReleaseKey && stream.release_key === activeReleaseKey);
              const detail = formatStreamDetails(stream);
              return (
                <button
                  key={stream.release_key}
                  type="button"
                  disabled={switchingStream}
                  aria-pressed={isActive}
                  onClick={() => {
                    if (!isActive) onSelectStream(stream);
                  }}
                  className={`flex min-h-9 w-full items-center justify-between gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors disabled:opacity-50 ${
                    isActive ? "bg-white/12 text-white" : "text-white/75 hover:bg-white/8"
                  }`}
                >
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-1.5">
                      <span className="font-mono-tech text-[11px] font-semibold text-white">
                        {stream.quality}
                      </span>
                      {stream.language && (
                        <span className="truncate text-[11px] text-white/55">{stream.language}</span>
                      )}
                    </div>
                    {detail && (
                      <p className="truncate font-mono-tech text-[10px] text-white/40">{detail}</p>
                    )}
                  </div>
                  {isActive && <Check className="h-3.5 w-3.5 shrink-0 text-[#E50914]" />}
                </button>
              );
            })}
          </div>
        </div>
      )}

      {!viewer && onQueueDownload && downloadableStreams.length > 0 && (
        <div className="border-t border-white/10 pt-2.5">
          <p className="mb-1.5 px-2 text-[11px] font-semibold uppercase tracking-wider text-white/50">
            Download
          </p>
          <div className="max-h-36 space-y-0.5 overflow-y-auto pr-0.5">
            {downloadableStreams.map((stream) => {
              const queued = downloadQueuedKey === stream.release_key;
              const meta = [stream.codec, formatBytes(stream.size_bytes), stream.language]
                .filter(Boolean)
                .join(" · ");
              return (
                <button
                  key={`dl-${stream.release_key}`}
                  type="button"
                  onClick={() => onQueueDownload(stream)}
                  className="flex min-h-9 w-full items-center justify-between gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs text-white/80 transition-colors hover:bg-white/10 hover:text-white"
                >
                  <div className="min-w-0 flex-1">
                    <span className="font-mono-tech text-[11px] font-semibold text-white">
                      {stream.quality}
                    </span>
                    {meta && (
                      <>
                        {" "}
                        <span className="ml-1.5 truncate font-mono-tech text-[10px] text-white/45">
                          {meta}
                        </span>
                      </>
                    )}
                  </div>
                  {queued ? (
                    <Check className="h-3.5 w-3.5 shrink-0 text-emerald-400" />
                  ) : (
                    <Download className="h-3.5 w-3.5 shrink-0 text-white/60" />
                  )}
                </button>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
}
