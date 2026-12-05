//! The daemon loop: sleep until the next job is due, fire it, and do housekeeping.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{DateTime, Local, Timelike, Utc};
use croner::Cron;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::Notify;
use tracing::{Instrument, info, info_span, warn};

use crate::config::{self, Job};
use crate::notify;
use crate::runner::{self, lock};
use crate::store::{RunStatus, Store};

/// Upper bound on any sleep, and the interval for config reload, pruning and
/// dead-man checks (so hand-edited TOML is picked up within a minute).
const TICK: Duration = Duration::from_mins(1);
const ALERT_STDERR_MAX: usize = 500;

struct CachedJob {
    job: Job,
    cron: Cron,
}

#[derive(Clone)]
struct Shared {
    store: Arc<Mutex<Store>>,
    running: Arc<Mutex<HashSet<String>>>,
    silence_alerted: Arc<Mutex<HashSet<String>>>,
    reload: Arc<Notify>,
}

/// Run until SIGINT/SIGTERM. SIGHUP reloads job configs immediately.
pub async fn run(store: Store) -> Result<()> {
    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sighup = signal(SignalKind::hangup())?;
    let shared = Shared {
        store: Arc::new(Mutex::new(store)),
        running: Arc::default(),
        silence_alerted: Arc::default(),
        reload: Arc::default(),
    };
    let mut jobs = load_jobs();
    info!(jobs = jobs.len(), "scheduler started");

    // systemd (Type=notify, WatchdogSec=30): signal readiness, then ping every 15s.
    sd_notify("READY=1");
    let mut watchdog = tokio::time::interval(Duration::from_secs(15));
    let mut last_tick = Instant::now();
    // Jobs fire on the first wake-up in each new minute, whatever woke us. (Firing
    // only on the sleep timer would skip a minute whenever another branch won the
    // race just after the boundary.)
    let mut fired_minute = current_minute();

    loop {
        let sleep = next_sleep(&jobs, &Local::now());
        let stop = tokio::select! {
            _ = tokio::signal::ctrl_c() => true,
            _ = sigterm.recv() => true,
            _ = sighup.recv() => { jobs = load_jobs(); false }
            () = shared.reload.notified() => { jobs = load_jobs(); false }
            _ = watchdog.tick() => { sd_notify("WATCHDOG=1"); false }
            () = tokio::time::sleep(sleep) => false,
        };
        if stop {
            break;
        }
        let minute = current_minute();
        if minute > fired_minute {
            fired_minute = minute;
            shared.fire_due(&jobs, &minute);
        }
        if last_tick.elapsed() >= TICK {
            last_tick = Instant::now();
            jobs = load_jobs();
            shared.prune();
            shared.check_silence(&jobs);
        }
    }
    info!("scheduler shutting down");
    Ok(())
}

/// The start of the current minute (croner only matches at second 0).
fn current_minute() -> DateTime<Local> {
    let now = Local::now();
    now.with_second(0)
        .and_then(|t| t.with_nanosecond(0))
        .unwrap_or(now)
}

impl Shared {
    /// Fire every enabled job whose schedule matches `minute` and that isn't
    /// still running from its previous trigger.
    fn fire_due(&self, jobs: &[CachedJob], minute: &DateTime<Local>) {
        for cached in jobs.iter().filter(|c| c.job.enabled) {
            if !cached.cron.is_time_matching(minute).unwrap_or(false) {
                continue;
            }
            if !lock(&self.running).insert(cached.job.id.clone()) {
                info!(job = %cached.job.label(), "job already running, skipping");
                continue;
            }
            let this = self.clone();
            let job = cached.job.clone();
            let span = info_span!("job_run", job = %job.label());
            tokio::spawn(async move { this.run_job(job).await }.instrument(span));
        }
    }

    async fn run_job(self, job: Job) {
        info!("triggering job");
        let (run, err) = runner::run_and_record(&self.store, &job).await;
        if let Some(e) = err {
            warn!("job execution failed: {e}");
        }
        lock(&self.running).remove(&job.id);
        if run.status == RunStatus::Success {
            lock(&self.silence_alerted).remove(&job.id);
        }
        if job.once {
            info!("one-time job completed, removing it");
            if let Err(e) = config::delete_job_file(&job.id) {
                warn!("failed to remove one-time job: {e}");
            }
            self.reload.notify_one();
        }
        let Some(alert) = &job.alert else { return };
        let (wanted, verb) = match run.status {
            RunStatus::Failed => (alert.on_failure, "failed"),
            RunStatus::Success => (alert.on_success, "succeeded"),
            RunStatus::Running => (false, ""),
        };
        if wanted {
            let stderr = &run.stderr[..run.stderr.floor_char_boundary(ALERT_STDERR_MAX)];
            let exit = run.exit_code.map_or("unknown".into(), |c| c.to_string());
            notify::alert_all(
                &format!("kron job {verb}: {}", job.label()),
                &format!(
                    "Command: {}\nExit code: {exit}\nStderr: {stderr}",
                    job.command
                ),
            );
        }
    }

