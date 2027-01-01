mod anchors;

use std::collections::{HashMap, HashSet};

/// Tracks every valid right-side (new file) line number present in a PR's unified diff.
/// GitHub's PR Review API rejects inline comments whose `(path, line)` isn't inside a diff hunk
/// with HTTP 422, so we validate against this map before posting.
#[derive(Debug, Default, Clone)]
pub struct DiffMap {
    // One patch per file, even when a rename contributes two paths.
    pub file_count: u64,
    pub additions: u64,
    pub deletions: u64,
    files: Vec<String>,
    previous: HashMap<String, String>,
    snippets: HashMap<String, HashMap<u32, String>>,
    citations: String,
    // Both sides matter: the removed function may no longer have a definition in HEAD.
    pub(crate) edited: HashMap<String, Vec<u32>>,
    pub(crate) removed: HashMap<String, Vec<u32>>,
    // HEAD line immediately after each deletion, for syntax ranges only.
    // A gap is neither an addition nor a valid inline comment location.
    pub(crate) gaps: HashMap<String, Vec<u32>>,
    // Code-bearing additions and deletion gaps (excluding comment/whitespace-only changes).
    pub(crate) substantive_edited: HashMap<String, Vec<u32>>,
    pub(crate) substantive_gaps: HashMap<String, Vec<u32>>,
    // Anchor pure insertions near an existing line without treating it as deleted.
    pub(crate) insertion_sites: HashMap<String, u32>,
}

#[derive(Default)]
struct PendingBlock<'a> {
    removed: Vec<&'a str>,
    removed_gaps: Vec<u32>,
    added: Vec<(u32, &'a str)>,
}

impl<'a> PendingBlock<'a> {
    fn clear(&mut self) {
        self.removed.clear();
        self.removed_gaps.clear();
        self.added.clear();
    }

    fn flush(
        &mut self,
        path: &str,
        edited: &mut HashMap<String, Vec<u32>>,
        gaps: &mut HashMap<String, Vec<u32>>,
    ) {
        if self.removed.is_empty() && self.added.is_empty() {
            return;
        }
        let mut pre = 0;
        while pre < self.removed.len()
            && pre < self.added.len()
            && self.removed[pre] == self.added[pre].1
        {
            pre += 1;
        }
        let mut rem_end = self.removed.len();
        let mut add_end = self.added.len();
        while rem_end > pre
            && add_end > pre
            && self.removed[rem_end - 1] == self.added[add_end - 1].1
        {
            rem_end -= 1;
            add_end -= 1;
        }
        if add_end > pre {
            let lines = edited.entry(path.to_owned()).or_default();
            for &(line, _) in &self.added[pre..add_end] {
                if lines.last().is_none_or(|last| *last < line) {
                    lines.push(line);
                }
            }
        } else if rem_end > pre {
            let gap = if pre > 0 {
                self.added[pre - 1].0 + 1
            } else {
                self.removed_gaps[0]
            };
            let list = gaps.entry(path.to_owned()).or_default();
            if list.last().is_none_or(|last| *last < gap) {
                list.push(gap);
            }
        }
        self.clear();
    }
}

fn substantive_code<'a>(path: &str, raw: &'a str) -> &'a str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "";
    }
    crate::investigations::code_only(trimmed, crate::syntax::language(path) == Some("python")).0
}

