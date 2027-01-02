use crate::config::GithubConfig;
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub(crate) const PR_DIFF_CAP: u64 = 64 * 1024 * 1024;

#[derive(Debug)]
pub struct RateLimited;
impl std::fmt::Display for RateLimited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GitHub rate limit reached")
    }
}
impl std::error::Error for RateLimited {}

fn check_exit(out: &std::process::Output, operation: &str) -> Result<()> {
    if out.status.success() {
        return Ok(());
    }
    let message = String::from_utf8_lossy(&out.stderr);
    let lower = message.to_ascii_lowercase();
    let err = anyhow::anyhow!("{operation} failed ({}): {}", out.status, message.trim());
    if lower.contains("http 429") || lower.contains("rate limit") {
        return Err(err.context(RateLimited));
    }
    Err(err)
}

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
    #[serde(default)]
    pub is_draft: bool,
    pub head_ref_oid: String,
    pub base_ref_oid: String,
    pub is_cross_repository: bool,
    pub state: String,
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

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RepoRow {
    name_with_owner: String,
    is_fork: bool,
    is_archived: bool,
}

#[derive(Deserialize)]
struct SearchPage {
    total_count: usize,
    incomplete_results: bool,
    items: Vec<SearchItem>,
}

#[derive(Deserialize)]
struct SearchItem {
    repository_url: String,
    #[serde(flatten)]
    pull: OpenPull,
}

#[derive(Deserialize)]
struct OpenPull {
    number: u64,
    #[serde(default)]
    draft: bool,
    updated_at: DateTime<Utc>,
    user: Option<PrAuthor>,
}

#[derive(Deserialize)]
struct RepositoryPull {
    base: PullBase,
    #[serde(flatten)]
    pull: OpenPull,
}

#[derive(Deserialize)]
struct PullBase {
    repo: PullRepo,
}

#[derive(Deserialize)]
struct PullRepo {
    full_name: String,
}

#[derive(Deserialize)]
struct ReviewRow {
    id: Option<u64>,
    commit_id: Option<String>,
    state: Option<String>,
    body: Option<String>,
    user: Option<PrAuthor>,
}

struct RepoCache {
    fetched_at: Instant,
    repos: Vec<RepoRow>,
}

pub struct GithubClient {
    gh_bin: String,
    repo_cache: Mutex<HashMap<String, RepoCache>>,
}

