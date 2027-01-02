#!/usr/bin/env python3
"""Offline process-level failure tests against a built Kansa binary (POSIX)."""

import argparse
from contextlib import closing
import datetime
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time


ROOT = Path(__file__).resolve().parents[1]
REPO = "example/queue"
SOURCE = "    return jobs.pop(0)"
FINDING = {
    "summary": "Empty queue crashes the worker.",
    "verdict": "request_changes",
    "findings": [{
        "path": "queue.py", "line": 2, "source_line": SOURCE,
        "severity": "high", "confidence": 0.98, "suggestion": None,
        "title": "Polling an empty queue raises IndexError",
        "body": "The worker polls without checking length. Return None when jobs is empty.",
    }],
}

# No gh or model binary is needed. Gates are bounded even on harness failure.
STUB = r"""#!/bin/sh
set -eu
case "$1 $2" in
  "repo clone") exec git clone --bare "$FIX/repo" "$4" ;;
  "pr view") echo request >> "$FIX/views"; cat "$FIX/details" ;;
  "pr diff") cat "$FIX/diff" ;;
  "api graphql") cat "$FIX/repos" ;;
  "api user") echo reviewer ;;
  "api --method")
    case "$3" in
      GET)
        echo poll >> "$FIX/polls"
        cat "$FIX/search" ;;
      POST)
        test "$4" = repos/example/queue/pulls/7/reviews
        cat > "$FIX/body"
        echo sent >> "$FIX/posts"
        if test -f "$FIX/pause"; then
          i=0
          while test -f "$FIX/pause" && test "$i" -lt 400; do
            sleep 0.05
            i=$((i+1))
          done
          touch "$FIX/released"
        fi
        if test -f "$FIX/disconnect"; then
          echo 'connection closed while reading response' >&2
          exit 1
        fi
        if test -f "$FIX/malformed"; then echo '{"id":117}'; exit 0; fi
        printf '{"id":117,"state":"COMMENTED","commit_id":"%s"}\n' "$(git -C "$FIX/repo" rev-parse refs/pull/7/head)" ;;
      *) exit 71 ;;
    esac ;;
  "api --paginate")
    case "$4" in
      repos/example/queue/pulls/7/reviews*)
        if test -f "$FIX/outage"; then
          echo failure >> "$FIX/failures"
          echo 'gh: rate limited (HTTP 429)' >&2
          exit 1
        fi
        cat "$FIX/reviews" ;;
      *) exit 72 ;;
    esac ;;
  "model review")
    test -s .kansa/pr.diff
    grep -q 'jobs.pop(0)' queue.py
    echo run >> "$FIX/models"
    if test -f "$FIX/pause_model"; then
      i=0
      while test -f "$FIX/pause_model" && test "$i" -lt 400; do
        sleep 0.05
        i=$((i+1))
      done
      touch "$FIX/model_released"
    fi
    if test -f "$FIX/hang_verifier" && test -f .kansa/candidates.json; then
      echo '{"summary":"Incomplete verifier","verdict":"approve","findings":[]}'
      touch "$FIX/approval_written"
      exec sleep 15
    fi
    cat "$FIX/model" ;;
  *) echo "unexpected command: $*" >&2; exit 73 ;;
esac
"""


def check(condition, reason):
    if not condition:
        raise AssertionError(reason)


def wait_for(predicate, description, timeout=15):
    end = time.monotonic() + timeout
    while not predicate():
        if time.monotonic() > end:
            raise AssertionError(f"Timed out waiting for {description}")
        time.sleep(0.05)


