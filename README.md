<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/brand/wordmark-dark.svg">
    <img src="docs/brand/wordmark-light.svg" width="226" height="64" alt="Kansa">
  </picture>
</h1>

[![CI](https://github.com/kaimorales/kansa/actions/workflows/ci.yml/badge.svg)](https://github.com/kaimorales/kansa/actions/workflows/ci.yml)
[![MIT](https://img.shields.io/badge/license-MIT-222e29)](LICENSE)

[Docs](docs/operations.md) · [Benchmark](docs/benchmark.md) · [Configuration](config.example.toml) · [Contributing](#contributing)

Kansa watches your GitHub repositories and reviews new pull requests and follow-up pushes with your AI CLI. You can also review a branch locally before you push.

Kansa checks how a change affects its callers and looks up earlier fixes in Git history. Before posting, it checks the cited lines against the commit it reviewed. You can use Codex, Claude Code, OpenCode, Antigravity or a [custom command](docs/operations.md#configure-a-backend).

**Upgrading from 1.x?** Kansa 2 uses Standard for legacy Deep and Verified reviews. [Check your settings](docs/operations.md#upgrading-from-1x) before restarting automatic reviews.

## Try it

[Download Kansa](https://github.com/kaimorales/kansa/releases/latest) for macOS (Apple silicon), Linux (x86-64) or Windows (x86-64). You can also build it from source with [stable Rust](https://rustup.rs/) and Git.

```sh
cargo install --git https://github.com/kaimorales/kansa --locked
```

Run the offline demo. It needs no account or API key.

```sh
kansa demo
```

The demo reviews a payment retry that could charge a customer twice. It shows which comments Kansa would post and why it would hold one back.

## Review a branch

Sign in to your AI CLI. On a branch with committed changes, replace `owner/project` with your repository and `main` with your base branch. This example uses Codex.

```sh
kansa init --repo owner/project --backend codex
kansa check --base main --explain
```

Inspect the evidence, model settings and call budget. When you're ready to send the change to your provider, run the review.

```sh
kansa check --base main
```

The results appear in your terminal. Your provider may receive code and charge for usage. To include staged or uncommitted edits, use the [Kansa Review skill](docs/operations.md#review-staged-and-uncommitted-changes).

## Watch a repository

Install the [GitHub CLI](https://cli.github.com/), sign in and preview a trusted pull request. Replace `owner/project#42` with the PR you want to review.

```sh
gh auth login
kansa doctor
kansa review owner/project#42 --dry-run
```

The preview runs the model without posting. Kansa reads and publishes reviews through your active GitHub CLI account. No Kansa server handles your credentials, code or reviews. Your AI CLI may send code to its provider.

When you're ready to post reviews, start the watcher.

```sh
kansa watch
```

The first scan records existing PRs. Leave the command running to review new PRs and subsequent pushes. Kansa skips drafts and PRs from forks by default. Reviews are non-blocking.

Use a dedicated environment for repositories you trust. The reviewer runs in a separate checkout and can still access files and tools available to its account. See [automatic reviews](docs/operations.md#polling-safely) for repository filters and preview settings.

## Benchmark

Kansa found **25 of 31 high-priority issues** across 25 pull requests in 11 repositories. Estimated API cost averaged **$1.05 per review**. Our [v1 benchmark](docs/benchmark.md) explains the 86.14% F1 estimate and how to reproduce the scores and costs.

[Run Kansa on Validation Bench](lab/validation-bench.md) with Greptile's Harbor harness. Start with one PR or run the full suite without changing the task images.

## Contributing

[Open a pull request](https://github.com/kaimorales/kansa/compare) for a fix, a test case or a documentation improvement. You don't need to file an issue first.

Keep each PR focused on one change. Explain why it matters and how you tested it.

**AI-assisted contributions are welcome.** Name the tools and models you used, describe what they helped with and tell us what you verified yourself.

See [Contributing to Kansa](CONTRIBUTING.md) for local checks and examples. To report a missed bug or a false positive, [open an issue](https://github.com/kaimorales/kansa/issues/new/choose) with a small, reproducible example.

## License

[MIT](LICENSE) © Kai Morales. See `LICENSES.txt` in each GitHub release for third-party notices.
