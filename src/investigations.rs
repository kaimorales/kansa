//! Choose a few independent questions from operations in changed hunks.
//! These are leads for a reviewer, never findings or confidence scores.
use crate::diff::{clean_diff_path, Hunk};
use crate::index::{DirectCalls, SiblingLead};

#[derive(Debug, serde::Serialize)]
pub struct Investigation {
    pub name: &'static str,
    pub brief: String,
}

// Patch lines supply the edits. Replay unchanged gaps from a bounded HEAD
// prefix once, preserving each revision's lexical state across separate hunks.
#[derive(Default)]
pub(crate) struct HunkMasks {
    pair: Option<(CodeMask, CodeMask)>,
    prefix: Option<String>,
    offset: usize,
    cursor: u32,
    pub(crate) next: u32,
}

impl HunkMasks {
    pub(crate) fn begin_with_gap(
        &mut self,
        old: &str,
        new: &str,
        start: u32,
        read_head: &mut impl FnMut(&str) -> Option<String>,
        changed: impl FnMut(u32, MaskedLine, MaskedLine),
    ) -> &mut (CodeMask, CodeMask) {
        self.pair
            .get_or_insert_with(|| (CodeMask::new(old), CodeMask::new(new)));
        if start > self.next.max(1) && !self.replay(new, Some(start), read_head, changed) {
            // The gap extends beyond the prefix. Use hunk-local evidence.
            self.pair = Some((CodeMask::after_gap(old), CodeMask::after_gap(new)));
        }
        self.pair.as_mut().unwrap()
    }

    // After the final hunk, unchanged source can still switch between code
    // and text. Replay only until the two scanners agree or the prefix ends.
    pub(crate) fn finish(
        &mut self,
        new: &str,
        mut remaining: std::str::Lines<'_>,
        read_head: &mut impl FnMut(&str) -> Option<String>,
        changed: impl FnMut(u32, MaskedLine, MaskedLine),
    ) {
        if self.next != 0
            && !remaining
                .find(|line| !line.starts_with(r"\ No newline"))
                .is_some_and(|line| line.starts_with("@@ "))
        {
            self.replay(new, None, read_head, changed);
        }
    }

    fn replay(
        &mut self,
        new: &str,
        stop: Option<u32>,
        read_head: &mut impl FnMut(&str) -> Option<String>,
        mut changed: impl FnMut(u32, MaskedLine, MaskedLine),
    ) -> bool {
        let Some(pair) = self.pair.as_mut() else {
            return true;
        };
        let next = self.next.max(1);
        if new.is_empty() || !pair.1.has_block_comments() {
            return false;
        }
        if stop.is_none() && pair.0.same_state(&pair.1) {
            return true;
        }
        let prefix = self
            .prefix
            .get_or_insert_with(|| read_head(new).unwrap_or_default());
        while stop.map_or_else(
            || !pair.0.same_state(&pair.1),
            |line| self.cursor < line - 1,
        ) {
            let rest = &prefix[self.offset..];
            if rest.is_empty() {
                return false;
            }
            let len = rest.find('\n').map_or(rest.len(), |i| i + 1);
            self.offset += len;
            self.cursor += 1;
            if self.cursor >= next {
                let line = rest[..len].trim_end_matches(['\r', '\n']);
                let before = pair.0.line(line);
                let after = pair.1.line(line);
                // The first prefix only establishes lexical state. Subsequent
                // gaps can contain real changes caused by earlier delimiters.
                if self.next != 0 && line.trim().len() <= 1000 && !before.same_content(&after) {
                    changed(self.cursor, before, after);
                }
            }
        }
        true
    }
}

#[cfg(test)]
fn plan(diff: &str, calls: &DirectCalls, siblings: &[SiblingLead]) -> Vec<Investigation> {
    plan_with_source(diff, calls, siblings, |_| None)
}

pub fn plan_with_source(
    diff: &str,
    calls: &DirectCalls,
    siblings: &[SiblingLead],
    mut read_head: impl FnMut(&str) -> Option<String>,
) -> Vec<Investigation> {
    let mut leads = Leads::default();
    let mut lines = diff.lines();
    let (mut old, mut new) = (None, None);
    let mut masks = HunkMasks::default();
    let mut previous_command = None;
    while let Some(line) = lines.next() {
        if line.starts_with("diff --git ") {
            masks = HunkMasks::default();
            (old, new) = (None, None);
        } else if let Some(raw) = line.strip_prefix("--- ") {
            masks = HunkMasks::default();
            old = clean_diff_path(raw, "a/");
            new = None;
        } else if let Some(raw) = line.strip_prefix("+++ ") {
            masks = HunkMasks::default();
            new = clean_diff_path(raw, "b/");
        } else if let Some(mut hunk) = Hunk::parse(line) {
            if masks.next == 0 {
                previous_command = None;
            }
            let path = new.as_deref().or(old.as_deref()).filter(|p| production(p));
            let mut rows = Vec::new();
            let old_path = old.as_deref().or(path).unwrap_or_default();
            let (old_mask, new_mask) = masks.begin_with_gap(
                old_path,
                path.unwrap_or_default(),
                hunk.next_new,
                &mut read_head,
                |number, before, after| {
                    if let Some(path) = path {
                        record_lines(&mut rows, path, number, Some(before), Some(after));
                    }
                },
            );
            if !rows.is_empty() {
                leads.inspect(&rows, calls, &mut previous_command);
                rows.clear();
            }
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
                let added = raw.starts_with('+');
                // Leading spaces can be part of a continued literal. The
                // scanner already skips indentation outside literals.
                // If an indexed call proves a shared continuation was stale,
                // repair both scanners before consuming this line. Effects
                // of an added call (e.g. a trailing comment) belong only to HEAD.
                let new_line = (!removed).then(|| {
                    let shared = new_mask.continued() && old_mask.same_state(new_mask);
                    let (line, recovered) = new_mask.head_line(source, path, number, calls);
                    if recovered && shared {
                        *old_mask = CodeMask::new(old_path);
                    }
                    line
                });
                let old_line = (!added).then(|| old_mask.line(source));
                if source.trim().len() > 1000 {
                    continue;
                }
                record_lines(
                    &mut rows,
                    if removed { old_path } else { path },
                    number,
                    old_line,
                    new_line,
                );
            }
            masks.next = hunk.next_new;
            if hunk.done() {
                if let Some(path) = path.filter(|_| old.is_some() && new.is_some()) {
                    masks.finish(
                        path,
                        lines.clone(),
                        &mut read_head,
                        |number, before, after| {
                            record_lines(&mut rows, path, number, Some(before), Some(after));
                        },
                    );
                }
                leads.inspect(&rows, calls, &mut previous_command);
            }
        }
    }
    if let Some(lead) = siblings.iter().find(|lead| {
        !crate::index::is_non_runtime(&lead.path) && !crate::index::is_non_runtime(&lead.source)
    }) {
        leads.ask_location(
            lead.line.map(|line| (lead.path.as_str(), line, false)),
            "parity",
            (9, true),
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
        "__mocks__",
        "fixtures",
        "vendor",
        "node_modules",
        "dist",
        "generated",
    ];
    const SOURCE: &[&str] = &[
        "rs", "go", "py", "pyw", "ts", "mts", "cts", "js", "tsx", "jsx", "mjs", "cjs", "vue",
        "svelte", "css", "scss", "html", "htm", "rb", "php", "java", "kt", "swift", "cs", "c", "h",
        "cpp", "hpp", "dart", "sql", "ex", "scala",
    ];
    SOURCE.contains(&ext)
        && !name
            .split('/')
            .any(|part| IGNORE.contains(&part) || part.starts_with("test_"))
        && ![".test", ".spec", "_test", ".min", ".generated"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

#[derive(Clone, PartialEq)]
enum HashComments {
    Always,
    Sql,
    Never,
}

#[derive(Clone, PartialEq)]
enum BlockComments {
    None,
    Flat,
    Nested,
}

#[derive(Clone, PartialEq)]
enum StringStyle {
    JavaScript,
    // A component hunk may begin in script code without an opening tag.
    Component,
    ComponentScript,
    ComponentText,
    ComponentComment,
    ComponentTag,
    ComponentExpression { depth: usize, in_tag: bool },
    ComponentStyle,
    Css,
    C,
    CSharp,
    Cpp,
    Go,
    Dart,
    Java,
    Kotlin,
    Swift,
    Scala,
    Rust,
    PhpSnippet,
    PhpMarkup,
    Php,
    Sql,
    Other,
}

#[derive(Clone, PartialEq)]
struct CommentStyle {
    jsx: bool,
    tsx: bool,
    svelte: bool,
    html: bool,
    hash: HashComments,
    line_slash: bool,
    blocks: BlockComments,
    strings: StringStyle,
}

fn comment_style(path: &str) -> CommentStyle {
    use BlockComments::{Flat, Nested, None};
    use HashComments::{Always, Never, Sql};
    let base = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let ext = base.rsplit_once('.').map_or("", |(_, e)| e);
    let javascript = matches!(
        ext,
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx"
    );
    let (hash, line_slash, blocks) = match ext {
        "sql" => (Sql, false, Nested),
        "xml" | "svg" => (Never, false, None),
        "html" | "htm" | "css" => (Never, false, Flat),
        "php" => (Always, true, Flat),
        "rs" | "kt" | "kts" | "swift" | "scala" | "dart" => (Never, true, Nested),
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "m" | "mm" | "java" | "go" | "cs"
        | "zig" | "v" | "groovy" | "gradle" | "scss" | "less" | "proto" => (Never, true, Flat),
        _ if javascript => (Never, true, Flat),
        "py" | "pyi" | "pyw" | "rb" | "ex" | "exs" | "sh" | "bash" | "zsh" | "yaml" | "yml"
        | "mk" | "dockerfile" => (Always, false, None),
        _ if matches!(base.split('.').next(), Some("makefile" | "dockerfile")) => {
            (Always, false, None)
        }
        _ if path.is_empty() => (Always, true, Flat), // Mixed-language patch without a path.
        _ => (Never, true, Flat),
    };
    CommentStyle {
        jsx: matches!(ext, "js" | "jsx" | "tsx" | "mjs" | "cjs"),
        tsx: ext == "tsx",
        svelte: ext == "svelte",
        html: matches!(ext, "html" | "htm"),
        hash,
        line_slash,
        blocks,
        strings: match ext {
            _ if javascript => StringStyle::JavaScript,
            "vue" => StringStyle::Component,
            "svelte" | "html" | "htm" => StringStyle::ComponentText,
            "css" | "scss" => StringStyle::Css,
            "c" | "m" => StringStyle::C,
            "cs" => StringStyle::CSharp,
            "cc" | "cpp" | "cxx" | "hh" | "hpp" | "h" | "mm" => StringStyle::Cpp,
            "go" => StringStyle::Go,
            "dart" => StringStyle::Dart,
            "java" => StringStyle::Java,
            "kt" | "kts" => StringStyle::Kotlin,
            "swift" => StringStyle::Swift,
            "scala" => StringStyle::Scala,
            "rs" => StringStyle::Rust,
            // Blade attributes can span an entire embedded JS handler.
            // Keep their existing line-based quote handling.
            "php" if !base.ends_with(".blade.php") => StringStyle::PhpMarkup,
            "sql" => StringStyle::Sql,
            _ => StringStyle::Other,
        },
    }
}

pub(crate) fn code_only_for(text: &str, path: &str) -> MaskedLine {
    CodeMask::new(path).line(text)
}

// Only inspect masked SQL up to a comma when a # follows it. Resume
// at that comma on the next hit rather than rescanning a long table list.
#[derive(Default)]
struct SqlClause {
    scanned: usize,
    tables: bool,
    outer: Vec<bool>,
}

impl SqlClause {
    fn table_list(&mut self, code: &str) -> bool {
        let mut rest = &code[self.scanned..];
        self.scanned = code.len();
        while let Some(c) = rest.chars().next() {
            if c.is_ascii_alphanumeric() || c == '_' {
                let tail = rest.trim_start_matches(|x: char| x.is_ascii_alphanumeric() || x == '_');
                if !code[..code.len() - rest.len()].ends_with(['.', '#']) {
                    match rest[..rest.len() - tail.len()]
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "from" | "table" | "update" => self.tables = true,
                        "select" | "where" | "order" | "group" | "having" | "limit" | "values"
                        | "set" | "returning" | "on" => self.tables = false,
                        _ => {}
                    }
                }
                rest = tail;
            } else {
                match c {
                    '(' => self.outer.push(std::mem::take(&mut self.tables)),
                    ')' => self.tables = self.outer.pop().unwrap_or_default(),
                    ';' => {
                        self.outer.clear();
                        self.tables = false;
                    }
                    _ => {}
                }
                rest = &rest[c.len_utf8()..];
            }
        }
        self.tables
    }
}

// PostgreSQL dollar quotes contain code after a routine-level AS or
// DO [LANGUAGE name]. Keep the outer delimiter separate so ordinary SQL
// masking applies to comments and nested literals inside the body.
#[derive(Clone, Default, PartialEq)]
enum SqlRoutine {
    #[default]
    Outside,
    Create,
    Header(usize),
    Do,
    DoLanguage,
    ExpectBody,
    Body(Box<str>),
}

impl SqlRoutine {
    fn close(&mut self, rest: &str) -> Option<usize> {
        let Self::Body(delimiter) = self else {
            return None;
        };
        if !rest.starts_with(delimiter.as_ref()) {
            return None;
        }
        let len = delimiter.len();
        *self = Self::Outside;
        Some(len)
    }

    fn token(&mut self, prefix: &str, rest: &str, c: char) {
        use SqlRoutine::*;
        if matches!(self, Body(_)) || c.is_whitespace() {
            return;
        }
        let ident = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '$');
        if ident(c) && prefix.ends_with(ident) {
            return;
        }
        let word = &rest[..rest.len() - rest.trim_start_matches(ident).len()];
        *self = match self {
            _ if c == ';' => Outside,
            // Ignore AS in parameter defaults such as CAST(0 AS numeric).
            Header(depth) if c == '(' => Header(*depth + 1),
            Header(depth) if c == ')' => Header(depth.saturating_sub(1)),
            Header(0) if word.eq_ignore_ascii_case("as") => ExpectBody,
            Header(depth) => Header(*depth),
            Do if word.eq_ignore_ascii_case("language") => DoLanguage,
            DoLanguage if !word.is_empty() || matches!(c, '"' | '\'') => ExpectBody,
            _ if word.eq_ignore_ascii_case("do") => Do,
            _ if word.eq_ignore_ascii_case("create") => Create,
            Create if word.eq_ignore_ascii_case("or") || word.eq_ignore_ascii_case("replace") => {
                Create
            }
            Create
                if word.eq_ignore_ascii_case("function")
                    || word.eq_ignore_ascii_case("procedure") =>
            {
                Header(0)
            }
            _ => Outside,
        }
    }
}

// PostgreSQL allows $$ or a case-sensitive identifier between dollars.
// A dollar inside an unquoted identifier, or before a parameter number,
// does not introduce a string.
fn sql_dollar_tag<'a>(prefix: &str, rest: &'a str) -> Option<&'a str> {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    let body = rest.strip_prefix('$')?;
    if prefix.ends_with(|c| ident(c) || c == '$') || body.starts_with(|c: char| c.is_ascii_digit())
    {
        return None;
    }
    let tail = body.trim_start_matches(ident);
    tail.starts_with('$')
        .then_some(&body[..body.len() - tail.len()])
}

// MySQL comments may start with a word. Only preserve SQL Server temp
// tables in identifier positions, and PostgreSQL JSON operators.
fn sql_hash_comment(prefix: &str, suffix: &str, clause: &mut SqlClause) -> bool {
    let prefix = prefix.trim_end();
    if suffix.starts_with(['>', '-']) {
        return !prefix.ends_with(|c: char| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | ')' | ']' | '\'' | '"' | '$')
        });
    }
    let name = suffix.strip_prefix('#').unwrap_or(suffix);
    if !name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        || name
            .trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '_')
            .starts_with(':')
    {
        return true;
    }
    let keyword = prefix
        .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .next()
        .unwrap_or_default();
    !prefix.ends_with('(')
        && !(prefix.ends_with(',') && clause.table_list(prefix))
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

fn js_last_word(prefix: &str) -> (&str, &str) {
    let prefix = prefix.trim_end();
    let head = prefix.trim_end_matches(|c: char| c.is_alphanumeric() || matches!(c, '_' | '$'));
    (head.trim_end(), &prefix[head.len()..])
}

fn js_expression_start(prefix: &str) -> bool {
    let prefix = prefix.trim_end();
    if prefix.is_empty()
        || prefix.ends_with("...")
        || prefix.ends_with(|c: char| "([{,;:?!=+-*%&|^~<>".contains(c))
    {
        return true;
    }
    // The export keyword may be on an earlier line. In options.default,
    // default is a property name and the slash still means division.
    let (head, word) = js_last_word(prefix);
    !head.ends_with('.')
        && matches!(
            word,
            "default"
                | "else"
                | "do"
                | "return"
                | "case"
                | "throw"
                | "in"
                | "of"
                | "typeof"
                | "void"
                | "delete"
                | "await"
                | "yield"
                | "new"
        )
}

// Read the declaration from the beginning so heritage clauses don't hide
// its keyword and assignments to function/class expressions stay values.
fn js_header(prefix: &str) -> impl Iterator<Item = &str> {
    prefix
        .rsplit([';', '{', '}'])
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .skip_while(|word| {
            matches!(
                *word,
                "export" | "default" | "async" | "abstract" | "declare"
            )
        })
}

// Constraints may themselves contain braces or nested type arguments.
fn js_before_generics(prefix: &str) -> &str {
    let prefix = prefix.trim_end();
    if !prefix.ends_with('>') || prefix.ends_with("=>") {
        return prefix;
    }
    // Comparisons such as x>(0) can recur thousands of times on one line.
    // Search only the trailing window, even when no '<' is present.
    let start = prefix.ceil_char_boundary(prefix.len().saturating_sub(1000));
    let tail = &prefix[start..];
    if !tail.contains('<') {
        return prefix;
    }
    let mut depth = 0;
    for (i, c) in tail.char_indices().rev() {
        match c {
            '>' if !tail[..i].ends_with('=') => depth += 1,
            '<' => {
                depth -= 1;
                if depth == 0 {
                    return &prefix[..start + i];
                }
            }
            _ => {}
        }
    }
    prefix
}

fn js_control_keyword(prefix: &str) -> bool {
    let (head, word) = js_last_word(js_before_generics(prefix));
    match word {
        "if" | "while" | "for" | "with" | "switch" | "catch" => !head.ends_with('.'),
        "await" => head.ends_with("for"),
        "function" => js_header(head).next().is_none(),
        _ => head
            .trim_end_matches('*')
            .trim_end()
            .strip_suffix("function")
            .is_some_and(|before| js_header(before).next().is_none()),
    }
}

fn js_block_keyword(prefix: &str) -> bool {
    let (head, word) = js_last_word(prefix);
    if !head.ends_with('.') && matches!(word, "else" | "do" | "try" | "catch" | "finally") {
        return true;
    }
    let mut words = js_header(js_before_generics(prefix));
    match words.next() {
        Some("class") => true,
        Some("interface" | "enum" | "namespace") => words.next().is_some_and(|name| {
            name.starts_with(|c: char| c.is_alphabetic() || matches!(c, '_' | '$'))
        }),
        Some("const") => words.next() == Some("enum"),
        _ => false,
    }
}

// A bare binding ends at a line break before a slash. An initializer
// can continue with division, including inside a call, array, or generic.
fn js_uninitialized_binding(code: &str) -> bool {
    let mut words = js_header(code).peekable();
    if !matches!(words.next(), Some("let" | "var"))
        || !words.peek().is_some_and(|name| {
            name.starts_with(|c: char| c.is_alphabetic() || matches!(c, '_' | '$'))
        })
        || code.ends_with(',')
    {
        return false;
    }
    let rest: Vec<char> = words.flat_map(str::chars).collect();
    // Match balanced '<...>' pairs in a single linear pass so long
    // comparison chains like `let ok = a<b||a<b||...` stay O(n).
    let mut open_angles: Vec<usize> = Vec::new();
    let mut matched_angle = vec![false; rest.len()];
    let mut depth: usize = 0;
    let mut idx = 0;
    while idx < rest.len() {
        match rest[idx] {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                if depth == 0 {
                    open_angles.clear();
                } else {
                    depth -= 1;
                }
            }
            '=' if rest.get(idx + 1) == Some(&'>') => {
                idx += 1;
            }
            '=' if depth == 0 => open_angles.clear(),
            '<' if depth == 0 => open_angles.push(idx),
            '>' if depth == 0 => {
                if let Some(start) = open_angles.pop() {
                    matched_angle[start] = true;
                }
            }
            _ => {}
        }
        idx += 1;
    }
    let mut depth: usize = 0;
    let mut angle: usize = 0;
    let mut initialized = false;
    let mut idx = 0;
    while idx < rest.len() {
        match rest[idx] {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            '=' if rest.get(idx + 1) == Some(&'>') => {
                idx += 1;
            }
            '<' if depth == 0 && matched_angle[idx] => angle += 1,
            '>' if depth == 0 && angle > 0 => angle -= 1,
            ',' if depth == 0 && angle == 0 => initialized = false,
            '=' if depth == 0 && angle == 0 => initialized = true,
            _ => {}
        }
        idx += 1;
    }
    depth == 0 && angle == 0 && !initialized
}

fn js_type_alias(code: &str) -> bool {
    let statement = code.rsplit(';').next().unwrap_or_default().trim();
    if statement.len() > 1000 || statement.is_empty() {
        return false;
    }
    let mut words = statement
        .split_whitespace()
        .skip_while(|s| matches!(*s, "declare" | "export"));
    if words.next() != Some("type") {
        return false;
    }
    let Some(name) = words.next() else {
        return false;
    };
    if !name.starts_with(|c: char| c.is_alphabetic() || matches!(c, '_' | '$')) {
        return false;
    }
    let Some((_, rhs)) = statement.split_once('=') else {
        return false;
    };
    let rhs = rhs.trim();
    if rhs.is_empty()
        || rhs.ends_with(['=', '<', ',', '|', '&', '(', '[', '{', '?', ':'])
        || rhs.ends_with("=>")
    {
        return false;
    }
    let (mut parens, mut brackets, mut braces) = (0usize, 0usize, 0usize);
    for c in rhs.chars() {
        match c {
            '(' => parens += 1,
            ')' => parens = parens.saturating_sub(1),
            '[' => brackets += 1,
            ']' => brackets = brackets.saturating_sub(1),
            '{' => braces += 1,
            '}' => braces = braces.saturating_sub(1),
            _ => {}
        }
    }
    parens == 0
        && brackets == 0
        && braces == 0
        && !matches!(
            js_last_word(rhs).1,
            "extends" | "infer" | "keyof" | "readonly" | "typeof" | "is" | "asserts" | "unique"
        )
}

// A line break alone does not end a JS expression.
fn js_ends_value(code: &str) -> bool {
    let (head, word) = js_last_word(code);
    code.ends_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | ')' | ']'))
        && !js_expression_start(code)
        && (head.ends_with('.') || !matches!(word, "break" | "continue"))
}

// Keep URL text for statement comparison, but never scan the slashes
// in an unquoted CSS URL as comments or the URL as a function call.
fn css_url_len(prefix: &str, rest: &str) -> Option<usize> {
    if !rest.get(..4)?.eq_ignore_ascii_case("url(")
        || prefix.ends_with(|c: char| c.is_alphanumeric() || matches!(c, '-' | '_'))
    {
        return None;
    }
    let body = rest[4..].trim_start();
    let mut chars = body.char_indices();
    let mut quote = body.chars().next().filter(|c| matches!(c, '\'' | '"'));
    if quote.is_some() {
        chars.next();
    }
    while let Some((i, c)) = chars.next() {
        if c == '\\' {
            chars.next()?;
        } else if quote == Some(c) {
            quote = None;
        } else if quote.is_none() {
            match c {
                ')' => return Some(rest.len() - body.len() + i + 1),
                '(' | '\'' | '"' => return None,
                _ => {}
            }
        }
    }
    None
}

fn starts_tag(rest: &str, name: &str) -> bool {
    rest.get(..name.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(name))
        && (rest.len() == name.len()
            || rest[name.len()..].starts_with(|c: char| c == '>' || c.is_whitespace()))
}

fn svelte_closing_directive(rest: &str) -> bool {
    rest.strip_prefix("{/").is_some_and(|tail| {
        tail.starts_with(char::is_alphabetic)
            && tail
                .trim_start_matches(char::is_alphabetic)
                .trim_start()
                .starts_with('}')
    })
}

impl StringStyle {
    fn stylesheet(&self) -> bool {
        matches!(self, Self::Css | Self::ComponentStyle)
    }

    fn javascript(&self) -> bool {
        matches!(
            self,
            Self::JavaScript
                | Self::Component
                | Self::ComponentScript
                | Self::ComponentExpression { .. }
        )
    }

    // Svelte uses single braces, Vue uses double braces. Count both braces
    // of a Vue interpolation, along with nested object and template braces.
    fn component_brace(&mut self, rest: &str, svelte: bool) {
        match self {
            Self::ComponentText | Self::ComponentTag
                if rest.starts_with('{') && (svelte || rest.starts_with("{{")) =>
            {
                // A Svelte closing directive is markup, not a JS regex.
                if svelte_closing_directive(rest) {
                    return;
                }
                *self = Self::ComponentExpression {
                    depth: 1,
                    in_tag: matches!(self, Self::ComponentTag),
                };
            }
            Self::ComponentExpression { depth, .. } if rest.starts_with('{') => {
                *depth += 1;
            }
            Self::ComponentExpression { depth, in_tag } if rest.starts_with('}') => {
                *depth -= 1;
                if *depth == 0 {
                    *self = if *in_tag {
                        Self::ComponentTag
                    } else {
                        Self::ComponentText
                    };
                }
            }
            _ => {}
        }
    }

    // Only switch languages outside literals and comments. A complete script
    // tag starts a fresh JS expression context, even on the same line.
    fn component_tag(&mut self, rest: &str, at_start: bool) -> Option<usize> {
        use StringStyle::{
            Component, ComponentScript, ComponentStyle, ComponentTag, ComponentText,
        };
        let tag = |name| starts_tag(rest, name);
        *self = match self {
            Component | ComponentText if tag("<script") => ComponentScript,
            Component | ComponentText if tag("<style") => ComponentStyle,
            ComponentScript if tag("</script") => ComponentText,
            ComponentStyle if tag("</style") => ComponentText,
            Component | ComponentText
                if (at_start || *self == ComponentText)
                    && rest[1..].starts_with(|c: char| c.is_alphabetic() || c == '/') =>
            {
                *self = ComponentTag;
                return None;
            }
            _ => return None,
        };
        Some(rest.find('>').map_or(rest.len(), |pos| pos + 1))
    }
}

// A JSX closing tag (including a fragment) may precede more JS on this
// line. Check the name and '>' so comparisons like value</pattern/ still work.
fn jsx_closing_tag(prefix: &str, after_slash: &str) -> bool {
    prefix.ends_with('<')
        && after_slash
            .trim_start()
            .trim_start_matches(|c: char| c.is_alphanumeric() || "_$.-:".contains(c))
            .trim_start()
            .starts_with('>')
}

#[derive(Clone, PartialEq)]
enum Jsx {
    PendingTag(usize), // Bytes left in an ambiguous TSX parameter or tag name.
    Tag(usize),        // Nested TSX type arguments still open.
    Text,
    Closing,
    Expression(usize),
}

#[derive(Clone, PartialEq)]
enum TsxContinuation {
    None,
    Parameter,
    Type,
    Alias,
    AliasOperand,
    Ternary,
}

