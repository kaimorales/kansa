// Run inside the task image. Return only counters, keeping Codex transcripts in the sandbox.
const fs = require("node:fs");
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
    } else if (payload.type === "token_count" && payload.info?.total_token_usage) {
      complete = false;
      // Every update is cumulative within this session.
      totals = payload.info.total_token_usage;
    }
  }
  if (typeof model !== "string" || !model.trim() || !totals) return null;
  const counts = [totals.input_tokens, totals.cached_input_tokens, totals.output_tokens];
  if (!counts.every(n => Number.isSafeInteger(n) && n >= 0) || counts[1] > counts[0]) return null;
  return [model, ...counts, complete];
}

async function main() {
  const sessions = [];
  for (const file of fs.globSync("sessions/**/rollout-*.jsonl")) {
    // A truncated rollout must not obscure measurements from other passes.
    sessions.push(await usage(file).catch(() => null));
  }
  let invocations = [];
  try {
    if (!fs.existsSync("incomplete-meter")) {
      const log = fs.readFileSync("invocations", "utf8");
      if (log.endsWith("\n")) invocations = log.slice(0, -1).split("\n");
    }
  } catch {
    // An unavailable launch log only invalidates the aggregate.
  }
  console.log(JSON.stringify({ invocations, sessions }));
}

main();
