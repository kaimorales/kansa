//! OpenCode emits a stream of events, including tool output and intermediate
//! assistant messages. Only the final completed message is a review.
use super::{execute, RunnerSpec};
use anyhow::{bail, ensure, Context, Result};
use std::{fs, path::Path, process::Command};

pub(super) fn run(
    spec: &RunnerSpec,
    worktree: &Path,
    prompt: &str,
    schema: &Path,
) -> Result<String> {
    let mut cmd = Command::new(&spec.bin);
    // OpenCode also consults PWD when resolving the session directory.
    cmd.current_dir(worktree).env("PWD", worktree).args([
        "run",
        "--agent",
        "plan",
        "--format",
        "json",
        "--archived",
    ]);
    if spec.model != "default" {
        cmd.args(["--model", &spec.model]);
    }
    let request = format!(
        "{prompt}\n\nReturn only one JSON object matching this schema, without commentary:\n{}",
        fs::read_to_string(schema)?
    );
    let raw = execute(&mut cmd, spec.timeout_secs, Some(&request))?;
    final_message(&raw)
}

fn final_message(raw: &str) -> Result<String> {
    let mut active = String::new();
    let mut text = String::new();
    let mut finished = false;
    for (index, line) in raw.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let event: serde_json::Value = serde_json::from_str(line)
            .map_err(|_| anyhow::anyhow!("Invalid OpenCode event on line {}", index + 1))?;
        let kind = event["type"]
            .as_str()
            .context("Missing OpenCode event type")?;
        match kind {
            "error" => bail!("OpenCode reported an error"),
            "step_start" | "step_finish" | "text" => {
                let part = &event["part"];
                let id = part["messageID"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .context("Missing OpenCode message ID")?;
                if kind == "step_start" {
                    active = id.to_owned();
                    text.clear();
                    finished = false;
                    continue;
                }
                ensure!(id == active, "OpenCode event outside the active message");
                if kind == "step_finish" {
                    ensure!(
                        part["reason"] == "stop" || part["reason"] == "tool-calls",
                        "OpenCode did not finish the message successfully"
                    );
                    finished = part["reason"] == "stop";
                } else {
                    // A late text delta can follow step_finish during reconciliation.
                    text.push_str(
                        part["text"]
                            .as_str()
                            .context("Missing OpenCode text part")?,
                    );
                }
            }
            _ => {}
        }
    }
    ensure!(
        finished,
        "OpenCode did not finish the final message successfully"
    );
    ensure!(!text.trim().is_empty(), "Empty final OpenCode message");
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_only_final_message_and_includes_late_text() {
        let events = r#"{"type":"step_start","part":{"messageID":"a"}}
{"type":"text","part":{"messageID":"a","text":"draft"}}
{"type":"tool_use","part":{"text":"ignored"}}
{"type":"step_finish","part":{"messageID":"a","reason":"tool-calls"}}
{"type":"step_start","part":{"messageID":"b"}}
{"type":"text","part":{"messageID":"b","text":"re"}}
{"type":"step_finish","part":{"messageID":"b","reason":"stop"}}
{"type":"text","part":{"messageID":"b","text":"view"}}"#;
        assert_eq!(final_message(events).unwrap(), "review");
        for suffix in [
            r#"{"type":"error"}"#,
            "garbage",
            r#"{"type":"step_start","part":{"messageID":"c"}}
{"type":"text","part":{"messageID":"c","text":"partial"}}
{"type":"step_finish","part":{"messageID":"b","reason":"stop"}}"#,
            r#"{"type":"step_start"}"#,
            r#"{"type":"step_finish","part":{"messageID":"b","reason":"length"}}"#,
            r#"{"type":"step_finish","part":{"messageID":"c","reason":"stop"}}"#,
        ] {
            assert!(final_message(&format!("{events}\n{suffix}")).is_err());
        }
    }
}
