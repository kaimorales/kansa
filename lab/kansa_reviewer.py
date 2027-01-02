"""Run Kansa Standard inside an unmodified Validation Bench v0.1 task."""

import base64
import json
import os
import re
import shlex
import time
from collections import Counter
from pathlib import Path
from typing import Literal

from harbor.agents.capabilities import AgentCapabilities
from harbor.agents.installed.base import BaseInstalledAgent
from harbor.agents.options import InstalledAgentOptions
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext, ModelUsage
from harbor.models.trial.result import AgentInfo
from pydantic import field_validator
from validation_bench.agents import write_review
from validation_bench.output import BASE_TAG, REPO_DIR, ReviewInfraError, normalize, task_coordinates

from lab.validation import unique_fields, validated_comments

BINARY = "/installed-agent/kansa"
WORK = "/tmp/kansa-review"
LAUNCH_LINE = re.compile(
    r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z\s+"
    r"(?:INFO (?:running primary review repo=\"[^\"]*\" pr=\d+ sha=[0-9a-f]+ model=(\S+)|"
    r"checking proposals against the source candidates=\d+ model=(\S+))|"
    r"WARN codex flagged possible cybersecurity risk; retrying with neutral framing model=(\S+) attempt=\d+)\s*$"
)


def kansa_launches(stderr: str) -> Counter[str]:
    counts: Counter[str] = Counter()
    for line in stderr.splitlines():
        match = LAUNCH_LINE.match(line)
        if match:
            counts[next(group for group in match.groups() if group is not None)] += 1
    return counts


def parse_commit(raw: bytes) -> tuple[list[tuple[bytes, bytes]], bytes]:
    header_bytes, sep, body = raw.partition(b"\n\n")
    if not sep:
        raise ValueError("Invalid Git commit object")
    headers: list[tuple[bytes, bytes]] = []
    for line in header_bytes.split(b"\n"):
        if line.startswith(b" "):
            if not headers:
                raise ValueError("Invalid Git commit header")
            key, text = headers[-1]
            headers[-1] = (key, text + b"\n" + line)
        else:
            key, space, _ = line.partition(b" ")
            if not space or not key:
                raise ValueError("Invalid Git commit header")
            headers.append((key, line))
    return headers, body


def verify_head_graft(orig_raw: bytes, repl_raw: bytes, merge_base_sha: str) -> None:
    orig_headers, orig_body = parse_commit(orig_raw)
    repl_headers, repl_body = parse_commit(repl_raw)
    expected_parent = f"parent {merge_base_sha}".encode()
    repl_parents = [text for key, text in repl_headers if key == b"parent"]
    orig_meta = [(k, t) for k, t in orig_headers if k not in (b"parent", b"gpgsig", b"gpgsig-sha256")]
    repl_meta = [(k, t) for k, t in repl_headers if k != b"parent"]
    if repl_parents != [expected_parent] or orig_meta != repl_meta or orig_body != repl_body:
        raise ValueError("Git replacement ref alters snapshot contents or history")


class KansaOptions(InstalledAgentOptions):
    reasoning_effort: Literal["low", "medium", "high", "xhigh"] = "high"
    adaptive_effort: bool = True
    judge_model: str | None = None
    disable_web_search: Literal[True] = True

    @field_validator("judge_model")
    @classmethod
    def explicit_verifier(cls, value: str | None) -> str | None:
        if value is not None and (value.strip() in ("", "default") or any(c.isspace() for c in value)):
            raise ValueError("Specify an explicit judge_model or omit it for a single pass")
        return value


def _augment(candidates, owners, starts, excluded=()) -> bool:
    """Find one more group an ID, reassigning other groups if needed."""
    queue = list(starts)
    via = dict.fromkeys(queue)
    for group in queue:
        for key in candidates[group]:
            if (group, key) in excluded:
                continue
            if key not in owners:
                while True:
                    owners[key] = group
                    if via[group] is None:
                        return True
                    group, key = via[group]
            other = owners[key]
            if other not in via:
                via[other] = (group, key)
                queue.append(other)
    return False


def _ancestors(parent, parents):
    pending = [parent] if parent is not None else []
    seen = set()
    while pending:
        ancestor = pending.pop()
        if ancestor not in seen:
            seen.add(ancestor)
            pending.extend(parents.get(ancestor, ()))
    return seen


def _session_role(group):
    """Match parent identity and subagent kind across models."""
    root, parent = group[1:3]
    # A fork and a thread spawn can describe the same edge with or
    # without a depth. Preserve specific subagent labels even on forks.
    kind = group[4] if len(group) > 4 else None
    return root, parent, None if kind in ("exec", "thread_spawn") else kind


def _single_parent_children(parents):
    children = {}
    for child, ids in parents.items():
        if len(ids) == 1:
            children.setdefault(next(iter(ids)), []).append(child)
    return children


