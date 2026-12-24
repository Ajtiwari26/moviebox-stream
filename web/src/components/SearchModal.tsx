import { useEffect, useRef, useState } from "react";
import { Loader2, Search, X } from "lucide-react";
import { useNavigate } from "react-router-dom";
import { api } from "../api/client";
import type { CatalogCard } from "../types/api";
import { normalizeProviderKey, providerLabel, PROVIDERS } from "../utils/format";
import { MediaCard } from "./MediaCard";

interface SearchModalProps {
  open: boolean;
  initialProvider: string;
  onClose: () => void;
  onSelectProvider?: (provider: string) => void;
}

export function SearchModal({
  open,
  initialProvider,
  onClose,
  onSelectProvider,
}: SearchModalProps) {
  const navigate = useNavigate();
  const inputRef = useRef<HTMLInputElement>(null);
  const [provider, setProvider] = useState(() => normalizeProviderKey(initialProvider));
  const [query, setQuery] = useState("");
  const [suggestions, setSuggestions] = useState<string[]>([]);
  const [results, setResults] = useState<CatalogCard[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const reqSeqRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);

  useEffect(() => {
    setProvider(normalizeProviderKey(initialProvider));
  }, [initialProvider]);

  useEffect(() => {
    if (!open) {
      abortRef.current?.abort();
      abortRef.current = null;
      reqSeqRef.current += 1;
      return;
    }
    const t = setTimeout(() => inputRef.current?.focus(), 40);
    return () => clearTimeout(t);
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const trimmed = query.trim();
    if (trimmed.length < 2) {
      abortRef.current?.abort();
      abortRef.current = null;
      reqSeqRef.current += 1;
      setSuggestions([]);
      setResults([]);
      setError(null);
      setLoading(false);
      return;
    }

    const timer = setTimeout(() => {
      abortRef.current?.abort();
      const controller = new AbortController();
      abortRef.current = controller;
      const mySeq = ++reqSeqRef.current;

      setLoading(true);
      setError(null);
      setSuggestions([]);

      // Fire search and suggestions independently so slow suggestions never block results
      api
        .search(provider, trimmed, 1, { signal: controller.signal })
        .then((searchRes) => {
          if (mySeq !== reqSeqRef.current || controller.signal.aborted) return;
          setResults(searchRes.items);
        })
        .catch((err) => {
          if (mySeq !== reqSeqRef.current || controller.signal.aborted) return;
          if (err instanceof DOMException && err.name === "AbortError") return;
          setError(err instanceof Error ? err.message : "Search failed");
          setResults([]);
        })
        .finally(() => {
          if (mySeq === reqSeqRef.current && !controller.signal.aborted) {
            setLoading(false);
          }
        });

      if (provider === "moviebox") {
        api
          .suggest(trimmed, { signal: controller.signal })
          .then((suggRes) => {
            if (mySeq !== reqSeqRef.current || controller.signal.aborted) return;
            setSuggestions(suggRes.slice(0, 6));
          })
          .catch(() => {
            // ignore suggestion errors or aborts
          });
      }
    }, 300);

    return () => {
      clearTimeout(timer);
      abortRef.current?.abort();
      abortRef.current = null;
    };
  }, [open, provider, query]);

  if (!open) return null;

  return (
    <div
      className="fixed inset-0 z-50 flex items-start justify-center bg-black/80 px-4 pt-16 backdrop-blur-md"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="w-full max-w-5xl overflow-hidden rounded-2xl border border-[#26262E] bg-[#131317] shadow-2xl">
        <div className="flex items-center gap-3 border-b border-[#1F1F23] px-5 py-4">
          <Search className="h-5 w-5 text-[#E50914]" />
          <input
            ref={inputRef}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search movies, series, actors..."
            className="flex-1 bg-transparent text-base text-white placeholder-[#71717A] outline-none"
          />
          {loading && <Loader2 className="h-4 w-4 animate-spin text-[#E50914]" />}
          <button
            type="button"
            onClick={onClose}
            aria-label="Close Search"
            className="rounded-lg p-1.5 text-[#A1A1AA] hover:bg-white/10 hover:text-white"
          >
            <X className="h-5 w-5" />
          </button>
        </div>

        <div className="flex flex-wrap items-center justify-between gap-3 border-b border-[#1F1F23] bg-[#0F0F14] px-5 py-2.5">
          <div className="flex flex-wrap items-center gap-1.5">
            {PROVIDERS.map((p) => (
              <button
                key={p.id}
                type="button"
                onClick={() => {
                  setProvider(p.id);
                  onSelectProvider?.(p.id);
                }}
                className={`rounded-full px-3 py-1 text-xs font-medium transition-colors ${
                  provider === p.id
                    ? "bg-[#E50914] text-white"
                    : "bg-white/5 text-[#A1A1AA] hover:text-white"
                }`}
              >
                {p.label}
              </button>
            ))}
          </div>

          {suggestions.length > 0 && (
            <div className="flex flex-wrap items-center gap-1.5">
              {suggestions.map((s) => (
                <button
                  key={s}
                  type="button"
                  onClick={() => setQuery(s)}
                  className="rounded-md bg-white/5 px-2 py-0.5 text-xs text-[#A1A1AA] hover:bg-white/10 hover:text-white"
                >
                  {s}
                </button>
              ))}
            </div>
          )}
        </div>

        <div className="max-h-[65vh] overflow-y-auto p-5">
          {error && (
            <div className="mb-4 rounded-xl border border-amber-500/30 bg-amber-500/10 px-4 py-3 text-sm text-amber-200">
              {error}
            </div>
          )}

          {query.trim().length < 2 && (
            <p className="py-12 text-center text-sm text-[#71717A]">
              Type at least 2 characters to search across {providerLabel(provider)}.
            </p>
          )}

          {query.trim().length >= 2 && !loading && !error && results.length === 0 && (
            <p className="py-12 text-center text-sm text-[#71717A]">
              No matches found for &ldquo;{query}&rdquo;.
            </p>
          )}

          {results.length > 0 && (
            <div className="grid grid-cols-2 gap-4 sm:grid-cols-4 md:grid-cols-5">
              {results.map((item) => (
                <MediaCard
                  key={`${item.provider}-${item.id}`}
                  item={item}
                  primaryActionLabel="Play"
                  onPrefetch={() => {
                    const series = item.media_type.toLowerCase() === "series";
                    api.prefetchTitleAndStreams(item.provider, item.id, {
                      season: item.season || (series ? 1 : 0),
                      episode: item.episode || (series ? 1 : 0),
                      isSeries: series,
                    });
                  }}
                  onInfoClick={() => {
                    onClose();
                    navigate(`/details/${encodeURIComponent(item.provider)}/${encodeURIComponent(item.id)}`);
                  }}
                  onClick={() => {
                    onClose();
                    const qs = new URLSearchParams({ title: item.title });
                    if (item.media_type.toLowerCase() === "series") {
                      qs.set("season", String(item.season || 1));
                      qs.set("episode", String(item.episode || 1));
                    }
                    navigate(`/watch/${encodeURIComponent(item.provider)}/${encodeURIComponent(item.id)}?${qs}`);
                  }}
                />
              ))}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
