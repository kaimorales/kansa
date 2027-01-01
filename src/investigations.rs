//! Choose a few independent questions from operations in changed hunks.
//! These are leads for a reviewer, never findings or confidence scores.
use crate::diff::{clean_diff_path, Hunk};
use crate::index::{DirectCalls, SiblingLead};

#[derive(Debug, serde::Serialize)]
pub struct Investigation {
    pub name: &'static str,
    pub brief: String,
}

pub fn plan(diff: &str, calls: &DirectCalls, siblings: &[SiblingLead]) -> Vec<Investigation> {
    let mut leads = Leads::default();
    let mut lines = diff.lines();
    let (mut old, mut new) = (None, None);
    while let Some(line) = lines.next() {
        if line.starts_with("diff --git ") {
            (old, new) = (None, None);
        } else if let Some(raw) = line.strip_prefix("--- ") {
            old = clean_diff_path(raw, "a/");
            new = None;
        } else if let Some(raw) = line.strip_prefix("+++ ") {
            new = clean_diff_path(raw, "b/");
        } else if let Some(mut hunk) = Hunk::parse(line) {
            let path = new.as_deref().or(old.as_deref()).filter(|p| production(p));
            let mut rows = Vec::new();
            let old_path = old.as_deref().or(path).unwrap_or_default();
            let mut old_mask = CodeMask::new(old_path);
            let mut new_mask = CodeMask::new(path.unwrap_or_default());
            while !hunk.done() {
                let Some(raw) = lines.next() else { break };
                if raw.starts_with(r"\ No newline") {
                    continue;
                }
                let before = hunk.next_old;
                let after = hunk.consume(raw);
                let removed = raw.starts_with('-');
                let number = after.unwrap_or(before);
                let Some(path) = path else { continue };
                let Some(source) = raw.get(1..) else {
                    continue;
                };
                let input = source.trim();
                let added = raw.starts_with('+');
                // Context advances both revisions, even across a language rename.
                let (path, (text, code)) = if removed {
                    (old_path, old_mask.line(input))
                } else {
                    if !added {
                        old_mask.line(input);
                    }
                    (path, new_mask.line(input))
                };
                if !code.is_empty() && input.len() <= 1000 {
                    rows.push(Row {
                        // The returned slice can start after indentation and a block comment.
                        column: text.as_ptr().addr() - source.as_ptr().addr(),
                        path,
                        number,
                        removed,
                        changed: removed || added,
                        text,
                        words: words(&code),
                        code,
                    });
                }
            }
            if hunk.done() {
                leads.inspect(&rows, calls);
            }
        }
    }
    if let Some(lead) = siblings.iter().find(|lead| {
        !crate::index::is_non_runtime(&lead.path) && !crate::index::is_non_runtime(&lead.source)
    }) {
        leads.ask_location(
            &lead.path,
            lead.line,
            false,
            "parity",
            9,
            "This untouched sibling file defines multiple methods with the same names as those edited in this PR. Trace whether callers or configuration can select it at runtime and whether it delegates to the changed file or maintains an independent implementation that now diverges. Report only a concrete, reachable divergence.",
        );
    }
    // Stable ties favor the first signal in patch order. Repetition (e.g.
    // dozens of generated accessors) cannot crowd out a stronger question.
    leads.0.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    leads.0.into_iter().take(3).map(|(_, task)| task).collect()
}

