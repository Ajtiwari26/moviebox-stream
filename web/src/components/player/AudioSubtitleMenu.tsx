import { Check, Minus, Plus, RotateCcw, Subtitles, Volume2, X } from "lucide-react";
import type {
  AudioDubOption,
  EdgeStyle,
  SubtitleOption,
  SubtitleStyleSettings,
  VerticalAlign,
} from "../../types/api";

export interface UnifiedAudioOption {
  id: string;
  label: string;
  sublabel?: string;
  active: boolean;
  disabled?: boolean;
  kind: "shaka" | "dub";
  trackKey?: string;
  trackIndex?: number;
}

interface AudioSubtitleMenuProps {
  open: boolean;
  onClose: () => void;
  audioOptions: UnifiedAudioOption[];
  onSelectAudio: (opt: UnifiedAudioOption) => void;
  subtitles: SubtitleOption[];
  activeSubtitleId: string | null;
  onSelectSubtitle: (sub: SubtitleOption | null) => void;
  styles: SubtitleStyleSettings;
  onUpdateStyle: <K extends keyof SubtitleStyleSettings>(
    key: K,
    value: SubtitleStyleSettings[K],
  ) => void;
  onResetStyles: () => void;
  dubs?: AudioDubOption[];
}

const COLOR_PRESETS = [
  { hex: "#FFFFFF", label: "White" },
  { hex: "#FACC15", label: "Yellow" },
  { hex: "#38BDF8", label: "Cyan" },
  { hex: "#4ADE80", label: "Green" },
];

