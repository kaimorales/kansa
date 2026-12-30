# Kansa v1 benchmark

Kansa found **25 of 31 high-priority issues** across 25 pull requests in 11 repositories. Of the 119 comments it would have posted, 110 earned credit.

| Metric | Kansa v1 | What we counted |
| --- | ---: | --- |
| F1 | **86.14%** | Harmonic mean of P0/P1 recall and judged precision |
| P0/P1 recall | 80.65% | 25 of 31 high-priority issues |
| Judged precision | 92.44% | 110 of 119 comments |
| Recall across all priorities | 47.90% | 80 of 167 labeled issues |
| Average API cost per run | **$1.05** | $26.21 in estimated API usage across 25 reviews |

These are internal estimates from a replay of saved reviews. The [Validation Bench leaderboard](https://validationbench.com/#leaderboard) uses a different sample and different judges, so the scores aren't directly comparable.

## What we tested

We selected pull requests from [Validation Bench v0.1](https://github.com/greptileai/validation-bench/tree/96e5d54709397244b9b21899fdb4e7fa8e823dd3). We excluded Home Assistant and cases we'd used during development, then took one PR per repository per round until we had 25.

GPT-6.2 Astra reviewed each change at high effort. When Astra returned no findings, GPT-6.2 Sol took a second look. That happened once. We set the confidence cutoff to 75% and allowed up to 12 comments per PR.

## Cost per run

We priced the recorded tokens for all 25 Astra reviews and the one Sol fallback. The median estimate was **$0.82**. Individual reviews ranged from $0.30 to $2.62. We excluded the separate grading calls.

Kansa has no per-review fee. Your provider's plan, model and cache usage determine what you pay. The [cost calculation](benchmark-data/README.md#cost-per-run) lists the rates and assumptions.

## How we scored it

**Recall** counts each labeled issue once, even if several comments describe it. We use the two highest priorities, P0 and P1, for F1. Across all priorities, Kansa found 80 of 167 issues.

**Judged precision** is the share of Kansa's 119 comments that earned credit. We removed reviewer names and shuffled the comments. GPT-6.2 Sol matched 79 comments to distinct labeled issues, including one comment it wrote during the fallback review. We credited one more P2 match after seeing its label. Three duplicate comments earned no credit.

For the remaining 36 comments, Sol and Gemini 4 Neon independently checked the code. Both accepted 30, which counted toward precision only. Neon rejected three comments Sol accepted, Sol rejected two Neon accepted, and both rejected one. None of those six earned credit.

## Check the numbers

Run this from a Kansa checkout with Python 3. It reads the published counts and makes no model calls.

```sh
python3 scripts/benchmark.py
```

The [grading record](benchmark-data/README.md) includes the exact revisions, per-PR counts, reviewer settings and comparison with stock Codex.
