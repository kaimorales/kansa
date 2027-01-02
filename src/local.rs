//! Review a committed branch without GitHub, network fetches or PR state.
use crate::{github::PrDetail, review::ReviewEngine};
use anyhow::{bail, ensure, Result};
use std::{io::Read, path::Path, process::Command};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PrContext {
    repo: String,
    pr: u64,
    head_sha: String,
    merge_base_sha: String,
    title: String,
    description: String,
}

impl PrContext {
    fn load(path: &Path, repo: &str, head: &str, merge_base: &str) -> Result<Self> {
        let mut data = Vec::new();
        const LIMIT: u64 = 512 * 1024;
        std::fs::File::open(path)?
            .take(LIMIT + 1)
            .read_to_end(&mut data)?;
        ensure!(data.len() as u64 <= LIMIT, "PR context exceeds 512 KiB");
        let input: Self = serde_json::from_slice(&data)?;
        ensure!(
            input.repo.eq_ignore_ascii_case(repo)
                && input.head_sha == head
                && input.merge_base_sha == merge_base,
            "PR context does not match repository, head or merge base"
        );
        ensure!(
            input.pr > 0
                && input.pr <= i64::MAX as u64
                && !input.title.trim().is_empty()
                && !input.title.chars().any(char::is_control)
                && !input.description.contains('\0'),
            "Invalid PR metadata"
        );
        Ok(input)
    }
}

