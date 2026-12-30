"""Offline comparison of revision-checked Kansa decisions and archived inline reviews."""

import argparse
import hashlib
import hmac
import json
import math
import re
import secrets
from pathlib import Path
from statistics import median

MODELS = {"neon": "gemini-4-neon (medium)", "helium": "gemini-helium (medium)"}
MANIFEST = Path(__file__).with_name("cases.json")


def read(path):
    return json.loads(path.read_text(encoding="utf8"))


def manifest(path=MANIFEST):
    rows = read(path)
    for field in ("id", "digest", "proof"):
        if len({r[field] for r in rows}) != len(rows):
            raise ValueError(f"duplicate {field}")
    for r in rows:
        if not re.fullmatch(r"[a-zA-Z0-9_.-]+-\d+", r["id"]):
            raise ValueError("bad case id")
        for field, size in (
            ("sha", 40),
            ("ancestor", 40),
            ("final", 40),
            ("digest", 64),
        ):
            if not re.fullmatch(rf"[0-9a-f]{{{size}}}", r[field]):
                raise ValueError(f"invalid {field} for {r['id']}")
        prefix = f"https://github.com/{r['repo']}/pull/{r['n']}#"
        if not all(s.startswith(prefix) for s in [r["proof"], *r["comments"]]):
            raise ValueError("wrong reference PR")
    return rows


def decision(path, row, model):
    d = read(path)
    if (d["head"], d["base"], d["model"], d["escalated"]) != (
        row["sha"],
        row["ancestor"],
        MODELS[model],
        False,
    ):
        raise ValueError(f"stale or mixed decision {path}")
    if not isinstance(d["items"], list) or not (0 < d["wall_seconds"] < math.inf):
        raise ValueError(f"invalid timing or items {path}")
    return d


def clean(s):
    # Only remove the review service's badge. Tag-shaped code can be the repro.
    s = re.sub(
        r'^\s*<a href="#"><img [^>]*src="https://greptile-static-assets\.s3\.amazonaws\.com/badges/[^"]+"[^>]*></a>',
        "",
        s,
        flags=re.IGNORECASE,
    )
    s = re.split(r"<details|\x60\x60\x60suggestion", s, flags=re.IGNORECASE)[0]
    s = re.sub(
        r"\b(?:greptile|neon|helium|gemini|verdict|kansa)\b",
        "[reviewer]",
        s,
        flags=re.IGNORECASE,
    )
    return " ".join(s.replace("**", "").split())


def packet(row, arm, index, item, salt):
    data = {
        "case": row["id"],
        "path": item["path"],
        "line": item.get("line"),
        "claim": clean(item.get("title", "") + " " + item["body"]),
    }
    if not data["claim"]:
        raise ValueError(f"empty claim for {row['id']}")
    raw = json.dumps([row["digest"], arm, index, data], sort_keys=True).encode()
    data["id"] = hmac.digest(salt, raw, "sha256").hex()[:16]
    return data


def collect(root, rows, archive, salt):
    ledger, blind = {}, []
    for row in rows:
        name = row["id"]
        patch = root / "patches" / (name + ".diff")
        if hashlib.sha256(patch.read_bytes()).hexdigest() != row["digest"]:
            raise ValueError(f"patch mismatch {name}")
        record = ledger[name] = {}
        ref = archive[name]
        if (
            ref["sha"] != row["sha"]
            or [x["url"] for x in ref["inline"]] != row["comments"]
        ):
            raise ValueError(f"incorrect historical review {name}")
        arms = {"archived": ref["inline"]}
        for model in MODELS:
            for suffix in ("", "-patch") if row["control"] else ("",):
                arm = model + suffix
                path = root / "results" / f"{name}.{arm}.json"
                if not path.is_file():
                    continue
                d = decision(path, row, model)
                active = [i for i in d["items"] if i["withheld"] is None]
                arms[arm] = [i["finding"] for i in active if i["inline"]]
                record[arm] = {
                    "seconds": d["wall_seconds"],
                    "withheld": len(d["items"]) - len(active),
                    "summary_only": sum(not i["inline"] for i in active),
                }
        for arm, items in arms.items():
            claims = [packet(row, arm, i, item, salt) for i, item in enumerate(items)]
            record.setdefault(arm, {})["ids"] = [c["id"] for c in claims]
            blind.extend(claims)
    if len({c["id"] for c in blind}) != len(blind):
        raise ValueError("blind ID collision")
    return ledger, sorted(blind, key=lambda x: (x["case"], x["id"]))


