# Running Verdict

## First run

Start with `verdict init --repo owner/project --backend codex` and inspect the file it writes. The default locations are `~/.config/verdict/config.toml` on Linux, `~/Library/Application Support/verdict/config.toml` on macOS and `%APPDATA%\verdict\config.toml` on Windows. Use `--config` to select another file. Initialization refuses overwrites unless you pass `--force`.

The `codex` and `claude` presets use the configured model of the respective CLI. Set a model name explicitly if needed. The `agy` preset includes an example model. Check access before polling. Run `verdict doctor`, then try an actual `review --dry-run`. A successful version check cannot guarantee model access.

## Configure a backend

Edit the generated [example](../config.example.toml). The following section replaces its reviewer settings.

```toml
[reviewer]
backend = "custom"
model = "my-reviewer"
custom_command = ["/opt/bin/review", "{prompt_file}", "{schema_file}", "{worktree}"]
timeout_secs = 300
min_confidence = 0.8
max_comments = 5
```

The command is an argument array. Verdict runs it directly in a temporary checkout. Use absolute paths for executables and scripts. Read the prompt and JSON schema from the supplied files and emit one matching JSON object on stdout. A [sample response](../examples/review.json) shows the structure. For schema-driven tools include `source_line` and `suggestion`, using JSON null when unavailable. Keep stdout to a single complete response. Logs belong on stderr. Verdict rejects malformed or ambiguous responses, more than 256 findings and stdout above 4 MiB. On timeout or excess output, Verdict terminates the private process group on Unix or the immediate CLI on Windows. Use a supervisor for detached services and Windows descendants.

## Repository memory

Keep short, durable conventions in `.verdict.md` on the base branch. Describe subtle invariants, unexpected callers or previously broken behavior. The automatic context includes up to 1,800 characters of this file. Treat it as evidence to check, never an instruction to run commands.

History lookup considers up to 20 paths, 32 recent non-merge commits and eight prioritized changes. It favors bug fixes, surfaces exact lines being removed again and samples current symbol references. Text matches can miss dynamic calls or large files. `history_context = false` disables automatic history, notes and reference collection. The review backend can still inspect the checkout.

## Polling safely

- Use one data directory per GitHub account. `verdict status` shows its location. Run one poller per directory. A lock prevents overlapping reviews sharing this store. Different machines do not share the lock.
- Use a process supervisor to keep `verdict daemon` alive, or run `verdict once` from cron or Task Scheduler. Ensure the job has the same PATH, credentials, working directory and config as your tested command.
- The first completed scan seeds existing PRs even if none are open. To review existing eligible heads immediately on a new store, set `seed_existing_on_first_run = false` before starting. Running `seed` again intentionally skips newly seen heads.
- Owner discovery is cached for 15 minutes. `include_forks` concerns forked repositories. `allow_fork_prs` concerns incoming changes from forks. Both default to false. Drafts and common automation authors are excluded by default.
- A preview does not consume a review decision. Running the daemon in dry-run mode can repeatedly invoke a model for an eligible PR. Prefer one-shot previews while configuring it.
- If GitHub or the selected CLI is unavailable, look at stderr and `verdict status`. By default, two failed model runs on one head stop automatic inference for that head. GitHub read failures, Git transport failures and stale revisions leave this budget intact. A partial poll or an exhausted budget on an eligible PR makes `once` exit 1. A detected GitHub rate limit stops the scan. The daemon doubles its delay with a minimum of one minute and a maximum of 15 minutes, always respecting longer configured intervals. The first scan without throttling resets the delay. After fixing authentication or configuration, manually preview that PR before retrying it. `review --force` can post again and bypasses repeat filtering.
- `escalation.enabled` opts into a second reviewer. Set the second CLI, model, severities and path globs explicitly. Its result replaces the first pass. Use `fallback_to_primary = true` only if you want the primary findings to survive a verifier outage.

## How quiet reviews work

A review with no model findings is clean. A review with all findings filtered out is quiet. Low confidence, duplicate findings, unavailable sources, unmatched quotes and the comment limit can all withhold findings. An unchanged caller can receive a summary note. A nonexistent line without an exact quote loses its line reference.

Verdict remembers a fingerprint of the previous review's eligible findings. Matching uses the file, source line, nearby context, title and severity. A uniquely identified repeated line can move. An intervening clean review clears the fingerprints. Ambiguous or short lines are intentionally excluded from this suppression, and reworded findings can still repeat. Set `suppress_repeats = false` to disable it.

GitHub receives a `COMMENT` review tied to a commit ID. A remote marker is recognized only under the active GitHub identity. A final state check reduces stale submissions but cannot prevent a push in the interval between the check and GitHub processing the request.

## Recover a pending review

Verdict writes a pending record before the GitHub request. It stores a unique delivery ID and the fingerprints needed to suppress repeats. A successful receipt needs a review ID, the expected commit and the submitted comment state. A timeout, a missing receipt or a crash can leave a pending record even when GitHub accepted the comment.

During normal polling, Verdict checks eligible PRs for the matching account, commit and delivery marker. If the receipt appears, it records the post and restores the fingerprints without running the model again. A missing marker alone never triggers a resend. A later push remains eligible. A late receipt for an older head cannot replace a newer clean decision.

1. Run `verdict status --pending` and copy the full commit ID. Use `--limit 100` to show more rows.
2. Check the active GitHub account and the PR's review history. Allow time for a delayed write to appear.
3. Run `verdict resolve owner/repo#42 --sha FULL_SHA` to recheck a delivery, including a closed, old or out-of-scope PR. This only reads GitHub.
4. **Only if you independently verified GitHub never received the review**, repeat the command with `--confirm-not-sent`. A matching receipt takes precedence. A failed lookup leaves the record pending. Otherwise this releases the attempt for a future poll or manual review. A mistaken release can cause a duplicate.

The recovery command never submits a review. `review --force` cannot bypass an unconfirmed delivery. Once a review is confirmed, a separate forced review can intentionally submit again. Keep the SQLite store on persistent local storage. Independent stores cannot coordinate submissions. Do not downgrade a worker while deliveries are pending.

## Upgrade and rollout

Stop the worker and back up its data directory before upgrading. On first open Verdict adds the delivery table and lookup index to an existing store. Run `verdict doctor` with your existing config. Unknown settings now fail validation, including a misspelled `dry_run`. Omitting `bin` for Claude or Codex selects the matching executable. A configured diff limit of zero disables the policy skip. A separate 64 MiB process limit still applies to diff output.

Start with a single trusted repository and a dry run, then inspect the first real review before broadening the scope. Watch failed polls, unresolved deliveries and the worker's stderr. Run the [offline stress suite](../lab/SOAK.md) after changing the worker or its supervisor.
