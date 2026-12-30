# Review audit, December 2026

The [audit table](review-audit.csv) adds two measurements to the [25-PR comparison](benchmark.md). It records which labeled issues the reviewers had in common and what Kansa withheld before grading. We used the saved reviews and match decisions from the original run. No review was rerun or rescored for this table.

## Reading the table

Join the audit to [benchmark.csv](benchmark.csv) by `task`. Each row covers one pull request.

- `both`, `kansa_only`, `stock_only` and `neither` partition the reference issues. An issue counts for a reviewer if the original grader matched at least one of its visible comments to that issue with confidence of 0.60 or higher. The `urgent_` columns repeat the calculation for P0 and P1 only.
- `second_pass` records whether the default reviewer called Sol, using the stage log. `candidates` counts findings in the final model response before Kansa applied its filters.
- `score_N` counts candidates at exactly N percent self-reported confidence. We omitted scores with zero candidates across the sample.
- `quote_rejected` and `over_limit` count the two reasons recorded for withholding findings. `inline` and `summary` count the findings that remained. These reviews ran in dry-run mode. The counts describe where comments would have appeared.

The two sets of columns use different units. A finding may match several issues, or none. The grader only saw visible comments. An additional issue accepted by both judges contributes to judged precision and never enters the overlap counts.

## Checking the counts

Run this with Python 3 from the repository root. It verifies each row against the original totals and prints the paired counts in the order listed above. The public tables contain aggregate counts per PR. They cannot independently establish that a particular match was correct.

```python
import csv
from collections import Counter

def rows(name):
    with open("docs/" + name + ".csv", newline="") as source:
        return {r.pop("task"): Counter({k: int(v) for k, v in r.items() if v.isdigit()})
                for r in csv.DictReader(source)}

audit, original = rows("review-audit"), rows("benchmark")
assert audit.keys() == original.keys() and len(audit) == 25
keys = ("both", "kansa_only", "stock_only", "neither")
for task, a in audit.items():
    b = original[task]
    for prefix, total in [("", "issues"), ("urgent_", "p0_p1")]:
        both, kansa, stock, missed = [a[prefix + k] for k in keys]
        assert both + kansa + stock + missed == b[total]
        assert both + kansa == b["standard_" + total + "_hit"]
        assert both + stock == b["stock_" + total + "_hit"]
    visible = a["inline"] + a["summary"]
    assert visible == b["standard_comments"]
    assert visible + a["quote_rejected"] + a["over_limit"] == a["candidates"]
    assert sum(v for k, v in a.items() if k.startswith("score_")) == a["candidates"]

counts = sum(audit.values(), Counter())
for prefix in ("", "urgent_"):
    print([counts[prefix + k] for k in keys])
print(counts)
```

## Checking the vLLM citation

The archived reviewer cited `gpu_model_runner.py` line 7263. Kansa recorded a source mismatch. Run the following from a vLLM checkout containing the [reviewed commit](https://github.com/vllm-project/vllm/blob/aa68d458ad9bbf30da6719a9eb8b0f40fe1c7800/vllm/v1/worker/gpu_model_runner.py#L7263). It reads the committed blob directly.

```python
import subprocess

head = "aa68d458ad9bbf30da6719a9eb8b0f40fe1c7800"
path = "vllm/v1/worker/gpu_model_runner.py"
blob = subprocess.check_output(["git", "show", head + ":" + path])
lines = blob.splitlines(keepends=True)
assert lines[7262].strip() == b"kv_cache = kv_caches[layer_name]"
print(len(blob), len(b"".join(lines[:7262])), blob[:128 * 1024].count(b"\n"))
```

The file contains 338,995 bytes. Line 7263 starts at byte offset 322,651. The [source reader](https://github.com/kaimorales/kansa/blob/72a8f6399c487056e4ce22c78700cb9cb185ecc4/src/context.rs#L24-L51) retained 2,930 complete lines. The [citation check](https://github.com/kaimorales/kansa/blob/72a8f6399c487056e4ce22c78700cb9cb185ecc4/src/decision.rs#L133-L164) could also accept an exact line from the diff. The hunk ended before line 7263.

In a separate offline replay, we placed just the base and head versions of that file in a temporary Git repository. A fixed reviewer supplied the archived finding to `kansa check`. The check withheld the original citation. Changing the line number and quote to the call on line 7206 produced an inline finding. This tests citation handling only. We did not execute the GPU workload. After the [citation fix](benchmark.md#replaying-the-citation-fix), the same replay accepted line 7263 in the summary and retained line 7206 inline. The original scores above are unchanged.
