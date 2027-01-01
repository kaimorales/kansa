//! Lightweight leads for languages and files outside the syntax index.
use super::{clipped, Repo};
use crate::diff::{clean_diff_path, Hunk};
use crate::investigations::{code_only_for, CodeMask, HunkMasks};
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant};

fn separator(c: char) -> bool {
    !c.is_ascii_alphanumeric() && c != '_'
}

// Keep the suffix to distinguish calls and constructors from declarations.
fn words(mut text: &str) -> impl Iterator<Item = (&str, &str)> {
    std::iter::from_fn(move || {
        text = text.trim_start_matches(separator);
        if text.is_empty() {
            return None;
        }
        let (word, tail) = text.split_at(text.find(separator).unwrap_or(text.len()));
        text = tail;
        Some((word, tail))
    })
}

fn declaration(code: &str) -> Option<&str> {
    // Extract C++/C#/Java virtual or override method declarations first so a trailing
    // C++ `const` qualifier (e.g. `virtual String foo() const = 0;`) doesn't shadow it.
    if words(code).any(|(w, _)| matches!(w, "virtual" | "override")) {
        if let Some((name, _)) = words(code).find(|(w, tail)| {
            tail.trim_start().starts_with('(')
                && !matches!(
                    *w,
                    "if" | "for" | "while" | "switch" | "catch" | "return" | "sizeof"
                )
        }) {
            return Some(name);
        }
    }
    let (keyword, tail) = words(code).find(|(w, rest)| {
        matches!(
            *w,
            "def"
                | "fn"
                | "function"
                | "class"
                | "func"
                | "interface"
                | "trait"
                | "protocol"
                | "struct"
                | "enum"
                | "type"
                | "const"
        ) && rest.starts_with(char::is_whitespace)
    })?;
    let mut tail = tail.trim_start();
    if keyword == "func" && tail.starts_with('(') {
        tail = tail.split_once(')')?.1.trim_start();
    }
    if tail.starts_with(separator) {
        return None;
    }
    let (name, rest) = words(tail).next()?;
    // Bare block locals in JS tests and constant Dart constructors can
    // otherwise crowd out the public API from the following file.
    if keyword == "const"
        && (rest.trim_start().starts_with('(')
            || (!code.contains("export const ") && name.bytes().any(|c| c.is_ascii_lowercase())))
    {
        return None;
    }
    Some(name)
}

pub(super) fn symbols(text: &str, path: &str) -> BTreeSet<String> {
    symbols_with_source(text, path, |_| None)
}

pub(super) fn symbols_with_source(
    text: &str,
    path: &str,
    mut read_head: impl FnMut(&str) -> Option<String>,
) -> BTreeSet<String> {
    let mut masks = HunkMasks::default();
    let mut headers = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut old = None;
    let mut new = None;
    let mut mask = CodeMask::new(path);
    let mut lines = text.lines();
    let mut record = |line: &str, code: String, header: bool| {
        let bucket = if header { &mut headers } else { &mut names };
        if line.len() <= 2048 && bucket.len() < 10 {
            if let Some(name) = declaration(&code).filter(|n| (4..=64).contains(&n.len())) {
                bucket.insert(name.to_string());
            }
        }
    };
    while let Some(line) = lines.next() {
        if path.is_empty() {
            if line.starts_with("diff --git ") {
                masks = HunkMasks::default();
                (old, new) = (None, None);
                mask = CodeMask::new("");
                continue;
            }
            if let Some(raw) = line.strip_prefix("--- ") {
                masks = HunkMasks::default();
                old = clean_diff_path(raw, "a/");
                new = None;
                mask = CodeMask::new(old.as_deref().unwrap_or_default());
                continue;
            }
            if let Some(raw) = line.strip_prefix("+++ ") {
                masks = HunkMasks::default();
                new = clean_diff_path(raw, "b/");
                mask = CodeMask::new(new.as_deref().or(old.as_deref()).unwrap_or_default());
                continue;
            }
            if let Some(mut hunk) = Hunk::parse(line) {
                let path = new.as_deref().or(old.as_deref()).unwrap_or_default();
                record(line, CodeMask::new(path).line(line).code, true);
                let (before, after) = masks.begin(
                    old.as_deref().unwrap_or(path),
                    path,
                    hunk.next_new,
                    &mut read_head,
                );
                while !hunk.done() {
                    let Some(raw) = lines.next() else { break };
                    if raw.starts_with(r"\ No newline") {
                        continue;
                    }
                    hunk.consume(raw);
                    let Some(source) = raw.get(1..) else { continue };
                    // A context declaration may be commented out on only one side.
                    if !raw.starts_with('+') {
                        record(raw, before.line(source).code, false);
                    }
                    if !raw.starts_with('-') {
                        record(raw, after.line(source).code, false);
                    }
                }
                masks.next = hunk.next_new;
                continue;
            }
        }
        let source = if path.is_empty() {
            line.trim_start_matches(['+', '-', ' '])
        } else {
            line
        };
        record(line, mask.line(source).code, false);
    }
    headers.extend(names.into_iter().take(10 - headers.len()));
    headers
}

