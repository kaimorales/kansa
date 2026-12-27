use crate::config::BackendKind;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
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
        "required": ["path", "line", "severity", "confidence", "title", "body"],
        "properties": {
          "path": { "type": "string", "description": "Repo-relative POSIX path, e.g. src/auth.rs" },
          "line": { "type": "integer", "minimum": 1, "description": "1-based line number in the new version of the file" },
          "severity": { "type": "string", "enum": ["critical", "high", "medium", "low"] },
          "confidence": { "type": "number", "minimum": 0, "maximum": 1 },
          "title": { "type": "string" },
          "body": { "type": "string" },
          "suggestion": { "type": "string" }
        }
      }
    }
  }
}"#;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ReviewOutput {
    pub summary: String,
    pub verdict: String,
    #[serde(default)]
    pub findings: Vec<Finding>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Finding {
    pub path: String,
    pub line: u32,
    pub severity: String,
    pub confidence: f64,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub suggestion: Option<String>,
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

    parse_review_output(&raw_stdout).with_context(|| {
        let preview: String = raw_stdout.chars().take(600).collect();
        format!("failed to parse structured review JSON from output: {preview}")
    })
}

fn run_agy(
    spec: &RunnerSpec,
    worktree: &Path,
    prompt: &str,
    schema_path: &Path,
) -> Result<String> {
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

    let out = cmd
        .output()
        .with_context(|| format!("failed to spawn agy binary `{}`", spec.bin))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        bail!(
            "agy exited with {}: stderr={} stdout={}",
            out.status,
            stderr.trim(),
            stdout.chars().take(400).collect::<String>()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn run_codex(
    spec: &RunnerSpec,
    worktree: &Path,
    prompt: &str,
    schema_path: &Path,
) -> Result<String> {
    let mut cmd = Command::new(&spec.bin);
    cmd.current_dir(worktree)
        .args(["exec", "--model", &spec.model, "--output-schema"])
        .arg(schema_path)
        .args(["--sandbox", "read-only", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn codex binary `{}`", spec.bin))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(prompt.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!(
            "codex exited with {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn run_claude(spec: &RunnerSpec, worktree: &Path, prompt: &str) -> Result<String> {
    let out = Command::new(&spec.bin)
        .current_dir(worktree)
        .args([
            "-p",
            prompt,
            "--model",
            &spec.model,
            "--output-format",
            "json",
            "--json-schema",
            REVIEW_JSON_SCHEMA,
        ])
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("failed to spawn claude binary `{}`", spec.bin))?;
    if !out.status.success() {
        bail!(
            "claude exited with {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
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
    let args: Vec<String> = spec.custom_command[1..].iter().map(|a| replace(a)).collect();
    let out = Command::new(&program)
        .current_dir(worktree)
        .args(&args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("failed to spawn custom reviewer `{}`", program))?;
    if !out.status.success() {
        bail!(
            "custom reviewer exited with {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn parse_review_output(raw: &str) -> Result<ReviewOutput> {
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
