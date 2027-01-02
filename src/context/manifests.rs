//! Cross-reference package/toolchain manifest edits against CI workflows and build files.
use super::{clipped, Repo};
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

fn is_manifest(path: &str) -> bool {
    matches!(
        Path::new(path).file_name().and_then(|n| n.to_str()),
        Some("package.json" | "Cargo.toml" | "pyproject.toml")
    )
}

fn manifest_tokens(diff: &str) -> BTreeSet<String> {
    let mut active = false;
    let mut tokens = BTreeSet::new();
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("+++ b/") {
            active = is_manifest(rest.trim());
            continue;
        }
        if line.starts_with("diff --git ") {
            active = false;
            continue;
        }
        if !active
            || (!line.starts_with('+') && !line.starts_with('-'))
            || line.starts_with("+++")
            || line.starts_with("---")
        {
            continue;
        }
        let low = line.to_ascii_lowercase();
        for tool in [
            "pnpm", "yarn", "npm", "bun", "node", "vercel", "uv", "poetry", "pip", "cargo",
            "rustup",
        ] {
            if low.contains(tool) {
                tokens.insert(tool.to_string());
            }
        }
        if low.contains("packagemanager") {
            tokens.insert("packageManager".to_string());
        }
        if low.contains("requires-python") {
            tokens.insert("python-version".to_string());
        }
        if low.contains("rust-version") {
            tokens.insert("rust-toolchain".to_string());
        }
        if tokens.len() >= 6 {
            break;
        }
    }
    tokens
}

pub(super) fn find(git: &Repo<'_>, diff: &str, paths: &[String]) -> Option<String> {
    if !paths.iter().any(|p| is_manifest(p)) {
        return None;
    }
    let tokens = manifest_tokens(diff);
    if tokens.is_empty() {
        return None;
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
    for t in &tokens {
        args.extend(["-e", t]);
    }
    args.extend([
        "HEAD",
        "--",
        ".github/workflows/*.yml",
        ".github/workflows/*.yaml",
        "Dockerfile*",
        "**/Dockerfile*",
        "Makefile",
        "**/Makefile",
        ":(exclude,glob)**/vendor/**",
        ":(exclude,glob)**/node_modules/**",
    ]);
    let (hits, truncated) = git.read_raw(&args, Duration::from_secs(3)).ok()?;
    let mut seen = BTreeSet::new();
    let mut rows = Vec::new();
    for (path, number, text) in super::grep_rows(&mut hits.as_slice(), !truncated) {
        if paths.iter().any(|p| p == path) || seen.contains(path) {
            continue;
        }
        let text = text.trim();
        if text.is_empty() || text.starts_with('#') || text.chars().any(char::is_control) {
            continue;
        }
        let prefix = format!("{path}:{number}:");
        let snippet = clipped(text, 170usize.saturating_sub(prefix.chars().count()));
        rows.push(format!("{prefix}{snippet}"));
        seen.insert(path.to_owned());
        if rows.len() == 6 {
            break;
        }
    }
    (!rows.is_empty()).then(|| {
        format!(
            "\nCI/build files referencing edited manifest tools or runtimes at HEAD\n{}",
            rows.join("\n")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_toolchain_tokens_only_from_manifest_diffs() {
        let diff = "diff --git a/package.json b/package.json\n+++ b/package.json\n@@ -1 +1 @@\n-\"packageManager\": \"pnpm@10.0.0\"\n+\"packageManager\": \"pnpm@12.0.0\"\n";
        let toks = manifest_tokens(diff);
        assert!(toks.contains("pnpm"));
        assert!(toks.contains("packageManager"));
        let non_manifest = "diff --git a/src/app.ts b/src/app.ts\n+++ b/src/app.ts\n@@ -1 +1 @@\n+const x = 'pnpm';\n";
        assert!(manifest_tokens(non_manifest).is_empty());
    }
}
