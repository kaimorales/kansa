"""Prepare pinned PR context or export a completed Standard review for GitHub ReviewBench."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

from lab.validation import unique_fields, validated_comments


def context(pr, checkout):
    repo = pr["nwo"]
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo) or pr["repo"] != f"https://github.com/{repo}":
        raise ValueError("inconsistent GitHub repository")
    if type(pr["pr_number"]) is not int or not 0 < pr["pr_number"] < 2**63:
        raise ValueError("invalid PR number")
    for key in ("base", "head"):
        if not re.fullmatch("[0-9a-f]{40}", pr[key]):
            raise ValueError(f"invalid {key} revision")

    if not isinstance(pr["title"], str) or not pr["title"].strip():
        raise ValueError("missing PR title")
    title = pr["title"].strip()
    if re.search(r"[\x00-\x1f\x7f-\x9f]", title):
        raise ValueError("invalid PR title")
    body = pr.get("body")
    if body is not None and (not isinstance(body, str) or "\0" in body):
        raise ValueError("invalid PR body")

    def git(*args):
        return subprocess.check_output(
            ["git", *args], cwd=checkout, text=True, env=dict(os.environ, GIT_NO_LAZY_FETCH="1")
        ).strip()

    if git("rev-parse", "HEAD") != pr["head"]:
        raise ValueError("checkout does not match PR head")
    bases = git("merge-base", "--all", pr["base"], pr["head"]).splitlines()
    if len(bases) != 1:
        raise ValueError("expected a unique merge base")
    return dict(repo=repo, pr=pr["pr_number"], title=title, description=body or "",
                head_sha=pr["head"], merge_base_sha=bases[0])


def findings(pr, pinned, decision, agent):
    rows = validated_comments(decision, pinned, "standard")
    result = []
    for row in rows:
        path = row["file_path"]
        if "\\" in path or any(part in ("", ".", "..") for part in path.split("/")):
            raise ValueError("expected a repository-relative path")
        if "start_line" not in row:
            raise ValueError(f"ReviewBench requires a verified line for {path}")
        result.append(dict(file=path, start_line=row["start_line"], end_line=row["end_line"],
                           message=row["body"], producer=agent))
    return dict(pr={k: pr[k] for k in ("repo", "pr_number", "base", "head")}, agent=agent, findings=result)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--checkout", type=Path, required=True)
    parser.add_argument("--pr", type=Path, required=True, help="ReviewBench pr.json")
    parser.add_argument("--decision", type=Path, help="omit to prepare Kansa PR context")
    parser.add_argument("--agent", default="kansa")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    try:
        pr = json.loads(args.pr.read_bytes(), object_pairs_hook=unique_fields)
        data = context(pr, args.checkout)
        if args.decision is not None:
            decision = json.loads(args.decision.read_bytes(), object_pairs_hook=unique_fields)
            if not args.agent.strip():
                raise ValueError("missing agent name")
            data = findings(pr, data, decision, args.agent)
        encoded = json.dumps(data, ensure_ascii=False, indent=2).encode()
        if args.decision is None and len(encoded) > 512 * 1024:
            raise ValueError("PR context exceeds 512 KiB")
        # A failed attempt must not leave partial output or replace a previous review.
        with tempfile.NamedTemporaryFile(dir=args.output.parent) as tmp:
            tmp.write(encoded)
            tmp.flush()
            os.link(tmp.name, args.output)
    except (OSError, KeyError, ValueError, TypeError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"ReviewBench conversion failed: {error}\n")


if __name__ == "__main__":
    main()
