mod config;
mod diff;
mod git;
mod github;
mod review;
mod runner;
mod state;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use config::Config;
use review::ReviewEngine;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;
use tracing::{error, info};

#[derive(Parser)]
#[command(
    name = "verdict",
    version,
    about = "Self-hosted, local-checkout AI PR reviewer powered by your own CLI subscriptions"
)]
struct Cli {
    /// Path to config.toml (defaults to platform config dir)
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Write a starter config.toml at the default config path
    Init {
        #[arg(long)]
        force: bool,
    },
    /// Record all currently-open PR head SHAs so first run does not review old PRs
    Seed,
    /// Run a single poll cycle and exit
    Once,
    /// Poll continuously on github.poll_interval_secs
    Daemon,
    /// Review one specific PR on demand (e.g. `verdict review owner/repo#42`)
    Review {
        /// Target PR formatted as owner/repo#number
        target: String,
        /// Print the review locally without posting to GitHub
        #[arg(long)]
        dry_run: bool,
        /// Review even if already reviewed for this commit SHA
        #[arg(long)]
        force: bool,
    },
    /// Show review totals and recent history from SQLite
    Status {
        #[arg(short, long, default_value_t = 15)]
        limit: usize,
    },
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("verdict=info")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::Init { force } => {
            let path = Config::write_example(cli.config.as_deref(), force)?;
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
        Commands::Once => {
            let (cfg, path) = Config::load(cli.config.as_deref())?;
            info!(config = %path.display(), "loaded config");
            let engine = ReviewEngine::new(cfg)?;
            let count = engine.poll_once()?;
            info!(reviewed = count, "poll cycle complete");
            Ok(())
        }
        Commands::Daemon => {
            let (cfg, path) = Config::load(cli.config.as_deref())?;
            let interval = Duration::from_secs(cfg.github.poll_interval_secs.max(15));
            info!(
                config = %path.display(),
                owners = ?cfg.github.owners,
                interval_secs = interval.as_secs(),
                model = %cfg.reviewer.model,
                "starting verdict daemon"
            );
            let engine = ReviewEngine::new(cfg)?;
            loop {
                if let Err(e) = engine.poll_once() {
                    error!(error = %format!("{e:#}"), "poll cycle error");
                }
                thread::sleep(interval);
            }
        }
        Commands::Review {
            target,
            dry_run,
            force,
        } => {
            let (repo, pr_number) = parse_pr_target(&target)?;
            let (cfg, _) = Config::load(cli.config.as_deref())?;
            let engine = ReviewEngine::new(cfg)?;
            engine.review_single(&repo, pr_number, dry_run, force)
        }
        Commands::Status { limit } => {
            let (cfg, path) = Config::load(cli.config.as_deref())?;
            let engine = ReviewEngine::new(cfg)?;
            let sum = engine.db.summary()?;
            println!("Config: {}", path.display());
            println!("Data:   {}", engine.cfg.data_dir().display());
            println!(
                "Totals: {} total | {} posted | {} clean | {} seeded | {} failed | {} skipped\n",
                sum.total, sum.posted, sum.clean, sum.seeded, sum.failed, sum.skipped
            );
            for r in engine.db.recent(limit)? {
                let short_sha = &r.head_sha[..r.head_sha.len().min(7)];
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

fn parse_pr_target(target: &str) -> Result<(String, u64)> {
    let Some((repo, num_str)) = target.split_once('#') else {
        bail!("expected PR target in `owner/repo#number` format, got `{target}`");
    };
    if !repo.contains('/') {
        bail!("expected `owner/repo#number`, got `{target}`");
    }
    let num: u64 = num_str
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid PR number in `{target}`"))?;
    Ok((repo.to_string(), num))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pr_target() {
        assert_eq!(
            parse_pr_target("harlen-ai/harlen#42").unwrap(),
            ("harlen-ai/harlen".to_string(), 42)
        );
        assert!(parse_pr_target("badtarget").is_err());
    }
}
