"""Exercise the pre-review step with local Git data and invented wheels."""
import hashlib
import subprocess
import tempfile
import unittest
import zipfile
from pathlib import Path

from wheel_context import collect


class WheelContextTests(unittest.TestCase):
    def git(self, *args):
        return subprocess.check_output(
            ["git", "-c", "core.hooksPath=/dev/null", "-c", "user.name=Fixture",
             "-c", "user.email=fixture@example.invalid", "-C", self.repo, *args],
            text=True,
        )

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.repo = Path(tmp.name)
        self.git("init", "-q", "-b", "main")
        self.pin = self.repo / "requirements.txt"
        self.pin.write_text("paper-stock==1.4\n")
        self.src = self.repo / "invoice.py"
        self.src.write_text("from stock import Ledger\n")
        self.git("add", ".")
        self.git("commit", "-qm", "Set up invoice")
        self.src.write_text("from stock import Ledger\nprint(Ledger().balance)\n")
        self.git("add", "invoice.py")
        self.wheel = self.repo / "paper_stock.whl"
        self.write_wheel(
            "raise RuntimeError('must never run')\n"
            "class Ledger:\n"
            "    @property\n"
            "    def balance(self):\n"
            "        return self.sum_items()\n"
            "    def sum_items(self):\n"
            "        return 42\n"
            "    def unrelated(self):\n"
            "        return 7\n"
        )

    def write_wheel(self, source):
        with zipfile.ZipFile(self.wheel, "w") as z:
            z.writestr("paper_stock-1.4.dist-info/METADATA", "Name: paper-stock\nVersion: 1.4\n")
            z.writestr("stock.py", source)
        self.digest = hashlib.sha256(self.wheel.read_bytes()).hexdigest()

    def collect(self, base=None):
        return collect(self.repo, self.wheel, self.digest, base=base)

    def test_staged_only_and_committed_equivalent(self):
        self.src.write_text("print('unstaged')\n")
        self.pin.write_text("paper-stock==2.0\n")
        before = self.git("status", "--porcelain")
        text = self.collect()
        self.assertEqual(before, self.git("status", "--porcelain"))
        for piece in ("Ledger.balance", "@property", "return 42", "stock.py:", self.digest):
            self.assertIn(piece, text)
        self.assertNotIn("unrelated", text)
        self.assertNotIn("must never run", text)
        self.git("commit", "-qm", "Print balance")
        self.assertEqual(self.collect("HEAD^"), text)
        self.assertEqual(self.collect(), "")

    def test_unpinned_or_wrong_version_is_silent(self):
        for spec in ["paper-stock>=1.4", "paper-stock==1.40", "other==1.4", "# paper-stock==1.4"]:
            self.pin.write_text(spec + "\n")
            self.git("add", "requirements.txt")
            self.assertEqual(self.collect(), "")

    def test_digest_required(self):
        with self.assertRaises(ValueError):
            collect(self.repo, self.wheel, "0" * 64)

    def test_manifest_and_async_method(self):
        self.git("rm", "-q", "requirements.txt")
        (self.repo / "manifest.json").write_text('{"requirements":["paper_stock==1.4"]}')
        self.src.write_text("import stock\nasync def bill(client):\n    return await client.total()\n")
        self.git("add", "manifest.json", "invoice.py")
        self.write_wheel("class Remote:\n    async def total(self):\n        return 12\n")
        self.assertIn("Remote.total", self.collect())

    def test_no_import_or_no_matching_method(self):
        self.src.write_text("print(other.balance)\n")
        self.git("add", "invoice.py")
        self.assertEqual(self.collect(), "")
        self.write_wheel("class Inventory:\n    def size(self): return 1\n")
        self.src.write_text("import stock\nprint(other.balance)\n")
        self.git("add", "invoice.py")
        self.assertEqual(self.collect(), "")

    def test_oversized_definition_is_omitted(self):
        self.write_wheel("class Ledger:\n    def balance(self): return '" + "ø" * 5000 + "'\n")
        self.assertEqual(self.collect(), "")

    def test_direct_helper_precedes_unrelated_same_name_matches(self):
        # A common property name can fill the budget before the helper explains it.
        self.write_wheel(
            "class Ledger:\n"
            "    def balance(self): return self.compute()\n"
            "    def compute(self): return 42\n"
            + "".join(
                f"class Other{i}:\n    def balance(self): return '{'ø' * 300}'\n"
                for i in range(15)
            )
        )
        text = self.collect()
        self.assertIn("Ledger.compute", text)
        self.assertLessEqual(len(text.encode()), 6000)
        self.assertEqual(text, self.collect())

    def test_same_patch_different_provider(self):
        self.src.write_text("from stock import Ledger\nprint(Ledger().entries(3))\n")
        self.git("add", "invoice.py")
        staged = self.git("write-tree")
        for implementation in ("self.all()[:limit]", "self.all()"):
            self.write_wheel(
                "class Ledger:\n"
                "    def entries(self, limit):\n"
                f"        return {implementation}\n"
            )
            self.assertEqual(self.git("write-tree"), staged)
            self.assertEqual(self.collect().splitlines()[-1], "        return " + implementation)

    def test_sibling_manifest_overrides_global_pin(self):
        manifest = self.repo / "manifest.json"
        for content in ('{"requirements":["paper-stock==2"]}', '[]', 'invalid'):
            manifest.write_text(content)
            self.git("add", "manifest.json")
            self.assertEqual(self.collect(), "")

    def test_mixed_constraints_are_ambiguous(self):
        self.pin.write_text("paper-stock==1.4\npaper_stock==1.7\n")
        self.git("add", "requirements.txt")
        self.assertEqual(self.collect(), "")

    def test_only_attributes_present_in_new_code_count(self):
        self.git("commit", "-qm", "Print balance")
        self.src.write_text(
            "from stock import Ledger\n"
            "# Retired Ledger.balance\n"
            "print('Ledger.balance')\n"
        )
        self.git("add", "invoice.py")
        self.assertEqual(self.collect(), "")
