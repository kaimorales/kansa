#!/usr/bin/env python3
"""One local Verdict pass. Keep snapshot objects and the user's index separate."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def git(repo, *args, data=b""):
    cmd = ["git", "-C", str(repo), "--literal-pathspecs", "-c", "core.hooksPath=" + os.devnull,
           "-c", "core.fsmonitor=false", *map(str, args)]
    result = subprocess.run(cmd, input=data, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            env=dict(os.environ, GIT_OPTIONAL_LOCKS="0", GIT_NO_LAZY_FETCH="1"))
    require(result.returncode == 0, result.stderr.decode(errors="replace").strip() or "Git failed")
    return result.stdout


def value(repo, *args):
    return git(repo, *args).decode().rstrip("\n")


def oid(repo, ref):
    return value(repo, "rev-parse", "--verify", "--end-of-options", ref + "^{commit}")


def private_repo(root, target):
    fmt = value(root, "rev-parse", "--show-object-format")
    git(root, "init", "-q", "--template=", "--object-format=" + fmt, target)
    admin = target / ".git"
    objects = value(root, "rev-parse", "--path-format=absolute", "--git-path", "objects")
    require("\n" not in objects and "\r" not in objects, "Unsupported Git object path")
    (admin / "objects/info").mkdir(exist_ok=True)
    (admin / "objects/info/alternates").write_text(objects + "\n")
    if value(root, "rev-parse", "--is-shallow-repository") == "true":
        shallow = value(root, "rev-parse", "--path-format=absolute", "--git-path", "shallow")
        shutil.copyfile(shallow, admin / "shallow")
    for line in value(root, "for-each-ref", "--format=%(refname) %(objectname)", "refs/replace/").splitlines():
        git(target, "update-ref", *line.split())


def snapshot(root, target, head, include, staged):
    require(not git(root, "ls-files", "--unmerged", "-z"), "Resolve merge conflicts before review")
    patch = git(root, "diff", *(["--cached"] if staged else []), "--binary", "--full-index", "--no-renames", "--no-color",
                "--no-ext-diff", "--no-textconv", "--src-prefix=a/", "--dst-prefix=b/",
                "--ignore-submodules=none", head, "--")
    git(target, "read-tree", head)
    if patch:
        git(target, "apply", "--cached", "--whitespace=nowarn", "-", data=patch)
    for name in include:
        path = Path(name)
        require(not path.is_absolute() and ".." not in path.parts and path.parts,
                "Use a repository-relative filename with --include")
        rel = path.as_posix()
        listed = git(root, "ls-files", "--others", "--exclude-standard", "-z", "--", rel)
        require(listed == os.fsencode(rel) + b"\0" and (root / path).is_file()
                and not (root / path).is_symlink(),
                f"Expected one non-ignored, untracked regular file: {name}")
        git(root, "--git-dir=" + str(target / ".git"), "--work-tree=" + str(root), "add", "--", rel)
    return value(target, "write-tree")


def run(args):
    require(not any(os.environ.get(k) for k in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE",
                "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES")),
            "Run from a normal checkout outside a Git hook")
    require(args.worktree or not args.include, "--include requires --worktree")
    root = Path(value(".", "rev-parse", "--show-toplevel")).resolve()
    session = args.session.resolve()
    require(root != session and root not in session.parents, "Keep the session outside the checkout")
    session.mkdir(mode=0o700, exist_ok=True)
    lock = session / "running"
    lock.mkdir()
    try:
        with tempfile.TemporaryDirectory(prefix="verdict-pass-") as temp:
            head, base = oid(root, "HEAD"), oid(root, args.base)
            tree = value(root, "rev-parse", head + "^{tree}")
            repo, reviewed = root, head
            if args.worktree or args.staged:
                repo = Path(temp) / "snapshot"
                private_repo(root, repo)
                current = snapshot(root, repo, head, args.include, args.staged)
                if current != tree:
                    reviewed = value(repo, "-c", "user.name=Local review", "-c",
                                     "user.email=review@example.invalid", "commit-tree", current,
                                     "-p", head, "-m", "Review local changes")
                git(repo, "update-ref", "--no-deref", "HEAD", reviewed)
                tree = current

            state = session / "passes.json"
            identity = [str(root), base, "staged" if args.staged else args.worktree, args.repo]
            # Keep sessions created without an explicit mode compatible.
            if args.mode:
                identity.append(args.mode)
            history = json.loads(state.read_text()) if state.exists() else {"input": identity, "trees": []}
            require(history["input"] == identity, "Repository, mode or base changed. Stop and reassess.")
            trees = history["trees"]
            require(tree not in trees, "Already reviewed this tree. Stop and report remaining issues.")
            require(len(trees) < 3, "Three review passes used. Stop and report remaining issues.")
            merge = value(repo, "merge-base", base, reviewed)
            require(tree != value(repo, "rev-parse", merge + "^{tree}"),
                    "No changes relative to the merge base. No review was run.")
            binary = args.verdict
            if os.path.dirname(binary):
                binary = str(Path(binary).resolve())
            cmd = [binary]
            if args.config:
                cmd += ["--config", str(args.config.resolve())]
            cmd += ["check", "--base", base, "--json"]
            if args.mode:
                cmd += ["--mode", args.mode]
            if args.repo:
                cmd += ["--repo", args.repo]
            # Count a failed attempt too. A retry must never loop on an unchanged tree.
            trees.append(tree)
            state.write_text(json.dumps(history))
            proc = subprocess.run(cmd, cwd=repo, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE)
            require(proc.returncode == 0, f"Verdict failed with exit code {proc.returncode}")
            result = json.loads(proc.stdout)
            require(isinstance(result, dict) and result.get("head") == reviewed
                    and result.get("base") == base and isinstance(result.get("items"), list)
                    and result.get("verdict") in ("approve", "comment", "request_changes")
                    and all(isinstance(item, dict) and "withheld" in item
                            and isinstance(item.get("finding"), dict) for item in result["items"]),
                    "Invalid or mismatched review result")
            require(oid(root, "HEAD") == head and oid(root, args.base) == base,
                    "Branch or base moved. Discarding stale review.")
            if args.worktree or args.staged:
                require(snapshot(root, repo, head, args.include, args.staged) == tree,
                        "Working changes moved. Discarding stale review.")
            result["snapshot"] = dict(source_head=head, tree=tree, worktree=args.worktree,
                                      included=args.include, pass_number=len(trees))
            if args.staged:
                result["snapshot"]["staged"] = True
            if args.mode:
                result["snapshot"]["mode"] = args.mode
            print(json.dumps(result, indent=2, ensure_ascii=False))
    finally:
        lock.rmdir()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", required=True, help="Local base ref or commit")
    parser.add_argument("--session", type=Path, required=True, help="Private directory shared by all passes")
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument("--staged", action="store_true", help="Use the index, excluding unstaged edits")
    scope.add_argument("--worktree", action="store_true", help="Include the final state of tracked edits")
    parser.add_argument("--include", action="append", default=[], help="One untracked file, relative to repo root")
    parser.add_argument("--repo", help="Owner/repo for local feedback")
    parser.add_argument("--mode", choices=("fast", "verified", "deep"),
                        help="Override the configured budget for every pass in this session")
    parser.add_argument("--config", type=Path)
    parser.add_argument("--verdict", default="verdict", help="Verdict on PATH or absolute executable path")
    try:
        run(parser.parse_args())
    except (OSError, ValueError, RuntimeError, KeyError, TypeError) as exc:
        sys.exit(f"Review stopped: {exc}")
