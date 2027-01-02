//! Evidence for the reviewer, never an automatic finding. A temporary
//! object can be correct when the receiving code assumes ownership.
use super::Repo;
use crate::diff::DiffMap;
use crate::investigations::CodeMask;
use std::time::{Duration, Instant};

fn constructor(line: &str) -> Option<&str> {
    let text = line.trim_start();
    let (name, _) = text.strip_prefix("new ").unwrap_or(text).split_once('(')?;
    let name = name.trim_end();
    ((3..=64).contains(&name.len())
        && name.as_bytes()[0].is_ascii_uppercase()
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
    .then_some(name)
}

// Look only near a binding, on either side (teardown callbacks can be
// registered before assignment). Recognize method calls and tear-offs.
fn cleanup(lines: &[String], index: usize, binding: &str) -> Option<usize> {
    let start = index.saturating_sub(12);
    let end = lines.len().min(index + 13);
    // Prefer following cleanup. An equally close call in the previous
    // function often releases a different local of the same name.
    let mut nearby: Vec<_> = (start..end).collect();
    nearby.sort_by_key(|&i| (i.abs_diff(index), i < index));
    for i in nearby {
        let text = lines[i].trim();
        for (at, _) in text.match_indices(binding) {
            let ident = |c: char| c.is_alphanumeric() || c == '_';
            if text[..at].ends_with(ident) || text[..at].ends_with('.') {
                continue;
            }
            let rest = text[at + binding.len()..].trim_start();
            // A cascaded call may continue on subsequent lines.
            for (offset, part) in std::iter::once(rest)
                .chain(
                    lines[i + 1..end]
                        .iter()
                        .map(|s| s.trim_start())
                        .take_while(|s| s.starts_with('.')),
                )
                .enumerate()
            {
                if offset == 0 && !part.is_empty() && !part.starts_with('.') {
                    break;
                }
                let method = part
                    .trim_start_matches('.')
                    .split(|c: char| !ident(c))
                    .next()?;
                if matches!(
                    method,
                    "dispose" | "close" | "release" | "destroy" | "unsubscribe" | "shutdown"
                ) {
                    return Some(i + offset + 1);
                }
            }
        }
    }
    None
}

fn precedent(lines: &[String], edits: &[u32], name: &str) -> Option<Vec<(usize, usize)>> {
    let mut sites = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if edits.binary_search(&(i as u32 + 1)).is_ok() || !line.contains(name) {
            continue;
        }
        if constructor(line) == Some(name) {
            return None;
        }
        let Some((left, right)) = line.split_once('=') else {
            continue;
        };
        if constructor(right) != Some(name) {
            continue;
        }
        let binding = left.split_whitespace().next_back()?;
        if binding.len() > 64
            || !binding
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return None;
        }
        let at = cleanup(lines, i, binding)?;
        if edits.binary_search(&(at as u32)).is_ok() || sites.iter().any(|&(_, other)| at == other)
        {
            return None;
        }
        if sites.len() >= 128 {
            return None;
        }
        sites.push((i + 1, at));
    }
    (sites.len() >= 3).then_some(sites)
}

fn code_lines(source: &str, path: &str) -> Vec<String> {
    let mut mask = CodeMask::new(path);
    source.lines().map(|line| mask.line(line).code).collect()
}

