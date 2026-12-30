# Running Kansa

## First run

Start with `kansa init --repo owner/project --backend codex` and inspect the file it writes. The default locations are `~/.config/kansa/config.toml` on Linux, `~/Library/Application Support/kansa/config.toml` on macOS and `%APPDATA%\kansa\config.toml` on Windows. Use `--config` to select another file. Initialization refuses overwrites unless you pass `--force`.

The `codex` preset configures `gpt-6.2-astra` (`high`) in `standard` mode with `gpt-6.2-sol` (`high`) as an empty-review safety-net judge. The `claude` preset uses the configured default model of Claude Code. The `agy` preset includes an example model. Check access before polling. Run `kansa doctor`, then try an actual `review --dry-run`. A successful version check cannot guarantee model access.

## Configure a backend

The starter config shows the repository scope, backend and posting behavior. Omitted settings use the defaults in the [full reference](../config.example.toml). For a custom command, replace the starter’s `[reviewer]` section with the following.

```toml
[reviewer]
backend = "custom"
model = "my-reviewer"
custom_command = ["/opt/bin/review", "{prompt_file}", "{schema_file}", "{worktree}"]
timeout_secs = 300
min_confidence = 0.8
max_comments = 5
```

The command is an argument array. Kansa runs it directly in a temporary checkout. Use absolute paths for executables and scripts. Read the prompt and JSON schema from the supplied files and emit one matching JSON object on stdout. A [sample response](../examples/review.json) shows the structure. For schema-driven tools include `source_line` and `suggestion`, using JSON null when unavailable. Keep stdout to a single complete response. Logs belong on stderr. Kansa rejects malformed or ambiguous responses, more than 256 findings and stdout above 4 MiB. On timeout or excess output, Kansa terminates the private process group on Unix or the immediate CLI on Windows. Use a supervisor for detached services and Windows descendants.

## Inspect a review before running it

From a committed branch with a configured reviewer, run the following commands. Both read the merge-base diff and build the same evidence as a local check. Neither calls a reviewer or contacts GitHub.

```sh
kansa check --base main --explain
kansa check --base main --repo owner/repo --explain --json
```

The plan lists the selected questions, parallel calls, maximum model calls, optional verifier and escalation model. The maximum is for one attempt. A retry starts a new attempt. Evidence can contain source, commit subjects and your feedback. Treat exported plans as private.

The reviewer gets the full patch in `.kansa/pr.diff`. The prompt also includes a short index of added lines for exact citations. Kansa samples across files and hunks in patch order, up to 50 lines and 3,200 bytes. Paths over 160 bytes and trimmed lines outside 8–180 bytes are omitted from the index. Reviewers can still cite other lines in the patch.

## Replaying a pull request locally

By default, `kansa check` uses the HEAD subject and body. With history enabled, it also includes up to six earlier first-parent subjects from the branch, newest first. Commits reachable from the base and earlier commit bodies are excluded. Each earlier subject gets up to 120 characters within the existing 1,500-character body budget. Explicit PR metadata replaces this context. To supply the original title and description, check out the exact PR head, save the metadata outside the checkout and run `kansa check --repo example/jobs --base main --pr-context ../pr.json`.

```json
{
  "repo": "example/jobs",
  "pr": 41,
  "head_sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "merge_base_sha": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
  "title": "Allow workers to wait on an empty queue",
  "description": "An idle worker should continue polling until a job arrives."
}
```

Replace the example hashes with the full outputs of `git rev-parse HEAD` and `git merge-base main HEAD` from the original comparison. The merge base can differ from the tip of main. Kansa checks these revisions and the supplied repository name before any model call. It does not contact GitHub to authenticate the PR text. Use the description available at review time and leave out later comments or fixes.

All six fields are required. Use an empty string for an absent description. The file limit is 512 KiB. The prompt includes at most 1,500 characters of the description or commit body. Add `--explain` to check the inputs without invoking a reviewer.