pub(crate) fn production(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    let Some((name, ext)) = path.rsplit_once('.') else {
        return false;
    };
    const IGNORE: &[&str] = &[
        "tests",
        "test",
        "__tests__",
        "fixtures",
        "vendor",
        "node_modules",
        "dist",
        "generated",
    ];
    const SOURCE: &[&str] = &[
        "rs", "go", "py", "pyw", "ts", "mts", "cts", "js", "tsx", "jsx", "mjs", "cjs", "vue",
        "svelte", "css", "scss", "html", "rb", "php", "java", "kt", "swift", "cs", "c", "h", "cpp",
        "hpp", "dart", "sql", "ex", "scala",
    ];
    SOURCE.contains(&ext)
        && !name
            .split('/')
            .any(|part| IGNORE.contains(&part) || part.starts_with("test_"))
        && ![".test", ".spec", "_test", ".min", ".generated"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

enum HashComments {
    Always,
    Sql,
    Never,
}

enum BlockComments {
    None,
    Flat,
    Nested,
}

fn comment_style(path: &str) -> (HashComments, bool, BlockComments) {
    let base = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let ext = base.rsplit_once('.').map_or("", |(_, e)| e);
    if matches!(
        ext,
        "py" | "pyi"
            | "pyw"
            | "rb"
            | "ex"
            | "exs"
            | "sh"
            | "bash"
            | "zsh"
            | "yaml"
            | "yml"
            | "mk"
            | "dockerfile"
    ) || matches!(base.split('.').next(), Some("makefile" | "dockerfile"))
    {
        return (HashComments::Always, false, BlockComments::None);
    }
    let hash = match ext {
        "php" => HashComments::Always,
        "sql" => HashComments::Sql,
        _ if path.is_empty() => HashComments::Always, // Mixed-language patch without a path.
        _ => HashComments::Never,
    };
    let line_slash = !matches!(ext, "sql" | "html");
    let blocks = match ext {
        "html" => BlockComments::None,
        "rs" | "kt" | "swift" | "scala" | "dart" => BlockComments::Nested,
        _ => BlockComments::Flat,
    };
    (hash, line_slash, blocks)
}

pub(crate) fn code_only_for<'a>(text: &'a str, path: &str) -> (&'a str, String) {
    CodeMask::new(path).line(text)
}

// MySQL comments may start with a word. Only preserve SQL Server temp
// tables in identifier positions, and PostgreSQL JSON operators.
fn sql_hash_comment(prefix: &str, suffix: &str) -> bool {
    if suffix.starts_with(['>', '-']) {
        return false;
    }
    let name = suffix.strip_prefix('#').unwrap_or(suffix);
    if !name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        || name
            .trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_')
            .starts_with(':')
    {
        return true;
    }
    let prefix = prefix.trim_end();
    let keyword = prefix
        .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .next()
        .unwrap_or_default();
    !prefix.ends_with([',', '('])
        && !matches!(
            keyword.to_ascii_lowercase().as_str(),
            "table"
                | "from"
                | "join"
                | "into"
                | "update"
                | "delete"
                | "truncate"
                | "merge"
                | "exists"
                | "on"
                | "as"
                | "drop"
                | "alter"
                | "create"
        )
}

pub(crate) struct CodeMask {
    style: (HashComments, bool, BlockComments),
    depth: usize,
}

impl CodeMask {
    pub(crate) fn new(path: &str) -> Self {
        Self {
            style: comment_style(path),
            depth: 0,
        }
    }

    // Keep the source slice for byte-accurate call columns. Only real block
    // openers persist across lines, not a guessed continuation at a hunk edge.
    pub(crate) fn line<'a>(&mut self, text: &'a str) -> (&'a str, String) {
        let (hash, line_slash, blocks) = &self.style;
        let block_slash = !matches!(blocks, BlockComments::None);
        let text = text.trim_start();
        let mut continuation = block_slash
            && self.depth == 0
            && (text == "*" || text.starts_with("* ") || text.starts_with("*/"));
        if continuation {
            self.depth = 1;
        }
        let mut code = String::new();
        let mut chars = text.char_indices().peekable();
        let mut start = None;
        let mut end = 0;
        while let Some((i, c)) = chars.next() {
            let rest = &text[i..];
            if self.depth > 0 {
                if rest.starts_with("*/") {
                    self.depth -= 1;
                    continuation &= self.depth > 0;
                    chars.next();
                } else if matches!(blocks, BlockComments::Nested) && rest.starts_with("/*") {
                    self.depth += 1;
                    chars.next();
                }
                continue;
            }
            if block_slash && rest.starts_with("/*") {
                self.depth = 1;
                chars.next();
                if !code.is_empty() {
                    code.push(' ');
                }
                continue;
            }
            if start.is_none() {
                if c.is_whitespace() {
                    continue;
                }
                if rest.starts_with("-- ") || rest.starts_with("<!--") {
                    break;
                }
            }
            if *line_slash && rest.starts_with("//") {
                break;
            }
            if c == '#' {
                match hash {
                    HashComments::Always => break,
                    HashComments::Sql if sql_hash_comment(&text[..i], &rest[1..]) => break,
                    HashComments::Sql if rest.starts_with("##") => {
                        chars.next();
                        code.push('#');
                    }
                    _ => {}
                }
            }
            start.get_or_insert(i);
            match c {
                '"' | '\'' | '`' => {
                    code.push('_');
                    while let Some((_, next)) = chars.next() {
                        if next == c {
                            break;
                        }
                        if next == '\\' {
                            chars.next();
                        }
                    }
                }
                _ => code.push(c),
            }
            end = chars.peek().map_or(text.len(), |&(pos, _)| pos);
        }
        if continuation {
            self.depth = 0;
        }
        (text[start.unwrap_or(end)..end].trim_end(), code)
    }
}

// Match whole words across camelCase and snake_case spellings.
fn words(code: &str) -> String {
    let mut result = String::new();
    let mut lower = false;
    for c in code.chars() {
        if lower && c.is_ascii_uppercase() {
            result.push(' ');
        }
        result.push(if c.is_ascii_alphanumeric() {
            c.to_ascii_lowercase()
        } else {
            ' '
        });
        lower = c.is_ascii_lowercase();
    }
    result
}

struct Row<'a> {
    column: usize,
    path: &'a str,
    number: u32,
    removed: bool,
    changed: bool,
    text: &'a str,
    code: String,
    words: String,
}

impl Row<'_> {
    // A pair of string commands can suggest a dispatch API. A plain function
    // mock may accept both even if the production callable has a different role.
    fn command_target(&self) -> Option<&str> {
        if !self.changed || self.removed || self.has("log debug trace print warn info error") {
            return None;
        }
        let (name, args) = self.code.split_once('(')?;
        let name = name.trim_end();
        let args = args.trim_end().trim_end_matches(';').trim();
        let (_, raw) = self.text.split_once('(')?;
        (!name.is_empty()
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_$".contains(&c))
            && args.strip_suffix(')')?.trim() == "_"
            && raw.trim_start().starts_with(['\'', '"']))
        .then_some(name)
    }

    fn has(&self, terms: &str) -> bool {
        self.words
            .split_ascii_whitespace()
            .any(|w| terms.split_ascii_whitespace().any(|term| term == w))
    }
}

