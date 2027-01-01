//! Review decisions shared by the daemon, one-shot reviews and the offline demo.
use crate::context::Source;
use crate::diff::{normalize_rel_path, DiffMap};
use crate::github::{InlineComment, PrDetail};
use crate::runner::{Finding, ReviewOutput};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const COMMENT_BYTES: usize = 65_535;
const MARKER_START: &str = "\n<!-- kansa-delivery ";
const MARKER_END: &str = " -->";
pub const DELIVERY_MARKER_BYTES: usize =
    MARKER_START.len() + 2 * crate::state::DELIVERY_TOKEN_BYTES + MARKER_END.len();

pub fn delivery_marker(token: &str) -> String {
    format!("{MARKER_START}{token}{MARKER_END}")
}

const OUTSIDE_HEADING: &str = "\n\n#### Outside the diff";
const SIZE_LIMIT: &str = "GitHub comment size limit";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Decision {
    pub repo: String,
    pub pr: u64,
    pub title: String,
    pub head: String,
    pub base: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<crate::config::ReviewMode>,
    pub escalated: bool,
    pub summary: String,
    pub verdict: String,
    pub items: Vec<Item>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pruned: Vec<crate::panel::audit::Pruned>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub traces: Vec<crate::trace::Example>,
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
        output: ReviewOutput,
        diff: &DiffMap,
        threshold: f64,
    ) -> Self {
        let mut verdict = output.verdict;
        if verdict == "approve" && !output.pruned.is_empty() {
            verdict = "comment".into();
        }
        let mut indexed: Vec<_> = output.findings.into_iter().enumerate().collect();
        indexed.sort_by(|(_, a), (_, b)| {
            rank(&a.severity)
                .cmp(&rank(&b.severity))
                .then_with(|| b.confidence.total_cmp(&a.confidence))
        });
        let mut traces = output.traces;
        for t in &mut traces {
            if t.finding > 0 {
                t.finding = indexed
                    .iter()
                    .position(|(i, _)| *i == t.finding - 1)
                    .expect("validated trace index")
                    + 1;
            }
        }
        let items = indexed
            .into_iter()
            .map(|(_, mut f)| {
                let anchor = diff.right_path(&f.path, f.line);
                let inline = anchor.is_some();
                f.path = anchor.unwrap_or_else(|| normalize_rel_path(&f.path));
                let withheld = if f.confidence < threshold {
                    Some(format!("Below {:.0}% confidence", threshold * 100.))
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
            mode: None,
            escalated,
            summary: output.summary,
            verdict,
            pruned: output.pruned,
            items,
            traces,
        }
    }

    /// Check evidence against committed blobs, without traversing checkout
    /// symlinks. Repair a misplaced citation only on a unique literal match.
    pub fn validate_sources(&mut self, bin: &str, dir: &std::path::Path, diff: &DiffMap) {
        let mut locations =
            std::collections::HashMap::<String, std::collections::BTreeSet<u32>>::new();
        for item in self.items.iter().filter(|item| item.withheld.is_none()) {
            locations
                .entry(item.finding.path.clone())
                .or_default()
                .insert(item.finding.line);
        }
        self.verify(diff, |path| {
            crate::context::source(bin, dir, path, locations.remove(path)?).ok()
        });
    }

    fn verify(&mut self, diff: &DiffMap, mut load: impl FnMut(&str) -> Option<Source>) {
        let mut files = std::collections::HashMap::new();
        let mut repairs = std::collections::BTreeMap::new();
        for item in self.items.iter_mut().filter(|i| i.withheld.is_none()) {
            item.line_verified = false;
            item.inline = false;
            item.code = None;
            item.scope = None;
            let f = &mut item.finding;
            if files.len() >= 32 && !files.contains_key(&f.path) {
                item.withheld = Some("Source verification budget".into());
                continue;
            }
            let src = files.entry(f.path.clone()).or_insert_with(|| load(&f.path));
            let Some(src) = src else {
                item.withheld = Some("Source file unavailable".into());
                continue;
            };
            let old = f.line;
            let lines: Vec<_> = src.prefix.lines().collect();
            let stated = old
                .checked_sub(1)
                .and_then(|n| lines.get(n as usize).copied())
                .or_else(|| src.cited.get(&old).map(String::as_str));
            let quote = f
                .source_line
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            // Beyond our bounded blob read we can still verify a complete,
            // exact quote at its given diff location. Never guess a new line
            // or suppress a repeat based on a partial file.
            if src.truncated && stated.is_none() {
                if let Some(code) = diff
                    .code(&f.path, old)
                    .filter(|code| code.chars().count() < 240 && Some(code.trim()) == quote)
                {
                    item.inline = true;
                    item.line_verified = true;
                    item.code = Some(code);
                    continue;
                }
            }
            let evidence = quote.or_else(|| stated.map(str::trim));
            let mut at = stated.map(|_| old);
            if let Some(text) = evidence {
                let mut hits = lines
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| l.trim() == text)
                    .map(|(n, _)| n);
                let index = hits.next();
                let unique =
                    index.filter(|_| !src.truncated && text.len() >= 8 && hits.next().is_none());
                if quote.is_some() && stated.map(str::trim) != quote {
                    at = unique.map(|n| n as u32 + 1);
                    if at.is_none() {
                        item.withheld = Some("Source quote did not match".into());
                        continue;
                    }
                }
                if let Some(n) = unique {
                    let scope = &lines[n.saturating_sub(2)..n];
                    if scope.iter().all(|l| l.len() < 512) {
                        item.scope = Some(scope.join("\n"));
                    }
                }
            }
            item.line_verified = at.is_some();
            item.code = at
                .and_then(|n| src.line(n))
                .map(|s| s.chars().take(240).collect());
            if let Some(snippet) = at.and_then(|n| diff.code(&f.path, n)) {
                if Some(&snippet) != item.code.as_ref() {
                    item.withheld = Some("Diff and source disagree".into());
                    continue;
                }
                item.inline = true;
            }
            if at != Some(old) {
                let before = format!("{}:{}", f.path, old);
                let after = at
                    .map(|n| format!("{}:{}", f.path, n))
                    .unwrap_or_else(|| f.path.clone());
                for text in [&mut f.title, &mut f.body] {
                    repair_citations(text, [(&before, &after)]);
                }
                repairs
                    .entry(before)
                    .and_modify(|target| {
                        // If one original location has competing corrections,
                        // retain only the filename in the shared summary.
                        if *target != after {
                            *target = f.path.clone();
                        }
                    })
                    .or_insert(after);
                f.line = at.unwrap_or(old);
            }
        }
        repair_citations(&mut self.summary, &repairs);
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
    /// before applying the cap so a repeat never crowds out a new finding, and
    /// visit candidates in severity/confidence order without moving `self.items`
    /// (so one-based trace finding references remain intact).
    pub fn filter(&mut self, previous: &HashSet<u64>, limit: Option<usize>) -> HashSet<u64> {
        self.select(previous, limit, false)
    }

    pub fn size_exclusions(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.withheld.as_deref() == Some(SIZE_LIMIT))
            .count()
    }

    pub fn filter_for_github(
        &mut self,
        previous: &HashSet<u64>,
        limit: Option<usize>,
    ) -> HashSet<u64> {
        self.select(previous, limit, true)
    }

    fn select(
        &mut self,
        previous: &HashSet<u64>,
        limit: Option<usize>,
        github: bool,
    ) -> HashSet<u64> {
        let mut next = HashSet::new();
        let mut seen = HashSet::new();
        let mut count = 0;
        let mut counts = [0usize; 5];
        let mut folded_bytes = 0;
        let footer_len = if github { self.footer().len() } else { 0 };
        let mut order: Vec<usize> = (0..self.items.len())
            .filter(|&idx| self.items[idx].withheld.is_none())
            .collect();
        order.sort_by(|&a, &b| {
            let fa = &self.items[a].finding;
            let fb = &self.items[b].finding;
            rank(&fa.severity)
                .cmp(&rank(&fb.severity))
                .then_with(|| fb.confidence.total_cmp(&fa.confidence))
                .then_with(|| a.cmp(&b))
        });
        for idx in order {
            // Only valid findings compete. Two different model citations
            // can resolve to one line, or a bad quote can precede a good one.
            let item = &self.items[idx];
            let f = &item.finding;
            let identity = (f.path.clone(), f.line, normalized_title(f));
            if seen.contains(&identity) {
                self.items[idx].withheld = Some("Duplicate".into());
                continue;
            }
            let key = item.fingerprint();
            if key.is_some_and(|k| previous.contains(&k)) {
                self.items[idx].withheld = Some("Already reported".into());
            } else if limit.is_some_and(|max| count >= max) {
                self.items[idx].withheld = Some("Comment limit".into());
                continue;
            } else {
                if github {
                    let bytes = item.github_text().len();
                    let mut proposed = counts;
                    proposed[rank(&f.severity)] += 1;
                    let folded = folded_bytes + if item.inline { 0 } else { bytes };
                    // Even an inline finding can change the breakdown in the review body.
                    let total = self.heading(proposed).len()
                        + footer_len
                        + DELIVERY_MARKER_BYTES
                        + if folded == 0 {
                            0
                        } else {
                            OUTSIDE_HEADING.len() + folded
                        };
                    if bytes > COMMENT_BYTES || total > COMMENT_BYTES {
                        self.items[idx].withheld = Some(SIZE_LIMIT.into());
                        continue;
                    }
                    counts = proposed;
                    folded_bytes = folded;
                }
                count += 1;
            }
            // An oversized copy should not hide a shorter duplicate that fits.
            seen.insert(identity);
            if let Some(k) = key {
                next.insert(k);
            }
        }
        next
    }

    // A verifier can have no publishable claim and still withhold approval.
    // Use the same rule for delivery and the local review history.
    pub fn is_clean(&self) -> bool {
        self.verdict == "approve"
            && self.items.is_empty()
            && self.pruned.is_empty()
            && !self.inconclusive()
    }

    fn inconclusive(&self) -> bool {
        self.traces
            .iter()
            .any(|t| t.outcome == crate::trace::Outcome::Unknown)
    }

    pub fn render(&self) -> (String, Vec<InlineComment>, usize) {
        let mut comments = Vec::new();
        let mut folded = String::new();
        let mut counts = [0usize; 5];
        for item in &self.items {
            if item.withheld.is_some() {
                continue;
            }
            let f = &item.finding;
            let level = rank(&f.severity);
            counts[level] += 1;
            let text = item.github_text();
            if item.inline {
                comments.push(InlineComment {
                    path: f.path.clone(),
                    line: f.line,
                    side: "RIGHT",
                    body: text,
                });
            } else {
                folded.push_str(&text);
            }
        }
        let count = counts.iter().sum::<usize>();
        let mut body = self.heading(counts);
        let summary_at = body.len();
        if !folded.is_empty() {
            body.push_str(OUTSIDE_HEADING);
            body.push_str(&folded);
        }
        body.push_str(&self.footer());
        let summary = if self.size_exclusions() > 0 {
            "Some findings exceeded the GitHub comment size limit."
        } else if !self.inconclusive() && self.pruned.is_empty() && self.items.len() == count {
            self.summary.trim()
        } else {
            ""
        };
        if !summary.is_empty()
            && body.len() + 2 + summary.len() + DELIVERY_MARKER_BYTES <= COMMENT_BYTES
        {
            body.insert_str(summary_at, &format!("\n\n{summary}"));
        }
        (body, comments, count)
    }

    fn footer(&self) -> String {
        format!("\n\n---\nAutomated by [Kansa](https://github.com/kaimorales/kansa) · `{:.8}` · `{}`\n<!-- kansa-review sha={} -->",self.head,self.model,self.head)
    }

    fn heading(&self, counts: [usize; 5]) -> String {
        let count = counts.iter().sum::<usize>();
        let status = match count {
            0 if self.is_clean() => "No findings".to_owned(),
            0 => "Review incomplete".to_owned(),
            n => {
                // Same byte length, so an exact fit still signals partial delivery.
                let label = if self.size_exclusions() > 0 {
                    "(partial)"
                } else {
                    "to review"
                };
                let noun = if n == 1 { "finding" } else { "findings" };
                format!("{n} {noun} {label}")
            }
        };
        let mut body = format!("## Kansa Review\n\n**{status}**");
        let breakdown = ["Critical", "High", "Medium", "Low", "Other"]
            .into_iter()
            .zip(counts)
            .filter(|(_, n)| *n > 0)
            .map(|(name, n)| format!("{n} {name}"))
            .collect::<Vec<_>>();
        if !breakdown.is_empty() {
            body.push_str(&format!(" · {}", breakdown.join(" · ")));
        }
        if self.inconclusive() {
            body.push_str("\n\nSome targeted checks were inconclusive.");
        }
        body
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
        println!("  {} · {}\n", self.verdict, self.summary.trim());
        for t in &self.traces {
            println!("  {} · {:?} · {}", t.check, t.outcome, t.evidence);
        }
        for (n, item) in self.items.iter().enumerate() {
            let f = &item.finding;
            let dest =
                item.withheld
                    .as_deref()
                    .unwrap_or(if item.inline { "inline" } else { "summary" });
            println!(
                "  {:>2}  {:<8} {:>3.0}%   {}   ·   {}\n      {}\n      {}",
                n + 1,
                f.severity.to_uppercase(),
                f.confidence * 100.,
                item.location(),
                dest,
                f.title,
                f.body
            );
            if let Some(replacement) = item.suggestion() {
                println!("      Suggested replacement");
                for line in replacement.trim_end().lines() {
                    println!("      + {line}");
                }
            }
            println!();
        }
        if !self.pruned.is_empty() {
            println!("  Withheld by verification · unverified candidates for local review");
            for entry in &self.pruned {
                let f = &entry.finding;
                println!("  {} #{} · {} {:.0}% · {}:{} (proposed)\n      {}\n      {}\n      Reason: {}\n",
                    entry.stage, entry.candidate, f.severity.to_uppercase(), f.confidence * 100.,
                    f.path, f.line, f.title, f.body, entry.reason);
            }
        }
        println!(
            "  {} eligible  ·  {} withheld  ·  local only\n",
            self.count(),
            self.items.len() - self.count()
        );
    }
}

