import { useEffect, useMemo, useState } from "react";
import { AlertTriangle, Loader2, Plus, Radio, Search, Trash2, Tv } from "lucide-react";
import { useNavigate } from "react-router-dom";
import { api } from "../api/client";
import type { TvChannelsResponse } from "../types/api";

export function LiveTvPage({ viewer }: { viewer: boolean }) {
  const navigate = useNavigate();
  const [data, setData] = useState<TvChannelsResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [newUrl, setNewUrl] = useState("");
  const [adding, setAdding] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [selectedGroup, setSelectedGroup] = useState("All");
  const [filterText, setFilterText] = useState("");

  const load = async () => {
    setLoading(true);
    try {
      const res = await api.getTvChannels();
      setData(res);
      setSelectedGroup((prev) =>
        prev === "All" || res.groups.includes(prev) ? prev : "All",
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed loading playlists");
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    load();
  }, []);

  const handleAdd = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!newUrl.trim()) return;
    setAdding(true);
    setError(null);
    try {
      await api.addTvPlaylist(newUrl.trim());
      setNewUrl("");
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed adding playlist");
    } finally {
      setAdding(false);
    }
  };

  const handleRemove = async (url: string) => {
    setError(null);
    try {
      await api.removeTvPlaylist(url);
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed removing playlist");
    }
  };

  const filteredChannels = useMemo(() => {
    if (!data) return [];
    const q = filterText.trim().toLowerCase();
    return data.channels.filter((ch) => {
      const groupMatch = selectedGroup === "All" || ch.group === selectedGroup;
      const textMatch =
        !q || ch.name.toLowerCase().includes(q) || ch.group.toLowerCase().includes(q);
      return groupMatch && textMatch;
    });
  }, [data, selectedGroup, filterText]);

  return (
    <div className="mx-auto max-w-[1440px] space-y-6 px-5 py-8 pb-16">
      <div className="flex flex-wrap items-center justify-between gap-4">
        <div className="flex items-center gap-3">
          <span className="flex h-11 w-11 items-center justify-center rounded-xl bg-[#E50914]/15 text-[#E50914]">
            <Radio className="h-6 w-6" />
          </span>
          <div>
            <h1 className="font-display text-2xl font-bold text-white">Live TV</h1>
            <p className="text-xs text-[#A1A1AA]">
              M3U / M3U8 playlists shared with MovieBox-Tui config
            </p>
          </div>
        </div>

        {!viewer && <form onSubmit={handleAdd} className="flex w-full max-w-xl gap-2">
          <input
            value={newUrl}
            onChange={(e) => setNewUrl(e.target.value)}
            placeholder="Paste M3U URL or local file path (~/*.m3u)..."
            className="flex-1 rounded-xl border border-[#26262E] bg-[#131317] px-4 py-2 text-sm text-white placeholder-[#71717A] outline-none focus:border-[#E50914]"
          />
          <button
            type="submit"
            disabled={adding}
            className="inline-flex items-center gap-1.5 rounded-xl bg-[#E50914] px-4 py-2 text-xs font-bold text-white hover:bg-[#f4121e] disabled:opacity-50"
          >
            {adding ? <Loader2 className="h-4 w-4 animate-spin" /> : <Plus className="h-4 w-4" />}
            Add Playlist
          </button>
        </form>}
      </div>

      {error && (
        <div className="rounded-xl border border-red-500/30 bg-red-500/10 px-4 py-3 text-sm text-red-200">
          {error}
        </div>
      )}

      {data && data.warnings.length > 0 && (
        <div className="rounded-xl border border-amber-500/30 bg-amber-500/10 px-4 py-3 text-sm text-amber-200">
          <div className="flex items-start gap-2.5">
            <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-amber-400" />
            <div className="space-y-1">
              {data.warnings.map((w, i) => (
                <p key={`${i}-${w}`}>{w}</p>
              ))}
            </div>
          </div>
        </div>
      )}

      {data && data.playlists.length > 0 && (
        <div className="flex flex-wrap gap-2">
          {data.playlists.map((pl) => (
            <div
              key={pl}
              className="flex items-center gap-2 rounded-full border border-[#26262E] bg-[#131317] px-3 py-1 text-xs text-[#D4D4D8]"
            >
              <span className="max-w-xs truncate font-mono-tech">{pl}</span>
              <button
                type="button"
                onClick={() => handleRemove(pl)}
                aria-label={`Remove playlist ${pl}`}
                className="text-[#71717A] hover:text-red-400"
              >
                <Trash2 className="h-3.5 w-3.5" />
              </button>
            </div>
          ))}
        </div>
      )}

      <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
        <div className="no-scrollbar flex min-w-0 flex-1 flex-nowrap gap-1.5 overflow-x-auto pb-1">
          {["All", ...(data?.groups ?? [])].map((grp) => (
            <button
              key={grp}
              type="button"
              onClick={() => setSelectedGroup(grp)}
              className={`shrink-0 whitespace-nowrap rounded-full px-3.5 py-1.5 text-xs font-medium transition-colors ${
                selectedGroup === grp
                  ? "bg-[#E50914] text-white"
                  : "bg-[#131317] text-[#A1A1AA] hover:text-white"
              }`}
            >
              {grp}
            </button>
          ))}
        </div>

        <div className="relative w-full shrink-0 sm:w-64">
          <Search className="absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-[#71717A]" />
          <input
            value={filterText}
            onChange={(e) => setFilterText(e.target.value)}
            placeholder="Filter channels..."
            className="w-full rounded-xl border border-[#26262E] bg-[#131317] py-1.5 pl-9 pr-3 text-xs text-white outline-none focus:border-[#E50914]"
          />
        </div>
      </div>

      {loading ? (
        <div className="flex justify-center py-20">
          <Loader2 className="h-7 w-7 animate-spin text-[#E50914]" />
        </div>
      ) : filteredChannels.length === 0 ? (
        <div className="rounded-2xl border border-[#1F1F23] bg-[#131317] py-16 text-center text-sm text-[#71717A]">
          No channels loaded yet. Paste an M3U playlist URL above to start streaming Live TV.
        </div>
      ) : (
        <div className="grid grid-cols-2 gap-3 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5">
          {filteredChannels.map((ch) => (
            <button
              key={`${ch.tv_relay_key}-${ch.name}`}
              type="button"
              onClick={() =>
                navigate(
                  `/watch/tv/live?tv=${encodeURIComponent(ch.tv_relay_key)}&title=${encodeURIComponent(ch.name)}`,
                )
              }
              className="group flex items-center gap-3 rounded-xl border border-[#1F1F23] bg-[#131317] p-3.5 text-left transition-all hover:border-[#E50914] hover:bg-[#191922]"
            >
              <div className="flex h-12 w-12 shrink-0 items-center justify-center overflow-hidden rounded-xl bg-[#0B0B0F] p-1">
                {ch.logo ? (
                  <img src={ch.logo} alt={ch.name} className="h-full w-full object-contain" />
                ) : (
                  <Tv className="h-5 w-5 text-[#71717A]" />
                )}
              </div>
              <div className="min-w-0 flex-1">
                <p className="truncate text-sm font-semibold text-white group-hover:text-[#E50914]">
                  {ch.name}
                </p>
                <p className="truncate font-mono-tech text-[11px] text-[#71717A]">{ch.group}</p>
              </div>
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