/// A successful transport exit can still return a partial diff. Verify
/// advertised file coverage and both ranges of every text hunk before inference.
pub fn verify_patch(diff: &str, expected_files: u64) -> anyhow::Result<()> {
    use anyhow::ensure;
    let mut files = 0;
    let mut active: Option<Hunk> = None;
    let mut has_patch = false;
    for line in diff.lines() {
        if line.starts_with("diff --git ") || line.starts_with("@@ ") {
            ensure!(
                active.as_ref().is_none_or(Hunk::done),
                "Truncated diff hunk"
            );
            if line.starts_with("diff --git ") {
                ensure!(files == 0 || has_patch, "Missing file patch");
                active = None;
                files += 1;
                has_patch = false;
            } else {
                active =
                    Some(Hunk::parse(line).ok_or_else(|| anyhow::anyhow!("Invalid diff hunk"))?);
                has_patch = true;
            }
            continue;
        }
        if let Some(hunk) = active.as_mut() {
            if line.starts_with(r"\ No newline") {
                continue;
            }
            let valid = match line.as_bytes().first() {
                Some(b'+') => hunk.new_remaining > 0,
                Some(b'-') => hunk.old_remaining > 0,
                Some(b' ') => hunk.old_remaining > 0 && hunk.new_remaining > 0,
                _ => false,
            };
            ensure!(valid, "Invalid diff hunk content");
            hunk.consume(line);
        } else if [
            "new file mode ",
            "deleted file mode ",
            "new mode ",
            "rename to ",
            "copy to ",
            "Binary files ",
            "GIT binary patch",
        ]
        .iter()
        .any(|prefix| line.starts_with(prefix))
        {
            // Empty files, metadata-only changes and binary patches need no text hunks.
            has_patch = true;
        }
    }
    ensure!(
        active.as_ref().is_none_or(Hunk::done),
        "Truncated diff hunk"
    );
    ensure!(
        has_patch && files > 0 && (expected_files == 0 || files == expected_files),
        "Incomplete PR diff: received {files} file patches, expected {expected_files}"
    );
    Ok(())
}

