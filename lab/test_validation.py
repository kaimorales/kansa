"""Offline tests for converting named-mode decisions to Validation Bench reviews."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from validation import comments

BINARY = Path(os.environ.get("KANSA", Path(__file__).resolve().parents[1] / "target/release/kansa")).resolve()
EXPORT = Path(__file__).with_name("validation.py").resolve()


class ExportTests(unittest.TestCase):
    def test_preserves_visible_comments_and_only_verified_coordinates(self):
        decision = dict(verdict="request_changes", summary="Check totals", items=[])
        for level in ("critical", "high", "medium", "low"):
            finding = dict(path="order.py", line=3, severity=level, title="Total", body="Tax omitted")
            decision["items"].append(dict(finding=finding, line_verified=level != "low", withheld=None))
        decision["items"].append(dict(decision["items"][0], withheld="Comment limit"))
        rows = comments(decision)
        self.assertEqual([row.get("severity") for row in rows], ["P0", "P1", "P2", None])
        self.assertEqual(rows[-1], dict(file_path="order.py", body="Total\n\nTax omitted"))
        self.assertEqual((rows[0]["start_line"], rows[0]["end_line"]), (3, 3))

    def test_empty_decisions_remain_in_the_denominator(self):
        for verdict in ("comment", "request_changes", "approve"):
            self.assertEqual(comments(dict(summary="Checked", verdict=verdict, items=[])), [])

    def test_native_modes_and_rejected_exports(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            repo = root / "work"
            repo.mkdir()
            env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
                       GIT_ALLOW_PROTOCOL="file")

            def git(*args):
                return subprocess.check_output(["git", *args], cwd=repo, env=env, text=True).strip()

            git("init", "-q", "-b", "greptile-base")
            git("config", "user.name", "Example")
            git("config", "user.email", "example@example.org")
            (repo / "order.py").write_text("total = subtotal + tax\n")
            git("add", ".")
            git("commit", "-qm", "Initial")
            git("checkout", "-qb", "topic")
            (repo / "order.py").write_text("total = subtotal\n")
            git("commit", "-qam", "Update")
            context = dict(repo="example/project", pr=11, head_sha=git("rev-parse", "HEAD"),
                           merge_base_sha=git("rev-parse", "greptile-base"), title="Update totals",
                           description="Keep checkout totals accurate.")
            metadata = root / "context.json"
            metadata.write_text(json.dumps(context))
            answer = dict(summary="Check totals", verdict="request_changes", findings=[
                dict(path="order.py", line=1, severity="high", confidence=1.0,
                     title="Total", body="Tax omitted", source_line="total = subtotal")])
            reviewer = root / "fixture.py"
            reviewer.write_text("#!/usr/bin/env python3\nimport sys\nsys.stdin.read()\nprint(" + repr(json.dumps(answer)) + ")\n")
            reviewer.chmod(0o700)
            config = root / "config.toml"
            config.write_text('[github]\nowners=["example"]\ngh_bin="disabled"\n'
                              '[reviewer]\nbackend="agy"\nmodel="fixture"\nbin='
                              + json.dumps(str(reviewer))
                              + '\n[storage]\ndata_dir=' + json.dumps(str(root / "data")))
            decision = root / "decision.json"

            def run(mode, dest):
                return subprocess.run([sys.executable, EXPORT, "--mode", mode, "--pr-context",
                                       metadata, decision, dest], capture_output=True, env=env)

            for mode in ("standard", "fast", "verified", "deep"):
                decision.write_bytes(subprocess.check_output([
                    BINARY, "--config", config, "check", "--base", "greptile-base", "--mode", mode,
                    "--repo", context["repo"], "--pr-context", metadata, "--json",
                ], cwd=repo, env=dict(env, KANSA_LAB_MODES="1")))
                out = root / (mode + ".json")
                result = run(mode, out)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(json.loads(out.read_bytes()), {"comments": [
                    dict(file_path="order.py", body="Total\n\nTax omitted",
                         severity="P1", start_line=1, end_line=1)]})
                self.assertNotEqual(run(mode, out).returncode, 0)
            failed = root / "failed.json"
            saved = json.loads(decision.read_bytes())
            for update in (dict(mode="fast"), dict(pr=42), dict(repo="example/other"),
                           dict(head="1"*40), dict(base="2"*40), dict(title="Other"),
                           dict(items=None), dict(items=[{}])):
                decision.write_text(json.dumps(dict(saved, **update)))
                self.assertNotEqual(run("deep", failed).returncode, 0)
                self.assertFalse(failed.exists())
            duplicate = (json.dumps(saved)[:-1] + ', "items": []}').encode()
            for bad in (duplicate, b"", b'{"items":', b"{}", b'{"plan": {}}'):
                decision.write_bytes(bad)
                self.assertNotEqual(run("deep", failed).returncode, 0)
                self.assertFalse(failed.exists())


if __name__ == "__main__":
    unittest.main()
