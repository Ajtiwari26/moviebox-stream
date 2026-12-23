import { useRef } from "react";
import { ChevronLeft, ChevronRight } from "lucide-react";
import { useNavigate } from "react-router-dom";
import { api } from "../api/client";
import type { CatalogCard } from "../types/api";
import { MediaCard } from "./MediaCard";

interface MediaRowProps {
  title: string;
  subtitle?: string;
  items: CatalogCard[];
  mode?: "default" | "continue";
}

function buildContinueWatchUrl(item: CatalogCard): string {
  const qs = new URLSearchParams();
  if (item.season) qs.set("season", String(item.season));
  if (item.episode) qs.set("episode", String(item.episode));
  if (item.progress_seconds && item.progress_seconds > 5) {
    qs.set("t", String(Math.floor(item.progress_seconds)));
  }
  if (item.stream_filename) qs.set("stream", item.stream_filename);
  qs.set("title", item.title);
  return `/watch/${encodeURIComponent(item.provider)}/${encodeURIComponent(item.id)}?${qs.toString()}`;
}

export function MediaRow({ title, subtitle, items, mode = "default" }: MediaRowProps) {
  const scrollerRef = useRef<HTMLDivElement>(null);
  const navigate = useNavigate();

  if (items.length === 0) return null;

  const isContinue = mode === "continue";

  const scrollByAmount = (dir: -1 | 1) => {
    const el = scrollerRef.current;
    if (!el) return;
    el.scrollBy({ left: dir * el.clientWidth * 0.78, behavior: "smooth" });
  };

  return (
    <section className="relative group/row">
      <div className="mb-3 flex items-baseline justify-between px-1">
        <div>
          <h2 className="font-display text-xl font-bold tracking-tight text-white md:text-2xl">
            {title}
          </h2>
          {subtitle && <p className="mt-0.5 text-xs text-[#71717A]">{subtitle}</p>}
        </div>
      </div>

      <div className="relative">
        <button
          type="button"
          onClick={() => scrollByAmount(-1)}
          aria-label={`Scroll ${title} left`}
          className="absolute left-0 top-[36%] z-20 hidden h-11 w-11 -translate-y-1/2 items-center justify-center rounded-full border border-white/15 bg-black/75 text-white opacity-0 shadow-xl backdrop-blur-md transition-opacity hover:bg-black group-hover/row:opacity-100 md:flex"
        >
          <ChevronLeft className="h-5 w-5" />
        </button>

        <div
          ref={scrollerRef}
          className="no-scrollbar flex gap-4 overflow-x-auto scroll-smooth pb-2"
        >
          {items.map((item) => {
            const detailsUrl = `/details/${encodeURIComponent(item.provider)}/${encodeURIComponent(item.id)}`;
            const key = isContinue
              ? `${title}-${item.provider}-${item.id}-s${item.season ?? 0}e${item.episode ?? 0}`
              : `${title}-${item.provider}-${item.id}`;

            return (
              <div key={key} className="w-36 shrink-0 sm:w-44 md:w-48">
                <MediaCard
                  item={item}
                  primaryActionLabel={isContinue ? "Resume" : undefined}
                  onClick={() => navigate(isContinue ? buildContinueWatchUrl(item) : detailsUrl)}
                  onInfoClick={isContinue ? () => navigate(detailsUrl) : undefined}
                  onPrefetch={() =>
                    isContinue
                      ? api.prefetchTitleAndStreams(item.provider, item.id, {
                          season: item.season ?? 0,
                          episode: item.episode ?? 0,
                          isSeries: item.media_type === "series",
                        })
                      : api.prefetchTitleAndStreams(item.provider, item.id)
                  }
                />
              </div>
            );
          })}
        </div>

        <button
          type="button"
          onClick={() => scrollByAmount(1)}
          aria-label={`Scroll ${title} right`}
          className="absolute right-0 top-[36%] z-20 hidden h-11 w-11 -translate-y-1/2 items-center justify-center rounded-full border border-white/15 bg-black/75 text-white opacity-0 shadow-xl backdrop-blur-md transition-opacity hover:bg-black group-hover/row:opacity-100 md:flex"
        >
          <ChevronRight className="h-5 w-5" />
        </button>
      </div>
    </section>
  );
}