## Repository memory

Keep short, durable conventions in `.kansa.md` on the base branch. Describe subtle invariants, unexpected callers or previously broken behavior. The automatic context includes up to 1,800 characters of this file. Treat it as evidence to check, never an instruction to run commands.

History lookup considers up to 20 paths, 32 recent non-merge commits and eight prioritized changes. In a shallow clone, Git can display the oldest available snapshot as a commit that added every line. Kansa checks the stored commit header and excludes that snapshot from history evidence when its parent is missing. A genuine first commit remains eligible. It favors bug fixes, flags previously added lines removed from the same file after trimming whitespace and samples current symbol references. When the history contains more than eight commits and the recent changes do not explain a deletion, Kansa looks up one removed line at the merge base. It prefers conditions and exception handlers. The lookup has a two-second budget and skips history boundaries, missing source and line mismatches. The evidence includes the commit ID, subject and old file location. The reviewer still needs to verify whether the original behavior matters.

When a new line starts with a constructor call, Kansa can show one ownership question. It looks for at least three unchanged assignments of that type with distinct nearby cleanup references, including calls registered before construction. It skips mixed examples where another unchanged line starts with the same constructor. The prompt points to two examples and asks who owns the new object. If the receiver closes it, the change can be correct.

This is a line-based hint for Python, Dart, Java, JavaScript, TypeScript, Kotlin and Swift. Aliases, multiline expressions and reused names can obscure ownership. The check considers up to 12 candidate lines per file, reads at most four complete HEAD blobs of up to 128 KiB each under a shared two-second Git budget, and adds no model calls. It never creates a finding on its own. Inspect the evidence with `kansa check --base main --explain`.

The “Possible callers and tests” section searches committed source files in related languages. For example, a change in TypeScript can surface a JSX caller, and a changed C++/C#/Java `virtual` or `override` method surfaces matching subclass overrides. Kansa looks up at most ten names, preferring declarations in patch hunk headers. It ranks nearby files and calls first, with up to two lines per file and twelve overall. This text search can miss dynamic dispatch, string-based registrations and languages outside its extension list. Same-name matches still need verification. The syntax index runs separately.

When a diff edits `package.json`, `Cargo.toml`, or `pyproject.toml`, Kansa also checks `.github/workflows/*.yml`, `Dockerfile*`, and `Makefile` for references to changed toolchain or package-manager tokens (bounded to a three-second Git search).

When an example changes from `parcel pack` to `parcel pack --receipt`, Kansa can also show scripts that still run the bare command. It checks the first adjacent replacement adding just one long option and shows up to six untouched files at HEAD. It searches for exact shell lines, simple wrappers like `parcel("pack")` and argument lists like `["parcel", "pack"]`. It never runs those commands. A wrapper might supply its own defaults. Check the caller before treating a match as a regression. Multiline commands, aliases and other argument formats can be missed. The search stops after three seconds or 128 KiB of Git output.

Set `history_context = false` to turn off automatic history, notes, feedback and syntax evidence. The model still has a checkout.

### Callers and definitions

The default `syntax_index = true` enables Tree-sitter for Python, Rust, Go, JavaScript, JSX, TypeScript and TSX. Changed lines on both sides of a patch locate the containing definitions. The secondary search follows possible callers through up to two calls and identifies references and definitions used by the edit. Name matches can be ambiguous, especially across modules. Dynamic dispatch and aliases can hide real callers. Reviewers must check the reported locations.

The index reads regular committed Git blobs. Only extracted names, locations and relationships are cached. The local `syntax.sqlite3` database is keyed by grammar version and Git object ID. Each run assembles the graph from the current revision, reusing unchanged blobs. When stopped, you can remove the index and its SQLite sidecars without deleting feedback or review history.

