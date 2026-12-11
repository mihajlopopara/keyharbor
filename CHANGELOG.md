# Changelog

All notable changes to KeyHarbor. The newest version is at the top.
The section for a version becomes the notes of its GitHub Release (`scripts/release-notes.sh`).

## [Unreleased]

## [0.6.0] - 2026-12-11

### Monitor
- New **Monitor** view for Redis-compatible servers (⌘9 / Ctrl+9): commands per second, memory, clients, hit rate, network, CPU, keys, expired and evicted keys, each with its recent history. On a cluster the numbers are the sum of all primaries.
- **Slow log**, connected **clients**, and **Commands**: which commands take the server's time, with calls, average time and failures.
- **Live**: every command the server runs as it happens, with the busiest commands, key prefixes and clients. It uses `MONITOR`, so it asks first on production, is off for read-only connections, and stops when you leave the view.

### Tabs
- ⌘T / Ctrl+T (or the + next to the tabs) starts a new tab: the connection list opens with the filter focused, and the connection you pick opens in its own tab.

## [0.5.0] - 2026-12-06

### Snapshots
- Capture a whole database, a key folder, the keys matching a search, or one key into a snapshot file in your library (Snapshots tab, the camera buttons, or ⌘⇧S / Ctrl+Shift+S).
- Browse a snapshot's keys and values without touching the server, rename it, add a note, export it (KeyHarbor file, Redis commands for `redis-cli --pipe`, or NDJSON) and import snapshot files.
- **Compare** a snapshot with a live database: what's identical, changed, only in the snapshot or only live, down to single elements.
- **Restore** with an exact preview first: missing keys only, overwrite, or mirror (also deletes keys that weren't in the snapshot), with control over TTLs. Production restores ask you to type the key count.
- **Undo copies**: before a bulk change, a key delete or a restore, KeyHarbor can save what is about to change, so you can put it back. Limits for how many copies to keep are in Settings.

### More kinds of stores
- **Valkey** and **Dragonfly** are recognised and tested alongside Redis.
- A new connection starts by picking the kind of store: *Redis-compatible*, *Upstash REST* or *Memcached*. The form then shows only that store's settings.
- **Upstash (REST API)**: enter the REST host and token.
- **Memcached**: enter host and port. Values are strings with an expiry; keys are listed from what the server holds in memory.
- Each connection shows only what its store can do: tabs, value types, bulk actions and snapshot buttons follow the store.

### Sentinel
- Writes are checked with the Sentinels before they are sent, so nothing is written to an old master during a failover; you're told to try again instead.

### Key editor
- Edits stay safe against concurrent changes on every store: if a value changed on the server since you loaded it, you are told instead of overwriting it.

### Fixes
- Connections can be dragged into and out of sidebar folders on macOS and Windows.

## [0.4.1] - 2026-11-27

### Bulk key actions
- Right-click a key folder (or use the search toolbar) to Delete, Set TTL or Remove TTL for every matching key. A preview lists the exact keys first; only those keys are changed, in batches, with progress, Stop and a report. Keys created after the preview are left alone.
- Works across every primary on Cluster. Production asks you to type the key count; read-only connections refuse.

### Key browser
- TTLs count down live in the key list and the key detail, without extra server calls; the open key is re-read when it expires.
- Sorted sets: show scores as numbers or as dates (Unix seconds or milliseconds), with the raw score on hover.
- The key tree indents from the left edge, with guide lines.

### Sidebar folders
- Create, rename and delete folders, drag to reorder folders and connections, and move connections in and out of folders. Connections without a folder sit at the top level.

## [0.4.0] - 2026-11-27

### Command catalog
- The console now knows the connected server's commands: autocomplete for commands *and subcommands* with a one-line summary, and a help bar showing the syntax of the line you're on (e.g. `SET key value [NX | XX] [GET] [EX seconds | …]`), whether it reads or writes, and deprecation notes.
- New **Commands** tab (⌘7 / Ctrl+7): every command of the server with its syntax, arguments, history, flags, key positions and ACL categories, searchable and filterable. "Copy coverage matrix" exports it as Markdown.
- Every command shows whether **you** may run it on this server: *supported*, *forbidden* (your ACL user may not), *unsupported* (not on this server or version) or *unknown*. Rules are read from your own ACL user; commands the server refuses are marked forbidden as you go.
- The catalog is cached per connection and server version, so it loads instantly next time.
- Read-only connections now allow module commands the server marks as read-only, if they take keys (e.g. `VCARD`, `JSON.GET`).
- Redis 6.x: flags, key positions and categories are shown, but no syntax help (those servers have no `COMMAND DOCS`).

### Key browser
- Keys are shown as collapsible **folders** by namespace (`user:1:profile` → user › 1 › profile), with a configurable separator and key counts per folder. Folders open while you search.
- **Hash-tag groups** for Redis Cluster: keys sharing a `{tag}` are grouped, with their slot.
- The flat list is still one click away.

### Connections
- Group the sidebar by **folder, tag or environment**. A connection with several tags appears under each of them.

## [0.3.1] - 2026-11-26

### Database selector
- Each database shows its key count, a usage bar, the number of expiring keys and the average TTL; empty databases are dimmed.
- Type a number and press Enter to jump to that database; ⌘⇧D / Ctrl+Shift+D opens the selector.
- Works with servers that hide `INFO`, have a single database or more than 64, and with Cluster (database 0 only).

### New look
- A new violet KeyHarbor logo and accent color.

## [0.3.0] - 2026-11-26

### Redis Cluster
- Connect through one or more seed nodes. Commands are routed by key, `MOVED`/`ASK` redirects and failovers are followed.
- Cross-slot commands are refused before they are sent (nothing is split silently).
- Keyless commands can target one node, all primaries or all nodes, with results per node; pin the console to a node for `MULTI`/`EXEC` and blocking commands.
- The key browser scans every primary and shows each key's node.
- Optional reads from replicas, and an address map for clusters that announce internal addresses (Docker, Kubernetes).

### Redis Sentinel
- The master is discovered from several sentinels (with their own credentials) and checked with `ROLE`.
- Failovers are followed automatically, Pub/Sub included.

### Topology view (⌘6 / Ctrl+6)
- Cluster nodes, slot coverage and health, with replica promotion; Sentinel master, replicas and sentinels with a confirmed failover; replication info for standalone servers.

### Connection form
- Switch the topology between standalone, Cluster and Sentinel; ⌘S / Ctrl+S saves; *Test* works for every topology.

## [0.2.0] - 2026-11-25

### Key browser
- Browse keys with SCAN: search by text or glob, filter by type, stop or load all; binary key names are shown safely.
- Editors for strings, hashes, lists, sets, sorted sets and streams; create, rename, delete and set TTLs.
- Edits use a compare-and-set, so if someone else changed the value since you loaded it you are told instead of overwriting it.

### Console
- Each console has its own session: `MULTI`/`EXEC`, `WATCH`, `SELECT` and blocking commands behave as expected.
- Editor with autocomplete and live command uppercasing (keys and values are never changed); resizable editor/results split.

### Lua
- `EVAL`, `EVAL_RO`, `SCRIPT LOAD` and `EVALSHA`, with a library of saved scripts.

### Pub/Sub and activity log
- Subscribe to channels and patterns, publish, keyspace notifications; reconnects automatically and marks the gap.
- Activity log of every command sent, with secrets redacted.

### SSH tunnels
- Password, key with passphrase, or ssh-agent; the server's fingerprint is shown for you to confirm on the first connection. TLS verification is kept through the tunnel.

### New look
- Compact UI: grouped connections with colors, a workspace tinted by connection, a red banner and write confirmations on production, and view shortcuts ⌘1–⌘5 (Ctrl+1–5).

## [0.1.1] - 2026-11-25

### Fixes
- Saving and testing a connection in the profile editor works again (it failed with a `DataCloneError`); the editor layout is tidied up.
- New connections use RESP3 by default.
- macOS: the whole app bundle is signed ad hoc, so macOS no longer reports the app as damaged after download.

## [0.1.0] - 2026-11-25

The first build of KeyHarbor: the foundation of a desktop client for Redis.

### Connections
- Connection profiles with TLS and mTLS (custom CA, SNI), stored in a local database; passwords go to the OS credential store, with a session-only fallback.
- *Test* reports each step of a connection (DNS, TCP, TLS and login, PING) with its timing, so you can see where it fails.
- Profiles can be exported and imported without their secrets.

### Console
- Run commands with exact, binary-safe arguments; replies in RESP2 or RESP3 shown losslessly, with byte views.
- Read-only connections are enforced in the backend, not just the UI.
- Blocking commands run on their own cancellable connection. Commands are never retried silently: a lost reply is reported as "outcome unknown".

### Desktop
- Tauri 2 shell with per-command permissions, a strict content security policy and window ownership checks.
- Installers for macOS (Apple Silicon and Intel), Windows and Linux.

[Unreleased]: https://github.com/mihajlopopara/keyharbor/compare/v0.6.0...HEAD
[0.6.0]: https://github.com/mihajlopopara/keyharbor/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/mihajlopopara/keyharbor/compare/v0.4.1...v0.5.0
[0.4.1]: https://github.com/mihajlopopara/keyharbor/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/mihajlopopara/keyharbor/compare/v0.3.1...v0.4.0
[0.3.1]: https://github.com/mihajlopopara/keyharbor/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/mihajlopopara/keyharbor/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/mihajlopopara/keyharbor/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/mihajlopopara/keyharbor/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/mihajlopopara/keyharbor/releases/tag/v0.1.0