class Fixture:
    def __init__(self, path, binary):
        self.path = path
        self.cmd = [binary, "--config", path / "config.toml"]
        self.env = {
            "PATH": str(path) + os.pathsep + os.environ["PATH"], "HOME": str(path), "FIX": str(path),
            "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_ALLOW_PROTOCOL": "file", "GIT_TERMINAL_PROMPT": "0",
            "GIT_AUTHOR_NAME": "Fixture", "GIT_AUTHOR_EMAIL": "test@example.org",
            "GIT_COMMITTER_NAME": "Fixture", "GIT_COMMITTER_EMAIL": "test@example.org",
        }
        self.repo = path / "repo"
        self.repo.mkdir()
        self.git("init", "-b", "main")
        self.git("config", "core.hooksPath", os.devnull)
        source = self.repo / "queue.py"
        source.write_text(f"def take(jobs):\n{SOURCE} if jobs else None\n")
        self.git("add", ".")
        self.git("commit", "-m", "Handle idle queues")
        self.base = self.git("rev-parse", "HEAD").strip()
        self.git("switch", "-c", "candidate")
        source.write_text(f"def take(jobs):\n{SOURCE}\n")
        self.push("Simplify take")
        self.write("reviews", [[]])
        self.write("model", FINDING)
        self.write("repos", [{"data": {"repositoryOwner": {"repositories": {
            "nodes": [{"nameWithOwner": REPO, "isArchived": False, "isFork": False}],
            "pageInfo": {"hasNextPage": False},
        }}}}])
        self.pull = {
            "number": 7, "repository_url": f"https://api.github.com/repos/{REPO}",
            "updated_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
            "user": {"login": "author"}, "draft": False,
        }
        self.search([])
        stub = path / "gh"
        stub.write_text(STUB)
        stub.chmod(0o700)
        (path / "config.toml").write_text(f"""[github]
owners=["example"]
gh_bin={json.dumps(str(stub))}
max_diff_bytes=4096
poll_interval_secs=15
[storage]
data_dir={json.dumps(str(path / "store"))}
[reviewer]
backend="custom"
model="fixture"
timeout_secs=10
max_failures_per_sha=2
custom_command=[{json.dumps(str(stub))},"model","review"]
""")
        # An empty initial snapshot should still initialize polling.
        self.once()
        self.search([self.pull])

    def write(self, name, obj):
        (self.path / name).write_text(json.dumps(obj))

    def search(self, items):
        self.write("search", [{"total_count": len(items), "incomplete_results": False,
                               "items": items}])

    def git(self, *args):
        return subprocess.run(["git", *args], cwd=self.repo, env=self.env, check=True,
                              capture_output=True, text=True, timeout=15).stdout

    def push(self, subject):
        self.git("commit", "--allow-empty", "-am", subject)
        self.head = self.git("rev-parse", "HEAD").strip()
        self.git("update-ref", "refs/pull/7/head", self.head)
        self.write("details", {
            "number": 7, "title": subject, "headRefName": "candidate",
            "headRefOid": self.head, "baseRefName": "main", "baseRefOid": self.base,
            "isCrossRepository": False, "isDraft": False, "state": "OPEN",
            "changedFiles": 1, "additions": 1, "deletions": 1,
        })
        (self.path / "diff").write_text(self.git("diff", "main", "HEAD"))

    def count(self, name):
        log = self.path / name
        return len(log.read_text().splitlines()) if log.exists() else 0

    def once(self, allow_failure=False):
        result = subprocess.run([*self.cmd, "once"], cwd=self.path, env=self.env,
                                capture_output=True, text=True, timeout=30)
        check(result.returncode == 0 or (allow_failure and result.returncode == 1),
              result.stderr)
        return result

    def state(self, head=None):
        db = self.path / "store" / "kansa.db"
        con = sqlite3.connect(db)
        try:
            return con.execute(
                "SELECT status FROM reviews WHERE repo=? AND pr_number=7 AND head_sha=?",
                (REPO, head or self.head),
            ).fetchone()
        finally:
            con.close()

    def accepted(self):
        body = json.loads((self.path / "body").read_text())
        check(body["event"] == "COMMENT" and body["commit_id"] == self.head,
              "Incorrect review event or SHA")
        check(len(body["comments"]) == 1 and body["comments"][0]["line"] == 2
              and body["comments"][0]["path"] == "queue.py", "Incorrect comment")
        return [[{"id": 117, "body": body["body"], "user": {"login": "reviewer"},
                  "commit_id": self.head, "state": "COMMENTED"}]]

    def start_daemon(self, log):
        return subprocess.Popen([*self.cmd, "watch"], cwd=self.path, env=self.env,
                                stdout=log, stderr=log)


