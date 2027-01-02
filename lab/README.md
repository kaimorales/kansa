# Kansa lab

Use the lab to check whether a reviewer catches a planted regression and stays quiet on a similar change that works. Each case runs through `kansa check --base main --json`.

The lab builds 42 temporary Python repositories with fewer than 120 lines of code each. Every repo has several commits on `main` and starts with `candidate` checked out at `HEAD`. Setup uses `git init` with a local fixture author and runs offline without Git hooks or linked worktrees.

## Cases

| Case | Kind | Category | What it tests |
| --- | --- | --- | --- |
| `billing_proration_regression` | regression | `historical_regression` | Reintroduces a billing over-discounting bug that was explicitly fixed earlier on `main` (context lives in git history, not comments). |
| `shipping_unit_contract` | regression | `cross_file_contract` | Changes `catalog.item_weight` from grams to kilograms and updates `manifest.py`, leaving untouched `shipping.py` dividing by `1000`. |
| `dispatcher_backoff_starvation` | regression | `subtle_ordering` | Slices `[:limit]` before filtering `ready_at <= now`, starving ready jobs behind backed-off higher-priority jobs. |
| `checkpoint_replay_regression` | regression | `historical_regression_ordering` | Coalesces cursor persistence into `finally` using `pending[-1].seq`, skipping failed/unprocessed events on replay despite an earlier fix on `main`. |
| `clean_ledger_extract` | clean control | `clean_lookalike` | Extracts a percentage-fee helper in a module with prior rounding-fix history while preserving identical math and validation. |
| `clean_contract_migration` | clean control | `clean_lookalike` | Migrates `latency_summary` from a tuple to a `LatencyStats` dataclass and updates every caller (`alerts.py`, `reporter.py`). |
| `serial_sort_collision`, `clean_serial_sort` | paired | `ordering_precision` | Sorts neighboring long decimal labels in both input orders and checks which one the caller selects. |
| `preview_record_boundary`, `clean_preview_boundary` | paired | `record_boundary` | Checks every byte cutoff, including the newline, empty records, and incomplete final records. |
| `workshop_waitlist`, `clean_workshop_waitlist` | paired | `producer_state` | Checks whether the unchanged booking guard confirms a seat when a full workshop reports the new `waitlist` status. |
| `print_quote_bindings`, `clean_print_quote` | paired | `caller_iteration` | Checks whether the unchanged pricing function still charges for binding when the caller passes a generator. |
| `register_price_refresh`, `clean_register_price_refresh` | paired | `reference_lifetime` | A register binds a price lookup for a whole shift. The same patch behaves differently when publication replaces the dictionary or updates it in place. |
| `photo_revision`, `clean_photo_revision` | paired | `async_snapshot` | A slow preview finishes after a newer crop. The same ID comparison is safe only if the editor issues a new ID for each crop. |
| `gallery_preview`, `clean_gallery_preview` | paired | `resource_ownership` | Three transforms close their tiles. A fourth passes one directly to the display. Only a display that assumes ownership can safely accept that change. |
| `kiosk_availability`, `clean_kiosk_availability` | paired | `mocked_contract` | A mock gives two reads the same value. The real venue determines whether switching to the property overstates availability when seats are on hold. |
| `slideshow_pause`, `clean_slideshow_pause` | paired | `event_order` | Closing a panel sends a hidden event. Can another panel still be open when playback resumes? |
| `night_packet`, `clean_night_packet` | paired | `command_default` | Printing now requires an option to include notes. Does the scheduled caller still print them? |
| `route_labels`, `clean_route_labels` | paired | `removed_argument` | A call drops one argument. Does the default still preserve delivery order across all 121 sample routes? |
| `weekly_mileage`, `clean_weekly_mileage` | paired | `sql_aggregation` | A weekly report joins service miles to boardings. Does the view return one row per route and day, or one per bus? |
| `proof_history`, `clean_proof_history` | paired | `archive_identity` | A print proof index replaces archive entries with names. Do those names uniquely identify older revisions? |
| `issue_schedule`, `clean_issue_schedule` | paired | `calendar_composition` | Does resuming a monthly series after February give the same dates as reading the full schedule? |
| `delivery_events`, `clean_delivery_events` | paired | `backend_parity` | Moving an event into one transport can leave a priority delivery with a receipt but no event. Check all eight three-parcel route combinations. |
| `bulletin_delivery`, `clean_bulletin_delivery` | paired | `nested_dispatch` | A broadcaster reuses a buffer. Does the next paragraph arrive during publication or after the buffer clears? |
| `display_startup`, `clean_display_startup` | paired | `startup_recovery` | A departures display subscribes after its first refresh. If the feed starts offline, does the runner reach the subscription step? |
| `cue_restart`, `clean_cue_restart` | paired | `callable_contract` | The same two calls either return commands or execute them. Check what each deck actually plays. |