impl Item {
    fn github_text(&self) -> String {
        let f = &self.finding;
        let mut text = format!(
            "{} **{} · {}**\n\n_Kansa · {:.0}% confidence_\n\n{}",
            ["🔴", "🟠", "🟡", "🔵", "⚪"][rank(&f.severity)],
            f.severity.to_uppercase(),
            f.title.trim(),
            f.confidence * 100.,
            f.body.trim()
        );
        if !self.inline {
            return format!("\n\n`{}`\n\n{text}", self.location());
        }
        if let Some(s) = self.suggestion() {
            text.push_str(&format!("\n\n```suggestion\n{}\n```", s.trim_end()));
        }
        text
    }

    fn suggestion(&self) -> Option<&str> {
        if !self.inline || self.withheld.is_some() {
            return None;
        }
        self.finding
            .suggestion
            .as_deref()
            .filter(|s| !s.trim().is_empty())
    }

    fn location(&self) -> String {
        if self.line_verified {
            format!("{}:{}", self.finding.path, self.finding.line)
        } else {
            self.finding.path.clone()
        }
    }

    fn fingerprint(&self) -> Option<u64> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let code = self.code.as_ref()?;
        let line = code.trim();
        if line.len() < 8 || code.chars().count() >= 240 {
            return None;
        }
        let f = &self.finding;
        let title = normalized_title(f);
        let mut h = DefaultHasher::new();
        (&f.path, line, title, &f.severity, self.scope.as_ref()?).hash(&mut h);
        Some(h.finish())
    }
}

