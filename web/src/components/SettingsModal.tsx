import { lazy, Suspense, useEffect, useState } from "react";
import { Check, Cloud, FolderDown, Link2, LogOut, RefreshCw, Sliders, User, X } from "lucide-react";
import { api, type AuthStatusResponse } from "../api/client";
import type { ConfigResponse, UserProfile } from "../types/api";
import { useSubtitleStyles } from "../hooks/useSubtitleStyles";
import {
  checkAndSyncAll,
  clearSyncSessionState,
  markPrefsDirtyAndSync,
} from "../services/syncClient";

const FirebaseLogin = lazy(() => import("./FirebaseLogin"));

interface SettingsModalProps {
  account: AuthStatusResponse | null;
  open: boolean;
  onClose: () => void;
  onAccountChanged?: () => void;
}

export function SettingsModal({ account, open, onClose, onAccountChanged }: SettingsModalProps) {
  const [logoutError, setLogoutError] = useState(false);
  const [cfgResp, setCfgResp] = useState<ConfigResponse | null>(null);
  const [downloadDir, setDownloadDir] = useState("");
  const [saving, setSaving] = useState(false);
  const [savedBanner, setSavedBanner] = useState(false);
  const [profile, setProfile] = useState<UserProfile | null>(account?.profile ?? null);
  const [displayName, setDisplayName] = useState(account?.profile?.display_name ?? "");
  const [savingProfile, setSavingProfile] = useState(false);
  const [profileSaved, setProfileSaved] = useState(false);
  const [syncing, setSyncing] = useState(false);
  const [syncMessage, setSyncMessage] = useState<string | null>(null);
  const [showLinkPanel, setShowLinkPanel] = useState(false);
  const { styles, updateStyle, resetStyles } = useSubtitleStyles();

  useEffect(() => {
    if (!open) return;
    if (account?.viewer) {
      api
        .getAccountMe()
        .then((p) => {
          setProfile(p);
          setDisplayName(p.display_name);
        })
        .catch(() => undefined);
      return;
    }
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

  const saveProfile = async () => {
    const trimmed = displayName.trim();
    if (!trimmed) return;
    setSavingProfile(true);
    try {
      const updated = await api.updateAccountMe({ display_name: trimmed });
      setProfile(updated);
      setProfileSaved(true);
      onAccountChanged?.();
      setTimeout(() => setProfileSaved(false), 2000);
    } finally {
      setSavingProfile(false);
    }
  };

  const handleSyncNow = async () => {
    setSyncing(true);
    setSyncMessage(null);
    try {
      const res = await checkAndSyncAll(true);
      setSyncMessage(
        res
          ? res.cloud_sync_enabled
            ? "Synced with cloud."
            : "Synced locally."
          : "Sync failed. Retry when online.",
      );
    } finally {
      setSyncing(false);
    }
  };

  const handleSignOut = (allDevices = false) => {
    setLogoutError(false);
    const req = allDevices ? api.logoutAll() : api.logout();
    req
      .then(() => {
        clearSyncSessionState();
        window.location.replace("/");
      })
      .catch(() => setLogoutError(true));
  };

  const project = account?.firebase_project_id;
  const linked = profile?.linked_providers ?? account?.profile?.linked_providers ?? [];
  const isGuest = profile?.is_guest ?? account?.profile?.is_guest ?? false;
  const canLink = Boolean(
    project &&
      !isGuest &&
      import.meta.env.VITE_FIREBASE_API_KEY &&
      import.meta.env.VITE_FIREBASE_APP_ID,
  );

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
            <div className="space-y-4 rounded-xl border border-[#26262E] bg-[#0B0B0F] p-4">
              <div className="flex items-center justify-between gap-3">
                <div className="flex items-center gap-3 min-w-0">
                  {profile?.avatar_url ? (
                    <img
                      src={profile.avatar_url}
                      alt=""
                      className="h-10 w-10 rounded-full object-cover"
                    />
                  ) : (
                    <span className="flex h-10 w-10 items-center justify-center rounded-full bg-[#E50914]/20 text-[#E50914]">
                      <User className="h-5 w-5" />
                    </span>
                  )}
                  <div className="min-w-0">
                    <p className="truncate text-sm font-semibold text-white">
                      {profile?.display_name || account.viewer || "Administrator"}
                    </p>
                    <p className="truncate text-xs text-[#A1A1AA]">
                      {profile?.email || profile?.phone_number || (isGuest ? "Guest session (temporary)" : "Admin token")}
                    </p>
                  </div>
                </div>
                <div className="flex items-center gap-1.5 text-[11px] text-[#A1A1AA]">
                  <Cloud className={`h-3.5 w-3.5 ${account.cloud_sync_enabled ? "text-emerald-400" : "text-zinc-500"}`} />
                  {account.cloud_sync_enabled ? "Cloud Sync" : "Local Sync"}
                </div>
              </div>

              {account.viewer && (
                <div className="flex gap-2">
                  <input
                    value={displayName}
                    onChange={(e) => setDisplayName(e.target.value)}
                    placeholder="Display name"
                    className="flex-1 rounded-xl border border-[#26262E] bg-[#131317] px-3 py-2 text-xs text-white outline-none focus:border-[#E50914]"
                  />
                  <button
                    type="button"
                    disabled={savingProfile || !displayName.trim()}
                    onClick={() => void saveProfile()}
                    className="inline-flex items-center gap-1 rounded-xl bg-white/10 px-3 py-2 text-xs font-semibold text-white hover:bg-white/20 disabled:opacity-50"
                  >
                    {profileSaved && <Check className="h-3.5 w-3.5" />}
                    {profileSaved ? "Saved" : "Save"}
                  </button>
                </div>
              )}

              {linked.length > 0 && (
                <div className="flex flex-wrap items-center gap-2 text-[11px]">
                  <span className="text-[#71717A]">Linked:</span>
                  {linked.map((p) => (
                    <span
                      key={p}
                      className="rounded-full border border-white/15 bg-white/5 px-2.5 py-0.5 text-[#D4D4D8]"
                    >
                      {p === "google.com" ? "Google" : p === "phone" ? "Phone OTP" : p}
                    </span>
                  ))}
                  {canLink && !(linked.includes("google.com") && linked.includes("phone")) && (
                    <button
                      type="button"
                      onClick={() => setShowLinkPanel((v) => !v)}
                      className="inline-flex items-center gap-1 font-semibold text-[#E50914] hover:underline"
                    >
                      <Link2 className="h-3 w-3" />
                      {showLinkPanel ? "Hide" : "Link Google / Phone"}
                    </button>
                  )}
                </div>
              )}

              {showLinkPanel && canLink && project && (
                <div className="rounded-xl border border-white/10 bg-[#131317] p-3">
                  <Suspense fallback={<p className="text-xs text-zinc-400">Loading…</p>}>
                    <FirebaseLogin
                      project={project}
                      mode="link"
                      linkedProviders={linked}
                      onAuthenticated={() => {
                        setShowLinkPanel(false);
                        api.getAccountMe().then((p) => setProfile(p)).catch(() => undefined);
                        onAccountChanged?.();
                      }}
                    />
                  </Suspense>
                </div>
              )}

              <div className="flex flex-wrap items-center gap-2 pt-1">
                <button
                  type="button"
                  disabled={syncing}
                  onClick={() => void handleSyncNow()}
                  className="inline-flex items-center gap-1.5 rounded-lg border border-white/15 bg-white/5 px-3 py-1.5 text-xs font-medium text-white hover:bg-white/10 disabled:opacity-50"
                >
                  <RefreshCw className={`h-3.5 w-3.5 ${syncing ? "animate-spin" : ""}`} />
                  Sync Now
                </button>
                <button
                  type="button"
                  className="inline-flex items-center gap-1.5 rounded-lg bg-white/10 px-3 py-1.5 text-xs font-medium text-white hover:bg-white/20"
                  onClick={() => handleSignOut(false)}
                >
                  <LogOut className="h-3.5 w-3.5" />
                  Sign Out
                </button>
                {account.viewer && (
                  <button
                    type="button"
                    className="rounded-lg px-3 py-1.5 text-xs text-red-300 hover:bg-red-500/15"
                    onClick={() => handleSignOut(true)}
                  >
                    Sign Out All Devices
                  </button>
                )}
              </div>
              {syncMessage && <p className="text-xs text-emerald-300">{syncMessage}</p>}
              {logoutError && <p role="alert" className="text-xs text-red-300">Sign-out failed. Please try again.</p>}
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
                Default Player Subtitle Styling (Synced)
              </span>
              <button
                type="button"
                onClick={() => {
                  resetStyles();
                  markPrefsDirtyAndSync();
                }}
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
                  onChange={(e) => {
                    updateStyle("fontSizePx", Number(e.target.value));
                    markPrefsDirtyAndSync();
                  }}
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
                  onChange={(e) => {
                    updateStyle("bgOpacity", Number(e.target.value));
                    markPrefsDirtyAndSync();
                  }}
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
