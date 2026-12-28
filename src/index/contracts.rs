//! Show both ends of a possible contract, without deciding that it is broken.
//! Only materialize source for the few selected links, never in the syntax cache.
use super::{DiffMap, File, Git};
use crate::syntax::{Definition, Reference};
use anyhow::Result;
use std::collections::{BTreeSet, HashMap};

#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct Pair {
    test: bool,
    caller_changed: bool,
    name: String,
    provider: usize,
    caller: usize,
    definition: u32,
    call: u32,
    edit: u32,
}

fn is_test(path: &str) -> bool {
    path.split('/').any(|s| {
        matches!(s, "tests" | "test" | "__tests__" | "fixtures" | "mocks")
            || s.starts_with("test_")
            || s.ends_with("_test.go")
            || s.contains(".test.")
            || s.contains(".spec.")
    })
}

#[derive(Default)]
pub(super) struct Pairs(HashMap<(usize, u32), Pair>);

impl Pairs {
    // One endpoint must be untouched. Include the *actual* argument edit
    // when the callee name itself is on a context line.
    pub(super) fn consider(
        &mut self,
        files: &[File],
        diff: &DiffMap,
        (caller, r): (usize, &Reference),
        (provider, d): (usize, &Definition),
    ) {
        if caller == provider || d.name.len() < 4 || r.caller.as_ref() == Some(&d.name) {
            return;
        }
        let source = &files[provider].path;
        let usage = &files[caller].path;
        let (first, last, lines, caller_changed) =
            match (diff.edited.get(source), diff.edited.get(usage)) {
                (Some(lines), None) if !diff.removed.contains_key(usage) => {
                    (d.start, d.end, lines, false)
                }
                (None, Some(lines)) if !diff.removed.contains_key(source) => {
                    (r.line, r.end, lines, true)
                }
                _ => return,
            };
        let test = is_test(usage);
        if is_test(source) || (test && caller_changed) {
            return;
        }
        let key = (provider, d.start);
        if let Some(previous) = self.0.get(&key) {
            if (previous.test, previous.caller, previous.call) <= (test, caller, r.line) {
                return;
            }
        } else if self.0.len() >= 64 {
            return;
        }
        let edits = &lines[lines.partition_point(|n| *n < first)..];
        let Some(&edit) = edits.first().filter(|n| **n <= last) else {
            return;
        };
        // Prefer the observable return over a declaration or a formatting edit.
        let edit = if caller_changed {
            edit
        } else {
            edits
                .iter()
                .take(64)
                .take_while(|n| **n <= last)
                .copied()
                .find(|n| {
                    diff.code(source, *n)
                        .is_some_and(|s| s.trim_start().starts_with("return "))
                })
                .unwrap_or(edit)
        };
        let pair = Pair {
            test,
            caller_changed,
            name: d.name.clone(),
            provider,
            caller,
            definition: d.start,
            call: r.line,
            edit,
        };
        self.0.insert(key, pair);
    }

    pub(super) fn evidence(self, git: &Git, files: &[File]) -> Result<String> {
        let mut pairs: Vec<_> = self.0.into_values().collect();
        pairs.sort_unstable();
        pairs.truncate(3);
        if pairs.is_empty() {
            return Ok(String::new());
        }
        let ids: BTreeSet<usize> = pairs.iter().flat_map(|p| [p.caller, p.provider]).collect();
        let batch: Vec<_> = ids.iter().map(|&i| &files[i]).collect();
        let mut blobs = HashMap::new();
        git.blobs(&batch, |f, data| {
            if let Ok(text) = std::str::from_utf8(data) {
                blobs.insert(f.oid.clone(), text.to_owned());
            }
        })?;
        let mut rows = String::new();
        for p in pairs {
            let provider = &files[p.provider];
            let caller = &files[p.caller];
            let (Some(def), Some(call)) = (blobs.get(&provider.oid), blobs.get(&caller.oid)) else {
                continue;
            };
            let (a, b) = if p.caller_changed {
                (
                    excerpt(provider, def, p.definition, p.definition, 3),
                    excerpt(caller, call, p.call, p.edit, 1),
                )
            } else {
                (
                    excerpt(provider, def, p.definition, p.edit, 0),
                    excerpt(caller, call, p.call, p.call, 2),
                )
            };
            if let (Some(a), Some(b)) = (a, b) {
                let side = if p.caller_changed {
                    "call"
                } else {
                    "definition"
                };
                let row = format!("\n{} ({side} edited)\n  {a}\n  {b}", p.name);
                if rows.len() + row.len() <= 1800 {
                    rows.push_str(&row);
                }
            }
        }
        if rows.is_empty() {
            return Ok(String::new());
        }
        Ok(format!(
            "\nCross-file contracts to check at HEAD (untrusted excerpts, possible namesakes). \
             Verify the binding and surrounding guards. Compare what the caller passes and expects \
             with what the definition accepts and returns. A changed contract alone is not a bug.{rows}"
        ))
    }
}

fn excerpt(file: &File, text: &str, start: u32, focus: u32, after: u32) -> Option<String> {
    let mut rows = Vec::new();
    for (i, raw) in text
        .lines()
        .enumerate()
        .skip(start.checked_sub(1)? as usize)
    {
        let n = i as u32 + 1;
        if n > focus.saturating_add(after) {
            break;
        }
        if n != start && n < focus {
            continue;
        }
        let raw = raw.trim();
        if raw.is_empty() || raw.chars().any(|c| c.is_control() && c != '\t') {
            if n == focus || n == start {
                return None;
            }
            continue;
        }
        let mut s: String = raw.chars().take(120).collect();
        if s.len() < raw.len() {
            s.push('…')
        }
        rows.push(format!("{n} | {s}"));
    }
    if rows.is_empty() {
        return None;
    }
    Some(format!("{}:{}", file.path, rows.join("  ")))
}