impl DiffMap {
    pub fn parse(diff: &str) -> Self {
        let mut result = Self::default();
        let mut anchors = anchors::Anchors::default();
        let mut seen = HashSet::new();
        let mut remember = |path: String| {
            if seen.insert(path.clone()) {
                result.files.push(path);
            }
        };
        let mut file: Option<(String, &mut HashMap<u32, String>)> = None;
        let mut old_file: Option<String> = None;
        let mut hunk: Option<Hunk> = None;
        let mut block = PendingBlock::default();
        for line in diff.lines() {
            if let Some(paths) = line.strip_prefix("diff --git ") {
                if let Some((path, _)) = &file {
                    block.flush(
                        path,
                        &mut result.substantive_edited,
                        &mut result.substantive_gaps,
                    );
                } else {
                    block.clear();
                }
                result.file_count += 1;
                file = None;
                old_file = None;
                hunk = None;
                // A binary or mode-only patch may have no ---/+++ headers.
                // If the two paths differ, wait for the rename/copy headers.
                if let Some(path) = same_path(paths) {
                    remember(path);
                }
                continue;
            }
            if line.starts_with("@@ ") {
                if let Some((path, _)) = &file {
                    block.flush(
                        path,
                        &mut result.substantive_edited,
                        &mut result.substantive_gaps,
                    );
                } else {
                    block.clear();
                }
                anchors.start_hunk();
                hunk = Hunk::parse(line);
                continue;
            }
            if let Some(active) = hunk.as_mut() {
                if line.starts_with("\\ No newline") {
                    continue;
                }
                if !active.done() {
                    if let Some(removed_text) = line.strip_prefix('-') {
                        result.deletions += 1;
                        if let Some((path, _)) = &file {
                            let gaps = result.gaps.entry(path.clone()).or_default();
                            if gaps.last() != Some(&active.next_new) {
                                gaps.push(active.next_new);
                            }
                            if !block.added.is_empty() {
                                block.flush(
                                    path,
                                    &mut result.substantive_edited,
                                    &mut result.substantive_gaps,
                                );
                            }
                            let code = substantive_code(path, removed_text);
                            if !code.is_empty() {
                                block.removed.push(code);
                                block.removed_gaps.push(active.next_new);
                            }
                        }
                        if let Some(path) = &old_file {
                            result
                                .removed
                                .entry(path.clone())
                                .or_default()
                                .push(active.next_old);
                        }
                    }
                    if line.starts_with('+') {
                        result.additions += 1;
                        if let Some(path) = &old_file {
                            // A zero-context insertion uses the preceding line in the header.
                            let anchor = if active.old_remaining == 0 && !active.empty_old_range {
                                active.next_old.saturating_sub(1)
                            } else {
                                active.next_old
                            };
                            result
                                .insertion_sites
                                .entry(path.clone())
                                .or_insert(anchor.max(1));
                        }
                    }
                    let Some(new_line) = active.consume(line) else {
                        continue;
                    };
                    let Some((path, snippets)) = file.as_mut() else {
                        continue;
                    };
                    let text = &line[1..];
                    if line.starts_with('+') {
                        result
                            .edited
                            .entry(path.clone())
                            .or_default()
                            .push(new_line);
                        let code = substantive_code(path, text);
                        if !code.is_empty() {
                            block.added.push((new_line, code));
                        }
                        anchors.push(path, new_line, text);
                    } else {
                        block.flush(
                            path,
                            &mut result.substantive_edited,
                            &mut result.substantive_gaps,
                        );
                    }
                    snippets.insert(new_line, text.chars().take(240).collect());
                    continue;
                }
                if let Some((path, _)) = &file {
                    block.flush(
                        path,
                        &mut result.substantive_edited,
                        &mut result.substantive_gaps,
                    );
                } else {
                    block.clear();
                }
                hunk = None;
            }
            if let Some(raw) = line.strip_prefix("+++ ") {
                if let Some((path, _)) = &file {
                    block.flush(
                        path,
                        &mut result.substantive_edited,
                        &mut result.substantive_gaps,
                    );
                } else {
                    block.clear();
                }
                file = clean_diff_path(raw, "b/").map(|path| {
                    remember(path.clone());
                    if let Some(old) = old_file.as_ref().filter(|old| *old != &path) {
                        result.previous.insert(path.clone(), old.clone());
                    }
                    let snippets = result.snippets.entry(path.clone()).or_default();
                    (path, snippets)
                });
            } else if let Some(raw) = line.strip_prefix("--- ") {
                if let Some((path, _)) = &file {
                    block.flush(
                        path,
                        &mut result.substantive_edited,
                        &mut result.substantive_gaps,
                    );
                } else {
                    block.clear();
                }
                file = None;
                old_file = clean_diff_path(raw, "a/");
                if let Some(path) = old_file.clone() {
                    remember(path);
                }
            } else if let Some(path) = line
                .strip_prefix("rename from ")
                .or_else(|| line.strip_prefix("copy from "))
                .and_then(|raw| clean_diff_path(raw, ""))
            {
                old_file = Some(path.clone());
                remember(path);
            } else if let Some(path) = line
                .strip_prefix("rename to ")
                .or_else(|| line.strip_prefix("copy to "))
                .and_then(|raw| clean_diff_path(raw, ""))
            {
                if let Some(old) = old_file.take() {
                    result.previous.insert(path.clone(), old);
                }
                remember(path);
            }
        }
        if let Some((path, _)) = &file {
            block.flush(
                path,
                &mut result.substantive_edited,
                &mut result.substantive_gaps,
            );
        }
        result.citations = anchors.render();
        result
    }

    pub fn previous_path<'a>(&'a self, path: &'a str) -> &'a str {
        self.previous.get(path).map(String::as_str).unwrap_or(path)
    }

    pub fn citations(&self) -> &str {
        &self.citations
    }

    pub fn code(&self, path: &str, line: u32) -> Option<String> {
        self.snippets.get(path)?.get(&line).cloned()
    }

