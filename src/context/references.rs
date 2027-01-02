//! Lightweight leads for languages and files outside the syntax index.
use super::Repo;
use crate::diff::{clean_diff_path, Hunk};
use crate::investigations::{code_only_for, CodeMask, HunkMasks, MaskedLine};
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
    let record = |bucket: &mut BTreeSet<String>, line: &str, code: String| {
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
                // A rename can enter or leave the set of searchable languages.
                // Keep pathless snippets usable when no file headers were supplied.
                let pathless = old.is_none() && new.is_none();
                let before_path = old.as_deref().filter(|p| !sources(p).is_empty());
                let after_path = new.as_deref().filter(|p| !sources(p).is_empty());
                let searchable = pathless || before_path.is_some() || after_path.is_some();
                if searchable {
                    let path = after_path.or(before_path).unwrap_or_default();
                    // Git's section label is a source fragment, often the
                    // only declaration in the patch. It lacks the file prefix.
                    if let Some((_, label)) = line[2..].split_once("@@") {
                        record(
                            &mut headers,
                            line,
                            CodeMask::after_gap(path).line(label).code,
                        );
                    }
                    if headers.len() == 10 {
                        return headers;
                    }
                }
                // Keep consuming the hunk even when only later headers can
                // contribute. Reserve HEAD reads for searchable source files.
                let mut pair = (names.len() < 10 && searchable).then(|| {
                    masks.begin_with_gap(
                        before_path.unwrap_or_default(),
                        after_path.unwrap_or_default(),
                        hunk.next_new,
                        &mut read_head,
                        |_, before, after| {
                            // Delimiters in earlier hunks can expose or hide
                            // a declaration on an otherwise unchanged line.
                            if before_path.is_some() {
                                record(&mut names, &before.clean, before.code);
                            }
                            if after_path.is_some() {
                                record(&mut names, &after.clean, after.code);
                            }
                        },
                    )
                });
                while !hunk.done() {
                    let Some(raw) = lines.next() else { break };
                    if raw.starts_with(r"\ No newline") {
                        continue;
                    }
                    hunk.consume(raw);
                    let Some((before, after)) = pair.as_deref_mut() else {
                        continue;
                    };
                    let Some(source) = raw.get(1..) else { continue };
                    // A context declaration may be commented out on only one side.
                    if (pathless || before_path.is_some()) && !raw.starts_with('+') {
                        record(&mut names, raw, before.line(source).code);
                    }
                    if (pathless || after_path.is_some()) && !raw.starts_with('-') {
                        record(&mut names, raw, after.line(source).code);
                    }
                }
                masks.next = hunk.next_new;
                if hunk.done() && names.len() < 10 && before_path.is_some() {
                    if let Some(path) = after_path {
                        masks.finish(path, lines.clone(), &mut read_head, |_, before, after| {
                            record(&mut names, &before.clean, before.code);
                            record(&mut names, &after.clean, after.code);
                        });
                    }
                }
                continue;
            }
        }
        let source = if path.is_empty() {
            line.trim_start_matches(['+', '-', ' '])
        } else {
            line
        };
        record(&mut names, line, mask.line(source).code);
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
        "kt" | "kts" | "java" | "scala" => "*.kt *.kts *.java *.scala",
        "cs" => "*.cs",
        "php" => "*.php",
        "rb" => "*.rb",
        "ex" | "exs" => "*.ex *.exs",
        _ => "",
    }
}

// Excerpts are limited in displayed characters, but the mask maps code back
// to byte offsets in the original, untrimmed source line.
fn excerpt(text: &str, width: usize) -> (String, usize) {
    let leading = text.len() - text.trim_start().len();
    let mut snippet = String::new();
    let mut end = 0;
    for (offset, ch) in text
        .trim()
        .char_indices()
        .filter(|(_, ch)| !ch.is_control())
        .take(width)
    {
        snippet.push(ch);
        end = leading + offset + ch.len_utf8();
    }
    (snippet, end)
}

