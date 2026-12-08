## What and why

<!-- What does this change, and what problem does it solve? Link the issue if there is one. -->

## How it was tested

<!-- Which stores and topologies did you try it on? Which tests did you add or run? -->

## Checklist

- [ ] `scripts/dev.sh cargo test --workspace` and `scripts/dev.sh pnpm test` pass
- [ ] User-visible changes are listed under `## [Unreleased]` in `CHANGELOG.md`
- [ ] Bindings regenerated if Rust types shared with the UI changed (`scripts/dev.sh cargo test --workspace export_bindings`)
