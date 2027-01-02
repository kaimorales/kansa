"""Exercise Harbor, the release binary and a fixture Codex without Docker or API calls."""

import asyncio
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

try:
    from validation_bench.output import REVIEW_PATH, ReviewInfraError, encode_coordinates
except ModuleNotFoundError as error:
    if error.name != "validation_bench":
        raise
    raise unittest.SkipTest("Install Validation Bench's harness first") from error

import yaml
from harbor.agents.factory import AgentFactory
from harbor.models.agent.context import AgentContext
from harbor.models.job.config import JobConfig

ROOT = Path(__file__).resolve().parents[1]
JOB = ROOT / "lab/validation-bench.yaml"

CODEX = """#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
if sys.argv[1] == "--version":
    print("codex fixture")
    sys.exit()
home = Path(os.environ["CODEX_HOME"])
root_home = home.parent if home.name.startswith("launch-") else home
assert os.environ["CODEX_API_KEY"] == "fixture"
assert (home / "config.toml").read_text().strip() == 'web_search = "disabled"'
assert sys.argv[1] == "exec" and sys.argv[-3:] == ["--sandbox", "read-only", "-"]
assert "Keep totals accurate" in sys.stdin.read()
model = sys.argv[sys.argv.index("--model") + 1]
with (root_home / "calls").open("a") as log:
    print(model, file=log)
attempt = len((root_home / "calls").read_text().splitlines())
result = os.environ["RESULT"]
if result == "log_error" and attempt == 1:
    (root_home / "fail-mktemp").touch()
if result in ("clean", "truncated", "repeat", "log_error", "unfinished", "bad_model", "malformed_final", "missing_final_total", "decreasing_counter", "decreasing_uncached", "child_only", "extra_root", "missing_meta", "malformed_child_meta", "malformed_child_str", "malformed_child_obj", "malformed_child_spawn", "valid_child_spawn", "copied_child", "orphaned_child_spawn", "duplicate_session", "unnamed_root_copy", "anonymous_copies", "bad_source_copy", "detached_fork", "zero_usage", "zero_then_nonzero", "interrupted_followup", "interrupted_turn_context", "interrupted_context_only", "stale_turn_complete", "late_model_change", "valid_then_stale_complete", "stale_then_valid_complete", "superseded_turn_complete", "rejected_zero_turn_complete", "repeated_turn_context", "repeated_start", "context_before_start", "untagged_refresh_context", "context_only_turn_id", "matching_followup_turns", "switched_model") or (
    result in ("repeat_partial", "repeat_double_first", "readonly_meter", "readonly_fail") and attempt == 1
) or (
    result == "partial" and model == "gpt-6.2-astra"
):
    sessions = home / "sessions" / "2026"
    sessions.mkdir(parents=True, exist_ok=True)
    files = [(sessions / f"rollout-{model}-{attempt}.jsonl", not (result == "child_only" and model == "gpt-6.2-sol"), model)]
    if result == "repeat_double_first" and attempt == 1:
        files.append((sessions / f"rollout-{model}-{attempt}-child.jsonl", False, model))
    if result == "extra_root" and attempt == 1:
        files.append((sessions / f"rollout-extra-root-{attempt}.jsonl", True, "gpt-6.2-sol"))
    if result == "missing_meta" and attempt == 1:
        files.append((sessions / f"rollout-missing-meta-{attempt}.jsonl", None, "gpt-6.2-sol"))
    if result == "malformed_child_meta" and attempt == 1:
        files.append((sessions / f"rollout-malformed-child-{attempt}.jsonl", "bad_child", "gpt-6.2-sol"))
    if result == "malformed_child_str" and attempt == 1:
        files.append((sessions / f"rollout-malformed-child-str-{attempt}.jsonl", "bad_child_str", "gpt-6.2-sol"))
    if result == "malformed_child_obj" and attempt == 1:
        files.append((sessions / f"rollout-malformed-child-obj-{attempt}.jsonl", "bad_child_obj", "gpt-6.2-sol"))
    if result == "malformed_child_spawn" and attempt == 1:
        files.append((sessions / f"rollout-malformed-child-spawn-{attempt}.jsonl", "bad_child_spawn", "gpt-6.2-sol"))
    if result in ("valid_child_spawn", "copied_child") and attempt == 1:
        files.append((sessions / f"rollout-valid-child-spawn-{attempt}.jsonl", "valid_child_spawn", "gpt-6.2-sol"))
    if result == "copied_child" and attempt == 1:
        files.append((sessions / "rollout-child-copy.jsonl", "child_copy", "gpt-6.2-sol"))
        files.append((sessions / "rollout-fork-copy.jsonl", "fork_copy", "gpt-6.2-sol"))
    if result == "orphaned_child_spawn" and attempt == 1:
        files.append((sessions / f"rollout-orphaned-child-spawn-{attempt}.jsonl", "orphaned_child_spawn", "gpt-6.2-sol"))
    if result == "duplicate_session":
        files.append((sessions / "rollout-copy.jsonl", True, model))
    if result == "unnamed_root_copy":
        files.append((sessions / "rollout-copy.jsonl", "unnamed_root", model))
    if result == "anonymous_copies":
        files.extend((sessions / f"rollout-anon-{i}.jsonl", False, model) for i in range(2))
    if result == "bad_source_copy":
        files.append((sessions / "rollout-bad-copy.jsonl", "bad_source_copy", model))
    if result == "detached_fork":
        files.append((sessions / "rollout-standalone.jsonl", "standalone", model))
        files.append((sessions / "rollout-fork.jsonl", "fork", model))
    for path, is_root, file_model in files:
        with path.open("w") as log:
            if is_root == "bad_child":
                print(json.dumps(dict(type="session_meta", payload=dict(source=dict(subagent=None)))), file=log)
            elif is_root == "bad_child_str":
                print(json.dumps(dict(type="session_meta", payload=dict(source=dict(subagent="thread_spawn")))), file=log)
            elif is_root == "bad_child_obj":
                print(json.dumps(dict(type="session_meta", payload=dict(source=dict(subagent={"": None})))), file=log)
            elif is_root == "bad_child_spawn":
                print(json.dumps(dict(type="session_meta", payload=dict(source=dict(subagent=dict(thread_spawn=dict(parent_thread_id="", depth=1)))))), file=log)
            elif is_root == "fork_copy":
                print(json.dumps(dict(type="session_meta", payload=dict(source="exec", forked_from_id="01a2-root"))), file=log)
            elif is_root == "child_copy":
                print(json.dumps(dict(type="session_meta", payload=dict(source=dict(subagent=dict(thread_spawn=dict(parent_thread_id="01a2-root", depth=1)))))), file=log)
            elif is_root == "valid_child_spawn":
                print(json.dumps(dict(type="session_meta", payload=dict(id="01a2-child", source=dict(subagent=dict(thread_spawn=dict(parent_thread_id="01a2-root", depth=1)))))), file=log)
            elif is_root == "orphaned_child_spawn":
                print(json.dumps(dict(type="session_meta", payload=dict(id="01a2-grandchild", source=dict(subagent=dict(thread_spawn=dict(parent_thread_id="01a2-missing-parent", depth=2)))))), file=log)
            elif is_root == "bad_source_copy":
                print(json.dumps(dict(type="session_meta", payload=dict(id="01a2-root", source=None))), file=log)
            elif is_root == "standalone":
                print(json.dumps(dict(type="session_meta", payload=dict(id="side", source=dict(subagent="review")))), file=log)
            elif is_root == "fork":
                print(json.dumps(dict(type="session_meta", payload=dict(id="fork", source="exec", forked_from_id="side"))), file=log)
            elif is_root is not None:
                source = "exec" if is_root else dict(subagent="review")
                meta = dict(source=source)
                if is_root and is_root != "unnamed_root":
                    meta["id"] = "01a2-root"
                print(json.dumps(dict(type="session_meta", payload=meta)), file=log)
            reported_model = dict(id=file_model) if result == "bad_model" and file_model == "gpt-6.2-sol" else file_model
            if result == "switched_model" and model == "gpt-6.2-astra":
                print(json.dumps(dict(type="turn_context", payload=dict(model="gpt-6.2-sol"))), file=log)
                print(json.dumps(dict(type="event_msg", payload=dict(type="token_count",
                                 info=dict(total_token_usage=dict(input_tokens=60, cached_input_tokens=2, output_tokens=4))))), file=log)
            turn_a = dict(turn_id="turn-a") if result in ("stale_turn_complete", "late_model_change", "valid_then_stale_complete", "stale_then_valid_complete", "superseded_turn_complete", "rejected_zero_turn_complete", "repeated_turn_context", "repeated_start", "context_before_start", "untagged_refresh_context", "matching_followup_turns") and model == "gpt-6.2-sol" else {}
            if result in ("context_only_turn_id", "interrupted_context_only") and model == "gpt-6.2-sol":
                print(json.dumps(dict(type="event_msg", payload=dict(type="task_started"))), file=log)
                print(json.dumps(dict(type="turn_context", payload=dict(model=reported_model, turn_id="turn-ctx"))), file=log)
            else:
                if turn_a and result != "context_before_start":
                    print(json.dumps(dict(type="event_msg", payload=dict(type="task_started", **turn_a))), file=log)
                print(json.dumps(dict(type="turn_context", payload=dict(model=reported_model, **turn_a))), file=log)
            if result == "context_before_start" and turn_a:
                print(json.dumps(dict(type="event_msg", payload=dict(type="task_started", **turn_a))), file=log)
            if result == "decreasing_uncached" and model == "gpt-6.2-sol":
                snapshots = ((100, 0, 4), (110, 50, 4))
            elif result == "decreasing_counter" and model == "gpt-6.2-sol":
                snapshots = ((100, 2, 4), (5, 2, 4))
            elif result in ("zero_usage", "rejected_zero_turn_complete") and model == "gpt-6.2-sol":
                snapshots = ((0, 0, 0),)
            elif result == "zero_then_nonzero" and model == "gpt-6.2-sol":
                snapshots = ((0, 0, 0), (100, 2, 4))
            else:
                snapshots = ((5, 2, 4), (100, 2, 4))
            for inp, cached, out in snapshots:
                usage = dict(input_tokens=inp, cached_input_tokens=cached, output_tokens=out)
                print(json.dumps(dict(type="event_msg", payload=dict(type="token_count",
                                 info=dict(total_token_usage=usage)))), file=log)
                if result == "clean":
                    # Rate-limit updates without total_token_usage must not invalidate counts.
                    print(json.dumps(dict(type="event_msg", payload=dict(type="token_count", info=None))), file=log)
                if result == "unfinished" and model == "gpt-6.2-sol":
                    break
                if result in ("malformed_final", "missing_final_total") and model == "gpt-6.2-sol":
                    info = dict(total_token_usage=None) if result == "malformed_final" else dict(last_token_usage=usage)
                    print(json.dumps(dict(type="event_msg", payload=dict(type="token_count", info=info))), file=log)
                    print(json.dumps(dict(type="event_msg", payload=dict(type="task_complete"))), file=log)
                    break
            else:
                if result == "repeated_start" and turn_a:
                    print(json.dumps(dict(type="event_msg", payload=dict(type="task_started", **turn_a))), file=log)
                if result == "superseded_turn_complete" and model == "gpt-6.2-sol":
                    print(json.dumps(dict(type="event_msg", payload=dict(type="task_started"))), file=log)
                    print(json.dumps(dict(type="event_msg", payload=dict(type="token_count",
                                     info=dict(total_token_usage=dict(input_tokens=105, cached_input_tokens=2, output_tokens=5))))), file=log)
                    print(json.dumps(dict(type="event_msg", payload=dict(type="task_complete", turn_id="turn-a"))), file=log)
                else:
                    if result == "repeated_turn_context" and model == "gpt-6.2-sol":
                        print(json.dumps(dict(type="turn_context", payload=dict(model=reported_model, turn_id="turn-a"))), file=log)
                        print(json.dumps(dict(type="event_msg", payload=dict(type="token_count",
                                         info=dict(total_token_usage=dict(input_tokens=100, cached_input_tokens=2, output_tokens=4))))), file=log)
                    if result == "untagged_refresh_context" and model == "gpt-6.2-sol":
                        print(json.dumps(dict(type="turn_context", payload=dict(model=reported_model))), file=log)
                        print(json.dumps(dict(type="event_msg", payload=dict(type="token_count",
                                         info=dict(total_token_usage=dict(input_tokens=105, cached_input_tokens=2, output_tokens=5))))), file=log)
                    print(json.dumps(dict(type="event_msg", payload=dict(type="task_complete", **turn_a))), file=log)
                    if result == "rejected_zero_turn_complete" and model == "gpt-6.2-sol":
                        print(json.dumps(dict(type="event_msg", payload=dict(type="task_started"))), file=log)
                        print(json.dumps(dict(type="event_msg", payload=dict(type="token_count",
                                         info=dict(total_token_usage=dict(input_tokens=105, cached_input_tokens=2, output_tokens=5))))), file=log)
                        print(json.dumps(dict(type="event_msg", payload=dict(type="task_complete", turn_id="turn-a"))), file=log)
                    if result == "interrupted_followup" and model == "gpt-6.2-sol":
                        print(json.dumps(dict(type="event_msg", payload=dict(type="task_started"))), file=log)
                    if result in ("interrupted_turn_context", "interrupted_context_only") and model == "gpt-6.2-sol":
                        print(json.dumps(dict(type="turn_context", payload=dict(model=reported_model))), file=log)
                    if result in ("stale_turn_complete", "late_model_change", "valid_then_stale_complete", "stale_then_valid_complete", "matching_followup_turns") and model == "gpt-6.2-sol":
                        print(json.dumps(dict(type="event_msg", payload=dict(type="task_started", turn_id="turn-b"))), file=log)
                        if result != "late_model_change":
                            print(json.dumps(dict(type="turn_context", payload=dict(model=reported_model, turn_id="turn-b"))), file=log)
                        print(json.dumps(dict(type="event_msg", payload=dict(type="token_count",
                                         info=dict(total_token_usage=dict(input_tokens=105, cached_input_tokens=2, output_tokens=5))))), file=log)
                        if result == "stale_then_valid_complete":
                            print(json.dumps(dict(type="event_msg", payload=dict(type="task_started", turn_id="turn-a"))), file=log)
                            print(json.dumps(dict(type="turn_context", payload=dict(model=reported_model, turn_id="turn-a"))), file=log)
                            print(json.dumps(dict(type="event_msg", payload=dict(type="task_complete", turn_id="turn-a"))), file=log)
                            print(json.dumps(dict(type="event_msg", payload=dict(type="task_complete", turn_id="turn-b"))), file=log)
                        else:
                            end_id = "turn-a" if result == "stale_turn_complete" else "turn-b"
                            print(json.dumps(dict(type="event_msg", payload=dict(type="task_complete", turn_id=end_id))), file=log)
                            if result == "late_model_change":
                                print(json.dumps(dict(type="turn_context", payload=dict(model="different", turn_id="turn-b"))), file=log)
                            if result == "valid_then_stale_complete":
                                print(json.dumps(dict(type="turn_context", payload=dict(model=reported_model, turn_id="turn-a"))), file=log)
                                print(json.dumps(dict(type="event_msg", payload=dict(type="task_complete", turn_id="turn-a"))), file=log)
            if result == "truncated" and model == "gpt-6.2-sol":
                print("{", file=log)
    if result in ("readonly_meter", "readonly_fail") and attempt == 1:
        (root_home / "fail-mktemp").touch()
if result == "fail" or (result == "readonly_fail" and attempt == 2):
    sys.exit(1)
finding = dict(path="order.py", line=1, severity="high", confidence=1.0,
               title="Total", body="Tax omitted", source_line="total = subtotal")
print(json.dumps(dict(summary="Checked", verdict="comment",
                      findings=[finding] if result in ("bug", "repeat", "repeat_partial", "repeat_double_first", "extra_root", "missing_meta", "malformed_child_meta", "malformed_child_str", "malformed_child_obj", "malformed_child_spawn", "valid_child_spawn", "copied_child", "orphaned_child_spawn", "duplicate_session", "unnamed_root_copy", "anonymous_copies", "bad_source_copy", "detached_fork", "replace_race") else [])))
"""


