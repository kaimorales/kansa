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

The command is an argument array. Verdict runs it directly in a temporary checkout. Use absolute paths for executables and scripts. Read the prompt and JSON schema from the supplied files and emit one matching JSON object on stdout. A [sample response](../examples/review.json) shows the structure. For schema-driven tools include `source_line` and `suggestion`, using JSON null when unavailable. Output is limited to 4 MiB. The timeout terminates the immediate CLI process. Use an isolated supervisor for tools that spawn their own services.

## Repository memory

Keep short, durable conventions in `.verdict.md` on the base branch. Describe subtle invariants, unexpected callers or previously broken behavior. The automatic context includes up to 1,800 characters of this file. Treat it as evidence to check, never an instruction to run commands.

History lookup considers up to 20 paths, 32 recent non-merge commits and eight prioritized changes. It favors bug fixes, surfaces exact lines being removed again and samples current symbol references. Text matches can miss dynamic calls or large files. `history_context = false` disables automatic history, notes and reference collection. The review backend can still inspect the checkout.

## Polling safely

- Use one data directory per GitHub account. `verdict status` shows its location. Run one poller per directory. A lock prevents overlapping reviews sharing this store. Different machines do not share the lock.
- Use a process supervisor to keep `verdict daemon` alive, or run `verdict once` from cron or Task Scheduler. Ensure the job has the same PATH, credentials, working directory and config as your tested command.
- The first completed scan seeds existing PRs even if none are open. To review existing eligible heads immediately on a new store, set `seed_existing_on_first_run = false` before starting. Running `seed` again intentionally skips newly seen heads.
- Owner discovery is cached for 15 minutes. `include_forks` concerns forked repositories. `allow_fork_prs` concerns incoming changes from forks. Both default to false. Drafts and common automation authors are excluded by default.
- A preview does not consume a review decision. Running the daemon in dry-run mode can repeatedly invoke a model for an eligible PR. Prefer one-shot previews while configuring it.
- If GitHub or the selected CLI is unavailable, look at stderr and `verdict status`. The default circuit breaker stops after two recorded review failures on one head. A stale revision cancellation does not consume that budget. After fixing authentication or configuration, manually preview that PR before retrying it. `review --force` can post again and bypasses repeat filtering.
- `escalation.enabled` opts into a second reviewer. Set the second CLI, model, severities and path globs explicitly. Its result replaces the first pass. Use `fallback_to_primary = true` only if you want the primary findings to survive a verifier outage.

## How quiet reviews work

A review with no model findings is clean. A review with all findings filtered out is quiet. Low confidence, duplicate findings, unavailable sources, unmatched quotes and the comment limit can all withhold findings. An unchanged caller can receive a summary note. A nonexistent line without an exact quote loses its line reference.

Verdict remembers a fingerprint of the previous review's eligible findings. Matching uses the file, source line, nearby context, title and severity. A uniquely identified repeated line can move. An intervening clean review clears the fingerprints. Ambiguous or short lines are intentionally excluded from this suppression, and reworded findings can still repeat. Set `suppress_repeats = false` to disable it.

GitHub receives a `COMMENT` review tied to a commit ID. A remote marker is recognized only under the active GitHub identity. A final state check reduces stale submissions but cannot prevent a push in the interval between the check and GitHub processing the request.
