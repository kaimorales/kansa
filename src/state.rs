use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct ReviewRecord {
    pub repo: String,
    pub pr_number: u64,
    pub head_sha: String,
    pub status: String,
    pub verdict: Option<String>,
    pub comment_count: usize,
    pub github_review_id: Option<u64>,
    pub escalated: bool,
    pub failures: u32,
    pub error: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default)]
pub struct StatusSummary {
    pub total: u64,
    pub posted: u64,
    pub clean: u64,
    pub quiet: u64,
    pub seeded: u64,
    pub failed: u64,
    pub skipped: u64,
}

pub struct StateDb {
    conn: Connection,
}

impl StateDb {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("failed to open SQLite db {}", path.display()))?;
        Self::init(conn)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS reviews (
                 repo TEXT NOT NULL,
                 pr_number INTEGER NOT NULL,
                 head_sha TEXT NOT NULL,
                 status TEXT NOT NULL,
                 verdict TEXT,
                 comment_count INTEGER NOT NULL DEFAULT 0,
                 github_review_id INTEGER,
                 escalated INTEGER NOT NULL DEFAULT 0,
                 failures INTEGER NOT NULL DEFAULT 0,
                 error TEXT,
                 created_at TEXT NOT NULL,
                 updated_at TEXT NOT NULL,
                 PRIMARY KEY (repo, pr_number, head_sha)
             );
             CREATE TABLE IF NOT EXISTS meta (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_reviews_updated ON reviews(updated_at DESC);",
        )?;
        Ok(Self { conn })
    }

    pub fn previous(&self, repo: &str, pr: u64) -> Result<HashSet<u64>> {
        let key = format!("reported:{}#{pr}", repo.to_lowercase());
        let raw: Option<String> = self
            .conn
            .query_row("SELECT value FROM meta WHERE key=?1", [key], |row| {
                row.get(0)
            })
            .optional()?;
        Ok(serde_json::from_str(raw.as_deref().unwrap_or("[]"))?)
    }

    pub fn finish(
        &self,
        d: &crate::decision::Decision,
        keys: HashSet<u64>,
        posted: bool,
        id: Option<u64>,
    ) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let key = format!("reported:{}#{}", d.repo.to_lowercase(), d.pr);
        self.conn.execute(
            "INSERT OR REPLACE INTO meta VALUES (?1,?2)",
            params![key, serde_json::to_string(&keys)?],
        )?;
        let status = if posted {
            "posted"
        } else if d.items.is_empty() {
            "clean"
        } else {
            "quiet"
        };
        self.record_success(
            &d.repo,
            d.pr,
            &d.head,
            status,
            &d.verdict,
            d.count(),
            id,
            d.escalated,
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn is_initialized(&self) -> Result<bool> {
        let has_flag: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'initialized'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(has_flag.is_some())
    }

    pub fn mark_initialized(&self) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO meta (key, value) VALUES ('initialized', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![now],
        )?;
        Ok(())
    }

    pub fn get(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<Option<ReviewRecord>> {
        let rec = self
            .conn
            .query_row(
                "SELECT repo, pr_number, head_sha, status, verdict, comment_count,
                        github_review_id, escalated, failures, error, updated_at
                 FROM reviews
                 WHERE repo = ?1 AND pr_number = ?2 AND head_sha = ?3",
                params![repo, pr_number as i64, head_sha],
                |row| {
                    Ok(ReviewRecord {
                        repo: row.get(0)?,
                        pr_number: row.get::<_, i64>(1)? as u64,
                        head_sha: row.get(2)?,
                        status: row.get(3)?,
                        verdict: row.get(4)?,
                        comment_count: row.get::<_, i64>(5)? as usize,
                        github_review_id: row.get::<_, Option<i64>>(6)?.map(|v| v as u64),
                        escalated: row.get::<_, i64>(7)? != 0,
                        failures: row.get::<_, i64>(8)? as u32,
                        error: row.get(9)?,
                        updated_at: row.get(10)?,
                    })
                },
            )
            .optional()?;
        Ok(rec)
    }

    pub fn should_skip(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        max_failures: u32,
    ) -> Result<bool> {
        let Some(rec) = self.get(repo, pr_number, head_sha)? else {
            return Ok(false);
        };
        match rec.status.as_str() {
            "posted" | "quiet" | "clean" | "seeded" | "skipped" => Ok(true),
            "failed" => Ok(rec.failures >= max_failures),
            _ => Ok(false),
        }
    }

    pub fn mark_seeded(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<bool> {
        let now = Utc::now().to_rfc3339();
        let inserted = self.conn.execute(
            "INSERT OR IGNORE INTO reviews
             (repo, pr_number, head_sha, status, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'seeded', ?4, ?4)",
            params![repo, pr_number as i64, head_sha, now],
        )?;
        Ok(inserted > 0)
    }

    pub fn mark_skipped(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        reason: &str,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO reviews (repo, pr_number, head_sha, status, error, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'skipped', ?4, ?5, ?5)
             ON CONFLICT(repo, pr_number, head_sha) DO UPDATE SET
               status = 'skipped',
               error = excluded.error,
               updated_at = excluded.updated_at",
            params![repo, pr_number as i64, head_sha, reason, now],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_success(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        status: &str,
        verdict: &str,
        comment_count: usize,
        github_review_id: Option<u64>,
        escalated: bool,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO reviews
             (repo, pr_number, head_sha, status, verdict, comment_count, github_review_id, escalated, failures, error, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, NULL, ?9, ?9)
             ON CONFLICT(repo, pr_number, head_sha) DO UPDATE SET
               status = excluded.status,
               verdict = excluded.verdict,
               comment_count = excluded.comment_count,
               github_review_id = excluded.github_review_id,
               escalated = excluded.escalated,
               error = NULL,
               updated_at = excluded.updated_at",
            params![
                repo,
                pr_number as i64,
                head_sha,
                status,
                verdict,
                comment_count as i64,
                github_review_id.map(|v| v as i64),
                if escalated { 1 } else { 0 },
                now
            ],
        )?;
        Ok(())
    }

    pub fn record_failure(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        err: &str,
    ) -> Result<u32> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO reviews (repo, pr_number, head_sha, status, failures, error, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'failed', 1, ?4, ?5, ?5)
             ON CONFLICT(repo, pr_number, head_sha) DO UPDATE SET
               status = 'failed',
               failures = reviews.failures + 1,
               error = excluded.error,
               updated_at = excluded.updated_at",
            params![repo, pr_number as i64, head_sha, err, now],
        )?;
        let failures = self
            .get(repo, pr_number, head_sha)?
            .map(|r| r.failures)
            .unwrap_or(1);
        Ok(failures)
    }

    pub fn summary(&self) -> Result<StatusSummary> {
        let mut s = StatusSummary::default();
        let mut stmt = self
            .conn
            .prepare("SELECT status, COUNT(*) FROM reviews GROUP BY status")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
        })?;
        for row in rows {
            let (status, count) = row?;
            s.total += count;
            match status.as_str() {
                "posted" => s.posted += count,
                "quiet" => s.quiet += count,
                "clean" => s.clean += count,
                "seeded" => s.seeded += count,
                "failed" => s.failed += count,
                "skipped" => s.skipped += count,
                _ => {}
            }
        }
        Ok(s)
    }

    pub fn recent(&self, limit: usize) -> Result<Vec<ReviewRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT repo, pr_number, head_sha, status, verdict, comment_count,
                    github_review_id, escalated, failures, error, updated_at
             FROM reviews
             ORDER BY updated_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            Ok(ReviewRecord {
                repo: row.get(0)?,
                pr_number: row.get::<_, i64>(1)? as u64,
                head_sha: row.get(2)?,
                status: row.get(3)?,
                verdict: row.get(4)?,
                comment_count: row.get::<_, i64>(5)? as usize,
                github_review_id: row.get::<_, Option<i64>>(6)?.map(|v| v as u64),
                escalated: row.get::<_, i64>(7)? != 0,
                failures: row.get::<_, i64>(8)? as u32,
                error: row.get(9)?,
                updated_at: row.get(10)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn circuit_breaker_and_seeding_work() {
        let db = StateDb::open_in_memory().unwrap();
        assert!(!db.is_initialized().unwrap());
        db.mark_initialized().unwrap();
        assert!(db.is_initialized().unwrap());
        assert!(!db.should_skip("a/b", 1, "sha1", 2).unwrap());

        assert_eq!(db.record_failure("a/b", 1, "sha1", "timeout").unwrap(), 1);
        assert!(!db.should_skip("a/b", 1, "sha1", 2).unwrap());

        assert_eq!(db.record_failure("a/b", 1, "sha1", "timeout2").unwrap(), 2);
        assert!(db.should_skip("a/b", 1, "sha1", 2).unwrap());

        // New commit SHA resets skip state.
        assert!(!db.should_skip("a/b", 1, "sha2", 2).unwrap());

        assert!(db.mark_seeded("a/b", 2, "sha_seed").unwrap());
        assert!(db.should_skip("a/b", 2, "sha_seed", 2).unwrap());
    }
}
