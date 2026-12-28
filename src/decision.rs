//! Review decisions shared by the daemon, one-shot reviews and the offline demo.
use crate::diff::{normalize_rel_path, DiffMap};
use crate::github::{InlineComment, PrDetail};
use crate::runner::{Finding, ReviewOutput};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Decision {
    pub repo: String,
    pub pr: u64,
    pub title: String,
    pub head: String,
    pub base: String,
    pub model: String,
    pub escalated: bool,
    pub summary: String,
    pub verdict: String,
    pub items: Vec<Item>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    pub finding: Finding,
    pub inline: bool,
    pub withheld: Option<String>,
    pub code: Option<String>,
    pub line_verified: bool,
    #[serde(skip)]
    scope: Option<String>,
}

impl Decision {
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        repo: &str,
        pr: &PrDetail,
        model: String,
        escalated: bool,
        mut output: ReviewOutput,
        diff: &DiffMap,
        threshold: f64,
    ) -> Self {
        let mut seen = HashSet::new();
        output.findings.sort_by(|a, b| {
            rank(&a.severity)
                .cmp(&rank(&b.severity))
                .then_with(|| b.confidence.total_cmp(&a.confidence))
        });
        let items = output
            .findings
            .into_iter()
            .map(|mut f| {
                let anchor = diff.right_path(&f.path, f.line);
                let inline = anchor.is_some();
                f.path = anchor.unwrap_or_else(|| normalize_rel_path(&f.path));
                let withheld = if f.confidence < threshold {
                    Some(format!("Below {:.0}% confidence", threshold * 100.))
                } else if !seen.insert((f.path.clone(), f.line, f.title.to_lowercase())) {
                    Some("Duplicate".to_owned())
                } else {
                    None
                };
                let code = diff.code(&f.path, f.line);
                Item {
                    finding: f,
                    inline,
                    withheld,
                    code,
                    line_verified: inline,
                    scope: None,
                }
            })
            .collect();
        Self {
            repo: repo.into(),
            pr: pr.number,
            title: pr.title.clone(),
            head: pr.head_ref_oid.clone(),
            base: pr.base_ref_oid.clone(),
            model,
            escalated,
            summary: output.summary,
            verdict: output.verdict,
            items,
        }
    }

    /// Check evidence against committed blobs, without traversing checkout
    /// symlinks. Repair a misplaced citation only on a unique literal match.
    pub fn validate_sources(&mut self, bin: &str, dir: &std::path::Path, diff: &DiffMap) {
        let mut files = std::collections::HashMap::new();
        for item in self.items.iter_mut().filter(|i| i.withheld.is_none()) {
            let f = &mut item.finding;
            if files.len() >= 32 && !files.contains_key(&f.path) {
                item.withheld = Some("Source verification budget".into());
                continue;
            }
            let src = files
                .entry(f.path.clone())
                .or_insert_with(|| crate::context::source(bin, dir, &f.path).ok());
            let Some(src) = src else {
                item.withheld = Some("Source file unavailable".into());
                continue;
            };
            let old = f.line;
            let lines: Vec<_> = src.lines().collect();
            let stated = lines.get(old as usize - 1).copied();
            let quote = f
                .source_line
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let evidence = quote.or_else(|| stated.map(str::trim));
            let mut at = stated.map(|_| old);
            if let Some(text) = evidence {
                let mut hits = lines
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| l.trim() == text)
                    .map(|(n, _)| n);
                let index = hits.next();
                let unique = index.filter(|_| {
                    hits.next().is_none() && text.len() >= 8 && src.len() < 128 * 1024 - 512
                });
                if quote.is_some() && stated.map(str::trim) != quote {
                    at = unique.map(|n| n as u32 + 1);
                    if at.is_none() {
                        item.withheld = Some("Source quote did not match".into());
                        continue;
                    }
                }
                if let Some(n) = unique {
                    item.scope = Some(lines[n.saturating_sub(2)..n].join("\n"));
                }
            }
            item.line_verified = at.is_some();
            item.inline = at.is_some_and(|n| diff.right_path(&f.path, n).as_ref() == Some(&f.path));
            item.code = at.map(|n| lines[n as usize - 1].chars().take(240).collect());
            if at != Some(old) {
                let before = format!("{}:{}", f.path, old);
                let after = at
                    .map(|n| format!("{}:{}", f.path, n))
                    .unwrap_or_else(|| f.path.clone());
                for text in [&mut self.summary, &mut f.title, &mut f.body] {
                    *text = text.replace(&before, &after);
                }
                f.line = at.unwrap_or(old);
            }
        }
    }

    pub fn blocks(&self, level: &str) -> bool {
        self.items
            .iter()
            .any(|i| i.withheld.is_none() && rank(&i.finding.severity) <= rank(level))
    }

    pub fn count(&self) -> usize {
        self.items.iter().filter(|i| i.withheld.is_none()).count()
    }

    pub fn check_current(&self, current: &PrDetail) -> Result<()> {
        ensure!(
            current.number == self.pr && current.state == "OPEN",
            "PR is no longer open"
        );
        ensure!(
            current.head_ref_oid == self.head && current.base_ref_oid == self.base,
            crate::git::RevisionChanged
        );
        Ok(())
    }

    /// Match only repeated inline reports with stable source evidence. Do this
    /// before applying the cap so a repeat never crowds out a new finding.
    pub fn filter(&mut self, previous: &HashSet<u64>, limit: usize) -> HashSet<u64> {
        let mut next = HashSet::new();
        let mut count = 0;
        for item in self.items.iter_mut().filter(|i| i.withheld.is_none()) {
            let key = item.fingerprint();
            if key.is_some_and(|k| previous.contains(&k)) {
                item.withheld = Some("Already reported".into());
            } else if count >= limit {
                item.withheld = Some("Comment limit".into());
                continue;
            } else {
                count += 1;
            }
            if let Some(k) = key {
                next.insert(k);
            }
        }
        next
    }

    pub fn render(&self) -> (String, Vec<InlineComment>, usize) {
        let mut comments = Vec::new();
        let mut folded = String::new();
        let mut count = 0;
        for item in &self.items {
            if item.withheld.is_some() {
                continue;
            }
            count += 1;
            let f = &item.finding;
            let mut text = format!(
                "**[verdict-bot] {} · {}** ({:.0}% confidence)\n\n{}",
                f.severity.to_uppercase(),
                f.title.trim(),
                f.confidence * 100.,
                f.body.trim()
            );
            if item.inline {
                if let Some(s) = f.suggestion.as_deref().filter(|s| !s.trim().is_empty()) {
                    text.push_str(&format!("\n\n```suggestion\n{}\n```", s.trim_end()));
                }
                comments.push(InlineComment {
                    path: f.path.clone(),
                    line: f.line,
                    side: "RIGHT",
                    body: text,
                });
            } else {
                folded.push_str(&format!("\n\n`{}`\n\n{text}", item.location()));
            }
        }
        let label = if self.items.iter().any(|i| i.withheld.is_some()) {
            format!(
                "{count} finding{} to review.",
                if count == 1 { "" } else { "s" }
            )
        } else {
            format!("**{}**\n\n{}", self.verdict, self.summary.trim())
        };
        let mut body = format!("### Verdict · Automated review\n\n{label}");
        if !folded.is_empty() {
            body.push_str("\n\n#### Outside the diff");
            body.push_str(&folded);
        }
        body.push_str(&format!("\n\n---\nGenerated by [Verdict](https://github.com/kaimorales/verdict) with `{}`.\n<!-- verdict-review sha={} -->",self.model,self.head));
        (body, comments, count)
    }

    pub fn print(&self) {
        println!(
            "\n  {}#{}   {}   ·   {}\n  {}\n",
            self.repo,
            self.pr,
            &self.head[..8],
            self.model,
            self.title
        );
        for (n, item) in self.items.iter().enumerate() {
            let f = &item.finding;
            let dest =
                item.withheld
                    .as_deref()
                    .unwrap_or(if item.inline { "inline" } else { "summary" });
            println!(
                "  {:>2}  {:<8} {:>3.0}%   {}   ·   {}\n      {}\n      {}\n",
                n + 1,
                f.severity.to_uppercase(),
                f.confidence * 100.,
                item.location(),
                dest,
                f.title,
                f.body
            );
        }
        println!(
            "  {} eligible  ·  {} withheld  ·  local only\n",
            self.count(),
            self.items.len() - self.count()
        );
    }
}

