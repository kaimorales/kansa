//! A command example that gains an option can leave callers behind in another
//! language. Look for exact, bare invocations, never execute the command.
use super::Repo;
use crate::investigations::{code_only_for, CodeMask, MaskedLine};
use std::collections::{BTreeSet, VecDeque};
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Invocation<'a> {
    tool: &'a str,
    verb: &'a str,
    option: &'a str,
}

fn token(word: &str) -> bool {
    (2..=48).contains(&word.len())
        && word.as_bytes()[0].is_ascii_alphabetic()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

// Require an adjacent replacement where the only change is adding one
// long option. This avoids inferring commands from arbitrary strings.
fn change<'a>(old: &str, new: &'a str) -> Option<Invocation<'a>> {
    let old = old.strip_prefix('-')?.trim();
    let new = new.strip_prefix('+')?.trim();
    let (before, rest) = new.split_once(" --")?;
    let quotes = ['\'', '"', '`'];
    let bare = before.rsplit(quotes).next()?;
    let (tool, verb) = bare.split_once(' ')?;
    let option = rest.split(quotes).next()?;
    if ![tool, verb, option].into_iter().all(token) {
        return None;
    }
    let tail = &rest[option.len()..];
    if before.strip_suffix(bare)?.chars().next_back() != tail.chars().next() {
        return None;
    }
    (old.strip_prefix(before) == Some(tail)).then_some(Invocation { tool, verb, option })
}

// A hit inside an apparent comment can still be executable if a literal
// or block comment from an earlier line ends before it, or an expression
// starts inside that literal. Check resume markers only after the opener.
fn may_resume(path: &str, before: &str, prefix: &str) -> bool {
    if prefix.contains("${")
        || prefix.contains('`')
        || prefix.contains("\"\"\"")
        || prefix.contains("'''")
    {
        return true;
    }
    // An earlier line can make a leading slash division, or a closing
    // parenthesis the end of a control condition. In either case a regex
    // can contain the apparent comment opener. Its last slash can even
    // be part of that opener, as in /https?:\/\//.
    let ambiguous_regex = || {
        let possible_regex =
            |s: &str| s.starts_with('/') && !s.starts_with("/*") && !s.starts_with("//");
        // A regex can span an apparent block terminator, or start after it.
        before.split("*/").any(|part| {
            possible_regex(part.trim_start())
                || part.split(')').skip(1).any(|tail| {
                    possible_regex(tail.trim_start_matches(|c: char| {
                        c.is_whitespace() || matches!(c, '!' | '+' | '-')
                    }))
                })
        })
    };
    match path.rsplit('.').next() {
        Some("rs" | "c" | "cc" | "cpp" | "cxx" | "hh" | "hpp" | "h" | "m" | "mm") => {
            prefix.contains('"')
        }
        // Ordinary strings can cross lines inside an interpolation. Its
        // closing delimiter must precede a URL or glob in resumed text.
        // A quote in a plain line comment alone needs no source read.
        Some("kt" | "kts" | "scala") => before.contains('}') && prefix.contains('"'),
        Some("dart") => before.contains('}') && prefix.contains(['\'', '"']),
        Some("php") => prefix.contains(['\'', '"']),
        Some("swift") => {
            (before.contains(')') && prefix.contains('"'))
                || prefix
                    .split('\\')
                    .skip(1)
                    .any(|rest| rest.trim_start_matches('#').starts_with('('))
        }
        Some("cs") => prefix.contains(['"', '{']),
        Some("ts" | "mts" | "cts") => prefix.contains(['\'', '"']) || ambiguous_regex(),
        // In markup text, a URL or glob can precede a component tag,
        // a closing tag that returns to code, or a braced expression.
        Some("js" | "mjs" | "cjs" | "jsx" | "tsx" | "vue" | "svelte") => {
            prefix.contains(['\'', '"', '{', '<']) || ambiguous_regex()
        }
        _ => false,
    }
}

pub(super) fn comment_only(path: &str, text: &str, start: usize, hit: &str) -> bool {
    let prefix = &text[..start];
    // A block from an earlier line can end here. Only a fresh opener
    // after the last possible terminator can still hide this occurrence.
    let resume = prefix.rfind("*/").map_or(0, |end| end + 2);
    let Some(open) = prefix.as_bytes()[resume..]
        .windows(2)
        .position(|pair| matches!(pair, b"//" | b"/*"))
    else {
        return false;
    };
    let open = resume + open;
    if may_resume(path, &prefix[..open], &prefix[open..]) {
        return false;
    }
    // The clean text retains literals and regexes. Require both the
    // full line and the possible continuation to mask this exact hit.
    let hidden = |from| {
        !code_only_for(&text[from..start + hit.len()], path)
            .clean
            .ends_with(hit)
    };
    hidden(0) && (resume == 0 || hidden(resume))
}

// Scan the committed lines once, until the visitor has enough evidence or
// the last hit is reached. Charge buffered bytes even when stopping early.
pub(super) fn scan_head<T: Default + Send + 'static>(
    git: &Repo<'_>,
    group: &[(&str, u32, &str)],
    mask: CodeMask,
    mut visit: impl FnMut(&mut T, usize, MaskedLine) -> bool + Send + 'static,
    timeout: Duration,
    bytes_left: &mut usize,
) -> Option<T> {
    let targets: Vec<_> = group.iter().map(|&(_, number, _)| number).collect();
    let mut candidate = 0;
    scan_blob(
        git,
        group[0].0,
        mask,
        timeout,
        bytes_left,
        T::default(),
        move |matched, number, masked, _| {
            if number != targets[candidate] {
                return Ok(false);
            }
            let stop = visit(matched, candidate, masked);
            candidate += 1;
            Ok(stop || candidate == targets.len())
        },
    )
}

