//! Preserve first-pass claims for local triage without turning them into
//! verified findings, publishing them or leaking them into later prompts.
use crate::diff::{normalize_rel_path, DiffMap};
use crate::runner::{Finding, ReviewOutput};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Disposition {
    candidate: usize,
    finding: usize,
    reason: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Pruned {
    pub stage: String,
    pub candidate: usize,
    pub finding: Finding,
    pub reason: String,
}

pub fn extend_schema(schema: &mut Value, count: usize) {
    schema["required"]
        .as_array_mut()
        .unwrap()
        .push(json!("dispositions"));
    schema["properties"]["dispositions"] = json!({
        "type": "array", "minItems": count, "maxItems": count,
        "items": {
            "type":"object","additionalProperties":false,
            "required":["candidate","finding","reason"],
            "properties":{
                "candidate":{"type":"integer","minimum":1,"maximum":count},
                "finding":{"type":"integer","minimum":0},
                "reason":{"type":"string"}
            }
        }
    });
}

pub const INSTRUCTIONS: &str = "Return one disposition per submitted candidate. Use its 1-based position in the input findings array (or bare array) as candidate. Set finding to the 1-based position of the corresponding output finding, including for merged duplicates, or 0 if rejected. For a rejection give a short, concrete reason naming the counterevidence (maximum 600 characters). For retained findings use an empty reason. If you cannot disprove a plausible failure, flag uncertainty instead of approving. Do not include private reasoning.";

pub fn same_claim(a: &Finding, b: &Finding) -> bool {
    a.path == b.path && a.line == b.line && a.title == b.title && a.body == b.body
}

fn claim_key<'a>(f: &'a Finding, diff: &DiffMap) -> (String, u32, &'a str, &'a str) {
    let path = diff
        .right_path(&f.path, f.line)
        .unwrap_or_else(|| normalize_rel_path(&f.path));
    (path, f.line, &f.title, &f.body)
}

pub fn reconcile(
    previous: &ReviewOutput,
    out: &mut ReviewOutput,
    stage: &str,
    diff: &DiffMap,
) -> Result<()> {
    let retained: std::collections::HashSet<_> =
        out.findings.iter().map(|f| claim_key(f, diff)).collect();
    let count = previous.findings.len();
    out.pruned.clone_from(&previous.pruned);
    let mut prune = |candidate: usize, reason: String| {
        out.pruned.push(Pruned {
            stage: stage.into(),
            candidate,
            finding: previous.findings[candidate - 1].clone(),
            reason,
        });
    };
    if let Some(rows) = out.dispositions.take() {
        ensure!(
            rows.len() == count,
            "dispositions: expected {count} entries"
        );
        let mut seen = vec![false; count];
        for (i, row) in rows.into_iter().enumerate() {
            ensure!(
                (1..=count).contains(&row.candidate) && !seen[row.candidate - 1],
                "dispositions[{i}].candidate: invalid or repeated index"
            );
            seen[row.candidate - 1] = true;
            ensure!(
                row.finding <= out.findings.len(),
                "dispositions[{i}].finding: invalid index"
            );
            if row.finding == 0 {
                let rejected = &previous.findings[row.candidate - 1];
                ensure!(
                    !retained.contains(&claim_key(rejected, diff)),
                    "dispositions[{i}].finding: rejected candidate also present in final findings"
                );
                ensure!(
                    !row.reason.trim().is_empty()
                        && row.reason.chars().count() <= 600
                        && !row
                            .reason
                            .chars()
                            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')),
                    "dispositions[{i}].reason: expected a short rejection reason"
                );
                prune(row.candidate, row.reason);
            } else {
                ensure!(
                    row.reason.is_empty(),
                    "dispositions[{i}].reason: expected an empty reason for a retained claim"
                );
            }
        }
    } else {
        // Older adapters can ignore the new schema. Don't infer rejection
        // from counts or a shared location. Retain unmatched claims for triage.
        for (i, candidate) in previous.findings.iter().enumerate() {
            if !retained.contains(&claim_key(candidate, diff)) {
                prune(i + 1, "No disposition supplied. This claim may have been reworded, merged or rejected.".into());
            }
        }
    }
    Ok(())
}
