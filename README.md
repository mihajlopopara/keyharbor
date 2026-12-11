<div align="center">

<img src="src-tauri/icons/128x128@2x.png" alt="KeyHarbor logo" width="112" />

# KeyHarbor

**One desktop client for every in-memory store.**
Browse, edit and debug Redis, Valkey, Dragonfly, Upstash and Memcached on macOS, Windows and Linux.
No account, no cloud, no telemetry.

[![CI](https://github.com/mihajlopopara/keyharbor/actions/workflows/ci.yml/badge.svg)](https://github.com/mihajlopopara/keyharbor/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/mihajlopopara/keyharbor?label=release&color=7c3aed)](https://github.com/mihajlopopara/keyharbor/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-7c3aed)](LICENSE)
![Platforms](https://img.shields.io/badge/platforms-macOS%20%C2%B7%20Windows%20%C2%B7%20Linux-555)
![Status: beta](https://img.shields.io/badge/status-beta-f59e0b)

[**Website**](https://mihajlopopara.github.io/keyharbor/) ·
[**Download**](https://github.com/mihajlopopara/keyharbor/releases/latest) ·
[Changelog](CHANGELOG.md) ·
[Report a bug](https://github.com/mihajlopopara/keyharbor/issues/new?template=bug_report.yml) ·
[Contributing](CONTRIBUTING.md)

</div>

---

## Why KeyHarbor

- **Not only Redis.** Redis (standalone, Cluster, Sentinel), Valkey and Dragonfly over RESP, Upstash over its REST API, and Memcached over its meta protocol. Each connection shows only what its store can do.
- **A key browser that keeps up.** Keys grouped into folders by namespace or by Cluster hash tag, editors for every core type, a live TTL countdown, and bulk delete / TTL changes with an exact preview.
- **A real console.** Every console tab has its own session, so `MULTI`, `WATCH` and `SELECT` behave. Completion and syntax help come from the server's own command catalog, including whether your ACL user may run each command.
- **Snapshots.** Save a database, a folder or a search result to a file, compare it with any connection, restore all or some keys, and undo bulk changes.
- **Safe on production.** A red banner and a confirmation for every write, read-only connections enforced in the backend, and edits that never overwrite a value someone else just changed.
- **Private and open.** Talks directly to your server. Passwords live in the OS credential store. MIT licensed.

## Supported stores

| | Redis | Valkey · Dragonfly | Upstash | Memcached 1.6+ |
|---|:-:|:-:|:-:|:-:|
| Connects over | RESP: standalone, Cluster, Sentinel; TLS/mTLS, SSH tunnel | RESP: TCP, TLS/mTLS, SSH tunnel | REST API (HTTPS + token) | Meta protocol over TCP |
| Key browser and editors | ✓ all types | ✓ all types | ✓ all types | ✓ strings with expiry |
| Safe concurrent edits | ✓ | ✓ | ✓ | ✓ (CAS tokens) |
| Lua scripts | ✓ | ✓ | ✓ | — |
| Console with its own session | ✓ | ✓ | — | — |
| Pub/Sub | ✓ | ✓ | — | — |
| Bulk actions and snapshots | ✓ | ✓ | — | — |
| Topology and command catalog | ✓ | ✓ | — | — |

## Install

Download the installer for your system from the **[website](https://mihajlopopara.github.io/keyharbor/)** or from **[Releases](https://github.com/mihajlopopara/keyharbor/releases/latest)**.

| Platform | File |
|---|---|
| macOS, Apple Silicon | `KeyHarbor_*_aarch64.dmg` |
| macOS, Intel | `KeyHarbor_*_x64.dmg` |
| Windows 10/11 x64 | `KeyHarbor_*_x64-setup.exe` or `.msi` |
| Debian / Ubuntu x64 | `KeyHarbor_*_amd64.deb` |
| Fedora / RHEL x64 | `KeyHarbor-*.x86_64.rpm` |
| Any Linux x64 | `KeyHarbor_*_amd64.AppImage` |

Every release has `SHA256SUMS-<platform>.txt` checksum files.

> [!NOTE]
> KeyHarbor is in **beta** and the builds are **not code-signed yet**.
> - **macOS:** open the app once and click *Done*, then *System Settings → Privacy & Security → Open Anyway*.
> - **Windows:** when SmartScreen appears, click *More info → Run anyway*.

## Getting started

1. Click **+** in the sidebar and pick the kind of store: *Redis-compatible*, *Upstash REST* or *Memcached*. The form shows only the settings that store uses (Upstash: REST host + token; Memcached: host + port).
2. For Redis-compatible stores, choose the topology (*Standalone*, *Cluster* or *Sentinel*), and optionally TLS or an SSH tunnel. *Test* checks each step of the connection.
3. Set the environment. **Production** connections get a red banner and confirm every write.
4. Save with ⌘S / Ctrl+S and connect.

<details>
<summary><b>Connections and the sidebar</b></summary>

- Group connections into folders: type a group name, or drag a connection onto a folder. Folders and connections can be reordered by dragging.
- Group the sidebar by folder, tag or environment; give each connection a color.
- SSH: switch the form to *SSH*. The first connection shows the server's fingerprint for you to confirm.
- Connection URIs (*Use* in the form) understand `redis://`, `rediss://`, `valkey://` and Unix sockets.
</details>

<details>
<summary><b>Cluster and Sentinel</b></summary>

- **Cluster:** set Topology to *Cluster* and give one or more seed nodes. Keys are routed by hash slot, and redirects and failovers are followed. In the console, choose a node, *All primaries* or *All nodes* for keyless commands (results per node), or pin the console to a node for `MULTI`/`EXEC`. If the cluster announces internal addresses (Docker, Kubernetes), add an address map such as `172.18.0.5:6379 -> 127.0.0.1:7001`.
- **Sentinel:** set Topology to *Sentinel*, list the sentinels and the master name. KeyHarbor follows failovers automatically and checks writes with the Sentinels first, so nothing is written to an old master. The Topology tab shows master, replicas and sentinels and can start a failover.
</details>

<details>
<summary><b>Snapshots and undo</b></summary>

- ⌘⇧S / Ctrl+Shift+S saves the whole database, a folder or the keys matching the search to a file on this computer.
- Compare a snapshot with any open connection: identical, changed, only in the snapshot or only live, down to single elements.
- Restore all or some keys, with an exact preview first: missing keys only, overwrite, or mirror.
- Export as `.khsnap`, as RESP for `redis-cli --pipe`, or as NDJSON; import snapshot files.
- Bulk Delete / Set TTL / Remove TTL, key deletes and overwriting restores save an undo copy first; the toast after the change has **Undo**. Limits for undo copies are in Settings (gear, top right).
</details>

<details>
<summary><b>Monitor</b></summary>

- **Overview** (⌘9 / Ctrl+9 on Redis-compatible servers): commands per second, memory, clients, hit rate, network, CPU, keys, expired and evicted keys, with their recent history. A cluster shows the sum of its primaries.
- **Slow log**, **Clients** and **Commands** (which commands take the server's time) load when opened and on Refresh.
- **Live** shows every command the server runs, from every client, and ranks the busiest commands, key prefixes and clients. It uses `MONITOR`, which slows the server down: it asks first on production, is off for read-only connections, and stops when you leave the view. It is not available over TLS through an SSH tunnel or with a custom TLS server name.
</details>

<details>
<summary><b>Console and Lua</b></summary>

- Commands are uppercased as you type (keys and values are never changed); wildcards like `KEYS user:*` work.
- Each console has its own connection, so `SELECT`, `MULTI`/`EXEC` and `WATCH` affect only that tab.
- The Lua tab runs `EVAL`, `EVAL_RO` and `EVALSHA`, and keeps a library of saved scripts.
</details>

### Keyboard shortcuts

On Windows and Linux use Ctrl instead of ⌘.

| Shortcut | Action |
|---|---|
| ⌘T | New tab: pick a connection to open |
| ⌘1 – ⌘9 | Switch view: Keys · Console · Lua · Pub/Sub · Log · Topology · Commands · Snapshots · Monitor |
| ⌘Enter | Run the console line or Lua script |
| ⌘S | Save the connection form |
| ⌘⇧S | Take a snapshot |
| ⌘⇧D | Open the database selector |

Views a store does not support are left out, and the numbers follow the views that are shown.

## Known limitations

- Cluster and Sentinel cannot be used through an SSH tunnel yet. Sharded Pub/Sub and a guided reshard planner are not built (the console covers the commands).
- `MONITOR`, stream consumer groups / live tail, dashboard metrics and admin screens are not built yet (the console can run the commands).
- Read-only mode allows only commands in the built-in verified read table, plus keyed module commands the server marks as read-only.
- Shared connections reconnect lazily on the next request; suspend/resume handling is open. Pub/Sub reconnects automatically.
- Strings larger than 1 MiB are shown truncated and read-only.
- ssh-agent on Windows is not supported yet (use a key file).
- **Upstash:** no consoles, Pub/Sub, bulk actions or snapshots (the REST API has no persistent connection); command arguments must be text.
- **Memcached:** no authentication (SASL) or TLS; listings come from the LRU crawler and can miss keys that change while listing; no raw command console.
- Builds are not code-signed yet.

## Architecture

KeyHarbor is a [Tauri 2](https://tauri.app) app: a Rust core (Tokio) and a Vue 3 + TypeScript UI. The core is clean/hexagonal: the domain and application layers know nothing about any particular store, and each store is an adapter behind ports.

```
src-tauri   desktop shell, IPC, composition root: registers one driver per kind of store
   │
kh-app      App facade · ports (StoreDriver, StoreSession + optional capability ports)
   │        Profiles · SnapshotCatalog · SnapshotLibrary · activity log · persistence ports
kh-domain   profiles · KeyCommand · Capabilities · errors · .khsnap format
   ▲ implemented by
kh-resp (Redis/Valkey/Dragonfly) · kh-upstash · kh-memcached · kh-storage (SQLite, keychain)
```

- **Ports.** Every session offers key browsing and key commands. Raw commands, consoles, Pub/Sub, topology, the command catalog, bulk actions and snapshots are optional ports; a missing port means the store lacks the feature, and the session's `Capabilities` tell the UI to leave it out.
- **Key commands (Command pattern).** The key editor sends intent (`KeyCommand`: create, rename, expire, replace an element if it still holds what was loaded, …), never store syntax. Each adapter translates it: Lua compare-and-set on Redis, CAS tokens on Memcached.
- **RESP over any transport.** Key browsing and key commands for RESP stores run over a `RespPipe`, so Upstash reuses the Redis logic over HTTP.
- **Contract tests.** `crates/resp/tests/contract.rs` runs one scenario (every value type, pattern listing, compare-and-set edits, expiry, rename, delete, and a snapshot round trip where supported) against every store in the fixtures, through the same `App`.

<details>
<summary><b>Repository layout</b></summary>

| Path | What |
|---|---|
| `crates/domain` (`kh-domain`) | Domain model shared by everything: connection profiles, keys and values, key commands, errors, the snapshot format. No I/O to stores. |
| `crates/app` (`kh-app`) | Application layer: the ports a store adapter implements, the `App` facade that routes every request, the activity log and the snapshot file library. |
| `crates/resp` (`kh-resp`) | Adapter for Redis and RESP-compatible stores: connections, Cluster/Sentinel routing, typed RESP replies, command catalog, slot math, diagnostics, key commands, snapshot capture/compare/restore. |
| `crates/transport` (`kh-transport`) | Transports shared by TCP adapters: SSH tunnels with host key checks. |
| `crates/upstash` (`kh-upstash`) | Adapter for Upstash's REST API: RESP commands as JSON over HTTPS, reusing `kh-resp`'s key logic through its `RespPipe` port. |
| `crates/memcached` (`kh-memcached`) | Adapter for Memcached over its meta protocol: string values with expiry, compare-and-set edits with CAS tokens, keys listed by the LRU crawler. |
| `crates/storage` (`kh-storage`) | SQLite (profiles, settings) with versioned migrations; OS credential store with a session-only fallback. |
| `src-tauri` | Desktop shell: IPC commands, window ownership checks, capabilities/CSP. |
| `src` | Vue 3 frontend. `src/lib/bindings` is generated from Rust (ts-rs); do not edit. |
| `site` | The website on GitHub Pages. |
| `docker/`, `docker-compose.yml` | Toolchain image and test fixtures: Redis 8.2, ACL 7.4, 6.2, TLS/mTLS 8.2, an OpenSSH bastion, a 3+3 Cluster, a Sentinel setup (primary, replica, 3 sentinels), Valkey 8.1, Dragonfly 2.1, an Upstash-compatible REST server and Memcached 1.6. |
</details>

### Adding a store

1. Implement `StoreDriver` and `StoreSession` (`crates/app/src/ports.rs`) in a new crate; return `None` for the optional ports your store does not have.
2. Add a `StoreKind` and register the driver in `src-tauri`.
3. Add a fixture to `docker-compose.yml` and an entry in the contract test.

## Development

Everything builds and runs in Docker: no local Rust or Node needed. Requirements: Docker with Compose v2.

```bash
docker compose build dev                                   # once
scripts/dev.sh pnpm install --frozen-lockfile
scripts/dev.sh cargo test --workspace                      # unit + integration tests against the fixtures
scripts/dev.sh cargo test -p kh-resp --test contract       # the same scenario on every store
scripts/dev.sh pnpm test                                   # Vitest
scripts/dev.sh pnpm typecheck
scripts/dev.sh pnpm tauri build --bundles deb,appimage,rpm # Linux packages
```

`scripts/dev.sh` starts the fixtures and generates throwaway TLS test certificates (`docker/tls/`, git-ignored) on first use. Build output lives in the `kh-target` Docker volume (`/cache/target` inside the container); copy bundles out with
`docker compose run --rm dev bash -c 'cp -r /cache/target/release/bundle /work/dist-bundles'`.
Destructive tests only ever run against these local fixtures.

<details>
<summary><b>UI end-to-end tests</b></summary>

These drive the real Linux window inside the container and save screenshots:

```bash
scripts/dev.sh scripts/smoke-linux.sh /cache/target/release/keyharbor   # headless launch check
scripts/dev.sh scripts/ui-e2e-linux.sh /cache/target/release/keyharbor redis-standalone /work/.e2e-out redis-ssh
scripts/dev.sh scripts/ui-e2e-sidebar.sh /cache/target/release/keyharbor /work/.e2e-sidebar
scripts/dev.sh scripts/ui-e2e-snapshots.sh /cache/target/release/keyharbor redis-standalone /work/.e2e-snap
```
</details>

<details>
<summary><b>macOS and Windows packages</b></summary>

A Linux container cannot produce `.app`/`.dmg` or Windows installers. CI (`.github/workflows/ci.yml`) builds them on native runners: Linux x64 (deb, AppImage, rpm), macOS arm64 and x64 (app, dmg), Windows x64 (NSIS, MSI). Artifacts are **unsigned** until signing credentials are configured, and are labelled `-unsigned`.

For a native dev loop on macOS (optional): install Rust 1.95 with rustup, then `pnpm install && pnpm tauri dev`.
</details>

<details>
<summary><b>Regenerating TypeScript types</b></summary>

```bash
scripts/dev.sh cargo test --workspace export_bindings
```

CI fails if `src/lib/bindings` differs from what Rust generates.
</details>

<details>
<summary><b>Publishing a release</b></summary>

User-visible changes collect under `## [Unreleased]` in [CHANGELOG.md](CHANGELOG.md) as they land.

```bash
scripts/bump-version.sh 0.6.0          # package.json, tauri.conf.json, Cargo.toml, Cargo.lock; Unreleased -> [0.6.0]
git commit -am "Release 0.6.0" && git push
git tag v0.6.0 && git push origin v0.6.0
```

The tag runs the full CI (tests and all bundles) and then publishes a GitHub Release with every installer and checksum file. Its notes are the version's CHANGELOG section plus the download table (`scripts/release-notes.sh 0.6.0` prints them; CI stops at the start if the section is missing). Editing an older version's section and pushing to `main` updates that release's notes too (`.github/workflows/release-notes.yml`). A tag with a suffix (`v0.6.0-beta.1`) is published as a pre-release. The release job refuses to publish if the tag and the app version differ (`scripts/check-version.sh`). The website reads the newest release from the GitHub API, so it needs no redeploy.
</details>

## Contributing

Issues and pull requests are welcome; [CONTRIBUTING.md](CONTRIBUTING.md) explains the setup and where things live. CI runs the whole test suite against real servers on every push. Please report security issues privately, as described in [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE) © 2026 Mihajlo Popara. Use it, fork it, change it, ship your own build.