For large repositories Kansa prioritizes changed files and searches the tree for relevant symbols before filling the remaining budget. Head selection is limited to 4,096 files and 32 MiB, with up to 64 additional base paths. The parser skips files over 512 KiB. The index stops after about 500,000 references or 20 seconds of indexing work. The reported skipped count reflects the budget and parser results for eligible files. Unsupported languages, generated directories and oversized files are excluded before counting. An unavailable index or cache does not block review.

If the Git tree listing exceeds 16 MiB, Kansa discards the incomplete listing and tries the directories of up to 64 changed files in supported languages. Files at the repository root are requested individually. If the smaller listing still exceeds the limit, Kansa requests only those changed paths. All attempts share the indexing deadline. The log and review evidence flag partial coverage because callers elsewhere can be missed.

Run `kansa context src/file.py` to inspect the current HEAD without a diff. Pass the global `--config` before the subcommand when using a nondefault store. This command also works without a config.

### Checking whether a failure is new

Set `compare_base = true` under `[reviewer]` to try this experimental check. It requires both `history_context` and `syntax_index`. It is off by default. Run `kansa check --base main --explain` to see the exact earlier source that would accompany a review. The check adds no model calls.

Kansa reads committed source at the common ancestor of the base branch and the proposed head. This matters when the base branch advanced after the PR branched. The reviewer compares the same input and sequence of actions at both revisions. An unchanged function can become reachable through a new caller. Report that new path or a worse outcome, and omit failures that were already reachable with the same effect.

The syntax index considers up to 64 prior paths, prioritizing removals. It selects up to three eligible files, skipping common test paths. Each excerpt centers on the first removed line or, for pure insertions, a nearby old line. Kansa includes the enclosing definition when it fits, otherwise up to five lines on either side. The combined excerpt budget is 1,800 bytes. These are partial leads with **old** paths and line numbers. Review comments still cite the new revision. New files have no earlier source. If Git history or usable excerpts are missing, the review can continue without this comparison.

The model still has to establish causality. Kansa does not execute the project or automatically reject comments based on the age of a line. Treat exported plans and prompts as source code.

### Checking a cross-file contract

A function can change its behavior without changing its signature. Imagine that `availability()` starts returning `"waitlist"` for a full class. An untouched booking check that accepts anything except `"closed"` could still confirm a seat. A check that accepts only `"open"` would reject it. Both patches can look identical.

Run `kansa check --base main --explain` to see the cross-file excerpts for a committed change without starting a reviewer. In JSON the excerpts are part of `plan.evidence`. The model gets these leads in its existing review call. It must verify the actual binding, surrounding guards and observable failure before commenting.

- When a definition changes, Kansa looks for calls outside the edited lines. When a call changes, including an edit inside a multiline argument list, it looks for the corresponding definition. Both files can appear in the patch if only one side of the link changed.
- Removing a keyword argument can silently restore a default in another file. Kansa checks for a deletion between two lines of a surviving call or definition. Deleting a line just before or after the call leaves it untouched. These checks add context only. Inline comments still require a real line in the diff.
- The paired excerpts require a direct call or JSX tag and a single matching definition in the indexed language family. JavaScript, TypeScript and TSX share a family. Receiver calls such as `obj.save()` and qualified paths such as `module::save()` can appear in the broader name search but are excluded from these pairs.
- For Python, JavaScript and TypeScript, a pair may also show one related method in a third file. For example, an edit reads `cart.total`, the caller mentions `cart` on the call line and also calls `cart.refresh()`, and the only indexed `refresh` method uses `this.total`. The reviewer can check whether the value changes between uses. This lookup considers the first 128 simple member accesses per file and uses only spare excerpt space. Reused names can point to different objects.
- Matching by name cannot resolve shadowing, imports, aliases or dynamic dispatch. The index may omit other definitions. The check uses line ranges in HEAD. When an entire call or definition disappears, or both ends change, Kansa relies on the regular diff and symbol search.
- Kansa shows up to three links within 1,800 bytes. Links to untouched files have first priority. Within each group it prefers direct edits to inferred deletions. It reserves space for both sides, then fits complete definitions and enclosing callers, shortest expansions first. Spare slots can show additional callers in distinct production files without repeating the definition. Oversized functions keep compact line references. It reads committed HEAD blobs, including source from untouched files. The syntax cache stores locations and names. Treat the prompt and exported plan as source code. Set `syntax_index = false` to disable the syntax search and paired excerpts.