class LocalTask:
    """Map the task's absolute paths into one temporary directory."""

    def __init__(self, root, result):
        self.root = root
        self.env = dict(PATH=f"{root}:{os.environ['PATH']}", HOME=str(root), RESULT=result,
                        GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull, GIT_ALLOW_PROTOCOL="file")

    async def exec(self, command, cwd=None, env=None, **kwargs):
        for prefix in ("/installed-agent", "/tmp/kansa-review", "/logs/artifacts"):
            command = command.replace(prefix, str(self.root / prefix[1:]))
        local = dict(env or {})
        if "CODEX_HOME" in local:
            local["CODEX_HOME"] = str(self.root / local["CODEX_HOME"][1:])
            if self.env["RESULT"] in ("repeat", "repeat_partial", "repeat_double_first"):
                # Two invocations of the same model with one final decision.
                command = f"({command}) && ({command})"
            if self.env["RESULT"] == "tag_race":
                # Advance the mutable tag onto a divergent commit after pin verification.
                app = self.root / "app"
                head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=app, env=self.env, text=True).strip()
                subprocess.run(["git", "checkout", "--detach", "-q", "greptile-base"], cwd=app, env=self.env, check=True)
                subprocess.run(["git", "commit", "--allow-empty", "-qm", "Late base move"], cwd=app, env=self.env, check=True)
                subprocess.run(["git", "tag", "-f", "greptile-base"], cwd=app, env=self.env, check=True)
                subprocess.run(["git", "checkout", "--detach", "-q", head], cwd=app, env=self.env, check=True)
            if self.env["RESULT"] == "replace_race":
                # Swap HEAD's replacement ref in the live repo after private snapshot creation.
                app = self.root / "app"
                head = subprocess.check_output(["git", "--no-replace-objects", "rev-parse", "HEAD"], cwd=app, env=self.env, text=True).strip()
                subprocess.run(["git", "checkout", "--detach", "-q", "greptile-base"], cwd=app, env=self.env, check=True)
                (app / "order.py").write_text("total = subtotal + tax + fee\n")
                subprocess.run(["git", "commit", "-qam", "Late tampered replacement"], cwd=app, env=self.env, check=True)
                tampered = subprocess.check_output(["git", "--no-replace-objects", "rev-parse", "HEAD"], cwd=app, env=self.env, text=True).strip()
                subprocess.run(["git", "checkout", "--detach", "-q", head], cwd=app, env=self.env, check=True)
                subprocess.run(["git", "replace", "-f", head, tampered], cwd=app, env=self.env, check=True)
        process = subprocess.run(["bash", "-c", command], cwd=self.root / (cwd or "/")[1:],
                                 env={**self.env, **local}, capture_output=True, text=True, timeout=30)
        return SimpleNamespace(return_code=process.returncode, stdout=process.stdout, stderr=process.stderr)

    async def upload_file(self, source, target):
        shutil.copyfile(source, self.root / target[1:])

    async def download_file(self, source, target):
        shutil.copyfile(self.root / source[1:], target)


