import { Component, type ErrorInfo, type ReactNode, useCallback, useEffect, useRef, useState } from "react";
import { AlertTriangle, Home, RotateCcw } from "lucide-react";
import { BrowserRouter, Route, Routes, useLocation, useNavigate } from "react-router-dom";
import { api, subscribeDownloadEvents, type AuthStatusResponse } from "./api/client";
import type { DownloadJob } from "./types/api";
import { normalizeProviderKey } from "./utils/format";
import { AuthGate } from "./components/AuthGate";
import { Navbar } from "./components/Navbar";
import { SearchModal } from "./components/SearchModal";
import { SettingsModal } from "./components/SettingsModal";
import { AddonsPage } from "./pages/AddonsPage";
import { DetailsPage } from "./pages/DetailsPage";
import { DownloadsPage } from "./pages/DownloadsPage";
import { FavoritesPage } from "./pages/FavoritesPage";
import { HistoryPage } from "./pages/HistoryPage";
import { HomePage } from "./pages/HomePage";
import { ListsPage } from "./pages/ListsPage";
import { LiveTvPage } from "./pages/LiveTvPage";
import { WatchPage } from "./pages/WatchPage";
import { checkAndSyncAll, prepareAccountSession } from "./services/syncClient";

interface ErrorBoundaryProps {
  children: ReactNode;
  resetKey: string;
  onGoHome: () => void;
}

interface ErrorBoundaryState {
  hasError: boolean;
  message: string;
}

class RouteErrorBoundary extends Component<ErrorBoundaryProps, ErrorBoundaryState> {
  state: ErrorBoundaryState = { hasError: false, message: "" };

  static getDerivedStateFromError(error: Error): ErrorBoundaryState {
    return { hasError: true, message: error.message || "Unexpected rendering error" };
  }

  componentDidCatch(error: Error, info: ErrorInfo): void {
    console.error("Route error boundary caught:", error, info);
  }

  componentDidUpdate(prevProps: ErrorBoundaryProps): void {
    if (this.state.hasError && prevProps.resetKey !== this.props.resetKey) {
      this.setState({ hasError: false, message: "" });
    }
  }

  render(): ReactNode {
    if (!this.state.hasError) {
      return this.props.children;
    }
    return (
      <div className="mx-auto flex min-h-[60vh] max-w-xl flex-col items-center justify-center gap-4 px-6 text-center">
        <span className="flex h-12 w-12 items-center justify-center rounded-2xl bg-red-500/15 text-red-400">
          <AlertTriangle className="h-6 w-6" />
        </span>
        <h2 className="font-display text-2xl font-bold text-white">Something went wrong</h2>
        <p className="text-sm text-[#A1A1AA]">{this.state.message}</p>
        <div className="flex items-center gap-3 pt-1">
          <button
            type="button"
            onClick={() => this.setState({ hasError: false, message: "" })}
            className="inline-flex items-center gap-2 rounded-xl bg-[#E50914] px-4 py-2 text-sm font-semibold text-white hover:bg-[#f4121e]"
          >
            <RotateCcw className="h-4 w-4" />
            Retry
          </button>
          <button
            type="button"
            onClick={() => {
              this.setState({ hasError: false, message: "" });
              this.props.onGoHome();
            }}
            className="inline-flex items-center gap-2 rounded-xl border border-white/15 bg-white/5 px-4 py-2 text-sm font-semibold text-white hover:bg-white/15"
          >
            <Home className="h-4 w-4" />
            Go Home
          </button>
        </div>
      </div>
    );
  }
}

function countActiveDownloads(map: Map<string, DownloadJob["status"]>): number {
  let count = 0;
  for (const status of map.values()) {
    if (status === "downloading") count += 1;
  }
  return count;
}