pub(super) fn inspect(git: &Repo<'_>, patch: &DiffMap) -> Option<String> {
    let start = Instant::now();
    let mut budget = 4;
    for path in patch.changed_files() {
        if path.len() > 160
            || path.chars().any(char::is_control)
            || !matches!(
                path.rsplit('.').next(),
                Some("py" | "dart" | "java" | "ts" | "js" | "tsx" | "jsx" | "kt" | "swift")
            )
        {
            continue;
        }
        let Some(edits) = patch.edited.get(path) else {
            continue;
        };
        let candidates: Vec<_> = edits
            .iter()
            .filter_map(|&n| {
                let line = patch.code(path, n)?;
                Some((n, constructor(&line)?.to_owned()))
            })
            .take(12)
            .collect();
        if candidates.is_empty() {
            continue;
        }
        if budget == 0 {
            return None;
        }
        budget -= 1;
        let Ok((source, false)) = git.read_with_timeout(
            &["cat-file", "blob", &format!("HEAD:{path}")],
            Duration::from_secs(2).checked_sub(start.elapsed())?,
        ) else {
            continue;
        };
        // Recheck the committed line. A truncated blob, a minified file or
        // a mismatch with the supplied diff should never produce this lead.
        if source.contains('\0') || source.lines().any(|line| line.len() > 2048) {
            continue;
        }
        let lines = code_lines(&source, path);
        for (line, name) in candidates {
            if lines
                .get(line.saturating_sub(1) as usize)
                .and_then(|s| constructor(s))
                != Some(&name)
            {
                continue;
            }
            let Some(sites) = precedent(&lines, edits, &name) else {
                continue;
            };
            let examples = sites
                .iter()
                .take(2)
                .map(|(bind, cleanup)| format!("L{bind} / L{cleanup}"))
                .collect::<Vec<_>>()
                .join(", ");
            return Some(format!(
                "Ownership check at HEAD {path}:{line}. This {name} construction starts a line \
                 without a binding. {} unchanged assignments have nearby cleanup references \
                 (binding / cleanup: {examples}). Trace who owns the new object, including on \
                 teardown. Check the receiver's contract and tests. Report only a concrete failure, \
                 never a difference in style.",
                sites.len()
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(text: &str, edits: &[u32]) -> Option<Vec<(usize, usize)>> {
        let lines = code_lines(text, "main.dart");
        precedent(&lines, edits, "Channel")
    }

    #[test]
    fn js_regex_before_cleanup_sites_does_not_start_a_comment() {
        let source = "const clean = raw.replace(/\\/*$/, '');\na = Channel();\na.close();\nb = Channel();\nb.close();\nc = Channel();\nc.close();";
        let lines = code_lines(source, "main.ts");
        assert_eq!(
            precedent(&lines, &[], "Channel"),
            Some(vec![(2, 3), (4, 5), (6, 7)])
        );
    }

    #[test]
    fn nested_dart_comments_are_not_cleanup_sites() {
        let source =
            "a = Channel();\na.close();\nb = Channel();\nb.close();\nc = Channel();\nc.close();";
        assert!(check(source, &[]).is_some());
        for comment in [
            "/* outer /* inner */ b.close(); */",
            "/* outer\n/* inner */ b.close();\n*/",
        ] {
            assert!(check(&source.replace("b.close();", comment), &[]).is_none());
        }
    }

    #[test]
    fn each_assignment_needs_a_distinct_unchanged_cleanup() {
        let sample = "let item = new Channel();\nuse(item);\nitem.close();\n\n";
        let source = sample.repeat(3);
        assert_eq!(check(&source, &[]), Some(vec![(1, 3), (5, 7), (9, 11)]));
        for fault in [
            "other.close();",
            "olditem.close();",
            "item.closeLater();",
            "holder.item.close();",
            "// item.close();",
            "print('item.close()');",
        ] {
            assert!(
                check(&source.replacen("item.close();", fault, 1), &[]).is_none(),
                "{fault}"
            );
        }
        for edit in [1, 3, 5, 7, 9, 11] {
            assert!(check(&source, &[edit]).is_none());
        }
        assert!(check(&format!("{source}Channel()"), &[]).is_none());
        assert!(check(&format!("{source}Channel()"), &[13]).is_some());
    }

    #[test]
    fn teardown_can_be_registered_before_assignment() {
        let sample =
            "afterEach(() => handle\n  ..detach()\n  ..dispose());\nhandle = Channel();\n\n\n\n\n";
        assert_eq!(
            check(&sample.repeat(3), &[]),
            Some(vec![(4, 3), (12, 11), (20, 19)])
        );
        assert!(check(&sample.repeat(2), &[]).is_none());
    }
}
