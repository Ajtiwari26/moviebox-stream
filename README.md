# MovieBox Stream Studio (`/Users/ajaytiwari/Desktop/Projects/stream`)

A Netflix-style self-hosted web streaming platform wrapping [`mesamirh/MovieBox-Tui`](https://github.com/mesamirh/MovieBox-Tui) with a Rust `axum` API, CORS/range relay, on-the-fly multi-audio `ffmpeg` fMP4 HLS remuxing, background WebVTT `#xywh=` seekbar thumbnail sprite generation, and a React 19 + Shaka Player + JASSUB web player.

## Quick Start

```bash
# Production single-port mode (API + built frontend on http://127.0.0.1:3030)
./start.sh

# Development mode with Vite HMR (Frontend :5173 -> API :3030)
./start.sh --dev
```

## Features

- **Netflix-Style Catalog & Continue Watching**: Syncs watch history (`history.json`), favorites (`favorites.json`), addons (`addons_config.json`), IPTV playlists (`tv_config.json`), and download directory (`config.json`) directly with `moviebox-tui`.
- **Pro Web Player (`Shaka Player` + `JASSUB` + `FFmpeg HLS`)**:
  - Live **Subtitle Appearance & Timing**: Font size slider (`16px–52px`), vertical alignment (`Bottom`, `Center`, `Top` + offset `%`), background opacity, color presets, edge shadow/outline, and real-time sync delay (`±0.5s` or `[` / `]`).
  - Native **Audio Track Switching** (HLS/DASH renditions, multi-audio MKV remux, and MovieBox separate dub releases) + quality selector & speed (`0.5x–2x`).
  - **Hover Seekbar Thumbnail Previews**: `10×5` JPEG sprite sheets + WebVTT `#xywh=` frame cropping generated in the background via `ffmpeg`.
  - **Binge Flow**: Prev/Next Episode controls (`Shift+P` / `Shift+N`) + `"Up Next in 5s"` countdown overlay with `Watch Credits` & `Play Now`.
  - **Keyboard Shortcuts**: `Space`/`K` Play/Pause, `J`/`←` -10s, `L`/`→` +10s, `↑`/`↓` Volume, `M` Mute, `F` Fullscreen, `C` Audio & Subtitles, `[`/`]` Subtitle Offset, `⌘K` Search.

## Optional Environment Variables

- `REDIS_URL`: Optional Redis-compatible endpoint for shared cache/session metadata across multiple backend replicas.
- `MOVIEBOX_API_TOKEN`: Optional bearer/API token for protecting `/api/*` endpoints when exposing the server beyond loopback.
- `MOVIEBOX_ALLOWED_ORIGINS`: Optional comma-separated CORS origin allowlist for cross-origin frontend deployments (e.g., Vercel).