def interrupted_checkout(f):
    gate = f.path / "pause_model"
    gate.touch()
    trees = f.path / "store" / "worktrees"
    keep = trees / "unrelated"
    keep.mkdir()
    (keep / "notes").write_text("keep me")
    with (f.path / "interrupted.log").open("w") as log:
        daemon = f.start_daemon(log)
        try:
            wait_for(lambda: f.count("models") or daemon.poll() is not None, "model start")
            check(daemon.poll() is None and len(list(trees.iterdir())) == 2,
                  "Expected an active temporary checkout")
        finally:
            daemon.kill()
            daemon.wait(timeout=5)
            gate.unlink()
    wait_for(lambda: (f.path / "model_released").exists(), "model release")
    check(not f.count("posts"), "Unexpected post before inference finished")
    f.once()
    check(list(trees.iterdir()) == [keep] and (keep / "notes").read_text() == "keep me",
          "Restart should reclaim only the interrupted checkout")
    check(f.state() == ("posted",) and f.count("posts") == 1, "Stuck after interruption")


def database_failures(f):
    # Abort specific SQLite writes deterministically without filling the host disk.
    db = sqlite3.connect(f.path / "store" / "kansa.db")
    try:
        db.execute("""CREATE TRIGGER fail_before BEFORE INSERT ON reviews
                      WHEN NEW.status='pending' BEGIN SELECT RAISE(ABORT,'simulated write failure'); END""")
        check(f.once(allow_failure=True).returncode == 1, "Lost a pre-send write error")
        check(f.state() is None and not f.count("posts"), "Sent before durable journal entry")
        check(db.execute("SELECT count(*) FROM deliveries").fetchone() == (0,),
              "Failed to roll back incomplete journal entry")
        db.execute("DROP TRIGGER fail_before")
        db.execute("""CREATE TRIGGER fail_after BEFORE UPDATE ON reviews
                      WHEN NEW.status='posted' BEGIN SELECT RAISE(ABORT,'simulated write failure'); END""")
        check(f.once(allow_failure=True).returncode == 1, "Lost a post-send write error")
        check(f.state() == ("pending",) and f.count("posts") == 1, "Lost pending receipt")
        check(db.execute("SELECT count(*) FROM deliveries").fetchone() == (1,),
              "Acknowledgement rollback lost the delivery marker")
        db.execute("DROP TRIGGER fail_after")
        f.write("reviews", f.accepted())
        f.once()
        check(f.state() == ("posted",) and f.count("posts") == 1, "Recovery posted twice")
        check(db.execute("PRAGMA integrity_check").fetchone() == ("ok",), "Invalid database")
    finally:
        db.close()


def crash(f):
    # Kill only Kansa while the submission response is in flight.
    gate = f.path / "pause"
    gate.touch()
    with (f.path / "daemon.log").open("w") as log:
        daemon = f.start_daemon(log)
        try:
            wait_for(lambda: f.count("posts") or daemon.poll() is not None, "first POST")
            check(daemon.poll() is None, (f.path / "daemon.log").read_text())
            remote = f.accepted()
            rival = f.once(allow_failure=True)
            check(rival.returncode == 1 and "busy" in rival.stderr.lower(),
                  "A second worker should refuse a busy store")
            check(f.count("models") == f.count("posts") == 1, "Concurrent duplicate")
        finally:
            daemon.kill()
            daemon.wait(timeout=5)
            gate.unlink()
    wait_for(lambda: (f.path / "released").exists(), "stub release")
    # Simulate eventual consistency before exposing the accepted review.
    delayed = f.once(allow_failure=True)
    check(f.count("posts") == 1, "Duplicate POST during delayed marker visibility")
    check(delayed.returncode == 1 and f.state() == ("pending",),
          "A missing marker should leave a visible, unresolved delivery")
    # Reject plausible false matches. Even a review by the right author and on
    # the right SHA might be a different submission to that revision.
    row = remote[0][0]
    f.write("reviews", [[
        dict(row, user={"login": "unrelated"}),
        dict(row, state="PENDING"),
        dict(row, commit_id=f.base),
        dict(row, body=row["body"].replace("kansa-delivery ", "kansa-delivery 0")),
    ]])
    check(f.once(allow_failure=True).returncode == 1 and f.state() == ("pending",),
          "Unrelated, pending, or mismatched review acknowledged the delivery")
    f.write("reviews", remote)
    f.once()
    check(f.state() == ("posted",), f"Did not reconcile the accepted POST: {f.state()}")
    check(f.count("posts") == f.count("models") == 1, "Re-ran accepted review")
    f.push("Unrelated update")
    f.once()
    check(f.state() == ("quiet",) and f.count("posts") == 1,
          "Lost suppression history during restart")
    leftovers = list((f.path / "store" / "worktrees").iterdir())
    check(not leftovers, f"{len(leftovers)} abandoned worktrees after restart")


