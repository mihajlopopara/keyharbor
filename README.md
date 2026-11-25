<img src="src-tauri/icons/128x128.png" alt="KeyHarbor logo" width="96" />

# KeyHarbor

Desktop Redis client (Tauri 2 · Rust · Tokio · Vue 3 · TypeScript). Works directly against Redis — no account, cloud service or internet needed.

**Status:** early development. Phases 1–2 of the spec are in progress; see [TASKS.md](TASKS.md) for exact per-item status and [COVERAGE.md](COVERAGE.md) for the feature matrix. Nothing is claimed as supported without a test or a stated reason.

## Download

Latest installers for macOS, Windows and Linux: **[Releases → latest](https://github.com/mihajlopopara/keyharbor/releases/latest)**. Builds are not code-signed yet; the release page explains how to open them.

## Repository layout

| Path | What |
|---|---|
| `crates/engine` (`kh-engine`) | All Redis communication: profiles → clients, typed RESP model, command parser, local command catalog, slot math, connection manager, diagnostics. No Tauri dependency. |
| `crates/storage` (`kh-storage`) | SQLite (profiles, settings) with versioned migrations; OS credential store with session-only fallback. |
| `src-tauri` | Desktop shell: IPC commands, window ownership checks, capabilities/CSP. |
| `src` | Vue 3 frontend. `src/lib/bindings` is generated from Rust (ts-rs) — do not edit. |
| `docker/`, `docker-compose.yml` | Toolchain image and Redis fixtures (standalone 8.2, ACL 7.4, 6.2, TLS/mTLS 8.2). |
| `DECISIONS.md` | Choices that affect compatibility, behavior or licensing. |

## Build and test (Docker — no local Rust needed)

Everything runs in the `dev` container. Requirements: Docker with Compose v2.

```bash
docker compose build dev                    # once
scripts/dev.sh pnpm install --frozen-lockfile
scripts/dev.sh cargo test -p kh-engine -p kh-storage   # unit + integration against real Redis
scripts/dev.sh pnpm test                    # Vitest
scripts/dev.sh pnpm typecheck
scripts/dev.sh pnpm tauri build --bundles deb,appimage,rpm   # Linux packages
scripts/dev.sh scripts/smoke-linux.sh /cache/target/release/keyharbor   # headless launch check
scripts/dev.sh scripts/ui-e2e-linux.sh /cache/target/release/keyharbor redis-standalone /work/.e2e-out  # drive the real window, screenshots
```

`scripts/dev.sh` starts the Redis fixtures and generates throwaway TLS test certificates (`docker/tls/`, git-ignored) on first use. Build output lives in the `kh-target` Docker volume (`/cache/target` inside the container); copy bundles out with
`docker compose run --rm dev bash -c 'cp -r /cache/target/release/bundle /work/dist-bundles'`.

Destructive tests only ever run against these local fixtures.

### macOS and Windows packages

A Linux container cannot produce `.app/.dmg` or Windows installers. CI (`.github/workflows/ci.yml`) builds them on native runners: Linux x64 (deb, AppImage, rpm), macOS arm64 and x64 (app, dmg), Windows x64 (NSIS, MSI). Artifacts are **unsigned** until signing credentials are configured, and are labelled `-unsigned`.

For a native dev loop on macOS (optional): install Rust 1.95 via rustup, then `pnpm install && pnpm tauri dev`.

### Publishing a release

```bash
scripts/bump-version.sh 0.2.0          # package.json, tauri.conf.json, Cargo.toml, Cargo.lock
git commit -am "Release 0.2.0" && git push
git tag v0.2.0 && git push origin v0.2.0
```

The tag runs the full CI (tests + all bundles) and then publishes a GitHub Release with every installer and checksum file. A tag with a suffix (`v0.2.0-beta.1`) is published as a pre-release. The release job refuses to publish if the tag and the app version differ (`scripts/check-version.sh`).

### Regenerating TypeScript types

```bash
scripts/dev.sh cargo test --workspace export_bindings
```

CI fails if `src/lib/bindings` differs from what Rust generates.

## Known limitations (current)

- Only **standalone** topology connects; Cluster and Sentinel return "not implemented yet" (Phase 4). SSH tunnels: Phase 4.
- The console runs one command at a time on shared connections. `MULTI/WATCH/SELECT/HELLO/CLIENT TRACKING` and `SUBSCRIBE/MONITOR` are refused with an explanation until isolated sessions land (Phases 3 and 6).
- Read-only mode allows only commands in the built-in verified read table; module read commands are blocked until server catalog detection (Phase 3).
- Reconnect is lazy (next request opens a fresh connection); background reconnect with backoff/jitter and suspend/resume handling are open.
- No key browser, type editors, Streams, Pub/Sub, dashboard, admin or transfer yet.
- UI is verified by typecheck, unit tests and a headless Linux launch; no automated UI flow tests yet.
