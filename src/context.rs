//! Small, inspectable leads from history. No hosted index or embeddings.
//! Prefer the base branch for intent, and the actual PR head for references.
mod commands;
mod manifests;
mod ownership;
mod references;
use anyhow::{ensure, Context, Result};
use references::symbols;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

struct Repo<'a> {
    bin: &'a str,
    dir: &'a Path,
}

impl Repo<'_> {
    fn read(&self, args: &[&str]) -> Result<String> {
        self.read_prefix(args).map(|r| r.0)
    }

    fn read_prefix(&self, args: &[&str]) -> Result<(String, bool)> {
        self.read_with_timeout(args, Duration::from_secs(20))
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(self.bin);
        command
            .current_dir(self.dir)
            // Grep callers use fixed globs and literal exclusions.
            .args((args[0] != "grep").then_some("--literal-pathspecs"))
            .args(args)
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_OPTIONAL_LOCKS", "0");
        command
    }

    fn read_with_timeout(&self, args: &[&str], timeout: Duration) -> Result<(String, bool)> {
        let (mut bytes, truncated) = self.read_raw(args, timeout)?;
        if truncated {
            bytes.truncate(bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1));
        }
        Ok((String::from_utf8_lossy(&bytes).into_owned(), truncated))
    }

    fn read_raw(&self, args: &[&str], timeout: Duration) -> Result<(Vec<u8>, bool)> {
        let (output, truncated) =
            crate::process::prefix(&mut self.command(args), timeout, 128 * 1024)?;
        let status = output.status;
        ensure!(
            truncated || status.success() || (args[0] == "grep" && status.code() == Some(1)),
            "git {} failed while gathering repository context",
            args[0]
        );
        Ok((output.stdout, truncated))
    }
}

fn split_field(bytes: &[u8], delimiter: u8) -> Option<(&[u8], &[u8])> {
    let end = bytes.iter().position(|&b| b == delimiter)?;
    Some((&bytes[..end], &bytes[end + 1..]))
}

// Git grep -n -z separates paths and numbers with NUL. Only source text
// ends at a newline. Leave any partial record for the next batch.
fn grep_rows<'a, 'b>(
    hits: &'b mut &'a [u8],
    eof: bool,
) -> impl Iterator<Item = (&'a str, u32, Cow<'a, str>)> + 'b {
    std::iter::from_fn(move || loop {
        let (path, rest) = split_field(hits, 0)?;
        let (number, rest) = split_field(rest, 0)?;
        let (text, next) = split_field(rest, b'\n').or_else(|| eof.then_some((rest, &[][..])))?;
        *hits = next;

        // Lossy path decoding could select a different blob at HEAD.
        let Some(path) = path
            .strip_prefix(b"HEAD:")
            .and_then(|p| std::str::from_utf8(p).ok())
        else {
            continue;
        };
        let Some(number) = std::str::from_utf8(number)
            .ok()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let text = String::from_utf8_lossy(text.strip_suffix(b"\r").unwrap_or(text));
        if number > 0
            && !path.is_empty()
            && !path.chars().any(char::is_control)
            && text.len() <= 2048
        {
            return Some((path, number, text));
        }
    })
}

// Bound the work spent reconstructing multiline state outside changed hunks.
// Read committed blobs only, never the working tree.
pub fn hunk_prefixes<'a>(bin: &'a str, dir: &'a Path) -> impl FnMut(&str) -> Option<String> + 'a {
    let repo = Repo { bin, dir };
    let start = std::time::Instant::now();
    let mut remaining = 16usize;
    move |path| {
        remaining = remaining.checked_sub(1)?;
        let timeout = Duration::from_secs(3).checked_sub(start.elapsed())?;
        repo.read_with_timeout(&["cat-file", "blob", &format!("HEAD:{path}")], timeout)
            .ok()
            .map(|(source, _)| source)
    }
}

pub fn ownership_hint(bin: &str, dir: &Path, patch: &crate::diff::DiffMap) -> Option<String> {
    ownership::inspect(&Repo { bin, dir }, patch)
}