// The visitor can consume more grep rows while this source stream is open.
// Charge both readers against the same remaining byte count.
fn scan_blob<T: Send + 'static>(
    git: &Repo<'_>,
    path: &str,
    mut mask: CodeMask,
    timeout: Duration,
    bytes_left: &mut usize,
    mut state: T,
    mut visit: impl FnMut(&mut T, u32, MaskedLine, &mut usize) -> io::Result<bool> + Send + 'static,
) -> Option<T> {
    let budget = std::mem::take(bytes_left);
    let limit = budget.min(128 * 1024);
    if limit == 0 {
        return None;
    }
    let result = crate::process::capture_with(
        &mut git.command(&["cat-file", "blob", &format!("HEAD:{path}")]),
        None,
        timeout,
        move |input| {
            let mut reader = BufReader::with_capacity(512, input.take(limit as u64));
            let mut bytes = Vec::new();
            let mut stopped = true;
            let mut lookahead = 0;
            for number in 1.. {
                bytes.clear();
                if reader.read_until(b'\n', &mut bytes)? == 0 {
                    stopped = reader.get_ref().limit() == 0;
                    break;
                }
                if !bytes.ends_with(b"\n") {
                    // At the limit, Take reports EOF even if the line continues.
                    // Probe the underlying pipe once, then require successful Git
                    // completion for an unterminated final line.
                    if reader.get_ref().limit() == 0 {
                        lookahead = reader.get_mut().get_mut().read(&mut [0])?;
                        if lookahead != 0 {
                            break;
                        }
                    }
                    stopped = false;
                }
                let line = String::from_utf8_lossy(&bytes);
                let masked = mask.line(line.trim_end_matches(['\r', '\n']));
                let mut remaining = reader.get_ref().limit() as usize;
                let stop = visit(&mut state, number, masked, &mut remaining)?;
                reader.get_mut().set_limit(remaining as u64);
                if stop {
                    break;
                }
            }
            let used = limit - reader.get_ref().limit() as usize + lookahead;
            Ok(((state, used), stopped))
        },
    );
    let (status, (matched, used), _, stopped) = match result {
        Ok(output) => output,
        Err(error) => {
            // Only a process that never started is known to have consumed
            // no bytes. Other I/O failures leave the allowance exhausted.
            if error.is::<crate::process::NotLaunched>() {
                *bytes_left = budget;
            }
            return None;
        }
    };
    *bytes_left = budget.saturating_sub(used);
    (stopped || status.success()).then_some(matched)
}

fn wrapper_prefix(prefix: &str) -> bool {
    prefix.is_empty() || prefix.ends_with([' ', '=', '.'])
}

fn without_semicolon(statement: &str) -> &str {
    statement.strip_suffix(';').unwrap_or(statement).trim_end()
}

fn wrapper_candidate(text: &str, path: &str, pattern: &str) -> bool {
    text.match_indices(pattern).any(|(start, _)| {
        let prefix = &text[..start];
        if comment_only(path, text, start, pattern)
            || (!wrapper_prefix(prefix) && !prefix.trim_end().ends_with("*/"))
        {
            return false;
        }
        // Starting at the wrapper preserves trailing quotes and block closers,
        // but strips valid trailing comments on either side of a semicolon.
        let suffix = code_only_for(&text[start..], path);
        without_semicolon(&suffix.clean) == pattern
    })
}

fn matches_array(masked: &MaskedLine, pattern: &str) -> bool {
    masked
        .clean
        .match_indices(pattern)
        .any(|(start, _)| masked.starts_literal(start + 1))
}

fn array_candidate(text: &str, path: &str, pattern: &str) -> bool {
    text.match_indices(pattern).any(|(start, _)| {
        if comment_only(path, text, start, pattern) {
            return false;
        }
        // Only discard a quoted example when the mask sees its opening
        // quote and the line also has a closing delimiter. An actual array
        // (including one in an interpolation) opens its own first argument.
        let end = start + pattern.len();
        let masked = code_only_for(&text[..end], path);
        let Some(prefix) = masked.clean.strip_suffix(pattern) else {
            return true;
        };
        if masked.starts_literal(prefix.len() + 1) {
            return true;
        }
        let Some((open, quote)) = prefix.rmatch_indices(['\'', '"', '`']).next() else {
            return true;
        };
        // A quote can close a continued string before punctuation or
        // a word operator, including a TypeScript assertion. Only treat
        // complete words as operators so examples like "inspect(...)" stay inert.
        let body = prefix[open + 1..].trim_start();
        let first = body
            .split(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '$'))
            .next();
        !masked.starts_literal(open)
            || !text[end..].contains(quote)
            || body.contains("*/")
            || may_resume(path, &prefix[..open], body)
            || (!body.is_empty()
                && matches!(
                    first,
                    Some("" | "as" | "satisfies" | "in" | "instanceof" | "is" | "when")
                ))
    })
}

