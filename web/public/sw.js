const CACHE_NAME = "moviebox-stream-cache-v2";
const CACHE_PREFIX = "moviebox-stream-cache-";
const MAX_CACHE_ENTRIES = 150;

self.addEventListener("install", () => {
  self.skipWaiting();
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    caches
      .keys()
      .then((keys) =>
        Promise.all(
          keys
            .filter((key) => key.startsWith(CACHE_PREFIX) && key !== CACHE_NAME)
            .map((key) => caches.delete(key)),
        ),
      )
      .catch(() => undefined)
      .then(() => self.clients.claim()),
  );
});

function shouldBypass(request, url) {
  if (request.method !== "GET") return true;
  if (url.origin !== self.location.origin) return true;
  if (request.headers.has("range")) return true;

  const p = url.pathname.toLowerCase();
  if (
    p.startsWith("/api/player/") ||
    p.endsWith(".m3u8") ||
    p.endsWith("thumbnails.vtt") ||
    p.endsWith(".vtt") ||
    p.startsWith("/api/thumbs/events") ||
    p.startsWith("/api/downloads/events") ||
    p.startsWith("/api/relay/") ||
    p.startsWith("/api/play/") ||
    p.startsWith("/api/history")
  ) {
    return true;
  }

  return false;
}

function isCacheableAsset(request, url) {
  if (shouldBypass(request, url)) return false;
  const p = url.pathname.toLowerCase();

  if (p === "/api/poster-proxy" || p.startsWith("/api/poster-proxy/")) {
    return true;
  }
  if (p.startsWith("/api/thumbs/") && p.endsWith(".jpg")) {
    return true;
  }

  return false;
}

async function pruneCache(cache) {
  try {
    const keys = await cache.keys();
    if (keys.length <= MAX_CACHE_ENTRIES) return;
    const removeCount = keys.length - MAX_CACHE_ENTRIES;
    for (let i = 0; i < removeCount; i += 1) {
      await cache.delete(keys[i]);
    }
  } catch {
    // Ignore cache pruning or quota errors
  }
}

self.addEventListener("fetch", (event) => {
  const { request } = event;
  let url;
  try {
    url = new URL(request.url);
  } catch {
    return;
  }

  if (!isCacheableAsset(request, url)) {
    return;
  }

  let resolveCacheWork;
  const cacheWork = new Promise((resolve) => {
    resolveCacheWork = resolve;
  });

  const responsePromise = (async () => {
    let cache = null;
    try {
      cache = await caches.open(CACHE_NAME);
      const cached = await cache.match(request);
      if (cached) {
        // Clone synchronously before returning so MRU refresh cannot disturb the response body.
        let mruCopy = null;
        try {
          mruCopy = cached.clone();
        } catch {
          mruCopy = null;
        }
        if (mruCopy) {
          resolveCacheWork(
            cache
              .delete(request)
              .then(() => cache.put(request, mruCopy))
              .catch(() => undefined),
          );
        } else {
          resolveCacheWork(undefined);
        }
        return cached;
      }
    } catch {
      cache = null;
    }

    try {
      const networkResponse = await fetch(request);
      if (
        cache &&
        networkResponse &&
        networkResponse.ok &&
        networkResponse.status === 200 &&
        networkResponse.type !== "opaque"
      ) {
        let copy = null;
        try {
          copy = networkResponse.clone();
        } catch {
          copy = null;
        }
        if (copy) {
          resolveCacheWork(
            cache
              .put(request, copy)
              .then(() => pruneCache(cache))
              .catch(() => undefined),
          );
        } else {
          resolveCacheWork(undefined);
        }
      } else {
        resolveCacheWork(undefined);
      }
      return networkResponse;
    } catch (err) {
      resolveCacheWork(undefined);
      throw err;
    }
  })();

  event.respondWith(responsePromise);
  event.waitUntil(cacheWork);
});