/// A contiguous prefix for relocation and a sparse set of exact locations.
/// A sparse read never establishes that a quote is unique in the file.
#[derive(Default)]
pub struct Source {
    pub prefix: String,
    pub truncated: bool,
    pub cited: BTreeMap<u32, String>,
}

impl Source {
    pub fn line(&self, number: u32) -> Option<&str> {
        self.cited
            .get(&number)
            .map(String::as_str)
            .or_else(|| self.prefix.lines().nth(number.checked_sub(1)? as usize))
    }
}

fn read_source(mut input: impl Read, requested: BTreeSet<u32>) -> io::Result<(Source, bool)> {
    const LIMIT: usize = 128 * 1024;
    let mut bytes = Vec::new();
    input
        .by_ref()
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() <= LIMIT {
        return Ok((
            Source {
                prefix: String::from_utf8_lossy(&bytes).into_owned(),
                ..Source::default()
            },
            false,
        ));
    }

    // Start the stream at the last complete line boundary. The prefix may
    // end in the middle of a multibyte character or a CRLF pair.
    let end = bytes[..LIMIT]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |i| i + 1);
    let mut source = Source {
        prefix: String::from_utf8_lossy(&bytes[..end]).into_owned(),
        truncated: true,
        cited: BTreeMap::new(),
    };
    let mut current = source.prefix.lines().count() as u32;
    let mut tail = BufReader::new(bytes[end..].chain(input));
    for number in requested {
        if number <= current {
            continue;
        }
        while current < number - 1 {
            if tail.skip_until(b'\n')? == 0 {
                return Ok((source, false));
            }
            current += 1;
        }
        // Bound each retained line too. Never verify a partial quotation.
        let mut line = Vec::new();
        let len = tail
            .by_ref()
            .take(LIMIT as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if len == 0 {
            return Ok((source, false));
        }
        let terminated = line.ends_with(b"\n");
        if len > LIMIT {
            if !terminated {
                tail.skip_until(b'\n')?;
            }
        } else {
            if let Ok(text) = std::str::from_utf8(&line) {
                if let Some(value) = text.lines().next() {
                    source.cited.insert(number, value.to_owned());
                }
            }
            // An unterminated line is only complete if Git exited successfully.
            if !terminated {
                return Ok((source, false));
            }
        }
        current = number;
    }
    Ok((source, true))
}

pub fn source(bin: &str, dir: &Path, path: &str, lines: BTreeSet<u32>) -> Result<Source> {
    let (status, source, _, stopped) = crate::process::capture_with(
        Command::new(bin)
            .current_dir(dir)
            .args([
                "--literal-pathspecs",
                "cat-file",
                "blob",
                &format!("HEAD:{path}"),
            ])
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_OPTIONAL_LOCKS", "0"),
        None,
        Duration::from_secs(20),
        move |input| read_source(input, lines),
    )?;
    ensure!(
        stopped || status.success(),
        "git cat-file failed for {path}"
    );
    Ok(source)
}

fn clipped(line: &str, n: usize) -> String {
    line.chars().filter(|c| !c.is_control()).take(n).collect()
}

// Compare the PR's old paths to the earlier commit's new paths. This
// keeps a rename in the PR connected to the file it replaced.
fn for_each_edit<'a>(diff: &'a str, additions: bool, mut visit: impl FnMut(&str, u32, &'a str)) {
    use crate::diff::{clean_diff_path, Hunk};
    let (header, prefix, sign) = if additions {
        ("+++ ", "b/", '+')
    } else {
        ("--- ", "a/", '-')
    };
    let mut path: Option<String> = None;
    let mut hunk: Option<Hunk> = None;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            path = None;
            hunk = None;
        } else if line.starts_with("@@ ") {
            hunk = Hunk::parse(line);
        } else if let Some(active) = hunk.as_mut().filter(|h| !h.done()) {
            let old_line = active.next_old;
            active.consume(line);
            if let (Some(file), Some(text)) = (&path, line.strip_prefix(sign)) {
                let text = text.trim();
                if text.len() >= 12 && text.chars().any(char::is_alphabetic) {
                    visit(file, old_line, text);
                }
            }
        } else if let Some(raw) = line.strip_prefix(header) {
            path = clean_diff_path(raw, prefix);
        }
    }
}

