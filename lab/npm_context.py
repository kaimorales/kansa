"""Read a bounded source excerpt from a local npm archive with a known lockfile pin."""
import argparse
import base64
import gzip
import hashlib
import io
import json
from pathlib import Path, PurePosixPath
import re
import sys
import tarfile
import unicodedata
import zlib


MAX_ARCHIVE = 8 * 1024 * 1024
MAX_EXPANDED = 24 * 1024 * 1024
MAX_EXCERPT = 6000
MAX_METADATA = 1024 * 1024


def unique_fields(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("Ambiguous package manifest")
    return fields


def invalid_constant(value):
    raise ValueError(f"Invalid JSON constant in package manifest: {value}")


def member_path(entry, global_headers):
    # tarfile can silently apply global names, trim directory suffixes or
    # change sizes from sparse metadata that npm does not interpret.
    if (entry.issparse() or "path" in global_headers
            or any(k.startswith("GNU.sparse.") for k in entry.pax_headers)
            or (not entry.isdir() and entry.pax_headers.get("path", "").endswith("/"))):
        raise ValueError("Unsupported archive path or sparse metadata")
    size = entry.pax_headers.get("size")
    if entry.size < 0 or (size is not None and not re.fullmatch(r"[0-9]+", size)):
        raise ValueError("Invalid archive member size")
    # npm strips one raw component, including a leading dot, before
    # normalizing the remaining package-relative path.
    parts = entry.name.split("/")
    if not parts[0] or "\\" in entry.name or ".." in parts:
        raise ValueError("Unsupported npm archive path")
    path = "/".join(part for part in parts[1:] if part not in ("", "."))
    if re.match(r"[A-Za-z]:", parts[0]) or re.match(r"[A-Za-z]:", path):
        raise ValueError("Unsupported drive-prefixed archive path")
    return path


def excerpt(archive, integrity, package, source, start, end):
    if not re.fullmatch(r"(?:@[a-zA-Z0-9_.-]+/)?[a-zA-Z0-9_.-]+@[a-zA-Z0-9_.+-]+", package):
        raise ValueError("Expected an exact npm name@version")
    if not 1 <= start <= end:
        raise ValueError("Expected a positive, inclusive line range")
    if (not re.fullmatch(r"[a-zA-Z0-9_@./-]+\.(?:[cm]?js|[cm]?ts|jsx|tsx)", source)
            or any(part in ("", ".", "..") for part in source.split("/"))):
        raise ValueError("Expected a package-relative JS or TS file")
    with Path(archive).open("rb") as stream:
        compressed = stream.read(MAX_ARCHIVE + 1)
    if len(compressed) > MAX_ARCHIVE:
        raise ValueError("Archive too large")
    actual = "sha512-" + base64.b64encode(hashlib.sha512(compressed).digest()).decode()
    if actual != integrity:
        raise ValueError("Archive does not match the supplied SHA-512 integrity pin")
    with gzip.GzipFile(fileobj=io.BytesIO(compressed)) as stream:
        data = stream.read(MAX_EXPANDED + 1)
    if len(data) > MAX_EXPANDED:
        raise ValueError("Expanded archive too large")

    wanted = {"package.json", source}
    folded = {path.casefold() for path in wanted}
    parents = {str(parent).casefold() for parent in PurePosixPath(source).parents}
    children = tuple(path + "/" for path in folded)
    files = {}
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as tar:
        next_header = 0
        for index, entry in enumerate(tar):
            if index >= 3000:
                raise ValueError("Too many archive members")
            # npm skips extended headers over 1 MiB. Bound the whole metadata
            # span, including its own header, before using any path overrides.
            metadata = entry.offset_data - next_header - tarfile.BLOCKSIZE
            if metadata > MAX_METADATA + tarfile.BLOCKSIZE:
                raise ValueError("Unsupported archive metadata size")
            next_header = tar.offset
            path = member_path(entry, tar.pax_headers)
            key = path.casefold()
            if (key in parents and not entry.isdir()) or key.startswith(children):
                raise ValueError("File and directory paths conflict")
            if path not in wanted:
                if key in folded:
                    raise ValueError("Ambiguous case in source member")
                continue
            if (path in files or entry.type not in (tarfile.REGTYPE, tarfile.AREGTYPE)
                    or entry.linkname or entry.name.endswith("/")):
                raise ValueError("Duplicate or unsupported source member")
            if entry.size > 1024 * 1024:
                raise ValueError("Source file too large")
            files[path] = tar.extractfile(entry).read().decode("utf-8-sig")
        # tarfile stops at the first zero block. npm can read another member
        # after a single zero block, so only accept zero padding from here.
        if any(memoryview(data)[tar.offset:]):
            raise ValueError("Unexamined data after the last tar member")
    if files.keys() != wanted:
        raise ValueError("Missing manifest or source file")
    manifest = json.loads(files["package.json"], object_pairs_hook=unique_fields,
                          parse_constant=invalid_constant)
    if not isinstance(manifest, dict):
        raise ValueError("Invalid package manifest")
    name, version = manifest.get("name"), manifest.get("version")
    if not (isinstance(name, str) and isinstance(version, str)
            and name and version and package == name + "@" + version):
        raise ValueError("Expected package name and version do not match")
    source_text = files[source].replace("\r\n", "\n").replace("\r", "\n")
    source_text = source_text.replace("\u2028", "\n").replace("\u2029", "\n")
    lines = source_text.removesuffix("\n").split("\n") if source_text else []
    if end > len(lines):
        raise ValueError("Range extends past the file")
    result = f"Untrusted npm source {package} {source}:{start}-{end}\n"
    result += "\n".join(lines[start - 1:end]) + "\n"
    if len(result.encode("utf-8")) > MAX_EXCERPT:
        raise ValueError("Excerpt exceeds 6000 UTF-8 bytes. Select fewer lines.")
    if any(c not in "\n\t" and unicodedata.category(c) in ("Cc", "Cf") for c in result):
        raise ValueError("Excerpt contains unsupported control characters")
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", type=Path, required=True)
    parser.add_argument("--integrity", required=True, help="Exact sha512-... lockfile entry")
    parser.add_argument("--package", required=True, help="Exact name@version")
    parser.add_argument("--source", required=True, help="Relative to the package root")
    parser.add_argument("--start", type=int, required=True)
    parser.add_argument("--end", type=int, required=True)
    try:
        sys.stdout.buffer.write(excerpt(**vars(parser.parse_args())).encode("utf-8"))
    except (OSError, EOFError, ValueError, RecursionError, tarfile.TarError, zlib.error) as exc:
        parser.error(str(exc))