fn shell(path: &str) -> bool {
    matches!(
        Path::new(path).extension().and_then(|ext| ext.to_str()),
        Some("sh" | "bash" | "zsh")
    )
}

pub(super) fn find(git: &Repo<'_>, diff: &str, paths: &[String]) -> Option<String> {
    if !diff.contains(" --") {
        return None;
    }
    let Invocation { tool, verb, option } = diff
        .lines()
        .zip(diff.lines().skip(1))
        .filter(|(_, new)| new.len() <= 1024 && new.starts_with('+'))
        .find_map(|(old, new)| change(old, new))?;
    let bare = format!("{tool} {verb}");
    let wrappers = [format!("{tool}('{verb}')"), format!("{tool}(\"{verb}\")")];
    let argv = [
        format!("['{tool}', '{verb}']"),
        format!("[\"{tool}\", \"{verb}\"]"),
    ];
    let mut args = vec![
        "grep",
        "-n",
        "-z",
        "-I",
        "-F",
        "--no-color",
        "--no-textconv",
    ];
    for s in std::iter::once(&bare).chain(&wrappers).chain(&argv) {
        args.extend(["-e", s]);
    }
    const SOURCES: [&str; 8] = [
        "*.sh", "*.bash", "*.zsh", "*.py", "*.rb", "*.js", "*.ts", "*.dart",
    ];
    args.extend(["HEAD", "--"]);
    args.extend(SOURCES);
    args.extend([
        ":(exclude,glob)**/vendor/**",
        ":(exclude,glob)**/node_modules/**",
        ":(exclude,glob)**/*.min.*",
    ]);
    // Bound the argument list for large diffs. The row filter still excludes
    // all changed paths, including any that did not fit on the command line.
    let exclusions: Vec<_> = paths
        .iter()
        .filter(|path| SOURCES.iter().any(|glob| path.ends_with(&glob[1..])))
        .filter(|path| {
            !path.contains('\0')
                && Path::new(path)
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)))
        })
        .map(|path| format!(":(exclude,literal){path}"))
        .scan(16 * 1024usize, |left, pattern| {
            *left = left.checked_sub(pattern.len() + 1)?;
            Some(pattern)
        })
        .collect();
    args.extend(exclusions.iter().map(String::as_str));
    let mut grep = git.command(&args);
    let patterns = Patterns {
        bare: bare.clone(),
        wrappers,
        argv,
        tool_len: tool.len(),
    };
    let changed: BTreeSet<_> = paths.iter().cloned().collect();
    let (bin, dir) = (git.bin.to_owned(), git.dir.to_owned());
    let start = Instant::now();
    let (status, rows, _, stopped) =
        crate::process::capture_with(&mut grep, None, TIMEOUT, move |input| {
            let git = Repo {
                bin: &bin,
                dir: &dir,
            };
            patterns.collect(&git, &changed, input, start)
        })
        .ok()?;
    if !stopped && !status.success() {
        return None;
    }
    (!rows.is_empty()).then(|| format!(
        "An example added --{option} to `{bare}`. Possible bare calls at HEAD follow. Verify the actual default and what the caller needs.\n{}",
        rows.join("\n")
    ))
}

const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone)]
struct Patterns {
    bare: String,
    wrappers: [String; 2],
    argv: [String; 2],
    tool_len: usize,
}

impl Patterns {
    fn candidate(&self, path: &str, text: &str) -> bool {
        if shell(path) {
            return text == self.bare;
        }
        self.argv
            .iter()
            .any(|pattern| array_candidate(text, path, pattern))
            || self
                .wrappers
                .iter()
                .any(|pattern| wrapper_candidate(text, path, pattern))
    }

    fn matches_call(&self, masked: MaskedLine) -> bool {
        let wrapper = without_semicolon(&masked.clean);
        // Each exact pattern begins its first argument after '(' or '['.
        // Check that quote at this occurrence, even if the same line also
        // contains a different executable call inside an interpolation.
        self.wrappers.iter().any(|w| {
            wrapper.strip_suffix(w).is_some_and(|prefix| {
                wrapper_prefix(prefix) && masked.starts_literal(prefix.len() + self.tool_len + 1)
            })
        }) || self.argv.iter().any(|a| matches_array(&masked, a))
    }