def _contradictory_parents(parents):
    """Find recorded parent sets that contradict unambiguous fork distances."""
    multiple = {child for child, ids in parents.items() if len(ids) > 1}
    if not multiple:
        return set()

    # Start a separate tree at each missing, root or ambiguous parent.
    # Single-parent cycles have no root and cannot supply a relative depth.
    children = _single_parent_children(parents)
    pending = [name for name in children if len(parents.get(name, ())) != 1]
    offsets = {name: (name, 0) for name in pending}
    for name in pending:
        root, level = offsets[name]
        for child in children.get(name, ()):
            offsets[child] = root, level + 1
            pending.append(child)

    # Parents in the same tree must be peers. Comparing only recorded
    # paths keeps a proposed link from invalidating its own constraints.
    rejected = set()
    for child in multiple:
        peers = {}
        for parent in parents[child]:
            root, level = offsets.get(parent, (parent, 0))
            if root == child or peers.setdefault(root, level) != level:
                rejected.add(child)
                break
    return rejected


def _assignment_conflict(owners, parents, depths):
    """Find a set of inferred links that cannot all be true together."""
    if parents is None:
        return []
    links = {key: set(ids) for key, ids in parents.items()}
    inferred = []
    roles = {}
    for key, group in owners.items():
        identity, parent = key[0], group[2]
        # Recorded roles were checked before matching. All models must
        # agree on any newly inferred role, even when depths are unknown.
        if identity not in parents:
            previous, other = roles.setdefault(identity, (group, key))
            if _session_role(previous) != _session_role(group):
                return [(previous, other), (group, key)]
        if parent is None or parent in links.get(identity, ()):
            continue
        inferred.append((group, key))
        path = _ancestors(parent, links)
        if identity in path:
            return [(g, k) for g, k in inferred if k[0] in path and identity in _ancestors(g[2], links)]
        links.setdefault(identity, set()).add(parent)
    if depths is None:
        return []

    # An ID has one depth across models. A fixed role constrains it even
    # when the parent edge is already known, or the role is a root.
    # Track a proposed depth (ID) separately from its edge (child, parent)
    # so a shared depth cannot cancel a different constraint on one path.
    proposals = {(k[0], g[2]): (g, k) for g, k in inferred}
    levels = {name: (next(iter(ds)), ()) for name, ds in depths.items() if len(ds) == 1}
    for key, group in owners.items():
        identity, depth = key[0], group[3]
        if depth is None or depth in depths.get(identity, ()):
            continue
        if identity in levels:
            known, other = levels[identity]
            if depth != known:
                return [(group, key), *(proposals[c] for c in other)]
        else:
            proposals[identity] = group, key
            levels[identity] = depth, (identity,)
    if not proposals:
        return []

    # A known parent fixes its children's depths just as a known child
    # fixes its parent's. Only challenge links introduced by this matching.
    rejected = _contradictory_parents(parents)
    adjacent = {}
    for child in sorted(links):
        for parent in sorted(links[child]):
            if child in rejected and parent in parents[child]:
                continue
            edge = (child, parent) if (child, parent) in proposals else None
            adjacent.setdefault(child, []).append((parent, -1, edge))
            adjacent.setdefault(parent, []).append((child, 1, edge))
    # Start with fixed levels, then check relative distances in each
    # unanchored component. A shift by the node count keeps them nonnegative.
    pending = sorted(levels)
    remaining = iter(sorted(adjacent))
    while True:
        if not pending:
            seed = next((n for n in remaining if n not in levels), None)
            if seed is None:
                return []
            levels[seed] = len(adjacent), ()
            pending.append(seed)
        name = pending.pop()
        depth, reason = levels[name]
        for neighbor, delta, edge in adjacent.get(name, ()):
            path = (*reason, edge) if edge else reason
            level = depth + delta
            # Propagate even impossible recorded depths. Dropping one
            # would let it be seeded again as an unanchored component.
            if path and min(depth, level) < 0:
                return list(dict.fromkeys(proposals[c] for c in path))
            if neighbor in levels:
                known, other = levels[neighbor]
                if level == known:
                    continue
                # A shared prefix cannot cause the two paths to differ.
                conflict = set(path) ^ set(other)
            else:
                levels[neighbor] = level, path
                pending.append(neighbor)
                continue
            if conflict:
                return list(dict.fromkeys(proposals[c] for c in conflict))


