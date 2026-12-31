mod opencode;
use crate::config::BackendKind;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

mod diagnostics;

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
#[serde(deny_unknown_fields)]
pub struct ReviewOutput {
    #[serde(default, skip_serializing, deserialize_with = "dispositions")]
    pub dispositions: Option<Vec<crate::panel::audit::Disposition>>,
    #[serde(skip)]
    pub pruned: Vec<crate::panel::audit::Pruned>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "questions"
    )]
    pub questions: Option<Vec<crate::adaptive::Question>>,
    pub summary: String,
    pub verdict: String,
    #[serde(deserialize_with = "objects")]
    pub findings: Vec<Finding>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "examples"
    )]
    pub traces: Vec<crate::trace::Example>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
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

// Serde also accepts positional arrays for structs by default. Reject those
// even in nested CLI envelopes, so field names cannot silently go missing.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct Fields<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Fields<T> {
            type Value = Object<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<Self::Value, A::Error> {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Object)
            }
        }
        de.deserialize_map(Fields(std::marker::PhantomData))
    }
}

fn objects<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    de: D,
) -> Result<Vec<T>, D::Error> {
    let rows = Vec::<Object<T>>::deserialize(de)?;
    Ok(rows.into_iter().map(|Object(row)| row).collect())
}

fn dispositions<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<Vec<crate::panel::audit::Disposition>>, D::Error> {
    objects(de).map(Some)
}

fn questions<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<Vec<crate::adaptive::Question>>, D::Error> {
    objects(de).map(Some)
}

// Absence uses the legacy response format. An explicit empty array does
// not satisfy any assigned check, or belong to the legacy schema.
fn examples<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Vec<crate::trace::Example>, D::Error> {
    let rows = objects(de)?;
    if rows.is_empty() || rows.len() > 3 {
        return Err(serde::de::Error::custom("expected one to three examples"));
    }
    Ok(rows)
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
) -> Result<(ReviewOutput, String)> {
    fs::write(prompt_file, prompt).map_err(crate::process::not_launched)?;

    let raw_stdout = match spec.backend {
        BackendKind::Agy => run_agy(spec, worktree, prompt, schema_path)?,
        BackendKind::Codex => run_codex(spec, worktree, prompt, schema_path)?,
        BackendKind::Claude => run_claude(spec, worktree, prompt, schema_path)?,
        BackendKind::Opencode => opencode::run(spec, worktree, prompt, schema_path)?,
        BackendKind::Custom => run_custom(spec, worktree, prompt_file, schema_path)?,
    };

    let out =
        parse_review_output(&raw_stdout).map_err(|e| invalid_response(spec, &raw_stdout, e))?;
    Ok((out, raw_stdout))
}

pub fn invalid_response(spec: &RunnerSpec, raw: &str, error: anyhow::Error) -> anyhow::Error {
    if spec.backend == BackendKind::Custom {
        if let Some(dir) = std::env::var_os("KANSA_DEBUG_DIR") {
            // A concurrent primary failure can discard the worker error.
            // Report either capture outcome even with tracing disabled.
            use std::io::Write;
            let notice = match diagnostics::save(Path::new(&dir), raw) {
                Ok(path) => format!("Raw backend output saved to {}", path.display()),
                Err(e) => format!("Cannot save raw backend output in KANSA_DEBUG_DIR ({e})"),
            };
            let _ = writeln!(std::io::stderr().lock(), "{notice}");
        }
    }
    error.context("invalid structured review from backend")
}

const MAX_OUTPUT: u64 = 4 * 1024 * 1024;

