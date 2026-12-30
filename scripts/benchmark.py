"""Recompute Kansa's v1 estimates from the published review counts."""

import csv
from decimal import Decimal
from pathlib import Path
from statistics import median

DATA = Path(__file__).resolve().parents[1] / "docs" / "benchmark-data"
# Standard USD per million tokens, in usage.csv column order.
RATES = {
    "gpt-6.2-astra": (8, Decimal("0.40"), 40),
    "gpt-6.2-sol": (2, Decimal("0.10"), 10),
}


def rows(name):
    with (DATA / name).open(encoding="utf-8", newline="") as source:
        return list(csv.DictReader(source))


def review_costs(tasks):
    costs = dict.fromkeys(tasks, Decimal(0))
    seen = {model: set() for model in RATES}
    for row in rows("usage.csv"):
        task, model = row["task"], row["model"]
        counts = [int(row[key]) for key in ("uncached_input", "cached_input", "output")]
        if (task not in tasks or model not in RATES or task in seen[model]
                or min(counts) < 0 or not sum(counts)):
            raise ValueError(f"Invalid review usage for {task} ({model})")
        seen[model].add(task)
        costs[task] += sum(n * rate for n, rate in zip(counts, RATES[model])) / 1_000_000
    fallbacks = {row["task"] for row in rows("audit.csv") if int(row["second_pass"])}
    if seen["gpt-6.2-astra"] != tasks or len(fallbacks) != 1 or seen["gpt-6.2-sol"] != fallbacks:
        raise ValueError("Expected one Astra review per PR and one Sol fallback overall")
    return list(costs.values())


def main():
    reviews = rows("reviews.csv")
    changes = [row for row in rows("replay.csv") if row["mode"] == "standard"]
    tasks = {row["task"] for row in reviews}
    # The v1 replay adds one summary finding for a previously unmatched P2.
    # A different priority or disposition would need a new recall calculation.
    if len(tasks) != len(reviews) or len(changes) != 1:
        raise ValueError("Expected distinct reviews and one v1 scoring adjustment")
    change = changes[0]
    if (change["task"] not in tasks or change["original"] != "withheld"
            or change["replay"] != "summary" or change["severity"] != "P2"
            or not change["reference_issue"]):
        raise ValueError("Unexpected v1 scoring adjustment")

    def total(field):
        return sum(int(row[field]) for row in reviews)

    def metric(label, numerator, denominator):
        ratio = numerator / denominator
        print(f"{label:<22} {ratio:7.2%}  ({numerator}/{denominator})")
        return ratio

    print(f"{len(reviews)} pull requests across {len({r['repo'] for r in reviews})} repositories")
    recall = metric("P0/P1 recall", total("standard_p0_p1_hit"), total("p0_p1"))
    matched = total("standard_best_matches") + len(changes)
    accepted = matched + total("standard_additional_accepted")
    precision = metric("Judged precision", accepted, total("standard_comments") + len(changes))
    metric("All-issue recall", total("standard_issues_hit") + len(changes), total("issues"))
    f1 = 2 * precision * recall / (precision + recall)
    print(f"{'F1':<22} {f1:7.2%}")
    costs = review_costs(tasks)
    print(f"Estimated API cost     ${sum(costs):.2f} total")
    print(f"Cost per run           ${sum(costs) / len(costs):.2f} mean, ${median(costs):.2f} median")


if __name__ == "__main__":
    main()
