//! Push notifications. Supports ntfy-style topic URLs and generic webhooks.

use anyhow::{Context, Result};

use crate::config::NotifyKind;

/// Send a notification with `title` and `body` to the configured URL.
///
/// ntfy URLs POST the body directly with a `Title` header; webhooks POST a small
/// JSON payload. `kind` selects the format, or auto-detects from the URL.
pub async fn notify(url: &str, kind: NotifyKind, title: &str, body: &str) -> Result<()> {
    let client = reqwest::Client::builder()
        .user_agent("dockersmith")
        .build()
        .context("building HTTP client")?;

    let is_ntfy = match kind {
        NotifyKind::Ntfy => true,
        NotifyKind::Webhook => false,
        NotifyKind::Auto => url.contains("ntfy"),
    };
    let req = if is_ntfy {
        client
            .post(url)
            .header("Title", title)
            .header("Tags", "whale")
            .body(body.to_string())
    } else {
        client.post(url).json(&serde_json::json!({
            "title": title,
            "message": body,
        }))
    };

    let resp = req.send().await.context("sending notification")?;
    if !resp.status().is_success() {
        anyhow::bail!("notification endpoint returned {}", resp.status());
    }
    Ok(())
}
