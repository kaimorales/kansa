"""Print the MIT license and notices for the three GitHub release targets."""
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
TARGETS = ("x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc", "aarch64-apple-darwin")


def notices(package):
    name, version = package["name"], package["version"]
    directory = Path(package["manifest_path"]).parent
    files = {p.name.lower(): p for p in directory.iterdir() if p.is_file()}
    terms = package["license"]
    if terms == "MPL-2.0":
        yield f"Source under MPL-2.0: https://crates.io/api/v1/crates/{name}/{version}/download"
        yield files["license.txt"].read_text(encoding="utf-8")
        return
    # Select MIT when offered. Review new conjunctions before shipping them.
    if terms == "(MIT OR Apache-2.0) AND Unicode-3.0":
        yield files["license-unicode"].read_text(encoding="utf-8")
    elif not terms or "MIT" not in terms.replace("/", " ").split() or " AND " in terms:
        raise ValueError(f"Review license for {name} {version}: {terms}")
    if (name, version) == ("tree-sitter-typescript", "0.23.2"):
        # The crate omits LICENSE. Copied from its .cargo_vcs_info.json revision
        # https://github.com/tree-sitter/tree-sitter-typescript/blob/f975a621f4e7f532fe322e13c4f79495e0a7b2e7/LICENSE
        yield (ROOT / "licenses/tree-sitter-typescript-0.23.2.txt").read_text(encoding="utf-8")
        return
    for key in ("copyright", "notice", "notice.txt"):
        if key in files:
            yield files[key].read_text(encoding="utf-8")
    for key in ("license-mit", "license-mit.md", "license", "license.txt"):
        if key in files:
            yield files[key].read_text(encoding="utf-8")
            return
    raise ValueError(f"Missing license for {name} {version}")


def main():
    crates = {}
    for target in TARGETS:
        metadata = json.loads(subprocess.check_output([
            "cargo", "metadata", "--format-version", "1", "--locked",
            "--filter-platform", target,
        ], cwd=ROOT))
        for package in metadata["packages"]:
            if package["id"] != metadata["resolve"]["root"]:
                crates[package["name"], package["version"]] = package
    print("Kansa\n")
    print((ROOT / "LICENSE").read_text(encoding="utf-8"))
    print("Third-party notices (including build dependencies)\n")
    for (name, version), package in sorted(crates.items()):
        print(f"\n--- {name} {version} ---\n")
        for notice in notices(package):
            print(notice.strip(), end="\n\n")


if __name__ == "__main__":
    main()
