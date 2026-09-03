//! Push notifications. Supports ntfy-style topic URLs and generic webhooks.

use anyhow::{Context, Result};
use std::time::Duration;

use crate::config::NotifyKind;

/// Send a notification with `title` and `body` to the configured URL.
///
/// ntfy URLs POST the body directly with a `Title` header; webhooks POST a small
/// JSON payload. `kind` selects the format, or auto-detects from the URL.
pub async fn notify(url: &str, kind: NotifyKind, title: &str, body: &str) -> Result<()> {
    let client = reqwest::Client::builder()
        .user_agent("dockersmith")
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .context("building HTTP client")?;

    let kind = match kind {
        NotifyKind::Auto => infer_kind(url),
        explicit => explicit,
    };
    let req = match kind {
        NotifyKind::Ntfy => client
            .post(url)
            .header("Title", title)
            .header("Tags", "whale")
            .body(body.to_string()),
        NotifyKind::Discord => client.post(url).json(&serde_json::json!({
            "content": format!("**{title}**\n{body}"),
        })),
        NotifyKind::Slack => client.post(url).json(&serde_json::json!({
            "text": format!("{title}\n{body}"),
        })),
        NotifyKind::Gotify => client.post(url).json(&serde_json::json!({
            "title": title,
            "message": body,
            "priority": 5,
        })),
        NotifyKind::Telegram => {
            let mut endpoint = reqwest::Url::parse(url).context("invalid Telegram URL")?;
            let chat_id = endpoint
                .query_pairs()
                .find(|(key, _)| key == "chat_id")
                .map(|(_, value)| value.into_owned())
                .context("Telegram URL requires a chat_id query parameter")?;
            endpoint.set_query(None);
            client.post(endpoint).json(&serde_json::json!({
                "chat_id": chat_id,
                "text": format!("{title}\n{body}"),
            }))
        }
        NotifyKind::Webhook | NotifyKind::Auto => client.post(url).json(&serde_json::json!({
            "title": title,
            "message": body,
        })),
    };

    let resp = req.send().await.context("sending notification")?;
    if !resp.status().is_success() {
        anyhow::bail!("notification endpoint returned {}", resp.status());
    }
    Ok(())
}

fn infer_kind(url: &str) -> NotifyKind {
    let host = reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_default();
    if host == "ntfy.sh" || host.starts_with("ntfy.") {
        NotifyKind::Ntfy
    } else if host == "discord.com" || host == "discordapp.com" {
        NotifyKind::Discord
    } else if host.ends_with("slack.com") {
        NotifyKind::Slack
    } else if host.starts_with("gotify.") {
        NotifyKind::Gotify
    } else if host == "api.telegram.org" {
        NotifyKind::Telegram
    } else {
        NotifyKind::Webhook
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_detection_uses_hostname_not_path() {
        assert_eq!(infer_kind("https://ntfy.sh/topic"), NotifyKind::Ntfy);
        assert_eq!(
            infer_kind("https://discord.com/api/webhooks/1/x"),
            NotifyKind::Discord
        );
        assert_eq!(
            infer_kind("https://hooks.slack.com/services/x"),
            NotifyKind::Slack
        );
        assert_eq!(
            infer_kind("https://api.telegram.org/botTOKEN/sendMessage?chat_id=1"),
            NotifyKind::Telegram
        );
        assert_eq!(
            infer_kind("https://example.com/hooks/ntfy"),
            NotifyKind::Webhook
        );
    }
}