fn execute(cmd: &mut Command, seconds: u64, input: Option<&str>) -> Result<String> {
    let out = crate::process::run(
        cmd,
        input.map(str::as_bytes),
        std::time::Duration::from_secs(seconds),
        MAX_OUTPUT,
    )?;
    anyhow::ensure!(
        out.status.success(),
        "{:?} exited with {}. Check authentication and model settings.",
        cmd.get_program(),
        out.status
    );
    String::from_utf8(out.stdout).context("Reviewer output was not UTF-8")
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
    let build_cmd = || -> Result<Command> {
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
        Ok(cmd)
    };
    let mut cmd = build_cmd()?;
    let out = crate::process::run(
        &mut cmd,
        Some(prompt.as_bytes()),
        std::time::Duration::from_secs(spec.timeout_secs),
        MAX_OUTPUT,
    )?;
    if out.status.success() {
        return String::from_utf8(out.stdout).context("Reviewer output was not UTF-8");
    }
    let mut last_out = out;
    for attempt in 1..=2 {
        let stderr_low = String::from_utf8_lossy(&last_out.stderr).to_ascii_lowercase();
        let stdout_low = String::from_utf8_lossy(&last_out.stdout).to_ascii_lowercase();
        if !stderr_low.contains("cybersecurity risk") && !stdout_low.contains("cybersecurity risk")
        {
            break;
        }
        tracing::warn!(model = %spec.model, attempt, "codex flagged possible cybersecurity risk; retrying with neutral framing");
        std::thread::sleep(std::time::Duration::from_secs(2));
        let retry_prompt = format!(
            "Context: routine benign software-engineering pull-request code review for a repository maintainer. Focus on source-level correctness, types, API contracts, resource handling, and concrete code fixes.\n\n{prompt}"
        );
        let mut retry_cmd = build_cmd()?;
        // The first Codex invocation already ran; never classify a retry launch failure as unlaunched.
        last_out = crate::process::run(
            &mut retry_cmd,
            Some(retry_prompt.as_bytes()),
            std::time::Duration::from_secs(spec.timeout_secs),
            MAX_OUTPUT,
        )
        .map_err(|e| anyhow::anyhow!("{e:#}"))?;
        if last_out.status.success() {
            return String::from_utf8(last_out.stdout).context("Reviewer output was not UTF-8");
        }
    }
    anyhow::bail!(
        "{:?} exited with {}. Check authentication and model settings.",
        cmd.get_program(),
        last_out.status
    );
}