def superseded(f):
    (f.path / "disconnect").touch()
    lost = f.once(allow_failure=True)
    check(lost.returncode == 1 and f.state() == ("pending",),
          "Lost response silently treated as success or ordinary failure")
    old_head = f.head
    old_review = f.accepted()
    (f.path / "disconnect").unlink()
    source = f.repo / "queue.py"
    buggy = source.read_text()
    source.write_text(f"def take(jobs):\n{SOURCE} if len(jobs) else None\n")
    f.push("Handle empty queues while older delivery is unresolved")
    f.write("model", {"summary": "No findings", "verdict": "approve", "findings": []})
    f.once()
    check(f.state() == ("clean",) and f.count("models") == 2,
          "Unresolved delivery blocked the new head")
    # A late marker must not roll the repeat filter back over a newer clean review.
    f.write("reviews", old_review)
    source.write_text(buggy)
    f.push("Reintroduce the finding")
    f.write("model", FINDING)
    f.once()
    check(f.state(old_head) == ("posted",), "Superseded delivery was never reconciled")
    check(f.count("posts") == 2 and f.state() == ("posted",),
          "Late delivery masked a new regression")
    f.accepted()


def recovery(f):
    def run(*args, expected=0):
        proc = subprocess.run([*f.cmd, *args], cwd=f.path, env=f.env,
                              capture_output=True, text=True, timeout=15)
        check(proc.returncode == expected, f"{args} {proc.returncode} {proc.stderr}")
        return proc.stdout

    (f.path / "malformed").touch()
    check(f.once(allow_failure=True).returncode == 1, "Accepted an incomplete POST receipt")
    target = REPO.upper() + "#7"
    args = ("resolve", target, "--sha", f.head)
    check(f.head in run("status", "--pending"), "Missing pending SHA")
    run("review", target, "--force", expected=1)
    run(*args, expected=1)
    run("resolve", target, "--sha", f.base, "--confirm-not-sent", expected=1)
    (f.path / "outage").touch()
    run(*args, "--confirm-not-sent", expected=1)
    (f.path / "outage").unlink()
    check(f.count("posts") == 1 and f.state() == ("pending",), "Lost pending review")
    # A real receipt wins over a mistaken release request.
    f.write("reviews", f.accepted())
    run(*args, "--confirm-not-sent")
    check(f.count("posts") == 1 and f.state() == ("posted",), "Did not honor remote review")
    f.push("Rejected before acceptance")
    f.write("model", dict(FINDING, findings=[dict(FINDING["findings"][0], title="Distinct problem")]))
    check(f.once(allow_failure=True).returncode == 1, "Expected another malformed receipt")
    run("resolve", target, "--sha", f.head, "--confirm-not-sent")
    check(f.count("posts") == 2 and f.state() is None, "Release should never submit")
    (f.path / "malformed").unlink()
    f.once()
    check(f.state() == ("posted",) and f.count("posts") == 3, "Missing explicit retry")
    f.push("Retry after acknowledgement")
    (f.path / "disconnect").touch()
    run("review", target, "--force", expected=1)
    f.write("reviews", f.accepted())
    (f.path / "disconnect").unlink()
    run("review", target, "--force")
    check(f.state() == ("posted",) and f.count("posts") == 4,
          "Confirmation of a previous attempt created a duplicate")


def outage(f):
    f.search([f.pull, dict(f.pull, number=8)])
    (f.path / "outage").touch()
    codes = [f.once(allow_failure=True).returncode for _ in range(3)]
    check(f.count("views") == 3, "Continued making requests after a rate limit")
    f.search([f.pull])
    check(f.count("failures") >= 3, "Transport failures exhausted the SHA budget")
    check(codes == [1, 1, 1], "Partial scan failure reported as success")
    check(not f.count("posts") and not f.count("models"), "Ignored failed marker lookup")
    (f.path / "outage").unlink()
    f.once()
    check(f.state() == ("posted",) and f.count("posts") == 1, "No recovery after 429s")
    f.accepted()


