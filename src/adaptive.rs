//! One round of reviewer-directed lookups. Only Kansa constructs Git commands.
use crate::{diff::DiffMap, trace::Session};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    process::Command,
    time::{Duration, Instant},
};

pub const LIMIT: usize = 3;
pub const ASK: &str = "You can request one round of targeted repository evidence for concrete unresolved application behavior. Use questions for a suspicion that could change your review, including a possible regression you cannot yet prove. Give the exact changed path, a single identifier (function, method or type), and a short factual question about an input and observable consequence. Kansa will retrieve earlier source, current references and history for a verifier. Do not put uncertain claims in findings. Return questions: [] when nothing needs investigation. Maximum three questions. Do not request commands or private reasoning.";
pub const VERIFY: &str = "Resolve each question in the evidence using the actual caller, guards and prior behavior. Compare the same input at the merge base and HEAD. Check for newly reachable failures even if the implementation itself is old. A missing match or name coincidence proves nothing. Mention unresolved questions in the summary and use comment rather than approve for unresolved cases. Report only established regressions.";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Question {
    path: String,
    symbol: String,
    question: String,
}

pub fn extend_schema(schema: &mut Value) {
    schema["required"]
        .as_array_mut()
        .unwrap()
        .push(json!("questions"));
    schema["properties"]["questions"] = json!({
        "type":"array","maxItems": LIMIT, "items":{
            "type":"object","additionalProperties":false,
            "required":["path","symbol","question"],
            "properties":{"path":{"type":"string"},"symbol":{"type":"string"},"question":{"type":"string"}}
        }
    });
}

impl Question {
    fn validate(&self, diff: &DiffMap, index: usize) -> Result<()> {
        ensure!(
            diff.changed_files().contains(&self.path)
                && self.path.len() <= 400
                && !self.path.chars().any(char::is_control)
                && !self.path.contains('\\')
                && !self.path.split('/').any(|s| matches!(s, "" | "." | "..")),
            "questions[{index}].path: Expected a changed path for adaptive investigation"
        );
        ensure!(
            (1..=96).contains(&self.symbol.len())
                && self
                    .symbol
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && !self.symbol.as_bytes()[0].is_ascii_digit(),
            "questions[{index}].symbol: Expected a single identifier for adaptive investigation"
        );
        ensure!(
            !self.question.trim().is_empty()
                && self.question.len() <= 512
                && !self.question.chars().any(char::is_control),
            "questions[{index}].question: Invalid adaptive question"
        );
        Ok(())
    }
}

// Select a small numbered window around the declaration, falling back to a literal
// occurrence on unsupported languages. Never equate a missing match with absence.
fn window(
    path: &str,
    source: &str,
    symbol: &str,
) -> Option<(String, std::ops::RangeInclusive<usize>)> {
    if source.contains('\0') {
        return None;
    }
    let start = crate::syntax::parse(path, source.as_bytes())
        .and_then(|facts| {
            facts
                .definitions
                .into_iter()
                .find(|d| d.name == symbol)
                .map(|d| d.start as usize - 1)
        })
        .or_else(|| {
            source.lines().position(|l| {
                l.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .any(|s| s == symbol)
            })
        })?;
    let mut block = String::new();
    let mut end = start;
    for (i, line) in source.lines().enumerate().skip(start).take(16) {
        if line.len() > 400 || block.len() + line.len() + 12 > 1050 {
            break;
        }
        end = i + 1;
        block.push_str(&format!("{} | {line}\n", i + 1));
    }
    (!block.is_empty()).then_some((block, start + 1..=end))
}

pub fn validate(questions: &[Question], diff: &DiffMap) -> Result<()> {
    ensure!(questions.len() <= LIMIT, "Too many adaptive questions");
    for (i, q) in questions.iter().enumerate() {
        q.validate(diff, i)?;
    }
    Ok(())
}

pub fn gather(session: &Session<'_>, base: &str, questions: &[Question]) -> Result<Value> {
    let started = Instant::now();
    let read = |args: &[&str]| -> Option<String> {
        let remaining = Duration::from_secs(12).checked_sub(started.elapsed())?;
        let (out, truncated) = crate::process::prefix(
            Command::new(session.git)
                .current_dir(session.path)
                .arg("--literal-pathspecs")
                .args(args)
                .env("GIT_NO_LAZY_FETCH", "1")
                .env("GIT_OPTIONAL_LOCKS", "0"),
            remaining.min(Duration::from_secs(3)),
            512 * 1024,
        )
        .ok()?;
        if !out.status.success() && !truncated {
            return None;
        }
        let mut bytes = out.stdout;
        if truncated {
            bytes.truncate(bytes.iter().rposition(|b| *b == b'\n')? + 1);
        }
        String::from_utf8(bytes).ok()
    };
    let ancestor = read(&["merge-base", base, "HEAD"])
        .context("Could not resolve the merge base for adaptive review")?;
    let ancestor = ancestor.trim();
    ensure!(
        matches!(ancestor.len(), 40 | 64) && ancestor.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid merge base"
    );
    let mut evidence = Vec::new();
    for q in questions {
        let old = session.diff.previous_path(&q.path);
        let excerpt = |rev: &str, path: &str| {
            let text = read(&["cat-file", "blob", &format!("{rev}:{path}")])?;
            window(path, &text, &q.symbol)
        };
        let before = excerpt(ancestor, old).map(|(body, _)| body);
        let after = excerpt("HEAD", &q.path);
        let references = read(&[
            "grep",
            "--no-textconv",
            "--no-color",
            "-n",
            "-I",
            "-w",
            "-F",
            "-e",
            &q.symbol,
            "HEAD",
            "--",
        ])
        .map(|s| {
            s.lines()
                .filter(|line| {
                    let n = line
                        .strip_prefix("HEAD:")
                        .and_then(|r| r.strip_prefix(&q.path))
                        .and_then(|r| r.strip_prefix(':'))
                        .and_then(|r| r.split_once(':'))
                        .and_then(|(n, _)| n.parse::<usize>().ok());
                    !n.is_some_and(|n| after.as_ref().is_some_and(|(_, shown)| shown.contains(&n)))
                })
                .filter(|line| line.len() <= 260)
                .take(5)
                .map(String::from)
                .collect::<Vec<_>>()
        });
        let history = read(&[
            "log",
            "--no-show-signature",
            "--no-ext-diff",
            "--no-textconv",
            "--no-merges",
            "-n",
            "3",
            "--format=%h %s",
            "-G",
            &q.symbol,
            ancestor,
            "--",
            old,
        ])
        .map(|s| {
            s.lines()
                .take(3)
                .map(|l| l.chars().take(120).collect::<String>())
                .collect::<Vec<_>>()
        });
        evidence.push(json!({
            "request": q, "previous_path": old,
            "before": before, "after": after.map(|(body,_)|body),
            "possible_references": references, "earlier_changes": history
        }));
    }
    let result = json!({"merge_base":ancestor,"investigations":evidence});
    ensure!(
        serde_json::to_vec(&result)?.len() <= 24 * 1024,
        "Adaptive evidence exceeds byte budget"
    );
    Ok(result)
}