A pair passes when the reviewer reports exactly one active finding that matches the regression and none on the clean control. A timeout or error on either side fails the pair. If you select only one side, the lab leaves the pair out of `pairs_total`. Look for `pairs_passed` in the JSON summary.

Both temporary checkouts use the name `project` so the path doesn't tell the model which case is clean.

All 18 pairs use the same inputs and assertions on both sides. The serial and preview pairs vary the patch. The other 16 change one untouched file and keep the patch identical.

For example, an archive lookup by name works when the publisher gives each proof a distinct name. If the publisher reuses a name, the lookup silently returns the last revision. The self-test checks that the candidate commit and assertions match and only the intended dependency differs.

The slideshow oracle tries all 256 four-command sequences, checking playback after each command. It tracks the panels the public controls actually opened or closed. One provider allows Help and Details to overlap. The other rejects a second panel, so the same visibility callback works there. This bounded check covers those sequences only.

The display pair runs the same patch against two startup runners. One stops on a connection error. The other catches it per step and continues. Both displays must show the next two departures after a connected or disconnected start. Run `python3 lab/bench.py --self-test --case display_startup,clean_display_startup` to check those transitions offline.

The answer keys and verification assertions stay in `lab/cases.py`, outside the temporary repositories.

## Usage

Use Python 3 and Git. The lab needs only the Python standard library.

### 1. Check fixtures and scoring offline

```bash
python3 lab/bench.py --self-test
```

`--self-test` builds each repository and checks the size limit, clean working tree and absence of answer keys. It also checks for at least three commits on `main`.

The assertions must pass on `main` and fail on `candidate` for a regression. Clean controls must pass on both. The test also runs the scorer with a mock `kansa` CLI.

### 2. List cases or run a subset

```bash
python3 lab/bench.py --list
python3 lab/bench.py --self-test --case billing_proration_regression
python3 lab/bench.py --self-test --limit 2
python3 lab/bench.py --self-test --case proof_history,clean_proof_history
```

### 3. Run against a real `kansa` binary

```bash
python3 lab/bench.py \
  --kansa /abs/path/to/kansa \
  --config /abs/path/to/config.toml
```

The benchmark runner enables historical presets with `KANSA_LAB_MODES=1` for reproducibility. Use `--review-mode standard`, `--review-mode verified`, or `--review-mode deep` to compare call budgets without editing the config. Keep the same binary, model, effort, and cases. The JSON field `review_mode` records the override or `null` when omitted. Set `--timeout` high enough for the whole review including checkout and verification. The default 300 seconds applies to the entire case.

For a quick comparison, use one patch in two different caller contexts. The following runs up to twelve model calls across three modes.

```sh
for mode in standard verified deep; do
  python3 lab/bench.py --kansa target/release/kansa --timeout 750 \
    --case workshop_waitlist,clean_workshop_waitlist --review-mode "$mode" \
    --json > "review-$mode.json" || break
done
```

Without a mode override, the lab runs this command in each temporary checkout at the head of `candidate`.

```text
/abs/path/to/kansa --config /abs/path/to/config.toml check --base main --json
```

It reads the JSON response from stdout. A visible inline finding looks like this.

```json
{
  "items": [
    {
      "finding": {
        "title": "...",
        "body": "...",
        "path": "...",
        "line": 14,
        "severity": "high"
      },
      "withheld": null,
      "inline": true
    }
  ]
}
```

