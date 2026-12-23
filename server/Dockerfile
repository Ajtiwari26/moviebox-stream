# Multi-stage build for moviebox-stream-server.
# Build from repository root:
#   docker build -f server/Dockerfile -t moviebox-stream-server .

FROM rust:1.90-bookworm AS builder

WORKDIR /app

# Copy workspace manifests, server crate, and vendored moviebox-tui dependency.
COPY Cargo.toml Cargo.lock ./
COPY server ./server
COPY vendor ./vendor

RUN cargo build --release --locked -p moviebox-stream-server

# Keep debian:bookworm-slim for reproducible builds; server dynamically probes
# FFmpeg capabilities (e.g., reconnect_max_retries) at runtime.
FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ffmpeg ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -m -u 10001 -s /usr/sbin/nologin streamapp \
    && mkdir -p /data \
    && chown streamapp:streamapp /data

COPY --from=builder /app/target/release/moviebox-stream-server /usr/local/bin/moviebox-stream-server

VOLUME ["/data"]
USER streamapp
EXPOSE 3030

CMD ["moviebox-stream-server", "--bind", "0.0.0.0", "--port", "3030", "--data-root", "/data"]
