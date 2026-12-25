import type {
  CatalogCard,
  ConfigResponse,
  DownloadJob,
  FavoriteItem,
  HistoryResponse,
  HomeResponse,
  InstalledAddon,
  PlayerStatusResponse,
  PreparePlayRequest,
  PreparePlayResponse,
  SkipSegment,
  StreamsResponse,
  SyncedHistoryItem,
  SyncedLikeItem,
  SyncStatusResponse,
  ThumbEvent,
  TitleDetailsResponse,
  TombstoneEntry,
  TvChannelsResponse,
  UserPrefs,
  UserProfile,
  UserWatchlist,
  WatchlistItem,
} from "../types/api";

const RAW_API_BASE = (import.meta.env.VITE_API_BASE ?? "").trim().replace(/\/+$/, "");

export const API_BASE = RAW_API_BASE;

/**
 * Resolves a backend `/api/...` path against `VITE_API_BASE` for split Vercel/Render deploys.
 * Leaves absolute URLs and non-API paths untouched.
 */
export function apiUrl(pathOrUrl: string): string {
  if (!pathOrUrl) return pathOrUrl;
  if (API_BASE && pathOrUrl.startsWith("/api/")) {
    return `${API_BASE}${pathOrUrl}`;
  }
  return pathOrUrl;
}

export interface AuthStatusResponse {
  auth_required: boolean;
  authenticated: boolean;
  token_enabled?: boolean;
  firebase_project_id?: string | null;
  viewer?: string | null;
  cloud_sync_enabled?: boolean;
  profile?: UserProfile | null;
}

async function reqJson<T>(url: string, init?: RequestInit): Promise<T> {
  const resp = await fetch(apiUrl(url), {
    credentials: "include",
    ...init,
    headers: {
      "Content-Type": "application/json",
      ...(init?.headers ?? {}),
    },
  });
  if (resp.status === 401 && url !== "/api/auth/login" && url !== "/api/auth/status") {
    prefetchCache.clear();
    window.dispatchEvent(new Event("moviebox:unauthorized"));
  }
  if (!resp.ok) {
    let msg = `HTTP ${resp.status}`;
    try {
      const errBody = await resp.json();
      if (errBody?.error) msg = errBody.error;
    } catch {
      // ignore json parse failure on non-json errors
    }
    throw new Error(msg);
  }
  if (resp.status === 204) {
    return undefined as T;
  }
  return resp.json() as Promise<T>;
}

const PREFETCH_TTL_MS = 60_000;
const PREFETCH_MAX_ENTRIES = 100;
const prefetchCache = new Map<string, { ts: number; promise: Promise<unknown> }>();

function runPrefetch<T>(key: string, loader: () => Promise<T>): Promise<T> {
  const now = Date.now();
  const existing = prefetchCache.get(key);
  if (existing && now - existing.ts < PREFETCH_TTL_MS) {
    return existing.promise as Promise<T>;
  }
  if (existing) {
    prefetchCache.delete(key);
  }
  if (prefetchCache.size >= PREFETCH_MAX_ENTRIES) {
    for (const [k, entry] of prefetchCache) {
      if (now - entry.ts >= PREFETCH_TTL_MS) {
        prefetchCache.delete(k);
      }
    }
    while (prefetchCache.size >= PREFETCH_MAX_ENTRIES) {
      const oldestKey = prefetchCache.keys().next().value;
      if (oldestKey === undefined) break;
      prefetchCache.delete(oldestKey);
    }
  }
  const entry: { ts: number; promise: Promise<unknown> } = {
    ts: now,
    promise: Promise.resolve(),
  };
  const promise = loader().catch((err) => {
    if (prefetchCache.get(key) === entry) {
      prefetchCache.delete(key);
    }
    throw err;
  });
  entry.promise = promise;
  prefetchCache.set(key, entry);
  return promise;
}

