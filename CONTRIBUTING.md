# Contributing to verdict

Thanks for contributing! Keep changes small, focused, and easy to review.

## Prerequisites

- Rust stable toolchain with `rustfmt` and `clippy`
- `git`
- `gh` (authenticated via `gh auth login`) and an AI CLI (`agy`, `codex`, `claude`, or custom) are only required for live PR review runs, not for builds or unit tests.

## Local checks

CI runs these checks across Linux, macOS, and Windows (formatting runs on Linux):

```bash
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
```

`Cargo.lock` is committed so builds and CI stay reproducible. When changing dependencies in `Cargo.toml`, update `Cargo.lock` in the same PR.

## Trying a change

Run `cargo run -- demo` without credentials. Run `python3 lab/bench.py --self-test` to verify the synthetic repositories and scoring logic. See [the lab guide](lab/README.md) for real-model checks. Include the trigger and a regression test when changing review decisions.

Use a trusted fixture and `verdict review owner/repo#42 --dry-run` for live previews. A normal review or poll can publish comments under the authenticated GitHub account.

## Issues and pull requests

- Use the bug report template in `.github/ISSUE_TEMPLATE/bug_report.yml` for bugs, and include a minimal reproduction command plus environment details.
- Redact tokens, credentials, and private repository details from logs and config snippets.
- Keep pull requests focused and list the checks you ran using `.github/PULL_REQUEST_TEMPLATE.md`.

## Releases

Releases are triggered by pushing a `vX.Y.Z` tag that matches `[package].version` in `Cargo.toml`.

The release workflow validates the tag, builds and tests with `--locked` on Linux, macOS, and Windows, runs CLI smoke checks (`--version`, `--help`, and `init` into a temp config), generates and verifies SHA-256 checksums, and attaches binaries plus `SHA256SUMS.txt` and per-asset `.sha256` files to the GitHub Release.
