//! kron — cron, but it actually tells you what happened.

use anyhow::Result;
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

mod commands;
mod config;
mod crontab;
mod notify;
mod runner;
mod scheduler;
mod store;

use commands::{alert, daemon, import, jobs, view};

#[derive(Parser)]
#[command(
    name = "kron",
    version,
    about = "Cron, but it actually tells you what happened"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,

    /// Increase verbosity (-v, -vv, -vvv)
    #[arg(short, long, action = clap::ArgAction::Count, global = true)]
    verbose: u8,
}

#[derive(Subcommand)]
enum Command {
    /// Manage alert providers
    #[command(subcommand)]
    Alert(alert::AlertCommand),
    /// Add a new scheduled job
    Add(jobs::AddArgs),
    /// List all jobs
    List,
    /// Show job status summary
    Status,
    /// Show run history for a job
    History {
        /// Job ID or name (shows all jobs if omitted)
        job: Option<String>,
        /// Number of runs to show
        #[arg(short = 'n', long, default_value = "10")]
        count: usize,
    },
    /// Show logs from a job run
    Logs {
        /// Job ID or name (defaults to most recent run across all jobs)
        job: Option<String>,
        /// Run number (1 = most recent)
        #[arg(long, default_value = "1")]
        run: usize,
    },
    /// Force-run a job immediately
    Run {
        /// Job ID or name
        job: String,
    },
    /// Edit a job in-place (preserves ID and history)
    Edit(jobs::EditArgs),
    /// Remove a job
    Remove {
        /// Job ID or name
        job: String,
    },
    /// Import jobs from system crontab
    Import {
        /// Import all entries without prompting for selection
        #[arg(long)]
        all: bool,
    },
    /// Manage the scheduler daemon
    #[command(subcommand)]
    Daemon(daemon::DaemonCommand),
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(match cli.verbose {
            0 => "warn",
            1 => "info",
            2 => "debug",
            _ => "trace",
        })
    });
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .init();

    match cli.command {
        Command::Alert(cmd) => alert::execute(cmd).await,
        Command::Add(args) => jobs::add(args),
        Command::List => view::list(),
        Command::Status => view::status(),
        Command::History { job, count } => view::history(job.as_deref(), count),
        Command::Logs { job, run } => view::logs(job.as_deref(), run),
        Command::Run { job } => jobs::run(&job).await,
        Command::Edit(args) => jobs::edit(args),
        Command::Remove { job } => jobs::remove(&job),
        Command::Import { all } => import::execute(all),
        Command::Daemon(cmd) => daemon::execute(cmd).await,
    }
}
