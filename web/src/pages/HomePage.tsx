import { useEffect, useRef, useState } from "react";
import { AlertCircle, Radio, RefreshCw, Tv } from "lucide-react";
import { useNavigate } from "react-router-dom";
import { api } from "../api/client";
import type { HomeResponse } from "../types/api";
import { HeroBanner } from "../components/HeroBanner";
import { MediaRow } from "../components/MediaRow";

export function HomePage() {
  const navigate = useNavigate();
  const [data, setData] = useState<HomeResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const lastLoadAtRef = useRef(0);

  const load = async () => {
    lastLoadAtRef.current = Date.now();
    setLoading(true);
    try {
      const res = await api.getHome();
      setData(res);
      if (res.continue_watching.length > 0) {
        try {
          const lastWarm = Number(sessionStorage.getItem("mb:prewarm_at") ?? "0");
          if (Date.now() - lastWarm > 5 * 60_000) {
            sessionStorage.setItem("mb:prewarm_at", String(Date.now()));
            void api
              .prewarmContinueWatching(
                res.continue_watching.slice(0, 2).map((item) => ({
                  provider: item.provider,
                  subject_id: item.id,
                  season: item.season ?? 0,
                  episode: item.episode ?? 0,
                  is_series: item.media_type === "series",
                })),
              )
              .catch(() => undefined);
          }
        } catch {
          // ignore storage errors
        }
      }
    } catch (err) {
      setData({
        hero: null,
        continue_watching: [],
        trending: [],
        top_rated: [],
        popular: [],
        live_channels: [],
        warning: err instanceof Error ? err.message : "Failed loading homepage",
      });
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
    const onSynced = (evt: Event) => {
      const detail = (evt as CustomEvent<{ prefs?: unknown; history_revision?: number } | undefined>).detail;
      // Skip prefs-only sync events or redundant echoes immediately after initial load.
      if (detail?.prefs && detail.history_revision === undefined) return;
      if (Date.now() - lastLoadAtRef.current < 2500) return;
      void load();
    };
    window.addEventListener("moviebox:synced", onSynced);
    return () => window.removeEventListener("moviebox:synced", onSynced);
  }, []);

  if (loading) {
    return (
      <div className="mx-auto max-w-[1600px] space-y-10 px-5 py-6">
        <div className="h-[420px] animate-pulse rounded-3xl bg-[#131317]" />
        <div className="grid grid-cols-2 gap-4 sm:grid-cols-4 md:grid-cols-6">
          {Array.from({ length: 6 }).map((_, i) => (
            <div key={i} className="aspect-[2/3] animate-pulse rounded-xl bg-[#131317]" />
          ))}
        </div>
      </div>
    );
  }

  return (
    <div className="mx-auto max-w-[1600px] space-y-10 px-5 py-6 pb-16">
      <HeroBanner item={data?.hero ?? null} />

      {data?.warning && (
        <div className="flex flex-wrap items-center justify-between gap-3 rounded-2xl border border-amber-500/30 bg-amber-500/10 px-5 py-3 text-sm text-amber-200">
          <div className="flex items-center gap-2.5">
            <AlertCircle className="h-4 w-4 shrink-0 text-amber-400" />
            <span>Upstream catalog notice: {data.warning}</span>
          </div>
          <button
            type="button"
            onClick={load}
            className="inline-flex items-center gap-1.5 rounded-lg bg-white/10 px-3 py-1.5 text-xs font-semibold text-white hover:bg-white/20"
          >
            <RefreshCw className="h-3.5 w-3.5" />
            Retry
          </button>
        </div>
      )}

      {data && data.continue_watching.length > 0 && (
        <MediaRow
          title="Continue Watching"
          subtitle="Click to resume instantly · Info icon for details"
          items={data.continue_watching}
          mode="continue"
        />
      )}

      {data && (
        <>
          <MediaRow title="Trending Now" items={data.trending} />
          <MediaRow title="Top Rated" items={data.top_rated} />
          <MediaRow title="Most Popular" items={data.popular} />
        </>
      )}

      {data && data.live_channels.length > 0 && (
        <section>
          <div className="mb-3 flex items-center justify-between">
            <div className="flex items-center gap-2">
              <Radio className="h-5 w-5 text-[#E50914]" />
              <h2 className="font-display text-xl font-bold text-white md:text-2xl">
                Live TV Channels
              </h2>
            </div>
            <button
              type="button"
              onClick={() => navigate("/live")}
              className="text-xs font-semibold text-[#E50914] hover:underline"
            >
              View All Channels →
            </button>
          </div>
          <div className="grid grid-cols-2 gap-3 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-6">
            {data.live_channels.map((ch) => (
              <button
                key={`${ch.relay_key}-${ch.name}`}
                type="button"
                onClick={() =>
                  navigate(
                    `/watch/tv/live?tv=${encodeURIComponent(ch.relay_key)}&title=${encodeURIComponent(ch.name)}`,
                  )
                }
                className="flex items-center gap-3 rounded-xl border border-[#1F1F23] bg-[#131317] p-3 text-left transition-colors hover:border-[#E50914]"
              >
                <div className="flex h-10 w-10 shrink-0 items-center justify-center overflow-hidden rounded-lg bg-[#0B0B0F]">
                  {ch.logo ? (
                    <img src={ch.logo} alt={ch.name} className="h-full w-full object-contain" />
                  ) : (
                    <Tv className="h-5 w-5 text-[#71717A]" />
                  )}
                </div>
                <div className="min-w-0">
                  <p className="truncate text-sm font-semibold text-white">{ch.name}</p>
                  <p className="truncate font-mono-tech text-[11px] text-[#71717A]">
                    {ch.group || "Live"}
                  </p>
                </div>
              </button>
            ))}
          </div>
        </section>
      )}
    </div>
  );
}