fn removed_lines(patch: &str) -> BTreeMap<String, BTreeSet<&str>> {
    let mut result = BTreeMap::<String, BTreeSet<&str>>::new();
    for_each_edit(patch, false, |file, _, line| {
        result.entry(file.to_owned()).or_default().insert(line);
    });
    result
}

fn restored_lines(removed: &BTreeMap<String, BTreeSet<&str>>, prior: &str) -> Vec<String> {
    // Walk additions in source order so adjacent statements stay readable.
    let mut matches = Vec::new();
    for_each_edit(prior, true, |path, _, line| {
        if matches.len() < 4 && removed.get(path).is_some_and(|lines| lines.contains(line)) {
            let entry = format!("{} | {}", clipped(path, 160), clipped(line, 180));
            if !matches.contains(&entry) {
                matches.push(entry);
            }
        }
    });
    matches
}

// A hot file can have years of edits after the change that explains a guard.
// Only spend this budget when the short history missed the removed code.
fn older_origin(git: &Repo<'_>, base: &str, patch: &str, paths: &[&str]) -> Option<String> {
    let mut candidate = None;
    let mut found_guard = false;
    for_each_edit(patch, false, |path, number, text| {
        if found_guard
            || !paths.contains(&path)
            || ["#", "//", "/*", "* "]
                .iter()
                .any(|prefix| text.starts_with(prefix))
        {
            return;
        }
        let condition = text
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|word| {
                matches!(
                    word,
                    "if" | "unless" | "guard" | "except" | "catch" | "case" | "while"
                )
            });
        if candidate.is_none() || condition {
            found_guard = condition;
            candidate = Some((path.to_owned(), number, text));
        }
    });
    let (path, number, text) = candidate?;
    let start = std::time::Instant::now();
    let budget = Duration::from_secs(2);
    let (ancestor, _) = git
        .read_with_timeout(&["merge-base", base, "HEAD"], budget)
        .ok()?;
    let (output, truncated) = git
        .read_with_timeout(
            &[
                "blame",
                "--no-progress",
                "--no-textconv",
                "--porcelain",
                "-L",
                &format!("{number},{number}"),
                ancestor.trim(),
                "--",
                &path,
            ],
            budget.checked_sub(start.elapsed())?,
        )
        .ok()?;
    if truncated {
        return None;
    }
    origin_evidence(&output, &path, number, text)
}

fn origin_evidence(output: &str, path: &str, number: u32, text: &str) -> Option<String> {
    let mut header = output.lines().next()?.split_whitespace();
    let sha = header.next()?;
    // Boundary commits can be an artifact of shallow history. A mismatch
    // between Git and the patch is also reason to omit this lead entirely.
    if !matches!(sha.len(), 40 | 64)
        || !sha.bytes().all(|b| b.is_ascii_hexdigit())
        || header.nth(1)?.parse::<u32>().ok()? != number
        || output.lines().any(|line| line == "boundary")
        || output.lines().last()?.strip_prefix('\t')?.trim() != text
    {
        return None;
    }
    let subject = output
        .lines()
        .find_map(|line| line.strip_prefix("summary "))?;
    Some(format!(
        "{} {}\n{}:{} | {}",
        &sha[..9],
        clipped(subject, 140),
        clipped(path, 160),
        number,
        clipped(text, 180)
    ))
}