// A completed type can continue with a union or intersection. Only an
// unfinished operand carries type context into an arbitrary next line.
fn tsx_alias(code: &str, previous: &TsxContinuation) -> bool {
    let statement = code.rsplit(';').next().unwrap_or_default().trim_start();
    if statement.len() > 1000 {
        return false;
    }
    let mut words = statement
        .split_whitespace()
        .skip_while(|s| matches!(*s, "declare" | "export"));
    if words.next() == Some("type")
        && words.next().is_some_and(|name| {
            name.starts_with(|c: char| c.is_alphabetic() || matches!(c, '_' | '$'))
        })
        && statement.contains('=')
    {
        return true;
    }
    !code.contains(';')
        && (*previous == TsxContinuation::AliasOperand
            || (*previous == TsxContinuation::Alias
                && statement.starts_with(['|', '&'])
                && !statement.starts_with("||")
                && !statement.starts_with("&&")))
}

// Recognize type declarations by their introducer, before any generic
// parameters. A colon by itself could be a JSX-valued property or ternary.
fn tsx_type_start(code: &str, previous: &TsxContinuation, in_params: bool) -> bool {
    if code.len() > 1000 {
        return false;
    }
    if tsx_alias(code, previous) {
        return true;
    }
    // Grouping and union/intersection separators can precede a generic
    // signature. Follow them back to the declaration, never through || or &&.
    let ungroup = |c: char| c.is_whitespace() || c == '(';
    let mut code = code.trim_end_matches(ungroup);
    if code.ends_with(['|', '&']) && !code.ends_with("||") && !code.ends_with("&&") {
        code = code.rfind([':', '=']).map_or("", |pos| &code[..=pos]);
    }
    if code.is_empty() {
        return *previous == TsxContinuation::Type;
    }
    if let Some(binding) = code.strip_suffix(':') {
        let (prefix, name) = js_last_word(binding);
        if !name.is_empty() && matches!(js_last_word(prefix).1, "const" | "let" | "var") {
            return true;
        }
        let (before, param) = js_last_word(binding.trim_end().trim_end_matches('?'));
        // The enclosing delimiter distinguishes a callback parameter from
        // a JSX property inside a default value, even across line breaks.
        if in_params
            && !param.is_empty()
            && (before.ends_with(['(', ','])
                || (before.is_empty() && *previous == TsxContinuation::Parameter))
        {
            return true;
        }
        if binding.trim_end().ends_with(')') {
            if let Some((method, _)) = binding.split_once('(') {
                let method = method.rsplit(['{', '}', ';']).next().unwrap_or_default();
                let method = method.split('<').next().unwrap_or_default();
                let (head, name) = js_last_word(method);
                let modifier = |word: &str| {
                    matches!(
                        word,
                        "public"
                            | "private"
                            | "protected"
                            | "static"
                            | "readonly"
                            | "abstract"
                            | "override"
                            | "async"
                            | "declare"
                            | "get"
                            | "set"
                    )
                };
                return !name.is_empty()
                    && (js_last_word(head).1 == "function"
                        || (*previous != TsxContinuation::Ternary
                            && head.split_whitespace().all(modifier)));
            }
        }
    }
    let statement = code.rsplit(';').next().unwrap_or_default();
    let mut words = statement
        .split_whitespace()
        .skip_while(|s| matches!(*s, "declare" | "export" | "default"));
    words.next() == Some("interface") && !code.ends_with(['{', '}'])
}

// A TSX function type can use a bare <T>, unlike a generic arrow value.
fn tsx_function_type(code: &str, tail: &str) -> bool {
    let Some(rest) = tail.strip_prefix('>') else {
        return false;
    };
    // A call signature in an interface or object type uses a return-type
    // colon instead of an arrow. Bare parentheses can also be JSX text.
    let Some(params) = rest.trim_start().strip_prefix('(') else {
        return false;
    };
    let mut depth = 0;
    for (pos, c) in params.char_indices().take(1000) {
        match c {
            '(' => depth += 1,
            ')' if depth == 0 => {
                let result = params[pos + 1..].trim_start();
                let before = code.trim_end();
                return result.starts_with("=>")
                    || (result.starts_with(':')
                        && (before.is_empty()
                            || before.ends_with(['{', ';', ','])
                            || js_last_word(before).1 == "new")
                        && !result[..result.floor_char_boundary(1000)].contains("</"));
            }
            ')' => depth -= 1,
            _ => {}
        }
    }
    false
}

fn tsx_constraint(text: &str) -> bool {
    text.strip_prefix("extends").is_some_and(|rest| {
        let tail = rest.trim_start();
        !rest.starts_with(|c: char| c.is_alphanumeric() || "_$.-:".contains(c))
            && !tail.starts_with(['=', '>'])
            && !tail.starts_with("/>")
    })
}

fn jsx_opener(code: &str, tag: &str, tsx: bool) -> Option<Jsx> {
    if !js_expression_start(code) {
        return None;
    }
    if tag.starts_with('>') {
        return Some(Jsx::Tag(0)); // Fragment.
    }
    if !tag.starts_with(|c: char| c.is_alphabetic() || matches!(c, '_' | '$')) {
        return None;
    }
    let suffix = tag.trim_start_matches(|c: char| c.is_alphanumeric() || "_$.-:".contains(c));
    let tail = suffix.trim_start();
    let pending = |tail: &str| tail.is_empty() || tail.starts_with("/*") || tail.starts_with("//");
    if tsx && tsx_function_type(code, tail) {
        return None;
    }
    if tsx && tag.strip_prefix("const") == Some(suffix) && suffix.starts_with(char::is_whitespace) {
        let end = tail.trim_start_matches(|c: char| c.is_alphanumeric() || matches!(c, '_' | '$'));
        let rest = end.trim_start();
        // A default type and a JSX attribute can both use '='.
        let default_type = rest.starts_with('=')
            && rest[..rest.floor_char_boundary(1000)]
                .find('>')
                .is_some_and(|i| tsx_function_type(code, &rest[i..]));
        if end != tail
            && (rest.starts_with(',')
                || tsx_constraint(rest)
                || default_type
                || tsx_function_type(code, rest))
        {
            return None;
        }
        if end != tail && pending(rest) {
            return Some(Jsx::PendingTag(tag.len() - end.len()));
        }
    }
    if tsx && pending(tail) {
        return Some(Jsx::PendingTag(tag.len() - suffix.len()));
    }
    // TSX generic arrows disambiguate their type parameters with a comma,
    // constraint or default. A comparison also cannot open a tag after a value.
    (suffix.is_empty()
        || suffix.starts_with('>')
        || (tsx && suffix.starts_with('<'))
        || suffix.starts_with("/>")
        || suffix.starts_with("/*")
        || suffix.starts_with("//")
        || (suffix.starts_with(char::is_whitespace)
            && !tail.starts_with([',', '='])
            && !(tsx && tsx_constraint(tail))))
    .then_some(Jsx::Tag(0))
}

// Enter JS for balanced attribute and child expressions. In particular the
// angle in an arrow function cannot end a tag, and child text cannot open a
// comment, regex or template literal.
fn jsx_markup(
    stack: &mut Vec<Jsx>,
    code: &str,
    rest: &str,
    c: char,
    tsx: bool,
    after_value: bool,
) -> bool {
    use Jsx::{Closing, Expression, PendingTag, Tag, Text};
    // After <T (or <const T), trivia can span lines. Let the first
    // significant token decide whether this is a type parameter or JSX.
    if let Some(PendingTag(left)) = stack.last_mut() {
        if *left > 0 {
            *left -= c.len_utf8();
            return true;
        }
        if c.is_whitespace() {
            return true;
        }
        if rest.starts_with("//") || rest.starts_with("/*") {
            return false;
        }
        if matches!(c, ',' | '=') || tsx_constraint(rest) {
            stack.pop();
            return false;
        }
        *stack.last_mut().unwrap() = Tag(0);
    }
    match stack.last_mut() {
        Some(Tag(0) | Text) if c == '{' => {
            stack.push(Expression(1));
            false
        }
        Some(mode @ Text) => {
            if rest.starts_with("</") {
                *mode = Closing;
            } else if c == '<' {
                stack.push(Tag(0));
            }
            true
        }
        // Comments between attributes use JS rules. In particular, arrows
        // and braces in disabled props must not change the tag stack.
        Some(Tag(_)) if rest.starts_with("//") || rest.starts_with("/*") => false,
        Some(Tag(depth)) if tsx && c == '<' => {
            *depth += 1;
            true
        }
        Some(Tag(depth)) if *depth > 0 => {
            if c == '>' && !code.ends_with('=') {
                *depth -= 1;
            }
            !matches!(c, '"' | '\'')
        }
        Some(mode @ Tag(_)) => {
            if rest.starts_with("/>") {
                *mode = Closing;
            } else if c == '>' {
                *mode = Text;
            }
            !matches!(c, '"' | '\'')
        }
        Some(Closing) => {
            if c == '>' {
                stack.pop();
            }
            true
        }
        _ if c == '<' && !after_value => {
            let Some(opener) = jsx_opener(code, &rest[1..], tsx) else {
                return false;
            };
            stack.push(opener);
            true
        }
        Some(Expression(depth)) => {
            if c == '{' {
                *depth += 1;
            } else if c == '}' {
                *depth -= 1;
                if *depth == 0 {
                    stack.pop();
                }
            }
            false
        }
        None | Some(PendingTag(_)) => false,
    }
}

// Commit the lookahead only for a closed literal. A slash in JSX markup
// or a division at a hunk boundary can also follow an expression delimiter.
fn js_regex(chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>) -> bool {
    let mut scan = chars.clone();
    let mut class = false;
    while let Some((_, c)) = scan.next() {
        match c {
            '\\' => {
                scan.next();
            }
            '[' => class = true,
            ']' => class = false,
            '/' if !class => {
                while scan
                    .next_if(|(_, flag)| flag.is_ascii_alphabetic())
                    .is_some()
                {}
                *chars = scan;
                return true;
            }
            _ => {}
        }
    }
    false
}

fn escaped(prefix: &str) -> bool {
    prefix.bytes().rev().take_while(|&c| c == b'\\').count() % 2 == 1
}

pub(crate) struct MaskedLine {
    // Byte offset in the original line, independent of both rewritten strings.
    pub column: usize,
    pub clean: String,
    pub code: String,
    // Keep a continued literal separate from executable text and command
    // matching. Even an empty physical line contributes to the literal.
    literal_prefix: Option<Box<str>>,
    in_return: bool,
    // Byte offsets in clean of opening quotes scanned as code. Quotes in the
    // text of an enclosing literal or regular expression have no entry.
    literal_starts: Vec<usize>,
    // Offsets in clean after inline block comments and any separator
    // required to keep the surrounding tokens distinct.
    comment_gaps: Vec<usize>,
    // (offset in code, source shift) only where a comment or literal
    // changed the distance between the two byte positions.
    shifts: Vec<(usize, usize)>,
}

impl MaskedLine {
    fn same_content(&self, other: &Self) -> bool {
        self.code == other.code
            && self.clean == other.clean
            && self.literal_prefix == other.literal_prefix
    }

    pub(crate) fn source_offset(&self, offset: usize) -> usize {
        let end = self.shifts.partition_point(|&(pos, _)| pos <= offset);
        offset
            + self.shifts[..end]
                .last()
                .map_or(self.column, |&(_, shift)| shift)
    }

    pub(crate) fn starts_literal(&self, offset: usize) -> bool {
        self.literal_starts.binary_search(&offset).is_ok()
    }
}

// A lifetime or loop label has no closing apostrophe. Skipping to the next
// apostrophe would also skip a string opener after a type like &'static str.
fn rust_lifetime(after_quote: &str) -> bool {
    let rest = after_quote.trim_start_matches(|c: char| c.is_alphanumeric() || c == '_');
    rest.len() != after_quote.len() && !rest.starts_with('\'')
}

fn php_starts_in_markup(text: &str) -> bool {
    // A snippet can start in code. A tag or apostrophe embedded in
    // leading prose identifies a template before the first PHP opener.
    let rest = text.trim_start_matches(|c: char| c.is_alphabetic() || c.is_whitespace());
    let prefix = &text[..text.len() - rest.len()];
    (rest.starts_with('<') && !rest.starts_with("<<<"))
        || (prefix.ends_with(char::is_alphabetic)
            && rest
                .strip_prefix('\'')
                .is_some_and(|s| s.starts_with(char::is_alphabetic))
            && !matches!(prefix, "echo" | "print" | "return" | "b" | "B"))
}

fn php_open_tag(text: &str) -> Option<usize> {
    if text.starts_with("<?=") {
        Some(3)
    } else if text
        .get(..5)
        .is_some_and(|s| s.eq_ignore_ascii_case("<?php"))
        && (text.len() == 5 || text[5..].starts_with(char::is_whitespace))
    {
        Some(5)
    } else {
        None
    }
}

fn php_label_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || !c.is_ascii()
}

fn php_doc_label(rest: &str) -> Option<&str> {
    let mut label = rest.strip_prefix("<<<")?.trim_start_matches([' ', '\t']);
    if let Some(quote @ ('\'' | '"')) = label.chars().next() {
        label = label[1..].strip_suffix(quote)?;
    }
    (!label.is_empty()
        && !label.as_bytes()[0].is_ascii_digit()
        && label.chars().all(php_label_char))
    .then_some(label)
}

#[derive(Clone, PartialEq)]
enum MultilineQuote {
    Template,
    JsString(char),
    JsxAttribute(char),
    Php(char),
    PhpDoc(Box<str>),
    SqlDollar(Box<str>),
    Sql {
        quote: char,
        escapes: bool,
    },
    CSharpInterpolated,
    CSharpVerbatim {
        interpolated: bool,
    },
    CSharpRaw {
        quotes: usize,
        dollars: usize,
    },
    CQuoted {
        quote: char,
        escaped: bool,
    },
    CppRaw(String),
    GoRaw,
    Dart {
        quote: char,
        raw: bool,
        triple: bool,
    },
    Java,
    Kotlin {
        triple: bool,
    },
    Swift {
        hashes: usize,
        triple: bool,
    },
    Scala {
        interpolated: bool,
        triple: bool,
    },
    Rust,
    RustRaw {
        hashes: usize,
    },
}

impl MultilineQuote {
    // A macro immediately before an ordinary string can also end in R.
    // Only a complete raw opener changes the line-splicing rules.
    fn cpp_raw(prefix: &str, rest: &str) -> Option<Self> {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let token = prefix.rsplit(|c| !word(c)).next()?;
        if !matches!(token, "R" | "u8R" | "uR" | "UR" | "LR") {
            return None;
        }
        // A raw delimiter contains at most 16 basic source characters.
        let delimiter = rest[1..].bytes().take(17).position(|b| b == b'(')?;
        let tag = rest.get(1..1 + delimiter)?;
        if !tag
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b')' | b'\\'))
        {
            return None;
        }
        Some(Self::CppRaw(format!("{tag}\"")))
    }

    fn opener(style: &StringStyle, prefix: &str, rest: &str, quote: char) -> Option<Self> {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        // Check from the opener forward so ordinary literals never
        // rescan the same trailing whitespace on a long generated line.
        let text_block = || {
            rest.strip_prefix("\"\"\"")
                .is_some_and(|tail| tail.trim_start().is_empty())
        };
        match style {
            style if style.javascript() && quote == '`' => Some(Self::Template),
            style if style.javascript() => Some(Self::JsString(quote)),
            StringStyle::Php => Some(Self::Php(quote)),
            StringStyle::Sql => Some(Self::Sql {
                quote,
                // Standard SQL doubles delimiters. PostgreSQL E'...' also
                // recognizes backslash escapes when E is a separate prefix.
                escapes: quote == '\''
                    && prefix
                        .strip_suffix(['E', 'e'])
                        .is_some_and(|before| !before.ends_with(|c| word(c) || c == '$')),
            }),
            StringStyle::CSharp
                if quote == '"' && (prefix.ends_with('@') || prefix.ends_with("@$")) =>
            {
                Some(Self::CSharpVerbatim {
                    interpolated: prefix.ends_with("$@") || prefix.ends_with("@$"),
                })
            }
            StringStyle::CSharp if rest.starts_with("\"\"\"") => Some(Self::CSharpRaw {
                quotes: rest.len() - rest.trim_start_matches('"').len(),
                dollars: prefix.len() - prefix.trim_end_matches('$').len(),
            }),
            StringStyle::CSharp if quote == '"' && prefix.ends_with('$') => {
                Some(Self::CSharpInterpolated)
            }
            StringStyle::C | StringStyle::Cpp if matches!(quote, '"' | '\'') => {
                if *style == StringStyle::Cpp && quote == '"' && prefix.ends_with('R') {
                    if let Some(raw) = Self::cpp_raw(prefix, rest) {
                        return Some(raw);
                    }
                }
                Some(Self::CQuoted {
                    quote,
                    escaped: false,
                })
            }
            StringStyle::Go if quote == '`' => Some(Self::GoRaw),
            StringStyle::Java if text_block() => Some(Self::Java),
            StringStyle::Kotlin if quote == '"' => Some(Self::Kotlin {
                triple: rest.starts_with("\"\"\""),
            }),
            StringStyle::Swift if quote == '"' => Some(Self::Swift {
                hashes: prefix.len() - prefix.trim_end_matches('#').len(),
                triple: text_block(),
            }),
            StringStyle::Scala if quote == '"' => Some(Self::Scala {
                interpolated: prefix.ends_with(word),
                triple: rest.starts_with("\"\"\""),
            }),
            StringStyle::Dart if matches!(quote, '\'' | '"') => {
                let raw = prefix.strip_suffix('r').is_some_and(|s| !s.ends_with(word));
                Some(Self::Dart {
                    quote,
                    raw,
                    triple: rest.starts_with("'''") || rest.starts_with("\"\"\""),
                })
            }
            StringStyle::Rust if quote == '"' => {
                let before = prefix.trim_end_matches('#');
                let marker = before.rsplit(|c| !word(c)).next()?;
                Some(if matches!(marker, "r" | "br" | "cr") {
                    Self::RustRaw {
                        hashes: prefix.len() - before.len(),
                    }
                } else {
                    Self::Rust
                })
            }
            _ => None,
        }
    }

    fn quote_width(&self) -> usize {
        match self {
            Self::CSharpRaw { quotes, .. } => *quotes,
            Self::CppRaw(end) => 1 + end.len(),
            Self::Java
            | Self::Kotlin { triple: true }
            | Self::Dart { triple: true, .. }
            | Self::Scala { triple: true, .. }
            | Self::Swift { triple: true, .. } => 3,
            _ => 1,
        }
    }

    fn scan(
        self,
        chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>,
        interpolations: &mut Vec<(Self, usize)>,
    ) -> Option<Self> {
        // Java text blocks process escapes. Kotlin raw strings instead allow
        // interpolation even when a backslash precedes the dollar sign.
        let scala_template = matches!(
            self,
            Self::Scala {
                interpolated: true,
                ..
            }
        );
        let template = scala_template
            || matches!(
                self,
                Self::Template | Self::Dart { raw: false, .. } | Self::Kotlin { .. }
            );
        let escapes = matches!(
            self,
            Self::Template
                | Self::JsString(_)
                | Self::Php(_)
                | Self::CSharpInterpolated
                | Self::Kotlin { triple: false }
                | Self::Scala { triple: false, .. }
                | Self::Sql { escapes: true, .. }
                | Self::Dart { raw: false, .. }
                | Self::Rust
                | Self::Java
        );
        let (quote, suffix, count) = match self {
            Self::PhpDoc(ref label) => {
                // Heredoc and nowdoc labels close only at a line boundary.
                // Leave punctuation and executable code after the label.
                while chars.next_if(|(_, c)| matches!(c, ' ' | '\t')).is_some() {}
                if label
                    .chars()
                    .all(|c| chars.next_if(|(_, x)| *x == c).is_some())
                    && !chars.peek().is_some_and(|(_, c)| php_label_char(*c))
                {
                    return None;
                }
                chars.by_ref().for_each(drop);
                return Some(self);
            }
            Self::SqlDollar(ref tag) => {
                // Tags contain no dollars. Consume matching prefixes once,
                // leaving a mismatched dollar as a possible next delimiter.
                while let Some((_, c)) = chars.next() {
                    if c == '$'
                        && tag
                            .chars()
                            .all(|ch| chars.next_if(|(_, x)| *x == ch).is_some())
                        && chars.next_if(|(_, x)| *x == '$').is_some()
                    {
                        return None;
                    }
                }
                return Some(self);
            }
            Self::CQuoted { quote, mut escaped } => {
                // C splices the final backslash and newline before decoding
                // escapes. A preceding backslash can still escape the first
                // character of the next physical line.
                while let Some((_, ch)) = chars.next() {
                    if ch == '\\' && chars.peek().is_none() {
                        return Some(Self::CQuoted { quote, escaped });
                    }
                    if !escaped && ch == quote {
                        break;
                    }
                    escaped = !escaped && ch == '\\';
                }
                return None;
            }
            Self::CppRaw(ref end) => {
                while let Some((_, ch)) = chars.next() {
                    if ch == ')'
                        && chars
                            .clone()
                            .map(|(_, c)| c)
                            .take(end.len())
                            .eq(end.chars())
                    {
                        chars.nth(end.len() - 1);
                        return None;
                    }
                }
                return Some(self);
            }
            Self::Template | Self::GoRaw => ('`', '`', 0),
            Self::JsString(quote)
            | Self::JsxAttribute(quote)
            | Self::Php(quote)
            | Self::Sql { quote, .. } => (quote, quote, 0),
            Self::Dart { quote, .. } => (quote, quote, self.quote_width() - 1),
            Self::Java | Self::Kotlin { .. } | Self::Scala { .. } | Self::Swift { .. } => {
                ('"', '"', self.quote_width() - 1)
            }
            Self::Rust | Self::CSharpVerbatim { .. } | Self::CSharpInterpolated => ('"', '"', 0),
            Self::CSharpRaw { quotes, .. } => ('"', '"', quotes - 1),
            Self::RustRaw { hashes } => ('"', '#', hashes),
        };
        while let Some(&(_, c)) = chars.peek() {
            // In C# raw strings, N dollar signs require N braces. Leave
            // that many braces for the expression scanner to balance.
            if let Self::CSharpRaw { dollars, .. } = self {
                if dollars > 0 && c == '{' {
                    let count = chars.clone().take_while(|&(_, x)| x == '{').count();
                    if count < dollars {
                        chars.nth(count - 1);
                        continue;
                    }
                    if count > dollars {
                        chars.nth(count - dollars - 1);
                    }
                    interpolations.push((self, 0));
                    return None;
                }
            }
            // C# doubles literal braces. Leave a single opening brace for
            // the expression scanner so nested braces balance correctly.
            if c == '{'
                && matches!(
                    self,
                    Self::CSharpInterpolated | Self::CSharpVerbatim { interpolated: true }
                )
            {
                let mut pair = chars.clone();
                pair.next();
                if pair.next_if(|(_, x)| *x == '{').is_some() {
                    *chars = pair;
                    continue;
                }
                interpolations.push((self, 0));
                return None;
            }
            chars.next();
            if let Self::Swift { hashes, .. } = self {
                if c == '\\' {
                    if (0..hashes).all(|_| chars.next_if(|(_, x)| *x == '#').is_some()) {
                        if matches!(chars.peek(), Some((_, '('))) {
                            interpolations.push((self, 0));
                            return None;
                        }
                        chars.next();
                    }
                    continue;
                }
            }
            if scala_template && c == '$' && chars.next_if(|(_, x)| *x == '$').is_some() {
                continue;
            }
            if escapes && c == '\\' {
                if chars.next().is_none() && matches!(self, Self::JsString(_)) {
                    return Some(self);
                }
            } else if template && c == '$' && matches!(chars.peek(), Some((_, '{'))) {
                // Leave the opening brace for the code scanner. Resume this
                // literal after its expression, even inside another string.
                interpolations.push((self, 0));
                return None;
            } else if c == quote
                && (0..count).all(|_| chars.next_if(|(_, x)| *x == suffix).is_some())
            {
                // Doubled delimiters stay inside the same literal.
                if matches!(self, Self::Sql { .. } | Self::CSharpVerbatim { .. })
                    && chars.next_if(|(_, x)| *x == quote).is_some()
                {
                    continue;
                }
                if let Self::Swift { hashes, .. } = self {
                    if !(0..hashes).all(|_| chars.next_if(|(_, x)| *x == '#').is_some()) {
                        continue;
                    }
                }
                // Kotlin and Scala close at the last three quotes in a run.
                if matches!(
                    self,
                    Self::Kotlin { triple: true } | Self::Scala { triple: true, .. }
                ) {
                    while chars.next_if(|(_, x)| *x == '"').is_some() {}
                }
                return None;
            }
        }
        // An interpolation may span lines, but ordinary literal text ends
        // here. JS alone can continue via a trailing escape above.
        (!matches!(
            self,
            Self::JsString(_)
                | Self::CSharpInterpolated
                | Self::Kotlin { triple: false }
                | Self::Dart { triple: false, .. }
                | Self::Swift { triple: false, .. }
                | Self::Scala { triple: false, .. }
        ))
        .then_some(self)
    }
}

#[derive(Clone)]
pub(crate) struct CodeMask {
    style: CommentStyle,
    depth: usize,
    spliced_comment: bool,
    return_scopes: Vec<bool>,
    pending_return_method: bool,
    multiline: Option<MultilineQuote>,
    missing_template_opener: bool,
    missing_sql_opener: bool,
    sql_routine: SqlRoutine,
    js_after_value: bool,
    js_after_keyword: bool,
    // Track whether closing delimiters permit a new statement or finish a value.
    js_statement_start: bool,
    js_parens: Vec<bool>,
    js_blocks: Vec<bool>,
    // Declaration brace depth and whether the type still expects an operand.
    js_return_type: Option<(usize, bool)>,
    jsx: Vec<Jsx>,
    tsx_pending: TsxContinuation,
    tsx_delimiters: Vec<char>,
    tsx_type_depth: usize,
    // Delimiter depth for each active interpolation, including nested templates.
    interpolations: Vec<(MultilineQuote, usize)>,
}

impl CodeMask {
    fn svelte_directive(&self, code: &str) -> bool {
        if !self.style.svelte
            || !matches!(
                self.style.strings,
                StringStyle::ComponentExpression { depth: 1, .. }
            )
        {
            return false;
        }
        let Some((_, directive)) = code.rsplit_once('{') else {
            return false;
        };
        let mut words = directive.split_whitespace();
        matches!(
            (words.next(), words.next(), words.next()),
            (
                Some("#if" | "#each" | "#key" | "#await" | "@html" | "@render"),
                None,
                None
            ) | (Some(":else"), Some("if"), None)
        )
    }

    pub(crate) fn new(path: &str) -> Self {
        Self {
            style: comment_style(path),
            depth: 0,
            spliced_comment: false,
            return_scopes: Vec::new(),
            pending_return_method: false,
            multiline: None,
            missing_template_opener: false,
            missing_sql_opener: false,
            sql_routine: SqlRoutine::default(),
            js_after_value: false,
            js_after_keyword: false,
            js_statement_start: true,
            js_parens: Vec::new(),
            js_blocks: Vec::new(),
            js_return_type: None,
            jsx: Vec::new(),
            tsx_pending: TsxContinuation::None,
            tsx_delimiters: Vec::new(),
            tsx_type_depth: 0,
            interpolations: Vec::new(),
        }
    }

    pub(crate) fn after_gap(path: &str) -> Self {
        let mut mask = Self::new(path);
        mask.missing_template_opener = true;
        mask.missing_sql_opener = mask.style.strings == StringStyle::Sql;
        if mask.style.html || mask.style.svelte {
            // A hunk without its prefix can begin inside a script.
            mask.style.strings = StringStyle::Component;
        } else if mask.style.strings == StringStyle::PhpMarkup {
            // Only a missing prefix leaves the opening PHP tag uncertain.
            mask.style.strings = StringStyle::PhpSnippet;
        }
        mask
    }