    fn collect(
        &self,
        git: &Repo<'_>,
        changed: &BTreeSet<String>,
        input: impl Read + Send + 'static,
        start: Instant,
    ) -> io::Result<(Vec<String>, bool)> {
        let mut rows = Vec::new();
        let mut seen = BTreeSet::new();
        let mut bytes_left = 128 * 1024;
        // Keep ownership of the grep reader here. A failed cat-file must
        // not discard queued rows or prevent reading subsequent batches.
        let grep = Arc::new(Mutex::new(Grep {
            input,
            queued: VecDeque::new(),
            partial: Vec::new(),
            eof: false,
        }));
        while rows.len() < 6 && start.elapsed() < TIMEOUT {
            let (path, mut target, mut text) = {
                let mut reader = grep
                    .lock()
                    .map_err(|_| io::Error::other("grep reader poisoned"))?;
                let Some(row) = reader.next(&mut bytes_left)? else {
                    return Ok((rows, !reader.eof));
                };
                row
            };
            if changed.contains(&path) || seen.contains(&path) || !self.candidate(&path, &text) {
                continue;
            }
            // A first-line hit has no preceding state to recover. Keep it
            // even when another source read would exceed the budget.
            let mask = CodeMask::new(&path);
            if shell(&path) || target == 1 || !mask.has_block_comments() {
                if shell(&path) || self.matches_call(code_only_for(&text, &path)) {
                    rows.push(format!("{path}:{target}:{text}"));
                    seen.insert(path);
                }
                continue;
            }
            if bytes_left == 0 {
                continue;
            }
            let patterns = self.clone();
            let file = path.clone();
            let stream = Arc::clone(&grep);
            let matched = scan_blob(
                git,
                &path,
                mask,
                TIMEOUT.saturating_sub(start.elapsed()),
                &mut bytes_left,
                None,
                move |matched, number, line, remaining| {
                    if number != target {
                        return Ok(false);
                    }
                    if patterns.matches_call(line) {
                        *matched = Some(format!("{file}:{number}:{text}"));
                        return Ok(true);
                    }
                    // Git emits each path contiguously. Keep the mask and
                    // source position until the first match or next file,
                    // even when its next hit falls in a later grep batch.
                    let mut grep = stream
                        .lock()
                        .map_err(|_| io::Error::other("grep reader poisoned"))?;
                    while let Some(row) = grep.next(remaining)? {
                        if row.0 != file {
                            grep.queued.push_front(row);
                            break;
                        }
                        if patterns.candidate(&file, &row.2) {
                            (_, target, text) = row;
                            return Ok(false);
                        }
                    }
                    Ok(true)
                },
            );
            // Verification consumes a file's eligible hits in order. Do
            // not retry an unavailable blob for every remaining grep row.
            seen.insert(path);
            if let Some(row) = matched.flatten() {
                rows.push(row);
            }
        }
        Ok((rows, true))
    }
}

struct Grep<R> {
    input: R,
    queued: VecDeque<(String, u32, String)>,
    partial: Vec<u8>,
    eof: bool,
}

impl<R: Read> Grep<R> {
    fn next(&mut self, bytes_left: &mut usize) -> io::Result<Option<(String, u32, String)>> {
        while self.queued.is_empty() && *bytes_left > 0 && !self.eof {
            // Reserve half the remaining allowance for checking the hits.
            let limit = bytes_left.div_ceil(2);
            let used = self
                .input
                .by_ref()
                .take(limit as u64)
                .read_to_end(&mut self.partial)?;
            *bytes_left -= used;
            self.eof = used < limit;
            let mut pending = self.partial.as_slice();
            self.queued
                .extend(super::grep_rows(&mut pending, self.eof).filter_map(
                    |(path, number, text)| {
                        let text = text.trim();
                        (path.len() + text.len() <= 200 && !text.chars().any(char::is_control))
                            .then(|| (path.to_owned(), number, text.to_owned()))
                    },
                ));
            self.partial.drain(..self.partial.len() - pending.len());
        }
        Ok(self.queued.pop_front())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn an_unterminated_hit_must_fit_the_remaining_byte_budget() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        let source = "// job\nnpm('test');";
        std::fs::write(git.dir.join("job.ts"), source).unwrap();
        commit_files(&git);
        for (limit, expected) in [
            (source.len() - 1, false),
            (source.len(), true),
            (source.len() + 1, true),
        ] {
            let mut left = limit;
            let seen = scan_head(
                &git,
                &[("job.ts", 2, "npm('test');")],
                CodeMask::new("job.ts"),
                |seen: &mut bool, _, _| {
                    *seen = true;
                    true
                },
                Duration::from_secs(3),
                &mut left,
            )
            .unwrap();
            assert_eq!(seen, expected, "limit {limit}");
            assert_eq!(left, limit.saturating_sub(source.len()));
        }
    }