fn normalized_title(f: &Finding) -> String {
    f.title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

// A correction to "jobs.rs:2" must not rewrite "jobs.rs:20" or
// "other/jobs.rs:2". Leave uncertain references alone.
fn repair_citations<'a>(
    text: &mut String,
    repairs: impl IntoIterator<Item = (&'a String, &'a String)>,
) {
    // Locate all references in the original text before applying any edit.
    let mut edits = Vec::new();
    for (before, after) in repairs {
        for (at, _) in text.match_indices(before) {
            let end = at + before.len();
            if text[..at]
                .chars()
                .next_back()
                .is_some_and(|c| !c.is_whitespace() && !"`([{\"'".contains(c))
                || text[end..].starts_with(char::is_alphanumeric)
            {
                continue;
            }
            edits.push((at, end, after));
        }
    }
    edits.sort_unstable();
    let mut corrected = String::new();
    let mut start = 0;
    for (at, end, after) in edits {
        if at < start {
            continue;
        }
        corrected.push_str(&text[start..at]);
        corrected.push_str(after);
        start = end;
    }
    if start > 0 {
        corrected.push_str(&text[start..]);
        *text = corrected;
    }
}

pub(crate) fn rank(s: &str) -> usize {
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
    fn github_summary_budget_preserves_priority_and_only_records_delivered_findings() {
        let mut d = demo();
        let mut template = d.items[0].clone();
        template.scope = Some("checkout".into());
        template.inline = false;
        template.finding.body = "駅".repeat(1100);
        d.items = (0..20)
            .map(|i| {
                let mut item = template.clone();
                item.finding.title = format!("Issue {i}");
                if i == 0 {
                    item.finding.severity = "medium".into();
                }
                item
            })
            .collect();
        let mut inline = template;
        inline.inline = true;
        inline.finding.title = "Independent inline issue".into();
        d.items.push(inline);
        let mut local = d.clone();
        local.filter(&HashSet::new(), None);
        assert_eq!(local.count(), 21);
        assert!(local.render().0.len() > COMMENT_BYTES);

        let keys = d.filter_for_github(&HashSet::new(), None);
        let (body, comments, count) = d.render();
        assert!(body.len() + DELIVERY_MARKER_BYTES <= COMMENT_BYTES);
        assert_eq!(comments.len(), 1);
        assert_eq!(count, 20);
        assert_eq!(keys.len(), count);
        assert!(body.contains(SIZE_LIMIT));
        assert!(body.contains("Issue 19"));
        assert!(!body.contains("Issue 0"));
        assert!(body.ends_with(&format!("<!-- kansa-review sha={} -->", d.head)));
        assert_eq!(d.items[0].withheld.as_deref(), Some(SIZE_LIMIT));
        assert!(!keys.contains(&d.items[0].fingerprint().unwrap()));
        local.filter_for_github(&keys, None);
        assert_eq!(local.count(), 1);
        assert!(local.items[0].withheld.is_none());
    }

    #[test]
    fn exact_github_body_boundary_uses_the_rendered_heading_and_footer() {
        let mut d = demo();
        d.items.truncate(1);
        d.summary.clear();
        d.items[0].inline = false;
        d.items[0].finding.body = "a".into();
        let db = crate::state::StateDb::open_in_memory().unwrap();
        let token = db.begin_delivery(&d, &HashSet::new()).unwrap();
        let marker = delivery_marker(&token);
        assert_eq!(marker, format!("\n<!-- kansa-delivery {token} -->"));
        let remaining = COMMENT_BYTES - marker.len() - d.render().0.len();
        d.items[0].finding.body.push_str(&"x".repeat(remaining));
        let mut over = d.clone();
        over.items[0].finding.body.push('x');
        d.filter_for_github(&HashSet::new(), None);
        let mut body = d.render().0;
        body.insert_str(body.rfind("\n<!-- kansa-review ").unwrap(), &marker);
        assert_eq!(body.len(), COMMENT_BYTES);
        assert_eq!(d.count(), 1);
        over.filter_for_github(&HashSet::new(), None);
        assert_eq!(over.count(), 0);
        assert_eq!(over.size_exclusions(), 1);
        assert!(!over.is_clean());

        let mut extra = d.items[0].clone();
        extra.finding.title = "Another issue".into();
        d.items.push(extra);
        d.filter_for_github(&HashSet::new(), None);
        let (body, _, count) = d.render();
        assert_eq!(count, 1);
        assert!(body.contains("1 finding (partial)"));
        assert!(body.len() + marker.len() <= COMMENT_BYTES);
    }

    #[test]
    fn oversized_first_copy_does_not_hide_a_deliverable_duplicate() {
        let mut d = demo();
        d.items.truncate(1);
        let mut short = d.items[0].clone();
        short.finding.confidence = 0.9;
        d.items[0].finding.suggestion = Some("x".repeat(COMMENT_BYTES));
        d.items.push(short);
        d.filter_for_github(&HashSet::new(), Some(1));
        assert_eq!(d.items[0].withheld.as_deref(), Some(SIZE_LIMIT));
        assert!(d.items[1].withheld.is_none());
        assert_eq!(d.render().1.len(), 1);
    }

    #[test]
    fn large_suggestion_and_summary_do_not_displace_other_findings() {
        let mut d = demo();
        d.items[0].finding.suggestion = Some("x".repeat(COMMENT_BYTES));
        d.filter_for_github(&HashSet::new(), Some(1));
        assert_eq!(d.items[0].withheld.as_deref(), Some(SIZE_LIMIT));
        assert!(d.items[1].withheld.is_none());
        assert_eq!(d.render().1.len(), 1);

        let mut d = demo();
        d.items.truncate(1);
        d.summary = "x".repeat(COMMENT_BYTES);
        d.filter_for_github(&HashSet::new(), None);
        let (body, comments, count) = d.render();
        assert_eq!((comments.len(), count), (1, 1));
        assert!(body.len() + DELIVERY_MARKER_BYTES <= COMMENT_BYTES);
        assert!(!body.contains(&d.summary));
    }

    #[test]
    fn public_format_counts_only_visible_findings_and_preserves_markers() {
        let mut d = demo();
        let (body, inline, count) = d.render();
        assert_eq!(count, 2);
        assert!(body.starts_with("## Kansa Review\n\n**2 findings to review** · 1 High · 1 Medium"));
        assert!(!body.contains("Low") && !body.contains(&d.summary));
        assert!(body.contains("Automated by [Kansa]"));
        assert!(body.contains("`e923fb1a` · `Example review`"));
        assert!(body.ends_with(&format!("<!-- kansa-review sha={} -->", d.head)));
        assert!(inline[0].body.starts_with("🟠 **HIGH · A retry"));
        assert!(inline[0].body.contains("_Kansa · 98% confidence_"));
        assert!(inline[0].body.contains("```suggestion"));
        d.items.clear();
        d.verdict = "approve".into();
        d.summary = "All good.".into();
        assert!(d.render().0.contains("**No findings**\n\nAll good."));
    }

    #[test]
    fn pruned_candidates_are_never_public_or_eligible() {
        let mut d = demo();
        let mut finding = d.items[0].finding.clone();
        finding.title = "PRIVATE CLAIM".into();
        d.pruned.push(crate::panel::audit::Pruned {
            stage: "verification".into(),
            candidate: 1,
            finding,
            reason: "PRIVATE REASON".into(),
        });
        d.items.clear();
        d.verdict = "approve".into();
        assert!(!d.is_clean());
        assert!(!d.blocks("low"));
        assert!(!d.render().0.contains("PRIVATE"));
        assert!(d.render().1.is_empty());
    }

    #[test]
    fn clean_requires_explicit_approval_without_even_withheld_findings() {
        let mut d = demo();
        d.verdict = "approve".into();
        assert!(!d.is_clean());
        for item in &mut d.items {
            item.withheld = Some("Below threshold".into());
        }
        assert!(!d.is_clean());
        d.items.clear();
        assert!(d.is_clean());
        for decision in ["request_changes", "comment"] {
            d.verdict = decision.into();
            assert!(!d.is_clean());
        }
    }

    #[test]
    fn suggestions_require_an_eligible_inline_location() {
        let mut item = demo().items.remove(0);
        assert_eq!(item.suggestion(), Some("    const key = order.paymentId;"));
        item.inline = false;
        assert_eq!(item.suggestion(), None);
        item.inline = true;
        item.withheld = Some("Repeated".into());
        assert_eq!(item.suggestion(), None);
        item.withheld = None;
        item.finding.suggestion = Some("  ".into());
        assert_eq!(item.suggestion(), None);
    }

    #[test]
    fn suppresses_repeated_anchors_before_the_cap() {
        let mut a = demo();
        a.items[0].scope = Some("checkout".into());
        let prior = a.filter(&HashSet::new(), Some(1));
        assert_eq!(a.count(), 1);
        let mut b = demo();
        b.items[0].scope = Some("checkout".into());
        b.items[0].finding.line += 5;
        b.filter(&prior, Some(1));
        assert_eq!(b.items[0].withheld.as_deref(), Some("Already reported"));
        assert!(b.items[1].withheld.is_none());
        assert!(!b.blocks("high"));
        assert!(b.blocks("medium"));
        let mut other = demo();
        other.items[0].scope = Some("different function".into());
        other.filter(&prior, Some(1));
        assert!(other.blocks("high"));
        let mut c = demo();
        c.items[0].code = Some("const key = retry.getNewId()".into());
        c.filter(&prior, Some(1));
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

    fn review(findings: Vec<Finding>, diff: &DiffMap) -> Decision {
        let pr = serde_json::from_value(serde_json::json!({
            "number":1, "title":"Fixture", "headRefOid":"a".repeat(40), "baseRefOid":"b".repeat(40),
            "isCrossRepository":false, "state":"OPEN", "headRefName":"test", "baseRefName":"main"
        }))
        .unwrap();
        let output = ReviewOutput {
            dispositions: None,
            pruned: vec![],
            questions: None,
            summary: "Test".into(),
            verdict: "comment".into(),
            findings,
            traces: vec![],
        };
        Decision::build(
            "example/test",
            &pr,
            "fixture".into(),
            false,
            output,
            diff,
            0.75,
        )
    }

    fn fixture_source(text: &str, truncated: bool) -> Option<Source> {
        Some(Source {
            prefix: text.into(),
            truncated,
            ..Source::default()
        })
    }

    fn finding(line: u32, quote: &str) -> Finding {
        Finding {
            path: "jobs.rs".into(),
            line,
            source_line: Some(quote.into()),
            title: "Missing retry".into(),
            body: "Check jobs.rs:2 (jobs.rs:20, other/jobs.rs:2)".into(),
            confidence: 0.9,
            severity: "high".into(),
            suggestion: None,
        }
    }

    #[test]
    fn deduplicates_verified_locations_after_sorting_and_repair() {
        let diff = DiffMap::parse("+++ b/jobs.rs\n@@ -0,0 +1,2 @@\n+retry(job);\n+cancel(job);");
        let mut bad = finding(2, "does_not_exist();");
        bad.confidence = 1.0;
        let mut corrected = finding(2, "retry(job);");
        corrected.confidence = 0.95;
        let mut duplicate = finding(1, "retry(job);");
        duplicate.title = "missing   RETRY".into();
        let mut other = finding(2, "cancel(job);");
        other.title = "Unconditional cancellation".into();
        other.severity = "medium".into();
        let mut d = review(vec![other, duplicate, corrected, bad], &diff);
        d.verify(&diff, |_| {
            fixture_source("retry(job);\ncancel(job);", false)
        });
        d.filter(&HashSet::new(), Some(2));
        assert_eq!(
            d.items[0].withheld.as_deref(),
            Some("Source quote did not match")
        );
        assert_eq!(d.items[2].withheld.as_deref(), Some("Duplicate"));
        let (_, comments, count) = d.render();
        assert_eq!(count, 2);
        assert_eq!(comments.len(), 2);
        assert_eq!(comments[0].line, 1);
        assert!(comments[0]
            .body
            .contains("Check jobs.rs:1 (jobs.rs:20, other/jobs.rs:2)"));
        assert_eq!(comments[1].line, 2);
    }

    #[test]
    fn truncated_files_allow_exact_diff_anchors_but_never_inferred_unique_matches() {
        let diff = DiffMap::parse("+++ b/jobs.rs\n@@ -0,0 +30000,1 @@\n+retry(job);");
        let mut d = review(
            vec![finding(100, "retry(job);"), finding(30000, "retry(job);")],
            &diff,
        );
        d.verify(&diff, |_| fixture_source("retry(job);\n", true));
        assert!(d.filter(&HashSet::new(), Some(1)).is_empty());
        assert_eq!(d.count(), 1);
        assert!(!d.items[0].line_verified);
        assert_eq!(d.render().1[0].line, 30000);
    }

    #[test]
    fn repeated_code_is_not_a_unique_anchor_or_suppression_key() {
        let diff = DiffMap::parse("+++ b/jobs.rs\n@@ -0,0 +1,2 @@\n+retry(job);\n+retry(job);");
        let mut d = review(
            vec![
                finding(99, "retry(job);"),
                finding(1, "retry(job);"),
                finding(2, "retry(job);"),
            ],
            &diff,
        );
        d.verify(&diff, |_| fixture_source("retry(job);\nretry(job);", false));
        assert!(d.filter(&HashSet::new(), Some(2)).is_empty());
        assert_eq!(d.count(), 2);
        assert!(d.items[0].withheld.is_some());
        assert_eq!(d.render().1.len(), 2);
    }

    #[test]
    fn rejects_mismatched_inline_source() {
        let diff = DiffMap::parse("+++ b/jobs.rs\n@@ -0,0 +1 @@\n+retry(job);");
        let mut d = review(vec![finding(1, "cancel(job);")], &diff);
        d.verify(&diff, |_| fixture_source("cancel(job);", false));
        assert_eq!(d.count(), 0);
        assert_eq!(
            d.items[0].withheld.as_deref(),
            Some("Diff and source disagree")
        );
    }

    #[test]
    fn indented_truncated_snippets_do_not_suppress_future_findings() {
        let mut d = demo();
        d.items[0].scope = Some("checkout".into());
        d.items[0].code = Some(format!("    {}", "x".repeat(236)));
        assert!(d.filter(&HashSet::new(), Some(1)).is_empty());
    }

    #[test]
    fn summary_corrections_never_rewrite_each_other() {
        let diff = DiffMap::parse("+++ b/jobs.rs\n@@ -0,0 +1,2 @@\n+retry(job);\n+cancel(job);");
        let mut d = review(
            vec![finding(2, "retry(job);"), finding(1, "cancel(job);")],
            &diff,
        );
        d.summary = "Retry at jobs.rs:2 then cancel at jobs.rs:1.".into();
        d.verify(&diff, |_| {
            fixture_source("retry(job);\ncancel(job);", false)
        });
        assert_eq!(d.summary, "Retry at jobs.rs:1 then cancel at jobs.rs:2.");
    }
    #[test]
    fn checks_late_quotes_in_the_commit_even_outside_the_patch() {
        let tmp = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            assert!(std::process::Command::new("git")
                .current_dir(tmp.path())
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.org",
                    "-c",
                    "commit.gpgsign=false"
                ])
                .args(args)
                .status()
                .unwrap()
                .success());
        };
        git(&["init", "-q"]);
        let file = tmp.path().join("jobs.rs");
        let mut contents = "work();\n".repeat(30000);
        contents.push_str("retry(job);\ncancel(job);\n");
        std::fs::write(&file, contents).unwrap();
        git(&["add", "jobs.rs"]);
        git(&["commit", "-qm", "fixture"]);
        std::fs::write(file, "edited();\n").unwrap();
        let diff = DiffMap::parse("+++ b/jobs.rs\n@@ -0,0 +30002,1 @@\n+cancel(job);");
        let mut d = review(
            vec![
                finding(30001, "retry(job);"),
                finding(30002, "cancel(job);"),
                finding(30002, "retry(job);"),
                finding(30003, "retry(job);"),
            ],
            &diff,
        );
        d.validate_sources("git", tmp.path(), &diff);
        assert!(d.filter(&HashSet::new(), Some(10)).is_empty());
        assert_eq!(d.count(), 2);
        assert!(d.items[0].line_verified && !d.items[0].inline);
        assert_eq!(d.items[0].code.as_deref(), Some("retry(job);"));
        assert!(d.items[1].line_verified && d.items[1].inline);
        for item in &d.items[2..] {
            assert_eq!(item.withheld.as_deref(), Some("Source quote did not match"));
        }
    }

    #[test]
    fn uncapped_filter_keeps_all_unique_findings_and_capped_filter_enforces_severity_order() {
        let diff = DiffMap::parse("+++ b/jobs.rs\n@@ -0,0 +1,16 @@\n+a();\n");
        let findings: Vec<_> = (1..=15)
            .map(|n| {
                let mut f = finding(n, "a();");
                f.title = format!("Issue {n}");
                f.severity = if n <= 5 { "medium" } else { "high" }.into();
                f.confidence = 0.8 + (n as f64) * 0.01;
                f
            })
            .collect();
        let mut uncapped = review(findings, &diff);
        uncapped.filter(&HashSet::new(), None);
        assert_eq!(uncapped.count(), 15);
        assert!(uncapped.items.iter().all(|i| i.withheld.is_none()));

        // Even if items are out of severity order, capping never drops a
        // higher-severity finding behind a lower-severity one, and a duplicate
        // keeps the higher-severity entry.
        let mut d = demo();
        d.items.reverse(); // Low/medium now precede high.
        assert_eq!(d.items[0].finding.severity, "low");
        d.items[0].withheld = None;
        d.items[0].finding.confidence = 0.99;
        let mut low_dup = d.items[2].clone();
        low_dup.finding.severity = "low".into();
        low_dup.finding.confidence = 1.0;
        d.items.insert(0, low_dup);

        d.filter(&HashSet::new(), Some(2));
        assert_eq!(d.count(), 2);
        assert_eq!(d.items[0].withheld.as_deref(), Some("Duplicate"));
        assert_eq!(d.items[1].withheld.as_deref(), Some("Comment limit"));
        assert!(d.items[2].withheld.is_none()); // medium
        assert!(d.items[3].withheld.is_none()); // high
    }
}
