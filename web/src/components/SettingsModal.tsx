import { useEffect, useState } from "react";
import { Check, FolderDown, Sliders, X } from "lucide-react";
import { api, type AuthStatusResponse } from "../api/client";
import type { ConfigResponse } from "../types/api";
import { useSubtitleStyles } from "../hooks/useSubtitleStyles";

interface SettingsModalProps {
  account: AuthStatusResponse | null;
  open: boolean;
  onClose: () => void;
}

export function SettingsModal({ account, open, onClose }: SettingsModalProps) {
  const [logoutError, setLogoutError] = useState(false);
  const [cfgResp, setCfgResp] = useState<ConfigResponse | null>(null);
  const [downloadDir, setDownloadDir] = useState("");
  const [saving, setSaving] = useState(false);
  const [savedBanner, setSavedBanner] = useState(false);
  const { styles, updateStyle, resetStyles } = useSubtitleStyles();

  useEffect(() => {
    if (!open || account?.viewer) return;
    api
      .getConfig()
      .then((res) => {
        setCfgResp(res);
        setDownloadDir(res.config.download_dir ?? res.resolved_download_dir);
      })
      .catch(() => undefined);
  }, [open, account]);

  if (!open) return null;

  const saveConfig = async () => {
    setSaving(true);
    try {
      const updated = await api.updateConfig({
        download_dir: downloadDir,
      });
      setCfgResp(updated);
      setSavedBanner(true);
      setTimeout(() => setSavedBanner(false), 2000);
    } finally {
      setSaving(false);
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/80 p-4 backdrop-blur-md"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div className="max-h-[90dvh] w-full max-w-xl overflow-y-auto rounded-2xl border border-[#26262E] bg-[#131317] p-6 shadow-2xl">
        <div className="flex items-center justify-between border-b border-[#1F1F23] pb-4">
          <div className="flex items-center gap-2.5">
            <Sliders className="h-5 w-5 text-[#E50914]" />
            <h2 className="font-display text-lg font-bold text-white">Studio Settings</h2>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label="Close Settings"
            className="rounded-lg p-1.5 text-[#A1A1AA] hover:bg-white/10 hover:text-white"
          >
            <X className="h-5 w-5" />
          </button>
        </div>

        <div className="mt-5 space-y-5">
          {account?.auth_required && (
            <div className="flex flex-wrap items-center justify-between gap-3">
              <span className="break-all text-sm">{account.viewer || "Administrator"}</span>
              <button type="button" className="rounded-lg bg-white/10 px-4 py-2 text-sm" onClick={() => {
                api.logout().then(() => window.location.replace("/")).catch(() => setLogoutError(true));
              }}>Sign out</button>
              {logoutError && <p role="alert">Sign-out failed. Please try again.</p>}
            </div>
          )}
          {!account?.viewer && (
            <div>
              <label className="flex items-center gap-2 text-xs font-semibold uppercase tracking-wider text-[#A1A1AA]">
                <FolderDown className="h-4 w-4 text-[#E50914]" />
                Download Directory (Shared with MovieBox-TUI CLI)
              </label>
              <div className="mt-2 flex gap-2">
                <input
                  value={downloadDir}
                  onChange={(e) => setDownloadDir(e.target.value)}
                  className="flex-1 rounded-xl border border-[#26262E] bg-[#0B0B0F] px-3.5 py-2 font-mono-tech text-xs text-white outline-none focus:border-[#E50914]"
                />
                <button
                  type="button"
                  disabled={saving}
                  onClick={saveConfig}
                  className="inline-flex items-center gap-1.5 rounded-xl bg-[#E50914] px-4 py-2 text-xs font-semibold text-white hover:bg-[#f4121e] disabled:opacity-50"
                >
                  {savedBanner && <Check className="h-3.5 w-3.5" />}
                  {savedBanner ? "Saved" : "Save"}
                </button>
              </div>
              {cfgResp && (
                <p className="mt-1.5 font-mono-tech text-[11px] text-[#71717A]">
                  Resolved: {cfgResp.resolved_download_dir}
                </p>
              )}
            </div>
          )}

          <div className="border-t border-[#1F1F23] pt-4">
            <div className="flex items-center justify-between">
              <span className="text-xs font-semibold uppercase tracking-wider text-[#A1A1AA]">
                Default Player Subtitle Styling
              </span>
              <button
                type="button"
                onClick={resetStyles}
                className="text-xs text-[#E50914] hover:underline"
              >
                Reset Defaults
              </button>
            </div>

            <div className="mt-3 grid grid-cols-2 gap-4 text-xs">
              <div>
                <div className="mb-1 flex justify-between text-[#D4D4D8]">
                  <span>Font Size</span>
                  <span className="font-mono-tech">{styles.fontSizePx}px</span>
                </div>
                <input
                  type="range"
                  min={16}
                  max={52}
                  step={2}
                  value={styles.fontSizePx}
                  onChange={(e) => updateStyle("fontSizePx", Number(e.target.value))}
                  className="crimson-slider w-full"
                />
              </div>

              <div>
                <div className="mb-1 flex justify-between text-[#D4D4D8]">
                  <span>Background Opacity</span>
                  <span className="font-mono-tech">{Math.round(styles.bgOpacity * 100)}%</span>
                </div>
                <input
                  type="range"
                  min={0}
                  max={0.95}
                  step={0.05}
                  value={styles.bgOpacity}
                  onChange={(e) => updateStyle("bgOpacity", Number(e.target.value))}
                  className="crimson-slider w-full"
                />
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