pub fn inspect(
    bin: &str,
    dir: &Path,
    base: &str,
    paths: &[String],
    diff: Option<&str>,
) -> Result<String> {
    let git = Repo { bin, dir };
    let targets: Vec<_> = paths
        .iter()
        .filter(|p| !p.is_empty() && p.len() <= 400)
        .take(20)
        .map(String::as_str)
        .collect();
    ensure!(
        !targets.is_empty(),
        "Supply a repository-relative file path"
    );
    let mut args = vec![
        "log",
        "--no-show-signature",
        "--no-merges",
        "-n",
        "32",
        "--format=%H%x09%P%x09%s",
        base,
        "--",
    ];
    args.extend(&targets);
    let commits = git.read(&args).context("Reading base branch history")?;
    let mut commits: Vec<_> = commits
        .lines()
        .filter_map(|row| {
            let mut fields = row.splitn(3, '\t');
            let (sha, parents, subject) = (fields.next()?, fields.next()?, fields.next()?);
            if sha.len() < 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            // Git presents a shallow boundary as a root, so `show` would
            // attribute the whole snapshot to it. Only trust a parentless
            // log entry when the stored commit itself has no parent.
            if parents.is_empty() {
                let raw = git.read(&["cat-file", "commit", sha]).ok()?;
                if !raw.lines().nth(1)?.starts_with("author ") {
                    return None;
                }
            }
            Some((sha, subject))
        })
        .collect();
    commits.sort_by_key(|(_, msg)| {
        !msg.to_lowercase()
            .split(|c: char| !c.is_alphabetic())
            .any(|s| {
                matches!(
                    s,
                    "fix"
                        | "fixes"
                        | "regression"
                        | "prevent"
                        | "revert"
                        | "avoid"
                        | "bug"
                        | "restore"
                        | "preserve"
                )
            })
    });
    let more_history = commits.len() > 8;
    let mut history = Vec::new();
    let mut inverse = Vec::new();
    let removed = diff.map(removed_lines).unwrap_or_default();
    let mut related = BTreeMap::<String, usize>::new();
    for (sha, subject) in commits.into_iter().take(8) {
        let touched = git.read(&["diff-tree", "--no-commit-id", "--name-only", "-r", sha])?;
        let files: Vec<_> = touched.lines().collect();
        if files.len() > 30 {
            continue;
        }
        if !removed.is_empty() && inverse.len() < 3 {
            let mut show = vec![
                "show",
                "--format=",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "-U0",
                sha,
                "--",
            ];
            show.extend(&targets);
            let previous = git.read(&show)?;
            let overlap = restored_lines(&removed, &previous);
            if !overlap.is_empty() {
                inverse.push(format!(
                    "{} {}\n{}",
                    &sha[..9],
                    clipped(subject, 140),
                    overlap.join("\n")
                ));
            }
        }
        history.push(format!("{}  {}", &sha[..9], clipped(subject, 140)));
        for p in files
            .into_iter()
            .filter(|p| !targets.contains(p) && !p.ends_with(".lock") && p.len() < 160)
        {
            *related.entry(clipped(p, 160)).or_default() += 1;
        }
    }
    let mut related: Vec<_> = related.into_iter().collect();
    related.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    let mut lines = Vec::new();
    if let Ok(notes) = git
        .read(&["show", &format!("{base}:.kansa.md")])
        .or_else(|_| git.read(&["show", &format!("{base}:.verdict.md")]))
    {
        lines.push("Repository conventions from the base revision".into());
        lines.push(notes.chars().take(1800).collect());
    }
    if !inverse.is_empty() {
        lines.push("Lines introduced previously and removed in this diff".into());
        lines.extend(inverse);
    } else if more_history && !removed.is_empty() {
        if let Some(origin) = diff.and_then(|patch| older_origin(&git, base, patch, &targets)) {
            lines.push("Last change to a removed line at the merge base".into());
            lines.push(origin);
        }
    }
    if !history.is_empty() {
        lines.push("Earlier changes on the base branch".into());
        lines.extend(history);
    }
    if !related.is_empty() {
        lines.push("\nChanged alongside these files".into());
        lines.extend(related.iter().take(8).map(|(p, n)| format!("{n}×  {p}")));
    }

    let mut names = BTreeSet::new();
    if let Some(patch) = diff {
        if let Some(calls) = commands::find(&git, patch, paths) {
            lines.push(calls);
        }
        if let Some(ci) = manifests::find(&git, patch, paths) {
            lines.push(ci);
        }
        names = references::symbols_with_source(patch, "", hunk_prefixes(bin, dir));
    } else {
        for path in targets.iter().take(3) {
            let file = git
                .read(&["show", &format!("HEAD:{path}")])
                .context("Expected a tracked file relative to the repository root")?;
            names.extend(symbols(&file, path));
        }
    }
    let refs = references::find(&git, &targets, &names)?;
    if !refs.is_empty() {
        lines.push("\nPossible callers and tests at the reviewed commit".into());
        lines.extend(refs);
    }
    Ok(lines.join("\n"))
}