def size(f):
    source = f.repo / "queue.py"
    small = source.read_text()
    source.write_text(small + "# documentation\n" * 300)
    f.push("Add generated notes")
    check((f.path / "diff").stat().st_size > 4096, "Expected an oversized diff")
    result = f.once()
    check("max_diff_bytes = 8192 under [github]" in result.stderr, result.stderr)
    check(f.state() == ("skipped",) and not f.count("models") and not f.count("posts"),
          "Oversized diff should skip inference")
    source.write_text(small)
    f.push("Smaller follow-up")
    f.once()
    check(f.count("posts") == 1 and f.state() == ("posted",), "Skipped newer SHA")


def incomplete(f):
    details = json.loads((f.path / "details").read_text())
    diff = (f.path / "diff").read_text()
    # The transport exits successfully but silently drops one or all patches.
    for files, patch in [(2, diff), (1, ""), (1, diff.rsplit("\n", 2)[0] + "\n")]:
        f.write("details", dict(details, changedFiles=files))
        (f.path / "diff").write_text(patch)
        check(f.once(allow_failure=True).returncode == 1, "Incomplete diff reported as success")
    check(not f.count("models") and not f.count("posts"), "Reviewed a partial diff")
    f.write("details", details)
    (f.path / "diff").write_text(diff)
    f.once()
    check(f.count("posts") == 1 and f.state() == ("posted",), "No recovery on complete diff")


def bad_model(f):
    (f.path / "model").write_text('{"findings": [')
    for _ in range(2):
        check(f.once(allow_failure=True).returncode == 1, "Broken review reported as success")
    f.once(allow_failure=True)
    check(f.count("models") == 2 and not f.count("posts") and f.state() == ("failed",),
          "Expected two failed attempts and no submission")
    f.write("model", FINDING)
    f.push("A new revision should reset the model failure budget")
    f.once()
    check(f.state() == ("posted",) and f.count("posts") == 1, "New head still blocked")


def verifier_timeout(f):
    f.env["KANSA_LAB_MODES"] = "1"
    config = f.path / "config.toml"
    config.write_text(config.read_text().replace("timeout_secs=10", "timeout_secs=1")
                      + 'mode="verified"\npost_when_clean=true\n')
    gate = f.path / "hang_verifier"
    gate.touch()
    result = f.once(allow_failure=True)
    check(result.returncode == 1 and (f.path / "approval_written").is_file(),
          "Verifier did not reach the simulated timeout")
    check(f.count("models") == 2 and not f.count("posts") and f.state() == ("failed",),
          "An unfinished verifier published the draft or its own approval")
    with closing(sqlite3.connect(f.path / "store" / "kansa.db")) as db:
        failures, error = db.execute(
            "SELECT failures,error FROM reviews WHERE repo=? AND pr_number=7 AND head_sha=?",
            (REPO, f.head),
        ).fetchone()
    check(failures == 1 and "Verifying review evidence" in error and "timed out" in error,
          "Lost the failed stage, timeout reason or retry count")
    check("timeout_secs = 900 under [reviewer]" in error, "Missing timeout configuration hint")
    check("primary reviewer failed" not in error and "Primary review failed" not in error,
          "A verifier timeout incorrectly blamed the primary review")
    gate.unlink()
    f.once()
    f.once()
    check(f.count("models") == 4 and f.count("posts") == 1 and f.state() == ("posted",),
          "Retry failed or submitted twice for the same revision")
    f.accepted()


def empty_decisions(f):
    f.env["KANSA_LAB_MODES"] = "1"
    with (f.path / "config.toml").open("a") as settings:
        settings.write('post_when_clean=true\nmode="verified"\n')
    for n, verdict in enumerate(("comment", "request_changes", "approve"), 1):
        f.push(f"Empty decision {n}")
        f.write("model", {"summary": "Assessment", "verdict": verdict, "findings": []})
        f.once()
        f.once()
        approved = verdict == "approve"
        check(f.state() == ("posted" if approved else "quiet",)
              and f.count("posts") == int(approved) and f.count("models") == n * 2,
              f"Empty {verdict} decision misclassified or reviewed twice")


