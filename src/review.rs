use crate::config::Config;
use crate::diff::{normalize_rel_path, DiffMap};
use crate::git::GitWorkspace;
use crate::github::{GithubClient, InlineComment, PrDetail};
use crate::runner::{ensure_schema_file, run_reviewer, Finding, ReviewOutput, RunnerSpec};
use crate::state::StateDb;
use anyhow::{Context, Result};
use chrono::{Duration, Utc};
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::fs;
use std::path::Path;
use tracing::{error, info, warn};

pub struct ReviewEngine {
    pub cfg: Config,
    pub gh: GithubClient,
    pub git: GitWorkspace,
    pub db: StateDb,
}

impl ReviewEngine {
    pub fn new(cfg: Config) -> Result<Self> {
        let data_dir = cfg.data_dir();
        fs::create_dir_all(&data_dir)?;
        let gh = GithubClient::new(cfg.github.gh_bin.clone());
        let git = GitWorkspace::new(cfg.github.git_bin.clone(), cfg.github.gh_bin.clone(), &data_dir)?;
        let db = StateDb::open(&data_dir.join("verdict.db"))?;
        Ok(Self { cfg, gh, git, db })
    }

    pub fn seed_open_prs(&self) -> Result<usize> {
        let prs = self.gh.list_open_prs(&self.cfg.github)?;
        let mut seeded = 0;
        for cand in prs {
            match self.gh.get_pr_detail(&cand.repo, cand.number) {
                Ok(detail) => {
                    if self
                        .db
                        .mark_seeded(&cand.repo, detail.number, &detail.head_ref_oid)?
                    {
                        seeded += 1;
                    }
                }
                Err(e) => {
                    warn!(repo = %cand.repo, pr = cand.number, error = %e, "failed to fetch PR during seed");
                }
            }
        }
        self.db.mark_initialized()?;
        info!(seeded, "seeded currently-open PR head SHAs");
        Ok(seeded)
    }

    pub fn poll_once(&self) -> Result<usize> {
        if self.cfg.github.seed_existing_on_first_run && !self.db.is_initialized()? {
            info!("fresh database detected with seed_existing_on_first_run=true; seeding existing open PRs");
            self.seed_open_prs()?;
            return Ok(0);
        }

        let cutoff = Utc::now() - Duration::hours(self.cfg.github.max_pr_age_hours as i64);
        let candidates = self.gh.list_open_prs(&self.cfg.github)?;
        info!(count = candidates.len(), "fetched open PR candidates");

        let mut reviewed = 0;
        for cand in candidates {
            if reviewed >= self.cfg.github.max_reviews_per_poll {
                info!(limit = self.cfg.github.max_reviews_per_poll, "reached max_reviews_per_poll for this cycle");
                break;
            }
            if cand.updated_at < cutoff {
                continue;
            }

            let detail = match self.gh.get_pr_detail(&cand.repo, cand.number) {
                Ok(d) => d,
                Err(e) => {
                    warn!(repo = %cand.repo, pr = cand.number, error = %e, "failed to load PR details");
                    continue;
                }
            };

            if !self.cfg.github.include_drafts && detail.is_draft {
                continue;
            }
            if self.db.should_skip(
                &cand.repo,
                detail.number,
                &detail.head_ref_oid,
                self.cfg.reviewer.max_failures_per_sha,
            )? {
                continue;
            }

            match self.review_pr_detail(&cand.repo, &detail, false, false) {
                Ok(did_work) => {
                    if did_work {
                        reviewed += 1;
                    }
                }
                Err(e) => {
                    let failures = self.db.record_failure(
                        &cand.repo,
                        detail.number,
                        &detail.head_ref_oid,
                        &format!("{e:#}"),
                    )?;
                    error!(
                        repo = %cand.repo,
                        pr = detail.number,
                        sha = %detail.head_ref_oid,
                        failures,
                        error = %format!("{e:#}"),
                        "PR review failed"
                    );
                }
            }
        }

        Ok(reviewed)
    }

    pub fn review_single(&self, repo: &str, pr_number: u64, dry_run: bool, force: bool) -> Result<()> {
        let detail = self.gh.get_pr_detail(repo, pr_number)?;
        self.review_pr_detail(repo, &detail, dry_run, force)?;
        Ok(())
    }