def _overlaps(candidates, parents, find_conflict, excluded=(), target=None):
    """Find a maximum acyclic matching, favoring earlier groups on ties."""
    # If every possible parent is also a candidate ID, assigning every
    # ID would necessarily close a cycle. Reserve at least one root.
    limit = len(candidates)
    if parents is not None:
        keys = {key for options in candidates.values() for key in options}
        ids = {key[0] for key in keys}
        # A pre-existing cycle can cover every ID without inferring any
        # new edge. Its copies still refer to the same named sessions.
        if keys and all(group[2] in ids for group in candidates) and not any(
            group[2] in parents.get(key[0], ())
            for group, options in candidates.items() for key in options
        ):
            limit = min(limit, len(keys) - 1)
    if target is not None and target > limit:
        return {}
    best = {}
    pending = [frozenset(excluded)]
    seen = set()
    while pending:
        blocked = pending.pop()
        if blocked in seen:
            continue
        # Bound work on badly damaged rollouts. An incomplete search is
        # never evidence that an assignment is forced.
        if len(seen) >= 512:
            return None
        seen.add(blocked)
        owners = {}
        for group in candidates:
            if len(owners) >= limit:
                break
            _augment(candidates, owners, [group], blocked)
        # This unconstrained matching is an upper bound for every branch
        # below it, including the preference for earlier groups.
        if target is not None and len(owners) < target:
            continue
        if len(owners) < len(best):
            continue
        if len(owners) == len(best):
            current, previous = set(owners.values()), set(best.values())
            changed = current ^ previous
            first = next((g for g in candidates if g in changed), None)
            if first not in current:
                continue
        conflict = find_conflict(owners)
        if not conflict:
            if target is not None:
                return owners
            best = owners
        else:
            # Every valid alternative omits at least one edge of this
            # conflict. A greedy deletion can eliminate the only valid swap.
            pending.extend(blocked | {edge} for edge in conflict)
    return best


def _match_component(candidates: dict, parents, find_conflict) -> tuple[set, dict]:
    """Prefer stronger overlap evidence, but update only uniquely assigned IDs."""
    owners = _overlaps(candidates, parents, find_conflict)
    if owners is None:
        # On ambiguity keep named measurements and unquestionably distinct
        # anonymous groups, without crediting possible copies twice.
        return {group for group, keys in candidates.items() if keys}, {}
    matched = set(owners.values())
    unmatched = candidates.keys() - matched
    forced = {}
    for key, group in owners.items():
        alternative = owners.copy()
        del alternative[key]
        excluded = [(group, key)]
        if _augment(candidates, alternative, [group, *unmatched], excluded):
            if not find_conflict(alternative):
                continue
            # The first replacement was invalid. Search for another of
            # the same size before attributing this update to a single ID.
            other = _overlaps(candidates, parents, find_conflict, excluded, len(owners))
            if other is None or len(other) >= len(owners):
                continue
        forced[group] = key
    return matched, forced


def _match_sessions(
    candidates: dict, parents=None, depths=None, recorded=None,
    snapshots=None, measured=None, updated=(),
) -> tuple[set, dict]:
    key_has_compatible = set()
    group_has_compatible = set()
    if snapshots is not None and measured is not None:
        for group, options in candidates.items():
            for slot in options:
                key = slot[:2]
                if _cumulative_snapshot([*snapshots[key], measured[group]]) is not None:
                    key_has_compatible.add(key)
                    group_has_compatible.add(group)

    def find_conflict(owners):
        if snapshots is not None and measured is not None:
            by_key = {}
            for slot, group in owners.items():
                by_key.setdefault(slot[:2], []).append((group, slot))
            for key, assigned in by_key.items():
                if (
                    len(assigned) <= 1
                    and key not in updated
                    and key not in key_has_compatible
                    and assigned[0][0] not in group_has_compatible
                ):
                    continue
                if _cumulative_snapshot([*snapshots[key], *(measured[g] for g, _ in assigned)]) is None:
                    for i, first in enumerate(assigned):
                        for second in assigned[i + 1:]:
                            if _cumulative_snapshot([*snapshots[key], measured[first[0]], measured[second[0]]]) is None:
                                return [first, second]
                    return assigned
        # Exact copies occupy a slot but introduce no new constraints.
        # In particular, a fork depth derived from its parent is not an
        # independent declaration about an ID with conflicting records.
        if recorded:
            owners = {key: group for key, group in owners.items()
                      if key[0] not in recorded.get(group, ())}
        return _assignment_conflict(owners, parents, depths)

    if parents is None:
        return _match_component(candidates, parents, find_conflict)

    # Resolve disconnected families separately. A badly damaged family
    # cannot consume the search budget for a different model's clean copy.
    links = {}
    def connect(a, b):
        links.setdefault(a, set()).add(b)
        links.setdefault(b, set()).add(a)

    for child, ancestors in parents.items():
        for parent in ancestors:
            connect(child, parent)
    for group, keys in candidates.items():
        for key in keys:
            connect(group, key[0])
        if group[2] is not None:
            connect(group, group[2])
    families = {}
    components = {}
    for group, keys in candidates.items():
        if keys:
            if group not in families:
                families.update(dict.fromkeys(_ancestors(group, links), group))
            components.setdefault(families[group], {})[group] = keys
    matched, forced = set(), {}
    for component in components.values():
        moves, fixed = _match_component(component, parents, find_conflict)
        matched.update(moves)
        forced.update(fixed)
    return matched, forced