fn run_claude(
    spec: &RunnerSpec,
    worktree: &Path,
    prompt: &str,
    schema_path: &Path,
) -> Result<String> {
    let schema = fs::read_to_string(schema_path).map_err(crate::process::not_launched)?;
    let mut cmd = Command::new(&spec.bin);
    cmd.current_dir(worktree).args([
        "-p",
        prompt,
        "--output-format",
        "json",
        "--json-schema",
        &schema,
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
        return Err(crate::process::not_launched(anyhow::anyhow!(
            "backend = \"custom\" requires non-empty custom_command"
        )));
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
    let out = decode(raw).map_err(|e| match diagnostics::describe(raw) {
        Some(fields) => e.context(fields),
        None => e,
    })?;
    fn text(s: &str) -> bool {
        !s.trim().is_empty()
            && !s
                .chars()
                .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    }
    anyhow::ensure!(text(&out.summary), "summary: expected nonempty text");
    anyhow::ensure!(
        matches!(
            out.verdict.as_str(),
            "approve" | "comment" | "request_changes"
        ),
        "verdict: expected approve, comment or request_changes"
    );
    // Bound source verification independently of the byte limit.
    anyhow::ensure!(out.findings.len() <= 256, "findings: maximum 256 entries");
    for (i, f) in out.findings.iter().enumerate() {
        anyhow::ensure!(
            matches!(f.severity.as_str(), "critical" | "high" | "medium" | "low"),
            "findings[{i}].severity: expected critical, high, medium or low"
        );
        anyhow::ensure!(
            (0.0..=1.0).contains(&f.confidence),
            "findings[{i}].confidence: expected 0 to 1"
        );
        anyhow::ensure!(
            f.line > 0,
            "findings[{i}].line: expected a positive integer"
        );
        anyhow::ensure!(
            text(&f.title),
            "findings[{i}].title: expected nonempty text"
        );
        anyhow::ensure!(text(&f.body), "findings[{i}].body: expected nonempty text");
        anyhow::ensure!(
            text(&f.path)
                && f.path.trim() == f.path
                && !f.path.chars().any(char::is_control)
                && !f.path.contains('\\')
                && !f
                    .path
                    .split('/')
                    .any(|part| part.is_empty() || part == "..")
                && !matches!(f.path.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', ..]),
            "findings[{i}].path: expected a repo-relative POSIX path"
        );
        anyhow::ensure!(
            f.source_line
                .as_deref()
                .is_none_or(|s| !s.chars().any(|c| c.is_control() && c != '\t')),
            "findings[{i}].source_line: expected one line"
        );
        anyhow::ensure!(
            f.suggestion
                .as_deref()
                .is_none_or(|s| s.is_empty() || text(s)),
            "findings[{i}].suggestion: invalid text"
        );
    }
    Ok(out)
}

// Decode the actual object, never an arbitrary JSON substring of a log,
// array, incomplete response or error message. Typed fields preserve serde's
// duplicate-key checks even when the result is nested in a CLI envelope.
#[derive(Default, Deserialize)]
#[serde(untagged)]
enum Payload {
    Review(Object<ReviewOutput>),
    Text(String),
    #[default]
    #[serde(skip)]
    Missing,
}

#[derive(Deserialize)]
struct Envelope {
    #[serde(default)]
    is_error: bool,
    error: Option<serde_json::Value>,
    status: Option<String>,
    subtype: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    structured_output: Payload,
    #[serde(default, alias = "output", alias = "text", alias = "response")]
    result: Payload,
    #[serde(flatten)]
    extra: std::collections::HashMap<String, serde::de::IgnoredAny>,
}

fn unfence(raw: &str) -> &str {
    let text = raw.trim();
    if let Some(inner) = text.strip_prefix("```").and_then(|s| s.strip_suffix("```")) {
        inner.strip_prefix("json").unwrap_or(inner).trim()
    } else {
        text
    }
}

fn decode(raw: &str) -> Result<ReviewOutput> {
    let text = unfence(raw);
    anyhow::ensure!(!text.is_empty(), "Reviewer returned no output");
    if let Ok(Object(direct)) = serde_json::from_str::<Object<ReviewOutput>>(text) {
        return Ok(direct);
    }

    // A serde diagnostic can quote an entire malformed model answer. Keep
    // only its location in daemon logs and persisted retry diagnostics.
    let malformed = |err: serde_json::Error| {
        anyhow::anyhow!(
            "Expected one complete review object (line {}, column {})",
            err.line(),
            err.column()
        )
    };
    let env: Envelope = serde_json::from_str(text).map_err(malformed)?;
    anyhow::ensure!(
        !env.is_error
            && env.error.is_none()
            && !env
                .kind
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("error"))
            && [env.status, env.subtype]
                .into_iter()
                .flatten()
                .all(|s| matches!(
                    s.to_ascii_lowercase().as_str(),
                    "success" | "ok" | "completed"
                ))
            && ![
                "summary",
                "verdict",
                "findings",
                "questions",
                "dispositions"
            ]
            .iter()
            .any(|k| env.extra.contains_key(*k)),
        "Reviewer returned an unsuccessful or ambiguous result"
    );
    // Claude may also include a prose result alongside structured_output.
    // Never fall back to that text if structured_output is malformed.
    let payload = match env.structured_output {
        Payload::Missing => env.result,
        structured => structured,
    };
    match payload {
        Payload::Review(Object(review)) => Ok(review),
        Payload::Text(body) if unfence(&body).is_empty() => {
            bail!("Reviewer returned an empty response without a structured review")
        }
        Payload::Text(body) => Ok(serde_json::from_str::<Object<ReviewOutput>>(unfence(&body))
            .map_err(malformed)?
            .0),
        Payload::Missing => bail!("Missing structured review"),
    }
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
            ("path", " /outside".into()),
            ("path", "src/\ninvalid".into()),
            ("path", "C:/outside".into()),
            ("source_line", "first\nsecond".into()),
            ("extra", "unexpected".into()),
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

#[cfg(test)]
mod envelopes {
    use super::*;
    use serde_json::json;

    const VALID: &str = r#"{"summary":"OK","verdict":"approve","findings":[]}"#;

    #[test]
    fn accepts_whole_responses_and_prefers_claude_structured_output() {
        let review: serde_json::Value = serde_json::from_str(VALID).unwrap();
        for raw in [
            VALID.to_owned(),
            format!("```json\r\n{VALID}\r\n```"),
            json!({"type":"result", "subtype":"success", "is_error": false, "structured_output":review,"result":"plain text"}).to_string(),
            json!({"output":review}).to_string(),
            json!({"text":VALID}).to_string(),
        ] {
            assert_eq!(parse_review_output(&raw).unwrap().summary, "OK");
        }
    }

    #[test]
    fn rejects_failed_or_ambiguous_envelopes_even_if_they_contain_valid_json() {
        for raw in [
            json!({"type":"error", "result":VALID}),
            json!({"error":"quota", "result":VALID}),
            json!({"status":"FAILED", "response":VALID}),
            json!({"is_error": true,"structured_output":VALID}),
            json!({"subtype":"error_max_turns","structured_output":VALID}),
            json!({"status":"pending", "output":VALID}),
            json!({"response":VALID,"result":VALID}),
            json!({"structured_output":{"broken":true},"result":VALID}),
            json!({"structured_output":null,"result":VALID}),
            json!({"summary":"partial answer","response":VALID}),
            json!({"result":format!("Partial result: {VALID}")}),
            json!({"response":["OK","approve",[]]}),
            json!({"response":r#"["OK","approve",[]]"#}),
            json!({"summary":"check", "verdict":"comment", "findings":[["f",1,"high",1,"title","body"]]}),
        ] {
            assert!(parse_review_output(&raw.to_string()).is_err(), "{raw}");
        }
    }

    #[test]
    fn rejects_stray_or_duplicate_objects_and_fields() {
        let duplicate = VALID.replace("\"findings\":[]", "\"findings\":[{}],\"findings\":[]");
        for raw in [
            format!("backend failed: {VALID}"),
            format!("```json\n{VALID}\n```\ntrailing error"),
            format!("{VALID}{VALID}"),
            format!("[{VALID}]"),
            r#"["good", "approve", []]"#.to_string(),
            format!("{{\"response\":{duplicate}}}"),
            duplicate,
        ] {
            assert!(parse_review_output(&raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn distinguishes_empty_cli_results_from_a_clean_review() {
        assert!(parse_review_output("  \n")
            .unwrap_err()
            .to_string()
            .contains("no output"));
        for envelope in [
            json!({"status":"SUCCESS","response":"","denied_actions":["private-repository-text"]}),
            json!({"result":" \n "}),
            json!({"structured_output":"","result":VALID}),
        ] {
            let err = parse_review_output(&envelope.to_string())
                .unwrap_err()
                .to_string();
            assert!(err.contains("empty response"));
            assert!(!err.contains("private-repository-text"));
        }
        let complete = json!({"status":"SUCCESS","response":"","structured_output":VALID});
        assert!(parse_review_output(&complete.to_string()).is_ok());
    }

    #[test]
    fn malformed_answers_stay_out_of_daemon_diagnostics() {
        let envelope = json!({"result":r#"{"summary": "answer", "verdict": "approve", "findings": "private-repository-text"}"#});
        let error = parse_review_output(&envelope.to_string()).unwrap_err();
        assert!(!format!("{error:#}").contains("private-repository-text"));
    }

    #[test]
    fn caps_verification_work_independently_of_review_bytes() {
        let mut sample: serde_json::Value =
            serde_json::from_str(include_str!("../examples/review.json")).unwrap();
        let item = sample["findings"][0].clone();
        sample["findings"] = serde_json::Value::Array(vec![item; 257]);
        assert!(parse_review_output(&sample.to_string()).is_err());
        sample["findings"].as_array_mut().unwrap().pop();
        assert_eq!(
            parse_review_output(&sample.to_string())
                .unwrap()
                .findings
                .len(),
            256
        );
    }

    #[test]
    #[cfg(unix)]
    fn never_treats_failed_or_oversized_cli_output_as_a_review() {
        for body in [
            format!("printf '%s' '{VALID}'; exit 1"),
            format!("printf '%s' '{VALID}'; head -c 4194304 /dev/zero"),
            "printf '\\377'".to_owned(),
        ] {
            assert!(execute(Command::new("sh").args(["-c", &body]), 5, None).is_err());
        }
    }
}

#[cfg(test)]
mod diagnostics_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reports_multiple_missing_fields_without_model_text() {
        let finding = json!({"path":"f","line":1,"severity":"low","title":"t","body":"private-text","confidence":"0.8"});
        let mut bad = json!({"findings":[finding, finding, finding]});
        bad["findings"][2]
            .as_object_mut()
            .unwrap()
            .remove("severity");
        for raw in [
            bad.clone(),
            json!({"result":bad.to_string()}),
            json!({"structured_output":bad}),
        ] {
            let message = format!("{:#}", parse_review_output(&raw.to_string()).unwrap_err());
            for expected in [
                "summary: missing",
                "verdict: missing",
                "findings[2].severity: missing",
            ] {
                assert!(message.contains(expected), "{message}");
            }
            assert!(!message.contains("private-text"));
        }
    }

    #[test]
    fn empty_trace_array_names_the_rejected_field() {
        let raw = json!({"summary":"ok","verdict":"approve","findings":[],"traces":[]});
        assert!(parse_review_output(&raw.to_string())
            .unwrap_err()
            .to_string()
            .contains("traces"));
    }

    #[test]
    fn names_invalid_types_and_values() {
        let mut sample: serde_json::Value =
            serde_json::from_str(include_str!("../examples/review.json")).unwrap();
        for (key, value) in [
            ("line", json!("secret")),
            ("confidence", json!(1.5)),
            ("severity", json!("secret")),
            ("path", json!("../secret")),
        ] {
            let old = sample["findings"][0][key].take();
            sample["findings"][0][key] = value;
            let message = parse_review_output(&sample.to_string())
                .unwrap_err()
                .to_string();
            assert!(message.contains(&format!("findings[0].{key}")), "{message}");
            assert!(!message.contains("secret"));
            sample["findings"][0][key] = old;
        }
    }
}
