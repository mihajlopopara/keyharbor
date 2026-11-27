## What's new in 0.4.0

**Command catalog**
- The console now knows the connected server's commands: autocomplete for commands *and subcommands* with a one-line summary, and a help bar showing the syntax of the line you're on (e.g. `SET key value [NX | XX] [GET] [EX seconds | …]`), whether it reads or writes, and deprecation notes.
- New **Commands** tab (⌘7 / Ctrl+7): every command of the server with its syntax, arguments, history, flags, key positions and ACL categories, searchable and filterable. "Copy coverage matrix" exports it as Markdown.
- Every command shows whether **you** may run it on this server: *supported*, *forbidden* (your ACL user may not), *unsupported* (not on this server or version) or *unknown*. Rules are read from your own ACL user; commands the server refuses are marked forbidden as you go.
- The catalog is cached per connection and server version, so it loads instantly next time.
- Read-only connections now allow module commands the server marks as read-only, if they take keys (e.g. `VCARD`, `JSON.GET`).
- Redis 6.x: flags, key positions and categories are shown, but no syntax help (those servers have no `COMMAND DOCS`).

**Key browser**
- Keys are shown as collapsible **folders** by namespace (`user:1:profile` → user › 1 › profile), with a configurable separator and key counts per folder. Folders open while you search.
- **Hash-tag groups** for Redis Cluster: keys sharing a `{tag}` are grouped, with their slot.
- The flat list is still one click away.

**Connections**
- Group the sidebar by **folder, tag or environment**. A connection with several tags appears under each of them.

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

Status, known limitations and what each feature is verified by: see `TASKS.md` and `COVERAGE.md` in the repository.
