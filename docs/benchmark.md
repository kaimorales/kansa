# Kansa v1 benchmark

Our v1 baseline is an internal estimate from 25 pull requests across 11 repositories. We replayed the saved reviews and assessed one additional match against a known P2 label. The [original run](#original-run) and [replay calculation](#replaying-the-citation-fix) are both available below.

| Metric | Basis | v1 estimate |
| --- | ---: | ---: |
| F1 | Harmonic mean of P0/P1 recall and judged precision | 86.14% |
| P0/P1 recall | 25 of 31 issues | 80.65% |
| Judged precision | 110 of 119 comments | 92.44% |
| Recall across all severities | 80 of 167 issues | 47.90% |

The [Validation Bench leaderboard](https://validationbench.com/#leaderboard) uses a different sample and different judges. This estimate cannot establish where Kansa would rank on that leaderboard.

## Replaying the citation fix

On December 30 we ran the saved final model responses through Kansa's [updated citation check](https://github.com/kaimorales/kansa/commit/7a9ec1e6dd0347c57a106678542442d32bc1cf46). We checked the 25 Git heads, patch hashes and 75 archived Kansa decisions before replaying all three modes. We used the original thresholds and comment limit. We made no new model calls.

| Default mode | Original run | Replay estimate |
| --- | ---: | ---: |
| Inline comments | 113 | 113 |
| Summary comments | 5 | 6 |
| Labeled issues found | 79/167 | 80/167 |
| P0/P1 found | 25/31 | 25/31 |
| Strict precision | 79/118 | 80/119 |
| Judged precision | 109/118 | 110/119 |
| F1 | 86.11% | 86.14% |

The [changed decisions](citation-replay.csv) are both on [vLLM #47035](https://github.com/vllm-project/vllm/pull/47035). All other findings retained their original dispositions. The [original per-PR counts](benchmark.csv) and [audit](review-audit.csv) still describe the December 29 run.

The default reviewer reported that a layer sharing a key/value cache skips allocation. The layout update then looks up the layer before the runner binds it to the owner. The reviewer cited [line 7263](https://github.com/vllm-project/vllm/blob/aa68d458ad9bbf30da6719a9eb8b0f40fe1c7800/vllm/v1/worker/gpu_model_runner.py#L7263), outside the diff and beyond Kansa's initial read. The fixed verifier accepted the exact quotation and placed the finding in the summary. The full sequence and the byte offsets are in the [audit notes](review-audit.md#checking-the-vllm-citation).

The original grader never saw that finding. For the replay estimate, we compared it directly with reference issue `vb-1332` (P2). The trigger, failed lookup and proposed fix match. The label cites the call site at lines 7203 to 7206. The reviewer cites the lookup inside that call. This is a post hoc assessment against a known label. It leaves the original 30 additional accepted comments unchanged. Without credit for the new match, judged precision would be 109/119 and F1 would be 85.77%.

Verified also recovered a summary comment at line 7253. It concerns a cacheless encoder group. We left it ungraded because the original judges did not assess it. Deep had no changes. The original comparison below remains the record of the full runs, including timings.

To check the default replay estimate, apply the changed rows to the original counts. The script assumes Python 3 and runs from the repository root.

```python
import csv

with open("docs/benchmark.csv", newline="") as source:
    original = {r["task"]: r for r in csv.DictReader(source)}
with open("docs/citation-replay.csv", newline="") as source:
    changes = [r for r in csv.DictReader(source) if r["mode"] == "standard"]
assert all(r["task"] in original for r in changes)

def total(column):
    return sum(int(r["standard_" + column]) for r in original.values())

assert all(r["severity"] == "P2" for r in changes)
matches = sum(bool(r["reference_issue"]) for r in changes)
precision = (total("best_matches") + matches + total("additional_accepted")) / (total("comments") + len(changes))
recall = total("p0_p1_hit") / sum(int(r["p0_p1"]) for r in original.values())
print(total("issues_hit") + matches, f"{precision:.2%}", f"{2 * precision * recall / (precision + recall):.2%}")
```

## Original run

On December 29, 2026, we compared Kansa with stock Codex on 25 pull requests. Both started with GPT-6.2 Astra at high effort. Kansa found 79 of 167 labeled issues and stock Codex found 74. The median review took about 25 seconds longer with Kansa.

The difference narrowed to one issue among the 31 highest-priority bugs. Kansa found 25 and Codex found 24. We also ran the same PRs through two configurations that check every review with a second model.

| Reviewer | P0/P1 found | All issues found | Strict precision | Judged precision | F1 | Median time |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Stock Codex | 24/31 | 74/167 | 74/125 | 108/125 | 81.66% | 93.4 s |
| Kansa | 25/31 | 79/167 | 79/118 | 109/118 | 86.11% | 118.2 s |
| Verified | 22/31 | 77/167 | 77/127 | 118/127 | 80.47% | 218.3 s |
| Deep | 24/31 | 77/167 | 75/142 | 128/142 | 83.30% | 374.9 s |

These are local results. We didn't run Greptile, Devin or CodeRabbit on this sample, so the numbers can't establish where Kansa would place on the [public leaderboard](https://validationbench.com/#leaderboard).

## How we selected the pull requests

We started with [Validation Bench v0.1](https://github.com/greptileai/validation-bench/tree/96e5d54709397244b9b21899fdb4e7fa8e823dd3) and excluded Home Assistant and cases we'd already used in earlier experiments. That left 48 eligible PRs in 11 repositories.

We took the first unused case in benchmark order from each repository, visiting repositories alphabetically. We repeated that process until we had 25. The [CSV](benchmark.csv) lists the task ID, PR number and exact base and head commits for every case.

## What ran

We used [revision 72a8f63](https://github.com/kaimorales/kansa/commit/72a8f6399c487056e4ce22c78700cb9cb185ecc4), when Kansa was called Verdict. We scored one completed review per configuration per PR. All 100 completed, and we used those saved outputs for this report.

| Configuration | First pass | When GPT-6.2 Sol ran | Minimum confidence |
| --- | --- | --- | ---: |
| Stock Codex | Astra high via `codex exec review` | Never during review | N/A |
| Kansa (`standard`) | Astra high | Only on an empty first pass | 0.75 |
| Verified | Astra high | Every PR | 0.50 |
| Deep | Astra xhigh | Every PR | 0.50 |

Stock Codex received the PR title and description as developer instructions. Kansa also supplied Git history and references to related code. In the default mode, Sol ran only on [dotnet/runtime#132807](https://github.com/dotnet/runtime/pull/132807). Both reviewers ultimately found the one P0/P1 issue there.

For Kansa we set `max_comments = 12` (the default is 10) and disabled the diff size filter. Sol ran at high effort. We allowed 750 seconds per model call, or 900 for Deep. Stock Codex had a 900-second timeout. The runs differed in more than the context each reviewer saw, so we can't attribute the difference to Git history alone.

## How we graded the comments

The grading script hashed each output before it loaded the reference issues. For each PR it removed reviewer names, pooled identical comments and shuffled the list. For Kansa we counted every visible finding, including summary findings. For stock Codex we counted the findings in the CLI response.

GPT-6.2 Sol at high effort matched the comments to the labeled issues. We accepted matches with confidence of at least 0.60. This threshold applies to the grader's decision about a match. The thresholds in the configuration table apply to the reviewer's decision to report a finding.

For **recall**, each matched issue counts once. For **strict precision**, each issue gives credit to its highest-confidence match, with ties going to the earlier comment in that review. A single comment can cover multiple issues, which is why Deep found 77 issues with 75 credited comments.

### What happened to the other comments

A reviewer can find a real bug that the reference list missed. We asked GPT-6.2 Sol and Gemini 4 Neon to check each unmatched comment independently against the code. For **judged precision**, both had to agree it described a real P0, P1 or P2 issue on the diff. We gave no additional credit for repeats or split decisions.

| Reviewer | Best matches | Repeats | Both accepted | Split decision | Both rejected | Total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Stock Codex | 74 | 2 | 34 | 10 | 5 | 125 |
| Kansa | 79 | 3 | 30 | 5 | 1 | 118 |
| Verified | 77 | 4 | 41 | 4 | 1 | 127 |
| Deep | 75 | 5 | 53 | 5 | 4 | 142 |

For Kansa, 79 of 118 comments earned credit against a label. Of the 36 unmatched comments, both judges accepted 30. That brings judged precision to 109/118 (92.37%) while strict precision stays at 79/118 (66.95%). Those extra 30 comments never enter the recall calculation.

## Recompute the scores

Save the [per-PR counts](benchmark.csv) and run this from the repository root with Python 3. Sum the counts across PRs before dividing. Averaging the percentages for each PR would give a one-issue change the same weight as a change with ten issues.

```python
import csv

with open("docs/benchmark.csv", newline="") as source:
    rows = list(csv.DictReader(source))

def total(column):
    return sum(int(row[column]) for row in rows)

for reviewer in ("stock", "standard", "verified", "deep"):
    prefix = reviewer + "_"
    comments = total(prefix + "comments")
    matched = total(prefix + "best_matches")
    precision = (matched + total(prefix + "additional_accepted")) / comments
    recall = total(prefix + "p0_p1_hit") / total("p0_p1")
    overall = total(prefix + "issues_hit") / total("issues")
    f1 = 2 * precision * recall / (precision + recall)
    print(reviewer, f"F1 {f1:.2%}, P0/P1 recall {recall:.2%}, overall {overall:.2%}, "
          f"precision {precision:.2%}, strict {matched / comments:.2%}")
```

The CSV uses `standard` for the Kansa row. It lets you check the arithmetic but omits the raw comments and individual judgments. Sol helped review some PRs and also graded the results, so its preferences could affect the scores. No independent human review settled disagreements.

Across all severities, Kansa found more issues than stock Codex on six PRs and fewer on three. They found the same number on the other 16. A different set of repositories or a second run could change the order.
