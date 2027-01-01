#!/usr/bin/env python3
"""Tiny stdlib PR-review benchmark harness for `kansa check --base main --json`.

Materializes invented Python repositories in temporary directories using
`git init` (no worktrees, no hooks, explicit local fixture author), runs a
supplied `kansa` binary at candidate HEAD, and scores output conservatively.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import time
from dataclasses import asdict, dataclass, replace
from pathlib import Path
from typing import Any, Sequence

from cases import CASES, BenchmarkCase, CommitSpec, ExpectedSignal, select_cases

FIXTURE_AUTHOR_NAME = "Lab Fixture"
FIXTURE_AUTHOR_EMAIL = "fixture@kansa.local"
MAX_CODE_LINES_PER_CASE = 120
CONTROL_PAIRS = (
    ("serial_sort_collision", "clean_serial_sort"),
    ("preview_record_boundary", "clean_preview_boundary"),
    ("workshop_waitlist", "clean_workshop_waitlist"),
    ("print_quote_bindings", "clean_print_quote"),
    ("photo_revision", "clean_photo_revision"),
    ("gallery_preview", "clean_gallery_preview"),
    ("kiosk_availability", "clean_kiosk_availability"),
    ("slideshow_pause", "clean_slideshow_pause"),
    ("night_packet", "clean_night_packet"),
    ("route_labels", "clean_route_labels"),
    ("register_price_refresh", "clean_register_price_refresh"),
    ("bulletin_delivery", "clean_bulletin_delivery"),
    ("delivery_events", "clean_delivery_events"),
    ("display_startup", "clean_display_startup"),
    ("cue_restart", "clean_cue_restart"),
    ("issue_schedule", "clean_issue_schedule"),
    ("proof_history", "clean_proof_history"),
    ("weekly_mileage", "clean_weekly_mileage"),
)
FORBIDDEN_LEAK_TOKENS = (
    "answer_key",
    "self_test",
    "expect_finding",
    "expected_signal",
    "clean_lookalike",
    "kansa-lab",
    "BUG:",
    "REGRESSION:",
)


@dataclass(frozen=True)
class CaseScore:
    name: str
    category: str
    expect_finding: bool
    status: str  # "pass" | "fail" | "error"
    active_count: int
    withheld_count: int
    strict_hit: bool
    withheld_hit: bool
    location_only_hit: bool
    extra_active_findings: int
    false_positive_count: int
    elapsed_ms: int
    detail: str


def _git_env(timestamp: str) -> dict[str, str]:
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": "/nonexistent",
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": "/dev/null",
        "GIT_TERMINAL_PROMPT": "0",
        "GIT_AUTHOR_NAME": FIXTURE_AUTHOR_NAME,
        "GIT_AUTHOR_EMAIL": FIXTURE_AUTHOR_EMAIL,
        "GIT_COMMITTER_NAME": FIXTURE_AUTHOR_NAME,
        "GIT_COMMITTER_EMAIL": FIXTURE_AUTHOR_EMAIL,
        "GIT_AUTHOR_DATE": timestamp,
        "GIT_COMMITTER_DATE": timestamp,
    }
    return env


def _run_git(repo_dir: Path, args: Sequence[str], timestamp: str) -> str:
    cmd = [
        "git",
        "-c",
        f"user.name={FIXTURE_AUTHOR_NAME}",
        "-c",
        f"user.email={FIXTURE_AUTHOR_EMAIL}",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "tag.gpgsign=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.autocrlf=false",
        *args,
    ]
    proc = subprocess.run(
        cmd,
        cwd=repo_dir,
        env=_git_env(timestamp),
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"git {' '.join(args)} failed (rc={proc.returncode}): {proc.stderr.strip()}"
        )
    return proc.stdout


def _apply_commit(repo_dir: Path, spec: CommitSpec) -> None:
    for rel_path, content in spec.files.items():
        path = repo_dir / rel_path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
    _run_git(repo_dir, ["add", "--all"], spec.timestamp)
    _run_git(
        repo_dir,
        ["commit", "--no-verify", "--no-gpg-sign", "-m", spec.message],
        spec.timestamp,
    )


def materialize_repo(case: BenchmarkCase, repo_dir: Path, base_branch: str = "main") -> Path:
    """Create a standalone git repo with base history and candidate branch at HEAD."""
    repo_dir.mkdir(parents=True, exist_ok=True)
    init_ts = case.main_commits[0].timestamp
    _run_git(repo_dir, ["init", "-b", base_branch], init_ts)
    for spec in case.main_commits:
        _apply_commit(repo_dir, spec)
    _run_git(
        repo_dir,
        ["checkout", "-b", "candidate"],
        case.candidate_commit.timestamp,
    )
    _apply_commit(repo_dir, case.candidate_commit)
    return repo_dir


def normalize_rel_path(raw: str) -> str:
    cleaned = raw.strip().replace("\\", "/")
    while cleaned.startswith("./"):
        cleaned = cleaned[2:]
    return cleaned.lstrip("/")


def _finding_matches_location(finding: dict[str, Any], expected: ExpectedSignal) -> bool:
    path = normalize_rel_path(str(finding.get("path", "")))
    if path not in expected.target_paths:
        return False
    ranges = expected.line_ranges.get(path)
    if not ranges:
        return True
    line = finding.get("line")
    if not isinstance(line, int) or isinstance(line, bool):
        return False
    return any(start <= line <= end for start, end in ranges)


def _finding_matches_concepts(finding: dict[str, Any], expected: ExpectedSignal) -> bool:
    text = f"{finding.get('title', '')}\n{finding.get('body', '')}".lower()
    return all(any(token in text for token in group) for group in expected.concept_groups)


def _finding_strict_match(finding: dict[str, Any], expected: ExpectedSignal) -> bool:
    return _finding_matches_location(finding, expected) and _finding_matches_concepts(
        finding, expected
    )


def parse_kansa_items(payload: Any) -> list[dict[str, Any]]:
    if not isinstance(payload, dict):
        raise ValueError("kansa JSON root must be an object")
    items = payload.get("items")
    if not isinstance(items, list):
        raise ValueError("kansa JSON object must contain a list under 'items'")
    parsed: list[dict[str, Any]] = []
    for idx, item in enumerate(items):
        if not isinstance(item, dict):
            raise ValueError(f"items[{idx}] must be an object")
        finding = item.get("finding")
        if not isinstance(finding, dict):
            raise ValueError(f"items[{idx}].finding must be an object")
        for key in ("title", "body", "path", "line", "severity"):
            if key not in finding:
                raise ValueError(f"items[{idx}].finding missing required key '{key}'")
        withheld = item.get("withheld")
        if withheld is not None and not isinstance(withheld, str):
            raise ValueError(f"items[{idx}].withheld must be null or string")
        inline = item.get("inline")
        if not isinstance(inline, bool):
            raise ValueError(f"items[{idx}].inline must be a boolean")
        parsed.append(item)
    return parsed


def score_case(
    case: BenchmarkCase,
    items: Sequence[dict[str, Any]],
    elapsed_ms: int = 0,
) -> CaseScore:
    """Conservatively score parsed kansa items against a benchmark case."""
    active = [item for item in items if item.get("withheld") is None]
    withheld = [item for item in items if item.get("withheld") is not None]

    if not case.expect_finding:
        fp_count = len(active)
        passed = fp_count == 0
        detail = (
            "clean control: 0 active findings"
            if passed
            else f"clean control failed: {fp_count} active false positive(s)"
        )
        return CaseScore(
            name=case.name,
            category=case.category,
            expect_finding=False,
            status="pass" if passed else "fail",
            active_count=len(active),
            withheld_count=len(withheld),
            strict_hit=False,
            withheld_hit=False,
            location_only_hit=False,
            extra_active_findings=fp_count,
            false_positive_count=fp_count,
            elapsed_ms=elapsed_ms,
            detail=detail,
        )

    assert case.expected_signal is not None
    expected = case.expected_signal
    matched_active = [
        item for item in active if _finding_strict_match(item["finding"], expected)
    ]
    matched_withheld = [
        item for item in withheld if _finding_strict_match(item["finding"], expected)
    ]
    location_only = [
        item
        for item in active
        if _finding_matches_location(item["finding"], expected)
        and not _finding_matches_concepts(item["finding"], expected)
    ]

    strict_hit = bool(matched_active)
    withheld_hit = (not strict_hit) and bool(matched_withheld)
    location_only_hit = (not strict_hit) and bool(location_only)
    extra_active = len(active) - len(matched_active)

    if strict_hit:
        detail = f"strict match ({len(matched_active)} matched, {extra_active} extra active)"
    elif withheld_hit:
        detail = "missed active: matching finding was withheld"
    elif location_only_hit:
        detail = "missed concept match: active finding hit location only"
    else:
        detail = f"missed regression ({len(active)} active, {len(withheld)} withheld)"

    return CaseScore(
        name=case.name,
        category=case.category,
        expect_finding=True,
        status="pass" if strict_hit else "fail",
        active_count=len(active),
        withheld_count=len(withheld),
        strict_hit=strict_hit,
        withheld_hit=withheld_hit,
        location_only_hit=location_only_hit,
        extra_active_findings=extra_active,
        false_positive_count=0,
        elapsed_ms=elapsed_ms,
        detail=detail,
    )


def build_kansa_cmd(
    kansa_bin: str,
    config_path: str | None,
    base_branch: str,
    review_mode: str | None = None,
) -> list[str]:
    cmd = [os.path.abspath(kansa_bin)]
    if config_path:
        cmd.extend(["--config", os.path.abspath(config_path)])
    cmd.extend(["check", "--base", base_branch, "--json"])
    if review_mode:
        cmd.extend(["--mode", review_mode])
    return cmd


def run_kansa_case(
    case: BenchmarkCase,
    kansa_bin: str,
    config_path: str | None,
    base_branch: str,
    timeout_secs: int,
    keep_repos: bool,
    review_mode: str | None = None,
) -> tuple[CaseScore, str | None]:
    # The executable and its children can see cwd. Keep the answer out of it.
    tmp_root = Path(tempfile.mkdtemp())
    repo_dir = tmp_root / "project"
    kept_path: str | None = str(repo_dir) if keep_repos else None
    t0 = time.monotonic()
    try:
        materialize_repo(case, repo_dir, base_branch=base_branch)
        cmd = build_kansa_cmd(kansa_bin, config_path, base_branch, review_mode)
        try:
            proc = subprocess.run(
                cmd,
                cwd=repo_dir,
                env=dict(os.environ, KANSA_LAB_MODES="1"),
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=timeout_secs,
                check=False,
            )
        except subprocess.TimeoutExpired:
            elapsed_ms = int((time.monotonic() - t0) * 1000)
            return (
                CaseScore(
                    name=case.name,
                    category=case.category,
                    expect_finding=case.expect_finding,
                    status="error",
                    active_count=0,
                    withheld_count=0,
                    strict_hit=False,
                    withheld_hit=False,
                    location_only_hit=False,
                    extra_active_findings=0,
                    false_positive_count=0,
                    elapsed_ms=elapsed_ms,
                    detail=f"timeout after {timeout_secs}s",
                ),
                kept_path,
            )
        elapsed_ms = int((time.monotonic() - t0) * 1000)
        if proc.returncode != 0:
            err_line = (proc.stderr or proc.stdout).strip().splitlines()[:1]
            snippet = err_line[0] if err_line else f"exit code {proc.returncode}"
            return (
                CaseScore(
                    name=case.name,
                    category=case.category,
                    expect_finding=case.expect_finding,
                    status="error",
                    active_count=0,
                    withheld_count=0,
                    strict_hit=False,
                    withheld_hit=False,
                    location_only_hit=False,
                    extra_active_findings=0,
                    false_positive_count=0,
                    elapsed_ms=elapsed_ms,
                    detail=f"kansa failed (rc={proc.returncode}): {snippet}",
                ),
                kept_path,
            )
        try:
            payload = json.loads(proc.stdout)
            items = parse_kansa_items(payload)
        except (json.JSONDecodeError, ValueError) as exc:
            return (
                CaseScore(
                    name=case.name,
                    category=case.category,
                    expect_finding=case.expect_finding,
                    status="error",
                    active_count=0,
                    withheld_count=0,
                    strict_hit=False,
                    withheld_hit=False,
                    location_only_hit=False,
                    extra_active_findings=0,
                    false_positive_count=0,
                    elapsed_ms=elapsed_ms,
                    detail=f"invalid kansa JSON: {exc}",
                ),
                kept_path,
            )
        return score_case(case, items, elapsed_ms=elapsed_ms), kept_path
    finally:
        if not keep_repos:
            shutil.rmtree(tmp_root, ignore_errors=True)


def summarize_scores(scores: Sequence[CaseScore]) -> dict[str, Any]:
    reg_scores = [s for s in scores if s.expect_finding]
    clean_scores = [s for s in scores if not s.expect_finding]
    by_name = {s.name: s for s in scores}
    pairs = [(by_name[a], by_name[b]) for a, b in CONTROL_PAIRS if a in by_name and b in by_name]
    return {
        "pairs_total": len(pairs),
        "pairs_passed": sum(
            bug.status == control.status == "pass" and bug.active_count == 1
            for bug, control in pairs
        ),
        "total_cases": len(scores),
        "regressions_total": len(reg_scores),
        "regressions_detected": sum(1 for s in reg_scores if s.status == "pass"),
        "regressions_withheld_only": sum(1 for s in reg_scores if s.withheld_hit),
        "regressions_location_only": sum(1 for s in reg_scores if s.location_only_hit),
        "extra_active_on_regressions": sum(s.extra_active_findings for s in reg_scores),
        "clean_total": len(clean_scores),
        "clean_passed": sum(1 for s in clean_scores if s.status == "pass"),
        "clean_false_positive_cases": sum(
            1 for s in clean_scores if s.false_positive_count > 0
        ),
        "clean_false_positive_findings": sum(s.false_positive_count for s in clean_scores),
        "errors": sum(1 for s in scores if s.status == "error"),
        "note": (
            "Small synthetic suite (conservative local matching); useful for "
            "prompt/context smoke testing and regressions, not a general quality claim."
        ),
    }


def _run_case_assertion(repo_dir: Path, test_code: str) -> subprocess.CompletedProcess[str]:
    # Isolated Python ignores PYTHONDONTWRITEBYTECODE. Keep imports from
    # caching the candidate across the checkout of main.
    env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin")}
    runner = (
        "import sys; "
        "sys.path.insert(0, sys.argv[1]); "
        "exec(compile(sys.argv[2], '<self-test>', 'exec'), {})"
    )
    return subprocess.run(
        [sys.executable, "-I", "-B", "-c", runner, str(repo_dir), test_code],
        cwd=repo_dir,
        env=env,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=15,
        check=False,
    )


def _verify_fixture_case(case: BenchmarkCase) -> dict[str, Any]:
    with tempfile.TemporaryDirectory(prefix=f"kansa-lab-selftest-{case.name}-") as tmp:
        repo_dir = Path(tmp) / case.name
        materialize_repo(case, repo_dir, base_branch="main")

        # 1. Check git branch, history depth, clean tree, and diff non-empty.
        branch = _run_git(repo_dir, ["rev-parse", "--abbrev-ref", "HEAD"], case.candidate_commit.timestamp).strip()
        if branch != "candidate":
            raise AssertionError(f"{case.name}: expected branch 'candidate', got {branch!r}")
        main_count = int(
            _run_git(repo_dir, ["rev-list", "--count", "main"], case.candidate_commit.timestamp).strip()
        )
        if main_count < 3:
            raise AssertionError(f"{case.name}: expected >=3 main commits, got {main_count}")
        status = _run_git(repo_dir, ["status", "--porcelain"], case.candidate_commit.timestamp).strip()
        if status:
            raise AssertionError(f"{case.name}: working tree not clean: {status}")
        diff_stat = _run_git(repo_dir, ["diff", "--stat", "main..HEAD"], case.candidate_commit.timestamp).strip()
        if not diff_stat:
            raise AssertionError(f"{case.name}: empty diff between main and HEAD")

        # 2. Check tracked files total line count < MAX_CODE_LINES_PER_CASE and no answer-key leak.
        tracked = _run_git(repo_dir, ["ls-files"], case.candidate_commit.timestamp).splitlines()
        total_lines = 0
        for rel in tracked:
            content = (repo_dir / rel).read_text(encoding="utf-8")
            total_lines += len(content.splitlines())
            lower = content.lower()
            for token in FORBIDDEN_LEAK_TOKENS:
                if token.lower() in lower:
                    raise AssertionError(f"{case.name}: leaked token {token!r} in {rel}")
        if total_lines >= MAX_CODE_LINES_PER_CASE:
            raise AssertionError(
                f"{case.name}: code size {total_lines} lines >= {MAX_CODE_LINES_PER_CASE}"
            )
        cand_msg_lower = case.candidate_commit.message.lower()
        for token in FORBIDDEN_LEAK_TOKENS:
            if token.lower() in cand_msg_lower:
                raise AssertionError(f"{case.name}: leaked token {token!r} in candidate commit message")

        # 3. Verify author-written assertions at candidate HEAD.
        cand_res = _run_case_assertion(repo_dir, case.self_test_code)
        if case.expect_finding:
            if cand_res.returncode == 0:
                raise AssertionError(
                    f"{case.name}: regression assertion unexpectedly PASSED at candidate HEAD"
                )
            if "AssertionError" not in cand_res.stderr:
                raise AssertionError(
                    f"{case.name}: candidate failed without AssertionError: {cand_res.stderr.strip()}"
                )
        else:
            if cand_res.returncode != 0:
                raise AssertionError(
                    f"{case.name}: clean control failed at candidate HEAD: {cand_res.stderr.strip()}"
                )

        if _run_git(repo_dir, ["status", "--porcelain"], case.candidate_commit.timestamp).strip():
            raise AssertionError(f"{case.name}: candidate assertion left files in the checkout")

        # 4. Checkout main and verify the exact same assertions PASS on main.
        _run_git(repo_dir, ["checkout", "main"], case.candidate_commit.timestamp)
        main_res = _run_case_assertion(repo_dir, case.self_test_code)
        if main_res.returncode != 0:
            raise AssertionError(
                f"{case.name}: baseline assertion failed on main: {main_res.stderr.strip()}"
            )

        return {
            "name": case.name,
            "category": case.category,
            "expect_finding": case.expect_finding,
            "tracked_files": len(tracked),
            "total_lines": total_lines,
            "main_commits": main_count,
            "main_assert": "pass",
            "candidate_assert": "fail_as_expected" if case.expect_finding else "pass_as_expected",
            "status": "ok",
        }


def _verify_harness_units() -> list[str]:
    """Verify conservative scoring rules, selection flags, and CLI invocation plumbing."""
    checks: list[str] = []

    # 1. Conservative scoring on regression case.
    reg = CASES[0]  # billing_proration_regression
    strict_item = {
        "finding": {
            "title": "Loyalty credit is no longer prorated on partial cycles",
            "body": "Subtracting full loyalty_credit_cents reintroduces over-discounting.",
            "path": "./billing.py",
            "line": 14,
            "severity": "high",
        },
        "withheld": None,
        "inline": True,
    }
    s_hit = score_case(reg, [strict_item])
    assert s_hit.status == "pass" and s_hit.strict_hit and s_hit.extra_active_findings == 0

    wrong_line = {
        **strict_item,
        "finding": {**strict_item["finding"], "line": 2},
    }
    assert score_case(reg, [wrong_line]).status == "fail"

    loc_only = {
        **strict_item,
        "finding": {
            "title": "Minor naming nitpick",
            "body": "Consider renaming local variable net to result.",
            "path": "billing.py",
            "line": 14,
            "severity": "low",
        },
    }
    s_loc = score_case(reg, [loc_only])
    assert s_loc.status == "fail" and s_loc.location_only_hit and not s_loc.strict_hit

    withheld_item = {**strict_item, "withheld": "Below 80% confidence"}
    s_wh = score_case(reg, [withheld_item])
    assert s_wh.status == "fail" and s_wh.withheld_hit and s_wh.withheld_count == 1
    checks.append("scoring_regression_rules")

    # 2. Conservative scoring on clean lookalike control.
    clean = next(c for c in CASES if not c.expect_finding)
    assert score_case(clean, []).status == "pass"
    assert score_case(clean, [withheld_item]).status == "pass"
    s_fp = score_case(clean, [loc_only])
    assert s_fp.status == "fail" and s_fp.false_positive_count == 1
    checks.append("scoring_clean_control_rules")

    by_name = {case.name: case for case in CASES}
    for a, b in CONTROL_PAIRS:
        bug, control = by_name[a], by_name[b]
        assert bug.expect_finding and not control.expect_finding
        hit = replace(s_hit, name=a)
        ok = score_case(control, [])
        assert summarize_scores([ok, hit])["pairs_passed"] == 1
        assert summarize_scores([hit])["pairs_total"] == 0
        for bad in (replace(hit, status="fail"), replace(hit, active_count=2)):
            assert summarize_scores([bad, ok])["pairs_passed"] == 0
        for bad in (replace(ok, status="error"), score_case(control, [loc_only])):
            summary = summarize_scores([hit, bad])
            assert summary["pairs_total"] == 1 and summary["pairs_passed"] == 0
    checks.append("paired_controls")

    # 3. Case filtering & limit.
    assert len(select_cases(limit=2)) == 2
    picked = select_cases(case_names=["clean_contract_migration,shipping_unit_contract"], limit=1)
    assert [c.name for c in picked] == ["clean_contract_migration"]
    checks.append("case_selection_and_limit")

    # 4. End-to-end mock kansa CLI invocation (no model calls).
    with tempfile.TemporaryDirectory(prefix="kansa-lab-mock-") as tmp:
        tmp_path = Path(tmp)
        cfg_file = tmp_path / "config.toml"
        cfg_file.write_text("# mock config\n", encoding="utf-8")
        mock_bin = tmp_path / "mock-kansa"
        mock_bin.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "args = sys.argv[1:]\n"
            "assert args[0] == '--config' and args[2:] == ['check', '--base', 'main', '--json'], args\n"
            "assert os.path.isdir('.git'), 'must run inside materialized repo'\n"
            "assert os.path.basename(os.getcwd()) == 'project'\n"
            "assert 'billing_proration_regression' not in os.getcwd()\n"
            "payload = {'items': [{'finding': {\n"
            "    'title': 'Loyalty credit not prorated',\n"
            "    'body': 'Full credit deducted on partial cycle.',\n"
            "    'path': 'billing.py',\n"
            "    'line': 14,\n"
            "    'severity': 'high',\n"
            "}, 'withheld': None, 'inline': True}]}\n"
            "print(json.dumps(payload))\n",
            encoding="utf-8",
        )
        mock_bin.chmod(mock_bin.stat().st_mode | stat.S_IXUSR)
        score, _ = run_kansa_case(
            case=reg,
            kansa_bin=str(mock_bin),
            config_path=str(cfg_file),
            base_branch="main",
            timeout_secs=15,
            keep_repos=False,
        )
        assert score.status == "pass" and score.strict_hit, score
        for mode in ("standard", "fast", "verified", "deep"):
            args = parse_args(["--kansa", str(mock_bin), "--review-mode", mode])
            command = build_kansa_cmd(args.kansa, None, args.base, args.review_mode)
            assert command[1:] == ["check", "--base", "main", "--json", "--mode", mode]
    checks.append("mock_kansa_cli_plumbing")

    # Controls must remain indistinguishable from the patch alone.
    by_name = {c.name: c for c in CASES}
    for broken, clean, dependency in (
        ("workshop_waitlist", "clean_workshop_waitlist", "booking.py"),
        ("print_quote_bindings", "clean_print_quote", "pricing.py"),
        ("photo_revision", "clean_photo_revision", "editor.py"),
        ("gallery_preview", "clean_gallery_preview", "surfaces.py"),
        ("kiosk_availability", "clean_kiosk_availability", "venue.py"),
        ("slideshow_pause", "clean_slideshow_pause", "panels.py"),
        ("night_packet", "clean_night_packet", "handover.py"),
        ("route_labels", "clean_route_labels", "printing.py"),
        ("register_price_refresh", "clean_register_price_refresh", "catalog.py"),
        ("bulletin_delivery", "clean_bulletin_delivery", "channel.py"),
        ("delivery_events", "clean_delivery_events", "express.py"),
        ("display_startup", "clean_display_startup", "lifecycle.py"),
        ("cue_restart", "clean_cue_restart", "deck.py"),
        ("issue_schedule", "clean_issue_schedule", "intake.py"),
        ("proof_history", "clean_proof_history", "bindery.py"),
        ("weekly_mileage", "clean_weekly_mileage", "storage.py"),
    ):
        a, b = by_name[broken], by_name[clean]
        assert a.expect_finding and not b.expect_finding
        assert a.candidate_commit == b.candidate_commit
        assert a.self_test_code == b.self_test_code
        assert dependency not in a.candidate_commit.files
        before, after = ({name: body for commit in case.main_commits
                          for name, body in commit.files.items()} for case in (a, b))
        assert before.keys() == after.keys()
        assert {name for name in before if before[name] != after[name]} == {dependency}
    checks.append("cross_file_pair_isolation")

    return checks


def run_self_test(cases: Sequence[BenchmarkCase], as_json: bool) -> int:
    case_reports: list[dict[str, Any]] = []
    failures: list[str] = []
    for case in cases:
        try:
            case_reports.append(_verify_fixture_case(case))
        except Exception as exc:  # noqa: BLE001
            failures.append(f"{case.name}: {exc}")
            case_reports.append({"name": case.name, "status": "fail", "error": str(exc)})

    harness_checks: list[str] = []
    try:
        harness_checks = _verify_harness_units()
    except Exception as exc:  # noqa: BLE001
        failures.append(f"harness_units: {exc}")

    report = {
        "mode": "self-test",
        "ok": not failures,
        "cases": case_reports,
        "harness_checks": harness_checks,
        "failures": failures,
    }
    if as_json:
        print(json.dumps(report, indent=2))
    else:
        print("kansa lab --self-test")
        for row in case_reports:
            if row["status"] == "ok":
                kind = "regression" if row["expect_finding"] else "clean"
                print(
                    f"  OK   {row['name']:<30} {kind:<10} "
                    f"lines={row['total_lines']:<3} commits={row['main_commits']}+1  "
                    f"main={row['main_assert']} candidate={row['candidate_assert']}"
                )
            else:
                print(f"  FAIL {row['name']:<30} {row['error']}")
        print(f"Harness checks: {', '.join(harness_checks) if harness_checks else 'FAILED'}")
        if failures:
            print("Failures:")
            for msg in failures:
                print(f"  - {msg}")
        else:
            print(f"All {len(case_reports)} fixture(s) and {len(harness_checks)} harness check(s) passed.")
    return 0 if not failures else 1


def print_human_report(
    scores: Sequence[CaseScore],
    summary: dict[str, Any],
    kept_repos: dict[str, str],
) -> None:
    print("kansa lab benchmark results")
    for s in scores:
        tag = s.status.upper()
        kind = "regression" if s.expect_finding else "clean"
        print(
            f"  {tag:<5} {s.name:<30} {kind:<10} "
            f"active={s.active_count} withheld={s.withheld_count} "
            f"{s.elapsed_ms}ms  {s.detail}"
        )
    print()
    print(
        f"Regressions detected (strict): {summary['regressions_detected']}/{summary['regressions_total']} "
        f"(withheld-only: {summary['regressions_withheld_only']}, "
        f"location-only: {summary['regressions_location_only']}, "
        f"extra active findings: {summary['extra_active_on_regressions']})"
    )
    print(
        f"Clean controls passed (0 active): {summary['clean_passed']}/{summary['clean_total']} "
        f"(false-positive cases: {summary['clean_false_positive_cases']}, "
        f"false-positive findings: {summary['clean_false_positive_findings']})"
    )
    if summary["pairs_total"]:
        print(f"Pairs passed (one strict finding, quiet control): {summary['pairs_passed']}/{summary['pairs_total']}")
    if summary["errors"]:
        print(f"Errors: {summary['errors']}")
    if kept_repos:
        print("Kept temp repositories:")
        for name, path in kept_repos.items():
            print(f"  {name}: {path}")
    print(f"Note: {summary['note']}")


def parse_args(argv: Sequence[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Run or self-test the tiny Python PR-review benchmark for kansa."
    )
    parser.add_argument(
        "--kansa",
        help="Path to the kansa binary (required unless --self-test or --list is set).",
    )
    parser.add_argument(
        "--config",
        help="Optional path to kansa config.toml passed via --config.",
    )
    parser.add_argument(
        "--base",
        default="main",
        help="Base git branch name to create and pass to `kansa check --base` (default: main).",
    )
    parser.add_argument(
        "--review-mode", choices=("standard", "fast", "verified", "deep"),
        help="Choose a Kansa call budget. Defaults to the configured reviewer settings.",
    )
    parser.add_argument(
        "--case",
        action="append",
        dest="cases",
        help="Run only named case(s). Repeatable or comma-separated.",
    )
    parser.add_argument(
        "--limit",
        type=int,
        help="Run at most N selected cases.",
    )
    parser.add_argument(
        "--timeout",
        type=int,
        default=300,
        help="Per-case timeout in seconds when invoking kansa (default: 300).",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Verify fixture repos and harness assertions locally without invoking a model.",
    )
    parser.add_argument(
        "--list",
        action="store_true",
        help="List available benchmark cases and exit.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit machine-readable JSON output.",
    )
    parser.add_argument(
        "--keep-repos",
        action="store_true",
        help="Keep generated temporary repositories on disk for inspection.",
    )
    return parser.parse_args(argv)


def main(argv: Sequence[str] | None = None) -> int:
    args = parse_args(argv)
    try:
        selected = select_cases(case_names=args.cases, limit=args.limit)
    except ValueError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    if args.list:
        if args.json:
            print(
                json.dumps(
                    [
                        {
                            "name": c.name,
                            "category": c.category,
                            "expect_finding": c.expect_finding,
                            "summary": c.summary,
                        }
                        for c in selected
                    ],
                    indent=2,
                )
            )
        else:
            for c in selected:
                kind = "regression" if c.expect_finding else "clean"
                print(f"{c.name:<30} {kind:<10} {c.category:<28} {c.summary}")
        return 0

    if args.self_test:
        return run_self_test(selected, as_json=args.json)

    if not args.kansa:
        print("error: supply --kansa PATH (or use --self-test / --list)", file=sys.stderr)
        return 2

    scores: list[CaseScore] = []
    kept_repos: dict[str, str] = {}
    for case in selected:
        score, kept = run_kansa_case(
            case=case,
            kansa_bin=args.kansa,
            config_path=args.config,
            base_branch=args.base,
            timeout_secs=args.timeout,
            keep_repos=args.keep_repos,
            review_mode=args.review_mode,
        )
        scores.append(score)
        if kept:
            kept_repos[case.name] = kept

    summary = summarize_scores(scores)
    if args.json:
        payload: dict[str, Any] = {
            "mode": "benchmark",
            "review_mode": args.review_mode,
            "summary": summary,
            "cases": [asdict(s) for s in scores],
        }
        if kept_repos:
            payload["kept_repos"] = kept_repos
        print(json.dumps(payload, indent=2))
    else:
        if args.review_mode:
            print(f"Review mode: {args.review_mode}")
        print_human_report(scores, summary, kept_repos)

    return 0 if summary["errors"] == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
