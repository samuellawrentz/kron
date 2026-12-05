//! Read-only views: `list`, `status`, `history`, `logs`.

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local, Utc};

use super::truncate_display;
use crate::config;
use crate::store::{RunRecord, Store};

fn open_store() -> Result<Store> {
    Store::open(&config::db_path()).context("failed to open database")
}

fn fmt_exit(code: Option<i32>) -> String {
    code.map_or_else(|| "-".to_string(), |c| c.to_string())
}

fn fmt_time(t: DateTime<Utc>) -> String {
    t.with_timezone(&Local)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

fn fmt_duration(run: &RunRecord) -> String {
    match run.finished_at.map(|f| (f - run.started_at).num_seconds()) {
        None => "running".into(),
        Some(0) => "<1s".into(),
        Some(s) => format!("{s}s"),
    }
}

/// Resolve a query to (job id, display name). Falls back to the raw query so
/// history of removed jobs (e.g. finished `--once` jobs) stays reachable.
fn resolve(query: &str) -> Result<(String, String)> {
    Ok(match config::find_job(query)? {
        Some(job) => (job.id.clone(), job.label().to_string()),
        None => (query.to_string(), query.to_string()),
    })
}

pub fn list() -> Result<()> {
    let jobs = config::load_all_jobs()?;
    if jobs.is_empty() {
        println!("No jobs configured. Use 'kron add' to create one.");
        return Ok(());
    }
    let counts = open_store()?.run_counts().unwrap_or_else(|e| {
        eprintln!("warning: could not read run counts: {e}");
        std::collections::HashMap::default()
    });
    println!(
        "{:<10} {:<20} {:<8} {:<8} {:<25} COMMAND",
        "ID", "NAME", "ENABLED", "RUNS", "SCHEDULE"
    );
    println!("{}", "-".repeat(95));
    for job in &jobs {
        let (ok, total) = counts.get(&job.id).copied().unwrap_or_default();
        let enabled = match (job.once, job.enabled) {
            (true, _) => "once",
            (false, true) => "yes",
            (false, false) => "no",
        };
        println!(
            "{:<10} {:<20} {enabled:<8} {:<8} {:<25} {}",
            job.id,
            job.name.as_deref().unwrap_or("-"),
            format!("{ok}/{total}"),
            job.schedule,
            job.command,
        );
    }
    Ok(())
}

pub fn status() -> Result<()> {
    let jobs = config::load_all_jobs()?;
    if jobs.is_empty() {
        println!("No jobs configured.");
        return Ok(());
    }
    let mut last_runs = open_store()?.last_run_per_job().unwrap_or_default();
    println!(
        "{:<10} {:<20} {:<10} {:<12} {:<20}",
        "ID", "NAME", "STATUS", "EXIT CODE", "LAST RUN"
    );
    println!("{}", "-".repeat(75));
    let row = |id: &str, name: &str, run: &RunRecord| {
        println!(
            "{id:<10} {name:<20} {:<10} {:<12} {} ({})",
            run.status.as_str(),
            fmt_exit(run.exit_code),
            fmt_time(run.started_at),
            fmt_duration(run),
        );
    };
    for job in &jobs {
        let name = job.name.as_deref().unwrap_or("-");
        match last_runs.remove(&job.id) {
            Some(run) => row(&job.id, name, &run),
            None => println!(
                "{:<10} {name:<20} {:<10} {:<12} no runs yet",
                job.id, "never", "-"
            ),
        }
    }
    // Whatever is left belongs to removed jobs (e.g. finished --once jobs).
    for (id, run) in &last_runs {
        row(id, run.display_name(), run);
    }
    Ok(())
}

pub fn history(query: Option<&str>, count: usize) -> Result<()> {
    let store = open_store()?;
    let Some(query) = query else {
        let runs = store.runs(None, count, false)?;
        if runs.is_empty() {
            println!("No runs recorded yet.");
            return Ok(());
        }
        println!("Run history (all jobs, most recent first):\n");
        println!(
            "{:<4} {:<20} {:<10} {:<12} {:<10} STARTED",
            "#", "JOB", "STATUS", "EXIT CODE", "DURATION"
        );
        println!("{}", "-".repeat(85));
        for (i, run) in runs.iter().enumerate() {
            println!(
                "{:<4} {:<20} {:<10} {:<12} {:<10} {}",
                i + 1,
                truncate_display(run.display_name(), 20),
                run.status.as_str(),
                fmt_exit(run.exit_code),
                fmt_duration(run),
                fmt_time(run.started_at),
            );
        }
        return Ok(());
    };

    let (job_id, display) = resolve(query)?;
    let runs = store.runs(Some(&job_id), count, false)?;
    if runs.is_empty() {
        println!("No runs recorded for '{display}'.");
        return Ok(());
    }
    println!("Run history for '{display}' (most recent first):\n");
    println!(
        "{:<4} {:<10} {:<12} {:<10} STARTED",
        "#", "STATUS", "EXIT CODE", "DURATION"
    );
    println!("{}", "-".repeat(65));
    for (i, run) in runs.iter().enumerate() {
        println!(
            "{:<4} {:<10} {:<12} {:<10} {}",
            i + 1,
            run.status.as_str(),
            fmt_exit(run.exit_code),
            fmt_duration(run),
            fmt_time(run.started_at),
        );
    }
    Ok(())
}

pub fn logs(query: Option<&str>, n: usize) -> Result<()> {
    if n == 0 {
        bail!("run number must be >= 1");
    }
    let store = open_store()?;
    let run = match query {
        None => store
            .runs(None, n, true)?
            .into_iter()
            .nth(n - 1)
            .context("no runs recorded yet")?,
        Some(query) => {
            let (job_id, display) = resolve(query)?;
            let runs = store.runs(Some(&job_id), n, true)?;
            if runs.is_empty() {
                bail!("no runs recorded for '{display}'");
            }
            runs.into_iter()
                .nth(n - 1)
                .with_context(|| format!("run #{n} not found for '{display}'"))?
        }
    };

    println!(
        "=== Job: {} | Run #{n} | {} ===",
        run.display_name(),
        fmt_time(run.started_at)
    );
    println!(
        "Status: {} | Exit code: {}",
        run.status.as_str(),
        fmt_exit(run.exit_code)
    );
    if let Some(finished) = run.finished_at {
        println!("Duration: {}s", (finished - run.started_at).num_seconds());
    }
    println!();
    for (label, text) in [("stdout", &run.stdout), ("stderr", &run.stderr)] {
        if !text.is_empty() {
            println!("--- {label} ---");
            print!("{text}");
            if !text.ends_with('\n') {
                println!();
            }
        }
    }
    if run.stdout.is_empty() && run.stderr.is_empty() {
        println!("(no output)");
    }
    Ok(())
}