impl Item {
    fn location(&self) -> String {
        if self.line_verified {
            format!("{}:{}", self.finding.path, self.finding.line)
        } else {
            self.finding.path.clone()
        }
    }

    fn fingerprint(&self) -> Option<u64> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let line = self.code.as_ref()?.trim();
        if line.len() < 8 || line.chars().count() >= 240 {
            return None;
        }
        let f = &self.finding;
        let title = f
            .title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        let mut h = DefaultHasher::new();
        (&f.path, line, title, &f.severity, self.scope.as_ref()?).hash(&mut h);
        Some(h.finish())
    }
}

fn rank(s: &str) -> usize {
    ["critical", "high", "medium", "low"]
        .iter()
        .position(|v| v.eq_ignore_ascii_case(s))
        .unwrap_or(4)
}

pub fn demo() -> Decision {
    let output: ReviewOutput =
        serde_json::from_str(include_str!("../examples/review.json")).unwrap();
    let pr = PrDetail {
        number: 42,
        title: "Retry failed checkout payments".into(),
        body: String::new(),
        is_draft: false,
        head_ref_oid: "e923fb1a".repeat(5),
        base_ref_oid: "f120b92c".repeat(5),
        is_cross_repository: false,
        state: "OPEN".into(),
        head_ref_name: "retry".into(),
        base_ref_name: "main".into(),
        additions: 2,
        deletions: 2,
        changed_files: 1,
    };
    let diff = DiffMap::parse(include_str!("../examples/payment.diff"));
    Decision::build(
        "example/store",
        &pr,
        "Example review".into(),
        false,
        output,
        &diff,
        0.75,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn suppresses_repeated_anchors_before_the_cap() {
        let mut a = demo();
        a.items[0].scope = Some("checkout".into());
        let prior = a.filter(&HashSet::new(), 1);
        assert_eq!(a.count(), 1);
        let mut b = demo();
        b.items[0].scope = Some("checkout".into());
        b.items[0].finding.line += 5;
        b.filter(&prior, 1);
        assert_eq!(b.items[0].withheld.as_deref(), Some("Already reported"));
        assert!(b.items[1].withheld.is_none());
        assert!(!b.blocks("high"));
        assert!(b.blocks("medium"));
        let mut other = demo();
        other.items[0].scope = Some("different function".into());
        other.filter(&prior, 1);
        assert!(other.blocks("high"));
        let mut c = demo();
        c.items[0].code = Some("const key = retry.getNewId()".into());
        c.filter(&prior, 1);
        assert!(c.blocks("high"));
    }
    #[test]
    fn keeps_unverified_line_numbers_out_of_comments() {
        let mut a = demo();
        a.items[0].inline = false;
        a.items[0].line_verified = false;
        let (summary, inline, _) = a.render();
        assert!(summary.contains("`src/checkout.ts`"));
        assert!(!summary.contains(":38"));
        assert_eq!(inline.len(), 1);
    }
}
