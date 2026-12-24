import { useEffect, useRef, type KeyboardEvent } from "react";
import { Film, Info, Play, Star } from "lucide-react";
import type { CatalogCard } from "../types/api";
import { apiUrl } from "../api/client";
import { providerLabel } from "../utils/format";

interface MediaCardProps {
  item: CatalogCard;
  onClick: () => void;
  onInfoClick?: () => void;
  onPrefetch?: () => void;
  primaryActionLabel?: string;
}

export function MediaCard({
  item,
  onClick,
  onInfoClick,
  onPrefetch,
  primaryActionLabel,
}: MediaCardProps) {
  const prefetchTimerRef = useRef<number | null>(null);
  const onPrefetchRef = useRef(onPrefetch);
  onPrefetchRef.current = onPrefetch;

  const clearPrefetchTimer = () => {
    if (prefetchTimerRef.current !== null) {
      window.clearTimeout(prefetchTimerRef.current);
      prefetchTimerRef.current = null;
    }
  };

  useEffect(() => clearPrefetchTimer, []);

  const handleMouseEnter = () => {
    if (!onPrefetchRef.current) return;
    clearPrefetchTimer();
    prefetchTimerRef.current = window.setTimeout(() => {
      prefetchTimerRef.current = null;
      onPrefetchRef.current?.();
    }, 180);
  };

  const handleKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.target !== e.currentTarget) return;
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      onClick();
    }
  };

  return (
    <div
      role="button"
      tabIndex={0}
      onClick={onClick}
      onKeyDown={handleKeyDown}
      onFocus={handleMouseEnter}
      onBlur={clearPrefetchTimer}
      onPointerDown={() => onPrefetchRef.current?.()}
      onMouseEnter={handleMouseEnter}
      onMouseLeave={clearPrefetchTimer}
      className="group relative flex w-full cursor-pointer flex-col rounded-xl text-left outline-none focus-visible:ring-2 focus-visible:ring-[#E50914] focus-visible:ring-offset-2 focus-visible:ring-offset-[#0B0B0F]"
    >
      <div className="relative aspect-[2/3] w-full overflow-hidden rounded-xl border border-[#1F1F23] bg-[#131317] transition-all duration-200 group-hover:scale-[1.03] group-hover:border-white/30 group-hover:shadow-2xl group-hover:shadow-black/80">
        {item.poster_url ? (
          <img
            src={apiUrl(item.poster_url)}
            alt={item.title}
            loading="lazy"
            className="h-full w-full object-cover transition-transform duration-300 group-hover:scale-105"
          />
        ) : (
          <div className="flex h-full w-full flex-col items-center justify-center gap-2 bg-gradient-to-br from-[#1C1C24] to-[#0B0B0F] p-4 text-center text-[#71717A]">
            <Film className="h-8 w-8 opacity-40" />
            <span className="line-clamp-2 text-xs font-medium">{item.title}</span>
          </div>
        )}

        <div className="pointer-events-none absolute inset-0 bg-gradient-to-t from-black/90 via-black/15 to-transparent opacity-80 transition-opacity group-hover:opacity-100" />

        <div className="absolute left-2.5 right-2.5 top-2.5 flex items-center justify-between gap-1">
          {item.rating && (
            <span className="inline-flex items-center gap-1 rounded-md bg-black/75 px-1.5 py-0.5 font-mono-tech text-[11px] font-semibold text-amber-400 backdrop-blur-md">
              <Star className="h-3 w-3 fill-amber-400" />
              {item.rating}
            </span>
          )}
          {item.season && item.episode ? (
            <span className="ml-auto rounded-md bg-[#E50914] px-1.5 py-0.5 font-mono-tech text-[10px] font-bold text-white">
              S{item.season}:E{item.episode}
            </span>
          ) : (
            <span className="ml-auto rounded-md bg-black/70 px-1.5 py-0.5 font-mono-tech text-[10px] font-medium uppercase text-[#D4D4D8] backdrop-blur-md">
              {item.media_type === "series" ? "Series" : "Movie"}
            </span>
          )}
        </div>

        <div className="pointer-events-none absolute inset-0 flex flex-col items-center justify-center gap-2 opacity-0 transition-opacity duration-200 group-hover:opacity-100">
          <span className="flex h-12 w-12 items-center justify-center rounded-full bg-[#E50914] text-white shadow-lg shadow-[#E50914]/50">
            <Play className="h-5 w-5 fill-current pl-0.5" />
          </span>
          {primaryActionLabel && (
            <span className="rounded-md bg-black/75 px-2 py-0.5 font-mono-tech text-[11px] font-semibold text-white backdrop-blur-md">
              {primaryActionLabel}
            </span>
          )}
        </div>

        {onInfoClick && (
          <button
            type="button"
            aria-label="Details"
            title="Details"
            onClick={(e) => {
              e.stopPropagation();
              onInfoClick();
            }}
            className="absolute bottom-2.5 right-2.5 z-10 flex h-8 w-8 items-center justify-center rounded-full border border-white/20 bg-black/75 text-white/90 backdrop-blur-md transition-all hover:scale-105 hover:border-white/40 hover:bg-black hover:text-white focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[#E50914]"
          >
            <Info className="h-4 w-4" />
          </button>
        )}

        {typeof item.progress_pct === "number" && item.progress_pct > 0 && (
          <div className="absolute bottom-0 left-0 right-0 h-1 bg-white/20">
            <div
              className="h-full bg-[#E50914]"
              style={{ width: `${Math.min(100, Math.max(4, item.progress_pct))}%` }}
            />
          </div>
        )}
      </div>

      <div className="mt-2 px-0.5">
        <p className="line-clamp-1 text-sm font-medium text-[#F5F5F7] transition-colors group-hover:text-white">
          {item.title}
        </p>
        <p className="mt-0.5 font-mono-tech text-xs text-[#71717A]">
          {item.year ?? "—"} · {providerLabel(item.provider)}
        </p>
      </div>
    </div>
  );
}