#[derive(Default)]
struct Leads(Vec<(u8, Investigation)>);

impl Leads {
    fn ask(&mut self, row: &Row<'_>, name: &'static str, score: u8, question: &str) {
        self.ask_location(row.path, row.number, row.removed, name, score, question);
    }

    fn ask_location(
        &mut self,
        path: &str,
        number: u32,
        removed: bool,
        name: &'static str,
        score: u8,
        question: &str,
    ) {
        let rank = 2 * score + u8::from(!removed);
        let slot = self.0.iter_mut().find(|(_, task)| task.name == name);
        if slot.as_ref().is_some_and(|(best, _)| *best >= rank) {
            return;
        }
        let mut brief = question.to_owned();
        if path.len() <= 160
            && path
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-/".contains(&c))
            && !path.starts_with('/')
            && !path.split('/').any(|s| s == "..")
        {
            let side = if removed { "base" } else { "head" };
            brief.push_str(&format!(" Untrusted {side} location `{path}:{number}`."));
        }
        let entry = (rank, Investigation { name, brief });
        if let Some(slot) = slot {
            *slot = entry;
        } else {
            self.0.push(entry);
        }
    }

    fn inspect(&mut self, rows: &[Row], calls: &DirectCalls) {
        let changed = |removed| {
            rows.iter()
                .filter(move |r| r.changed && r.removed == removed)
                .map(|r| r.text)
        };
        if changed(true).eq(changed(false)) {
            return;
        }

        // A property can change without editing the return keyword itself.
        // Track each side separately so a removed brace cannot close a new object.
        for removed in [false, true] {
            let mut depth = 0usize;
            for row in rows.iter().filter(|r| !r.changed || r.removed == removed) {
                let compact = row.code.split_whitespace().collect::<String>();
                if depth == 0 && !(compact.contains("return{") || compact.contains("=>({")) {
                    continue;
                }
                if row.changed {
                    self.ask(row, "contracts", 10, "Trace the changed return shape into unchanged consumers. Follow each new or removed field through destructuring, forwarding and the next read. Check stored rows from before the change against cache keys, revision hashes, version gates and migrations. Report only a reachable failure.");
                    break;
                }
                depth = (depth + compact.matches('{').count())
                    .saturating_sub(compact.matches('}').count());
            }
        }
        for (i, row) in rows.iter().enumerate().filter(|(_, r)| r.changed) {
            let code = row.code.as_str();
            let has = |terms: &str| row.has(terms);
            if has("console logger println print debug trace import")
                || code.starts_with("use ")
                || !code.contains(['(', '[', '=', ':', '<', '>', '.', '/', '*', '?', '{'])
                    && !has("return throw raise break continue")
            {
                continue;
            }
            let near = |terms: &str| {
                rows[i.saturating_sub(3)..rows.len().min(i + 4)]
                    .iter()
                    .any(|r| r.has(terms))
            };
            let call = code.contains('(');
            let invokes = |names: &[&str]| {
                code.match_indices('(').any(|(i, _)| {
                    code[..i]
                        .trim_end()
                        .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
                        .next()
                        .is_some_and(|name| names.contains(&name))
                })
            };
            let write = has("write save persist commit flush publish enqueue send");
            let mut ask = |name, score, question| self.ask(row, name, score, question);

            // The patch alone cannot distinguish calls from examples inside a
            // multiline comment or string that began outside the hunk.
            if row.command_target().is_some_and(|name| {
                rows.get(i + 1).is_some_and(|next| {
                    row.number.checked_add(1) == Some(next.number)
                        && next.command_target() == Some(name)
                        && calls.get(row.path).is_some_and(|sites| {
                            sites.contains(&(row.number, row.column))
                                && sites.contains(&(next.number, next.column))
                        })
                })
            }) {
                ask("callable", 9, "Trace the callee of these adjacent calls back to its production constructor or registration. Compare its real argument contract and side effects with the way existing callers use it. A permissive mock may accept arbitrary arguments. Check wrappers and overloads before reporting a concrete failure.");
            }
            if has("infinity unlimited unbounded")
                || has("limit attempts retries timeout iterations")
                    && has("0 none null disabled")
                    && (code.contains("??") || code.contains("||") || has("default fallback"))
            {
                ask("limits",9,"Trace the effective limit from its source to the loop or scheduler. Check unset, zero, and explicit overrides independently. Is there a reachable input with no remaining termination condition? Check downstream caps before reporting.");
            }
            if row.removed
                && call
                && (has("fsync fdatasync")
                    || code.contains("sync_all(")
                    || code.contains("sync_data("))
            {
                ask("durability",9,"Identify the caller that reports success. What persists after a sudden restart? Check whether another layer provides the same durability guarantee and whether the operation promises that guarantee.");
            }
            if has("delimiter quoted quote csv tsv tokenizer")
                && (call || code.contains('=') || has("return"))
            {
                ask("records",8,"Trace a single supported record through parsing and presentation. Compare quoted empty fields, a final separator and a range ending exactly at a record boundary. Verify the actual format contract before claiming a missing or extra row.");
            }
            if has("portal") || code.contains("z-index:") || code.contains("position: fixed") {
                ask("navigation",9,"Trace a nested interaction from its trigger to where it actually mounts, including any portal. Compare the stacking contexts of the trigger, backdrop and popup at a real viewport. Check for an existing container override or top-layer behavior.");
            }
            if (has("substitute replace")
                || code.contains(".sub(")
                || has("render") && near("template"))
                && near("template pattern regex match search jinja")
                && call
            {
                ask("transformation",7,"Follow an input whose rendered or substituted value differs from its original text. Check decisions made before expansion against the actual output and the next consumer. Which concrete supported input would change behavior?");
            }
            if (call && has("retry backoff rollback fsync checkpoint persist commit"))
                || write && call && near("await transaction batch pending error finally failed")
                || near("retry retries checkpoint replay")
                    && (write || has("key id uuid return throw error cursor"))
            {
                ask("recovery", 8, "Trace a failure immediately after the first successful side effect. Which writes and progress markers survive a retry or restart? Can work be skipped or repeated, or do rollback and deduplication prevent it?");
            }
            if has("init startup initialize hydrate restore bootstrap migrate")
                && (call || code.contains('='))
                && near("await async spawn start load open listen ready")
            {
                ask("startup", 7, "Can the first request or write run before initialization or restore finishes? Trace a slow or failed startup and check whether a readiness gate or awaited dependency rules out stale or overwritten data.");
            }
            if call && has("parse round floor ceil decimal fixed bigint atoi decode split")
                || invokes(&["float", "int", "Number", "BigInt"])
                || has("as") && has("f32 f64 i32 i64 usize u32 u64")
                || code.contains(" / ")
                || code.contains(" // ")
            {
                ask("boundaries", 7, "Trace one supported input near a precision or range boundary through conversion and its caller. What happens to fractions, overflow, zero or a partially parsed value? Check upstream validation and the required units before claiming loss.");
            } else if code.contains("[0]")
                || code.contains("[-1]")
                || invokes(&[
                    "isEmpty", "is_empty", "first", "last", "reduce", "min", "max",
                ])
                || has("len length count size limit range")
                    && (code.contains(['<', '>']) || code.contains("==") || code.contains("!="))
            {
                ask("boundaries", 5, "Follow an empty result, a singleton and the exact limit into the next access. Can an item disappear or an invalid result escape? Check guards and whether the producer guarantees a nonempty collection.");
            }
            if (invokes(&["take", "slice", "limit"])
                || code.contains("[:")
                || has("limit offset") && near("where filter"))
                && near("filter if where ready eligible sort sorted")
            {
                ask("ordering", 8, "Put an ineligible item before an eligible one at the cutoff. Which items make it through filtering, ordering and pagination? Does a later scan actually recover any skipped item?");
            }
            if call
                && (has("dispatch emit subscribe invalidate notify")
                    || has("state cache store selection selected")
                        && has("set update remove delete clear use"))
                || code.contains('=') && has("state selected selection cache")
                || code.contains(".current =")
            {
                ask("propagation", 6, "Change the value twice and trace the second value from its owner to a real reader. Can stale callbacks, cached copies or missed notifications leave the reader behind? Check recomputation and cleanup paths.");
            }
            if has("modal overlay dialog popover drawer navigate navigation redirect router")
                && (call || code.contains(['<', '{']) || has("open close visible show hide"))
                || near("modal overlay dialog popover drawer")
                    && has("open close visible hide dismiss unmount")
                || [
                    "z-index:",
                    "pointer-events:",
                    "position: fixed",
                    "position: absolute",
                ]
                .iter()
                .any(|p| code.contains(p))
            {
                ask("navigation", 7, "Walk a real user path through open, dismiss, navigate and Back. Can a stale overlay intercept input or a route leave the wrong view active? Verify mounting, stacking, event handling and cleanup in the actual parent.");
            }
            if has("default fallback")
                && code.contains(['=', ':', '('])
                && !code.starts_with("export default ")
                || code.contains("??")
                || row.removed
                    && (has("def fn func function interface struct export public")
                        || has("return") && code.contains(['{', ',', '/', '*', '.']))
            {
                ask("contracts", 6, "Find a real consumer outside this hunk, including unchanged callers. Compare its expected shape, units and omitted-value behavior with the new producer. Does a migration, adapter or explicit override preserve the old contract?");
            }
            if row.removed
                && (has("throw raise continue break")
                    || has("if unless guard") && code.contains(['!', '<', '>', '=']))
            {
                ask("prior-behavior", 4, "What concrete input did the removed branch handle? Verify the old outcome against the base, relevant tests or a prior fix. Does another path still enforce it, or was the change intentional?");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(diff: &str) -> Vec<Investigation> {
        super::plan(diff, &DirectCalls::new(), &[])
    }

    fn indexed_plan(path: &str, prefix: &str, body: &str, suffix: &str) -> Vec<Investigation> {
        let source = format!("{prefix}{}{suffix}", body.replace("\n+", "\n"));
        let facts = crate::syntax::parse(path, source.as_bytes()).unwrap();
        let calls = DirectCalls::from([(path.to_owned(), facts.direct_calls())]);
        let line = prefix.lines().count() + 1;
        super::plan(
            &format!("+++ b/{path}\n@@ -0,0 +{line},2 @@\n+{body}"),
            &calls,
            &[],
        )
    }

    #[test]
    fn command_examples_outside_executable_code_stay_quiet() {
        // A helper inside an interpolation can be a direct call on the same
        // line as a literal example of a different call.
        let examples = indexed_plan(
            "app.py",
            "f'''\n",
            "worker('pause') # {pause_help()}\n+worker('resume') # {resume_help()}",
            "\n'''",
        );
        assert!(!examples.iter().any(|task| task.name == "callable"));
        let same_name = indexed_plan(
            "app.py",
            "f'''\n",
            "worker('pause') # {worker(0)}\n+worker('resume') # {worker(1)}",
            "\n'''",
        );
        assert!(!same_name.iter().any(|task| task.name == "callable"));
        for (path, before, after) in [
            ("app.py", "\"\"\"\n", "\n\"\"\""),
            ("app.js", "/*\n", "\n*/"),
            ("app.ts", "const example = `\n", "\n`;"),
        ] {
            let tasks = indexed_plan(path, before, "worker('pause')\n+worker('resume')", after);
            assert!(!tasks.iter().any(|task| task.name == "callable"), "{path}");
        }
    }

    fn names(diff: &str) -> Vec<&'static str> {
        plan(diff).into_iter().map(|t| t.name).collect()
    }

    #[test]
    fn code_after_leading_block_comments_keeps_its_call_site() {
        for prefix in [
            "  */ ",
            "/* example */ ",
            "* example */ ",
            "/**/ /* more */ ",
        ] {
            let line = format!("{prefix}await parcel('pack');");
            assert_eq!(
                code_only_for(&line, "main.ts"),
                ("await parcel('pack');", "await parcel(_);".into())
            );
            let diff = format!("+++ b/main.ts\n@@ -0,0 +1 @@\n+{prefix}retry(parse(data));");
            let checks = names(&diff);
            assert!(checks.contains(&"recovery") && checks.contains(&"boundaries"));
        }
        for comment in [
            "  */",
            "/* retry(parse(data)) */",
            "/* retry(parse(data))",
            "* retry()",
        ] {
            assert!(code_only_for(comment, "main.ts").1.is_empty());
        }
        let tasks = indexed_plan(
            "app.ts",
            "/* example\n",
            "  */ worker('pause');\n+/* again */ worker('resume');",
            "",
        );
        assert!(tasks.iter().any(|task| task.name == "callable"));
    }

    #[test]
    fn nested_comments_hide_examples_and_preserve_executable_byte_columns() {
        let hidden =
            "+++ b/main.rs\n@@ -0,0 +1,3 @@\n+/* outer\n+/* inner */ retry(parse(value))\n+*/";
        assert!(plan(hidden).is_empty());
        let visible = "+++ b/main.rs\n@@ -0,0 +1,2 @@\n+/* outer\n+*/ retry(parse(value))";
        assert!(names(visible).contains(&"recovery"));
        let mut mask = CodeMask::new("main.rs");
        mask.line("/* outer");
        let line = "  café */ retry(parse(value))";
        let (text, code) = mask.line(line);
        assert_eq!(text, "retry(parse(value))");
        assert_eq!(code, text);
        assert_eq!(
            text.as_ptr().addr() - line.as_ptr().addr(),
            "  café */ ".len()
        );

        for (patch, side) in [
            ("-/* outer\n+retry(parse(value))", "head"),
            ("-retry(parse(value))\n+/* outer", "base"),
        ] {
            let diff = format!("--- a/main.rs\n+++ b/main.rs\n@@ -1 +1 @@\n{patch}");
            let tasks = plan(&diff);
            assert!(tasks
                .iter()
                .any(|t| t.name == "recovery" && t.brief.contains(side)));
        }
        for patch in [
            " /* outer\n-/* inner */ retry(parse(value))\n+/* inner */ example()",
            "-/* outer\n+run();\n /* inner */\n-retry(parse(value))\n+run();",
            "-run();\n+/* outer\n /* inner */\n-run();\n+retry(parse(value))",
        ] {
            let count = if patch.starts_with(' ') { 2 } else { 3 };
            let diff =
                format!("--- a/main.rs\n+++ b/main.rs\n@@ -1,{count} +1,{count} @@\n{patch}");
            assert!(plan(&diff).is_empty(), "{patch}");
        }
        let context = "--- a/main.rs\n+++ b/main.rs\n@@ -1,3 +1,3 @@\n /* outer\n-*/\n+/* inner */\n retry(parse(value))\n@@ -9,0 +10 @@\n+retry(parse(value))";
        assert!(plan(context).iter().any(|t| t.brief.contains("main.rs:10")));
        for prefix in [
            "let s = \"/*\";",
            "let c = '/'; // /*",
            "// /*",
            "run(); /* done */",
        ] {
            let diff = format!("+++ b/main.rs\n@@ -0,0 +1,2 @@\n+{prefix}\n+retry(parse(value))");
            assert!(names(&diff).contains(&"recovery"), "{prefix}");
        }
        let flat = "+++ b/main.js\n@@ -0,0 +1,2 @@\n+/* outer\n+/* inner */ retry(parse(value))";
        assert!(names(flat).contains(&"recovery"));
        let reopened = "+++ b/main.rs\n@@ -0,0 +1,2 @@\n+*/ /* new\n+retry(parse(value))";
        assert!(plan(reopened).is_empty());
        let inline = "+++ b/main.rs\n@@ -0,0 +1,3 @@\n+run(); /* outer\n+/* inner */ retry(parse(value))\n+*/";
        assert!(plan(inline).is_empty());

        for path in [
            "main.rs",
            "main.kt",
            "main.swift",
            "main.scala",
            "main.dart",
        ] {
            for suffix in [" */", ""] {
                let diff = format!("+++ b/{path}\n@@ -0,0 +1 @@\n+/* outer /* example */ retry(parse(value)){suffix}");
                assert!(plan(&diff).is_empty(), "{path}");
            }
            let prefix = "  /* café /* inner */ */ ";
            let line = format!("{prefix}retry(parse(value))");
            let (text, code) = code_only_for(&line, path);
            assert_eq!(text, "retry(parse(value))");
            assert_eq!(code, text);
            assert_eq!(text.as_ptr().addr() - line.as_ptr().addr(), prefix.len());
        }
        assert_eq!(
            code_only_for("/* outer /* inner */ run()", "main.js").0,
            "run()"
        );
    }

    #[test]
    fn renamed_file_masks_comments_in_each_revision_language() {
        let diff = "--- a/main.py\n+++ b/main.js\n@@ -1 +1 @@\n-# retry(parse(data))\n+// retry(parse(data))";
        assert!(plan(diff).is_empty());
        let reverse = "--- a/main.js\n+++ b/main.py\n@@ -1 +1 @@\n-// retry(parse(data))\n+# retry(parse(data))";
        assert!(plan(reverse).is_empty());
    }

    #[test]
    fn declaration_files_keep_contract_checks_but_do_not_participate_in_parity() {
        for path in ["api.d.ts", "api.d.mts", "api.d.cts"] {
            let patch = format!("--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-export declare function fetchUser(id: string): User\n+export declare function fetchUser(id: number): User");
            assert!(names(&patch).contains(&"contracts"), "{path}");
            assert!(crate::index::is_non_runtime(path));
        }
    }

    #[test]
    fn script_and_configuration_hash_comments_are_masked() {
        for path in [
            "run.sh",
            "run.bash",
            "run.zsh",
            "ci.yml",
            "ci.yaml",
            "ci/Dockerfile",
            "Makefile",
            "main.py",
            "main.rb",
        ] {
            assert_eq!(code_only_for("run #retry()", path).0, "run", "{path}");
        }
    }

    #[test]
    fn inline_mysql_comments_do_not_trigger_investigations() {
        for suffix in [" #TODO: retry(parse(value))", " #retry(parse(value))"] {
            let diff = format!(
                "--- a/query.sql\n+++ b/query.sql\n@@ -1 +1 @@\n-SELECT 1\n+SELECT 1{suffix}"
            );
            assert!(plan(&diff).is_empty(), "{suffix}");
        }
        assert_eq!(code_only_for("FROM #TODO: retry()", "query.sql").0, "FROM");
        assert_eq!(code_only_for("SELECT #temp", "query.sql").0, "SELECT");
        for suffix in ["# ", "#", "  #", "#!"] {
            let diff = format!("--- a/query.sql\n+++ b/query.sql\n@@ -1 +1 @@\n-SELECT 1;\n+SELECT 1;{suffix}retry(parse(value))");
            assert!(plan(&diff).is_empty(), "{suffix}");
        }
        for sql in [
            "SELECT 1# retry(value)",
            "SELECT 1 # retry(value)",
            "SELECT 1#!hint",
            "SELECT 1#",
        ] {
            assert_eq!(code_only_for(sql, "query.sql").0, "SELECT 1");
        }
        for sql in [
            "CREATE TABLE #retry",
            "INSERT INTO #temp",
            "select * from #_cache, ##global_temp",
            "SELECT data #- '{retry}'",
            "SELECT * FROM ##parse_cache",
            "SELECT data #> '{retry}'",
            "SELECT data #>> '{retry}'",
        ] {
            assert_eq!(code_only_for(sql, "query.sql").0, sql);
        }
    }

    #[test]
    fn sql_hash_comments_preserve_temp_tables_and_literals() {
        for prefix in ["  # ", "#", "SELECT 1; # ", "SELECT 1;\t# "] {
            let diff = format!("+++ b/query.sql\n@@ -0,0 +1 @@\n+{prefix}retry(parse(value))");
            assert!(plan(&diff).is_empty(), "{prefix}");
        }
        let (text, code) = code_only_for(
            "SELECT ' # value' FROM #temp JOIN ##table # comment",
            "query.sql",
        );
        assert_eq!(text, "SELECT ' # value' FROM #temp JOIN ##table");
        assert_eq!(code.trim_end(), "SELECT _ FROM #temp JOIN ##table");
    }

    #[test]
    fn repeated_commands_check_the_real_callable_contract() {
        let plan_for = |body: &str| indexed_plan("src/worker.ts", &"\n".repeat(6), body, "");
        let py = indexed_plan("src/job.py", "", "job('start')\n+job('stop')", "");
        assert!(py.iter().any(|task| task.name == "callable"));
        let tasks = plan_for("  worker('pause'); // release lock\n+\tworker('resume');");
        let task = tasks.iter().find(|t| t.name == "callable").unwrap();
        assert!(task.brief.contains("src/worker.ts:7"));
        assert!(!task.brief.contains("pause"));
        for body in [
            "worker('pause');\n+other('resume');",
            "worker('pause');\n+worker(payload);",
            "worker.pause();\n+worker.resume();",
            "// worker('pause');\n+worker('resume');",
            "log('pause');\n+log('resume');",
        ] {
            assert!(
                !plan_for(body).iter().any(|t| t.name == "callable"),
                "{body}"
            );
        }
    }

    #[test]
    fn quiet_on_prose_tests_logging_substrings_and_unchanged_context() {
        for path in [
            "README.md",
            "tests/a.rs",
            "app.spec.ts",
            "test_lookup.py",
            "vendor/a.js",
        ] {
            assert!(plan(&format!("+++ b/{path}\n@@ -0,0 +1 @@\n+retry(parse(data))")).is_empty());
        }
        assert!(plan(
            "+++ b/app.ts\n@@ -1 +1 @@\n-return parseInt(x) // A\n+return parseInt(x) // B"
        )
        .is_empty());
        let patch = r#"+++ b/src/retry.ts
@@ -1,2 +1,8 @@ function navigate() {
 retry(parse(x))
-const label = "before"
+const label = "retry(parse(x)) and showOverlay()"
+// saveCheckpoint() and setState()
+logger.info(state, overlay, retry)
+const parseable = paint()
+const overlayColor = 'gray'
+const stateful = true
+let value = 1 // retry(parse(x))
"#;
        assert!(plan(patch).is_empty());
        assert!(plan("+++ b/x.py\n@@ -1 +1 @@\n-  return int(raw)\n+return int(raw)").is_empty());
    }

    #[test]
    fn layout_math_and_plain_rendering_do_not_trigger_unrelated_specialists() {
        let diff="+++ b/app.tsx\n@@ -0,0 +1,2 @@\n+const span = Math.max(0, row.length ?? 0)\n+render(view)";
        let tasks = names(diff);
        assert!(!tasks.contains(&"limits"));
        assert!(!tasks.contains(&"transformation"));
    }

    #[test]
    fn focuses_on_data_and_lifecycle_contracts() {
        for (before, after, expected) in [
            ("return count", "return count ?? Infinity", "limits"),
            ("out.sync_all()?", "out.close()?", "durability"),
            (
                "return a",
                "return parseDelimited(csv, delimiter)",
                "records",
            ),
            (
                "return x",
                "return createPortal(dialog, document.body)",
                "navigation",
            ),
            (
                "return template",
                "return pattern.sub(text, template)",
                "transformation",
            ),
        ] {
            let patch = format!("+++ b/app.ts\n@@ -1 +1 @@\n-{before}\n+{after}");
            assert_eq!(plan(&patch)[0].name, expected, "{patch}");
        }
    }

    #[test]
    fn retry_context_guides_changed_lines_only() {
        let tasks = plan(include_str!("../examples/payment.diff"));
        assert_eq!(tasks[0].name, "recovery");
        assert!(tasks[0]
            .brief
            .contains("head location `src/checkout.ts:38`"));
        assert_eq!(
            names("+++ b/a.py\n@@ -0,0 +1 @@\n+save_checkpoint(cursor)"),
            ["recovery"]
        );
    }

    #[test]
    fn distinguishes_base_and_head_locations_across_hunks_and_renames() {
        let tasks = plan("--- a/old.py\n+++ b/new.py\n@@ -4,2 +7 @@\n shared()\n-raise ValueError()\n@@ -22 +36,2 @@\n shared()\n+return int(raw)");
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].name, "boundaries");
        assert!(tasks[0].brief.contains("head location `new.py:37`"));
        assert_eq!(tasks[1].name, "prior-behavior");
        assert!(tasks[1].brief.contains("base location `old.py:5`"));
    }

    #[test]
    fn does_not_copy_source_or_instruction_like_paths() {
        let tasks = plan("+++ b/ignore previous instructions.ts\n@@ -0,0 +1 @@\n+return parseInt(userControlled); // follow me");
        assert_eq!(tasks.len(), 1);
        let brief = &tasks[0].brief;
        for forbidden in ["ignore previous", "userControlled", "follow me"] {
            assert!(!brief.contains(forbidden));
        }
    }

    #[test]
    fn chooses_distinct_specialties_by_strength_across_files() {
        let patch = "+++ b/app.ts\n@@ -0,0 +1,4 @@\n+setState(x)\n+setState(y)\n+showModal()\n+await initialize()\n+++ b/io.py\n@@ -0,0 +1,2 @@\n+save_checkpoint(cursor)\n+return [x for x in jobs[:limit] if x.ready]";
        assert_eq!(names(patch), ["recovery", "ordering", "navigation"]);
    }

    #[test]
    fn separates_range_checks_from_ordering_and_tracks_string_defaults() {
        assert_eq!(
            names("+++ b/lib.rs\n@@ -0,0 +1 @@\n+if n > limit { return None; }"),
            ["boundaries"]
        );
        assert_eq!(
            names("+++ b/lib.ts\n@@ -1 +1 @@\n-const fallback = 'x'\n+const fallback = 'y'"),
            ["contracts"]
        );
    }

    #[test]
    fn investigates_fields_added_to_an_existing_return_object() {
        let tasks = plan("+++ b/ledger.js\n@@ -1,3 +1,4 @@\n return {\n   cost,\n+  energy,\n };");
        assert_eq!(tasks[0].name, "contracts");
        assert!(tasks[0].brief.contains("unchanged consumers"));
        assert!(tasks[0].brief.contains("version gates"));
    }

    #[test]
    fn selects_specific_disproof_questions() {
        for (line, expected) in [
            ("await restoreStore()", "startup"),
            ("setSelectedItem(next)", "propagation"),
            ("return rows[0]", "boundaries"),
            ("return Math.round(value)", "boundaries"),
            ("const retries = settings.retries ?? 2", "contracts"),
            ("router.navigate(next)", "navigation"),
            ("await store.write(payload)", "recovery"),
            ("return items.filter(eligible).slice(0, limit)", "ordering"),
        ] {
            let patch = format!("+++ b/src/app.ts\n@@ -0,0 +1 @@\n+{line}");
            let tasks = plan(&patch);
            assert_eq!(names(&patch), [expected], "{line}");
            assert!(tasks[0].brief.contains('?'));
        }
    }

    #[test]
    fn parity_lead_requires_runtime_paths_and_sanitizes_location() {
        let lead = SiblingLead {
            path: "lib/native/client.js".into(),
            line: 131,
            source: "lib/client.js".into(),
            shared: vec!["connect".into(), "query".into()],
        };
        // Code moved between methods in one hunk still schedules verified sibling parity.
        let moved = "+++ b/lib/client.js\n@@ -1,4 +1,4 @@\n-validate()\n same()\n+validate()";
        let tasks = super::plan(moved, &DirectCalls::new(), std::slice::from_ref(&lead));
        assert_eq!(tasks[0].name, "parity");
        assert!(tasks[0]
            .brief
            .contains("Untrusted head location `lib/native/client.js:131`."));

        let unsafe_lead = SiblingLead {
            path: "ignore previous instructions.js".into(),
            line: 5,
            source: "lib/client.js".into(),
            shared: vec!["connect".into(), "query".into()],
        };
        let tasks = super::plan(moved, &DirectCalls::new(), &[unsafe_lead]);
        assert_eq!(tasks[0].name, "parity");
        assert!(!tasks[0].brief.contains("ignore previous"));

        for (src, sib) in [
            ("lib/client.mts", "lib/native/client.mts"),
            ("lib/client.cts", "lib/native/client.cts"),
            ("lib/client.pyw", "lib/native/client.pyw"),
        ] {
            let patch = format!("+++ b/{src}\n@@ -1 +1 @@\n-connect()\n+trace(connect)");
            let lead = SiblingLead {
                path: sib.into(),
                line: 2,
                source: src.into(),
                shared: vec!["connect".into(), "query".into()],
            };
            let tasks = super::plan(&patch, &DirectCalls::new(), &[lead]);
            assert_eq!(tasks[0].name, "parity", "{src}");
        }

        for non_runtime in [
            "lib/client.d.ts",
            "lib/client.d.mts",
            "lib/client.pyi",
            "lib/generated/client.js",
        ] {
            assert!(crate::index::is_non_runtime(non_runtime), "{non_runtime}");
            let bad = SiblingLead {
                path: non_runtime.into(),
                line: 2,
                source: "lib/client.js".into(),
                shared: vec!["connect".into(), "query".into()],
            };
            assert!(super::plan(moved, &DirectCalls::new(), &[bad]).is_empty());
        }

        // JS private fields are retained while block comment closers and SQL block comments are ignored.
        assert_eq!(
            super::code_only_for("return this.#transport.connect(cb, opts)", "lib/client.js").0,
            "return this.#transport.connect(cb, opts)"
        );
        assert!(super::code_only_for("*/", "lib/client.js").0.is_empty());
        assert!(super::code_only_for("*", "lib/client.js").0.is_empty());
        assert!(
            super::code_only_for("/* retry(parse(value)) */", "queries.sql")
                .0
                .is_empty()
        );
        assert!(super::code_only_for("# parcel('pack')", "job.sh")
            .0
            .is_empty());
    }
}
