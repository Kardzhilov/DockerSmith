//! Persistent user configuration and state.
//!
//! Config lives at `~/.config/dockersmith/config.toml`.
//! Mutable runtime state (deferred updates, last-check times) lives at
//! `~/.config/dockersmith/state.json` so it survives restarts.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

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
    /// Discord webhook: POST `{content}`.
    Discord,
    /// Slack-compatible webhook: POST `{text}`.
    Slack,
    /// Gotify application endpoint: POST `{title, message, priority}`.
    Gotify,
    /// Telegram Bot API URL with a `chat_id` query parameter.
    Telegram,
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

    /// Use ASCII-only symbols in the terminal UI.
    #[serde(default)]
    pub ascii: bool,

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

    /// Maximum time to wait for a replacement container's healthcheck.
    #[serde(default = "default_health_timeout_seconds")]
    pub health_timeout_seconds: u64,

    /// Number of existing log lines loaded when opening the log overlay.
    #[serde(default = "default_log_tail")]
    pub log_tail: usize,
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

fn default_health_timeout_seconds() -> u64 {
    30
}

fn default_log_tail() -> usize {
    200
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: default_theme(),
            ascii: false,
            hosts: Vec::new(),
            notify: NotifyConfig::default(),
            schedule: ScheduleConfig::default(),
            github_token: None,
            check_on_start: default_check_on_start(),
            cache_ttl_minutes: default_cache_ttl_minutes(),
            health_timeout_seconds: default_health_timeout_seconds(),
            log_tail: default_log_tail(),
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
        Ok(std::env::var_os("DOCKERSMITH_CONFIG")
            .map(PathBuf::from)
            .unwrap_or(Self::dir()?.join("config.toml")))
    }

    pub fn modified_time() -> Option<std::time::SystemTime> {
        Self::config_path()
            .ok()
            .and_then(|path| fs::metadata(path).ok())
            .and_then(|metadata| metadata.modified().ok())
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
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<()> {
        const MAX_MINUTES: u64 = 525_600;
        if !(1..=MAX_MINUTES).contains(&self.schedule.interval_minutes) {
            anyhow::bail!("schedule.interval_minutes must be between 1 and {MAX_MINUTES}");
        }
        if !(1..=MAX_MINUTES).contains(&self.cache_ttl_minutes) {
            anyhow::bail!("cache_ttl_minutes must be between 1 and {MAX_MINUTES}");
        }
        if !(1..=3_600).contains(&self.health_timeout_seconds) {
            anyhow::bail!("health_timeout_seconds must be between 1 and 3600");
        }
        if !(1..=10_000).contains(&self.log_tail) {
            anyhow::bail!("log_tail must be between 1 and 10000");
        }
        let mut names = std::collections::HashSet::new();
        for host in &self.hosts {
            let name = host.name.trim();
            if name.is_empty() || name.contains('|') {
                anyhow::bail!("host names must be non-empty and must not contain `|`");
            }
            if name == "local" {
                anyhow::bail!("host name `local` is reserved for the built-in local daemon");
            }
            if !names.insert(name) {
                anyhow::bail!("duplicate host name `{name}`");
            }
            if !["unix://", "tcp://", "http://", "ssh://"]
                .iter()
                .any(|scheme| host.endpoint.starts_with(scheme))
            {
                anyhow::bail!("host `{name}` has an unsupported Docker endpoint");
            }
        }
        Ok(())
    }

    /// Persist config to disk.
    pub fn save(&self) -> Result<()> {
        let path = Self::config_path()?;
        let dir = path
            .parent()
            .context("config path has no parent directory")?;
        fs::create_dir_all(dir)
            .with_context(|| format!("creating config dir {}", dir.display()))?;
        let text = toml::to_string_pretty(self).context("serializing config")?;
        atomic_write(&path, text.as_bytes())
            .with_context(|| format!("writing config {}", path.display()))?;
        Ok(())
    }
}

fn atomic_write(path: &Path, contents: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .context("destination has no parent directory")?;
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("destination has an invalid file name")?;
    for attempt in 0..100u32 {
        let temp = parent.join(format!(".{file_name}.tmp-{}-{attempt}", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(mut file) => {
                let result = (|| -> Result<()> {
                    file.write_all(contents)?;
                    file.sync_all()?;
                    fs::rename(&temp, path)?;
                    if let Ok(directory) = fs::File::open(parent) {
                        let _ = directory.sync_all();
                    }
                    Ok(())
                })();
                if result.is_err() {
                    let _ = fs::remove_file(&temp);
                }
                return result;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!("could not allocate a temporary file for {}", path.display())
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
        "ascii",
        "hosts",
        "notify",
        "schedule",
        "github_token",
        "check_on_start",
        "cache_ttl_minutes",
        "health_timeout_seconds",
        "log_tail",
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
        Ok(std::env::var_os("DOCKERSMITH_STATE")
            .map(PathBuf::from)
            .unwrap_or(Config::dir()?.join("state.json")))
    }

    /// Load state, preserving malformed data before returning defaults.
    pub fn load() -> Self {
        let Ok(path) = Self::state_path() else {
            return State::default();
        };
        match fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str(&text) {
                Ok(state) => state,
                Err(error) => {
                    let timestamp = Utc::now().format("%Y%m%dT%H%M%SZ");
                    let backup = path.with_file_name(format!("state.json.corrupt-{timestamp}"));
                    match fs::rename(&path, &backup) {
                        Ok(()) => eprintln!(
                            "warning: malformed state {} preserved as {}: {error}",
                            path.display(),
                            backup.display()
                        ),
                        Err(rename_error) => eprintln!(
                            "warning: malformed state {} could not be preserved ({rename_error}): {error}",
                            path.display()
                        ),
                    }
                    State::default()
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(error) => {
                eprintln!("warning: could not read state {}: {error}", path.display());
                State::default()
            }
        }
    }

    /// Persist state to disk.
    pub fn save(&self) -> Result<()> {
        let path = Self::state_path()?;
        let dir = path
            .parent()
            .context("state path has no parent directory")?;
        fs::create_dir_all(dir)?;
        let text = serde_json::to_string_pretty(self)?;
        atomic_write(&path, text.as_bytes())?;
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