def _parent_depths(sessions, parents, declared_depths):
    """Infer parent roles across models, including intervening forks without depth."""
    # A named fork inherits its depth from a recorded ancestor. Resolve
    # these edges first, before less reliable child or anonymous evidence.
    children = _single_parent_children(parents)
    fixed = dict(declared_depths)
    pending = list(fixed)
    for parent in pending:
        if len(fixed[parent]) != 1:
            continue
        for child in children.get(parent, ()):
            if child not in fixed:
                fixed[child] = {next(iter(fixed[parent])) + 1}
                pending.append(child)
    depths = dict(fixed)
    pending = []
    for row in sessions:
        if row is None or row[7] is None:
            continue
        parent, depth = row[7:9]
        if depth is None and len(known := fixed.get(row[6], ())) == 1:
            depth = next(iter(known))
        depths.setdefault(parent, set())
        if depth is not None:
            pending.append((parent, depth - 1))

    # Every recorded parent must be one level above its child. Propagate
    # even impossible depths across forks so a sibling cannot turn a
    # negative-depth ancestor into a plausible anchor. Never override
    # a declared depth with less reliable descendant evidence.
    pending.sort()
    for name, level in pending:
        if name in fixed:
            continue
        known = depths.setdefault(name, set())
        # Two distinct levels already prove a conflict at this node and
        # all its unfixed ancestors. Bound the walk even through cycles.
        if level in known or len(known) >= 2:
            continue
        known.add(level)
        pending.extend((ancestor, level - 1) for ancestor in sorted(parents.get(name, ())))
    return depths


def _fork_depth(parent, parents, depths):
    """Return the minimum depth and, when known, the exact depth."""
    seen = set()
    while parent is not None and parent not in seen:
        seen.add(parent)
        if levels := depths.get(parent):
            exact = next(iter(levels)) + len(seen) if len(levels) == 1 else None
            return len(seen), exact
        ancestors = parents.get(parent, ())
        if len(ancestors) != 1:
            break
        parent = next(iter(ancestors))
    return len(seen), None


def _compatible_parent(depths, root, parent, minimum, depth):
    # A standalone subagent cannot be an ancestor of another session.
    if (not root and parent is None) or len(depths) > 1:
        return False
    return all(
        root == (level == 0) and level >= minimum and (depth is None or depth == level)
        for level in depths
    )


