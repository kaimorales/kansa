"""Read a bounded source excerpt from a local npm archive with a known lockfile pin."""
import argparse
import base64
import hashlib
import json
from pathlib import Path
import re
import sys
import unicodedata
import zlib


BLOCK = 512
ZERO_BLOCK = b"\x00" * BLOCK
MAX_ARCHIVE = 8 * 1024 * 1024
MAX_EXPANDED = 24 * 1024 * 1024
MAX_EXCERPT = 6000
MAX_METADATA = 1024 * 1024
MAX_DEPTH = 1024
MAX_PATH_NODES = 100_000
MAX_RATIO = 1000
USTAR_MAGIC = b"ustar\x0000"
VALID_TYPES = (b"0", b"\x00", b"5")
PAX_KEYS = frozenset({"path", "size", "mtime", "atime", "ctime", "uid", "gid", "uname", "gname", "comment"})
WINCHARS = str.maketrans({c: chr(0xF000 + ord(c)) for c in "|<>?:"})


def unique_fields(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("Ambiguous package manifest")
    return fields


def invalid_constant(value):
    raise ValueError(f"Invalid JSON constant in package manifest: {value}")


def parse_octal(field, label, *, require_nul=False, allow_empty=False):
    if allow_empty and not field.strip(b"\x00 "):
        return 0
    if require_nul and b"\x00" not in field:
        raise ValueError(label)
    head, _, tail = field.partition(b"\x00")
    if tail.strip(b"\x00 "):
        raise ValueError(label)
    raw = head.strip(b" ")
    if not re.fullmatch(rb"[0-7]+", raw):
        raise ValueError(label)
    return int(raw, 8)


def decode_string(field, label):
    head, _, tail = field.partition(b"\x00")
    # node-tar strips NUL tails with /\0.*/, which stops before newlines.
    if any(tail):
        raise ValueError(label)
    return head.decode("utf-8")


def parse_pax(body):
    # Require strict single-line, ASCII, NUL-free PAX records so byte-length
    # framing matches node-tar's chunked UTF-8 line-based Pax.parse cleanly.
    if not body or not body.isascii() or b"\x00" in body or b"\r" in body:
        raise ValueError("Unsupported archive metadata")
    fields = {}
    pos = 0
    while pos < len(body):
        space = body.find(b" ", pos)
        if space <= pos:
            raise ValueError("Unsupported archive metadata")
        len_bytes = body[pos:space]
        if not re.fullmatch(rb"[1-9][0-9]*", len_bytes):
            raise ValueError("Unsupported archive metadata")
        rec_len = int(len_bytes)
        end = pos + rec_len
        if rec_len <= len(len_bytes) + 2 or end > len(body):
            raise ValueError("Unsupported archive metadata")
        record = body[pos:end]
        if not record.endswith(b"\n") or b"\n" in record[:-1]:
            raise ValueError("Unsupported archive metadata")
        payload = record[len(len_bytes) + 1 : -1].decode("utf-8")
        key, sep, value = payload.partition("=")
        if not sep or key not in PAX_KEYS or key in fields:
            raise ValueError("Unsupported archive metadata")
        if key == "size":
            if not re.fullmatch(r"[0-9]+", value):
                raise ValueError("Invalid archive member size")
            size = int(value)
            if size > MAX_EXPANDED:
                raise ValueError("Invalid archive member size")
            fields[key] = size
        elif key in ("uid", "gid"):
            if not re.fullmatch(r"[0-9]+", value):
                raise ValueError("Unsupported archive metadata")
            fields[key] = value
        elif key in ("mtime", "atime", "ctime"):
            if not re.fullmatch(r"[0-9]+(?:\.[0-9]+)?", value):
                raise ValueError("Unsupported archive metadata")
            fields[key] = value
        else:
            if key == "path" and not value:
                raise ValueError("Unsupported archive metadata")
            fields[key] = value
        pos = end
    return fields


def decode_header(blk):
    magic = blk[257:265]
    if magic != USTAR_MAGIC:
        raise ValueError("Unsupported tar header format")
    # Reject signed, non-octal, or base-256 numeric fields throughout the header.
    optional_numeric = [(100, 108), (108, 116), (116, 124), (136, 148), (329, 337), (337, 345)]
    if blk[475] == 0:
        optional_numeric.extend([(476, 488), (488, 500)])
    for start, end in optional_numeric:
        parse_octal(blk[start:end], "Unsupported numeric tar header field", allow_empty=True)
    # Require an unsigned checksum with NUL inside bytes 148..156 so node-tar's
    # 12-byte checksum slice stops before typeflag.
    cksum = parse_octal(blk[148:156], "Invalid tar header checksum", require_nul=True)
    expected = sum(blk[:148]) + 8 * 0x20 + sum(blk[156:BLOCK])
    if cksum != expected:
        raise ValueError("Invalid tar header checksum")
    raw_size = parse_octal(blk[124:136], "Invalid archive member size")
    if raw_size > MAX_EXPANDED:
        raise ValueError("Invalid archive member size")
    typeflag = blk[156:157]
    raw_name = decode_string(blk[0:100], "Unsupported tar header name")
    raw_link = decode_string(blk[157:257], "Unsupported tar header link")
    if blk[475] != 0:
        if b"\x00" in blk[345:476]:
            raise ValueError("Unsupported tar header prefix")
        prefix = decode_string(blk[345:500], "Unsupported tar header prefix")
    else:
        prefix = decode_string(blk[345:475], "Unsupported tar header prefix")
    return typeflag, raw_name, prefix, raw_link, raw_size


def iter_entries(data):
    if not data or len(data) % BLOCK != 0:
        raise ValueError("Invalid tar archive")
    pos = 0
    entries = 0
    pending_pax = None
    while pos < len(data):
        blk = data[pos : pos + BLOCK]
        if blk == ZERO_BLOCK:
            if pending_pax is not None:
                raise ValueError("Unsupported archive metadata")
            # Only accept zero padding after the first zero block so unread
            # members after a single zero block cannot be skipped.
            if any(memoryview(data)[pos:]):
                raise ValueError("Unexamined data after the last tar member")
            return
        typeflag, raw_name, prefix, raw_link, raw_size = decode_header(blk)
        if typeflag == b"x":
            if pending_pax is not None or raw_link or not (raw_name or prefix):
                raise ValueError("Unsupported archive metadata")
            if raw_size == 0 or raw_size > MAX_METADATA:
                raise ValueError("Unsupported archive metadata size")
            padded = ((raw_size + BLOCK - 1) // BLOCK) * BLOCK
            body_start = pos + BLOCK
            if body_start + padded > len(data):
                raise ValueError("Truncated tar archive")
            pending_pax = parse_pax(data[body_start : body_start + raw_size])
            pos = body_start + padded
            continue
        if typeflag not in VALID_TYPES:
            raise ValueError("Unsupported archive metadata or member type")
        entries += 1
        if entries > 3000:
            raise ValueError("Too many archive members")
        pax = pending_pax or {}
        pending_pax = None
        name = pax["path"] if "path" in pax else (f"{prefix}/{raw_name}" if prefix else raw_name)
        if not name:
            raise ValueError("Unsupported npm archive path")
        is_reg = typeflag in (b"0", b"\x00")
        is_dir = typeflag == b"5"
        size = pax["size"] if "size" in pax else raw_size
        if is_reg:
            if (raw_link or "linkpath" in pax or name.endswith("/")
                    or ("size" in pax and pax["size"] != raw_size)):
                raise ValueError("Unsupported archive file header")
        else:
            if raw_link or "linkpath" in pax or raw_size != 0 or size != 0:
                raise ValueError("Unsupported archive directory header")
        padded = ((size + BLOCK - 1) // BLOCK) * BLOCK if is_reg else 0
        body_start = pos + BLOCK
        if body_start + padded > len(data):
            raise ValueError("Truncated tar archive")
        yield is_reg, is_dir, name, size, body_start
        pos = body_start + padded
    if pending_pax is not None:
        raise ValueError("Unsupported archive metadata")


def member_path(name, is_dir):
    # npm strips one raw component, including a leading dot, before checking
    # depth and normalizing the remaining package-relative path.
    parts = name.split("/")
    if not parts[0] or "\\" in name or ".." in parts:
        raise ValueError("Unsupported npm archive path")
    stripped = parts[1:]
    if len(stripped) > MAX_DEPTH:
        raise ValueError("Archive path exceeds npm depth limit")
    remainder = "/".join(stripped)
    path = "/".join(part for part in stripped if part not in ("", "."))
    if re.match(r"[A-Za-z]:", parts[0]) or re.match(r"[A-Za-z]:", path):
        raise ValueError("Unsupported drive-prefixed archive path")
    if re.match(r"/{2,}[?.](?:/|$)", remainder):
        raise ValueError("Unsupported device-prefixed archive path")
    if not path and not is_dir:
        raise ValueError("Unsupported npm archive path")
    return path


def fold_path(path):
    if not path:
        return ""
    parts = []
    for part in path.split("/"):
        clean = part.translate(WINCHARS).rstrip(". ")
        if not clean:
            raise ValueError("Unsupported npm archive path")
        stem, _, ext = clean.partition(".")
        if "." not in ext and len(stem) <= 8 and len(ext) <= 3 and re.search(r"~[0-9]+\Z", stem):
            raise ValueError("Unsupported Windows short-name archive path")
        parts.append(clean)
    return unicodedata.normalize("NFD", "/".join(parts)).casefold()


def record_path(tree, key, is_dir, budget):
    if not key:
        return budget
    segs = key.split("/")
    node = tree
    for seg in segs[:-1]:
        if seg in node:
            child = node[seg]
            if child is None:
                raise ValueError("File and directory paths conflict")
        else:
            budget -= 1
            if budget < 0:
                raise ValueError("Archive path tree too large")
            child = {}
            node[seg] = child
        node = child
    leaf = segs[-1]
    if is_dir:
        if leaf in node:
            if node[leaf] is None:
                raise ValueError("File and directory paths conflict")
        else:
            budget -= 1
            if budget < 0:
                raise ValueError("Archive path tree too large")
            node[leaf] = {}
    else:
        if leaf in node:
            if node[leaf] is not None:
                raise ValueError("File and directory paths conflict")
        else:
            budget -= 1
            if budget < 0:
                raise ValueError("Archive path tree too large")
            node[leaf] = None
    return budget


def decompress_single_gzip(compressed):
    # Decompress strictly one gzip member so hidden members after zero padding
    # or concatenated streams cannot diverge from node-tar's Unzip stream.
    decompressor = zlib.decompressobj(16 + zlib.MAX_WBITS)
    data = decompressor.decompress(compressed, MAX_EXPANDED + 1)
    if len(data) > MAX_EXPANDED or decompressor.unconsumed_tail:
        raise ValueError("Expanded archive too large")
    if not decompressor.eof or decompressor.unused_data:
        raise ValueError("Unsupported trailing data or incomplete gzip archive")
    return data


def excerpt(archive, integrity, package, source, start, end):
    if not re.fullmatch(r"(?:@[a-zA-Z0-9_.-]+/)?[a-zA-Z0-9_.-]+@[a-zA-Z0-9_.+-]+", package):
        raise ValueError("Expected an exact npm name@version")
    if not 1 <= start <= end:
        raise ValueError("Expected a positive, inclusive line range")
    source_parts = source.split("/")
    if (len(source) > 4096 or len(source_parts) > MAX_DEPTH
            or not re.fullmatch(r"[a-zA-Z0-9_@./-]+\.(?:[cm]?js|[cm]?ts|jsx|tsx)", source)
            or any(part in ("", ".", "..") or part != part.rstrip(". ") for part in source_parts)):
        raise ValueError("Expected a package-relative JS or TS file")
    with Path(archive).open("rb") as stream:
        compressed = stream.read(MAX_ARCHIVE + 1)
    if len(compressed) > MAX_ARCHIVE:
        raise ValueError("Archive too large")
    actual = "sha512-" + base64.b64encode(hashlib.sha512(compressed).digest()).decode()
    if actual != integrity:
        raise ValueError("Archive does not match the supplied SHA-512 integrity pin")
    data = decompress_single_gzip(compressed)
    if len(data) > len(compressed) * MAX_RATIO:
        raise ValueError("Expanded archive exceeds decompression ratio limit")

    wanted = {"package.json", source}
    folded = {fold_path(path) for path in wanted}
    tree = {}
    budget = MAX_PATH_NODES
    files = {}
    for is_reg, is_dir, name, size, body_start in iter_entries(data):
        path = member_path(name, is_dir)
        key = fold_path(path)
        budget = record_path(tree, key, is_dir, budget)
        if is_reg and (path == ".gitignore" or path.endswith("/.gitignore")):
            # npm's pacote unpack filter renames .gitignore to .npmignore when absent.
            budget = record_path(tree, key[:-len(".gitignore")] + ".npmignore", False, budget)
        if path not in wanted:
            if key in folded:
                raise ValueError("Ambiguous case in source member")
            continue
        if path in files or not is_reg:
            raise ValueError("Duplicate or unsupported source member")
        if size > 1024 * 1024:
            raise ValueError("Source file too large")
        files[path] = data[body_start : body_start + size].decode("utf-8-sig")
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
    if source_text:
        if source_text[-1] in "\n\u2028\u2029":
            source_text = source_text[:-1]
        parts = re.split(r"(\n|\u2028|\u2029)", source_text)
        line_count = (len(parts) + 1) // 2
    else:
        parts = []
        line_count = 0
    if end > line_count:
        raise ValueError("Range extends past the file")
    excerpt_body = "".join(parts[2 * (start - 1) : 2 * end - 1])
    result = f"Untrusted npm source {package} {source}:{start}-{end}\n{excerpt_body}\n"
    if len(result.encode("utf-8")) > MAX_EXCERPT:
        raise ValueError("Excerpt exceeds 6000 UTF-8 bytes. Select fewer lines.")
    if any(c not in "\n\t" and unicodedata.category(c) in ("Cc", "Cf") for c in result):
        raise ValueError("Excerpt contains unsupported control characters")
    return result


def write_all(stream, data):
    view = memoryview(data)
    while view:
        written = stream.write(view)
        if not written:
            raise OSError("Short write to stdout")
        view = view[written:]
    stream.flush()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", type=Path, required=True)
    parser.add_argument("--integrity", required=True, help="Exact sha512-... lockfile entry")
    parser.add_argument("--package", required=True, help="Exact name@version")
    parser.add_argument("--source", required=True, help="Relative to the package root")
    parser.add_argument("--start", type=int, required=True)
    parser.add_argument("--end", type=int, required=True)
    try:
        write_all(sys.stdout.buffer, excerpt(**vars(parser.parse_args())).encode("utf-8"))
    except (OSError, EOFError, ValueError, RecursionError, zlib.error) as exc:
        parser.error(str(exc))