impl GithubClient {
    pub fn new(gh_bin: String) -> Self {
        Self {
            gh_bin,
            repo_cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn eligible_repos(&self, cfg: &GithubConfig) -> Result<HashSet<String>> {
        let excluded: HashSet<String> = cfg
            .exclude_repos
            .iter()
            .map(|r| r.trim().to_ascii_lowercase())
            .collect();

        let mut allowed = HashSet::new();
        for owner in normalized_owners(cfg) {
            let rows = self
                .owner_repos(&owner)
                .with_context(|| format!("discovering repositories for {owner}"))?;
            for row in rows {
                if row.is_archived || (!cfg.include_forks && row.is_fork) {
                    continue;
                }
                let repo = row.name_with_owner.to_ascii_lowercase();
                if !excluded.contains(&repo)
                    && (cfg.only_repos.is_empty()
                        || cfg
                            .only_repos
                            .iter()
                            .any(|r| r.trim().eq_ignore_ascii_case(&repo)))
                {
                    allowed.insert(repo);
                }
            }
        }
        Ok(allowed)
    }

    fn owner_repos(&self, owner: &str) -> Result<Vec<RepoRow>> {
        if let Some(cache) = self.repo_cache.lock().unwrap().get(owner) {
            if cache.fetched_at.elapsed() < Duration::from_secs(900) {
                return Ok(cache.repos.clone());
            }
        }

        const QUERY: &str = "
            query($owner: String!, $endCursor: String) {
                repositoryOwner(login: $owner) {
                    repositories(first: 100, after: $endCursor) {
                        nodes { nameWithOwner isFork isArchived }
                        pageInfo { hasNextPage endCursor }
                    }
                }
            }";
        let out = self.run_gh(&[
            "api",
            "graphql",
            "--paginate",
            "--slurp",
            "-f",
            &format!("query={QUERY}"),
            "-f",
            &format!("owner={owner}"),
        ])?;
        let repos = parse_repo_pages(&out)?;
        self.repo_cache.lock().unwrap().insert(
            owner.to_owned(),
            RepoCache {
                fetched_at: Instant::now(),
                repos: repos.clone(),
            },
        );
        Ok(repos)
    }

    pub fn list_open_prs(&self, cfg: &GithubConfig) -> Result<Vec<OpenPrCandidate>> {
        // Seeding uses this same list, so unresolved errors must keep the caller from
        // treating a partial snapshot as complete.
        let allowed = self.eligible_repos(cfg)?;
        let ignored_authors: HashSet<String> = cfg
            .ignore_authors
            .iter()
            .map(|a| a.to_ascii_lowercase())
            .collect();

        let mut candidates = Vec::new();
        for owner in normalized_owners(cfg) {
            let mut repos: Vec<_> = allowed
                .iter()
                .filter(|repo| {
                    repo.split_once('/')
                        .is_some_and(|(login, _)| login == owner)
                })
                .collect();
            if repos.is_empty() {
                continue;
            }
            repos.sort_unstable();

            let pulls = self
                .search_open_prs(&owner)
                .with_context(|| format!("searching open PRs for {owner}"))?;
            let pulls = match pulls {
                Some(pulls) => pulls,
                None => {
                    tracing::warn!(
                        owner,
                        "open PR search was incomplete; listing each eligible repository"
                    );
                    let mut pulls = Vec::new();
                    for repo in repos {
                        let endpoint = format!("repos/{repo}/pulls?state=open&per_page=100");
                        let out = self.run_gh(&["api", "--paginate", "--slurp", &endpoint])?;
                        let pages: Vec<Vec<RepositoryPull>> = serde_json::from_str(&out)
                            .with_context(|| format!("reading open PR pages for {repo}"))?;
                        ensure!(!pages.is_empty(), "missing open PR pages for {repo}");
                        for item in pages.into_iter().flatten() {
                            let name = item.base.repo.full_name;
                            ensure!(
                                name.eq_ignore_ascii_case(repo),
                                "expected PRs for {repo}, got {name}"
                            );
                            pulls.push((name, item.pull));
                        }
                    }
                    pulls
                }
            };

            for (repo, pull) in pulls {
                if !allowed.contains(&repo.to_ascii_lowercase())
                    || (!cfg.include_drafts && pull.draft)
                    || ignored_authors.contains(
                        &pull
                            .user
                            .as_ref()
                            .map_or("unknown", |user| &user.login)
                            .to_ascii_lowercase(),
                    )
                {
                    continue;
                }
                candidates.push(OpenPrCandidate {
                    repo: repo.to_ascii_lowercase(),
                    number: pull.number,
                    updated_at: pull.updated_at,
                });
            }
        }

        candidates.sort_by_key(|c| std::cmp::Reverse(c.updated_at));
        let mut seen = HashSet::new();
        candidates.retain(|c| seen.insert((c.repo.to_ascii_lowercase(), c.number)));
        Ok(candidates)
    }

    fn search_open_prs(&self, owner: &str) -> Result<Option<Vec<(String, OpenPull)>>> {
        let q = format!("is:pr is:open user:{owner} archived:false");
        let out = self.run_gh(&[
            "api",
            "--method",
            "GET",
            "--paginate",
            "--slurp",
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
        parse_search_pages(&out)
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
            "number,title,body,isDraft,isCrossRepository,state,baseRefOid,headRefOid,headRefName,baseRefName,additions,deletions,changedFiles",
        ])?;
        parse_pr_detail(&out, pr_number)
            .with_context(|| format!("invalid `gh pr view` response for {repo}#{pr_number}"))
    }

    // None is a policy skip. Never pass a truncated prefix to the reviewer.
    pub fn get_pr_diff(&self, repo: &str, pr_number: u64, limit: usize) -> Result<Option<String>> {
        let mut cmd = Command::new(&self.gh_bin);
        cmd.args(["pr", "diff", &pr_number.to_string(), "-R", repo])
            .env("GH_PROMPT_DISABLED", "1")
            .env("NO_COLOR", "1");
        let cap = if limit == 0 {
            PR_DIFF_CAP
        } else {
            (limit as u64).min(PR_DIFF_CAP)
        };
        let (out, truncated) = crate::process::prefix(&mut cmd, Duration::from_secs(120), cap)?;
        if truncated {
            ensure!(
                limit > 0 && limit as u64 <= PR_DIFF_CAP,
                "PR diff exceeds the 64 MiB process limit"
            );
            return Ok(None);
        }
        check_exit(&out, "gh pr diff")?;
        Ok(Some(
            String::from_utf8(out.stdout).context("Invalid diff encoding")?,
        ))
    }

    pub fn remote_review(
        &self,
        repo: &str,
        pr_number: u64,
        sha: &str,
        token: Option<&str>,
    ) -> Result<Option<u64>> {
        let endpoint = format!("repos/{repo}/pulls/{pr_number}/reviews?per_page=100");
        let out = self.run_gh(&["api", "--paginate", "--slurp", &endpoint])?;
        let pages: Vec<Vec<ReviewRow>> =
            serde_json::from_str(&out).context("reading previous reviews")?;
        ensure!(!pages.is_empty(), "missing previous review pages");
        // An upgrade can happen while a previous submission is still pending.
        let marker = format!("<!-- kansa-review sha={sha} -->");
        let legacy_marker = format!("<!-- verdict-review sha={sha} -->");
        let mut login = None;
        for row in pages.into_iter().flatten() {
            let (Some(body), Some(user)) = (row.body, row.user) else {
                continue;
            };
            let mut lines = body.trim_end().lines().rev();
            let prefix = match lines.next() {
                Some(line) if line == marker => "kansa",
                Some(line) if line == legacy_marker => "verdict",
                _ => continue,
            };
            if token
                .is_some_and(|t| lines.next() != Some(&format!("<!-- {prefix}-delivery {t} -->")))
            {
                continue;
            }
            if login.is_none() {
                let me = self.run_gh(&["api", "user", "--jq", ".login"])?;
                let me = me.trim();
                ensure!(
                    !me.is_empty() && me != "null" && !me.contains(char::is_whitespace),
                    "Invalid authenticated GitHub login"
                );
                login = Some(me.to_owned());
            }
            if !user
                .login
                .eq_ignore_ascii_case(login.as_deref().unwrap_or_default())
            {
                continue;
            }
            if !matches!(row.state.as_deref(), Some("COMMENTED" | "DISMISSED"))
                || row.commit_id.as_deref() != Some(sha)
            {
                continue;
            }
            let id = row
                .id
                .filter(|n| *n > 0 && *n <= i64::MAX as u64)
                .context("Invalid remote review ID")?;
            return Ok(Some(id));
        }
        Ok(None)
    }

    pub fn post_review(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        body: &str,
        comments: &[InlineComment],
    ) -> Result<u64> {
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

        let out = crate::process::run(
            Command::new(&self.gh_bin)
                .env("GH_PROMPT_DISABLED", "1")
                .args(["api", "--method", "POST", &endpoint, "--input", "-"]),
            Some(json.as_bytes()),
            Duration::from_secs(90),
            4 * 1024 * 1024,
        )?;
        check_exit(&out, "gh api POST review")?;
        parse_receipt(&out.stdout, head_sha)
    }

    fn run_gh(&self, args: &[&str]) -> Result<String> {
        let out = crate::process::run(
            Command::new(&self.gh_bin)
                .args(args)
                .env("GH_PROMPT_DISABLED", "1"),
            None,
            Duration::from_secs(120),
            64 * 1024 * 1024,
        )?;
        check_exit(&out, &format!("gh {}", args.first().unwrap_or(&"")))?;
        String::from_utf8(out.stdout).context("GitHub returned invalid UTF-8")
    }
}

fn normalized_owners(cfg: &GithubConfig) -> Vec<String> {
    let mut seen = HashSet::new();
    cfg.owners
        .iter()
        .map(|owner| owner.trim().to_ascii_lowercase())
        .filter(|owner| seen.insert(owner.clone()))
        .collect()
}

fn parse_repo_pages(out: &str) -> Result<Vec<RepoRow>> {
    #[derive(Deserialize)]
    struct Page {
        data: Data,
        #[serde(default)]
        errors: Vec<serde_json::Value>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Data {
        repository_owner: Owner,
    }

    #[derive(Deserialize)]
    struct Owner {
        repositories: RepositoryConnection,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RepositoryConnection {
        nodes: Vec<RepoRow>,
        page_info: PageInfo,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct PageInfo {
        has_next_page: bool,
    }

    let pages: Vec<Page> = serde_json::from_str(out).context("reading repository pages")?;
    ensure!(!pages.is_empty(), "missing repository pages");
    let last = pages.len() - 1;
    let mut repos = Vec::new();
    for (index, page) in pages.into_iter().enumerate() {
        ensure!(
            page.errors.is_empty(),
            "repository page contains GraphQL errors"
        );
        let connection = page.data.repository_owner.repositories;
        ensure!(
            connection.page_info.has_next_page == (index != last),
            "incomplete repository pagination"
        );
        repos.extend(connection.nodes);
    }
    Ok(repos)
}

fn parse_search_pages(out: &str) -> Result<Option<Vec<(String, OpenPull)>>> {
    let pages: Vec<SearchPage> =
        serde_json::from_str(out).context("reading open PR search pages")?;
    let expected = pages
        .first()
        .context("missing open PR search pages")?
        .total_count;
    let mut pulls = Vec::new();
    let mut seen = HashSet::new();
    for page in pages {
        if page.incomplete_results || page.total_count != expected || expected > 1000 {
            return Ok(None);
        }
        for item in page.items {
            let repo = extract_repo_from_api_url(&item.repository_url)
                .with_context(|| format!("invalid repository URL {}", item.repository_url))?;
            if !seen.insert((repo.to_ascii_lowercase(), item.pull.number)) {
                return Ok(None);
            }
            pulls.push((repo, item.pull));
        }
    }
    Ok((pulls.len() == expected).then_some(pulls))
}

fn parse_pr_detail(out: &str, expected: u64) -> Result<PrDetail> {
    let detail: PrDetail = serde_json::from_str(out)?;
    ensure!(
        detail.number == expected,
        "expected PR #{expected}, got #{}",
        detail.number
    );
    ensure!(
        matches!(detail.state.as_str(), "OPEN" | "CLOSED" | "MERGED"),
        "invalid PR state {:?}",
        detail.state
    );
    for (field, oid) in [
        ("headRefOid", &detail.head_ref_oid),
        ("baseRefOid", &detail.base_ref_oid),
    ] {
        ensure!(
            oid.len() == 40 && oid.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid {field}: expected a 40-character hexadecimal object ID"
        );
    }
    Ok(detail)
}

fn parse_receipt(raw: &[u8], sha: &str) -> Result<u64> {
    #[derive(Deserialize)]
    struct Receipt {
        id: u64,
        commit_id: Option<String>,
        state: Option<String>,
    }
    let receipt: Receipt = serde_json::from_slice(raw).context("Invalid GitHub review receipt")?;
    ensure!(
        receipt.id > 0
            && receipt.id <= i64::MAX as u64
            && receipt.commit_id.as_deref() == Some(sha)
            && receipt.state.as_deref() == Some("COMMENTED"),
        "Unexpected GitHub review receipt"
    );
    Ok(receipt.id)
}

fn extract_repo_from_api_url(url: &str) -> Option<String> {
    let idx = url.find("/repos/")?;
    let rest = &url[idx + "/repos/".len()..];
    let trimmed = rest.trim_end_matches('/');
    let (owner, repo) = trimmed.split_once('/')?;
    (!owner.is_empty() && !repo.is_empty() && !repo.contains('/')).then(|| trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_repo_slug_from_api_url() {
        assert_eq!(
            extract_repo_from_api_url("https://api.github.com/repos/example-org/widgets"),
            Some("example-org/widgets".to_string())
        );
        assert_eq!(extract_repo_from_api_url("https://example.com"), None);
    }
    #[test]
    fn accepts_complete_repo_pages_and_rejects_truncation() {
        let page = |repo, has_next_page| {
            serde_json::json!({
                "data": {"repositoryOwner": {"repositories": {
                    "nodes": [{"nameWithOwner": repo, "isFork": false, "isArchived": false}],
                    "pageInfo": {"hasNextPage": has_next_page}
                }}}
            })
        };
        let first = page("owner/one", true);
        let last = page("owner/two", false);
        let all = serde_json::json!([first, last]);
        let repos = parse_repo_pages(&all.to_string()).unwrap();
        assert_eq!(repos.len(), 2);
        assert_eq!(repos[1].name_with_owner, "owner/two");
        assert!(parse_repo_pages(&serde_json::json!([all[0]]).to_string()).is_err());
        assert!(parse_repo_pages("[]").is_err());
    }

    #[test]
    fn distinguishes_complete_search_from_partial_or_capped_search() {
        let page = |number| {
            serde_json::json!({
                "total_count": 2,
                "incomplete_results": false,
                "items": [{
                    "number": number,
                    "repository_url": "https://api.github.com/repos/Owner/Repo",
                    "updated_at": "2026-12-27T00:00:00Z",
                    "user": {"login": "author"}
                }]
            })
        };
        let mut pages = serde_json::json!([page(1), page(2)]);
        let pulls = parse_search_pages(&pages.to_string()).unwrap().unwrap();
        assert_eq!(pulls[1].0, "Owner/Repo");
        assert_eq!(pulls[1].1.number, 2);
        assert!(
            parse_search_pages(&serde_json::json!([page(1)]).to_string())
                .unwrap()
                .is_none()
        );
        assert!(
            parse_search_pages(&serde_json::json!([page(1), page(1)]).to_string())
                .unwrap()
                .is_none()
        );

        pages[1]["incomplete_results"] = true.into();
        assert!(parse_search_pages(&pages.to_string()).unwrap().is_none());
        pages[0]["total_count"] = 1001.into();
        assert!(parse_search_pages(&pages.to_string()).unwrap().is_none());
        assert!(parse_search_pages(r#"[{"total_count":0}]"#).is_err());
    }

    #[test]
    fn validates_pr_number_state_and_both_object_ids() {
        let valid = serde_json::json!({
            "number": 7, "title": "Change", "state": "OPEN",
            "headRefOid": "a".repeat(40), "baseRefOid": "B".repeat(40),
            "headRefName": "change", "baseRefName": "main", "isCrossRepository": false
        });
        assert!(parse_pr_detail(&valid.to_string(), 7).is_ok());
        assert!(parse_pr_detail(&valid.to_string(), 8).is_err());
        for state in ["CLOSED", "MERGED"] {
            let mut closed = valid.clone();
            closed["state"] = state.into();
            assert!(parse_pr_detail(&closed.to_string(), 7).is_ok());
        }
        for (field, value) in [
            ("state", "UNKNOWN"),
            ("headRefOid", "short"),
            ("baseRefOid", "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"),
        ] {
            let mut invalid = valid.clone();
            invalid[field] = value.into();
            assert!(parse_pr_detail(&invalid.to_string(), 7).is_err(), "{field}");
        }
        let mut missing = valid;
        missing.as_object_mut().unwrap().remove("state");
        assert!(parse_pr_detail(&missing.to_string(), 7).is_err());
    }

    #[test]
    fn ambiguous_receipts_are_not_success() {
        for raw in [
            "",
            "null",
            "{}",
            r#"{"id":0}"#,
            r#"{"id":17}"#,
            r#"{"id":1,"state":"PENDING"}"#,
            r#"{"id":1,"commit_id":"other"}"#,
        ] {
            assert!(parse_receipt(raw.as_bytes(), "abc").is_err());
        }
        assert_eq!(
            parse_receipt(br#"{"id":7,"state":"COMMENTED","commit_id":"abc"}"#, "abc").unwrap(),
            7
        );
    }
    #[cfg(unix)]
    #[test]
    fn marker_lookup_skips_identity_without_a_match_and_checks_the_active_account() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        std::fs::write(
            &gh,
            r#"#!/bin/sh
case "$*" in
    "api --paginate --slurp repos/owner/repo/pulls/1/reviews?per_page=100")
        printf '%s\n' '[[{"body":"ignore <!-- kansa-review sha=abc -->","user":{"login":"BOT"}},{"body":"<!-- kansa-review sha=abc -->\ntrailing","user":{"login":"BOT"}}]]' ;;
    "api --paginate --slurp repos/owner/repo/pulls/2/reviews?per_page=100")
        echo '[[{"id":42,"commit_id":"abc","state":"COMMENTED","body":"<!-- kansa-review sha=abc -->","user":{"login":"other"}}]]' ;;
    "api --paginate --slurp repos/owner/repo/pulls/3/reviews?per_page=100")
        echo '[[{"id":42,"commit_id":"abc","state":"COMMENTED","body":"<!-- kansa-review sha=abc -->","user":{"login":"BOT"}}]]' ;;
    "api --paginate --slurp repos/owner/repo/pulls/4/reviews?per_page=100")
        printf '%s\n' '[[{"id":43,"commit_id":"abc","state":"COMMENTED","body":"<!-- verdict-delivery old -->\n<!-- verdict-review sha=abc -->","user":{"login":"BOT"}}]]' ;;
    "api user --jq .login")
        echo identity >> "$0.calls"
        echo bot ;;
    *) exit 1 ;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();

        let client = GithubClient::new(gh.to_str().unwrap().to_owned());
        let marker = "abc";
        let calls = dir.path().join("gh.calls");
        assert!(client
            .remote_review("owner/repo", 1, marker, None)
            .unwrap()
            .is_none());
        assert!(!calls.exists());
        assert!(client
            .remote_review("owner/repo", 2, marker, None)
            .unwrap()
            .is_none());
        assert!(client
            .remote_review("owner/repo", 3, marker, None)
            .unwrap()
            .is_some());
        assert_eq!(
            std::fs::read_to_string(calls).unwrap(),
            "identity\nidentity\n"
        );
        assert_eq!(
            client
                .remote_review("owner/repo", 4, marker, Some("old"))
                .unwrap(),
            Some(43)
        );
        assert_eq!(
            client
                .remote_review("owner/repo", 4, marker, Some("other"))
                .unwrap(),
            None
        );
        assert_eq!(
            client.remote_review("owner/repo", 4, marker, None).unwrap(),
            Some(43)
        );
    }
}