#[test]
fn grep_rows_keep_complete_records_and_validate_the_entire_path() {
    // A newline in a filename cannot introduce a second HEAD: record.
    let mut bytes = b"HEAD:bad\nHEAD:fake.ts\x001\x00Checkout();\n".to_vec();
    let complete = "HEAD:src/界:view.ts\x0012\x00Checkout();\r\n".as_bytes();
    bytes.extend_from_slice(complete);
    let last = b"HEAD:next.ts\x002\x00Checkout(); // \xff";
    bytes.extend_from_slice(last);
    let mut input = bytes.as_slice();
    let rows: Vec<_> = grep_rows(&mut input, false).collect();
    assert_eq!(rows, [("src/界:view.ts", 12, Cow::Borrowed("Checkout();"))]);
    assert_eq!(input, last);
    let rows: Vec<_> = grep_rows(&mut input, true).collect();
    assert_eq!(
        rows,
        [("next.ts", 2, Cow::Borrowed("Checkout(); // \u{fffd}"))]
    );
    assert!(input.is_empty());

    // A batch boundary may also split a path, line number or UTF-8 sequence.
    for split in 0..complete.len() {
        let mut part = &complete[..split];
        assert!(grep_rows(&mut part, false).next().is_none());
        assert_eq!(part, &complete[..split]);
    }
}

#[cfg(unix)]
#[test]
fn lossy_grep_paths_cannot_borrow_evidence_from_another_file() {
    use std::os::unix::fs::PermissionsExt;

    // Produce raw Git records without requiring the local filesystem to
    // support a filename containing an invalid UTF-8 byte.
    let temp = tempfile::tempdir().unwrap();
    let bin = temp.path().join("git");
    std::fs::write(
        &bin,
        r#"#!/bin/sh
case "$*" in
    "grep "*Checkout*)
        printf 'HEAD:a\200.ts\000%s\000log("Checkout()");\n' 2
        printf 'HEAD:a�.ts\000%s\000Checkout();\n' 2 ;;
    "grep "*pnpm*)
        printf 'HEAD:Dockerfile\200\000%s\000RUN pnpm wrong\n' 1
        printf 'HEAD:Dockerfile�\000%s\000RUN pnpm install\n' 1 ;;
    "--literal-pathspecs cat-file blob HEAD:a�.ts")
        printf '// job\nCheckout();\n' ;;
    *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    let git = Repo {
        bin: bin.to_str().unwrap(),
        dir: temp.path(),
    };
    let names = BTreeSet::from(["Checkout".to_owned()]);
    assert_eq!(
        references::find(&git, &["model.ts"], &names).unwrap(),
        ["a�.ts:2:Checkout();"]
    );
    let ci = manifests::find(
        &git,
        "+++ b/package.json\n+pnpm\n",
        &["package.json".into()],
    )
    .unwrap();
    assert_eq!(ci.lines().last(), Some("Dockerfile�:1:RUN pnpm install"));
}

#[test]
fn finds_function_names_in_diff_hunk_headers() {
    let names = symbols(
        "@@ -4 +5 @@ async fn load_invoice(key: Key)\n-def take(pending):",
        "",
    );
    assert!(names.contains("load_invoice") && names.contains("take"));
}

