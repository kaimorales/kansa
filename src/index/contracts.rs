//! Show both ends of a possible contract, without deciding that it is broken.
//! Only materialize source for the few selected links, never in the syntax cache.
use super::{DiffMap, Edits, File, Git};
use crate::syntax::{Definition, Facts, Reference};
use anyhow::Result;
use std::collections::{BTreeSet, HashMap};

const BUDGET: usize = 1800;
const MAX_LINKS: usize = 3;
const MAX_DEFINITIONS: usize = 64;
type Definitions<'a> = HashMap<(&'a str, &'a str), Vec<(usize, &'a Definition)>>;

#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct Pair {
    both_files_edited: bool,
    // Within each tier, spend the limited slots on actual edits before
    // inferring that a deletion changed a surviving definition or call.
    deletion_only: bool,
    test: bool,
    caller_changed: bool,
    ordinary_edit: bool,
    name: String,
    provider: usize,
    caller: usize,
    definition: u32,
    end: u32,
    call: u32,
    edit: u32,
}

pub(super) fn is_test(path: &str) -> bool {
    path.split('/').any(|s| {
        matches!(
            s,
            "tests" | "test" | "__tests__" | "__mocks__" | "fixtures" | "mocks"
        ) || s.starts_with("test_")
            || s.ends_with("_test.go")
            || s.contains(".test.")
            || s.contains(".spec.")
    })
}

#[test]
fn jest_mock_directory_requires_an_exact_path_component() {
    assert!(is_test("lib/__mocks__/client.js"));
    assert!(!is_test("lib/__mocks__helper/client.js"));
    assert!(!is_test("lib/native/client.js"));
}

#[derive(Default)]
pub(super) struct Pairs {
    sites: HashMap<(usize, u32), Vec<Pair>>,
    // The provider's selected line (or lack of one) is independent of the caller.
    shape_edits: HashMap<(usize, u32, u32), Option<u32>>,
    // Changed files are indexed first. Keep their provisional slots reclaimable
    // when we later discover a call in a completely untouched file.
    provisional: Vec<(usize, u32)>,
}

impl Pairs {
    fn reserve(&mut self, key: (usize, u32), provisional: bool) -> bool {
        if self.sites.contains_key(&key) {
            return true;
        }
        if self.sites.len() >= MAX_DEFINITIONS {
            if provisional {
                return false;
            }
            // A group may have gained an untouched caller since insertion.
            let Some(spare) = std::iter::from_fn(|| self.provisional.pop())
                .find(|k| self.sites[k][0].both_files_edited)
            else {
                return false;
            };
            self.sites.remove(&spare);
        }
        if provisional {
            self.provisional.push(key);
        }
        true
    }

    // Compare syntax ranges, including multiline arguments. An edit to a
    // different function in the same file need not affect this call.
    pub(super) fn consider(
        &mut self,
        files: &[File],
        diff: &DiffMap,
        (caller, r): (usize, &Reference),
        (provider, d): (usize, &Definition),
        returns: &[(u32, u32)],
    ) {
        if caller == provider || d.name.len() < 4 || r.caller.as_ref() == Some(&d.name) {
            return;
        }
        let source = &files[provider].path;
        let usage = &files[caller].path;
        let definition = Edits::file(diff, source, false).within(d.start, d.end);
        let call = Edits::file(diff, usage, false).within(r.line, r.end);
        let (lines, caller_changed) = match (definition, call) {
            ([_, ..], []) => (definition, false),
            ([], [_, ..]) => (call, true),
            _ => return,
        };
        // Preserve existing pairs with a completely untouched file first.
        let other = if caller_changed { source } else { usage };
        let both_files_edited = diff.edited.contains_key(other) || diff.gaps.contains_key(other);
        let test = is_test(usage);
        if is_test(source) || (test && caller_changed) {
            return;
        }
        let key = (provider, d.start);
        if !self.reserve(key, both_files_edited) {
            return;
        }
        let edit = lines[0];
        let changed = if caller_changed { usage } else { source };
        let deletion_only = !diff
            .edited
            .get(changed)
            .is_some_and(|v| v.binary_search(&edit).is_ok());
        // An added property can be far from the return keyword. Prefer its
        // unchanged consumer over routine edits in a crowded evidence budget.
        let shape_edit = if caller_changed {
            None
        } else {
            *self
                .shape_edits
                .entry((provider, d.start, d.end))
                .or_insert_with(|| {
                    let first = returns.partition_point(|&(start, _)| start < d.start);
                    returns[first..]
                        .iter()
                        .take_while(|&&(start, _)| start <= d.end)
                        .find_map(|&(start, end)| {
                            let i = lines.partition_point(|&n| n < start);
                            lines[i..]
                                .iter()
                                .copied()
                                .take_while(|&n| n <= end)
                                .find(|&n| diff.code(source, n).is_some_and(|s| usable(&s)))
                        })
                })
        };
        // Prefer the observable return over a declaration or a formatting edit.
        let edit = if let Some(n) = shape_edit {
            n
        } else if caller_changed || deletion_only {
            edit
        } else {
            lines
                .iter()
                .take(64)
                .copied()
                .find(|n| {
                    diff.code(source, *n)
                        .is_some_and(|s| s.trim_start().starts_with("return "))
                })
                .unwrap_or(edit)
        };
        let pair = Pair {
            both_files_edited,
            deletion_only,
            test,
            caller_changed,
            ordinary_edit: shape_edit.is_none(),
            name: d.name.clone(),
            provider,
            caller,
            definition: d.start,
            end: d.end,
            call: r.line,
            edit,
        };
        // Keep one site per file. A long list of calls in a single file
        // should not crowd out an independent consumer.
        let sites = self.sites.entry(key).or_default();
        if let Some(prev) = sites.iter_mut().find(|site| site.caller == caller) {
            if *prev <= pair {
                return;
            }
            *prev = pair;
        } else {
            sites.push(pair);
        }
        sites.sort_unstable();
        sites.truncate(MAX_LINKS);
    }

