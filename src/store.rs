//! `SQLite` run history. Job definitions live in TOML; this only stores runs.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, Row, params};

/// Applied in order; `PRAGMA user_version` records how many have run.
/// Never edit or reorder — existing databases depend on the numbering.
/// (The `jobs` table is a leftover from before TOML became the source of truth.)
const MIGRATIONS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS jobs (
        id          TEXT PRIMARY KEY NOT NULL,
        name        TEXT UNIQUE NOT NULL,
        command     TEXT NOT NULL,
        schedule    TEXT NOT NULL,
        working_dir TEXT,
        created_at  TEXT NOT NULL,
        enabled     INTEGER NOT NULL DEFAULT 1
    );
    CREATE TABLE IF NOT EXISTS runs (
        id          TEXT PRIMARY KEY NOT NULL,
        job_id      TEXT NOT NULL DEFAULT '',
        job_name    TEXT NOT NULL,
        started_at  TEXT NOT NULL,
        finished_at TEXT,
        exit_code   INTEGER,
        stdout      TEXT NOT NULL DEFAULT '',
        stderr      TEXT NOT NULL DEFAULT '',
        status      TEXT NOT NULL DEFAULT 'running'
    );
    CREATE INDEX idx_runs_job_started ON runs(job_name, started_at DESC);",
    "CREATE TABLE jobs_new (
            id          TEXT PRIMARY KEY NOT NULL,
            name        TEXT,
            command     TEXT NOT NULL,
            schedule    TEXT NOT NULL,
            working_dir TEXT,
            created_at  TEXT NOT NULL,
            enabled     INTEGER NOT NULL DEFAULT 1
        );
        INSERT INTO jobs_new SELECT id, name, command, schedule, working_dir, created_at, enabled FROM jobs;
        DROP TABLE jobs;
        ALTER TABLE jobs_new RENAME TO jobs;
        CREATE INDEX IF NOT EXISTS idx_runs_job_id ON runs(job_id, started_at DESC);",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    Running,
    Success,
    Failed,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Success => "success",
            Self::Failed => "failed",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "running" => Self::Running,
            "success" => Self::Success,
            _ => Self::Failed,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RunRecord {
    pub id: String,
    pub job_id: String,
    pub job_name: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub status: RunStatus,
}

impl RunRecord {
    pub fn display_name(&self) -> &str {
        if self.job_name.is_empty() {
            &self.job_id
        } else {
            &self.job_name
        }
    }
}

const COLUMNS: &str =
    "id, job_id, job_name, started_at, finished_at, exit_code, stdout, stderr, status";
/// Same shape as `COLUMNS` but skips the (potentially large) output blobs.
const SUMMARY_COLUMNS: &str =
    "id, job_id, job_name, started_at, finished_at, exit_code, '', '', status";

fn run_from_row(row: &Row) -> rusqlite::Result<RunRecord> {
    let time = |i| -> rusqlite::Result<Option<DateTime<Utc>>> {
        Ok(row
            .get::<_, Option<String>>(i)?
            .and_then(|s| s.parse().ok()))
    };
    Ok(RunRecord {
        id: row.get(0)?,
        job_id: row.get(1)?,
        job_name: row.get(2)?,
        started_at: time(3)?.unwrap_or(DateTime::UNIX_EPOCH),
        finished_at: time(4)?,
        exit_code: row.get(5)?,
        stdout: row.get(6)?,
        stderr: row.get(7)?,
        status: RunStatus::parse(&row.get::<_, String>(8)?),
    })
}

