//! A command example that gains an option can leave callers behind in another
//! language. Look for exact, bare invocations, never execute the command.
use super::Repo;
use crate::investigations::code_only_for;
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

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
    let (hits, _) = git.read_with_timeout(&args, Duration::from_secs(3)).ok()?;
    let mut seen = BTreeSet::new();
    let mut rows = Vec::new();
    let masked_call = format!("{tool}(_)");
    for (path, number, text) in super::grep_rows(&hits) {
        let text = text.trim();
        if path.len() + text.len() > 200
            || text.chars().any(char::is_control)
            || paths.iter().any(|p| p == path)
            || seen.contains(path)
        {
            continue;
        }
        let shell = matches!(
            Path::new(path).extension().and_then(|ext| ext.to_str()),
            Some("sh" | "bash" | "zsh")
        );
        let matched = if shell {
            text == bare
        } else {
            let masked = code_only_for(text, path);
            let statement = masked.clean.as_str();
            let call = wrappers.iter().any(|w| {
                statement
                    .strip_suffix(';')
                    .unwrap_or(statement)
                    .strip_suffix(w)
                    .is_some_and(|s| s.is_empty() || s.ends_with([' ', '=', '.']))
            });
            (call && masked.code.contains(&masked_call))
                || (argv.iter().any(|a| statement.contains(a)) && masked.code.contains("[_, _]"))
        };
        if matched {
            rows.push(format!("{path}:{number}:{text}"));
            seen.insert(path);
            if rows.len() == 6 {
                break;
            }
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
