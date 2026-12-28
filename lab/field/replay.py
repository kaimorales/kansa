"""Run pinned local Verdict checks. Always dry-run, never submit to GitHub."""

import argparse
import hashlib
import json
import os
import random
import shutil
import subprocess
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from field import MODELS, decision, manifest


def git(folder, *args):
    return subprocess.check_output(["git", "-C", folder, *args], timeout=300)


def prepare(root, rows):
    mirrors = {}
    for repo in sorted({r["repo"] for r in rows}):
        mirror = root / "repos" / repo.replace("/", "_")
        mirror.mkdir(parents=True, exist_ok=True)
        git(mirror, "init", "--bare", "-q")
        tips = sorted({r["sha"] for r in rows if r["repo"] == repo})
        for i in range(0, len(tips), 12):
            git(
                mirror,
                "fetch",
                "--no-tags",
                "--quiet",
                "--depth=24",
                f"https://github.com/{repo}.git",
                *tips[i : i + 12],
            )
        mirrors[repo] = mirror
    return mirrors


def checkout(folder, mirror, row):
    git(folder, "init", "-q")
    dot = folder / ".git"
    (dot / "objects/info/alternates").write_text(str(mirror / "objects") + "\n")
    if (mirror / "shallow").exists():
        shutil.copyfile(mirror / "shallow", dot / "shallow")
    git(folder, "checkout", "-q", "--detach", row["sha"])
    if (folder / ".verdict").exists() or (folder / ".verdict").is_symlink():
        raise ValueError("unexpected .verdict")
    patch = git(
        folder,
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        row["ancestor"] + "...HEAD",
        "--",
    )
    if hashlib.sha256(patch).hexdigest() != row["digest"]:
        raise ValueError("patch mismatch for " + row["id"])
    return patch


def config(root, model, patch):
    path = root / "cfg" / (model + ("-patch" if patch else "") + ".toml")
    adapter = Path(__file__).resolve().with_name("agy.py")
    path.write_text(
        f"""[github]
owners=["benchmark"]
gh_bin="disabled"
[reviewer]
backend="agy"
bin={json.dumps(str(adapter))}
model="{MODELS[model].split()[0]}"
effort="medium"
dry_run=true
timeout_secs=150
extra_instructions="Review only functional correctness and reliability of the changed application behavior. Exclude security, privacy, cryptography, policy and infrastructure issues. Work only with repository text and Git history, no project commands or external services."
"""
        + ("history_context=false\n" if patch else "")
    )
    return path


def trial(root, mirrors, args, configs, pair):
    row, arm = pair
    name = row["id"] + "." + arm
    final = root / "results" / (name + ".json")
    base_model = arm.split("-")[0]
    if final.exists():
        decision(final, row, base_model)
        return True
    start = time.monotonic()
    log = root / "logs" / (name + "." + str(time.time_ns()) + ".log")
    try:
        with (
            tempfile.TemporaryDirectory(dir=root / "tmp") as t,
            log.open("xb") as stream,
        ):
            folder = Path(t) / "case"
            folder.mkdir()
            patch = checkout(folder, mirrors[row["repo"]], row)
            if patch != (root / "patches" / (row["id"] + ".diff")).read_bytes():
                raise ValueError("changed patch")
            out = subprocess.check_output(
                [
                    args.verdict,
                    "--config",
                    configs[arm],
                    "check",
                    "--base",
                    row["ancestor"],
                    "--json",
                ],
                cwd=folder,
                stderr=stream,
                timeout=220,
                env={
                    **os.environ,
                    "VERDICT_AGY": args.agy,
                    "PATCH_ONLY": "yes" if arm.endswith("-patch") else "no",
                },
            )
            elapsed = round(time.monotonic() - start, 2)
            record = json.loads(out)
            record["wall_seconds"] = elapsed
            part = final.with_suffix(".partial")
            part.write_text(json.dumps(record, indent=2))
            decision(part, row, base_model)
            part.replace(final)
            print(name, elapsed, "ok", flush=True)
            return True
    except (ValueError, subprocess.SubprocessError, OSError, KeyError) as e:
        print(name, type(e).__name__, "see", log, flush=True)
        return False


def jobs(rows):
    # Match the pilot's frozen order, then randomize within each case.
    rows = sorted(rows, key=lambda r: r["order"])
    random.Random(3271).shuffle(rows)
    out = []
    for i, row in enumerate(rows):
        arms = ["helium", "neon"]
        if row["control"]:
            arms += ["neon-patch", "helium-patch"]
        random.Random(1000 + i).shuffle(arms)
        out.extend((row, a) for a in arms)
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument(
        "--run",
        action="store_true",
        help="make real model calls using your subscription",
    )
    parser.add_argument(
        "--prepare", action="store_true", help="download pinned public snapshots"
    )
    parser.add_argument("--agy", default="agy")
    parser.add_argument("--verdict", default="verdict")
    parser.add_argument("--jobs", type=int, choices=range(1, 7), default=1)
    parser.add_argument(
        "--cases", type=int, default=1, help="number of PRs in shuffled order, 1 to 100"
    )
    args = parser.parse_args()
    if not 1 <= args.cases <= 100:
        parser.error("--cases must be in 1..100")
    todo = jobs(manifest())
    rows = list({r["id"]: r for r, _ in todo}.values())[: args.cases]
    todo = [(r, a) for r, a in todo if r in rows]
    print(len(rows), "cases,", len(todo), "planned checks")
    if not (args.run or args.prepare):
        return
    if args.run:
        for name in ("verdict", "agy"):
            binary = shutil.which(getattr(args, name))
            if not binary:
                parser.error(f"provide an executable --{name}")
            setattr(args, name, str(Path(binary).absolute()))
    root = args.root.resolve()
    for folder in ("patches", "logs", "results", "tmp", "cfg"):
        (root / folder).mkdir(exist_ok=True, parents=True)
    os.environ.update(
        GIT_CONFIG_GLOBAL=os.devnull,
        GIT_CONFIG_NOSYSTEM="1",
        GIT_CONFIG_COUNT="4",
        GIT_CONFIG_KEY_0="core.hooksPath",
        GIT_CONFIG_VALUE_0=os.devnull,
        GIT_CONFIG_KEY_1="gc.auto",
        GIT_CONFIG_VALUE_1="0",
        GIT_CONFIG_KEY_2="core.fsmonitor",
        GIT_CONFIG_VALUE_2="false",
        GIT_CONFIG_KEY_3="core.abbrev",
        GIT_CONFIG_VALUE_3="40",
        GIT_TERMINAL_PROMPT="0",
        GIT_LFS_SKIP_SMUDGE="1",
        GIT_NO_LAZY_FETCH="1",
    )
    mirrors = prepare(root, rows)
    for row in rows:
        with tempfile.TemporaryDirectory(dir=root / "tmp") as tmp:
            patch = checkout(Path(tmp), mirrors[row["repo"]], row)
        (root / "patches" / (row["id"] + ".diff")).write_bytes(patch)
    if args.run:
        configs = {
            a: config(root, a.split("-")[0], a.endswith("-patch"))
            for a in {a for _, a in todo}
        }
        with ThreadPoolExecutor(args.jobs) as pool:
            success = list(
                pool.map(lambda pair: trial(root, mirrors, args, configs, pair), todo)
            )
        if not all(success):
            raise SystemExit(
                "Incomplete run. Keep failures separate from clean reviews."
            )


if __name__ == "__main__":
    main()
