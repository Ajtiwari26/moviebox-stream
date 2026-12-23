import { useEffect, useState } from "react";
import { Loader2, Plus, Power, Puzzle, Trash2 } from "lucide-react";
import { useNavigate } from "react-router-dom";
import { api } from "../api/client";
import type { CatalogCard, InstalledAddon } from "../types/api";
import { MediaCard } from "../components/MediaCard";

export function AddonsPage() {
  const navigate = useNavigate();
  const [addons, setAddons] = useState<InstalledAddon[]>([]);
  const [catalog, setCatalog] = useState<CatalogCard[]>([]);
  const [manifestUrl, setManifestUrl] = useState("");
  const [loading, setLoading] = useState(true);
  const [installing, setInstalling] = useState(false);
  const [busyUrl, setBusyUrl] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = async (preserveError = false) => {
    setLoading(true);
    if (!preserveError) setError(null);
    try {
      const res = await api.getAddons();
      setAddons(res.addons);
      const catAddon = res.addons.find((a) => a.enabled && a.provides_catalog);
      if (catAddon) {
        const items = await api.getAddonCatalog(catAddon.manifest_url, "movie", "top").catch(() => []);
        setCatalog(items.slice(0, 18));
      } else {
        setCatalog([]);
      }
    } catch (err) {
      if (!preserveError) {
        setError(err instanceof Error ? err.message : "Failed loading addons");
      }
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  const handleInstall = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!manifestUrl.trim()) return;
    setInstalling(true);
    setError(null);
    try {
      const updated = await api.installAddon(manifestUrl.trim());
      setAddons(updated);
      setManifestUrl("");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed installing addon");
    } finally {
      setInstalling(false);
    }
  };

  const handleToggle = async (addon: InstalledAddon) => {
    if (addon.is_core || busyUrl) return;
    setBusyUrl(addon.manifest_url);
    setError(null);
    try {
      const updated = await api.toggleAddon(addon.manifest_url);
      setAddons(updated);
    } catch (err) {
      setError(err instanceof Error ? err.message : `Failed toggling ${addon.name}`);
      await load(true);
    } finally {
      setBusyUrl(null);
    }
  };

  const handleRemove = async (addon: InstalledAddon) => {
    if (addon.is_core || busyUrl) return;
    setBusyUrl(addon.manifest_url);
    setError(null);
    try {
      const updated = await api.removeAddon(addon.manifest_url);
      setAddons(updated);
    } catch (err) {
      setError(err instanceof Error ? err.message : `Failed removing ${addon.name}`);
      await load(true);
    } finally {
      setBusyUrl(null);
    }
  };

  return (
    <div className="mx-auto max-w-[1440px] space-y-8 px-5 py-8 pb-16">
      <div className="flex flex-wrap items-center justify-between gap-4">
        <div className="flex items-center gap-3">
          <span className="flex h-11 w-11 items-center justify-center rounded-xl bg-[#E50914]/15 text-[#E50914]">
            <Puzzle className="h-6 w-6" />
          </span>
          <div>
            <h1 className="font-display text-2xl font-bold text-white">Stremio Addons</h1>
            <p className="text-xs text-[#A1A1AA]">
              Manage catalog &amp; stream addons from addons_config.json
            </p>
          </div>
        </div>

        <form onSubmit={handleInstall} className="flex w-full max-w-xl gap-2">
          <input
            value={manifestUrl}
            onChange={(e) => setManifestUrl(e.target.value)}
            placeholder="https://addon.example.com/manifest.json or stremio://..."
            className="flex-1 rounded-xl border border-[#26262E] bg-[#131317] px-4 py-2 text-sm text-white placeholder-[#71717A] outline-none focus:border-[#E50914]"
          />
          <button
            type="submit"
            disabled={installing}
            className="inline-flex items-center gap-1.5 rounded-xl bg-[#E50914] px-4 py-2 text-xs font-bold text-white hover:bg-[#f4121e] disabled:opacity-50"
          >
            {installing ? <Loader2 className="h-4 w-4 animate-spin" /> : <Plus className="h-4 w-4" />}
            Install
          </button>
        </form>
      </div>

      {error && (
        <div className="rounded-xl border border-red-500/30 bg-red-500/10 px-4 py-3 text-sm text-red-200">
          {error}
        </div>
      )}

      {loading ? (
        <div className="flex justify-center py-12">
          <Loader2 className="h-7 w-7 animate-spin text-[#E50914]" />
        </div>
      ) : (
        <div className="grid grid-cols-1 gap-4 md:grid-cols-2 lg:grid-cols-3">
          {addons.map((addon) => {
            const isCore = Boolean(addon.is_core);
            const isBusy = busyUrl === addon.manifest_url;
            return (
              <div
                key={addon.manifest_url}
                className="flex flex-col justify-between gap-4 rounded-2xl border border-[#1F1F23] bg-[#131317] p-5"
              >
                <div>
                  <div className="flex items-start justify-between gap-2">
                    <div>
                      <div className="flex flex-wrap items-center gap-2">
                        <h3 className="font-display text-base font-bold text-white">{addon.name}</h3>
                        {isCore && (
                          <span className="rounded-full border border-[#E50914]/40 bg-[#E50914]/15 px-2 py-0.5 font-mono-tech text-[10px] font-bold uppercase text-[#FF6B72]">
                            Core
                          </span>
                        )}
                      </div>
                      {addon.version && (
                        <span className="font-mono-tech text-[11px] text-[#71717A]">
                          v{addon.version}
                        </span>
                      )}
                    </div>
                    <span
                      className={`rounded-full px-2.5 py-0.5 font-mono-tech text-[10px] font-bold uppercase ${
                        addon.enabled
                          ? "bg-emerald-500/15 text-emerald-300"
                          : "bg-white/5 text-[#71717A]"
                      }`}
                    >
                      {addon.enabled ? "Enabled" : "Disabled"}
                    </span>
                  </div>
                  {addon.description && (
                    <p className="mt-2 line-clamp-2 text-xs text-[#A1A1AA]">{addon.description}</p>
                  )}
                  <div className="mt-3 flex flex-wrap gap-1.5">
                    {addon.provides_catalog && (
                      <span className="rounded bg-white/5 px-2 py-0.5 font-mono-tech text-[10px] text-[#D4D4D8]">
                        Catalog
                      </span>
                    )}
                    {addon.provides_meta && (
                      <span className="rounded bg-white/5 px-2 py-0.5 font-mono-tech text-[10px] text-[#D4D4D8]">
                        Meta
                      </span>
                    )}
                    {addon.provides_stream && (
                      <span className="rounded bg-white/5 px-2 py-0.5 font-mono-tech text-[10px] text-[#D4D4D8]">
                        Stream
                      </span>
                    )}
                  </div>
                </div>

                <div className="flex items-center gap-2 border-t border-[#1F1F23] pt-3">
                  <button
                    type="button"
                    disabled={isCore || isBusy}
                    title={isCore ? "Core addon cannot be disabled" : undefined}
                    onClick={() => handleToggle(addon)}
                    className="inline-flex flex-1 items-center justify-center gap-1.5 rounded-lg bg-white/5 py-1.5 text-xs font-medium text-white hover:bg-white/15 disabled:cursor-not-allowed disabled:opacity-45 disabled:hover:bg-white/5"
                  >
                    <Power className="h-3.5 w-3.5" />
                    {addon.enabled ? "Disable" : "Enable"}
                  </button>
                  <button
                    type="button"
                    disabled={isCore || isBusy}
                    title={isCore ? "Core addon cannot be removed" : undefined}
                    onClick={() => handleRemove(addon)}
                    aria-label={`Remove ${addon.name}`}
                    className="rounded-lg bg-white/5 p-1.5 text-[#A1A1AA] hover:bg-red-500/20 hover:text-red-300 disabled:cursor-not-allowed disabled:opacity-45 disabled:hover:bg-white/5 disabled:hover:text-[#A1A1AA]"
                  >
                    <Trash2 className="h-4 w-4" />
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      )}

      {catalog.length > 0 && (
        <section>
          <h2 className="mb-4 font-display text-xl font-bold text-white">Cinemeta Top Movies</h2>
          <div className="grid grid-cols-2 gap-4 sm:grid-cols-4 md:grid-cols-6">
            {catalog.map((item) => (
              <MediaCard
                key={`${item.provider}-${item.id}`}
                item={item}
                onClick={() =>
                  navigate(
                    `/details/${encodeURIComponent(item.provider)}/${encodeURIComponent(item.id)}`,
                  )
                }
              />
            ))}
          </div>
        </section>
      )}
    </div>
  );
}