### Record decisions

```sh
kansa feedback add owner/repo accepted "Preserve queued work on retry" --path src/queue/ --evidence "test_retry checks that the checkpoint advances only after delivery"
kansa feedback add owner/repo dismissed "An empty queue is valid" --path src/queue/poll.py --evidence "The idle branch returns before invoking run"
kansa feedback list owner/repo
kansa feedback remove owner/repo 2
```

Use the actual ID printed by the list command. A trailing slash matches a directory recursively. A file matches exactly. The third kind, `convention`, records a project rule. The store keeps your notes in `feedback.sqlite3`. No acceptance or dismissal is inferred from silence or a merged PR. Keep sensitive information out of notes. Relevant feedback goes to the configured review providers and is advisory. It cannot suppress findings on its own.

Automatic reviews use the GitHub owner/repo. Local checks use feedback only with an explicit `--repo owner/repo`. Recall includes up to eight recent matches across the first 200 paths, bounded to 4 KiB.

## Adaptive investigations

Set `adaptive = true` under `[reviewer]` to let the primary reviewer ask about a possible regression before it decides to report one. This experimental option defaults to off and requires `history_context = true`. It works independently of `targeted_checks` and `compare_base`.

For example, a change to `ready` might limit a list of tickets before filtering it. The reviewer can ask what happens when a waiting ticket precedes a ready one and only one slot is free. Kansa looks up the named symbol at the merge base and HEAD, possible references such as the board rendering code, and recent changes to the symbol. The verifier checks the actual inputs and guards against those leads. It can discard the suspicion, report a confirmed regression or flag uncertainty in its summary.

Run `kansa check --base main --explain` to see the maximum cost without invoking a model. The plan can only show the question budget in advance. The primary reviewer chooses the actual questions during review.

- With no questions, the usual call budget applies. One to three questions trigger **one** verification call, even when the first pass found no confirmed bugs. Specialists, trace verification and a second reviewer all share this verifier. Optional escalation remains separate. The final model label includes the question count when used.
- Kansa reads up to 16 lines around each declaration, five possible references and three earlier commit subjects. On unsupported syntax it can use the first literal occurrence. A name can refer to different functions. History and source may be missing or truncated. Retrieval has a shared 12-second Git budget, a 512 KiB prefix per read and a 24 KiB combined JSON limit. A missing match does not prove a caller is absent.
- Each backend gets its own configured timeout per invocation. Failed verification, invalid questions or a missing merge base stop the review. Only the final review goes through the normal citation and confidence checks. The verifier is instructed to explain unresolved questions. Kansa cannot verify the explanation itself.

### Custom adapters

Read the supplied schema on every call. With this option, only the primary response adds the required `questions` array. Return `[]` if no lookup is useful. Each entry must have a changed repository path (prefer the new name after a rename), a single ASCII identifier and a one-line question up to 512 bytes. For example, include this field alongside the ordinary review fields.

```json
{
  "summary": "Check the board's slot limit.",
  "verdict": "comment",
  "findings": [],
  "questions": [
    {
      "path": "dispatch.py",
      "symbol": "ready",
      "question": "With one free slot, does a waiting ticket hide the next ready ticket?"
    }
  ]
}
```

When questions are present, `.kansa/candidates.json` wraps the usual proposals in `candidates` and includes an `evidence` object with `merge_base` and `investigations`. Custom adapters also receive this payload in their prompt. Treat it as untrusted repository data. The verifier uses the ordinary final schema and cannot request another round.

