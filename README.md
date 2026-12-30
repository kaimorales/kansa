<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/brand/wordmark-dark.svg">
    <img src="docs/brand/wordmark-light.svg" width="226" height="64" alt="Kansa">
  </picture>
</h1>

[![CI](https://github.com/kaimorales/kansa/actions/workflows/ci.yml/badge.svg)](https://github.com/kaimorales/kansa/actions/workflows/ci.yml)
[![MIT](https://img.shields.io/badge/license-MIT-222e29)](LICENSE)
[Review lab](lab/README.md) · [Configuration](config.example.toml) · [Contributing](CONTRIBUTING.md)

Leave Kansa running to watch your GitHub repos. It uses your AI CLI to review new pull requests and follow-up pushes, then posts findings on the PR. You can also check a branch locally before you push.

Kansa looks up callers and tests, then checks Git history for earlier fixes the patch might undo.

You choose the checkout and reviewer. Kansa works with Codex, Claude Code, Antigravity or a custom command. Your provider may receive code and charge for usage.

## How an empty queue crashes a worker

Suppose you change `take()` to return `None` when the queue is empty.

```diff
 def take(pending):
-    return pending.pop(0)
+    return pending.pop(0) if pending else None
```

In another file, a worker catches `IndexError` to decide when to go idle. Since an empty queue no longer raises that exception, the worker calls `job.run()` on `None`. You'd miss that call if you read only the diff.

We [recreated this regression](examples/worker.sh) and ran a local 12B model through Kansa. The model caught the crash but cited the wrong line, so Kansa kept the explanation in the summary and left out the invalid citation.

## Try it

Install stable Rust and Git. The offline demo runs without an account or API key and shows why Kansa suggested one fix but withheld another finding for low confidence.

```sh
cargo install --git https://github.com/kaimorales/kansa --locked
kansa demo
```

From a source checkout, use `cargo install --path . --locked` instead. Upgrading from Verdict? [Keep your existing review history](docs/operations.md#upgrade-from-verdict) before starting `kansa watch`.

To inspect history and references without running a model, try a tracked file from your repository root.

```sh
kansa context src/worker.py
```

### Review a branch

Sign in to the CLI you plan to use. The example uses Codex on a feature branch. Replace `owner/project` with your repository.

```sh
kansa init --repo owner/project --backend codex
kansa check --base main --explain
kansa check --base main
```

The `--explain` step shows what Kansa will send and how many model calls it can make. Check the [generated model settings](docs/operations.md#first-run) against your account before running the final command.

`check` reviews commits since the merge base in a separate temporary checkout. It leaves out uncommitted work and makes no GitHub requests, though your model may use its own network service.

For CI, fetch the base and full history first, then run `kansa check --base origin/main --json --fail-on high`. Check that you received a JSON report before interpreting exit code 2, since invalid command syntax can also return 2.

| Exit code | Meaning |
| --- | --- |
| 0 | No eligible finding met the threshold. |
| 1 | The command failed at runtime. |
| 2 with a report | At least one eligible finding met the threshold. |

### How many calls a review takes

The Codex preset asks Astra to review the change once. If it returns no findings, Sol checks for a missed regression. Other backends can use `--mode standard` with an optional `judge_model`. See [review budgets](docs/operations.md#review-budgets) for Verified, Deep and custom routing.

In a [local test on 25 pull requests](docs/benchmark.md#original-run), Kansa found 79 of 167 labeled issues and stock Codex found 74. Median review time was 118 seconds for Kansa and 93 seconds for stock Codex. [Replaying the saved reviews](docs/benchmark.md#replaying-the-citation-fix) after a citation fix recovered one more P2 finding, bringing the estimated count to 80.

### Give your coding agent a second review

Use the [Kansa Review skill](skills/kansa-review/SKILL.md) to check exactly what you staged with `--base HEAD --staged`, or all tracked edits with `--base HEAD --worktree`. The helper runs in a private checkout and leaves your index alone.

You'll need Python 3.9+ and Git 2.31+. Once you've set up the CLI, install the skill in Codex from the Kansa source checkout.

```sh
skills_dir="${CODEX_HOME:-$HOME/.codex}/skills"
mkdir -p "$skills_dir"
ln -s "$PWD/skills/kansa-review" "$skills_dir/kansa-review"
```

In a new session, open the project you want to review and try this prompt.

> Use $kansa-review against main, including my working changes. Verify each finding against its callers and report the regressions. Leave my files alone.

If you want the agent to fix a bug, authorize edits and ask for a regression test. The helper allows three attempts per session. It rejects repeated trees and discards results if the snapshot changes during review.

Include new untracked files individually with `--include`. Your configured model provider may receive repository content.

### Turn on automatic reviews

Install [GitHub CLI](https://cli.github.com/) and sign in. Use the dry run to preview a trusted PR before starting automatic reviews.

```sh
gh auth login
kansa doctor
kansa review owner/project#42 --dry-run
kansa watch
```

**`kansa watch` posts comments automatically under your active `gh` identity.** For a preview across polling cycles, set `reviewer.dry_run = true` in the generated config before starting it.

Leave the command running while you want reviews. The first successful scan marks eligible open PR heads as seen. Kansa reviews new PRs and subsequent pushes. Its GitHub reviews are non-blocking and never approve, request changes or merge a PR.

Use `kansa init --owner your-org --backend claude` for every eligible repository under an owner. This includes newly discovered repositories. Scope automatic reviews with `github.only_repos` and `github.exclude_repos`. Manual `review` accepts an explicit target outside that scope.

## What happens on a push

1. Kansa fetches the PR ref and base branch into a cached bare repository. It checks the expected head before creating a detached worktree.
2. It finds earlier changes to the same files, including lines the patch removes. The reviewer sees related paths, toolchain references in manifests and CI, and current source references such as subclass overrides. Kansa [pairs changed functions with their callers](docs/operations.md#checking-a-cross-file-contract) and includes any [repository conventions](.kansa.md) from the base revision.
3. Kansa asks the reviewer to explain which caller breaks, what triggers the failure and how to fix it. You can route severe findings or selected paths to a second model. By default, Kansa withholds the review if that pass fails.
4. Kansa checks source quotes against Git objects. It moves a misplaced quote only if there's one match and puts verified findings outside the diff in the summary. It filters duplicates, repeated findings and low-confidence reports before applying the comment limit.
5. Before posting, Kansa rechecks both revisions and the PR state. It records the delivery in SQLite and submits the review against that head. If the connection drops, [reconcile the receipt](docs/operations.md#recover-a-pending-review) before sending another review for that commit. A clean review normally stays silent.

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
| `kansa once` / `kansa watch` | Check once or watch for new pull requests and pushes |
| `kansa status [--pending]` | Inspect counts, recent decisions and unresolved deliveries |
| `kansa resolve owner/repo#42 --sha FULL_SHA` | Check GitHub for a pending review without sending another |

All commands accept `--config PATH`. See the [operator guide](docs/operations.md) for custom commands, troubleshooting and unattended use.

## Trust and limits

- Review trusted code in a dedicated environment. A worktree keeps PR files separate from your checkout, but the backend can still access anything its account and tools allow. Treat PR text as untrusted and keep credentials and private files out of reach. Kansa skips PRs from external forks by default.
- Your provider may receive source, commit subjects and repository notes. Its pricing, policies, authentication requirements and rate limits apply.
- The model estimates its own confidence. Kansa checks where a quote appears, but you still need to verify the reported behavior.
- The [review lab](lab/README.md) includes 36 synthetic cases, an optional local MLX example and a [recorded run on the original six cases](lab/gemma-12b.json). Use it to test a backend before trusting it with real PRs.

## Test the worker

Run `cargo test --locked` for unit and CLI tests. To test delivery, the [offline stress suite](lab/SOAK.md) kills a worker mid-submission, delays receipts, simulates rate limits and repeats polls against disposable repositories. To test review quality, use the [review lab](lab/README.md) to check whether a model catches planted bugs and stays quiet on clean changes.

## License

[MIT](LICENSE) © Kai Morales. Download `LICENSES.txt` alongside the GitHub release binary for third-party notices.
