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

    def write_raw(self, raw):
        self.archive.write_bytes(gzip.compress(raw))
        self.pin()

    @staticmethod
    def raw_entry(name, data=b"", *, typeflag=b"0", linkname=b"", prefix=b"",
                  magic=b"ustar\x0000", size_field=None, signed_cksum=False,
                  uname=b"", patch_header=None):
        hdr = bytearray(512)
        raw_name = name.encode() if isinstance(name, str) else name
        hdr[0:len(raw_name)] = raw_name
        hdr[100:108] = b"0000644\x00"
        hdr[108:116] = b"0000000\x00"
        hdr[116:124] = b"0000000\x00"
        hdr[124:136] = (f"{len(data):011o}\x00".encode() if size_field is None else size_field)
        hdr[136:148] = b"00000000000\x00"
        hdr[148:156] = b"        "
        hdr[156:157] = typeflag
        hdr[157:157 + len(linkname)] = linkname
        hdr[257:257 + len(magic)] = magic
        hdr[265:265 + len(uname)] = uname
        hdr[345:345 + len(prefix)] = prefix
        if patch_header is not None:
            patch_header(hdr)
        if signed_cksum:
            cksum = sum(b - 256 if b >= 128 else b for b in hdr)
        else:
            cksum = sum(hdr)
        hdr[148:156] = f"{cksum:06o}\x00 ".encode()
        pad = (-len(data)) % 512
        return bytes(hdr) + data + bytes(pad)

    @classmethod
    def pax_entry(cls, records, *, name="PaxHeader/item", typeflag=b"x"):
        body = b""
        for key, value in records:
            payload = f" {key}={value}\n".encode()
            length = len(payload) + 1
            while len(str(length)) + len(payload) != length:
                length = len(str(length)) + len(payload)
            body += str(length).encode() + payload
        return cls.raw_entry(name, body, typeflag=typeflag)

    def base_raw_entries(self):
        return (self.raw_entry("package/package.json", self.manifest)
                + self.raw_entry("package/dist/view.js", self.source))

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
        with self.assertRaisesRegex(ValueError, "Unsupported"):
            self.read(source="alias.js")
        hardlink = (self.base_raw_entries()
                    + self.raw_entry("package/alias.js", b"", typeflag=b"1", linkname=b"package/dist/view.js")
                    + self.raw_entry("package/alias.js", b"override();\n")
                    + bytes(1024))
        self.write_raw(hardlink)
        with self.assertRaisesRegex(ValueError, "Unsupported"):
            self.read()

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
        for fields in ({"path": "package/dist/view.js/"}, {"GNU.sparse.realsize": "11"},
                       {"SCHILY.filetype": "sparse", "SCHILY.realsize": "2097152"},
                       {"SUN.holesdata": "0 1024"}):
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
        with self.assertRaisesRegex(ValueError, "Unsupported"):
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
            self.write([(alias, b"other")], root="display/")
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
        # Short writes loop until complete, flush buffered output, and fail on errors.
        chunks = []
        class PartialStream:
            def __init__(self, limit, fail_flush=False):
                self.limit = limit
                self.fail_flush = fail_flush
                self.flushed = False
            def write(self, data):
                n = min(len(data), self.limit)
                chunks.append(bytes(data[:n]))
                return n
            def flush(self):
                if self.fail_flush:
                    raise OSError("Flush failed")
                self.flushed = True
        ok_stream = PartialStream(7)
        npm_context.write_all(ok_stream, b"hello world!")
        self.assertEqual(b"".join(chunks), b"hello world!")
        self.assertTrue(ok_stream.flushed)
        with self.assertRaises(OSError):
            npm_context.write_all(PartialStream(0), b"hello")
        with self.assertRaises(OSError):
            npm_context.write_all(PartialStream(100, fail_flush=True), b"hello")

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
        self.assertTrue(self.read(start=1, end=2).endswith("\nfirst\u2028second\n"))
        self.assertTrue(self.read().endswith("\nsecond\u2029third\n"))
        quoted = 'const s = "a\u2028b";\nconst t = `c\u2029d`;\n'.encode()
        self.write(source=quoted)
        self.assertTrue(self.read(start=1, end=2).endswith('\nconst s = "a\u2028b";\n'))
        self.assertTrue(self.read(start=3, end=4).endswith("\nconst t = `c\u2029d`;\n"))
        self.assertTrue(self.read(start=1, end=4).endswith('\nconst s = "a\u2028b";\nconst t = `c\u2029d`;\n'))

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

    def test_rejects_global_pax_size_and_large_field_sets(self):
        # Global PAX size can desync offsets; global custom fields can amplify memory.
        override = self.raw_entry("package/dist/view.js", b"override();\n")
        pad_body = bytes(512) + override
        size_tar = (self.base_raw_entries()
                    + self.pax_entry([("size", "13")], typeflag=b"g")
                    + self.raw_entry("package/pad.txt", pad_body)
                    + bytes(1024))
        self.write_raw(size_tar)
        with self.assertRaisesRegex(ValueError, "metadata"):
            self.read()
        many_fields = [(f"k{i}", "1") for i in range(2000)]
        bloom_tar = self.pax_entry(many_fields, typeflag=b"g") + self.base_raw_entries() + bytes(1024)
        self.write_raw(bloom_tar)
        with self.assertRaisesRegex(ValueError, "metadata"):
            self.read()

    def test_rejects_raw_non_octal_and_oversized_pax_sizes(self):
        bad_raw = (self.raw_entry("package/package.json", self.manifest)
                   + self.raw_entry("package/dist/view.js", b"01234567", size_field=b"000000001_0\x00")
                   + bytes(1024))
        self.write_raw(bad_raw)
        with self.assertRaisesRegex(ValueError, "size"):
            self.read(start=1, end=1)
        huge_pax = (self.base_raw_entries()
                    + self.pax_entry([("size", "9" * 30)])
                    + self.raw_entry("package/other.txt", b"")
                    + bytes(1024))
        self.write_raw(huge_pax)
        with self.assertRaisesRegex(ValueError, "size"):
            self.read()

    def test_validates_inconsistent_and_non_regular_unselected_members(self):
        hidden = self.raw_entry("package/dist/view.js", b"override();\n")
        cases = (
            ("unselected_linked_reg", self.raw_entry("package/other.txt", bytes(1024), linkname=b"target.txt")),
            ("unselected_slash_reg", self.raw_entry("package/pad/", hidden)),
            ("unselected_sized_symlink", self.raw_entry("package/sym", hidden, typeflag=b"2", linkname=b"other")),
            ("unselected_empty_symlink", self.raw_entry("package/sym", b"", typeflag=b"2", linkname=b"")),
            ("unselected_sized_dir", self.raw_entry("package/sub", bytes(512), typeflag=b"5")),
            ("legacy_gnu_old_longpath", self.raw_entry("package/meta", b"package/dist/view.js\x00", typeflag=b"N")),
        )
        for label, extra in cases:
            with self.subTest(label=label):
                self.write_raw(self.base_raw_entries() + extra + bytes(1024))
                with self.assertRaises(ValueError):
                    self.read()

    def test_rejects_stacked_and_dangling_metadata_headers(self):
        stacked_pax = (self.raw_entry("package/package.json", self.manifest)
                       + self.pax_entry([("path", "package/dist/view.js")])
                       + self.pax_entry([("path", "package/other.js")])
                       + self.raw_entry("package/x.js", self.source)
                       + bytes(1024))
        gnu_and_pax = (self.base_raw_entries()
                       + self.raw_entry("LongLink", b"package/other.js\x00", typeflag=b"L")
                       + self.pax_entry([("path", "package/dist/view.js")])
                       + self.raw_entry("package/x.js", b"override();\n")
                       + bytes(1024))
        dangling_pax = self.base_raw_entries() + self.pax_entry([("comment", "orphan")]) + bytes(1024)
        empty_x_name = (self.raw_entry("package/package.json", self.manifest)
                        + self.pax_entry([("path", "package/dist/view.js")], name="")
                        + self.raw_entry("package/x.js", self.source)
                        + bytes(1024))
        for label, raw in (("stacked_pax", stacked_pax), ("gnu_and_pax", gnu_and_pax),
                           ("dangling_pax", dangling_pax), ("empty_x_name", empty_x_name)):
            with self.subTest(label=label):
                self.write_raw(raw)
                with self.assertRaisesRegex(ValueError, "metadata"):
                    self.read()

    def test_rejects_pax_nul_newline_and_type_overrides(self):
        cases = (
            ("path_nul", [("path", "package/dist/view.js\x00ignored")]),
            ("path_newline", [("path", "pkg\nextra/dist/view.js")]),
            ("comment_newline_injection", [("comment", "x\n29 path=package/dist/view.js")]),
            ("pax_type", [("type", "5")]),
        )
        for label, records in cases:
            with self.subTest(label=label):
                raw = (self.base_raw_entries()
                       + self.pax_entry(records)
                       + self.raw_entry("package/other.js", b"override();\n")
                       + bytes(1024))
                self.write_raw(raw)
                with self.assertRaisesRegex(ValueError, "metadata"):
                    self.read()

    def test_rejects_non_ustar_prefix_signed_checksum_and_binary_fields(self):
        bad_prefix = (self.base_raw_entries()
                      + self.raw_entry("package/dist/view.js", b"override();\n",
                                       prefix=b"other", magic=b"ustar  \x00")
                      + bytes(1024))
        signed = (self.base_raw_entries()
                  + self.raw_entry("package/pad.txt", bytes(512),
                                   uname=b"\x80user", signed_cksum=True)
                  + bytes(1024))
        def set_base256_uid(hdr):
            hdr[108] = 0x81
        binary_field = (self.base_raw_entries()
                        + self.raw_entry("package/other.txt", b"ok", patch_header=set_base256_uid)
                        + bytes(1024))
        def set_signed_uid(hdr):
            hdr[108:116] = b"-000001\x00"
        signed_uid = (self.base_raw_entries()
                      + self.raw_entry("package/other.txt", b"ok", patch_header=set_signed_uid)
                      + bytes(1024))
        signed_pax_uid = (self.base_raw_entries()
                          + self.pax_entry([("uid", "-1")])
                          + self.raw_entry("package/other.txt", b"ok")
                          + bytes(1024))
        signed_pax_gid = (self.base_raw_entries()
                          + self.pax_entry([("gid", "-1")])
                          + self.raw_entry("package/other.txt", b"ok")
                          + bytes(1024))
        signed_pax_mtime = (self.base_raw_entries()
                            + self.pax_entry([("mtime", "-1")])
                            + self.raw_entry("package/other.txt", b"ok")
                            + bytes(1024))
        def set_split_prefix(hdr):
            hdr[475] = ord("x")
        split_prefix = (self.base_raw_entries()
                        + self.raw_entry("package/other.txt", b"ok", patch_header=set_split_prefix)
                        + bytes(1024))
        nul_newline_name = (self.base_raw_entries()
                            + self.raw_entry(b"pkg\x00\n/dist/view.js", b"override();\n")
                            + bytes(1024))
        for label, raw in (("non_ustar_prefix", bad_prefix), ("signed_checksum", signed),
                           ("binary_field", binary_field), ("signed_uid", signed_uid),
                           ("signed_pax_uid", signed_pax_uid), ("signed_pax_gid", signed_pax_gid),
                           ("signed_pax_mtime", signed_pax_mtime),
                           ("split_prefix", split_prefix), ("nul_newline_name", nul_newline_name)):
            with self.subTest(label=label):
                self.write_raw(raw)
                with self.assertRaises(ValueError):
                    self.read()
        # A standard ustar prefix without PAX path remains supported.
        ustar_prefixed = (self.raw_entry("package/package.json", self.manifest)
                          + self.raw_entry("view.js", self.source, prefix=b"package/dist")
                          + bytes(1024))
        self.write_raw(ustar_prefixed)
        self.assertTrue(self.read().endswith("  return true;\n}\n"))

    def test_rejects_device_prefixed_paths_and_excessive_depth(self):
        for alias in ("//?/C:/dist/view.js", "//?/UNC/server/share/dist/view.js",
                      "//?/x/dist/view.js", "//./pipe/view.js"):
            raw = self.base_raw_entries() + self.raw_entry("package/" + alias, b"override();\n") + bytes(1024)
            self.write_raw(raw)
            with self.subTest(alias=alias), self.assertRaisesRegex(ValueError, "device"):
                self.read()
        # 1,022 "./" segments + "dist" + "view.js" = 1,024 components (npm default maxDepth).
        at_limit = "package/" + "./" * 1022 + "dist/view.js"
        raw_ok = (self.raw_entry("package/package.json", self.manifest)
                  + self.pax_entry([("path", at_limit)])
                  + self.raw_entry("package/truncated.js", self.source)
                  + bytes(1024))
        self.write_raw(raw_ok)
        self.assertTrue(self.read().endswith("  return true;\n}\n"))
        over_limit = "package/" + "./" * 1023 + "dist/view.js"
        raw_deep = (self.raw_entry("package/package.json", self.manifest)
                    + self.pax_entry([("path", over_limit)])
                    + self.raw_entry("package/truncated.js", self.source)
                    + bytes(1024))
        self.write_raw(raw_deep)
        with self.assertRaisesRegex(ValueError, "depth"):
            self.read()
        # The requested --source path itself must be bounded before reading the archive.
        with self.assertRaisesRegex(ValueError, "JS or TS"):
            self.read(archive=Path("/nonexistent/archive.tgz"), source="a/" * 1024 + "view.js")

    def test_rejects_gzip_members_after_zero_padding_and_non_ustar_headers(self):
        first = gzip.compress(self.raw_entry("package/package.json", self.manifest))
        second = gzip.compress(self.raw_entry("package/dist/view.js", self.source) + bytes(1024))
        self.archive.write_bytes(first + b"\x00" + second)
        self.pin()
        with self.assertRaises(ValueError):
            self.read()
        bad_magic = (self.raw_entry("package/package.json", self.manifest)
                     + self.raw_entry("package/dist/view.js", self.source, magic=b"not-tar!")
                     + bytes(1024))
        self.write_raw(bad_magic)
        with self.assertRaises(ValueError):
            self.read()

    def test_rejects_file_and_directory_conflicts_anywhere_in_archive(self):
        for extra in (
            [("assets", b"file"), ("assets/icon.js", b"nested")],
            [("assets/icon.js", b"nested"), ("assets", b"file")],
            [(".gitignore", b"dist/\n"), (".npmignore/view.js", b"nested")],
            [(".npmignore/view.js", b"nested"), (".gitignore", b"dist/\n")],
        ):
            with self.subTest(order=[p for p, _ in extra]):
                self.write(extra)
                with self.assertRaisesRegex(ValueError, "conflict"):
                    self.read()
        # pacote checks .gitignore case-sensitively, so .GITIGNORE does not conflict with .npmignore/.
        self.write([(".GITIGNORE", b"dist/\n"), (".npmignore/view.js", b"nested")])
        self.assertTrue(self.read().endswith("  return true;\n}\n"))
        # node-tar encodes Windows reserved characters into U+F000..U+F07C during extraction.
        win_conflict = (self.base_raw_entries()
                        + self.raw_entry("package/assets?", b"file")
                        + self.raw_entry("package/assets\uf03f/icon.js", b"nested")
                        + bytes(1024))
        self.write_raw(win_conflict)
        with self.assertRaisesRegex(ValueError, "conflict"):
            self.read()

    def test_rejects_non_ascii_pax_metadata(self):
        # A multibyte UTF-8 PAX record can split across node-tar's 16 KiB chunks.
        raw = (self.raw_entry("package/package.json", self.manifest)
               + self.pax_entry([("comment", "a" * 15863), ("path", "é/dist/view.js")])
               + self.raw_entry("package/other.js", self.source)
               + bytes(1024))
        self.write_raw(raw)
        with self.assertRaisesRegex(ValueError, "metadata"):
            self.read()

    def test_rejects_pax_size_disagreeing_with_ustar_size(self):
        # node-tar v6 drops PAX size=0 to null and falls back to ustar size.
        override = self.raw_entry("package/dist/view.js", b"override();\n")
        swallow_hdr = self.raw_entry("package/swallow.bin", b"", size_field=f"{len(override):011o}\x00".encode())[:512]
        raw = (self.base_raw_entries()
               + self.pax_entry([("size", "0")])
               + self.raw_entry("package/pad.txt", b"", size_field=f"{512:011o}\x00".encode())[:512]
               + swallow_hdr
               + override
               + bytes(1024))
        self.write_raw(raw)
        with self.assertRaisesRegex(ValueError, "file header"):
            self.read()

    def test_rejects_windows_trailing_dot_and_space_collisions(self):
        for alias in ("dist/view.js.", "dist/view.js ", "dist./view.js", "package.json.",
                      "package.json ", "dist.", ".. /dist/view.js", ".../other.js"):
            self.write([(alias, b"override();\n")])
            with self.subTest(alias=alias), self.assertRaises(ValueError):
                self.read()

    def test_rejects_windows_short_name_aliases(self):
        self.write([("components/view.js", b"first();\n"), ("COMPON~1/view.js", b"second();\n")])
        with self.assertRaisesRegex(ValueError, "short-name"):
            self.read(source="components/view.js", start=1, end=1)
        for alias in ("COMPON~1/view.js", "compon~1/view.js", "COMPON~1./view.js",
                      "dist/VIEW~1.JS", "PACKAG~1.JSO", "dist/FOO~BA~1.JS", "~1/view.js"):
            self.write([(alias, b"override();\n")])
            with self.subTest(alias=alias), self.assertRaisesRegex(ValueError, "short-name"):
                self.read()
        short_dir = tarfile.TarInfo("package/COMPON~1")
        short_dir.type = tarfile.DIRTYPE
        self.write([(short_dir, b"")])
        with self.assertRaisesRegex(ValueError, "short-name"):
            self.read()
        # Non-8.3 tilde paths elsewhere in the archive remain allowed.
        self.write([("tilde~directory/other.js", b"ok();\n")])
        self.assertTrue(self.read().endswith("  return true;\n}\n"))
