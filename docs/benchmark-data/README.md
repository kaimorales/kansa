# Grading record

[Benchmark results](../benchmark.md) · [Review counts](reviews.csv) · [Finding counts](audit.csv) · [Replay decisions](replay.csv)

The v1 estimate uses 25 saved Kansa reviews. To recompute the scores and estimated API costs, run `python3 scripts/benchmark.py` from the repository root. The script uses Python's standard library and the CSV files in this directory.

## Dataset

We used [Validation Bench v0.1](https://github.com/greptileai/validation-bench/tree/96e5d54709397244b9b21899fdb4e7fa8e823dd3). Excluding Home Assistant and cases used during development left 48 eligible PRs in 11 repositories. We visited repositories alphabetically, taking the first unused PR in benchmark order from each until we had 25.

Each row in [reviews.csv](reviews.csv) gives the PR number, base and head commits, issue counts and results for all four configurations. Join the files on `task`. The `standard` columns correspond to Kansa on the results page.

## Evaluation settings

On December 29, 2026, we ran all four configurations once on each PR using [reviewer revision 72a8f63](https://github.com/kaimorales/kansa/commit/72a8f6399c487056e4ce22c78700cb9cb185ecc4). All 100 reviews completed.

| Configuration | GPT-6.2 Astra effort | GPT-6.2 Sol review | Confidence cutoff | Timeout per call |
| --- | --- | --- | ---: | ---: |
| Stock Codex | High | None | N/A | 900 s |
| Kansa | High | Empty first pass | 75% | 750 s |
| Verified | High | Every PR | 50% | 750 s |
| Deep | Extra high | Every PR | 50% | 900 s |

Stock Codex ran through `codex exec review` with the PR title and description. Kansa also supplied Git history and references to related code. We disabled the diff size filter and set the comment limit to 12. The default is 10. Sol ran at high effort. For Kansa, only one PR needed a second pass.

## Cost per run

The [usage record](usage.csv) contains one row per model call. We grouped calls by PR, including the Sol fallback on the same PR as its Astra review. We estimated **$26.21 total**, **$1.05 per review** on average and **$0.82** at the median. Grading calls are separate. The v1 replay made no model calls.

We used these standard short-context API rates in US dollars per million tokens on December 29, 2026.

| Model | Uncached input | Cached input | Output |
| --- | ---: | ---: | ---: |
| [GPT-6.2 Astra](https://developers.openai.com/api/docs/models/gpt-6.2-astra) | $8.00 | $0.40 | $40.00 |
| [GPT-6.2 Sol](https://developers.openai.com/api/docs/models/gpt-6.2-sol) | $2.00 | $0.10 | $10.00 |

For each row we multiplied each token count by its rate, added the three amounts and divided by one million. We subtracted cached tokens from total input to get uncached input. Output already includes reasoning tokens. The logs recorded no separate cache writes. We rounded only the final figures.

These estimates use totals for each CLI call, which can span multiple API requests. We couldn't check individual requests for long-context surcharges. Subscription pricing and discounts can also change what you pay.

The [homepage](https://kansa.sh/) uses [Validation Bench's published data](https://validationbench.com/validation-bench/results.mjs?v=7) for the other entries. Greptile's figures are list prices. The base models use average API costs from different samples. The chart can't establish savings on the same pull requests.

## Scoring

The grader hashed the outputs before loading the reference issues. For each PR it removed reviewer names, pooled identical comments and shuffled the list. We counted visible findings in both inline comments and review summaries. For stock Codex we counted the comments in the CLI response.

GPT-6.2 Sol matched comments to reference issues at a minimum confidence of 60%. Each distinct issue counted once for recall. For precision, the highest-confidence match earned credit for each issue, with ties going to the earlier comment. A comment covering multiple issues still counted once for precision.

Sol and Gemini 4 Neon independently checked unmatched comments against the code. Both had to agree that the comment described a real P0, P1 or P2 issue on the diff. We gave no extra credit for repeats or split decisions.

For Kansa, both judges accepted 30 of 36 unmatched comments. Sol alone accepted three, Neon alone accepted two, and both rejected one. Only the 30 comments both judges accepted earned credit.

Neon had no role in matching comments to labels. On the one PR where Sol filled in for Astra, Sol matched its own comment and a stock Codex comment to the same P1 issue (`vb-1523`). We didn't test whether Sol favored its own wording.

## V1 calculation

On December 30 we checked the Git heads, patch hashes and 75 saved Kansa decisions, then applied [source verification at 7a9ec1e](https://github.com/kaimorales/kansa/commit/7a9ec1e6dd0347c57a106678542442d32bc1cf46) to the saved responses. The model outputs, confidence thresholds and comment limits stayed fixed. There were no new model calls.

One additional Kansa finding qualified for the summary on [vLLM #47035](https://github.com/vllm-project/vllm/pull/47035). We assessed it against the known P2 label `vb-1332` after grading. The finding cites the [lookup at line 7263](https://github.com/vllm-project/vllm/blob/aa68d458ad9bbf30da6719a9eb8b0f40fe1c7800/vllm/v1/worker/gpu_model_runner.py#L7263), while the label cites the call at lines 7203 to 7206. Both identify the same missing allocation, failed lookup and remedy.

This match brings the totals to 80 labeled issues and 119 comments. Adding the 30 independently accepted comments gives 110/119 judged precision. P0/P1 recall stays at 25/31. Without credit for the post hoc match, precision would be 109/119 and F1 would be 85.77%.

The other entry in [replay.csv](replay.csv) belongs to Verified. It remains ungraded and contributes nothing to the v1 estimate. Deep had no changes.

## Original comparison

These tables describe the December 29 runs before replay. They preserve the original timings and the same grading procedure across configurations.

| Reviewer | P0/P1 found | All issues found | Judged precision | F1 | Median time |
| --- | ---: | ---: | ---: | ---: | ---: |
| Stock Codex | 24/31 | 74/167 | 108/125 | 81.66% | 93.4 s |
| Kansa | 25/31 | 79/167 | 109/118 | 86.11% | 118.2 s |
| Verified | 22/31 | 77/167 | 118/127 | 80.47% | 218.3 s |
| Deep | 24/31 | 77/167 | 128/142 | 83.30% | 374.9 s |

| Reviewer | Best matches | Repeats | Both accepted | Split decision | Both rejected | Total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Stock Codex | 74 | 2 | 34 | 10 | 5 | 125 |
| Kansa | 79 | 3 | 30 | 5 | 1 | 118 |
| Verified | 77 | 4 | 41 | 4 | 1 | 127 |
| Deep | 75 | 5 | 53 | 5 | 4 | 142 |

[Audit counts](audit.csv) separate shared and unique matches by PR. The `urgent_` columns cover P0/P1 only. The remaining columns record second passes, candidate counts, confidence scores, withheld findings and where each comment would appear.

## Limits

The CSV files let you verify the arithmetic. They omit raw comments and individual judgments. Sol participated in both reviewing and grading, and disagreements received no independent human review. Differences in model effort, context and call budgets also limit what we can attribute to any single feature.
