import { Check, Film, Loader2 } from "lucide-react";
import type shaka from "shaka-player";
import type { StreamOption } from "../../types/api";
import { formatBytes } from "../../utils/format";

interface QualitySelectorListProps {
  streams?: StreamOption[];
  activeReleaseKey?: string | null;
  switchingStream?: boolean;
  onSelectStream?: (stream: StreamOption) => void;
  uniqueHeights: number[];
  variantTracks?: shaka.extern.Track[];
  selectedHeight: number | null;
  activeAbrHeight: number | null;
  nativeHeight: number | null;
  sessionSourceHeight?: number | null;
  sessionQualityMode?: string | null;
  isHlsTranscode?: boolean;
  onSelectAutoAbr: () => void;
  onSelectAbrHeight: (height: number) => void;
  onSelectQualityMode?: (mode: "adaptive" | "original", ceilingHeight: number | null) => void;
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
  const redundantQualityCodec =
    srcNorm === qualityNorm ||
    srcNorm === `${qualityNorm} ${codecNorm}`.trim() ||
    srcNorm === `${qualityNorm} · ${codecNorm}`.trim();

  const parts: string[] = [];
  if (s.codec) parts.push(s.codec);
  const bytesLabel = formatBytes(s.size_bytes);
  if (bytesLabel) parts.push(bytesLabel);
  if (s.source_label && !redundantQualityCodec) parts.push(s.source_label);
  if (s.is_preview_sample) parts.push("15m Sample");
  return parts.join(" · ");
}

export function QualitySelectorList({
  streams = [],
  activeReleaseKey,
  switchingStream = false,
  onSelectStream,
  uniqueHeights,
  variantTracks = [],
  selectedHeight,
  activeAbrHeight,
  nativeHeight,
  sessionSourceHeight,
  sessionQualityMode,
  isHlsTranscode = false,
  onSelectAutoAbr,
  onSelectAbrHeight,
  onSelectQualityMode,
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

  return (
    <div className="space-y-3">
      <div>
        <h2 className="mb-2 px-2 text-xs font-semibold uppercase tracking-wider text-zinc-400">
          Video quality
        </h2>
        {uniqueHeights.length > 1 || canSwitchTo4kOriginal || canSwitchToAdaptive ? (
          <div className="space-y-0.5">
            <button
              type="button"
              disabled={switchingStream}
              aria-pressed={!isOriginalHlsLocked && selectedHeight === null}
              onClick={() => {
                if (canSwitchToAdaptive && onSelectQualityMode) {
                  onSelectQualityMode("adaptive", null);
                } else {
                  onSelectAutoAbr();
                }
              }}
              className="flex min-h-10 w-full items-center justify-between rounded-lg px-3 text-left text-sm hover:bg-white/10 disabled:opacity-50 aria-pressed:bg-white/15"
            >
              <span>Auto</span>
              {!isOriginalHlsLocked && selectedHeight === null && (
                <Check className="h-4 w-4 shrink-0 text-red-500" />
              )}
            </button>

            {canSwitchTo4kOriginal && (
              <button
                type="button"
                disabled={switchingStream}
                aria-pressed={false}
                onClick={() => onSelectQualityMode?.("original", null)}
                className="flex min-h-10 w-full items-center justify-between rounded-lg px-3 text-left text-sm hover:bg-white/10 disabled:opacity-50"
              >
                <span>
                  2160p (4K)
                  <span className="ml-1.5 text-[11px] text-zinc-400">Original</span>
                </span>
              </button>
            )}

            {isOriginalHlsLocked && (
              <button
                type="button"
                disabled={switchingStream}
                aria-pressed
                onClick={() => onSelectQualityMode?.("original", null)}
                className="flex min-h-10 w-full items-center justify-between rounded-lg px-3 text-left text-sm hover:bg-white/10 disabled:opacity-50 aria-pressed:bg-white/15"
              >
                <span>
                  {formatTierLabel(sessionSourceHeight ?? playingTier ?? 2160)}
                  <span className="ml-1.5 text-[11px] text-zinc-400">Original</span>
                </span>
                <Check className="h-4 w-4 shrink-0 text-red-500" />
              </button>
            )}

            {uniqueHeights.length > 1 &&
              uniqueHeights.map((height) => {
                const tier = getDisplayTierHeight(height, variantTracks);
                const mbps = formatMbps(variantTracks, height);
                const active = !isOriginalHlsLocked && selectedHeight === height;
                return (
                  <button
                    key={height}
                    type="button"
                    disabled={switchingStream}
                    aria-pressed={active}
                    onClick={() => onSelectAbrHeight(height)}
                    className="flex min-h-10 w-full items-center justify-between rounded-lg px-3 text-left text-sm hover:bg-white/10 disabled:opacity-50 aria-pressed:bg-white/15"
                  >
                    <span>
                      Up to {formatTierLabel(tier)}
                      {mbps && (
                        <span className="ml-1.5 font-mono-tech text-[10px] text-zinc-400">
                          {mbps}
                        </span>
                      )}
                    </span>
                    {active && <Check className="h-4 w-4 shrink-0 text-red-500" />}
                  </button>
                );
              })}
            <p className="px-2 pt-1.5 text-[11px] text-zinc-400">
              {playingTier ? `Playing at ${formatTierLabel(playingTier)}. ` : ""}
              {isOriginalHlsLocked
                ? "Direct original quality."
                : "Quality adapts to your connection."}
            </p>
          </div>
        ) : (
          <p className="px-2 text-sm text-zinc-300">
            {playingTier
              ? formatTierLabel(playingTier)
              : sessionSourceHeight
                ? formatTierLabel(sessionSourceHeight)
                : "Default quality"}
          </p>
        )}
      </div>

      {streams.length > 0 && onSelectStream && (
        <div className="border-t border-white/10 pt-2.5">
          <div className="mb-1.5 flex items-center justify-between px-2 text-[11px] font-semibold uppercase tracking-wider text-zinc-400">
            <span className="flex items-center gap-1.5">
              <Film className="h-3.5 w-3.5 text-[#E50914]" />
              Video sources ({streams.length})
            </span>
            {switchingStream && <Loader2 className="h-3.5 w-3.5 animate-spin text-[#E50914]" />}
          </div>
          <div className="max-h-44 space-y-1 overflow-y-auto pr-0.5">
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
                  className={`flex min-h-10 w-full items-center justify-between gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs transition-colors disabled:opacity-50 ${
                    isActive
                      ? "bg-[#E50914]/20 text-white ring-1 ring-[#E50914]/60"
                      : "bg-white/5 text-zinc-200 hover:bg-white/10"
                  }`}
                >
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-1.5">
                      <span className="rounded bg-[#E50914] px-1.5 py-0.5 font-mono-tech text-[10px] font-bold text-white">
                        {stream.quality}
                      </span>
                      <span className="truncate font-medium text-white">
                        {stream.language || stream.source_label}
                      </span>
                    </div>
                    {detail && (
                      <p className="mt-0.5 truncate font-mono-tech text-[10px] text-zinc-400">
                        {detail}
                      </p>
                    )}
                  </div>
                  {isActive && <Check className="h-3.5 w-3.5 shrink-0 text-[#E50914]" />}
                </button>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
}
