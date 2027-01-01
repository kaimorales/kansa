use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

pub const DELIVERY_TOKEN_BYTES: usize = 16;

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
    pub pending: u64,
    pub clean: u64,
    pub quiet: u64,
    pub seeded: u64,
    pub failed: u64,
    pub skipped: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDelivery {
    pub repo: String,
    pub pr_number: u64,
    pub head_sha: String,
    pub token: String,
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

    fn init(mut conn: Connection) -> Result<Self> {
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
             CREATE TABLE IF NOT EXISTS deliveries (
                 repo TEXT COLLATE NOCASE NOT NULL,
                 pr_number INTEGER NOT NULL,
                 head_sha TEXT NOT NULL,
                 token TEXT NOT NULL,
                 fingerprints TEXT NOT NULL,
                 PRIMARY KEY (repo, pr_number, head_sha)
             );
             CREATE INDEX IF NOT EXISTS idx_reviews_pr ON reviews(repo COLLATE NOCASE,pr_number,updated_at DESC);
             CREATE INDEX IF NOT EXISTS idx_reviews_updated ON reviews(updated_at DESC);
             CREATE TABLE IF NOT EXISTS review_attempts (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 repo TEXT NOT NULL,
                 pr_number INTEGER NOT NULL,
                 head_sha TEXT NOT NULL,
                 created_at TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_review_attempts_created ON review_attempts(created_at DESC);",
        )?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let backfilled: Option<String> = tx
            .query_row(
                "SELECT value FROM meta WHERE key = 'review_attempts_backfilled'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if backfilled.is_none() {
            let rows: Vec<(String, i64, String, String, i64, String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT repo, pr_number, head_sha, status, failures, created_at, updated_at
                     FROM reviews
                     WHERE status IN ('posted', 'pending', 'clean', 'quiet', 'failed')
                       AND COALESCE(verdict, '') != 'existing'",
                )?;
                let collected = stmt
                    .query_map([], |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                            row.get(6)?,
                        ))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                collected
            };
            {
                let mut insert = tx.prepare(
                    "INSERT INTO review_attempts (repo, pr_number, head_sha, created_at)
                     VALUES (?1, ?2, ?3, ?4)",
                )?;
                for (repo, pr_number, head_sha, status, failures, created_at, updated_at) in rows {
                    if status == "failed" {
                        let count = usize::try_from(failures.max(1)).unwrap_or(1);
                        let first_ts = match (
                            chrono::DateTime::parse_from_rfc3339(&created_at),
                            chrono::DateTime::parse_from_rfc3339(&updated_at),
                        ) {
                            (Ok(created), Ok(updated)) if created <= updated => &created_at,
                            _ => &updated_at,
                        };
                        if count == 1 {
                            insert.execute(params![repo, pr_number, head_sha, updated_at])?;
                        } else {
                            // Keep the exact timestamp of the first failure; stamp later
                            // retries at `updated_at` so multi-retry rows spanning the 24h
                            // cutoff never undercount retries inside the window.
                            insert.execute(params![repo, pr_number, head_sha, first_ts])?;
                            for _ in 1..count {
                                insert.execute(params![repo, pr_number, head_sha, updated_at])?;
                            }
                        }
                    } else {
                        insert.execute(params![repo, pr_number, head_sha, updated_at])?;
                    }
                }
            }
            let now = Utc::now().to_rfc3339();
            tx.execute(
                "INSERT INTO meta (key, value) VALUES ('review_attempts_backfilled', ?1)",
                params![now],
            )?;
        }
        tx.commit()?;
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

    // Both the decision and its fingerprint set must survive a kill between
    // GitHub accepting the POST and the local acknowledgement.
    pub fn begin_delivery(
        &self,
        d: &crate::decision::Decision,
        keys: &HashSet<u64>,
    ) -> Result<String> {
        let tx = self.conn.unchecked_transaction()?;
        let token: String = tx.query_row(
            "INSERT INTO deliveries VALUES (?1,?2,?3,lower(hex(randomblob(?5))),?4) RETURNING token",
            params![d.repo,d.pr,d.head,serde_json::to_string(keys)?,DELIVERY_TOKEN_BYTES], |r| r.get(0))?;
        self.record_success(
            &d.repo,
            d.pr,
            &d.head,
            "pending",
            &d.verdict,
            d.count(),
            None,
            d.escalated,
        )?;
        tx.commit()?;
        Ok(token)
    }

    pub fn pending(&self, repo: &str, pr: u64) -> Result<Vec<(String, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT head_sha,token FROM deliveries WHERE repo=?1 AND pr_number=?2")?;
        let rows = stmt.query_map(params![repo, pr], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn pending_deliveries(&self) -> Result<Vec<PendingDelivery>> {
        let mut stmt = self.conn.prepare(
            "SELECT repo, pr_number, head_sha, token
             FROM deliveries
             ORDER BY repo COLLATE NOCASE, pr_number, head_sha",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(PendingDelivery {
                repo: r.get(0)?,
                pr_number: r.get::<_, i64>(1)? as u64,
                head_sha: r.get(2)?,
                token: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn record_review_attempt(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<i64> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO review_attempts (repo, pr_number, head_sha, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![repo, pr_number as i64, head_sha, now],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn release_review_attempt(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM review_attempts WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn recent_attempts(&self, since: chrono::DateTime<Utc>) -> Result<usize> {
        // Coarse 24h pre-filter safely covers any legal RFC3339 timezone offset (±14h).
        let floor = (since - chrono::Duration::hours(24)).to_rfc3339();
        let mut stmt = self
            .conn
            .prepare("SELECT created_at FROM review_attempts WHERE created_at >= ?1")?;
        let rows = stmt.query_map(params![floor], |r| r.get::<_, String>(0))?;
        let mut count = 0usize;
        for row in rows {
            let ts = row?;
            if chrono::DateTime::parse_from_rfc3339(&ts)
                .ok()
                .is_some_and(|dt| dt.with_timezone(&Utc) >= since)
            {
                count += 1;
            }
        }
        Ok(count)
    }

    // Explicit operator recovery only. A negative read alone never proves
    // that a timed-out remote write was rejected.
    pub fn release_delivery(&self, repo: &str, pr: u64, sha: &str, token: &str) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        anyhow::ensure!(tx.execute(
            "DELETE FROM deliveries WHERE repo=?1 AND pr_number=?2 AND head_sha=?3 AND token=?4",
            params![repo,pr,sha,token])?==1,"Delivery changed");
        anyhow::ensure!(tx.execute(
            "DELETE FROM reviews WHERE repo=?1 COLLATE NOCASE AND pr_number=?2 AND head_sha=?3 AND status='pending'",
            params![repo,pr,sha])?==1,"Missing pending decision");
        tx.commit()?;
        Ok(())
    }

    pub fn confirm_delivery(
        &self,
        repo: &str,
        pr: u64,
        sha: &str,
        token: &str,
        id: u64,
    ) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let keys: String = tx.query_row(
            "DELETE FROM deliveries WHERE repo=?1 AND pr_number=?2 AND head_sha=?3 AND token=?4 RETURNING fingerprints",
            params![repo,pr,sha,token], |row|row.get(0))?;
        // Late acknowledgement of an older push must never overwrite the
        // findings from a newer review. Keep the original attempt timestamp.
        let latest: String = tx.query_row(
            "SELECT head_sha FROM reviews WHERE repo=?1 COLLATE NOCASE AND pr_number=?2
             AND status IN ('posted','clean','quiet','pending') ORDER BY updated_at DESC, rowid DESC LIMIT 1",
             params![repo,pr],|row|row.get(0))?;
        if latest == sha {
            self.remember(repo, pr, &keys)?;
        }
        anyhow::ensure!(tx.execute(
            "UPDATE reviews SET status='posted',github_review_id=?4 WHERE repo=?1 COLLATE NOCASE AND pr_number=?2 AND head_sha=?3 AND status='pending'",
            params![repo,pr,sha,id])? == 1,"Missing pending review");
        tx.commit()?;
        Ok(())
    }

    fn remember(&self, repo: &str, pr: u64, keys: &str) -> Result<()> {
        let key = format!("reported:{}#{pr}", repo.to_lowercase());
        self.conn.execute(
            "INSERT OR REPLACE INTO meta VALUES (?1,?2)",
            params![key, keys],
        )?;
        Ok(())
    }

    pub fn finish_quiet(&self, d: &crate::decision::Decision, keys: HashSet<u64>) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        self.remember(&d.repo, d.pr, &serde_json::to_string(&keys)?)?;
        let status = if d.is_clean() { "clean" } else { "quiet" };
        self.record_success(
            &d.repo,
            d.pr,
            &d.head,
            status,
            &d.verdict,
            d.count(),
            None,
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
                 WHERE repo = ?1 COLLATE NOCASE AND pr_number = ?2 AND head_sha = ?3 ORDER BY updated_at DESC LIMIT 1",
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
               failures = 0,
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
                "pending" => s.pending += count,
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

    pub fn recent(&self, limit: usize, pending_only: bool) -> Result<Vec<ReviewRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT repo, pr_number, head_sha, status, verdict, comment_count,
                    github_review_id, escalated, failures, error, updated_at
             FROM reviews WHERE (?2 = 0 OR status='pending')
             ORDER BY updated_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![i64::try_from(limit)?, pending_only], |row| {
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
    fn delivery_survives_restart_and_wrong_receipts() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("state.db");
        let d = crate::decision::demo();
        let keys = HashSet::from([u64::MAX, 45]);
        let db = StateDb::open(&path).unwrap();
        let token = db.begin_delivery(&d, &keys).unwrap();
        assert!(db.begin_delivery(&d, &HashSet::new()).is_err());
        drop(db);
        let db = StateDb::open(&path).unwrap();
        assert_eq!(db.summary().unwrap().pending, 1);
        assert!(db.previous(&d.repo, d.pr).unwrap().is_empty());
        assert!(db
            .release_delivery(&d.repo, d.pr, &d.head, "wrong")
            .is_err());
        assert!(db
            .confirm_delivery(&d.repo, d.pr, &d.head, "wrong", 100)
            .is_err());
        assert!(db
            .confirm_delivery(&d.repo, d.pr, &d.head, &token, u64::MAX)
            .is_err());
        assert_eq!(
            db.pending(&d.repo, d.pr).unwrap(),
            vec![(d.head.clone(), token.clone())]
        );
        db.confirm_delivery(&d.repo.to_uppercase(), d.pr, &d.head, &token, 101)
            .unwrap();
        assert_eq!(db.previous(&d.repo, d.pr).unwrap(), keys);
        assert!(db.recent(10, true).unwrap().is_empty());
        let rec = db.get(&d.repo, d.pr, &d.head).unwrap().unwrap();
        assert_eq!(rec.github_review_id, Some(101));
        assert_eq!(rec.comment_count, d.count());
        assert_eq!(rec.status, "posted");
    }

    #[test]
    fn releasing_an_unconfirmed_post_only_affects_that_attempt() {
        let db = StateDb::open_in_memory().unwrap();
        let d = crate::decision::demo();
        let first = db.begin_delivery(&d, &HashSet::new()).unwrap();
        db.release_delivery(&d.repo, d.pr, &d.head, &first).unwrap();
        assert!(db.get(&d.repo, d.pr, &d.head).unwrap().is_none());
        let next = db.begin_delivery(&d, &HashSet::new()).unwrap();
        assert_ne!(first, next);
        assert!(db.release_delivery(&d.repo, d.pr, &d.head, &first).is_err());
        assert_eq!(db.summary().unwrap().pending, 1);
    }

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

    #[test]
    fn rolling_daily_attempts_count_recent_runs_and_backfill_legacy_reviews() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("legacy.db");
        let now = Utc::now();
        let recent_utc = (now - chrono::Duration::hours(2)).to_rfc3339();
        let recent_later = (now - chrono::Duration::hours(1)).to_rfc3339();
        let recent_offset = (now - chrono::Duration::hours(1))
            .with_timezone(&chrono::FixedOffset::west_opt(5 * 3600).unwrap())
            .to_rfc3339();
        let stale = (now - chrono::Duration::hours(25)).to_rfc3339();
        let spanning_old = (now - chrono::Duration::hours(26)).to_rfc3339();

        // Simulate a pre-migration database without `review_attempts`.
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE reviews (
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
                CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
            )
            .unwrap();
            for (pr, status, verdict, failures, created, updated) in [
                (
                    1,
                    "posted",
                    Some("comment"),
                    0,
                    recent_utc.as_str(),
                    recent_utc.as_str(),
                ),
                (
                    2,
                    "clean",
                    Some("approve"),
                    0,
                    recent_offset.as_str(),
                    recent_offset.as_str(),
                ),
                (
                    3,
                    "posted",
                    Some("existing"),
                    0,
                    recent_utc.as_str(),
                    recent_utc.as_str(),
                ),
                (
                    4,
                    "seeded",
                    None,
                    0,
                    recent_utc.as_str(),
                    recent_utc.as_str(),
                ),
                (
                    5,
                    "skipped",
                    None,
                    0,
                    recent_utc.as_str(),
                    recent_utc.as_str(),
                ),
                (6, "failed", None, 2, stale.as_str(), stale.as_str()),
                // Two failures inside the 24h window must backfill as 2 attempts.
                (
                    7,
                    "failed",
                    None,
                    2,
                    recent_utc.as_str(),
                    recent_later.as_str(),
                ),
                // Three failures spanning the 24h cutoff: failure #1 aged out,
                // remaining 2 retries stay conservatively inside the window.
                (
                    8,
                    "failed",
                    None,
                    3,
                    spanning_old.as_str(),
                    recent_later.as_str(),
                ),
            ] {
                conn.execute(
                    "INSERT INTO reviews (repo, pr_number, head_sha, status, verdict, failures, created_at, updated_at)
                     VALUES ('a/b', ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![pr, format!("sha{pr}"), status, verdict, failures, created, updated],
                )
                .unwrap();
            }
        }

        let db = StateDb::open(&path).unwrap();
        let since = now - chrono::Duration::hours(24);
        // PR #1 (1) + PR #2 (1) + PR #7 (2) + PR #8 (2 in-window retries) = 6.
        assert_eq!(db.recent_attempts(since).unwrap(), 6);
        assert!(db.pending_deliveries().unwrap().is_empty());

        db.record_review_attempt("a/b", 9, "sha9").unwrap();
        assert_eq!(db.recent_attempts(since).unwrap(), 7);

        // Reopening must not backfill again.
        drop(db);
        let db = StateDb::open(&path).unwrap();
        assert_eq!(db.recent_attempts(since).unwrap(), 7);
    }
}