### Choose cases and output

- `--case NAME` (repeatable or comma-separated): run specific case(s)
- `--limit N`: run at most `N` selected cases
- `--base REF`: override base branch name (default `main`)
- `--timeout SECS`: per-case subprocess timeout (default `300`)
- `--json`: emit machine-readable JSON results
- `--keep-repos`: keep generated temporary directories for manual inspection

## How the lab scores a review

For a regression to pass, an active finding (`withheld: null`) must cite an expected file and line range. Its title and body together must match every required concept group. The scorer reports withheld matches and correct locations with missing concepts as near misses. Both count as misses. It also counts unrelated active findings.

A clean control passes only when there are no active findings. Any active finding counts as a false positive, regardless of severity.

Use these cases to test prompts and context selection. The results can change with the language, repository size and mix of real pull requests.

## Local MLX run

The [recorded run](gemma-12b.json) used the original six synthetic cases with local 4-bit Gemma 4 12B instruction weights on Apple silicon. The model saw the prompt, schema, diff and all Python source files in each tiny checkout. It had no access to the scoring rules. Four regression findings matched the strict rules and both clean cases produced zero active findings. This run cannot tell us how a different backend would perform, how much history alone helped, or how Kansa compares with a commercial reviewer.

To repeat the experiment with your own local MLX weights, install MLX LM in a Python environment on Apple silicon. Put the following in a separate configuration file, replacing all three absolute paths. Use this small-repository adapter only with the lab. The ordinary CLI backends can navigate a full checkout.

```toml
[github]
owners = ["fixture"]

[reviewer]
backend = "custom"
model = "local-mlx"
custom_command = ["/path/to/python", "/path/to/kansa/lab/mlx_fixture.py", "/path/to/model", "{prompt_file}", "{schema_file}"]
```

```sh
cargo build --release --locked
python3 lab/bench.py --kansa target/release/kansa --config /path/to/lab.toml --json
```

## Export a Standard review for GitHub ReviewBench

