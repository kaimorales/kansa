use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub github: GithubConfig,
    #[serde(default)]
    pub storage: StorageConfig,
    pub reviewer: ReviewerConfig,
    #[serde(default)]
    pub escalation: EscalationConfig,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct GithubConfig {
    pub owners: Vec<String>,
    pub exclude_repos: Vec<String>,
    pub only_repos: Vec<String>,
    pub include_forks: bool,
    pub allow_fork_prs: bool,
    pub include_drafts: bool,
    pub ignore_authors: Vec<String>,
    pub poll_interval_secs: u64,
    pub max_pr_age_hours: u64,
    pub max_reviews_per_poll: usize,
    pub max_reviews_per_day: usize,
    pub seed_existing_on_first_run: bool,
    pub max_diff_bytes: usize,
    pub gh_bin: String,
    pub git_bin: String,
}

impl Default for GithubConfig {
    fn default() -> Self {
        Self {
            owners: vec![],
            only_repos: vec![],
            exclude_repos: vec![],
            include_forks: false,
            allow_fork_prs: false,
            include_drafts: false,
            ignore_authors: vec![
                "dependabot[bot]".into(),
                "renovate[bot]".into(),
                "github-actions[bot]".into(),
            ],
            poll_interval_secs: 60,
            max_pr_age_hours: 72,
            max_reviews_per_poll: 3,
            max_reviews_per_day: 0,
            seed_existing_on_first_run: true,
            max_diff_bytes: 250_000,
            gh_bin: "gh".into(),
            git_bin: "git".into(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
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
    Opencode,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum ReviewMode {
    #[serde(alias = "fast")]
    #[value(alias = "fast")]
    Standard,
    Verified,
    Deep,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewerConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<ReviewMode>,
    pub backend: BackendKind,
    #[serde(default = "default_agy_bin")]
    pub bin: String,
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default = "default_true")]
    pub adaptive_effort: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default = "default_min_confidence")]
    pub min_confidence: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_comments: Option<usize>,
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
    #[serde(default = "default_true")]
    pub syntax_index: bool,
    #[serde(default)]
    pub compare_base: bool,
    #[serde(default)]
    pub adaptive: bool,
    #[serde(default = "default_true")]
    pub targeted_checks: bool,
    #[serde(default)]
    pub specialists: usize,
    #[serde(default)]
    pub trace_mode: crate::trace::Mode,
    #[serde(default)]
    pub second_model: Option<String>,
    #[serde(default)]
    pub judge_model: Option<String>,
    #[serde(default)]
    pub judge_effort: Option<String>,
    #[serde(default)]
    pub extra_instructions: String,
    #[serde(default)]
    pub custom_command: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct EscalationConfig {
    pub enabled: bool,
    pub fallback_to_primary: bool,
    pub backend: BackendKind,
    pub bin: String,
    pub model: String,
    // An explicit escalation section without an effort inherits the CLI setting.
    #[serde(default)]
    pub effort: Option<String>,
    pub timeout_secs: u64,
    pub trigger_severities: Vec<String>,
    pub trigger_paths: Vec<String>,
    pub custom_command: Vec<String>,
}

impl Default for EscalationConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            fallback_to_primary: false,
            backend: BackendKind::Agy,
            bin: default_agy_bin(),
            model: "gemini-4-neon".into(),
            effort: Some("high".to_string()),
            timeout_secs: 360,
            trigger_severities: vec!["critical".into(), "high".into()],
            trigger_paths: vec![
                "**/auth/**".into(),
                "**/security/**".into(),
                "**/migrations/**".into(),
                "**/*.sql".into(),
            ],
            custom_command: Vec::new(),
        }
    }
}

fn default_true() -> bool {
    true
}
fn default_agy_bin() -> String {
    "agy".into()
}
fn default_min_confidence() -> f64 {
    0.75
}
fn default_max_failures() -> u32 {
    2
}
pub fn default_config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("kansa")
        .join("config.toml")
}

pub fn default_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("kansa")
}

pub const DEFAULT_MAX_COMMENTS: usize = 10;
pub const LARGE_DIFF_FILES: u64 = 10;
pub const LARGE_DIFF_BYTES: usize = 30_000;
pub const EXTENDED_TIMEOUT_SECS: u64 = 900;

pub fn is_large_diff(file_count: u64, diff_bytes: usize) -> bool {
    file_count >= LARGE_DIFF_FILES || diff_bytes > LARGE_DIFF_BYTES
}

