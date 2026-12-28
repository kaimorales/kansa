use std::collections::{HashMap, HashSet};

/// Tracks every valid right-side (new file) line number present in a PR's unified diff.
/// GitHub's PR Review API rejects inline comments whose `(path, line)` isn't inside a diff hunk
/// with HTTP 422, so we validate against this map before posting.
#[derive(Debug, Default, Clone)]
pub struct DiffMap {
    right_lines: HashMap<String, HashSet<u32>>,
    files: Vec<String>,
    snippets: HashMap<String, HashMap<u32, String>>,
    additions: Vec<String>,
}

impl DiffMap {
    pub fn parse(diff: &str) -> Self {
        let mut right_lines: HashMap<String, HashSet<u32>> = HashMap::new();
        let mut snippets: HashMap<String, HashMap<u32, String>> = HashMap::new();
        let mut files: Vec<String> = Vec::new();
        let mut seen_files: HashSet<String> = HashSet::new();

        let mut additions = Vec::new();
        let mut current_file: Option<String> = None;
        let mut new_line: u32 = 0;
        let mut in_hunk = false;

        for raw_line in diff.lines() {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);

            if line.starts_with("diff --git ") {
                current_file = None;
                in_hunk = false;
                continue;
            }

            // Both sides can carry intent. Old paths inform history lookup and
            // escalation, while only the new side can receive inline comments.
            if !in_hunk {
                let old = line
                    .strip_prefix("--- ")
                    .filter(|p| *p != "/dev/null")
                    .map(|s| clean_diff_path(s, "a/"));
                let moved = line
                    .strip_prefix("rename from ")
                    .or_else(|| line.strip_prefix("rename to "))
                    .map(|s| clean_diff_path(s, ""));
                if let Some(path) = old.or(moved) {
                    if seen_files.insert(path.clone()) {
                        files.push(path);
                    }
                    continue;
                }
            }
            if let Some(rest) = line.strip_prefix("+++ ").filter(|_| !in_hunk) {
                in_hunk = false;
                if rest == "/dev/null" {
                    current_file = None;
                } else {
                    let path = clean_diff_path(rest, "b/");
                    if seen_files.insert(path.clone()) {
                        files.push(path.clone());
                    }
                    right_lines.entry(path.clone()).or_default();
                    current_file = Some(path);
                }
                continue;
            }

            if line.starts_with("@@ ") {
                if let Some(start) = parse_hunk_new_start(line) {
                    new_line = start;
                    in_hunk = true;
                } else {
                    in_hunk = false;
                }
                continue;
            }

            if !in_hunk {
                continue;
            }

            let Some(ref path) = current_file else {
                continue;
            };

            if line.starts_with('+') || line.starts_with(' ') {
                if let Some(added) = line.strip_prefix('+') {
                    let text = added.trim();
                    if additions.len() < 50 && (8..=180).contains(&text.len()) && path.len() <= 160
                    {
                        additions.push(format!("{path}:{new_line} | {text}"));
                    }
                }
                right_lines
                    .entry(path.clone())
                    .or_default()
                    .insert(new_line);
                snippets
                    .entry(path.clone())
                    .or_default()
                    .insert(new_line, line[1..].chars().take(240).collect());
                new_line = new_line.saturating_add(1);
            } else if line.starts_with('-') && !line.starts_with("---") {
                // Deletion: advances old_line only.
            } else if line.starts_with("\\ No newline") {
                // Marker line: advances neither side.
            }
        }

        Self {
            right_lines,
            files,
            snippets,
            additions,
        }
    }

    pub fn citations(&self) -> String {
        let mut result = String::new();
        for row in &self.additions {
            if result.len() + row.len() > 3200 {
                break;
            }
            result.push_str(row);
            result.push('\n');
        }
        result
    }

    pub fn code(&self, path: &str, line: u32) -> Option<String> {
        self.snippets.get(path)?.get(&line).cloned()
    }

    pub fn right_path(&self, path: &str, line: u32) -> Option<String> {
        let norm = normalize_rel_path(path);
        let candidate = if self.right_lines.contains_key(&norm) {
            norm.as_str()
        } else {
            norm.strip_prefix("b/").unwrap_or(&norm)
        };
        self.right_lines
            .get(candidate)
            .filter(|s| s.contains(&line))
            .map(|_| candidate.to_owned())
    }

    #[cfg(test)]
    pub fn contains_right_line(&self, path: &str, line: u32) -> bool {
        self.right_path(path, line).is_some()
    }

    pub fn changed_files(&self) -> &[String] {
        &self.files
    }
}

