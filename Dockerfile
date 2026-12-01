# syntax=docker/dockerfile:1
#
# hanabira single-container image: Rust server (static musl binary) + Next.js
# static export + prebuilt reference.db, on distroless/static.
#
# Multi-arch (linux/amd64, linux/arm64) WITHOUT emulating rustc: the node and
# rust stages always run on $BUILDPLATFORM; the server is cross-compiled with
# cargo-zigbuild to the musl target for $TARGETARCH. Only the final COPY-only
# stage is per-target.

ARG NODE_IMAGE=node:22-bookworm-slim@sha256:be979e5523c76fa4d5ca4ebd3099078f220aa47ec39c48ad5b5df9314debd6eb
ARG RUST_IMAGE=rust:1.100.1-bookworm@sha256:49b7b30d7c9511319995d1d5f6ad7a1859588064d6d8cb67dac487c548d71d86
ARG RUNTIME_IMAGE=gcr.io/distroless/static-debian12:nonroot@sha256:afa5c872c891853ca7fcf1f12c3edb23f7eeef36189728842dd51042ff57f7ab

# ---------- ui: Next.js static export (arch-independent) ----------------------
FROM --platform=$BUILDPLATFORM ${NODE_IMAGE} AS ui
ENV NEXT_TELEMETRY_DISABLED=1
WORKDIR /src/frontend-next
COPY frontend-next/package.json frontend-next/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm,sharing=locked npm ci --no-audit --no-fund
COPY frontend-next/ ./
# next/font/google downloads fonts at build time (needs network, as in ci.yml).
RUN npx next build && test -f out/index.html && test -f out/404.html
# No telemetry: fail the build if any analytics/tag script sneaks back in.
# Trim + precompress: drop unreferenced images (screenshots are bundled into
# _next/static/media by import), then gzip text assets in place. Originals are
# removed; hanabira-server serves .gz as-is to gzip clients and inflates it for
# the rest (server/src/web.rs). Cuts the UI from ~313 MB to ~95 MB.
RUN ! grep -rlE 'googletagmanager|google-analytics\.com|gtag/js' out \
 && rm -rf out/img/screenshots out/img/cover_bak.jpg \
 && find out -type f \( -name '*.html' -o -name '*.txt' -o -name '*.md' -o -name '*.js' \
      -o -name '*.css' -o -name '*.svg' -o -name '*.xml' -o -name '*.json' \) \
      -exec gzip -9 -n {} + \
 && test -f out/index.html.gz && test -f out/404.html.gz && du -sh out

# ---------- rust: cross-compiled server + native reference.db build -----------
FROM --platform=$BUILDPLATFORM ${RUST_IMAGE} AS rust
ARG TARGETARCH
ARG ZIGLANG_VERSION=0.17.1
ARG CARGO_ZIGBUILD_VERSION=0.24.1
RUN apt-get update \
 && apt-get install -y --no-install-recommends python3-pip \
 && rm -rf /var/lib/apt/lists/* \
 && pip3 install --no-cache-dir --break-system-packages "ziglang==${ZIGLANG_VERSION}" \
 && rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    cargo install cargo-zigbuild --locked --version "${CARGO_ZIGBUILD_VERSION}"
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY server/ server/
COPY build-reference/ build-reference/
# include_str! data (d-api radicals) and seed JSON for reference.db
COPY backend/dictionary/radicals/ backend/dictionary/radicals/
COPY backend/express/ backend/express/
COPY scripts/fetch-dictdata.sh scripts/

# Cache mounts shared across platforms use sharing=locked: release.yml builds
# amd64+arm64 in parallel and concurrent unpacks into one cargo registry fail
# with "failed to unpack package ... File exists".
# Server: static musl binary for the TARGET arch (zig as linker/cc).
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/src/target,id=hanabira-target-${TARGETARCH} \
    set -eux; \
    case "${TARGETARCH}" in \
      amd64) T=x86_64-unknown-linux-musl ;; \
      arm64) T=aarch64-unknown-linux-musl ;; \
      *) echo "unsupported TARGETARCH=${TARGETARCH}" >&2; exit 1 ;; \
    esac; \
    cargo zigbuild --release --locked -p hanabira-server --target "$T"; \
    mkdir -p /out; \
    cp "target/$T/release/hanabira-server" /out/hanabira-server

# reference.db: build-reference runs NATIVELY on the build platform; the
# sqlite file it writes is arch-independent.
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/src/target,id=hanabira-target-native,sharing=locked \
    set -eux; \
    cargo build --release --locked -p hanabira-build-reference; \
    scripts/fetch-dictdata.sh /tmp/dictdata; \
    target/release/hanabira-build-reference --seed-dir backend/express --out /out/reference.db \
      --jmdict-zip /tmp/dictdata/JMdict_english-2024-05-12.zip \
      --kanjidic-gz /tmp/dictdata/kanjidic2-2024-120.xml.gz; \
    rm -rf /tmp/dictdata

# Distroless has no shell: pre-create /data owned by nonroot (65532) here and
# COPY it with --chown so a fresh (named/anonymous) volume inherits writable
# ownership. Bind mounts keep host ownership: chown the host dir to 65532.
RUN mkdir -p /out/data/audio

# ---------- runtime ------------------------------------------------------------
FROM ${RUNTIME_IMAGE}
LABEL org.opencontainers.image.title="hanabira" \
      org.opencontainers.image.description="hanabira.org Japanese/Korean learning app — single self-hosted container" \
      org.opencontainers.image.source="https://github.com/elanmoridin/stronghold-hanabira" \
      org.opencontainers.image.licenses="MIT AND CC-BY-SA-4.0"
COPY --from=rust /out/hanabira-server /app/hanabira-server
COPY --from=rust /out/reference.db /app/reference.db
COPY --from=ui /src/frontend-next/out/ /app/static/
COPY LICENSE THIRD_PARTY_NOTICES.md /app/
COPY --from=rust --chown=65532:65532 /out/data/ /data/
ENV HANABIRA_HOST=0.0.0.0 \
    HANABIRA_PORT=8080 \
    HANABIRA_DATABASE_URL=sqlite:///data/hanabira.db \
    HANABIRA_REFERENCE_DB=/app/reference.db \
    HANABIRA_STATIC_DIR=/app/static \
    HANABIRA_AUDIO_DIR=/data/audio
USER nonroot
WORKDIR /data
VOLUME /data
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=3 \
  CMD ["/app/hanabira-server", "healthcheck"]
ENTRYPOINT ["/app/hanabira-server"]