    pub(super) fn evidence(
        self,
        git: &Git,
        files: &[File],
        facts: &[Option<Facts>],
        definitions: &Definitions<'_>,
    ) -> Result<String> {
        let mut groups: Vec<_> = self.sites.into_values().collect();
        groups.sort_unstable();
        groups.truncate(MAX_LINKS);
        if groups.is_empty() {
            return Ok(String::new());
        }
        // Give distinct definitions priority. A second consumer only uses
        // spare slots and bytes after the primary excerpts are complete.
        let extras = groups
            .iter()
            .flat_map(|sites| &sites[1..])
            .filter(|p| !p.test && !p.caller_changed)
            .take(MAX_LINKS - groups.len());
        let ids: BTreeSet<_> = groups
            .iter()
            .map(|s| &s[0])
            .chain(extras.clone())
            .flat_map(|p| [p.caller, p.provider])
            .collect();
        let batch: Vec<_> = ids.iter().map(|&i| &files[i]).collect();
        let mut blobs = HashMap::new();
        git.blobs(&batch, |f, data| {
            if let Ok(text) = std::str::from_utf8(data) {
                blobs.insert(f.oid.clone(), text.to_owned());
            }
        })?;
        let mut output = String::new();
        let mut remaining = BUDGET;
        let mut shown = BTreeSet::new();
        // Finish the original evidence before spending any spare space on
        // links where both files changed elsewhere in the patch.
        for tier in groups.chunk_by(|a, b| a[0].both_files_edited == b[0].both_files_edited) {
            // Reserve both endpoints of each link before spending spare bytes on bodies.
            let mut rows = Vec::new();
            let mut upgrades = Vec::new();
            for sites in tier {
                let p = &sites[0];
                let provider = &files[p.provider];
                let caller = &files[p.caller];
                let (Some(def), Some(call)) = (blobs.get(&provider.oid), blobs.get(&caller.oid))
                else {
                    continue;
                };
                let Some([a, b]) = p.compact(provider, def, caller, call) else {
                    continue;
                };
                let side = if p.caller_changed {
                    "call"
                } else {
                    "definition"
                };
                let follow = if p.ordinary_edit {
                    ""
                } else {
                    " · Trace returned fields through unchanged readers, forwarding, cache keys and stored versions."
                };
                let header = format!("\n{} ({side} edited){follow}", p.name);
                let cost = header.len() + a.len() + b.len() + 6;
                if cost > remaining {
                    continue;
                }
                shown.insert((p.provider, p.definition));
                remaining -= cost;
                let bodies = [
                    whole(provider, def, p.definition, p.end),
                    p.enclosing(caller, call, facts),
                ];
                let ends = [a, b];
                for (i, body) in bodies.into_iter().enumerate() {
                    if let Some(body) = body {
                        upgrades.push((
                            body.len() as isize - ends[i].len() as isize,
                            rows.len(),
                            i,
                            body,
                        ));
                    }
                }
                rows.push((header, ends));
            }
            // Shortest expansions first, so a large caller cannot crowd out several small ones.
            upgrades.sort_unstable();
            for (delta, row, side, body) in upgrades {
                if delta <= remaining as isize {
                    remaining = remaining.saturating_add_signed(-delta);
                    rows[row].1[side] = body;
                }
            }
            for (header, [a, b]) in rows {
                output.push_str(&format!("{header}\n  {a}\n  {b}"));
            }
        }
        if output.is_empty() {
            return Ok(output);
        }
        for p in extras.filter(|p| shown.contains(&(p.provider, p.definition))) {
            let caller = &files[p.caller];
            let Some(text) = blobs.get(&caller.oid) else {
                continue;
            };
            let label = format!("\n{} (additional caller)\n  ", p.name);
            let fits = |s: &String| label.len() + s.len() <= remaining;
            if let Some(body) = p
                .enclosing(caller, text, facts)
                .filter(fits)
                .or_else(|| excerpt(caller, text, p.call, p.call, 2).filter(fits))
            {
                remaining -= label.len() + body.len();
                output.push_str(&label);
                output.push_str(&body);
            }
        }
        // Use spare space only. A missing third blob must not cost the original pair.
        if remaining >= 100 {
            let related = groups
                .iter()
                .map(|g| &g[0])
                .filter(|p| shown.contains(&(p.provider, p.definition)))
                .find_map(|p| p.related_method(files, facts, definitions));
            if let Some((file, def, label)) = related {
                let _ = git.blobs(&[file], |_, data| {
                    let Ok(text) = std::str::from_utf8(data) else {
                        return;
                    };
                    if let Some(body) = whole(file, text, def.start, def.end) {
                        if label.len() + body.len() <= remaining {
                            output.push_str(&label);
                            output.push_str(&body);
                        }
                    }
                });
            }
        }
        Ok(format!(
            "\nCross-file contracts to check at HEAD (untrusted excerpts, possible namesakes). \
             Verify the binding and surrounding guards. Compare what the caller passes and expects \
             with what the definition accepts and returns. A changed contract alone is not a bug.{output}"
        ))
    }
}

