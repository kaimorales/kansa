//! Review a committed branch without GitHub, network fetches or PR state.
use crate::{github::PrDetail, review::ReviewEngine};
use anyhow::{bail, ensure, Result};
use std::process::Command;

pub fn check(
    engine: &ReviewEngine,
    repo: &str,
    base: &str,
    explain: bool,
    json: bool,
    fail_on: Option<&str>,
) -> Result<bool> {
    let git = |args: &[&str]| -> Result<String> {
        let output = crate::process::run(
            Command::new(&engine.cfg.github.git_bin)
                .args(args)
                .env("GIT_NO_LAZY_FETCH", "1"),
            None,
            std::time::Duration::from_secs(300),
            64 * 1024 * 1024,
        )?;
        if !output.status.success() {
            bail!(
                "git {} failed: {}",
                args[0],
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .trim_end_matches('\n')
            .to_owned())
    };
    let head = git(&["rev-parse", "--verify", "HEAD^{commit}"])?;
    let base_oid = git(&[
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{base}^{{commit}}"),
    ])?;
    let diff = git(&[
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        &format!("{base_oid}...{head}"),
        "--",
    ])?;
    ensure!(
        !diff.is_empty(),
        "No committed changes since the merge base with {base}"
    );
    let limit = engine.cfg.github.max_diff_bytes;
    ensure!(
        limit == 0 || diff.len() <= limit,
        "Branch diff exceeds max_diff_bytes ({limit})"
    );
    let root = git(&["rev-parse", "--show-toplevel"])?;
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("checkout");
    let dest = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("Invalid checkout path"))?;
    git(&[
        "clone",
        "--quiet",
        "--local",
        "--shared",
        "--no-checkout",
        "--",
        &root,
        dest,
    ])?;
    git(&["-C", dest, "checkout", "--quiet", "--detach", &head])?;
    let detail = PrDetail {
        head_ref_oid: head.clone(),
        base_ref_oid: base_oid,
        number: 0,
        is_draft: false,
        is_cross_repository: false,
        title: git(&["show", "-s", "--format=%s", &head])?,
        body: String::new(),
        state: "OPEN".into(),
        head_ref_name: head[..8].into(),
        base_ref_name: base.to_string(),
        changed_files: diff
            .lines()
            .filter(|l| l.starts_with("diff --git "))
            .count() as u64,
        additions: diff
            .lines()
            .filter(|l| l.starts_with('+') && !l.starts_with("+++ "))
            .count() as u64,
        deletions: diff
            .lines()
            .filter(|l| l.starts_with('-') && !l.starts_with("--- "))
            .count() as u64,
    };
    if explain {
        let diff_map = crate::diff::DiffMap::parse(&diff);
        let plan = engine.plan(repo, &detail, &diff, &path, &diff_map);
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "head":head,"base":detail.base_ref_oid,"repo":repo,"plan":plan
                }))?
            );
        } else {
            println!(
                "{}..{} · {} changed files · no models invoked",
                &detail.base_ref_oid[..8],
                &head[..8],
                detail.changed_files
            );
            println!(
                "{} · {} parallel call(s), {} maximum including verification and escalation",
                plan.primary, plan.parallel_calls, plan.max_calls
            );
            if let Some(index) = plan.syntax {
                println!(
                    "Index · {} parsed, {} reused, {} skipped",
                    index.parsed, index.reused, index.skipped
                );
            }
            if plan.trace_mode != crate::trace::Mode::Off {
                println!("Examples · {:?}", plan.trace_mode);
            }
            for (i, t) in plan.checks.iter().enumerate() {
                let role = if i < plan.specialists {
                    "specialist"
                } else {
                    "primary"
                };
                println!("\n{} ({role})\n{}", t.name, t.brief);
            }
            if let Some(judge) = plan.judge {
                if plan.trace_mode == crate::trace::Mode::Verify {
                    println!("\nVerify examples including clean results · {judge}");
                } else {
                    println!("\nVerifier if proposals exist · {judge}");
                }
            }
            if let Some(model) = plan.escalation {
                println!("Escalation if triggered · {model}");
            }
            if !plan.evidence.is_empty() {
                println!("\n{}", plan.evidence);
            }
        }
        return Ok(false);
    }
    let mut d = engine.analyze(repo, &detail, &diff, &path)?;
    d.filter(&Default::default(), engine.cfg.reviewer.max_comments);
    if json {
        println!("{}", serde_json::to_string_pretty(&d)?);
    } else {
        d.print();
    }
    Ok(fail_on.is_some_and(|level| d.blocks(level)))
}