export const api = {
  getAuthStatus: () => reqJson<AuthStatusResponse>("/api/auth/status"),

  firebaseLogin: (token: string, opts?: { guest_user_id?: string; device_id?: string }) =>
    reqJson<{ ok: boolean; profile?: UserProfile; cloud_sync_enabled?: boolean }>("/api/auth/firebase", {
      method: "POST",
      body: JSON.stringify({ token, ...(opts ?? {}) }),
    }),

  guestLogin: (device_id: string) =>
    reqJson<{ ok: boolean; profile: UserProfile; cloud_sync_enabled?: boolean }>("/api/auth/guest", {
      method: "POST",
      body: JSON.stringify({ device_id }),
    }),

  linkFirebase: (token: string) =>
    reqJson<{ ok: boolean; profile: UserProfile }>("/api/auth/link", {
      method: "POST",
      body: JSON.stringify({ token }),
    }),

  login: (token: string) =>
    reqJson<{ ok: boolean; auth_required: boolean; authenticated: boolean }>("/api/auth/login", {
      method: "POST",
      body: JSON.stringify({ token }),
    }),

  logout: () =>
    reqJson<{ ok: boolean; authenticated: boolean }>("/api/auth/logout", {
      method: "POST",
    }),

  logoutAll: () =>
    reqJson<{ ok: boolean; authenticated: boolean }>("/api/auth/logout-all", {
      method: "POST",
    }),

  getAccountMe: () => reqJson<UserProfile>("/api/account/me"),

  updateAccountMe: (patch: { display_name?: string; avatar_url?: string }) =>
    reqJson<UserProfile>("/api/account/me", {
      method: "PATCH",
      body: JSON.stringify(patch),
    }),

  migrateGuest: (guest_user_id: string) =>
    reqJson<{ ok: boolean; history_migrated: number; likes_migrated: number; lists_migrated: number }>(
      "/api/account/migrate-guest",
      { method: "POST", body: JSON.stringify({ guest_user_id }) },
    ),

  getSyncStatus: () => reqJson<SyncStatusResponse>("/api/sync/status"),

  syncHistory: (payload: { items: SyncedHistoryItem[]; deleted_keys: TombstoneEntry[] }) =>
    reqJson<{ revision: number; items: SyncedHistoryItem[]; deleted_keys: TombstoneEntry[] }>(
      "/api/sync/history",
      { method: "POST", body: JSON.stringify(payload) },
    ),

  syncLikes: (payload: { items: SyncedLikeItem[]; deleted_keys: TombstoneEntry[] }) =>
    reqJson<{ revision: number; items: SyncedLikeItem[]; deleted_keys: TombstoneEntry[] }>(
      "/api/sync/likes",
      { method: "POST", body: JSON.stringify(payload) },
    ),

  syncLists: (payload: { lists: UserWatchlist[]; deleted_keys: TombstoneEntry[] }) =>
    reqJson<{ revision: number; lists: UserWatchlist[]; deleted_keys: TombstoneEntry[] }>(
      "/api/sync/lists",
      { method: "POST", body: JSON.stringify(payload) },
    ),

  syncPrefs: (prefs: UserPrefs) =>
    reqJson<{ revision: number; prefs: UserPrefs }>("/api/sync/prefs", {
      method: "POST",
      body: JSON.stringify({ prefs }),
    }),

  getResumeForTitle: (provider: string, subjectId: string) =>
    reqJson<{ item: SyncedHistoryItem | null }>(
      `/api/sync/resume/${encodeURIComponent(provider)}/${encodeURIComponent(subjectId)}`,
    ),

  getLists: () => reqJson<{ revision: number; lists: UserWatchlist[] }>("/api/lists"),

  createList: (payload: { title: string; description?: string; items?: WatchlistItem[] }) =>
    reqJson<UserWatchlist>("/api/lists", { method: "POST", body: JSON.stringify(payload) }),

  updateList: (id: string, payload: { title?: string; description?: string }) =>
    reqJson<UserWatchlist>(`/api/lists/${encodeURIComponent(id)}`, {
      method: "PUT",
      body: JSON.stringify(payload),
    }),

  deleteList: (id: string) =>
    reqJson<void>(`/api/lists/${encodeURIComponent(id)}`, { method: "DELETE" }),

  addListItem: (id: string, item: WatchlistItem) =>
    reqJson<UserWatchlist>(`/api/lists/${encodeURIComponent(id)}/items`, {
      method: "POST",
      body: JSON.stringify(item),
    }),

  removeListItem: (id: string, provider: string, subjectId: string) =>
    reqJson<UserWatchlist>(
      `/api/lists/${encodeURIComponent(id)}/items/${encodeURIComponent(provider)}/${encodeURIComponent(subjectId)}`,
      { method: "DELETE" },
    ),

  getHome: () => reqJson<HomeResponse>("/api/home"),

  browse: (preset: string, page = 1) =>
    reqJson<CatalogCard[]>(`/api/browse?preset=${encodeURIComponent(preset)}&page=${page}`),

  search: (provider: string, q: string, page = 1, init?: Pick<RequestInit, "signal">) =>
    reqJson<{ provider: string; query: string; page: number; items: CatalogCard[] }>(
      `/api/search?provider=${encodeURIComponent(provider)}&q=${encodeURIComponent(q)}&page=${page}`,
      init,
    ),

  suggest: (q: string, init?: Pick<RequestInit, "signal">) =>
    reqJson<string[]>(`/api/suggest?q=${encodeURIComponent(q)}`, init),

  getTitle: (provider: string, id: string) => {
    const key = `title:${provider}:${id}`;
    const warmed = prefetchCache.get(key);
    prefetchCache.delete(key);
    if (warmed && Date.now() - warmed.ts < PREFETCH_TTL_MS) {
      return warmed.promise as Promise<TitleDetailsResponse>;
    }
    return reqJson<TitleDetailsResponse>(`/api/title/${encodeURIComponent(provider)}/${encodeURIComponent(id)}`);
  },

  getStreams: (
    provider: string,
    id: string,
    params: { season: number; episode: number; siblingIds?: string[]; isSeries?: boolean },
  ) => {
    const qs = new URLSearchParams({
      season: String(params.season),
      episode: String(params.episode),
      is_series: String(Boolean(params.isSeries)),
    });
    if (params.siblingIds?.length) {
      qs.set("sibling_ids", params.siblingIds.join(","));
    }
    return reqJson<StreamsResponse>(
      `/api/streams/${encodeURIComponent(provider)}/${encodeURIComponent(id)}?${qs.toString()}`,
    );
  },

  prefetchTitleAndStreams: (
    provider: string,
    id: string,
    opts?: { season?: number; episode?: number; isSeries?: boolean },
  ): void => {
    const titleKey = `title:${provider}:${id}`;
    void runPrefetch(titleKey, () => reqJson<TitleDetailsResponse>(
      `/api/title/${encodeURIComponent(provider)}/${encodeURIComponent(id)}`,
    )).catch(() => undefined);
    if (opts?.season !== undefined && opts?.episode !== undefined) {
      const isSeries = Boolean(opts.isSeries);
      const streamKey = `streams:${provider}:${id}:${opts.season}:${opts.episode}:${isSeries}`;
      void runPrefetch(streamKey, () =>
        api.getStreams(provider, id, {
          season: opts.season!,
          episode: opts.episode!,
          isSeries,
        }),
      ).catch(() => undefined);
    }
  },

  startThumbJob: (jobId: string, durationSecs: number) =>
    reqJson<{ job_id?: string; status?: string; vtt_url?: string | null }>("/api/thumbs/start", {
      method: "POST",
      body: JSON.stringify({ job_id: jobId, duration_secs: durationSecs }),
    }),

  preparePlay: (payload: PreparePlayRequest) =>
    reqJson<PreparePlayResponse>("/api/play/prepare", {
      method: "POST",
      body: JSON.stringify(payload),
    }),

  getSkipSegments: (params: {
    title?: string;
    subject_id?: string;
    imdb_id?: string;
    season?: number;
    episode?: number;
    is_movie?: boolean;
  }) => {
    const qs = new URLSearchParams();
    if (params.title) qs.set("title", params.title);
    if (params.subject_id) qs.set("subject_id", params.subject_id);
    if (params.imdb_id) qs.set("imdb_id", params.imdb_id);
    if (params.season !== undefined) qs.set("season", String(params.season));
    if (params.episode !== undefined) qs.set("episode", String(params.episode));
    if (params.is_movie !== undefined) qs.set("is_movie", String(params.is_movie));
    return reqJson<{ imdb_id: string | null; segments: SkipSegment[] }>(
      `/api/skip-segments?${qs.toString()}`,
    );
  },

  getPlayerStatus: (sid: string) =>
    reqJson<PlayerStatusResponse>(`/api/player/${encodeURIComponent(sid)}/status`),

  seekTranscode: (sid: string, seconds: number, seekEpoch?: number) =>
    reqJson<{
      session_id: string;
      master_url: string;
      start_offset_secs: number;
      generation?: number;
      action?: "local" | "restart";
      target_relative_secs?: number;
      generated_until_secs?: number;
    }>(
      `/api/player/${encodeURIComponent(sid)}/seek`,
      {
        method: "POST",
        body: JSON.stringify(
          seekEpoch !== undefined ? { seconds, seek_epoch: seekEpoch } : { seconds },
        ),
      },
    ),

  stopPlayerSession: (sid: string) =>
    fetch(apiUrl(`/api/player/${encodeURIComponent(sid)}`), {
      method: "DELETE",
      credentials: "include",
      keepalive: true,
    }).catch(() => undefined),

  prewarmContinueWatching: (
    items: Array<{
      provider: string;
      subject_id: string;
      season?: number;
      episode?: number;
      is_series?: boolean;
    }>,
  ) =>
    reqJson<{ queued: number }>("/api/play/prewarm", {
      method: "POST",
      body: JSON.stringify({ items: items.slice(0, 2) }),
    }),

  getHistory: () => reqJson<HistoryResponse>("/api/history"),

  updateProgress: (payload: {
    provider: string;
    subject_id: string;
    title: string;
    cover_url?: string | null;
    is_series?: boolean;
    release_year?: string | null;
    season?: number;
    episode?: number;
    progress_seconds: number;
    duration_seconds?: number | null;
    completed?: boolean;
    stream_filename?: string | null;
  }) =>
    reqJson<void>("/api/history/progress", {
      method: "POST",
      body: JSON.stringify(payload),
    }),

  markWatched: (payload: {
    provider: string;
    subject_id: string;
    title: string;
    cover_url?: string | null;
    is_series?: boolean;
    release_year?: string | null;
    season?: number;
    episode?: number;
    progress_seconds: number;
    duration_seconds?: number | null;
    completed?: boolean;
    stream_filename?: string | null;
  }) =>
    reqJson<void>("/api/history/watched", {
      method: "POST",
      body: JSON.stringify(payload),
    }),

  removeHistoryItem: (provider: string, subjectId: string, season: number, episode: number) =>
    reqJson<void>(
      `/api/history/${encodeURIComponent(provider)}/${encodeURIComponent(subjectId)}/${season}/${episode}`,
      { method: "DELETE" },
    ),

  clearHistory: () => reqJson<void>("/api/history", { method: "DELETE" }),

  getFavorites: () => reqJson<FavoriteItem[]>("/api/favorites"),

  toggleFavorite: (payload: {
    provider: string;
    subject_id: string;
    title: string;
    cover_url?: string | null;
    is_series?: boolean;
    release_year?: string | null;
  }) =>
    reqJson<{ is_favorite: boolean }>("/api/favorites/toggle", {
      method: "POST",
      body: JSON.stringify(payload),
    }),

  getTvChannels: () => reqJson<TvChannelsResponse>("/api/tv/channels"),

  addTvPlaylist: (url: string) =>
    reqJson<string[]>("/api/tv/playlists", { method: "POST", body: JSON.stringify({ url }) }),

  removeTvPlaylist: (url: string) =>
    reqJson<string[]>("/api/tv/playlists", { method: "DELETE", body: JSON.stringify({ url }) }),

  getAddons: () => reqJson<{ addons: InstalledAddon[] }>("/api/addons"),

  installAddon: (manifestUrl: string) =>
    reqJson<InstalledAddon[]>("/api/addons/install", {
      method: "POST",
      body: JSON.stringify({ manifest_url: manifestUrl }),
    }),

  toggleAddon: (manifestUrl: string) =>
    reqJson<InstalledAddon[]>("/api/addons/toggle", {
      method: "POST",
      body: JSON.stringify({ manifest_url: manifestUrl }),
    }),

  removeAddon: (manifestUrl: string) =>
    reqJson<InstalledAddon[]>("/api/addons", {
      method: "DELETE",
      body: JSON.stringify({ manifest_url: manifestUrl }),
    }),

  getAddonCatalog: (manifestUrl: string, type = "movie", catalogId = "top") =>
    reqJson<CatalogCard[]>(
      `/api/addons/catalog?manifest_url=${encodeURIComponent(manifestUrl)}&type=${encodeURIComponent(type)}&catalog_id=${encodeURIComponent(catalogId)}`,
    ),

  getConfig: () => reqJson<ConfigResponse>("/api/config"),

  updateConfig: (patch: Record<string, unknown>) =>
    reqJson<ConfigResponse>("/api/config", { method: "POST", body: JSON.stringify(patch) }),

  getDownloads: () => reqJson<DownloadJob[]>("/api/downloads"),

  startDownload: (payload: {
    release_key: string;
    title: string;
    is_series?: boolean;
    season?: number;
    episode?: number;
  }) =>
    reqJson<DownloadJob>("/api/downloads", { method: "POST", body: JSON.stringify(payload) }),

  pauseDownload: (id: string) =>
    reqJson<void>(`/api/downloads/${encodeURIComponent(id)}/pause`, { method: "POST" }),

  removeDownload: (id: string) =>
    reqJson<void>(`/api/downloads/${encodeURIComponent(id)}`, { method: "DELETE" }),
};

export function subscribeThumbEvents(onEvent: (ev: ThumbEvent) => void): () => void {
  const es = new EventSource(apiUrl("/api/thumbs/events"), { withCredentials: true });
  es.onmessage = (msg) => {
    try {
      onEvent(JSON.parse(msg.data) as ThumbEvent);
    } catch {
      // ignore malformed event
    }
  };
  return () => es.close();
}

export function subscribeThumbJobEvents(
  jobId: string,
  onEvent: (ev: ThumbEvent) => void,
): () => void {
  const es = new EventSource(apiUrl(`/api/thumbs/events/${encodeURIComponent(jobId)}`), {
    withCredentials: true,
  });
  es.onmessage = (msg) => {
    try {
      onEvent(JSON.parse(msg.data) as ThumbEvent);
    } catch {
      // ignore malformed event
    }
  };
  return () => es.close();
}

export function subscribeDownloadEvents(onEvent: (ev: DownloadJob) => void): () => void {
  const es = new EventSource(apiUrl("/api/downloads/events"), { withCredentials: true });
  es.onmessage = (msg) => {
    try {
      onEvent(JSON.parse(msg.data) as DownloadJob);
    } catch {
      // ignore malformed event
    }
  };
  return () => es.close();
}
