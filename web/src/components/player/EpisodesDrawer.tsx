import { Play, X } from "lucide-react";
import { useEffect, useState } from "react";
import type { Episode, Season } from "../../types/api";

interface EpisodesDrawerProps {
  open: boolean;
  onClose: () => void;
  title: string;
  seasons: Season[];
  currentSeason: number;
  currentEpisode: number;
  onSelectEpisode: (ep: Episode) => void;
}

export function EpisodesDrawer({
  open,
  onClose,
  title,
  seasons,
  currentSeason,
  currentEpisode,
  onSelectEpisode,
}: EpisodesDrawerProps) {
  const [selectedSeasonNum, setSelectedSeasonNum] = useState(currentSeason);

  useEffect(() => {
    if (open) setSelectedSeasonNum(currentSeason);
  }, [open, currentSeason]);

  if (!open || seasons.length === 0) return null;

  const activeSeason =
    seasons.find((s) => s.number === selectedSeasonNum) ?? seasons[0];

  return (
    <div
      onClick={(e) => e.stopPropagation()}
      onPointerUp={(e) => e.stopPropagation()}
      className="fixed inset-y-0 right-0 z-50 flex w-[min(380px,88vw)] flex-col border-l border-white/10 bg-[#0d0d11]/95 text-white shadow-2xl backdrop-blur-2xl"
    >
      <div className="flex items-center justify-between border-b border-white/10 px-5 py-4">
        <div className="min-w-0">
          <h2 className="truncate font-display text-base font-semibold tracking-tight text-white">
            Episodes
          </h2>
          <p className="truncate text-xs text-white/55">{title}</p>
        </div>
        <button
          type="button"
          onClick={onClose}
          aria-label="Close episodes"
          className="rounded-full p-2 text-white/75 transition-colors hover:bg-white/10 hover:text-white"
        >
          <X className="h-5 w-5" />
        </button>
      </div>

      {seasons.length > 1 && (
        <div className="no-scrollbar flex shrink-0 gap-1.5 overflow-x-auto border-b border-white/10 px-4 py-2.5">
          {seasons.map((s) => {
            const active = s.number === activeSeason.number;
            return (
              <button
                key={s.number}
                type="button"
                onClick={() => setSelectedSeasonNum(s.number)}
                className={`shrink-0 rounded-full px-3.5 py-1.5 text-xs font-medium transition-colors ${
                  active
                    ? "bg-white text-black"
                    : "text-white/65 hover:bg-white/10 hover:text-white"
                }`}
              >
                Season {s.number}
              </button>
            );
          })}
        </div>
      )}

      <div className="flex-1 overflow-y-auto px-3 py-3">
        <div className="space-y-1">
          {activeSeason.episodes.map((ep) => {
            const isCurrent =
              ep.season === currentSeason && ep.number === currentEpisode;
            return (
              <button
                key={`${ep.season}-${ep.number}`}
                type="button"
                onClick={() => {
                  onClose();
                  if (!isCurrent) onSelectEpisode(ep);
                }}
                className={`group flex w-full items-start gap-3 rounded-xl px-3 py-3 text-left transition-colors ${
                  isCurrent ? "bg-white/12" : "hover:bg-white/8"
                }`}
              >
                <div
                  className={`mt-0.5 flex h-8 w-8 shrink-0 items-center justify-center rounded-full text-xs font-semibold tabular-nums transition-colors ${
                    isCurrent
                      ? "bg-[#E50914] text-white"
                      : "bg-white/10 text-white/75 group-hover:bg-white group-hover:text-black"
                  }`}
                >
                  {isCurrent ? (
                    <Play className="h-3.5 w-3.5 fill-current pl-0.5" />
                  ) : (
                    ep.number
                  )}
                </div>
                <div className="min-w-0 flex-1">
                  <div className="flex items-baseline justify-between gap-2">
                    <span className="truncate text-sm font-medium text-white">
                      {ep.title || `Episode ${ep.number}`}
                    </span>
                    {ep.duration && (
                      <span className="shrink-0 font-mono-tech text-[11px] text-white/50">
                        {ep.duration}
                      </span>
                    )}
                  </div>
                  {ep.overview && (
                    <p className="mt-1 line-clamp-2 text-xs leading-relaxed text-white/55">
                      {ep.overview}
                    </p>
                  )}
                  {isCurrent && (
                    <span className="mt-1 inline-block text-[10px] font-semibold uppercase tracking-wider text-[#E50914]">
                      Playing
                    </span>
                  )}
                </div>
              </button>
            );
          })}
        </div>
      </div>
    </div>
  );
}
