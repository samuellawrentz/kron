//! `daemon`: process lifecycle and service installation.
//!
//! A running daemon holds an exclusive lock on its PID file for its whole
//! lifetime. "Is it running?" is answered by probing that lock, never by trusting
//! the PID in the file (which may be stale and now belong to another process).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use fs2::FileExt;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;

use crate::config;
use crate::scheduler;
use crate::store::Store;

#[derive(Subcommand)]
pub enum DaemonCommand {
    /// Start the daemon
    Start {
        /// Run in foreground
        #[arg(short, long)]
        foreground: bool,
    },
    /// Stop the running daemon
    Stop,
    /// Restart the running daemon
    Restart,
    /// Install as a system service (survives restarts)
    Install,
    /// Uninstall the system service
    Uninstall,
    /// Show whether the daemon is running
    Status,
}

pub async fn execute(cmd: DaemonCommand) -> Result<()> {
    match cmd {
        DaemonCommand::Start { foreground: true } => run_foreground().await,
        DaemonCommand::Start { foreground: false } => start_background(),
        DaemonCommand::Stop => stop(),
        DaemonCommand::Restart => {
            if running_pid().is_some() {
                stop()?;
            } else {
                println!("No running daemon found, starting fresh.");
            }
            start_background()
        }
        DaemonCommand::Install => service::install(),
        DaemonCommand::Uninstall => service::uninstall(),
        DaemonCommand::Status => {
            match running_pid() {
                Some(pid) => println!("kron daemon is running (pid {pid})."),
                None => println!("kron daemon is not running."),
            }
            Ok(())
        }
    }
}

/// PID of the live daemon, if one holds the PID-file lock.
pub fn running_pid() -> Option<u32> {
    let path = config::pid_path();
    let file = File::open(&path).ok()?;
    if file.try_lock_shared().is_ok() {
        return None; // nobody holds the exclusive lock; the file is stale
    }
    std::fs::read_to_string(&path).ok()?.trim().parse().ok()
}

fn signal(pid: u32, sig: Signal) -> bool {
    i32::try_from(pid).is_ok_and(|p| kill(Pid::from_raw(p), sig).is_ok())
}

/// Ask a running daemon to reload job configs. Returns whether one was signalled.
pub fn signal_reload() -> bool {
    running_pid().is_some_and(|pid| signal(pid, Signal::SIGHUP))
}

