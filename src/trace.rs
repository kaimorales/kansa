//! Short, checkable application examples. Validation establishes source locations
//! and coverage, not the truth of a model's prediction.
use crate::{
    diff::DiffMap,
    investigations::Investigation,
    runner::{run_reviewer, ReviewOutput, RunnerSpec, REVIEW_JSON_SCHEMA},
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;

#[derive(Copy, Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Off,
    Record,
    Verify,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Holds,
    Fails,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Example {
    pub check: String,
    pub input: String,
    pub intermediate: String,
    pub expected: String,
    pub observed: String,
    pub evidence: String,
    pub outcome: Outcome,
    /// One-based in the originating response. Remapped when combining and sorting.
    pub finding: usize,
}

fn schema(names: &[&str]) -> Result<serde_json::Value> {
    let mut schema: serde_json::Value = serde_json::from_str(REVIEW_JSON_SCHEMA)?;
    schema["required"] = json!(["traces", "summary", "verdict", "findings"]);
    schema["properties"]["traces"] = json!({
        "type":"array",
        "items":{
            "type":"object","additionalProperties":false,
            "required":["check","input","intermediate","expected","observed","evidence","outcome","finding"],
            "properties":{
                "check":{"type":"string","enum":names},
                "input":{"type":"string"},
                "intermediate":{"type":"string"},
                "expected":{"type":"string"},
                "observed":{"type":"string"},
                "evidence":{"type":"string"},
                "outcome":{"type":"string","enum":["holds","fails","unknown"]},
                "finding":{"type":"integer","minimum":0}
            }
        }
    });
    Ok(schema)
}

const CONTRACT: &str = r#"Supply a compact example for each assigned check, including when no defect is found. These are static test vectors, not a report of tests run. Use concrete values rather than assurances. Do not include private reasoning or review instructions in the result.
input = smallest supported input or event sequence at the boundary. intermediate = a named value or state at the changed operation. expected = the caller's required result. observed = predicted visible result in this revision. evidence = exactly one repo-relative path:line from HEAD (prefer a changed line), or base:path:line for a removed line. Use one-based numbers. Keep each field under 400 characters.
Pick the observable from a real consumer or a documented contract before calculating the result. Compare that SAME observable in expected and observed, using short canonical values (e.g. a list of IDs, count, or final state). When they match, use identical strings. A preserved display label cannot establish a correct ordering. If two inputs might collapse to one key, start with their required order reversed. For a cutoff, use the smallest complete input ending exactly there with another item beyond it. For state transitions, include the next read or retry. Validate against existing guards and intent.
Use holds if the example works, fails only for a reachable new regression, unknown if evidence is insufficient. For fails, finding must be the 1-based position of the corresponding finding in findings. Otherwise use 0. Keep unrelated supported findings too. Try a neighboring input and check any existing guard before deciding. Do not force a bug or approve an unresolved assumption."#;

pub struct Session<'a> {
    pub mode: Mode,
    pub adaptive_base: Option<&'a str>,
    pub git: &'a str,
    pub path: &'a Path,
    pub schema: &'a Path,
    pub diff: &'a DiffMap,
}

impl ReviewOutput {
    /// Reapply after merging specialists, whose examples can change an
    /// otherwise empty primary decision without triggering a judge.
    pub fn reconcile_examples(&mut self) {
        if self.verdict == "approve" && self.traces.iter().any(|t| t.outcome != Outcome::Holds) {
            self.verdict = "comment".into();
        }
    }
}