export function AudioSubtitleMenu({
  open,
  onClose,
  audioOptions,
  onSelectAudio,
  subtitles,
  activeSubtitleId,
  onSelectSubtitle,
  styles,
  onUpdateStyle,
  onResetStyles,
}: AudioSubtitleMenuProps) {
  if (!open) return null;

  return (
    <div
      onClick={(e) => e.stopPropagation()}
      onPointerUp={(e) => e.stopPropagation()}
      className="stream-audio absolute z-40 overflow-hidden rounded-2xl border border-white/15 bg-[#131317]/95 shadow-2xl backdrop-blur-2xl"
    >
      <div className="flex items-center justify-between border-b border-white/10 px-5 py-3">
        <div className="flex items-center gap-2">
          <Subtitles className="h-4 w-4 text-[#E50914]" />
          <span className="font-display text-sm font-bold text-white">
            Audio &amp; Subtitles
          </span>
        </div>
        <button
          type="button"
          onClick={onClose}
          aria-label="Close Audio and Subtitles Menu"
          className="rounded-lg p-1 text-[#A1A1AA] hover:bg-white/10 hover:text-white"
        >
          <X className="h-4 w-4" />
        </button>
      </div>

      <div className="grid max-h-[min(72dvh,calc(100dvh-10rem-env(safe-area-inset-bottom)-env(safe-area-inset-top)))] grid-cols-1 divide-y divide-white/10 overflow-y-auto md:grid-cols-2 md:divide-x md:divide-y-0">
        {/* Left: Quality, Audio & Subtitle Tracks */}
        <div className="space-y-4 p-4">
          <div>
            <div className="mb-2 flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wider text-[#A1A1AA]">
              <Volume2 className="h-3.5 w-3.5 text-[#E50914]" />
              Audio Track
            </div>
            {audioOptions.length === 0 ? (
              <p className="rounded-lg bg-white/5 px-3 py-2 text-xs text-[#71717A]">
                Default Stream Audio
              </p>
            ) : (
              <div className="space-y-1">
                {audioOptions.map((opt) => (
                  <button
                    key={opt.id}
                    type="button"
                    disabled={opt.disabled}
                    onClick={() => {
                      if (!opt.disabled) onSelectAudio(opt);
                    }}
                    className={`flex w-full items-center justify-between rounded-lg px-3 py-2 text-left text-xs font-medium transition-colors ${
                      opt.active
                        ? "bg-[#E50914] text-white"
                        : opt.disabled
                          ? "cursor-not-allowed bg-white/5 text-[#71717A] opacity-70"
                          : "bg-white/5 text-[#D4D4D8] hover:bg-white/10"
                    }`}
                  >
                    <span>
                      {opt.label}
                      {opt.sublabel && (
                        <span className="ml-2 font-mono-tech text-[10px] opacity-75">
                          {opt.sublabel}
                        </span>
                      )}
                    </span>
                    {opt.active && <Check className="h-3.5 w-3.5" />}
                  </button>
                ))}
              </div>
            )}
          </div>

          <div>
            <div className="mb-2 flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wider text-[#A1A1AA]">
              <Subtitles className="h-3.5 w-3.5 text-[#E50914]" />
              Subtitles ({subtitles.length})
            </div>
            <div className="max-h-48 space-y-1 overflow-y-auto pr-1">
              <button
                type="button"
                onClick={() => onSelectSubtitle(null)}
                className={`flex w-full items-center justify-between rounded-lg px-3 py-2 text-left text-xs font-medium transition-colors ${
                  activeSubtitleId === null
                    ? "bg-[#E50914] text-white"
                    : "bg-white/5 text-[#D4D4D8] hover:bg-white/10"
                }`}
              >
                <span>Off</span>
                {activeSubtitleId === null && <Check className="h-3.5 w-3.5" />}
              </button>

              {subtitles.map((sub) => {
                const isSelected = activeSubtitleId === sub.id;
                return (
                  <button
                    key={sub.id}
                    type="button"
                    onClick={() => onSelectSubtitle(sub)}
                    className={`flex w-full items-center justify-between rounded-lg px-3 py-2 text-left text-xs font-medium transition-colors ${
                      isSelected
                        ? "bg-[#E50914] text-white"
                        : "bg-white/5 text-[#D4D4D8] hover:bg-white/10"
                    }`}
                  >
                    <span className="truncate pr-2">{sub.name}</span>
                    <div className="flex shrink-0 items-center gap-1.5">
                      <span className="rounded bg-black/30 px-1.5 py-0.5 font-mono-tech text-[10px] uppercase">
                        {sub.format}
                      </span>
                      {isSelected && <Check className="h-3.5 w-3.5" />}
                    </div>
                  </button>
                );
              })}
            </div>
          </div>
        </div>

        {/* Right: Subtitle Styling & Live Timing Sync */}
        <div className="space-y-3 p-4">
          <div className="flex items-center justify-between">
            <span className="text-xs font-semibold uppercase tracking-wider text-[#A1A1AA]">
              Subtitle Customization
            </span>
            <button
              type="button"
              onClick={onResetStyles}
              className="inline-flex items-center gap-1 text-xs text-[#A1A1AA] hover:text-white"
            >
              <RotateCcw className="h-3 w-3" />
              Reset
            </button>
          </div>

          <div>
            <div className="mb-1 flex justify-between text-xs text-[#D4D4D8]">
              <span>Font Size</span>
              <span className="font-mono-tech">{styles.fontSizePx}px</span>
            </div>
            <input
              type="range"
              min={16}
              max={52}
              step={2}
              value={styles.fontSizePx}
              onChange={(e) => onUpdateStyle("fontSizePx", Number(e.target.value))}
              className="crimson-slider w-full"
            />
          </div>

          <div>
            <div className="mb-1.5 flex justify-between text-xs text-[#D4D4D8]">
              <span>Vertical Alignment</span>
              <span className="font-mono-tech">{styles.verticalOffsetPct}%</span>
            </div>
            <div className="grid grid-cols-3 gap-1.5">
              {(["bottom", "center", "top"] as VerticalAlign[]).map((align) => (
                <button
                  key={align}
                  type="button"
                  onClick={() => onUpdateStyle("verticalAlign", align)}
                  className={`rounded-lg py-1.5 text-xs font-medium capitalize transition-colors ${
                    styles.verticalAlign === align
                      ? "bg-[#E50914] text-white"
                      : "bg-white/5 text-[#A1A1AA] hover:text-white"
                  }`}
                >
                  {align}
                </button>
              ))}
            </div>
            {styles.verticalAlign !== "center" && (
              <input
                type="range"
                min={2}
                max={35}
                step={1}
                value={styles.verticalOffsetPct}
                onChange={(e) => onUpdateStyle("verticalOffsetPct", Number(e.target.value))}
                className="crimson-slider mt-2 w-full"
              />
            )}
          </div>

          <div>
            <div className="mb-1 flex justify-between text-xs text-[#D4D4D8]">
              <span>Background Opacity</span>
              <span className="font-mono-tech">{Math.round(styles.bgOpacity * 100)}%</span>
            </div>
            <input
              type="range"
              min={0}
              max={0.95}
              step={0.05}
              value={styles.bgOpacity}
              onChange={(e) => onUpdateStyle("bgOpacity", Number(e.target.value))}
              className="crimson-slider w-full"
            />
          </div>

          <div className="flex items-center justify-between">
            <span className="text-xs text-[#D4D4D8]">Color</span>
            <div className="flex items-center gap-2">
              {COLOR_PRESETS.map((c) => (
                <button
                  key={c.hex}
                  type="button"
                  aria-label={`Subtitle color ${c.label}`}
                  onClick={() => onUpdateStyle("textColor", c.hex)}
                  style={{ backgroundColor: c.hex }}
                  className={`h-6 w-6 rounded-full border-2 transition-transform ${
                    styles.textColor === c.hex
                      ? "scale-110 border-[#E50914]"
                      : "border-white/25 hover:scale-105"
                  }`}
                />
              ))}
            </div>
          </div>

          <div>
            <span className="mb-1.5 block text-xs text-[#D4D4D8]">Edge Style</span>
            <div className="grid grid-cols-3 gap-1.5">
              {(
                [
                  { id: "drop-shadow", label: "Shadow" },
                  { id: "outline", label: "Outline" },
                  { id: "none", label: "None" },
                ] as { id: EdgeStyle; label: string }[]
              ).map((edge) => (
                <button
                  key={edge.id}
                  type="button"
                  onClick={() => onUpdateStyle("edgeStyle", edge.id)}
                  className={`rounded-lg py-1.5 text-xs font-medium transition-colors ${
                    styles.edgeStyle === edge.id
                      ? "bg-[#E50914] text-white"
                      : "bg-white/5 text-[#A1A1AA] hover:text-white"
                  }`}
                >
                  {edge.label}
                </button>
              ))}
            </div>
          </div>

          <div className="border-t border-white/10 pt-3">
            <div className="mb-2 flex items-center justify-between text-xs text-[#D4D4D8]">
              <span>Timing Sync Offset ([ / ])</span>
              <span className="font-mono-tech font-semibold text-white">
                {styles.syncOffsetSecs >= 0 ? `+${styles.syncOffsetSecs.toFixed(1)}s` : `${styles.syncOffsetSecs.toFixed(1)}s`}
              </span>
            </div>
            <div className="flex items-center gap-2">
              <button
                type="button"
                onClick={() =>
                  onUpdateStyle("syncOffsetSecs", Number((styles.syncOffsetSecs - 0.5).toFixed(2)))
                }
                className="flex flex-1 items-center justify-center gap-1 rounded-lg bg-white/10 py-1.5 text-xs font-medium text-white hover:bg-white/20"
              >
                <Minus className="h-3.5 w-3.5" />
                0.5s
              </button>
              <button
                type="button"
                onClick={() => onUpdateStyle("syncOffsetSecs", 0)}
                className="rounded-lg bg-white/5 px-3 py-1.5 font-mono-tech text-xs text-[#A1A1AA] hover:text-white"
              >
                0.0s
              </button>
              <button
                type="button"
                onClick={() =>
                  onUpdateStyle("syncOffsetSecs", Number((styles.syncOffsetSecs + 0.5).toFixed(2)))
                }
                className="flex flex-1 items-center justify-center gap-1 rounded-lg bg-white/10 py-1.5 text-xs font-medium text-white hover:bg-white/20"
              >
                <Plus className="h-3.5 w-3.5" />
                0.5s
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
