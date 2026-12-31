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
    let schema_text = fs::read_to_string(schema).map_err(crate::process::not_launched)?;
    let request = format!(
        "{prompt}\n\nReturn only one JSON object matching this schema, without commentary:\n{schema_text}"
    );
    let raw = execute(&mut cmd, spec.timeout_secs, Some(&request))?;
    final_message(&raw)
}

// Decode known fields directly so duplicate event types or message IDs
// cannot silently replace an error or attach text to the wrong message.
#[derive(serde::Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "sessionID")]
    session_id: Option<String>,
    part: Option<super::Object<Part>>,
}

#[derive(serde::Deserialize)]
struct Part {
    #[serde(rename = "sessionID")]
    session_id: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(rename = "messageID")]
    message_id: Option<String>,
    text: Option<String>,
    reason: Option<String>,
}

fn final_message(raw: &str) -> Result<String> {
    let mut started = std::collections::HashSet::new();
    let mut active = String::new();
    let mut session = None;
    let mut text = String::new();
    let mut finish = None;
    for (index, line) in raw.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let super::Object(event): super::Object<Event> = serde_json::from_str(line)
            .map_err(|_| anyhow::anyhow!("Invalid OpenCode event on line {}", index + 1))?;
        let part_session = event.part.as_ref().and_then(|p| p.0.session_id.as_ref());
        for id in event.session_id.as_ref().into_iter().chain(part_session) {
            ensure!(
                !id.is_empty() && session.get_or_insert_with(|| id.clone()) == id,
                "Mixed OpenCode sessions"
            );
        }
        let kind = event.kind.as_str();
        if let Some(t) = event.part.as_ref().and_then(|p| p.0.kind.as_deref()) {
            ensure!(
                matches!(
                    (kind, t),
                    ("step_start", "step-start")
                        | ("step_finish", "step-finish")
                        | ("text", "text")
                        | ("tool_use", "tool")
                        | ("reasoning", "reasoning")
                ),
                "OpenCode event and part type disagree"
            );
        }
        match kind {
            "error" => bail!("OpenCode reported an error"),
            "step_start" | "step_finish" | "text" => {
                let super::Object(part) = event.part.context("Missing OpenCode event part")?;
                let id = part
                    .message_id
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .context("Missing OpenCode message ID")?;
                if kind == "step_start" {
                    ensure!(
                        active.is_empty() || finish.is_some(),
                        "Incomplete OpenCode step"
                    );
                    ensure!(
                        started.insert(id.to_owned()),
                        "Duplicate OpenCode step start"
                    );
                    active = id.to_owned();
                    text.clear();
                    finish = None;
                    continue;
                }
                ensure!(id == active, "OpenCode event outside the active message");
                if kind == "step_finish" {
                    ensure!(
                        matches!(part.reason.as_deref(), Some("stop" | "tool-calls")),
                        "OpenCode did not finish the message successfully"
                    );
                    ensure!(finish.is_none(), "Duplicate OpenCode step completion");
                    finish = part.reason;
                } else {
                    // A late text delta can follow step_finish during reconciliation.
                    text.push_str(part.text.as_deref().context("Missing OpenCode text part")?);
                }
            }
            "retry" => {
                // A retry abandons the current attempt. Its text and stop
                // cannot satisfy a later attempt, even if the CLI exits zero.
                active.clear();
                finish = None;
                text.clear();
            }
            "tool_use" | "reasoning" | "background_wait" => {}
            _ => bail!("Unknown OpenCode event on line {}", index + 1),
        }
    }
    ensure!(
        finish.as_deref() == Some("stop"),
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
        let recovered = format!(
            r#"{events}
{{"type":"retry"}}
{{"type":"step_start","part":{{"messageID":"next"}}}}
{{"type":"text","part":{{"messageID":"next","text":"fresh"}}}}
{{"type":"step_finish","part":{{"messageID":"next","reason":"stop"}}}}"#
        );
        assert_eq!(final_message(&recovered).unwrap(), "fresh");
        let interrupted = events.replace(
            r#"{"type":"step_finish","part":{"messageID":"a","reason":"tool-calls"}}"#,
            "",
        );
        assert!(final_message(&interrupted).is_err());
        let mixed = events
            .replace(r#"{"type":"text""#, r#"{"sessionID":"a","type":"text""#)
            .replace(
                r#"{"type":"step_start""#,
                r#"{"sessionID":"b","type":"step_start""#,
            );
        assert!(final_message(&mixed).is_err());
        let nested = events
            .replace(r#""messageID":"a""#, r#""sessionID":"s1","messageID":"a""#)
            .replace(r#""messageID":"b""#, r#""sessionID":"s2","messageID":"b""#);
        assert!(final_message(&nested).is_err());
        let conflicting = events.replace(
            r#""part":{"messageID""#,
            r#""sessionID":"s1","part":{"sessionID":"s2","messageID""#,
        );
        assert!(final_message(&conflicting).is_err());
        for suffix in [
            r#"{"type":"error"}"#,
            r#"{"type":"error","type":"tool_use"}"#,
            r#"{"type":"step_finish","part":{"messageID":"c","messageID":"b","reason":"stop"}}"#,
            r#"{"type":"step_start","part":{"messageID":"c"}}
{"type":"text","part":{"messageID":"c","text":"draft"}}
{"type":"step_finish","part":{"messageID":"c","reason":"tool-calls"}}
{"type":"step_finish","part":{"messageID":"c","reason":"stop"}}"#,
            r#"{"type":"step_start","part":{"messageID":"b"}}
{"type":"text","part":{"messageID":"b","text":"replacement"}}
{"type":"step_finish","part":{"messageID":"b","reason":"stop"}}"#,
            r#"{"type":"tool_use","part":{"type":"step-start","messageID":"next"}}"#,
            r#"{"type":"unexpected"}"#,
            r#"{"type":"retry"}"#,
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