impl ReviewerConfig {
    pub fn comment_limit(&self, large_diff: bool) -> Option<usize> {
        self.max_comments
            .or_else(|| (!large_diff).then_some(DEFAULT_MAX_COMMENTS))
    }

    pub fn call_timeout_secs(&self, effort: Option<&str>, large_diff: bool) -> u64 {
        let extended = large_diff
            || self.backend == BackendKind::Custom
            || self.mode == Some(ReviewMode::Deep)
            || effort.is_some_and(|e| e.eq_ignore_ascii_case("xhigh"));
        self.timeout_secs
            .unwrap_or(if extended { EXTENDED_TIMEOUT_SECS } else { 300 })
    }

    pub fn peer(&self) -> Option<&str> {
        self.second_model.as_deref()
    }

    pub fn verify_all(&self) -> bool {
        matches!(self.mode, Some(ReviewMode::Verified | ReviewMode::Deep)) || self.peer().is_some()
    }

    pub fn verify_on_empty(&self) -> bool {
        self.mode == Some(ReviewMode::Standard) && self.judge_model.is_some()
    }
}

impl Config {
    pub fn load(path: Option<&Path>) -> Result<(Self, PathBuf)> {
        Self::load_with_mode(path, None)
    }

    pub fn load_with_mode(
        path: Option<&Path>,
        mode: Option<ReviewMode>,
    ) -> Result<(Self, PathBuf)> {
        let lab_modes = std::env::var("KANSA_LAB_MODES").as_deref() == Ok("1");
        Self::load_with_options(path, mode, lab_modes)
    }

