// Run inside the task image. Return only counters, keeping Codex transcripts in the sandbox.
const fs = require("node:fs");
const path = require("node:path");
const readline = require("node:readline");

async function usage(file) {
  let model, totals;
  let complete = false;
  const lines = readline.createInterface({ input: fs.createReadStream(file) });
  for await (const line of lines) {
    const { type, payload } = JSON.parse(line);
    if (type === "turn_context") model = payload.model;
    if (type !== "event_msg") continue;
    if (payload.type === "task_started") {
      complete = false;
      totals = undefined;
    } else if (payload.type === "task_complete") {
      complete = true;
    } else if (payload.type === "token_count" && Object.hasOwn(payload.info ?? {}, "total_token_usage")) {
      complete = false;
      // Every update is cumulative within this session; an explicit malformed
      // update invalidates any earlier snapshot instead of reusing stale totals.
      totals = payload.info.total_token_usage;
    }
  }
  if (typeof model !== "string" || !model.trim() || !totals) return null;
  const counts = [totals.input_tokens, totals.cached_input_tokens, totals.output_tokens];
  if (!counts.every(n => Number.isSafeInteger(n) && n >= 0) || counts[1] > counts[0]) return null;
  return [model, ...counts, complete];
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
