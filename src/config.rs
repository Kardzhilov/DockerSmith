//! Persistent user configuration and state.
//!
//! Config lives at `~/.config/dockersmith/config.toml`.
//! Mutable runtime state (deferred updates, last-check times) lives at
//! `~/.config/dockersmith/state.json` so it survives restarts.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::docker::model::UpdateInfo;

/// Build the persisted key for an update verdict.
///
/// The version prefix keeps legacy reference-only entries readable but prevents
/// them from being mistaken for a verdict about a specific host and image id.
pub fn update_cache_key(host: &str, reference: &str, local_id: &str) -> String {
    format!("v2|{host}|{local_id}|{reference}")
}

pub fn update_cache_host(key: &str) -> Option<&str> {
    let mut parts = key.splitn(4, '|');
    (parts.next() == Some("v2")).then(|| parts.next()).flatten()
}

/// A remote (or extra local) Docker host.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostConfig {
    /// Friendly name shown in the UI.
    pub name: String,
    /// Connection endpoint, e.g. `unix:///var/run/docker.sock`,
    /// `ssh://user@host`, or `tcp://host:2376`.
    pub endpoint: String,
}

/// How to format an outgoing notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotifyKind {
    /// Infer from the URL (ntfy if it contains "ntfy", else a JSON webhook).
    #[default]
    Auto,
    /// ntfy topic: POST the body with a `Title` header.
    Ntfy,
    /// Generic JSON webhook: POST `{title, message}`.
    Webhook,
}

/// Notification settings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NotifyConfig {
    /// Optional ntfy topic URL (e.g. `https://ntfy.sh/my-topic`) or generic webhook.
    #[serde(default)]
    pub url: Option<String>,
    /// How to format the request. Defaults to auto-detection from the URL.
    #[serde(default)]
    pub kind: NotifyKind,
}

/// Scheduled background update checks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleConfig {
    /// Enable the periodic background check.
    #[serde(default)]
    pub enabled: bool,
    /// Interval between checks, in minutes.
    #[serde(default = "default_interval_minutes")]
    pub interval_minutes: u64,
}

fn default_interval_minutes() -> u64 {
    360
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_minutes: default_interval_minutes(),
        }
    }
}

/// The full user configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Active theme name (see [`crate::theme`]).
    #[serde(default = "default_theme")]
    pub theme: String,

    /// Remote/extra hosts.
    #[serde(default)]
    pub hosts: Vec<HostConfig>,

    /// Notification settings.
    #[serde(default)]
    pub notify: NotifyConfig,

    /// Scheduled check settings.
    #[serde(default)]
    pub schedule: ScheduleConfig,

    /// GitHub token for higher changelog API rate limits (optional).
    #[serde(default)]
    pub github_token: Option<String>,

    /// Run a full update check automatically on launch.
    #[serde(default = "default_check_on_start")]
    pub check_on_start: bool,

    /// Age after which a cached update verdict is considered stale.
    #[serde(default = "default_cache_ttl_minutes")]
    pub cache_ttl_minutes: u64,
}

fn default_theme() -> String {
    "midnight".to_string()
}

fn default_check_on_start() -> bool {
    true
}

fn default_cache_ttl_minutes() -> u64 {
    360
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: default_theme(),
            hosts: Vec::new(),
            notify: NotifyConfig::default(),
            schedule: ScheduleConfig::default(),
            github_token: None,
            check_on_start: default_check_on_start(),
            cache_ttl_minutes: default_cache_ttl_minutes(),
        }
    }
}

impl Config {
    /// Directory that holds config + state.
    fn dir() -> Result<PathBuf> {
        let dirs = ProjectDirs::from("", "", "dockersmith")
            .context("could not determine config directory")?;
        Ok(dirs.config_dir().to_path_buf())
    }

    fn config_path() -> Result<PathBuf> {
        Ok(Self::dir()?.join("config.toml"))
    }

    /// Load config from disk, creating a default file if none exists.
    pub fn load() -> Result<Self> {
        let path = Self::config_path()?;
        if !path.exists() {
            let cfg = Config::default();
            cfg.save()?;
            return Ok(cfg);
        }
        let text = fs::read_to_string(&path)
            .with_context(|| format!("reading config {}", path.display()))?;
        for key in unknown_config_keys(&text) {
            eprintln!("warning: unknown config key `{key}` in {}", path.display());
        }
        let cfg: Config =
            toml::from_str(&text).with_context(|| format!("parsing config {}", path.display()))?;
        Ok(cfg)
    }

    /// Persist config to disk.
    pub fn save(&self) -> Result<()> {
        let dir = Self::dir()?;
        fs::create_dir_all(&dir)
            .with_context(|| format!("creating config dir {}", dir.display()))?;
        let path = Self::config_path()?;
        let text = toml::to_string_pretty(self).context("serializing config")?;
        fs::write(&path, text).with_context(|| format!("writing config {}", path.display()))?;
        Ok(())
    }
}

