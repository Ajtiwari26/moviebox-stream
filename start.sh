#!/usr/bin/env bash
set -euo pipefail

# One-command automation launcher for MovieBox Web Streaming Studio (/Users/ajaytiwari/Desktop/Projects/stream)
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PORT="${PORT:-${MOVIEBOX_API_PORT:-3030}}"
MODE="prod"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --dev|dev)
      MODE="dev"
      shift
      ;;
    --port)
      if [ -z "${2:-}" ]; then
        echo "Error: --port requires a port number." >&2
        exit 1
      fi
      PORT="$2"
      shift 2
      ;;
    --port=*)
      PORT="${1#--port=}"
      shift
      ;;
    *)
      shift
      ;;
  esac
done

export MOVIEBOX_API_PORT="$PORT"
export VITE_API_TARGET="http://127.0.0.1:$PORT"

echo "=================================================="
echo " MovieBox Stream Studio — Automated Launcher"
echo " Workspace: $ROOT_DIR"
echo " API Port:  $PORT"
echo "=================================================="

for bin in cargo ffmpeg ffprobe npm; do
  if ! command -v "$bin" >/dev/null 2>&1; then
    echo "Error: required tool '$bin' is missing from PATH." >&2
    exit 1
  fi
done

if [ ! -d "$ROOT_DIR/web/node_modules" ]; then
  echo "[1/3] Installing frontend dependencies..."
  (cd "$ROOT_DIR/web" && npm install)
fi

mkdir -p "$ROOT_DIR/web/public/jassub"
cp -rf "$ROOT_DIR/web/node_modules/jassub/dist/"* "$ROOT_DIR/web/public/jassub/" 2>/dev/null || true

if [ "$MODE" = "dev" ]; then
  echo "[2/3] Starting Rust streaming API on http://127.0.0.1:$PORT ..."
  cargo run --manifest-path "$ROOT_DIR/Cargo.toml" -p moviebox-stream-server -- --port "$PORT" &
  SERVER_PID=$!
  trap 'kill "$SERVER_PID" 2>/dev/null || true' EXIT

  if [ "$PORT" != "3030" ]; then
    echo "Note: exported MOVIEBOX_API_PORT=$PORT and VITE_API_TARGET=$VITE_API_TARGET; ensure web/vite.config.ts reads VITE_API_TARGET if overriding port 3030."
  fi

  echo "[3/3] Starting Vite frontend dev server on http://127.0.0.1:5173 (proxy -> $VITE_API_TARGET) ..."
  (cd "$ROOT_DIR/web" && MOVIEBOX_API_PORT="$PORT" VITE_API_TARGET="$VITE_API_TARGET" npm run dev)
  exit 0
fi

echo "[2/3] Building production React frontend..."
(cd "$ROOT_DIR/web" && npm run build)

echo "[3/3] Starting MovieBox Stream Server (API + Web UI) on http://127.0.0.1:$PORT ..."
exec cargo run --manifest-path "$ROOT_DIR/Cargo.toml" --release -p moviebox-stream-server -- \
  --port "$PORT" \
  --dist "$ROOT_DIR/web/dist" \
  --open-browser
