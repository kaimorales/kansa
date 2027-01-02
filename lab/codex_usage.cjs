// Run inside the task image. Return only counters, keeping Codex transcripts in the sandbox.
const fs = require("node:fs");
const path = require("node:path");
const readline = require("node:readline");

const isObject = v => v !== null && typeof v === "object" && !Array.isArray(v);
const validId = v => typeof v === "string" && v.trim().length > 0;
const readTurnId = payload => {
  if (!isObject(payload) || payload.turn_id === undefined || payload.turn_id === null) return undefined;
  return validId(payload.turn_id) ? payload.turn_id : null;
};
const STANDALONE_SUBAGENTS = new Set(["review", "compact", "memory_consolidation"]);
const parseSubagent = v => {
  if (typeof v === "string") {
    return STANDALONE_SUBAGENTS.has(v) ? { kind: v, parentId: null, depth: null } : null;
  }
  if (!isObject(v)) return null;
  const keys = Object.keys(v);
  if (keys.length !== 1) return null;
  const [kind] = keys;
  const value = v[kind];
  if (kind === "thread_spawn") {
    if (
      isObject(value) &&
      validId(value.parent_thread_id) &&
      Number.isSafeInteger(value.depth) &&
      value.depth >= 1
    ) {
      return { kind, parentId: value.parent_thread_id, depth: value.depth };
    }
    return null;
  }
  if (kind === "other" && validId(value)) return { kind: `other:${value}`, parentId: null, depth: null };
  return null;
};