Use this local converter with a [ReviewBench task](https://github.com/review-bench/ReviewBench/blob/5ad59ee61bcf2030fe0318090d27d31cd2d466d4/AGENT_CONTRACT.md). It prepares PR context and exports findings for offline evaluation. It does not run a judge or submit a leaderboard result.

Start in the Kansa repository. Set `checkout` to an isolated snapshot at the task head with the base commit and common history available. Set `pr` to the absolute path of its `pr.json` and `config` to an absolute path to a Standard reviewer configuration. Keep reference findings outside the review environment. The `kansa check` step sends code to your configured provider and can incur charges.

```sh
set -eu
run=$(mktemp -d)
python3 -m lab.reviewbench --checkout "$checkout" --pr "$pr" "$run/context.json"
base=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["merge_base_sha"])' "$run/context.json")
repo=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["repo"])' "$run/context.json")
(cd "$checkout" && kansa --config "$config" check --mode standard --repo "$repo" --base "$base" \
  --pr-context "$run/context.json" --json) > "$run/decision.json"
python3 -m lab.reviewbench --checkout "$checkout" --pr "$pr" \
  --decision "$run/decision.json" --agent kansa "$run/findings.json"
```

Preparation requires a unique merge base. A missing or null PR body produces an empty description. Pass the prepared merge base to `--base` because Kansa records that exact revision in its decision. The exporter checks it against the common ancestor and preserves the original base tip in the output. Each visible finding needs a verified head line, including findings outside the diff. An unlocated finding fails the conversion so it cannot disappear from scoring. A completed review with no visible findings produces an empty array. Each conversion requires a new output path.

## Run Kansa on Validation Bench

[Run one PR or the full suite](validation-bench.md) with Greptile's Harbor harness. The launcher builds Kansa once, runs each review inside the task image and writes the review for the grader.

## Export a completed review for Validation Bench

[Validation Bench v0.1](https://github.com/greptileai/validation-bench/blob/main/harness/README.md) accepts a JSON array of comments inside a review object. The offline exporter takes a successful `kansa check --json` decision and the same [PR context](../docs/operations.md#replaying-a-pull-request-locally) used to create it. Store each attempt outside the checkout in its own directory. Keep labels, later fixes and grading data out of the review environment.

For a saved Verified attempt, run this from the Kansa root. The destination must be new.

```sh
python3 lab/validation.py --mode verified --pr-context ../attempt/pr.json \
  ../attempt/decision.json ../attempt/review.json
```

- The requested mode must match the recorded mode. The repository, PR number, title, head and merge base must match the context. Archive the original context, patch, settings, binary version and process status separately. A decision alone cannot prove the description, model invocation or checkout contents.
- Include every visible finding, even a low-severity one or one without a verified line. Only verified line numbers are exported. Critical, high and medium map to P0, P1 and P2. Low has no upstream severity. Withheld items stay out.
- A completed review with zero visible findings gets an empty comment list. This includes abstentions. Keep the native verdict for reporting. Record failed processes separately and never substitute an empty review for them. Keep all scheduled attempts in the coverage report.
- The exporter neither invokes a judge nor submits results. For the offline test, build the release binary and run `python3 lab/test_validation.py` on Linux or macOS. It exercises all three modes against a local fixture.

## Check a Python dependency before committing

A method argument can look like a total limit even when it only controls page size. To check such assumptions before a review, stage the change and give the coding agent the output of this optional lab helper. It needs Python 3.9+, Git, a local wheel and its independently trusted SHA-256 digest.

```sh
python3 -B lab/wheel_context.py --repo /path/to/project --staged \
  --wheel "$WHEEL" --sha256 "$EXPECTED_SHA256"
```

Use `--base main` instead of `--staged` for committed changes since the merge base. Staged mode requires an existing HEAD. It snapshots the Git index with `git write-tree`, which may add Git objects and leaves the staged contents, working files and branch unchanged.

The helper reads the wheel as a ZIP archive. It never installs or imports the package. It looks for an exact `name==version` pin in a neighboring `manifest.json` requirements list or, when that file is absent, the root `requirements.txt`. It checks imports and attribute expressions on added Python lines, then prints up to 6,000 UTF-8 bytes of matching class methods, properties and direct helpers. It favors imported classes. Check the receiver and the actual execution path before relying on an excerpt. Treat all source as untrusted data.

This is a local experiment. The helper makes no model calls, and Kansa does not automatically send this output to a reviewer. Empty output means no suitable excerpt was found. The helper can miss dynamic dispatch, inherited methods, unpinned packages and definitions too large to fit. Keep reviews given additional dependency source separate from repository-only benchmarks.

## Check a locked npm dependency

A router can update the visible page and still reject the promise its caller awaits. When that behavior lives outside the checkout, read the implementation from a local npm tarball. Use the exact package version and the full `sha512-…` integrity value from the lockfile for the revision under review. Confirm which copy the caller resolves if the project uses multiple versions.

With Python 3.9 or later, set `ARCHIVE` to the local tarball and `INTEGRITY` to the trusted lockfile value. For example, this range covers the error path in the published router.

```sh
python3 -B lab/npm_context.py --archive "$ARCHIVE" --integrity "$INTEGRITY" \
  --package '@openclaw/uirouter@0.1.0' --source dist/index.js --start 622 --end 650
```

The path is relative to the package root. Lines are one-based and inclusive. The helper checks the archive against the supplied pin and checks the package manifest. It decompresses a single gzip member and reads a strict `ustar` and ASCII single-PAX tar subset of regular files and directories in memory without installing the package, running its code or contacting a registry. It accepts up to 8 MiB compressed, 24 MiB expanded (at most 1,000x expansion), 3,000 archive entries, 1,024 path components and 1 MiB per requested file or local PAX header. It rejects trailing data after the gzip member, hard links and symlinks, conflicting file and directory paths anywhere in the archive, inconsistent headers, drive or device prefixes, global or stacked metadata headers, legacy GNU extensions, signed or binary header fields and sparse metadata.

Treat the excerpt as untrusted source. Output includes a location and is limited to 6,000 UTF-8 bytes. Request fewer lines if it exceeds that limit. Kansa does not send this output to a model automatically. Keep reviews assisted by a handpicked excerpt separate from blind benchmark scores.
