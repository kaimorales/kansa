//! A command example that gains an option can leave callers behind in another
//! language. Look for exact, bare invocations, never execute the command.
use super::Repo;
use crate::investigations::{code_only_for, CodeMask, MaskedLine};
use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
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
    if prefix.contains("*/")
        || prefix.contains("${")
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
        before.trim_start().starts_with('/')
            || before.split(')').skip(1).any(|tail| {
                tail.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '!' | '+' | '-'))
                    .starts_with('/')
            })
    };
    match path.rsplit('.').next() {
        Some("rs" | "cc" | "cpp" | "cxx" | "hh" | "hpp" | "h" | "mm") => prefix.contains('"'),
        Some("swift") => prefix
            .split('\\')
            .skip(1)
            .any(|rest| rest.trim_start_matches('#').starts_with('(')),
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
    // A brace before the comment (e.g. a function body in JS) cannot
    // resume code inside it. Keep ambiguous markers after the first opener.
    let Some(open) = prefix
        .as_bytes()
        .windows(2)
        .position(|pair| matches!(pair, b"//" | b"/*"))
    else {
        return false;
    };
    if may_resume(path, &prefix[..open], &prefix[open..]) {
        return false;
    }
    // Include this occurrence but no later ones. The clean text retains
    // literals and regexes, whose interpretation can depend on earlier lines.
    !code_only_for(&text[..start + hit.len()], path)
        .clean
        .ends_with(hit)
}

// Scan the committed lines once, until the visitor has enough evidence or
// the last hit is reached. Charge buffered bytes even when stopping early.
pub(super) fn scan_head<T: Default + Send + 'static>(
    git: &Repo<'_>,
    group: &[(&str, u32, &str)],
    mut mask: CodeMask,
    mut visit: impl FnMut(&mut T, usize, MaskedLine) -> bool + Send + 'static,
    timeout: Duration,
    bytes_left: &mut usize,
) -> Option<T> {
    let budget = std::mem::take(bytes_left);
    let limit = budget.min(128 * 1024);
    if limit == 0 {
        return None;
    }
    let path = group[0].0;
    let targets: Vec<_> = group.iter().map(|&(_, number, _)| number).collect();
    let (status, (matched, used), _, stopped) = crate::process::capture_with(
        &mut git.command(&["cat-file", "blob", &format!("HEAD:{path}")]),
        None,
        timeout,
        move |input| {
            let mut reader = BufReader::with_capacity(512, input.take(limit as u64));
            let mut bytes = Vec::new();
            let mut stopped = true;
            let mut lookahead = 0;
            let mut matched = T::default();
            let mut candidate = 0;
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
                if number == targets[candidate] {
                    if visit(&mut matched, candidate, masked) {
                        break;
                    }
                    candidate += 1;
                    if candidate == targets.len() {
                        break;
                    }
                }
            }
            let used = limit - reader.get_ref().limit() as usize + lookahead;
            Ok(((matched, used), stopped))
        },
    )
    .ok()?;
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
    text.match_indices(pattern)
        .any(|(start, _)| !comment_only(path, text, start, pattern))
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

    fn verified(
        &self,
        git: &Repo<'_>,
        group: &[(&str, u32, &str)],
        start: Instant,
        bytes_left: &mut usize,
    ) -> Option<usize> {
        let (path, first, text) = group[0];
        // No preceding lines can affect a first-line match. Use grep directly,
        // even when later hits in the file would need an additional blob read.
        if shell(path) || (first == 1 && self.matches_call(code_only_for(text, path))) {
            return Some(0);
        }
        let skip = usize::from(first == 1);
        let group = &group[skip..];
        if group.is_empty() {
            return None;
        }
        let mask = CodeMask::new(path);
        let matched = if mask.has_block_comments() {
            let patterns = self.clone();
            scan_head(
                git,
                group,
                mask,
                move |matched: &mut Option<_>, index, line| {
                    *matched = patterns.matches_call(line).then_some(index);
                    matched.is_some()
                },
                TIMEOUT.checked_sub(start.elapsed())?,
                bytes_left,
            )?
        } else {
            group
                .iter()
                .position(|&(_, _, text)| self.matches_call(code_only_for(text, path)))
        };
        matched.map(|index| index + skip)
    }

    fn collect(
        &self,
        git: &Repo<'_>,
        changed: &BTreeSet<String>,
        mut input: impl Read,
        start: Instant,
    ) -> io::Result<(Vec<String>, bool)> {
        let mut rows = Vec::new();
        let mut seen = BTreeSet::new();
        let mut bytes_left = 128 * 1024usize;
        let mut bytes = Vec::new();
        while bytes_left > 0 && start.elapsed() < TIMEOUT {
            // Give earlier hits a chance to spend half the remaining budget on
            // verification. Return unused bytes to grep for the next batch.
            let limit = bytes_left.div_ceil(2);
            let used = input.by_ref().take(limit as u64).read_to_end(&mut bytes)?;
            bytes_left -= used;
            let eof = used < limit;
            // Carry a split row across batches, including partial UTF-8.
            let end = if eof {
                bytes.len()
            } else {
                bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1)
            };
            let hits = String::from_utf8_lossy(&bytes[..end]);
            let candidates: Vec<_> = super::grep_rows(&hits)
                .map(|(path, number, text)| (path, number, text.trim()))
                .filter(|(path, _, text)| {
                    path.len() + text.len() <= 200
                        && !text.chars().any(char::is_control)
                        && !changed.contains(*path)
                        && !seen.contains(*path)
                        && self.candidate(path, text)
                })
                .collect();
            for group in candidates.chunk_by(|a, b| a.0 == b.0) {
                if let Some(index) = self.verified(git, group, start, &mut bytes_left) {
                    let (path, number, text) = group[index];
                    rows.push(format!("{path}:{number}:{text}"));
                    seen.insert(path.to_owned());
                    if rows.len() == 6 {
                        return Ok((rows, true));
                    }
                }
            }
            if eof {
                return Ok((rows, false));
            }
            bytes.drain(..end);
        }
        Ok((rows, true))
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
        for prefix in [") // docs / ", "  enabled) /* ", "  check(flag)) // "] {
            let text = format!("{prefix}{pattern}");
            assert!(!array_candidate(&text, "task.js", pattern), "{text}");
        }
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
