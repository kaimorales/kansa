//! Lightweight leads for languages and files outside the syntax index.
use super::{clipped, Repo};
use crate::investigations::code_only_for;
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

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
    let mut headers = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut old = None;
    let mut new = None;
    for line in text.lines().filter(|l| l.len() <= 2048) {
        let path = if path.is_empty() {
            if let Some(raw) = line.strip_prefix("--- ") {
                old = crate::diff::clean_diff_path(raw, "a/");
                new = None;
                continue;
            }
            if let Some(raw) = line.strip_prefix("+++ ") {
                new = crate::diff::clean_diff_path(raw, "b/");
                continue;
            }
            if line.starts_with('-') {
                old.as_deref()
            } else {
                new.as_deref().or(old.as_deref())
            }
            .unwrap_or_default()
        } else {
            path
        };
        let header = line.starts_with("@@ ");
        let bucket = if header { &mut headers } else { &mut names };
        if bucket.len() >= 10 {
            continue;
        }
        let line = line.trim_start_matches(['+', '-', ' ']);
        let (_, code) = code_only_for(line, path);
        if let Some(name) = declaration(&code).filter(|n| (4..=64).contains(&n.len())) {
            bucket.insert(name.to_string());
        }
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
    let hits = git.read(&args)?;
    let mut candidates = Vec::new();
    for (path, number, text) in super::grep_rows(&hits) {
        if targets.contains(&path) {
            continue;
        }
        let prefix = format!("{path}:{number}:");
        let snippet = clipped(text.trim(), 170usize.saturating_sub(prefix.chars().count()));
        let (_, code) = code_only_for(&snippet, path);
        let declared = declaration(&code);
        let is_override = words(&code).any(|(w, _)| w == "override");
        // Prefer an invocation or subclass override, then the more specific name.
        // Stable sort preserves Git's file and line order for equally ranked matches.
        let Some(score) = words(&code)
            .filter(|(word, _)| names.contains(*word) && (declared != Some(*word) || is_override))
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
