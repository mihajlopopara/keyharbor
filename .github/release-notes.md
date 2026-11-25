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