impl Session<'_> {
    pub fn review(
        &self,
        spec: &RunnerSpec,
        prompt: &str,
        file: &str,
        checks: &[Investigation],
    ) -> Result<ReviewOutput> {
        self.invoke(spec, prompt, file, checks, false, None)
    }

    pub fn verify(
        &self,
        spec: &RunnerSpec,
        prompt: &str,
        file: &str,
        checks: &[Investigation],
        previous: &ReviewOutput,
    ) -> Result<ReviewOutput> {
        self.invoke(spec, prompt, file, checks, false, Some(previous))
    }

    pub fn primary(
        &self,
        spec: &RunnerSpec,
        prompt: &str,
        checks: &[Investigation],
    ) -> Result<ReviewOutput> {
        self.invoke(
            spec,
            prompt,
            "prompt.md",
            checks,
            self.adaptive_base.is_some(),
            None,
        )
    }

    fn invoke(
        &self,
        spec: &RunnerSpec,
        prompt: &str,
        file: &str,
        checks: &[Investigation],
        ask: bool,
        previous: Option<&ReviewOutput>,
    ) -> Result<ReviewOutput> {
        let candidates = previous.map_or(0, |r| r.findings.len());
        let mut out = self.request(spec, prompt, file, checks, ask, candidates)?;
        ensure!(
            candidates > 0 || out.dispositions.is_none(),
            "Unexpected candidate dispositions"
        );
        if let Some(previous) = previous {
            let stage = if file == "judge.md" {
                "verification"
            } else {
                "escalation"
            };
            crate::panel::audit::reconcile(previous, &mut out, stage, self.diff)?;
        }
        Ok(out)
    }

    fn request(
        &self,
        spec: &RunnerSpec,
        prompt: &str,
        file: &str,
        checks: &[Investigation],
        ask: bool,
        candidates: usize,
    ) -> Result<ReviewOutput> {
        let prompt_file = self.path.join(".kansa").join(file);
        let tracing = self.mode != Mode::Off && !checks.is_empty();
        let names: Vec<_> = checks.iter().map(|c| c.name).collect();
        let mut request = prompt.to_owned();
        let schema_file = prompt_file.with_extension("schema.json");
        let active_schema = if tracing || ask || candidates > 0 {
            let mut value: serde_json::Value = if tracing {
                request.push_str(&format!(
                    "\n\n{CONTRACT}\nRequired traces, exactly one per check: {}.",
                    names.join(", ")
                ));
                schema(&names)?
            } else {
                serde_json::from_str(REVIEW_JSON_SCHEMA)?
            };
            if ask {
                crate::adaptive::extend_schema(&mut value);
                request.push_str("\n\n");
                request.push_str(crate::adaptive::ASK);
            }
            if candidates > 0 {
                crate::panel::audit::extend_schema(&mut value, candidates);
                request.push_str("\n\n");
                request.push_str(crate::panel::audit::INSTRUCTIONS);
            }
            std::fs::write(&schema_file, serde_json::to_vec(&value)?)
                .map_err(crate::process::not_launched)?;
            schema_file.as_path()
        } else {
            self.schema
        };
        let stage = match file {
            "prompt.md" => "primary",
            "second.md" => "peer",
            "judge.md" => "verification",
            "escalation-prompt.md" => "escalation",
            name => name.trim_end_matches(".md"),
        };
        let started = std::time::Instant::now();
        let response = with_progress(
            std::time::Duration::from_secs(30),
            || {
                tracing::info!(stage, model = %spec.model, elapsed_secs = started.elapsed().as_secs(),
                timeout_secs = spec.timeout_secs, "reviewer still running");
            },
            || run_reviewer(spec, self.path, &request, active_schema, &prompt_file),
        );
        tracing::info!(
            stage,
            elapsed_ms = started.elapsed().as_millis() as u64,
            parsed = response.is_ok(),
            "reviewer call finished"
        );
        let (mut out, raw) = response.map_err(|err| {
            let timeout = err
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut);
            if !timeout {
                return err;
            }
            let hint = timeout_hint(stage, spec.timeout_secs);
            err.context(hint)
        })?;
        let invalid = |error| crate::runner::invalid_response(spec, &raw, error);
        if out.questions.is_some() != ask {
            return Err(invalid(anyhow::anyhow!(
                "Missing or unexpected adaptive questions"
            )));
        }
        if let Some(questions) = &out.questions {
            crate::adaptive::validate(questions, self.diff).map_err(invalid)?;
        }
        if !tracing {
            if !out.traces.is_empty() {
                return Err(invalid(anyhow::anyhow!(
                    "Unexpected review examples in traces"
                )));
            }
            return Ok(out);
        }
        validate(&out, &names, |e| self.cited(e)).map_err(invalid)?;
        // A prose mismatch alone does not establish a defect. Withhold a clean
        // result until the same observable can be compared without guessing.
        for example in &mut out.traces {
            if example.outcome == Outcome::Holds && example.observed != example.expected {
                example.outcome = Outcome::Unknown;
            }
        }
        out.reconcile_examples();
        Ok(out)
    }

    fn cited(&self, evidence: &str) -> bool {
        let Some((file, n)) = evidence.rsplit_once(':') else {
            return false;
        };
        let Ok(line) = n.parse::<u32>() else {
            return false;
        };
        if line == 0 || file.contains('\\') || file.split('/').any(|p| matches!(p, "" | "." | ".."))
        {
            return false;
        }
        if let Some(path) = file.strip_prefix("base:") {
            return self
                .diff
                .removed
                .get(path)
                .is_some_and(|lines| lines.contains(&line));
        }
        if self
            .diff
            .code(file, line)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return true;
        }
        crate::context::source(self.git, self.path, file, [line].into())
            .is_ok_and(|s| s.line(line).is_some_and(|s| !s.trim().is_empty()))
    }
}

