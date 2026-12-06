## What's new in 0.5.0

**Snapshots**
- Capture a whole database, a key folder, the keys matching a search, or one key into a snapshot file in your library (Snapshots tab, the camera buttons, or ⌘⇧S / Ctrl+Shift+S).
- Browse a snapshot's keys and values without touching the server, rename it, add a note, export it (KeyHarbor file, Redis commands for `redis-cli --pipe`, or NDJSON) and import snapshot files.
- **Compare** a snapshot with a live database: what's identical, changed, only in the snapshot or only live, down to single elements.
- **Restore** with an exact preview first: missing keys only, overwrite, or mirror (also deletes keys that weren't in the snapshot), with control over TTLs. Production restores ask you to type the key count.
- **Undo copies**: before a bulk change, a key delete or a restore, KeyHarbor can save what is about to change, so you can put it back. Limits for how many copies to keep are in Settings.

**More kinds of stores**
- **Valkey** and **Dragonfly** are recognised and tested alongside Redis.
- **Upstash (REST API)**: choose *Upstash REST* as the store in the connection form, enter the REST host and token.
- **Memcached**: choose *Memcached*, enter host and port. Values are strings with an expiry; keys are listed from what the server holds in memory.
- Each connection shows only what its store can do: tabs, value types, bulk actions and snapshot buttons follow the store.

**Sentinel**
- Writes are checked with the Sentinels before they are sent, so nothing is written to an old master during a failover; you're told to try again instead.

**Key editor**
- Edits stay safe against concurrent changes on every store: if a value changed on the server since you loaded it, you are told instead of overwriting it.

## Downloads

| Platform | File |
|---|---|
| macOS, Apple Silicon (M1–M4) | `KeyHarbor_*_aarch64.dmg` |
| macOS, Intel | `KeyHarbor_*_x64.dmg` |
| Windows 10/11 x64 | `KeyHarbor_*_x64-setup.exe` (or `.msi`) |
| Debian / Ubuntu x64 | `KeyHarbor_*_amd64.deb` |
| Fedora / RHEL x64 | `KeyHarbor-*.x86_64.rpm` |
| Any Linux x64 | `KeyHarbor_*_amd64.AppImage` |

Checksums: `SHA256SUMS-<platform>.txt`.

> **These builds are not code-signed yet.**
> - **macOS:** open the app once, click *Done*, then *System Settings → Privacy & Security → Open Anyway*. (If an older build says the app is "damaged": `xattr -dr com.apple.quarantine /Applications/KeyHarbor.app && codesign --force --deep -s - /Applications/KeyHarbor.app`.)
> - **Windows:** SmartScreen → *More info → Run anyway*.

Found a bug or missing something? Open an issue: https://github.com/mihajlopopara/keyharbor/issues