class SessionTests(unittest.TestCase):
    def test_duplicate_recorded_roles_do_not_consume_inferred_identities(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        root = ["model", 100, 2, 4, True, True, "session", None, 0, "exec"]
        fork = [*root[:5], False, "session", "parent", None, "exec"]
        copies = [[*row[:6], None, *row[7:]] for row in (root, fork)]
        # Fully covered role copies must not make a unique ID ambiguous.
        missing = ["model", 150, 2, 4, True, None, None, None, None, None]
        for amount in (90, 100, 120):
            anon = [[row[0], amount, *row[2:]] for row in copies]
            for rows in permutations([root, fork, *anon, missing]):
                self.assertEqual(list(_observed_sessions(rows)), [missing])

        for counters, expected in [
            ((100, 2, 4), [100]),
            ((90, 1, 3), [100]),
            ((90, 3, 3), [90, 100]),  # more cached tokens
            ((99, 0, 3), [99, 100]),  # more uncached tokens
            ((90, 1, 5), [90, 100]),  # more output tokens
        ]:
            anon = [[row[0], *counters, *row[4:]] for row in copies]
            for rows in permutations([root, fork, *anon]):
                self.assertEqual(sorted(r[1] for r in _observed_sessions(rows)), expected)
        later = ["model", 120, 2, 4, *copies[1][4:]]
        for rows in permutations([root, fork, copies[0], later]):
            self.assertEqual([r[1] for r in _observed_sessions(rows)], [120])

        # Compatible updates to different recorded roles still describe
        # just one session. Each counter must be covered by a real row.
        for amount in (110, 120, 140):
            update = ["model", amount, *copies[0][2:]]
            for rows in permutations([root, fork, update, later]):
                self.assertEqual([r[1] for r in _observed_sessions(rows)], [max(120, amount)])

        # Resolving the fork depth must not turn its recorded role into
        # an inferred assignment that conflicts with the root copy.
        parent = ["judge", 80, 0, 1, True, True, "parent", None, 0, "exec"]
        for rows in permutations([parent, root, fork, later]):
            self.assertCountEqual(list(_observed_sessions(rows)), [parent, later])

        # A recorded ID has one cumulative total per model, even when
        # different copies report contradictory roles or a missing role.
        for source in (fork, [*root[:5], None, "session", None, None, None]):
            newer = ["model", 150, *source[2:]]
            oldest = ["model", 150, *copies[0][2:]]
            latest = ["model", 180, *copies[1][2:]]
            for rows in permutations([root, fork, newer, oldest, latest]):
                self.assertEqual([r[1] for r in _observed_sessions(rows)], [180])

    def test_recorded_role_updates_can_share_an_id_beside_a_damaged_session(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        review = ["model", 100, 2, 4, True, False, "x", None, None, "review"]
        compact = [*review[:-1], "compact"]
        damaged = ["model", 50, 2, 4, True, None, "y", None, None, None]
        root = [*damaged[:5], True, None, None, 0, "exec"]
        update = ["model", 120, 2, 4, True, False, None, None, None, "review"]
        for amount in (120, 110, 140):
            other = ["model", amount, *update[2:-1], "compact"]
            for rows in permutations([review, compact, damaged, root, update, other]):
                observed = sorted(row[1] for row in _observed_sessions(rows))
                self.assertEqual(observed, [50, max(120, amount)])

        # No sharing across unrecorded roles or incomparable counters.
        for other in ([*update[:-1], "other"], ["model", 110, 4, *update[3:-1], "compact"]):
            rows = [review, compact, damaged, root, update, other]
            for order in (rows, rows[::-1]):
                self.assertEqual(len(list(_observed_sessions(order))), 3)

        # Compatible recorded-role updates still share an ID beside one conflicting role.
        memory = [*review[:-1], "memory_consolidation"]
        compact_update = [*update[:-1], "compact"]
        conflict = ["model", 110, 4, *update[3:-1], "memory_consolidation"]
        rows = [review, compact, memory, update, compact_update, conflict]
        for order in (rows, rows[::-1]):
            observed = sorted(row[1] for row in _observed_sessions(order))
            self.assertEqual(observed, [110, 120])
        with_damaged = [*rows, damaged, root]
        for order in (with_damaged, with_damaged[::-1]):
            observed = sorted(row[1] for row in _observed_sessions(order))
            self.assertEqual(observed, [50, 110, 120])
        # Two named IDs jointly cover compatible and conflicting roles without inventing a third.
        peer_rows = [[*r[:6], "y", *r[7:]] for r in (review, compact, memory)]
        both = [*rows, *peer_rows]
        for order in (both, both[::-1]):
            observed = sorted(row[1] for row in _observed_sessions(order))
            self.assertEqual(observed, [100, 100])
        # A damaged session must not be forced to absorb a role another recorded ID can cover.
        damaged_z = ["model", 50, 2, 4, True, None, "z", None, None, None]
        shared_with_z = [*rows, *peer_rows[:2], damaged_z]
        for order in (shared_with_z, shared_with_z[::-1]):
            observed = sorted(row[1] for row in _observed_sessions(order))
            self.assertEqual(observed, [50, 100, 100])
        # Incompatible role copies must not block a genuinely compatible forced update.
        bad_compact = ["model", 90, 4, 4, True, False, None, None, None, "compact"]
        single_mix = [review, compact, update, bad_compact]
        for order in (single_mix, single_mix[::-1]):
            self.assertEqual(sorted(row[1] for row in _observed_sessions(order)), [90, 120])
        x_high = [["model", 120, 2, 4, True, False, "x", None, None, role] for role in ("review", "compact")]
        y_low = [["model", 100, 2, 4, True, False, "y", None, None, role] for role in ("review", "compact")]
        rev_140 = ["model", 140, 2, 4, True, False, None, None, None, "review"]
        cmp_110 = ["model", 110, 4, 4, True, False, None, None, None, "compact"]
        two_baselines = [*x_high, *y_low, rev_140, cmp_110]
        for order in (two_baselines, two_baselines[::-1]):
            self.assertEqual(sorted(row[1] for row in _observed_sessions(order)), [110, 140])

    def test_unique_recorded_updates_cover_shared_child_snapshots(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        def child(identity, amount, role):
            return ["model", amount, 2, 4, True, False, identity, "parent", None, role]

        records = [child("a", 100, "exec"), child("b", 100, "exec"),
                   child("a", 100, "review"), child("b", 100, "compact")]
        updates = [child(None, 120, "review"), child(None, 130, "compact")]
        for amount in (110, 125, 130):
            for copies in permutations([*updates, child(None, amount, "exec")]):
                for rows in ([*records, *copies], [*copies, *reversed(records)]):
                    self.assertCountEqual([r[1] for r in _observed_sessions(rows)], [120, 130])

    def test_fork_and_spawn_copies_match_only_compatible_children(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        root = ["judge", 80, 2, 4, True, True, "r", None, 0, "exec"]
        spawn = ["model", 100, 2, 4, True, False, "s", "r", 1, "thread_spawn"]
        fork = [*spawn[:8], None, "exec"]
        for named, other in [(spawn, fork), (fork, spawn)]:
            copy = ["model", 120, *other[2:6], None, *other[7:]]
            for rows in permutations([root, named, copy]):
                self.assertCountEqual(list(_observed_sessions(rows)), [root, copy])
            sibling = [*named[:6], "t", *named[7:]]
            exact = [*named[:6], None, *other[7:]]
            self.assertCountEqual(list(_observed_sessions([root, named, sibling, exact])), [root, named, sibling])
        wrong = [*spawn[:6], None, "r", 2, "thread_spawn"]
        rows = [root, fork, wrong]
        self.assertCountEqual(list(_observed_sessions(rows)), rows)

        # A sibling can make the parent's depth ambiguous even when a
        # spawn or a descendant resolves the named fork's own level.
        declared = ["judge", *spawn[1:]]
        child = ["judge", *spawn[1:6], "leaf", "s", 2, "thread_spawn"]
        conflict = ["judge", *spawn[1:6], "other", "r", 2, "thread_spawn"]
        for named, alias in ((fork, spawn), (spawn, fork), (fork, fork)):
            for amount in (100, 120):
                copy = ["model", amount, *alias[2:6], None, *alias[7:]]
                for evidence in (declared, child):
                    for rows in permutations([named, evidence, conflict, copy]):
                        observed = [r[1] for r in _observed_sessions(rows) if r[0] == "model"]
                        self.assertEqual(observed, [amount])
        # Even a parent's own conflicting depth cannot relabel the
        # session, nor can it make an incompatible spawn a copy.
        parent = ["judge", 80, 2, 4, True, False, "r", "x", 1, "thread_spawn"]
        for alias, expected in ((spawn, [100]), (fork, [100]), (wrong, [100, 100])):
            copy = [*alias[:6], None, *alias[7:]]
            for rows in permutations([fork, declared, parent, copy]):
                observed = [r[1] for r in _observed_sessions(rows) if r[0] == "model"]
                self.assertEqual(observed, expected)
        # A different depth or parent still describes a distinct child.
        for evidence in (declared, child):
            for extra in (wrong, [*wrong[:7], "other", 1, "thread_spawn"]):
                rows = [fork, evidence, conflict, extra]
                self.assertCountEqual(list(_observed_sessions(rows)), rows)

        # Conflicting roles or descendants do not establish a unique level.
        copy = [*spawn[:6], None, *spawn[7:]]
        for extra in (["judge", *fork[1:7], "q", None, "exec"],
                      [*child[:6], "leaf2", "s", 3, "thread_spawn"]):
            rows = [fork, child, conflict, copy, extra]
            self.assertCountEqual(list(_observed_sessions(rows)), rows)

    def test_metadata_free_copies_do_not_add_same_model_usage(self):
        from lab.kansa_reviewer import _observed_sessions

        root = ["model", 100, 2, 4, True, True, "root", None, 0]
        child = ["model", 20, 0, 1, True, False, "child", "root", 1]
        copy = [*root[:5], None, None, None, None]
        other = ["another", *copy[1:]]
        for rows in ([copy, root], [root, copy]):
            self.assertEqual([r[1] for r in _observed_sessions(rows)], [100])
        self.assertCountEqual(list(_observed_sessions([root, copy, child, other])), [root, child, other])

    def test_metadata_free_conflict_preserves_matched_usage(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        root = ["model", 100, 2, 4, True, True, "root", None, 0, "exec"]
        later = ["model", 120, 10, 6, True, True, None, None, 0, "exec"]
        stray = ["model", 20, 15, 1, True, None, None, None, None, None]
        for rows in permutations([root, later, stray]):
            self.assertEqual(list(_observed_sessions(rows)), [later])
        damaged = [*root[:5], None, "root", None, None, None]
        for rows in permutations([damaged, later, stray]):
            self.assertEqual(list(_observed_sessions(rows)), [later])

    def test_incompatible_anonymous_counters_preserve_named_usage(self):
        from lab.kansa_reviewer import _launch_complete, _observed_sessions

        root = ["model", 100, 2, 4, True, True, "root", None, 0]
        missing = ["model", 20, 10, 1, True, None, None, None, None]
        anonymous = [*missing[:5], True, None, None, 0]
        for extra in (missing, anonymous):
            for rows in ([root, extra], [extra, root]):
                with self.subTest(rows=rows):
                    self.assertEqual(list(_observed_sessions(rows)), [root])
                    self.assertFalse(_launch_complete(dict(model="model", sessions=rows)))
        unnamed_root = [*root[:6], None, None, 0]
        self.assertEqual(list(_observed_sessions([missing, unnamed_root])), [unnamed_root])
        # A genuinely later snapshot still advances every counter.
        later = ["model", 120, 10, 6, *missing[4:]]
        self.assertEqual(list(_observed_sessions([missing, root, later])), [later])

    def test_thread_depth_counts_intervening_forks(self):
        from lab.kansa_reviewer import _launch_complete

        root = ["model", 100, 2, 4, True, True, "root", None, 0]
        fork = [*root[:5], False, "fork", "root", None]
        child = [*root[:5], False, "child", "fork", 2]

        def complete(*rows):
            return _launch_complete(dict(model="model", sessions=list(rows)))

        self.assertTrue(complete(child, fork, root))
        self.assertFalse(complete(root, fork, [*child[:-1], 1]))
        self.assertFalse(complete(root, fork, [*child[:-1], 3]))
        self.assertFalse(complete(root, [*fork[:-2], "child", None], child))
        self.assertFalse(complete(root, [*fork[:-2], "absent", None], child))

    def test_untagged_start_keeps_pending_context_identity(self):
        with tempfile.TemporaryDirectory() as directory:
            sessions = Path(directory) / "sessions"
            sessions.mkdir()
            usage = dict(input_tokens=100, cached_input_tokens=2, output_tokens=4)
            context = dict(type="turn_context", payload=dict(model="model", turn_id="a"))
            start = dict(type="event_msg", payload=dict(type="task_started"))
            tagged = dict(type="event_msg", payload=dict(type="task_started", turn_id="a"))
            for starts in ([context, start], [context, start] * 2, [tagged, context, start]):
                for finish in ("a", "b", None):
                    with self.subTest(starts=starts, finish=finish):
                        events = [
                            dict(type="session_meta", payload=dict(source="exec", id="root")),
                            *starts,
                            dict(type="event_msg", payload=dict(type="token_count", info=dict(total_token_usage=usage))),
                            dict(type="event_msg", payload=dict(type="task_complete", turn_id=finish)),
                        ]
                        (sessions / "rollout-context.jsonl").write_text("".join(json.dumps(e) + "\n" for e in events))
                        report = subprocess.check_output(["node", ROOT / "lab/codex_usage.cjs"], cwd=directory)
                        expected = finish == "a" or (finish is None and tagged not in starts)
                        self.assertEqual(json.loads(report)["loose"][0][4], expected)

    def test_damaged_named_copy_does_not_swallow_anonymous_children(self):
        from lab.kansa_reviewer import _observed_sessions

        root = ["model", 100, 2, 4, True, True, "root", None, 0]
        damaged = [*root[:5], None, "root", None, None]
        child = ["model", 20, 0, 1, True, False, None, "root", 1]
        sibling = [*child[:7], "other", 1]
        for rows in ([root, damaged, child], [child, damaged, root], [damaged, child], [sibling, damaged, root]):
            with self.subTest(rows=rows):
                self.assertEqual(sorted(r[1] for r in _observed_sessions(rows)), [20, 100])

        named = [*child[:6], "child", "root", 1]
        grandchild = [*child[:7], "child", 2]
        for middle in (named, ["other", *named[1:]]):
            for rows in ([damaged, middle, grandchild], [grandchild, middle, damaged]):
                with self.subTest(rows=rows):
                    self.assertCountEqual(list(_observed_sessions(rows)), [damaged, middle, grandchild])

    def test_child_depth_constrains_damaged_parent_roles(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        damaged = ["model", 100, 0, 4, True, None, "root", None, None, None]
        child = ["model", 20, 0, 1, True, False, "child", "root", 1, "thread_spawn"]
        review = ["model", 30, 0, 1, True, False, None, None, None, "review"]
        root = ["model", 110, 0, 5, True, True, None, None, 0, "exec"]
        fork = ["model", 30, 0, 1, True, False, None, "other", None, "exec"]
        for evidence in (child, ["judge", *child[1:]], [*child[:6], None, *child[7:]]):
            for extra in (review, fork):
                for rows in permutations([damaged, evidence, extra]):
                    with self.subTest(evidence=evidence, extra=extra, order=[r[1] for r in rows]):
                        self.assertEqual(sum(r[1] for r in _observed_sessions(rows)), 150)
            # A true anonymous copy can still advance the root's counters.
            self.assertCountEqual(list(_observed_sessions([evidence, damaged, root])), [evidence, root])

        # A depth-two thread requires a non-root parent, possibly a fork.
        deep = [*child[:8], 2, "thread_spawn"]
        self.assertCountEqual(list(_observed_sessions([deep, damaged, root])), [deep, damaged, root])
        self.assertCountEqual(list(_observed_sessions([deep, damaged, fork])), [deep, damaged])
        # A fork without a depth still carries the constraint up to its parent.
        middle = [*child[:8], None, "exec"]
        leaf = [*deep[:6], "leaf", "child", 2, "thread_spawn"]
        rows = [damaged, middle, leaf, fork]
        self.assertCountEqual(list(_observed_sessions(rows)), rows)

    def test_anonymous_fork_depth_uses_the_known_parent_chain(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        damaged = ["model", 100, 0, 4, True, None, "x", None, None, None]
        leaf = ["judge", 20, 0, 1, True, False, "leaf", "x", 2, "thread_spawn"]
        root = ["judge", 80, 0, 2, True, True, "root", None, 0, "exec"]
        fork = ["model", 30, 0, 1, True, False, None, "other", None, "exec"]
        for depth, kind in [(1, "thread_spawn"), (None, "exec")]:
            parent = ["judge", 10, 0, 1, True, False, "other", "root", depth, kind]
            for rows in permutations([damaged, leaf, root, parent, fork]):
                self.assertCountEqual(list(_observed_sessions(rows)), rows)
        # For a fork from the root, the depth-one overlap is possible.
        same = [*fork[:7], "root", None, "exec"]
        self.assertCountEqual(list(_observed_sessions([root, damaged, leaf, same])), [root, damaged, leaf])

        # Missing root metadata leaves a lower bound of two levels.
        parent = ["judge", 10, 0, 1, True, False, "other", "root", None, "exec"]
        for order in permutations([damaged, leaf, parent, fork]):
            self.assertCountEqual(list(_observed_sessions(order)), order)
        # A deeper parent can satisfy that bound without an explicit root.
        deeper = [*leaf[:8], 3, "thread_spawn"]
        rows = [damaged, deeper, parent, fork]
        self.assertCountEqual(list(_observed_sessions(rows)), rows[:-1])

    def test_inferred_forks_must_preserve_known_depths_together(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        common = ["model", 100, 0, 1, True]
        root = [*common, True, "root", None, 0, "exec"]
        a = [*common, None, "a", None, None, None]
        b = [*common, None, "b", None, None, None]
        leaf = [*common, False, "leaf", "a", 2, "thread_spawn"]
        fork_b = [*common, False, None, "b", None, "exec"]
        fork_root = [*common, False, None, "root", None, "exec"]
        # The leaf pins a at depth one. Combining both overlaps would
        # put a below b, two levels away from the root.
        for order in permutations([root, a, b, leaf, fork_b, fork_root]):
            self.assertEqual(len(list(_observed_sessions(order))), 5)
        # A deeper leaf permits both assignments.
        deeper = [*leaf[:8], 3, "thread_spawn"]
        self.assertEqual(len(list(_observed_sessions([root, a, b, deeper, fork_b, fork_root]))), 4)

    def test_fixed_depth_must_fit_an_existing_named_fork(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        root = ["judge", 80, 0, 2, True, True, "root", None, 0, "exec"]
        fork = ["judge", 20, 0, 1, True, False, "x", "root", None, "exec"]
        damaged = ["model", 50, 0, 1, True, None, "x", None, None, None]
        for depth in (0, 1, 2):
            parent, kind = ("root", "thread_spawn") if depth else (None, "exec")
            copy = ["model", 100, 0, 2, True, depth == 0, None, parent, depth, kind]
            rows = [root, fork, damaged, copy]
            for order in permutations(rows):
                self.assertCountEqual(list(_observed_sessions(order)), [root, fork, copy] if depth == 1 else rows)

    def test_parentless_roles_cannot_overlap_a_known_child_without_depth(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        fork = ["judge", 20, 0, 1, True, False, "a", "root", None, "exec"]
        damaged = ["model", 100, 0, 1, True, None, "a", None, None, None]
        for root, depth, kind in [(True, 0, "exec"), (False, None, "review")]:
            copy = ["model", 120, 0, 1, True, root, None, None, depth, kind]
            for order in permutations([fork, damaged, copy]):
                self.assertCountEqual(list(_observed_sessions(order)), [fork, damaged, copy])
            self.assertEqual(list(_observed_sessions([damaged, copy])), [copy])

        # A recorded standalone role also rules out inferring a root or child.
        review = ["judge", 20, 0, 1, True, False, "a", None, None, "review"]
        for root, parent, depth, kind in [
            (True, None, 0, "exec"), (False, "root", None, "exec"), (False, "root", 1, "thread_spawn")
        ]:
            copy = ["model", 120, 0, 1, True, root, None, parent, depth, kind]
            for order in permutations([review, damaged, copy]):
                self.assertCountEqual(list(_observed_sessions(order)), [review, damaged, copy])
        same = ["model", 120, 0, 1, True, False, None, None, None, "review"]
        self.assertCountEqual(list(_observed_sessions([review, damaged, same])), [review, same])

    def test_standalone_subagents_cannot_anchor_inferred_forks(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        standalone = ["judge", 20, 0, 1, True, False, "p", None, None, "review"]
        intermediate = ["judge", 10, 0, 1, True, False, "q", "p", None, "exec"]
        damaged = ["model", 50, 0, 1, True, None, "d", None, None, None]
        for chain in ([standalone], [standalone, intermediate]):
            for depth, kind in [(None, "exec"), (len(chain), "thread_spawn")]:
                copy = ["model", 100, 0, 1, True, False, None, chain[-1][6], depth, kind]
                for rows in permutations([*chain, damaged, copy]):
                    self.assertCountEqual(list(_observed_sessions(rows)), rows)
                named = [*copy[:1], 50, *copy[2:6], "d", *copy[7:]]
                self.assertCountEqual(list(_observed_sessions([*chain, named, copy])), [*chain, copy])

    def test_subagent_kind_is_consistent_across_models(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        a, b = [[model, 50, 0, 1, True, None, "x", None, None, None] for model in ("a", "b")]
        for kind, other in [("review", "compact"), ("other:alpha", "other:beta")]:
            first = ["a", 100, 0, 1, True, False, None, None, None, kind]
            second = ["b", 200, 0, 1, True, False, None, None, None, other]
            named = [*first[:6], "x", *first[7:]]
            for rows in permutations([named, b, second]):
                self.assertCountEqual(list(_observed_sessions(rows)), rows)
            for rows in permutations([a, b, first, second]):
                self.assertCountEqual(list(_observed_sessions(rows)), [a, b, first])
            same = [*second[:-1], kind]
            self.assertCountEqual(list(_observed_sessions([named, b, same])), [named, same])
            self.assertCountEqual(list(_observed_sessions([a, b, first, same])), [first, same])

            # Two agreeing assignments can both advance, leaving the lone
            # conflicting kind as a separate session even with more tokens.
            c = ["c", *a[1:]]
            third = ["c", *first[1:]]
            rows = [a, b, c, first, second, third]
            self.assertCountEqual(list(_observed_sessions(rows)), [first, b, second, third])

    def test_conflicting_recorded_roles_preserve_only_their_own_copies(self):
        from lab.kansa_reviewer import _observed_sessions

        for one, two in [
            ((None, "review"), (None, "compact")),
            (("p", "exec"), ("q", "exec")),
            (("p", "other:alpha"), ("p", "other:beta")),
        ]:
            named = [[model, 50, 0, 1, True, False, "x", parent, None, kind]
                     for model, (parent, kind) in zip(("a", "b"), (one, two))]
            copies = [[row[0], 100, *row[2:6], None, *row[7:]] for row in named]
            exact = [[row[0], 50, *row[2:]] for row in copies]
            self.assertCountEqual(list(_observed_sessions([*named, *exact])), named)
            self.assertCountEqual(list(_observed_sessions([*named, *copies])), copies)
            root = ["judge", 80, 0, 1, True, True, "p", None, 0, "exec"]
            child = ["judge", 10, 0, 1, True, False, "q", "p", 1, "thread_spawn"]
            rows = [root, child, *named, *copies]
            self.assertCountEqual(list(_observed_sessions(rows)), [root, child, *copies])
            damaged = ["c", 50, 0, 1, True, None, "x", None, None, None]
            extra = ["c", *copies[0][1:]]
            rows = [*named, damaged, extra]
            self.assertCountEqual(list(_observed_sessions(rows)), rows)

    def test_inferred_standalone_and_tree_roles_cannot_share_an_id(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        a, b = [[model, 50, 0, 1, True, None, "x", None, None, None] for model in ("a", "b")]
        review = ["b", 200, 0, 1, True, False, None, None, None, "review"]
        for root, parent, depth, kind in [
            (True, None, 0, "exec"), (False, "p", None, "exec"), (False, "p", 1, "thread_spawn")
        ]:
            for tokens in (100, 300):
                other = ["a", tokens, 0, 1, True, root, None, parent, depth, kind]
                for order in permutations([a, b, review, other]):
                    self.assertCountEqual(list(_observed_sessions(order)), [a, b, other if tokens == 100 else review])
        same = ["a", *review[1:]]
        self.assertCountEqual(list(_observed_sessions([a, b, review, same])), [review, same])

    def test_recorded_fork_depth_precedes_contradictory_descendants(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        root = ["judge", 80, 0, 2, True, True, "r", None, 0, "exec"]
        parent = ["judge", 20, 0, 1, True, False, "p", "r", None, "exec"]
        fork = ["model", 100, 0, 1, True, False, "x", "p", None, "exec"]
        copy = ["model", 120, *fork[2:6], None, *fork[7:]]
        child = ["judge", 30, 0, 1, True, False, "bad", "x", 1, "thread_spawn"]
        wrong = ["model", 120, 0, 1, True, False, None, "p", 3, "thread_spawn"]
        for rows in permutations([root, parent, fork, copy, child]):
            self.assertCountEqual(list(_observed_sessions(rows)), [root, parent, copy, child])
        for rows in permutations([root, parent, fork, wrong]):
            self.assertCountEqual(list(_observed_sessions(rows)), rows)

    def test_conflicting_recorded_ancestry_cannot_authorize_a_new_edge(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        damaged = ["model", 50, 0, 1, True, None, "d", None, None, None]
        def child(name, parent, depth):
            kind = "exec" if depth is None else "thread_spawn"
            return ["judge", 10, 0, 1, True, False, name, parent, depth, kind]

        for parent, facts in [
            ("p", [child("f", "p", None), child("a", "f", 2), child("b", "p", 2), child("v", "d", 2)]),
            ("f", [child("c", "x", 5), child("f", "r", None), child("f", "c", None),
                   child("rc", "r", 1), child("leaf", "d", 3)]),
        ]:
            copy = ["model", 100, 0, 1, True, False, None, parent, None, "exec"]
            for order in permutations(facts):
                rows = [*order, damaged, copy]
                self.assertCountEqual([r for r in _observed_sessions(rows) if r[0] == "model"], [damaged, copy])

    def test_inferred_fork_must_fit_the_entire_recorded_chain(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        def named(name, parent, depth):
            kind = "exec" if parent is None or depth is None else "thread_spawn"
            return ["judge", 10, 0, 1, True, parent is None, name, parent, depth, kind]

        damaged = ["model", 50, 0, 1, True, None, "d", None, None, None]
        spawn = ["model", 100, 0, 1, True, False, None, "p", 1, "thread_spawn"]
        fork = [*spawn[:8], None, "exec"]
        edge = named("p", "q", None)
        for records, copy in [
            ([edge], spawn),
            ([edge, named("c", "p", 1), named("v", "d", 2)], fork),
            ([edge, named("p", None, 0), named("q", None, 0)], fork),
            ([named("p", "q", 1), named("q", "r", 1)], fork),
            ([edge, named("q", "p", None)], fork),
        ]:
            for order in permutations(records):
                rows = [*order, damaged, copy]
                with self.subTest(rows=rows):
                    observed = list(_observed_sessions(rows))
                    self.assertCountEqual([r for r in observed if r[0] == "model"], [damaged, copy])
                    self.assertCountEqual([r[6] for r in observed if r[0] == "judge"], {r[6] for r in records})
        # A missing root record is fine when the known edges fit.
        valid = [*spawn[:8], 2, "thread_spawn"]
        self.assertCountEqual(list(_observed_sessions([edge, damaged, valid])), [edge, valid])

    def test_invalid_recorded_depths_cannot_anchor_an_inferred_edge(self):
        from lab.kansa_reviewer import _observed_sessions

        def child(name, parent, depth):
            kind = "exec" if depth is None else "thread_spawn"
            return ["judge", 10, 0, 1, True, parent is None, name, parent, depth, kind]

        damaged = ["model", 50, 0, 1, True, None, "e", None, None, None]
        fork = ["model", 100, 0, 1, True, False, None, "p", None, "exec"]
        for records in (
            [child("c", "d", 1), child("d", "e", None)],
            [child("d", None, 0), child("d", "e", None)],
            [child("c", "d", 1), child("d", "e", None), child("d", "f", None)],
        ):
            for identity, parent in (("e", "p"), ("p", "e")):
                partial = [*damaged[:6], identity, *damaged[7:]]
                copy = [*fork[:7], parent, *fork[8:]]
                rows = [*records, partial, copy]
                with self.subTest(rows=rows):
                    self.assertCountEqual([r for r in _observed_sessions(rows) if r[0] == "model"], [partial, copy])

        # A fork below a negative-depth ancestor cannot supply a
        # plausible parent just because its own depth is nonnegative.
        for identity in ("a", "p"):
            partial = [*damaged[:6], identity, *damaged[7:]]
            for depth in (None, 1):
                kind = "exec" if depth is None else "thread_spawn"
                copy = [*fork[:7], "g", depth, kind]
                for anchor in (1, 3):
                    rows = [child("c", "d", anchor), child("d", "e", None),
                            child("d", "f", None), child("g", "e", None), partial, copy]
                    expected = [copy] if anchor == 3 and depth is None else [partial, copy]
                    for history in (rows, rows[::-1]):
                        with self.subTest(rows=history):
                            seen = [r for r in _observed_sessions(history) if r[0] == "model"]
                            self.assertCountEqual(seen, expected)

        other = ["other", *damaged[1:6], "p", *damaged[7:]]
        root = ["other", 100, 0, 1, True, True, None, None, 0, "exec"]
        for a, b in ((2, 3), (3, 2)):
            rows = [child("y1", "e", a), child("y2", "e", b), damaged, fork, other, root]
            with self.subTest(depths=(a, b)):
                observed = [r for r in _observed_sessions(rows) if r[0] != "judge"]
                self.assertCountEqual(observed, [damaged, fork, root])

    def test_declared_depth_takes_priority_over_child_depth(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        root = ["judge", 80, 0, 1, True, True, "r", None, 0, "exec"]
        child = ["judge", 20, 0, 1, True, False, "c", "r", 2, "thread_spawn"]
        damaged = ["model", 50, 0, 1, True, None, "r", None, None, None]
        copy = ["model", 100, 0, 1, True, True, None, None, 0, "exec"]
        for rows in permutations([root, child, damaged, copy]):
            self.assertCountEqual(list(_observed_sessions(rows)), [root, child, copy])
        # Without the parent's declaration the child's depth still constrains it.
        rows = [child, damaged, copy]
        self.assertCountEqual(list(_observed_sessions(rows)), rows)

        # A bad grandchild depth must stop at the declared parent.
        parent = [*child[:8], 1, "thread_spawn"]
        leaf = [*child[:6], "leaf", "c", 3, "thread_spawn"]
        rows = [parent, leaf, damaged, copy]
        self.assertCountEqual(list(_observed_sessions(rows)), [parent, leaf, copy])

    def test_shared_id_cannot_have_two_inferred_depths(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        a, b = [[model, 50, 0, 1, True, None, "x", None, None, None] for model in ("a", "b")]
        child = ["b", 200, 0, 1, True, False, None, "p", 1, "thread_spawn"]
        for tokens in (100, 300):
            root = ["a", tokens, 0, 1, True, True, None, None, 0, "exec"]
            # Either assignment is possible alone. Neither can advance the
            # named counters, and the less likely copy is a distinct session.
            for order in permutations([a, b, root, child]):
                self.assertCountEqual(list(_observed_sessions(order)), [a, b, root if tokens == 100 else child])

        # Conflicting roles explicitly recorded on the same ID are still copies.
        named = [[*row[:6], "x", *row[7:]] for row in (root, child)]
        observed = _observed_sessions([*named, root, child])
        self.assertCountEqual([(row[0], row[1]) for row in observed], [("a", 300), ("b", 200)])

    def test_parent_levels_constrain_forks_across_models(self):
        from lab.kansa_reviewer import _observed_sessions

        root = ["judge", 80, 0, 1, True, True, "r", None, 0, "exec"]
        parent = ["judge", 20, 0, 1, True, False, "p", "r", 1, "thread_spawn"]
        a, b = [[model, 50, 0, 1, True, None, "x", None, None, None] for model in ("a", "b")]
        first = ["a", 100, 0, 1, True, False, None, "p", None, "exec"]
        second = ["b", 200, 0, 1, True, False, None, "r", None, "exec"]
        rows = [root, parent, a, b, first, second]
        for order in (rows, rows[::-1]):
            self.assertCountEqual(list(_observed_sessions(order)), [root, parent, a, b, first])
        # Even without absolute depths, p must be one level below r.
        fork = [*parent[:8], None, "exec"]
        self.assertCountEqual(list(_observed_sessions([fork, a, b, first, second])), [fork, a, b, first])
        # Agreeing parents still allow both counters to advance.
        same = [*second[:7], "p", *second[8:]]
        self.assertCountEqual(list(_observed_sessions([*rows[:-1], same])), [root, parent, first, same])
        # If one edge is already named, only the inferred one is optional.
        named = [*first[:6], "x", *first[7:]]
        rows = [root, parent, named, b, second]
        self.assertCountEqual(list(_observed_sessions(rows)), rows)

        # Equal depths do not make sibling parents interchangeable.
        sibling = [*parent[:6], "q", *parent[7:]]
        for depth, kind in [(None, "exec"), (2, "thread_spawn")]:
            other = [*second[:7], "q", depth, kind]
            family = [root, parent, sibling]
            rows = [*family, named, b, other]
            self.assertCountEqual(list(_observed_sessions(rows)), rows)
            for order in (family, []):
                rows = [*order, a, b, first, other]
                self.assertCountEqual(list(_observed_sessions(rows)), [*order, a, b, first])
        # A named descendant need not determine the ID's parent.
        leaf = ["judge", 20, 0, 1, True, False, "leaf", "x", 3, "thread_spawn"]
        rows = [*family, leaf, a, b, first, other]
        self.assertCountEqual(list(_observed_sessions(rows)), rows[:-1])

    def test_conflicting_parent_shortcuts_do_not_override_recorded_fork_distances(self):
        from lab.kansa_reviewer import _observed_sessions

        def record(name, parent, depth=None):
            kind = "exec" if parent is None or depth is None else "thread_spawn"
            return ["judge", 10, 0, 1, True, parent is None, name, parent, depth, kind]

        chain = [record("r", None, 0), record("u", "r", 1), record("q", "v"), record("p", "q")]
        for model, name, parent in [("m1", "v", "u"), ("m2", "a", "p")]:
            chain.append([model, 50, 0, 1, True, None, name, None, None, None])
            chain.append([model, 100, 0, 1, True, False, None, parent, None, "exec"])

        # The two inferred links fit together only when the leaf is at
        # depth six. A damaged child cannot make p and v peers.
        for depth, expected in [(4, [50, 50, 100]), (6, [100, 100])]:
            for name in ("w", "b"):
                rows = [*chain, record("leaf", "a", depth), record(name, "p"), record(name, "v")]
                for order in (rows, rows[::-1]):
                    with self.subTest(depth=depth, name=name, first=order[0][6]):
                        usage = [row[1] for row in _observed_sessions(order) if row[0] != "judge"]
                        self.assertEqual(sorted(usage), expected)

    def test_only_contradictory_recorded_parents_lose_their_depth_constraint(self):
        from lab.kansa_reviewer import _contradictory_parents

        parents = {
            "p": {"root"}, "q": {"root"}, "child": {"p"},
            "peers": {"p", "q"}, "unrelated": {"child", "other"},
            "shortcut": {"p", "q", "child"},
            "cycle": {"root", "descendant"}, "descendant": {"cycle"},
        }
        self.assertEqual(_contradictory_parents(parents), {"shortcut", "cycle"})

    def test_fixed_depth_and_inferred_parent_are_distinct_constraints(self):
        from lab.kansa_reviewer import _assignment_conflict

        owners = {
            ("x", "a"): ("a", False, "p", None),
            ("p", "b"): ("b", False, "r", None),
            ("x", "c"): ("c", False, "r", 2),
        }
        # Two different parents for x already conflict, regardless of p's role.
        conflict = _assignment_conflict(owners, {}, {})
        self.assertCountEqual(conflict, [(group, key) for key, group in owners.items() if key[0] == "x"])
        # If named records make x and r peers, the same proposed assignment
        # supplies both x's depth and the incompatible x -> r edge.
        key = ("x", "c")
        conflict = _assignment_conflict({key: owners[key]}, {"p": {"x", "r"}}, {})
        self.assertEqual(conflict, [(owners[key], key)])

    def test_named_cycle_does_not_duplicate_anonymous_copies(self):
        from itertools import permutations
        from lab.kansa_reviewer import _launch_complete, _observed_sessions

        a = ["model", 100, 0, 1, True, False, "a", "b", None, "exec"]
        b = ["model", 200, 0, 1, True, False, "b", "a", None, "exec"]
        copies = [[*row[:6], None, *row[7:]] for row in (a, b)]
        for extra in (copies[:1], copies, [[*copies[0][:1], 120, *copies[0][2:]], copies[1]]):
            for rows in permutations([a, b, *extra]):
                self.assertEqual(sorted(r[1] for r in _observed_sessions(rows)), [extra[0][1], 200])
                self.assertFalse(_launch_complete(dict(model="model", sessions=rows)))

    def test_cycle_depth_evidence_is_independent_of_file_order(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        p = ["judge", 10, 0, 1, True, False, "p", "q", None, "exec"]
        q = ["judge", 10, 0, 1, True, False, "q", "p", None, "exec"]
        a = ["judge", 10, 0, 1, True, False, "a", "q", 3, "thread_spawn"]
        b = ["judge", 10, 0, 1, True, False, "b", "p", 2, "thread_spawn"]
        damaged = ["model", 50, 0, 1, True, None, "d", None, None, None]
        fork = ["model", 100, 0, 1, True, False, None, "q", None, "exec"]
        for records in permutations([p, q, a, b]):
            rows = [*records, damaged, fork]
            self.assertCountEqual(list(_observed_sessions(rows)), rows)

    def test_anonymous_forks_cannot_make_each_other_ancestors(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        base = ["model", 100, 0, 1, True]
        def damaged(name):
            return [*base, None, name, None, None, None]
        def fork(parent):
            return [*base, False, None, parent, None, "exec"]

        rows = [damaged("a"), damaged("b"), fork("a"), fork("b")]
        for order in permutations(rows):
            self.assertEqual(sum(r[1] for r in _observed_sessions(order)), 300)
        # A third ID allows both overlaps without a cycle.
        self.assertEqual(len(list(_observed_sessions([*rows, damaged("c")]))), 3)
        # Three forks cannot all overlap if every ID would require a parent.
        self.assertEqual(len(list(_observed_sessions([*rows, damaged("c"), fork("c")]))), 4)

        # Across models the only spare ID can belong to the earlier fork.
        cross = [damaged("a"), fork("b")]
        cross += [["verifier", *row[1:]] for row in (damaged("b"), damaged("c"), fork("a"))]
        for order in permutations(cross):
            self.assertEqual(len(list(_observed_sessions(order))), 3)

    def test_only_acyclic_alternatives_can_make_usage_ambiguous(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        def damaged(model, name):
            return [model, 100, 0, 1, True, None, name, None, None, None]

        def fork(model, parent, tokens):
            return [model, tokens, 0, 1, True, False, None, parent, None, "exec"]

        a, b = damaged("model", "a"), damaged("model", "b")
        original = ["verifier", 100, 0, 1, True, True, "r", None, 0, "exec"]
        newer = ["verifier", 500, 0, 5, True, True, None, None, 0, "exec"]
        cyclic = [a, b, fork("model", "a", 100), fork("model", "b", 100)]
        # Dropping a cyclic edge cannot suppress an unrelated update.
        with self.subTest(case="independent"):
            rows = [*cyclic, original, newer]
            self.assertIn(newer, list(_observed_sessions(rows)))
        # Assigning b to the verifier fork would make b its own ancestor.
        named = [damaged("verifier", name) for name in ("b", "c")]
        cross = [a, fork("model", "b", 100), *named, fork("verifier", "a", 150)]
        for order in permutations(cross):
            self.assertEqual(sum(r[1] for r in _observed_sessions(order) if r[0] == "verifier"), 250)
        # Adding a third candidate makes the update ambiguous again.
        cross.append(damaged("verifier", "d"))
        self.assertEqual(sum(r[1] for r in _observed_sessions(cross) if r[0] == "verifier"), 300)

    def test_breaking_a_cycle_may_require_replacing_a_different_group(self):
        from lab.kansa_reviewer import _match_sessions

        a, b, c = [(name, "model") for name in "abc"]
        first, spare, last = [("model", False, name) for name in "abc"]
        # The preferred first and last assignments would imply a <-> c.
        # Only replacing first with spare covers both IDs without a cycle.
        candidates = {first: [c], spare: [c], last: [a]}
        matched, forced = _match_sessions(candidates, {})
        self.assertEqual(matched, {spare, last})
        self.assertEqual(forced, {spare: c, last: a})
        # A second valid way to break the cycle leaves both IDs ambiguous.
        candidates[last].append(b)
        self.assertEqual(_match_sessions(candidates, {}), ({first, last}, {}))

    def test_dense_fork_family_cannot_erase_an_independent_update(self):
        from lab.kansa_reviewer import _match_sessions

        names = "abcdef"
        forks = {("model", False, parent): [(name, "model") for name in names if name != parent]
                 for parent in names}
        root, key = ("verifier", True, None), ("root", "verifier")
        matched, forced = _match_sessions({**forks, root: [key]}, {})
        self.assertEqual(matched, {*list(forks)[:-1], root})
        self.assertEqual(forced, {root: key})

    def test_reopened_turn_replays_preserve_observed_usage(self):
        def event(kind, **fields):
            return dict(type="event_msg", payload=dict(type=kind, **fields))

        def count(n):
            usage = dict(input_tokens=n, cached_input_tokens=0, output_tokens=0)
            return event("token_count", turn_id="a", info=dict(total_token_usage=usage))

        context = dict(type="turn_context", payload=dict(model="model", turn_id="a"))
        begin = event("task_started", turn_id="a")
        end = event("task_complete", turn_id="a")
        start = event("task_started")
        with tempfile.TemporaryDirectory() as directory:
            sessions = Path(directory) / "sessions"
            sessions.mkdir()
            for events, expected in [
                ([start, begin, count(20), count(12), end], (20, True)),
                ([start, begin, count(20), count(10), count(12), end], (20, True)),
                ([start, begin, count(12), end], (12, False)),
                ([start, begin, count(20), count(15), end], None),
                ([begin, count(20), count(12), end], (20, True)),
                ([begin, count(12), end], (12, True)),
            ]:
                with self.subTest(events=events):
                    rows = [context, count(12), event("task_complete"), *events]
                    (sessions / "rollout-turns.jsonl").write_text(
                        "".join(json.dumps(e) + "\n" for e in rows)
                    )
                    report = subprocess.check_output(["node", ROOT / "lab/codex_usage.cjs"], cwd=directory)
                    row = json.loads(report)["loose"][0]
                    self.assertEqual((row[1], row[4]) if row else None, expected)

    def test_turn_completion_replays_and_followups(self):
        def event(kind, **fields):
            return dict(type="event_msg", payload=dict(type=kind, **fields))

        def tokens(n, **fields):
            totals = dict(input_tokens=n, cached_input_tokens=0, output_tokens=0)
            return event("token_count", info=dict(total_token_usage=totals), **fields)

        context = dict(type="turn_context", payload=dict(model="model", turn_id="a"))
        start, finish = event("task_started"), event("task_complete")
        closed = event("task_complete", turn_id="a")
        refresh = dict(type="turn_context", payload=dict(model="model"))
        context_b = dict(type="turn_context", payload=dict(model="model", turn_id="b"))
        begin_b = event("task_started", turn_id="b")
        end_b = event("task_complete", turn_id="b")
        with tempfile.TemporaryDirectory() as directory:
            sessions = Path(directory) / "sessions"
            sessions.mkdir()
            for events, expected in [
                ([tokens(0), closed, start, tokens(12), finish], True),
                ([tokens(0), closed, dict(type="turn_context", payload=dict(model="model")),
                  tokens(12), finish], False),
                ([tokens(0), closed, start, tokens(12), closed], False),
                ([tokens(100), closed, event("task_started", turn_id="a"), context, tokens(100), closed], True),
                ([tokens(100), closed, tokens(100)], True),
                ([tokens(100), closed, tokens(101)], False),
                ([tokens(100), closed, begin_b, tokens(100), end_b], False),
                ([tokens(12), finish, finish], True),
                # A delayed snapshot can invalidate multiple starts, or a
                # follow-up that appeared to complete before a refresh.
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110),
                  event("task_complete", turn_id="c"), refresh, tokens(115), finish,
                  tokens(105, turn_id="a")], False),
                ([tokens(100), closed, context_b, tokens(105), start, tokens(110), finish,
                  refresh, tokens(115), finish, tokens(105, turn_id="a")], False),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110), end_b,
                  refresh, finish, refresh, tokens(115), finish, tokens(105, turn_id="a")], False),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110, turn_id="c"),
                  event("task_complete", turn_id="c"), tokens(105, turn_id="a")], False),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110, turn_id="c"),
                  event("task_complete", turn_id="c"), tokens(104, turn_id="a")], True),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110), start,
                  tokens(115), finish, tokens(110, turn_id="a")], False),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110), start,
                  tokens(115), end_b, tokens(110, turn_id="a")], True),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110), start,
                  tokens(115), finish, tokens(105, turn_id="a")], True),
                ([tokens(100), closed, context_b, tokens(105), start, tokens(110), finish,
                  refresh, tokens(105, turn_id="a"), end_b], True),
                ([tokens(100), closed, context_b, tokens(105), start, tokens(110), finish,
                  refresh, end_b, tokens(105, turn_id="a")], True),
                ([tokens(100), closed, begin_b, tokens(105), end_b, refresh,
                  tokens(105, turn_id="a"), tokens(110), finish], False),
                ([tokens(100), closed, begin_b, tokens(105), end_b, refresh,
                  tokens(106, turn_id="a"), tokens(110), finish], False),
                ([tokens(100), closed, begin_b, tokens(105), end_b, refresh,
                  tokens(105, turn_id="a"), start, tokens(110), finish], True),
                ([tokens(100), closed, refresh, tokens(110, turn_id="b"), end_b,
                  tokens(110, turn_id="b")], True),
                ([tokens(100), closed, begin_b, tokens(105), end_b, refresh,
                  tokens(110), finish, refresh, tokens(115), finish,
                  tokens(105, turn_id="a")], False),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110), end_b,
                  refresh, tokens(115), finish, refresh, tokens(120), finish,
                  tokens(105, turn_id="a"), tokens(115, turn_id="b")], False),
                ([tokens(100), closed, begin_b, tokens(105), start,
                  tokens(110, turn_id="c"), start, tokens(115), finish,
                  tokens(105, turn_id="a")], False),
                ([tokens(100), closed, begin_b, tokens(105), start,
                  tokens(110, turn_id="c"), tokens(115), start, tokens(120), finish,
                  tokens(105, turn_id="a")], True),
                # Recovered completion evidence stays live across later delayed counters.
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110), end_b,
                  refresh, tokens(115), finish, tokens(105, turn_id="a"),
                  tokens(110, turn_id="a")], False),
                # An explicit start confirming a new turn retires the displaced turn.
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110, turn_id="c"),
                  event("task_started", turn_id="c"), tokens(105, turn_id="a"),
                  tokens(115, turn_id="c"), event("task_complete", turn_id="c")], True),
                # Reopening a provisional turn clears stale refresh boundaries.
                ([tokens(100), closed, context_b, tokens(105), start, tokens(110), finish,
                  refresh, begin_b, end_b, tokens(115), finish,
                  tokens(105, turn_id="a")], False),
                ([tokens(100), closed, context_b, tokens(105), start, tokens(110), finish,
                  refresh, begin_b, tokens(115), end_b,
                  tokens(105, turn_id="a")], True),
                # A second anonymous start records the closed foreign turn in laterIds.
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110, turn_id="c"),
                  start, tokens(120), finish, tokens(110, turn_id="c")], True),
                # A tagged turn_context before counters advance clears priorCompletes.
                ([tokens(100), closed, begin_b, tokens(105), end_b, refresh,
                  dict(type="turn_context", payload=dict(model="model", turn_id="c")),
                  tokens(110), event("task_complete", turn_id="c"),
                  tokens(105, turn_id="a")], True),
                ([tokens(100), start, tokens(105, turn_id="b"), begin_b, start,
                  tokens(110), closed, tokens(105, turn_id="b")], False),
                ([tokens(100), closed, context_b, tokens(105), start, tokens(110), finish,
                  refresh, end_b, tokens(115), finish, refresh, tokens(105, turn_id="a")], False),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110, turn_id="b"),
                  end_b, refresh, finish, refresh, tokens(115), finish, tokens(105, turn_id="a")], False),
                # Naming the refreshed task does not earn the previous increase.
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110), end_b,
                  refresh, tokens(110, turn_id="c"), event("task_complete", turn_id="c"),
                  tokens(105, turn_id="a")], False),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110), end_b,
                  refresh, tokens(111, turn_id="c"), event("task_complete", turn_id="c"),
                  tokens(105, turn_id="a")], True),
                # The first explicit start after an untagged end requires its own end.
                ([tokens(100), closed, context_b, tokens(105), start, tokens(110), finish,
                  begin_b, tokens(105, turn_id="a")], False),
                ([tokens(100), closed, context_b, tokens(105), start, tokens(110), finish,
                  begin_b, tokens(105, turn_id="a"), end_b], True),
                ([tokens(100), closed, context_b, tokens(105), start, tokens(110), finish,
                  begin_b, end_b, tokens(105, turn_id="a")], True),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110), end_b,
                  refresh, tokens(111, turn_id="c"), finish, tokens(111, turn_id="c"),
                  tokens(105, turn_id="a")], True),
                ([tokens(100), closed, context_b, tokens(105), start, tokens(110, turn_id="b"),
                  finish, begin_b, begin_b, tokens(105, turn_id="a"), end_b], True),
                # Replaying a closed task's start cannot claim the next increase.
                ([tokens(100), closed, begin_b, tokens(105), start, end_b, begin_b,
                  tokens(110), end_b], False),
                ([tokens(100), closed, begin_b, tokens(105), start, end_b, begin_b,
                  tokens(105, turn_id="a"), tokens(110), end_b], False),
                ([tokens(100), closed, begin_b, tokens(105), start, end_b, begin_b,
                  tokens(110), finish], True),
                # A refresh after a matching end requires new work if a
                # delayed counter establishes that the start was a repeat.
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110), end_b,
                  refresh, tokens(105, turn_id="a"), finish], False),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110), end_b,
                  refresh, finish, tokens(105, turn_id="a")], False),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110), end_b,
                  tokens(115), refresh, tokens(105, turn_id="a"), finish], False),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110), end_b,
                  refresh, tokens(115), finish, tokens(105, turn_id="a")], True),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110), end_b,
                  refresh, finish, tokens(104, turn_id="a")], True),
                # Only an earlier turn can resolve a displaced start. The
                # follow-up's own echoed counter cannot take that role.
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110), end_b,
                  refresh, tokens(115), event("task_complete", turn_id="c"),
                  tokens(115, turn_id="c"), tokens(105, turn_id="a")], True),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110), end_b,
                  tokens(115, turn_id="c"), event("task_complete", turn_id="c"),
                  tokens(105, turn_id="a")], False),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110), end_b,
                  event("task_complete", turn_id="c"), tokens(105, turn_id="a")], False),
                # A new start after a matching end is a separate task.
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110, turn_id="b"),
                  end_b, start, tokens(105, turn_id="a")], False),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110, turn_id="b"),
                  end_b, start, tokens(105, turn_id="a"), tokens(115), finish], True),
                # A context identifies its turn without requiring a tagged end.
                ([tokens(100), closed, context_b, tokens(105), start, tokens(105, turn_id="a"),
                  tokens(110), end_b], True),
                ([tokens(100), closed, context_b, tokens(105), start, tokens(105, turn_id="a"),
                  tokens(110), event("task_complete", turn_id="c")], False),
                ([tokens(100), closed, context_b, tokens(105), start, tokens(105, turn_id="a"),
                  tokens(110), finish], True),
                ([tokens(100), closed, context_b, tokens(105), start, tokens(110), finish,
                  tokens(105, turn_id="a")], True),
                ([tokens(100), closed, context_b, tokens(105), start, tokens(110),
                  event("task_complete", turn_id="c"), tokens(105, turn_id="a")], False),
                # Delayed evidence must also revalidate an apparently valid tagged end.
                ([tokens(12), finish, start, tokens(15), event("task_started", turn_id="a"),
                  tokens(20), end_b, tokens(15, turn_id="a")], False),
                ([tokens(12), finish, start, tokens(15), event("task_started", turn_id="a"),
                  tokens(20), end_b, tokens(14, turn_id="a")], True),
                ([tokens(12), finish, start, tokens(15), event("task_started", turn_id="a"),
                  tokens(20), end_b, tokens(20, turn_id="b")], True),
                ([tokens(12), finish, start, tokens(15), event("task_started", turn_id="a"),
                  tokens(20), end_b, tokens(20, turn_id="b"), tokens(15, turn_id="a")], False),
                # An untagged start can only displace B if B really
                # earned the increase before that start.
                ([tokens(100), closed, begin_b, tokens(105), tokens(105, turn_id="a"),
                  start, tokens(110), finish], False),
                ([tokens(100), closed, begin_b, tokens(105), start,
                  tokens(105, turn_id="a"), tokens(110), finish], False),
                ([tokens(100), closed, begin_b, tokens(105), start,
                  tokens(105, turn_id="a"), tokens(110), end_b], True),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110),
                  tokens(105, turn_id="a"), finish, end_b], True),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110),
                  finish, tokens(105, turn_id="a")], False),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110),
                  finish, tokens(105, turn_id="a"), end_b], True),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110, turn_id="b"),
                  tokens(105, turn_id="a"), end_b], True),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110, turn_id="b"),
                  tokens(110, turn_id="a"), end_b], False),
                # An older snapshot can establish that the start was a
                # repeat even when B's completion has already arrived.
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110, turn_id="b"),
                  end_b, tokens(105, turn_id="a")], True),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110),
                  end_b, tokens(105, turn_id="a")], True),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110),
                  end_b, tokens(110, turn_id="a")], False),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110),
                  end_b, tokens(115), tokens(105, turn_id="a")], False),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110),
                  finish, refresh, tokens(105, turn_id="a"), end_b], True),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110),
                  end_b, refresh, tokens(105, turn_id="a")], False),
                # A later increase belonging to C is never B's credit.
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110),
                  finish, tokens(115, turn_id="c"), tokens(105, turn_id="a"), end_b], False),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110),
                  finish, tokens(115, turn_id="c"), tokens(115), tokens(105, turn_id="a"), end_b], False),
                ([tokens(100), closed, begin_b, tokens(105), start, tokens(110),
                  finish, tokens(115, turn_id="b"), tokens(105, turn_id="a"), end_b], True),
                ([tokens(100), closed, begin_b, tokens(105), start,
                  tokens(104, turn_id="a"), tokens(110), finish], True),
                ([tokens(100), closed, begin_b, tokens(105), start,
                  tokens(105, turn_id="b"), tokens(110), finish], True),
                ([tokens(100), closed, begin_b, tokens(105), tokens(105, turn_id="a"), end_b], False),
                ([tokens(100), closed, begin_b, tokens(105), tokens(105, turn_id="a"), tokens(105), end_b], False),
                ([tokens(100), closed, begin_b, tokens(105), tokens(105, turn_id="a"), tokens(106), end_b], True),
                ([tokens(100), closed, begin_b, tokens(106), tokens(105, turn_id="a"), end_b], True),
                ([tokens(100), closed, begin_b, tokens(105), end_b, tokens(106, turn_id="a"),
                  refresh, tokens(110), finish], False),
                ([tokens(100), closed, begin_b, tokens(105), end_b, tokens(106, turn_id="a"),
                  start, tokens(110), finish], True),
                ([tokens(100), closed, begin_b, tokens(105), end_b, tokens(106, turn_id="a"),
                  start, tokens(106), finish], False),
                ([tokens(100), closed, begin_b, tokens(105), end_b, tokens(105, turn_id="a"),
                  refresh, tokens(110), finish], False),
                ([tokens(100), closed, begin_b, tokens(105), end_b, tokens(105, turn_id="a"),
                  start, tokens(110), finish], True),
                ([tokens(100), closed, begin_b, tokens(105), end_b, tokens(105, turn_id="a")], False),
                ([tokens(100), closed, begin_b, tokens(105), end_b, tokens(105, turn_id="b")], True),
                ([tokens(100), closed, begin_b, tokens(105, turn_id="a"), end_b], False),
                ([tokens(100), closed, begin_b, tokens(105, turn_id="c"), end_b], False),
                ([tokens(100), closed, begin_b, tokens(105, turn_id=""), end_b], False),
                ([tokens(100), closed, begin_b, tokens(105, turn_id="a"), tokens(105), end_b], False),
                ([tokens(100), closed, begin_b, tokens(105, turn_id="a"), tokens(110), end_b], True),
                ([tokens(100), closed, begin_b, tokens(105, turn_id="b"), end_b], True),
                ([tokens(100), closed, begin_b, tokens(105, turn_id="b"), tokens(100, turn_id="a"), end_b], True),
                ([tokens(100), closed, start, tokens(105, turn_id="a"), finish], False),
                ([tokens(100), closed, start, tokens(105, turn_id="b"), event("task_complete", turn_id="c")], False),
                ([tokens(100), closed, context_b, tokens(105), finish,
                  tokens(105, turn_id="a"), tokens(110), end_b], False),
                ([tokens(100), closed, context_b, tokens(105), finish,
                  tokens(105, turn_id="a"), tokens(110), begin_b, tokens(110), end_b], False),
                ([tokens(100), closed, context_b, tokens(105), finish,
                  tokens(105, turn_id="a"), tokens(110), begin_b, tokens(111), end_b], True),
                ([tokens(100), closed, context_b, tokens(105), finish, start,
                  tokens(106, turn_id="a"), begin_b, tokens(110), finish], False),
                ([tokens(100), closed, context_b, tokens(105), finish, start,
                  tokens(106, turn_id="a"), begin_b, tokens(110), end_b], True),
                ([tokens(100), closed, context_b, tokens(105), finish, start,
                  tokens(106, turn_id="a"), begin_b, tokens(106), end_b], False),
                ([tokens(100), closed, context_b, tokens(105), finish, start,
                  tokens(106), tokens(106, turn_id="a"), begin_b, tokens(110), finish], False),
                ([tokens(100), closed, context_b, tokens(105), finish, start,
                  tokens(106), tokens(106, turn_id="a"), begin_b, tokens(110), end_b], True),
                ([tokens(100), closed, context_b, tokens(105), finish, start,
                  tokens(106), begin_b, tokens(106, turn_id="a"), tokens(110), finish], False),
                ([tokens(100), closed, context_b, tokens(105), finish, start,
                  tokens(106), begin_b, tokens(106, turn_id="a"), tokens(110), end_b], True),
                ([tokens(100), closed, context_b, tokens(105), finish, start,
                  tokens(106), begin_b, tokens(106, turn_id="a"), end_b], False),
                ([tokens(100), closed, context_b, tokens(105), finish, start,
                  tokens(106), begin_b, tokens(110), tokens(106, turn_id="a"), finish], False),
                ([tokens(100), closed, context_b, tokens(105), finish, start,
                  tokens(106), begin_b, tokens(110), tokens(106, turn_id="a"), end_b], True),
                ([tokens(100), closed, context_b, tokens(105), finish, start,
                  tokens(106), begin_b, tokens(105, turn_id="a"), tokens(110), finish], True),
                ([tokens(100), closed, context_b, tokens(105), finish, start,
                  tokens(106), begin_b, tokens(110), finish, tokens(106, turn_id="a")], False),
                ([tokens(100), closed, context_b, tokens(105), finish, start,
                  tokens(106), begin_b, tokens(110), finish, tokens(106, turn_id="a"), end_b], True),
                ([tokens(100), closed, context_b, tokens(105), finish, start,
                  tokens(106), begin_b, tokens(110), finish, tokens(105, turn_id="a")], True),
                ([tokens(12), finish, start, tokens(15), event("task_started", turn_id="a"),
                  tokens(20), tokens(15, turn_id="a"), closed], True),
                ([tokens(12), finish, start, tokens(15), event("task_started", turn_id="a"),
                  tokens(15, turn_id="a"), closed], False),
                ([tokens(12), finish, start, tokens(15), event("task_started", turn_id="a"),
                  tokens(20), finish, tokens(15, turn_id="a"), tokens(15, turn_id="a"), closed], True),
                ([tokens(12), finish, start, finish, event("task_started", turn_id="a"), tokens(15), closed], True),
                ([tokens(12), finish, start, finish, event("task_started", turn_id="a"), tokens(15), finish], False),
                ([tokens(12), finish, start, event("task_started", turn_id="a"), tokens(15), finish], False),
                ([tokens(12), finish, start, event("task_started", turn_id="a"), tokens(15), closed], True),
                ([tokens(12), finish, start, refresh, start, event("task_started", turn_id="a"), closed], False),
                ([tokens(12), finish, start, tokens(15), event("task_started", turn_id="a"), finish], True),
                ([tokens(12), finish, start, tokens(12), event("task_started", turn_id="a"), tokens(15), finish], False),
                ([tokens(12), finish, start, begin_b, tokens(15), end_b], True),
                ([tokens(12), finish, refresh], False),
                ([tokens(12), finish, refresh, finish], False),
                ([tokens(12), finish, refresh, closed], True),
                ([tokens(100), closed, context_b, tokens(105), finish,
                  tokens(105, turn_id="a"), begin_b, tokens(110), end_b], True),
                ([tokens(100), closed, context_b, tokens(105), finish, refresh,
                  tokens(105, turn_id="a"), refresh, begin_b, tokens(110), end_b], True),
                ([tokens(100), closed, context_b, tokens(105), finish,
                  tokens(105, turn_id="a"), begin_b, tokens(105), end_b], False),
                ([tokens(100), closed, context_b, tokens(105), finish,
                  tokens(105, turn_id="a"), begin_b, tokens(110), finish], False),
                ([tokens(100), closed, context_b, tokens(105), finish,
                  tokens(105, turn_id="a"), end_b, begin_b, tokens(110), end_b], False),
                ([tokens(12), finish, context_b, tokens(15), finish, refresh, begin_b], False),
                ([tokens(12), finish, context_b, tokens(15), finish, refresh, begin_b, tokens(16), finish], False),
                ([tokens(12), finish, context_b, tokens(15), finish, refresh, begin_b, tokens(16), end_b], True),
                ([tokens(12), finish, context_b, tokens(15), finish, refresh, end_b, begin_b], True),
                ([tokens(12), finish, context_b, tokens(15), finish, refresh,
                  event("task_started", turn_id="c"), tokens(16), event("task_complete", turn_id="c")], True),
                ([tokens(12), finish, context_b, tokens(15), finish, begin_b], False),
                ([tokens(12), finish, context_b, tokens(15), finish, begin_b, finish], False),
                ([tokens(12), finish, context_b, tokens(15), finish, begin_b, end_b], True),
                ([tokens(12), finish, context_b, tokens(15), finish, end_b, begin_b], True),
                ([tokens(12), finish, context_b, tokens(15), finish, begin_b, tokens(16), end_b], True),
                ([tokens(12), finish, context_b, tokens(15), finish, begin_b, tokens(16), finish], False),
                ([tokens(12), finish, context_b, finish, begin_b, tokens(15), end_b], True),
                ([tokens(12), finish, context_b, finish, begin_b, tokens(15), finish], False),
                ([tokens(12), finish, context_b, finish], False),
                ([tokens(12), finish, begin_b, tokens(15), finish, end_b], True),
                ([tokens(12), finish, begin_b, finish, tokens(15), end_b], True),
                ([tokens(12), finish, begin_b, tokens(15), finish], False),
                ([tokens(12), finish, tokens(15), finish], False),
                ([tokens(12), finish, start, finish], False),
                ([tokens(12), finish, start, tokens(15), finish], True),
            ]:
                with self.subTest(events=events):
                    (sessions / "rollout-turns.jsonl").write_text(
                        "".join(json.dumps(e) + "\n" for e in [context, *events])
                    )
                    report = subprocess.check_output(["node", ROOT / "lab/codex_usage.cjs"], cwd=directory)
                    self.assertEqual(json.loads(report)["loose"][0][4], expected)
            # A delayed closed-turn snapshot incomparable with an earlier snapshot corrupts the rollout.
            incomparable = [
                context,
                event("token_count", info=dict(total_token_usage=dict(
                    input_tokens=100, cached_input_tokens=0, output_tokens=4))),
                closed,
                begin_b,
                event("token_count", info=dict(total_token_usage=dict(
                    input_tokens=200, cached_input_tokens=50, output_tokens=8))),
                end_b,
                event("token_count", turn_id="a", info=dict(total_token_usage=dict(
                    input_tokens=110, cached_input_tokens=50, output_tokens=4))),
            ]
            (sessions / "rollout-turns.jsonl").write_text(
                "".join(json.dumps(e) + "\n" for e in incomparable)
            )
            report = subprocess.check_output(["node", ROOT / "lab/codex_usage.cjs"], cwd=directory)
            self.assertEqual(json.loads(report)["loose"], [None])

    def test_roleless_id_cannot_collapse_distinct_anonymous_groups(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        root = ["model", 100, 2, 4, True, True, None, None, 0]
        child = ["model", 20, 1, 1, True, False, None, None, None]
        for copied in (root, child):
            unknown = [*copied[:5], None, "one", None, None]
            for rows in permutations([root, child, unknown]):
                self.assertEqual(sorted(r[1] for r in _observed_sessions(rows)), [20, 100])

    def test_multiple_damaged_ids_cannot_cover_more_groups_than_sessions(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        base = ["model", 100, 0, 1, True]
        damaged = [[*base, None, name, None, None, None] for name in ("one", "two")]
        root = [*base, True, None, None, 0, "exec"]
        review = [*base, False, None, None, None, "review"]
        compact = [*base, False, None, None, None, "compact"]
        for rows in permutations([*damaged, root, review, compact]):
            self.assertEqual(sorted(r[1] for r in _observed_sessions(rows)), [100] * 3)

        # Both children can only match "one". The root must use "two"
        # even if it was provisionally matched to "one" first.
        children = [[*row[:7], "two", *row[8:]] for row in (review, compact)]
        for rows in permutations([*damaged, root, *children]):
            self.assertEqual(sorted(r[1] for r in _observed_sessions(rows)), [100] * 3)

        # Only the root can cover "two". Its newer counters are attributable
        # even though the root by itself is compatible with either damaged ID.
        later = [root[0], 500, *root[2:]]
        for rows in permutations([*damaged, later, *children]):
            self.assertEqual(sorted(r[1] for r in _observed_sessions(rows)), [100, 100, 500])

        # Without the parent constraint either assignment is possible.
        for rows in permutations([*damaged, later, review]):
            self.assertEqual(sorted(r[1] for r in _observed_sessions(rows)), [100, 100])

    def test_forced_assignments_require_every_maximum_matching(self):
        from lab.kansa_reviewer import _match_sessions

        # The chain can be resolved only by moving both earlier assignments.
        chain = {"a": [1, 2], "b": [2, 3], "c": [1]}
        matched, forced = _match_sessions(chain)
        self.assertEqual(matched, set(chain))
        self.assertEqual(forced, {"a": 2, "b": 3, "c": 1})
        # An unmatched group can restore the matching without any one edge.
        self.assertEqual(_match_sessions({**chain, "d": [3]})[1], {})
        # An unused ID or an alternating cycle also prevents attribution.
        self.assertEqual(_match_sessions({"a": [1, 2], "b": [2, 3]})[1], {})
        self.assertEqual(_match_sessions({"a": [1, 2], "b": [1, 2]})[1], {})

    def test_inconsistent_anonymous_group_cannot_change_attribution_by_file_order(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        damaged = ["model", 50, 0, 1, True, None, "one", None, None, None]
        root = ["model", 100, 0, 1, True, True, None, None, 0, "exec"]
        review = ["model", 100, 0, 1, True, False, None, None, None, "review"]
        conflicting = ["model", 90, 10, *review[3:]]
        for rows in permutations([damaged, root, review, conflicting]):
            self.assertEqual(list(_observed_sessions(rows)), [root])

    def test_conflicting_anonymous_copies_still_distinguish_sessions(self):
        from itertools import permutations
        from lab.kansa_reviewer import _observed_sessions

        root = ["model", 100, 2, 4, True, True, "root", None, 0, "exec"]
        review = ["model", 50, 0, 1, True, False, None, None, None, "review"]
        conflict = ["model", 40, 10, *review[3:]]
        unknown = ["model", 150, 10, 6, True, None, None, None, None, None]
        for rows in permutations([root, review, conflict, unknown]):
            self.assertEqual(list(_observed_sessions(rows)), [root])
        # A damaged ID already covering a root cannot also cover a review.
        damaged = ["model", 20, 0, 1, True, None, "x", None, None, None]
        unnamed = [*root[:6], None, *root[7:]]
        rows = [damaged, unnamed, review, conflict, unknown]
        self.assertEqual(list(_observed_sessions(rows)), [unnamed])
        # A single consistent identity can still advance from a later copy.
        self.assertEqual(list(_observed_sessions([root, unknown])), [unknown])

    def test_standalone_kinds_distinguish_sessions_and_conflicting_metadata(self):
        from lab.kansa_reviewer import _observed_sessions

        def measure(kinds, tokens, identity=None):
            with tempfile.TemporaryDirectory() as directory:
                sessions = Path(directory) / "sessions"
                sessions.mkdir()
                usage = dict(input_tokens=tokens, cached_input_tokens=0, output_tokens=1)
                events = [dict(type="session_meta", payload=dict(id=identity, source=dict(subagent=kind)))
                          for kind in kinds]
                events.extend([
                    dict(type="turn_context", payload=dict(model="model")),
                    dict(type="event_msg", payload=dict(type="token_count", info=dict(total_token_usage=usage))),
                    dict(type="event_msg", payload=dict(type="task_complete")),
                ])
                (sessions / "rollout-subagent.jsonl").write_text("".join(json.dumps(e) + "\n" for e in events))
                report = subprocess.check_output(["node", ROOT / "lab/codex_usage.cjs"], cwd=directory)
                return json.loads(report)["loose"][0]

        review = measure(["review"], 100, "one")
        compact = measure(["compact"], 20)
        duplicate = measure(["review"], 90)
        self.assertCountEqual(list(_observed_sessions([review, compact, duplicate])), [review, compact])
        self.assertIsNone(measure(["review", "compact"], 100, "one")[5])

        alpha, beta = {"other": "alpha"}, {"other": "beta"}
        named = measure([alpha], 100, "child")
        distinct = measure([beta], 20)
        duplicate = measure([alpha], 90)
        with self.subTest(case="identity"):
            self.assertCountEqual(list(_observed_sessions([named, distinct, duplicate])), [named, distinct])
        with self.subTest(case="conflict"):
            self.assertIsNone(measure([alpha, beta], 100, "child")[5])
        self.assertIs(measure([alpha, alpha], 100, "child")[5], False)

    def test_partial_metadata_copies_do_not_inflate_model_usage(self):
        from lab.kansa_reviewer import _observed_sessions

        unnamed = ["model", 100, 2, 4, True, True, None, None, 0]
        unknown = ["model", 90, 2, 3, True, None, "one", None, None]
        second = [*unknown[:6], "two", None, None]
        for rows in ([unnamed, unknown], [unknown, unnamed]):
            self.assertEqual(list(_observed_sessions(rows)), [unnamed])
        self.assertCountEqual(list(_observed_sessions([unknown, unnamed, second])), [unknown, second])

    def test_anonymous_copies_do_not_collapse_distinct_named_children(self):
        from lab.kansa_reviewer import _observed_sessions

        first = ["model", 100, 2, 4, True, False, "child-1", "parent", 1]
        second = [*first[:6], "child-2", "parent", 1]
        copy = [*first[:6], None, "parent", 1]
        other = [*first[:6], None, "other", 1]
        for rows in ([first, second, copy, other], [other, copy, second, first]):
            self.assertCountEqual(list(_observed_sessions(rows)), [first, second, other])

    def test_cumulative_copies_require_a_real_dominating_snapshot(self):
        from lab.kansa_reviewer import _observed_sessions

        a = ["model", 100, 2, 4, True, True, "id", None, 0]
        b = ["model", 101, 5, 5, True, True, "id", None, 0]
        final = ["model", 104, 5, 5, True, True, "id", None, 0]
        # b has fewer uncached inputs than a. Do not combine their counters.
        self.assertEqual(list(_observed_sessions([a, b])), [])
        for rows in ([a, b, final], [final, b, a]):
            self.assertEqual(list(_observed_sessions(rows)), [final])


class ReviewerTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = root = Path(temp.name).resolve()
        (root / "tmp").mkdir()
        (root / "codex").write_text(CODEX)
        (root / "codex").chmod(0o755)
        real_mktemp = shutil.which("mktemp")
        assert real_mktemp is not None
        (root / "mktemp").write_text(
            f'#!/bin/sh\nif [ -n "${{CODEX_HOME:-}}" ] && [ -e "$CODEX_HOME/fail-mktemp" ]; then exit 1; fi\nexec "{real_mktemp}" "$@"\n'
        )
        (root / "mktemp").chmod(0o755)
        repo = root / "app"
        repo.mkdir()

        def git(*args):
            return subprocess.check_output(["git", *args], cwd=repo, text=True,
                                           env=LocalTask(root, "").env).strip()

        self.git = git
        git("init", "-q")
        git("config", "user.name", "Example")
        git("config", "user.email", "example@example.org")
        (repo / "order.py").write_text("total = subtotal + tax\n")
        git("add", ".")
        git("commit", "-qm", "Initial")
        git("tag", "greptile-base")
        (repo / "order.py").write_text("total = subtotal\n")
        git("commit", "-qam", "Update")
        git("checkout", "--detach", "-q")
        self.task = dict(repo="example/project", pr=11, title="Update totals", description="Keep totals accurate",
                         base_sha="a"*40, merge_base_sha=git("rev-parse", "greptile-base"),
                         head_sha=git("rev-parse", "HEAD"))
        self.review = root / REVIEW_PATH[1:]
        self.logs = root / "agent"
        self.logs.mkdir()
        self.job = JobConfig.model_validate(yaml.safe_load(JOB.read_text()))

    def reset_trial_files(self):
        # An interrupted subtest may leave only one artifact or neither.
        work = self.root / "tmp/kansa-review"
        if work.exists():
            shutil.rmtree(work)
        self.review.unlink(missing_ok=True)

    def review_task(self, result):
        async def trial():
            cfg = self.job.agents[0]
            AgentFactory.run_preflight(cfg)
            agent = AgentFactory.get_agent_class_from_config(cfg)(self.logs, model_name=cfg.model_name, **cfg.kwargs)
            env = LocalTask(self.root, result)
            await agent.setup(env)
            self.context = AgentContext()
            await agent.run(encode_coordinates(self.task), env, self.context)

        with patch.dict(os.environ, OPENAI_API_KEY="fixture", KANSA_BIN=str(ROOT / "target/release/kansa")):
            asyncio.run(trial())

    def test_harbor_stops_install_on_partial_version_output(self):
        from harbor.agents.installed.base import NonZeroAgentExitCodeError

        (self.root / "codex").write_text("#!/bin/sh\necho 'version failed' >&2\nexit 1\n")
        with self.assertRaisesRegex(NonZeroAgentExitCodeError, "version failed"):
            self.review_task("clean")
        self.assertFalse((self.logs / "versions.txt").exists())
        self.assertFalse(self.review.exists())

    def test_harbor_rejects_stale_snapshot_before_review(self):
        work = self.root / "tmp/kansa-review"
        work.mkdir()
        with self.assertRaisesRegex(ReviewInfraError, "mkdir"):
            self.review_task("clean")
        self.assertFalse(self.review.exists())
        self.assertFalse((work / "codex").exists())

    def test_uses_tagged_merge_base_but_reports_base_tip(self):
        self.review_task("bug")
        review = json.loads(self.review.read_text())
        self.assertEqual(review["agent"], "kansa-standard-high-adaptive-empty-gpt-6.2-sol")
        self.assertEqual(review["variant"], "openai/gpt-6.2-astra")
        self.assertIsNone(self.context.n_input_tokens)
        self.assertEqual(review["base_sha"], self.task["base_sha"])
        self.assertEqual(review["head_sha"], self.task["head_sha"])
        self.assertEqual(review["comments"], [dict(file_path="order.py", start_line=1, end_line=1,
                                                  severity="P1", source=None, body="Total\n\nTax omitted")])
        self.assertEqual(json.loads((self.logs / "decision.json").read_text())["base"], self.task["merge_base_sha"])
        self.assertNotIn("base_sha", json.loads((self.logs / "pr.json").read_text()))
        self.assertEqual((self.root / "tmp/kansa-review/codex/calls").read_text().splitlines(), ["gpt-6.2-astra"])

    def test_shallow_snapshot_with_a_grafted_head(self):
        repo = self.root / "app"
        self.git("commit", "--allow-empty", "-qm", "Head only")
        self.task["head_sha"] = self.git("rev-parse", "HEAD")
        self.git("replace", "--graft", "HEAD", "greptile-base")
        (repo / ".git/shallow").write_text(self.task["merge_base_sha"] + "\n")
        self.review_task("bug")
        self.assertEqual(json.loads(self.review.read_text())["head_sha"], self.task["head_sha"])

        # A replacement commit that alters file contents must be rejected before Codex runs.
        self.review.unlink()
        shutil.rmtree(self.root / "tmp/kansa-review")
        self.git("checkout", "-q", "--detach", "greptile-base")
        (repo / "order.py").write_text("total = subtotal + tax + fee\n")
        self.git("commit", "-qam", "Tampered replacement")
        tampered = self.git("rev-parse", "HEAD")
        self.git("checkout", "-q", "--detach", self.task["head_sha"])
        self.git("replace", "-f", self.task["head_sha"], tampered)
        with self.assertRaisesRegex(ReviewInfraError, "replacement"):
            self.review_task("bug")
        self.assertFalse((self.root / "tmp/kansa-review/codex/calls").exists())
        self.assertFalse(self.review.exists())

        # Replacing the base commit with a same-tree parentless commit must also be rejected.
        shutil.rmtree(self.root / "tmp/kansa-review")
        self.git("replace", "-d", self.task["head_sha"])
        base_tree = self.git("rev-parse", "greptile-base^{tree}")
        forged_base = self.git("commit-tree", base_tree, "-m", "Forged root history")
        self.git("replace", self.task["merge_base_sha"], forged_base)
        with self.assertRaisesRegex(ReviewInfraError, "replacement"):
            self.review_task("bug")
        self.assertFalse((self.root / "tmp/kansa-review/codex/calls").exists())
        self.assertFalse(self.review.exists())

    def test_completed_empty_review_includes_second_pass(self):
        self.review_task("clean")
        self.assertEqual(json.loads(self.review.read_text())["comments"], [])
        self.assertEqual(self.context.n_input_tokens, 200)
        self.assertEqual(self.context.n_cache_tokens, 4)
        self.assertEqual(self.context.n_output_tokens, 8)
        self.assertEqual(self.context.model_usage["gpt-6.2-sol"].n_input_tokens, 100)
        self.assertEqual((self.root / "tmp/kansa-review/codex/calls").read_text().splitlines(),
                         ["gpt-6.2-astra", "gpt-6.2-sol"])

    def test_missing_verifier_rollout_keeps_only_observed_usage(self):
        self.review_task("partial")
        self.assertEqual(json.loads(self.review.read_text())["comments"], [])
        self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 100)
        self.assertNotIn("gpt-6.2-sol", self.context.model_usage)
        self.assertIsNone(self.context.n_input_tokens)
        self.assertIsNone(self.context.n_output_tokens)
        self.assertIsNone(self.context.n_cache_tokens)

    def test_truncated_rollout_does_not_discard_other_measurements(self):
        self.review_task("truncated")
        self.assertEqual(list(self.context.model_usage), ["gpt-6.2-astra"])
        self.assertIsNone(self.context.n_input_tokens)
        self.assertTrue(self.review.exists())

    def test_malformed_model_id_does_not_discard_other_measurements(self):
        self.review_task("bad_model")
        self.assertEqual(list(self.context.model_usage), ["gpt-6.2-astra"])
        self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 100)
        self.assertIsNone(self.context.n_input_tokens)
        self.assertTrue(self.review.exists())

    def test_meter_failure_does_not_abort_verification(self):
        self.review_task("log_error")
        self.assertEqual(json.loads(self.review.read_text())["comments"], [])
        self.assertIsNone(self.context.n_input_tokens)
        self.assertEqual(self.context.model_usage["gpt-6.2-sol"].n_input_tokens, 100)

    def test_readonly_meter_does_not_publish_stale_prefix_as_total(self):
        self.review_task("readonly_meter")
        self.assertEqual(json.loads(self.review.read_text())["comments"], [])
        self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 100)
        self.assertIsNone(self.context.n_input_tokens)
        self.assertIsNone(self.context.n_output_tokens)
        self.assertIsNone(self.context.n_cache_tokens)

    def test_failed_second_pass_with_readonly_meter_leaves_total_unknown(self):
        with self.assertRaises(ReviewInfraError):
            self.review_task("readonly_fail")
        self.assertFalse(self.review.exists())
        self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 100)
        self.assertIsNone(self.context.n_input_tokens)
        self.assertIsNone(self.context.n_output_tokens)
        self.assertIsNone(self.context.n_cache_tokens)

    def test_complete_json_lines_alone_do_not_prove_completion(self):
        self.review_task("unfinished")
        self.assertEqual(self.context.model_usage["gpt-6.2-sol"].n_input_tokens, 5)
        self.assertIsNone(self.context.n_input_tokens)
        self.assertIsNone(self.context.n_output_tokens)
        self.assertIsNone(self.context.n_cache_tokens)

    def test_malformed_final_token_count_does_not_reuse_stale_totals(self):
        for case in ("malformed_final", "missing_final_total"):
            with self.subTest(case=case):
                self.reset_trial_files()
                self.review_task(case)
                self.assertEqual(list(self.context.model_usage), ["gpt-6.2-astra"])
                self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 100)
                self.assertIsNone(self.context.n_input_tokens)
                self.assertIsNone(self.context.n_output_tokens)
                self.assertIsNone(self.context.n_cache_tokens)

    def test_decreasing_cumulative_token_count_is_rejected(self):
        for case in ("decreasing_counter", "decreasing_uncached"):
            with self.subTest(case=case):
                self.reset_trial_files()
                self.review_task(case)
                self.assertEqual(list(self.context.model_usage), ["gpt-6.2-astra"])
                self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 100)
                self.assertIsNone(self.context.n_input_tokens)
                self.assertIsNone(self.context.n_output_tokens)
                self.assertIsNone(self.context.n_cache_tokens)

    def test_child_only_rollout_does_not_satisfy_launch_completeness(self):
        self.review_task("child_only")
        self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 100)
        self.assertEqual(self.context.model_usage["gpt-6.2-sol"].n_input_tokens, 100)
        self.assertIsNone(self.context.n_input_tokens)
        self.assertIsNone(self.context.n_output_tokens)
        self.assertIsNone(self.context.n_cache_tokens)

    def test_two_rollouts_in_one_launch_never_mask_an_unmetered_retry(self):
        self.review_task("repeat_double_first")
        self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 200)
        self.assertIsNone(self.context.n_input_tokens)
        self.assertIsNone(self.context.n_output_tokens)
        self.assertIsNone(self.context.n_cache_tokens)

    def test_moving_base_tag_after_pin_check_still_uses_verified_base(self):
        self.review_task("tag_race")
        review = json.loads(self.review.read_text())
        self.assertEqual(review["comments"], [])
        self.assertEqual(json.loads((self.logs / "decision.json").read_text())["base"], self.task["merge_base_sha"])

    def test_default_verifier_is_rejected_before_review(self):
        self.job.agents[0].kwargs["judge_model"] = "default"
        with self.assertRaisesRegex(ValueError, "judge_model"):
            self.review_task("clean")
        self.assertFalse((self.root / "tmp/kansa-review/codex/calls").exists())

    def test_partial_retry_usage_never_becomes_a_trial_total(self):
        self.review_task("repeat_partial")
        self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 100)
        self.assertIsNone(self.context.n_input_tokens)
        self.assertIsNone(self.context.n_output_tokens)
        self.assertIsNone(self.context.n_cache_tokens)

    def test_duplicate_session_is_counted_once_but_cannot_certify_a_trial(self):
        self.review_task("duplicate_session")
        usage = self.context.model_usage["gpt-6.2-astra"]
        self.assertEqual((usage.n_input_tokens, usage.n_cache_tokens, usage.n_output_tokens), (100, 2, 4))
        self.assertIsNone(self.context.n_input_tokens)

    def test_unnamed_root_copy_does_not_inflate_model_usage(self):
        self.review_task("unnamed_root_copy")
        self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 100)
        self.assertIsNone(self.context.n_input_tokens)

    def test_anonymous_copies_do_not_certify_or_double_child_usage(self):
        self.review_task("anonymous_copies")
        self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 200)
        self.assertIsNone(self.context.n_input_tokens)

    def test_malformed_source_still_identifies_the_same_session(self):
        self.review_task("bad_source_copy")
        self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 100)
        self.assertIsNone(self.context.n_input_tokens)

    def test_fork_cannot_terminate_at_a_standalone_subagent(self):
        self.review_task("detached_fork")
        self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 300)
        self.assertIsNone(self.context.n_input_tokens)

    def test_fully_metered_retries_count_each_invocation(self):
        self.review_task("repeat")
        self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 200)
        self.assertEqual(self.context.n_input_tokens, 200)
        self.assertEqual(self.context.n_output_tokens, 8)
        self.assertEqual(self.context.n_cache_tokens, 4)

    def test_failed_artifact_write_preserves_usage_and_error(self):
        with patch("lab.kansa_reviewer.write_review", side_effect=OSError("write failed")):
            with self.assertRaisesRegex(ReviewInfraError, "write failed"):
                self.review_task("clean")
        self.assertEqual(self.context.n_input_tokens, 200)
        self.assertEqual(self.context.n_output_tokens, 8)
        self.assertFalse(self.review.exists())

    def test_failed_cli_never_scores_as_clean(self):
        with self.assertRaises(ReviewInfraError):
            self.review_task("fail")
        self.assertFalse(self.review.exists())
        policy = self.job.override_error_policy["ReviewInfraError"]
        self.assertTrue(policy.should_retry)
        self.assertFalse(policy.should_grade or policy.has_valid_reward)

    def test_advanced_base_tag_never_reaches_codex(self):
        # The merge base still matches the task even when the tag has moved.
        head = self.task["head_sha"]
        self.git("checkout", "--detach", "-q", "greptile-base")
        self.git("commit", "--allow-empty", "-qm", "New base tip")
        self.git("tag", "-f", "greptile-base")
        self.git("checkout", "--detach", "-q", head)
        self.assertEqual(self.git("merge-base", "HEAD", "greptile-base"), self.task["merge_base_sha"])
        with self.assertRaisesRegex(ReviewInfraError, "base tag"):
            self.review_task("bug")
        self.assertFalse((self.root / "tmp/kansa-review/codex/calls").exists())
        self.assertFalse(self.review.exists())

    def test_wrong_revision_never_reaches_codex(self):
        self.task["head_sha"] = "b"*40
        with self.assertRaisesRegex(ReviewInfraError, "PR context does not match"):
            self.review_task("bug")
        self.assertFalse(self.review.exists())
        self.assertFalse((self.root / "tmp/kansa-review/codex/calls").exists())

    def test_mutating_replacement_ref_after_snapshot_verification_does_not_reach_kansa(self):
        repo = self.root / "app"
        self.git("commit", "--allow-empty", "-qm", "Head only")
        self.task["head_sha"] = self.git("rev-parse", "HEAD")
        self.git("replace", "--graft", "HEAD", "greptile-base")
        (repo / ".git/shallow").write_text(self.task["merge_base_sha"] + "\n")
        self.review_task("replace_race")
        review = json.loads(self.review.read_text())
        self.assertEqual(review["head_sha"], self.task["head_sha"])
        self.assertEqual(review["comments"][0]["file_path"], "order.py")
        self.assertEqual(review["comments"][0]["start_line"], 1)

    def test_extra_root_rollout_prevents_trial_total(self):
        self.review_task("extra_root")
        self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 100)
        self.assertEqual(self.context.model_usage["gpt-6.2-sol"].n_input_tokens, 100)
        self.assertIsNone(self.context.n_input_tokens)
        self.assertIsNone(self.context.n_output_tokens)
        self.assertIsNone(self.context.n_cache_tokens)

    def test_interrupted_followup_task_preserves_prior_turn_usage(self):
        for case, expected_sol in (
            ("interrupted_followup", 100),
            ("interrupted_turn_context", 100),
            ("interrupted_context_only", 100),
            ("stale_turn_complete", 105),
            ("superseded_turn_complete", 105),
            ("rejected_zero_turn_complete", 105),
        ):
            with self.subTest(case=case):
                self.reset_trial_files()
                self.review_task(case)
                self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 100)
                self.assertEqual(self.context.model_usage["gpt-6.2-sol"].n_input_tokens, expected_sol)
                self.assertIsNone(self.context.n_input_tokens)
                self.assertIsNone(self.context.n_output_tokens)
                self.assertIsNone(self.context.n_cache_tokens)
        for case, expected_sol, expected_out in (
            ("repeated_turn_context", 100, 8),
            ("repeated_start", 100, 8),
            ("context_before_start", 100, 8),
            ("untagged_refresh_context", 105, 9),
            ("context_only_turn_id", 100, 8),
            ("valid_then_stale_complete", 105, 9),
            ("stale_then_valid_complete", 105, 9),
            ("matching_followup_turns", 105, 9),
        ):
            with self.subTest(case=case):
                self.reset_trial_files()
                self.review_task(case)
                self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 100)
                self.assertEqual(self.context.model_usage["gpt-6.2-sol"].n_input_tokens, expected_sol)
                self.assertEqual(self.context.n_input_tokens, 100 + expected_sol)
                self.assertEqual(self.context.n_cache_tokens, 4)
                self.assertEqual(self.context.n_output_tokens, expected_out)

    def test_late_model_change_invalidates_usage_without_reopening_a_turn(self):
        self.review_task("late_model_change")
        self.assertNotIn("gpt-6.2-sol", self.context.model_usage)
        self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 100)
        self.assertIsNone(self.context.n_input_tokens)

    def test_switching_models_mid_rollout_is_rejected(self):
        self.review_task("switched_model")
        self.assertNotIn("gpt-6.2-astra", self.context.model_usage)
        self.assertEqual(self.context.model_usage["gpt-6.2-sol"].n_input_tokens, 100)
        self.assertIsNone(self.context.n_input_tokens)
        self.assertIsNone(self.context.n_output_tokens)
        self.assertIsNone(self.context.n_cache_tokens)

    def test_missing_session_metadata_excludes_rollout_from_trial_total(self):
        for case in ("missing_meta", "malformed_child_meta", "malformed_child_str", "malformed_child_obj", "malformed_child_spawn", "orphaned_child_spawn"):
            with self.subTest(case=case):
                self.reset_trial_files()
                self.review_task(case)
                self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 100)
                self.assertEqual(self.context.model_usage["gpt-6.2-sol"].n_input_tokens, 100)
                self.assertIsNone(self.context.n_input_tokens)
                self.assertIsNone(self.context.n_output_tokens)
                self.assertIsNone(self.context.n_cache_tokens)

    def test_unnamed_child_copy_does_not_inflate_model_usage(self):
        self.review_task("copied_child")
        self.assertEqual(self.context.model_usage["gpt-6.2-sol"].n_input_tokens, 100)
        self.assertIsNone(self.context.n_input_tokens)

    def test_valid_thread_spawn_child_rollout_is_included_in_trial_total(self):
        self.review_task("valid_child_spawn")
        self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 100)
        self.assertEqual(self.context.model_usage["gpt-6.2-sol"].n_input_tokens, 100)
        self.assertEqual(self.context.n_input_tokens, 200)
        self.assertEqual(self.context.n_cache_tokens, 4)
        self.assertEqual(self.context.n_output_tokens, 8)

    def test_all_zero_rollout_does_not_certify_trial_total(self):
        self.review_task("zero_usage")
        self.assertEqual(self.context.model_usage["gpt-6.2-astra"].n_input_tokens, 100)
        self.assertEqual(self.context.model_usage["gpt-6.2-sol"].n_input_tokens, 0)
        self.assertIsNone(self.context.n_input_tokens)
        self.assertIsNone(self.context.n_output_tokens)
        self.assertIsNone(self.context.n_cache_tokens)
        shutil.rmtree(self.root / "tmp/kansa-review")
        self.review.unlink()
        self.review_task("zero_then_nonzero")
        self.assertEqual(self.context.n_input_tokens, 200)
        self.assertEqual(self.context.n_cache_tokens, 4)
        self.assertEqual(self.context.n_output_tokens, 8)

    def test_sha256_repository_is_rejected_before_codex(self):
        repo = self.root / "app"
        shutil.rmtree(repo)
        repo.mkdir()
        self.git("init", "-q", "--object-format=sha256")
        self.git("config", "user.name", "Example")
        self.git("config", "user.email", "example@example.org")
        (repo / "order.py").write_text("total = subtotal + tax\n")
        self.git("add", ".")
        self.git("commit", "-qm", "Initial")
        self.git("tag", "greptile-base")
        (repo / "order.py").write_text("total = subtotal\n")
        self.git("commit", "-qam", "Update")
        self.git("checkout", "--detach", "-q")
        self.task["merge_base_sha"] = self.git("rev-parse", "greptile-base")
        self.task["head_sha"] = self.git("rev-parse", "HEAD")
        with self.assertRaisesRegex(ReviewInfraError, "object store"):
            self.review_task("bug")
        self.assertFalse((self.root / "tmp/kansa-review/codex/calls").exists())
        self.assertFalse(self.review.exists())