fn validate(out: &ReviewOutput, names: &[&str], cited: impl Fn(&str) -> bool) -> Result<()> {
    ensure!(
        out.traces.len() == names.len(),
        "traces: Expected one example per assigned check"
    );
    for name in names {
        let (i, t) = out
            .traces
            .iter()
            .enumerate()
            .find(|(_, t)| t.check == *name)
            .context("Missing or duplicate review example")?;
        for (field, s) in [
            ("input", &t.input),
            ("intermediate", &t.intermediate),
            ("expected", &t.expected),
            ("observed", &t.observed),
            ("evidence", &t.evidence),
        ] {
            ensure!(
                !s.trim().is_empty()
                    && s.chars().count() <= 400
                    && !s
                        .chars()
                        .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r')),
                "traces[{i}].{field}: Invalid field in {name} example"
            );
        }
        ensure!(
            !t.evidence.chars().any(char::is_control) && cited(&t.evidence),
            "traces[{i}].evidence: Unverified source location in {name} example"
        );
        if t.outcome == Outcome::Fails {
            ensure!(
                (1..=out.findings.len()).contains(&t.finding),
                "traces[{i}].finding: Missing or inconsistent finding for {name}"
            );
            ensure!(
                t.observed != t.expected,
                "traces[{i}].observed: must differ from expected for a failing example"
            );
        } else {
            ensure!(
                t.finding == 0,
                "traces[{i}].finding: Non-failing example links a finding for {name}"
            );
        }
    }
    Ok(())
}

fn timeout_hint(stage: &str, seconds: u64) -> String {
    use crate::config::EXTENDED_TIMEOUT_SECS;
    if stage == "escalation" {
        return "Increase escalation.timeout_secs in your config.".to_owned();
    }
    let next = if seconds < EXTENDED_TIMEOUT_SECS {
        EXTENDED_TIMEOUT_SECS
    } else {
        seconds.saturating_mul(2)
    };
    if next > i64::MAX as u64 {
        return "Try lowering reasoning effort or splitting the review.".to_owned();
    }
    format!("Try lowering reasoning effort or setting timeout_secs = {next} under [reviewer].")
}

#[test]
fn timeout_suggestions_follow_the_effective_reviewer_limit() {
    for (limit, next) in [(300, 900), (900, 1800), (1200, 2400)] {
        assert!(timeout_hint("primary", limit)
            .contains(&format!("timeout_secs = {next} under [reviewer]")));
    }
    assert!(timeout_hint("escalation", 900).contains("escalation.timeout_secs"));
    assert!(!timeout_hint("primary", i64::MAX as u64).contains("timeout_secs ="));
}

// Keep the process deadline and output readers independent of progress reporting.
// Dropping the sender wakes the timer immediately, including on early return.
fn with_progress<T>(
    interval: std::time::Duration,
    progress: impl Fn() + Send,
    call: impl FnOnce() -> T,
) -> T {
    std::thread::scope(|scope| {
        let (_done, rx) = std::sync::mpsc::channel::<()>();
        if let Err(error) = std::thread::Builder::new().spawn_scoped(scope, move || {
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(interval) {
                progress();
            }
        }) {
            tracing::warn!(%error, "reviewer progress timer unavailable");
        }
        call()
    })
}

#[test]
fn reports_progress_until_review_returns() {
    use std::time::Duration;
    let (tx, rx) = std::sync::mpsc::channel();
    with_progress(
        Duration::from_millis(5),
        move || tx.send(()).unwrap(),
        || {
            for _ in 0..2 {
                rx.recv_timeout(Duration::from_secs(2)).unwrap();
            }
        },
    );
}