def _observed_sessions(sessions: list):
    """Count each named session once per model within this invocation."""
    snapshots = {}
    unidentified = {}
    # Resolve missing IDs in a separate pass so file order cannot affect
    # attribution. Role, parent, depth and subagent kind distinguish child groups.
    named = {}
    parents = {}
    declared_depths = {}
    declared_roles = {}
    anonymous = {}
    known_roles = {}
    unknown_roles = {}
    for row in sessions:
        if row is not None and row[6] is not None:
            if row[8] is not None:
                declared_depths.setdefault(row[6], set()).add(row[8])
            if row[5] is None:
                unknown_roles.setdefault(row[0], set()).add(row[6])
            else:
                group = (row[0], row[5], *row[7:])
                declared_roles.setdefault(row[6], set()).add(_session_role(group))
                # Keep a key even for a recorded root or standalone role.
                ancestors = parents.setdefault(row[6], set())
                if row[7] is not None:
                    ancestors.add(row[7])
                known_roles.setdefault(row[0], set()).add(row[6])
    depths = _parent_depths(sessions, parents, declared_depths)

    def session_group(row):
        root, parent, kind = _session_role((row[0], row[5], *row[7:]))
        depth = row[8]
        if depth is None and parent is not None:
            # A spawn or descendant can resolve this fork's own depth
            # even when sibling records disagree about its parent. A
            # parented session cannot itself be at or below depth zero.
            levels = depths.get(row[6], ())
            if (kind is None and len(levels) == 1 and min(levels) > 0
                    and declared_roles[row[6]] == {(root, parent, kind)}):
                depth = next(iter(levels))
            else:
                _, depth = _fork_depth(parent, parents, depths)
        return row[0], root, parent, depth, kind

    # A damaged copy cannot erase provenance supplied by another file.
    for model, ids in unknown_roles.items():
        ids.difference_update(known_roles.get(model, ()))
    for row in sessions:
        if row is None:
            continue
        identity = row[6]
        if identity is None and row[5] is None:
            unidentified.setdefault(row[0], []).append(row)
            continue
        if identity is None:
            continue
        if row[5] is not None:
            group = session_group(row)
            named.setdefault(group, set()).add(identity)
            model, root, parent, depth, kind = group
            if parent is not None and kind is None:
                # An anonymous fork has no depth to disambiguate siblings.
                named.setdefault((model, root, parent, None, kind), set()).add(identity)
        snapshots.setdefault((identity, row[0]), []).append(row)

    for row in sessions:
        if row is None or row[6] is not None or row[5] is None:
            continue
        group = session_group(row)
        if row[8] is None and row[7] is not None:
            model, root, parent, _, kind = group
            fork = (model, root, parent, None, kind)
            if named.get(fork) and named[fork] != named.get(group):
                group = fork
        anonymous.setdefault(group, []).append(row)

    def parent_chain(parent, depth):
        """Validate the entire recorded chain before adding a new link."""
        seen = set()
        while parent is not None:
            roles = declared_roles.get(parent, ())
            if parent in seen or len(roles) > 1:
                return None
            # A standalone subagent cannot anchor a launch tree.
            if any(not root and ancestor is None for root, ancestor, _ in roles):
                return None
            seen.add(parent)
            if depth is not None:
                if depth <= 0:
                    return None
                depth -= 1
            levels = depths.get(parent)
            if levels:
                if len(levels) > 1 or min(levels) < 0 or (depth is not None and depth not in levels):
                    return None
                depth = next(iter(levels))
            # More than one recorded parent implies conflicting roles above.
            parent = next(iter(parents.get(parent, ())), None)
        return seen

    # Resolve anonymous groups together. An ID with damaged provenance
    # can account for at most one distinct role, even across several logs.
    candidates = {}
    for group in anonymous:
        model, root, parent, depth, *_ = group
        minimum = 0
        if depth is None and parent is not None:
            minimum, depth = _fork_depth(parent, parents, depths)
        # Only inferred identities can introduce a new ancestry cycle.
        # Preserve roles already recorded even in an invalid launch.
        ancestors = parent_chain(parent, depth)
        role = _session_role(group)
        matches = named.get(group, set()) | {
            identity for identity in unknown_roles.get(model, ())
            if ancestors is not None and identity not in ancestors
            and (identity not in declared_roles or declared_roles[identity] == {role})
            and (identity not in depths or _compatible_parent(depths[identity], root, parent, minimum, depth))
        }
        candidates[group] = sorted((identity, model) for identity in matches)

    # Conflicting snapshots without a cumulative measurement provide no
    # evidence for assigning an ID. Keep the named measurement in that case.
    measured = {group: _cumulative_snapshot(rows) for group, rows in anonymous.items()}
    counters = {key: {_token_counters(r) for r in rows} for key, rows in snapshots.items()}

    def evidence(group):
        row = measured[group]
        exact = any(_token_counters(row) in counters[key] for key in candidates[group])
        # Prefer identical measurements, then the largest cumulative copy.
        # A stable final key makes tied groups independent of file order.
        return exact, row[1] + row[3], row[1], row[2], repr(group)

    def covered(group, row):
        # An older or identical copy of a recorded role needs no inference.
        # One real snapshot must cover every counter independently.
        counts = _token_counters(row)
        # A named ID can be recorded under several roles in damaged logs.
        # Its cumulative counters belong to the ID and model, not the role.
        return any(
            all(a <= b for a, b in zip(counts, known))
            for identity in named.get(group, ())
            for known in counters[identity, group[0]]
        )

    groups = sorted(
        (g for g, row in measured.items() if row is not None and not covered(g, row)),
        key=evidence, reverse=True,
    )
    # Apply unambiguous recorded-role updates before assigning any
    # shared copies. A later total can also cover a different role
    # recorded for the same ID, even when several IDs share that role.
    updates = {}
    updated = set()
    for group in groups:
        if named.get(group) and len(candidates[group]) == 1:
            updates.setdefault(candidates[group][0], []).append(group)
    for key, roles in updates.items():
        compatible = [g for g in roles if _cumulative_snapshot([*snapshots[key], measured[g]]) is not None]
        if compatible:
            latest = _cumulative_snapshot([*snapshots[key], *(measured[g] for g in compatible)])
            if latest is not None:
                snapshots[key].append(latest)
                counters[key].add(_token_counters(latest))
                updated.add(key)
    groups = [g for g in groups if not covered(g, measured[g])]
    # A damaged ID can explain only one inferred role. An ID already
    # recorded in several roles can explain compatible updates when one
    # actual snapshot covers those counters, leaving incomparable updates
    # to other IDs or separate sessions during joint matching.
    recorded = {}
    for group in groups:
        for identity in named.get(group, ()):
            recorded.setdefault((identity, group[0]), []).append(group)
    slots = {
        g: [
            (*key, g) if len(recorded.get(key, ())) > 1 and key[0] in named.get(g, ()) else key
            for key in candidates[g]
        ]
        for g in groups
    }
    matched, forced = _match_sessions(slots, parents, depths, named, snapshots, measured, updated)
    for group, slot in forced.items():
        snapshots[slot[:2]].extend(anonymous[group])
    # Recheck coverage only after all updates to each ID are in place.
    for key in {slot[:2] for slot in forced.values()}:
        latest = _cumulative_snapshot(snapshots[key])
        if latest is not None:
            counters[key].add(_token_counters(latest))
    for group in groups:
        if group not in matched and not covered(group, measured[group]):
            snapshots[group, group[0]] = anonymous[group]

    # Conflicting counters cannot advance a named session, but a distinct
    # role still rules out attributing a metadata-free copy to that session.
    for group, row in measured.items():
        if row is None and not candidates[group]:
            snapshots[group, group[0]] = anonymous[group]

    # Without metadata a rollout could be a copy of any session of this
    # model. Only add it to a unique group, never as a second measurement.
    by_model = {}
    for key in snapshots:
        by_model.setdefault(key[1], []).append(key)
    # Covered copies already belong to recorded sessions. Only unresolved
    # groups, including those without a consistent total, add ambiguity.
    roles = Counter(group[0] for group in groups)
    roles.update(group[0] for group, row in measured.items() if row is None)
    for model, rows in unidentified.items():
        if roles[model] > 1:
            continue
        keys = by_model.get(model, [])
        if not keys:
            snapshots[(None, model)] = rows
        elif len(keys) == 1:
            snapshots[keys[0]].extend(rows)

    for copies in snapshots.values():
        # Speculative copies must not erase known usage. If no single
        # snapshot covers all counters, prefer the strongest available
        # identity evidence. Never resolve a conflict between named copies
        # by picking one file according to traversal order.
        measured = _cumulative_snapshot(copies)
        if measured is None:
            # Drop metadata-free copies before dropping uniquely matched
            # roles. A named row can itself have damaged role metadata.
            measured = _cumulative_snapshot([r for r in copies if r[6] is not None or r[5] is not None])
        if measured is None:
            measured = _cumulative_snapshot([r for r in copies if r[6] is not None])
        if measured is not None:
            yield measured


