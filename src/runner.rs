//! Executes jobs in the user's login shell and records every run.

use std::fmt::Write as _;
use std::process::Stdio;
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use tokio::process::Command;
use tracing::error;

use crate::config::{self, Job};
use crate::store::{RunRecord, RunStatus, Store};

/// Maximum bytes captured from stdout or stderr per run.
const MAX_OUTPUT_BYTES: usize = 1_048_576;

pub struct JobOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub success: bool,
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn truncate_output(bytes: &[u8]) -> String {
    let mut s = String::from_utf8_lossy(bytes).into_owned();
    if s.len() > MAX_OUTPUT_BYTES {
        let total = s.len();
        s.truncate(s.floor_char_boundary(MAX_OUTPUT_BYTES));
        let _ = write!(s, "\n... [truncated, {total} bytes total]");
    }
    s
}

/// Run a job's `.sh` script (or its inline command if the script is missing)
/// under `$SHELL -l`, so the user's shell profile is loaded. The job runs in its
/// own process group, which is killed as a whole on timeout.
pub async fn execute(job: &Job) -> Result<JobOutput> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "sh".into());
    let mut cmd = Command::new(shell);
    let script = config::script_path(&job.id);
    if script.exists() {
        cmd.arg("-l").arg(&script);
    } else {
        cmd.args(["-l", "-c", &job.command]);
    }
    if let Some(dir) = &job.working_dir {
        cmd.current_dir(dir);
    }
    if let Some(env) = &job.env {
        cmd.envs(env);
    }
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);

    let child = cmd.spawn().context("failed to start job")?;
    let pgid = child.id().and_then(|p| i32::try_from(p).ok());
    let mut wait = std::pin::pin!(child.wait_with_output());
    let output = match job.timeout.as_deref().and_then(config::parse_duration) {
        None => wait.await?,
        Some(limit) => {
            let Ok(output) = tokio::time::timeout(limit, &mut wait).await else {
                if let Some(pgid) = pgid {
                    let _ = nix::sys::signal::killpg(
                        nix::unistd::Pid::from_raw(pgid),
                        nix::sys::signal::Signal::SIGKILL,
                    );
                }
                let _ = wait.await;
                bail!("timed out after {limit:?}");
            };
            output?
        }
    };
    Ok(JobOutput {
        exit_code: output.status.code(),
        stdout: truncate_output(&output.stdout),
        stderr: truncate_output(&output.stderr),
        success: output.status.success(),
    })
}

/// Execute `job`, recording the run's start and result. The record is always
/// written; the error (spawn failure or timeout) is also returned to the caller.
pub async fn run_and_record(store: &Mutex<Store>, job: &Job) -> (RunRecord, Option<anyhow::Error>) {
    let mut run = RunRecord {
        id: uuid::Uuid::new_v4().to_string(),
        job_id: job.id.clone(),
        job_name: job.label().to_string(),
        started_at: Utc::now(),
        finished_at: None,
        exit_code: None,
        stdout: String::new(),
        stderr: String::new(),
        status: RunStatus::Running,
    };
    if let Err(e) = lock(store).insert_run(&run) {
        error!("failed to record run start: {e}");
    }
    let result = execute(job).await;
    run.finished_at = Some(Utc::now());
    let err = match result {
        Ok(out) => {
            run.status = if out.success {
                RunStatus::Success
            } else {
                RunStatus::Failed
            };
            run.exit_code = out.exit_code;
            run.stdout = out.stdout;
            run.stderr = out.stderr;
            None
        }
        Err(e) => {
            run.status = RunStatus::Failed;
            run.stderr = e.to_string();
            Some(e)
        }
    };
    if let Err(e) = lock(store).update_run(&run) {
        error!("failed to record run result: {e}");
    }
    (run, err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_is_truncated_on_a_char_boundary() {
        assert_eq!(truncate_output(b"hello"), "hello");
        let exact = "z".repeat(MAX_OUTPUT_BYTES);
        assert_eq!(truncate_output(exact.as_bytes()), exact);

        // A 3-byte char straddling the limit must not panic or be split.
        let mut s = "a".repeat(MAX_OUTPUT_BYTES - 1);
        s.push('€');
        s.push_str("tail");
        let out = truncate_output(s.as_bytes());
        assert!(out.starts_with(&"a".repeat(MAX_OUTPUT_BYTES - 1)));
        assert!(out.ends_with(&format!("[truncated, {} bytes total]", s.len())));
    }
}
