use crate::config::BackendKind;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Read, Seek, Write};
use std::path::Path;
use std::process::{Command, Stdio};

pub const REVIEW_JSON_SCHEMA: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "required": ["summary", "verdict", "findings"],
  "properties": {
    "summary": {
      "type": "string",
      "description": "Concise 2-4 sentence assessment of the PR."
    },
    "verdict": {
      "type": "string",
      "enum": ["approve", "comment", "request_changes"]
    },
    "findings": {
      "type": "array",
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": ["path", "line", "severity", "confidence", "title", "body", "suggestion","source_line"],
        "properties": {
          "path": { "type": "string", "description": "Repo-relative POSIX path, e.g. src/auth.rs" },
          "line": { "type": "integer", "minimum": 1, "description": "1-based line number in the new version of the file" },
          "severity": { "type": "string", "enum": ["critical", "high", "medium", "low"] },
          "confidence": { "type": "number", "minimum": 0, "maximum": 1 },
          "title": { "type": "string" },
          "body": { "type": "string" },
          "source_line": {"type":["string","null"],"description":"Exact single line copied from the reviewed version at this location, without the diff prefix. Use null only if unavailable."},
          "suggestion": { "type": ["string","null"] }
        }
      }
    }
  }
}"#;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ReviewOutput {
    pub summary: String,
    pub verdict: String,
    pub findings: Vec<Finding>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Finding {
    pub path: String,
    #[serde(deserialize_with = "number")]
    pub line: u32,
    pub severity: String,
    #[serde(deserialize_with = "number")]
    pub confidence: f64,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub suggestion: Option<String>,
    #[serde(default)]
    pub source_line: Option<String>,
}

// Some local CLIs quote JSON numbers even under a schema. Accept exact
// numeric strings only, then apply the same range checks as native values.
fn number<'de, T, D>(de: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let v = serde_json::Value::deserialize(de)?;
    match v {
        serde_json::Value::String(value) => serde_json::from_str(&value),
        _ => serde_json::from_value(v),
    }
    .map_err(serde::de::Error::custom)
}

#[derive(Debug, Clone)]
pub struct RunnerSpec {
    pub backend: BackendKind,
    pub bin: String,
    pub model: String,
    pub effort: Option<String>,
    pub timeout_secs: u64,
    pub custom_command: Vec<String>,
}

pub fn ensure_schema_file(data_dir: &Path) -> Result<std::path::PathBuf> {
    fs::create_dir_all(data_dir)?;
    let path = data_dir.join("review-schema.json");
    fs::write(&path, REVIEW_JSON_SCHEMA)
        .with_context(|| format!("failed to write {}", path.display()))?;
    Ok(path)
}

pub fn run_reviewer(
    spec: &RunnerSpec,
    worktree: &Path,
    prompt: &str,
    schema_path: &Path,
    prompt_file: &Path,
) -> Result<ReviewOutput> {
    fs::write(prompt_file, prompt)?;

    let raw_stdout = match spec.backend {
        BackendKind::Agy => run_agy(spec, worktree, prompt, schema_path)?,
        BackendKind::Codex => run_codex(spec, worktree, prompt, schema_path)?,
        BackendKind::Claude => run_claude(spec, worktree, prompt)?,
        BackendKind::Custom => run_custom(spec, worktree, prompt_file, schema_path)?,
    };

    parse_review_output(&raw_stdout).context("invalid structured review from backend")
}