def _token_counters(row):
    return row[1] - row[2], row[2], row[3]


def _cumulative_snapshot(copies: list):
    """Only report a real snapshot covering cached, uncached and output tokens."""
    if not copies:
        return None
    counters = {_token_counters(r): r for r in copies}
    return counters.get(tuple(map(max, zip(*counters))))


def _launch_complete(launch: dict) -> bool:
    sessions = launch["sessions"]
    if not isinstance(launch["model"], str) or not sessions:
        return False
    if not all(row is not None and row[4] and row[5] is not None for row in sessions):
        return False
    roots = [row for row in sessions if row[5] is True]
    if len(roots) != 1 or roots[0][0] != launch["model"]:
        return False
    by_id: dict[str, list] = {}
    for row in sessions:
        session_id = row[6]
        if session_id is None and len(sessions) > 1:
            return False
        if session_id is not None:
            if session_id in by_id:
                return False
            by_id[session_id] = row
    for row in sessions:
        if row[5] is True:
            continue
        parent_id, depth = row[7], row[8]
        if parent_id is None:
            if depth is not None:
                return False
            continue
        seen: set[str] = set()
        if row[6] is not None:
            seen.add(row[6])
        cur_parent = parent_id
        expected_depth = depth - 1 if isinstance(depth, int) else None
        while cur_parent is not None:
            if cur_parent in seen or cur_parent not in by_id:
                return False
            seen.add(cur_parent)
            parent = by_id[cur_parent]
            if expected_depth is not None:
                # Forks omit depth but still contribute an edge to the root.
                if parent[8] is not None and parent[8] != expected_depth:
                    return False
                expected_depth -= 1
            if parent[5] is True:
                if expected_depth is not None and expected_depth != -1:
                    return False
                break
            cur_parent = parent[7]
            if cur_parent is None:
                # Standalone subagents are valid on their own, never as launch roots.
                return False
    return True


