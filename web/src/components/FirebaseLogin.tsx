import { useEffect, useRef, useState } from "react";
import { getApps, initializeApp } from "firebase/app";
import {
  GoogleAuthProvider,
  RecaptchaVerifier,
  getAuth,
  inMemoryPersistence,
  setPersistence,
  signInWithPhoneNumber,
  signInWithPopup,
  signOut,
  type ConfirmationResult,
  type UserCredential,
} from "firebase/auth";
import { ChevronLeft, Mail, Phone, UserRound } from "lucide-react";
import { api } from "../api/client";
import {
  getOrCreateDeviceId,
  getStoredGuestUserId,
  prepareAccountSession,
} from "../services/syncClient";

const inputCls =
  "w-full rounded-xl border border-white/15 bg-[#0B0B0F] px-4 py-3 text-sm text-white placeholder-[#71717A] outline-none transition-colors focus:border-[#E50914]";
const buttonCls =
  "inline-flex w-full items-center justify-center gap-2 rounded-xl py-3 text-sm font-semibold transition disabled:opacity-50";

export function getStreamFirebaseAuth(project: string) {
  const app =
    getApps().find((a) => a.name === "stream") ??
    initializeApp(
      {
        projectId: project,
        apiKey: import.meta.env.VITE_FIREBASE_API_KEY,
        authDomain: import.meta.env.VITE_FIREBASE_AUTH_DOMAIN || `${project}.firebaseapp.com`,
        appId: import.meta.env.VITE_FIREBASE_APP_ID,
      },
      "stream",
    );
  return getAuth(app);
}

function normalizePhoneInput(raw: string): string {
  const stripped = raw.replace(/[\s()-]/g, "");
  if (stripped.startsWith("+")) return stripped;
  if (/^\d{10}$/.test(stripped)) return `+91${stripped}`;
  return stripped;
}

function friendlyAuthError(err: unknown): string | null {
  const code = (err as { code?: string })?.code;
  if (code === "auth/popup-closed-by-user" || code === "auth/cancelled-popup-request") {
    return null;
  }
  if (code === "auth/invalid-verification-code") return "That 6-digit code is incorrect. Try again.";
  if (code === "auth/code-expired") return "That code expired. Request a new SMS code.";
  if (code === "auth/too-many-requests") return "Too many attempts. Please wait a minute and retry.";
  if (code === "auth/invalid-phone-number") return "Enter a valid phone number with country code (e.g. +91 98765 43210).";
  if (code === "auth/operation-not-allowed") return "This sign-in method isn't enabled yet in Firebase Authentication.";
  if (code === "auth/unauthorized-domain") return "This hostname isn't authorized yet in Firebase Authentication.";
  return err instanceof Error ? err.message : "Sign-in failed. Try again.";
}

const GoogleLogo = () => (
  <svg className="h-4 w-4" viewBox="0 0 24 24" aria-hidden="true">
    <path fill="#4285F4" d="M22.56 12.25c0-.78-.07-1.53-.2-2.25H12v4.26h5.92c-.26 1.37-1.04 2.53-2.21 3.31v2.77h3.57c2.08-1.92 3.28-4.74 3.28-8.09z" />
    <path fill="#34A853" d="M12 23c2.97 0 5.46-.98 7.28-2.66l-3.57-2.77c-.98.66-2.23 1.06-3.71 1.06-2.86 0-5.29-1.93-6.16-4.53H2.18v2.84C3.99 20.53 7.7 23 12 23z" />
    <path fill="#FBBC05" d="M5.84 14.09c-.22-.66-.35-1.36-.35-2.09s.13-1.43.35-2.09V7.06H2.18C1.43 8.55 1 10.22 1 12s.43 3.45 1.18 4.94l2.85-2.22.81-.63z" />
    <path fill="#EA4335" d="M12 5.38c1.62 0 3.06.56 4.21 1.64l3.15-3.15C17.45 2.09 14.97 1 12 1 7.7 1 3.99 3.47 2.18 7.06l3.66 2.84c.87-2.6 3.3-4.52 6.16-4.52z" />
  </svg>
);

