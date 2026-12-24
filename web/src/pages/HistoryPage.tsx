import { useEffect, useState } from "react";
import { CheckCircle2, Clock, Loader2, Play, RefreshCw, Trash2 } from "lucide-react";
import { useNavigate } from "react-router-dom";
import { api, apiUrl } from "../api/client";
import type { HistoryItem } from "../types/api";
import { formatTime, providerLabel } from "../utils/format";

export function HistoryPage() {
  const navigate = useNavigate();
  const [items, setItems] = useState<HistoryItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [clearing, setClearing] = useState(false);
  const [busyKey, setBusyKey] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = async () => {
    setLoading(true);
    setError(null);
    try {
      const res = await api.getHistory();
      setItems(res.recent);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed loading watch history");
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

  const rowKey = (i: HistoryItem) => `${i.provider}::${i.subject_id}::${i.season}::${i.episode}`;

  const handleRemove = async (item: HistoryItem) => {
    const key = rowKey(item);
    setBusyKey(key);
    setError(null);
    try {
      await api.removeHistoryItem(item.provider, item.subject_id, item.season, item.episode);
      setItems((prev) => prev.filter((r) => rowKey(r) !== key));
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not remove history item");
    } finally {
      setBusyKey(null);
    }
  };

  const handleMarkWatched = async (item: HistoryItem) => {
    const key = rowKey(item);
    setBusyKey(key);
    setError(null);
    try {
      await api.markWatched({
        provider: item.provider,
        subject_id: item.subject_id,
        title: item.title,
        cover_url: item.cover_url,
        is_series: item.stype === 2 || item.season > 0 || item.episode > 0,
        release_year: item.release_year || null,
        season: item.season,
        episode: item.episode,
        progress_seconds: item.duration_seconds ?? item.progress_seconds,
        duration_seconds: item.duration_seconds,
        completed: true,
      });
      await load();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not mark watched");
    } finally {
      setBusyKey(null);
    }
  };

  const handleClear = async () => {
    if (!items.length || clearing) return;
    setClearing(true);
    setError(null);
    try {
      await api.clearHistory();
      setItems([]);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Could not clear history");
    } finally {
      setClearing(false);
    }
  };

  const resumeItem = (item: HistoryItem) => {
    const qs = new URLSearchParams({
      season: String(item.season || 0),
      episode: String(item.episode || 0),
      title: item.title,
    });
    if (!item.completed && item.progress_seconds > 10) {
      qs.set("t", String(Math.floor(item.progress_seconds)));
    }
    navigate(
      `/watch/${encodeURIComponent(item.provider)}/${encodeURIComponent(item.subject_id)}?${qs.toString()}`,
    );
  };

  return (
    <div className="mx-auto max-w-[1440px] space-y-6 px-5 py-8 pb-16">
      <div className="flex flex-wrap items-center justify-between gap-4">
        <div className="flex items-center gap-3">
          <span className="flex h-11 w-11 items-center justify-center rounded-xl bg-[#E50914]/15 text-[#E50914]">
            <Clock className="h-6 w-6" />
          </span>
          <div>
            <h1 className="font-display text-2xl font-bold text-white">Watch History</h1>
            <p className="text-xs text-[#A1A1AA]">
              Synced across web and mobile with automatic resume timestamps
            </p>
          </div>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={() => void load()}
            className="inline-flex items-center gap-1.5 rounded-xl border border-[#26262E] bg-[#131317] px-3.5 py-2 text-xs font-semibold text-[#D4D4D8] hover:border-white/25 hover:text-white"
          >
            <RefreshCw className="h-3.5 w-3.5" />
            Refresh
          </button>
          {items.length > 0 && (
            <button
              type="button"
              disabled={clearing}
              onClick={() => void handleClear()}
              className="inline-flex items-center gap-1.5 rounded-xl border border-red-500/30 bg-red-500/10 px-3.5 py-2 text-xs font-semibold text-red-200 hover:bg-red-500/20 disabled:opacity-50"
            >
              <Trash2 className="h-3.5 w-3.5" />
              {clearing ? "Clearing…" : "Clear All"}
            </button>
          )}
        </div>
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
      ) : items.length === 0 ? (
        <div className="rounded-2xl border border-[#1F1F23] bg-[#131317] py-16 text-center text-sm text-[#71717A]">
          No playback history yet. Start watching any movie or episode to track progress here.
        </div>
      ) : (
        <div className="grid grid-cols-1 gap-4 md:grid-cols-2">
          {items.map((item) => {
            const key = rowKey(item);
            const busy = busyKey === key;
            const pct = item.completed ? 100 : Math.round(item.progress_pct ?? 0);
            return (
              <div
                key={key}
                className="flex gap-4 rounded-2xl border border-[#1F1F23] bg-[#131317] p-3 transition-colors hover:border-[#2F2F38]"
              >
                <button
                  type="button"
                  onClick={() =>
                    navigate(
                      `/details/${encodeURIComponent(item.provider)}/${encodeURIComponent(item.subject_id)}`,
                    )
                  }
                  className="h-28 w-20 shrink-0 overflow-hidden rounded-xl bg-[#0B0B0F]"
                >
                  {item.poster_proxy_url ? (
                    <img
                      src={apiUrl(item.poster_proxy_url)}
                      alt={item.title}
                      className="h-full w-full object-cover"
                    />
                  ) : (
                    <div className="flex h-full items-center justify-center text-[10px] text-[#71717A]">
                      No Art
                    </div>
                  )}
                </button>

                <div className="flex min-w-0 flex-1 flex-col justify-between">
                  <div>
                    <div className="flex items-start justify-between gap-2">
                      <button
                        type="button"
                        onClick={() =>
                          navigate(
                            `/details/${encodeURIComponent(item.provider)}/${encodeURIComponent(item.subject_id)}`,
                          )
                        }
                        className="truncate text-left font-display text-sm font-bold text-white hover:text-[#E50914]"
                      >
                        {item.title}
                      </button>
                      <span className="shrink-0 font-mono-tech text-[11px] text-[#71717A]">
                        {item.time_ago}
                      </span>
                    </div>
                    <p className="mt-1 text-xs text-[#A1A1AA]">
                      {providerLabel(item.provider)}
                      {(item.season > 0 || item.episode > 0) &&
                        ` · ${
                          item.season > 0 && item.episode > 0
                            ? `S${item.season} E${item.episode}`
                            : item.season > 0
                              ? `S${item.season}`
                              : `E${item.episode}`
                        }`}
                      {item.release_year && ` · ${item.release_year}`}
                    </p>
                  </div>

                  <div className="space-y-2">
                    <div className="flex items-center justify-between text-[11px] text-[#A1A1AA]">
                      <span>
                        {item.completed
                          ? "Completed"
                          : item.duration_seconds
                            ? `${formatTime(item.progress_seconds)} / ${formatTime(item.duration_seconds)}`
                            : `${formatTime(item.progress_seconds)} watched`}
                      </span>
                      <span className="font-mono-tech">{pct}%</span>
                    </div>
                    <div className="h-1.5 overflow-hidden rounded-full bg-white/10">
                      <div
                        className={`h-full rounded-full ${item.completed ? "bg-emerald-500" : "bg-[#E50914]"}`}
                        style={{ width: `${Math.min(100, Math.max(2, pct))}%` }}
                      />
                    </div>

                    <div className="flex flex-wrap items-center gap-2 pt-0.5">
                      <button
                        type="button"
                        onClick={() => resumeItem(item)}
                        className="inline-flex items-center gap-1 rounded-lg bg-[#E50914] px-3 py-1.5 text-xs font-semibold text-white hover:bg-[#f4121e]"
                      >
                        <Play className="h-3.5 w-3.5 fill-white" />
                        {item.completed ? "Replay" : "Resume"}
                      </button>
                      {!item.completed && (
                        <button
                          type="button"
                          disabled={busy}
                          onClick={() => void handleMarkWatched(item)}
                          className="inline-flex items-center gap-1 rounded-lg border border-white/15 bg-white/5 px-2.5 py-1.5 text-xs font-medium text-[#D4D4D8] hover:bg-white/10 disabled:opacity-50"
                        >
                          <CheckCircle2 className="h-3.5 w-3.5" />
                          Watched
                        </button>
                      )}
                      <button
                        type="button"
                        disabled={busy}
                        aria-label={`Remove ${item.title} from history`}
                        onClick={() => void handleRemove(item)}
                        className="ml-auto inline-flex items-center gap-1 rounded-lg p-1.5 text-[#A1A1AA] hover:bg-red-500/20 hover:text-red-300 disabled:opacity-50"
                      >
                        <Trash2 className="h-4 w-4" />
                      </button>
                    </div>
                  </div>
                </div>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
