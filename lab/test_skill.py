"""Exercise the agent helper using real Git, the local Kansa CLI and a fixture reviewer."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "skills/kansa-review/scripts/review.py"
BINARY = Path(os.environ.get("KANSA", ROOT / "target/release/kansa")).resolve()


class ReviewTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.repo = self.root / "work tree"
        self.repo.mkdir()
        self.env = dict(os.environ, KANSA_LAB_MODES="0",
                        GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
                        GIT_ALLOW_PROTOCOL="file", FIXTURE=str(self.root))
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.name", "Example")
        self.git("config", "user.email", "example@example.org")
        self.file = self.repo / "app"
        self.file.write_text("base")
        (self.repo / ".gitignore").write_text("ignored\n")
        self.git("add", ".")
        self.git("commit", "-qm", "Base")
        self.git("checkout", "-qb", "topic")
        self.file.write_text("branch")
        self.git("commit", "-qam", "Branch")
        reviewer = self.root / "fixture.py"
        reviewer.write_text("""
import json, os, pathlib, sys
sys.stdin.read()
root = pathlib.Path(os.environ["FIXTURE"])
with (root / 'calls').open("a") as f:
    f.write("call" + chr(10))
files = {f.name: f.read_text() for f in pathlib.Path.cwd().iterdir() if f.is_file()}
(root / 'seen').write_text(json.dumps(files))
if os.environ.get("RESTAGE"):
    import subprocess
    (root / "work tree/app").write_text("new index")
    subprocess.check_call(["git", "add", "app"], cwd=root / "work tree")
if os.environ.get("MUTATE"):
    (root / 'work tree/app').write_text('concurrent edit')
print(json.dumps(dict(summary="Checked",verdict="approve",findings=[])))
""")
        self.config = self.root / "config.toml"
        self.config.write_text('[github]\nowners=["example"]\ngh_bin="no-such-gh"\n'
                               '[reviewer]\nbackend="custom"\nmodel="fixture"\ncustom_command='
                               + json.dumps([sys.executable, str(reviewer)])
                               + '\n[storage]\ndata_dir=' + json.dumps(str(self.root / "data")) + '\n')

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.repo, env=self.env)

    def review(self, *options, error=None, base="main", session="passes"):
        cmd = [sys.executable, SCRIPT, "--kansa", BINARY, "--config", self.config,
               "--base", base, "--session", self.root / session, *options]
        proc = subprocess.run(cmd, cwd=self.repo, env=self.env, capture_output=True, text=True)
        if error:
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn(error, proc.stderr)
            self.assertFalse(proc.stdout)
            return
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return json.loads(proc.stdout)["snapshot"]

    def seen(self):
        return json.loads((self.root / "seen").read_text())

    def test_worktree_preserves_user_state(self):
        self.file.write_text("staged")
        self.git("add", "app")
        self.file.write_text("working")
        for name in ("new file", "unrelated", "ignored"):
            (self.repo / name).write_text(name)
        refs = self.git("show-ref")
        index = (self.repo / ".git/index").read_bytes()
        report = self.review("--worktree", "--include", "new file", base="HEAD")
        self.assertEqual(report["source_head"], self.git("rev-parse", "HEAD").decode().strip())
        self.assertEqual(report["pass_number"], 1)
        self.assertEqual(self.seen(), {"app": "working", "new file": "new file", ".gitignore": "ignored\n"})
        self.assertEqual(refs, self.git("show-ref"))
        self.assertEqual(index, (self.repo / ".git/index").read_bytes())
        self.assertEqual(self.file.read_text(), "working")
        self.assertEqual(self.git("show", ":app"), b"staged")
        self.assertFalse((self.repo / ".kansa").exists())

    def test_staged_scope_ignores_unstaged_and_untracked_files(self):
        self.file.write_text("approved edit")
        added = self.repo / "new file"
        added.write_text("new contents")
        self.git("add", "app", "new file")
        self.file.write_text("still working")
        added.unlink()
        (self.repo / "untracked").write_text("unrelated")
        index = (self.repo / ".git/index").read_bytes()
        report = self.review("--staged", base="HEAD")
        self.assertTrue(report["staged"])
        self.assertFalse(report["worktree"])
        self.assertEqual(self.seen(), {"app": "approved edit", "new file": "new contents",
                                      ".gitignore": "ignored\n"})
        self.assertEqual(index, (self.repo / ".git/index").read_bytes())
        self.assertEqual(self.file.read_text(), "still working")
        self.assertFalse(added.exists())
        self.review("--worktree", base="HEAD", error="mode or base changed")
        self.review("--staged", "--include", "untracked", error="requires --worktree")

    def test_stale_index_discards_review(self):
        self.file.write_text("before")
        self.git("add", "app")
        self.env["RESTAGE"] = "yes"
        self.review("--staged", base="HEAD", error="Discarding stale review")
        self.assertEqual(self.git("show", ":app"), b"new index")

    def test_committed_snapshot_and_pin(self):
        self.file.write_text("unrelated")
        self.review()
        self.assertEqual(self.seen()["app"], "branch")
        self.review(error="Already reviewed")
        self.review("--worktree", error="mode or base changed")
        self.review(base="HEAD", error="mode or base changed")

    def test_legacy_review_flag_uses_standard(self):
        report = self.review("--worktree", "--mode", "verified")
        self.assertEqual(report["mode"], "standard")
        calls = self.root / "calls"
        self.assertEqual(len(calls.read_text().splitlines()), 1)
        self.file.write_text("another edit")
        self.review("--worktree", "--mode", "fast", error="mode or base changed")
        self.review("--worktree", error="mode or base changed")
        self.assertEqual(len(calls.read_text().splitlines()), 1)
        self.review("--worktree", "--mode", "verified")
        self.assertEqual(len(calls.read_text().splitlines()), 2)

    def test_oscillation_and_budget(self):
        for i, name in enumerate(("one", "two", "three"), start=1):
            self.file.write_text(name)
            self.assertEqual(self.review("--worktree")["pass_number"], i)
            if i == 2:
                self.file.write_text("one")
                self.review("--worktree", error="Already reviewed")
        self.file.write_text("four")
        self.review("--worktree", error="Three review passes")
        self.assertEqual(self.seen()["app"], "three")

    def test_stale_results_are_discarded(self):
        self.env["MUTATE"] = "yes"
        self.review("--worktree", error="Discarding stale review")
        self.assertEqual(self.file.read_text(), "concurrent edit")

    def test_failed_pass_consumes_attempt(self):
        self.config.unlink()
        self.review("--worktree", error="Kansa failed")
        self.review("--worktree", error="Already reviewed")
        self.assertFalse((self.root / "seen").exists())

    def test_invalid_scopes_do_not_invoke_model(self):
        (self.repo / "ignored").write_text("ignored")
        self.review("--worktree", base="HEAD", error="No changes")
        self.review("--include", "ignored", error="requires --worktree")
        for name in ("app", "ignored", "missing", "../config.toml", "."):
            self.review("--worktree", "--include", name, error="Review stopped")
        self.review(session="work tree/passes", error="outside the checkout")
        self.assertFalse((self.root / "seen").exists())


if __name__ == "__main__":
    unittest.main()