// Use files instead of blocking on pipes. A verbose CLI cannot deadlock the
// parent or keep it waiting for EOF from an inherited pipe after a timeout.
fn execute(cmd: &mut Command, seconds: u64, input: Option<&str>) -> Result<String> {
    use std::time::{Duration, Instant};
    let mut stdout = tempfile::tempfile()?;
    cmd.stdout(stdout.try_clone()?).stderr(Stdio::null());
    if let Some(input) = input {
        let mut file = tempfile::tempfile()?;
        file.write_all(input.as_bytes())?;
        file.rewind()?;
        cmd.stdin(file);
    } else {
        cmd.stdin(Stdio::null());
    }
    let started = Instant::now();
    let mut child = cmd
        .spawn()
        .with_context(|| format!("Cannot start {:?}", cmd.get_program()))?;
    loop {
        if let Some(status) = child.try_wait()? {
            anyhow::ensure!(
                status.success(),
                "{:?} exited with {status}. Check authentication and model settings.",
                cmd.get_program()
            );
            break;
        }
        if started.elapsed() >= Duration::from_secs(seconds) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Review timed out after {seconds}s");
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    anyhow::ensure!(
        stdout.metadata()?.len() <= 4 * 1024 * 1024,
        "Review exceeds 4 MiB"
    );
    stdout.rewind()?;
    let mut raw = String::new();
    stdout.take(4 * 1024 * 1024).read_to_string(&mut raw)?;
    Ok(raw)
}

fn run_agy(spec: &RunnerSpec, worktree: &Path, prompt: &str, schema_path: &Path) -> Result<String> {
    let mut cmd = Command::new(&spec.bin);
    cmd.current_dir(worktree)
        .arg("-p")
        .arg(prompt)
        .arg("--model")
        .arg(&spec.model)
        .arg("--output-format")
        .arg("json")
        .arg("--json-schema")
        .arg(schema_path)
        .arg("--print-timeout")
        .arg(format!("{}s", spec.timeout_secs))
        .arg("--disable-slash-commands")
        .stdin(Stdio::null());

    if let Some(ref effort) = spec.effort {
        if !effort.trim().is_empty() {
            cmd.arg("--effort").arg(effort.trim());
        }
    }

    execute(&mut cmd, spec.timeout_secs, None)
}

fn run_codex(
    spec: &RunnerSpec,
    worktree: &Path,
    prompt: &str,
    schema_path: &Path,
) -> Result<String> {
    let mut cmd = Command::new(&spec.bin);
    cmd.current_dir(worktree).arg("exec");
    if spec.model != "default" {
        cmd.args(["--model", &spec.model]);
    }
    if let Some(effort) = spec.effort.as_ref().filter(|s| !s.trim().is_empty()) {
        cmd.arg("-c").arg(format!(
            "model_reasoning_effort={}",
            serde_json::to_string(effort)?
        ));
    }
    cmd.arg("--output-schema")
        .arg(schema_path)
        .args(["--sandbox", "read-only", "-"]);
    execute(&mut cmd, spec.timeout_secs, Some(prompt))
}

fn run_claude(spec: &RunnerSpec, worktree: &Path, prompt: &str) -> Result<String> {
    let mut cmd = Command::new(&spec.bin);
    cmd.current_dir(worktree).args([
        "-p",
        prompt,
        "--output-format",
        "json",
        "--json-schema",
        REVIEW_JSON_SCHEMA,
    ]);
    if spec.model != "default" {
        cmd.args(["--model", &spec.model]);
    }
    execute(&mut cmd, spec.timeout_secs, None)
}

fn run_custom(
    spec: &RunnerSpec,
    worktree: &Path,
    prompt_file: &Path,
    schema_path: &Path,
) -> Result<String> {
    if spec.custom_command.is_empty() {
        bail!("backend = \"custom\" requires non-empty custom_command");
    }
    let replace = |s: &str| {
        s.replace("{prompt_file}", &prompt_file.to_string_lossy())
            .replace("{schema_file}", &schema_path.to_string_lossy())
            .replace("{worktree}", &worktree.to_string_lossy())
    };
    let program = replace(&spec.custom_command[0]);
    let args: Vec<String> = spec.custom_command[1..]
        .iter()
        .map(|a| replace(a))
        .collect();
    execute(
        Command::new(&program).current_dir(worktree).args(&args),
        spec.timeout_secs,
        None,
    )
}

pub fn parse_review_output(raw: &str) -> Result<ReviewOutput> {
    let out = decode(raw)?;
    fn text(s: &str) -> bool {
        !s.trim().is_empty()
            && !s
                .chars()
                .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    }
    anyhow::ensure!(
        text(&out.summary)
            && matches!(
                out.verdict.as_str(),
                "approve" | "comment" | "request_changes"
            ),
        "Invalid summary or verdict"
    );
    for f in &out.findings {
        anyhow::ensure!(
            matches!(f.severity.as_str(), "critical" | "high" | "medium" | "low")
                && (0.0..=1.0).contains(&f.confidence)
                && f.line > 0
                && text(&f.title)
                && text(&f.body)
                && text(&f.path)
                && !f.path.starts_with(['/', char::from(92)])
                && !f.path.split(['/', char::from(92)]).any(|part| part == "..")
                && f.suggestion
                    .as_deref()
                    .is_none_or(|s| s.is_empty() || text(s)),
            "Invalid finding in reviewer output"
        );
    }
    Ok(out)
}
fn decode(raw: &str) -> Result<ReviewOutput> {
    let trimmed = raw.trim();
    if let Ok(direct) = serde_json::from_str::<ReviewOutput>(trimmed) {
        return Ok(direct);
    }

    // Handle CLI JSON envelopes (agy: {"response": "..."}, claude: {"structured_output": ..., "result": "..."}).
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
        if let Some(so) = val.get("structured_output") {
            if let Ok(parsed) = serde_json::from_value::<ReviewOutput>(so.clone()) {
                return Ok(parsed);
            }
        }
        for key in ["response", "result", "output", "text"] {
            if let Some(inner) = val.get(key) {
                if inner.is_object() {
                    if let Ok(parsed) = serde_json::from_value::<ReviewOutput>(inner.clone()) {
                        return Ok(parsed);
                    }
                } else if let Some(s) = inner.as_str() {
                    if let Ok(parsed) = extract_json_object(s) {
                        return Ok(parsed);
                    }
                }
            }
        }
    }

    extract_json_object(trimmed)
}

