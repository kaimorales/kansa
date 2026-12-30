# Contributing to Kansa

Keep each pull request focused on one change. If it affects a review decision, include the trigger and a regression test.

## Prerequisites

- Rust stable toolchain with `rustfmt` and `clippy`
- `git`
- For live PR reviews, sign in with `gh auth login` and configure a reviewer (`agy`, `codex`, `claude` or a custom command). You can build and run unit tests without those tools.

## Local checks

CI runs formatting on Linux. The other checks run on Linux, macOS and Windows.

```bash
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
```

`Cargo.lock` is committed so builds and CI stay reproducible. When changing dependencies in `Cargo.toml`, update `Cargo.lock` in the same PR.

## Trying a change

Try the CLI offline with `cargo run -- demo`. To verify the synthetic repositories and scoring rules, run `python3 lab/bench.py --self-test`. The [lab guide](lab/README.md) covers tests with a real model.

Use a trusted fixture and `kansa review owner/repo#42 --dry-run` for live previews. A normal review or poll can publish comments under the authenticated GitHub account.

## Issues and pull requests

- In the [bug report](.github/ISSUE_TEMPLATE/bug_report.yml), include the shortest command that reproduces the problem and the environment you ran it in.
- Remove credentials and private repository details from logs and config snippets.
- List the checks you ran in the [PR template](.github/PULL_REQUEST_TEMPLATE.md).

## Releases

Pushing a `vX.Y.Z` tag starts the release workflow. The tag must match `[package].version` in `Cargo.toml`.

The workflow validates the tag and runs the build and tests with `--locked` on Linux, macOS and Windows. It checks `--version` and `--help`, then runs `init` with a temporary config.

Before publishing, the workflow generates and verifies SHA-256 checksums. The GitHub release includes the binaries, dependency notices in `LICENSES.txt`, a combined `SHA256SUMS.txt` and individual `.sha256` files.
