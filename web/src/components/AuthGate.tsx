import { lazy, Suspense, useState, type FormEvent } from "react";
import { Loader2, Lock } from "lucide-react";
import { api, type AuthStatusResponse } from "../api/client";

const FirebaseLogin = lazy(() => import("./FirebaseLogin"));

interface AuthGateProps {
  status: AuthStatusResponse | null;
  onAuthenticated: () => void;
}

export function AuthGate({ status, onAuthenticated }: AuthGateProps) {
  const project = status?.firebase_project_id;
  const configured = Boolean(project && import.meta.env.VITE_FIREBASE_API_KEY && import.meta.env.VITE_FIREBASE_APP_ID);
  const [token, setToken] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    const trimmed = token.trim();
    if (!trimmed) {
      setError("Enter your access token.");
      return;
    }
    setSubmitting(true);
    setError(null);
    try {
      await api.login(trimmed);
      onAuthenticated();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Authentication failed");
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="flex min-h-screen items-center justify-center bg-[#0B0B0F] px-6 text-[#F5F5F7]">
      <div
        className="w-full max-w-md space-y-5 rounded-3xl border border-[#1F1F23] bg-[#131317] p-8 shadow-2xl shadow-black/80"
      >
        <div className="flex items-center gap-3">
          <span className="flex h-11 w-11 items-center justify-center rounded-2xl bg-[#E50914]/15 text-[#E50914]">
            <Lock className="h-5 w-5" />
          </span>
          <div>
            <h1 className="font-display text-xl font-bold text-white">MovieBox Stream Studio</h1>
            <p className="text-xs text-[#A1A1AA]">Sign in to continue watching</p>
          </div>
        </div>

        {configured && project && (
          <Suspense fallback={<p className="text-sm text-zinc-400">Loading sign-in…</p>}>
            <FirebaseLogin project={project} onAuthenticated={onAuthenticated} />
          </Suspense>
        )}
        {project && !configured && <p className="text-sm text-amber-200">Google and phone sign-in need the Firebase web configuration.</p>}
        {status?.token_enabled !== false && (
          <details open={!configured}>
            <summary className="cursor-pointer text-sm text-zinc-400">Administrator access</summary>
            <form className="mt-3 space-y-4" onSubmit={handleSubmit}>
              <div className="space-y-2">
                <label htmlFor="access-token" className="block text-xs font-medium text-[#D4D4D8]">
                  Access Token
                </label>
                <input
                  id="access-token"
                  type="password"
                  autoComplete="current-password"
                  autoFocus={!configured}
                  value={token}
                  onChange={(e) => setToken(e.target.value)}
                  placeholder="Paste MOVIEBOX_API_TOKEN"
                  className="w-full rounded-xl border border-white/15 bg-[#0B0B0F] px-4 py-3 text-sm text-white placeholder-[#71717A] outline-none transition-colors focus:border-[#E50914]"
                />
              </div>

              {error && (
                <p className="rounded-xl border border-red-500/30 bg-red-500/10 px-3 py-2 text-xs text-red-300">
                  {error}
                </p>
              )}

              <button
                type="submit"
                disabled={submitting}
                className="inline-flex w-full items-center justify-center gap-2 rounded-xl bg-[#E50914] px-4 py-3 text-sm font-bold text-white transition-colors hover:bg-[#f4121e] disabled:opacity-60"
              >
                {submitting && <Loader2 className="h-4 w-4 animate-spin" />}
                {submitting ? "Verifying..." : "Unlock Stream Studio"}
              </button>
            </form>
          </details>
        )}
      </div>
    </div>
  );
}