fn score(line: &MaskedLine, end: usize, names: &BTreeSet<String>) -> Option<(bool, usize)> {
    // Clip once in original source coordinates so declaration keywords,
    // names and call syntax all come from the same visible excerpt.
    let cut = line
        .code
        .char_indices()
        .find(|(offset, _)| line.source_offset(*offset) >= end)
        .map_or(line.code.len(), |(offset, _)| offset);
    let (code, hidden) = line.code.split_at(cut);
    // A clipped word is neither a complete identifier nor a keyword.
    let word_char = |c| !separator(c);
    let code = if hidden.starts_with(word_char) {
        code.trim_end_matches(word_char)
    } else {
        code
    };
    let declared = declaration(code);
    let is_override = words(code).any(|(word, _)| word == "override");
    words(code)
        .filter(|(word, _)| names.contains(*word) && (declared != Some(*word) || is_override))
        .map(|(word, tail)| (tail.trim_start().starts_with('('), word.len()))
        .max()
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
    // The prefilter, scoring and early stops must use exactly the grep terms.
    let names: BTreeSet<_> = names.iter().take(10).cloned().collect();
    for name in &names {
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
    let (hits, truncated) = git.read_raw(&args, Duration::from_secs(20))?;
    let rows: Vec<_> = super::grep_rows(&mut hits.as_slice(), !truncated)
        .filter(|(path, _, _)| !targets.contains(path))
        .collect();
    // Allocate the bounded HEAD reads in the same order as the directory
    // preference below, prioritizing files with potential direct calls.
    // Preserve Git's file and line order for equal final scores.
    let mut groups: Vec<_> = rows
        .chunk_by(|a, b| a.0 == b.0)
        .enumerate()
        .map(|(order, group)| {
            let path = group[0].0;
            let parent = Path::new(path).parent();
            let nearby = targets.iter().any(|t| Path::new(t).parent() == parent);
            let has_call = group.iter().any(|(_, number, text)| {
                let prefix_len = path.chars().count() + number.to_string().len() + 2;
                let (_, end) = excerpt(text, 170usize.saturating_sub(prefix_len));
                let line = if *number > 1 {
                    CodeMask::after_gap(path).line(text)
                } else {
                    code_only_for(text, path)
                };
                score(&line, end, &names).is_some_and(|(is_call, _)| is_call)
            });
            (nearby, has_call, order, group)
        })
        .collect();
    groups.sort_by_key(|(nearby, has_call, _, _)| (!nearby, !has_call));

    let highest = (
        true,
        names.iter().map(String::len).max().unwrap_or_default(),
    );
    let mut files_left = 32;
    let mut bytes_left = 512 * 1024;
    let mut candidates = Vec::new();
    let mut nearby_rows = 0;
    let mut perfect_rows = 0;
    for (nearby, _, order, group) in groups {
        if (!nearby && nearby_rows >= 12) || perfect_rows >= 12 {
            break;
        }
        let path = group[0].0;
        let mask = CodeMask::new(path);
        let mut pending = Vec::new();
        let mut snippets = Vec::new();
        let mut best = 0;
        let before = candidates.len();
        for (_, number, text) in group {
            let (number, text) = (*number, text.as_ref());
            let prefix = format!("{path}:{number}:");
            let (snippet, end) = excerpt(text, 170usize.saturating_sub(prefix.chars().count()));
            // Tokenize before clipping so a truncated identifier cannot
            // masquerade as the whole name and use a HEAD read.
            if !words(text)
                .take_while(|(_, tail)| text.len() - tail.len() <= end)
                .any(|(word, tail)| {
                    let start = text.len() - tail.len() - word.len();
                    names.contains(word) && !super::commands::comment_only(path, text, start, word)
                })
            {
                continue;
            }
            if number > 1 && mask.has_block_comments() {
                pending.push((path, number, text));
                snippets.push((snippet, end));
                continue;
            }
            // A first-line hit has no preceding comment state to recover.
            let line = code_only_for(text, path);
            if let Some(rank) = score(&line, end, &names) {
                best += usize::from(rank == highest);
                candidates.push((
                    (std::cmp::Reverse((nearby, rank)), order),
                    path,
                    format!("{prefix}{snippet}"),
                ));
                if best == 2 {
                    break;
                }
            }
        }
        if !pending.is_empty() && files_left > 0 && bytes_left > 0 {
            let remaining = Duration::from_secs(20).saturating_sub(start.elapsed());
            if remaining.is_zero() {
                break;
            }
            files_left -= 1;
            let names = names.clone();
            let mut perfect = best;
            let matches = super::commands::scan_head(
                git,
                &pending,
                mask,
                move |matches: &mut Vec<_>, index, line| {
                    let (snippet, end) = &snippets[index];
                    if let Some(rank) = score(&line, *end, &names) {
                        matches.push((index, rank, snippet.clone()));
                        perfect += usize::from(rank == highest);
                    }
                    perfect == 2
                },
                remaining,
                &mut bytes_left,
            )
            .unwrap_or_default();
            for (index, rank, snippet) in matches {
                let number = pending[index].1;
                best += usize::from(rank == highest);
                candidates.push((
                    (std::cmp::Reverse((nearby, rank)), order),
                    path,
                    format!("{path}:{number}:{snippet}"),
                ));
            }
        }
        if nearby {
            nearby_rows += (candidates.len() - before).min(2);
        }
        perfect_rows += best;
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
    fn final_hunk_exposes_declarations_only_until_the_comment_ends() {
        let patch = "--- a/model.swift\n+++ b/model.swift\n@@ -1,4 +1,4 @@\n-/*\n+//*\n a\n b\n c";
        let source = "//*\na\nb\nc\n    func loadOrder() {}\n// */\nfunc unchanged() {}";
        assert_eq!(
            symbols_with_source(patch, "", |_| Some(source.into())),
            BTreeSet::from(["loadOrder".into()])
        );
    }

    #[test]
    fn gap_declarations_are_collected_only_when_their_executable_state_changes() {
        let header = "--- a/Model.swift\n+++ b/Model.swift\n";
        let disabled = "/*\na\nb\nc\n    func loadOrder() {}\nd\ne\nf\n*/\n";
        let enabled = "a\nb\nc\n    func loadOrder() {}\nd\ne\nf\n";
        for (hunks, head) in [
            (
                "@@ -1,4 +1,3 @@\n-/*\n a\n b\n c\n@@ -6,4 +5,3 @@\n d\n e\n f\n-*/",
                enabled,
            ),
            (
                "@@ -1,3 +1,4 @@\n+/*\n a\n b\n c\n@@ -5,3 +6,4 @@\n d\n e\n f\n+*/",
                disabled,
            ),
        ] {
            let patch = format!("{header}{hunks}");
            let names = symbols_with_source(&patch, "", |_| Some(head.into()));
            assert_eq!(names, BTreeSet::from(["loadOrder".to_owned()]));
        }
        let unchanged = format!("{header}@@ -1 +1 @@\n-z\n+a\n@@ -7 +7 @@\n-z\n+f");
        assert!(symbols_with_source(&unchanged, "", |_| Some(enabled.into())).is_empty());
    }

    #[test]
    fn declarations_after_multiline_literals_survive_a_hunk_boundary() {
        let patch = "--- a/db.go\n+++ b/db.go\n@@ -4,2 +4,3 @@\n LIMIT 1`\n func loadOrder() {\n+    retry(parse(id))";
        let source =
            "var q = `SELECT\n one\n two\n LIMIT 1`\nfunc loadOrder() {\n    retry(parse(id))";
        let names = symbols_with_source(patch, "", |_| Some(source.into()));
        assert_eq!(names, BTreeSet::from(["loadOrder".to_owned()]));
    }

    #[test]
    fn non_source_hunks_preserve_prefix_budget_for_go_declarations() {
        let mut patch = String::new();
        for i in 0..16 {
            let file = [
                "package.json",
                "README.md",
                "Cargo.toml",
                "Cargo.lock",
                "notes.txt",
                "LICENSE",
            ][i % 6];
            patch.push_str(&format!(
                "--- a/{i}/{file}\n+++ b/{i}/{file}\n@@ -5 +5 @@\n-old\n+new\n"
            ));
        }
        patch.push_str("--- a/src/db.go\n+++ b/src/db.go\n@@ -4,2 +4,3 @@\n LIMIT 1`\n func loadOrder() {\n+    retry(parse(id))");
        let mut reads = Vec::new();
        let names = symbols_with_source(&patch, "", |path| {
            reads.push(path.to_owned());
            (reads.len() <= 16 && path == "src/db.go")
                .then(|| "var q = `SELECT\n one\n two\n".into())
        });
        assert_eq!(names, BTreeSet::from(["loadOrder".to_owned()]));
        assert_eq!(reads, ["src/db.go"]);
    }

    #[test]
    fn renames_keep_declarations_only_from_supported_revisions() {
        for (old, new, expected) in [
            ("client.swift", "client.swift.disabled", "calculateTotal"),
            ("client.swift.disabled", "client.swift", "computePrice"),
        ] {
            let patch = format!(
                "--- a/{old}\n+++ b/{new}\n@@ -1,2 +1,2 @@\n-func calculateTotal() {{}}\n+func computePrice() {{}}\n // unchanged\n"
            );
            assert_eq!(symbols(&patch, ""), BTreeSet::from([expected.to_owned()]));
        }
    }

    #[test]
    fn supported_components_and_tests_keep_prefix_masking() {
        for path in [
            "ui/view.vue",
            "ui/view.svelte",
            "tests/test.ts",
            "test/Cart.kt",
        ] {
            let patch =
                format!("--- a/{path}\n+++ b/{path}\n@@ -2 +2,2 @@\n+function hidden() {{}}\n */");
            let mut reads = 0;
            let names = symbols_with_source(&patch, "", |file| {
                assert_eq!(file, path);
                reads += 1;
                Some("/* example\n".into())
            });
            assert_eq!(reads, 1, "{path}");
            assert!(names.is_empty(), "{path}");
        }
    }

    #[test]
    fn full_body_bucket_still_accepts_headers_without_reading_more_prefixes() {
        let mut patch = String::from("--- /dev/null\n+++ b/first.rs\n@@ -0,0 +1,10 @@\n");
        for i in 0..10 {
            patch.push_str(&format!("+fn entry{i}() {{}}\n"));
        }
        patch.push_str(
            "--- a/next.rs\n+++ b/next.rs\n@@ -5 +5 @@ fn caller() {\n-old();\n+new();\n",
        );
        let names = symbols_with_source(&patch, "", |path| panic!("unnecessary read of {path}"));
        assert_eq!(names.len(), 10);
        assert!(names.contains("caller"));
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

    fn commit_files(git: &Repo<'_>) {
        git.read(&["add", "."]).unwrap();
        git.read(&[
            "-c",
            "user.name=Sample",
            "-c",
            "user.email=sample@example.com",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--no-gpg-sign",
            "-qm",
            "Add callers",
        ])
        .unwrap();
    }

    #[test]
    fn clipping_boundaries_use_original_byte_offsets_and_displayed_characters() {
        let text = "\tlog(\"界Checkout\");\tCheckout /* note */ ();";
        let line = code_only_for(text, "index.ts");
        let names = BTreeSet::from(["Checkout".to_owned()]);
        let rank = |width| score(&line, excerpt(text, width).1, &names);
        let name_end = "log(\"界Checkout\");Checkout".chars().count();
        let paren_end = name_end + " /* note */ (".len();
        assert_eq!(rank(name_end - 1), None);
        assert_eq!(rank(name_end), Some((false, 8)));
        assert_eq!(rank(paren_end - 1), Some((false, 8)));
        assert_eq!(rank(paren_end), Some((true, 8)));
    }

    #[test]
    fn trimmed_component_gaps_keep_calls_at_their_source_offsets() {
        let names = BTreeSet::from(["Checkout".to_owned()]);
        for prefix in [
            r#"<p title="Checkout">a</p>            <script>"#,
            r#"<script>log("Checkout");            </script><script setup>"#,
        ] {
            let text = format!("{prefix} /* {} */ Checkout()</script>", "x".repeat(200));
            let line = code_only_for(&text, "Page.vue");
            let call = line.code.find("Checkout").unwrap();
            assert_eq!(
                line.source_offset(call),
                text.rfind("Checkout").unwrap(),
                "{prefix}"
            );
            assert_eq!(score(&line, excerpt(&text, 160).1, &names), None);
            assert_eq!(score(&line, text.len(), &names), Some((true, 8)));
        }
    }

    #[test]
    fn clipped_identifiers_cannot_become_names_or_declaration_keywords() {
        let names = BTreeSet::from(["Checkout".to_owned()]);
        let rank = |prefix: &str, rest: &str| {
            let text = format!("{prefix}{rest}");
            score(&code_only_for(&text, "view.js"), prefix.len(), &names)
        };
        assert_eq!(rank("Checkout", "Helper();"), None);
        assert_eq!(
            rank("Checkout({ virtual", "ized: true });"),
            Some((true, 8))
        );
        assert_eq!(rank("class Checkout { override", "Value = true; }"), None);
    }

    #[test]
    fn clipped_examples_cannot_displace_visible_executable_calls() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        let long = "x".repeat(200);
        std::fs::write(
            git.dir.join("client.ts"),
            format!(
                "log(\"Checkout\", \"{long}\"); Checkout();\n\
                 /* Checkout {long} */ Checkout();\n\
                 Checkout();\n\
                 /* docs\n\
                 Checkout {long} */ Checkout();\n\
                 /* docs\n\
                 Checkout */ Checkout();\n"
            ),
        )
        .unwrap();
        commit_files(&git);
        let names = BTreeSet::from(["Checkout".to_owned()]);
        assert_eq!(
            find(&git, &["index.ts"], &names).unwrap(),
            [
                "client.ts:3:Checkout();",
                "client.ts:7:Checkout */ Checkout();",
            ]
        );
    }

    #[test]
    fn clipped_rows_keep_visible_calls_and_rank_visible_syntax() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        let long = "x".repeat(200);
        std::fs::write(
            git.dir.join("a.ts"),
            format!(
                "const ref = Checkout; log(\"{long}\"); Checkout();\n\
                 Checkout /* {long} */ ();\n\
                 log(\"Checkout\"); Checkout(); // {long}\n\
                 Checkout();\n"
            ),
        )
        .unwrap();
        std::fs::write(
            git.dir.join("b.ts"),
            format!("\tlog(\"{}\");\tCheckout(); // {long}\n", "界".repeat(120)),
        )
        .unwrap();
        std::fs::write(
            git.dir.join("c.js"),
            format!("Checkout(\"{long}\", {{ override: true }});\n"),
        )
        .unwrap();
        commit_files(&git);
        let names = BTreeSet::from(["Checkout".to_owned()]);
        let rows = find(&git, &["index.ts"], &names).unwrap();
        assert_eq!(rows.len(), 4, "{rows:?}");
        assert!(rows[0].starts_with("a.ts:3:log(\"Checkout\"); Checkout();"));
        assert_eq!(rows[1], "a.ts:4:Checkout();");
        assert!(rows[2].starts_with("b.ts:1:") && rows[2].contains("Checkout();"));
        assert!(rows[3].starts_with("c.js:1:Checkout(") && !rows[3].contains("override"));
        assert!(rows.iter().all(|row| row.chars().count() <= 170));
    }

    #[test]
    fn exact_size_unterminated_caller_is_complete_but_an_overrun_is_not() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        let fill = 128 * 1024 - "//\nCheckout();".len();
        for (path, extra) in [("a.ts", ""), ("b.ts", " ")] {
            let source = format!("//{}\nCheckout();{extra}", "x".repeat(fill));
            std::fs::write(git.dir.join(path), source).unwrap();
        }
        commit_files(&git);
        let names = BTreeSet::from(["Checkout".to_owned()]);
        assert_eq!(
            find(&git, &["model.ts"], &names).unwrap(),
            ["a.ts:2:Checkout();"]
        );
    }

    #[test]
    fn shifts_and_line_splices_preserve_later_callers() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        for (path, source) in [
            (
                "macro.hpp",
                "const char *fmt = PRIuPTR\"https:\\\n//host\"; Checkout();",
            ),
            ("view.js", "const n = value<<bits>>1;\nCheckout();"),
            (
                "view.cpp",
                "const char *glob = \"assets\\\n/*.png\";\nCheckout();",
            ),
            (
                "view.c",
                "const char *url = \"https:\\\n//host\"; Checkout();",
            ),
            ("inert.c", "const char *text = \"example:\\\nCheckout();\";"),
        ] {
            std::fs::write(git.dir.join(path), source).unwrap();
        }
        commit_files(&git);
        let names = BTreeSet::from(["Checkout".to_owned()]);
        assert_eq!(
            find(&git, &["model.js"], &names).unwrap(),
            ["view.js:2:Checkout();"]
        );
        assert_eq!(
            find(&git, &["model.cpp"], &names).unwrap(),
            [
                "macro.hpp:2://host\"; Checkout();",
                "view.c:2://host\"; Checkout();",
                "view.cpp:3:Checkout();"
            ]
        );
    }

    #[test]
    fn php_hunk_labels_recover_declarations_without_treating_markup_as_code() {
        let source = "<?php\nfunction calculateTotal($cart) {\n    return 2;\n}";
        let patch = "--- a/cart.php\n+++ b/cart.php\n@@ -3 +3 @@ function calculateTotal($cart) {\n-    return 1;\n+    return 2;";
        let names = symbols_with_source(patch, "", |_| Some(source.into()));
        assert_eq!(names, BTreeSet::from(["calculateTotal".to_owned()]));
        assert_eq!(symbols(patch, ""), names);
        for label in [
            "<p>function example()</p>",
            "// function example()",
            "/* function example() */",
        ] {
            let example = patch.replace("function calculateTotal($cart) {", label);
            assert!(symbols(&example, "").is_empty(), "{label}");
        }
        assert!(symbols("function example() {}", "cart.php").is_empty());
    }

    #[test]
    fn php_markup_does_not_hide_or_invent_callers() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        for (path, source) in [
            ("glob.php", "<p>\nSee src/*.php <?php Checkout(); ?>\n</p>"),
            (
                "url.php",
                "<p>\nSee https://docs.example <?= Checkout() ?>\n</p>",
            ),
            ("view.php", "<p>Don't forget</p>\n<?php\nCheckout();"),
            ("welcome.php", "Welcome, don't forget\n<?php\nCheckout();"),
            ("example.php", "Checkout();\nCheckout();"),
            ("comments.php", "<?php\n// Checkout();\n/* Checkout(); */"),
            (
                "literals.php",
                "<?php\n$url = 'https://example'; Checkout();\n$glob = \"src/*.php\"; Checkout();",
            ),
            (
                "mixed.php",
                "<?php setup(); ?>\n<p>Checkout();</p>\n<?= Checkout() ?>",
            ),
        ] {
            std::fs::write(git.dir.join(path), source).unwrap();
        }
        commit_files(&git);
        let names = symbols(
            "--- a/model.php\n+++ b/model.php\n@@ -5 +5 @@ public function Checkout() {\n-old();\n+new();",
            "",
        );
        assert_eq!(
            find(&git, &["model.php"], &names).unwrap(),
            [
                "glob.php:2:See src/*.php <?php Checkout(); ?>",
                "literals.php:2:$url = 'https://example'; Checkout();",
                "literals.php:3:$glob = \"src/*.php\"; Checkout();",
                "mixed.php:3:<?= Checkout() ?>",
                "url.php:2:See https://docs.example <?= Checkout() ?>",
                "view.php:3:Checkout();",
                "welcome.php:3:Checkout();",
            ]
        );
    }

    #[test]
    fn php_multiline_strings_hide_examples_and_keep_following_callers() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        for (path, source) in [
            (
                "glob.php",
                "<?php\n$glob = \"\nassets/*.png\n\";\nCheckout();",
            ),
            (
                "help.php",
                "<?php\n$help = <<<'TEXT'\nCheckout();\nTEXT;\nCheckout();",
            ),
            ("url.php", "<?php\n$url = 'https:\n//host'; Checkout();"),
        ] {
            std::fs::write(git.dir.join(path), source).unwrap();
        }
        commit_files(&git);
        let names = BTreeSet::from(["Checkout".to_owned()]);
        assert_eq!(
            find(&git, &["model.php"], &names).unwrap(),
            [
                "glob.php:5:Checkout();",
                "help.php:5:Checkout();",
                "url.php:3://host'; Checkout();"
            ]
        );
    }

    #[test]
    fn multiline_js_regex_context_preserves_references() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        for (path, source) in [
            (
                "condition.ts",
                "if (\n  enabled\n) /[/*]/.test(value) && Checkout();",
            ),
            (
                "delimiter.ts",
                "if (\n  enabled\n) /[*/][//]/.test(value) && Checkout();",
            ),
            (
                "division.tsx",
                "const ratio = total\n  / count && /[//]/.test(value) && Checkout();",
            ),
            (
                "wrapped.vue",
                "<script>\nif\n  (ready) /[/*]/.test(value) && Checkout();\n</script>",
            ),
            (
                "escaped.mjs",
                "if (\n  enabled) /https?:\\/\\//.test(value) && Checkout();",
            ),
            (
                "inert.js",
                "if (\n  enabled\n) /[/*]Checkout/.test(value); // Checkout();",
            ),
            (
                "spread.js",
                "const parts = [.../[/*]/.exec(path)];\nCheckout();",
            ),
            (
                "operand.js",
                "const ratio = total / /[/*]Checkout/.exec(path)[0].length;\nCheckout();",
            ),
            ("example.js", "const found = [.../Checkout/.exec(path)];"),
        ] {
            std::fs::write(git.dir.join(path), source).unwrap();
        }
        commit_files(&git);
        let names = BTreeSet::from(["Checkout".to_owned()]);
        assert_eq!(
            find(&git, &["index.ts"], &names).unwrap(),
            [
                "condition.ts:3:) /[/*]/.test(value) && Checkout();",
                "delimiter.ts:3:) /[*/][//]/.test(value) && Checkout();",
                "division.tsx:2:/ count && /[//]/.test(value) && Checkout();",
                r"escaped.mjs:2:enabled) /https?:\/\//.test(value) && Checkout();",
                "operand.js:2:Checkout();",
                "spread.js:2:Checkout();",
                "wrapped.vue:3:(ready) /[/*]/.test(value) && Checkout();",
            ]
        );
    }

    #[test]
    fn markup_after_urls_and_globs_can_resume_at_tags() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        for (path, source) in [
            (
                "banner.svelte",
                "{#if visible}\n  See src/*.ts\n  <Checkout />\n{/if}",
            ),
            ("plain.svelte", "{#if visible}\n  Use Checkout()\n{/if}"),
            (
                "call.js",
                "const card = <p>\nSee https://docs.example</p> && Checkout();",
            ),
            (
                "card.tsx",
                "const card = <p>\nSee https://docs.example <Checkout />\n</p>;",
            ),
            (
                "help.vue",
                "<template>\nSee src/*.ts <Checkout />\n</template>",
            ),
            (
                "link.svelte",
                "<p>\nSee https://docs.example <Checkout />\n</p>",
            ),
            (
                "notes.jsx",
                "// notes\n// docs <Checkout />\n/* docs <Checkout /> */",
            ),
        ] {
            std::fs::write(git.dir.join(path), source).unwrap();
        }
        commit_files(&git);
        let names = BTreeSet::from(["Checkout".to_owned()]);
        assert_eq!(
            find(&git, &["index.tsx"], &names).unwrap(),
            [
                "call.js:2:See https://docs.example</p> && Checkout();",
                "banner.svelte:3:<Checkout />",
                "card.tsx:2:See https://docs.example <Checkout />",
                "help.vue:2:See src/*.ts <Checkout />",
                "link.svelte:2:See https://docs.example <Checkout />",
            ]
        );
    }

    #[test]
    fn continued_javascript_strings_can_end_after_leading_slashes() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        std::fs::write(
            git.dir.join("view.ts"),
            "const note = \"example\\\n// text\"; Checkout();\n",
        )
        .unwrap();
        commit_files(&git);
        let names = BTreeSet::from(["Checkout".to_owned()]);
        assert_eq!(
            find(&git, &["model.ts"], &names).unwrap(),
            ["view.ts:2:// text\"; Checkout();"]
        );
    }

    #[test]
    fn cpp_raw_strings_can_end_after_comment_markers() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        std::fs::write(
            git.dir.join("view.cpp"),
            "auto note = R\"globs(\n// icons)globs\"; Checkout();\n",
        )
        .unwrap();
        commit_files(&git);
        let names = BTreeSet::from(["Checkout".to_owned()]);
        assert_eq!(
            find(&git, &["model.hpp"], &names).unwrap(),
            ["view.cpp:2:// icons)globs\"; Checkout();"]
        );
    }

    #[test]
    fn csharp_verbatim_strings_can_resume_after_comment_markers() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        std::fs::write(
            git.dir.join("View.cs"),
            "var note = $@\"example\n// {Checkout()}\n/* text\"; Checkout();\n// Checkout();\n",
        )
        .unwrap();
        commit_files(&git);
        let names = BTreeSet::from(["Checkout".to_owned()]);
        assert_eq!(
            find(&git, &["Model.cs"], &names).unwrap(),
            [
                "View.cs:2:// {Checkout()}",
                "View.cs:3:/* text\"; Checkout();",
            ]
        );
    }

    #[test]
    fn callers_after_multiline_interpolations_survive_comment_prefiltering() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        let cases = [
            (
                "View.kt",
                r#"val url = "${scheme("#,
                r#")}://host"; Checkout()"#,
            ),
            (
                "View.kts",
                r#"val url = "${scheme("#,
                r#")}/*path"; Checkout()"#,
            ),
            (
                "View.scala",
                r#"val url = s"${scheme("#,
                r#")}://host"; Checkout()"#,
            ),
            (
                "View.dart",
                "final url = '${scheme(",
                ")}://host'; Checkout();",
            ),
            (
                "View.swift",
                r##"let url = #"\#(scheme("##,
                r##"))://host"#; Checkout()"##,
            ),
        ];
        // Quoted examples in ordinary comments must not exhaust the 32 file reads.
        for i in 0..32 {
            let ext = ["kt", "kts", "dart", "scala", "swift"][i % 5];
            std::fs::write(
                git.dir.join(format!("{i:02}.{ext}")),
                "// setup\n// \"Checkout()\"\n",
            )
            .unwrap();
        }
        for (name, first, last) in cases {
            let text = format!("{first}\n  env\n{last}\n// example: {last}\n");
            std::fs::write(git.dir.join(name), text).unwrap();
        }
        commit_files(&git);
        let names = BTreeSet::from(["Checkout".to_owned()]);
        let mut hits = find(&git, &["Model.kt", "Model.dart", "Model.swift"], &names).unwrap();
        hits.sort();
        let mut expected = cases.map(|(name, _, last)| format!("{name}:3:{last}"));
        expected.sort();
        assert_eq!(hits, expected);
    }

    #[test]
    fn swift_interpolations_survive_the_line_comment_filter() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        for (i, hashes) in ["", "#", "##"].iter().enumerate() {
            let source = format!(
                "let note = {hashes}\"\"\"\n// \\{hashes}(Checkout())\n\"\"\"{hashes}\n// \\{hashes}(Checkout())\n"
            );
            std::fs::write(git.dir.join(format!("view{i}.swift")), source).unwrap();
        }
        commit_files(&git);
        let names = BTreeSet::from(["Checkout".to_owned()]);
        assert_eq!(
            find(&git, &["model.swift"], &names).unwrap(),
            [
                r"view0.swift:2:// \(Checkout())",
                r"view1.swift:2:// \#(Checkout())",
                r"view2.swift:2:// \##(Checkout())",
            ]
        );
    }

    #[test]
    fn source_bytes_are_shared_and_two_top_calls_stop_the_stream() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        for i in 0..5 {
            // Reading through these late hits would consume the entire budget.
            std::fs::write(
                git.dir.join(format!("a{i}.ts")),
                format!(
                    "// job\nRunner();\nRunner();\n// {}\nRunner();\n",
                    "x".repeat(120 * 1024)
                ),
            )
            .unwrap();
            // These intervening comments really do have to be scanned.
            std::fs::write(
                git.dir.join(format!("c{i}.ts")),
                format!("/* {}\nRunner();\n*/\n", "x".repeat(120 * 1024)),
            )
            .unwrap();
        }
        std::fs::write(git.dir.join("b.ts"), "// real\nRunner();\n").unwrap();
        std::fs::write(git.dir.join("d.ts"), "// beyond budget\nRunner();\n").unwrap();
        commit_files(&git);
        let names = BTreeSet::from(["Runner".to_owned()]);
        let rows = find(&git, &["index.ts"], &names).unwrap();
        assert_eq!(rows.len(), 11, "{rows:?}");
        assert_eq!(rows.last().unwrap(), "b.ts:2:Runner();");

        // A name outside the grep limit must not raise the score needed to
        // stop after the two best hits in each of the first five files.
        let mut capped = BTreeSet::from(["Runner".to_owned(), "zz_unsearched_name".to_owned()]);
        capped.extend((0..9).map(|i| format!("arg{i}")));
        assert_eq!(find(&git, &["index.ts"], &capped).unwrap(), rows);
    }

    #[test]
    fn clipped_only_names_cannot_spend_caller_read_slots() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        for i in 0..32 {
            let path = format!("{i:02}.ts");
            // The second excerpt ends exactly at Checkout inside CheckoutHelper.
            let padding = 170 - format!("{path}:3:log(\"\"); Checkout").len();
            let filler = "界".repeat(padding);
            let gap = " ".repeat(180);
            std::fs::write(
                git.dir.join(path),
                format!(
                    "// setup\nCheckoutHelper();{gap}Checkout();\n\
                     log(\"{filler}\"); CheckoutHelper(); Checkout();\n\
                     /* old */ // Checkout();\n"
                ),
            )
            .unwrap();
        }
        std::fs::write(git.dir.join("view.ts"), "// setup\nCheckout();\n").unwrap();
        commit_files(&git);
        let names = BTreeSet::from(["Checkout".to_owned()]);
        assert_eq!(
            find(&git, &["index.ts"], &names).unwrap(),
            ["view.ts:2:Checkout();"]
        );
    }

    #[test]
    fn bounded_source_reads_prefer_nearby_callers_and_preserve_direct_hits() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        for dir in ["apps", "src"] {
            std::fs::create_dir(git.dir.join(dir)).unwrap();
        }
        // Exhaust the file cap on distant matches that need comment state.
        for i in 0..40 {
            std::fs::write(
                git.dir.join(format!("apps/{i:02}.ts")),
                "/* example\nCheckout();\n*/\n",
            )
            .unwrap();
            // Line comments and clipped matches must not take a blob slot.
            let comments = format!(
                "// Checkout();\n/* Checkout() */\n  // Checkout();\nfunction help() {{ /* Checkout() */ }}\n{}Checkout();\n",
                "x ".repeat(100)
            );
            for ext in ["ts", "js"] {
                std::fs::write(git.dir.join(format!("src/{i:02}.{ext}")), &comments).unwrap();
            }
        }
        std::fs::write(
            git.dir.join("src/interpolation.ts"),
            "const note = `example\n// ${Checkout()}\n`;\n",
        )
        .unwrap();
        std::fs::write(
            git.dir.join("src/terminator.ts"),
            "/* notes\n// */ Checkout();\n",
        )
        .unwrap();
        std::fs::write(
            git.dir.join("src/view.ts"),
            "import { Checkout } from './model';\nCheckout();\nCheckout();\n",
        )
        .unwrap();
        std::fs::write(git.dir.join("apps/z.ts"), "Checkout();\nCheckout();\n").unwrap();
        std::fs::write(
            git.dir.join("src/widget.tsx"),
            "const label = <div>\n/* {Checkout()} */\n</div>;",
        )
        .unwrap();
        commit_files(&git);
        let names = BTreeSet::from(["Checkout".to_owned()]);
        assert_eq!(
            find(&git, &["src/model.ts"], &names).unwrap(),
            [
                "src/interpolation.ts:2:// ${Checkout()}",
                "src/terminator.ts:2:// */ Checkout();",
                "src/view.ts:2:Checkout();",
                "src/view.ts:3:Checkout();",
                "src/widget.tsx:2:/* {Checkout()} */",
                "apps/z.ts:1:Checkout();",
            ]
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
