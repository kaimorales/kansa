<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/brand/wordmark-dark.svg">
    <img src="docs/brand/wordmark-light.svg" width="226" height="64" alt="Kansa">
  </picture>
</h1>

[![CI](https://github.com/kaimorales/kansa/actions/workflows/ci.yml/badge.svg)](https://github.com/kaimorales/kansa/actions/workflows/ci.yml)
[![MIT](https://img.shields.io/badge/license-MIT-222e29)](LICENSE)
[Review lab](lab/README.md) · [Configuration](config.example.toml) · [Contributing](CONTRIBUTING.md)

**Open-source code review with the AI CLI you already use.** Kansa follows a change into callers, tests and Git history to find regressions outside the diff. Run it on a branch before you push, or let it review GitHub pull requests as they change.

Works with Codex, Claude Code, Antigravity and custom commands. You control the checkout and the reviewer. Your model provider may receive code and charge for usage.

## One line changes. Another file breaks.

A PR makes an empty queue return `None`.

```diff
 def take(pending):
-    return pending.pop(0)
+    return pending.pop(0) if pending else None
```

The worker still catches `IndexError` to go idle. Now it calls `job.run()` on `None`. The worker never appeared in the diff.

We [recreated this regression](examples/worker.sh) and ran a local 12B model through Kansa. It caught the crash and gave the wrong line number. Kansa kept the finding in the summary and omitted the invalid citation. That distinction matters when software comments under your GitHub account.

## Try it

Install stable Rust and Git, then run the offline demo. It shows a sample review, a suggested fix and a finding withheld for low confidence. No account or API key required.

```sh
cargo install --git https://github.com/kaimorales/kansa --locked
kansa demo
```

From a source checkout, use `cargo install --path . --locked` instead. Upgrading from Verdict? [Keep your existing review history](docs/operations.md#upgrade-from-verdict) before enabling the daemon.

To inspect history and references without running a model, try a tracked file from your repository root.

```sh
kansa context src/worker.py
```

### Review a branch

Use your installed Codex, Claude Code or Antigravity CLI. Sign in to your chosen CLI first. Replace `owner/project` with your own repository.

```sh
kansa init --repo owner/project --backend codex
kansa check --base main --explain
kansa check --base main
```

Run these on a feature branch. The preview with `--explain` shows the repository evidence and call budget without invoking a model. Check the [generated model settings](docs/operations.md#first-run) against your account before the last command.

`check` uses the committed changes since the merge base in a separate temporary checkout. Uncommitted work stays out. It makes no GitHub requests. Your configured model may use its own network service.

For a script or CI job, run `kansa check --base origin/main --json --fail-on high`. Fetch the base and full history first. Exit 0 means the threshold was not met, 2 means an eligible finding met it, and 1 indicates a runtime error. Invalid command syntax can also exit 2, so check for a JSON report.

### Start with Standard

The Codex preset runs one review. If the first pass returns no findings, a second model checks for a missed regression. Other backends can use `--mode standard` with an optional `judge_model`. [Review budgets](docs/operations.md#review-budgets) covers Verified, Deep and custom routing.

In a [local test on 25 pull requests](docs/benchmark.md), Standard found 79 of 167 labeled issues and stock Codex found 74. Standard took longer and missed 88 issues. See the [per-PR counts](docs/benchmark.csv) and settings before drawing conclusions.

### Give your coding agent a second review

The [Kansa Review skill](skills/kansa-review/SKILL.md) lets an agent review exactly what you staged with `--base HEAD --staged`, or all tracked edits with `--base HEAD --worktree`. It calls the configured reviewer in a private checkout and leaves your index alone. To install it in Codex, run this from the Kansa source checkout after setting up the CLI.

```sh
skills_dir="${CODEX_HOME:-$HOME/.codex}/skills"
mkdir -p "$skills_dir"
ln -s "$PWD/skills/kansa-review" "$skills_dir/kansa-review"
```

Start a new session in the project you want to review. Try this prompt.

> Use $kansa-review against main, including my working changes. Verify each finding against its callers and report the regressions. Leave my files alone.

For a fix loop, explicitly authorize fixes and ask for a regression test. The helper accepts at most three attempts per session, rejects repeated trees and discards results if the reviewed snapshot changes. New untracked files require an explicit `--include` per file. Use Python 3.9+ and Git 2.31+ with the skill. Your configured model provider may receive repository content.

### Turn on automatic reviews

Install and authenticate [GitHub CLI](https://cli.github.com/). Preview an open PR you trust first.

```sh
gh auth login
kansa doctor
kansa review owner/project#42 --dry-run
kansa daemon
```

**The daemon posts comments automatically.** The first successful scan marks eligible open PR heads as seen. New PRs and subsequent pushes are reviewed. Kansa submits a non-blocking GitHub review using your active `gh` identity. It never approves, requests changes or merges. To preview without posting across polling cycles, set `reviewer.dry_run = true` in the generated config.

Use `kansa init --owner your-org --backend claude` for every eligible repository under an owner. This includes newly discovered repositories. Scope automatic reviews with `github.only_repos` and `github.exclude_repos`. Manual `review` accepts an explicit target outside that scope.

## What happens on a push

1. **Checkout.** Fetch the PR ref and base branch into a cached bare repository. Verify the expected head and create a detached worktree.
2. **Context.** Look for earlier changes to the same files, lines introduced by past commits that this patch removes, related paths, manifest/CI toolchain references, and references (including subclass overrides) in the current source. Pair [changed functions with their callers](docs/operations.md#checking-a-cross-file-contract) so the reviewer can check how a new result is used. Include optional [repository conventions](.kansa.md) from the base revision. These are leads for the reviewer to check.
3. **Review.** Ask for a concrete failure, affected caller and fix. Optionally route severe findings or selected paths to a second model. A failed second pass withholds the review by default.
4. **Verification.** Compare source quotes with Git objects. Move a misplaced quote only when it has a unique match. Route verified findings outside the diff to the summary. Filter low-confidence, duplicate and repeated findings before applying the comment limit.
5. **Publication.** Recheck both revisions and PR state. Save a delivery record in SQLite before submitting against the reviewed head. If the connection drops, [reconcile the receipt](docs/operations.md#recover-a-pending-review) before sending anything else for that commit. A clean review normally stays silent.

## Commands

| Command | Use |
| --- | --- |
| `kansa demo [--json]` | Inspect an offline example and its filtering decisions |
| `kansa init` | Generate a commented configuration and print its location |
| `kansa doctor` | Check configured tools, owner settings, GitHub login and posting mode |
| `kansa context FILE…` | Inspect history and reference matches from the repo root |
| `kansa check --base REF` | Review committed local changes without publishing |
| `kansa review owner/repo#42 --dry-run` | Preview an open GitHub PR |
| `kansa feedback` | Save or inspect local feedback for later reviews |
| `kansa seed` | Mark current eligible heads as seen |
| `kansa once` / `kansa daemon` | Run one poll or stay running |
| `kansa status [--pending]` | Inspect counts, recent decisions and unresolved deliveries |
| `kansa resolve owner/repo#42 --sha FULL_SHA` | Check GitHub for a pending review without sending another |

All commands accept `--config PATH`. See the [operator guide](docs/operations.md) for custom commands, troubleshooting and unattended use.

## Trust and limits

- **Review trusted code in a dedicated environment.** Pull requests contain untrusted text. A worktree isolates files from your normal checkout, but it is not a sandbox. A backend can access what its account and tools permit. Keep credentials and private files out of reach. PRs from external forks are skipped by default.
- Your provider may receive source, commit subjects and repository notes. Provider pricing, policy, authentication and rate limits apply. Review confidence is a model estimate. Source checks establish location, not correctness.
- The [review lab](lab/README.md) includes 36 synthetic cases, an optional local MLX example and a [recorded run on the original six cases](lab/gemma-12b.json). Use it to test a backend before trusting it with real PRs.

## Test the worker

Run `cargo test --locked` for unit and CLI tests. The [offline stress suite](lab/SOAK.md) kills a worker mid-submission, delays receipts, simulates rate limits and runs repeated polls against disposable repositories. The [review lab](lab/README.md) measures whether a configured model finds planted regressions and stays quiet on clean changes. These suites test different failure modes.


## License

[MIT](LICENSE) © Kai Morales. GitHub release binaries ship with a separate `LICENSES.txt` file covering third-party dependencies.
