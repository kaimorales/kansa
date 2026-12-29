![Verdict — Automatic code review with your AI CLI](docs/verdict.png)

[![CI](https://github.com/kaimorales/verdict/actions/workflows/ci.yml/badge.svg)](https://github.com/kaimorales/verdict/actions/workflows/ci.yml)
[![MIT](https://img.shields.io/badge/license-MIT-222e29)](LICENSE)
[Review lab](lab/README.md) · [Configuration](config.example.toml) · [Contributing](CONTRIBUTING.md)

**Verdict reviews GitHub pull requests while you work.** It checks out the proposed commit, looks up earlier fixes and related files, and asks your coding CLI to trace what breaks. You can run it on a laptop, a spare Mac or a server. It needs no inbound port or webhook.

## One line changes. Another file breaks.

A PR makes an empty queue return `None`.

```diff
 def take(pending):
-    return pending.pop(0)
+    return pending.pop(0) if pending else None
```

The worker still catches `IndexError` to go idle. Now it calls `job.run()` on `None`. The worker never appeared in the diff.

We [recreated this regression](examples/worker.sh) and ran a local 12B model through Verdict. It caught the crash and gave the wrong line number. Verdict kept the finding in the summary and omitted the invalid citation. That distinction matters when software comments under your GitHub account.

## Try it

Install stable Rust and Git, then build the CLI. The demo uses a bundled example without contacting GitHub or an AI service.

```sh
cargo install --git https://github.com/kaimorales/verdict --locked
verdict demo
```

From a repository root, see what Verdict can learn about a file without running a model.

```sh
verdict context src/worker.py
```

### Review a branch

Use your installed Codex, Claude Code or Antigravity CLI. Sign in to your chosen CLI first. Replace `owner/project` with your own repository.

```sh
verdict init --repo owner/project --backend codex
verdict check --base main
```

`check` uses the committed changes since the merge base in a separate temporary checkout. Uncommitted work stays out. It makes no GitHub requests. Your configured model may use its own network service.

For a script or CI job, run `verdict check --base origin/main --json --fail-on high`. Fetch the base and full history first. Exit 0 means the threshold was not met, 2 means an eligible finding met it, and 1 indicates a runtime error. Invalid command syntax can also exit 2, so check for a JSON report.

### Pick a review mode

| Mode | Calls per PR | What gets checked |
| --- | ---: | --- |
| `standard` *(alias `fast`)* | 1 *(2 if clean + judge)* | One reviewer follows the change into related code. If `judge_model` is set and pass 1 returns no findings, pass 2 checks for a missed regression. |
| `verified` | 2 | A fresh pass checks every proposed finding against source and looks for a missed regression, even after a clean review. |
| `deep` | 2 | Runs the primary reviewer at `xhigh` effort, then verifies its findings in a second pass. |

```sh
verdict check --mode standard
verdict check --mode verified
verdict check --mode deep --explain
```

`--explain` shows the mode, backend, model, effort and call budget without spending tokens. Remove it to run the review. **Standard makes one call at your configured effort** (plus one optional safety-net pass when `judge_model` is configured and pass 1 finds nothing). **Deep steps the primary pass to `xhigh` effort** before verification. Set `adaptive_effort = true` to automatically step `high` to `xhigh` on large diffs (`>= 10` files or `> 30 KB`).

Set `mode = "verified"` under `[reviewer]` to save a preference, and optionally set `judge_model` / `judge_effort` to split discovery and verification models (e.g., `verdict init --backend codex` starts with `gpt-6.2-astra` `high` + `gpt-6.2-sol` `high` in `standard` mode). Omitting the mode preserves existing settings. See [review budgets](docs/operations.md#review-budgets) for automatic reviews and custom routing.

### Give your coding agent a second review

The [Verdict Review skill](skills/verdict-review/SKILL.md) lets an agent review exactly what you staged with `--base HEAD --staged`, or all tracked edits with `--base HEAD --worktree`. It calls the configured reviewer in a private checkout and leaves your index alone. To install it in Codex, run this from the Verdict source checkout after setting up the CLI.

```sh
skills_dir="${CODEX_HOME:-$HOME/.codex}/skills"
mkdir -p "$skills_dir"
ln -s "$PWD/skills/verdict-review" "$skills_dir/verdict-review"
```

Start a new session in the project you want to review. Try this prompt.

> Use $verdict-review against main, including my working changes. Verify each finding against its callers and report the regressions. Leave my files alone.

For a fix loop, explicitly authorize fixes and ask for a regression test. The helper accepts at most three attempts per session, rejects repeated trees and discards results if the reviewed snapshot changes. New untracked files require an explicit `--include` per file. Use Python 3.9+ and Git 2.31+ with the skill. Your configured model provider may receive repository content.

### Turn on automatic reviews

Install and authenticate [GitHub CLI](https://cli.github.com/). Preview an open PR you trust first.

```sh
gh auth login
verdict doctor
verdict review owner/project#42 --dry-run
verdict daemon
```

**The daemon posts comments automatically.** The first successful scan marks eligible open PR heads as seen. New PRs and subsequent pushes are reviewed. Verdict submits a non-blocking GitHub review using your active `gh` identity. It never approves, requests changes or merges. To preview without posting across polling cycles, set `reviewer.dry_run = true` in the generated config.

Use `verdict init --owner your-org --backend claude` for every eligible repository under an owner. This includes newly discovered repositories. Scope automatic reviews with `github.only_repos` and `github.exclude_repos`. Manual `review` accepts an explicit target outside that scope.

## What happens on a push

1. **Checkout.** Fetch the PR ref and base branch into a cached bare repository. Verify the expected head and create a detached worktree.
2. **Context.** Look for earlier changes to the same files, lines introduced by past commits that this patch removes, related paths, manifest/CI toolchain references, and references (including subclass overrides) in the current source. Pair [changed functions with their callers](docs/operations.md#checking-a-cross-file-contract) so the reviewer can check how a new result is used. Include optional [repository conventions](.verdict.md) from the base revision. These are leads for the reviewer to check.
3. **Review.** Ask for a concrete failure, affected caller and fix. Optionally route severe findings or selected paths to a second model. A failed second pass withholds the review by default.
4. **Verification.** Compare source quotes with Git objects. Move a misplaced quote only when it has a unique match. Route verified findings outside the diff to the summary. Filter low-confidence, duplicate and repeated findings before applying the comment limit.
5. **Publication.** Recheck both revisions and PR state. Save a delivery record in SQLite before submitting against the reviewed head. If the connection drops, [reconcile the receipt](docs/operations.md#recover-a-pending-review) before sending anything else for that commit. A clean review normally stays silent.

## Commands

| Command | Use |
| --- | --- |
| `verdict demo [--json]` | Inspect an offline example and its filtering decisions |
| `verdict init` | Generate a commented configuration and print its location |
| `verdict doctor` | Check configured tools, owner settings, GitHub login and posting mode |
| `verdict context FILE…` | Inspect history and reference matches from the repo root |
| `verdict check --base REF` | Review committed local changes without publishing |
| `verdict review owner/repo#42 --dry-run` | Preview an open GitHub PR |
| `verdict seed` | Mark current eligible heads as seen |
| `verdict once` / `verdict daemon` | Run one poll or stay running |
| `verdict status [--pending]` | Inspect counts, recent decisions and unresolved deliveries |
| `verdict resolve owner/repo#42 --sha FULL_SHA` | Check GitHub for a pending review without sending another |

All commands accept `--config PATH`. See the [operator guide](docs/operations.md) for custom commands, troubleshooting and unattended use.

## Trust and limits

- **Review trusted code in a dedicated environment.** Pull requests contain untrusted text. A worktree isolates files from your normal checkout, but it is not a sandbox. A backend can access what its account and tools permit. Keep credentials and private files out of reach. PRs from external forks are skipped by default.
- Your provider may receive source, commit subjects and repository notes. Provider pricing, policy, authentication and rate limits apply. Review confidence is a model estimate. Source checks establish location, not correctness.
- The [review lab](lab/README.md) includes four reproducible regressions and two clean controls, an optional local MLX example and a [recorded run](lab/gemma-12b.json). Use it to test a backend before trusting it with real PRs.

[MIT license](LICENSE)

## Test the worker

Run `cargo test --locked` for unit and CLI tests. The [offline stress suite](lab/SOAK.md) kills a worker mid-submission, delays receipts, simulates rate limits and runs repeated polls against disposable repositories. The [review lab](lab/README.md) measures whether a configured model finds planted regressions and stays quiet on clean changes. These suites test different failure modes.
