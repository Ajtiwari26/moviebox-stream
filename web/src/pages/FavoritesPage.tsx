import { useEffect, useRef, useState } from "react";
import { Heart, Loader2, RefreshCw, Trash2 } from "lucide-react";
import { useNavigate } from "react-router-dom";
import { api } from "../api/client";
import type { FavoriteItem } from "../types/api";
import { MediaCard } from "../components/MediaCard";

export function FavoritesPage() {
  const navigate = useNavigate();
  const [items, setItems] = useState<FavoriteItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [removingKey, setRemovingKey] = useState<string | null>(null);
  const removingRef = useRef<Set<string>>(new Set());

  const load = async () => {
    setLoading(true);
    setError(null);
    try {
      const res = await api.getFavorites();
      setItems(res);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed loading favorites");
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
    const onSynced = () => void load();
    window.addEventListener("moviebox:synced", onSynced);
    return () => window.removeEventListener("moviebox:synced", onSynced);
  }, []);

  const handleRemove = async (fav: FavoriteItem) => {
    const key = `${fav.provider}-${fav.subject_id}`;
    if (removingRef.current.has(key)) return;
    removingRef.current.add(key);
    setRemovingKey(key);
    setError(null);
    try {
      await api.toggleFavorite({
        provider: fav.provider,
        subject_id: fav.subject_id,
        title: fav.title,
        cover_url: fav.cover_url,
        is_series: fav.media_type === "series",
        release_year: fav.release_year || null,
      });
      setItems((prev) => prev.filter((item) => `${item.provider}-${item.subject_id}` !== key));
    } catch (err) {
      setError(
        err instanceof Error
          ? `Failed removing "${fav.title}" from favorites: ${err.message}`
          : `Failed removing "${fav.title}" from favorites.`,
      );
    } finally {
      removingRef.current.delete(key);
      setRemovingKey((prev) => (prev === key ? null : prev));
    }
  };

  return (
    <div className="mx-auto max-w-[1440px] space-y-6 px-5 py-8 pb-16">
      <div className="flex items-center gap-3">
        <span className="flex h-11 w-11 items-center justify-center rounded-xl bg-[#E50914]/15 text-[#E50914]">
          <Heart className="h-6 w-6 fill-[#E50914]" />
        </span>
        <div>
          <h1 className="font-display text-2xl font-bold text-white">Favorites Library</h1>
          <p className="text-xs text-[#A1A1AA]">
            Synced directly with MovieBox-Tui favorites.json
          </p>
        </div>
      </div>

      {error && (
        <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-red-500/30 bg-red-500/10 px-4 py-3 text-sm text-red-200">
          <span>{error}</span>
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

      {loading ? (
        <div className="flex justify-center py-16">
          <Loader2 className="h-7 w-7 animate-spin text-[#E50914]" />
        </div>
      ) : items.length === 0 ? (
        <div className="rounded-2xl border border-[#1F1F23] bg-[#131317] py-16 text-center text-sm text-[#71717A]">
          {error
            ? "Unable to load favorites right now."
            : 'No favorite titles yet. Open any movie or series and click "Add to Favorites".'}
        </div>
      ) : (
        <div className="grid grid-cols-2 gap-4 sm:grid-cols-4 md:grid-cols-6">
          {items.map((fav) => {
            const key = `${fav.provider}-${fav.subject_id}`;
            const isRemoving = removingKey === key;
            return (
              <div key={key} className="relative">
                <MediaCard
                  item={{
                    id: fav.subject_id,
                    provider: fav.provider,
                    title: fav.title,
                    media_type: fav.media_type,
                    year: fav.release_year || null,
                    poster_url: fav.poster_proxy_url,
                    raw_poster_url: fav.cover_url,
                    rating: null,
                    quality: null,
                    progress_pct: null,
                    season: null,
                    episode: null,
                  }}
                  onClick={() =>
                    navigate(
                      `/details/${encodeURIComponent(fav.provider)}/${encodeURIComponent(fav.subject_id)}`,
                    )
                  }
                />
                <button
                  type="button"
                  disabled={isRemoving}
                  aria-label={`Remove ${fav.title} from favorites`}
                  title="Remove from favorites"
                  onClick={(e) => {
                    e.stopPropagation();
                    void handleRemove(fav);
                  }}
                  className="absolute bottom-[54px] right-2.5 z-10 flex h-8 w-8 items-center justify-center rounded-full border border-white/20 bg-black/75 text-white/90 backdrop-blur-md transition-all hover:scale-105 hover:border-red-400/50 hover:bg-red-500/80 hover:text-white disabled:opacity-50"
                >
                  {isRemoving ? (
                    <Loader2 className="h-3.5 w-3.5 animate-spin" />
                  ) : (
                    <Trash2 className="h-3.5 w-3.5" />
                  )}
                </button>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
