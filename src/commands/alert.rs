//! `alert`: manage notification providers.

use anyhow::{Result, bail};
use clap::Subcommand;

use crate::config::{self, AlertProvider};
use crate::notify;

#[derive(Subcommand)]
pub enum AlertCommand {
    /// Add a Telegram alert provider
    AddTelegram {
        /// Bot token
        #[arg(long)]
        token: String,
        /// Chat ID
        #[arg(long)]
        chat_id: String,
    },
    /// Add a Slack alert provider
    AddSlack {
        /// Webhook URL
        #[arg(long)]
        webhook_url: String,
    },
    /// Add a webhook alert provider
    AddWebhook {
        /// Webhook URL
        #[arg(long)]
        url: String,
    },
    /// List configured alert providers
    List,
    /// Send a test notification to all providers
    Test,
    /// Remove an alert provider by index
    Remove {
        /// Provider index (from 'kron alert list')
        index: usize,
    },
}

pub async fn execute(cmd: AlertCommand) -> Result<()> {
    let mut cfg = config::load_alerts()?;
    let added = match cmd {
        AlertCommand::AddTelegram { token, chat_id } => AlertProvider::Telegram { token, chat_id },
        AlertCommand::AddSlack { webhook_url } => AlertProvider::Slack { webhook_url },
        AlertCommand::AddWebhook { url } => AlertProvider::Webhook { url },
        AlertCommand::Remove { index } => {
            if index == 0 || index > cfg.provider.len() {
                bail!("invalid provider index {index}. Use 'kron alert list' to see providers.");
            }
            let removed = cfg.provider.remove(index - 1);
            config::save_alerts(&cfg)?;
            println!("Removed {} alert provider", removed.kind());
            return Ok(());
        }
        _ if cfg.provider.is_empty() => {
            println!(
                "No alert providers configured. Use 'kron alert add-telegram', 'add-slack' or 'add-webhook'."
            );
            return Ok(());
        }
        AlertCommand::List => {
            println!("Configured alert providers:\n");
            for (i, provider) in cfg.provider.iter().enumerate() {
                let detail = match provider {
                    // Never print the bot token; truncate webhook secrets.
                    AlertProvider::Telegram { chat_id, .. } => format!("chat_id: {chat_id}"),
                    AlertProvider::Slack { webhook_url } if webhook_url.chars().count() > 30 => {
                        format!(
                            "webhook: {}...",
                            webhook_url.chars().take(30).collect::<String>()
                        )
                    }
                    AlertProvider::Slack { webhook_url } => format!("webhook: {webhook_url}"),
                    AlertProvider::Webhook { url } => url.clone(),
                };
                println!("  {}. {} ({detail})", i + 1, provider.kind());
            }
            return Ok(());
        }
        AlertCommand::Test => {
            println!(
                "Sending test notification to {} provider(s)...",
                cfg.provider.len()
            );
            let client = notify::client();
            for provider in &cfg.provider {
                let result = notify::send(
                    &client,
                    provider,
                    "kron test alert",
                    "This is a test notification from kron.",
                )
                .await;
                match result {
                    Ok(()) => println!("  {}: sent successfully", provider.kind()),
                    Err(e) => println!("  {}: failed: {e}", provider.kind()),
                }
            }
            return Ok(());
        }
    };
    let kind = added.kind();
    cfg.provider.push(added);
    config::save_alerts(&cfg)?;
    println!("Added {kind} alert provider");
    Ok(())
}
