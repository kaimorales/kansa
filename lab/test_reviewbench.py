"""Exercise the ReviewBench conversion with a local, diverged Git history."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


class ConversionTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
                        GIT_AUTHOR_NAME="Example", GIT_AUTHOR_EMAIL="test@example.org",
                        GIT_COMMITTER_NAME="Example", GIT_COMMITTER_EMAIL="test@example.org")

        def git(*args):
            return subprocess.check_output(["git", *args], cwd=self.root, text=True, env=self.env).strip()

        git("init", "-q", "--template=")
        git("commit", "-qm", "Start", "--allow-empty")
        self.merge = git("rev-parse", "HEAD")
        git("commit", "-qm", "Base advanced", "--allow-empty")
        base = git("rev-parse", "HEAD")
        git("checkout", "-q", "--detach", self.merge)
        (self.root / "order.py").write_text("total = subtotal\n")
        git("add", "order.py")
        git("commit", "-qm", "Change totals")
        head = git("rev-parse", "HEAD")
        self.pr = dict(repo="https://github.com/example/project", nwo="example/project",
                       pr_number=17, base=base, head=head, title=" Update totals ", body=None)
        self.decision = dict(repo="example/project", pr=17, base=self.merge, head=head,
                             title="Update totals", mode="standard", verdict="approve", summary="Checked", items=[])
        self.out = self.root / "findings.json"

    def convert(self, decision=None):
        metadata = self.root / "pr.json"
        metadata.write_text(json.dumps(self.pr))
        cmd = [sys.executable, "-m", "lab.reviewbench", "--checkout", self.root, "--pr", metadata,
               "--agent", "test-agent", self.out]
        if decision is not None:
            saved = self.root / "decision.json"
            saved.write_text(json.dumps(decision))
            cmd.extend(["--decision", saved])
        return subprocess.run(cmd, env=self.env, capture_output=True, cwd=Path(__file__).resolve().parents[1])

    def test_context_uses_merge_base_and_findings_report_base_tip(self):
        result = self.convert()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(self.out.read_bytes()), dict(
            repo="example/project", pr=17, title="Update totals", description="",
            head_sha=self.pr["head"], merge_base_sha=self.merge))
        self.out.unlink()
        issue = dict(path="order.py", line=1, title="Tax omitted", body="Total excludes tax", severity="high")
        visible = dict(finding=issue, line_verified=True, withheld=None)
        result = self.convert(dict(self.decision, verdict="comment", items=[visible, dict(withheld="Duplicate")]))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(self.out.read_bytes()), dict(
            agent="test-agent", pr={k: self.pr[k] for k in ("repo", "pr_number", "head", "base")},
            findings=[dict(file="order.py", start_line=1, end_line=1, producer="test-agent",
                           message="Tax omitted\n\nTotal excludes tax")]))

    def test_title_only_metadata_does_not_require_a_pr_body(self):
        del self.pr["body"]
        result = self.convert()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(self.out.read_bytes())["description"], "")

    def test_rejects_metadata_the_cli_cannot_review(self):
        for update in (dict(pr_number=2**63), dict(title="bad\ntitle"), dict(body="bad\0body"),
                       dict(body=42), dict(body="x" * (512 * 1024))):
            with self.subTest(field=next(iter(update))):
                self.pr.update(update)
                self.assertNotEqual(self.convert().returncode, 0)
                self.assertFalse(self.out.exists())
                self.pr.update(pr_number=17, title="Update totals", body=None)

    def test_ambiguous_merge_bases_cannot_pin_a_review(self):
        def git(*args):
            return subprocess.check_output(["git", *args], cwd=self.root, text=True, env=self.env).strip()

        a, b = self.pr["base"], self.pr["head"]
        tree = git("rev-parse", "HEAD^{tree}")
        self.pr["base"] = git("commit-tree", tree, "-m", "left", "-p", a, "-p", b)
        self.pr["head"] = git("commit-tree", tree, "-m", "right", "-p", b, "-p", a)
        git("checkout", "-q", "--detach", self.pr["head"])
        result = self.convert()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"unique merge base", result.stderr)
        self.assertFalse(self.out.exists())

    def test_empty_success_and_no_overwrite(self):
        result = self.convert(self.decision)
        self.assertEqual(result.returncode, 0, result.stderr)
        before = self.out.read_bytes()
        self.assertEqual(json.loads(before)["findings"], [])
        self.assertNotEqual(self.convert().returncode, 0)
        self.assertEqual(self.out.read_bytes(), before)

    def test_invalid_or_unlocated_reviews_never_score_as_empty(self):
        finding = dict(path="order.py", title="Total", line=1, body="Tax omitted", severity="high")
        item = dict(finding=finding, withheld=None, line_verified=False)
        for update in [dict(head="b"*40), dict(base=self.pr["base"]), dict(pr=True), dict(mode="deep"),
                       dict(items=[item]), dict(items=[dict(item, line_verified=True,
                                                          finding=dict(finding, path="../outside"))])]:
            with self.subTest(update=update):
                self.assertNotEqual(self.convert(dict(self.decision, **update)).returncode, 0)
                self.assertFalse(self.out.exists())
        self.pr["head"] = self.merge
        self.assertNotEqual(self.convert().returncode, 0)
        self.assertFalse(self.out.exists())
