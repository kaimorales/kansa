# Verdict field trial

The question is whether reviewers find concrete regressions in merged application changes. This is an enriched sample of public PRs. It cannot measure the prevalence of bugs or absolute recall on GitHub.

## Frozen design

[The manifest](cases.json) pins the reviewed revision, reconstructed diff base, patch SHA-256, PR number, review permalink, inline comment permalinks, and eventual head. No source code, comment bodies, credentials or provider responses are checked in.

- 100 distinct patches from eight repositories, with reviews dated August–December 2026. The sample contains 50 cases with historical Greptile inline comments and 50 without. Repository mix varies sharply by group. For example, Arcane accounts for 27 of the quiet cases.
- Discovery used public merged PRs reviewed by greptile-apps. The reviewed commit came from a linked review summary or auto-approval metadata. We associated nearby top-level inline comments with a single review submission. Some earlier candidates used a ten-minute time window, later candidates two minutes. Public comments can be edited or deleted. Association by timestamp is imperfect.
- The pool favors small patches with code, at most 22 changed paths and approximately 100 to 50,000 patch bytes before normalizing index lines. Sensitive subject areas and infrastructure-only patches were excluded during screening. Cases were sampled round-robin by repository within each stratum, ordered by seeded digest. This is a convenience sample.
- A single-commit change at its final head uses its first parent. Other changes use the merge base of the recorded base and the reviewed commit. GitHub's original base at review time can differ. The digest pins the replay patch, not Greptile's internal input.
- Each PR gets one Neon and one Helium check at medium effort. A preselected 10 cases per stratum also get both patch-only checks. Order is shuffled deterministically. The pilot used Verdict revision `2f38363830b4264343e35f811c330a9682fd530d`, 150 seconds per review, default confidence threshold 0.75, zero escalation, and up to six concurrent reviews.
- Full checks receive Verdict's repository evidence, changed-line index and checkout, with shallow Git history. Patch-only checks run in a separate directory with just the patch, the same basic instructions, commit metadata, output schema and Verdict filtering. This measures the combined value of that extra context. It does **not** compare against a raw model or isolate Git history alone. The hosted product may have different context, prompts and runtime limits.

## Replay

Requires Git, Python 3.10+, a Unix-like machine, the Verdict binary, and an authenticated Antigravity CLI for live runs. Use a disposable environment appropriate for reviewing untrusted public code. The CLI sandbox, disabled Git hooks and review instructions are additional precautions. Do not run project scripts or install dependencies from the snapshots.

From the Verdict root, plan the full run locally, or fetch and verify one case without calling a model.

```sh
python3 lab/field/replay.py target/field --cases 100
python3 lab/field/replay.py target/field --prepare --cases 1
python3 -m unittest discover -s lab/field
```

The next command **uses subscription quota**. Start small. Check the output directory is new for each configuration. The runner resumes valid decisions in place and leaves a separate log for each attempt. Record failures before retrying. A full 100-case run makes 240 calls.

```sh
cargo build --locked --release
python3 lab/field/replay.py target/field --run --verdict target/release/verdict --agy agy --cases 2 --jobs 2
```

The runner fetches public Git snapshots and calls only `verdict check` with `dry_run=true`. It cannot post reviews through GitHub. If an old object is no longer accessible, the patch bytes differ, or a model alias changes, report the missing case. Never substitute the current PR head.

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

Only unwithheld **inline** Verdict findings and historical **inline** comments enter the comparison. Summary-only feedback and withheld findings are counted separately where available. Missing decisions are never clean reviews. The primary comparison (`main`) uses cases with both full decisions. The control comparison (`controls`) requires all four decisions. Report `available` separately to disclose what each system delivered even when another timed out. These arms have different case mixes. The secondary `within_model` comparison uses each model's complete control pairs. Completion counts are unpaired, all other arm counts and medians are paired. Wall time includes local checkout and model calls. Historical review latency is unknown.

Quality totals appear only after every paired claim has a grade. Pairwise arrays mean left-only, shared and right-only distinct confirmed issues. The union excludes unknown misses by all reviewers. A subsequent edit can support an assessment but cannot prove a bug by itself. Never infer correctness, precision or superiority from raw comment volume.