class KansaReviewer(BaseInstalledAgent):
    options_model = KansaOptions
    options: KansaOptions
    capabilities = AgentCapabilities(reasoning_effort=True, native_web_tools=True)

    @staticmethod
    def name() -> str:
        return "kansa"

    @classmethod
    def check_model_credentials(cls, connection, *, kwargs, env, explicit_env=None):
        if not env.get("OPENAI_API_KEY"):
            raise ValueError("Kansa requires OPENAI_API_KEY")

    def to_agent_info(self) -> AgentInfo:
        label = f"kansa-standard-{self.options.reasoning_effort}"
        if self.options.adaptive_effort:
            label += "-adaptive"
        if self.options.judge_model:
            label += f"-empty-{self.options.judge_model}"
        return super().to_agent_info().model_copy(update={"name": f"{label}@{self.model_name}"})

    async def install(self, environment: BaseEnvironment) -> None:
        # The task's allowlist only permits model APIs. Build once on the host.
        binary = Path(os.environ["KANSA_BIN"]).resolve(strict=True)
        await environment.upload_file(binary, BINARY)
        meter = "/installed-agent/counted-codex"
        await environment.upload_file(Path(__file__).with_name("counted-codex"), meter)
        await self.exec_as_root(environment, f"chmod 755 {BINARY} {meter}")
        result = await self.exec_as_agent(environment, f"{BINARY} --version && sha256sum {BINARY} && codex --version")
        (self.logs_dir / "versions.txt").write_text(result.stdout)
        self._version = result.stdout.splitlines()[0].removeprefix("kansa ")

    def config(self) -> str:
        provider, model = self._parse_model_name(self.model_name or "")
        if provider != "openai" or not model or model == "default" or any(c.isspace() for c in model):
            raise ValueError("Use -m openai/<codex-model> for Kansa")
        config = f"""[github]
owners = ["benchmark"]
gh_bin = "disabled"
max_diff_bytes = 0
[reviewer]
backend = "codex"
bin = "counted-codex"
model = {json.dumps(model)}
effort = "{self.options.reasoning_effort}"
adaptive_effort = {json.dumps(self.options.adaptive_effort)}
timeout_secs = 900
"""
        if self.options.judge_model:
            config += f'judge_model = {json.dumps(self.options.judge_model)}\njudge_effort = "high"\n'
        return config

    async def record_usage(
        self,
        environment: BaseEnvironment,
        context: AgentContext,
        launched: Counter[str] | None,
    ) -> None:
        # Usage is optional. Never turn missing accounting data into a billable retry.
        try:
            script = Path(__file__).with_name("codex_usage.cjs")
            await environment.upload_file(script, f"{WORK}/usage.cjs")
            result = await self.exec_as_agent(environment, f"node {WORK}/usage.cjs", cwd=f"{WORK}/codex")
            usage = {}
            report = json.loads(result.stdout)
            launches = report["launches"]
            loose = report["loose"]
            for sessions in (loose, *(launch["sessions"] for launch in launches)):
                for session in _observed_sessions(sessions):
                    model, inputs, cached, outputs = session[:4]
                    counts = usage.setdefault(model, ModelUsage())
                    counts.n_input_tokens += inputs
                    counts.n_cache_tokens += cached
                    counts.n_output_tokens += outputs
            if usage:
                context.model_usage = usage
            # Every launch recorded by Kansa must have its own isolated directory
            # containing only complete rollouts, including exactly one root rollout for that model
            # and a connected parent chain for every thread-spawned or forked child rollout.
            complete = (
                not report["incomplete"]
                and not loose
                and bool(launches)
                and all(_launch_complete(launch) for launch in launches)
            )
            if launched and complete and Counter(launch["model"] for launch in launches) == launched:
                context.n_input_tokens = sum(row.n_input_tokens for row in usage.values())
                context.n_cache_tokens = sum(row.n_cache_tokens for row in usage.values())
                context.n_output_tokens = sum(row.n_output_tokens for row in usage.values())
        except Exception:
            self.logger.warning("Codex token totals unavailable for this trial")

    async def run(self, instruction: str, environment: BaseEnvironment, context: AgentContext) -> None:
        started = time.monotonic()
        attempted = False
        launched: Counter[str] | None = None
        try:
            task = task_coordinates(instruction)
            # The PR base tip is for the grader. Kansa checks the tagged merge base.
            pr = {k: task[k] for k in ("repo", "pr", "title", "description", "head_sha", "merge_base_sha")}
            key = self._get_env("OPENAI_API_KEY")
            if not key:
                raise ValueError("Kansa requires OPENAI_API_KEY")
            # Kansa checks the common ancestor, which can still match when the tag moves.
            tag = f"refs/tags/{BASE_TAG}"
            head_check = await self.exec_as_agent(
                environment,
                f"git --no-replace-objects rev-parse --verify HEAD^{{commit}} "
                f"&& git --no-replace-objects rev-parse --verify {tag}^{{commit}} "
                f"&& git rev-parse --show-object-format "
                f"&& git rev-parse --is-shallow-repository "
                f"&& git rev-parse --path-format=absolute --git-path objects "
                f"&& git rev-parse --path-format=absolute --git-path shallow",
                cwd=REPO_DIR,
            )
            meta = head_check.stdout.splitlines()
            if len(meta) != 6:
                raise ValueError("Unable to inspect repository snapshot")
            head_oid, base_oid, obj_format, is_shallow, objects_dir, shallow_file = meta
            if head_oid != pr["head_sha"]:
                raise ValueError("PR context does not match repository, head or merge base")
            if base_oid != pr["merge_base_sha"]:
                raise ValueError("Task base tag does not match the pinned merge base")
            if is_shallow not in ("true", "false") or obj_format != "sha1" or any(c in objects_dir for c in ("\n", "\r")):
                raise ValueError("Unsupported Git object store")
            replaces = await self.exec_as_agent(
                environment,
                "git for-each-ref --format='%(refname) %(objectname)' refs/replace",
                cwd=REPO_DIR,
            )
            verified_replaces = []
            for line in replaces.stdout.splitlines():
                parts = line.split(" ")
                if len(parts) != 2 or not parts[0].startswith("refs/replace/"):
                    raise ValueError("Unsupported Git replacement ref")
                orig = parts[0].removeprefix("refs/replace/")
                repl = parts[1]
                if not re.fullmatch(r"[0-9a-f]{40}", orig) or not re.fullmatch(r"[0-9a-f]{40}", repl):
                    raise ValueError("Unsupported Git replacement ref")
                verified_replaces.append((orig, repl))
            if verified_replaces and (
                is_shallow != "true" or len(verified_replaces) != 1 or verified_replaces[0][0] != pr["head_sha"]
            ):
                raise ValueError("Git replacement ref is only permitted for the shallow head graft")
            # Build a private snapshot with only the verified head graft so
            # later mutations in REPO_DIR cannot alter what Kansa reviews.
            snapshot = f"{WORK}/repo"
            setup_cmds = [
                f"mkdir -m 700 {WORK}",
                f"mkdir {WORK}/codex",
                f"git init -q --template= --object-format={shlex.quote(obj_format)} {snapshot}",
                f"mkdir -p {snapshot}/.git/objects/info",
                f"printf '%s\\n' {shlex.quote(objects_dir)} > {snapshot}/.git/objects/info/alternates",
            ]
            if is_shallow == "true":
                setup_cmds.append(f"cp {shlex.quote(shallow_file)} {snapshot}/.git/shallow")
            for orig, repl in verified_replaces:
                setup_cmds.append(
                    f"git -C {snapshot} update-ref {shlex.quote(f'refs/replace/{orig}')} {shlex.quote(repl)}"
                )
            await self.exec_as_agent(environment, " && ".join(setup_cmds))
            # Verify the private snapshot's head graft alters only parent pointers to merge_base_sha.
            for orig, repl in verified_replaces:
                commits = await self.exec_as_agent(
                    environment,
                    f"git --no-replace-objects cat-file -t {orig} "
                    f"&& git --no-replace-objects cat-file -t {repl} "
                    f"&& printf '%s\\n' '---ORIG---' "
                    f"&& git --no-replace-objects cat-file commit {orig} | base64 "
                    f"&& printf '%s\\n' '---REPL---' "
                    f"&& git --no-replace-objects cat-file commit {repl} | base64",
                    cwd=snapshot,
                )
                header, sep1, rest = commits.stdout.partition("---ORIG---\n")
                orig_b64, sep2, repl_b64 = rest.partition("---REPL---\n")
                types = header.splitlines()
                if not sep1 or not sep2 or types != ["commit", "commit"]:
                    raise ValueError("Git replacement ref alters snapshot contents")
                verify_head_graft(base64.b64decode(orig_b64), base64.b64decode(repl_b64), pr["merge_base_sha"])
            await self.exec_as_agent(
                environment,
                f"git checkout -q --detach {shlex.quote(pr['head_sha'])}",
                cwd=snapshot,
            )
            for name, content in (("pr.json", json.dumps(pr)), ("kansa.toml", self.config())):
                path = self.logs_dir / name
                path.write_text(content)
                await environment.upload_file(path, f"{WORK}/{name}")

            attempted = True
            run_result = await self.exec_as_agent(
                environment,
                f"""printf '%s\\n' 'web_search = "disabled"' > {WORK}/codex/config.toml && """
                f'PATH=/installed-agent:"$PATH" {BINARY} --config {WORK}/kansa.toml check --mode standard --base {shlex.quote(pr["merge_base_sha"])} '
                f"--repo {shlex.quote(pr['repo'])} --pr-context {WORK}/pr.json --json > {WORK}/decision.json",
                cwd=snapshot,
                env={
                    "CODEX_HOME": f"{WORK}/codex",
                    "CODEX_API_KEY": key,
                    "RUST_LOG": "kansa=info",
                    "NO_COLOR": "1",
                },
            )
            launched = kansa_launches(run_result.stderr or "")
            path = self.logs_dir / "decision.json"
            await environment.download_file(f"{WORK}/decision.json", path)
            decision = json.loads(path.read_bytes(), object_pairs_hook=unique_fields)
            rows = validated_comments(decision, pr, "standard")
            await write_review(self, environment, task, started, normalize({"comments": rows}))
        except Exception as error:
            raise ReviewInfraError(f"Kansa did not produce a usable review: {error}") from error
        finally:
            if attempted:
                await self.record_usage(environment, context, launched)
