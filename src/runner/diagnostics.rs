//! Diagnostics for rejected responses. Never echo model-supplied keys or values
//! into a log or retry record. Only the strict decoder can accept a review.
use super::unfence;
use anyhow::{ensure, Result};
use serde_json::Value;
use std::{
    io::Write,
    path::{Path, PathBuf},
};

pub(super) fn describe(raw: &str) -> Option<String> {
    let root: Value = serde_json::from_str(unfence(raw)).ok()?;
    let payload = ["structured_output", "result", "output", "text", "response"]
        .iter()
        .find_map(|key| root.get(key))
        .unwrap_or(&root);
    let decoded;
    let review = if let Some(text) = payload.as_str() {
        decoded = serde_json::from_str(unfence(text)).ok()?;
        &decoded
    } else {
        payload
    };
    let object = review.as_object()?;
    if !["summary", "verdict", "findings"]
        .iter()
        .any(|k| object.contains_key(*k))
    {
        return None;
    }
    let mut issues = vec![];
    let mut check = |row: &Value, key: &str, prefix: &str, valid: fn(&Value) -> bool| {
        if issues.len() >= 8 {
            return;
        }
        match row.get(key) {
            None => issues.push(format!("{prefix}{key}: missing")),
            Some(v) if !valid(v) => issues.push(format!("{prefix}{key}: invalid type")),
            _ => {}
        }
    };
    for field in ["summary", "verdict"] {
        check(review, field, "", Value::is_string);
    }
    check(review, "findings", "", Value::is_array);
    if let Some(items) = review["findings"].as_array() {
        for (i, item) in items.iter().take(256).enumerate() {
            let prefix = format!("findings[{i}].");
            for field in ["path", "severity", "title", "body"] {
                check(item, field, &prefix, Value::is_string);
            }
            check(item, "line", &prefix, |v| match v.as_str() {
                Some(s) => serde_json::from_str::<u32>(s).is_ok(),
                None => v.as_u64().is_some_and(|n| u32::try_from(n).is_ok()),
            });
            check(item, "confidence", &prefix, |v| {
                v.is_number()
                    || v.as_str()
                        .is_some_and(|s| serde_json::from_str::<f64>(s).is_ok())
            });
            for field in ["source_line", "suggestion"] {
                if item.get(field).is_some() {
                    check(item, field, &prefix, |v| v.is_string() || v.is_null());
                }
            }
        }
    }
    for (key, fields) in [
        (
            "traces",
            &[
                "check",
                "input",
                "intermediate",
                "expected",
                "observed",
                "evidence",
            ][..],
        ),
        ("questions", &["path", "symbol", "question"][..]),
    ] {
        if review.get(key).is_none() {
            continue;
        }
        check(review, key, "", Value::is_array);
        if let Some(rows) = review[key].as_array() {
            for (i, item) in rows.iter().take(3).enumerate() {
                let prefix = format!("{key}[{i}].");
                for field in fields {
                    check(item, field, &prefix, Value::is_string);
                }
                if key == "traces" {
                    check(item, "finding", &prefix, Value::is_u64);
                    check(item, "outcome", &prefix, |v| {
                        matches!(v.as_str(), Some("holds" | "fails" | "unknown"))
                    });
                }
            }
        }
    }
    if review["traces"]
        .as_array()
        .is_some_and(|a| !(1..=3).contains(&a.len()))
    {
        issues.push("traces: expected one to three examples".into());
    }
    (!issues.is_empty()).then(|| issues.join(", "))
}

pub(super) fn save(dir: &Path, raw: &str) -> Result<PathBuf> {
    ensure!(
        dir.is_absolute(),
        "KANSA_DEBUG_DIR must be an absolute path"
    );
    let mut file = tempfile::Builder::new()
        .prefix("kansa-invalid-")
        .suffix(".txt")
        .tempfile_in(dir)?;
    file.write_all(raw.as_bytes())?;
    Ok(file.keep()?.1)
}
