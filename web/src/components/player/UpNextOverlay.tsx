import { Play, X } from "lucide-react";
import type { Episode } from "../../types/api";

interface UpNextOverlayProps {
  visible: boolean;
  countdownSecs: number;
  nextEpisode: Episode;
  posterUrl?: string | null;
  onPlayNow: () => void;
  onDismiss: () => void;
}

export function UpNextOverlay({
  visible,
  countdownSecs,
  nextEpisode,
  posterUrl,
  onPlayNow,
  onDismiss,
}: UpNextOverlayProps) {
  if (!visible) return null;

  return (
    <div
      onClick={(e) => e.stopPropagation()}
      onPointerUp={(e) => e.stopPropagation()}
      className="stream-next absolute z-30 overflow-y-auto rounded-2xl border border-white/20 bg-[#131317]/95 p-4 shadow-2xl backdrop-blur-xl"
    >
      <div className="flex items-start justify-between gap-2">
        <span className="font-mono-tech text-[11px] font-bold uppercase tracking-wider text-[#E50914]">
          Up Next in {Math.max(0, countdownSecs)}s
        </span>
        <button
          type="button"
          onClick={onDismiss}
          aria-label="Watch Credits"
          className="rounded p-1 text-[#A1A1AA] hover:bg-white/10 hover:text-white"
        >
          <X className="h-3.5 w-3.5" />
        </button>
      </div>

      <div className="mt-2.5 flex gap-3">
        {posterUrl && (
          <img
            src={posterUrl}
            alt={nextEpisode.title || `Episode ${nextEpisode.number}`}
            className="h-16 w-24 shrink-0 rounded-lg border border-white/10 object-cover"
          />
        )}
        <div className="min-w-0 flex-1">
          <p className="font-mono-tech text-xs font-semibold text-[#A1A1AA]">
            Season {nextEpisode.season} · Episode {nextEpisode.number}
          </p>
          <p className="mt-0.5 line-clamp-2 text-sm font-bold text-white">
            {nextEpisode.title || `Episode ${nextEpisode.number}`}
          </p>
        </div>
      </div>

      <div className="mt-3.5 flex items-center gap-2">
        <button
          type="button"
          onClick={onDismiss}
          className="flex-1 rounded-xl border border-white/15 bg-white/5 py-2 text-xs font-semibold text-[#D4D4D8] hover:bg-white/15"
        >
          Watch Credits
        </button>
        <button
          type="button"
          onClick={onPlayNow}
          className="flex flex-1 items-center justify-center gap-1.5 rounded-xl bg-[#E50914] py-2 text-xs font-bold text-white shadow-lg shadow-[#E50914]/35 hover:bg-[#f4121e]"
        >
          <Play className="h-3.5 w-3.5 fill-current" />
          Play Now
        </button>
      </div>
    </div>
  );
}