def score(ledger, names, arms, grades):
    paired = [n for n in names if all(a in ledger[n] for a in arms)]
    result = {"eligible": len(names), "paired": len(paired), "arms": {}}
    for arm in arms:
        samples = [ledger[n][arm] for n in paired]
        claims = [(n, k) for n in paired for k in ledger[n][arm]["ids"]]
        ids = [k for _, k in claims]
        stats = result["arms"][arm] = {
            "completed": sum(arm in ledger[n] for n in names),
            "with_inline": sum(bool(v["ids"]) for v in samples),
            "inline": len(ids),
            "ungraded": sum(i not in grades for i in ids),
        }
        if samples and arm != "archived":
            stats["median_seconds"] = round(median(v["seconds"] for v in samples), 2)
            for key in ("withheld", "summary_only"):
                stats[key] = sum(v[key] for v in samples)
    if not paired or any(a["ungraded"] for a in result["arms"].values()):
        return result
    confirmed = {}
    for arm in arms:
        seen = set()
        counts = {"confirmed": 0, "contradicted": 0, "uncertain": 0, "outside": 0}
        for n in paired:
            for i in ledger[n][arm]["ids"]:
                g = grades[i]
                if not g["reason"].strip():
                    raise ValueError(f"missing evidence {i}")
                counts[g["status"]] += 1
                if g["status"] == "confirmed":
                    if not g["issue"].strip():
                        raise ValueError(f"missing issue ID {i}")
                    seen.add((n, g["issue"]))
        confirmed[arm] = seen
        result["arms"][arm].update(
            counts, distinct=len(seen), duplicates=counts["confirmed"] - len(seen)
        )
    for arm, bugs in confirmed.items():
        result["arms"][arm]["cases_with_confirmed"] = len({name for name, _ in bugs})
    result["confirmed_union"] = len(set.union(*confirmed.values()))
    result["pairwise"] = {
        f"{a} / {b}": [
            len(confirmed[a] - confirmed[b]),
            len(confirmed[a] & confirmed[b]),
            len(confirmed[b] - confirmed[a]),
        ]
        for i, a in enumerate(arms)
        for b in arms[i + 1 :]
    }
    return result


def run(root, grades):
    rows = manifest()
    archive = {r["id"]: r for r in read(root / "frozen.json")}
    if set(archive) - {r["id"] for r in rows}:
        raise ValueError("unknown archived case")
    rows = [r for r in rows if r["id"] in archive]
    if not rows:
        raise ValueError("empty archive")
    key = root / "judge.key"
    if not key.exists():
        with key.open("xb") as f:
            key.chmod(0o600)
            f.write(secrets.token_bytes(32))
    ledger, blind = collect(root, rows, archive, key.read_bytes())
    (root / "blind.json").write_text(json.dumps(blind, indent=2) + "\n")
    (root / "ledger.json").write_text(json.dumps(ledger, indent=2) + "\n")
    if grades.keys() - {x["id"] for x in blind}:
        raise ValueError("stale grade")
    report = {"main": score(ledger, list(ledger), ["archived", *MODELS], grades)}
    controls = [r["id"] for r in rows if r["control"]]
    report["controls"] = score(
        ledger, controls, [*MODELS, *(m + "-patch" for m in MODELS)], grades
    )
    report["available"] = {
        arm: score(ledger, list(ledger), [arm], grades)["arms"][arm]
        for arm in ("archived", *MODELS)
    }
    report["within_model"] = {
        model: score(ledger, controls, [model, model + "-patch"], grades)
        for model in MODELS
    }
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--grades", type=Path)
    args = parser.parse_args()
    print(
        json.dumps(run(args.root, read(args.grades) if args.grades else {}), indent=2)
    )