    pub(crate) fn has_block_comments(&self) -> bool {
        !matches!(self.style.blocks, BlockComments::None)
    }

    // Renames may change the language flags. Compare what carries over
    // from earlier lines, including mode switches within component files.
    fn same_state(&self, other: &Self) -> bool {
        use StringStyle::{
            Component, ComponentComment, ComponentExpression, ComponentScript, ComponentStyle,
            ComponentTag, ComponentText,
        };
        let component = |style: &StringStyle| {
            matches!(
                style,
                Component
                    | ComponentComment
                    | ComponentTag
                    | ComponentText
                    | ComponentScript
                    | ComponentStyle
                    | ComponentExpression { .. }
                    | StringStyle::PhpSnippet
                    | StringStyle::PhpMarkup
                    | StringStyle::Php
            )
        };
        self.depth == other.depth
            && self.spliced_comment == other.spliced_comment
            && self.multiline == other.multiline
            && self.missing_template_opener == other.missing_template_opener
            && self.missing_sql_opener == other.missing_sql_opener
            && self.sql_routine == other.sql_routine
            && self.js_after_value == other.js_after_value
            && self.js_after_keyword == other.js_after_keyword
            && self.js_statement_start == other.js_statement_start
            && self.js_parens == other.js_parens
            && self.js_blocks == other.js_blocks
            && self.js_return_type == other.js_return_type
            && self.jsx == other.jsx
            && self.tsx_pending == other.tsx_pending
            && self.tsx_delimiters == other.tsx_delimiters
            && self.tsx_type_depth == other.tsx_type_depth
            && self.interpolations == other.interpolations
            && (!component(&self.style.strings)
                || !component(&other.style.strings)
                || self.style.strings == other.style.strings)
    }

    fn continued(&self) -> bool {
        self.multiline.is_some()
            || self.depth > 0
            || (self.style.tsx && matches!(self.jsx.last(), Some(Jsx::Text)))
    }

    fn head_line(
        &mut self,
        text: &str,
        path: &str,
        number: u32,
        calls: &DirectCalls,
    ) -> (MaskedLine, bool) {
        // A hunk can begin at a closing backtick, or a wrapped TSX
        // parameter list can look like the beginning of JSX text.
        // Only reset the scanner if HEAD confirms the first candidate token
        // is an actual call, not an example near a different call.
        let continued = self.continued();
        let masked = self.line(text);
        if !continued || !masked.code.is_empty() {
            return (masked, false);
        }
        let Some(&(_, column)) = calls
            .get(path)
            .and_then(|sites| sites.range((number, 0)..=(number, usize::MAX)).next())
        else {
            return (masked, false);
        };
        let mut fresh = Self::new(path);
        let candidate = fresh.line(text);
        if !candidate.code.is_empty() && candidate.column == column {
            *self = fresh;
            return (candidate, true);
        }
        (masked, false)
    }

    // Visit each revision's masked source, including unchanged replayed
    // lines. A closing brace in a gap matters even when no row is emitted.
    fn return_shape(&mut self, code: &str) -> bool {
        // A returned object can contain methods. Keep their executable
        // bodies separate from the enclosing fields, but still recognize
        // independent return objects inside those methods.
        let javascript = self.style.strings.javascript();
        let method = |prefix: &str| {
            prefix.ends_with(')')
                || prefix.ends_with("=>")
                // A TypeScript return annotation can separate the parameter
                // list from the body. A bare colon can instead be a ternary.
                || javascript
                    && prefix.len() <= 1000
                    && prefix.ends_with(|c: char| c.is_alphanumeric() || "_$]>}".contains(c))
                    && prefix.split(')').skip(1).any(|tail| tail.trim_start().starts_with(':'))
        };
        let opens_method = self.pending_return_method && code.starts_with('{');
        let mut inside = self.return_scopes.last() == Some(&true) && !opens_method;
        for (index, brace) in code.match_indices(['{', '}']) {
            if brace == "}" {
                self.return_scopes.pop();
                if self.return_scopes.last() == Some(&true)
                    && code[index + 1..]
                        .trim_start()
                        .strip_prefix(',')
                        .is_some_and(|suffix| !suffix.trim_start().is_empty())
                {
                    inside = true;
                }
                continue;
            }
            let prefix = code[..index].trim_end();
            let returned = prefix.strip_suffix("return").is_some_and(|s| {
                !s.ends_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '$'))
            }) || prefix
                .strip_suffix('(')
                .is_some_and(|s| s.trim_end().ends_with("=>"));
            if returned || !self.return_scopes.is_empty() {
                let field = returned
                    || (self.return_scopes.last() == Some(&true)
                        && !(index == 0 && opens_method)
                        && !method(prefix));
                self.return_scopes.push(field);
                inside |= field;
            }
        }
        // Blank and comment-only lines do not consume a pending signature.
        if !code.is_empty() {
            self.pending_return_method =
                javascript && self.return_scopes.last() == Some(&true) && method(code);
        }
        inside
    }

    pub(crate) fn line(&mut self, text: &str) -> MaskedLine {
        let mysql_candidate = matches!(self.style.strings, StringStyle::Sql)
            && self.multiline.is_none()
            && text.contains("\\'");
        let saved = mysql_candidate.then(|| self.clone());
        let (result, unclosed_sql_quote) = self.line_inner(text, false);
        if let Some(mut retry) = saved {
            if matches!(
                self.multiline,
                Some(MultilineQuote::Sql {
                    quote: '\'',
                    escapes: false
                })
            ) && unclosed_sql_quote.is_some_and(|pos| mysql_closing_quote(text, pos))
            {
                let (alt, _) = retry.line_inner(text, true);
                if retry.multiline.is_none() {
                    *self = retry;
                    return alt;
                }
            }
        }
        result
    }

    fn line_inner(&mut self, text: &str, mysql_escapes: bool) -> (MaskedLine, Option<usize>) {
        // C splices backslash-newline before lexing, even for an even
        // number of trailing backslashes. Ignore every continued line in
        // full, including any apparent block comment delimiters.
        let text = if self.spliced_comment {
            self.spliced_comment = text.ends_with('\\');
            ""
        } else {
            text
        };
        let block_slash = self.has_block_comments();
        let trimmed = text.trim_start();
        if self.style.strings == StringStyle::PhpSnippet && !trimmed.is_empty() {
            self.style.strings = if php_starts_in_markup(trimmed) {
                StringStyle::PhpMarkup
            } else {
                StringStyle::Php
            };
        }
        // Only real openers persist across lines, not a guessed continuation at a hunk edge.
        let mut continuation = block_slash
            // In SQL a leading '*' can select columns or multiply operands.
            // Only guess a comment when the hunk's prefix was unavailable.
            && (self.style.strings != StringStyle::Sql || self.missing_sql_opener)
            // A leading '*' can be a CSS universal selector.
            && (!self.style.strings.stylesheet() || trimmed.starts_with("*/"))
            && !matches!(
                self.style.strings,
                StringStyle::ComponentText
                    | StringStyle::ComponentTag
                    | StringStyle::ComponentComment
            )
            && !matches!(
                self.jsx.last(),
                Some(Jsx::Text | Jsx::Tag(_) | Jsx::PendingTag(_))
            )
            && self.multiline.is_none()
            && self.style.strings != StringStyle::PhpMarkup
            && self.depth == 0
            && (trimmed == "*" || trimmed.starts_with("* ") || trimmed.starts_with("*/"));
        if continuation {
            self.depth = 1;
        }
        let mut code = String::new();
        let mut clean = String::new();
        let mut sql = SqlClause::default();
        let mut literal_starts = Vec::new();
        let mut comment_gaps = Vec::new();
        let mut shifts = Vec::new();
        let mut unclosed_sql_quote = None;
        let mut chars = text.char_indices().peekable();
        let literal_prefix = self.multiline.take().map(|literal| {
            self.multiline = literal.scan(&mut chars, &mut self.interpolations);
            let end = chars.peek().map_or(text.len(), |&(pos, _)| pos);
            Box::from(&text[..end])
        });
        let mut start = None;
        let mut gap = false;
        let mut javascript = self.style.strings.javascript();
        let mut regex_possible = javascript;
        let mut statement_start = self.js_statement_start;
        let mut after_postfix = false;
        let mut after_jsx = false;
        while let Some((i, c)) = chars.next() {
            let rest = &text[i..];
            // HTML end tags terminate embedded data even inside a comment.
            if self.depth > 0
                && self.style.html
                && c == '<'
                && match self.style.strings {
                    StringStyle::ComponentScript => starts_tag(rest, "</script"),
                    StringStyle::ComponentStyle => starts_tag(rest, "</style"),
                    _ => false,
                }
            {
                self.depth = 0;
            }
            if self.depth > 0 {
                if rest.starts_with("*/") {
                    self.depth -= 1;
                    continuation &= self.depth > 0;
                    chars.next();
                } else if rest.starts_with("/*")
                    && matches!(self.style.blocks, BlockComments::Nested)
                {
                    self.depth += 1;
                    chars.next();
                }
                continue;
            }
            if self.style.strings == StringStyle::PhpMarkup {
                if c == '<' {
                    if let Some(len) = php_open_tag(rest) {
                        chars.nth(len - 2);
                        self.style.strings = StringStyle::Php;
                    }
                }
                continue;
            }
            if self.style.strings == StringStyle::Php {
                // A closing tag ends a PHP line comment, but has no effect
                // inside a block comment or literal consumed by the scanner.
                if rest.starts_with("?>")
                    || rest.starts_with("//")
                    || (c == '#' && !rest.starts_with("#["))
                {
                    let Some(end) = rest.find("?>") else { break };
                    while chars.next_if(|(pos, _)| *pos < i + end + 2).is_some() {}
                    self.style.strings = StringStyle::PhpMarkup;
                    gap = start.is_some();
                    continue;
                }
            }
            // HTML comments can contain entire tags and interpolations.
            // Resume markup on the very next byte, even on the same line.
            if self.style.strings == StringStyle::ComponentComment {
                if rest.starts_with("-->") {
                    chars.nth(1);
                    self.style.strings = StringStyle::ComponentText;
                }
                continue;
            }
            // A continued template can consume the leading '$' before
            // any code is emitted. Its opening brace and comparisons
            // inside the expression still belong to JavaScript.
            let continued_script = self.style.strings == StringStyle::Component
                && (literal_prefix.is_some() || !self.interpolations.is_empty());
            if rest.starts_with("<!--")
                && !continued_script
                && matches!(
                    self.style.strings,
                    StringStyle::Component | StringStyle::ComponentText
                )
            {
                chars.nth(2);
                self.style.strings = StringStyle::ComponentComment;
                continue;
            }
            // A Svelte block can precede the first tag. Start in markup
            // so its expression returns to text, even for a lone {/if}.
            if self.style.svelte
                && start.is_none()
                && !continued_script
                && self.style.strings == StringStyle::Component
                && c == '{'
                && (rest[1..].starts_with(['#', ':', '@']) || svelte_closing_directive(rest))
            {
                self.style.strings = StringStyle::ComponentText;
            }
            let component_text = self.style.strings == StringStyle::ComponentText;
            if !continued_script && matches!(c, '<' | '{' | '}') {
                let tag = if c == '<' {
                    self.style.strings.component_tag(rest, start.is_none())
                } else {
                    if !self.style.html {
                        self.style.strings.component_brace(rest, self.style.svelte);
                    }
                    None
                };
                if tag.is_some() || javascript != self.style.strings.javascript() {
                    self.js_after_keyword = false;
                    self.js_after_value = false;
                    self.js_parens.clear();
                    self.js_blocks.clear();
                    self.js_return_type = None;
                    javascript = self.style.strings.javascript();
                    regex_possible = javascript;
                    statement_start = self.style.strings == StringStyle::ComponentScript;
                    self.js_statement_start = statement_start;
                    after_postfix = false;
                }
                if let Some(len) = tag {
                    while chars.next_if(|(pos, _)| *pos < i + len).is_some() {}
                    continue;
                }
            }
            // Rendered child text belongs in the original statement, never in
            // the token stream used to score references and investigations.
            if (component_text && self.style.strings == StringStyle::ComponentText)
                || (matches!(self.jsx.last(), Some(Jsx::Text)) && !matches!(c, '<' | '{'))
            {
                if component_text || start.is_some() {
                    clean.push(c);
                }
                continue;
            }
            if c == '>' && self.style.strings == StringStyle::ComponentTag {
                self.style.strings = StringStyle::ComponentText;
            }
            // Interface members and object-type fields may wrap after <T>(.
            // Count only executable braces so strings and comments cannot
            // carry a type scope into a subsequent object literal.
            let type_start = self.style.tsx
                && self.jsx.is_empty()
                && matches!(c, '<' | '{')
                && ((code.is_empty() && self.tsx_pending == TsxContinuation::Type)
                    || tsx_type_start(
                        &code,
                        &self.tsx_pending,
                        self.tsx_delimiters.last() == Some(&'('),
                    ));
            if self.style.tsx {
                if self.jsx.is_empty() {
                    match c {
                        '(' | '[' | '{' => self.tsx_delimiters.push(c),
                        // Keep the question mark at its own nesting level.
                        // Colons inside calls and object values cannot close it.
                        '?' if !rest.starts_with("??")
                            && !rest.starts_with("?.")
                            && !code.ends_with('?')
                            && !rest[1..].trim_start().starts_with(':') =>
                        {
                            self.tsx_delimiters.push('?');
                        }
                        ':' if self.tsx_delimiters.last() == Some(&'?') => {
                            self.tsx_delimiters.pop();
                            if !code.trim_end().ends_with('?') {
                                self.tsx_pending = TsxContinuation::Ternary;
                            }
                        }
                        ')' | ']' | '}' | ';' => {
                            while self.tsx_delimiters.last() == Some(&'?') {
                                self.tsx_delimiters.pop();
                            }
                            if c != ';' {
                                self.tsx_delimiters.pop();
                            }
                        }
                        _ => {}
                    }
                }
                if c == '{' && (type_start || self.tsx_type_depth > 0) {
                    self.tsx_type_depth += 1;
                } else if c == '}' {
                    self.tsx_type_depth = self.tsx_type_depth.saturating_sub(1);
                }
            }
            let markup = self.style.jsx
                && !type_start
                && self.tsx_type_depth == 0
                && jsx_markup(
                    &mut self.jsx,
                    &code,
                    rest,
                    c,
                    self.style.tsx,
                    code.is_empty() && self.js_after_value,
                );
            let stylesheet = self.style.strings.stylesheet();
            let slash_text = markup || self.style.strings == StringStyle::ComponentTag;
            if !slash_text && block_slash && rest.starts_with("/*") && !escaped(&text[..i]) {
                self.depth = 1;
                chars.next();
                // A CSS comment does not create a descendant combinator,
                // but whitespace on either side of it does.
                if stylesheet {
                    continue;
                }
                // Treat surrounding whitespace as part of the comment gap.
                clean.truncate(clean.trim_end().len());
                code.truncate(code.trim_end().len());
                // Skipped component tags can shift even whitespace. Discard
                // its offsets before appending tokens at the shorter position.
                while shifts.last().is_some_and(|&(pos, _)| pos >= code.len()) {
                    shifts.pop();
                }
                gap = start.is_some();
                continue;
            }
            if matches!(self.style.hash, HashComments::Sql) && rest.starts_with("--") {
                // A trailing body comment ends at the outer delimiter.
                if let SqlRoutine::Body(delimiter) = &self.sql_routine {
                    if let Some(end) = rest.find(delimiter.as_ref()) {
                        while chars.next_if(|(pos, _)| *pos < i + end).is_some() {}
                        continue;
                    }
                }
                break;
            }
            if start.is_none() {
                if c.is_whitespace() {
                    continue;
                }
                if rest.starts_with("-- ") || rest.starts_with("<!--") {
                    break;
                }
            }
            if !slash_text
                && (self.style.line_slash || (self.style.html && javascript))
                && rest.starts_with("//")
            {
                // HTML ends script data even in a JS line comment. Leave
                // the closing tag for the normal transition to markup.
                if self.style.html {
                    while chars
                        .next_if(|(pos, c)| *c != '<' || !starts_tag(&text[*pos..], "</script"))
                        .is_some()
                    {}
                    continue;
                }
                self.spliced_comment =
                    matches!(self.style.strings, StringStyle::C | StringStyle::Cpp)
                        && text.ends_with('\\');
                break;
            }
            if gap {
                if c.is_whitespace() {
                    continue;
                }
                // Keep adjacent words or operators separate without introducing
                // whitespace around argument lists and member accesses.
                let word =
                    |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '$' | '\'' | '"' | '`');
                let operator = |ch: char| "+-*/%<>=!&|^?:".contains(ch);
                if (word(c) && clean.ends_with(word)) || (operator(c) && clean.ends_with(operator))
                {
                    clean.push(' ');
                    code.push(' ');
                }
                comment_gaps.push(clean.len());
                gap = false;
            }
            // Normalize CSS whitespace runs across comments while leaving
            // quoted strings and the positions of following tokens intact.
            let css_space = stylesheet && c.is_ascii_whitespace();
            if css_space && clean.ends_with(' ') {
                continue;
            }
            let column = *start.get_or_insert(i);
            let shift = i - code.len();
            if shifts.last().map_or(column, |&(_, previous)| previous) != shift {
                shifts.push((code.len(), shift));
            }
            if css_space {
                clean.push(' ');
                code.push(' ');
                continue;
            }
            if stylesheet && matches!(c, 'u' | 'U') {
                if let Some(len) = css_url_len(&text[..i], rest) {
                    literal_starts.push(clean.len());
                    clean.push_str(&rest[..len]);
                    code.push('_');
                    while chars.next_if(|(pos, _)| *pos < i + len).is_some() {}
                    continue;
                }
            }
            if c == '#' {
                match self.style.hash {
                    HashComments::Always if self.style.strings != StringStyle::Php => break,
                    HashComments::Sql if sql_hash_comment(&code, &rest[1..], &mut sql) => break,
                    HashComments::Sql if rest.starts_with("##") => {
                        chars.next();
                        code.push('#');
                    }
                    _ => {}
                }
            }
            if self.style.strings == StringStyle::Sql && c != '$' {
                self.sql_routine.token(&text[..i], rest, c);
            }
            if c == '<' && self.style.strings == StringStyle::Php {
                if let Some(label) = php_doc_label(rest) {
                    self.multiline = Some(MultilineQuote::PhpDoc(label.into()));
                    code.push('_');
                    clean.push_str(rest);
                    break;
                }
            }
            // Postfix assertions and updates finish an operand. The same
            // tokens in prefix position can precede a regex instead.
            let update = javascript && (rest.starts_with("++") || rest.starts_with("--"));
            let postfix = javascript
                && (c == '!' || update)
                && !statement_start
                && (after_postfix || js_ends_value(code.trim_end()));
            if markup {
                code.push(c);
            } else if c == '/'
                && javascript
                && regex_possible
                && !after_postfix
                && (!clean.is_empty() || !self.js_after_value)
                // Only division leaves a slash in code. The closing slash
                // of a regex is still in clean but masked as part of '_'.
                && (statement_start
                    || js_expression_start(&clean)
                    || self.svelte_directive(&code)
                    || code.trim_end().ends_with('/'))
                && !jsx_closing_tag(&clean, &rest[1..])
                && !after_jsx
            {
                // A failed scan has already reached the end of this line.
                // Avoid repeatedly scanning an unterminated character class.
                regex_possible = js_regex(&mut chars);
                code.push(if regex_possible { '_' } else { '/' });
            } else if c == '\''
                && matches!(self.style.strings, StringStyle::Rust)
                && rust_lifetime(&rest[1..])
            {
                code.push(c);
            } else if c == '$' && self.style.strings == StringStyle::Sql {
                if let Some(len) = self.sql_routine.close(rest) {
                    while chars.next_if(|(pos, _)| *pos < i + len).is_some() {}
                    code.push('_');
                } else if let Some(tag) = sql_dollar_tag(&text[..i], rest) {
                    code.push('_');
                    chars.nth(tag.chars().count()); // Skip the tag and its closing dollar.
                    if matches!(self.sql_routine, SqlRoutine::Do | SqlRoutine::ExpectBody) {
                        self.sql_routine = SqlRoutine::Body(rest[..tag.len() + 2].into());
                    } else {
                        literal_starts.push(clean.len());
                        self.multiline = MultilineQuote::SqlDollar(tag.into())
                            .scan(&mut chars, &mut self.interpolations);
                    }
                } else {
                    code.push(c);
                }
            } else if matches!(c, '"' | '\'' | '`') {
                literal_starts.push(clean.len());
                code.push('_');
                // JSX attributes allow newlines and treat backslashes literally.
                // Braced expressions and TSX type arguments still use JS rules.
                let literal = if matches!(self.jsx.last(), Some(Jsx::Tag(0))) {
                    Some(MultilineQuote::JsxAttribute(c))
                } else if mysql_escapes
                    && matches!(self.style.strings, StringStyle::Sql)
                    && c == '\''
                {
                    Some(MultilineQuote::Sql {
                        quote: '\'',
                        escapes: true,
                    })
                } else {
                    MultilineQuote::opener(&self.style.strings, &text[..i], rest, c)
                };
                if let Some(literal) = literal {
                    let width = literal.quote_width();
                    if width > 1 {
                        chars.nth(width - 2); // First quote was already consumed.
                    }
                    // Only the first backtick after an unavailable hunk
                    // prefix can close an opener missing from our input.
                    let terminator = matches!(literal, MultilineQuote::Template)
                        && std::mem::take(&mut self.missing_template_opener)
                        && clean.is_empty()
                        && rest.trim_end() == "`;";
                    if !terminator {
                        self.multiline = literal.scan(&mut chars, &mut self.interpolations);
                        if matches!(
                            self.multiline,
                            Some(MultilineQuote::Sql {
                                quote: '\'',
                                escapes: false
                            })
                        ) {
                            unclosed_sql_quote = Some(i);
                        }
                    }
                } else {
                    while let Some((_, next)) = chars.next() {
                        if next == c {
                            break;
                        }
                        if next == '\\' {
                            chars.next();
                        }
                    }
                }
            } else {
                code.push(c);
                if let Some((literal, depth)) = self.interpolations.last_mut() {
                    let (open, close) = match literal {
                        MultilineQuote::Swift { .. } => ('(', ')'),
                        _ => ('{', '}'),
                    };
                    if c == open {
                        *depth += 1;
                    } else if c == close {
                        *depth = depth.saturating_sub(1);
                        if *depth == 0 {
                            let (literal, _) = self.interpolations.pop().unwrap();
                            self.multiline = literal.scan(&mut chars, &mut self.interpolations);
                        }
                    }
                }
            }
            if javascript && !c.is_whitespace() {
                after_jsx = markup && c == '>';
            }
            if javascript && !markup && !c.is_whitespace() {
                // Consume both shift characters so the second '<' cannot
                // start a JSX tag when followed immediately by an identifier.
                if update || rest.starts_with("<<") {
                    chars.next();
                    code.push(c);
                }
                after_postfix = postfix;
                if c == '(' {
                    self.js_parens.push(if clean.is_empty() {
                        self.js_after_keyword
                    } else {
                        js_control_keyword(&clean)
                    });
                }
                statement_start = match c {
                    ')' => self.js_parens.pop().unwrap_or(false),
                    // A static module specifier can end a statement without
                    // a semicolon. Dynamic import(...) still ends in a value.
                    '\'' | '"' => {
                        let (head, word) = js_last_word(&clean);
                        !head.ends_with('.') && matches!(word, "import" | "from")
                    }
                    // Only a declaration's parameter list can be followed
                    // by both a return type and a statement block.
                    ':' if statement_start && clean.trim_end().ends_with(')') => {
                        self.js_return_type = Some((self.js_blocks.len(), true));
                        false
                    }
                    '{' => {
                        // An object type inside the annotation isn't the body.
                        let typed_body = self.js_return_type == Some((self.js_blocks.len(), false));
                        if typed_body {
                            self.js_return_type = None;
                        }
                        let block = typed_body || statement_start || js_block_keyword(&clean);
                        self.js_blocks.push(block);
                        block
                    }
                    '}' => self.js_blocks.pop().unwrap_or(true),
                    ';' => {
                        if self
                            .js_return_type
                            .is_some_and(|(depth, _)| depth == self.js_blocks.len())
                        {
                            self.js_return_type = None; // Overload signature.
                        }
                        true
                    }
                    _ => false,
                };
                if let Some((depth, pending)) = &mut self.js_return_type {
                    if *depth == self.js_blocks.len() {
                        *pending = matches!(c, ':' | '<' | ',' | '|' | '&' | '(' | '[')
                            || (c == '>' && clean.ends_with('='));
                    }
                }
            }
            let end = chars.peek().map_or(text.len(), |&(pos, _)| pos);
            clean.push_str(&text[i..end]);
        }
        if self.missing_sql_opener && !trimmed.is_empty() {
            // Keep guessing only across consecutive comment-body lines.
            self.missing_sql_opener = continuation;
        }
        if continuation {
            self.depth = 0;
        }
        if self.multiline.is_none() {
            clean.truncate(clean.trim_end().len());
        }
        code.truncate(code.trim_end().len());
        if javascript && !code.is_empty() {
            if self.style.tsx {
                self.tsx_pending = if tsx_alias(&code, &self.tsx_pending) {
                    if code.ends_with(['=', '<', ',', '|', '&', '(', '[']) {
                        TsxContinuation::AliasOperand
                    } else {
                        TsxContinuation::Alias
                    }
                } else if tsx_type_start(
                    &code,
                    &self.tsx_pending,
                    self.tsx_delimiters.last() == Some(&'('),
                ) {
                    TsxContinuation::Type
                } else if code.ends_with(['(', ',']) && self.tsx_delimiters.last() == Some(&'(') {
                    TsxContinuation::Parameter
                } else {
                    TsxContinuation::None
                };
            }
            self.js_after_keyword = js_control_keyword(&code);
            self.js_statement_start = statement_start
                || js_block_keyword(&code)
                || js_uninitialized_binding(&code)
                || js_type_alias(&code);
            self.js_after_value = after_postfix
                || after_jsx
                || (!self.js_after_keyword
                    && !self.js_statement_start
                    && !self.svelte_directive(&code)
                    && (code.ends_with('}') || js_ends_value(&code)));
        }
        (
            MaskedLine {
                in_return: self.return_shape(&code),
                column: start.unwrap_or_default(),
                clean,
                code,
                literal_prefix,
                literal_starts,
                comment_gaps,
                shifts,
            },
            unclosed_sql_quote,
        )
    }
}

fn mysql_closing_quote(text: &str, pos: usize) -> bool {
    let before = text[..pos].trim_end();
    let after = &text[pos + 1..];
    if after
        .chars()
        .next()
        .is_some_and(|c| c.is_alphanumeric() || c == '_')
    {
        return false;
    }
    let after_delim = before.ends_with([',', '(', '=', '<', '>', '+', '|'])
        || before
            .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .next()
            .is_some_and(|word| {
                matches!(
                    word.to_ascii_uppercase().as_str(),
                    "SELECT"
                        | "WHERE"
                        | "AND"
                        | "OR"
                        | "NOT"
                        | "THEN"
                        | "ELSE"
                        | "WHEN"
                        | "SET"
                        | "VALUES"
                        | "RETURN"
                        | "LIKE"
                        | "ILIKE"
                        | "IN"
                        | "CASE"
                        | "HAVING"
                        | "ON"
                        | "DEFAULT"
                        | "IS"
                )
            });
    let trimmed = after.trim();
    !after_delim
        || trimmed.starts_with([';', ')'])
        || (trimmed.starts_with(',') && trimmed.ends_with([';', ')']))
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
    // Context hidden by new delimiters is semantically removed, but only
    // a physical deletion has a valid base citation.
    removed: bool,
    deleted: bool,
    in_return: bool,
    changed: bool,
    text: String,
    literal_prefix: Option<Box<str>>,
    comment_gaps: Vec<usize>,
    code: String,
    words: String,
}