pub fn normalize_rel_path(path: &str) -> String {
    let trimmed = path.trim().replace('\\', "/");
    let stripped = trimmed.strip_prefix("./").unwrap_or(&trimmed);
    stripped.trim_start_matches('/').to_string()
}

fn clean_diff_path(raw: &str, prefix: &str) -> String {
    // Handle optional tab timestamp (`+++ b/foo.rs\t2026-...`) and quoted paths.
    let without_ts = raw.split('\t').next().unwrap_or(raw).trim();
    let unquoted = without_ts
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(without_ts);
    normalize_rel_path(unquoted.strip_prefix(prefix).unwrap_or(unquoted))
}

fn parse_hunk_new_start(header: &str) -> Option<u32> {
    // Format: `@@ -old_start,old_len +new_start,new_len @@ ...` or `@@ -1 +1 @@`
    let after_at = header.strip_prefix("@@ ")?;
    let plus_part = after_at
        .split_whitespace()
        .find(|tok| tok.starts_with('+'))?;
    let num_part = plus_part.strip_prefix('+')?.split(',').next()?;
    num_part.parse::<u32>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_DIFF: &str = r#"diff --git a/src/auth.rs b/src/auth.rs
index 1111111..2222222 100644
--- a/src/auth.rs
+++ b/src/auth.rs
@@ -10,4 +10,6 @@ fn verify() {
     let a = 1;
-    let b = 2;
+    let b = 3;
+    let c = 4;
+    let d = 5;
     ok()
 }
diff --git a/src/deleted.rs b/src/deleted.rs
deleted file mode 100644
--- a/src/deleted.rs
+++ /dev/null
@@ -1,2 +0,0 @@
-fn gone() {}
-
diff --git a/src/new.rs b/src/new.rs
new file mode 100644
--- /dev/null
+++ b/src/new.rs
@@ -0,0 +1,2 @@
+pub fn hello() {}
+pub fn world() {}
"#;

    #[test]
    fn tracks_deletions_without_anchoring_to_removed_lines() {
        let map = DiffMap::parse(SAMPLE_DIFF);
        assert_eq!(
            map.changed_files(),
            &["src/auth.rs", "src/deleted.rs", "src/new.rs"]
        );
        assert!(map.citations().contains("src/auth.rs:11 | let b = 3;"));
        assert!(!map.citations().contains("let b = 2;"));
        // Context line 10, added lines 11, 12, 13, context lines 14, 15
        for line in 10..=15 {
            assert!(
                map.contains_right_line("src/auth.rs", line),
                "expected line {line} to be valid"
            );
        }
        assert!(!map.contains_right_line("src/auth.rs", 9));
        assert!(!map.contains_right_line("src/auth.rs", 16));
        assert!(!map.contains_right_line("src/deleted.rs", 1));
        assert!(map.contains_right_line("./src/new.rs", 1));
        assert!(map.contains_right_line("b/src/new.rs", 2));
        assert!(!map.contains_right_line("src/new.rs", 3));
    }

    #[test]
    fn preserves_real_a_and_b_directories_and_plus_lines() {
        let d = DiffMap::parse("+++ b/b/code.rs\n@@ -1 +1,3 @@\n+++ counter\n+next\n+last");
        assert_eq!(d.right_path("b/code.rs", 3).as_deref(), Some("b/code.rs"));
        assert!(!d.contains_right_line("code.rs", 2));
    }

    #[test]
    fn keeps_both_paths_when_renaming_without_hunks() {
        let map=DiffMap::parse("diff --git a/old name b/new name\nsimilarity index 100%\nrename from old name\nrename to new name");
        assert_eq!(map.changed_files(), &["old name", "new name"]);
        assert!(!map.contains_right_line("new name", 1));
    }

    #[test]
    fn normalizes_windows_backslashes() {
        let map = DiffMap::parse(SAMPLE_DIFF);
        assert!(map.contains_right_line(r"src\auth.rs", 12));
    }
}
