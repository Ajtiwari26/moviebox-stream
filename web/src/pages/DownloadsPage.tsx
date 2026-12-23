import { useEffect, useRef, useState } from "react";
import { Download, Loader2, Pause, Play, Trash2 } from "lucide-react";
import { useNavigate } from "react-router-dom";
import { api, subscribeDownloadEvents } from "../api/client";
import type { DownloadJob } from "../types/api";
import { formatBytes } from "../utils/format";

interface DownloadsPageProps {
  onJobsChange?: (jobs: DownloadJob[]) => void;
}

export function DownloadsPage({ onJobsChange }: DownloadsPageProps) {
  const navigate = useNavigate();
  const [jobs, setJobs] = useState<DownloadJob[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [loadedOnce, setLoadedOnce] = useState(false);

  // Track SSE revisions and local deletions so delayed initial getDownloads() never overwrites fresher events
  const sseUpdatedIdsRef = useRef<Set<string>>(new Set());
  const removedIdsRef = useRef<Set<string>>(new Set());
  const loadSeqRef = useRef(0);

  useEffect(() => {
    if (!loadedOnce) return;
    onJobsChange?.(jobs);
  }, [jobs, loadedOnce, onJobsChange]);

  useEffect(() => {
    let cancelled = false;
    const mySeq = ++loadSeqRef.current;
    api
      .getDownloads()
      .then((fetched) => {
        if (cancelled || mySeq !== loadSeqRef.current) return;
        setJobs((prev) => {
          const prevById = new Map(prev.map((j) => [j.id, j]));
          const merged = new Map<string, DownloadJob>();
          for (const job of fetched) {
            if (removedIdsRef.current.has(job.id)) continue;
            if (sseUpdatedIdsRef.current.has(job.id) && prevById.has(job.id)) {
              merged.set(job.id, prevById.get(job.id)!);
            } else {
              merged.set(job.id, job);
            }
          }
          for (const [id, job] of prevById) {
            if (!merged.has(id) && sseUpdatedIdsRef.current.has(id) && !removedIdsRef.current.has(id)) {
              merged.set(id, job);
            }
          }
          return Array.from(merged.values());
        });
        setError(null);
      })
      .catch((err) => {
        if (!cancelled) {
          setError(err instanceof Error ? err.message : "Failed loading downloads");
        }
      })
      .finally(() => {
        if (!cancelled) {
          setLoading(false);
          setLoadedOnce(true);
        }
      });

    const unsub = subscribeDownloadEvents((ev) => {
      if (removedIdsRef.current.has(ev.id)) {
        if (ev.status === "queued" || ev.status === "downloading") {
          removedIdsRef.current.delete(ev.id);
        } else {
          return;
        }
      }
      sseUpdatedIdsRef.current.add(ev.id);
      setJobs((prev) => {
        const idx = prev.findIndex((j) => j.id === ev.id);
        if (idx === -1) return [ev, ...prev];
        const next = [...prev];
        next[idx] = ev;
        return next;
      });
    });

    return () => {
      cancelled = true;
      unsub();
    };
  }, []);

  const handlePause = async (id: string) => {
    setError(null);
    try {
      await api.pauseDownload(id);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to pause download");
    }
  };

  const handleRemove = async (id: string) => {
    setError(null);
    try {
      await api.removeDownload(id);
      removedIdsRef.current.add(id);
      sseUpdatedIdsRef.current.delete(id);
      setJobs((prev) => prev.filter((j) => j.id !== id));
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to remove download");
    }
  };

  return (
    <div className="mx-auto max-w-[1440px] space-y-6 px-5 py-8 pb-16">
      <div className="flex items-center gap-3">
        <span className="flex h-11 w-11 items-center justify-center rounded-xl bg-[#E50914]/15 text-[#E50914]">
          <Download className="h-6 w-6" />
        </span>
        <div>
          <h1 className="font-display text-2xl font-bold text-white">Downloads &amp; Offline Library</h1>
          <p className="text-xs text-[#A1A1AA]">
            Stream completed local downloads directly with full seekbar thumbnails &amp; subtitles
          </p>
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
      ) : jobs.length === 0 ? (
        <div className="rounded-2xl border border-[#1F1F23] bg-[#131317] py-16 text-center text-sm text-[#71717A]">
          No downloads or offline media files found yet.
        </div>
      ) : (
        <div className="space-y-3">
          {jobs.map((job) => (
            <div
              key={job.id}
              className="flex flex-col justify-between gap-4 rounded-2xl border border-[#1F1F23] bg-[#131317] p-4 sm:flex-row sm:items-center"
            >
              <div className="min-w-0 flex-1">
                <div className="flex flex-wrap items-center gap-2">
                  <span className="rounded bg-white/10 px-2 py-0.5 font-mono-tech text-[11px] font-bold text-white">
                    {job.quality}
                  </span>
                  <span
                    className={`rounded px-2 py-0.5 font-mono-tech text-[10px] font-bold uppercase ${
                      job.status === "completed"
                        ? "bg-emerald-500/15 text-emerald-300"
                        : job.status === "failed"
                          ? "bg-red-500/15 text-red-300"
                          : "bg-amber-500/15 text-amber-300"
                    }`}
                  >
                    {job.status}
                  </span>
                  <span className="font-mono-tech text-xs text-[#71717A]">
                    {formatBytes(job.downloaded_bytes)}
                    {job.total_bytes ? ` / ${formatBytes(job.total_bytes)}` : ""}
                    {job.status === "downloading" && job.bytes_per_second > 0
                      ? ` · ${formatBytes(job.bytes_per_second)}/s`
                      : ""}
                  </span>
                </div>
                <p className="mt-1.5 truncate text-base font-semibold text-white">{job.title}</p>
                <p className="mt-0.5 truncate font-mono-tech text-[11px] text-[#71717A]">
                  {job.destination_path}
                </p>

                {job.status === "downloading" && (
                  <div className="mt-2 h-1.5 w-full max-w-md overflow-hidden rounded-full bg-white/10">
                    <div
                      className="h-full bg-[#E50914] transition-all"
                      style={{ width: `${Math.min(100, Math.max(2, job.progress_pct))}%` }}
                    />
                  </div>
                )}
                {job.status === "paused" && (
                  <p className="mt-1 text-xs text-amber-300/90">
                    Paused — backend resume endpoint is not available yet; re-queue from Details to restart.
                  </p>
                )}
                {job.error && <p className="mt-1 text-xs text-red-400">{job.error}</p>}
              </div>

              <div className="flex shrink-0 items-center gap-2">
                {job.status === "completed" && (
                  <button
                    type="button"
                    onClick={() =>
                      navigate(
                        `/watch/local/offline?dl=${encodeURIComponent(job.id)}&title=${encodeURIComponent(job.title)}`,
                      )
                    }
                    className="inline-flex items-center gap-1.5 rounded-xl bg-[#E50914] px-4 py-2 text-xs font-bold text-white hover:bg-[#f4121e]"
                  >
                    <Play className="h-3.5 w-3.5 fill-current" />
                    Watch Offline
                  </button>
                )}
                {job.status === "downloading" && (
                  <button
                    type="button"
                    onClick={() => handlePause(job.id)}
                    aria-label="Pause download"
                    className="rounded-xl border border-white/15 bg-white/5 p-2 text-white hover:bg-white/15"
                  >
                    <Pause className="h-4 w-4" />
                  </button>
                )}
                <button
                  type="button"
                  onClick={() => handleRemove(job.id)}
                  aria-label="Remove download"
                  className="rounded-xl border border-white/15 bg-white/5 p-2 text-[#A1A1AA] hover:text-red-400"
                >
                  <Trash2 className="h-4 w-4" />
                </button>
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
