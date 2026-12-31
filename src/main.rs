mod adaptive;
mod config;
mod context;
mod decision;
mod diff;
mod feedback;
mod git;
mod github;
mod index;
mod investigations;
mod local;
mod panel;
mod process;

mod review;
mod runner;
mod state;
mod syntax;
mod trace;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use config::Config;
use review::ReviewEngine;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;
use tracing::{error, info};

#[derive(Parser)]
#[command(name = "kansa", version, about)]
struct Cli {
    /// Path to config.toml (defaults to platform config dir)
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Review the committed branch locally, with no GitHub requests or posts
    Check {
        #[arg(long, value_enum, hide = true)]
        mode: Option<config::ReviewMode>,
        /// Inspect evidence and the call budget without running any model
        #[arg(long, conflicts_with = "fail_on")]
        explain: bool,
        /// Explicit owner/repo for matching local human feedback
        #[arg(long)]
        repo: Option<String>,
        /// Read pinned PR number, title and description from a local JSON file
        #[arg(long, requires = "repo")]
        pr_context: Option<PathBuf>,
        /// Compare from the merge base of this ref and HEAD
        #[arg(long, default_value = "main")]
        base: String,
        #[arg(long)]
        json: bool,
        /// Exit 2 for eligible findings at this severity or higher
        #[arg(long,value_parser=["critical","high","medium","low"])]
        fail_on: Option<String>,
    },
    /// Add, list or remove human review feedback in the local data store
    Feedback(feedback::FeedbackArgs),
    /// Trace earlier fixes and references for tracked files, from the repo root
    Context {
        #[arg(required = true)]
        files: Vec<String>,
    },
    /// Explore a sample review offline, without credentials or a model
    Demo {
        /// Print the sample decisions as machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Check your configuration, tools and GitHub login without running a review
    Doctor,
    /// Write a starter config.toml at the default config path
    Init {
        /// GitHub login or organization to watch
        #[arg(long)]
        owner: Option<String>,
        /// Restrict automatic polling to one owner/repository
        #[arg(long, conflicts_with = "owner")]
        repo: Option<String>,
        /// Choose the installed reviewer CLI for the starter config
        #[arg(long,value_parser=["codex","claude","agy","opencode"])]
        backend: Option<String>,
        #[arg(long)]
        force: bool,
    },
    /// Record all currently-open PR head SHAs so first run does not review old PRs
    Seed,
    /// Run a single poll cycle and exit
    Once {
        #[arg(long, value_enum, hide = true)]
        mode: Option<config::ReviewMode>,
    },
    /// Watch GitHub repositories and review new PRs and pushes automatically
    #[command(alias = "daemon")]
    Watch {
        #[arg(long, value_enum, hide = true)]
        mode: Option<config::ReviewMode>,
    },
    /// Review one specific PR on demand (e.g. `kansa review owner/repo#42`)
    Review {
        #[arg(long, value_enum, hide = true)]
        mode: Option<config::ReviewMode>,
        /// Target PR formatted as owner/repo#number
        target: String,
        /// Print the review locally without posting to GitHub
        #[arg(long)]
        dry_run: bool,
        /// Review even if already reviewed for this commit SHA
        #[arg(long)]
        force: bool,
    },
    /// Reconcile one pending delivery with GitHub, without posting
    Resolve {
        /// Pull request in owner/repo#number format
        target: String,
        /// Full pending commit ID from kansa status --pending
        #[arg(long)]
        sha: String,
        /// I verified the review was never posted. Allow a future retry.
        #[arg(long)]
        confirm_not_sent: bool,
    },
    /// Show review totals and recent history from SQLite
    Status {
        #[arg(short, long, default_value_t = 15)]
        limit: usize,
        /// Show only unresolved GitHub deliveries, with full commit IDs
        #[arg(long)]
        pending: bool,
    },
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("kansa=info")),
        )
        // Keep redirected stage timings readable by log consumers in CI.
        .with_ansi(
            std::io::stderr().is_terminal()
                && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty()),
        )
        .with_writer(std::io::stderr)
        .with_target(false)
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::Feedback(args) => {
            let (cfg, _) = Config::load(cli.config.as_deref())?;
            feedback::run(&cfg.data_dir(), args)
        }
        Commands::Check {
            mode,
            explain,
            repo,
            pr_context,
            base,
            json,
            fail_on,
        } => {
            let (mut cfg, _) = Config::load_with_mode(cli.config.as_deref(), mode)?;
            if let Some(name) = &repo {
                parse_pr_target(&format!("{name}#1"))?;
            }
            let evidence_dir = std::path::absolute(cfg.data_dir())?;
            let tmp = tempfile::tempdir()?;
            cfg.storage.data_dir = tmp.path().display().to_string();
            let mut engine = ReviewEngine::new(cfg)?;
            engine.evidence_dir = evidence_dir;
            let fail = local::check(
                &engine,
                repo.as_deref().unwrap_or("local"),
                &base,
                pr_context.as_deref(),
                explain,
                json,
                fail_on.as_deref(),
            )?;
            drop(tmp);
            if fail {
                std::process::exit(2)
            }
            Ok(())
        }
        Commands::Context { files } => {
            let (bin, store, enabled) =
                if cli.config.is_some() || config::default_config_path().try_exists()? {
                    let cfg = Config::load(cli.config.as_deref())?.0;
                    let store = cfg.data_dir();
                    (cfg.github.git_bin, store, cfg.reviewer.syntax_index)
                } else {
                    ("git".to_owned(), config::default_data_dir(), true)
                };
            let dir = std::path::Path::new(".");
            let leads = context::inspect(&bin, dir, "HEAD", &files, None)?;
            let mut shown = false;
            if enabled {
                match index::inspect(&bin, dir, &store, &files, None, false) {
                    Ok(index) => {
                        println!(
                            "Syntax index: {} parsed, {} reused, {} skipped",
                            index.parsed, index.reused, index.skipped
                        );
                        if !index.text.is_empty() {
                            println!("{}", index.text);
                            shown = true;
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error=%e,"Syntax index unavailable. Using history and references.")
                    }
                }
            }
            if !leads.is_empty() {
                println!("{leads}");
            } else if !shown {
                println!("No related history or references found.");
            }
            Ok(())
        }
        Commands::Demo { json } => {
            let d = decision::demo();
            if json {
                println!("{}", serde_json::to_string_pretty(&d)?);
            } else {
                d.print();
            }
            Ok(())
        }
        Commands::Doctor => doctor(&Config::load(cli.config.as_deref())?.0),
        Commands::Init {
            force,
            owner,
            repo,
            backend,
        } => {
            if let Some(repo) = repo.as_deref() {
                parse_pr_target(&format!("{repo}#1"))?;
            }
            let path = Config::write_example(
                cli.config.as_deref(),
                force,
                owner.as_deref(),
                repo.as_deref(),
                backend.as_deref(),
            )?;
            println!("Wrote starter config to {}", path.display());
            Ok(())
        }
        Commands::Seed => {
            let (cfg, path) = Config::load(cli.config.as_deref())?;
            info!(config = %path.display(), "loaded config");
            let engine = ReviewEngine::new(cfg)?;
            let count = engine.seed_open_prs()?;
            println!("Seeded {count} open PR(s).");
            Ok(())
        }
        Commands::Once { mode } => {
            let (cfg, path) = Config::load_with_mode(cli.config.as_deref(), mode)?;
            info!(config = %path.display(), "loaded config");
            let engine = ReviewEngine::new(cfg)?;
            let count = engine.poll_once()?;
            info!(reviewed = count, "poll cycle complete");
            Ok(())
        }
        Commands::Watch { mode } => {
            let (cfg, path) = Config::load_with_mode(cli.config.as_deref(), mode)?;
            let interval = Duration::from_secs(cfg.github.poll_interval_secs.max(15));
            info!(
                config = %path.display(),
                owners = ?cfg.github.owners,
                interval_secs = interval.as_secs(),
                model = %cfg.reviewer.model,
                "starting kansa watch"
            );
            let engine = ReviewEngine::new(cfg)?;
            let mut delay = interval;
            loop {
                let result = engine.poll_once();
                let limited = result
                    .as_ref()
                    .is_err_and(|e| e.is::<github::RateLimited>());
                delay = poll_delay(interval, delay, limited);
                if let Err(e) = result {
                    error!(error = %format!("{e:#}"),retry_secs=delay.as_secs(),"poll cycle error");
                }
                thread::sleep(delay);
            }
        }
        Commands::Review {
            mode,
            target,
            dry_run,
            force,
        } => {
            let (repo, pr_number) = parse_pr_target(&target)?;
            let (cfg, _) = Config::load_with_mode(cli.config.as_deref(), mode)?;
            let engine = ReviewEngine::new(cfg)?;
            engine.review_single(&repo, pr_number, dry_run, force)
        }
        Commands::Resolve {
            target,
            sha,
            confirm_not_sent,
        } => {
            let (repo, number) = parse_pr_target(&target)?;
            let (cfg, _) = Config::load(cli.config.as_deref())?;
            ReviewEngine::new(cfg)?.resolve(&repo, number, &sha, confirm_not_sent)
        }
        Commands::Status { limit, pending } => {
            let (cfg, path) = Config::load(cli.config.as_deref())?;
            let engine = ReviewEngine::new(cfg)?;
            let sum = engine.db.summary()?;
            println!("Config: {}", path.display());
            println!("Data:   {}", engine.cfg.data_dir().display());
            if engine.cfg.github.max_reviews_per_day > 0 {
                let used = engine
                    .db
                    .recent_attempts(chrono::Utc::now() - chrono::Duration::hours(24))?;
                println!(
                    "Budget: {used}/{} reviews in last 24h",
                    engine.cfg.github.max_reviews_per_day
                );
            }
            println!(
                "Totals: {} total | {} posted | {} pending | {} clean | {} quiet | {} seeded | {} failed | {} skipped\n",
                sum.total, sum.posted, sum.pending, sum.clean, sum.quiet, sum.seeded, sum.failed, sum.skipped
            );
            for r in engine.db.recent(limit, pending)? {
                let short_sha = if r.status == "pending" {
                    &r.head_sha
                } else {
                    r.head_sha.get(..7).unwrap_or(&r.head_sha)
                };
                let esc = if r.escalated { " [escalated]" } else { "" };
                let rid = r
                    .github_review_id
                    .map(|id| format!(" review_id={id}"))
                    .unwrap_or_default();
                let err = r
                    .error
                    .as_deref()
                    .map(|e| format!(" err={}", e.lines().next().unwrap_or(e)))
                    .unwrap_or_default();
                println!(
                    "{} | {:<7} | {}#{} ({}) | comments={} | verdict={}{}{}{}",
                    r.updated_at,
                    r.status,
                    r.repo,
                    r.pr_number,
                    short_sha,
                    r.comment_count,
                    r.verdict.as_deref().unwrap_or("-"),
                    esc,
                    rid,
                    err
                );
            }
            Ok(())
        }
    }
}

