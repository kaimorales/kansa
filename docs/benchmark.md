# Local review benchmark

On December 29, 2026, we ran four reviewers on the same 25 pull requests from 11 repositories. Standard found more labeled issues than stock Codex on six PRs, fewer on three and the same number on 16. The difference on high-priority issues was one issue.

This was an independent local run on a subset of [Validation Bench](https://github.com/greptileai/validation-bench/tree/96e5d54709397244b9b21899fdb4e7fa8e823dd3). We did not run Greptile, Devin or CodeRabbit. These results do not establish an official leaderboard position.

| Reviewer | P0/P1 found | All issues found | Best matches / comments | Median time |
| --- | ---: | ---: | ---: | ---: |
| Stock Codex | 24/31 | 74/167 | 74/125 | 93 s |
| Standard | 25/31 | 79/167 | 79/118 | 118 s |
| Verified | 22/31 | 77/167 | 77/127 | 218 s |
| Deep | 24/31 | 77/167 | 75/142 | 375 s |

## What ran

- The tested revision was [72a8f63](https://github.com/kaimorales/kansa/commit/72a8f6399c487056e4ce22c78700cb9cb185ecc4), before the rename from Verdict. No new model runs were used to prepare this summary.
- We excluded Home Assistant and previously used cases, then selected 25 tasks round-robin across the remaining repositories in alphabetical order. The [CSV](benchmark.csv) identifies each task, PR, head and base. All 100 review runs completed.
- The baseline used `codex exec review` with the benchmark instructions and `gpt-6.2-astra` at high effort. Kansa used that primary model and supplied Git history, source references and PR context. Deep used xhigh effort. Standard called `gpt-6.2-sol` at high effort on the one empty first pass. Verified and Deep called it on every PR.
- Kansa used a **12-comment cap**. The shipped default is 10. We disabled the diff size filter and allowed 750 seconds per call, or 900 for Deep. The runs used different amounts of inference and time. This experiment does not isolate the effect of context.

## How to read the counts

The grading script hashed each review output before loading reference labels. It pooled and shuffled comments per PR without reviewer names. A model (`gpt-6.2-sol`, high effort) matched comments to labeled issues using a confidence threshold of 0.60. The same model also participated in Kansa reviews, which is a possible source of grading bias.

For recall, sum the issues found and divide by the total number of labeled issues. For strict precision, each issue awards credit to its highest-scoring comment, breaking ties by review order. Count distinct credited comments and divide by all visible comments. One comment can cover multiple issues. A real finding missing from the labels earns no credit, so unmatched comments can include valid reports.

### Judged precision

Some comments identify issues absent from the labels. GPT-6.2 Sol and Gemini 4 Neon checked unmatched comments against the code. Both models had to classify the issue as real, on the diff and P0, P1 or P2. A split decision, a rejection, or a repeated report earns no additional credit. This is a model judgment, with no independent human adjudication.

| Reviewer | Best label matches | Additional comments accepted by both models | Judged precision |
| --- | ---: | ---: | ---: |
| Stock Codex | 74 | 34 | 108/125 (86.4%) |
| Standard | 79 | 30 | 109/118 (92.4%) |
| Verified | 77 | 41 | 118/127 (92.9%) |
| Deep | 75 | 53 | 128/142 (90.1%) |

To reproduce judged precision from the CSV, sum the reviewer’s `best_matches` and `additional_accepted` columns and divide by its total `comments`. The additional comments do not count toward recall. For Standard, 79 of 118 comments (66.9%) matched the labels under strict precision. Both models accepted 30 of 36 unmatched comments. The remaining three comments repeated a labeled issue.

The CSV allows readers to recompute the totals. It excludes raw model responses and individual judgments, so it cannot independently establish whether each match was correct. This is a small, single-run sample. Model variation or a different mix of repositories could change the ordering.