fn stop() -> Result<()> {
    let pid = running_pid().context("no running daemon found — is the daemon running?")?;
    if !signal(pid, Signal::SIGTERM) {
        bail!("failed to stop daemon (pid {pid})");
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while running_pid().is_some() {
        if Instant::now() > deadline {
            bail!("daemon (pid {pid}) did not exit within 10s");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    println!("kron daemon stopped (pid {pid}).");
    Ok(())
}

fn start_background() -> Result<()> {
    if let Some(pid) = running_pid() {
        bail!("kron daemon is already running (pid {pid}). Stop it first with 'kron daemon stop'.");
    }
    let data_dir = config::data_dir();
    config::private_dir(&data_dir)?;
    let log_path = data_dir.join("daemon.log");
    let log = File::create(&log_path).context("failed to create daemon log file")?;
    let mut child = Command::new(std::env::current_exe()?)
        .args(["daemon", "start", "--foreground"])
        .stdout(log.try_clone()?)
        .stderr(log)
        .stdin(std::process::Stdio::null())
        .spawn()
        .context("failed to start daemon process")?;

    // Wait for the child to take the lock and write its own PID.
    let pid = child.id();
    let deadline = Instant::now() + Duration::from_secs(3);
    while std::fs::read_to_string(config::pid_path())
        .ok()
        .and_then(|s| s.trim().parse().ok())
        != Some(pid)
    {
        if let Some(status) = child.try_wait()? {
            bail!(
                "daemon failed to start ({status}); see {}",
                log_path.display()
            );
        }
        if Instant::now() > deadline {
            bail!("daemon did not start within 3s; see {}", log_path.display());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    println!("kron daemon started (pid {pid})");
    println!("  Logs: {}", log_path.display());
    println!("  Stop with: kron daemon stop");
    Ok(())
}

async fn run_foreground() -> Result<()> {
    let pid_path = config::pid_path();
    config::private_dir(&config::data_dir())?;
    let mut lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&pid_path)
        .with_context(|| format!("failed to open pid file {}", pid_path.display()))?;
    if lock.try_lock_exclusive().is_err() {
        let pid = std::fs::read_to_string(&pid_path).unwrap_or_default();
        bail!(
            "kron daemon is already running (pid {}). Stop it first with 'kron daemon stop'.",
            pid.trim()
        );
    }
    let pid = std::process::id();
    lock.set_len(0)?;
    writeln!(lock, "{pid}")?;
    lock.sync_all()?;

    let store = Store::open(&config::db_path()).context("failed to open database")?;
    println!("kron daemon started (pid {pid}). Press Ctrl+C to stop.");
    scheduler::run(store).await?;
    let _ = std::fs::remove_file(&pid_path);
    println!("kron daemon stopped.");
    Ok(())
}

fn run_checked(program: &str, args: &[&str]) -> Result<()> {
    let output = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("failed to run {program}"))?;
    if !output.status.success() {
        bail!(
            "{program} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

fn home() -> Result<std::path::PathBuf> {
    dirs::home_dir().context("failed to determine home directory")
}

#[cfg(target_os = "linux")]
mod service {
    use super::{Result, home, run_checked};

    fn unit_path() -> Result<std::path::PathBuf> {
        Ok(home()?.join(".config/systemd/user/kron.service"))
    }

    pub fn install() -> Result<()> {
        let exe = std::env::current_exe()?;
        let path = unit_path()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Type=notify + WatchdogSec: the daemon reports READY and pings every 15s.
        std::fs::write(
            &path,
            format!(
                "[Unit]\nDescription=kron - cron replacement with built-in observability\n\
                 After=network.target\nStartLimitIntervalSec=120\nStartLimitBurst=5\n\n\
                 [Service]\nType=notify\nExecStart={} daemon start --foreground\n\
                 Restart=always\nRestartSec=5\nWatchdogSec=30\n\n\
                 [Install]\nWantedBy=default.target\n",
                exe.display()
            ),
        )?;
        run_checked("systemctl", &["--user", "daemon-reload"])?;
        run_checked("systemctl", &["--user", "enable", "kron"])?;
        run_checked("systemctl", &["--user", "start", "kron"])?;
        println!("kron service installed and started.");
        println!("  Service file: {}", path.display());
        println!("  Check status: kron daemon status");
        Ok(())
    }

    pub fn uninstall() -> Result<()> {
        let _ = run_checked("systemctl", &["--user", "stop", "kron"]);
        let _ = run_checked("systemctl", &["--user", "disable", "kron"]);
        let _ = std::fs::remove_file(unit_path()?);
        run_checked("systemctl", &["--user", "daemon-reload"])?;
        println!("kron service uninstalled.");
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod service {
    use super::{Result, home, run_checked};

    const LABEL: &str = "com.kron.scheduler";

    fn plist_path() -> Result<std::path::PathBuf> {
        Ok(home()?.join(format!("Library/LaunchAgents/{LABEL}.plist")))
    }

    pub fn install() -> Result<()> {
        let exe = std::env::current_exe()?;
        let log = crate::config::data_dir().join("daemon.log");
        let path = plist_path()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(
            &path,
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe}</string>
        <string>daemon</string>
        <string>start</string>
        <string>--foreground</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>StandardOutPath</key>
    <string>{log}</string>
    <key>StandardErrorPath</key>
    <string>{log}</string>
</dict>
</plist>
"#,
                exe = exe.display(),
                log = log.display()
            ),
        )?;
        run_checked("launchctl", &["load", &path.display().to_string()])?;
        println!("kron service installed and started.");
        println!("  Plist file: {}", path.display());
        println!("  Check status: kron daemon status");
        Ok(())
    }

    pub fn uninstall() -> Result<()> {
        let path = plist_path()?;
        if path.exists() {
            let _ = run_checked("launchctl", &["unload", &path.display().to_string()]);
            std::fs::remove_file(&path)?;
        }
        println!("kron service uninstalled.");
        Ok(())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod service {
    use super::{Result, bail};

    pub fn install() -> Result<()> {
        bail!(
            "service installation is not supported on this platform. Run 'kron daemon start' manually."
        )
    }
    pub fn uninstall() -> Result<()> {
        install()
    }
}
