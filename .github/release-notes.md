## What's new in 0.4.1

**Bulk actions on keys**
- Right-click a key folder (or use its ⋯ button), or use the toolbar while searching: **Delete**, **Set TTL** or **Remove TTL** for every matching key.
- A preview first finds every matching key on the server (all primaries on Cluster) and shows the count, types and samples. Only those exact keys are changed: keys created after the preview are never touched, and keys that vanished are reported as already gone.
- Progress bar, **Stop** (finishes the current batch, then halts) and a report of what was done, skipped or failed.
- On production connections you type the number of keys to confirm. Read-only connections can't run bulk changes.

**Key tree**
- Folders and keys now form a real tree: rows start at the left edge, each level is indented with guide lines, and a key's type sits beside its name.

**Live TTLs**
- TTLs count down every second in the key list and in the open key, show **expired** at zero, and the open key is re-read when it expires.

**Sorted-set scores as dates**
- "Score as" **Auto / Number / Date (s) / Date (ms)**: Unix timestamps (seconds or milliseconds) are shown as local dates with "in 5m" / "3h ago". The raw score stays on hover and is what you edit.

**Connection folders**
- New folder button (empty folders are kept), rename, delete empty folders.
- Drag to reorder folders and connections, and to move connections into or out of folders. Connections without a folder sit at the top level.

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