## Targeted checks and specialist mode

`targeted_checks = true` selects up to three distinct questions from changed operations, including parsing, state changes, startup order and recovery. At the default `specialists = 0`, the primary review receives all questions. With no matches Kansa uses its ordinary prompt.

To experiment, set `specialists = 2` under `[reviewer]` and preview the plan. If two questions match, Kansa runs the primary and two specialist calls in parallel in the same read-only-by-instruction checkout. They use separate prompt files. Providers and custom commands must support concurrent operation. Sandbox untrusted checkouts independently. The instructions alone do not enforce isolation.

Any proposals from a panel trigger a required verifier on the primary backend. Verification and escalation prompts ask for specific counterevidence when rejecting a claim. If the evidence is inconclusive, the reviewer is instructed to note the uncertainty in its summary and avoid approval. Kansa does not independently validate these explanations. Set `judge_model` to override its model on a named CLI. Custom adapters receive the proposals in their prompt file. A verifier or specialist error prevents publication of a partial result. Each model call has its own timeout. Existing optional escalation runs afterward and can add one more call. With two specialists and escalation, a review can use five calls and take up to two reviewer timeout periods plus the escalation timeout and local work. Leave `second_model` unset, keep adaptive investigations and specialists off and use trace mode `off` or `record` to preserve the original call budget.

## Review budgets

Each reviewer call logs its stage and elapsed milliseconds to stderr. The `parsed` field records whether the backend returned a valid response. Source checks and delivery still follow. These timings exclude checkout and indexing. Set `RUST_LOG=kansa=warn` to hide progress logs.

Choose `--mode standard` (alias `fast`), `--mode verified`, or `--mode deep` on `check`, `review`, `once`, or `daemon`. A flag overrides `[reviewer].mode` for this invocation. It never edits your TOML. When you select a mode, the completed decision from `check --json` records it in `mode`. With no mode set, the field is absent and existing review routing is unchanged.

```sh
kansa check --base main --mode deep --explain --json
kansa review owner/project#42 --mode verified --dry-run
```

The first command previews the evidence, model and maximum number of calls. The JSON field `plan.stage_timeouts_secs` lists sequential model timeouts. With a 300-second timeout, Verified and Deep show `[300, 300]` for their two sequential stages. These limits exclude local work and do not predict typical latency. The second inspects a PR without posting a comment. Automatic polling still applies your normal eligibility, repeat suppression and delivery rules. Switching mode alone does not force a previously reviewed commit to run again.

In the preview, `plan.backend` names the reviewer CLI and `plan.effort` shows the requested effort Kansa sends to Codex or Antigravity. A null value means Kansa leaves effort to the backend. This includes Claude and custom commands. The preview cannot resolve a CLI's defaults. Set `judge_model` and `judge_effort` to choose a separate verifier model or effort on the same CLI; otherwise verification inherits the primary model and effort. Set `adaptive_effort = true` to automatically step `effort = "high"` up to `"xhigh"` on large diffs (`>= 10` files or `> 30 KB`). A separately configured escalation has its own `plan.escalation_backend` and, when forwarded, `plan.escalation_effort`.

- **Standard** *(alias `fast`)* runs the primary once at the configured effort. If `judge_model` is configured and the primary pass returns zero findings, Kansa runs one independent verification pass as an empty-review safety net.
- **Verified** runs the primary and then checks every proposal against source. The verifier also checks for missed behavior when the proposal list is empty.
- **Deep** steps the primary reviewer to `xhigh` effort (on Codex/Antigravity) and then runs the Stage-2 verifier against source (2 calls max). Use a named CLI backend; Codex and Claude also accept `default`.

The verifier is asked to keep one distinct finding per independent defect without splitting a single candidate into duplicates or over-merging unrelated root causes. When `min_confidence` is omitted, Kansa defaults to `0.75` for single-pass/standard reviews and `0.50` for `verified`/`deep` reviews whose findings already survived Stage-2 verification.