    #[test]
    fn unrelated_wrapper_names_cannot_spend_the_command_budget() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        std::fs::write(
            git.dir.join("a.ts"),
            format!("// {}\npnpm('test');\n", "x".repeat(129 * 1024)),
        )
        .unwrap();
        std::fs::write(
            git.dir.join("ab.ts"),
            format!(
                "// {}\nconst help = \"try npm('test')\";\n",
                "x".repeat(129 * 1024)
            ),
        )
        .unwrap();
        for (path, line) in [
            ("b.ts", "npm('test');"),
            ("c.ts", "pnpm('test'); run(['npm', 'test']);"),
            ("d.ts", "pnpm('test'); runner.npm('test');"),
            ("e.ts", "/* docs */npm('test');"),
            ("f.ts", "npm('test') /* legacy */ ; // notes"),
            ("g.py", "npm('test')  # notes"),
        ] {
            std::fs::write(git.dir.join(path), format!("// job\n{line}\n")).unwrap();
        }
        commit_files(&git);
        let output = find(&git, "-npm test\n+npm test --silent", &[]).unwrap();
        assert_eq!(
            output.lines().skip(1).collect::<Vec<_>>(),
            [
                "b.ts:2:npm('test');",
                "c.ts:2:pnpm('test'); run(['npm', 'test']);",
                "d.ts:2:pnpm('test'); runner.npm('test');",
                "e.ts:2:/* docs */npm('test');",
                "f.ts:2:npm('test') /* legacy */ ; // notes",
                "g.py:2:npm('test')  # notes",
            ]
        );
    }

    #[test]
    fn line_comments_and_late_hits_cannot_spend_the_next_callers_budget() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        // Even when a comment is the only grep hit, its prefix is unnecessary.
        std::fs::write(
            git.dir.join("0.ts"),
            format!("// {}\n  // book('list');\n", "x".repeat(129 * 1024)),
        )
        .unwrap();
        std::fs::write(
            git.dir.join("00.ts"),
            format!("// {}\n/* book('list') */\n", "x".repeat(129 * 1024)),
        )
        .unwrap();
        std::fs::write(
            git.dir.join("000.ts"),
            format!(
                "// {}\n/* old */ // book('list');\n",
                "x".repeat(129 * 1024)
            ),
        )
        .unwrap();
        std::fs::write(
            git.dir.join("a.ts"),
            format!(
                "// job\nbook('list');\n// {}\n/* example */ book('list');\n",
                "x".repeat(129 * 1024)
            ),
        )
        .unwrap();
        std::fs::write(git.dir.join("b.ts"), "// job\nbook('list');\n").unwrap();
        std::fs::write(
            git.dir.join("bb.ts"),
            "// job\n/* book('list') */ book('list');\n",
        )
        .unwrap();
        std::fs::write(git.dir.join("c.ts"), "/* notes\n// */ book('list');\n").unwrap();
        std::fs::write(
            git.dir.join("d.ts"),
            "const note = `example\n// ${run(['book', 'list'])}`;\n",
        )
        .unwrap();
        std::fs::write(
            git.dir.join("e.ts"),
            "/* notes\n// */ const ok = /[//]/.test(value) && book('list');\n",
        )
        .unwrap();
        commit_files(&git);
        let output = find(&git, "-book list\n+book list --long", &[]).unwrap();
        assert_eq!(
            output.lines().skip(1).collect::<Vec<_>>(),
            [
                "a.ts:2:book('list');",
                "b.ts:2:book('list');",
                "bb.ts:2:/* book('list') */ book('list');",
                "c.ts:2:// */ book('list');",
                "d.ts:2:// ${run(['book', 'list'])}`;",
                "e.ts:2:// */ const ok = /[//]/.test(value) && book('list');",
            ]
        );
    }

    #[test]
    fn unused_verification_budget_reaches_later_commands() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        // These grep matches exceed 64 KiB but need no source verification.
        std::fs::write(git.dir.join("a.ts"), "// book list\n".repeat(2500)).unwrap();
        std::fs::write(git.dir.join("z.sh"), "# job\nbook list\n").unwrap();
        commit_files(&git);
        let patch = "-book list\n+book list --long";
        let output = find(&git, patch, &[]).unwrap();
        assert_eq!(
            output.lines().skip(1).collect::<Vec<_>>(),
            ["z.sh:2:book list"]
        );

        // A small earlier verification and later wrapper also fit.
        std::fs::write(git.dir.join("0.js"), "// job\nbook('list');\n").unwrap();
        std::fs::write(git.dir.join("b.ts"), "// job\nbook('list');\n").unwrap();
        commit_files(&git);
        let output = find(&git, patch, &[]).unwrap();
        assert_eq!(
            output.lines().skip(1).collect::<Vec<_>>(),
            [
                "0.js:2:book('list');",
                "b.ts:2:book('list');",
                "z.sh:2:book list"
            ]
        );
    }

    #[test]
    fn failed_blob_verification_preserves_queued_and_later_grep_hits() {
        let temp = tempfile::tempdir().unwrap();
        let patterns = Patterns {
            bare: "book list".into(),
            wrappers: ["book('list')".into(), "book(\"list\")".into()],
            argv: ["['book', 'list']".into(), "[\"book\", \"list\"]".into()],
            tool_len: 4,
        };
        // A valid grep path whose blob cannot be resolved. The shell hit
        // is queued, and the last caller needs a second batch from grep.
        let mut input = b"HEAD:a.ts\x002\x00book('list');\nHEAD:b.sh\x001\x00book list\nHEAD:c.ts\x001\x00// book list ".to_vec();
        input.resize(64 * 1024 - 1, b'x');
        input.extend_from_slice(b"\nHEAD:z.js\x001\x00book('list');\n");
        for bin in ["git", "missing-kansa-git-binary"] {
            let git = Repo {
                bin,
                dir: temp.path(),
            };
            let (rows, _) = patterns
                .collect(
                    &git,
                    &BTreeSet::new(),
                    io::Cursor::new(input.clone()),
                    Instant::now(),
                )
                .unwrap();
            assert_eq!(rows, ["b.sh:1:book list", "z.js:1:book('list');"], "{bin}");
        }
    }

    #[test]
    fn grep_rejects_invalid_path_bytes_without_losing_other_rows() {
        let input = b"HEAD:a\xff.ts\x002\x00book('list');\nHEAD:b\xff.sh\x001\x00book list\nHEAD:c\xef\xbf\xbd.js\x001\x00book('list'); // \xff\n";
        let mut grep = Grep {
            input: &input[..],
            queued: VecDeque::new(),
            partial: Vec::new(),
            eof: false,
        };
        let mut left = 128 * 1024;
        assert_eq!(
            grep.next(&mut left).unwrap(),
            Some((
                "c\u{fffd}.js".to_owned(),
                1,
                "book('list'); // \u{fffd}".to_owned()
            ))
        );
        assert_eq!(grep.next(&mut left).unwrap(), None);
        assert_eq!(left, 128 * 1024 - input.len());
    }

    #[test]
    fn a_file_split_between_grep_batches_needs_only_one_verification_prefix() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        // The first batch ends after a hit inside a block comment. Reading
        // the 40 KiB prefix twice would leave no room for the real caller.
        let prefix = "HEAD:a.ts:1:// book list \nHEAD:b.ts:3:book('list');\n";
        let pad = "x".repeat(64 * 1024 - prefix.len());
        std::fs::write(git.dir.join("a.ts"), format!("// book list {pad}\n")).unwrap();
        std::fs::write(
            git.dir.join("b.ts"),
            format!(
                "// {}\n/* notes\nbook('list');\n*/\nbook('list');\n",
                "x".repeat(40 * 1024)
            ),
        )
        .unwrap();
        std::fs::write(git.dir.join("c.ts"), "// job\nbook('list');\n").unwrap();
        // The second batch, read during b.ts verification, must still count.
        // Without its 7 KiB of noise the 18 KiB prefix of d.ts would fit.
        std::fs::write(
            git.dir.join("d.ts"),
            format!("// {}\nbook('list');\n", "x".repeat(18 * 1024)),
        )
        .unwrap();
        std::fs::write(
            git.dir.join("e.sh"),
            format!("# book list {}\nbook list\n", "x".repeat(7 * 1024)),
        )
        .unwrap();
        commit_files(&git);
        let output = find(&git, "-book list\n+book list --long", &[]).unwrap();
        assert_eq!(
            output.lines().skip(1).collect::<Vec<_>>(),
            [
                "b.ts:5:book('list');",
                "c.ts:2:book('list');",
                "e.sh:2:book list"
            ]
        );
    }

    #[test]
    fn grep_batches_preserve_split_rows_and_deduplicate_files() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        // Position the first batch boundary inside the UTF-8 text of the
        // third matching line. The last file spans multiple batches.
        let prefix =
            "HEAD:a.sh:1:book list\nHEAD:a.sh:2:# book list \nHEAD:b.ts:1:book('list'); // caf";
        let pad = "x".repeat(64 * 1024 - prefix.len() - 1);
        std::fs::write(
            git.dir.join("a.sh"),
            format!("book list\n# book list {pad}\n"),
        )
        .unwrap();
        std::fs::write(git.dir.join("b.ts"), "book('list'); // café\n").unwrap();
        std::fs::write(git.dir.join("c.sh"), "book list\n".repeat(3000)).unwrap();
        commit_files(&git);
        let output = find(&git, "-book list\n+book list --long", &[]).unwrap();
        assert_eq!(
            output.lines().skip(1).collect::<Vec<_>>(),
            [
                "a.sh:1:book list",
                "b.ts:1:book('list'); // café",
                "c.sh:1:book list"
            ]
        );
    }

    #[test]
    fn noisy_grep_keeps_earlier_callers_and_excludes_changed_paths_literally() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        for path in ["a.ts", "m1.ts", "z.ts"] {
            std::fs::write(git.dir.join(path), "// job\nbook('list');\n").unwrap();
        }
        std::fs::write(git.dir.join("m[1].ts"), "// book list\n".repeat(9000)).unwrap();
        commit_files(&git);
        let patch = "-book list\n+book list --long";
        let noisy = find(&git, patch, &[]).unwrap();
        assert!(noisy.contains("a.ts:2:book('list');"), "{noisy}");
        // Excluding a changed file must also free grep space for later paths.
        // Brackets in the changed path must not match its unchanged neighbor.
        let changed = find(&git, patch, &["m[1].ts".into()]).unwrap();
        assert_eq!(
            changed.lines().skip(1).collect::<Vec<_>>(),
            [
                "a.ts:2:book('list');",
                "m1.ts:2:book('list');",
                "z.ts:2:book('list');",
            ]
        );
    }

    #[test]
    fn command_search_shares_grep_and_blob_bytes_and_stops_at_relevant_lines() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        // The tails exceed the budget together. Neither contains a wrapper.
        for path in ["a.ts", "b.ts"] {
            std::fs::write(
                git.dir.join(path),
                format!(
                    "// job\nbook('list');\n// {}\n// book list\n",
                    "x".repeat(80 * 1024)
                ),
            )
            .unwrap();
        }
        // Both prefixes and the buffered tails fit without the grep output.
        std::fs::write(git.dir.join("notes.ts"), "// book list\n".repeat(256)).unwrap();
        for path in ["c.ts", "d.ts"] {
            std::fs::write(
                git.dir.join(path),
                format!("// {}\nbook('list');", "x".repeat(64 * 1024 - 1024)),
            )
            .unwrap();
        }
        // Once the prefix budget is gone, grep still establishes line one.
        std::fs::write(git.dir.join("e.ts"), "book('list');\nbook('list');\n").unwrap();
        commit_files(&git);
        let output = find(&git, "-book list\n+book list --long", &[]).unwrap();
        assert_eq!(
            output.lines().skip(1).collect::<Vec<_>>(),
            [
                "a.ts:2:book('list');",
                "b.ts:2:book('list');",
                "c.ts:2:book('list');",
                "e.ts:1:book('list');",
            ]
        );
    }

    #[test]
    fn ordinary_comments_after_wrapped_conditions_still_skip_source_reads() {
        let pattern = "['parcel', 'pack']";
        for prefix in [
            ") // docs / ",
            "  enabled) /* ",
            "  check(flag)) // ",
            "  check(flag)) /* old */ // ",
            "/* old */ /* more */ /* ",
            "// */ // ",
        ] {
            let text = format!("{prefix}{pattern}");
            assert!(!array_candidate(&text, "task.js", pattern), "{text}");
        }
    }

    #[test]
    fn dart_commands_after_multiline_interpolations_survive_comment_prefiltering() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        for (path, quote, call) in [
            ("a.dart", "'", "parcel('pack');"),
            ("b.dart", "\"", "run(['parcel', 'pack']);"),
        ] {
            let source = format!(
                "final url = {quote}${{scheme(\n  env\n)}}://host{quote}; {call}\n// {call}\n"
            );
            std::fs::write(git.dir.join(path), source).unwrap();
        }
        commit_files(&git);
        let output = find(&git, "-parcel pack\n+parcel pack --receipt", &[]).unwrap();
        assert_eq!(
            output.lines().skip(1).collect::<Vec<_>>(),
            [
                "a.dart:3:)}://host'; parcel('pack');",
                r#"b.dart:3:)}://host"; run(['parcel', 'pack']);"#
            ]
        );
    }

    #[test]
    fn opening_backtick_with_semicolon_hides_examples_before_real_commands() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        for (path, source) in [
            (
                "a.js",
                "const example =\n`;\nbook('list');\n`;\nbook('list');\n",
            ),
            ("b.ts", "`;\nrun(['book', 'list']);\n`;\n"),
        ] {
            std::fs::write(git.dir.join(path), source).unwrap();
        }
        commit_files(&git);
        let output = find(&git, "-book list\n+book list --long", &[]).unwrap();
        assert_eq!(
            output.lines().skip(1).collect::<Vec<_>>(),
            ["a.js:5:book('list');"]
        );
    }

    #[test]
    fn multiline_js_regex_context_preserves_command_arrays_and_wrappers() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        for (path, source) in [
            (
                "block.js",
                "if (ready) { setup(); } /[/*]/.test(path);\nparcel('pack');",
            ),
            (
                "condition.ts",
                "if (\n  enabled\n) /[/*]/.test(value) && parcel('pack');",
            ),
            (
                "division.js",
                "const ratio = total\n  / count && /[/*]/.test(value) && run(['parcel', 'pack']);",
            ),
            (
                "nested.ts",
                "if (\n  check(value)) /[//]/.test(value) && parcel('pack');",
            ),
            (
                "inert.js",
                "if (\n  enabled\n) /[/*]/.test(value); // run(['parcel', 'pack']);",
            ),
        ] {
            std::fs::write(git.dir.join(path), source).unwrap();
        }
        commit_files(&git);
        let output = find(&git, "-parcel pack\n+parcel pack --receipt", &[]).unwrap();
        assert_eq!(
            output.lines().skip(1).collect::<Vec<_>>(),
            [
                "block.js:2:parcel('pack');",
                "condition.ts:3:) /[/*]/.test(value) && parcel('pack');",
                "division.js:2:/ count && /[/*]/.test(value) && run(['parcel', 'pack']);",
                "nested.ts:2:check(value)) /[//]/.test(value) && parcel('pack');",
            ]
        );
    }

    #[test]
    fn inert_arrays_leave_budget_for_real_commands_and_interpolations() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        std::fs::write(
            git.dir.join("a.ts"),
            format!("// {}\n/* ['parcel', 'pack'] */\n", "x".repeat(129 * 1024)),
        )
        .unwrap();
        for path in ["ab.ts", "ab.js"] {
            std::fs::write(
                git.dir.join(path),
                format!(
                    "// {}\nfunction help() {{ /* ['parcel', 'pack'] */ }}\n",
                    "x".repeat(129 * 1024)
                ),
            )
            .unwrap();
        }
        for (path, example) in [
            ("ac.ts", r#"const help = "run(['parcel', 'pack'])";"#),
            ("ad.js", r#"const help = 'run(["parcel", "pack"])';"#),
            ("ae.ts", "const help = `run(['parcel', 'pack'])`;"),
            ("af.dart", r#"final help = "run(['parcel', 'pack'])";"#),
            ("ag.ts", r#"const help = "inspect(['parcel', 'pack'])";"#),
            ("ah.ts", r#"const help = "['parcel', 'pack']";"#),
        ] {
            std::fs::write(
                git.dir.join(path),
                format!("// {}\n{example}\n", "x".repeat(129 * 1024)),
            )
            .unwrap();
        }
        for (path, source) in [
            ("b.ts", "// job\nparcel('pack');"),
            ("c.ts", "/* docs\n// */ run(['parcel', 'pack']);"),
            (
                "d.ts",
                "const note = `\n/* ${run(['parcel', 'pack'])} */\n`;",
            ),
            ("e.ts", "/* ['parcel', 'pack'] */ run(['parcel', 'pack']);"),
            (
                "f.ts",
                "const note = \"example\\\n// note\"; run(['parcel', 'pack']);",
            ),
            (
                "g.ts",
                "const ratio = total\n/ run(['parcel', 'pack']) / 2;",
            ),
        ] {
            std::fs::write(git.dir.join(path), source).unwrap();
        }
        commit_files(&git);
        let output = find(&git, "-parcel pack\n+parcel pack --receipt", &[]).unwrap();
        assert_eq!(
            output.lines().skip(1).collect::<Vec<_>>(),
            [
                "b.ts:2:parcel('pack');",
                "c.ts:2:// */ run(['parcel', 'pack']);",
                "d.ts:2:/* ${run(['parcel', 'pack'])} */",
                "e.ts:1:/* ['parcel', 'pack'] */ run(['parcel', 'pack']);",
                "f.ts:2:// note\"; run(['parcel', 'pack']);",
                "g.ts:2:/ run(['parcel', 'pack']) / 2;",
            ]
        );
    }

    #[test]
    fn command_arrays_following_multiline_literal_operators_reach_head_verification() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        let mut expected = Vec::new();
        for (path, operator) in [
            ("a.ts", "as const;"),
            ("b.ts", "satisfies string;"),
            ("c.js", "in"),
            ("d.js", "instanceof"),
        ] {
            let line = format!("end` {operator} run(['parcel', 'pack']); log(`done`);");
            std::fs::write(git.dir.join(path), format!("const note = `start\n{line}\n")).unwrap();
            expected.push(format!("{path}:2:{line}"));
        }
        commit_files(&git);
        let output = find(&git, "-parcel pack\n+parcel pack --receipt", &[]).unwrap();
        assert_eq!(output.lines().skip(1).collect::<Vec<_>>(), expected);
    }

    #[test]
    fn array_prefilter_preserves_ambiguous_closers_and_interpolations() {
        let pattern = "['parcel', 'pack']";
        for (path, text) in [
            ("job.ts", r#"end"; run(['parcel', 'pack']); log("done");"#),
            ("job.js", "end` && run(['parcel', 'pack']) && `done`;"),
            (
                "job.ts",
                r#"text " */ run(['parcel', 'pack']); log("done");"#,
            ),
            ("job.js", r#"example " ${run(['parcel', 'pack'])} "`"#),
            ("job.dart", r#"final s = "${run(['parcel', 'pack'])}";"#),
        ] {
            assert!(array_candidate(text, path, pattern), "{text}");
        }
    }

    #[test]
    fn command_arguments_must_be_in_the_executable_array() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        std::fs::write(
            git.dir.join("example.ts"),
            "const help = `['parcel', 'pack'] ${JSON.stringify(['x', 'y'])}`;\nrun(['parcel', 'pack']);\n",
        )
        .unwrap();
        std::fs::write(
            git.dir.join("job.js"),
            "const help = `['parcel', 'pack'] ${run(['parcel', 'pack'])}`;\n",
        )
        .unwrap();
        std::fs::write(
            git.dir.join("link.js"),
            "const doc = <p>\nSee https://docs.example <b>run(['parcel', 'pack'])</b>\nSee https://docs.example</p> && run(['parcel', 'pack']);\n",
        )
        .unwrap();
        std::fs::write(
            git.dir.join("notes.ts"),
            "const help = `\n${run(['x', 'y'])} ['parcel', 'pack']`;\n",
        )
        .unwrap();
        commit_files(&git);
        let output = find(&git, "-parcel pack\n+parcel pack --receipt", &[]).unwrap();
        assert_eq!(
            output.lines().skip(1).collect::<Vec<_>>(),
            [
                "example.ts:2:run(['parcel', 'pack']);",
                "job.js:1:const help = `['parcel', 'pack'] ${run(['parcel', 'pack'])}`;",
                "link.js:3:See https://docs.example</p> && run(['parcel', 'pack']);",
            ]
        );
    }

    #[test]
    fn comments_at_head_do_not_displace_the_first_real_command() {
        let temp = tempfile::tempdir().unwrap();
        let git = Repo {
            bin: "git",
            dir: temp.path(),
        };
        git.read(&["init", "-q"]).unwrap();
        let caller = git.dir.join("caller.dart");
        std::fs::write(
            &caller,
            "/* outer\n/* example */ parcel('pack');\n*/\nparcel('pack');\nparcel('pack');\n",
        )
        .unwrap();
        std::fs::write(
            git.dir.join("job.ts"),
            "/* example\nrun(['parcel', 'pack']);\n*/ run(['parcel', 'pack']);\n",
        )
        .unwrap();
        // The grep hit fits, but the prefix available to recover its state does not.
        std::fs::write(
            git.dir.join("long.ts"),
            format!("/* {}\nparcel('pack');\n*/\n", "x".repeat(128 * 1024)),
        )
        .unwrap();
        std::fs::write(git.dir.join("before.ts"), "parcel('pack') /* legacy */;\n").unwrap();
        commit_files(&git);
        std::fs::write(caller, "parcel('pack');\n").unwrap();

        let output = find(&git, "-parcel pack\n+parcel pack --receipt", &[]).unwrap();
        assert_eq!(
            output.lines().skip(1).collect::<Vec<_>>(),
            [
                "before.ts:1:parcel('pack') /* legacy */;",
                "caller.dart:4:parcel('pack');",
                "job.ts:3:*/ run(['parcel', 'pack']);"
            ]
        );
    }

    #[test]
    fn require_a_specific_invocation_and_an_isolated_flag_change() {
        assert!(change("-book list", "+book list --long").is_some());
        assert!(change("-run \"book list\"", "+run \"book list --long\"").is_some());
        for new in [
            "+book list --long=1",
            "+book list --long --all",
            "+book lists --long",
            "+book list --long; echo",
            "+book list --长",
        ] {
            assert!(change("-book list", new).is_none());
        }
    }
}
