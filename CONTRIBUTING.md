# Contributing to rbackup

Thank you for helping. Bug reports, documentation fixes and code are all welcome.

- **Bugs and ideas:** [open an issue](https://github.com/arumes31/rbackup/issues/new/choose). For a larger change, please open an issue before you write code.
- **Security problems:** do not open an issue. Follow [SECURITY.md](SECURITY.md).
- **First contribution:** look for the label [good first issue](https://github.com/arumes31/rbackup/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22).
- Everyone follows the [Code of Conduct](CODE_OF_CONDUCT.md).

## Build and test

You need only Docker. The Rust version comes from `rust-toolchain.toml`.

```sh
# unit tests + clippy (in Docker)
docker run --rm -v "$PWD:/src" -w /src rust:1.99.1-alpine sh -c 'apk add musl-dev && cargo clippy --all-targets -- -D warnings && cargo test'
# image + end-to-end test (server, agent, Postgres, MariaDB, SQLite, then the browser tests)
docker build -t rbackup:test . && sh scripts/test-integration.sh   # Git Bash on Windows: MSYS_NO_PATHCONV=1
```

With a local Rust toolchain, `cargo fmt --all`, `cargo clippy --all-targets -- -D warnings` and `cargo test` do the same.

### Web UI

The web UI is plain ES modules in `web/js/` (no build step), embedded into the binary and served at `/js/<name>`.
`web/js/util.js` holds the DOM-free helpers; `tests/ui/unit/` tests them with `node --test` and ESLint
(`eslint.config.mjs`) checks `web/js` (both in CI, job "web UI"):

```sh
cd tests/ui && npm ci && npm run lint && npm run unit
```

`tests/ui/` also holds Playwright tests (grid, wizards, roles, console features); the integration script runs them in the
Playwright Docker image against its test environment.

### Packages, screenshots and README art

- `IMAGE=rbackup:test scripts/packages.sh` builds the `.deb`, `.rpm` and `.apk` packages and installs them in test containers.
- `sh scripts/screenshots.sh` takes the screenshots again from a demo environment with made-up data.
- [`.github/assets/README.md`](.github/assets/README.md) explains the banner, the diagrams and the screenshot tour.
- `scripts/third-party-licenses.sh` updates `THIRD_PARTY_LICENSES.html` after a dependency change.

## Pull requests

- Work on a branch and keep the change small: one topic per pull request.
- Add or extend a test for every change in behaviour.
- Update the README, `docs/` and the `Unreleased` part of [CHANGELOG.md](CHANGELOG.md) when users notice the change.
- Use only made-up host names, addresses and data in tests, docs and screenshots.

CI runs on GitHub-hosted runners: fmt, clippy, tests, cargo-deny, the web UI checks, the agents for macOS, FreeBSD and Windows, the image build, the end-to-end test and Trivy. On `main` it also publishes `ghcr.io/arumes31/rbackup`.

## Where things are

| Path | Content |
|---|---|
| `src/agent/`, `src/server/`, `src/repo.rs` | agent, server and web API, encrypted repository |
| `src/plat.rs` | the calls that differ between Unix and Windows |
| `web/` | web UI |
| `deploy/`, `packaging/` | service files, Windows installer, Kubernetes manifest, package metadata |
| `scripts/` | deployment, integration test, packages, screenshots |
| `docs/` | [how it works](docs/how-it-works.md), [operator guide](docs/operator-guide.md) |
