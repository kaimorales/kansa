use crate::config::GithubConfig;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct OpenPrCandidate {
    pub repo: String,
    pub number: u64,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrDetail {
    pub number: u64,
    pub title: String,
    #[serde(default)]
    pub body: String,
    pub url: String,
    #[serde(default)]
    pub is_draft: bool,
    pub head_ref_oid: String,
    pub head_ref_name: String,
    pub base_ref_name: String,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
    #[serde(default)]
    pub changed_files: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PrAuthor {
    pub login: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct InlineComment {
    pub path: String,
    pub line: u32,
    pub side: &'static str,
    pub body: String,
}

struct RepoCache {
    fetched_at: Instant,
    repos: HashSet<String>,
}

pub struct GithubClient {
    gh_bin: String,
    repo_cache: Mutex<Option<RepoCache>>,
}

impl GithubClient {
    pub fn new(gh_bin: String) -> Self {
        Self {
            gh_bin,
            repo_cache: Mutex::new(None),
        }
    }

    pub fn eligible_repos(&self, cfg: &GithubConfig) -> Result<HashSet<String>> {
        {
            let guard = self.repo_cache.lock().unwrap();
            if let Some(cache) = guard.as_ref() {
                if cache.fetched_at.elapsed() < Duration::from_secs(900) {
                    return Ok(cache.repos.clone());
                }
            }
        }

        let excluded: HashSet<String> = cfg
            .exclude_repos
            .iter()
            .map(|r| r.trim().to_ascii_lowercase())
            .collect();

        let mut allowed = HashSet::new();
        for owner in &cfg.owners {
            let mut args = vec![
                "repo",
                "list",
                owner.as_str(),
                "--no-archived",
                "--limit",
                "200",
                "--json",
                "nameWithOwner,isFork,isArchived",
            ];
            if !cfg.include_forks {
                args.push("--source");
            }
            let out = self.run_gh(&args)?;
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct RepoRow {
                name_with_owner: String,
                #[serde(default)]
                is_fork: bool,
                #[serde(default)]
                is_archived: bool,
            }
            let rows: Vec<RepoRow> =
                serde_json::from_str(&out).context("failed to parse `gh repo list` JSON")?;
            for r in rows {
                if r.is_archived || (!cfg.include_forks && r.is_fork) {
                    continue;
                }
                let lower = r.name_with_owner.to_ascii_lowercase();
                if !excluded.contains(&lower) {
                    allowed.insert(lower);
                }
            }
        }

        let mut guard = self.repo_cache.lock().unwrap();
        *guard = Some(RepoCache {
            fetched_at: Instant::now(),
            repos: allowed.clone(),
        });
        Ok(allowed)
    }

    pub fn list_open_prs(&self, cfg: &GithubConfig) -> Result<Vec<OpenPrCandidate>> {
        let allowed = self.eligible_repos(cfg)?;
        let ignored_authors: HashSet<String> = cfg
            .ignore_authors
            .iter()
            .map(|a| a.to_ascii_lowercase())
            .collect();

        let mut candidates = Vec::new();
        let mut seen = HashSet::new();

        #[derive(Deserialize)]
        struct SearchResp {
            #[serde(default)]
            items: Vec<SearchItem>,
        }
        #[derive(Deserialize)]
        struct SearchItem {
            number: u64,
            repository_url: String,
            #[serde(default)]
            draft: bool,
            updated_at: DateTime<Utc>,
            user: Option<PrAuthor>,
        }

        for owner in &cfg.owners {
            let q = format!("is:pr is:open user:{owner} archived:false");
            let out = self.run_gh(&[
                "api",
                "--method",
                "GET",
                "search/issues",
                "-f",
                &format!("q={q}"),
                "-f",
                "sort=updated",
                "-f",
                "order=desc",
                "-f",
                "per_page=100",
            ])?;
            let resp: SearchResp =
                serde_json::from_str(&out).context("failed to parse search/issues JSON")?;

            for item in resp.items {
                let Some(repo) = extract_repo_from_api_url(&item.repository_url) else {
                    continue;
                };
                let repo_lower = repo.to_ascii_lowercase();
                if !allowed.contains(&repo_lower) {
                    continue;
                }
                if !cfg.include_drafts && item.draft {
                    continue;
                }
                let author = item
                    .user
                    .map(|u| u.login)
                    .unwrap_or_else(|| "unknown".into());
                if ignored_authors.contains(&author.to_ascii_lowercase()) {
                    continue;
                }
                if !seen.insert((repo_lower, item.number)) {
                    continue;
                }
                candidates.push(OpenPrCandidate {
                    repo,
                    number: item.number,
                    updated_at: item.updated_at,
                });
            }
        }

        candidates.sort_by_key(|c| std::cmp::Reverse(c.updated_at));
        Ok(candidates)
    }

    pub fn get_pr_detail(&self, repo: &str, pr_number: u64) -> Result<PrDetail> {
        let num = pr_number.to_string();
        let out = self.run_gh(&[
            "pr",
            "view",
            &num,
            "-R",
            repo,
            "--json",
            "number,title,body,url,isDraft,headRefOid,headRefName,baseRefName,additions,deletions,changedFiles",
        ])?;
        serde_json::from_str(&out)
            .with_context(|| format!("failed to parse `gh pr view` JSON for {repo}#{pr_number}"))
    }

    pub fn get_pr_diff(&self, repo: &str, pr_number: u64) -> Result<String> {
        let num = pr_number.to_string();
        self.run_gh(&["pr", "diff", &num, "-R", repo])
    }

    pub fn has_remote_marker(&self, repo: &str, pr_number: u64, marker: &str) -> Result<bool> {
        let endpoint = format!("repos/{repo}/pulls/{pr_number}/reviews?per_page=100");
        let out = self.run_gh(&["api", &endpoint])?;
        #[derive(Deserialize)]
        struct ReviewRow {
            #[serde(default)]
            body: String,
        }
        let rows: Vec<ReviewRow> = serde_json::from_str(&out).unwrap_or_default();
        Ok(rows.iter().any(|r| r.body.contains(marker)))
    }

    pub fn post_review(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        body: &str,
        comments: &[InlineComment],
    ) -> Result<Option<u64>> {
        #[derive(Serialize)]
        struct Payload<'a> {
            commit_id: &'a str,
            body: &'a str,
            event: &'static str,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            comments: Vec<&'a InlineComment>,
        }

        let payload = Payload {
            commit_id: head_sha,
            body,
            event: "COMMENT",
            comments: comments.iter().collect(),
        };
        let json = serde_json::to_string(&payload)?;
        let endpoint = format!("repos/{repo}/pulls/{pr_number}/reviews");

        let mut child = Command::new(&self.gh_bin)
            .args(["api", "--method", "POST", &endpoint, "--input", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("failed to spawn `{}`", self.gh_bin))?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(json.as_bytes())?;
        }
        let out = child.wait_with_output()?;
        if !out.status.success() {
            bail!(
                "gh api POST {} failed: {}",
                endpoint,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }

        #[derive(Deserialize)]
        struct Resp {
            id: Option<u64>,
        }
        let parsed: Resp = serde_json::from_slice(&out.stdout).unwrap_or(Resp { id: None });
        Ok(parsed.id)
    }

    fn run_gh(&self, args: &[&str]) -> Result<String> {
        let out = Command::new(&self.gh_bin)
            .args(args)
            .output()
            .with_context(|| format!("failed to execute `{}` {:?}", self.gh_bin, args))?;
        if !out.status.success() {
            bail!(
                "`{} {}` failed ({}): {}",
                self.gh_bin,
                args.join(" "),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

fn extract_repo_from_api_url(url: &str) -> Option<String> {
    let idx = url.find("/repos/")?;
    let rest = &url[idx + "/repos/".len()..];
    let trimmed = rest.trim_end_matches('/');
    if trimmed.contains('/') {
        Some(trimmed.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_repo_slug_from_api_url() {
        assert_eq!(
            extract_repo_from_api_url("https://api.github.com/repos/harlen-ai/harlen"),
            Some("harlen-ai/harlen".to_string())
        );
        assert_eq!(extract_repo_from_api_url("https://example.com"), None);
    }
}
