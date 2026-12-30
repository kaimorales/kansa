# Kansa v1 benchmark

Kansa found **25 of 31 high-priority issues** across 25 pull requests in 11 repositories. Of the 119 comments it would have posted, 110 earned credit.

| Metric | Kansa v1 | What we counted |
| --- | ---: | --- |
| F1 | **86.14%** | Harmonic mean of P0/P1 recall and judged precision |
| P0/P1 recall | 80.65% | 25 of 31 high-priority issues |
| Judged precision | 92.44% | 110 of 119 comments |
| Recall across all priorities | 47.90% | 80 of 167 labeled issues |

These are internal estimates from a replay of saved reviews. The [Validation Bench leaderboard](https://validationbench.com/#leaderboard) uses a different sample and different judges, so the scores aren't directly comparable.

## What we tested

We selected pull requests from [Validation Bench v0.1](https://github.com/greptileai/validation-bench/tree/96e5d54709397244b9b21899fdb4e7fa8e823dd3). We excluded Home Assistant and cases we'd used during development, then took one PR per repository per round until we had 25.

GPT-6.2 Astra reviewed each change at high effort. When Astra returned no findings, GPT-6.2 Sol took a second look. That happened once. We set the confidence cutoff to 75% and allowed up to 12 comments per PR.

## How we scored it

**Recall** counts each labeled issue once, even if several comments describe it. We use the two highest priorities, P0 and P1, for F1. Across all priorities, Kansa found 80 of 167 issues.

**Judged precision** gives credit for comments that match a label or that both judges accept. Of the 119 comments, 80 matched labeled issues, including one P2 match we assessed after seeing the label. GPT-6.2 Sol and Gemini 4 Neon independently accepted another 30 comments after checking the code. Those 30 count toward precision only.

## Check the numbers

Run this from a Kansa checkout with Python 3. It reads the published counts and makes no model calls.

```sh
python3 scripts/benchmark.py
```

The [grading record](benchmark-data/README.md) includes the exact revisions, per-PR counts, reviewer settings and comparison with stock Codex.
