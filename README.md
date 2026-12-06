<img src="src-tauri/icons/128x128.png" alt="KeyHarbor logo" width="96" />

# KeyHarbor

Desktop Redis client (Tauri 2 · Rust · Tokio · Vue 3 · TypeScript). Works directly against Redis — no account, cloud service or internet needed.

**Status:** early development, usable for day-to-day work on standalone Redis: key browser with editors for every core type, console with its own session (MULTI/WATCH/SELECT), Lua with a saved-script library, Pub/Sub, an activity log, TLS/mTLS and SSH tunnels. Redis Cluster and Sentinel are supported (routing, failover, topology view). Dashboard, admin screens and data transfer are not done yet. Bugs and feature requests: [Issues](https://github.com/mihajlopopara/keyharbor/issues).

### Using it
- **Connections:** group them (type a group name or drag a connection onto a group), pick a color, and set the environment. Production gets a red banner and confirms every write. SSH: switch the form to *SSH*; the first connection shows the server's fingerprint for you to confirm.
- **Views per connection:** Keys · Console · Lua · Pub/Sub · Log · Topology · Commands · Snapshots — switch with ⌘1–⌘8 (Ctrl+1–8 on Windows/Linux). ⌘/Ctrl+Enter runs the console or Lua script; ⌘/Ctrl+S saves the connection form.
- **Cluster:** set Topology to *Cluster* and give one or more seed nodes. Keys are routed by hash slot; in the console choose a node, *All primaries* or *All nodes* for keyless commands (results per node), or pin the console to a node for MULTI/EXEC. If the cluster announces internal addresses (Docker/k8s), add an address map like `172.18.0.5:6379 -> 127.0.0.1:7001`.
- **Sentinel:** set Topology to *Sentinel*, list the sentinels and the master name. KeyHarbor follows failovers automatically; the Topology tab shows master, replicas and sentinels and can start a failover.
- **Snapshots:** ⌘⇧S (Ctrl+Shift+S) saves the whole database, a folder or the keys matching the search to a file on this computer. Compare a snapshot with any open connection, restore all or some keys (missing only, or overwrite what differs), export it (`.khsnap`, a RESP file for `redis-cli --pipe`, NDJSON) or import one. Bulk Delete / Set TTL / Remove TTL, key Delete and overwriting restores save an undo copy first; the toast after the change has **Undo**. Settings (gear, top right) holds the undo-copy limits.
- **Console:** commands are uppercased as you type (keys and values are never changed); wildcards like `KEYS user:*` work. Each console has its own connection, so `SELECT`, `MULTI`/`EXEC` and `WATCH` only affect that tab.

## Download

**Beta.** Website and downloads: **[mihajlopopara.github.io/keyharbor](https://mihajlopopara.github.io/keyharbor/)**. All installers for macOS, Windows and Linux are also on **[Releases](https://github.com/mihajlopopara/keyharbor/releases)**. Builds are not code-signed yet; the website and the release page explain how to open them.

## Repository layout

| Path | What |
|---|---|
| `crates/domain` (`kh-domain`) | Domain model shared by everything: connection profiles, keys and values, key commands, errors, the snapshot format. No I/O to stores. |
| `crates/app` (`kh-app`) | Application layer: the ports a store adapter implements (`StoreDriver`, `StoreSession` and optional capabilities), the `App` facade that routes every request, the activity log and the snapshot file library. |
| `crates/resp` (`kh-resp`) | Adapter for Redis and RESP-compatible stores: connections, Cluster/Sentinel routing, typed RESP replies, command catalog, slot math, diagnostics, key commands, snapshot capture/compare/restore. |
| `crates/transport` (`kh-transport`) | Transports shared by TCP adapters: SSH tunnels with host key checks. |
| `crates/upstash` (`kh-upstash`) | Adapter for Upstash's REST API: RESP commands as JSON over HTTPS, reusing `kh-resp`'s key logic through its `RespPipe` transport port. |
| `crates/memcached` (`kh-memcached`) | Adapter for Memcached over its meta protocol: string values with expiry, compare-and-set edits with CAS tokens, keys listed by the LRU crawler. |
| `crates/storage` (`kh-storage`) | SQLite (profiles, settings) with versioned migrations; OS credential store with session-only fallback. |
| `src-tauri` | Desktop shell: IPC commands, window ownership checks, capabilities/CSP. |
| `src` | Vue 3 frontend. `src/lib/bindings` is generated from Rust (ts-rs) — do not edit. |
| `docker/`, `docker-compose.yml` | Toolchain image and fixtures: Redis standalone 8.2, ACL 7.4, 6.2, TLS/mTLS 8.2, an OpenSSH bastion, a 3+3 Cluster, a Sentinel setup (primary, replica, 3 sentinels), Valkey 8.1, Dragonfly 2.1 and an Upstash-compatible REST server (serverless-redis-http) and Memcached 1.6 for the contract tests (`crates/resp/tests/contract.rs`). |

## Build and test (Docker — no local Rust needed)

Everything runs in the `dev` container. Requirements: Docker with Compose v2.

```bash
docker compose build dev                    # once
scripts/dev.sh pnpm install --frozen-lockfile
scripts/dev.sh cargo test --workspace   # unit + integration against real Redis
scripts/dev.sh pnpm test                    # Vitest
scripts/dev.sh pnpm typecheck
scripts/dev.sh pnpm tauri build --bundles deb,appimage,rpm   # Linux packages
scripts/dev.sh scripts/smoke-linux.sh /cache/target/release/keyharbor   # headless launch check
scripts/dev.sh scripts/ui-e2e-linux.sh /cache/target/release/keyharbor redis-standalone /work/.e2e-out redis-ssh  # drive the real window, screenshots
scripts/dev.sh scripts/ui-e2e-sidebar.sh /cache/target/release/keyharbor /work/.e2e-sidebar   # sidebar folders: drag, reorder, persistence
scripts/dev.sh scripts/ui-e2e-snapshots.sh /cache/target/release/keyharbor redis-standalone /work/.e2e-snap   # snapshots: capture, viewer, compare, restore, undo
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

- Cluster and Sentinel cannot be used through an SSH tunnel yet; sharded Pub/Sub and a guided reshard planner are not built (the console covers the commands).
- `MONITOR`, stream consumer groups / live tail, dashboard metrics, admin screens, import/export of data and bulk operations are not built yet (the console can run the commands).
- Read-only mode allows only commands in the built-in verified read table; module read commands are blocked until server catalog detection.
- Shared connections reconnect lazily on the next request; suspend/resume handling is open. Pub/Sub reconnects automatically.
- Strings larger than 1 MiB are shown truncated and read-only.
- ssh-agent on Windows is not supported yet (use a key file).
- Builds are not code-signed; see the release notes for how to open them.
