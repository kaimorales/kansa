"""Exercise local dependency inspection with invented npm archives."""
import base64
import gzip
import hashlib
import io
import os
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import npm_context


class NpmContextTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.archive = Path(tmp.name) / "fixture.tgz"
        self.manifest = b'{"name":"@lab/display","version":"1.0.2"}'
        self.source = b"function show() {\r\n  return true;\r\n}\r\n"
        self.write()

    def write(self, extra=(), source=None, root="package/", source_header=None):
        with tarfile.open(self.archive, "w:gz") as tar:
            for path, data in [("package.json", self.manifest),
                               ("dist/view.js", self.source if source is None else source), *extra]:
                item = path if isinstance(path, tarfile.TarInfo) else tarfile.TarInfo(root + path)
                if path == "dist/view.js" and source_header is not None:
                    item = source_header
                if data is None:
                    item.type = tarfile.SYMTYPE
                    item.linkname = "dist/view.js"
                    tar.addfile(item)
                else:
                    item.size = len(data)
                    tar.addfile(item, io.BytesIO(data))
        self.pin()

    def pin(self):
        digest = hashlib.sha512(self.archive.read_bytes()).digest()
        self.args = dict(archive=self.archive, integrity="sha512-" + base64.b64encode(digest).decode(),
                         package="@lab/display@1.0.2", source="dist/view.js", start=2, end=3)

    def read(self, **changes):
        return npm_context.excerpt(**{**self.args, **changes})

    def test_exact_range_without_extraction(self):
        self.assertEqual(self.read(), "Untrusted npm source @lab/display@1.0.2 dist/view.js:2-3\n"
                                      "  return true;\n}\n")
        self.assertEqual(list(self.archive.parent.iterdir()), [self.archive])

    def test_pin_identity_and_bounds(self):
        for args in (dict(integrity="sha512-wrong"), dict(package="@lab/display@2.0.0"),
                     dict(package="another@1.0.2"), dict(source="../view.js"),
                     dict(source="missing.ts"), dict(start=0), dict(start=4), dict(end=4)):
            with self.subTest(args=args), self.assertRaises(ValueError):
                self.read(**args)

    def test_rejects_duplicate_or_linked_members(self):
        for name in ("package.json", "dist/view.js"):
            self.write([(name, b"ambiguous")])
            with self.assertRaisesRegex(ValueError, "Duplicate"):
                self.read()
        self.write([("alias.js", None)])
        with self.assertRaisesRegex(ValueError, "unsupported"):
            self.read(source="alias.js")

    def test_rejects_global_path_metadata(self):
        # A global PAX path must not silently rename later members.
        data = gzip.decompress(self.archive.read_bytes())
        with tarfile.open(fileobj=io.BytesIO(data)) as tar:
            tar.getmembers()
            offset = tar.offset
        header = tarfile.TarInfo.create_pax_global_header({"path": "package/other.js"})
        self.archive.write_bytes(gzip.compress(data[:offset] + header + data))
        self.pin()
        with self.assertRaisesRegex(ValueError, "metadata"):
            self.read()

    def test_rejects_ambiguous_pax_fields(self):
        for fields in ({"path": "package/dist/view.js/"}, {"GNU.sparse.realsize": "11"}):
            header = tarfile.TarInfo("package/dist/view.js")
            header.pax_headers = fields
            self.write(source_header=header)
            with self.subTest(fields=fields), self.assertRaises(ValueError):
                self.read(start=1, end=1)

    def test_accepts_directory_but_not_a_link_as_parent(self):
        parent = tarfile.TarInfo("package/dist")
        parent.type = tarfile.DIRTYPE
        self.write([(parent, b"")])
        self.assertTrue(self.read().endswith("  return true;\n}\n"))
        self.write([("dist", None)])
        with self.assertRaisesRegex(ValueError, "conflict"):
            self.read()

    def test_validates_size_even_on_unselected_members(self):
        other = tarfile.TarInfo("package/other.txt")
        other.pax_headers["size"] = "1_0"
        self.write([(other, b"0123456789")])
        with self.assertRaisesRegex(ValueError, "size"):
            self.read()

    def test_rejects_inconsistent_file_headers(self):
        directory = tarfile.TarInfo("package/dist/view.js/")
        linked = tarfile.TarInfo("package/dist/view.js")
        linked.linkname = "elsewhere.js"
        for header in (directory, linked):
            self.write(source_header=header)
            with self.subTest(header=header.name), self.assertRaises(ValueError):
                self.read()

    def test_rejects_oversized_metadata_before_trusting_a_path(self):
        header = tarfile.TarInfo("package/other.js")
        header.pax_headers = {"path": "package/dist/view.js"}
        self.write(source_header=header)
        self.assertTrue(self.read().endswith("  return true;\n}\n"))
        header.pax_headers["comment"] = "a" * (1024 * 1024)
        self.write(source_header=header)
        with self.assertRaisesRegex(ValueError, "metadata"):
            self.read()

    def test_rejects_ambiguous_archive_paths(self):
        for alias in ("dist/./view.js", "dist//view.js", "sub/../package.json",
                      "dist\\view.js", "DIST/view.js", "C:/dist/view.js", "dist", "DIST",
                      "dist/view.js/nested"):
            self.write([(alias, b"other")])
            with self.subTest(alias=alias), self.assertRaises(ValueError):
                self.read()

    def test_drive_letter_is_not_an_archive_root(self):
        self.write(root="C:/")
        with self.assertRaisesRegex(ValueError, "drive"):
            self.read()

    def test_strips_one_archive_root_before_matching(self):
        for root in ("./", "display-1.0.2/"):
            with self.subTest(root=root):
                self.write(root=root)
                self.assertTrue(self.read().endswith("  return true;\n}\n"))
        for alias in ("./package.json", "dist/./view.js", "dist//view.js"):
            self.write([(alias, None)], root="display/")
            with self.subTest(alias=alias), self.assertRaisesRegex(ValueError, "Duplicate"):
                self.read()

    def test_leading_dot_is_the_root_component(self):
        # npm installs ./dist/view.js and ./package/dist/view.js at different paths.
        self.write([("package/dist/view.js", b"nested")], root="./")
        self.assertTrue(self.read().endswith("  return true;\n}\n"))
        self.assertTrue(self.read(source="package/dist/view.js", start=1, end=1).endswith("\nnested\n"))

    def test_rejects_unread_members_after_single_zero_block(self):
        self.write([("dist/view.js", b"other")])
        data = gzip.decompress(self.archive.read_bytes())
        with tarfile.open(fileobj=io.BytesIO(data)) as tar:
            offset = tar.getmembers()[-1].offset
        self.archive.write_bytes(gzip.compress(data[:offset] + bytes(tarfile.BLOCKSIZE) + data[offset:]))
        self.pin()
        with self.assertRaisesRegex(ValueError, "Unexamined"):
            self.read()

    def test_leading_utf8_bom(self):
        self.manifest = b"\xef\xbb\xbf" + self.manifest
        self.write(source=b"\xef\xbb\xbf" + self.source)
        self.assertTrue(self.read(start=1, end=1).endswith("\nfunction show() {\n"))

    def test_cli_emits_exact_utf8_budget(self):
        self.write(source=b"x")
        width = len(self.read(start=1, end=1).encode()) - 1
        line = "é" + "x" * (npm_context.MAX_EXCERPT - width - 2)
        self.write(source=line.encode())
        args = {**self.args, "start": 1, "end": 1}
        cmd = [sys.executable, "-B", npm_context.__file__]
        for name, value in args.items():
            cmd.extend(["--" + name, str(value)])
        output = subprocess.check_output(cmd, env=dict(os.environ, PYTHONIOENCODING="ascii"))
        self.assertEqual(len(output), npm_context.MAX_EXCERPT)
        self.assertEqual(output, npm_context.excerpt(**args).encode())

    def test_rejects_non_json_constants_in_manifest(self):
        original = self.manifest
        for constant in (b"NaN", b"Infinity", b"-Infinity"):
            self.manifest = original[:-1] + b',"extra":' + constant + b'}'
            self.write()
            with self.subTest(constant=constant), self.assertRaises(ValueError):
                self.read()

    def test_manifest_must_identify_one_version(self):
        self.manifest = b'{"name":"@lab/display","version":"0.0.1","version":"1.0.2"}'
        self.write()
        with self.assertRaisesRegex(ValueError, "Ambiguous"):
            self.read()

    def test_js_line_separators(self):
        self.write(source="first\u2028second\u2029third".encode())
        self.assertTrue(self.read().endswith("\nsecond\nthird\n"))

    def test_archive_and_output_limits(self):
        for attr in ("MAX_ARCHIVE", "MAX_EXPANDED"):
            with patch.object(npm_context, attr, 10), self.assertRaisesRegex(ValueError, "too large"):
                self.read()
        self.write(source=("é" * 3000).encode())
        with self.assertRaisesRegex(ValueError, "UTF-8 bytes"):
            self.read(start=1, end=1)
        self.write(source=b"example\x1b[2J")
        with self.assertRaisesRegex(ValueError, "control characters"):
            self.read(start=1, end=1)
