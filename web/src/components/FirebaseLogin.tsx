import { useEffect, useRef, useState } from "react";
import { getApps, initializeApp } from "firebase/app";
import {
  GoogleAuthProvider, RecaptchaVerifier, getAuth, inMemoryPersistence,
  setPersistence, signInWithPhoneNumber, signInWithPopup, signOut,
  type ConfirmationResult, type UserCredential,
} from "firebase/auth";
import { api } from "../api/client";

const input = "w-full rounded-xl border border-white/20 bg-black/30 px-4 py-3 text-sm focus:border-red-500";
const button = "w-full rounded-xl py-3 text-sm font-semibold transition disabled:opacity-50";

export default function FirebaseLogin({ project, onAuthenticated }: {
  project: string;
  onAuthenticated: () => void;
}) {
  const container = useRef<HTMLDivElement>(null);
  const verifier = useRef<RecaptchaVerifier | null>(null);
  const [phone, setPhone] = useState("");
  const [code, setCode] = useState("");
  const [confirmation, setConfirmation] = useState<ConfirmationResult | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [ready, setReady] = useState(false);

  const app = getApps().find(a => a.name === "stream") ?? initializeApp({
    projectId: project,
    apiKey: import.meta.env.VITE_FIREBASE_API_KEY,
    authDomain: import.meta.env.VITE_FIREBASE_AUTH_DOMAIN || `${project}.firebaseapp.com`,
    appId: import.meta.env.VITE_FIREBASE_APP_ID,
  }, "stream");
  const auth = getAuth(app);
  useEffect(() => {
    void setPersistence(auth, inMemoryPersistence).then(() => setReady(true))
      .catch(() => setError("Unable to start sign-in in this browser."));
    return () => verifier.current?.clear();
  }, [auth]);

  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    setError("");
    try {
      await action();
    } catch (err) {
      const reason = (err as { code?: string }).code;
      if (reason !== "auth/popup-closed-by-user") {
        setError(reason === "auth/invalid-verification-code" ? "That code is incorrect. Try again."
          : reason === "auth/too-many-requests" ? "Too many attempts. Try again later."
          : err instanceof Error ? err.message : "Sign-in failed. Try again.");
      }
    } finally {
      setBusy(false);
    }
  };

  const exchange = async ({ user }: UserCredential) => {
    try {
      await api.firebaseLogin(await user.getIdToken());
      onAuthenticated();
    } finally {
      await signOut(auth);
    }
  };

  const send = async () => {
    const number = phone.replace(/[\s()-]/g, "");
    if (!/^\+[1-9]\d{7,14}$/.test(number)) throw new Error("Include the country code, such as +91.");
    if (!container.current) return;
    const captcha = new RecaptchaVerifier(auth, container.current, { size: "invisible" });
    verifier.current = captcha;
    try {
      setConfirmation(await signInWithPhoneNumber(auth, number, captcha));
    } finally {
      captcha.clear();
      verifier.current = null;
    }
  };

  return (
    <div className="space-y-4">
      <button type="button" disabled={!ready || busy} className={`${button} bg-white text-black hover:bg-zinc-200`}
        onClick={() => void run(async () => exchange(await signInWithPopup(auth, new GoogleAuthProvider())))}>
        Continue with Google
      </button>
      <div className="flex items-center gap-3 text-xs text-zinc-400">
        <hr className="flex-1 border-white/15" />or<hr className="flex-1 border-white/15" />
      </div>
      <form className="space-y-3" onSubmit={e => {
        e.preventDefault();
        if (!busy && ready) void run(confirmation ? async () => exchange(await confirmation.confirm(code)) : send);
      }}>
        {confirmation ? (
          <>
            <label className="block text-sm" htmlFor="code">Enter the code sent to {phone}</label>
            <input id="code" className={input} autoComplete="one-time-code" inputMode="numeric" required
              maxLength={6} pattern="[0-9]{6}" value={code} onChange={e => setCode(e.target.value)} autoFocus />
            <button type="button" disabled={busy} className="text-sm underline" onClick={() => {
              setConfirmation(null); setCode(""); setError("");
            }}>Change number or resend</button>
          </>
        ) : (
          <>
            <label className="block text-sm" htmlFor="phone">Phone number</label>
            <input id="phone" className={input} type="tel" autoComplete="tel" placeholder="+91 98765 43210"
              required disabled={busy} value={phone} onChange={e => setPhone(e.target.value)} />
            <p className="text-xs text-zinc-400">Google will process your number for verification and abuse prevention. SMS rates may apply.</p>
          </>
        )}
        <div ref={container} />
        <button type="submit" className={`${button} bg-[#E50914] hover:bg-red-600`} disabled={!ready || busy}>
          {busy ? "Please wait…" : confirmation ? "Verify and sign in" : "Send SMS code"}
        </button>
      </form>
      {error && <p role="alert" className="text-sm text-red-300">{error}</p>}
    </div>
  );
}
