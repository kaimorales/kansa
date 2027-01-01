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
const validSubagent = v => {
  if (typeof v === "string") return STANDALONE_SUBAGENTS.has(v);
  if (!isObject(v)) return false;
  const keys = Object.keys(v);
  if (keys.length !== 1) return false;
  const [kind] = keys;
  const value = v[kind];
  if (kind === "thread_spawn") {
    return (
      isObject(value) &&
      validId(value.parent_thread_id) &&
      Number.isSafeInteger(value.depth) &&
      value.depth >= 1
    );
  }
  if (kind === "other") return validId(value);
  return false;
};

async function usage(file) {
  let model, totals, prev, turnId;
  let turnBase = [0, 0, 0];
  let turnOpen = false;
  let taskCounted = false;
  let complete = false;
  let corrupt = false;
  let root = null;
  let metaCorrupt = false;
  const closedTurns = new Set();
  const startTurn = (id, isContext) => {
    if (isContext && turnOpen && typeof id === "string" && turnId === id) {
      return;
    }
    if (isContext && turnOpen && !taskCounted && (id === undefined || turnId === undefined)) {
      turnBase = prev || [0, 0, 0];
      complete = false;
      taskCounted = false;
      if (id === null) {
        turnId = null;
      } else if (typeof id === "string") {
        turnId = closedTurns.has(id) ? null : id;
      }
      return;
    }
    if (turnOpen && typeof turnId === "string") closedTurns.add(turnId);
    turnBase = prev || [0, 0, 0];
    complete = false;
    taskCounted = false;
    turnOpen = true;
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
  const lines = readline.createInterface({ input: fs.createReadStream(file) });
  for await (const line of lines) {
    const { type, payload } = JSON.parse(line);
    if (type === "session_meta") {
      let isRoot = null;
      if (payload && typeof payload === "object") {
        const forked = payload.forked_from_id;
        if (payload.source === "exec") {
          if (forked === undefined || forked === null) {
            isRoot = true;
          } else if (validId(forked)) {
            isRoot = false;
          }
        } else if (
          payload.source &&
          typeof payload.source === "object" &&
          !Array.isArray(payload.source) &&
          Object.keys(payload.source).length === 1 &&
          validSubagent(payload.source.subagent) &&
          (forked === undefined || forked === null || validId(forked))
        ) {
          isRoot = false;
        }
      }
      if (isRoot === null || (root !== null && root !== isRoot)) {
        metaCorrupt = true;
        root = null;
      } else if (!metaCorrupt) {
        root = isRoot;
      }
    }
    if (type === "turn_context") {
      const next = payload?.model;
      startTurn(readTurnId(payload), true);
      if (typeof next !== "string" || !next.trim() || (model !== undefined && model !== next)) {
        corrupt = true;
        totals = undefined;
      } else {
        model = next;
      }
    }
    if (type !== "event_msg") continue;
    if (payload?.type === "task_started") {
      startTurn(readTurnId(payload), false);
    } else if (payload?.type === "task_complete") {
      const id = readTurnId(payload);
      const idMatches =
        id !== null &&
        turnId !== null &&
        (id === undefined ? turnId === undefined : !closedTurns.has(id) && (turnId === undefined || turnId === id));
      if (turnOpen && taskCounted && idMatches) {
        complete = true;
        turnOpen = false;
        if (id !== undefined) closedTurns.add(id);
        turnId = undefined;
      } else {
        complete = false;
        if (typeof turnId === "string") closedTurns.add(turnId);
        if (typeof id === "string") closedTurns.add(id);
        if (turnOpen) turnId = null;
      }
    } else if (payload?.type === "token_count" && payload.info != null) {
      complete = false;
      taskCounted = false;
      // Every update is cumulative within this session; reject malformed or
      // decreasing snapshots instead of reusing stale totals.
      const raw = payload.info?.total_token_usage;
      const counts = raw ? [raw.input_tokens, raw.cached_input_tokens, raw.output_tokens] : null;
      if (
        !counts ||
        !counts.every(n => Number.isSafeInteger(n) && n >= 0) ||
        counts[1] > counts[0] ||
        (prev && (counts.some((n, i) => n < prev[i]) || counts[0] - counts[1] < prev[0] - prev[1]))
      ) {
        corrupt = true;
        totals = undefined;
      } else {
        prev = counts;
        totals = counts;
        taskCounted = counts.some((n, i) => n > turnBase[i]);
      }
    }
  }
  if (corrupt || typeof model !== "string" || !model.trim() || !totals) return null;
  return [model, ...totals, complete, metaCorrupt ? null : root];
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