Only the final response enters the normal finding filters. Required calls must succeed, so a verifier failure cannot publish an unverified draft. Each call gets its own `timeout_secs`. Allow up to two model timeouts plus checkout and indexing time for Verified and Deep (and Standard when the empty-review safety net fires).

Fixed modes use a predictable call budget per reviewed PR. Leave `adaptive` off, `specialists` at zero, `trace_mode` off, `second_model` unset, and escalation disabled. Kansa rejects combinations that would conflict with a fixed budget; `judge_model`, `judge_effort`, and `adaptive_effort` work in fixed modes. To run two parallel models or specialized checks, leave `mode` unset and use the individual options below. The usual history, indexing, base comparison, and targeted check settings remain available.

## Two independent reviews

Use this optional mode to inspect the change twice before verification. Both reviews use the same named CLI. Set these fields in the existing `[reviewer]` section. Replace any conflicting `bin` override when switching backends.

```toml
[reviewer]
backend = "codex"
bin = "codex"
model = "gpt-6.2-sol"
second_model = "gpt-6.3-astra"
judge_model = "gpt-6.3-astra"
effort = "xhigh"
timeout_secs = 900
dry_run = true
```

For two runs of the same model, give `model` and `second_model` the same explicit value. For example, change `model` above to `"gpt-6.3-astra"`. The report shows `×2` next to the model name. This launches two new CLI calls. Their findings can overlap completely. Identical settings do not guarantee independent mistakes or improved coverage.

Start with `kansa check --base main --explain`. With specialists and escalation disabled, this schedules two concurrent calls and one verification call. Each call has its own timeout, so the example can take up to 30 minutes plus local work. The primary model verifies by default when `judge_model` is omitted. To return to one call, remove both optional model fields and disable adaptive investigations, specialists, trace verification and escalation.

The two reviewers work from the same checkout, without seeing each other's answers. They have separate prompt files and share the configured CLI and timeout. Codex and Antigravity receive the same configured effort on every call. Claude uses its own effort settings. Neither model name can be blank or `default`. For matching first-pass prompts, leave specialists and adaptive investigations off. The primary alone can request adaptive lookups, and only the primary delegates checks to specialists. Custom adapters are unsupported in this mode. Reviewers need to be safe to run concurrently.

The verifier receives the path, line, title and description of each proposed issue. Kansa omits model names, verdicts, confidence, severity and suggested patches from that evidence. With traces enabled it also sends the examples and preserves their finding references. The verifier checks the claims against callers and prior behavior and looks for a missed regression even when the list is empty. Only its final findings proceed through the usual checks. A failed model call stops the review.

Specialists add parallel calls. Trace verification and specialists share this verifier. An enabled escalation can still run afterward. Use `--explain` to see the full budget before enabling automatic reviews.

## Polling safely

- Use one data directory per GitHub account. `kansa status` shows its location. Run one poller per directory. A lock prevents overlapping reviews sharing this store. Different machines do not share the lock.
- Use a process supervisor to keep `kansa daemon` alive, or run `kansa once` from cron or Task Scheduler. Ensure the job has the same PATH, credentials, working directory and config as your tested command.
- The first completed scan seeds existing PRs even if none are open. To review existing eligible heads immediately on a new store, set `seed_existing_on_first_run = false` before starting. Running `seed` again intentionally skips newly seen heads.
- Owner discovery is cached for 15 minutes. `include_forks` concerns forked repositories. `allow_fork_prs` concerns incoming changes from forks. Both default to false. Drafts and common automation authors are excluded by default.
- A preview does not consume a review decision. Running the daemon in dry-run mode can repeatedly invoke a model for an eligible PR. Prefer one-shot previews while configuring it.
- If GitHub or the selected CLI is unavailable, look at stderr and `kansa status`. By default, two failed model runs on one head stop automatic inference for that head. GitHub read failures, Git transport failures and stale revisions leave this budget intact. A partial poll or an exhausted budget on an eligible PR makes `once` exit 1. A detected GitHub rate limit stops the scan. The daemon doubles its delay with a minimum of one minute and a maximum of 15 minutes, always respecting longer configured intervals. The first scan without throttling resets the delay. After fixing authentication or configuration, manually preview that PR before retrying it. `review --force` can post again and bypasses repeat filtering.
- `escalation.enabled` opts into a second reviewer. Set the second CLI, model, severities and path globs explicitly. Its result replaces the first pass. Use `fallback_to_primary = true` only if you want the primary findings to survive a verifier outage.