fn unknown_config_keys(text: &str) -> Vec<String> {
    let Ok(value) = text.parse::<toml::Value>() else {
        return Vec::new();
    };
    let Some(root) = value.as_table() else {
        return Vec::new();
    };
    let mut unknown = Vec::new();
    let known_root = [
        "theme",
        "hosts",
        "notify",
        "schedule",
        "github_token",
        "check_on_start",
        "cache_ttl_minutes",
    ];
    unknown.extend(
        root.keys()
            .filter(|key| !known_root.contains(&key.as_str()))
            .cloned(),
    );
    for (section, allowed) in [
        ("notify", &["url", "kind"][..]),
        ("schedule", &["enabled", "interval_minutes"][..]),
    ] {
        if let Some(table) = root.get(section).and_then(toml::Value::as_table) {
            unknown.extend(
                table
                    .keys()
                    .filter(|key| !allowed.contains(&key.as_str()))
                    .map(|key| format!("{section}.{key}")),
            );
        }
    }
    if let Some(hosts) = root.get("hosts").and_then(toml::Value::as_array) {
        for (index, host) in hosts.iter().filter_map(toml::Value::as_table).enumerate() {
            unknown.extend(
                host.keys()
                    .filter(|key| !["name", "endpoint"].contains(&key.as_str()))
                    .map(|key| format!("hosts[{index}].{key}")),
            );
        }
    }
    unknown
}

/// Mutable runtime state, persisted separately from user config.
///
/// Deferrals and changelog sources are keyed by image reference. Update verdicts
/// are keyed by host, image reference, and the local image id they describe.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
    /// image reference -> time until which updates are deferred/ignored.
    /// A far-future timestamp means "ignore indefinitely".
    #[serde(default)]
    pub deferred: HashMap<String, DateTime<Utc>>,

    /// image reference -> a pinned changelog source (owner/repo) override.
    #[serde(default)]
    pub changelog_sources: HashMap<String, String>,

    /// `update_cache_key(host, reference, local_id)` -> last check result.
    #[serde(default)]
    pub update_cache: HashMap<String, UpdateInfo>,

    /// Last time a full update check completed.
    #[serde(default)]
    pub last_check: Option<DateTime<Utc>>,

    /// Last completed check by configured host name.
    #[serde(default)]
    pub last_checks: HashMap<String, DateTime<Utc>>,
}

impl State {
    fn state_path() -> Result<PathBuf> {
        Ok(Config::dir()?.join("state.json"))
    }

    /// Load state, returning defaults if the file is missing or corrupt.
    pub fn load() -> Self {
        let Ok(path) = Self::state_path() else {
            return State::default();
        };
        match fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
            Err(_) => State::default(),
        }
    }

    /// Persist state to disk.
    pub fn save(&self) -> Result<()> {
        let dir = Config::dir()?;
        fs::create_dir_all(&dir)?;
        let path = Self::state_path()?;
        let text = serde_json::to_string_pretty(self)?;
        fs::write(path, text)?;
        Ok(())
    }

    /// Is this image currently deferred/ignored?
    pub fn is_deferred(&self, image: &str) -> bool {
        self.deferred
            .get(image)
            .map(|until| *until > Utc::now())
            .unwrap_or(false)
    }

    /// Remove legacy verdicts and entries for hosts no longer configured.
    pub fn prune_update_cache(&mut self, hosts: &[String]) {
        self.update_cache.retain(|key, _| {
            let mut parts = key.splitn(4, '|');
            parts.next() == Some("v2")
                && parts
                    .next()
                    .is_some_and(|host| hosts.iter().any(|known| known == host))
        });
    }

    pub fn record_check(&mut self, host: &str) {
        let now = Utc::now();
        self.last_check = Some(now);
        self.last_checks.insert(host.to_string(), now);
    }

    pub fn last_check_for(&self, host: &str) -> Option<DateTime<Utc>> {
        self.last_checks.get(host).copied().or_else(|| {
            (host == "local" && self.last_checks.is_empty())
                .then_some(self.last_check)
                .flatten()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_unknown_root_and_section_keys() {
        let keys = unknown_config_keys(
            "theme = 'midnight'\napply_mode = 'check_only'\n[notify]\nurl = 'x'\ntypo = true\n",
        );
        assert_eq!(keys, ["apply_mode", "notify.typo"]);
    }

    #[test]
    fn cache_keys_isolate_hosts_and_image_ids() {
        assert_ne!(
            update_cache_key("local", "app:latest", "sha256:old"),
            update_cache_key("remote", "app:latest", "sha256:old")
        );
        assert_ne!(
            update_cache_key("local", "app:latest", "sha256:old"),
            update_cache_key("local", "app:latest", "sha256:new")
        );
    }
}
