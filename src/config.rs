use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const EXAMPLE_CONFIG: &str = include_str!("../config.example.toml");

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Config {
    pub github: GithubConfig,
    #[serde(default)]
    pub storage: StorageConfig,
    pub reviewer: ReviewerConfig,
    #[serde(default)]
    pub escalation: EscalationConfig,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GithubConfig {
    pub owners: Vec<String>,
    #[serde(default)]
    pub exclude_repos: Vec<String>,
    #[serde(default)]
    pub only_repos: Vec<String>,
    #[serde(default)]
    pub include_forks: bool,
    #[serde(default)]
    pub allow_fork_prs: bool,
    #[serde(default)]
    pub include_drafts: bool,
    #[serde(default = "default_ignore_authors")]
    pub ignore_authors: Vec<String>,
    #[serde(default = "default_poll_interval_secs")]
    pub poll_interval_secs: u64,
    #[serde(default = "default_max_pr_age_hours")]
    pub max_pr_age_hours: u64,
    #[serde(default = "default_max_reviews_per_poll")]
    pub max_reviews_per_poll: usize,
    #[serde(default = "default_true")]
    pub seed_existing_on_first_run: bool,
    #[serde(default = "default_max_diff_bytes")]
    pub max_diff_bytes: usize,
    #[serde(default = "default_gh_bin")]
    pub gh_bin: String,
    #[serde(default = "default_git_bin")]
    pub git_bin: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct StorageConfig {
    #[serde(default)]
    pub data_dir: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendKind {
    Agy,
    Codex,
    Claude,
    Custom,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ReviewerConfig {
    pub backend: BackendKind,
    #[serde(default = "default_agy_bin")]
    pub bin: String,
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default = "default_min_confidence")]
    pub min_confidence: f64,
    #[serde(default = "default_max_comments")]
    pub max_comments: usize,
    #[serde(default = "default_max_failures")]
    pub max_failures_per_sha: u32,
    #[serde(default)]
    pub post_when_clean: bool,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default = "default_true")]
    pub suppress_repeats: bool,
    #[serde(default = "default_true")]
    pub history_context: bool,
    #[serde(default)]
    pub extra_instructions: String,
    #[serde(default)]
    pub custom_command: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EscalationConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub fallback_to_primary: bool,
    #[serde(default = "default_escalation_backend")]
    pub backend: BackendKind,
    #[serde(default = "default_agy_bin")]
    pub bin: String,
    #[serde(default = "default_escalation_model")]
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default = "default_escalation_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default = "default_trigger_severities")]
    pub trigger_severities: Vec<String>,
    #[serde(default = "default_trigger_paths")]
    pub trigger_paths: Vec<String>,
    #[serde(default)]
    pub custom_command: Vec<String>,
}

impl Default for EscalationConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            fallback_to_primary: false,
            backend: default_escalation_backend(),
            bin: default_agy_bin(),
            model: default_escalation_model(),
            effort: Some("high".to_string()),
            timeout_secs: default_escalation_timeout_secs(),
            trigger_severities: default_trigger_severities(),
            trigger_paths: default_trigger_paths(),
            custom_command: Vec::new(),
        }
    }
}

fn default_ignore_authors() -> Vec<String> {
    vec![
        "dependabot[bot]".into(),
        "renovate[bot]".into(),
        "github-actions[bot]".into(),
    ]
}
fn default_poll_interval_secs() -> u64 {
    60
}
fn default_max_pr_age_hours() -> u64 {
    72
}
fn default_max_reviews_per_poll() -> usize {
    3
}
fn default_true() -> bool {
    true
}
fn default_max_diff_bytes() -> usize {
    250_000
}
fn default_gh_bin() -> String {
    "gh".into()
}
fn default_git_bin() -> String {
    "git".into()
}
fn default_agy_bin() -> String {
    "agy".into()
}
fn default_timeout_secs() -> u64 {
    300
}
fn default_min_confidence() -> f64 {
    0.75
}
fn default_max_comments() -> usize {
    10
}
fn default_max_failures() -> u32 {
    2
}
fn default_escalation_backend() -> BackendKind {
    BackendKind::Agy
}
fn default_escalation_model() -> String {
    "gemini-4-neon".into()
}
fn default_escalation_timeout_secs() -> u64 {
    360
}
fn default_trigger_severities() -> Vec<String> {
    vec!["critical".into(), "high".into()]
}
fn default_trigger_paths() -> Vec<String> {
    vec![
        "**/auth/**".into(),
        "**/security/**".into(),
        "**/migrations/**".into(),
        "**/*.sql".into(),
    ]
}

