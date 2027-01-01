//! A command example that gains an option can leave callers behind in another
//! language. Look for exact, bare invocations, never execute the command.
use super::Repo;
use crate::investigations::{code_only_for, CodeMask};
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
    args.extend([
        "HEAD",
        "--",
        "*.sh",
        "*.bash",
        "*.zsh",
        "*.py",
        "*.rb",
        "*.js",
        "*.ts",
        "*.dart",
        ":(exclude,glob)**/vendor/**",
        ":(exclude,glob)**/node_modules/**",
        ":(exclude,glob)**/*.min.*",
    ]);
    let budget = Duration::from_secs(3);
    let start = Instant::now();
    let (hits, _) = git.read_with_timeout(&args, budget).ok()?;
    let candidates: Vec<_> = super::grep_rows(&hits)
        .map(|(path, number, text)| (path, number, text.trim()))
        .filter(|(path, _, text)| {
            path.len() + text.len() <= 200
                && !text.chars().any(char::is_control)
                && !paths.iter().any(|p| p == path)
        })
        .collect();
    let mut rows = Vec::new();
    let masked_call = format!("{tool}(_)");
    for group in candidates.chunk_by(|a, b| a.0 == b.0) {
        let path = group[0].0;
        let shell = matches!(
            Path::new(path).extension().and_then(|ext| ext.to_str()),
            Some("sh" | "bash" | "zsh")
        );
        // Only shell scripts can match a plain command string.
        if !shell
            && !group.iter().any(|(_, _, text)| {
                wrappers
                    .iter()
                    .chain(&argv)
                    .any(|pattern| text.contains(pattern))
            })
        {
            continue;
        }
        // Git groups hits by file and line. Scan intervening lines once, so
        // an example inside a block comment cannot claim the file's only row.
        let mut mask = CodeMask::new(path);
        let source = if mask.has_block_comments() {
            let Some(remaining) = budget.checked_sub(start.elapsed()) else {
                break;
            };
            let Ok((source, _)) =
                git.read_with_timeout(&["cat-file", "blob", &format!("HEAD:{path}")], remaining)
            else {
                continue;
            };
            Some(source)
        } else {
            None
        };
        let mut lines = source
            .as_deref()
            .map(|file| file.lines().map(|line| mask.line(line)).enumerate());
        for &(_, number, text) in group {
            let masked = if let Some(lines) = &mut lines {
                let Some((_, line)) = lines.find(|(i, _)| *i + 1 == number as usize) else {
                    // A hit beyond the bounded prefix has unknown comment state.
                    break;
                };
                line
            } else {
                code_only_for(text, path)
            };
            let matched = if shell {
                text == bare
            } else {
                let statement = masked.clean.as_str();
                let call = wrappers.iter().any(|w| {
                    statement
                        .strip_suffix(';')
                        .unwrap_or(statement)
                        .strip_suffix(w)
                        .is_some_and(|s| s.is_empty() || s.ends_with([' ', '=', '.']))
                });
                (call && masked.code.contains(&masked_call))
                    || (argv.iter().any(|a| statement.contains(a))
                        && masked.code.contains("[_, _]"))
            };
            if matched {
                rows.push(format!("{path}:{number}:{text}"));
                break;
            }
        }
        if rows.len() == 6 {
            break;
        }
    }
    (!rows.is_empty()).then(|| format!(
        "An example added --{option} to `{bare}`. Possible bare calls at HEAD follow. Verify the actual default and what the caller needs.\n{}",
        rows.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        std::fs::write(caller, "parcel('pack');\n").unwrap();

        let output = find(&git, "-parcel pack\n+parcel pack --receipt", &[]).unwrap();
        assert_eq!(
            output.lines().skip(1).collect::<Vec<_>>(),
            [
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