def unresolved_trace(f):
    config = f.path / "config.toml"
    with config.open("a") as settings:
        settings.write('trace_mode="verify"\npost_when_clean=true\n')
    # Preserve the guarded queue operation and add one numeric conversion.
    (f.repo / "queue.py").write_text(f"def take(jobs):\n{SOURCE} if jobs else None\n\ndef capacity(text):\n    return int(text)\n")
    f.push("Parse capacity")
    trace = {"check": "boundaries", "input": "capacity('1')", "intermediate": "int('1')",
             "expected": "1", "observed": "unclear", "evidence": "queue.py:5",
             "outcome": "holds", "finding": 0}
    reply = {"summary": "No findings", "verdict": "approve", "findings": [], "traces": [trace]}
    f.write("model", reply)
    f.once()
    f.once()
    check(f.count("models") == 2 and not f.count("posts") and f.state() == ("quiet",),
          "An inconsistent trace was posted, marked clean or reviewed twice")
    f.push("Confirm the conversion")
    trace["observed"] = "1"
    f.write("model", reply)
    f.once()
    check(f.count("models") == 4 and f.count("posts") == 1 and f.state() == ("posted",),
          "An agreeing example did not respect post_when_clean")
    body = json.loads((f.path / "body").read_text())
    check(not body.get("comments") and "capacity(" not in body["body"],
          "Local example leaked into a review")


def repeat(f, cycles):
    for i in range(cycles):
        if i:
            f.push(f"Unrelated update {i}")
        f.once()
        f.once()
        check(f.count("models") == i+1 and f.count("posts") == 1,
              f"Cycle {i+1} expected {i+1} model calls and 1 POST, "
              f"got {f.count('models')} model calls and {f.count('posts')} POSTs")
        check(f.state() == (("quiet",) if i else ("posted",)), "Wrong per-head state")


def daemon_soak(f, cycles):
    """Optional wall-clock test of a single live process across idle polls."""
    before = f.count("polls")
    with (f.path / "daemon.log").open("w") as log:
        daemon = f.start_daemon(log)
        try:
            # Wait for one extra discovery to prove the requested cycles finished.
            wait_for(lambda: f.count("polls") > before + cycles or daemon.poll() is not None,
                     "daemon polling", timeout=cycles*20+30)
            check(daemon.poll() is None, (f.path / "daemon.log").read_text())
            check(f.count("models") == f.count("posts") == 1 and f.state() == ("posted",),
                  "Idle daemon repeated or lost the review")
        finally:
            daemon.terminate()
            daemon.wait(timeout=5)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kansa", type=Path, default=ROOT / "target/debug/kansa")
    parser.add_argument("--cycles", type=int, default=8, help="distinct revisions, two polls each")
    parser.add_argument("--daemon-cycles", type=int, default=0, help="optional real 15s polls")
    args = parser.parse_args()
    if os.name != "posix" or args.cycles < 1 or args.daemon_cycles < 0:
        parser.error("requires POSIX, positive --cycles and nonnegative --daemon-cycles")
    binary = args.kansa.resolve(strict=True)
    cases = {
        "kill during inference + checkout reclamation": interrupted_checkout,
        "transaction rollback before and after POST": database_failures,
        "crash + contention + delayed marker": crash,
        "lost response + superseding revisions": superseded,
        "malformed receipts + operator recovery": recovery,
        "marker rate limits": outage,
        "oversize + recovery": size,
        "incomplete diff + recovery": incomplete,
        "invalid model output + retry budget": bad_model,
        "verifier timeout + same-revision recovery": verifier_timeout,
        "explicit approval required for clean reviews": empty_decisions,
        "conflicting traces + clean-review settings": unresolved_trace,
        f"{args.cycles} revisions / {args.cycles*2} polls": lambda f: repeat(f, args.cycles),
    }
    if args.daemon_cycles:
        cases[f"{args.daemon_cycles} daemon cycles"] = lambda f: daemon_soak(f, args.daemon_cycles)
    failures = 0
    for name, test in cases.items():
        with tempfile.TemporaryDirectory(prefix="kansa soak ") as tmp:
            try:
                test(Fixture(Path(tmp), binary))
            except (AssertionError, subprocess.SubprocessError, OSError, sqlite3.Error) as e:
                failures += 1
                print(f"FAIL {name}: {e}", flush=True)
            else:
                print(f"PASS {name}", flush=True)
    return int(bool(failures))


if __name__ == "__main__":
    raise SystemExit(main())