#[test]
fn inverse_changes_need_substantive_exact_matches() {
    let old = "+++ b/ledger.rs\n@@ -0,0 +1,3 @@\n+   save_invoice(invoice)?;\n+}\n+other();";
    let removed = removed_lines(
        "--- a/ledger.rs\n+++ b/new.rs\n@@ -5,2 +4,0 @@\n-save_invoice(invoice)?;\n-}",
    );
    assert_eq!(
        restored_lines(&removed, old),
        vec!["ledger.rs | save_invoice(invoice)?;"]
    );
    assert!(restored_lines(&removed, &old.replace("ledger.rs", "other.rs")).is_empty());
    assert!(restored_lines(&removed, &old.replace("(invoice)", "(other)")).is_empty());
}

#[test]
fn inverse_changes_ignore_headers_and_duplicate_matches() {
    let patch = "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -2,3 +1,0 @@\n--- a/different-file.rs\n-save_invoice(invoice)?;\n-save_invoice(invoice)?;\n";
    let prior =
        "+++ b/src/a.rs\n@@ -0,0 +1,2 @@\n+save_invoice(invoice)?;\n+save_invoice(invoice)?;\n";
    let removed = removed_lines(patch);
    assert_eq!(
        restored_lines(&removed, prior),
        vec!["src/a.rs | save_invoice(invoice)?;"]
    );
    assert!(removed_lines("--- a/long_file_name.rs\n+++ b/long_file_name.rs\n").is_empty());
}

#[test]
fn earlier_fixes_keep_source_order() {
    let removed =
        removed_lines("--- a/jobs.rs\n@@ -1,2 +0,0 @@\n-write_changes();\n-advance_cursor();");
    let prior = "+++ b/jobs.rs\n@@ -0,0 +1,2 @@\n+write_changes();\n+advance_cursor();";
    assert_eq!(
        restored_lines(&removed, prior),
        ["jobs.rs | write_changes();", "jobs.rs | advance_cursor();"]
    );
}

#[test]
fn line_history_requires_the_exact_old_line_and_a_non_boundary_commit() {
    let line = "if pending: return None";
    let porcelain = format!(
        "{} 25 4 1\nauthor Example\nsummary Keep pending jobs queued\nfilename jobs.py\n\t    {line}\n",
        "a".repeat(40)
    );
    let check = |raw: &str| origin_evidence(raw, "jobs.py", 4, line);
    assert_eq!(
        check(&porcelain).unwrap(),
        "aaaaaaaaa Keep pending jobs queued\njobs.py:4 | if pending: return None"
    );
    for bad in [
        porcelain.replace(" 25 4 ", " 25 5 "),
        porcelain.replace("pending:", "ready:"),
        porcelain.replace("filename", "boundary\nfilename"),
        porcelain.replace("summary ", "missing "),
        porcelain.replace(&"a".repeat(40), "invalid"),
    ] {
        assert!(check(&bad).is_none());
    }
}

#[test]
fn reads_late_citations_without_retaining_intervening_source() {
    let mut data = "a\n".repeat(65535);
    data.push_str("aé\r\nline after split\r\n");
    data.push_str(&"uncited\n".repeat(60000));
    data.push_str("final line");
    let (source, stopped) =
        read_source(data.as_bytes(), [1, 65536, 65537, 125538, 125539].into()).unwrap();
    assert!(source.truncated && !stopped);
    assert_eq!(source.line(1), Some("a"));
    assert_eq!(source.line(65536), Some("aé"));
    assert_eq!(source.line(65537), Some("line after split"));
    assert_eq!(source.line(125538), Some("final line"));
    assert_eq!(source.line(125539), None);
    assert_eq!(source.cited.len(), 3);
}

#[test]
fn skips_oversize_lines_without_losing_the_next_location() {
    let data = format!("{}\nnext line\nignore me\n", "x".repeat(300000));
    let (source, stopped) = read_source(data.as_bytes(), [1, 2].into()).unwrap();
    assert!(stopped && source.truncated);
    assert_eq!(source.line(1), None);
    assert_eq!(source.line(2), Some("next line"));
    assert_eq!(source.line(3), None);
}
