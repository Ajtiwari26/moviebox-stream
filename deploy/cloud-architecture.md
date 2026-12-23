# Stream Deployment Architecture (Zero-Spend Local Hybrid vs. Optional Cloud)

## Current Active Mode: Local Hybrid ($0/month)

Running both the Rust server (`moviebox-stream-server`) and built React frontend locally is the recommended active topology:

- **Residential IP**: Upstream media hosts and subtitle providers frequently block or rate-limit cloud datacenter ASNs. Local execution preserves normal playback reliability.
- **Zero Egress Spend**: Video segments, FFmpeg HLS transmuxing, and thumbnail extraction happen strictly on loopback (`localhost:3030`), avoiding cloud bandwidth charges.
- **Browser-Side Caching**: `web/public/sw.js` caches posters (`/api/poster-proxy`), thumbnail sprite JPEGs (`/api/thumbs/*.jpg`), and immutable HLS segments (`.m4s`, `.ts`, `init_*.mp4`) with a bounded 150-entry Cache API store while injecting `X-Shaka-From-Cache: true` so Shaka ABR stays accurate.

## Optional Cloud Topology (Scaffolded Only — Not Deployed)

If remote access or multi-device sharing is later required, the repository includes zero-spend deployment scaffolds:

1. **Static Frontend — Vercel (`web/vercel.json`)**
   - Deploy `web/` with SPA fallback rewrite to `/index.html`, immutable cache headers for `/assets/*`, and `no-cache` for `/sw.js`.
   - **Important**: `web/vercel.json` only defines the SPA catch-all rewrite to `/index.html` and does **not** proxy `/api/*`. Before deploying, configure an explicit API proxy rewrite or backend origin (and protect it with `MOVIEBOX_API_TOKEN` and `MOVIEBOX_ALLOWED_ORIGINS` rather than exposing an unauthenticated relay publicly).
2. **Backend API & Transmuxer — Google Cloud Run (`server/Dockerfile`)**
   - Multi-stage Rust `1.90` release build into `debian:bookworm-slim` with `ffmpeg` (capabilities such as `reconnect_max_retries` are detected dynamically at runtime) and `ca-certificates`.
   - Runs as unprivileged user `streamapp` (`uid 10001`) with writable `/data` volume (`--data-root /data`).
   - Exposes port `3030` running `moviebox-stream-server --bind 0.0.0.0 --port 3030 --data-root /data`.
3. **Static Media Cache — GCS + Cloud CDN (Posters & Sprites Only)**
   - Store only lightweight cached posters and generated thumbnail sprites (`sprite_*.jpg`, `frame_*.jpg`).
   - Do **not** mirror or proxy full video files through Cloud Run or Cloud CDN.
4. **Shared Cache & Security Environment Variables (Optional)**
   - `REDIS_URL`: Supply (e.g., Memorystore for Redis or an external Redis-compatible endpoint) only if running multiple backend replicas that must share catalog/session cache metadata.
   - `MOVIEBOX_API_TOKEN`: Optional API authentication token required before exposing the relay beyond localhost.
   - `MOVIEBOX_ALLOWED_ORIGINS`: Optional comma-separated list of permitted browser origins for CORS when the frontend and API are hosted separately.

## Cloud Caveats & Cost Reality

- **Datacenter IP Blocks (`403` / `429`)**: Upstream CDNs often reject or throttle Cloud Run egress IPs; some mirrors will fail unless accessed from a residential network.
- **Egress Pricing**: GCP internet egress typically runs **~$0.08–$0.12/GB** (region-dependent). Relaying a single 2–5 GB 1080p stream costs ~$0.16–$0.60 per playback.
- **Redis Cost**: Google Cloud Memorystore incurs an ongoing hourly baseline plus VPC egress/connector overhead compared with zero-cost local in-memory state.
- **Transmux & Ephemeral Storage Limits**: Cloud Run instances have finite ephemeral disk (backed by memory) and request timeouts, which constrain long FFmpeg HLS remux sessions and background sprite extraction.

## Reference Commands (Optional — Do Not Run Automatically)

```bash
# Build the backend container locally without deploying or incurring cloud spend.
docker build -f server/Dockerfile -t moviebox-stream-server .
```
