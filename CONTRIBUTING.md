# Contributing to KeyHarbor

Thanks for helping! Bug reports, ideas, docs fixes and code are all welcome.

## Reporting bugs and ideas

- **Bugs:** open a [bug report](https://github.com/mihajlopopara/keyharbor/issues/new?template=bug_report.yml). The store, its version and topology, and your OS make most bugs quick to find.
- **Ideas:** open a [feature request](https://github.com/mihajlopopara/keyharbor/issues/new?template=feature_request.yml) and describe the problem you are solving.
- **Security issues:** report them privately; see [SECURITY.md](SECURITY.md).

## Setting up

Everything builds and runs in Docker, so you need only Docker with Compose v2:

```bash
docker compose build dev                       # once
scripts/dev.sh pnpm install --frozen-lockfile
scripts/dev.sh cargo test --workspace          # starts the fixtures (Redis, Valkey, Cluster, Sentinel, …)
scripts/dev.sh pnpm test
```

The [README](README.md#development) lists every command, including Linux packages and the UI end-to-end tests. For a native loop on macOS: install Rust 1.95 with rustup, then `pnpm install && pnpm tauri dev`.

## Where things live

Start with the [Architecture](README.md#architecture) section. In short:

- Store-independent logic goes in `crates/domain` and `crates/app`; they must not know about any particular store.
- Store-specific code goes in its adapter crate (`crates/resp`, `crates/upstash`, `crates/memcached`).
- The UI (`src`) asks the session's capabilities what to show; never check for a store by name.
- `src/lib/bindings` is generated from Rust; regenerate it with `scripts/dev.sh cargo test --workspace export_bindings`.

**Adding a store?** Implement `StoreDriver` and `StoreSession` (`crates/app/src/ports.rs`), add a `StoreKind`, register the driver in `src-tauri`, add a fixture to `docker-compose.yml` and an entry in `crates/resp/tests/contract.rs`. Opening an issue first to talk it through is a good idea.

## Pull requests

- Keep a pull request to one change, and add tests: integration tests run against the real servers in the fixtures.
- Before pushing: `scripts/dev.sh cargo fmt --all`, `scripts/dev.sh cargo clippy --workspace --all-targets -- -D warnings`, `scripts/dev.sh pnpm typecheck`.
- List user-visible changes under `## [Unreleased]` in [CHANGELOG.md](CHANGELOG.md), written for users ("Keys can be …"), not for developers.
- Code, comments, UI text and commit messages are in English. Commit messages say what changed for the user in the first line.
- Destructive tests run only against the local fixtures, never against a real server.

By contributing you agree that your contribution is licensed under the [MIT License](LICENSE).