    /// Dead-man switch: alert once for each job with `on_silence` that hasn't
    /// run within that window. Re-armed when the job next succeeds.
    fn check_silence(&self, jobs: &[CachedJob]) {
        for CachedJob { job, .. } in jobs {
            let Some(limit) = job.alert.as_ref().and_then(|a| a.on_silence.as_deref()) else {
                continue;
            };
            let Some(window) = config::parse_duration(limit) else {
                continue;
            };
            if lock(&self.silence_alerted).contains(&job.id) {
                continue;
            }
            let last = lock(&self.store).runs(Some(&job.id), 1, false);
            let label = job.label();
            let body = match last.map(|r| r.into_iter().next()) {
                Err(e) => {
                    warn!(job = %label, "silence check failed: {e}");
                    continue;
                }
                Ok(None) => format!("Job '{label}' has never run and on_silence is set."),
                Ok(Some(run)) => {
                    let elapsed = Utc::now() - run.started_at;
                    if elapsed.to_std().unwrap_or_default() <= window {
                        continue;
                    }
                    let hours = elapsed.num_hours();
                    format!("Job '{label}' has not run in {hours}h (threshold: {limit}).")
                }
            };
            lock(&self.silence_alerted).insert(job.id.clone());
            info!(job = %label, "firing silence alert");
            notify::alert_all(&format!("kron job silent: {label}"), &body);
        }
    }

    fn prune(&self) {
        let retention = match config::load_retention() {
            Ok(r) => r,
            Err(e) => return warn!("failed to load config: {e}"),
        };
        match lock(&self.store).prune_runs(retention.max_runs_per_job, retention.max_age_days) {
            Ok(0) => {}
            Ok(n) => info!(deleted = n, "pruned old run records"),
            Err(e) => warn!("failed to prune runs: {e}"),
        }
    }
}

fn load_jobs() -> Vec<CachedJob> {
    let jobs = config::load_all_jobs().unwrap_or_else(|e| {
        warn!("failed to load job configs: {e}");
        Vec::new()
    });
    let cached: Vec<_> = jobs
        .into_iter()
        .filter_map(|job| match Cron::new(&job.schedule).parse() {
            Ok(cron) => Some(CachedJob { job, cron }),
            Err(e) => {
                warn!(job = %job.label(), "invalid schedule, skipping: {e}");
                None
            }
        })
        .collect();
    info!(jobs = cached.len(), "loaded job configs");
    cached
}

/// Time until the next enabled job is due (plus 1s so we land inside its minute),
/// clamped to `[1s, TICK]`.
fn next_sleep(jobs: &[CachedJob], now: &DateTime<Local>) -> Duration {
    let earliest = jobs
        .iter()
        .filter(|c| c.job.enabled)
        .filter_map(|c| c.cron.find_next_occurrence(now, false).ok())
        .map(|next| (next - *now).to_std().unwrap_or(Duration::ZERO))
        .min()
        .unwrap_or(TICK);
    if earliest >= TICK {
        TICK
    } else {
        (earliest + Duration::from_secs(1)).max(Duration::from_secs(1))
    }
}

/// `sd_notify` protocol: a datagram to `$NOTIFY_SOCKET`. No-op outside systemd.
fn sd_notify(state: &str) {
    if let Ok(path) = std::env::var("NOTIFY_SOCKET") {
        let _ = std::os::unix::net::UnixDatagram::unbound()
            .and_then(|sock| sock.send_to(state.as_bytes(), &path));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use chrono::{NaiveDate, TimeZone};

    use super::*;

    fn cached(schedule: &str, enabled: bool) -> CachedJob {
        let job: Job = toml::from_str(&format!(
            "id = \"t\"\ncommand = \"x\"\nschedule = \"{schedule}\"\nenabled = {enabled}\n"
        ))
        .unwrap();
        CachedJob {
            job,
            cron: Cron::new(schedule).parse().unwrap(),
        }
    }

    fn at(h: u32, m: u32, s: u32) -> DateTime<Local> {
        let date = NaiveDate::from_ymd_opt(2026, 3, 23).unwrap(); // a Monday
        Local
            .from_local_datetime(&date.and_hms_opt(h, m, s).unwrap())
            .unwrap()
    }

    #[test]
    fn sleeps_until_next_job_capped_at_tick() {
        assert_eq!(next_sleep(&[], &at(8, 0, 0)), TICK);
        assert_eq!(next_sleep(&[cached("0 0 1 1 *", true)], &at(8, 0, 0)), TICK);
        assert_eq!(
            next_sleep(&[cached("* * * * *", false)], &at(8, 0, 0)),
            TICK
        );
        // 20s until 08:01:00, plus the 1s landing buffer.
        assert_eq!(
            next_sleep(
                &[cached("0 0 1 1 *", true), cached("* * * * *", true)],
                &at(8, 0, 40)
            ),
            Duration::from_secs(21)
        );
    }

    #[test]
    fn croner_only_matches_at_second_zero() {
        // Documents why fire_due truncates to the start of the minute.
        let cron = Cron::new("30 8 * * 1-5").parse().unwrap();
        assert!(cron.is_time_matching(&at(8, 30, 0)).unwrap());
        assert!(!cron.is_time_matching(&at(8, 30, 15)).unwrap());
    }
}
