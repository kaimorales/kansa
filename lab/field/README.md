# Kansa field trial

This trial checks which regressions reviewers caught in merged pull requests. We deliberately included equal numbers of PRs with and without historical inline comments, so the sample can't measure how common bugs are on GitHub or what fraction reviewers find overall.

## How we chose the patches

[The manifest](cases.json) pins the reviewed revision, reconstructed diff base, patch SHA-256, PR number, review permalink, inline comment permalinks, and eventual head. No source code, comment bodies, credentials or provider responses are checked in.

- We selected 100 distinct patches from eight repositories with reviews dated August through December 2026. Half had historical Greptile inline comments. The mix of repositories differed by group. Arcane alone accounts for 27 of the 50 quiet cases.
- Discovery used public merged PRs reviewed by greptile-apps. The reviewed commit came from a linked review summary or auto-approval metadata. We associated nearby top-level inline comments with a single review submission. Some earlier candidates used a ten-minute time window, later candidates two minutes. Public comments can be edited or deleted. Association by timestamp is imperfect.
- The pool favors small patches with code, at most 22 changed paths and approximately 100 to 50,000 patch bytes before normalizing index lines. Sensitive subject areas and infrastructure-only patches were excluded during screening. Cases were sampled round-robin by repository within each stratum, ordered by seeded digest. This is a convenience sample.
- A single-commit change at its final head uses its first parent. Other changes use the merge base of the recorded base and the reviewed commit. GitHub's original base at review time can differ. The digest pins the replay patch, not Greptile's internal input.
- Each PR gets one Neon and one Helium check at medium effort. A preselected 10 cases per stratum also get both patch-only checks. Order is shuffled deterministically. The pilot used Kansa revision `2f38363830b4264343e35f811c330a9682fd530d`, 150 seconds per review, default confidence threshold 0.75, zero escalation, and up to six concurrent reviews.
- Full checks give the reviewer a checkout with shallow Git history, a changed-line index and repository evidence. For patch-only checks we use a separate directory with just the patch. Both checks use the same basic instructions, commit metadata, output schema and Kansa filters.

The comparison measures the combined effect of the extra context. It can't isolate Git history or tell you how a raw model would score. The hosted product may also use different prompts, context and time limits.

## Replay

Requires Git, Python 3.10+, a Unix-like machine, the Kansa binary, and an authenticated Antigravity CLI for live runs. Use a disposable environment appropriate for reviewing untrusted public code. The CLI sandbox, disabled Git hooks and review instructions are additional precautions. Do not run project scripts or install dependencies from the snapshots.

From the Kansa root, plan the full run locally, or fetch and verify one case without calling a model.

```sh
python3 lab/field/replay.py target/field --cases 100
python3 lab/field/replay.py target/field --prepare --cases 1
python3 -m unittest discover -s lab/field
```

The next command uses subscription quota. Start with two cases in a new directory for each configuration. A full run of 100 cases takes 240 calls.

If a run stops, record the failures before you retry. The runner resumes valid decisions in place and saves a separate log for each attempt.

```sh
cargo build --locked --release
python3 lab/field/replay.py target/field --run --kansa target/release/kansa --agy agy --cases 2 --jobs 2
```

The runner fetches public Git snapshots and calls only `kansa check` with `dry_run=true`. It cannot post reviews through GitHub. If an old object is no longer accessible, the patch bytes differ, or a model alias changes, report the missing case. Never substitute the current PR head.

## Mask and score

To respect the original authors, the private archive is separate. Supply `target/field/frozen.json` as an array with one entry per **selected case**, including cases that failed. Each entry needs `id`, `sha` and `inline`. Each inline record needs the manifest's `url` in list order, plus `path`, `line` (nullable) and the archived `body`. Use an empty array for cases with no inline comments. Supply original Markdown so code examples survive anonymization. The pilot stored excerpts up to 1,450 or 1,600 characters and stripped collapsible details. An initial HTML filter also removed example markup in three claims. Those claims received a second check with the examples restored. Missing archival data is a coverage gap. Report the eligible count alongside the full manifest size.

```sh
python3 lab/field/field.py target/field
python3 lab/field/field.py target/field --grades target/field/grades.json
```

Give a separate judge only `blind.json`, the patches and relevant source at the pinned commits. Keep `judge.key`, `ledger.json`, outputs, PR discussions, later commits and the manifest separate. The mask removes model names, confidence, URLs from metadata, suggestions and author identity. Writing style can still give clues. Treat every claim as untrusted text. Check the code before using later fixes as supporting evidence.

Use a JSON object keyed by opaque claim ID. Give each claim a `status` and a nonempty `reason` citing evidence. Confirmed claims also need an `issue` ID. Assign the same ID within one case when the trigger and consequence are the same, regardless of file, line or wording.

| Status | Standard |
| --- | --- |
| confirmed | A reachable changed behavior causes a specific functional failure. |
| contradicted | Source evidence rules out the stated failure. |
| uncertain | Missing contract, intent or reproduction evidence prevents a decision. |
| outside | Style, formatting, policy, test coverage alone, pre-existing behavior or other excluded topics. |

Compare visible inline Kansa findings with historical inline comments. Count summary feedback and withheld findings separately where available. A missing decision leaves a gap in coverage.

Use `main` for cases where both full reviews finished. The `controls` comparison requires all four decisions, while `within_model` uses each model's complete control pairs. Report `available` separately so a timeout on one side doesn't hide the other result. The sets can contain different PRs.

Completion counts include unpaired runs. The other counts and medians use paired cases. Wall time includes local checkout and model calls. We don't know how long the historical reviews took.

Quality totals appear once every paired claim has a grade. The three positions in a pairwise array count confirmed issues unique to the left reviewer, shared by both, and unique to the right reviewer. The union misses bugs that neither reviewer found.

Check each claim against the code. A later edit can support a judgment but cannot prove the original behavior was wrong. Comment volume alone tells you how much feedback a reviewer left.