async function usage(file) {
  let model, totals, prev, turnId, completedId;
  let turnBase = [0, 0, 0];
  let turnOpen = false;
  let taskHasTurnId = false;
  let taskCounted = false;
  let complete = false;
  let provisionalId, pendingStart, replayThrough;
  let priorCompletes = [];
  let corrupt = false;
  let meta = null;
  let metaCorrupt = false;
  // A bad source prevents certification but a consistent ID still identifies copies.
  const sessionIds = new Set();
  const closedTurns = new Set();
  const covers = (a, b) => a.every((n, i) => n >= b[i]) && a[0] - a[1] >= b[0] - b[1];
  const closedBefore = exclude => new Set([...closedTurns].filter(id => id !== exclude));
  const snapshots = [];
  const recordSnapshot = counts => {
    let lo = 0;
    let hi = snapshots.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (covers(counts, snapshots[mid])) lo = mid + 1;
      else hi = mid;
    }
    if (lo > 0 && !covers(counts, snapshots[lo - 1])) return false;
    if (lo < snapshots.length && !covers(snapshots[lo], counts)) return false;
    if (lo === 0 || !covers(snapshots[lo - 1], counts)) snapshots.splice(lo, 0, counts);
    return true;
  };
  const revokeUsage = () => {
    // Any counter that invalidates a closed turn requires a fresh start
    // or turn ID. A context refresh alone cannot certify the new usage.
    if (complete || provisionalId !== undefined) {
      // Revoke the counters, but a first explicit start for this
      // provisional turn can still establish a fresh baseline.
      turnId = null;
      completedId = undefined;
    }
    complete = false;
    taskCounted = false;
  };
  const openNewTurn = (id, fromTaskStart) => {
    if (turnOpen && typeof turnId === "string") closedTurns.add(turnId);
    // An untagged start resets the baseline, but the next tagged start
    // can still identify the provisional task until new work is observed.
    replayThrough = undefined;
    priorCompletes = [];
    const prior = pendingStart;
    pendingStart = undefined;
    if (fromTaskStart && id === undefined) {
      if (provisionalId !== undefined) {
        pendingStart = { id: provisionalId, requiresId: true };
      } else if (turnOpen && taskCounted && prior?.at && !prior.end &&
                 (turnId === undefined || (prior.foreign && !taskHasTurnId))) {
        // Another anonymous start is also a replay if the earlier
        // snapshot covers all work up to this newer boundary. If only
        // a foreign counter arrived since the previous start, the
        // displaced turn never earned new credit and keeps its boundary.
        const keepBoundary = prior.foreign && covers(prior.foreign, prev);
        const laterIds = new Set(prior.laterIds);
        if (typeof turnId === "string") laterIds.add(turnId);
        pendingStart = { ...prior, at: keepBoundary ? prior.at : prev, laterIds };
      } else if (turnOpen && typeof turnId === "string" && taskCounted) {
        // If the increase belongs to an older turn, the start was a
        // repeat. Preserve both the identity and how it was established.
        pendingStart = { id: turnId, at: prev, displaced: true, requiresId: taskHasTurnId };
      }
    }
    provisionalId = undefined;
    completedId = undefined;
    turnBase = prev || [0, 0, 0];
    complete = false;
    taskCounted = false;
    turnOpen = true;
    taskHasTurnId = fromTaskStart && typeof id === "string";
    if (id === null) {
      turnId = null;
    } else if (id === undefined) {
      turnId = undefined;
    } else if (closedTurns.has(id)) {
      turnId = null;
    } else {
      turnId = id;
    }
  };
  const startTurn = (id, isContext) => {
    // A refresh after an untagged end may begin another task. Withhold
    // certification until a tagged event resolves the provisional turn.
    if (isContext && id === undefined && pendingStart?.end) {
      // If the displaced turn really ended, this refresh starts a new
      // task. Keep both interpretations until a counter resolves it.
      if (!turnOpen && complete) {
        const prior = pendingStart;
        const savedCompletes = [
          ...priorCompletes,
          { id: completedId, base: turnBase, at: prev, closedBefore: closedBefore(completedId) },
        ];
        // Keep the anonymous path live without losing a pending rejection
        // or a follow-up that never advanced beyond its own start.
        if (prior.refresh) {
          if (!prev.some((n, i) => n > prior.refresh[i])) {
            prior.end = "mismatch";
          } else {
            prior.confirmed = false;
          }
        }
        openNewTurn(undefined, false);
        priorCompletes = savedCompletes;
        pendingStart = prior;
        pendingStart.refresh ??= prev;
      } else {
        pendingStart.refresh ??= prev;
      }
    }
    if (isContext && !turnOpen && id === undefined &&
        (turnId === null || provisionalId !== undefined || pendingStart?.at)) {
      complete = false;
      return;
    }
    // Context can precede task_started. An explicit start for the same
    // turn strengthens the completion requirement without resetting usage.
    if (turnOpen && typeof id === "string" && turnId === id) {
      if (!isContext) {
        taskHasTurnId = true;
        if (pendingStart && pendingStart.id !== id) pendingStart = undefined;
      }
      return;
    }
    // Before counters advance, repeated untagged starts provide no
    // evidence of a new turn. Preserve both ID and completion policy.
    if (!isContext && turnOpen && !taskCounted && id === undefined && !pendingStart?.end) return;
    if (!isContext || !turnOpen) {
      const savedCompletes =
        isContext && !turnOpen && complete && id === undefined && !pendingStart
          ? [
              ...priorCompletes,
              { id: completedId, base: turnBase, at: prev, closedBefore: closedBefore(completedId) },
            ]
          : [];
      openNewTurn(id, !isContext);
      priorCompletes = savedCompletes;
      return;
    }
    if (id === undefined) {
      return;
    }
    if (typeof id === "string" && turnId === undefined && !taskCounted) {
      pendingStart = undefined;
      priorCompletes = [];
      turnId = closedTurns.has(id) ? null : id;
      return;
    }
    openNewTurn(id, false);
  };
  const lines = readline.createInterface({ input: fs.createReadStream(file) });
  for await (const line of lines) {
    const { type, payload } = JSON.parse(line);
    if (type === "session_meta") {
      let nextMeta = null;
      if (isObject(payload)) {
        const rawId = payload.id;
        const idOk = rawId === undefined || rawId === null || validId(rawId);
        const sessionId = validId(rawId) ? rawId : null;
        if (sessionId !== null) sessionIds.add(sessionId);
        const forked = payload.forked_from_id;
        if (idOk) {
          if (payload.source === "exec") {
            if (forked === undefined || forked === null) {
              nextMeta = { kind: "exec", root: true, sessionId, parentId: null, depth: 0 };
            } else if (validId(forked)) {
              nextMeta = { kind: "exec", root: false, sessionId, parentId: forked, depth: null };
            }
          } else if (
            isObject(payload.source) &&
            Object.keys(payload.source).length === 1 &&
            (forked === undefined || forked === null || validId(forked))
          ) {
            const sub = parseSubagent(payload.source.subagent);
            if (sub && (sub.parentId === null || forked === undefined || forked === null || forked === sub.parentId)) {
              const parentId = sub.parentId ?? (validId(forked) ? forked : null);
              nextMeta = { kind: sub.kind, root: false, sessionId, parentId, depth: sub.depth };
            }
          }
        }
        if (nextMeta && nextMeta.sessionId !== null && nextMeta.sessionId === nextMeta.parentId) {
          nextMeta = null;
        }
      }
      const sameMeta =
        meta !== null &&
        nextMeta !== null &&
        meta.kind === nextMeta.kind &&
        meta.root === nextMeta.root &&
        meta.sessionId === nextMeta.sessionId &&
        meta.parentId === nextMeta.parentId &&
        meta.depth === nextMeta.depth;
      if (nextMeta === null || (meta !== null && !sameMeta)) {
        metaCorrupt = true;
        meta = null;
      } else if (!metaCorrupt) {
        meta = nextMeta;
      }
    }
    if (type === "turn_context") {
      const id = readTurnId(payload);
      // Closed turns cannot displace the active turn, but a delayed model
      // declaration still determines whether its cumulative counts are usable.
      const next = payload?.model;
      if (!closedTurns.has(id)) startTurn(id, true);
      if (typeof next !== "string" || !next.trim() || (model !== undefined && model !== next)) {
        corrupt = true;
        totals = undefined;
      } else {
        model = next;
      }
    }
    if (type !== "event_msg") continue;
    if (payload?.type === "task_started") {
      const id = readTurnId(payload);
      // An untagged end after a context can be a replay from the
      // previous task. A first tagged start makes its own end mandatory.
      // Retain counters collected since that context, as for a late start.
      // An untagged increase only resolves the pending start while its
      // credit holds. A delayed tagged snapshot can revoke that credit.
      const reopening = typeof id === "string" && (id === provisionalId || id === pendingStart?.id);
      if (pendingStart && id === pendingStart.id) {
        // Only a tagged end settles a provisional turn. An explicit
        // start after an anonymous end still needs its own completion.
        if (pendingStart.end === "untagged") {
          if (pendingStart.refresh && !covers(pendingStart.refresh, prev)) {
            pendingStart.foreign = prev;
          }
          pendingStart.end = undefined;
          pendingStart.refresh = undefined;
          pendingStart.confirmed = undefined;
          pendingStart.requiresId = true;
          continue;
        }
        if (pendingStart.end) continue;
        if (taskCounted || pendingStart.at) {
          pendingStart.at ??= prev;
          pendingStart.requiresId = true;
          continue;
        }
        closedTurns.delete(id);
        pendingStart = undefined;
      }
      if (id !== undefined && id === provisionalId) {
        closedTurns.delete(id);
        provisionalId = undefined;
        if (taskCounted) {
          turnId = id;
          turnOpen = true;
          completedId = undefined;
          complete = false;
        }
      }
      if (!closedTurns.has(id)) startTurn(id, false);
      // An immediate tagged restart can retain provisional credit. Its
      // replay boundary is the previous total, independent of that credit.
      if (reopening) replayThrough = prev;
    } else if (payload?.type === "task_complete") {
      const id = readTurnId(payload);
      if (pendingStart?.at && id === pendingStart.id) {
        // An older counter may still prove this start was a replay.
        // Remember the end in that interpretation only.
        if (pendingStart.refresh && pendingStart.end === "untagged") {
          if (prev.every((n, i) => n === pendingStart.refresh[i])) {
            pendingStart.confirmed = true;
          }
        } else if (pendingStart.end !== "mismatch") {
          pendingStart.end = "matched";
        }
        continue;
      }
      if (pendingStart && id === pendingStart.id) pendingStart = undefined;
      // Ignore delayed completions from an already-closed turn, even after the last valid completion.
      if (typeof id === "string" && closedTurns.has(id) && id !== turnId) {
        if (id === provisionalId) {
          complete = taskCounted;
          provisionalId = undefined;
        }
        continue;
      }
      // A late counter may still resolve a seemingly anonymous task.
      // Keep its completion under both interpretations until then.
      if (pendingStart?.at) {
        if (pendingStart.refresh && pendingStart.end === "matched" &&
            !prev.some((n, i) => n > pendingStart.refresh[i])) {
          pendingStart.end = "mismatch";
        } else if (id !== undefined) {
          if (!pendingStart.refresh) pendingStart.end = "mismatch";
        } else if (!pendingStart.end && !pendingStart.requiresId
                   && prev.some((n, i) => n > pendingStart.at[i])) {
          pendingStart.end = "untagged";
        }
      }
      // A completion without an ID cannot finish or invalidate a tagged
      // task. A replay from a previous turn can arrive before its real end.
      const pendingContext = turnOpen && !taskCounted &&
        (typeof turnId === "string" || pendingStart !== undefined);
      if (id === undefined && (taskHasTurnId || pendingContext || complete || provisionalId !== undefined)) continue;
      const idMatches =
        id !== null &&
        turnId !== null &&
        (id === undefined ? !taskHasTurnId : turnId === undefined || turnId === id);
      // Even a rejected completion closes its turn. Stale IDs cannot
      // certify later work, and a fresh start gets a new counter baseline.
      complete = turnOpen && taskCounted && idMatches;
      turnOpen = false;
      if (!pendingStart?.at) pendingStart = undefined;
      taskHasTurnId = false;
      // The end can inherit its ID from the counter. Neither form is
      // evidence from a turn that was already closed at the start.
      for (const ended of [id, turnId]) {
        if (typeof ended !== "string") continue;
        closedTurns.add(ended);
        if (pendingStart) (pendingStart.laterIds ??= new Set()).add(ended);
      }
      provisionalId = complete && id === undefined ? turnId : undefined;
      completedId = complete ? turnId ?? id : undefined;
      turnId = complete ? undefined : null;
    } else if (payload?.type === "token_count" && payload.info != null) {
      const id = readTurnId(payload);
      // Every update is cumulative within this session; reject malformed or
      // decreasing snapshots instead of reusing stale totals.
      const raw = payload.info?.total_token_usage;
      const counts = raw ? [raw.input_tokens, raw.cached_input_tokens, raw.output_tokens] : null;
      const valid = counts && counts.every(n => Number.isSafeInteger(n) && n >= 0) && counts[1] <= counts[0];
      if (!valid || !recordSnapshot(counts)) {
        revokeUsage();
        corrupt = true;
        totals = undefined;
        continue;
      }
      // If a late snapshot accounts for all usage seen at the first
      // tagged start, that start belongs to the open turn. Keep any
      // subsequent increase, but require the matching completion.
      // Reopening a turn does not turn repeated historical snapshots
      // at or below its baseline into decreasing active counters.
      if (valid && replayThrough && typeof id === "string" && id === turnId &&
          covers(replayThrough, counts)) continue;
      const wasClosed = closedTurns.has(id);
      if (pendingStart?.at && valid && wasClosed && !pendingStart.laterIds?.has(id) &&
          covers(counts, pendingStart.at) &&
          !(pendingStart.displaced && id === pendingStart.id)) {
        // Recover the original task. Credit only work beyond both the
        // delayed snapshot and any counters belonging to another task.
        const pending = pendingStart;
        pendingStart = undefined;
        const floor = pending.foreign ?? counts;
        const originalBase = covers(counts, floor) ? counts : floor;
        if (pending.refresh && pending.end === "untagged") {
          // An anonymous context refresh cannot confirm a provisional
          // end. Only its own tagged end can do so before usage advances.
          turnBase = originalBase;
          turnOpen = false;
          taskCounted = covers(pending.refresh, prev) && covers(prev, turnBase) && !covers(turnBase, prev);
          complete = taskCounted && pending.confirmed === true;
          completedId = taskCounted ? pending.id : undefined;
          provisionalId = complete ? undefined : completedId;
          turnId = taskCounted ? undefined : null;
          taskHasTurnId = false;
        } else if (pending.refresh) {
          // The live state describes the anonymous follow-up. It can
          // only claim usage after the refresh, and only if the earlier
          // task had earned credit before its matching end.
          const validEnd = pending.end === "matched" && covers(pending.refresh, originalBase)
            && !covers(originalBase, pending.refresh);
          if (validEnd) {
            priorCompletes.push({
              id: pending.id,
              base: originalBase,
              at: pending.refresh,
              closedBefore: new Set(
                [...closedTurns].filter(cid => cid !== pending.id && !pending.laterIds?.has(cid))
              ),
            });
          }
          if (covers(pending.refresh, turnBase)) turnBase = pending.refresh;
          turnOpen &&= validEnd;
          taskCounted &&= validEnd && !covers(turnBase, prev);
          complete &&= taskCounted;
          if (!turnOpen && !complete) turnId = null;
        } else {
          turnBase = originalBase;
          taskCounted = covers(prev, turnBase) && !covers(turnBase, prev);
          replayThrough = counts;
          turnOpen = !pending.end;
          complete = !turnOpen && pending.end !== "mismatch" && taskCounted;
          completedId = complete ? pending.id : undefined;
          provisionalId = complete && pending.end === "untagged" ? pending.id : undefined;
          taskHasTurnId = turnOpen && pending.requiresId;
          turnId = turnOpen ? pending.id : complete ? undefined : null;
          if (turnOpen) closedTurns.delete(turnId);
        }
      }
      // Replaying the completed turn can repeat its untagged counters.
      // Only an exact repeat is inert. New usage still needs a completion.
      if ((complete || provisionalId !== undefined) && id === undefined && valid && prev &&
          counts.every((n, i) => n === prev[i])) continue;
      // A delayed snapshot from a turn already closed before an untagged
      // refresh chain invalidates that chain even if it advances prev.
      if (
        valid &&
        wasClosed &&
        id !== completedId &&
        priorCompletes.some(
          p => p.closedBefore.has(id) && covers(counts, p.base) && covers(counts, p.at)
        )
      ) {
        turnId = null;
        turnOpen = false;
        complete = false;
        taskCounted = false;
        taskHasTurnId = false;
        completedId = undefined;
        provisionalId = undefined;
        priorCompletes = [];
        if (!prev || covers(counts, prev)) {
          prev = counts;
          totals = counts;
          turnBase = counts;
        } else if (!covers(prev, counts)) {
          corrupt = true;
          totals = undefined;
        }
        continue;
      }
      // A delayed snapshot from an earlier turn raises the baseline even
      // if its untagged copy arrived first. A replay of the completed
      // turn's own counters cannot revoke that turn's credit.
      if (valid && prev && wasClosed && covers(prev, counts)) {
        if ((turnOpen || complete || provisionalId !== undefined) && id !== completedId && covers(counts, turnBase)) {
          turnBase = counts;
          if (covers(counts, prev)) revokeUsage();
        }
        continue;
      }
      revokeUsage();
      if (!valid || (prev && !covers(counts, prev))) {
        corrupt = true;
        totals = undefined;
      } else {
        if (pendingStart?.at && !pendingStart.refresh) {
          const foreign = id !== undefined && id !== pendingStart.id;
          // A completion cannot certify a subsequent increase.
          if (foreign || (pendingStart.end && !covers(prev, counts))) pendingStart.foreign = counts;
        }
        prev = counts;
        totals = counts;
        // An explicit counter ID can identify an untagged start. Never
        // credit another turn's increase, even if a later event repeats it.
        if (turnOpen && turnId === undefined && typeof id === "string" && !closedTurns.has(id)) {
          // Identifying this counter does not settle whether a preceding
          // completion had already closed the task that earned it.
          if (!pendingStart?.at) pendingStart = undefined;
          turnId = id;
        }
        // A closed turn still contributes observed totals, never new credit.
        if (!turnOpen || (id !== undefined && (id === null || id !== turnId || wasClosed))) {
          turnBase = counts;
        } else {
          taskCounted = counts.some((n, i) => n > turnBase[i]);
        }
      }
    }
  }
  if (corrupt || typeof model !== "string" || !model.trim() || !totals) return null;
  if (metaCorrupt || meta === null) {
    const id = sessionIds.size === 1 ? sessionIds.values().next().value : null;
    return [model, ...totals, complete, null, id, null, null, null];
  }
  return [model, ...totals, complete, meta.root, meta.sessionId, meta.parentId, meta.depth, meta.kind];
}

async function readSessions(dir) {
  const sessions = [];
  for (const file of fs.globSync("sessions/**/rollout-*.jsonl", { cwd: dir })) {
    // A truncated rollout must not obscure measurements from other passes.
    sessions.push(await usage(path.join(dir, file)).catch(() => null));
  }
  return sessions;
}

async function main() {
  const incomplete = fs.existsSync("incomplete-meter");
  const launches = [];
  for (const entry of fs.readdirSync(".", { withFileTypes: true })) {
    if (!entry.isDirectory() || !entry.name.startsWith("launch-")) continue;
    let model = null;
    try {
      const raw = fs.readFileSync(path.join(entry.name, "model"), "utf8");
      if (raw.endsWith("\n")) {
        const trimmed = raw.slice(0, -1);
        if (trimmed && !trimmed.includes("\n")) model = trimmed;
      }
    } catch {
      // Missing model metadata invalidates only completeness of this launch.
    }
    const sessions = await readSessions(entry.name);
    launches.push({ model, sessions });
  }
  const loose = await readSessions(".");
  console.log(JSON.stringify({ incomplete, launches, loose }));
}

main();
