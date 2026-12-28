//! Small, inspectable leads from history. No hosted index or embeddings.
//! Prefer the base branch for intent, and the actual PR head for references.
use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

struct Repo<'a> {
    bin: &'a str,
    dir: &'a Path,
}

impl Repo<'_> {
    fn read(&self, args: &[&str]) -> Result<String> {
        let mut child = Command::new(self.bin)
            .current_dir(self.dir)
            .arg("--literal-pathspecs")
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut bytes = Vec::new();
        let mut out = child.stdout.take().unwrap().take(128 * 1024);
        let read = out.read_to_end(&mut bytes);
        let truncated = out.limit() == 0;
        drop(out);
        if truncated || read.is_err() {
            let _ = child.kill();
        }
        let status = child.wait()?;
        read?;
        ensure!(
            truncated || status.success() || (args[0] == "grep" && status.code() == Some(1)),
            "git {} failed while gathering repository context",
            args[0]
        );
        if truncated {
            bytes.truncate(bytes.iter().rposition(|b| *b == b'\n').unwrap_or(0));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

pub fn source(bin: &str, dir: &Path, path: &str) -> Result<String> {
    Repo { bin, dir }.read(&["show", &format!("HEAD:{path}")])
}

fn symbols(text: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for line in text.lines() {
        let mut parts = line
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .filter(|s| !s.is_empty());
        if parts.any(|s| {
            matches!(
                s,
                "def"
                    | "fn"
                    | "function"
                    | "class"
                    | "func"
                    | "interface"
                    | "struct"
                    | "enum"
                    | "type"
                    | "const"
            )
        }) {
            if let Some(name) = parts.next().filter(|s| (4..=64).contains(&s.len())) {
                names.insert(name.to_string());
            }
        }
        if names.len() == 10 {
            break;
        }
    }
    names
}

fn clipped(line: &str, n: usize) -> String {
    line.chars().filter(|c| !c.is_control()).take(n).collect()
}

// Treat the inverse of an earlier edit as a lead. Enforce a minimum match
// to avoid making a story out of repeated braces or formatting.
fn restored_lines(patch: &str, prior: &str) -> Vec<String> {
    let removed: BTreeSet<_> = patch
        .lines()
        .filter_map(|l| l.strip_prefix('-'))
        .map(str::trim)
        .filter(|l| l.len() >= 12 && !l.starts_with("-- ") && l.chars().any(char::is_alphabetic))
        .collect();
    prior
        .lines()
        .filter_map(|l| l.strip_prefix('+'))
        .map(str::trim)
        .filter(|l| removed.contains(l))
        .take(4)
        .map(|l| clipped(l, 180))
        .collect()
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
        "--format=%H%x09%s",
        base,
        "--",
    ];
    args.extend(&targets);
    let commits = git.read(&args).context("Reading base branch history")?;
    let mut commits: Vec<_> = commits
        .lines()
        .filter_map(|s| s.split_once('\t'))
        .filter(|(sha, _)| sha.len() >= 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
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
    let mut history = Vec::new();
    let mut inverse = Vec::new();
    let mut related = BTreeMap::<String, usize>::new();
    for (sha, subject) in commits.into_iter().take(8) {
        let touched = git.read(&["diff-tree", "--no-commit-id", "--name-only", "-r", sha])?;
        let files: Vec<_> = touched.lines().collect();
        if files.len() > 30 {
            continue;
        }
        if let Some(patch) = diff.filter(|_| inverse.len() < 3) {
            let mut show = vec![
                "show",
                "--format=",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "-U0",
                sha,
                "--",
            ];
            show.extend(&targets);
            let previous = git.read(&show)?;
            let overlap = restored_lines(patch, &previous);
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
    if let Ok(notes) = git.read(&["show", &format!("{base}:.verdict.md")]) {
        lines.push("Repository conventions from the base revision".into());
        lines.push(notes.chars().take(1800).collect());
    }
    if !inverse.is_empty() {
        lines.push("Lines introduced previously and removed in this diff".into());
        lines.extend(inverse);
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
        names = symbols(patch);
    } else {
        for path in targets.iter().take(3) {
            let file = git
                .read(&["show", &format!("HEAD:{path}")])
                .context("Expected a tracked file relative to the repository root")?;
            names.extend(symbols(&file));
        }
    }
    if !names.is_empty() {
        let mut args = vec![
            "grep",
            "-n",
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
        let hits = git.read(&args)?;
        let mut counts = BTreeMap::new();
        let refs: Vec<_> = hits
            .lines()
            .filter_map(|line| line.strip_prefix("HEAD:"))
            .filter(|line| {
                let Some((file, _)) = line.split_once(':') else {
                    return false;
                };
                if targets.contains(&file)
                    || file.contains("vendor/")
                    || file.contains("node_modules/")
                    || file.ends_with(".lock")
                {
                    return false;
                }
                let n = counts.entry(file.to_string()).or_insert(0);
                *n += 1;
                *n <= 2
            })
            .take(12)
            .map(|line| clipped(line, 170))
            .collect();
        if !refs.is_empty() {
            lines.push("\nPossible callers and tests at the reviewed commit".into());
            lines.extend(refs);
        }
    }
    Ok(lines.join("\n"))
}

#[test]
fn finds_function_names_in_diff_hunk_headers() {
    let names = symbols("@@ -4 +5 @@ async fn load_invoice(key: Key)\n-def take(pending):");
    assert!(names.contains("load_invoice") && names.contains("take"));
}

#[test]
fn inverse_changes_need_substantive_exact_matches() {
    let old = "+   save_invoice(invoice)?;\n+}\n+other();";
    assert_eq!(
        restored_lines("-save_invoice(invoice)?;\n-}", old),
        vec!["save_invoice(invoice)?;"]
    );
    assert!(restored_lines("-save_invoice(other)?;\n-}", old).is_empty());
}