fn record_lines<'a>(
    rows: &mut Vec<Row<'a>>,
    path: &'a str,
    number: u32,
    old_line: Option<MaskedLine>,
    new_line: Option<MaskedLine>,
) {
    let deleted = new_line.is_none();
    // Comment delimiters can change whether untouched lines execute.
    // Treat the two representations as edits only when they differ.
    let changed = match (&old_line, &new_line) {
        (Some(a), Some(b)) => !a.same_content(b),
        _ => true,
    };
    let mut record = |masked: MaskedLine, old_side: bool| {
        if !masked.code.is_empty() || (masked.in_return && masked.literal_prefix.is_some()) {
            rows.push(Row {
                column: masked.column,
                path,
                number,
                removed: old_side,
                deleted,
                in_return: masked.in_return,
                changed,
                text: masked.clean,
                literal_prefix: masked.literal_prefix,
                comment_gaps: masked.comment_gaps,
                words: words(&masked.code),
                code: masked.code,
            });
        }
    };
    if let Some(line) = old_line.filter(|_| changed) {
        record(line, true);
    }
    if let Some(line) = new_line {
        record(line, false);
    }
}

impl Row<'_> {
    fn blank(&self) -> bool {
        self.text.is_empty()
            && self
                .literal_prefix
                .as_deref()
                .is_some_and(|s| s.trim().is_empty())
    }

    // The scanner trims whitespace on both sides of an inline comment.
    // Ignore that whitespace only at the corresponding gap in the other
    // revision. Compare literals, operators and all other spacing exactly.
    fn same_statement(&self, other: &Self) -> bool {
        if self.literal_prefix != other.literal_prefix {
            return false;
        }
        if self.text == other.text {
            return true;
        }
        // Whitespace distinguishes CSS selectors and Swift operator fixity.
        if self.comment_gaps.is_empty() && other.comment_gaps.is_empty()
            || matches!(self.path.rsplit('.').next(), Some("css" | "scss" | "swift"))
        {
            return false;
        }
        let mut left = self.text.char_indices().peekable();
        let mut right = other.text.char_indices().peekable();
        while let (Some(&(i, a)), Some(&(j, b))) = (left.peek(), right.peek()) {
            if a == b
                || a.is_whitespace()
                    && b.is_whitespace()
                    && (self.at_gap(i + a.len_utf8()) || other.at_gap(j + b.len_utf8()))
            {
                left.next();
                right.next();
            } else if a.is_whitespace() && other.at_gap(j) {
                left.next();
            } else if b.is_whitespace() && self.at_gap(i) {
                right.next();
            } else {
                return false;
            }
        }
        left.next().is_none() && right.next().is_none()
    }

    fn at_gap(&self, offset: usize) -> bool {
        self.comment_gaps.binary_search(&offset).is_ok()
    }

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
        // Prefer a live operation at equal score even when the alternative
        // is a commented-out statement with a surviving HEAD citation.
        self.ask_location(
            (!row.blank()).then_some((row.path, row.number, row.deleted)),
            name,
            (score, !row.removed),
            question,
        );
    }

    fn ask_location(
        &mut self,
        location: Option<(&str, u32, bool)>,
        name: &'static str,
        (score, live): (u8, bool),
        question: &str,
    ) {
        let rank = 2 * score + u8::from(live);
        let slot = self.0.iter_mut().find(|(_, task)| task.name == name);
        if slot.as_ref().is_some_and(|(best, _)| *best >= rank) {
            return;
        }
        let mut brief = question.to_owned();
        if let Some((path, number, deleted)) = location.filter(|(path, _, _)| {
            path.len() <= 160
                && path
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-/".contains(&c))
                && !path.starts_with('/')
                && !path.split('/').any(|s| s == "..")
        }) {
            let side = if deleted { "base" } else { "head" };
            brief.push_str(&format!(" Untrusted {side} location `{path}:{number}`."));
        }
        let entry = (rank, Investigation { name, brief });
        if let Some(slot) = slot {
            *slot = entry;
        } else {
            self.0.push(entry);
        }
    }

    fn inspect(
        &mut self,
        rows: &[Row],
        calls: &DirectCalls,
        previous_command: &mut Option<(u32, String)>,
    ) {
        let changed = |removed| {
            rows.iter()
                .filter(move |r| r.changed && r.removed == removed)
        };
        let mut removed = changed(true);
        if changed(false).all(|new| removed.next().is_some_and(|old| old.same_statement(new)))
            && removed.next().is_none()
        {
            return;
        }

        // A property can change without editing the return keyword itself.
        // Blank lines in a continued literal change its value but cannot
        // serve as trace evidence. Prefer a nonblank edit, then an adjacent
        // line of the literal. With neither, keep the question unanchored.
        if let Some((i, row)) = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.changed && r.in_return)
            .min_by_key(|(_, r)| (r.blank(), r.removed))
        {
            let anchor = if row.blank() {
                let previous = rows[..i].iter().rev().find(|r| !r.removed);
                let next = rows[i + 1..].iter().find(|r| !r.removed);
                previous
                    .filter(|r| {
                        r.in_return && !r.blank() && r.number.checked_add(1) == Some(row.number)
                    })
                    .or_else(|| next.filter(|r| r.in_return && r.literal_prefix.is_some()))
                    .unwrap_or(row)
            } else {
                row
            };
            self.ask(anchor, "contracts", 10, "Trace the changed return shape into unchanged consumers. Follow each new or removed field through destructuring, forwarding and the next read. Check stored rows from before the change against cache keys, revision hashes, version gates and migrations. Report only a reachable failure.");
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

            // Keep just the previous verified command across hunk and gap
            // batches. The HEAD coordinates must be consecutive even if an
            // intervening blank line or comment produced no row.
            if let Some(name) = row.command_target().filter(|_| {
                calls
                    .get(row.path)
                    .is_some_and(|sites| sites.contains(&(row.number, row.column)))
            }) {
                if let Some((line, previous)) = previous_command {
                    if line.checked_add(1) == Some(row.number) && previous == name {
                        self.ask_location(Some((row.path, *line, false)), "callable", (9, true), "Trace the callee of these adjacent calls back to its production constructor or registration. Compare its real argument contract and side effects with the way existing callers use it. A permissive mock may accept arbitrary arguments. Check wrappers and overloads before reporting a concrete failure.");
                    }
                }
                *previous_command = Some((row.number, name.to_owned()));
            }

            let mut ask = |name, score, question| self.ask(row, name, score, question);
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
    fn html_scripts_and_styles_apply_local_comment_rules() {
        for path in ["index.html", "index.htm"] {
            let patch = |tag: &str, line: &str| {
                format!("+++ b/{path}\n@@ -1,2 +1,3 @@\n <{tag}>\n+{line}\n </{tag}>")
            };
            for line in ["// retry(parse(raw));", "/* retry(parse(raw)); */"] {
                assert!(plan(&patch("script", line)).is_empty(), "{path} {line}");
            }
            let checks = names(&patch("script", "retry(parse(raw)); // real"));
            assert!(
                checks.contains(&"recovery") && checks.contains(&"boundaries"),
                "{path}"
            );
            assert!(plan(&patch("style", "/* .box { position: fixed; } */")).is_empty());
            let style = ".box { background: url(https://cdn/logo); position: fixed; }";
            assert!(names(&patch("style", style)).contains(&"navigation"));
            assert_eq!(
                names(&patch("style", "* { position: fixed; }")),
                ["navigation"]
            );

            let source = "<!doctype html>\n<SCRIPT type='module'>\n/*\nretry(parse(fake));\n*/\nretry(parse(raw));\n</script>";
            let diff = format!(
                "+++ b/{path}\n@@ -4 +4,3 @@\n+retry(parse(fake));\n */\n+retry(parse(raw));"
            );
            let tasks =
                super::plan_with_source(&diff, &DirectCalls::new(), &[], |_| Some(source.into()));
            assert_eq!(tasks.len(), 2, "{path}: {tasks:?}");
            assert!(
                tasks.iter().all(|t| t.brief.contains(&format!("{path}:6"))),
                "{tasks:?}"
            );
        }
    }

    #[test]
    fn html_markup_does_not_enter_script_comments_or_template_expressions() {
        let mut mask = CodeMask::new("index.html");
        let markup = "<a href=https://example.com/path>src/*.js {{retry(parse(fake))}}</a>";
        assert_eq!(
            mask.line(markup).code,
            "<a href=https://example.com/path></a>"
        );
        assert!(mask
            .line("<!-- <script>retry(parse(fake))</script> -->")
            .code
            .is_empty());
        assert_eq!(
            mask.line("<script>const glob = /[/*]/; run();</script>")
                .code,
            "const glob = _; run();"
        );
        for hidden in [
            "<script>// hidden()</script>",
            "<script>/* hidden()</SCRIPT>",
            "<style>/* hidden()</style>",
        ] {
            let line = format!("{hidden} <script>real()</script>");
            let masked = mask.line(&line);
            assert_eq!(masked.code, "real()", "{line}");
            assert_eq!(masked.source_offset(0), line.find("real").unwrap());
        }
        assert!(mask.line("retry(parse(fake))").code.is_empty());
    }

    #[test]
    fn component_html_comments_hide_tags_and_expressions_until_the_closing_delimiter() {
        for (path, expr) in [
            ("App.svelte", "{retry(parse(raw))}"),
            ("App.vue", "{{ retry(parse(raw)) }}"),
        ] {
            let diff = format!(
                "+++ b/{path}\n@@ -1,2 +1,3 @@\n <template>\n+<!-- {expr} -->\n </template>"
            );
            assert!(plan(&diff).is_empty(), "{path}");
            let mut mask = CodeMask::new(path);
            let line = format!("<p><!-- {expr} --><Item /><!-- <script> -->{expr}</p>");
            let masked = mask.line(&line);
            assert_eq!(masked.code, format!("<p><Item />{expr}</p>"));
            let offset = masked.code.find("retry").unwrap();
            assert_eq!(masked.source_offset(offset), line.rfind("retry").unwrap());
            assert!(mask.line("<!--").code.is_empty());
            assert!(mask.line("<script>retry(parse(raw)); /*").code.is_empty());
            assert!(mask.line(&format!("* {expr}")).code.is_empty());
            let active = format!("<p>{expr}</p>");
            assert_eq!(mask.line(&format!("-->{active}")).code, active);
            assert_eq!(
                mask.line("<script>const marker = '<!--'; run();</script>")
                    .code,
                "const marker = _; run();"
            );

            let patch = format!("+++ b/{path}\n@@ -4 +4,2 @@\n+{expr}\n -->");
            let source = format!("<!--\n<code>\nexample\n{expr}\n-->");
            let tasks =
                super::plan_with_source(&patch, &DirectCalls::new(), &[], |_| Some(source.clone()));
            assert!(tasks.is_empty(), "{path}: {tasks:?}");
            let patch = format!("+++ b/{path}\n@@ -5 +5,2 @@\n -->\n+{active}");
            let tasks =
                super::plan_with_source(&patch, &DirectCalls::new(), &[], |_| Some(source.clone()));
            assert!(tasks.iter().any(|t| t.name == "recovery"), "{path}");

            // Removing both delimiters makes the expression in the gap live.
            let patch = format!("--- a/{path}\n+++ b/{path}\n@@ -1,2 +1 @@\n <p>\n-<!--\n@@ -4,2 +3 @@\n--->\n </p>");
            let tasks = super::plan_with_source(&patch, &DirectCalls::new(), &[], |_| {
                Some(format!("<p>\n{expr}\n</p>"))
            });
            assert!(
                tasks
                    .iter()
                    .any(|t| t.name == "boundaries" && t.brief.contains(&format!("{path}:2"))),
                "{tasks:?}"
            );
        }
    }

    #[test]
    fn component_child_text_never_schedules_executable_checks() {
        for (path, expr) in [
            ("App.svelte", "{retry(parse(raw))}"),
            ("App.vue", "{{retry(parse(raw))}}"),
        ] {
            let diff = format!("+++ b/{path}\n@@ -0,0 +1 @@\n+<code>// retry(parse(raw))</code>");
            assert!(plan(&diff).is_empty(), "{path}");
            let active = diff.replace("// retry(parse(raw))", expr);
            let checks = names(&active);
            assert!(checks.contains(&"recovery") && checks.contains(&"boundaries"));

            let mut mask = CodeMask::new(path);
            mask.line("<template><code>");
            assert!(mask.line("retry(parse(raw))").code.is_empty());
            let line = format!("</code> it's // <Checkout /> src/*.ts {expr} retry(fake)");
            let masked = mask.line(&line);
            assert_eq!(masked.clean, line);
            assert_eq!(masked.code, format!("</code><Checkout />{expr}"));
            let offset = masked.code.find("retry").unwrap();
            assert_eq!(masked.source_offset(offset), line.find("retry").unwrap());
            assert_eq!(mask.line("<script>run()</script>").code, "run()");
        }

        let mut mask = CodeMask::new("App.svelte");
        mask.line("<button");
        let attr = "onclick={() => retry(parse(raw))}>";
        let line = format!("{attr}retry(parse(fake))</button>");
        assert_eq!(mask.line(&line).code, format!("{attr}</button>"));
    }

    #[test]
    fn continued_svelte_templates_keep_interpolation_braces_in_script() {
        let mut mask = CodeMask::after_gap("Banner.svelte");
        mask.line("const s = `");
        // A malformed source fragment must not underflow the brace counter.
        mask.line("${/if}<script>}</script>");

        let mut mask = CodeMask::after_gap("Banner.svelte");
        mask.line("const s = `");
        let line = mask.line("${/if}/.test(value)} hidden()`; live();");
        assert_eq!(line.code, "{_.test(value)}; live();");
        assert!(mask.interpolations.is_empty());

        for (prefix, tail) in [
            ("const ok = `", "end`<limit && limit>0 && live();"),
            ("const ok = `", "end`<script && script>0 && live();"),
            (
                "const s = `${value",
                "<limit && limit>0 && live()} hidden()`;",
            ),
        ] {
            let mut mask = CodeMask::after_gap("Banner.svelte");
            mask.line(prefix);
            let line = mask.line(tail);
            assert!(
                line.code.contains("live()") && !line.code.contains("hidden"),
                "{tail}"
            );
            assert!(mask.interpolations.is_empty());
        }

        let mut mask = CodeMask::new("Banner.svelte");
        mask.line("<script>const s = `");
        mask.line("end`;</script>");
        assert_eq!(
            mask.line("{#if visible} hidden() {/if}").code,
            "{#if visible}"
        );
    }

    #[test]
    fn svelte_directive_regexes_keep_expressions_and_mask_rendered_text() {
        for intro in [
            "#if", ":else if", "#each", "#key", "#await", "@html", "@render",
        ] {
            let mut mask = CodeMask::new("View.svelte");
            mask.line(&format!("{{{intro} /[/*]/.test(path)}}"));
            assert!(
                mask.line("{retry(parse(raw))}")
                    .code
                    .contains("retry(parse(raw))"),
                "{intro}"
            );
            assert!(mask.line("Use retry(parse(fake))").code.is_empty());
        }
        let mut mask = CodeMask::new("View.svelte");
        let line = mask.line(r"{#if /https?:\/\//.test(url) && calculateCart()}");
        assert!(line.code.contains("calculateCart()"));
        assert!(mask.line("Use retry(parse(fake))").code.is_empty());
        mask.line("{/if}");
        assert!(mask.line("{key / 2 + total / 3}").code.contains("total"));
        mask.line("{#each");
        assert!(mask
            .line("/[/*]/.exec(url) as part}")
            .code
            .contains(".exec(url)"));
    }

    #[test]
    fn initial_svelte_directives_separate_expressions_from_text() {
        for directive in [
            "{#if visible}",
            "{#each items as item}",
            "{:else if visible}",
            "{/if}",
            "{@html content}",
            "{#snippet banner()}",
        ] {
            let mut mask = CodeMask::new("Banner.svelte");
            let line = format!("{directive} Use retry(parse(fake))");
            let expected = if directive == "{/if}" { "" } else { directive };
            assert_eq!(mask.line(&line).code, expected, "{directive}");
            assert!(mask.line("See src/*.ts").code.is_empty());
            assert_eq!(mask.line("<Checkout />").code, "<Checkout />");
            assert_eq!(mask.line("{retry(parse(raw))}").code, "{retry(parse(raw))}");
        }

        let patch = "+++ b/Banner.svelte\n@@ -1,2 +1,3 @@\n {#if visible}\n+  Use retry(parse(fake))\n {/if}";
        assert!(plan(patch).is_empty());
        let active = patch.replace("Use retry(parse(fake))", "{retry(parse(raw))}");
        let checks = names(&active);
        assert!(checks.contains(&"recovery") && checks.contains(&"boundaries"));

        let source = "{#if visible}\nSee src/*.ts\n{@render retry(parse(raw))}\n{/if}";
        let patch = "+++ b/Banner.svelte\n@@ -2,0 +3 @@\n+{@render retry(parse(raw))}";
        let tasks =
            super::plan_with_source(patch, &DirectCalls::new(), &[], |_| Some(source.into()));
        assert!(tasks.iter().any(|t| t.name == "recovery"));
        assert!(tasks.iter().any(|t| t.name == "boundaries"));

        let mut mask = CodeMask::new("Banner.svelte");
        mask.line("{#if enabled({");
        mask.line("  option: '}', // }");
        assert_eq!(mask.line("})} text()").code, "})}");
        assert_eq!(mask.line("{:else} text() {/if}").code, "{:else}");
        // Leading plain text before any tag must not open a JS block comment.
        let leading_text = "See src/*.js\n{retry(parse(raw))}\n";
        let leading_patch =
            "+++ b/Banner.svelte\n@@ -1 +1,2 @@\n See src/*.js\n+{retry(parse(raw))}";
        let tasks = super::plan_with_source(leading_patch, &DirectCalls::new(), &[], |_| {
            Some(leading_text.into())
        });
        assert!(tasks.iter().any(|t| t.name == "recovery"));
        assert!(tasks.iter().any(|t| t.name == "boundaries"));

        // A script hunk can contain JS blocks without its opening tag.
        for line in [
            "{/* note */}",
            "{// note",
            "{/path/.test(value);}",
            "class Banner {#value;}",
        ] {
            let mut mask = CodeMask::after_gap("Banner.svelte");
            mask.line(line);
            assert_eq!(mask.line("live();").code, "live();", "{line}");
        }
    }

    #[test]
    fn component_markup_expressions_apply_js_comment_and_literal_rules() {
        for (path, open, close) in [("App.svelte", "{", "}"), ("App.vue", "{{", "}}")] {
            let diff = format!(
                "+++ b/{path}\n@@ -0,0 +1 @@\n+<p>{open}amount /* retry(parse(raw)) */{close}</p>"
            );
            assert!(plan(&diff).is_empty(), "{path}");
            let active = diff.replace("amount /* retry(parse(raw)) */", "retry(parse(raw))");
            let checks = names(&active);
            assert!(checks.contains(&"recovery") && checks.contains(&"boundaries"));

            let mut mask = CodeMask::new(path);
            mask.line(&format!("<p>{open}render({{"));
            let field = mask.line("  amount, // } retry(parse(raw))");
            assert_eq!(field.code, "amount,");
            mask.line("  text: `} retry(parse(fake))");
            assert!(mask.line("assets/*.png").code.is_empty());
            mask.line("`, valid: /[}/*]/.test(value), /* }");
            assert!(mask.line("retry(parse(raw))").code.is_empty());
            let end = format!("*/ value: real() }}){close} https://docs/<span>src/*.ts</span></p>");
            let masked = mask.line(&end);
            assert_eq!(masked.clean, &end[3..]);
            assert_eq!(
                masked.code,
                format!("value: real() }}){close}<span></span></p>")
            );
            assert_eq!(mask.line("<p>src/*.ts</p>").code, "<p></p>");
            assert_eq!(mask.line("<script>run()</script>").code, "run()");
        }
        let text = "<p>{sample /* text */} https://docs/ src/*.ts</p>";
        let masked = code_only_for(text, "App.vue");
        assert_eq!(masked.clean, text);
        assert_eq!(masked.code, "<p></p>");
    }

    #[test]
    fn component_scripts_mask_js_literals_without_leaking_into_markup() {
        for path in ["App.vue", "App.svelte"] {
            let patch = format!("+++ b/{path}\n@@ -1,3 +1,4 @@\n <script setup lang=\"ts\">\n const pattern = /[/*]/;\n+return retry(parse(data));\n </script>");
            let checks = names(&patch);
            assert!(
                checks.contains(&"recovery") && checks.contains(&"boundaries"),
                "{path}"
            );

            let mut mask = CodeMask::new(path);
            mask.line("<template><span>unpaired `</span></template>");
            mask.line("<code>assets/*.png</code>");
            mask.line("<style>/* example");
            assert!(mask.line("hidden()").code.is_empty());
            mask.line("*/</style>");
            mask.line("<script lang='ts'>");
            assert_eq!(mask.line("/[/*]/.test(data);").code, "_.test(data);");
            mask.line("const paths = `");
            assert!(mask.line("assets/*.png").code.is_empty());
            mask.line("`;");
            let division = "return total / Number(count) / 100;";
            assert_eq!(mask.line(division).code, division);
            mask.line("/* example");
            assert!(mask.line("hidden()").code.is_empty());
            mask.line("*/");
            mask.line("</script>");
            let (markup, active) = if path.ends_with(".svelte") {
                (
                    "<p>{/if}{retry(parse(data))}</p>",
                    "<p>{retry(parse(data))}</p>",
                )
            } else {
                (
                    "<p>{{retry(parse(data))}}</p>",
                    "<p>{{retry(parse(data))}}</p>",
                )
            };
            let masked = mask.line(markup);
            assert_eq!(masked.clean, markup);
            assert_eq!(masked.code, active);
            mask.line("<script>const re = /[/*]/;</script>");
            assert!(mask.line("run()").code.is_empty());
            assert_eq!(mask.line("<script>run()</script>").code, "run()");

            let mut wrapped = CodeMask::new(path);
            wrapped.line("<script");
            wrapped.line("  setup");
            wrapped.line("  lang='ts'>");
            assert!(wrapped.line("// Checkout()").code.is_empty());
            assert!(wrapped.line("/* Checkout() */").code.is_empty());
            wrapped.line("const text = `");
            assert!(wrapped.line("retry(parse(data))").code.is_empty());
            wrapped.line("`;");
            assert_eq!(wrapped.line("Checkout()").code, "Checkout()");
            wrapped.line("</script");
            wrapped.line(">");
            assert_eq!(wrapped.line(markup).code, active);
            wrapped.line("<style");
            wrapped.line("  lang='scss'>");
            assert!(wrapped.line("/* Checkout() */").code.is_empty());
            wrapped.line("</style");
            wrapped.line(">");
            assert_eq!(wrapped.line(markup).code, active);

            // A clipped hunk can begin after the script tag.
            let mut partial = CodeMask::after_gap(path);
            partial.line("const small = a < b;");
            partial.line("const pattern = /[/*]/;");
            assert_eq!(partial.line("run()").code, "run()");
        }
    }

    #[test]
    fn js_statement_keywords_keep_regexes_distinct_from_property_division() {
        for prefix in [
            "} else\n",
            "if (enabled) run(); else ",
            "} else !",
            "do ",
            "if (enabled) do\n",
            "if (done) break\n",
            "if (skip) continue\n",
        ] {
            let mut mask = CodeMask::new("main.js");
            let source = format!("{prefix}/[/*]/.test(value);");
            let last = source.lines().map(|line| mask.line(line)).last().unwrap();
            assert!(last.code.ends_with("_.test(value);"), "{prefix}");
            assert_eq!(
                mask.line("return retry(parse(data));").code,
                "return retry(parse(data));"
            );
        }
        for name in ["else", "do", "break", "continue"] {
            let mut mask = CodeMask::new("main.js");
            let value = format!("options.{name}");
            let division = "/ Number(count) / 100;";
            let line = format!("{value} {division}");
            assert_eq!(mask.line(&line).code, line);
            mask.line(&value);
            assert_eq!(mask.line(division).code, division);
        }
    }

    #[test]
    fn js_regexes_do_not_hide_subsequent_calls() {
        for ext in ["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx"] {
            let path = format!("app.{ext}");
            let source = "const pattern = /[/*]/;\nworker('pause');\nworker('resume');";
            let calls = crate::syntax::parse(&path, source.as_bytes())
                .unwrap()
                .direct_calls();
            let patch = format!(
                "+++ b/{path}\n@@ -0,0 +1,3 @@\n+{}",
                source.replace('\n', "\n+")
            );
            let tasks = super::plan(&patch, &DirectCalls::from([(path.clone(), calls)]), &[]);
            assert!(tasks.iter().any(|task| task.name == "callable"), "{path}");

            let patch = format!("+++ b/{path}\n@@ -1 +1,2 @@\n const clean = raw.replace(/\\/*$/, '');\n+retry(parse(clean));");
            let checks = names(&patch);
            assert!(
                checks.contains(&"recovery") && checks.contains(&"boundaries"),
                "{path}"
            );
        }
    }

    #[test]
    fn tsx_aliases_keep_wrapped_function_types_out_of_markup() {
        for alias in [
            "type Handlers = Record<string, <T>(\n item: T,\n) => void>;",
            "type Handlers = Record<\n string,\n <T>(\n item: T,\n) => void>;",
            "type Fn =\n | null\n | <T>(\n item: T,\n) => void;",
            "export type Fn = Base\n & Other\n & <T>(\n item: T,\n) => void",
        ] {
            let mut mask = CodeMask::new("job.tsx");
            for line in alias.lines() {
                mask.line(line);
            }
            let statement = "const value = retry(parse(raw));";
            assert_eq!(mask.line(statement).code, statement, "{alias}");
            let view = mask.line("const view = <T>(hidden()){render()}</T>;");
            assert_eq!(view.code, "const view = <T>{render()}</T>;");
        }
    }

    #[test]
    fn tsx_generic_function_types_keep_following_commands_visible() {
        for declaration in [
            "type Mapper = <T>(value: T) => T;",
            "export type Mapper = <Item> (\n  value: Item\n) => Item;",
            "type Mapper =\n  <T>(fn: (x: T) => T) => T;",
            "declare const map: <T>(value: T) => T;",
            "declare const map: <T>(\n  value: T\n) => T;",
            "export declare let map: <T>\n  (value: T) => T;",
            "declare var map: <Item>(\n  fn: (x: Item) => Item\n) => Item;",
            "interface Mapper {\n  <T>(\n    value: T\n  ): T;\n}",
            "interface Factory {\n  new <T>(\n    value: T\n  ): Box<T>;\n}",
            "const id = <T extends\n  Record<string, unknown>\n>(value: T) => value;",
            "const id = <T extends\tobject>(value: T) => value;",
            "const id = <const T extends\n  object>(value: T) => value;",
            "const id = <const T,>(value: T) => value;",
            "const id = <const T = string>(value: T) => value;",
            "const id = <const T>(\n  value: T,\n) => value;",
            "interface Mapper {\n  <T>(value: T): T;\n}",
            "type Mapper = { <T>(fn: (value: T) => T): T };",
            "type Mapper<U> = <T>(\n  value: T,\n) => U;",
            "export type Mapper<U extends Map<string, Set<number>>> =\n  <T>(\n    value: T,\n  ) => U;",
            "interface Props {\n  renderCell: <T>(\n    value: T,\n  ) => ReactNode;\n}",
            "type Props<U> = {\n  renderCell?: <T>(\n    value: T,\n  ) => U;\n}",
            "interface Factory { new <T>(value: T): Box<T>; }",
            "interface Mapper {\n  map(): <T>(\n    value: T,\n  ) => T;\n}",
            "declare function map(): <T>(\n  value: T,\n) => T;",
            "declare function map<U>(): <T>(\n  value: T,\n) => U;",
            "const id = <const T>(value: T) => value;",
            "const id = <const T extends object>(value: T) => value;",
        ] {
            let source = format!("{declaration}\n  worker('pause');\n  worker('resume');");
            let calls = crate::syntax::parse("job.tsx", source.as_bytes())
                .unwrap()
                .direct_calls();
            let count = declaration.lines().count();
            let patch = format!(
                "+++ b/job.tsx\n@@ -1,{count} +1,{} @@\n {}\n+  worker('pause');\n+  worker('resume');",
                count + 2,
                declaration.replace('\n', "\n ")
            );
            let tasks = super::plan(&patch, &DirectCalls::from([("job.tsx".into(), calls)]), &[]);
            assert!(
                tasks.iter().any(|task| task.name == "callable"),
                "{declaration}"
            );
        }

        for declaration in [
            "declare function run(map: <T>(",
            "export function run<U>(n: U, map?: <T>(",
        ] {
            let patch = format!(
                "+++ b/job.tsx\n@@ -1,3 +1,4 @@\n {declaration}\n   value: T\n ) => T): void;\n+const result = retry(parse(raw));"
            );
            assert!(names(&patch).contains(&"recovery"), "{declaration}");
        }

        // Parenthesized display text and calls inside braces can coexist.
        let line = "const view = <T>(retry(parse(data))){render()}</T>;";
        let masked = code_only_for(line, "job.tsx");
        assert_eq!(masked.code, "const view = <T>{render()}</T>;");
        let object = "const options = {label: <T>(retry(fake)){render()}</T>};";
        assert_eq!(
            code_only_for(object, "job.tsx").code,
            "const options = {label: <T>{render()}</T>};"
        );
        let label = "const label = <T>(item): retry(fake){render()}</T>;";
        let masked = code_only_for(label, "job.tsx");
        assert_eq!(masked.code, "const label = <T>{render()}</T>;");
    }

    #[test]
    fn tsx_modified_methods_and_grouped_function_types_preserve_following_calls() {
        for declaration in [
            "class Factory {\n public map(): <T>(\n value: T\n) => T { return makeMapper(); }\n}",
            "class Factory { public map(): <T>(\n value: T\n) => T { return makeMapper(); } }",
            "class Factory {\n protected static get map(): <T>(\n value: T\n) => T { return makeMapper(); }\n}",
            "type Mapper = (<T>(\n value: T\n) => T) | null;",
            "type Mapper = null | (<T>(\n value: T\n) => T);",
            "declare const map: (<T>(\n value: T\n) => T) | null;",
            "declare let map: null | (<T>(\n value: T\n) => T);",
            "type Mapper =\n  | (<T>(\n value: T\n) => T)\n  | null;",
        ] {
            let mut mask = CodeMask::new("job.tsx");
            for line in declaration.lines() {
                mask.line(line);
            }
            let call = "const result = retry(parse(raw));";
            assert_eq!(mask.line(call).code, call, "{declaration}");
        }
    }

    #[test]
    fn wrapped_js_comparisons_do_not_open_jsx_tags() {
        for path in ["job.js", "job.mjs", "job.cjs", "job.jsx", "job.tsx"] {
            let mut mask = CodeMask::new(path);
            mask.line("const ok = total");
            mask.line("  /* upper bound */");
            mask.line("  <limit && count > 0;");
            assert_eq!(mask.line("Checkout();").code, "Checkout();", "{path}");
            mask.line("const view =");
            mask.line("  <div>");
            assert!(mask.line("Checkout();").code.is_empty(), "{path}");
            mask.line("  </div>;");
            assert_eq!(mask.line("Checkout();").code, "Checkout();", "{path}");
        }
    }

    #[test]
    fn tsx_wrapped_generic_arrows_keep_executable_lines_visible() {
        for parameter in [
            "T\nextends unknown",
            "T\n  extends// bound\n  unknown",
            "T  \n  ,",
            "T // default\n  = string",
            "T\n\n  /* argument */ extends object",
            "T/* type\n parameter */ ,",
            "const T\n  extends unknown",
        ] {
            let declaration = format!("const id = <{parameter}>(value: T) => value;");
            let count = declaration.lines().count();
            let patch = format!(
                "+++ b/job.tsx\n@@ -1,{count} +1,{} @@\n {}\n+const result = retry(parse(raw));",
                count + 1,
                declaration.replace('\n', "\n ")
            );
            let checks = names(&patch);
            assert!(
                checks.contains(&"recovery") && checks.contains(&"boundaries"),
                "{declaration}"
            );
        }
    }

    #[test]
    fn tsx_wrapped_component_names_keep_attributes_and_hide_display_text() {
        for attribute in [
            "",
            "enabled",
            "label = 'ok'",
            "extends = {base}",
            "extendsFoo",
        ] {
            let mut mask = CodeMask::new("view.tsx");
            mask.line("const view = <T  ");
            mask.line("  /* hidden > */");
            let line = mask.line(&format!(
                "  {attribute} onClick={{real()}}>retry(parse(raw))</T>;"
            ));
            assert!(line.code.contains("real()"), "{attribute}");
            assert!(!line.code.contains("retry"), "{attribute}");
            assert_eq!(mask.line("return Checkout();").code, "return Checkout();");
        }
    }

    #[test]
    fn tsx_wrapped_callbacks_in_arrow_parameters_preserve_subsequent_calls() {
        for declaration in [
            "const run = (map: <T>(",
            "const run = (\n  map: <T>(",
            "const run = (\n  x: number,\n  /* callback */ map: <T>(",
            "const run = (\n  x: number, map: <T>(",
            "const run = async (n = read(), map: <T>(",
            "const run = <U,>(n: U, map: <T>(",
        ] {
            let count = declaration.lines().count() + 2;
            let patch = format!(
                "+++ b/job.tsx\n@@ -1,{count} +1,{} @@\n {}\n   value: T\n ) => T) => map(1);\n+const result = retry(parse(raw));",
                count + 1,
                declaration.replace('\n', "\n ")
            );
            let checks = names(&patch);
            assert!(
                checks.contains(&"recovery") && checks.contains(&"boundaries"),
                "{declaration}"
            );
        }
    }

    #[test]
    fn tsx_split_ternary_keeps_jsx_text_out_of_type_positions() {
        for otherwise in [
            "fallback() : <code>src/*.ts</code>;",
            "probe({ id: 1 }) &&\n  fallback() : <code>src/*.ts</code>;",
            "fallback() :\n  <code>src/*.ts</code>;",
            "fallback() : {\n  hint: <code>src/*.ts</code>,\n};",
            "fallback() :\n  { hint: <code>src/*.ts</code> };",
        ] {
            let mut mask = CodeMask::new("job.tsx");
            mask.line("const view = ready ? // choose");
            mask.line("/* true branch */");
            mask.line("ok &&");
            for line in otherwise.lines() {
                mask.line(line);
            }
            let call = "return retry(parse(data));";
            assert_eq!(mask.line(call).code, call, "{otherwise}");
        }
        let mut mask = CodeMask::new("job.tsx");
        mask.line("const view = ready ?");
        let line = mask.line("fallback() : <p>Checkout(){render()}</p>;");
        assert_eq!(line.code, "fallback() : <p>{render()}</p>;");

        let patch = "+++ b/job.tsx\n@@ -2 +2,2 @@\n fallback() : <code>src/*.ts</code>;\n+return retry(parse(data));";
        let tasks = super::plan_with_source(patch, &DirectCalls::new(), &[], |_| {
            Some("const view = ready ?\nfallback() : <code>src/*.ts</code>;\nreturn retry(parse(data));".into())
        });
        assert!(tasks.iter().any(|task| task.name == "recovery"));
        assert!(tasks.iter().any(|task| task.name == "boundaries"));
    }

    #[test]
    fn tsx_method_return_types_survive_a_preceding_ternary() {
        let mut mask = CodeMask::new("job.tsx");
        for line in [
            "const label = ready ?",
            "  fallback() : null;",
            "class Factory {",
            "  map(): <T>(",
        ] {
            mask.line(line);
        }
        assert_eq!(mask.line("    item: T,").code, "item: T,");
        mask.line("  ) => T {");
        assert_eq!(
            mask.line("return makeMapper();").code,
            "return makeMapper();"
        );
    }

    #[test]
    fn tsx_type_context_does_not_leak_into_object_literals_or_ternaries() {
        for prefix in [
            "type = <T>(",
            "const options = {\n  label: <T>(",
            "const options = {label: <T>(",
            "const run = (view = <T>(",
            "const run = (view = ready ? item : <T>(",
            "const run = (opts = {id: 1, label: <T>(",
            "const view = render({id: 1, label: <T>(",
            "const view = render({\n  id: 1,\n  label: <T>(",
            "const run = (opts = {\n  id: 1, label: <T>(",
            "const label = ready ? make() : <T>(",
            "ready() ? make() : <T>(",
            "const label = <const title>(",
            "const label = <const title=\"ok\">(",
        ] {
            let mut mask = CodeMask::new("job.tsx");
            mask.line("interface Props { label: string }");
            for line in prefix.lines() {
                mask.line(line);
            }
            assert!(mask.line("retry(fake)").code.is_empty(), "{prefix}");
            let line = mask.line("){render()}</T>;");
            assert!(line.code.contains("render()"), "{prefix}");
        }
    }

    #[test]
    fn jsx_quoted_attributes_span_lines_and_end_at_the_matching_quote() {
        for path in ["view.jsx", "view.tsx"] {
            for (quote, other) in [('"', '\''), ('\'', '"')] {
                let open = format!("const view = <div title={quote}first");
                let close = format!("second{quote} />;");
                let active = "const run = () => retry(parse(raw));";
                let patch = format!("+++ b/{path}\n@@ -1,2 +1,3 @@\n {open}\n {close}\n+{active}");
                let checks = names(&patch);
                assert!(
                    checks.contains(&"recovery") && checks.contains(&"boundaries"),
                    "{patch}"
                );

                let example = format!("&quot; {other} /> {{retry(parse(raw))}} src/*.ts");
                let patch = format!("+++ b/{path}\n@@ -2 +2,2 @@\n+{example}\n {close}");
                let tasks = super::plan_with_source(&patch, &DirectCalls::new(), &[], |_| {
                    Some(format!("{open}\n{example}\n{close}"))
                });
                assert!(tasks.is_empty(), "{tasks:?}");

                let mut mask = CodeMask::new(path);
                mask.line(&open);
                assert!(mask.line(&example).code.is_empty());
                let line = format!("café\\{quote} onClick={{() => real()}} />;");
                let masked = mask.line(&line);
                assert_eq!(masked.code, "onClick={() => real()} />;");
                let offset = masked.code.find("real").unwrap();
                assert_eq!(masked.source_offset(offset), line.find("real").unwrap());
                assert_eq!(mask.line(active).code, active);
            }
            // A string inside a braced attribute still uses JS escapes.
            let line = r#"const v = <div title={"a\" retry(fake)"} />; run();"#;
            assert_eq!(
                code_only_for(line, path).code,
                "const v = <div title={_} />; run();"
            );
        }
        let typed = r#"const v = <Card<"a\" retry(fake)"> value={real()} />;"#;
        assert_eq!(
            code_only_for(typed, "view.tsx").code,
            "const v = <Card<_> value={real()} />;"
        );
    }

    #[test]
    fn jsx_open_tag_comments_cannot_change_markup_or_invoke_calls() {
        for path in ["view.jsx", "view.tsx"] {
            for comment in [
                "// onClick={() => retry(parse(data))}",
                "// old -> new",
                "/* onClick={() => retry(parse(data))} */",
                "/* old -> new */",
            ] {
                let mut mask = CodeMask::new(path);
                mask.line("const view = <Button");
                assert!(mask.line(comment).code.is_empty(), "{comment}");
                assert!(mask.line("onClick={() => real()}").code.contains("real()"));
                mask.line("/>;");
                assert_eq!(mask.line("return Checkout();").code, "return Checkout();");
            }
            let mut mask = CodeMask::new(path);
            mask.line("const view = <Button/* old ->");
            assert!(mask.line("onClick={() => hidden()}").code.is_empty());
            let resumed = mask.line("*/ title='// ok' onClick={() => real()} />;");
            assert!(resumed.code.contains("real()"));
            assert_eq!(mask.line("return Checkout();").code, "return Checkout();");
        }
    }

    #[test]
    fn tsx_component_type_arguments_do_not_close_the_tag() {
        for tag in [
            "<Select<Option> value={current()} />",
            "<Select<Map<K, List<V>>> value={current()} />",
            "<Select<() => Option> value={current()} />",
            "<Select<\n  Option\n> value={current()} />",
        ] {
            for nested in [true, false] {
                let mut mask = CodeMask::new("view.tsx");
                mask.line(if nested {
                    "const view = <div>"
                } else {
                    "const view = ("
                });
                let mut visible = false;
                for line in tag.lines() {
                    visible |= mask.line(line).code.contains("current()");
                }
                assert!(visible, "{tag}");
                mask.line(if nested { "</div>;" } else { ");" });
                assert_eq!(
                    mask.line("return Checkout();").code,
                    "return Checkout();",
                    "{tag}"
                );
            }
        }
    }

    #[test]
    fn jsx_display_text_is_not_executable() {
        for text in [
            "\"retry(parse(data))\"",
            "retry(parse(data))",
            "'retry(parse(data))'",
        ] {
            let line = format!("const help = <code>{text}</code>;");
            let patch = format!("+++ b/app.tsx\n@@ -0,0 +1 @@\n+{line}");
            assert!(plan(&patch).is_empty(), "{text}");
            let masked = code_only_for(&line, "app.jsx");
            assert_eq!(masked.code, "const help = <code></code>;");
            assert_eq!(masked.clean, line);
        }

        let mut mask = CodeMask::new("app.tsx");
        mask.line("return <div>");
        assert!(mask.line("Checkout()").code.is_empty());
        let source = "<b>café Checkout()</b>{Checkout()}<br/></div>;";
        let masked = mask.line(source);
        assert_eq!(masked.code, "<b></b>{Checkout()}<br/></div>;");
        let call = masked.code.find("Checkout").unwrap();
        assert_eq!(
            masked.source_offset(call),
            source.rfind("Checkout").unwrap()
        );
    }

    #[test]
    fn js_left_shifts_do_not_open_jsx_tags() {
        let shift = "const scaled = value<<bits>>1;";
        let source = format!("{shift}\nworker('pause');\nworker('resume');");
        let calls = crate::syntax::parse("app.js", source.as_bytes())
            .unwrap()
            .direct_calls();
        let patch =
            format!("+++ b/app.js\n@@ -1 +1,3 @@\n {shift}\n+worker('pause');\n+worker('resume');");
        let tasks = super::plan_with_source(
            &patch,
            &DirectCalls::from([("app.js".into(), calls)]),
            &[],
            |_| Some(source.clone()),
        );
        assert!(tasks.iter().any(|task| task.name == "callable"));
        for path in ["app.js", "app.jsx", "app.tsx"] {
            let mut mask = CodeMask::new(path);
            assert_eq!(mask.line(shift).code, shift);
            assert_eq!(mask.line("next();").code, "next();");
            let node = "const view = <p>{value<<bits>>1}hidden()</p>;";
            assert_eq!(
                mask.line(node).code,
                "const view = <p>{value<<bits>>1}</p>;"
            );
            let rhs = "const n = value << <Bit>hidden()</Bit>;";
            assert_eq!(mask.line(rhs).code, "const n = value << <Bit></Bit>;");
        }
    }

    #[test]
    fn js_quoted_strings_only_continue_after_unescaped_backslashes() {
        let patch = "+++ b/app.js\n@@ -1,2 +1,3 @@\n const help = \"Include \\\n assets/*.png\";\n+const result = retry(parse(raw));";
        let checks = names(patch);
        assert!(checks.contains(&"recovery") && checks.contains(&"boundaries"));
        for quote in ['\'', '"'] {
            let mut mask = CodeMask::new("app.ts");
            mask.line(&format!("const help = {quote}include \\"));
            assert!(mask
                .line(&format!("\\{quote}retry(fake)\\"))
                .code
                .is_empty());
            let prefix = format!("assets/*.png{quote}");
            let line = mask.line(&format!("{prefix}; run();"));
            assert_eq!(line.code, "; run();");
            assert_eq!(line.column, prefix.len());
            assert_eq!(mask.line("next()").code, "next()");

            mask.line(&format!("const note = {quote}example\\"));
            let source = format!("// text{quote}; Checkout();");
            let line = mask.line(&source);
            assert_eq!(line.code, "; Checkout();");
            assert_eq!(line.source_offset(2), source.find("Checkout").unwrap());

            // An unclosed quote in a partial hunk must not consume more lines.
            for tail in ["", "\\\\", "\\ "] {
                mask.line(&format!("const broken = {quote}text{tail}"));
                assert_eq!(mask.line("visible()").code, "visible()", "{tail}");
            }
        }
    }

    #[test]
    fn jsx_text_cannot_open_comments_but_expressions_can() {
        let patch = "+++ b/app.tsx\n@@ -1 +1,2 @@\n const hint = <code>src/*.ts</code>;\n+const result = retry(parse(data));";
        let checks = names(patch);
        assert!(checks.contains(&"recovery") && checks.contains(&"boundaries"));
        let mut mask = CodeMask::new("app.jsx");
        mask.line("return <section>");
        mask.line("<code>src/*.ts</code>");
        let line = mask.line("<span>https://site/{retry(data)}</span>");
        assert!(line.code.contains("retry(data)"));
        mask.line("{/* example");
        assert!(mask.line("hidden()").code.is_empty());
        let line = mask.line("*/ render(data)}</section>;");
        assert!(line.code.contains("render(data)"));
        assert_eq!(mask.line("run();").code, "run();");

        for (path, line) in [
            ("app.ts", "const r = <RegExp>/[/*]/;"),
            ("app.tsx", "const f = <T,>(x: T) => /[/*]/.test(x);"),
            (
                "app.tsx",
                "const f = <T extends {}>(x: T) => /[/*]/.test(x);",
            ),
            ("app.tsx", "const r = a<b && count > /[/*]/.test(x);"),
        ] {
            let mut mask = CodeMask::new(path);
            assert!(!mask.line(line).code.contains("[/*]"), "{line}");
            mask.line("/* real comment");
            assert!(mask.line("hidden()").code.is_empty(), "{line}");
            assert_eq!(mask.line("*/ run();").code, "run();", "{line}");
        }
    }

    #[test]
    fn jsx_text_slashes_keep_commands_visible_without_unmasking_regexes() {
        let button = "return <button onClick={() => toggle()}>/{retry(parse(data))}</button>";
        let checks = names(&format!("+++ b/app.tsx\n@@ -0,0 +1 @@\n+{button}"));
        assert!(checks.contains(&"recovery") && checks.contains(&"boundaries"));
        let mut multiline = CodeMask::new("app.tsx");
        multiline.line("return <Button");
        multiline.line(" onClick={() => { if (value > 0) toggle(); }}");
        let line = multiline.line(">/{retry(parse(data))}</Button>");
        assert!(line.code.contains("retry(parse(data))"));
        let source = "return <code>/{run(['parcel', 'pack'])}</code>;";
        let line = code_only_for(source, "app.js");
        assert!(line.starts_literal(source.find("'parcel'").unwrap()));
        let mut mask = CodeMask::new("app.tsx");
        mask.line("return <code>");
        assert!(mask.line(" /{retry(x)}</code>").code.contains("retry(x)"));
        for prefix in ["a >", "a<b && count >", "const node = <X/>; a >", "x =>"] {
            let mut mask = CodeMask::new("app.tsx");
            let test = mask.line(&format!("{prefix} /[/*]/.test(value)"));
            assert_eq!(test.code, format!("{prefix} _.test(value)"));
            assert_eq!(mask.line("retry()").code, "retry()");
        }
    }

    #[test]
    fn jsx_closing_tags_preserve_expressions_between_them() {
        for line in [
            "return <div><span>Hi</span>{retry(parse(data))}</div>",
            "return <><UI.Label>Hi</UI.Label>{retry(parse(data))}</>",
            "return <><></>{retry(parse(data))}</>",
            "return <code>/{retry(parse(data))}</code>;",
            "return <span>{a}</span> / <span>{retry(parse(data))}</span>;",
            "return <> / {retry(parse(data))}</>;",
            "return <UI.Label active>/{retry(parse(data))}</UI.Label>;",
        ] {
            let checks = names(&format!("+++ b/app.tsx\n@@ -0,0 +1 @@\n+{line}"));
            assert!(
                checks.contains(&"recovery") && checks.contains(&"boundaries"),
                "{line}"
            );
            let masked = code_only_for(line, "app.jsx");
            assert_eq!(masked.clean, line);
            assert!(masked.code.contains("{retry(parse(data))}"));
        }
        assert_eq!(
            code_only_for("value</retry(parse)/.test(input)", "app.tsx").code,
            "value<_.test(input)"
        );
    }

    #[test]
    fn multiline_templates_keep_globs_out_of_comment_state() {
        let context = "const patterns = `\nsrc/*.ts\n`;";
        let added = "worker('pause');\nworker('resume');";
        let source = format!("{context}\n{added}");
        let patch = format!(
            "+++ b/app.ts\n@@ -1,3 +1,5 @@\n {}\n+{}",
            context.replace('\n', "\n "),
            added.replace('\n', "\n+")
        );
        let calls = crate::syntax::parse("app.ts", source.as_bytes())
            .unwrap()
            .direct_calls();
        let tasks = super::plan(&patch, &DirectCalls::from([("app.ts".into(), calls)]), &[]);
        assert!(tasks.iter().any(|task| task.name == "callable"));

        let mut mask = CodeMask::new("main.js");
        mask.line("const text = `");
        assert!(mask.line(r"* \` retry(fake()) /*").code.is_empty());
        let prefix = "café */` ";
        let line = mask.line(&format!("{prefix}&& retry(parse(data))"));
        assert_eq!(line.column, prefix.len());
        assert_eq!(line.code, "&& retry(parse(data))");

        let tail = "+++ b/main.ts\n@@ -7 +7,2 @@\n `;\n+retry(parse(data))";
        assert!(names(tail).contains(&"recovery"));
    }

    #[test]
    fn template_terminator_recovery_requires_a_missing_prefix() {
        let patch = "+++ b/app.ts\n@@ -2,2 +2,3 @@\n `;\n+retry(parse(data));\n `;";
        let source = "const example =\n`;\nretry(parse(data));\n`;";
        let tasks =
            super::plan_with_source(patch, &DirectCalls::new(), &[], |_| Some(source.into()));
        assert!(tasks.is_empty(), "{tasks:?}");
        let complete =
            "+++ b/app.ts\n@@ -1,3 +1,4 @@\n const example =\n `;\n+retry(parse(data));\n `;";
        assert!(plan(complete).is_empty());

        // A missing opener can explain the first terminator only.
        let partial =
            "+++ b/app.ts\n@@ -7,4 +7,5 @@\n `;\n const example =\n `;\n+retry(parse(data));\n `;";
        assert!(plan(partial).is_empty());
    }

    #[test]
    fn renames_with_equivalent_state_do_not_spend_prefix_reads() {
        for (old, new) in [("js", "ts"), ("jsx", "tsx"), ("ts", "tsx"), ("mjs", "mts")] {
            let patch = format!(
                "--- a/view.{old}\n+++ b/view.{new}\n@@ -1 +1 @@\n-const i = 1;\n+const i = 2;"
            );
            super::plan_with_source(&patch, &DirectCalls::new(), &[], |_| {
                panic!("unexpected read: {old} -> {new}")
            });
        }
    }

    #[test]
    fn recovering_at_unchanged_calls_does_not_turn_them_into_edits() {
        let prefix = format!("const text = `{}\ncontinued\n", "x".repeat(128 * 1024));
        let source = format!("{prefix}end`;\n// new\nworker('pause');\nworker('resume');");
        let calls = crate::syntax::parse("app.ts", source.as_bytes())
            .unwrap()
            .direct_calls();
        let calls = DirectCalls::from([("app.ts".into(), calls)]);
        let patch = "--- a/app.ts\n+++ b/app.ts\n@@ -3,4 +3,4 @@\n end`;\n-// old\n+// new\n worker('pause');\n worker('resume');";
        let tasks =
            super::plan_with_source(patch, &calls, &[], |_| Some(prefix[..128 * 1024].into()));
        assert!(tasks.is_empty(), "{tasks:?}");
    }

    #[test]
    fn added_call_recovers_shared_state_before_context_and_deletions() {
        let source = "const text = `example\nend`;\nlog('ok');\nretry(parse(data));\ndone();";
        let calls = crate::syntax::parse("app.ts", source.as_bytes())
            .unwrap()
            .direct_calls();
        let calls = DirectCalls::from([("app.ts".into(), calls)]);
        let patch = "--- a/app.ts\n+++ b/app.ts\n@@ -2,4 +2,4 @@\n end`;\n+log('ok');\n retry(parse(data));\n-fsync(fd);\n done();";
        for patch in [patch.to_owned(), patch.replace("a/app.ts", "a/app.js")] {
            let tasks = super::plan(&patch, &calls, &[]);
            assert!(
                tasks.iter().any(|task| task.name == "durability"),
                "{tasks:?}"
            );
            assert!(
                !tasks.iter().any(|task| task.name == "boundaries"),
                "{tasks:?}"
            );
        }

        // A new call's opening comment only applies on the new side.
        let source = "const text = `example\nend`;\nlog('ok'); /*\nfsync(fd);\n*/\ndone();";
        let calls = crate::syntax::parse("app.ts", source.as_bytes())
            .unwrap()
            .direct_calls();
        let calls = DirectCalls::from([("app.ts".into(), calls)]);
        let patch = "--- a/app.ts\n+++ b/app.ts\n@@ -2,3 +2,5 @@\n end`;\n+log('ok'); /*\n fsync(fd);\n+*/\n done();";
        let tasks = super::plan(patch, &calls, &[]);
        assert!(
            tasks.iter().any(|task| task.name == "durability"),
            "{tasks:?}"
        );
    }

    #[test]
    fn indexed_calls_recover_after_a_template_opened_outside_the_hunk() {
        for end in ["`", "end`", "` // tail"] {
            let source = format!("const text = `example\n{end}\n  /* café */ worker('pause')\n  worker('resume')\nretry(1)");
            let calls = crate::syntax::parse("app.ts", source.as_bytes())
                .unwrap()
                .direct_calls();
            let patch = format!("+++ b/app.ts\n@@ -2 +2,4 @@\n {end}\n+  /* café */ worker('pause')\n+  worker('resume')\n+retry(1)");
            let tasks = super::plan(&patch, &DirectCalls::from([("app.ts".into(), calls)]), &[]);
            assert!(tasks.iter().any(|task| task.name == "callable"), "{end}");
            assert!(tasks.iter().any(|task| task.name == "recovery"), "{end}");
        }

        // Calls in an interpolation do not validate an earlier literal example.
        let source = "const text =\n`\nretry(1) ${render()}\nparse(value)\n`";
        let calls = crate::syntax::parse("app.ts", source.as_bytes())
            .unwrap()
            .direct_calls();
        let patch = "+++ b/app.ts\n@@ -2,2 +2,4 @@\n `\n+retry(1) ${render()}\n+parse(value)\n `";
        assert!(super::plan(patch, &DirectCalls::from([("app.ts".into(), calls)]), &[]).is_empty());
    }

    #[test]
    fn c_family_spliced_comments_do_not_hide_later_deletions() {
        let source = "// Build with \\\ng++ src/*.cpp -o app\nvoid save(int fd) {\n}";
        let patch = "--- a/app.cpp\n+++ b/app.cpp\n@@ -3,3 +3,2 @@\n void save(int fd) {\n-  fsync(fd);\n }";
        let tasks =
            super::plan_with_source(patch, &DirectCalls::new(), &[], |_| Some(source.into()));
        assert!(tasks.iter().any(|t| t.name == "durability"), "{tasks:?}");

        // A newly spliced comment also changes what is executable after a hunk.
        let source = "// disabled \\\nfsync(fd);\nretry(parse(raw));";
        let patch = "--- a/app.c\n+++ b/app.c\n@@ -1 +1 @@\n-// disabled\n+// disabled \\";
        let tasks =
            super::plan_with_source(patch, &DirectCalls::new(), &[], |_| Some(source.into()));
        assert!(tasks.iter().any(|t| t.name == "durability"), "{tasks:?}");
        assert!(
            !tasks.iter().any(|t| t.brief.contains("app.c:3")),
            "{tasks:?}"
        );
    }

    #[test]
    fn c_family_spliced_comments_end_at_the_first_unspliced_newline() {
        for path in ["a.c", "a.h", "a.cpp", "a.hpp", "a.m", "a.mm"] {
            let mut mask = CodeMask::new(path);
            assert_eq!(mask.line(r"save(); // note \\").code, "save();", "{path}");
            assert!(mask.line(r"retry(fake); \").clean.is_empty(), "{path}");
            assert!(mask.line("*/ fsync(fd); /*").clean.is_empty(), "{path}");
            assert_eq!(mask.line("next();").code, "next();", "{path}");
        }
        for path in ["a.ts", "a.cs", "a.rs", "a.java"] {
            let mut mask = CodeMask::new(path);
            mask.line(r"// note \");
            assert_eq!(mask.line("next();").code, "next();", "{path}");
        }
    }

    #[test]
    fn c_family_line_splices_precede_string_escape_handling() {
        for path in ["view.cpp", "view.c", "view.h", "view.hpp"] {
            let patch = format!("+++ b/{path}\n@@ -1,2 +1,3 @@\n const char *glob = \"assets\\\n /*.png\";\n+retry(parse(raw));");
            let checks = names(&patch);
            assert!(
                checks.contains(&"recovery") && checks.contains(&"boundaries"),
                "{path}"
            );

            let mut mask = CodeMask::new(path);
            // Two final backslashes leave one escape after splicing.
            mask.line(r#"const char *s = "path\\"#);
            assert!(mask.line(r#""retry(fake) /* \"#).code.is_empty());
            let source = r#"// café"; run();"#;
            let masked = mask.line(source);
            assert_eq!(masked.code, "; run();");
            assert_eq!(masked.source_offset(2), source.find("run").unwrap());
            mask.line("char slash = '\\");
            assert_eq!(mask.line("/'; real();").code, "; real();");
            mask.line("const char *partial = \"unclosed");
            assert_eq!(mask.line("next();").code, "next();");
        }
    }

    #[test]
    fn cpp_macro_suffixes_do_not_disable_line_splicing() {
        for prefix in ["BASE_DIR", "RANGE_R", "PRIuPTR"] {
            let mut mask = CodeMask::new("main.cpp");
            mask.line(&format!(r#"auto glob = {prefix}"assets\"#));
            assert_eq!(mask.line(r#"/*.png"; run();"#).code, "; run();");
            assert_eq!(mask.line("next();").code, "next();");
        }
    }

    #[test]
    fn cpp_raw_strings_close_only_at_the_matching_delimiter() {
        let patch = r#"+++ b/main.cpp
@@ -1,3 +1,4 @@
 auto paths = R"globs(
 src/*.cpp
 )globs";
+return retry(parse(data));"#;
        let checks = names(patch);
        assert!(checks.contains(&"recovery") && checks.contains(&"boundaries"));
        for prefix in ["R", "u8R", "uR", "UR", "LR"] {
            let mut mask = CodeMask::new("lib.hpp");
            mask.line(&format!(r#"auto paths = {prefix}"data("#));
            assert!(mask.line(r#")dat" retry(1); /*"#).code.is_empty());
            assert_eq!(mask.line(r#"))data"; run();"#).code, "; run();");
            assert_eq!(mask.line(r#"R"(x)"; next();"#).code, "R_; next();");
            assert_eq!(mask.line(r#"R"(\")"; next();"#).code, "R_; next();");
            mask.line(&format!(r#"auto note = {prefix}"("#));
            assert!(mask.line(r#"/* note"#).code.is_empty());
            assert_eq!(
                mask.line(r#"// icons)"; Checkout();"#).code,
                "; Checkout();"
            );
            assert_eq!(mask.line("after();").code, "after();");
            assert!(mask
                .line(r#"labelR"(abc"; next();"#)
                .code
                .contains("next()"));
        }
    }

    #[test]
    fn go_raw_strings_mask_globs_without_escapes_or_interpolation() {
        let patch = "+++ b/main.go\n@@ -1,3 +1,4 @@\n const paths = `\n assets/*.json\n `\n+retry(parse(data))";
        let checks = names(patch);
        assert!(checks.contains(&"recovery") && checks.contains(&"boundaries"));

        let mut mask = CodeMask::new("main.go");
        mask.line("const label = `");
        assert!(mask.line("* ${retry(1)} /*").code.is_empty());
        let line = mask.line(r"foo\`; run()");
        assert_eq!(line.code, "; run()");
        assert_eq!(mask.line("next()").code, "next()");
    }

    #[test]
    fn multiline_literals_hide_examples_and_keep_later_calls_visible() {
        for (path, open, close) in [
            ("app.dart", "const assets = '''", "'''"),
            ("app.dart", "const assets = r\"\"\"", "\"\"\""),
            ("lib.rs", "const GLOBS: &str = \"", "\""),
            ("lib.rs", "let assets = b\"", "\""),
            ("lib.rs", "let assets = c\"", "\""),
            ("lib.rs", "let assets = r\"", "\""),
            ("lib.rs", "let assets = r##\"", "\"##"),
            ("lib.rs", "let assets = br#\"", "\"#"),
            ("lib.rs", "let assets = cr#\"", "\"#"),
        ] {
            let mut mask = CodeMask::new(path);
            mask.line(open);
            assert!(mask.line("* retry(parse(fake))").code.is_empty(), "{open}");
            assert!(mask.line("assets/*.png").code.is_empty(), "{open}");
            mask.line(&format!("{close};"));
            let line = mask.line("parcel('pack');");
            assert_eq!(line.clean, "parcel('pack');", "{open}");
            assert_eq!(line.code, "parcel(_);", "{open}");

            let patch = format!("+++ b/{path}\n@@ -1,3 +1,4 @@\n {open}\n assets/*.png\n {close};\n+retry(parse(value));");
            let tasks = names(&patch);
            assert!(
                tasks.contains(&"recovery") && tasks.contains(&"boundaries"),
                "{open}"
            );
        }
    }

    #[test]
    fn csharp_raw_strings_match_the_opening_quote_count() {
        for width in [3, 4, 7] {
            let delimiter = "\"".repeat(width);
            let open = format!("var patterns = {delimiter}");
            let patch = format!("+++ b/App.cs\n@@ -1,3 +1,4 @@\n {open}\n assets/*.png\n {delimiter};\n+return Retry(Parse(data));");
            let checks = names(&patch);
            assert!(checks.contains(&"recovery") && checks.contains(&"boundaries"));

            let mut mask = CodeMask::new("App.cs");
            mask.line(&open);
            let partial = format!("{} Fake() /*", "\"".repeat(width - 1));
            assert!(mask.line(&partial).code.is_empty());
            let source = format!("{delimiter}; Run();");
            let line = mask.line(&source);
            assert_eq!(line.code, "; Run();");
            assert_eq!(line.source_offset(2), source.find("Run").unwrap());
        }
    }

    #[test]
    fn csharp_raw_interpolation_uses_the_dollar_count() {
        let mut mask = CodeMask::new("App.cs");
        mask.line("var text = $$\"\"\"");
        let expr = mask.line("{Fake()} {{Checkout()}} assets/*.png");
        assert_eq!(expr.code, "{{Checkout()}}");
        assert_eq!(mask.line("\"\"\"; Run();").code, "; Run();");
        assert_eq!(
            mask.line("var s = \"\"\"/*\"\"\"; Next();").code,
            "var s = _; Next();"
        );
    }

    #[test]
    fn csharp_verbatim_strings_keep_doubled_quotes_and_globs_opaque() {
        let patch = "+++ b/App.cs\n@@ -1,3 +1,4 @@\n var patterns = @\"\n assets/*.png\n \";\n+return Retry(Parse(data));";
        let checks = names(patch);
        assert!(checks.contains(&"recovery") && checks.contains(&"boundaries"));

        let mut mask = CodeMask::new("App.cs");
        mask.line("var help = @\"");
        assert!(mask
            .line(r#"""Retry(fake)"" {Hidden()} /*"#)
            .code
            .is_empty());
        let source = r#"// café\"; Checkout();"#;
        let line = mask.line(source);
        assert_eq!(line.code, "; Checkout();");
        assert_eq!(line.source_offset(2), source.find("Checkout").unwrap());
        assert_eq!(mask.line("Next();").code, "Next();");
        let line = mask.line(r#"var s = @"a""b"""; Run(); /* comment"#);
        assert_eq!(line.code, "var s = @_; Run();");
        assert!(mask.line("Hidden();").code.is_empty());
        assert_eq!(mask.line("*/ Done();").code, "Done();");
    }

    #[test]
    fn csharp_verbatim_interpolation_keeps_only_real_expressions() {
        for prefix in ["$@", "@$"] {
            let mut mask = CodeMask::new("App.cs");
            mask.line(&format!("var message = {prefix}\""));
            let source = r#"{{Fake()}} ""label"" {Retry(Parse(data))} assets/*.png"#;
            let line = mask.line(source);
            assert_eq!(line.code, "{Retry(Parse(data))}");
            assert_eq!(line.source_offset(1), source.find("Retry").unwrap());
            assert_eq!(mask.line("\"; Run();").code, "; Run();");
        }
    }

    #[test]
    fn ordinary_interpolations_keep_nested_quotes_out_of_comment_state() {
        for (path, source) in [
            (
                "Main.kt",
                r#"val description = "Files: ${listOf("src/*.kt")}""#,
            ),
            ("Main.scala", r#"val text = s"${listOf("src/*.scala")}""#),
            ("app.dart", r#"var text = "${listOf("src/*.dart")}";"#),
            ("app.dart", r#"var text = '${listOf('src/*.dart')}';"#),
            ("Main.swift", r#"let text = "\(listOf("src/*.swift"))""#),
            (
                "Main.swift",
                r##"let text = #"\#(listOf("src/*.swift"))"#"##,
            ),
            ("App.cs", r#"var text = $"{listOf("src/*.cs")}";"#),
        ] {
            let patch = format!("+++ b/{path}\n@@ -1 +1,2 @@\n {source}\n+retry(parse(raw));");
            let checks = names(&patch);
            assert!(
                checks.contains(&"recovery") && checks.contains(&"boundaries"),
                "{source}"
            );

            let mut mask = CodeMask::new(path);
            let line = format!("/* café */ {source}; next();");
            let masked = mask.line(&line);
            assert!(
                masked.code.contains("listOf(_)"),
                "{source}: {}",
                masked.code
            );
            assert!(!masked.code.contains("src"));
            for token in ["listOf", "next"] {
                let offset = masked.code.find(token).unwrap();
                assert_eq!(masked.source_offset(offset), line.find(token).unwrap());
            }
            assert_eq!(mask.line("run();").code, "run();");
        }
    }

    #[test]
    fn ordinary_interpolations_respect_escapes_and_line_boundaries() {
        for (path, source) in [
            ("Main.kt", r#"val text = "\${fake()} ${real()}""#),
            (
                "app.dart",
                r#"var text = r"${fake()}"; print("${real()}");"#,
            ),
            ("Main.scala", r#"val text = s"$${fake()} ${real()}""#),
            ("App.cs", r#"var text = $"{{fake()}} {real()}";"#),
            ("Main.swift", r#"let text = "\\(fake()) \(real())""#),
        ] {
            let line = code_only_for(source, path);
            assert!(!line.code.contains("fake"), "{source}");
            assert!(line.code.contains("real()"), "{source}");
            for end in ["", "\\"] {
                let mut mask = CodeMask::new(path);
                mask.line(&format!(
                    "{}open{end}",
                    &source[..=source.find('"').unwrap()]
                ));
                assert_eq!(mask.line("next();").code, "next();", "{path}");
            }
        }
        let mut mask = CodeMask::new("Main.kt");
        mask.line(r#"val text = "${outer("#);
        assert!(mask
            .line(r#""src/*.kt", /* } */ real()"#)
            .code
            .contains("real()"));
        assert_eq!(mask.line(r#")} hidden()"; next()"#).code, ")}; next()");
        let source = r#"val text = "${outer("${inner("/*.kt")}")} hidden()"; next()"#;
        let line = mask.line(source);
        assert!(line.code.contains("inner(_)") && line.code.contains("next()"));
        assert!(!line.code.contains("hidden"));
        let patch = "+++ b/Main.kt\n@@ -2 +2,2 @@\n doWork()\n+retry(parse(raw))";
        let tasks = super::plan_with_source(patch, &DirectCalls::new(), &[], |_| {
            Some(format!("{source}\ndoWork()\nretry(parse(raw))"))
        });
        assert!(tasks.iter().any(|t| t.name == "recovery"));
    }

    #[test]
    fn multiline_text_blocks_keep_globs_opaque() {
        for (path, open) in [
            ("Main.java", "String assets = \"\"\""),
            ("Main.kt", "val assets = \"\"\""),
            ("Main.swift", "let assets = \"\"\""),
            ("Main.scala", "val assets = \"\"\""),
        ] {
            let mut mask = CodeMask::new(path);
            mask.line(open);
            assert!(mask.line("assets/*.png").code.is_empty(), "{path}");
            assert!(mask.line("retry(parse(fake))").code.is_empty(), "{path}");
            mask.line("\"\"\";");
            assert_eq!(mask.line("run();").code, "run();", "{path}");
            let patch = format!("+++ b/{path}\n@@ -1,3 +1,4 @@\n {open}\n assets/*.png\n \"\"\";\n+return retry(parse(data));");
            let checks = names(&patch);
            assert!(
                checks.contains(&"recovery") && checks.contains(&"boundaries"),
                "{path}"
            );
        }
    }

    #[test]
    fn ordinary_quotes_before_long_whitespace_leave_following_code_visible() {
        let line = format!("{}{}", "\"\" ,".repeat(4000), " ".repeat(20000));
        for path in ["Main.java", "Main.swift"] {
            let mut mask = CodeMask::new(path);
            mask.line(&line);
            assert!(mask.line("run();").code.contains("run()"));
            mask.line("\"\"\"   \t");
            assert!(mask.line("hidden()").code.is_empty());
        }
    }

    #[test]
    fn java_and_kotlin_triple_quotes_have_distinct_escape_rules() {
        let mut java = CodeMask::new("Main.java");
        java.line("String text = \"\"\"");
        assert!(java.line("\\\"\"\" ${retry(fake)}").code.is_empty());
        assert_eq!(java.line("\\\\\"\"\"; run();").code, "; run();");

        let mut kotlin = CodeMask::new("main.kts");
        kotlin.line("val text = \"\"\"");
        let expr = kotlin.line("\\${retry(real)} hidden()");
        assert!(expr.code.contains("retry(real)"));
        assert!(!expr.code.contains("hidden"));
        assert_eq!(kotlin.line("\\\"\"\"; run();").code, "; run();");
        kotlin.line("val quoted = \"\"\"");
        assert_eq!(kotlin.line("\"word\"\"\"\"; run();").code, "; run();");
    }

    #[test]
    fn swift_multiline_literals_use_matching_hashes_for_escapes_and_closers() {
        let mut mask = CodeMask::new("Main.swift");
        for hashes in ["", "#", "##"] {
            mask.line(&format!("let text = {hashes}\"\"\""));
            assert!(mask.line(&format!("\\{hashes}\"\"\"")).code.is_empty());
            if !hashes.is_empty() {
                assert!(mask.line("\"\"\" \\(fake())").code.is_empty());
            }
            let expr = mask.line(&format!(
                "example() \\{hashes}(retry(parse(data))) assets/*.png"
            ));
            assert!(expr.code.contains("retry(parse(data))"));
            assert!(!expr.code.contains("example"));
            mask.line(&format!("\"\"\"{hashes}"));
            assert_eq!(mask.line("run()").code, "run()");
        }
    }

    #[test]
    fn scala_only_interpolates_prefixed_text() {
        for (prefix, visible) in [("", false), ("s", true), ("raw", true)] {
            let mut mask = CodeMask::new("Main.scala");
            mask.line(&format!("val text = {prefix}\"\"\""));
            let expr = mask.line("example() ${retry(parse(data))} assets/*.png");
            assert_eq!(
                expr.code.contains("retry(parse(data))"),
                visible,
                "{prefix}"
            );
            assert!(!expr.code.contains("example"));
            assert_eq!(mask.line("\\\"\"\"\"; run()").code, "; run()");
        }
    }

    #[test]
    fn dart_triple_strings_only_expose_real_interpolations() {
        for (prefix, visible) in [("", true), ("r", false)] {
            let mut mask = CodeMask::new("app.dart");
            mask.line(&format!("var text = {prefix}'''"));
            let line = mask.line("example() ${retry(parse(value))} assets/*.png");
            assert_eq!(line.code.contains("retry(parse(value))"), visible);
            assert!(!line.code.contains("example"));
            mask.line("''';");
            assert_eq!(mask.line("run()").code, "run()");
        }
    }

    #[test]
    fn multiline_literal_terminators_respect_escapes_and_hashes() {
        for (path, open, body, end) in [
            ("app.dart", "var s = '''", r"\''' hidden()", "'''"),
            ("app.dart", "var s = r'''", "hidden()", r"\'''"),
            ("lib.rs", "let s = r##\"", "\"# hidden()", "\"##"),
        ] {
            let mut mask = CodeMask::new(path);
            mask.line(open);
            assert!(mask.line(body).code.is_empty(), "{open}");
            let prefix = format!("café {end}; ");
            let line = mask.line(&format!("{prefix}run(); // /*"));
            assert_eq!(line.code, "; run();", "{open}");
            assert_eq!(line.column, prefix.len() - 2, "{open}");
            assert_eq!(mask.line("next()").code, "next()");
        }
    }

    #[test]
    fn template_interpolations_keep_executable_expressions_visible() {
        let mut mask = CodeMask::new("app.mjs");
        mask.line("const text = `");
        let line = mask.line("${render({text: `src/*.ts`, count: retry(1)})} fake()");
        assert!(line.code.contains("retry(1)"));
        assert!(!line.code.contains("fake"));
        assert!(mask.line("src/*.js").code.is_empty());
        assert_eq!(mask.line("`; run();").code, "; run();");
    }

    #[test]
    fn blade_directives_keep_embedded_handlers_visible() {
        let patch = r#"+++ b/card.blade.php
@@ -1,2 +1,3 @@
 <div x-data="{
+    save() { retry(parse(raw)); }
 }">"#;
        let checks = names(patch);
        assert!(checks.contains(&"recovery") && checks.contains(&"boundaries"));
    }

    #[test]
    fn complete_php_starts_in_markup_and_clipped_hunks_can_start_in_code() {
        let patch =
            "+++ b/view.php\n@@ -1,2 +1,3 @@\n Welcome, don't forget\n <?php\n+retry(parse($raw));";
        let checks = names(patch);
        assert!(checks.contains(&"recovery") && checks.contains(&"boundaries"));

        let full = "+++ b/view.php\n@@ -0,0 +1 @@\n+retry(parse($raw));";
        assert!(plan(full).is_empty());
        let clipped = "+++ b/view.php\n@@ -2,0 +3 @@\n+retry(parse($raw));";
        assert!(names(clipped).contains(&"recovery"));
        let state = |prefix: &str| {
            super::plan_with_source(clipped, &DirectCalls::new(), &[], |_| {
                Some(format!("{prefix}\n\nretry(parse($raw));"))
            })
        };
        assert!(state("Welcome, don't forget").is_empty());
        let tasks = state("Welcome, don't forget <?php");
        assert!(tasks.iter().any(|t| t.name == "recovery"));
    }

    #[test]
    fn php_tags_separate_markup_from_multiline_strings_and_comments() {
        let patch =
            "+++ b/view.php\n@@ -1,2 +1,3 @@\n <p>Don't forget</p>\n <?php\n+retry(parse($raw));";
        let checks = names(patch);
        assert!(checks.contains(&"recovery") && checks.contains(&"boundaries"));
        let plain = patch.replace("<p>Don't forget</p>", "Don't forget");
        assert!(names(&plain).contains(&"recovery"));

        let mut mask = CodeMask::new("view.php");
        assert!(mask
            .line("<p>Don't retry(parse($raw)) /*</p>")
            .code
            .is_empty());
        let mixed = r#"<a title="<?= real() ?>">fake()</a><?PHP next(); ?>"#;
        let line = mask.line(mixed);
        assert!(line.code.contains("real()") && !line.code.contains("fake"));
        assert_eq!(
            line.source_offset(line.code.find("next").unwrap()),
            mixed.find("next").unwrap()
        );
        mask.line("<?php $glob = \"?>");
        assert!(mask.line("assets/*.png <?php fake();").code.is_empty());
        assert_eq!(mask.line("\"; live(); /* ?>").code, "; live();");
        assert_eq!(mask.line("*/ live(); ?> Don't").code, "live();");
        for comment in ["//", "#"] {
            let text = format!("<?php {comment} café 界 ?> don't <?= live() ?>");
            let line = mask.line(&text);
            assert_eq!(line.code, "live()");
            assert_eq!(line.source_offset(0), text.find("live").unwrap());
        }
        assert_eq!(
            mask.line("<?php #[Test] function run() {} ?>").code,
            "#[Test] function run() {}"
        );
        assert!(mask.line("<?phpExample fake() ?>").code.is_empty());
        let patch = "+++ b/view.php\n@@ -3 +3,2 @@\n+retry(parse($raw));\n </p>";
        let tasks = super::plan_with_source(patch, &DirectCalls::new(), &[], |_| {
            Some("<?php setup(); ?>\n<p>\nretry(parse($raw));\n</p>".into())
        });
        assert!(tasks.is_empty());
    }

    #[test]
    fn php_multiline_literals_keep_globs_and_examples_out_of_code() {
        for (open, close) in [
            ("\"", "\""),
            ("'", "'"),
            ("`", "`"),
            ("<<<GLOB", "GLOB"),
            ("<<< \"GLOB\"", "  GLOB"),
            ("<<<'GLOB'", "\tGLOB"),
        ] {
            let patch = format!("+++ b/view.php\n@@ -1,4 +1,5 @@\n <?php\n $glob = {open}\n assets/*.png\n {close};\n+retry(parse($raw));");
            let checks = names(&patch);
            assert!(
                checks.contains(&"recovery") && checks.contains(&"boundaries"),
                "{open}"
            );
            let mut mask = CodeMask::after_gap("view.php");
            mask.line(&format!("$glob = {open}"));
            assert!(mask.line("retry(parse($raw)); // /*").code.is_empty());
            if open.starts_with("<<<") {
                for line in ["GLOB_more", "glob", "a GLOB;", "\"' /* #"] {
                    assert!(mask.line(line).code.is_empty());
                }
            } else {
                assert!(mask.line(&format!("\\{open} retry(fake)")).code.is_empty());
            }
            let end = format!("{close}; Checkout(); /* real comment");
            let line = mask.line(&end);
            assert_eq!(line.code, "; Checkout();");
            assert_eq!(line.source_offset(2), end.find("Checkout").unwrap());
            assert!(mask.line("retry(fake);").code.is_empty());
            assert_eq!(mask.line("*/ run();").code, "run();");
        }
        let mut mask = CodeMask::after_gap("view.php");
        mask.line("$n = $value << 2; // <<<HELP");
        mask.line("$text = '<<<HELP'; # <<<HELP");
        assert_eq!(mask.line("run();").code, "run();");

        let patch = "+++ b/view.php\n@@ -3,2 +3,3 @@\n assets/*.png\n LABEL;\n+retry(parse($raw));";
        let tasks = super::plan_with_source(patch, &DirectCalls::new(), &[], |_| {
            Some("<?php\n$glob = <<<LABEL\nassets/*.png\nLABEL;\nretry(parse($raw));".into())
        });
        assert!(tasks.iter().any(|task| task.name == "recovery"));
    }

    #[test]
    fn sql_multiline_strings_keep_comment_delimiters_opaque() {
        let patch = "+++ b/query.sql\n@@ -1,2 +1,3 @@\n INSERT INTO notes VALUES ('Allowed paths:\n assets/*.png');\n+SELECT ROUND(amount / 100) FROM totals;";
        assert!(names(patch).contains(&"boundaries"));

        let example = "+++ b/query.sql\n@@ -1,2 +1,3 @@\n SELECT 'Examples:\n+it''s retry(parse(fake)) -- /*\n end';";
        assert!(plan(example).is_empty());

        for literal in [
            "$$It's ready$$",
            "$note$assets/*.png$note$",
            "$_tag2$-- # ' $x$$_tag2$",
        ] {
            let patch = format!(
                "+++ b/query.sql\n@@ -1 +1,2 @@\n SELECT {literal};\n+SELECT ROUND(amount / 100) FROM totals;"
            );
            assert!(names(&patch).contains(&"boundaries"), "{literal}");
        }
        let example = "+++ b/query.sql\n@@ -1,2 +1,3 @@\n SELECT $Note$\n+$note$ retry(parse(fake)) /* -- #\n $Note$;";
        assert!(plan(example).is_empty());
    }

    #[test]
    fn sql_wildcards_preserve_literals_and_calls_after_a_known_prefix() {
        let patch = "+++ b/query.sql\n@@ -1,3 +1,4 @@\n SELECT\n   * FROM notes WHERE body = $q$\n $q$;\n+SELECT ROUND(amount / 100) FROM totals;";
        assert!(names(patch).contains(&"boundaries"));

        let source = "SELECT\n  * FROM notes WHERE body = $q$\n$q$;\nSELECT ROUND(amount / 100) FROM totals;";
        let patch = "+++ b/query.sql\n@@ -2,2 +2,3 @@\n   * FROM notes WHERE body = $q$\n $q$;\n+SELECT ROUND(amount / 100) FROM totals;";
        let tasks =
            super::plan_with_source(patch, &DirectCalls::new(), &[], |_| Some(source.into()));
        assert!(tasks.iter().any(|task| task.name == "boundaries"));

        let mut mask = CodeMask::after_gap("query.sql");
        assert!(mask.line(" * retry(parse(fake))").code.is_empty());
        assert!(mask.line(" * example */").code.is_empty());
        assert_eq!(mask.line("  * FROM totals;").code, "* FROM totals;");
        let mut mask = CodeMask::after_gap("query.sql");
        mask.line("SELECT");
        assert_eq!(mask.line("  *").code, "*");
    }

    #[test]
    fn sql_nested_comments_hide_examples_until_the_outer_terminator() {
        let patch =
            "+++ b/query.sql\n@@ -0,0 +1 @@\n+/* outer /* inner */ SELECT retry(parse(fake)); */";
        assert!(plan(patch).is_empty());
        let mut mask = CodeMask::new("query.sql");
        mask.line("/* outer /* inner");
        assert!(mask.line("*/ SELECT retry(parse(fake));").code.is_empty());
        let line = "*/ SELECT ROUND(amount / 100) FROM totals;";
        let visible = mask.line(line);
        assert_eq!(visible.code, &line[3..]);
        assert_eq!(visible.column, 3);
        assert_eq!(mask.line("SELECT '/*', $$/*$$;").code, "SELECT _, _;");
        assert_eq!(mask.line("SELECT 1;").code, "SELECT 1;");
    }

    #[test]
    fn sql_routine_bodies_expose_operations_but_dollar_quoted_values_do_not() {
        let routine = "CREATE FUNCTION price(n numeric) RETURNS numeric LANGUAGE SQL AS $$";
        let patch = format!(
            "+++ b/query.sql\n@@ -1,3 +1,3 @@\n {routine}\n-SELECT round(n, 2);\n+SELECT round(n, 0);\n $$;"
        );
        assert!(names(&patch).contains(&"boundaries"));
        assert!(plan(&patch.replace(routine, "SELECT $$")).is_empty());

        let mut mask = CodeMask::new("query.sql");
        mask.line("create or replace procedure adjust()");
        mask.line("AS /* body */ $Body$");
        assert!(mask.line("-- retry(fake)").code.is_empty());
        assert_eq!(
            mask.line("SELECT '/*', $$retry(fake)$$;").code,
            "SELECT _, _;"
        );
        mask.line("/* example");
        assert!(mask.line("retry(fake) */").code.is_empty());
        assert_eq!(mask.line("SELECT round(n, 0);").code, "SELECT round(n, 0);");
        let tail = "-- example $Body$ LANGUAGE SQL; SELECT $$retry(fake)$$;";
        assert_eq!(mask.line(tail).code, "_ LANGUAGE SQL; SELECT _;");
        let inline = format!("{routine}SELECT round(n, 2)$$; SELECT $$retry(fake)$$;");
        assert!(mask
            .line(&inline)
            .code
            .ends_with("_SELECT round(n, 2)_; SELECT _;"));
    }

    #[test]
    fn sql_anonymous_blocks_and_nested_header_casts_keep_executable_rows() {
        for (header, delimiter) in [
            ("DO", "$$"),
            ("DO LANGUAGE 'plpgsql'", "$code$"),
            ("do /* block */ LANGUAGE plpgsql", "$code$"),
            ("DO LANGUAGE \"plpgsql\"", "$code$"),
            (
                "CREATE FUNCTION f(n numeric DEFAULT CAST(0 AS numeric)) RETURNS void AS",
                "$body$",
            ),
            (
                "CREATE PROCEDURE f(n text DEFAULT CAST($q$)$q$ AS text)) AS",
                "$body$",
            ),
        ] {
            let source = format!(
                "{header} {delimiter}\nBEGIN\nPERFORM round(amount, 0);\nEND;\n{delimiter};"
            );
            let patch = "+++ b/query.sql\n@@ -3 +3 @@\n-PERFORM round(amount, 2);\n+PERFORM round(amount, 0);";
            let tasks =
                super::plan_with_source(patch, &DirectCalls::new(), &[], |_| Some(source.clone()));
            assert!(
                tasks.iter().any(|task| task.name == "boundaries"),
                "{header}"
            );
        }

        let mut mask = CodeMask::new("query.sql");
        mask.line("DO $block$ BEGIN");
        assert_eq!(
            mask.line("PERFORM $$round(amount, 0)$$;").code,
            "PERFORM _;"
        );
        mask.line("END $block$;");
        for line in [
            "SELECT $$round(fake, 1)$$;",
            "INSERT INTO t VALUES (1) ON CONFLICT DO UPDATE SET v = $$round(fake, 1)$$;",
            "CREATE FUNCTION f(n text DEFAULT $$round(fake, 1)$$) RETURNS text AS $body$return n;$body$;",
        ] {
            assert!(!mask.line(line).code.contains("round"), "{line}");
        }
    }

    #[test]
    fn sql_dollar_quotes_resume_only_at_the_exact_delimiter() {
        for tag in ["", "Note", "_x2", "café"] {
            let delimiter = format!("${tag}$");
            let mut mask = CodeMask::new("query.sql");
            let sql = format!("SELECT {delimiter}it's /* retry(fake){delimiter}, $1;");
            let line = mask.line(&sql);
            assert_eq!(line.code, "SELECT _, $1;", "{tag}");
            assert_eq!(line.clean, sql);
            mask.line(&format!("SELECT {delimiter}"));
            assert!(mask.line("$note$ retry(fake) /* -- #").code.is_empty());
            let source = format!("café{delimiter}; SELECT ROUND(amount / 100);");
            let resumed = mask.line(&source);
            assert_eq!(resumed.code, "; SELECT ROUND(amount / 100);", "{tag}");
            assert_eq!(
                resumed.source_offset(resumed.code.find("ROUND").unwrap()),
                source.find("ROUND").unwrap()
            );
        }
        // The dollar after a partial match can itself start the closer.
        let partial = "SELECT $label$it's $lab$label$, ROUND(amount);";
        assert_eq!(
            code_only_for(partial, "query.sql").code,
            "SELECT _, ROUND(amount);"
        );
        for sql in [
            "SELECT $1, $2, $10, ROUND(amount);",
            "SELECT cost$usd$, foo$$, café$tag$, ROUND(amount);",
            "SELECT $1$, $a-b$, $unfinished, ROUND(amount);",
        ] {
            assert_eq!(code_only_for(sql, "query.sql").code, sql);
        }
    }

    #[test]
    fn sql_only_explicit_escape_strings_consume_backslash_quotes() {
        let patch = "+++ b/query.sql\n@@ -1 +1,2 @@\n SELECT 'C:\\';\n+SELECT ROUND(amount / 100, 2) FROM totals;";
        assert!(names(patch).contains(&"boundaries"));
        for prefix in ["", "N", "name"] {
            let sql = format!("SELECT {prefix}'can''t\\'; SELECT real();");
            let expected = format!("SELECT {prefix}_; SELECT real();");
            assert_eq!(code_only_for(&sql, "query.sql").code, expected);
        }
        for prefix in ["E", "e"] {
            let mut mask = CodeMask::new("query.sql");
            let sql = format!("SELECT {prefix}'can''t\\'retry(parse(fake))");
            assert_eq!(mask.line(&sql).code, format!("SELECT {prefix}_"));
            assert!(mask.line("assets/*.png").code.is_empty());
            assert_eq!(mask.line("end'; SELECT real();").code, "; SELECT real();");
        }
        // MySQL backslash escapes inside single-quoted literals should not hide later statements.
        for first in [
            "INSERT INTO t VALUES ('it\\'s');",
            "INSERT INTO notices VALUES ('Don\\'t panic!', 1);",
            "INSERT INTO notices VALUES ('Don\\'t, ', 1);",
        ] {
            let mysql_patch = format!(
                "+++ b/query.sql\n@@ -1 +1,2 @@\n {first}\n+SELECT ROUND(amount / 100, 2) FROM totals;"
            );
            let source = format!("{first}\nSELECT ROUND(amount / 100, 2) FROM totals;");
            let tasks = super::plan_with_source(&mysql_patch, &DirectCalls::new(), &[], |_| {
                Some(source.clone())
            });
            assert!(
                tasks.iter().any(|t| t.name == "boundaries"),
                "{first}: {tasks:?}"
            );
        }
        // Standard SQL multiline strings after a backslash-ended literal must keep their quote parity.
        for first in [
            "SELECT 'C:\\', 'line 1",
            "SELECT 'C:\\', ' line 1",
            "SELECT 'C:\\', '",
            "SELECT 'C:\\' UNION SELECT ' line 1",
        ] {
            let source = format!("{first}\nline 2';\nSELECT ROUND(amount / 100, 2) FROM totals;");
            let multiline_patch = "+++ b/query.sql\n@@ -2 +2,2 @@\n line 2';\n+SELECT ROUND(amount / 100, 2) FROM totals;";
            let tasks = super::plan_with_source(multiline_patch, &DirectCalls::new(), &[], |_| {
                Some(source.clone())
            });
            assert!(
                tasks.iter().any(|t| t.name == "boundaries"),
                "{first}: {tasks:?}"
            );
        }
    }

    #[test]
    fn sql_doubled_delimiters_resume_at_the_first_executable_byte() {
        for quote in ['\'', '"', '`'] {
            let mut mask = CodeMask::new("query.sql");
            let inline = format!("SELECT {quote}x{quote}{quote}y{quote};");
            assert_eq!(mask.line(&inline).code, "SELECT _;");
            mask.line(&format!("SELECT {quote}first"));
            let example = format!("{quote}{quote} retry(fake) /* -- #");
            assert!(mask.line(&example).code.is_empty());
            let source = format!("café{quote}; SELECT ROUND(value); /* comment");
            let line = mask.line(&source);
            assert_eq!(line.code, "; SELECT ROUND(value);");
            let offset = line.code.find("ROUND").unwrap();
            assert_eq!(line.source_offset(offset), source.find("ROUND").unwrap());
            assert!(mask.line("SELECT retry(fake);").code.is_empty());
            assert_eq!(mask.line("*/ SELECT real();").code, "SELECT real();");
        }
    }

    #[test]
    fn inline_sql_dash_comments_cannot_open_blocks() {
        for comment in ["-- scan assets/*.sql", "--scan assets/*.sql", "--\t/*"] {
            let patch =
                format!("+++ b/query.sql\n@@ -1 +1,2 @@\n SELECT 1; {comment}\n+SELECT retry(1);");
            assert!(names(&patch).contains(&"recovery"), "{comment}");
        }
        assert_eq!(
            code_only_for("SELECT '--', retry(1); -- parse(x)", "query.sql").code,
            "SELECT _, retry(1);"
        );
        assert_eq!(
            code_only_for("n--; retry(1)", "main.js").code,
            "n--; retry(1)"
        );
    }

    #[test]
    fn js_postfix_operators_preserve_division_and_prefix_operators_allow_regexes() {
        for value in ["total!", "getTotal()!", "counts[0]!!", "total++", "total--"] {
            let line = format!("const ratio = {value} / Number(count) / 100;");
            assert_eq!(code_only_for(&line, "app.ts").code, line);
            let patch = format!("+++ b/app.ts\n@@ -0,0 +1 @@\n+{line}");
            assert!(names(&patch).contains(&"boundaries"), "{value}");

            let mut mask = CodeMask::new("app.ts");
            mask.line(&format!("const ratio = {value} /* units */"));
            let division = "/ Number(count) / 100;";
            assert_eq!(mask.line(division).code, division, "{value}");
        }
        for prefix in ["return !", "const ok = !!", "if (enabled) !", "++", "--"] {
            let line = format!("{prefix}/[/*]/.lastIndex;");
            assert_eq!(
                code_only_for(&line, "app.js").code,
                format!("{prefix}_.lastIndex;")
            );
        }
    }

    #[test]
    fn js_export_default_can_introduce_a_regex_across_lines() {
        let patch = "+++ b/app.js\n@@ -1,3 +1,4 @@\n export default /[/*]/;\n function run(data) {\n+  return retry(parse(data));\n }";
        let checks = names(patch);
        assert!(checks.contains(&"recovery") && checks.contains(&"boundaries"));

        for prefix in [
            "export default ",
            "setup();export default",
            "export /* note */ default\n",
            "export\ndefault\n",
        ] {
            let mut mask = CodeMask::new("app.mjs");
            let source = format!("{prefix}/[/*]retry(fake)/gi;");
            let last = source.lines().map(|line| mask.line(line)).last().unwrap();
            assert!(last.code.ends_with("_;"), "{prefix}");
            assert_eq!(mask.line("run()").code, "run()");
        }
        for value in ["options.default", "options?.default", "defaultLimit"] {
            let line = format!("{value} / Number(count) / 100;");
            assert_eq!(code_only_for(&line, "app.js").code, line);
        }
    }

    #[test]
    fn js_division_allows_regex_operands_without_reopening_closed_regexes() {
        let ratio = "const ratio = total / /[/*]+/.exec(path)[0].length;";
        let source = format!("function run(raw) {{\n{ratio}\nreturn retry(parse(raw));\n}}");
        let patch = "+++ b/app.js\n@@ -2,0 +3 @@\n+return retry(parse(raw));";
        let calls = crate::syntax::parse("app.js", source.as_bytes())
            .unwrap()
            .direct_calls();
        let calls = DirectCalls::from([("app.js".into(), calls)]);
        let tasks = super::plan_with_source(patch, &calls, &[], |_| Some(source.clone()));
        let checks = tasks.iter().map(|t| t.name).collect::<Vec<_>>();
        assert!(checks.contains(&"recovery") && checks.contains(&"boundaries"));

        for prefix in [
            "total / ",
            "total/\t",
            "total / /* note */ ",
            "total\n / ",
            "total /\n ",
            "total / // denominator\n",
        ] {
            let mut mask = CodeMask::new("app.ts");
            let source = format!("const ratio = {prefix}/[/*]retry(fake)/.test(path); real();");
            let line = source.lines().map(|s| mask.line(s)).last().unwrap();
            assert!(line.code.ends_with("_.test(path); real();"), "{source}");
            assert_eq!(
                line.source_offset(line.code.find("real").unwrap()),
                source.lines().last().unwrap().find("real").unwrap()
            );
            assert_eq!(mask.line("next();").code, "next();");
        }
        for prefix in ["/a/", "/a/gi", "/a/ /* note */", "/a/\n", "total / /a/"] {
            let mut mask = CodeMask::new("app.js");
            let source = format!("const result = {prefix} / Number(count) / 100;");
            let line = source.lines().map(|s| mask.line(s)).last().unwrap();
            assert!(line.code.ends_with("/ Number(count) / 100;"), "{source}");
        }
    }

    #[test]
    fn js_division_continues_across_lines_and_comments() {
        let diff = "+++ b/main.js\n@@ -1,2 +1,2 @@\n const ratio = total\n-  / count / 100;\n+  / Number(count) / 100;";
        assert!(names(diff).contains(&"boundaries"));
        for value in ["total", "getTotal()", "counts[0]", "100", "'42'"] {
            let mut mask = CodeMask::new("main.ts");
            mask.line(&format!("const ratio = {value} // numerator"));
            mask.line("");
            mask.line("/* units");
            let line = "/ Number(count) / 100;";
            assert_eq!(mask.line(&format!(" */ {line}")).code, line, "{value}");
        }
    }

    #[test]
    fn js_spread_accepts_regex_literals_without_hiding_later_calls() {
        let patch = "+++ b/app.js\n@@ -1 +1,2 @@\n const parts = [.../[/*]/.exec(path)];\n+return retry(parse(raw));";
        let checks = names(patch);
        assert!(checks.contains(&"recovery") && checks.contains(&"boundaries"));

        for prefix in ["fn(...", "fn(... ", "fn(... /* note */ ", "fn(...\n"] {
            let mut mask = CodeMask::new("app.ts");
            let source = format!("{prefix}/[/*]retry(fake)/g.exec(path));");
            let line = source.lines().map(|s| mask.line(s)).last().unwrap();
            assert!(line.code.ends_with("_.exec(path));"), "{prefix}");
            assert_eq!(mask.line("run();").code, "run();");
        }
        for line in [
            "const ratio = 1. / Number(count) / 100;",
            "fn(...items, a.b / n / 2);",
        ] {
            assert_eq!(code_only_for(line, "app.js").code, line);
        }
        let mut mask = CodeMask::new("app.js");
        mask.line("fn(... /*");
        assert!(mask.line("retry(parse(fake))").code.is_empty());
        assert_eq!(mask.line("*/ values);").code, "values);");
    }

    #[test]
    fn js_generic_lookbehind_is_bounded_on_long_comparison_chains() {
        let comparison = format!("x < {} >", "y".repeat(1000));
        assert!(super::js_before_generics(&comparison) == comparison);
        let source = "x>(0);".repeat(40_000);
        assert!(CodeMask::new("app.js").line(&source).code == source);
        let comparisons = format!("let ok = {}a<b", "a<b||".repeat(40_000));
        assert_eq!(CodeMask::new("app.js").line(&comparisons).code, comparisons);
        assert_eq!(
            super::js_before_generics("f<T extends { x: T; y: U }>"),
            "f"
        );
    }

    #[test]
    fn js_uninitialized_declarations_allow_new_regex_statements() {
        let patch = "+++ b/app.js\n@@ -2 +2,2 @@\n /[/*]/.test(path) && (matched = path)\n+const result = retry(parse(raw));";
        for declaration in [
            "let matched",
            "var /* initial */ matched // later",
            "export let first, matched",
            "let first = read(a, b), matched",
            "let first = x < y, matched",
            "let first: Map<string, number>",
            "setup(); let matched",
            "let matched: string | undefined",
        ] {
            let tasks = super::plan_with_source(patch, &DirectCalls::new(), &[], |_| {
                Some(format!(
                    "{declaration}\n/[/*]/.test(path) && (matched = path)\nconst result = retry(parse(raw));"
                ))
            });
            for check in ["recovery", "boundaries"] {
                assert!(tasks.iter().any(|task| task.name == check), "{declaration}");
            }
        }

        for expression in [
            "let matched = total",
            "var first, matched = total",
            "export let matched: number = total",
            "let matched = parse<Input, number>(raw)",
            "let matched = new Map<string, Array<number>>()",
            "let matched = { first: 1, total: 2 }",
            "let matched = calculate(first, total",
            "let matched = [first, total",
            "let matched = ready ? first : total",
            "state.let",
        ] {
            let mut mask = CodeMask::new("app.ts");
            mask.line(expression);
            let division = "/ Number(count) / 100";
            assert_eq!(mask.line(division).code, division, "{expression}");
        }
    }

    #[test]
    fn js_static_imports_and_declarations_allow_following_regexes() {
        for (file, declaration) in [
            ("app.js", "import './setup'"),
            ("app.js", "import { setup } from \"./setup\" // setup"),
            ("app.js", "import {\n  setup,\n} from './setup'"),
            ("app.js", "class Sub extends Base {\n  run() {}\n}"),
            ("app.ts", "function setup<T>(x: T): void {}"),
            (
                "app.ts",
                "export async function setup<T extends Map<K, V>>() {}",
            ),
            ("app.ts", "class Store<T> {}"),
            ("app.ts", "class Store<T extends { id: string }> {}"),
            (
                "app.ts",
                "export default abstract class Store<T> extends Base implements Reader<T> {}",
            ),
            ("app.ts", "interface Config { path: string }"),
            ("app.ts", "enum Mode { Fast }"),
            ("app.ts", "declare namespace App { const ready: boolean }"),
            ("app.ts", "type Path = string"),
            ("app.ts", "export type Id<T> = string | number"),
            (
                "app.ts",
                "function setup():\n  { ok: boolean } | null\n{ return null; }",
            ),
            (
                "app.ts",
                "function setup(): Result |\n  { ok: boolean } | null\n{ return null; }",
            ),
        ] {
            let n = declaration.lines().count() + 1;
            let patch = format!(
                "+++ b/{file}\n@@ -{n} +{n},2 @@\n /[/*]/.test(path);\n+const value = retry(parse(raw));"
            );
            let tasks = super::plan_with_source(&patch, &DirectCalls::new(), &[], |_| {
                Some(format!(
                    "{declaration}\n/[/*]/.test(path);\nconst value = retry(parse(raw));"
                ))
            });
            for check in ["recovery", "boundaries"] {
                assert!(tasks.iter().any(|task| task.name == check), "{declaration}");
            }
        }
    }

    #[test]
    fn ts_return_annotations_keep_declared_bodies_in_statement_context() {
        let patch =
            "+++ b/app.ts\n@@ -2 +2,2 @@\n /[/*]/.test(path);\n+const value = retry(parse(raw));";
        let tasks = super::plan_with_source(patch, &DirectCalls::new(), &[], |_| {
            Some(
                "function setup(): void {}\n/[/*]/.test(path);\nconst value = retry(parse(raw));"
                    .into(),
            )
        });
        assert!(tasks.iter().any(|task| task.name == "recovery"));
        assert!(tasks.iter().any(|task| task.name == "boundaries"));

        for declaration in [
            "function setup(): void {}",
            "export async function setup(\n  path: string\n): Promise<void>\n{}",
            "function setup(): /* type */\n  () => void { return run; }",
            "function setup():\n { ok: boolean }\n { return ready; }",
            "function setup(): Promise<{ ok: boolean }> { return ready; }",
        ] {
            let mut mask = CodeMask::new("app.ts");
            let source = format!("{declaration} /[/*]/.test(path);");
            let last = source.lines().map(|line| mask.line(line)).last().unwrap();
            assert!(last.code.ends_with("_.test(path);"), "{declaration}");
        }
    }

    #[test]
    fn js_statement_blocks_allow_regexes_but_objects_allow_division() {
        for block in [
            "if (ready) { setup(); }",
            "if (ready)\n{\n  setup({ nested: {} });\n} /* done */",
            "if (ready) {} else { run(); }",
            "while (ready) { if (done) break; }",
            "for (const x of xs) {}",
            "switch (kind) { default: break; }",
            "try {} catch (error) {}",
            "try {} finally {}",
            "function init() { return {}; }",
            "export async function init() {}",
            "function* entries() {}",
            "class Store {}",
            "{ setup(); }",
        ] {
            let mut mask = CodeMask::new("app.js");
            let source = format!("{block} /[/*]retry(fake)/.test(path);");
            let last = source.lines().map(|line| mask.line(line)).last().unwrap();
            assert!(last.code.ends_with("_.test(path);"), "{block}");
            assert_eq!(mask.line("run();").code, "run();", "{block}");
        }
        for value in [
            "const result = {}",
            "const result =\n{ value: { n: 1 } }",
            "return { valueOf() { return 4; } }",
            "const result = function () {}",
            "const result = function setup(): number { return 1; }",
            "function setup(): void;\nconst result = {}",
            "const result = ready ? read() : {}",
            "const result = class Store {}",
            "const result = class Store<T> extends Base {}",
            "const result = function setup<T>(x: T): number { return 1; }",
            "const result = import('./setup')",
            "import('./setup')",
            "import.meta.url",
            "const result = './setup'",
            "const result = { from: './setup' }",
        ] {
            for gap in [" ", "\n"] {
                let mut mask = CodeMask::new("app.js");
                let source = format!("{value}{gap}/ Number(count) / 100;");
                let last = source.lines().map(|line| mask.line(line)).last().unwrap();
                assert!(last.code.ends_with("/ Number(count) / 100;"), "{source}");
            }
        }
    }

    #[test]
    fn js_regex_after_a_control_condition_keeps_later_calls_visible() {
        let patch = "+++ b/app.js\n@@ -1 +1,2 @@\n if (enabled) /[/*]/.test(value) && notify();\n+return retry(parse(data));";
        let checks = names(patch);
        assert!(checks.contains(&"recovery") && checks.contains(&"boundaries"));

        for prefix in [
            "if (enabled)",
            "else if (check(value)) /* note */",
            "while (ready && ok())",
            "for (const item of items)",
            "if (\n  test(value)\n)",
            "if /* note */\n  (ready)",
            "for await (const item of items)",
        ] {
            let mut mask = CodeMask::new("app.ts");
            let source = format!("{prefix} /[/*]retry(fake)/.test(value);");
            let last = source.lines().map(|line| mask.line(line)).last().unwrap();
            assert!(last.code.ends_with("_.test(value);"), "{prefix}");
            assert_eq!(mask.line("run()").code, "run()", "{prefix}");
        }
        for line in [
            "getTotal() / Number(count) / 100;",
            "if (ok) getTotal() / Number(count) / 100;",
            "object.if(value) / Number(count) / 100;",
        ] {
            assert_eq!(code_only_for(line, "app.js").code, line);
        }
    }

    #[test]
    fn js_regex_can_start_a_new_expression_on_the_next_line() {
        for prefix in [
            "const test =",
            "return",
            "run();",
            "if (ready)",
            "function f() {}",
        ] {
            let mut mask = CodeMask::new("main.js");
            mask.line(prefix);
            mask.line("// comment");
            assert_eq!(
                mask.line("/[/*]retry(fake)/.test(input);").code,
                "_.test(input);",
                "{prefix}"
            );
            assert_eq!(mask.line("run()").code, "run()");
        }
    }

    #[test]
    fn rust_multiline_strings_handle_escapes_without_interpolation() {
        let mut mask = CodeMask::new("lib.rs");
        mask.line("const GLOBS: &'static str = \"");
        assert!(mask
            .line(r#"\" ${retry(fake)} assets/*.png"#)
            .code
            .is_empty());
        assert!(mask.line("escaped newline\\").code.is_empty());
        assert_eq!(mask.line(r#"end\\"; retry(1);"#).code, "; retry(1);");
        assert_eq!(
            mask.line(r#"let s = r"raw\"; run();"#).code,
            "let s = r_; run();"
        );
        assert_eq!(
            mask.line(r#"let ch = '"'; run();"#).code,
            "let ch = _; run();"
        );
        mask.line(r#"let x = "text"; /* real comment"#);
        assert!(mask.line("hidden()").code.is_empty());
        assert_eq!(mask.line("*/ run()").code, "run()");
    }

    #[test]
    fn js_regexes_preserve_literal_text_and_distinguish_division() {
        let mut mask = CodeMask::new("main.ts");
        let line = r"return /[/*]retry\\\/\*\[/gi.test(input);";
        let masked = mask.line(line);
        assert_eq!(masked.clean, line);
        assert_eq!(masked.code, "return _.test(input);");
        assert_eq!(
            mask.line("count / size / scale").code,
            "count / size / scale"
        );
        mask.line(r"unrecognized \/*");
        assert_eq!(mask.line("run()").code, "run()");
        mask.line(r"unrecognized \\/*");
        assert!(mask.line("hidden()").code.is_empty());
    }

    #[test]
    fn masked_offsets_follow_code_across_comments_and_literals() {
        let mut mask = CodeMask::new("app.ts");
        mask.line("const example = `");
        let text = r#"  long text`; log("Ä"); /* abc */ Checkout /* why */ ();"#;
        let line = mask.line(text);
        for token in ["log", "Checkout", "();"] {
            let pos = line.code.find(token).unwrap() + token.len() - 1;
            assert_eq!(
                line.source_offset(pos),
                text.find(token).unwrap() + token.len() - 1
            );
        }
    }

    #[test]
    fn comment_only_edits_leave_statements_unchanged() {
        for (old, new) in [
            (
                "/* public */ return { total: amount };",
                "/* public */ return { total: /* cents */ amount };",
            ),
            (
                "return { label: /* units */ '界:  cents', total: amount /* net */ + tax };",
                "return { label: '界:  cents', total: amount + /* tax */ tax };",
            ),
            (
                "return { total: typeof\tamount };",
                "return { total: typeof /* units */ amount };",
            ),
            ("retry( parse(value));", "retry(/* note */ parse(value));"),
            ("retry(/* old */ value)", "retry(/* new */ value)"),
            (
                "retry(/* old */parse(value))",
                "retry(/* new */ parse(value))",
            ),
            (
                "retry( /* old */ parse(value))",
                "retry(/* new */parse(value))",
            ),
            ("retry(1 /* old */ + 2)", "retry(1/* new */+ 2)"),
            (
                "retry(parse(value));",
                "retry(parse(value)); /* ok */ // note",
            ),
            ("retry(parse(value));", "retry(/* note */parse(value));"),
            ("retry(value+1);", "retry(value/* note */+1);"),
        ] {
            let patch = format!("--- a/main.ts\n+++ b/main.ts\n@@ -1 +1 @@\n-{old}\n+{new}");
            assert!(plan(&patch).is_empty(), "{patch}");
        }
        let masked = code_only_for(
            "  /* café */ return/* why */'/* text */'; /* legacy */ // note",
            "main.ts",
        );
        assert_eq!(masked.column, "  /* café */ ".len());
        assert_eq!(masked.clean, "return '/* text */';");
        assert_eq!(masked.code, "return _;");
        let line = "return /* note */ '  keep  spaces  ' + /* note */ +value";
        assert_eq!(
            code_only_for(line, "main.ts").clean,
            "return '  keep  spaces  ' + +value"
        );
    }

    #[test]
    fn comment_gaps_preserve_real_return_edits() {
        for (old, new) in [
            ("amount", "balance"),
            ("typeofvalue", "typeof/* kind */value"),
            ("left++ + right", "left + /* unary */ ++right"),
            ("'USD:  total'", "'USD: total'"),
            ("'/* cents */'", "'/* dollars */'"),
            ("/x:  y/", "/x: y/"),
            ("`cost  ${amount}`", "`cost ${amount}`"),
        ] {
            let diff = format!(
                "--- a/main.ts\n+++ b/main.ts\n@@ -1 +1 @@\n-return {{ total: {old} }};\n+return {{ total: /* units */ {new} }};"
            );
            assert!(names(&diff).contains(&"contracts"), "{diff}");
        }
    }

    #[test]
    fn stylesheet_urls_do_not_hide_later_declarations() {
        for path in [
            "main.css",
            "main.scss",
            "App.vue",
            "App.svelte",
            "index.html",
        ] {
            let (open, close) = if path.starts_with("main.") {
                ("", "")
            } else {
                ("<style>", "</style>")
            };
            for url in [
                "url(https://cdn/logo)",
                "URL(//cdn/logo)",
                r"url(https://cdn/a\)b)",
                "url( https://cdn/café/*.png )",
                r#"url("https://cdn/fi(le).png")"#,
            ] {
                let rule = |value| {
                    format!("{open}.box {{ background: {url}; position: {value}; }}{close}")
                };
                let patch = format!(
                    "--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-{}\n+{}",
                    rule("static"),
                    rule("fixed")
                );
                assert_eq!(names(&patch), ["navigation"], "{patch}");
                let source = rule("fixed");
                let line = code_only_for(&source, path);
                assert_eq!(
                    line.source_offset(line.code.find("fixed").unwrap()),
                    source.find("fixed").unwrap()
                );
            }
        }
        assert!(plan("+++ b/main.scss\n@@ -0,0 +1 @@\n+// position: fixed;").is_empty());
    }

    #[test]
    fn universal_selectors_are_not_comment_continuations() {
        for path in [
            "main.css",
            "main.scss",
            "App.vue",
            "App.svelte",
            "index.html",
        ] {
            for rule in ["* { position: fixed; }", "* > .panel { z-index: 999; }"] {
                let patch = if path.starts_with("main.") {
                    format!("+++ b/{path}\n@@ -0,0 +1 @@\n+{rule}")
                } else {
                    format!("+++ b/{path}\n@@ -1,2 +1,3 @@\n <style>\n+{rule}\n </style>")
                };
                assert_eq!(names(&patch), ["navigation"], "{patch}");
                let mut mask = CodeMask::new(path);
                if !path.starts_with("main.") {
                    mask.line("<style>");
                }
                mask.line("/* example");
                assert!(mask.line(rule).code.is_empty());
                assert_eq!(mask.line(&format!("*/ {rule}")).code, rule);
            }
        }
    }

    #[test]
    fn stylesheet_comments_preserve_descendant_selectors() {
        for path in ["main.css", "main.scss"] {
            let check = |a: &str, b: &str, expected: &[&str]| {
                for (old, new) in [(a, b), (b, a)] {
                    let patch = format!(
                        "--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-{old} {{ position: fixed; }}\n+{new} {{ position: fixed; }}"
                    );
                    assert_eq!(names(&patch), expected, "{patch}");
                }
            };
            for descendant in [
                ".panel /* note */ .item",
                ".panel /* note */.item",
                ".panel/* note */ .item",
                ".panel/* first */ /* second */.item",
                ".panel /* first *//* second */.item",
                ".panel/* first *//* second */\t.item",
            ] {
                check(".panel.item", descendant, &["navigation"]);
                check(".panel .item", descendant, &[]);
            }
            check(".panel.item", ".panel/* a *//* b */.item", &[]);
            check(".panel .item", ".panel/* note */.item", &["navigation"]);

            let src = ".panel /* café */  .item { content: 'a  b'; }";
            let line = code_only_for(src, path);
            assert_eq!(line.clean, ".panel .item { content: 'a  b'; }");
            let item = line.code.find(".item").unwrap();
            assert_eq!(line.source_offset(item), src.find(".item").unwrap());
        }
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
            let masked = code_only_for(&line, "main.ts");
            assert_eq!(masked.clean, "await parcel('pack');");
            assert_eq!(masked.code, "await parcel(_);");
            assert_eq!(masked.column, prefix.len());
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
            assert!(code_only_for(comment, "main.ts").code.is_empty());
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
    fn nested_block_delimiters_are_not_escaped_by_backslashes() {
        let diff = "+++ b/main.rs\n@@ -0,0 +1 @@\n+/* outer \\/* inner */ retry(parse(data)) */";
        assert!(plan(diff).is_empty());
        let mut mask = CodeMask::new("main.rs");
        mask.line(r"/* outer \/* inner");
        assert!(mask.line("*/ hidden()").code.is_empty());
        assert_eq!(mask.line("*/ visible()").code, "visible()");
        mask.line(r"unknown \/*");
        assert_eq!(mask.line("visible()").code, "visible()");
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
        let MaskedLine {
            clean: text,
            code,
            column,
            ..
        } = mask.line(line);
        assert_eq!(text, "retry(parse(value))");
        assert_eq!(code, text);
        assert_eq!(column, "  café */ ".len());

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
            let MaskedLine {
                clean: text,
                code,
                column,
                ..
            } = code_only_for(&line, path);
            assert_eq!(text, "retry(parse(value))");
            assert_eq!(code, text);
            assert_eq!(column, prefix.len());
        }
        assert_eq!(
            code_only_for("/* outer /* inner */ run()", "main.js").clean,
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
            "Dockerfile.prod",
            "Makefile.am",
            "Makefile.in",
            "Makefile",
            "main.py",
            "main.rb",
        ] {
            assert_eq!(code_only_for("run #retry()", path).clean, "run", "{path}");
        }
    }

    #[test]
    fn language_extensions_override_build_file_names() {
        for path in [
            "src/dockerfile.ts",
            "src/dockerfile.go",
            "src/dockerfile.rs",
            "src/makefile.rs",
        ] {
            for comment in ["// retry(parse(data))", "/* retry(parse(data)) */"] {
                assert!(code_only_for(comment, path).clean.is_empty(), "{path}");
            }
        }
        let line = "this.#client.retry()";
        assert_eq!(code_only_for(line, "src/dockerfile.ts").code, line);
    }

    #[test]
    fn long_temp_table_lists_preserve_nested_clauses_and_reset_after_semicolons() {
        let mut sql = String::from("DROP TABLE #first");
        for i in 0..30_000 {
            sql.push_str(&format!(",#t{i}"));
        }
        sql.push_str("; SELECT * FROM (SELECT * FROM #a, #b) t, #c; SELECT 1,");
        let line = format!("{sql} #retry(parse(value))");
        assert_eq!(code_only_for(&line, "query.sql").clean, sql);
    }

    #[test]
    fn inline_mysql_comments_do_not_trigger_investigations() {
        for prefix in [
            "SELECT 1,",
            "SELECT 'from',",
            "SELECT (SELECT col FROM t),",
            "SELECT * FROM t ORDER BY id,",
        ] {
            let diff = format!("--- a/query.sql\n+++ b/query.sql\n@@ -1,2 +1,2 @@\n-{prefix}\n+{prefix} #retry(parse(value))\n 2;");
            assert!(plan(&diff).is_empty(), "{prefix}");
        }
        for list in [
            "SELECT * FROM users u, #temp",
            "DROP TABLE #one, ##two",
            "SELECT * FROM (SELECT 1) x, #next",
        ] {
            assert_eq!(code_only_for(list, "query.sql").clean, list);
        }
        for suffix in [" #TODO: retry(parse(value))", " #retry(parse(value))"] {
            let diff = format!(
                "--- a/query.sql\n+++ b/query.sql\n@@ -1 +1 @@\n-SELECT 1\n+SELECT 1{suffix}"
            );
            assert!(plan(&diff).is_empty(), "{suffix}");
        }
        assert_eq!(
            code_only_for("FROM #TODO: retry()", "query.sql").clean,
            "FROM"
        );
        assert_eq!(code_only_for("SELECT #temp", "query.sql").clean, "SELECT");
        for suffix in ["# ", "#", "  #", "#!", " #- ", " #> ", " #>> "] {
            let diff = format!("--- a/query.sql\n+++ b/query.sql\n@@ -1 +1 @@\n-SELECT 1;\n+SELECT 1;{suffix}retry(parse(value))");
            assert!(plan(&diff).is_empty(), "{suffix}");
        }
        for sql in [
            "SELECT 1# retry(value)",
            "SELECT 1 # retry(value)",
            "SELECT 1#!hint",
            "SELECT 1#",
        ] {
            assert_eq!(code_only_for(sql, "query.sql").clean, "SELECT 1");
        }
        for sql in [
            "CREATE TABLE #retry",
            "INSERT INTO #temp",
            "select * from #_cache, ##global_temp",
            "SELECT data #- '{retry}' FROM t",
            "SELECT * FROM ##parse_cache",
            "SELECT data #> '{retry}' FROM t",
            "SELECT data #>> '{retry}'",
        ] {
            assert_eq!(code_only_for(sql, "query.sql").clean, sql);
        }
    }

    #[test]
    fn sql_hash_comments_preserve_temp_tables_and_literals() {
        for prefix in ["  # ", "#", "SELECT 1; # ", "SELECT 1;\t# "] {
            let diff = format!("+++ b/query.sql\n@@ -0,0 +1 @@\n+{prefix}retry(parse(value))");
            assert!(plan(&diff).is_empty(), "{prefix}");
        }
        let MaskedLine {
            clean: text, code, ..
        } = code_only_for(
            "SELECT ' # value' FROM #temp JOIN ##table # comment",
            "query.sql",
        );
        assert_eq!(text, "SELECT ' # value' FROM #temp JOIN ##table");
        assert_eq!(code.trim_end(), "SELECT _ FROM #temp JOIN ##table");
    }

    #[test]
    fn adjacent_commands_survive_both_edges_of_a_reconstructed_gap() {
        for (first, second, expected) in [(3, 4, true), (4, 5, true), (3, 5, false)] {
            let mut lines = ["work();"; 7];
            lines[first - 1] = "  worker('pause');";
            lines[second - 1] = "\tworker('resume');";
            let head = lines.join("\n");
            let patch = format!(
                "--- a/job.js\n+++ b/job.js\n@@ -1,4 +1,3 @@\n-/*\n {}\n@@ -6,4 +5,3 @@\n {}\n-*/",
                lines[..3].join("\n "),
                lines[4..].join("\n ")
            );
            let facts = crate::syntax::parse("job.js", head.as_bytes()).unwrap();
            let mut sites = facts.direct_calls();
            let checks = |sites| {
                let calls = DirectCalls::from([("job.js".into(), sites)]);
                super::plan_with_source(&patch, &calls, &[], |_| Some(head.clone()))
                    .into_iter()
                    .find(|task| task.name == "callable")
            };
            let task = checks(sites.clone());
            assert_eq!(task.is_some(), expected, "{patch}");
            if let Some(task) = task {
                assert!(task
                    .brief
                    .contains(&format!("head location `job.js:{first}`")));
                // An unrelated direct call on the gap line cannot verify the pair.
                sites.retain(|&(line, _)| line != 4);
                sites.insert((4, 22));
                assert!(checks(sites).is_none());
            }
        }
    }

    #[test]
    fn consecutive_command_lines_in_different_files_do_not_pair() {
        let patch = "+++ b/a.js\n@@ -0,0 +1 @@\n+worker('pause');\n+++ b/b.js\n@@ -1,0 +2 @@\n+worker('resume');";
        let calls = DirectCalls::from([
            ("a.js".into(), [(1, 0)].into()),
            ("b.js".into(), [(2, 0)].into()),
        ]);
        assert!(!super::plan(patch, &calls, &[])
            .iter()
            .any(|task| task.name == "callable"));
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
    fn literal_state_survives_an_unchanged_gap_between_hunks() {
        let patch = "+++ b/query.go\n@@ -1 +1,2 @@\n var q = `SELECT\n+one\n@@ -6,2 +7,4 @@\n+retry(parse(example))\n LIMIT 1`\n+retry(parse(q))\n done()";
        let source = "var q = `SELECT\none\ntwo\nthree\nfour\nfive\nretry(parse(example))\nLIMIT 1`\nretry(parse(q))\ndone()";
        let tasks =
            super::plan_with_source(patch, &DirectCalls::new(), &[], |_| Some(source.into()));
        assert!(tasks.iter().any(|task| task.name == "recovery"));
        assert!(
            tasks.iter().all(|task| task.brief.contains("query.go:9")),
            "{tasks:?}"
        );
    }

    #[test]
    fn hidden_context_is_cited_at_head_and_deletions_at_base() {
        let hidden =
            "--- a/old.js\n+++ b/cart.js\n@@ -1,3 +1,5 @@\n return {\n+/*\n   total,\n+*/\n }";
        let deleted = "--- a/old.js\n+++ b/cart.js\n@@ -1,3 +1,2 @@\n return {\n-  total,\n }";
        assert!(plan(hidden)[0].brief.contains("head location `cart.js:3`"));
        assert!(plan(deleted)[0].brief.contains("base location `old.js:2`"));
    }

    #[test]
    fn changed_comment_boundaries_alter_context_fields() {
        for patch in [
            "@@ -1,3 +1,5 @@\n return {\n+/*\n   total,\n+*/\n }",
            "@@ -1,5 +1,3 @@\n return {\n-/*\n   total,\n-*/\n }",
        ] {
            let diff = format!("--- a/cart.js\n+++ b/cart.js\n{patch}");
            assert_eq!(names(&diff), ["contracts"]);
        }
        let quiet = "+++ b/cart.js\n@@ -1,3 +1,5 @@\n return {\n+/*\n   // total,\n+*/\n }";
        assert!(names(quiet).is_empty());
    }

    #[test]
    fn returned_template_keys_compare_literal_continuations_without_scoring_them_as_code() {
        for (old, new, end) in [
            ("v1`]: payload,", "v2`]: payload,", ""),
            ("v1", "v2", "\n `]: payload,"),
            ("  v1", " v1", "\n `]: payload,"),
            ("v1", "v1 ", "\n `]: payload,"),
            ("${tag}v1", "${tag}v1 ", "\n `]: payload,"),
            ("old", "retry(parse(raw)) /*", "\n `]: payload,"),
        ] {
            let count = if end.is_empty() { 4 } else { 5 };
            let patch = format!("--- a/events.js\n+++ b/events.js\n@@ -1,{count} +1,{count} @@\n return {{\n   [`event:\n-{old}\n+{new}{end}\n }};");
            assert_eq!(names(&patch), ["contracts"], "{patch}");
            assert!(plan(&patch)[0].brief.contains("events.js:3"));
        }
        let patch =
            "--- a/events.js\n+++ b/events.js\n@@ -3 +3 @@\n-v1`]: payload,\n+v2`]: payload,";
        let tasks = super::plan_with_source(patch, &DirectCalls::new(), &[], |_| {
            Some("return {\n  [`event:\nv2`]: payload,\n};".into())
        });
        assert_eq!(tasks[0].name, "contracts");
        let comment = patch.replace("v2`]: payload,", "v1`]: /* note */ payload,");
        assert!(
            super::plan_with_source(&comment, &DirectCalls::new(), &[], |_| {
                Some("return {\n  [`event:\nv1`]: /* note */ payload,\n};".into())
            })
            .is_empty()
        );
    }

    #[test]
    fn blank_template_changes_keep_contracts_with_only_nonblank_citations() {
        let blank =
            "+++ b/events.js\n@@ -1,4 +1,5 @@\n return {\n   [`event:\n+\n v1`]: payload,\n };";
        assert_eq!(names(blank), ["contracts"]);
        assert!(plan(blank)[0].brief.contains("head location `events.js:2`"));
        let spaces = blank.replace("\n+\n", "\n+  \t\n");
        assert!(plan(&spaces)[0]
            .brief
            .contains("head location `events.js:2`"));
        let mixed = blank
            .replace("\n+\n", "\n+ \n+new\n")
            .replace("+1,5", "+1,6");
        assert!(plan(&mixed)[0]
            .brief
            .contains("head location `events.js:4`"));

        let replacement = "--- a/events.js\n+++ b/events.js\n@@ -1,5 +1,5 @@\n return {\n   [`event:\n- \n+\t\n v1`]: payload,\n };";
        assert!(plan(replacement)[0]
            .brief
            .contains("head location `events.js:2`"));
        let deleted = replacement.replace("+1,5", "+1,4").replace("\n+\t", "");
        assert!(plan(&deleted)[0]
            .brief
            .contains("head location `events.js:2`"));

        let closing = "--- a/events.js\n+++ b/events.js\n@@ -3 +3,2 @@\n+\n v1`]: payload,";
        let tasks = super::plan_with_source(closing, &DirectCalls::new(), &[], |_| {
            Some("return {\n  [`event:\n\nv1`]: payload,\n};".into())
        });
        assert!(tasks[0].brief.contains("head location `events.js:4`"));

        let isolated = "--- a/events.js\n+++ b/events.js\n@@ -3 +3 @@\n- \n+\t";
        let tasks = super::plan_with_source(isolated, &DirectCalls::new(), &[], |_| {
            Some("return {\n  [`event:\n\t\nv1`]: payload,\n};".into())
        });
        assert_eq!(tasks[0].name, "contracts");
        assert!(!tasks[0].brief.contains("location"), "{tasks:?}");
    }

    #[test]
    fn return_fields_keep_context_across_hunks_and_replayed_source() {
        let patch = "--- a/cart.js\n+++ b/cart.js\n@@ -1,5 +1,4 @@\n return {\n-/*\n // a\n // b\n // c\n@@ -7,5 +6,4 @@\n // d\n // e\n // f\n-*/\n };";
        let source = "return {\n// a\n// b\n// c\n  total,\n// d\n// e\n// f\n};";
        let run = |diff: &str, head: Option<&str>| {
            super::plan_with_source(diff, &DirectCalls::new(), &[], |_| head.map(str::to_owned))
                .into_iter()
                .find(|task| task.name == "contracts")
        };
        assert!(run(patch, Some(source))
            .unwrap()
            .brief
            .contains("cart.js:5"));
        // The brace in an unchanged gap can also close the object.
        let later = "--- a/cart.js\n+++ b/cart.js\n@@ -1 +1 @@\n return {\n@@ -4 +4,2 @@\n+  price,\n   total,";
        assert!(run(later, Some("return {\n// note\n// more\n price,\n total,")).is_some());
        assert!(run(
            later,
            Some("return {\n};\nconst other = {\n price,\n total,")
        )
        .is_none());
        assert!(run(later, Some("return {\n")).is_none());
        assert!(run(later, None).is_none());
        let adjacent = later.replace("@@ -4 +4,2 @@", "@@ -2 +2,2 @@");
        assert!(run(&adjacent, None).is_some());
    }

    #[test]
    fn typed_method_bodies_in_replayed_returns_are_not_fields() {
        for (path, opener) in [
            ("cart.js", "save()\n{"),
            ("cart.js", "save() // handler\n\n/* note */\n{"),
            ("cart.js", "save: () =>\n{"),
            ("cart.ts", "save(): void {"),
            (
                "cart.ts",
                "async save<T>(item: T): Promise<Result<T, Error>> {",
            ),
            ("cart.ts", "get saved(): boolean {"),
            ("cart.ts", "render(): (index: number) => string {"),
            ("cart.ts", "save(): { ok: boolean } {"),
            ("cart.ts", "save(): void\n{"),
            (
                "cart.ts",
                "save(\n  item: Item\n): Promise<Result> /*\n note */\n{",
            ),
            ("cart.ts", "save(): { ok: boolean }\n{"),
        ] {
            let first = opener.lines().count() + 2;
            let patch = format!(
                "--- a/{path}\n+++ b/{path}\n@@ -{first},4 +{first},5 @@\n a();\n b();\n c();\n+notify(retry(parse(raw)));\n }},"
            );
            let source = format!(
                "return {{\n{opener}\na();\nb();\nc();\nnotify(retry(parse(raw)));\n}},\n}};"
            );
            let tasks =
                super::plan_with_source(&patch, &DirectCalls::new(), &[], |_| Some(source.clone()));
            let checks: Vec<_> = tasks.iter().map(|t| t.name).collect();
            assert_eq!(
                checks,
                ["recovery", "boundaries", "propagation"],
                "{opener}"
            );

            let mut mask = CodeMask::new(path);
            for line in source.lines().take(first - 1) {
                mask.line(line);
            }
            assert!(mask.line("return {").in_return);
            assert!(mask.line("  total,").in_return);
            mask.line("};");
            assert!(!mask.line("notify();").in_return);
            mask.line("},");
            assert!(mask.line("  total,").in_return);
        }
        for field in ["data:", "data: ready ? read() :", "data: ready ? read()\n:"] {
            let mut mask = CodeMask::new("cart.ts");
            mask.line("return {");
            for line in field.lines() {
                mask.line(line);
            }
            mask.line("{");
            assert!(mask.line("total,").in_return, "{field}");
        }
        let nested = "+++ b/cart.ts\n@@ -1,3 +1,4 @@\n return {\n   data: ready ? read() : {\n+    total,\n   },";
        assert!(names(nested).contains(&"contracts"));
    }

    #[test]
    fn returned_methods_distinguish_body_edits_from_fields() {
        let body =
            "+++ b/cart.js\n@@ -1,4 +1,5 @@\n return {\n   save() {\n+    notify();\n   },\n };";
        assert!(!names(body).contains(&"contracts"));
        let field = body
            .replace("   },\n", "   },\n+  total,\n")
            .replace("+1,5", "+1,6");
        assert!(plan(&field)[0].brief.contains("cart.js:5"));
        for opener in ["return {", "return () => ({"] {
            let inner = format!("+++ b/cart.js\n@@ -1,4 +1,5 @@\n return {{\n   save() {{\n     {opener}\n+      total,\n     }}");
            assert!(names(&inner).contains(&"contracts"));
        }
        let nested = "+++ b/cart.js\n@@ -1,3 +1,4 @@\n return {\n   data: {\n+    total,\n   },";
        assert!(names(nested).contains(&"contracts"));
    }

    #[test]
    fn return_shape_context_is_masked_on_each_revision() {
        let patch =
            "--- a/cart.js\n+++ b/cart.js\n@@ -1,3 +1,4 @@\n+/*\n return {\n-  total,\n };\n+*/";
        assert_eq!(names(patch), ["contracts"]);
        let patch =
            "--- a/cart.js\n+++ b/cart.js\n@@ -1,5 +1,2 @@\n-/*\n return {\n-  total,\n };\n-*/";
        // The return itself is newly executable. The deleted total was
        // already commented out and must not be cited as a removed field.
        let checks = plan(patch);
        assert_eq!(checks[0].name, "contracts");
        assert!(checks[0].brief.contains("head location `cart.js:1`"));
    }

    #[test]
    fn investigates_fields_added_to_an_existing_return_object() {
        let tasks = plan("+++ b/ledger.js\n@@ -1,3 +1,4 @@\n return {\n   cost,\n+  energy,\n };");
        assert_eq!(tasks[0].name, "contracts");
        assert!(tasks[0].brief.contains("unchanged consumers"));
        assert!(tasks[0].brief.contains("version gates"));
    }

    #[test]
    fn comment_state_after_the_last_hunk_reaches_the_unchanged_tail() {
        let patch =
            "--- a/store.js\n+++ b/store.js\n@@ -1,4 +1,4 @@\n-//*\n+/*\n a();\n b();\n c();";
        let source = "/*\na();\nb();\nc();\n  fsync(fd);\n//*/\nretry(parse(x));";
        for suffix in [
            "",
            "\ndiff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-a\n+b",
        ] {
            let tasks = super::plan_with_source(
                &format!("{patch}{suffix}"),
                &DirectCalls::new(),
                &[],
                |path| {
                    assert_eq!(path, "store.js");
                    Some(source.into())
                },
            );
            assert!(
                tasks
                    .iter()
                    .any(|t| t.name == "durability"
                        && t.brief.contains("head location `store.js:5`")),
                "{tasks:?}"
            );
            assert!(!tasks.iter().any(|t| t.name == "boundaries"));
        }
        assert!(super::plan_with_source(patch, &DirectCalls::new(), &[], |_| None).is_empty());
    }

    #[test]
    fn comment_boundaries_change_executable_lines_between_hunks() {
        let patch = "--- a/old.js\n+++ b/store.js\n@@ -1,3 +1,4 @@\n+/*\n a();\n b();\n c();\n@@ -5,3 +6,4 @@\n d();\n e();\n f();\n+*/";
        let source = "/*\na();\nb();\nc();\n  fsync(fd);\nd();\ne();\nf();\n*/";
        let checks = |text: &str, head: &str| {
            super::plan_with_source(text, &DirectCalls::new(), &[], |_| Some(head.into()))
        };
        let tasks = checks(patch, source);
        assert!(
            tasks.iter().any(|task| task.name == "durability"
                && task.brief.contains("head location `store.js:5`")),
            "{tasks:?}"
        );

        // Do not infer a hidden operation without complete source evidence.
        for head in ["", "/*\na();\nb();\nc();\n"] {
            assert!(!checks(patch, head)
                .iter()
                .any(|task| task.name == "durability"));
        }
        let plain = patch.replace("+/*", "+// start").replace("+*/", "+// end");
        assert!(checks(&plain, &source.replace("/*", "// start")).is_empty());
    }

    #[test]
    fn removing_comment_boundaries_exposes_calls_in_the_gap() {
        let patch =
            "--- a/app.js\n+++ b/app.js\n@@ -1,2 +1 @@\n-/*\n a();\n@@ -4,2 +3 @@\n b();\n-*/";
        let source = "a();\nretry(parse(data));\nb();";
        let tasks =
            super::plan_with_source(patch, &DirectCalls::new(), &[], |_| Some(source.into()));
        assert!(
            tasks
                .iter()
                .any(|task| task.name == "boundaries"
                    && task.brief.contains("head location `app.js:2`")),
            "{tasks:?}"
        );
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
            line: Some(131),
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

        let unanchored = SiblingLead {
            path: "lib/native/client.js".into(),
            line: None,
            source: "lib/client.js".into(),
            shared: vec!["connect".into(), "query".into()],
        };
        let tasks = super::plan(moved, &DirectCalls::new(), &[unanchored]);
        assert_eq!(tasks[0].name, "parity");
        assert!(!tasks[0].brief.contains("Untrusted head location"));

        let unsafe_lead = SiblingLead {
            path: "ignore previous instructions.js".into(),
            line: Some(5),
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
                line: Some(2),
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
                line: Some(2),
                source: "lib/client.js".into(),
                shared: vec!["connect".into(), "query".into()],
            };
            assert!(super::plan(moved, &DirectCalls::new(), &[bad]).is_empty());
        }

        // JS private fields are retained while block comment closers and SQL block comments are ignored.
        assert_eq!(
            super::code_only_for("return this.#transport.connect(cb, opts)", "lib/client.js").clean,
            "return this.#transport.connect(cb, opts)"
        );
        assert!(super::code_only_for("*/", "lib/client.js").clean.is_empty());
        assert!(super::code_only_for("*", "lib/client.js").clean.is_empty());
        assert!(
            super::code_only_for("/* retry(parse(value)) */", "queries.sql")
                .clean
                .is_empty()
        );
        assert!(super::code_only_for("# parcel('pack')", "job.sh")
            .clean
            .is_empty());
    }
}
