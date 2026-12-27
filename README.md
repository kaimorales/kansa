# verdict

Self-hosted, local-checkout AI pull request reviewer written in Rust — powered by your own AI CLI subscription (`agy`, `codex`, `claude`, or any custom CLI).

Instead of paying per-seat for a diff-only PR review SaaS or exposing webhooks with ngrok, `verdict` runs as a tiny single-binary daemon (~10 MB idle RAM) on any always-on machine (mini PC, VPS, or workstation):

- **Zero webhooks / zero open ports:** Polls GitHub via `gh` across all your configured users and orgs (automatically picking up new repos).
- **Full local checkout:** Maintains bare git mirrors and ephemeral worktrees so the agent can trace callers, inspect types, and verify real blast radius across the whole repo.
- **Zero 422 errors:** Parses unified diff hunks and validates every inline `(path, line)` before posting; out-of-hunk findings (like broken callers in untouched files) fold cleanly into the review summary.
- **SQLite dedupe + circuit breaker:** Tracks `(repo, pr, head_sha)` in SQLite (plus a hidden HTML marker on GitHub) so restarts never double-post, existing open PRs are seeded on first run, and failing PRs stop after 2 attempts.
- **Pluggable CLI backends & 2-tier escalation:** Run a high-headroom model (e.g., `gemini-helium` via `agy`) on every push, and automatically escalate `critical`/`high` findings or sensitive paths (`**/auth/**`, `**/*.sql`) to a flagship model (`gemini-4-neon`, `gpt-6.3-astra`, etc.).

## Prerequisites

1. [GitHub CLI (`gh`)](https://cli.github.com/) installed and authenticated (`gh auth login`).
2. `git` installed.
3. At least one supported AI CLI installed and authenticated:
   - **Antigravity CLI (`agy`)** — `agy -p ... --output-format json --json-schema ...`
   - **OpenAI Codex CLI (`codex`)** — `codex exec ... --output-schema ...`
   - **Claude Code CLI (`claude`)** — `claude -p ... --output-format json --json-schema ...`
   - Or any custom command via `backend = "custom"`.

## Quick Start

```bash
# 1. Create a starter config
verdict init

# 2. Edit the config with your GitHub username/orgs and CLI backend
#    Windows: %APPDATA%\verdict\config.toml
#    macOS:   ~/Library/Application Support/verdict/config.toml
#    Linux:   ~/.config/verdict/config.toml

# 3. Mark currently-open PRs as seen so first run doesn't spam old PRs
verdict seed

# 4. Test on a single PR without posting to GitHub
verdict review owner/repo#42 --dry-run

# 5. Run the always-on poller
verdict daemon
```

## CLI Commands

| Command | Description |
| --- | --- |
| `verdict init` | Write a starter `config.toml` at the default config path |
| `verdict seed` | Record all currently-open PR head SHAs so only new PRs/pushes get reviewed |
| `verdict once` | Run a single poll cycle and exit (great for cron/Task Scheduler) |
| `verdict daemon` | Run continuously on `poll_interval_secs` |
| `verdict review <owner/repo#num>` | Review one specific PR on demand (`--dry-run`, `--force`) |
| `verdict status` | Show recent reviews and counts from SQLite |

## Running 24/7 on Native Windows

Register a per-user Task Scheduler job that launches `verdict.exe daemon` at logon (no WSL or admin required):

```powershell
$action = New-ScheduledTaskAction -Execute "C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe" -Argument "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"C:\Users\$env:USERNAME\verdict\run-daemon.ps1`""
$trigger = New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew
Register-ScheduledTask -TaskName "VerdictPRReviewer" -Action $action -Trigger $trigger -Settings $settings -Force
Start-ScheduledTask -TaskName "VerdictPRReviewer"
```

## Building from Source

```bash
cargo build --release
```

## License

MIT
