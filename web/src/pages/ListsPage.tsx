import { useEffect, useState, type FormEvent } from "react";
import { Bookmark, Loader2, Plus, Trash2 } from "lucide-react";
import { useNavigate } from "react-router-dom";
import { api, apiUrl } from "../api/client";
import type { UserWatchlist } from "../types/api";

export function ListsPage() {
  const navigate = useNavigate();
  const [lists, setLists] = useState<UserWatchlist[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [newTitle, setNewTitle] = useState("");
  const [creating, setCreating] = useState(false);

  const load = async () => {
    setLoading(true);
    setError(null);
    try {
      const res = await api.getLists();
      setLists(res.lists);
      setSelectedId((prev) =>
        prev && res.lists.some((l) => l.id === prev) ? prev : res.lists[0]?.id ?? null,
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed loading watchlists");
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

  const handleCreate = async (e: FormEvent) => {
    e.preventDefault();
    const title = newTitle.trim();
    if (!title || creating) return;
    setCreating(true);
    setError(null);
    try {
      const created = await api.createList({ title });
      setLists((prev) => [created, ...prev]);
      setSelectedId(created.id);
      setNewTitle("");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed creating list");
    } finally {
      setCreating(false);
    }
  };

  const handleDeleteList = async (id: string) => {
    setError(null);
    try {
      await api.deleteList(id);
      setLists((prev) => {
        const next = prev.filter((l) => l.id !== id);
        if (selectedId === id) setSelectedId(next[0]?.id ?? null);
        return next;
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed deleting list");
    }
  };

  const handleRemoveItem = async (listId: string, provider: string, subjectId: string) => {
    setError(null);
    try {
      const updated = await api.removeListItem(listId, provider, subjectId);
      setLists((prev) => prev.map((l) => (l.id === listId ? updated : l)));
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed removing item");
    }
  };

  const selected = lists.find((l) => l.id === selectedId) ?? null;

  return (
    <div className="mx-auto max-w-[1440px] space-y-6 px-5 py-8 pb-16">
      <div className="flex flex-wrap items-center justify-between gap-4">
        <div className="flex items-center gap-3">
          <span className="flex h-11 w-11 items-center justify-center rounded-xl bg-[#E50914]/15 text-[#E50914]">
            <Bookmark className="h-6 w-6" />
          </span>
          <div>
            <h1 className="font-display text-2xl font-bold text-white">Watchlists</h1>
            <p className="text-xs text-[#A1A1AA]">
              Custom collections synced across devices with dynamic artwork
            </p>
          </div>
        </div>

        <form onSubmit={handleCreate} className="flex gap-2">
          <input
            id="new-watchlist-name"
            name="new-watchlist-name"
            value={newTitle}
            onChange={(e) => setNewTitle(e.target.value)}
            placeholder="New watchlist name..."
            className="w-56 rounded-xl border border-[#26262E] bg-[#131317] px-3.5 py-2 text-sm text-white outline-none focus:border-[#E50914]"
          />
          <button
            type="submit"
            disabled={creating || !newTitle.trim()}
            className="inline-flex items-center gap-1.5 rounded-xl bg-[#E50914] px-4 py-2 text-sm font-semibold text-white hover:bg-[#f4121e] disabled:opacity-50"
          >
            <Plus className="h-4 w-4" />
            Create
          </button>
        </form>
      </div>

      {error && (
        <div className="rounded-xl border border-red-500/30 bg-red-500/10 px-4 py-3 text-sm text-red-200">
          {error}
        </div>
      )}

      {loading ? (
        <div className="flex justify-center py-16">
          <Loader2 className="h-7 w-7 animate-spin text-[#E50914]" />
        </div>
      ) : lists.length === 0 ? (
        <div className="rounded-2xl border border-[#1F1F23] bg-[#131317] py-16 text-center text-sm text-[#71717A]">
          Create your first watchlist above, then click &quot;+ List&quot; on any movie or series.
        </div>
      ) : (
        <div className="grid grid-cols-1 gap-6 lg:grid-cols-[280px_1fr]">
          <div className="space-y-2">
            {lists.map((list) => {
              const active = list.id === selected?.id;
              return (
                <div
                  key={list.id}
                  className={`flex items-center gap-3 rounded-2xl border p-2.5 transition-colors ${
                    active
                      ? "border-[#E50914] bg-[#E50914]/10"
                      : "border-[#1F1F23] bg-[#131317] hover:border-[#2F2F38]"
                  }`}
                >
                  <button
                    type="button"
                    onClick={() => setSelectedId(list.id)}
                    className="flex min-w-0 flex-1 items-center gap-3 text-left"
                  >
                    <div className="h-12 w-9 shrink-0 overflow-hidden rounded-lg bg-[#0B0B0F]">
                      {list.poster_proxy_url ? (
                        <img
                          src={apiUrl(list.poster_proxy_url)}
                          alt=""
                          className="h-full w-full object-cover"
                        />
                      ) : (
                        <div className="flex h-full items-center justify-center text-[#71717A]">
                          <Bookmark className="h-4 w-4" />
                        </div>
                      )}
                    </div>
                    <div className="min-w-0">
                      <p className="truncate text-sm font-semibold text-white">{list.title}</p>
                      <p className="font-mono-tech text-[11px] text-[#A1A1AA]">
                        {list.items.length} {list.items.length === 1 ? "title" : "titles"}
                      </p>
                    </div>
                  </button>
                  <button
                    type="button"
                    aria-label={`Delete ${list.title}`}
                    onClick={() => void handleDeleteList(list.id)}
                    className="rounded-lg p-1.5 text-[#A1A1AA] hover:bg-red-500/20 hover:text-red-300"
                  >
                    <Trash2 className="h-4 w-4" />
                  </button>
                </div>
              );
            })}
          </div>

          <div className="rounded-2xl border border-[#1F1F23] bg-[#131317] p-5">
            {selected ? (
              <>
                <div className="mb-4 flex items-center justify-between border-b border-[#1F1F23] pb-3">
                  <div>
                    <h2 className="font-display text-lg font-bold text-white">{selected.title}</h2>
                    {selected.description && (
                      <p className="text-xs text-[#A1A1AA]">{selected.description}</p>
                    )}
                  </div>
                  <span className="font-mono-tech text-xs text-[#A1A1AA]">
                    {selected.items.length} saved
                  </span>
                </div>

                {selected.items.length === 0 ? (
                  <p className="py-12 text-center text-sm text-[#71717A]">
                    This list is empty. Open any title and click &quot;+ List&quot; to add it.
                  </p>
                ) : (
                  <div className="grid grid-cols-2 gap-4 sm:grid-cols-3 md:grid-cols-4">
                    {selected.items.map((item) => (
                      <div key={`${item.provider}-${item.subject_id}`} className="group relative">
                        <button
                          type="button"
                          onClick={() =>
                            navigate(
                              `/details/${encodeURIComponent(item.provider)}/${encodeURIComponent(item.subject_id)}`,
                            )
                          }
                          className="w-full overflow-hidden rounded-xl border border-[#26262E] bg-[#0B0B0F] text-left transition-colors hover:border-[#E50914]"
                        >
                          <div className="aspect-[2/3] w-full overflow-hidden bg-[#0B0B0F]">
                            {item.cover_url ? (
                              <img
                                src={apiUrl(`/api/poster-proxy?url=${encodeURIComponent(item.cover_url)}`)}
                                alt={item.title}
                                className="h-full w-full object-cover"
                              />
                            ) : (
                              <div className="flex h-full items-center justify-center text-xs text-[#71717A]">
                                No Poster
                              </div>
                            )}
                          </div>
                          <div className="p-2.5">
                            <p className="truncate text-xs font-semibold text-white">{item.title}</p>
                            <p className="font-mono-tech text-[10px] text-[#71717A]">
                              {item.release_year || (item.stype === 2 ? "Series" : "Movie")}
                            </p>
                          </div>
                        </button>
                        <button
                          type="button"
                          aria-label={`Remove ${item.title}`}
                          onClick={() =>
                            void handleRemoveItem(selected.id, item.provider, item.subject_id)
                          }
                          className="absolute right-2 top-2 rounded-full bg-black/75 p-1.5 text-white/80 hover:bg-red-600 hover:text-white"
                        >
                          <Trash2 className="h-3.5 w-3.5" />
                        </button>
                      </div>
                    ))}
                  </div>
                )}
              </>
            ) : null}
          </div>
        </div>
      )}
    </div>
  );
}
