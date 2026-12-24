import { Info, Play, Sparkles, Star } from "lucide-react";
import { useNavigate } from "react-router-dom";
import type { CatalogCard } from "../types/api";
import { apiUrl } from "../api/client";
import { providerLabel } from "../utils/format";

interface HeroBannerProps {
  item: CatalogCard | null;
}

export function HeroBanner({ item }: HeroBannerProps) {
  const navigate = useNavigate();

  if (!item) {
    return (
      <div className="relative overflow-hidden rounded-3xl border border-[#1F1F23] bg-gradient-to-br from-[#1B1218] via-[#131317] to-[#0B0B0F] px-8 py-14 md:px-12">
        <div className="max-w-2xl">
          <span className="inline-flex items-center gap-1.5 rounded-full border border-[#E50914]/30 bg-[#E50914]/10 px-3 py-1 font-mono-tech text-xs font-semibold text-[#E50914]">
            <Sparkles className="h-3.5 w-3.5" />
            MOVIEBOX STREAM STUDIO
          </span>
          <h1 className="mt-4 font-display text-3xl font-extrabold tracking-tight text-white md:text-5xl">
            Cinema-Grade Local Streaming.
          </h1>
          <p className="mt-3 text-base text-[#A1A1AA]">
            Press <kbd className="rounded bg-white/10 px-1.5 py-0.5 font-mono-tech text-xs text-white">⌘K</kbd> to search movies &amp; series, open Live TV playlists, or stream downloaded media offline with full subtitle styling and multi-audio control.
          </p>
        </div>
      </div>
    );
  }

  const params = new URLSearchParams({ title: item.title });
  if (item.media_type.toLowerCase() === "series") {
    params.set("season", String(item.season || 1));
    params.set("episode", String(item.episode || 1));
  }
  return (
    <section className="relative min-h-[380px] overflow-hidden rounded-3xl border border-[#1F1F23] bg-[#131317] md:min-h-[460px]">
      {item.poster_url && (
        <img
          src={apiUrl(item.poster_url)}
          alt={item.title}
          className="absolute inset-0 h-full w-full scale-105 object-cover object-center opacity-50 blur-[2px] md:blur-0"
        />
      )}
      <div className="absolute inset-0 bg-gradient-to-r from-[#0B0B0F] via-[#0B0B0F]/80 to-transparent" />
      <div className="absolute inset-0 bg-gradient-to-t from-[#0B0B0F] via-transparent to-[#0B0B0F]/40" />

      <div className="relative z-10 flex h-full min-h-[380px] flex-col justify-end p-7 md:min-h-[460px] md:max-w-2xl md:p-12">
        <div className="flex flex-wrap items-center gap-2">
          <span className="inline-flex items-center gap-1.5 rounded-full bg-[#E50914] px-3 py-1 font-mono-tech text-[11px] font-bold uppercase tracking-wider text-white">
            Featured
          </span>
          <span className="rounded-full border border-white/15 bg-black/50 px-2.5 py-1 font-mono-tech text-xs text-[#D4D4D8] backdrop-blur-md">
            {providerLabel(item.provider)} · {item.media_type === "series" ? "Series" : "Movie"}
          </span>
          {item.year && (
            <span className="rounded-full border border-white/15 bg-black/50 px-2.5 py-1 font-mono-tech text-xs text-[#D4D4D8] backdrop-blur-md">
              {item.year}
            </span>
          )}
          {item.rating && (
            <span className="inline-flex items-center gap-1 rounded-full border border-amber-400/30 bg-black/50 px-2.5 py-1 font-mono-tech text-xs font-semibold text-amber-400 backdrop-blur-md">
              <Star className="h-3 w-3 fill-amber-400" />
              {item.rating}
            </span>
          )}
        </div>

        <h1 className="mt-4 font-display text-3xl font-extrabold tracking-tight text-white drop-shadow-md md:text-5xl">
          {item.title}
        </h1>

        <div className="mt-6 flex flex-wrap items-center gap-3">
          <button
            type="button"
            onClick={() =>
              navigate(`/watch/${encodeURIComponent(item.provider)}/${encodeURIComponent(item.id)}?${params}`)
            }
            className="inline-flex items-center gap-2 rounded-xl bg-[#E50914] px-6 py-3 text-sm font-bold text-white shadow-lg shadow-[#E50914]/35 transition-transform hover:scale-[1.02] hover:bg-[#f4121e]"
          >
            <Play className="h-4 w-4 fill-current" />
            Play Now
          </button>

          <button
            type="button"
            onClick={() =>
              navigate(`/details/${encodeURIComponent(item.provider)}/${encodeURIComponent(item.id)}`)
            }
            className="inline-flex items-center gap-2 rounded-xl border border-white/20 bg-white/10 px-5 py-3 text-sm font-semibold text-white backdrop-blur-md transition-colors hover:bg-white/20"
          >
            <Info className="h-4 w-4" />
            More info
          </button>
        </div>
      </div>
    </section>
  );
}