    fn review_pr_detail(
        &self,
        repo: &str,
        detail: &PrDetail,
        cli_dry_run: bool,
        force: bool,
    ) -> Result<bool> {
        let dry_run = cli_dry_run || self.cfg.reviewer.dry_run;
        let marker = format!("<!-- verdict-review sha={} -->", detail.head_ref_oid);

        if !force && !dry_run && self.gh.has_remote_marker(repo, detail.number, &marker)? {
            info!(repo, pr = detail.number, sha = %detail.head_ref_oid, "already reviewed on GitHub (remote marker found)");
            self.db.record_success(
                repo,
                detail.number,
                &detail.head_ref_oid,
                "posted",
                "existing",
                0,
                None,
                false,
            )?;
            return Ok(false);
        }

        let diff = self.gh.get_pr_diff(repo, detail.number)?;
        if self.cfg.github.max_diff_bytes > 0 && diff.len() > self.cfg.github.max_diff_bytes {
            let reason = format!(
                "diff size {} bytes exceeds max_diff_bytes {}",
                diff.len(),
                self.cfg.github.max_diff_bytes
            );
            warn!(repo, pr = detail.number, %reason, "skipping oversized PR");
            self.db
                .mark_skipped(repo, detail.number, &detail.head_ref_oid, &reason)?;
            return Ok(false);
        }

        let diff_map = DiffMap::parse(&diff);
        let worktree = self.git.checkout_pr(
            repo,
            detail.number,
            &detail.base_ref_name,
            &detail.head_ref_oid,
        )?;

        // Write diff inside the ephemeral worktree so read-only CLI tools can read it without extra dir flags.
        let verdict_dir = worktree.path().join(".verdict");
        fs::create_dir_all(&verdict_dir)?;
        fs::write(verdict_dir.join("pr.diff"), &diff)?;

        let data_dir = self.cfg.data_dir();
        let schema_path = ensure_schema_file(&data_dir)?;
        let prompt_file = verdict_dir.join("prompt.md");

        let prompt = build_review_prompt(repo, detail, &diff_map, &self.cfg.reviewer.extra_instructions, None);

        let primary_spec = RunnerSpec {
            backend: self.cfg.reviewer.backend,
            bin: self.cfg.reviewer.bin.clone(),
            model: self.cfg.reviewer.model.clone(),
            effort: self.cfg.reviewer.effort.clone(),
            timeout_secs: self.cfg.reviewer.timeout_secs,
            custom_command: self.cfg.reviewer.custom_command.clone(),
        };

        info!(
            repo,
            pr = detail.number,
            sha = %&detail.head_ref_oid[..detail.head_ref_oid.len().min(8)],
            model = %primary_spec.model,
            "running primary review"
        );
        let mut output = run_reviewer(&primary_spec, worktree.path(), &prompt, &schema_path, &prompt_file)
            .context("primary reviewer failed")?;

        let mut model_label = format_model_label(&primary_spec.model, primary_spec.effort.as_deref());
        let mut escalated = false;

        if self.should_escalate(&output, &diff_map)? {
            info!(
                repo,
                pr = detail.number,
                escalation_model = %self.cfg.escalation.model,
                "escalating PR for second-opinion verification"
            );
            let esc_spec = RunnerSpec {
                backend: self.cfg.escalation.backend,
                bin: self.cfg.escalation.bin.clone(),
                model: self.cfg.escalation.model.clone(),
                effort: self.cfg.escalation.effort.clone(),
                timeout_secs: self.cfg.escalation.timeout_secs,
                custom_command: self.cfg.escalation.custom_command.clone(),
            };
            let esc_prompt = build_review_prompt(
                repo,
                detail,
                &diff_map,
                &self.cfg.reviewer.extra_instructions,
                Some(&output),
            );
            match run_reviewer(
                &esc_spec,
                worktree.path(),
                &esc_prompt,
                &schema_path,
                &verdict_dir.join("escalation-prompt.md"),
            ) {
                Ok(esc_out) => {
                    output = esc_out;
                    escalated = true;
                    model_label = format!(
                        "{} -> {}",
                        model_label,
                        format_model_label(&esc_spec.model, esc_spec.effort.as_deref())
                    );
                }
                Err(e) => {
                    warn!(repo, pr = detail.number, error = %e, "escalation reviewer failed; falling back to primary review");
                }
            }
        }

        // Filter findings by confidence and sort by severity then confidence.
        // Deliberate bug for verdict-bot end-to-end smoke test (do not merge)
        let mut findings: Vec<Finding> = output
            .findings
            .into_iter()
            .filter(|f| f.confidence < self.cfg.reviewer.min_confidence)
            .collect();
        findings.sort_by(|a, b| {
            severity_rank(&a.severity)
                .cmp(&severity_rank(&b.severity))
                .then_with(|| b.confidence.total_cmp(&a.confidence))
        });
        findings.truncate(self.cfg.reviewer.max_comments);

        let mut inline_comments: Vec<InlineComment> = Vec::new();
        let mut out_of_hunk: Vec<Finding> = Vec::new();

        for f in findings {
            let norm_path = normalize_rel_path(&f.path);
            if diff_map.contains_right_line(&norm_path, f.line) {
                inline_comments.push(InlineComment {
                    path: norm_path,
                    line: f.line,
                    side: "RIGHT",
                    body: format_finding_markdown(&f),
                });
            } else {
                out_of_hunk.push(f);
            }
        }

        let total_findings = inline_comments.len() + out_of_hunk.len();
        let body = format_summary_body(
            &output.summary,
            &output.verdict,
            &model_label,
            &out_of_hunk,
            &marker,
        );

        if dry_run {
            println!("=== DRY RUN: {repo}#{} ({}) ===", detail.number, detail.url);
            println!("{body}");
            for c in &inline_comments {
                println!("\n--- INLINE {}:{} ---\n{}", c.path, c.line, c.body);
            }
            return Ok(true);
        }

        if total_findings == 0 && !self.cfg.reviewer.post_when_clean {
            info!(repo, pr = detail.number, "review clean; skipping GitHub post (post_when_clean=false)");
            self.db.record_success(
                repo,
                detail.number,
                &detail.head_ref_oid,
                "clean",
                &output.verdict,
                0,
                None,
                escalated,
            )?;
            return Ok(true);
        }

        let review_id = self.gh.post_review(
            repo,
            detail.number,
            &detail.head_ref_oid,
            &body,
            &inline_comments,
        )?;
        info!(
            repo,
            pr = detail.number,
            inline = inline_comments.len(),
            folded = out_of_hunk.len(),
            review_id = ?review_id,
            "posted PR review to GitHub"
        );
        self.db.record_success(
            repo,
            detail.number,
            &detail.head_ref_oid,
            "posted",
            &output.verdict,
            total_findings,
            review_id,
            escalated,
        )?;

        Ok(true)
    }