fn poll_delay(interval: Duration, previous: Duration, limited: bool) -> Duration {
    if limited {
        previous
            .saturating_mul(2)
            .clamp(Duration::from_secs(60), Duration::from_secs(900))
            .max(interval)
    } else {
        interval
    }
}

fn parse_pr_target(target: &str) -> Result<(String, u64)> {
    let Some((repo, num_str)) = target.split_once('#') else {
        bail!("expected PR target in `owner/repo#number` format, got `{target}`");
    };
    let parts: Vec<_> = repo.split('/').collect();
    if parts.len() != 2
        || parts.iter().any(|p| {
            p.is_empty()
                || matches!(*p, "." | "..")
                || p.starts_with('-')
                || !p
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        })
    {
        bail!("expected `owner/repo#number`, got `{target}`");
    }
    let num: u64 = num_str
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid PR number in `{target}`"))?;
    anyhow::ensure!(num > 0 && num <= i64::MAX as u64, "PR number out of range");
    Ok((repo.to_ascii_lowercase(), num))
}

fn doctor(cfg: &Config) -> Result<()> {
    use std::process::Command;
    let mut ok = true;
    let mut check = |name: &str, pass: bool| {
        println!("{}  {name}", if pass { "ok  " } else { "FAIL" });
        ok &= pass;
    };
    let run = |bin: &str, args: &[&str]| {
        process::run(
            Command::new(bin).args(args),
            None,
            Duration::from_secs(30),
            1024 * 1024,
        )
        .is_ok_and(|r| r.status.success())
    };
    check("Git", run(&cfg.github.git_bin, &["--version"]));
    check(
        "GitHub CLI login (gh auth login)",
        run(&cfg.github.gh_bin, &["auth", "status"]),
    );
    check(
        "GitHub owners configured",
        !cfg.github
            .owners
            .iter()
            .any(|o| o.trim().is_empty() || o == "your-username"),
    );
    for (label, backend, bin, custom) in [
        (
            "Primary",
            cfg.reviewer.backend,
            &cfg.reviewer.bin,
            &cfg.reviewer.custom_command,
        ),
        (
            "Second opinion",
            cfg.escalation.backend,
            &cfg.escalation.bin,
            &cfg.escalation.custom_command,
        ),
    ]
    .into_iter()
    .take(1 + usize::from(cfg.escalation.enabled))
    {
        if backend == config::BackendKind::Custom {
            check(
                &format!("{label} command configured (not executed)"),
                custom.first().is_some_and(|s| !s.trim().is_empty()),
            );
        } else {
            check(&format!("{label} CLI ({bin})"), run(bin, &["--version"]));
        }
    }
    println!(
        "Delivery    {}",
        if cfg.reviewer.dry_run {
            "preview only"
        } else {
            "automatic GitHub comments"
        }
    );
    anyhow::ensure!(ok, "Resolve the failed checks before polling.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_and_legacy_daemon_accept_the_same_options() {
        for command in ["watch", "daemon"] {
            let cli = Cli::try_parse_from(["kansa", command]).unwrap();
            assert!(matches!(cli.command, Commands::Watch { mode: None }));

            let cli = Cli::try_parse_from([
                "kansa",
                command,
                "--mode",
                "verified",
                "--config",
                "custom.toml",
            ])
            .unwrap();
            assert_eq!(cli.config, Some(PathBuf::from("custom.toml")));
            assert!(matches!(
                cli.command,
                Commands::Watch {
                    mode: Some(config::ReviewMode::Verified)
                }
            ));
        }
    }

    #[test]
    fn throttled_watch_backs_off_and_resets() {
        let seconds = Duration::from_secs;
        let base = seconds(15);
        let mut delay = base;
        for n in [60, 120, 240, 480, 900, 900] {
            delay = poll_delay(base, delay, true);
            assert_eq!(delay, seconds(n));
        }
        assert_eq!(poll_delay(base, delay, false), base);
        assert_eq!(
            poll_delay(seconds(1800), seconds(1800), true),
            seconds(1800)
        );
    }

    #[test]
    fn parses_pr_target() {
        assert_eq!(
            parse_pr_target("example-org/widgets#42").unwrap(),
            ("example-org/widgets".to_string(), 42)
        );
        assert!(parse_pr_target("badtarget").is_err());
    }
}
