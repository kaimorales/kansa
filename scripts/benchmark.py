"""Recompute Kansa's v1 estimates from the published review counts."""

import csv
from pathlib import Path

DATA = Path(__file__).resolve().parents[1] / "docs" / "benchmark-data"


def rows(name):
    with (DATA / name).open(encoding="utf-8", newline="") as source:
        return list(csv.DictReader(source))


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


if __name__ == "__main__":
    main()