    pub fn right_path(&self, path: &str, line: u32) -> Option<String> {
        if let Some(lines) = self.snippets.get(path) {
            return lines.contains_key(&line).then(|| path.to_owned());
        }
        let norm = normalize_rel_path(path);
        let candidate = if self.snippets.contains_key(&norm) {
            norm.as_str()
        } else {
            norm.strip_prefix("b/").unwrap_or(&norm)
        };
        self.snippets
            .get(candidate)
            .filter(|s| s.contains_key(&line))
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

// Git prints equal paths symmetrically, even if they contain spaces.
fn same_path(paths: &str) -> Option<String> {
    let (old, rest) = paths.split_at_checked(paths.len() / 2)?;
    let new = rest.strip_prefix(' ')?;
    let a = clean_diff_path(old, "a/")?;
    let b = clean_diff_path(new, "b/")?;
    (a == b).then_some(a)
}

pub(crate) fn clean_diff_path(raw: &str, prefix: &str) -> Option<String> {
    let raw = raw.split('\t').next()?;
    if raw == "/dev/null" {
        return None;
    }
    // Git quotes non-ASCII paths with three octal digits per UTF-8 byte.
    // Never turn an undecodable name into another file's inline anchor.
    let path = if let Some(quoted) = raw.strip_prefix('"') {
        let mut bytes = quoted.strip_suffix('"')?.bytes();
        let mut decoded = Vec::new();
        while let Some(b) = bytes.next() {
            decoded.push(if b == b'\\' {
                match bytes.next()? {
                    c @ (b'"' | b'\\') => c,
                    b'a' => 7,
                    b'b' => 8,
                    b't' => 9,
                    b'n' => 10,
                    b'v' => 11,
                    b'f' => 12,
                    b'r' => 13,
                    c @ b'0'..=b'3' => {
                        let octal = |v: u8| v.checked_sub(b'0').filter(|d| *d < 8);
                        (octal(c)? << 6) | (octal(bytes.next()?)? << 3) | octal(bytes.next()?)?
                    }
                    _ => return None,
                }
            } else {
                b
            });
        }
        String::from_utf8(decoded).ok()?
    } else {
        raw.to_owned()
    };
    let path = path.strip_prefix(prefix).unwrap_or(&path);
    (!path.is_empty() && !path.contains('\0')).then(|| path.to_owned())
}

pub(crate) struct Hunk {
    old_remaining: u32,
    empty_old_range: bool,
    new_remaining: u32,
    next_new: u32,
    pub(crate) next_old: u32,
}

impl Hunk {
    pub(crate) fn parse(header: &str) -> Option<Self> {
        fn range(token: &str) -> Option<(u32, u32)> {
            let (start, count) = token.split_once(',').unwrap_or((token, "1"));
            let start: u32 = start.parse().ok()?;
            let count: u32 = count.parse().ok()?;
            if count > 0 {
                start.checked_add(count - 1)?;
                if start == 0 {
                    return None;
                }
            }
            Some((start, count))
        }
        let mut words = header.strip_prefix("@@ ")?.split_whitespace();
        let (next_old, old_remaining) = range(words.next()?.strip_prefix('-')?)?;
        let (next_new, new_remaining) = range(words.next()?.strip_prefix('+')?)?;
        if words.next()? != "@@" {
            return None;
        }
        Some(Self {
            empty_old_range: old_remaining == 0,
            old_remaining,
            next_old,
            new_remaining,
            // A zero-length new range names the line preceding the deletion.
            next_new: next_new.checked_add(u32::from(new_remaining == 0))?,
        })
    }

    pub(crate) fn done(&self) -> bool {
        self.old_remaining == 0 && self.new_remaining == 0
    }

    pub(crate) fn consume(&mut self, line: &str) -> Option<u32> {
        let prefix = *line.as_bytes().first()?;
        if matches!(prefix, b'-' | b' ') {
            self.old_remaining = self.old_remaining.checked_sub(1)?;
            self.next_old = self.next_old.saturating_add(1);
        }
        if !matches!(prefix, b'+' | b' ') {
            return None;
        }
        self.new_remaining = self.new_remaining.checked_sub(1)?;
        let number = self.next_new;
        self.next_new = number.saturating_add(1);
        Some(number)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insertion_anchors_use_old_coordinates_without_claiming_deletions() {
        for (hunk, expected) in [
            ("@@ -0,0 +1 @@\n+added", 1),
            ("@@ -7,0 +8 @@\n+added", 7),
            ("@@ -7 +7,2 @@\n old\n+added", 7),
            ("@@ -7,2 +7,3 @@\n old\n+added\n next", 8),
        ] {
            let diff = DiffMap::parse(&format!("--- a/old.py\n+++ b/new.py\n{hunk}\n"));
            assert_eq!(diff.insertion_sites["old.py"], expected);
            assert!(diff.removed.is_empty());
            assert!(!diff.insertion_sites.contains_key("new.py"));
        }
        let new_file = DiffMap::parse("--- /dev/null\n+++ b/new.py\n@@ -0,0 +1 @@\n+added\n");
        assert!(new_file.insertion_sites.is_empty());
    }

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
    fn counts_header_like_edits_only_inside_hunks() {
        let map = DiffMap::parse("diff --git a/count.js b/count.js\n--- a/count.js\n+++ b/count.js\n@@ -1 +1 @@\n--- counter\n+++ counter\n");
        assert_eq!((map.file_count, map.additions, map.deletions), (1, 1, 1));
        assert_eq!(map.code("count.js", 1).as_deref(), Some("++ counter"));
    }

    #[test]
    fn keeps_both_paths_when_renaming_without_hunks() {
        let map=DiffMap::parse("diff --git a/old name b/new name\nsimilarity index 100%\nrename from old name\nrename to new name");
        assert_eq!((map.file_count, map.additions, map.deletions), (1, 0, 0));
        assert_eq!(map.changed_files(), &["old name", "new name"]);
        assert!(!map.contains_right_line("new name", 1));
    }

    #[test]
    fn normalizes_windows_backslashes() {
        let map = DiffMap::parse(SAMPLE_DIFF);
        assert!(map.contains_right_line(r"src\auth.rs", 12));
    }

    #[test]
    fn decodes_git_quoted_utf8_and_handles_invalid_bytes() {
        let map = DiffMap::parse(
            r#"--- "a/caf\303\251 \"todo\".rb"
+++ "b/caf\303\251 \"todo\".rb"
@@ -1 +1 @@
+do_work()
diff --git "a/\377" "b/\377"
+++ "b/\377"
@@ -1 +1 @@
+invalid()"#,
        );
        assert_eq!(map.changed_files(), &["café \"todo\".rb"]);
        assert_eq!(
            map.code("café \"todo\".rb", 1).as_deref(),
            Some("do_work()")
        );
    }

    #[test]
    fn counts_only_declared_new_lines_even_without_diff_git_headers() {
        let map = DiffMap::parse("--- a/one\n+++ b/one\n@@ -1 +1 @@\n-old\n+++ counter\n\\ No newline at end of file\n--- a/two\n+++ b/two\n@@ -1 +7 @@\n+second\n+outside\n");
        assert_eq!(map.code("one", 1).as_deref(), Some("++ counter"));
        assert_eq!(map.code("two", 7).as_deref(), Some("second"));
        assert!(!map.contains_right_line("one", 2));
        assert!(!map.contains_right_line("two", 8));
    }

    #[test]
    fn invalid_hunk_ranges_do_not_create_anchors() {
        for range in ["0", "0,0", "3,0", "1,invalid", "4294967295,2"] {
            let map = DiffMap::parse(&format!("+++ b/test\n@@ -1 +{range} @@\n+new\n"));
            assert!(map
                .code("test", range.split(',').next().unwrap().parse().unwrap())
                .is_none());
        }
    }

    #[test]
    fn retains_binary_and_mode_only_paths_without_anchors() {
        let map = DiffMap::parse("diff --git a/photo x.bin b/photo x.bin\nBinary files a/photo x.bin and b/photo x.bin differ\ndiff --git a/run b/run\nold mode 100644\nnew mode 100755\n");
        assert_eq!(map.changed_files(), &["photo x.bin", "run"]);
        assert!(!map.contains_right_line("run", 1));
    }

    #[test]
    fn preserves_small_indexes_in_patch_order() {
        assert_eq!(
            DiffMap::parse(SAMPLE_DIFF).citations(),
            "src/auth.rs:11 | let b = 3;\nsrc/auth.rs:12 | let c = 4;\nsrc/auth.rs:13 | let d = 5;\nsrc/new.rs:1 | pub fn hello() {}\nsrc/new.rs:2 | pub fn world() {}\n"
        );
    }

    #[test]
    fn samples_distinct_hunks_before_repeating_a_file_section() {
        let mut diff = format!(
            "+++ b/bulk\n@@ -0,0 +1,200 @@\n{}",
            "+repeated source\n".repeat(200)
        );
        for n in 1..50 {
            diff.push_str(&format!(
                "@@ -{},0 +{},2 @@\n+x\n+late edit {n}\n",
                n * 10,
                199 + n * 12
            ));
        }
        let map = DiffMap::parse(&diff);
        assert_eq!(map.citations().lines().count(), 50);
        assert_eq!(map.citations().matches("repeated source").count(), 1);
        for n in 1..50 {
            assert!(map
                .citations()
                .contains(&format!("bulk:{} | late edit {n}\n", 200 + n * 12)));
        }
    }

    #[test]
    fn reaches_later_files_even_when_the_first_exceeds_the_byte_budget() {
        let mut diff = format!(
            "+++ b/first\n@@ -0,0 +1,100 @@\n{}",
            format!("+{}\n", "ø".repeat(90)).repeat(100)
        );
        diff.push_str("+++ b/last\n@@ -1 +1,2 @@\n-old value\n+invalid\n+    changed value\n");
        let map = DiffMap::parse(&diff);
        assert!(map.citations().ends_with("last:2 | changed value\n"));
        assert!(map.citations().len() <= 3200);
        assert!(!map.citations().contains("invalid"));
        assert!(map.contains_right_line("last", 1));
    }

    #[test]
    fn spreads_a_limited_index_over_many_files_deterministically() {
        let diff: String = (0..101)
            .map(|n| format!("+++ b/file{n}\n@@ -0,0 +1 @@\n+sample text\n"))
            .collect();
        let map = DiffMap::parse(&diff);
        let rows = map.citations();
        assert_eq!(rows, DiffMap::parse(&diff).citations());
        assert_eq!(rows.lines().count(), 50);
        assert_eq!(
            rows.lines().collect::<std::collections::HashSet<_>>().len(),
            50
        );
        for n in [0, 50, 100] {
            assert!(rows.contains(&format!("file{n}:1 | sample text\n")));
        }
    }

    #[test]
    fn indexes_large_hunks_and_bounds_the_prompt() {
        let diff = format!("+++ b/data\n@@ -0,0 +1,100000 @@\n{}+final line", "+a repeated line of text for the citation budget with extra padding to hit the limit\n".repeat(99999));
        let map = DiffMap::parse(&diff);
        assert_eq!(map.code("data", 100000).as_deref(), Some("final line"));
        assert!(map.citations().len() <= 3200);
        assert!(map.citations().lines().count() <= 50);
        assert!(map.citations().ends_with("data:100000 | final line\n"));
    }
}

#[cfg(test)]
mod completeness {
    use super::*;

    #[test]
    fn rejects_a_missing_tail_even_with_the_right_number_of_files() {
        let patch = include_str!("../examples/payment.diff");
        assert!(verify_patch(patch, 1).is_ok());
        assert!(verify_patch(patch, 2).is_err());
        let cutoff = patch.rfind("   });").unwrap();
        assert!(verify_patch(&patch[..cutoff], 1).is_err());
        assert!(verify_patch(&format!("{}{patch}", &patch[..cutoff]), 2).is_err());
        assert!(verify_patch(&format!("{patch}+extra\n"), 1).is_err());
        assert!(verify_patch("diff --git a/a b/a\n--- a/a\n+++ b/a\n", 1).is_err());
    }

    #[test]
    fn accepts_metadata_and_no_newline_changes() {
        let patch="diff --git a/a b/a\nnew file mode 100644\nindex 0000000..e69de29\ndiff --git a/b b/c\nsimilarity index 100%\nrename from b\nrename to c\ndiff --git a/img b/img\nBinary files a/img and b/img differ\ndiff --git a/d b/d\n--- a/d\n+++ b/d\n@@ -1 +1 @@\n-abc\n\\ No newline at end of file\n+def\n\\ No newline at end of file";
        verify_patch(patch, 4).unwrap();
    }
}