// Filter before Git's output limit. Post-filtering alone lets one changelog
// consume the entire 128 KiB prefix. Only fixed globs may reach this command.
fn sources(path: &str) -> &'static str {
    match Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
    {
        "py" | "pyi" | "pyw" => "*.py *.pyi *.pyw",
        "js" | "jsx" | "ts" | "tsx" | "cjs" | "mjs" | "cts" | "mts" | "vue" | "svelte" => {
            "*.js *.jsx *.ts *.tsx *.cjs *.mjs *.cts *.mts *.vue *.svelte"
        }
        "rs" => "*.rs",
        "go" => "*.go",
        "dart" => "*.dart",
        "swift" | "m" | "mm" => "*.swift *.m *.mm *.h",
        "c" | "h" | "cpp" | "hpp" | "cc" => "*.c *.h *.cpp *.hpp *.cc *.m *.mm",
        "kt" | "java" | "scala" => "*.kt *.java *.scala",
        "cs" => "*.cs",
        "php" => "*.php",
        "rb" => "*.rb",
        "ex" | "exs" => "*.ex *.exs",
        _ => "",
    }
}

pub(super) fn find(
    git: &Repo<'_>,
    targets: &[&str],
    names: &BTreeSet<String>,
) -> Result<Vec<String>> {
    let patterns: BTreeSet<_> = targets
        .iter()
        .flat_map(|p| sources(p).split_whitespace())
        .collect();
    if patterns.is_empty() || names.is_empty() {
        return Ok(Vec::new());
    }
    let mut args = vec![
        "grep",
        "-n",
        "-z",
        "-I",
        "-F",
        "-w",
        "--no-color",
        "--no-textconv",
    ];
    for name in names.iter().take(10) {
        args.extend(["-e", name]);
    }
    args.extend(["HEAD", "--"]);
    args.extend(patterns);
    args.extend([
        ":(exclude,glob)**/vendor/**",
        ":(exclude,glob)**/node_modules/**",
        ":(exclude,glob)**/*.min.*",
    ]);
    let start = Instant::now();
    let hits = git.read(&args)?;
    // Git groups hits by file and line. Keep only the current file's bounded
    // prefix, advancing over intervening lines once to recover comment depth.
    let rows: Vec<_> = super::grep_rows(&hits)
        .filter(|(path, _, _)| !targets.contains(path))
        .collect();
    let mut candidates = Vec::new();
    for group in rows.chunk_by(|a, b| a.0 == b.0) {
        let path = group[0].0;
        let mut mask = CodeMask::new(path);
        let source = if mask.has_block_comments() {
            let remaining = Duration::from_secs(20).saturating_sub(start.elapsed());
            if remaining.is_zero() {
                break;
            }
            let Ok((source, _)) =
                git.read_with_timeout(&["cat-file", "blob", &format!("HEAD:{path}")], remaining)
            else {
                continue;
            };
            Some(source)
        } else {
            None
        };
        let mut masked = source
            .as_deref()
            .map(|file| file.lines().map(|line| mask.line(line).code).enumerate());
        for &(_, number, text) in group {
            let prefix = format!("{path}:{number}:");
            let snippet = clipped(text.trim(), 170usize.saturating_sub(prefix.chars().count()));
            let code = if let Some(lines) = &mut masked {
                // find visits every intervening line. A hit beyond the bounded
                // prefix has unknown comment state, so leave it out.
                let Some((_, code)) = lines.find(|(i, _)| *i + 1 == number as usize) else {
                    break;
                };
                code
            } else {
                code_only_for(&snippet, path).code
            };
            let declared = declaration(&code);
            let is_override = words(&code).any(|(w, _)| w == "override");
            // Prefer an invocation or subclass override, then the more specific name.
            // Stable sort preserves Git's file and line order for equally ranked matches.
            let Some(score) = words(&code)
                .filter(|(word, _)| {
                    names.contains(*word)
                        && snippet.contains(*word)
                        && (declared != Some(*word) || is_override)
                })
                .map(|(word, tail)| (tail.trim_start().starts_with('('), word.len()))
                .max()
            else {
                continue;
            };
            let nearby = targets
                .iter()
                .any(|t| Path::new(t).parent() == Path::new(path).parent());
            candidates.push((
                std::cmp::Reverse((nearby, score)),
                path,
                format!("{prefix}{snippet}"),
            ));
        }
    }
    candidates.sort_by_key(|c| c.0);
    let mut counts = BTreeMap::new();
    Ok(candidates
        .into_iter()
        .filter_map(|(_, path, row)| {
            let n = counts.entry(path).or_insert(0);
            *n += 1;
            (*n <= 2).then_some(row)
        })
        .take(12)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declarations_after_multiline_literals_survive_a_hunk_boundary() {
        let patch = "--- a/db.go\n+++ b/db.go\n@@ -4,2 +4,3 @@\n LIMIT 1`\n func loadOrder() {\n+    retry(parse(id))";
        let source =
            "var q = `SELECT\n one\n two\n LIMIT 1`\nfunc loadOrder() {\n    retry(parse(id))";
        let names = symbols_with_source(patch, "", |_| Some(source.into()));
        assert_eq!(names, BTreeSet::from(["loadOrder".to_owned()]));
    }

    #[test]
    fn hunk_content_cannot_change_the_file_language() {
        let patch = "diff --git a/src/app.py b/src/app.py\n--- a/src/app.py\n+++ b/src/app.py\n@@ -1 +1 @@\n--- usage notes\n\\ No newline at end of file\n+# def comment_only():";
        assert!(symbols(patch, "").is_empty());
    }

    #[test]
    fn symbols_track_comments_per_revision_and_across_long_lines() {
        let patch = "+++ b/lib.rs\n@@ -0,0 +1,3 @@\n+/* outer\n+/* inner */ fn hidden() {}\n+*/";
        assert!(symbols(patch, "").is_empty());
        assert!(symbols("/* outer\n/* inner */ fn hidden() {}\n*/", "lib.rs").is_empty());
        let patch = format!("--- a/lib.rs\n+++ b/lib.rs\n@@ -1,2 +1,2 @@\n /* {}\n-*/ fn visible() {{}}\n+/* inner */ fn hidden() {{}}", "x".repeat(2048));
        assert_eq!(symbols(&patch, ""), BTreeSet::from(["visible".to_owned()]));
    }

    #[test]
    fn both_revisions_keep_declarations_on_context_lines() {
        for patch in [
            "--- a/cart.js\n+++ b/cart.js\n@@ -1 +1,3 @@\n+/*\n export function calculateCart() {}\n+*/",
            "--- a/cart.js\n+++ b/cart.js\n@@ -1,3 +1 @@\n-/*\n export function calculateCart() {}\n-*/",
        ] {
            assert_eq!(symbols(patch, ""), BTreeSet::from(["calculateCart".to_owned()]));
        }
    }

    #[test]
    fn patch_symbols_use_the_language_of_each_file() {
        let patch = "+++ b/lib.rs\n+/* outer /* inner */ fn hidden() {} */\n+++ b/main.js\n+/* flat /* inner */ function visible() {}";
        assert_eq!(symbols(patch, ""), BTreeSet::from(["visible".to_owned()]));
    }

    #[test]
    fn headers_survive_noisy_fixture_setup() {
        let mut patch = (0..15)
            .map(|i| format!("+def test_fixture_{i}():\n"))
            .collect::<String>();
        patch.push_str("@@ -70 +70 @@ export class CartController {\n");
        let names = symbols(&patch, "");
        assert!(names.contains("CartController"));
        assert_eq!(names.len(), 10);
    }

    #[test]
    fn constructors_locals_and_comments_are_not_public_symbols() {
        let names = symbols("+  const Button(label),\n+ const warn = spy();\n+type(item).count = 5\n+// class Wrong {}\n+const EXAMPLE = \"class Pretend\";\n+export const makeCart = () => null;\n+func (c *Cart) Subtotal() int {", "");
        assert_eq!(
            names,
            BTreeSet::from([
                "EXAMPLE".to_owned(),
                "Subtotal".to_owned(),
                "makeCart".to_owned()
            ])
        );
    }

    #[test]
    fn extracts_virtual_and_override_method_declarations() {
        let names = symbols(
            "+virtual String get_video_adapter_type() const = 0;\n",
            "main.cpp",
        );
        assert!(names.contains("get_video_adapter_type"));
    }
}