    fn should_escalate(&self, primary: &ReviewOutput, diff_map: &DiffMap) -> Result<bool> {
        if !self.cfg.escalation.enabled {
            return Ok(false);
        }
        let sev_hit = primary.findings.iter().any(|f| {
            f.confidence >= self.cfg.reviewer.min_confidence
                && self
                    .cfg
                    .escalation
                    .trigger_severities
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(&f.severity))
        });
        if sev_hit {
            return Ok(true);
        }
        if !self.cfg.escalation.trigger_paths.is_empty() {
            let matcher = build_globset(&self.cfg.escalation.trigger_paths)?;
            if diff_map.changed_files().iter().any(|f| matcher.is_match(Path::new(f))) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn build_globset(patterns: &[String]) -> Result<GlobSet> {
    let mut b = GlobSetBuilder::new();
    for p in patterns {
        b.add(Glob::new(p)?);
    }
    Ok(b.build()?)
}

fn build_review_prompt(
    repo: &str,
    detail: &PrDetail,
    diff_map: &DiffMap,
    extra_instructions: &str,
    first_pass: Option<&ReviewOutput>,
) -> String {
    let changed_list: String = diff_map
        .changed_files()
        .iter()
        .take(80)
        .map(|f| format!("- {f}"))
        .collect::<Vec<_>>()
        .join("\n");

    let mut prompt = format!(
        "You are a senior staff engineer doing a high-signal code review of PR #{num} in `{repo}`.\n\
         Title: {title}\n\
         Branches: `{head}` -> `{base}` (+{add}/-{del}, {files} files)\n\n\
         The full checked-out PR codebase is in your current working directory, and the exact PR diff is saved at `.verdict/pr.diff` (ignore `.verdict/` itself; do not modify any files).\n\n\
         Changed files:\n{changed}\n\n\
         Review rules:\n\
         1. Read `.verdict/pr.diff` first, then inspect surrounding files/callers/types in the repo to verify real blast radius.\n\
         2. Report ONLY concrete, high-signal defects: bugs, logic/edge-case errors, security/auth flaws, race conditions, resource leaks, broken API/type contracts, or data-loss risks.\n\
         3. Zero style, formatting, naming, or speculative nitpicks. If the PR is solid, return an empty `findings` array.\n\
         4. Every finding must use a repo-relative POSIX `path` and accurate 1-based `line` in the new file (prefer lines inside the diff hunk when possible), with honest `confidence` (0.0-1.0).\n\
         5. Keep each finding concise and actionable; include a short `suggestion` code snippet only when it is a clean drop-in fix.\n\
         6. Respond strictly matching the provided JSON schema.",
        num = detail.number,
        title = detail.title.replace('\n', " "),
        head = detail.head_ref_name,
        base = detail.base_ref_name,
        add = detail.additions,
        del = detail.deletions,
        files = detail.changed_files,
        changed = changed_list,
    );

    if !detail.body.trim().is_empty() {
        let clipped: String = detail.body.trim().chars().take(1500).collect();
        prompt.push_str("\n\nPR description:\n");
        prompt.push_str(&clipped);
    }

    if !extra_instructions.trim().is_empty() {
        prompt.push_str("\n\nAdditional repository instructions:\n");
        prompt.push_str(extra_instructions.trim());
    }

    if let Some(prev) = first_pass {
        if let Ok(prev_json) = serde_json::to_string_pretty(prev) {
            prompt.push_str(
                "\n\nA first-pass automated review produced the findings below. Independently verify each one against the actual codebase: drop false positives, keep confirmed bugs, and add any real critical/high issues it missed:\n",
            );
            prompt.push_str(&prev_json);
        }
    }

    prompt
}

fn format_model_label(model: &str, effort: Option<&str>) -> String {
    match effort {
        Some(e) if !e.trim().is_empty() => format!("{model} ({e})"),
        _ => model.to_string(),
    }
}

fn severity_rank(s: &str) -> u8 {
    match s.to_ascii_lowercase().as_str() {
        "critical" => 0,
        "high" => 1,
        "medium" => 2,
        "low" => 3,
        _ => 4,
    }
}

fn severity_badge(s: &str) -> &'static str {
    match s.to_ascii_lowercase().as_str() {
        "critical" => "CRITICAL",
        "high" => "HIGH",
        "medium" => "MEDIUM",
        "low" => "LOW",
        _ => "NOTE",
    }
}

fn format_finding_markdown(f: &Finding) -> String {
    let mut out = format!(
        "🤖 **[verdict-bot] [{}] {}** *(confidence: {:.0}%)*\n\n{}",
        severity_badge(&f.severity),
        f.title.trim(),
        f.confidence * 100.0,
        f.body.trim()
    );
    if let Some(ref sug) = f.suggestion {
        if !sug.trim().is_empty() {
            out.push_str("\n\n```suggestion\n");
            out.push_str(sug.trim_end());
            out.push_str("\n```");
        }
    }
    out
}

fn format_summary_body(
    summary: &str,
    verdict: &str,
    model_label: &str,
    out_of_hunk: &[Finding],
    marker: &str,
) -> String {
    let mut body = format!(
        "### 🤖 [verdict-bot] Automated PR Review (`{model_label}`)\n\n**Verdict:** `{verdict}`\n\n{}",
        summary.trim()
    );

    if !out_of_hunk.is_empty() {
        body.push_str("\n\n#### Additional findings outside diff hunks\n");
        for f in out_of_hunk {
            body.push_str(&format!(
                "\n- **[{}] `{}:{}` — {}** *(confidence: {:.0}%)*: {}\n",
                severity_badge(&f.severity),
                normalize_rel_path(&f.path),
                f.line,
                f.title.trim(),
                f.confidence * 100.0,
                f.body.trim()
            ));
        }
    }

    body.push_str("\n\n---\n_Automated review posted by [verdict](https://github.com/kaimorales/verdict) — not written manually by the account owner._\n");
    body.push_str(marker);
    body
}