impl Pair {
    // A caller may pass a value and also call a method on it. When that
    // method touches the field in the edit, show what it actually does.
    fn related_method<'a>(
        &self,
        files: &'a [File],
        facts: &[Option<Facts>],
        definitions: &Definitions<'a>,
    ) -> Option<(&'a File, &'a Definition, String)> {
        if self.caller_changed || self.test || self.deletion_only {
            return None;
        }
        let lang = super::family(files[self.provider].grammar);
        let caller = facts[self.caller].as_ref()?;
        let scope = self.scope(caller)?;
        for access in facts[self.provider].as_ref()?.members.iter().filter(|m| {
            !m.call && m.line == self.edit && m.receiver != "self" && m.receiver != "this"
        }) {
            if !caller
                .references
                .iter()
                .any(|r| r.line == self.call && !r.call && r.name == access.receiver)
            {
                continue;
            }
            for call in caller.members.iter().filter(|m| {
                m.call
                    && m.receiver == access.receiver
                    && (scope.start..=scope.end).contains(&m.line)
            }) {
                let Some(&[(i, method)]) = definitions
                    .get(&(lang, call.name.as_str()))
                    .map(Vec::as_slice)
                else {
                    continue;
                };
                if i == self.provider || i == self.caller || is_test(&files[i].path) {
                    continue;
                }
                if facts[i].as_ref()?.members.iter().any(|m| {
                    matches!(m.receiver.as_str(), "self" | "this")
                        && m.name == access.name
                        && !m.call
                        && (method.start..=method.end).contains(&m.line)
                }) {
                    return Some((
                        &files[i],
                        method,
                        format!(
                            "\nPossible related method: {}.{} uses {}\n  ",
                            call.receiver, call.name, access.name
                        ),
                    ));
                }
            }
        }
        None
    }

    fn compact(
        &self,
        provider: &File,
        def: &str,
        caller: &File,
        call: &str,
    ) -> Option<[String; 2]> {
        if self.caller_changed {
            Some([
                excerpt(provider, def, self.definition, self.definition, 3)?,
                excerpt(caller, call, self.call, self.edit, 1)?,
            ])
        } else {
            Some([
                excerpt(provider, def, self.definition, self.edit, 0)?,
                excerpt(caller, call, self.call, self.call, 2)?,
            ])
        }
    }

    fn enclosing(&self, file: &File, text: &str, facts: &[Option<Facts>]) -> Option<String> {
        let scope = self.scope(facts[self.caller].as_ref()?)?;
        whole(file, text, scope.start, scope.end)
    }

    fn scope<'a>(&self, facts: &'a Facts) -> Option<&'a Definition> {
        facts
            .definitions
            .iter()
            .filter(|d| d.start <= self.call && self.call <= d.end)
            .min_by_key(|d| d.end - d.start)
    }
}

// Keep indentation and every source line, or fall back to the small pair.
pub(super) fn whole(file: &File, text: &str, start: u32, end: u32) -> Option<String> {
    use std::fmt::Write;
    let mut lines = text.lines().skip(start.checked_sub(1)? as usize);
    let mut out = format!("{}:", file.path);
    for n in start..=end {
        let raw = lines.next()?;
        if raw.len() > BUDGET || raw.chars().any(|c| c.is_control() && c != '\t') {
            return None;
        }
        if n != start {
            out.push_str("\n    ");
        }
        write!(out, "{n} | {raw}").ok()?;
        if out.len() > BUDGET {
            return None;
        }
    }
    Some(out)
}

fn usable(line: &str) -> bool {
    let line = line.trim();
    !line.is_empty() && !line.chars().any(|c| c.is_control() && c != '\t')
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
        if !usable(raw) {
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
