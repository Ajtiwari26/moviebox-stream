import { Check, Film, Loader2 } from "lucide-react";
import type shaka from "shaka-player";
import type { StreamOption } from "../../types/api";
import { formatBytes } from "../../utils/format";

interface QualitySelectorListProps {
  streams: StreamOption[];
  activeReleaseKey?: string | null;
  switchingStream?: boolean;
  onSelectStream?: (stream: StreamOption) => void;
  uniqueHeights: number[];
  variantTracks: shaka.extern.Track[];
  abrEnabled: boolean;
  selectedHeight: number | null;
  activeAbrHeight: number | null;
  nativeHeight: number | null;
  onSelectAutoAbr: () => void;
  onSelectAbrHeight: (height: number) => void;
  compact?: boolean;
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

function formatMbps(tracks: shaka.extern.Track[], height: number): string | null {
  const matching = tracks.filter((t) => t.height === height && typeof t.bandwidth === "number");
  if (matching.length === 0) return null;
  const maxBps = Math.max(...matching.map((t) => t.bandwidth ?? 0));
  if (maxBps <= 0) return null;
  return `${(maxBps / 1_000_000).toFixed(1)} Mbps`;
}

export function QualitySelectorList({
  streams,
  activeReleaseKey,
  switchingStream = false,
  onSelectStream,
  uniqueHeights,
  variantTracks,
  abrEnabled,
  selectedHeight,
  activeAbrHeight,
  nativeHeight,
  onSelectAutoAbr,
  onSelectAbrHeight,
  compact = false,
}: QualitySelectorListProps) {
  const hasAbr = uniqueHeights.length > 0;
  const isSingleHeight = uniqueHeights.length === 1;
  const hasStreams = streams.length > 0;
  const listMaxHeight = compact ? "max-h-36" : "max-h-64";

  return (
    <div className="space-y-3">
      {hasAbr && (
        <div>
          <div className="mb-1.5 flex items-center justify-between text-[11px] font-semibold uppercase tracking-wider text-[#A1A1AA]">
            <span className="flex items-center gap-1.5">
              <Film className="h-3.5 w-3.5 text-[#E50914]" />
              {isSingleHeight
                ? "Stream Resolution"
                : `Adaptive Bitrate (${uniqueHeights.length})`}
            </span>
          </div>
          <div className={`${listMaxHeight} space-y-1 overflow-y-auto pr-0.5`}>
            {isSingleHeight ? (
              (() => {
                const h = uniqueHeights[0];
                const mbps = formatMbps(variantTracks, h);
                return (
                  <button
                    type="button"
                    onClick={onSelectAutoAbr}
                    className="flex w-full items-center justify-between rounded-lg bg-[#E50914] px-3 py-1.5 text-left text-xs font-medium text-white transition-colors"
                  >
                    <span>
                      <span className="font-mono-tech font-semibold">Source · {h}p</span>
                      {mbps && (
                        <span className="ml-2 font-mono-tech text-[10px] opacity-80">{mbps}</span>
                      )}
                    </span>
                    <Check className="h-3.5 w-3.5 shrink-0" />
                  </button>
                );
              })()
            ) : (
              <>
                <button
                  type="button"
                  onClick={onSelectAutoAbr}
                  className={`flex w-full items-center justify-between rounded-lg px-3 py-1.5 text-left text-xs font-medium transition-colors ${
                    abrEnabled
                      ? "bg-[#E50914] text-white"
                      : "bg-white/5 text-[#D4D4D8] hover:bg-white/10"
                  }`}
                >
                  <span>
                    Auto (Adaptive)
                    {abrEnabled && activeAbrHeight ? (
                      <span className="ml-1.5 font-mono-tech text-[10px] opacity-80">
                        {activeAbrHeight}p
                      </span>
                    ) : null}
                  </span>
                  {abrEnabled && <Check className="h-3.5 w-3.5 shrink-0" />}
                </button>

                {uniqueHeights.map((h) => {
                  const isSelected = !abrEnabled && selectedHeight === h;
                  const mbps = formatMbps(variantTracks, h);
                  return (
                    <button
                      key={h}
                      type="button"
                      onClick={() => onSelectAbrHeight(h)}
                      className={`flex w-full items-center justify-between rounded-lg px-3 py-1.5 text-left text-xs font-medium transition-colors ${
                        isSelected
                          ? "bg-[#E50914] text-white"
                          : "bg-white/5 text-[#D4D4D8] hover:bg-white/10"
                      }`}
                    >
                      <span>
                        <span className="font-mono-tech font-semibold">{h}p</span>
                        {mbps && (
                          <span className="ml-2 font-mono-tech text-[10px] opacity-75">{mbps}</span>
                        )}
                      </span>
                      {isSelected && <Check className="h-3.5 w-3.5 shrink-0" />}
                    </button>
                  );
                })}
              </>
            )}
          </div>
        </div>
      )}

      {hasStreams && (
        <div>
          <div className="mb-1.5 flex items-center justify-between text-[11px] font-semibold uppercase tracking-wider text-[#A1A1AA]">
            <span className="flex items-center gap-1.5">
              <Film className="h-3.5 w-3.5 text-[#E50914]" />
              {hasAbr
                ? `Video Sources (${streams.length})`
                : `Video Quality (${streams.length})`}
            </span>
            {switchingStream && <Loader2 className="h-3.5 w-3.5 animate-spin text-[#E50914]" />}
          </div>
          <div className={`${listMaxHeight} space-y-1 overflow-y-auto pr-0.5`}>
            {streams.map((s) => {
              const isActive = s.release_key === activeReleaseKey;
              const meta = formatStreamDetails(s);
              return (
                <button
                  key={s.release_key}
                  type="button"
                  disabled={switchingStream || !onSelectStream}
                  onClick={() => onSelectStream?.(s)}
                  className={`flex w-full items-center justify-between gap-2 rounded-lg px-3 py-2 text-left text-xs transition-colors ${
                    isActive
                      ? "bg-[#E50914] text-white"
                      : "bg-white/5 text-[#D4D4D8] hover:bg-white/10 disabled:opacity-50"
                  }`}
                >
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-2">
                      <span className="font-mono-tech font-bold">{s.quality}</span>
                      {meta && (
                        <span
                          className={`truncate font-mono-tech text-[10px] ${
                            isActive ? "text-white/85" : "text-[#A1A1AA]"
                          }`}
                        >
                          {meta}
                        </span>
                      )}
                    </div>
                  </div>
                  {isActive && <Check className="h-3.5 w-3.5 shrink-0" />}
                </button>
              );
            })}
          </div>
        </div>
      )}

      {!hasAbr && !hasStreams && (
        <div className="rounded-lg bg-white/5 px-3 py-2 text-xs text-[#A1A1AA]">
          Active Stream:{" "}
          <span className="font-mono-tech font-semibold text-white">
            {nativeHeight ? `${nativeHeight}p` : "Original Quality"}
          </span>
        </div>
      )}
    </div>
  );
}