fn limit(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

pub struct Store {
    conn: Connection,
}

impl Store {
    /// Open (creating if needed) the database at `path`, owner-only, and migrate it.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            crate::config::private_dir(dir)?;
        }
        let conn = Connection::open(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Self::init(conn)
    }

    #[cfg(test)]
    fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout = 5000;")?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        let applied = usize::try_from(version).unwrap_or(0);
        if applied > MIGRATIONS.len() {
            bail!("database schema v{applied} is newer than this kron supports; upgrade kron");
        }
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(applied) {
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", limit(i + 1))?;
            tx.commit()?;
        }
        Ok(Self { conn })
    }

    pub fn insert_run(&self, run: &RunRecord) -> Result<()> {
        self.conn.execute(
            &format!("INSERT INTO runs ({COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"),
            params![
                run.id,
                run.job_id,
                run.job_name,
                run.started_at.to_rfc3339(),
                run.finished_at.map(|t| t.to_rfc3339()),
                run.exit_code,
                run.stdout,
                run.stderr,
                run.status.as_str(),
            ],
        )?;
        Ok(())
    }

    pub fn update_run(&self, run: &RunRecord) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE runs SET finished_at = ?1, exit_code = ?2, stdout = ?3, stderr = ?4, status = ?5
             WHERE id = ?6",
            params![
                run.finished_at.map(|t| t.to_rfc3339()),
                run.exit_code,
                run.stdout,
                run.stderr,
                run.status.as_str(),
                run.id,
            ],
        )?;
        if n == 0 {
            bail!("run not found: {}", run.id);
        }
        Ok(())
    }

    /// Most recent runs first, for one job (`None` = all jobs). `job` matches the
    /// job id or, for runs recorded by old versions, the job name.
    pub fn runs(&self, job: Option<&str>, n: usize, with_output: bool) -> Result<Vec<RunRecord>> {
        let cols = if with_output {
            COLUMNS
        } else {
            SUMMARY_COLUMNS
        };
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {cols} FROM runs
             WHERE ?1 IS NULL OR job_id = ?1 OR job_name = ?1
             ORDER BY started_at DESC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![job, limit(n)], run_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The latest run (without output) of every job id that has any.
    pub fn last_run_per_job(&self) -> Result<HashMap<String, RunRecord>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {SUMMARY_COLUMNS} FROM runs r
             WHERE started_at = (SELECT MAX(started_at) FROM runs WHERE job_id = r.job_id)"
        ))?;
        let rows = stmt.query_map([], run_from_row)?;
        rows.map(|r| Ok(r.map(|run| (run.job_id.clone(), run))?))
            .collect()
    }

    /// `(successful, total)` run counts keyed by job id.
    pub fn run_counts(&self) -> Result<HashMap<String, (u64, u64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT job_id, COUNT(CASE WHEN status = 'success' THEN 1 END), COUNT(*)
             FROM runs GROUP BY job_id",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Delete runs older than `max_age_days` and beyond the newest `max_runs_per_job`
    /// per job (0 disables either rule). Returns rows deleted.
    pub fn prune_runs(&self, max_runs_per_job: usize, max_age_days: u32) -> Result<usize> {
        let mut deleted = 0;
        if max_age_days > 0 {
            let cutoff = Utc::now() - chrono::Duration::days(i64::from(max_age_days));
            deleted += self.conn.execute(
                "DELETE FROM runs WHERE started_at < ?1",
                params![cutoff.to_rfc3339()],
            )?;
        }
        if max_runs_per_job > 0 {
            deleted += self.conn.execute(
                "DELETE FROM runs WHERE id IN (
                    SELECT r.id FROM runs r
                    WHERE (SELECT COUNT(*) FROM runs r2
                           WHERE r2.job_id = r.job_id AND r2.started_at >= r.started_at) > ?1
                )",
                params![limit(max_runs_per_job)],
            )?;
        }
        Ok(deleted)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn run(job_id: &str, status: RunStatus, ago_secs: i64) -> RunRecord {
        RunRecord {
            id: uuid::Uuid::new_v4().to_string(),
            job_id: job_id.into(),
            job_name: format!("{job_id}-name"),
            started_at: Utc::now() - chrono::Duration::seconds(ago_secs),
            finished_at: None,
            exit_code: None,
            stdout: "out".into(),
            stderr: String::new(),
            status,
        }
    }

    #[test]
    fn insert_update_and_query() {
        let s = Store::open_in_memory().unwrap();
        let mut r = run("a", RunStatus::Running, 10);
        s.insert_run(&r).unwrap();
        r.status = RunStatus::Success;
        r.exit_code = Some(0);
        r.finished_at = Some(Utc::now());
        s.update_run(&r).unwrap();
        s.insert_run(&run("a", RunStatus::Failed, 5)).unwrap();
        s.insert_run(&run("b", RunStatus::Success, 1)).unwrap();

        let a = s.runs(Some("a"), 10, true).unwrap();
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].status, RunStatus::Failed, "newest first");
        assert_eq!(a[1].exit_code, Some(0));
        assert_eq!(a[1].stdout, "out");
        assert!(s.runs(Some("a"), 10, false).unwrap()[0].stdout.is_empty());
        assert_eq!(
            s.runs(Some("a-name"), 10, true).unwrap().len(),
            2,
            "legacy lookup by name"
        );
        assert_eq!(s.runs(None, 10, true).unwrap()[0].job_id, "b");
        assert_eq!(s.runs(None, 2, true).unwrap().len(), 2);

        assert_eq!(s.run_counts().unwrap()["a"], (1, 2));
        let last = s.last_run_per_job().unwrap();
        assert_eq!(last.len(), 2);
        assert_eq!(last["a"].status, RunStatus::Failed);

        assert!(s.update_run(&run("zzz", RunStatus::Failed, 0)).is_err());
    }

    #[test]
    fn prune_by_age_and_count() {
        let s = Store::open_in_memory().unwrap();
        for i in 0..5 {
            s.insert_run(&run("a", RunStatus::Success, i)).unwrap();
            s.insert_run(&run("b", RunStatus::Success, i)).unwrap();
        }
        s.insert_run(&run("c", RunStatus::Success, 40 * 86_400))
            .unwrap();
        assert_eq!(s.prune_runs(0, 30).unwrap(), 1);
        assert_eq!(s.prune_runs(3, 0).unwrap(), 4);
        let a = s.runs(Some("a"), 10, false).unwrap();
        assert_eq!(a.len(), 3);
        assert!(a[0].started_at > a[2].started_at);
        assert_eq!(s.prune_runs(0, 0).unwrap(), 0);
    }

    #[test]
    fn migrates_fresh_and_existing_databases() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kron.db");
        // A database left by an older kron at schema v2.
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(MIGRATIONS[0]).unwrap();
            conn.execute_batch(MIGRATIONS[1]).unwrap();
            conn.pragma_update(None, "user_version", 2).unwrap();
            conn.execute(
                "INSERT INTO runs (id, job_id, job_name, started_at, status) VALUES ('r', 'j', 'n', ?1, 'success')",
                params![Utc::now().to_rfc3339()],
            )
            .unwrap();
        }
        let s = Store::open(&path).unwrap();
        assert_eq!(
            s.runs(Some("j"), 1, true).unwrap()[0].status,
            RunStatus::Success
        );
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        let fresh = Store::open_in_memory().unwrap();
        let v: i64 = fresh
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, 2);

        fresh.conn.pragma_update(None, "user_version", 99).unwrap();
        assert!(Store::init(fresh.conn).is_err());
    }
}