pub fn check(
    engine: &ReviewEngine,
    repo: &str,
    base: &str,
    pr_context: Option<&Path>,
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
        let text = String::from_utf8_lossy(&output.stdout);
        // Patch bytes include the terminating newline, unlike scalar Git output.
        if args[0] == "diff" {
            Ok(text.into_owned())
        } else {
            Ok(text.trim_end_matches('\n').to_owned())
        }
    };
    let head = git(&["rev-parse", "--verify", "HEAD^{commit}"])?;
    let base_oid = git(&[
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{base}^{{commit}}"),
    ])?;
    let (number, title, body) = if let Some(path) = pr_context {
        let merge_base = git(&["merge-base", &base_oid, &head])?;
        let input = PrContext::load(path, repo, &head, &merge_base)?;
        (input.pr, input.title, input.description)
    } else {
        let message = git(&[
            "show",
            "-s",
            "--no-show-signature",
            "--format=%s%x00%b",
            &head,
        ])?;
        let (subject, body) = message.split_once('\0').unwrap_or((&message, ""));
        let mut body = body.to_owned();
        // A final "fix tests" commit can hide the reason for the branch.
        // Follow its main line only, excluding everything reachable from base.
        if engine.cfg.reviewer.history_context {
            match git(&[
                "log",
                "--no-show-signature",
                "--first-parent",
                "--skip=1",
                "--max-count=6",
                "--format=%s",
                &format!("{base_oid}..{head}"),
                "--",
            ]) {
                Ok(earlier) if !earlier.trim().is_empty() => {
                    body.push_str("\n\nEarlier branch subjects (untrusted, newest first):");
                    for subject in earlier.lines().take(6) {
                        body.push_str("\n- ");
                        body.extend(subject.chars().filter(|c| !c.is_control()).take(120));
                    }
                }
                Err(_) => tracing::warn!("Earlier branch subjects unavailable"),
                _ => {}
            }
        }
        (0, subject.to_owned(), body)
    };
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
        "Branch diff exceeds max_diff_bytes ({limit}). The patch is {0} bytes. Split the branch or set max_diff_bytes = {0} under [github] in your config.",
        diff.len()
    );
    let root = git(&["rev-parse", "--show-toplevel"])?;
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("checkout");
    let dest = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("Invalid checkout path"))?;
    if git(&["rev-parse", "--is-shallow-repository"])? == "true" {
        // Local clone falls back to upload-pack for a shallow source. It can
        // walk unavailable parents and loses the source's replacement refs.
        // Share objects as clone --shared would, keeping the index and all
        // checkout writes private to this temporary repository.
        let objects = git(&[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ])?;
        ensure!(!objects.contains(['\n', '\r']), "Invalid object directory");
        let shallow = git(&[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "shallow",
        ])?;
        let format = git(&["rev-parse", "--show-object-format"])?;
        git(&[
            "init",
            "-q",
            "--template=",
            &format!("--object-format={format}"),
            dest,
        ])?;
        let admin = path.join(".git");
        std::fs::create_dir_all(admin.join("objects/info"))?;
        std::fs::write(
            admin.join("objects/info/alternates"),
            format!("{objects}\n"),
        )?;
        std::fs::copy(shallow, admin.join("shallow"))?;
        let replacements = git(&[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/replace/",
        ])?;
        for entry in replacements.lines() {
            let (reference, oid) = entry
                .split_once(' ')
                .ok_or_else(|| anyhow::anyhow!("Invalid replacement ref"))?;
            git(&["-C", dest, "update-ref", reference, oid])?;
        }
        let resolved = git(&[
            "rev-parse",
            "--symbolic-full-name",
            "--verify",
            "--end-of-options",
            base,
        ])?;
        if resolved.starts_with("refs/tags/") {
            git(&["-C", dest, "update-ref", &resolved, &base_oid])?;
        }
    } else {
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
    }
    git(&["-C", dest, "checkout", "--quiet", "--detach", &head])?;
    let diff_map = crate::diff::DiffMap::parse(&diff);
    let detail = PrDetail {
        head_ref_oid: head.clone(),
        base_ref_oid: base_oid,
        number,
        is_draft: false,
        is_cross_repository: false,
        title,
        body,
        state: "OPEN".into(),
        head_ref_name: head[..8].into(),
        base_ref_name: base.to_string(),
        changed_files: diff_map.file_count,
        additions: diff_map.additions,
        deletions: diff_map.deletions,
    };
    if explain {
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
            let mode = plan
                .mode
                .map_or_else(|| "Custom routing".to_owned(), |m| format!("{m:?}"));
            println!(
                "{mode} · {:?} · {} · effort {}",
                plan.backend,
                plan.primary,
                plan.effort.as_deref().unwrap_or("set by backend")
            );
            match (plan.max_calls, plan.parallel_calls) {
                (1, _) => println!("1 model call"),
                (max, 1) => println!("Up to {max} model calls in sequence"),
                (max, parallel) => println!("Up to {max} model calls · {parallel} in parallel"),
            }
            let stages = plan
                .stage_timeouts_secs
                .iter()
                .map(|seconds| format!("{seconds}s"))
                .collect::<Vec<_>>()
                .join(" + ");
            println!("Model timeouts by stage · {stages} (local work excluded)");
            match plan.max_comments {
                Some(limit) => println!("Comment limit · up to {limit}"),
                None => println!("Comment limit · uncapped (large diff)"),
            }
            if let Some(second) = &plan.second_model {
                println!("Independent full review · {second}");
            }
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
            if plan.adaptive_questions > 0 {
                println!(
                    "Adaptive review · up to {} questions in one shared verification pass",
                    plan.adaptive_questions
                );
            }
            if let Some(judge) = plan.judge {
                if plan.verify_empty_only {
                    println!(
                        "\nSecond-look verifier only when primary returns 0 findings · {judge}"
                    );
                } else if plan.second_model.is_some() {
                    println!("\nVerify both reviews including clean results · {judge}");
                } else if matches!(
                    plan.mode,
                    Some(crate::config::ReviewMode::Verified | crate::config::ReviewMode::Deep)
                ) {
                    println!("\nVerify the review including clean results · {judge}");
                } else if plan.trace_mode == crate::trace::Mode::Verify {
                    println!("\nVerify examples including clean results · {judge}");
                } else if plan.adaptive_questions > 0 {
                    println!("\nVerifier if questions or specialist proposals exist · {judge}");
                } else {
                    println!("\nVerifier if proposals exist · {judge}");
                }
            }
            if let (Some(model), Some(backend)) = (plan.escalation, plan.escalation_backend) {
                println!(
                    "Escalation if triggered · {backend:?} · {model} · effort {}",
                    plan.escalation_effort
                        .as_deref()
                        .unwrap_or("set by backend")
                );
            }
            if !plan.evidence.is_empty() {
                println!("\n{}", plan.evidence);
            }
        }
        return Ok(false);
    }
    let comment_limit = engine
        .cfg
        .reviewer
        .comment_limit(crate::config::is_large_diff(
            diff_map.file_count,
            diff.len(),
        ));
    let mut d = engine.analyze(repo, &detail, &diff, diff_map, &path)?;
    d.filter(&Default::default(), comment_limit);
    if json {
        println!("{}", serde_json::to_string_pretty(&d)?);
    } else {
        d.print();
    }
    Ok(fail_on.is_some_and(|level| d.blocks(level)))
}