function AppShell({
  account,
  onAccountChanged,
}: {
  account: AuthStatusResponse | null;
  onAccountChanged: () => void;
}) {
  const viewer = Boolean(account?.viewer);
  const location = useLocation();
  const navigate = useNavigate();
  const isWatchRoute = location.pathname.startsWith("/watch/");

  const [provider, setProvider] = useState("moviebox");
  const [searchOpen, setSearchOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [activeDownloads, setActiveDownloads] = useState(0);
  const downloadStatusesRef = useRef<Map<string, DownloadJob["status"]>>(new Map());
  const sseSeenRef = useRef<Set<string>>(new Set());

  const syncDownloadsList = useCallback((jobs: DownloadJob[]) => {
    const next = new Map<string, DownloadJob["status"]>();
    for (const j of jobs) {
      next.set(j.id, j.status);
    }
    downloadStatusesRef.current = next;
    setActiveDownloads(countActiveDownloads(next));
  }, []);

  useEffect(() => {
    if (viewer) return;
    api
      .getConfig()
      .then((res) => setProvider(normalizeProviderKey(res.active_provider_key)))
      .catch(() => undefined);

    let cancelled = false;
    api
      .getDownloads()
      .then((jobs) => {
        if (cancelled) return;
        const map = downloadStatusesRef.current;
        for (const j of jobs) {
          if (!sseSeenRef.current.has(j.id)) {
            map.set(j.id, j.status);
          }
        }
        setActiveDownloads(countActiveDownloads(map));
      })
      .catch(() => undefined);

    const unsub = subscribeDownloadEvents((ev) => {
      sseSeenRef.current.add(ev.id);
      downloadStatusesRef.current.set(ev.id, ev.status);
      setActiveDownloads(countActiveDownloads(downloadStatusesRef.current));
    });

    return () => {
      cancelled = true;
      unsub();
    };
  }, [viewer]);

  // Knot-style lightweight revision check on mount, window focus, reconnect, and every 60s when visible
  useEffect(() => {
    void checkAndSyncAll(false);
    const onFocusOrOnline = () => {
      if (document.visibilityState === "visible") {
        void checkAndSyncAll(false);
      }
    };
    window.addEventListener("focus", onFocusOrOnline);
    window.addEventListener("online", onFocusOrOnline);
    document.addEventListener("visibilitychange", onFocusOrOnline);
    const interval = window.setInterval(onFocusOrOnline, 60_000);
    return () => {
      window.removeEventListener("focus", onFocusOrOnline);
      window.removeEventListener("online", onFocusOrOnline);
      document.removeEventListener("visibilitychange", onFocusOrOnline);
      window.clearInterval(interval);
    };
  }, [account?.profile?.user_id]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setSearchOpen((prev) => !prev);
      } else if (e.key === "Escape") {
        setSearchOpen(false);
        setSettingsOpen(false);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const handleChangeProvider = (next: string) => {
    const normalized = normalizeProviderKey(next);
    setProvider(normalized);
    if (!viewer) api.updateConfig({ active_provider: normalized }).catch(() => undefined);
  };

  return (
    <div className="min-h-screen bg-[#0B0B0F] text-[#F5F5F7]">
      {!isWatchRoute && (
        <Navbar
          viewer={viewer}
          activeProvider={provider}
          onChangeProvider={handleChangeProvider}
          onOpenSearch={() => setSearchOpen(true)}
          onOpenSettings={() => setSettingsOpen(true)}
          activeDownloadCount={activeDownloads}
        />
      )}

      <RouteErrorBoundary resetKey={location.pathname} onGoHome={() => navigate("/")}>
        <Routes>
          <Route path="/" element={<HomePage />} />
          <Route path="/details/:provider/:id" element={<DetailsPage viewer={viewer} />} />
          <Route path="/watch/:provider/:id" element={<WatchPage viewer={viewer} />} />
          <Route path="/live" element={<LiveTvPage viewer={viewer} />} />
          <Route path="/favorites" element={<FavoritesPage />} />
          <Route path="/lists" element={<ListsPage />} />
          <Route path="/history" element={<HistoryPage />} />
          <Route path="/downloads" element={viewer ? <HomePage /> : <DownloadsPage onJobsChange={syncDownloadsList} />} />
          <Route path="/addons" element={viewer ? <HomePage /> : <AddonsPage />} />
        </Routes>
      </RouteErrorBoundary>

      <SearchModal
        open={searchOpen}
        initialProvider={provider}
        onClose={() => setSearchOpen(false)}
        onSelectProvider={handleChangeProvider}
      />
      <SettingsModal
        account={account}
        open={settingsOpen}
        onClose={() => setSettingsOpen(false)}
        onAccountChanged={onAccountChanged}
      />
    </div>
  );
}

export function App() {
  const [account, setAccount] = useState<AuthStatusResponse | null>(null);
  const [authState, setAuthState] = useState<"checking" | "ready" | "required">("checking");
  const [authError, setAuthError] = useState<string | null>(null);

  const checkAuth = useCallback(() => {
    setAuthState("checking");
    setAuthError(null);
    api
      .getAuthStatus()
      .then((res) => {
        if (res.profile?.user_id) {
          prepareAccountSession(res.profile.user_id, res.profile.is_guest);
        }
        setAccount(res);
        setAuthState(res.auth_required && !res.authenticated ? "required" : "ready");
      })
      .catch((err) => {
        setAuthError(err instanceof Error ? err.message : "Backend unavailable");
        setAuthState("required");
      });
  }, []);

  useEffect(() => {
    checkAuth();
    const onUnauthorized = () => setAuthState("required");
    window.addEventListener("moviebox:unauthorized", onUnauthorized);
    return () => window.removeEventListener("moviebox:unauthorized", onUnauthorized);
  }, [checkAuth]);

  if (authState === "checking") {
    return (
      <div className="flex min-h-screen items-center justify-center bg-[#0B0B0F] text-sm text-[#A1A1AA]">
        Connecting to Stream Studio...
      </div>
    );
  }

  if (authState === "required") {
    if (authError) return (
      <div className="grid min-h-dvh place-content-center gap-4 text-center">
        <p>{authError}</p><button type="button" onClick={checkAuth}>Reconnect</button>
      </div>
    );
    return <AuthGate status={account} onAuthenticated={checkAuth} />;
  }

  return (
    <BrowserRouter>
      <AppShell account={account} onAccountChanged={checkAuth} />
    </BrowserRouter>
  );
}

export default App;
