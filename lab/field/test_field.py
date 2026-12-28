import hashlib
import json
import tempfile
import unittest
from pathlib import Path

from field import MODELS, clean, collect, manifest, score


class Trial(unittest.TestCase):
    def test_design(self):
        rows = manifest()
        self.assertEqual(len(rows), 100)
        self.assertEqual(len({x["repo"] for x in rows}), 8)
        for active in [True, False]:
            group = [r for r in rows if bool(r["comments"]) == active]
            self.assertEqual(len(group), 50)
            self.assertEqual(sum(r["control"] for r in group), 10)

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        for name in ("results", "patches"):
            (self.root / name).mkdir()
        self.row = {
            "id": "case-1",
            "sha": "a",
            "ancestor": "b",
            "control": False,
            "comments": ["u"],
            "digest": hashlib.sha256(b"patch").hexdigest(),
        }
        self.patch = self.root / "patches/case-1.diff"
        self.patch.write_bytes(b"patch")
        self.finding = {
            "path": "rates.py",
            "line": 5,
            "url": "u",
            "confidence": 0.93,
            "body": "**Greptile** rounding issue<details>vendor",
        }
        self.archive = {"case-1": {"sha": "a", "inline": [self.finding]}}
        self.d = {
            "head": "a",
            "base": "b",
            "escalated": False,
            "model": MODELS["neon"],
            "wall_seconds": 2,
            "items": [{"finding": self.finding, "withheld": None, "inline": True}],
        }
        self.path = self.root / "results/case-1.neon.json"

    def load(self):
        self.path.write_text(json.dumps(self.d))
        return collect(self.root, [self.row], self.archive, b"salt")

    def test_missing_never_counts_as_clean(self):
        ledger, _ = self.load()
        result = score(ledger, ["case-1"], ["neon", "helium"], {})
        self.assertEqual(result["paired"], 0)
        self.assertEqual(result["arms"]["neon"]["completed"], 1)
        self.assertNotIn("confirmed_union", result)

    def test_available_finding_survives_another_models_timeout(self):
        ledger, blind = self.load()
        grades = {
            claim["id"]: {
                "status": "confirmed",
                "issue": "rounding",
                "reason": "double rounding",
            }
            for claim in blind
        }
        self.assertEqual(
            score(ledger, ["case-1"], ["neon", "helium"], grades)["paired"], 0
        )
        available = score(ledger, ["case-1"], ["neon"], grades)
        self.assertEqual(available["arms"]["neon"]["cases_with_confirmed"], 1)

    def test_strip_only_reviewer_badge_preserving_code(self):
        badge = '<a href="#"><img alt="P1" src="https://greptile-static-assets.s3.amazonaws.com/badges/p1.svg?v=9" align="top"></a>'
        for example in (
            '`<img src="card.png">`',
            "`<https://example.org/$3>`",
            "`Task<Value>`",
        ):
            self.assertEqual(clean(badge + " " + example), example)

    def test_masking_and_filters(self):
        self.d["items"].extend(
            [
                {"finding": self.finding, "withheld": "confidence", "inline": True},
                {"finding": self.finding, "withheld": None, "inline": False},
            ]
        )
        ledger, blind = self.load()
        self.assertEqual(len(blind), 2)
        self.assertNotEqual(blind[0]["id"], blind[1]["id"])
        self.assertEqual(blind, self.load()[1])
        self.assertEqual(ledger["case-1"]["neon"]["summary_only"], 1)
        self.assertEqual(ledger["case-1"]["neon"]["withheld"], 1)
        for c in blind:
            self.assertEqual(set(c), {"id", "path", "line", "case", "claim"})
            self.assertEqual(c["claim"], "[reviewer] rounding issue")

    def test_mismatch(self):
        for key in ("model", "head", "base", "escalated", "wall_seconds"):
            old = self.d[key]
            self.d[key] = 0 if key == "wall_seconds" else "mismatch"
            with self.assertRaises(ValueError):
                self.load()
            self.d[key] = old
        self.patch.write_bytes(b"another patch")
        with self.assertRaises(ValueError):
            self.load()

    def test_grade_coverage_and_duplicate_bug(self):
        self.d["items"] *= 2
        ledger, blind = self.load()

        def report(grades):
            return score(ledger, ["case-1"], ["neon", "archived"], grades)

        self.assertNotIn("confirmed_union", report({}))
        grades = {
            c["id"]: {"status": "confirmed", "issue": "same", "reason": "rounded twice"}
            for c in blind
        }
        self.assertEqual(report(grades)["confirmed_union"], 1)
        self.assertEqual(report(grades)["arms"]["neon"]["duplicates"], 1)
        self.assertEqual(report(grades)["pairwise"]["neon / archived"], [0, 1, 0])


if __name__ == "__main__":
    unittest.main()
