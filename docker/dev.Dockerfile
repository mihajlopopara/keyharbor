# KeyHarbor build/dev toolchain. All Rust, Node and Tauri work runs here.
FROM node:22-bookworm-slim AS node

FROM rust:1.95-bookworm
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      libwebkit2gtk-4.1-dev libxdo-dev libssl-dev libayatana-appindicator3-dev \
      librsvg2-dev pkg-config build-essential file wget curl ca-certificates \
      xvfb xauth dbus-x11 libgtk-3-0 patchelf fuse libfuse2 rpm \
      redis-tools \
    && rm -rf /var/lib/apt/lists/*
COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY --from=node /usr/local/lib/node_modules /usr/local/lib/node_modules
RUN ln -s /usr/local/lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
 && ln -s /usr/local/lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx \
 && ln -s /usr/local/lib/node_modules/corepack/dist/corepack.js /usr/local/bin/corepack \
 && corepack enable && corepack prepare pnpm@10.12.1 --activate
RUN rustup component add clippy rustfmt
# AppImage tooling cannot use FUSE inside containers.
ENV APPIMAGE_EXTRACT_AND_RUN=1 \
    CARGO_TARGET_DIR=/cache/target \
    PNPM_STORE_DIR=/cache/pnpm-store \
    CI=true
WORKDIR /work
# Secret Service / keyutils headers for the keyring crate (Linux credential store).
RUN apt-get update && apt-get install -y --no-install-recommends libdbus-1-dev \
    && rm -rf /var/lib/apt/lists/*
