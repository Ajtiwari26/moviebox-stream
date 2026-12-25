import { useState } from "react";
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
  isCompact?: boolean;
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
  isCompact = false,
  audioOptions,
  onSelectAudio,
  subtitles,
  activeSubtitleId,
  onSelectSubtitle,
  styles,
  onUpdateStyle,
  onResetStyles,
}: AudioSubtitleMenuProps) {
  const [mobileTab, setMobileTab] = useState<"tracks" | "style">("tracks");

  if (!open) return null;

  const tracksPane = (
    <div className="space-y-4">
      <div>
        <div className="mb-2 flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wider text-white/55">
          <Volume2 className="h-3.5 w-3.5 text-[#E50914]" />
          Audio Track
        </div>
        {audioOptions.length === 0 ? (
          <p className="rounded-lg bg-white/5 px-3 py-2.5 text-xs text-white/50">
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
                className={`flex min-h-11 w-full items-center justify-between rounded-xl px-3.5 py-2 text-left text-xs font-medium transition-colors ${
                  opt.active
                    ? "bg-[#E50914] text-white"
                    : opt.disabled
                      ? "cursor-not-allowed bg-white/5 text-white/45 opacity-70"
                      : "bg-white/6 text-white/85 active:bg-white/20 hover:bg-white/12"
                }`}
              >
                <span className="truncate pr-2">
                  {opt.label}
                  {opt.sublabel && (
                    <span className="ml-2 font-mono-tech text-[10px] opacity-75">
                      {opt.sublabel}
                    </span>
                  )}
                </span>
                {opt.active && <Check className="h-4 w-4 shrink-0" />}
              </button>
            ))}
          </div>
        )}
      </div>

      <div>
        <div className="mb-2 flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wider text-white/55">
          <Subtitles className="h-3.5 w-3.5 text-[#E50914]" />
          Subtitles ({subtitles.length})
        </div>
        <div
          className={
            isCompact
              ? "space-y-1"
              : "max-h-48 touch-pan-y space-y-1 overflow-y-auto overscroll-contain pr-1"
          }
        >
          <button
            type="button"
            onClick={() => {
              onSelectSubtitle(null);
              if (isCompact) onClose();
            }}
            className={`flex min-h-11 w-full items-center justify-between rounded-xl px-3.5 py-2 text-left text-xs font-medium transition-colors ${
              activeSubtitleId === null
                ? "bg-[#E50914] text-white"
                : "bg-white/6 text-white/85 active:bg-white/20 hover:bg-white/12"
            }`}
          >
            <span>Off</span>
            {activeSubtitleId === null && <Check className="h-4 w-4 shrink-0" />}
          </button>

          {subtitles.map((sub) => {
            const isSelected = activeSubtitleId === sub.id;
            return (
              <button
                key={sub.id}
                type="button"
                onClick={() => {
                  onSelectSubtitle(sub);
                  if (isCompact) onClose();
                }}
                className={`flex min-h-11 w-full items-center justify-between rounded-xl px-3.5 py-2 text-left text-xs font-medium transition-colors ${
                  isSelected
                    ? "bg-[#E50914] text-white"
                    : "bg-white/6 text-white/85 active:bg-white/20 hover:bg-white/12"
                }`}
              >
                <span className="truncate pr-2">{sub.name}</span>
                <div className="flex shrink-0 items-center gap-1.5">
                  <span className="rounded bg-black/35 px-1.5 py-0.5 font-mono-tech text-[10px] uppercase">
                    {sub.format}
                  </span>
                  {isSelected && <Check className="h-4 w-4" />}
                </div>
              </button>
            );
          })}
        </div>
      </div>
    </div>
  );

  const stylePane = (
    <div className="space-y-3.5">
      <div className="flex items-center justify-between">
        <span className="text-xs font-semibold uppercase tracking-wider text-white/55">
          Subtitle Customization
        </span>
        <button
          type="button"
          onClick={onResetStyles}
          className="inline-flex items-center gap-1 rounded-lg px-2 py-1 text-xs text-white/65 hover:bg-white/10 hover:text-white"
        >
          <RotateCcw className="h-3 w-3" />
          Reset
        </button>
      </div>

      <div>
        <div className="mb-1 flex justify-between text-xs text-white/85">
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
        <div className="mb-1.5 flex justify-between text-xs text-white/85">
          <span>Vertical Alignment</span>
          <span className="font-mono-tech">{styles.verticalOffsetPct}%</span>
        </div>
        <div className="grid grid-cols-3 gap-1.5">
          {(["bottom", "center", "top"] as VerticalAlign[]).map((align) => (
            <button
              key={align}
              type="button"
              onClick={() => onUpdateStyle("verticalAlign", align)}
              className={`min-h-9 rounded-lg py-1.5 text-xs font-medium capitalize transition-colors ${
                styles.verticalAlign === align
                  ? "bg-[#E50914] text-white"
                  : "bg-white/6 text-white/70 hover:text-white"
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
        <div className="mb-1 flex justify-between text-xs text-white/85">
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
        <span className="text-xs text-white/85">Color</span>
        <div className="flex items-center gap-2">
          {COLOR_PRESETS.map((c) => (
            <button
              key={c.hex}
              type="button"
              aria-label={`Subtitle color ${c.label}`}
              onClick={() => onUpdateStyle("textColor", c.hex)}
              style={{ backgroundColor: c.hex }}
              className={`h-7 w-7 rounded-full border-2 transition-transform ${
                styles.textColor === c.hex
                  ? "scale-110 border-[#E50914]"
                  : "border-white/25 hover:scale-105"
              }`}
            />
          ))}
        </div>
      </div>

      <div>
        <span className="mb-1.5 block text-xs text-white/85">Edge Style</span>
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
              className={`min-h-9 rounded-lg py-1.5 text-xs font-medium transition-colors ${
                styles.edgeStyle === edge.id
                  ? "bg-[#E50914] text-white"
                  : "bg-white/6 text-white/70 hover:text-white"
              }`}
            >
              {edge.label}
            </button>
          ))}
        </div>
      </div>

      <div className="border-t border-white/10 pt-3">
        <div className="mb-2 flex items-center justify-between text-xs text-white/85">
          <span>Timing Sync Offset ([ / ])</span>
          <span className="font-mono-tech font-semibold text-white">
            {styles.syncOffsetSecs >= 0
              ? `+${styles.syncOffsetSecs.toFixed(1)}s`
              : `${styles.syncOffsetSecs.toFixed(1)}s`}
          </span>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() =>
              onUpdateStyle("syncOffsetSecs", Number((styles.syncOffsetSecs - 0.5).toFixed(2)))
            }
            className="flex min-h-10 flex-1 items-center justify-center gap-1 rounded-lg bg-white/10 py-1.5 text-xs font-medium text-white hover:bg-white/20"
          >
            <Minus className="h-3.5 w-3.5" />
            0.5s
          </button>
          <button
            type="button"
            onClick={() => onUpdateStyle("syncOffsetSecs", 0)}
            className="min-h-10 rounded-lg bg-white/6 px-3 py-1.5 font-mono-tech text-xs text-white/70 hover:text-white"
          >
            0.0s
          </button>
          <button
            type="button"
            onClick={() =>
              onUpdateStyle("syncOffsetSecs", Number((styles.syncOffsetSecs + 0.5).toFixed(2)))
            }
            className="flex min-h-10 flex-1 items-center justify-center gap-1 rounded-lg bg-white/10 py-1.5 text-xs font-medium text-white hover:bg-white/20"
          >
            <Plus className="h-3.5 w-3.5" />
            0.5s
          </button>
        </div>
      </div>
    </div>
  );

  // Full-height right-edge slide-over drawer on mobile prevents cramped 230px nested scrolling.
  if (isCompact) {
    return (
      <div
        onClick={(e) => e.stopPropagation()}
        onPointerUp={(e) => e.stopPropagation()}
        onTouchStart={(e) => e.stopPropagation()}
        onTouchMove={(e) => e.stopPropagation()}
        className="fixed inset-y-0 right-0 z-50 flex w-[min(360px,90vw)] flex-col border-l border-white/10 bg-[#0d0d11]/95 text-white shadow-2xl backdrop-blur-2xl"
      >
        <div className="flex shrink-0 items-center justify-between border-b border-white/10 px-4 py-3">
          <div className="flex items-center gap-2">
            <Subtitles className="h-4 w-4 text-[#E50914]" />
            <h2 className="font-display text-sm font-semibold text-white">
              Audio &amp; Subtitles
            </h2>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="Close Audio and Subtitles Menu"
            className="rounded-full px-2.5 py-1 text-xs font-medium text-white/75 hover:bg-white/10 hover:text-white"
          >
            Done
          </button>
        </div>

        <div className="grid shrink-0 grid-cols-2 gap-1.5 border-b border-white/10 px-4 py-2">
          <button
            type="button"
            onClick={() => setMobileTab("tracks")}
            className={`min-h-9 rounded-lg text-xs font-semibold transition-colors ${
              mobileTab === "tracks"
                ? "bg-white text-black"
                : "bg-white/6 text-white/75 hover:bg-white/12"
            }`}
          >
            Tracks
          </button>
          <button
            type="button"
            onClick={() => setMobileTab("style")}
            className={`min-h-9 rounded-lg text-xs font-semibold transition-colors ${
              mobileTab === "style"
                ? "bg-white text-black"
                : "bg-white/6 text-white/75 hover:bg-white/12"
            }`}
          >
            Style &amp; Sync
          </button>
        </div>

        <div
          style={{ WebkitOverflowScrolling: "touch" }}
          className="flex-1 touch-pan-y overflow-y-auto overscroll-contain p-4"
        >
          {mobileTab === "tracks" ? tracksPane : stylePane}
        </div>
      </div>
    );
  }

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

      <div className="grid max-h-[min(72dvh,calc(100dvh-10rem-env(safe-area-inset-bottom)-env(safe-area-inset-top)))] touch-pan-y grid-cols-1 divide-y divide-white/10 overflow-y-auto overscroll-contain md:grid-cols-2 md:divide-x md:divide-y-0">
        <div className="p-4">{tracksPane}</div>
        <div className="p-4">{stylePane}</div>
      </div>
    </div>
  );
}