    fn load_with_options(
        path: Option<&Path>,
        mode: Option<ReviewMode>,
        lab_modes: bool,
    ) -> Result<(Self, PathBuf)> {
        let cfg_path = path.map(PathBuf::from).unwrap_or_else(default_config_path);
        let raw = fs::read_to_string(&cfg_path).with_context(|| {
            format!(
                "failed to read config at {} (run `kansa init` to create one)",
                cfg_path.display()
            )
        })?;
        let parsed: toml::Value = toml::from_str(&raw)
            .with_context(|| format!("invalid TOML in {}", cfg_path.display()))?;
        let mut cfg: Config = parsed
            .clone()
            .try_into()
            .with_context(|| format!("invalid configuration in {}", cfg_path.display()))?;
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
            cfg.reviewer.max_comments != Some(0)
                && cfg.reviewer.max_failures_per_sha > 0
                && cfg.github.max_reviews_per_poll > 0,
            "review and retry limits must be positive"
        );
        anyhow::ensure!(
            cfg.github.max_pr_age_hours <= 876_000,
            "max_pr_age_hours must not exceed 100 years"
        );
        anyhow::ensure!(
            cfg.github.owners.iter().all(|o| !o.trim().is_empty()
                && !o.trim().starts_with('-')
                && o.trim()
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))),
            "github.owners must contain GitHub login names"
        );
        for repo in cfg
            .github
            .only_repos
            .iter()
            .chain(&cfg.github.exclude_repos)
        {
            crate::parse_pr_target(&format!("{}#1", repo.trim()))?;
        }
        anyhow::ensure!(
            cfg.reviewer.timeout_secs != Some(0)
                && (!cfg.escalation.enabled || cfg.escalation.timeout_secs > 0),
            "Reviewer timeouts must be positive"
        );
        anyhow::ensure!(
            cfg.reviewer.specialists <= 3,
            "reviewer.specialists must be between 0 and 3"
        );
        anyhow::ensure!(
            cfg.reviewer.specialists == 0 || cfg.reviewer.targeted_checks,
            "specialists require targeted_checks"
        );
        anyhow::ensure!(
            cfg.reviewer.trace_mode == crate::trace::Mode::Off || cfg.reviewer.targeted_checks,
            "trace_mode requires targeted_checks"
        );
        anyhow::ensure!(
            !cfg.reviewer.adaptive || cfg.reviewer.history_context,
            "adaptive investigations require history_context"
        );
        let requested = mode.or(cfg.reviewer.mode);
        let r = &cfg.reviewer;
        let custom = r.adaptive
            || r.specialists > 0
            || r.trace_mode != crate::trace::Mode::Off
            || r.second_model.is_some()
            || cfg.escalation.enabled;
        // Preserve explicitly configured routing. Historical presets remain reproducible in the lab.
        cfg.reviewer.mode = if lab_modes {
            requested.or_else(|| (!custom).then_some(ReviewMode::Standard))
        } else {
            if matches!(requested, Some(ReviewMode::Verified | ReviewMode::Deep)) {
                eprintln!("Kansa now uses Standard. Remove the legacy mode setting or --mode flag. A second pass only runs on empty reviews with judge_model configured.");
            }
            (!custom || requested.is_some()).then_some(ReviewMode::Standard)
        };
        if cfg.reviewer.verify_all()
            && parsed
                .get("reviewer")
                .and_then(|v| v.get("min_confidence"))
                .is_none()
        {
            // Verified findings already survived a second-stage source check.
            cfg.reviewer.min_confidence = 0.50;
        }
        if cfg.reviewer.mode.is_some() {
            let r = &cfg.reviewer;
            anyhow::ensure!(
                !r.adaptive
                    && r.specialists == 0
                    && r.trace_mode == crate::trace::Mode::Off
                    && r.second_model.is_none()
                    && !cfg.escalation.enabled,
                "Remove the legacy mode setting or --mode flag to keep custom routing."
            );
        }
        if cfg.reviewer.mode == Some(ReviewMode::Deep) {
            let r = &cfg.reviewer;
            anyhow::ensure!(
                r.backend != BackendKind::Custom && !r.model.trim().is_empty() && r.model == r.model.trim()
                    && (r.model != "default" || matches!(r.backend, BackendKind::Codex | BackendKind::Claude | BackendKind::Opencode)),
                "deep mode needs a named CLI backend and a model (Codex, Claude and OpenCode also accept default)"
            );
        }
        if let Some(model) = &cfg.reviewer.second_model {
            anyhow::ensure!(
                cfg.reviewer.backend != BackendKind::Custom
                    && [model, &cfg.reviewer.model].iter().all(|id| {
                        !id.is_empty() && id.trim() == id.as_str() && id.as_str() != "default"
                    }),
                "second_model requires explicit model names on a named CLI backend"
            );
        }
        let has_judge = cfg.reviewer.verify_all()
            || cfg.reviewer.verify_on_empty()
            || cfg.reviewer.adaptive
            || cfg.reviewer.specialists > 0
            || cfg.reviewer.second_model.is_some()
            || cfg.reviewer.trace_mode == crate::trace::Mode::Verify;
        if let Some(model) = &cfg.reviewer.judge_model {
            anyhow::ensure!(
                has_judge
                    && !model.trim().is_empty()
                    && model.trim() == model.as_str()
                    && cfg.reviewer.backend != BackendKind::Custom,
                "judge_model needs a named CLI backend and a review plan that supports verification"
            );
        }
        if let Some(effort) = &cfg.reviewer.judge_effort {
            anyhow::ensure!(
                (has_judge || cfg.reviewer.mode == Some(ReviewMode::Standard))
                    && !effort.trim().is_empty()
                    && matches!(cfg.reviewer.backend, BackendKind::Agy | BackendKind::Codex),
                "judge_effort requires a nonempty effort on agy or codex with Standard or verification enabled"
            );
            // Removing a legacy preset may leave an effort without a judge model.
            // Keep the same single-call plan before and after that edit.
            if !has_judge {
                cfg.reviewer.judge_effort = None;
            }
        }
        if cfg.escalation.backend == BackendKind::Opencode
            && parsed
                .get("escalation")
                .and_then(|v| v.get("model"))
                .is_none()
        {
            cfg.escalation.model = "default".into();
        }
        // A backend specified without a binary should use that backend's CLI.
        for (name, backend, bin) in [
            ("reviewer", cfg.reviewer.backend, &mut cfg.reviewer.bin),
            (
                "escalation",
                cfg.escalation.backend,
                &mut cfg.escalation.bin,
            ),
        ] {
            if parsed.get(name).and_then(|v| v.get("bin")).is_none() {
                match backend {
                    BackendKind::Opencode => *bin = "opencode".into(),
                    BackendKind::Claude => *bin = "claude".into(),
                    BackendKind::Codex => *bin = "codex".into(),
                    _ => {}
                }
            }
        }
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
        let owner = owner
            .or_else(|| repo.and_then(|r| r.split_once('/').map(|s| s.0)))
            .unwrap_or("your-username");
        anyhow::ensure!(
            !owner.is_empty()
                && !owner.starts_with('-')
                && owner
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "Expected a GitHub owner name"
        );
        let backend = backend.unwrap_or("agy");
        let model = match backend {
            "codex" => "model = \"gpt-6.2-astra\"\neffort = \"high\"\njudge_model = \"gpt-6.2-sol\"\njudge_effort = \"high\"",
            "claude" | "opencode" => r#"model = "default""#,
            "agy" => "model = \"gemini-helium\"\neffort = \"xhigh\"",
            _ => anyhow::bail!("Unknown backend"),
        };
        let repos = toml::Value::try_from(repo.into_iter().collect::<Vec<_>>())?;
        let example = format!(
            r#"[github]
owners = ["{owner}"]
# Empty watches all eligible repositories for the owners above.
only_repos = {repos}

[reviewer]
backend = "{backend}"
bin = "{backend}"
{model}

# Per call: 300 seconds by default, 900 for large diffs, custom commands or xhigh. Uncomment to override.
# timeout_secs = 900
# Set true to preview automatic reviews without posting to GitHub.
dry_run = false
suppress_repeats = true
"#
        );
        use std::io::Write;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .create_new(!force)
            .truncate(force)
            .open(&cfg_path)
            .with_context(|| format!("failed to open {}", cfg_path.display()))?;
        file.write_all(example.as_bytes())
            .with_context(|| format!("failed to write {}", cfg_path.display()))?;
        Ok(cfg_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_misspelled_controls_and_uses_matching_backend() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let base = "[github]\nowners=['example']\n[reviewer]\nbackend='codex'\nmodel='default'\n";
        fs::write(&path, base.replace("owners=['example']", "")).unwrap();
        assert!(Config::load(Some(&path))
            .unwrap_err()
            .to_string()
            .contains("github.owners"));
        for extra in [
            "dryrun=true",
            "timeout_secs=0",
            "max_comments=0",
            "[storage]\ndata_directory='other'",
            "[escalation]\nfall_back_to_primary=true",
        ] {
            fs::write(&path, format!("{base}{extra}")).unwrap();
            assert!(Config::load(Some(&path)).is_err(), "{extra}");
        }
        fs::write(&path, format!("{base}[escalation]\nbackend='claude'")).unwrap();
        let (cfg, _) = Config::load(Some(&path)).unwrap();
        assert_eq!(cfg.reviewer.bin, "codex");
        assert_eq!(cfg.escalation.bin, "claude");
        assert_eq!(cfg.escalation.effort, None);
        assert_eq!(cfg.escalation.timeout_secs, 360);
        for (setting, model) in [("", "default"), ("model='provider/test'", "provider/test")] {
            fs::write(
                &path,
                format!("{base}[escalation]\nbackend='opencode'\n{setting}"),
            )
            .unwrap();
            let (cfg, _) = Config::load(Some(&path)).unwrap();
            assert_eq!(cfg.escalation.bin, "opencode");
            assert_eq!(cfg.escalation.model, model);
        }
        fs::write(&path, format!("{base}bin='override'")).unwrap();
        assert_eq!(
            Config::load(Some(&path)).unwrap().0.reviewer.bin,
            "override"
        );
    }

    #[test]
    fn paired_reviews_require_explicit_named_models() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        for (backend, first, second) in [
            ("codex", "default", "other"),
            ("codex", "one", "default"),
            ("codex", "one", ""),
            ("codex", "", "two"),
            ("codex", " one", "two"),
            ("codex", "one", "two "),
            ("custom", "one", "two"),
        ] {
            fs::write(&path, format!(
                "[github]\nowners=['test']\n[reviewer]\nbackend='{backend}'\nmodel='{first}'\nsecond_model='{second}'\n"
            )).unwrap();
            let err = Config::load(Some(&path)).unwrap_err().to_string();
            assert!(
                err.contains("second_model"),
                "{backend} {first} {second}: {err}"
            );
        }
    }

    #[test]
    fn starter_configs_and_legacy_flags_use_standard() {
        let tmp = tempfile::tempdir().unwrap();
        for backend in ["codex", "claude", "agy", "opencode"] {
            let path = tmp.path().join(backend);
            Config::write_example(Some(&path), false, None, None, Some(backend)).unwrap();
            for mode in [ReviewMode::Standard, ReviewMode::Verified, ReviewMode::Deep] {
                let (cfg, _) = Config::load_with_options(Some(&path), Some(mode), false).unwrap();
                assert_eq!(cfg.reviewer.mode, Some(ReviewMode::Standard));
                assert!(!cfg.reviewer.verify_all());
                assert!(cfg.reviewer.peer().is_none());
            }
            let expected_default = Some(ReviewMode::Standard);
            assert_eq!(
                Config::load(Some(&path)).unwrap().0.reviewer.mode,
                expected_default
            );
        }
    }

    #[test]
    fn fixed_budgets_reject_custom_routing() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        for setting in [
            "adaptive=true",
            "specialists=1",
            "trace_mode='verify'",
            "second_model='two'",
            "[escalation]\nenabled=true",
        ] {
            fs::write(&path, format!("[github]\nowners=['test']\n[reviewer]\nbackend='codex'\nmodel='one'\n{setting}")).unwrap();
            for mode in [ReviewMode::Standard, ReviewMode::Verified, ReviewMode::Deep] {
                let err = Config::load_with_options(Some(&path), Some(mode), false).unwrap_err();
                assert!(err.to_string().contains("legacy mode"), "{setting}: {err}");
            }
        }
        // An explicit judge still checks empty reviews after migration.
        fs::write(&path, "[github]\nowners=['test']\n[reviewer]\nbackend='codex'\nmodel='one'\njudge_model='sol'\njudge_effort='high'\n").unwrap();
        for mode in [ReviewMode::Standard, ReviewMode::Verified, ReviewMode::Deep] {
            let (cfg, _) = Config::load_with_options(Some(&path), Some(mode), false).unwrap();
            assert_eq!(cfg.reviewer.mode, Some(ReviewMode::Standard));
            assert!(cfg.reviewer.verify_on_empty());
        }
        // Legacy "fast" alias still deserializes cleanly to Standard.
        fs::write(
            &path,
            "[github]\nowners=['test']\n[reviewer]\nbackend='codex'\nmodel='one'\nmode='fast'\n",
        )
        .unwrap();
        assert_eq!(
            Config::load(Some(&path)).unwrap().0.reviewer.mode,
            Some(ReviewMode::Standard)
        );
    }

    #[test]
    fn parses_example_config() {
        let (cfg, _) = Config::load(Some(Path::new("config.example.toml"))).unwrap();
        assert_eq!(cfg.github.owners, vec!["your-username"]);
        assert_eq!(cfg.reviewer.backend, BackendKind::Agy);
        assert_eq!(cfg.reviewer.model, "gemini-helium");
        assert_eq!(cfg.reviewer.effort.as_deref(), Some("xhigh"));
        assert!(cfg.reviewer.adaptive_effort);
        assert_eq!(cfg.reviewer.max_comments, None);
        assert!(!cfg.github.include_forks);
        assert!(cfg.github.seed_existing_on_first_run);

        // The short starter should inherit the documented defaults.
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        Config::write_example(Some(&path), false, None, None, None).unwrap();
        let (starter, _) = Config::load(Some(&path)).unwrap();
        assert_eq!(
            serde_json::to_value(starter).unwrap(),
            serde_json::to_value(cfg).unwrap()
        );
    }

    #[test]
    fn large_diff_defaults_lift_comment_cap_and_enable_adaptive_effort_unless_overridden() {
        assert!(!is_large_diff(9, LARGE_DIFF_BYTES));
        assert!(is_large_diff(LARGE_DIFF_FILES, 0));
        assert!(is_large_diff(1, LARGE_DIFF_BYTES + 1));

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        let base = "[github]\nowners=['test']\n[reviewer]\nbackend='codex'\nmodel='gpt-6.2-astra'\neffort='high'\n";

        fs::write(&path, base).unwrap();
        let (cfg, _) = Config::load(Some(&path)).unwrap();
        assert!(cfg.reviewer.adaptive_effort);
        assert_eq!(cfg.reviewer.max_comments, None);
        assert_eq!(
            cfg.reviewer.comment_limit(false),
            Some(DEFAULT_MAX_COMMENTS)
        );
        assert_eq!(cfg.reviewer.comment_limit(true), None);

        fs::write(
            &path,
            format!("{base}adaptive_effort=false\nmax_comments=5\n"),
        )
        .unwrap();
        let (cfg, _) = Config::load(Some(&path)).unwrap();
        assert!(!cfg.reviewer.adaptive_effort);
        assert_eq!(cfg.reviewer.max_comments, Some(5));
        assert_eq!(cfg.reviewer.comment_limit(false), Some(5));
        assert_eq!(cfg.reviewer.comment_limit(true), Some(5));

        fs::write(&path, format!("{base}max_comments=25\n")).unwrap();
        let (cfg, _) = Config::load(Some(&path)).unwrap();
        assert_eq!(cfg.reviewer.comment_limit(false), Some(25));
        assert_eq!(cfg.reviewer.comment_limit(true), Some(25));
    }
}