fn extract_json_object(text: &str) -> Result<ReviewOutput> {
    let trimmed = text.trim();
    if let Ok(direct) = serde_json::from_str::<ReviewOutput>(trimmed) {
        return Ok(direct);
    }
    // Strip markdown code fences if present.
    if let Some(start) = trimmed.find("```") {
        let rest = &trimmed[start + 3..];
        let body = rest
            .strip_prefix("json")
            .unwrap_or(rest)
            .trim_start_matches(['\r', '\n']);
        if let Some(end) = body.rfind("```") {
            if let Ok(parsed) = serde_json::from_str::<ReviewOutput>(body[..end].trim()) {
                return Ok(parsed);
            }
        }
    }
    // Last-resort balanced brace extraction.
    if let (Some(first), Some(last)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if first < last {
            if let Ok(parsed) = serde_json::from_str::<ReviewOutput>(&trimmed[first..=last]) {
                return Ok(parsed);
            }
        }
    }
    bail!("could not locate valid ReviewOutput JSON")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_agy_json_envelope() {
        let raw = r#"{
          "conversation_id": "abc",
          "status": "SUCCESS",
          "response": "{\"summary\":\"Looks solid overall.\",\"verdict\":\"approve\",\"findings\":[]}"
        }"#;
        let out = parse_review_output(raw).unwrap();
        assert_eq!(out.verdict, "approve");
        assert!(out.findings.is_empty());
    }

    #[test]
    fn parses_fenced_json_inside_envelope() {
        let raw = r#"{
          "status": "SUCCESS",
          "response": "```json\n{\"summary\":\"Found 1 bug\",\"verdict\":\"request_changes\",\"findings\":[{\"path\":\"src/lib.rs\",\"line\":42,\"severity\":\"high\",\"confidence\":0.92,\"title\":\"Null deref\",\"body\":\"Unchecked unwrap\"}]}\n```"
        }"#;
        let out = parse_review_output(raw).unwrap();
        assert_eq!(out.findings.len(), 1);
        assert_eq!(out.findings[0].line, 42);
        assert_eq!(out.findings[0].severity, "high");
    }
}
#[cfg(test)]
mod validation {
    use super::*;
    #[test]
    fn rejects_incomplete_or_invalid_structured_reviews() {
        let mut sample: serde_json::Value =
            serde_json::from_str(include_str!("../examples/review.json")).unwrap();
        for (field, value) in [
            ("line", serde_json::json!(0)),
            ("confidence", serde_json::json!(1.1)),
            ("severity", "urgent".into()),
            ("path", "../outside".into()),
        ] {
            let mut other = sample.clone();
            other["findings"][0][field] = value;
            assert!(parse_review_output(&other.to_string()).is_err());
        }
        sample.as_object_mut().unwrap().remove("findings");
        assert!(parse_review_output(&sample.to_string()).is_err());
    }
    #[test]
    #[cfg(unix)]
    fn times_out_a_blocked_backend() {
        assert!(execute(Command::new("sleep").arg("10"), 0, None)
            .unwrap_err()
            .to_string()
            .contains("timed out"));
    }
}
