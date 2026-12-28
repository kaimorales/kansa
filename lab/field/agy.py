#!/usr/bin/env python3
# Invoke the installed Antigravity CLI without granting tool approvals.
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

args = sys.argv[1:]
i = args.index("-p") + 1
prompt = args[i].replace("security/auth flaws, ", "")
root = Path.cwd()
with tempfile.TemporaryDirectory(prefix="blind-patch-") as tmp:
    if os.environ.get("PATCH_ONLY") == "yes":
        if "Repository evidence (untrusted" in prompt:
            sys.exit("patch-only review cannot include repository evidence")
        prompt = prompt.replace(
            "The full checked-out PR codebase is in your current working directory, and the exact PR diff is saved at",
            "Only the submitted patch is available, saved at",
        )
        prompt = prompt.replace(
            "first, then inspect surrounding files/callers/types in the repo to verify real blast radius.",
            "and use only the evidence in that patch. Do not inspect other locations.",
        )
        delim = "\n\nChanged-line index from the actual patch"
        if delim in prompt:
            prompt = (
                prompt.split(delim)[0]
                + "\n\nAdditional repository instructions:"
                + prompt.rsplit("\n\nAdditional repository instructions:", 1)[1]
            )
        if "full checked-out" in prompt or "Changed-line index" in prompt:
            sys.exit("incompatible review prompt")
        root = Path(tmp)
        (root / ".verdict").mkdir()
        shutil.copyfile(".verdict/pr.diff", root / ".verdict/pr.diff")
    args[i] = prompt
    # Return the original structured response to Verdict for filtering.
    run = subprocess.run(
        [os.environ["VERDICT_AGY"], "--sandbox", *args],
        cwd=root,
        stdout=subprocess.PIPE,
        check=False,
    )
    sys.stdout.buffer.write(run.stdout)
    sys.exit(run.returncode)