export default function FirebaseLogin({
  project,
  mode = "login",
  linkedProviders = [],
  onAuthenticated,
}: {
  project: string;
  mode?: "login" | "link";
  linkedProviders?: string[];
  onAuthenticated: () => void;
}) {
  const container = useRef<HTMLDivElement>(null);
  const verifier = useRef<RecaptchaVerifier | null>(null);
  const autoVerifyCodeRef = useRef("");

  const [tab, setTab] = useState<"phone" | "google">(
    mode === "link" && linkedProviders.includes("phone") ? "google" : "phone",
  );
  const [phone, setPhone] = useState("");
  const [code, setCode] = useState("");
  const [confirmation, setConfirmation] = useState<ConfirmationResult | null>(null);
  const [countdown, setCountdown] = useState(0);
  const [error, setError] = useState("");
  const [info, setInfo] = useState("");
  const [busy, setBusy] = useState(false);
  const [ready, setReady] = useState(false);

  const auth = getStreamFirebaseAuth(project);

  useEffect(() => {
    void setPersistence(auth, inMemoryPersistence)
      .then(() => setReady(true))
      .catch(() => setError("Unable to start sign-in in this browser."));
    return () => {
      verifier.current?.clear();
      verifier.current = null;
    };
  }, [auth]);

  useEffect(() => {
    if (countdown <= 0) return;
    const t = window.setTimeout(() => setCountdown((c) => c - 1), 1000);
    return () => window.clearTimeout(t);
  }, [countdown]);

  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    setError("");
    setInfo("");
    try {
      await action();
    } catch (err) {
      const msg = friendlyAuthError(err);
      if (msg) setError(msg);
    } finally {
      setBusy(false);
    }
  };

  const exchange = async ({ user }: UserCredential) => {
    try {
      const idToken = await user.getIdToken();
      if (mode === "link") {
        await api.linkFirebase(idToken);
        setConfirmation(null);
        setCode("");
        setInfo("Account linked successfully. Your library is now shared across both logins.");
        onAuthenticated();
        return;
      }
      const res = await api.firebaseLogin(idToken, {
        guest_user_id: getStoredGuestUserId(),
        device_id: getOrCreateDeviceId(),
      });
      prepareAccountSession(res.profile?.user_id, false);
      onAuthenticated();
    } finally {
      await signOut(auth).catch(() => undefined);
    }
  };

  const sendOtp = async () => {
    const number = normalizePhoneInput(phone);
    if (!/^\+[1-9]\d{7,14}$/.test(number)) {
      throw new Error("Include your country code, e.g. +91 98765 43210.");
    }
    if (!container.current) return;
    verifier.current?.clear();
    const captcha = new RecaptchaVerifier(auth, container.current, { size: "invisible" });
    verifier.current = captcha;
    try {
      const result = await signInWithPhoneNumber(auth, number, captcha);
      setConfirmation(result);
      setCountdown(60);
      setCode("");
      autoVerifyCodeRef.current = "";
      setInfo(`6-digit code sent to ${number}.`);
    } finally {
      captcha.clear();
      verifier.current = null;
    }
  };

  // Auto-submit once 6 digits are entered (matching Knot mobile/web UX)
  useEffect(() => {
    if (
      confirmation &&
      /^\d{6}$/.test(code) &&
      !busy &&
      ready &&
      autoVerifyCodeRef.current !== code
    ) {
      autoVerifyCodeRef.current = code;
      void run(async () => exchange(await confirmation.confirm(code)));
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [code, confirmation, busy, ready]);

  const handleGuest = async () => {
    const res = await api.guestLogin(getOrCreateDeviceId());
    prepareAccountSession(res.profile.user_id, true);
    onAuthenticated();
  };

  const showGoogle = mode === "login" || !linkedProviders.includes("google.com");
  const showPhone = mode === "login" || !linkedProviders.includes("phone");

  if (mode === "link" && !showGoogle && !showPhone) {
    return (
      <p className="rounded-xl border border-emerald-500/30 bg-emerald-500/10 px-3 py-2 text-xs text-emerald-200">
        Both Google and Phone OTP are linked to this account.
      </p>
    );
  }

  return (
    <div className="space-y-4">
      {mode === "login" && (
        <>
          <button
            type="button"
            disabled={!ready || busy}
            className={`${buttonCls} bg-white text-black hover:bg-zinc-200`}
            onClick={() =>
              void run(async () => exchange(await signInWithPopup(auth, new GoogleAuthProvider())))
            }
          >
            <GoogleLogo />
            Continue with Google
          </button>

          <div className="flex items-center gap-3 text-xs text-zinc-400">
            <hr className="flex-1 border-white/15" />
            or phone OTP
            <hr className="flex-1 border-white/15" />
          </div>
        </>
      )}

      {mode === "link" && (
        <div className="flex rounded-full bg-[#0B0B0F] p-1">
          {showPhone && (
            <button
              type="button"
              onClick={() => {
                setTab("phone");
                setError("");
              }}
              className={`flex flex-1 items-center justify-center gap-1.5 rounded-full py-2 text-xs font-semibold ${
                tab === "phone" ? "bg-[#26262E] text-white" : "text-[#A1A1AA]"
              }`}
            >
              <Phone className="h-3.5 w-3.5" />
              Link Phone
            </button>
          )}
          {showGoogle && (
            <button
              type="button"
              onClick={() => {
                setTab("google");
                setError("");
              }}
              className={`flex flex-1 items-center justify-center gap-1.5 rounded-full py-2 text-xs font-semibold ${
                tab === "google" ? "bg-[#26262E] text-white" : "text-[#A1A1AA]"
              }`}
            >
              <Mail className="h-3.5 w-3.5" />
              Link Google
            </button>
          )}
        </div>
      )}

      {mode === "link" && tab === "google" && showGoogle ? (
        <button
          type="button"
          disabled={!ready || busy}
          className={`${buttonCls} bg-white text-black hover:bg-zinc-200`}
          onClick={() =>
            void run(async () => exchange(await signInWithPopup(auth, new GoogleAuthProvider())))
          }
        >
          <GoogleLogo />
          {busy ? "Linking…" : "Link Google Account"}
        </button>
      ) : (
        showPhone && (
          <form
            className="space-y-3"
            onSubmit={(e) => {
              e.preventDefault();
              if (!busy && ready) {
                void run(
                  confirmation
                    ? async () => exchange(await confirmation.confirm(code))
                    : sendOtp,
                );
              }
            }}
          >
            {confirmation ? (
              <>
                <label className="block text-xs font-medium text-[#D4D4D8]" htmlFor="otp-code">
                  6-digit SMS code
                </label>
                <input
                  id="otp-code"
                  className={`${inputCls} text-center font-mono-tech text-lg tracking-[0.35em]`}
                  autoComplete="one-time-code"
                  inputMode="numeric"
                  required
                  maxLength={6}
                  pattern="[0-9]{6}"
                  placeholder="123456"
                  value={code}
                  onChange={(e) => setCode(e.target.value.replace(/\D/g, "").slice(0, 6))}
                  autoFocus
                />
                <div className="flex items-center justify-between text-xs">
                  <button
                    type="button"
                    disabled={busy || countdown > 0}
                    className="font-semibold text-[#E50914] disabled:text-zinc-500"
                    onClick={() => void run(sendOtp)}
                  >
                    {countdown > 0 ? `Resend in ${countdown}s` : "Resend code"}
                  </button>
                  <button
                    type="button"
                    disabled={busy}
                    className="inline-flex items-center gap-0.5 text-zinc-400 hover:text-white"
                    onClick={() => {
                      setConfirmation(null);
                      setCode("");
                      setError("");
                      setInfo("");
                    }}
                  >
                    <ChevronLeft className="h-3.5 w-3.5" />
                    Change number
                  </button>
                </div>
              </>
            ) : (
              <>
                <label className="block text-xs font-medium text-[#D4D4D8]" htmlFor="phone">
                  Phone number (India +91 default)
                </label>
                <input
                  id="phone"
                  className={inputCls}
                  type="tel"
                  autoComplete="tel"
                  placeholder="+91 98765 43210"
                  required
                  disabled={busy}
                  value={phone}
                  onChange={(e) => setPhone(e.target.value)}
                />
              </>
            )}

            <button
              type="submit"
              className={`${buttonCls} bg-[#E50914] text-white hover:bg-[#f4121e]`}
              disabled={!ready || busy}
            >
              {busy
                ? "Please wait…"
                : confirmation
                  ? mode === "link"
                    ? "Verify & Link Phone"
                    : "Verify & Sign In"
                  : "Send SMS OTP"}
            </button>
          </form>
        )
      )}

      <div ref={container} />

      {mode === "login" && (
        <button
          type="button"
          disabled={!ready || busy}
          onClick={() => void run(handleGuest)}
          className={`${buttonCls} border border-white/15 bg-white/5 text-white hover:bg-white/10`}
        >
          <UserRound className="h-4 w-4" />
          Continue as Guest
        </button>
      )}

      {info && !error && (
        <p className="rounded-xl border border-emerald-500/30 bg-emerald-500/10 px-3 py-2 text-xs text-emerald-200">
          {info}
        </p>
      )}
      {error && (
        <p
          role="alert"
          className="rounded-xl border border-red-500/30 bg-red-500/10 px-3 py-2 text-xs text-red-300"
        >
          {error}
        </p>
      )}
    </div>
  );
}