pub fn default_config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("verdict")
        .join("config.toml")
}

pub fn default_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("verdict")
}

impl Config {
    pub fn load(path: Option<&Path>) -> Result<(Self, PathBuf)> {
        let cfg_path = path.map(PathBuf::from).unwrap_or_else(default_config_path);
        let raw = fs::read_to_string(&cfg_path).with_context(|| {
            format!(
                "failed to read config at {} (run `verdict init` to create one)",
                cfg_path.display()
            )
        })?;
        let cfg: Config = toml::from_str(&raw)
            .with_context(|| format!("invalid TOML in {}", cfg_path.display()))?;
        anyhow::ensure!(
            !cfg.github.owners.is_empty(),
            "github.owners in {} must contain at least one username or org",
            cfg_path.display()
        );
        anyhow::ensure!(
            (0.0..=1.0).contains(&cfg.reviewer.min_confidence),
            "reviewer.min_confidence must be between 0 and 1"
        );
        anyhow::ensure!(
            cfg.reviewer.max_comments > 0
                && cfg.reviewer.max_failures_per_sha > 0
                && cfg.github.max_reviews_per_poll > 0,
            "review and retry limits must be positive"
        );
        anyhow::ensure!(
            cfg.github.max_pr_age_hours <= 876_000,
            "max_pr_age_hours must not exceed 100 years"
        );
        for path in &cfg.escalation.trigger_paths {
            globset::Glob::new(path).context("invalid escalation.trigger_paths glob")?;
        }
        Ok((cfg, cfg_path))
    }

    pub fn data_dir(&self) -> PathBuf {
        if self.storage.data_dir.trim().is_empty() {
            default_data_dir()
        } else {
            PathBuf::from(self.storage.data_dir.trim())
        }
    }

    pub fn write_example(
        path: Option<&Path>,
        force: bool,
        owner: Option<&str>,
        repo: Option<&str>,
        backend: Option<&str>,
    ) -> Result<PathBuf> {
        let cfg_path = path.map(PathBuf::from).unwrap_or_else(default_config_path);
        if cfg_path.exists() && !force {
            anyhow::bail!(
                "config already exists at {} (pass --force to overwrite)",
                cfg_path.display()
            );
        }
        if let Some(parent) = cfg_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let mut example = EXAMPLE_CONFIG.to_string();
        if let Some(repo) = repo {
            example = example.replace(
                "only_repos = []",
                &format!("only_repos = [{}]", toml::Value::String(repo.to_string())),
            );
        }
        if let Some(owner) = owner.or_else(|| repo.and_then(|r| r.split_once('/').map(|s| s.0))) {
            anyhow::ensure!(
                !owner.is_empty()
                    && !owner.starts_with('-')
                    && owner
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
                "Expected a GitHub owner name"
            );
            example = example.replace("your-username", owner);
        }
        if let Some(bin @ ("codex" | "claude")) = backend {
            example = example
                .replacen("backend = \"agy\"", &format!("backend = \"{bin}\""), 1)
                .replacen("bin = \"agy\"", &format!("bin = \"{bin}\""), 1)
                .replace("gemini-helium", "default")
                .replace("effort = \"xhigh\"", "# effort = \"high\"");
        }
        fs::write(&cfg_path, example)
            .with_context(|| format!("failed to write {}", cfg_path.display()))?;
        Ok(cfg_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_example_config() {
        let cfg: Config = toml::from_str(EXAMPLE_CONFIG).expect("example config should parse");
        assert_eq!(cfg.github.owners, vec!["your-username"]);
        assert_eq!(cfg.reviewer.backend, BackendKind::Agy);
        assert_eq!(cfg.reviewer.model, "gemini-helium");
        assert_eq!(cfg.reviewer.effort.as_deref(), Some("xhigh"));
        assert!(!cfg.github.include_forks);
        assert!(cfg.github.seed_existing_on_first_run);
    }
}
