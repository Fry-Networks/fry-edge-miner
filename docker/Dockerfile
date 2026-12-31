# syntax=docker/dockerfile:1.7
# Multi-arch Fry Edge Miner headless daemon (`fem-daemon`) + Vite UI + Go `frynode`
# Supports: linux/amd64, linux/arm64 (and linux/arm/v7 where supported by Rust/deps).

FROM --platform=$BUILDPLATFORM node:22-bookworm-slim AS ui-builder
WORKDIR /src
COPY package.json package-lock.json tsconfig.json vite.config.ts tailwind.config.ts index.html ./
COPY scripts ./scripts
COPY public ./public
COPY src ./src
RUN npm ci && npm run build

FROM rust:1-bookworm AS rust-builder
WORKDIR /src/src-tauri
COPY src-tauri/Cargo.toml src-tauri/Cargo.lock src-tauri/build.rs ./
COPY src-tauri/src ./src
RUN cargo build --release --no-default-features --features daemon --bin fem-daemon \
    && (strip target/release/fem-daemon || true)

FROM scratch AS fem-daemon-export
COPY --from=rust-builder /src/src-tauri/target/release/fem-daemon /fem-daemon

FROM debian:bookworm-slim AS runtime
ARG TARGETARCH
ARG TARGETVARIANT

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
       ca-certificates \
       curl \
       iproute2 \
       wireguard-tools \
    && rm -rf /var/lib/apt/lists/*

# Stage pre-cross-compiled static Go frynode matching TARGETARCH/TARGETVARIANT
COPY dist/frynode /tmp/frynode-staging
RUN set -eux; \
    case "${TARGETARCH}${TARGETVARIANT}" in \
      amd64)  cp /tmp/frynode-staging/frynode-linux-amd64 /usr/local/bin/frynode ;; \
      arm64)  cp /tmp/frynode-staging/frynode-linux-arm64 /usr/local/bin/frynode ;; \
      armv7)  cp /tmp/frynode-staging/frynode-linux-armv7 /usr/local/bin/frynode ;; \
      *)      echo "Unsupported target: ${TARGETARCH}${TARGETVARIANT}" >&2; exit 1 ;; \
    esac; \
    chmod 0755 /usr/local/bin/frynode; \
    rm -rf /tmp/frynode-staging

COPY --from=rust-builder /src/src-tauri/target/release/fem-daemon /usr/local/bin/fem-daemon
COPY --from=ui-builder /src/dist /usr/share/fry-edge-miner/ui

# H5: Run container as dedicated non-root user (UID/GID 10001).
RUN groupadd --gid 10001 fryminer \
    && useradd --uid 10001 --gid 10001 --home-dir /var/lib/fry-edge-miner --shell /usr/sbin/nologin fryminer \
    && chmod 0755 /usr/local/bin/fem-daemon \
    && mkdir -p /var/lib/fry-edge-miner/config /var/lib/fry-edge-miner/data \
    && chown -R fryminer:fryminer /var/lib/fry-edge-miner \
    && chmod 0700 /var/lib/fry-edge-miner /var/lib/fry-edge-miner/config

ENV FEM_BIND_ADDR=0.0.0.0:9191 \
    FEM_CONFIG_DIR=/var/lib/fry-edge-miner/config \
    FEM_DATA_DIR=/var/lib/fry-edge-miner/data \
    FEM_UI_DIR=/usr/share/fry-edge-miner/ui \
    FEM_INSTANCE_ID="" \
    FEM_BIND_IP="" \
    FEM_BIND_INTERFACE="" \
    FEM_MAC_ADDRESS="" \
    FEM_EXTERNAL_IP="" \
    FEM_HOSTNAME="" \
    FRYNODE_BIN=/usr/local/bin/frynode \
    RUST_LOG=info

USER fryminer

VOLUME ["/var/lib/fry-edge-miner"]
EXPOSE 9191/tcp 51820/udp

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD sh -c 'HOST="${FEM_BIND_IP:-127.0.0.1}"; PORT="${FEM_BIND_ADDR##*:}"; curl -fsS "http://${HOST}:${PORT:-9191}/health" || curl -fsS http://127.0.0.1:9191/health' || exit 1

ENTRYPOINT ["/usr/local/bin/fem-daemon"]
