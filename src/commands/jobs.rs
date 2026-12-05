//! `add`, `edit`, `remove`, `run`.

use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use clap::Args;
use croner::Cron;

use super::notify_daemon;
use crate::config::{self, Job, generate_short_id, parse_duration, validate_job_name};
use crate::runner;
use crate::store::{RunStatus, Store};

#[derive(Args)]
pub struct AddArgs {
    /// Schedule (cron expression or human-readable like "every day at 2am")
    schedule: String,
    /// Command to execute
    #[arg(trailing_var_arg = true, required = true)]
    command: Vec<String>,
    /// Optional human-friendly job name
    #[arg(short, long)]
    name: Option<String>,
    /// Working directory
    #[arg(short, long)]
    working_dir: Option<String>,
    /// Capture current environment variables
    #[arg(long)]
    capture_env: bool,
    /// Run this job only once, then auto-remove it
    #[arg(long)]
    once: bool,
}

#[derive(Args)]
#[allow(clippy::struct_excessive_bools)] // one per CLI flag
pub struct EditArgs {
    /// Job name or ID prefix
    job: String,
    /// New cron schedule
    #[arg(long)]
    schedule: Option<String>,
    /// New command
    #[arg(long)]
    command: Option<String>,
    /// New job name
    #[arg(long)]
    name: Option<String>,
    /// New timeout (e.g., "5m", "1h", or "none" to clear)
    #[arg(long)]
    timeout: Option<String>,
    /// New working directory
    #[arg(long)]
    working_dir: Option<String>,
    /// Enable the job
    #[arg(long, conflicts_with = "disable")]
    enable: bool,
    /// Disable the job
    #[arg(long, conflicts_with = "enable")]
    disable: bool,
    /// Mark as a one-time job (auto-removes after running)
    #[arg(long, conflicts_with = "no_once")]
    once: bool,
    /// Remove the one-time flag
    #[arg(long, conflicts_with = "once")]
    no_once: bool,
}

