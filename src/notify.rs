//! Alert delivery to Telegram, Slack and generic webhooks.

use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde_json::json;
use tracing::warn;

use crate::config::{self, AlertProvider};

pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_default()
}

/// Fire-and-forget: deliver to every configured provider in the background.
pub fn alert_all(subject: &str, body: &str) {
    let providers = match config::load_alerts() {
        Ok(cfg) => cfg.provider,
        Err(e) => return warn!("failed to load alert config: {e}"),
    };
    let client = client();
    for provider in providers {
        let (client, subject, body) = (client.clone(), subject.to_string(), body.to_string());
        tokio::spawn(async move {
            if let Err(e) = send(&client, &provider, &subject, &body).await {
                warn!(provider = provider.kind(), "failed to send alert: {e}");
            }
        });
    }
}

/// Send one alert, retrying up to 3 times with 1s then 2s backoff.
pub async fn send(
    client: &reqwest::Client,
    provider: &AlertProvider,
    subject: &str,
    body: &str,
) -> Result<()> {
    let mut attempt = 1;
    loop {
        match send_once(client, provider, subject, body).await {
            Err(e) if attempt < 3 => {
                warn!(
                    provider = provider.kind(),
                    attempt, "alert failed, retrying: {e}"
                );
                tokio::time::sleep(Duration::from_secs(1 << (attempt - 1))).await;
                attempt += 1;
            }
            result => return result,
        }
    }
}

async fn send_once(
    client: &reqwest::Client,
    provider: &AlertProvider,
    subject: &str,
    body: &str,
) -> Result<()> {
    let (url, payload) = match provider {
        // Plain text: job output routinely contains unbalanced Markdown.
        AlertProvider::Telegram { token, chat_id } => (
            format!("https://api.telegram.org/bot{token}/sendMessage"),
            json!({ "chat_id": chat_id, "text": format!("{subject}\n{body}") }),
        ),
        AlertProvider::Slack { webhook_url } => (
            webhook_url.clone(),
            json!({ "text": format!("*{}*\n{}", escape_slack(subject), escape_slack(body)) }),
        ),
        AlertProvider::Webhook { url } => (
            url.clone(),
            json!({ "subject": subject, "body": body, "timestamp": chrono::Utc::now().to_rfc3339() }),
        ),
    };
    // Strip the URL from errors: for Telegram it contains the bot token.
    let resp = client
        .post(url)
        .json(&payload)
        .send()
        .await
        .map_err(|e| anyhow!(e.without_url()))?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        bail!("{} returned {status}: {text}", provider.kind());
    }
    Ok(())
}

/// Slack treats `&`, `<`, `>` specially; job output is untrusted.
fn escape_slack(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    #[test]
    fn slack_escaping() {
        assert_eq!(super::escape_slack("a<b>&c"), "a&lt;b&gt;&amp;c");
    }
}
