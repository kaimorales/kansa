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
  if (!model || !totals) throw new Error("Incomplete Codex session");
  return [model, totals.input_tokens, totals.cached_input_tokens, totals.output_tokens];
}

async function main() {
  const sessions = [];
  for (const file of fs.globSync("sessions/**/rollout-*.jsonl")) {
    sessions.push(await usage(file));
  }
  console.log(JSON.stringify(sessions));
}

main();