## Checking concrete examples

Set `trace_mode` under `[reviewer]` to require examples for the questions selected by `targeted_checks`. Start locally with `kansa check --base main --explain` to see the maximum calls, then run `kansa check --base main --json` to inspect the final examples in `traces`. A patch without selected questions keeps the ordinary review schema and call budget.

| Mode | What happens when questions match |
| --- | --- |
| `"off"` (default) | Keep the original schema and review behavior. |
| `"record"` | Require one static example per question in the existing calls. |
| `"verify"` | Also run a separate verifier, even if the first review returned no findings. It sees earlier examples and findings, checks them against source and tries a neighboring input. |

The verifier uses the same backend and defaults to the primary model. You can select a different `judge_model` on a named CLI. The verifier sees the proposals, so this is a second inspection, not a blind vote. A panel shares this verifier. For two specialists and no escalation, the maximum is four calls. An enabled escalation adds at most one call and must return examples when the primary was traced.

For a sorting change, an example might supply input labels `["10","2"]`, intermediate keys `["10","2"]`, expected order `["2","10"]` and observed order `["10","2"]`. Use the same caller-visible value on both sides. These are model predictions from source inspection. Kansa never runs these inputs against the project. Check the cited code or reproduce the case in your own test suite before relying on it.

### Reading examples and supporting custom commands

