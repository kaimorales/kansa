// Run inside the task image. Return only counters, keeping Codex transcripts in the sandbox.
const fs = require("node:fs");
const readline = require("node:readline");

async function usage(file) {
  let model, totals;
  const lines = readline.createInterface({ input: fs.createReadStream(file) });
  for await (const line of lines) {
    const { type, payload } = JSON.parse(line);
    if (type === "turn_context") model = payload.model;
    if (type === "event_msg" && payload.type === "token_count" && payload.info?.total_token_usage) {
      // Every update is cumulative within this session.
      totals = payload.info.total_token_usage;
    }
  }
  if (!model || !totals) return null;
  const counts = [totals.input_tokens, totals.cached_input_tokens, totals.output_tokens];
  if (!counts.every(n => Number.isSafeInteger(n) && n >= 0) || counts[1] > counts[0]) return null;
  return [model, ...counts];
}

async function main() {
  const sessions = [];
  for (const file of fs.globSync("sessions/**/rollout-*.jsonl")) {
    // A truncated rollout must not obscure measurements from other passes.
    sessions.push(await usage(file).catch(() => null));
  }
  const invocations = fs.existsSync("invocations")
    ? fs.readFileSync("invocations", "utf8").split("\n").slice(0, -1)
    : [];
  console.log(JSON.stringify({ invocations, sessions }));
}

main();
