# syntax=docker/dockerfile:1

FROM rust:1.100-bookworm AS chef
RUN cargo install cargo-chef --locked --version 0.1.78
WORKDIR /build

FROM chef AS planner
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS build
COPY --from=planner /build/recipe.json recipe.json
RUN cargo chef cook --release --locked --recipe-path recipe.json

COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY vendor ./vendor
COPY assets ./assets
COPY dashboard.html handoff.html share.html extension.html \
     manifest.webmanifest sw.js download-worker.js playwright-runner.mjs ./
RUN cargo build --release --locked \
    && install -Dm755 target/release/browser-daemon /out/usr/bin/browser-daemon

FROM debian:bookworm-slim

# hadolint ignore=DL3008
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
       ca-certificates \
       chromium \
       ffmpeg \
       fonts-liberation \
       fonts-noto-color-emoji \
       python3 \
       tini \
       xdotool \
       xvfb \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /var/lib/browser-daemon/profiles /var/lib/browser-daemon/recordings /run/browser-daemon

COPY --from=build /out/usr/bin/browser-daemon /usr/bin/browser-daemon
COPY container/chromium-wrapper.sh /usr/local/bin/chromium-wrapper
COPY container/entrypoint.sh /usr/local/bin/browser-daemon-entrypoint
COPY container/ha_launcher.py /usr/local/lib/browser-daemon/ha_launcher.py
RUN chmod 0755 \
    /usr/local/bin/chromium-wrapper \
    /usr/local/bin/browser-daemon-entrypoint \
    /usr/local/lib/browser-daemon/ha_launcher.py

EXPOSE 3001 1080 3128

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/browser-daemon-entrypoint"]