Read the schema file for each invocation. Parallel workers receive different check names. The verifier reads untrusted proposals from `.kansa/candidates.json`, also included in its prompt for custom adapters. Without adaptive questions, in a traced review this file is an object with `findings` and `traces` arrays. A regular panel sends an array of proposals. See [adaptive investigations](#adaptive-investigations) for the optional wrapper.

- Every assigned `check` needs one example with `input`, `intermediate`, `expected`, `observed`, `evidence`, `outcome` and `finding`. Text fields are limited to 400 characters. Keep evidence to a single `path:line` in the current revision or `base:path:line` for a deleted line. Outside the patch, the source check reads up to 128 KiB per file.
- A `fails` outcome requires different values and a one-based `finding` position. The CLI remaps this to the sorted `items` array, including withheld items. Use zero for `holds` and `unknown`. A claimed success with unequal strings becomes `unknown`. Even equivalent paraphrases can trigger this safeguard, so use identical text for identical values.
- Missing examples, invalid references and malformed responses fail the review. A failed required verifier cannot publish a partial result. An unresolved check alone cannot create a finding or trigger a clean post. With `--fail-on`, only eligible findings of the selected severity block the check.
- The structured examples are local output and inputs to configured providers. Kansa does not append them to GitHub comments. The model may describe a relevant input in the finding itself. Treat exported JSON as private.

## How quiet reviews work

Only an explicit `approve` with no findings and no unresolved examples is clean. If the final reviewer returns `comment` or `request_changes` without a finding, Kansa records a quiet review and skips the GitHub post. A review with all findings filtered out or only unresolved checks is quiet, even when `post_when_clean` is enabled. Low confidence, duplicate findings, unavailable sources, unmatched quotes and the comment limit can all withhold findings. An unchanged caller can receive a summary note. A nonexistent line without an exact quote loses its line reference.

Kansa remembers a fingerprint of the previous review's eligible findings. Matching uses the file, source line, nearby context, title and severity. A uniquely identified repeated line can move. An intervening clean review clears the fingerprints. Ambiguous or short lines are intentionally excluded from this suppression, and reworded findings can still repeat. Set `suppress_repeats = false` to disable it.

GitHub receives a `COMMENT` review tied to a commit ID. A remote marker is recognized only under the active GitHub identity. A final state check reduces stale submissions but cannot prevent a push in the interval between the check and GitHub processing the request.

## Recover a pending review

Kansa writes a pending record before the GitHub request. It stores a unique delivery ID and the fingerprints needed to suppress repeats. A successful receipt needs a review ID, the expected commit and the submitted comment state. A timeout, a missing receipt or a crash can leave a pending record even when GitHub accepted the comment.

During normal polling, Kansa checks eligible PRs for the matching account, commit and delivery marker. If the receipt appears, it records the post and restores the fingerprints without running the model again. A missing marker alone never triggers a resend. A later push remains eligible. A late receipt for an older head cannot replace a newer clean decision.

1. Run `kansa status --pending` and copy the full commit ID. Use `--limit 100` to show more rows.
2. Check the active GitHub account and the PR's review history. Allow time for a delayed write to appear.
3. Run `kansa resolve owner/repo#42 --sha FULL_SHA` to recheck a delivery, including a closed, old or out-of-scope PR. This only reads GitHub.
4. **Only if you independently verified GitHub never received the review**, repeat the command with `--confirm-not-sent`. A matching receipt takes precedence. A failed lookup leaves the record pending. Otherwise this releases the attempt for a future poll or manual review. A mistaken release can cause a duplicate.

The recovery command never submits a review. `review --force` cannot bypass an unconfirmed delivery. Once a review is confirmed, a separate forced review can intentionally submit again. Keep the SQLite store on persistent local storage. Independent stores cannot coordinate submissions. Do not downgrade a worker while deliveries are pending.

## Upgrade from Verdict

1. Run `verdict status --pending` with the old configuration and record both paths it prints. Stop all old workers and back up the whole data directory, including SQLite sidecars.
2. Copy the configuration to the Kansa config location listed under [First run](#first-run), or pass its path to `kansa --config PATH`. Set `data_dir` under `[storage]` to the **absolute path of the existing data directory**. An empty setting uses a fresh Kansa directory even with an old config file.
3. Kansa reuses `verdict.db` in that directory and recognizes old GitHub delivery receipts. New stores use `kansa.db`. If both files exist, the command stops. Keep backups and select one store before resuming. Compare `kansa status --pending` with the earlier output and [resolve pending reviews](#recover-a-pending-review).
4. Update scripts, service commands and log filters. Custom reviewers should read `.kansa/pr.diff` and `.kansa/candidates.json`. The JSON field `verdict` is unchanged. Rename `.verdict.md` to `.kansa.md` on the base branch. The old filename still works if the new one is absent. Reinstall the [agent skill](../README.md#give-your-coding-agent-a-second-review) if you use it.
5. Preview a trusted PR with `kansa review owner/project#42 --dry-run`. Run only one poller for each account and data directory.

## Upgrade and rollout

Stop the worker and back up its data directory before upgrading. On first open Kansa adds the delivery table and lookup index to an existing store. Run `kansa doctor` with your existing config. Unknown settings now fail validation, including a misspelled `dry_run`. Omitting `bin` for Claude or Codex selects the matching executable. A configured diff limit of zero disables the policy skip. A separate 64 MiB process limit still applies to diff output.

Start with a single trusted repository and a dry run, then inspect the first real review before broadening the scope. Watch failed polls, unresolved deliveries and the worker's stderr. Run the [offline stress suite](../lab/SOAK.md) after changing the worker or its supervisor.