/// POSIX single-quote an argument unless it is plainly safe.
fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_alphanumeric() || "-_=/.:,@+%".contains(c))
    {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

/// Accept a cron expression or English ("every day at 2am"). Returns the cron
/// expression and, if converted, the original English.
pub fn resolve_schedule(schedule: &str) -> Result<(String, Option<String>)> {
    let Err(cron_err) = Cron::new(schedule).parse() else {
        return Ok((schedule.to_owned(), None));
    };
    // A malformed cron expression must not reach the English parser, which
    // happily turns e.g. "60 2 * * *" into "every minute".
    let tokens: Vec<&str> = schedule.split_whitespace().collect();
    if matches!(tokens.len(), 5 | 6)
        && tokens
            .iter()
            .all(|t| t.chars().all(|c| c.is_ascii_digit() || "*,-/?".contains(c)))
    {
        bail!("invalid schedule '{schedule}': {cron_err}");
    }
    let converted = english_to_cron::str_cron_syntax(schedule).map_err(|_| {
        anyhow::anyhow!(
            "invalid schedule '{schedule}': not a valid cron expression ({cron_err}) and could not be parsed as human-readable input"
        )
    })?;
    // english-to-cron may emit Quartz format (seconds + 5 fields + year).
    let mut candidates = vec![converted.clone()];
    let fields: Vec<&str> = converted.split_whitespace().collect();
    if fields.len() == 7 {
        candidates.push(fields[1..6].join(" "));
    }
    candidates
        .into_iter()
        .find(|c| Cron::new(c).parse().is_ok())
        .map(|c| (c, Some(schedule.to_owned())))
        .with_context(|| format!("invalid schedule '{schedule}': english-to-cron produced '{converted}' which is not accepted by the scheduler"))
}

pub fn add(a: AddArgs) -> Result<()> {
    let (schedule, english) = resolve_schedule(&a.schedule)?;
    if let Some(name) = &a.name {
        validate_job_name(name)?;
    }
    // A single argument is already a shell command; several are quoted and joined.
    let command = match a.command.as_slice() {
        [single] => single.clone(),
        args => args
            .iter()
            .map(|a| shell_quote(a))
            .collect::<Vec<_>>()
            .join(" "),
    };
    // Always snapshot PATH so jobs find the same binaries as at creation time.
    let env = if a.capture_env {
        Some(std::env::vars().collect())
    } else {
        std::env::var("PATH")
            .ok()
            .map(|p| HashMap::from([("PATH".to_string(), p)]))
    };
    let job = Job {
        id: generate_short_id(),
        name: a.name,
        command,
        schedule,
        working_dir: a.working_dir,
        enabled: true,
        timeout: None,
        env,
        alert: None,
        once: a.once,
    };
    let path = config::save_job(&job).context("failed to save job config")?;

    println!("Added job {}", job.id);
    if let Some(name) = &job.name {
        println!("  Name: {name}");
    }
    println!("  Config: {}", path.display());
    match english {
        Some(english) => println!("  Schedule: {} (from \"{english}\")", job.schedule),
        None => println!("  Schedule: {}", job.schedule),
    }
    println!("  Command: {}", job.command);
    if job.once {
        println!("  Once: yes (will auto-remove after running)");
    }
    notify_daemon();
    Ok(())
}

pub fn edit(a: EditArgs) -> Result<()> {
    let enabled = (a.enable || a.disable).then_some(a.enable);
    let once = (a.once || a.no_once).then_some(a.once);
    if a.schedule.is_none()
        && a.command.is_none()
        && a.name.is_none()
        && a.timeout.is_none()
        && a.working_dir.is_none()
        && enabled.is_none()
        && once.is_none()
    {
        bail!(
            "nothing to edit — provide at least one flag (--schedule, --command, --name, --timeout, --working-dir, --enable, --disable, --once, --no-once)"
        );
    }
    let mut job = config::require_job(&a.job)?;
    let mut changes = Vec::new();
    let none = || "(none)".to_string();

    if let Some(schedule) = a.schedule {
        let (resolved, _) = resolve_schedule(&schedule)?;
        changes.push(format!("schedule: \"{}\" -> \"{resolved}\"", job.schedule));
        job.schedule = resolved;
    }
    if let Some(command) = a.command {
        changes.push(format!("command: \"{}\" -> \"{command}\"", job.command));
        job.command = command;
    }
    if let Some(name) = a.name {
        validate_job_name(&name)?;
        if let Some(other) = config::load_all_jobs()?
            .into_iter()
            .find(|j| j.name.as_deref() == Some(&name) && j.id != job.id)
        {
            bail!("a job named '{name}' already exists ({})", other.id);
        }
        let old = job.name.replace(name.clone()).unwrap_or_else(none);
        changes.push(format!("name: \"{old}\" -> \"{name}\""));
    }
    if let Some(timeout) = a.timeout {
        let new = match timeout.as_str() {
            "none" | "off" | "" => None,
            t if parse_duration(t).is_some() => Some(timeout),
            t => bail!("invalid timeout '{t}' — use e.g. \"30s\", \"5m\", \"1h\""),
        };
        let old = std::mem::replace(&mut job.timeout, new.clone());
        changes.push(format!(
            "timeout: \"{}\" -> \"{}\"",
            old.unwrap_or_else(none),
            new.unwrap_or_else(none)
        ));
    }
    if let Some(dir) = a.working_dir {
        let old = job.working_dir.replace(dir.clone()).unwrap_or_else(none);
        changes.push(format!("working_dir: \"{old}\" -> \"{dir}\""));
    }
    if let Some(enabled) = enabled
        && enabled != job.enabled
    {
        changes.push(format!("enabled: {} -> {enabled}", job.enabled));
        job.enabled = enabled;
    }
    if let Some(once) = once
        && once != job.once
    {
        changes.push(format!("once: {} -> {once}", job.once));
        job.once = once;
    }

    if changes.is_empty() {
        println!("No changes — job already has the requested values.");
        return Ok(());
    }
    config::save_job(&job).context("failed to save job config")?;
    println!("Updated job '{}' ({}):", job.label(), job.id);
    for change in &changes {
        println!("  {change}");
    }
    notify_daemon();
    Ok(())
}

pub fn remove(query: &str) -> Result<()> {
    let job = config::require_job(query)?;
    config::delete_job_file(&job.id)?;
    match &job.name {
        Some(name) => println!("Removed job '{}' ({name})", job.id),
        None => println!("Removed job '{}'", job.id),
    }
    notify_daemon();
    Ok(())
}

/// Run a job now and record it. Exits non-zero only if the job could not be
/// started or timed out; a job that ran and failed is reported, not an error.
pub async fn run(query: &str) -> Result<()> {
    let job = config::require_job(query)?;
    println!("Running '{}': {}", job.label(), job.command);
    let store = Mutex::new(Store::open(&config::db_path())?);
    let (run, err) = runner::run_and_record(&store, &job).await;
    if let Some(e) = err {
        return Err(e);
    }
    if run.status == RunStatus::Success {
        println!(
            "Completed successfully (exit code {})",
            run.exit_code.unwrap_or(0)
        );
    } else {
        let code = run.exit_code.map_or("unknown".into(), |c| c.to_string());
        println!("Failed (exit code {code})");
    }
    print!("{}", run.stdout);
    eprint!("{}", run.stderr);
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn cron_passes_through_unchanged() {
        for expr in ["0 2 * * *", "* * * * *", "0 9 * * 1-5"] {
            assert_eq!(resolve_schedule(expr).unwrap(), (expr.to_string(), None));
        }
    }

    #[test]
    fn english_converts_to_five_fields() {
        for (input, hour) in [
            ("every day at 2am", Some("2")),
            ("every hour", None),
            ("every minute", None),
        ] {
            let (expr, original) = resolve_schedule(input).unwrap();
            let fields: Vec<_> = expr.split_whitespace().collect();
            assert_eq!(fields.len(), 5, "{input} -> {expr}");
            if let Some(h) = hour {
                assert_eq!(fields[1], h);
            }
            assert_eq!(original.as_deref(), Some(input));
            assert!(Cron::new(&expr).parse().is_ok());
        }
    }

    #[test]
    fn invalid_schedules_are_rejected() {
        for bad in [
            "",
            "this is not valid",
            "99 99 99 99 99",
            "60 2 * * *",
            "0 25 * * *",
            "*/0 * * * *",
        ] {
            let err = resolve_schedule(bad).unwrap_err().to_string();
            assert!(err.contains("invalid schedule"), "{bad}: {err}");
        }
    }

    #[test]
    fn shell_quoting() {
        let q = |args: &[&str]| {
            args.iter()
                .map(|a| shell_quote(a))
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(q(&["echo", "hello"]), "echo hello");
        assert_eq!(
            q(&["/usr/bin/x.sh", "--flag=value", "a,b"]),
            "/usr/bin/x.sh --flag=value a,b"
        );
        assert_eq!(
            q(&["notify", "💧 Drink water!"]),
            "notify '💧 Drink water!'"
        );
        assert_eq!(q(&["echo", "it's"]), "echo 'it'\\''s'");
        assert_eq!(q(&["cmd", "", "arg"]), "cmd '' arg");
        assert_eq!(
            q(&["echo", "$HOME", "*.txt", "a|b"]),
            "echo '$HOME' '*.txt' 'a|b'"
        );
    }
}
