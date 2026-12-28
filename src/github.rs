use crate::config::GithubConfig;
use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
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
                    repo,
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

    pub fn get_pr_diff(&self, repo: &str, pr_number: u64) -> Result<String> {
        let num = pr_number.to_string();
        self.run_gh(&["pr", "diff", &num, "-R", repo])
    }

    pub fn has_remote_marker(&self, repo: &str, pr_number: u64, marker: &str) -> Result<bool> {
        let endpoint = format!("repos/{repo}/pulls/{pr_number}/reviews?per_page=100");
        let out = self.run_gh(&["api", "--paginate", "--slurp", &endpoint])?;
        let authors = marker_authors(&out, marker)?;
        if authors.is_empty() {
            return Ok(false);
        }
        let me = self.run_gh(&["api", "user", "--jq", ".login"])?;
        let login = me.trim();
        ensure!(
            !login.is_empty() && login != "null" && !login.contains(char::is_whitespace),
            "gh did not return a valid authenticated login"
        );
        Ok(authors.contains(&login.to_ascii_lowercase()))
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

fn marker_authors(out: &str, marker: &str) -> Result<HashSet<String>> {
    let pages: Vec<Vec<ReviewRow>> =
        serde_json::from_str(out).context("reading previous reviews")?;
    ensure!(!pages.is_empty(), "missing review pages");
    Ok(pages
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let body = row.body?;
            let author = row.user?;
            (!marker.is_empty() && body.trim_end().lines().next_back() == Some(marker))
                .then(|| author.login.to_ascii_lowercase())
        })
        .collect())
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
            extract_repo_from_api_url("https://api.github.com/repos/harlen-ai/harlen"),
            Some("harlen-ai/harlen".to_string())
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
    fn finds_only_authored_standalone_trailing_markers_across_review_pages() {
        let marker = "<!-- marker -->";
        let pages = serde_json::json!([
            [
                {"body": "review <!-- marker -->", "user": {"login": "inline"}},
                {"body": "<!-- marker -->\nmore", "user": {"login": "earlier"}},
                {"body": marker, "user": null},
                {"body": null, "user": {"login": "empty"}}
            ],
            [
                {"body": "review\r\n\r\n<!-- marker -->\r\n  ", "user": {"login": "My-Bot"}},
                {"body": marker, "user": {"login": "Other-Bot"}}
            ]
        ]);
        let authors = marker_authors(&pages.to_string(), marker).unwrap();
        assert_eq!(
            authors,
            HashSet::from(["my-bot".into(), "other-bot".into()])
        );
        assert!(marker_authors("[[]]", marker).unwrap().is_empty());
        assert!(marker_authors("[]", marker).is_err());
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
        echo '[[]]' ;;
    "api --paginate --slurp repos/owner/repo/pulls/2/reviews?per_page=100")
        echo '[[{"body":"<!-- marker -->","user":{"login":"other"}}]]' ;;
    "api --paginate --slurp repos/owner/repo/pulls/3/reviews?per_page=100")
        echo '[[{"body":"<!-- marker -->","user":{"login":"BOT"}}]]' ;;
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
        let marker = "<!-- marker -->";
        let calls = dir.path().join("gh.calls");
        assert!(!client.has_remote_marker("owner/repo", 1, marker).unwrap());
        assert!(!calls.exists());
        assert!(!client.has_remote_marker("owner/repo", 2, marker).unwrap());
        assert!(client.has_remote_marker("owner/repo", 3, marker).unwrap());
        assert_eq!(
            std::fs::read_to_string(calls).unwrap(),
            "identity\nidentity\n"
        );
    }
}
