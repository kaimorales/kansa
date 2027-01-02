"""Export one completed named-mode Kansa decision to Validation Bench v0.1."""
import argparse
import json
import os
from pathlib import Path
import re
import sys
import tempfile


SEVERITIES = {"critical": "P0", "high": "P1", "medium": "P2", "low": None}


def nonempty(value):
    if not isinstance(value, str) or not value.strip():
        raise ValueError("missing or empty text in decision")
    return value.strip()


def comments(decision):
    """Preserve order and every visible claim, even without a verified line."""
    if decision["verdict"] not in ("approve", "comment", "request_changes"):
        raise ValueError("invalid verdict")
    nonempty(decision["summary"])
    if not isinstance(decision["items"], list):
        raise ValueError("expected a completed review")
    result = []
    for item in decision["items"]:
        if item["withheld"] is not None:
            nonempty(item["withheld"])
            continue
        finding = item["finding"]
        title = nonempty(finding["title"])
        body = nonempty(finding["body"])
        row = {"file_path": nonempty(finding["path"]), "body": f"{title}\n\n{body}"}
        if type(item["line_verified"]) is not bool:
            raise ValueError("invalid line verification")
        if item["line_verified"]:
            line = finding["line"]
            if type(line) is not int or line <= 0:
                raise ValueError("invalid verified line")
            row.update(start_line=line, end_line=line)
        severity = SEVERITIES[finding["severity"]]
        if severity:
            row["severity"] = severity
        result.append(row)
    return result


def validated_comments(decision, context, mode):
    aliases = {"fast": "standard"}
    if mode not in ("standard", "fast", "verified", "deep") or (
        aliases.get(decision["mode"], decision["mode"]) != aliases.get(mode, mode)
    ):
        raise ValueError("unexpected review mode")
    for field in ("head", "base"):
        if not re.fullmatch("[0-9a-f]{40}", decision[field]):
            raise ValueError("invalid Git revision")
    if (
        type(decision["pr"]) is not int
        or decision["pr"] <= 0
        or type(context["pr"]) is not int
        or decision["pr"] != context["pr"]
        or nonempty(decision["repo"]).lower() != nonempty(context["repo"]).lower()
        or decision["head"] != context["head_sha"]
        or decision["base"] != context["merge_base_sha"]
        or decision["title"] != context["title"]
    ):
        raise ValueError("decision does not match pinned PR context")
    return comments(decision)


def export(decision, context, mode, destination):
    rows = validated_comments(decision, context, mode)
    # A grader must never see half a file or an overwritten previous attempt.
    with tempfile.NamedTemporaryFile(dir=destination.parent) as tmp:
        tmp.write(json.dumps({"comments": rows}, ensure_ascii=False, indent=2).encode())
        tmp.flush()
        os.link(tmp.name, destination)
    print(f"{mode}: {len(rows)} comments, {len(decision['items']) - len(rows)} withheld, "
          f"verdict={decision['verdict']}", file=sys.stderr)


def unique_fields(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("duplicate JSON field")
    return fields


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", required=True, choices=["standard", "fast", "verified", "deep"])
    parser.add_argument("--pr-context", required=True, type=Path)
    parser.add_argument("decision", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    try:
        decision = json.loads(args.decision.read_bytes(), object_pairs_hook=unique_fields)
        context = json.loads(args.pr_context.read_bytes(), object_pairs_hook=unique_fields)
        export(decision, context, args.mode, args.output)
    except (KeyError, ValueError, OSError, TypeError) as error:
        parser.exit(1, f"Export failed: {error}\n")


if __name__ == "__main__":
    main()
