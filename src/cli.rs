//! Command-line interface definition and headless (non-TUI) entry points.

use anyhow::{Context, Result};
use clap::{CommandFactory, Parser, Subcommand};
use futures_util::StreamExt;
use std::path::PathBuf;

use crate::config::{update_cache_key, Config, State};
use crate::docker::DockerClient;
use crate::util::format_bytes;

/// DockerSmith — manage Docker images, containers, updates, and disk usage from your terminal.
#[derive(Debug, Parser)]
#[command(name = "dockersmith", version, about)]
pub struct Cli {
    /// Override the configuration file path.
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,
    /// Override the runtime state file path.
    #[arg(long, global = true)]
    pub state: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Check running containers for available image updates (headless), then exit.
    Check {
        /// Named host from your config to check (defaults to the local socket).
        #[arg(long)]
        host: Option<String>,
        /// Emit a stable machine-readable result.
        #[arg(long)]
        json: bool,
    },
    /// Print reclaimable disk usage (like `docker system df`) and exit.
    Space {
        /// Named host from your config to query (defaults to the local socket).
        #[arg(long)]
        host: Option<String>,
        /// Emit a stable machine-readable result.
        #[arg(long)]
        json: bool,
    },
    /// Apply an update to a container: pull its image and recreate it.
    Apply {
        /// Container name or id to update.
        container: String,
        /// Named host from your config (defaults to the local socket).
        #[arg(long)]
        host: Option<String>,
    },
    /// Verify Docker connectivity and environment, then exit.
    Doctor {
        /// Emit a stable machine-readable result.
        #[arg(long)]
        json: bool,
    },
    /// Send a test notification to the configured ntfy/webhook URL.
    NotifyTest,
    /// Check for a newer DockerSmith release and update the binary in place.
    SelfUpdate {
        /// Skip GitHub build-provenance verification and rely on SHA-256 only.
        #[arg(long)]
        checksum_only: bool,
    },
    /// Check for updates continuously without launching the TUI.
    Watch {
        /// Named host from your config (defaults to the local socket).
        #[arg(long)]
        host: Option<String>,
        /// Override the configured interval in minutes.
        #[arg(long)]
        interval: Option<u64>,
        /// Emit one JSON document per check.
        #[arg(long)]
        json: bool,
    },
    /// Generate shell completion code on stdout.
    Completions {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// Generate the dockersmith(1) manual page on stdout.
    Man,
}

pub fn generate_man() -> Result<()> {
    clap_mangen::Man::new(Cli::command())
        .render(&mut std::io::stdout())
        .context("rendering manual page")
}

/// Resolve a Docker client for an optional named host.
async fn connect(cfg: &Config, host: Option<String>) -> Result<DockerClient> {
    match host {
        Some(name) if name != "local" => {
            let h = cfg
                .hosts
                .iter()
                .find(|h| h.name == name)
                .with_context(|| format!("no host named '{name}' in config"))?;
            DockerClient::connect(&h.endpoint).await
        }
        Some(_) | None => DockerClient::connect_local().await,
    }
}

/// `dockersmith check`
pub async fn run_check(
    cfg: Config,
    host: Option<String>,
    json: bool,
    allow_auto_apply: bool,
) -> Result<u8> {
    let host_name = host.clone().unwrap_or_else(|| "local".to_string());
    let client = connect(&cfg, host).await?;
    let containers = client.list_containers(true).await?;
    let mut state = State::load();
    let mut hosts = vec!["local".to_string()];
    hosts.extend(cfg.hosts.iter().map(|host| host.name.clone()));
    state.prune_update_cache(&hosts);

    if !json {
        println!(
            "Checking {} container(s) for updates...\n",
            containers.len()
        );
    }

    let mut seen = std::collections::HashSet::new();
    let targets: Vec<_> = containers
        .iter()
        .filter(|container| container.updates_enabled)
        .filter(|container| !state.is_deferred(&container.image))
        .filter(|container| {
            seen.insert(update_cache_key(
                &host_name,
                &container.image,
                &container.image_id,
            ))
        })
        .cloned()
        .collect();
    let active_keys: std::collections::HashSet<_> = containers
        .iter()
        .map(|container| update_cache_key(&host_name, &container.image, &container.image_id))
        .collect();
    state.update_cache.retain(|key, _| {
        crate::config::update_cache_host(key) != Some(host_name.as_str())
            || active_keys.contains(key)
    });
    let results = futures_util::stream::iter(targets)
        .map(|container| {
            let client = client.clone();
            async move {
                let info = client
                    .check_update_detailed(&container.image_id, &container.image)
                    .await;
                (container, info)
            }
        })
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;

    let mut updates = 0usize;
    let mut errors = 0usize;
    let mut fresh = Vec::new();
    let mut json_results = Vec::new();
    for (c, info) in results {
        use crate::docker::model::UpdateStatus;
        match &info.status {
            UpdateStatus::UpdateAvailable => {
                updates += 1;
                let key = update_cache_key(&host_name, &c.image, &c.image_id);
                if state
                    .update_cache
                    .get(&key)
                    .and_then(|old| old.remote_digest.as_ref())
                    != info.remote_digest.as_ref()
                {
                    fresh.push(format!("{host_name}: {} ({})", c.name, c.image));
                }
                let detail = info
                    .transition()
                    .map(|t| format!("  {t}"))
                    .unwrap_or_default();
                if !json {
                    println!("  UPDATE   {:<24} {}{detail}", c.display_name(), c.image);
                }
            }
            UpdateStatus::UpToDate => {
                let ver = info
                    .current_label()
                    .map(|v| format!("  ({v})"))
                    .unwrap_or_default();
                if !json {
                    println!("  ok       {:<24} {}{ver}", c.display_name(), c.image);
                }
            }
            UpdateStatus::LocalOnly => {
                if !json {
                    println!("  local    {:<24} {}", c.display_name(), c.image);
                }
            }
            UpdateStatus::ComparisonUnavailable => {
                if !json {
                    println!("  unknown  {:<24} {}", c.display_name(), c.image);
                }
            }
            UpdateStatus::Checking => {}
            UpdateStatus::Error(e) => {
                errors += 1;
                if !json {
                    println!("  ?        {:<24} {}  ({e})", c.display_name(), c.image);
                }
            }
        }
        json_results.push(serde_json::json!({
            "container": c.name,
            "container_id": c.id,
            "image": c.image,
            "image_id": c.image_id,
            "status": status_name(&info.status),
            "current": info.current_label(),
            "latest": info.latest_label(),
            "remote_digest": info.remote_digest,
            "error": match &info.status { UpdateStatus::Error(error) => Some(error), _ => None },
        }));
        let should_auto_apply = allow_auto_apply
            && c.auto_apply
            && matches!(info.status, UpdateStatus::UpdateAvailable);
        if !matches!(info.status, UpdateStatus::Error(_)) {
            state
                .update_cache
                .insert(update_cache_key(&host_name, &c.image, &c.image_id), info);
        }
        if should_auto_apply {
            if !json {
                println!("  applying {:<22} {}", c.display_name(), c.image);
            }
            let cancel = std::sync::atomic::AtomicBool::new(false);
            if let Err(error) = client
                .apply_update(
                    &c.id,
                    &c.image,
                    std::time::Duration::from_secs(cfg.health_timeout_seconds),
                    &cancel,
                    |_| {},
                )
                .await
            {
                errors += 1;
                eprintln!("auto-apply failed for {}: {error:#}", c.name);
            }
        }
    }

    state.record_check(&host_name);
    state.save()?;

    if !fresh.is_empty() {
        if let Some(url) = cfg.notify.url.as_deref() {
            crate::notify::notify(
                url,
                cfg.notify.kind,
                "Docker updates available",
                &fresh.join("\n"),
            )
            .await?;
        }
    }

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "host": host_name,
                "containers": json_results,
                "updates": updates,
                "errors": errors,
            }))?
        );
    } else {
        println!();
        if updates == 0 {
            println!("All containers are up to date.");
        } else {
            println!("{updates} update(s) available.");
        }
    }
    Ok(if errors > 0 {
        2
    } else if updates > 0 {
        1
    } else {
        0
    })
}

fn status_name(status: &crate::docker::model::UpdateStatus) -> &'static str {
    use crate::docker::model::UpdateStatus;
    match status {
        UpdateStatus::Checking => "checking",
        UpdateStatus::UpToDate => "up_to_date",
        UpdateStatus::UpdateAvailable => "update_available",
        UpdateStatus::LocalOnly => "local_only",
        UpdateStatus::ComparisonUnavailable => "comparison_unavailable",
        UpdateStatus::Error(_) => "error",
    }
}

/// `dockersmith space`
pub async fn run_space(cfg: Config, host: Option<String>, json: bool) -> Result<()> {
    let client = connect(&cfg, host).await?;
    let usage = client.disk_usage().await?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "images": { "total": usage.images_total, "reclaimable": usage.images_reclaimable },
                "containers": { "total": usage.containers_total, "reclaimable": usage.containers_reclaimable },
                "volumes": { "total": usage.volumes_total, "reclaimable": usage.volumes_reclaimable },
                "build_cache": { "total": usage.build_cache_total, "reclaimable": usage.build_cache_reclaimable },
                "total_reclaimable": usage.total_reclaimable(),
            }))?
        );
        return Ok(());
    }
    println!("TYPE            TOTAL       RECLAIMABLE");
    println!(
        "Images          {:<11} {}",
        format_bytes(usage.images_total),
        format_bytes(usage.images_reclaimable)
    );
    println!(
        "Containers      {:<11} {}",
        format_bytes(usage.containers_total),
        format_bytes(usage.containers_reclaimable)
    );
    println!(
        "Volumes         {:<11} {}",
        format_bytes(usage.volumes_total),
        format_bytes(usage.volumes_reclaimable)
    );
    println!(
        "Build Cache     {:<11} {}",
        format_bytes(usage.build_cache_total),
        format_bytes(usage.build_cache_reclaimable)
    );
    println!();
    println!(
        "Total reclaimable: {}",
        format_bytes(usage.total_reclaimable())
    );
    Ok(())
}

/// `dockersmith apply <container>`
pub async fn run_apply(cfg: Config, container: String, host: Option<String>) -> Result<()> {
    let client = connect(&cfg, host).await?;
    let containers = client.list_containers(true).await?;
    let matches: Vec<_> = containers
        .iter()
        .filter(|c| c.name == container || c.id.starts_with(&container))
        .collect();
    if matches.len() > 1 {
        anyhow::bail!(
            "container prefix `{container}` is ambiguous: {}",
            matches
                .iter()
                .map(|candidate| format!(
                    "{} ({})",
                    candidate.name,
                    &candidate.id[..12.min(candidate.id.len())]
                ))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    let target = matches
        .into_iter()
        .next()
        .with_context(|| format!("no container named '{container}'"))?;

    println!("Updating {} ({})…", target.name, target.image);
    let cancel = std::sync::atomic::AtomicBool::new(false);
    use crate::docker::{ApplyProgress, StageState};
    let result = client
        .apply_update(
            &target.id,
            &target.image,
            std::time::Duration::from_secs(cfg.health_timeout_seconds),
            &cancel,
            |p| match p {
                ApplyProgress::Stage(s, StageState::Start) => println!("  → {}", s.label()),
                ApplyProgress::Stage(s, StageState::Done) => {
                    if s.label() != "Finished" {
                        println!("  ✔ {}", s.label());
                    }
                }
                ApplyProgress::Stage(s, StageState::Failed(e)) => {
                    eprintln!("  ✖ {} — {e}", s.label())
                }
                ApplyProgress::Log(l) => println!("      {l}"),
            },
        )
        .await;
    match result {
        Ok(()) => {
            println!("Done.");
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// `dockersmith doctor`
pub async fn run_doctor(cfg: Config, json: bool) -> Result<u8> {
    if !json {
        println!("DockerSmith doctor\n");
    }
    let mut failures = 0usize;
    let mut results = Vec::new();
    match DockerClient::connect_local().await {
        Ok(client) => match client.version().await {
            Ok(v) => {
                if !json {
                    println!("  [ok] local daemon reachable (API {v})");
                }
                results.push(serde_json::json!({"host": "local", "ok": true, "api_version": v}));
            }
            Err(e) => {
                failures += 1;
                if !json {
                    println!("  [!!] connected but version query failed: {e}");
                }
                results.push(
                    serde_json::json!({"host": "local", "ok": false, "error": e.to_string()}),
                );
            }
        },
        Err(e) => {
            failures += 1;
            if !json {
                println!("  [!!] cannot reach local daemon: {e}");
            }
            results.push(serde_json::json!({"host": "local", "ok": false, "error": e.to_string()}));
        }
    }

    if !json {
        println!("  config: {} host(s) defined", cfg.hosts.len());
    }
    for h in &cfg.hosts {
        match DockerClient::connect(&h.endpoint).await {
            Ok(client) => match client.version().await {
                Ok(v) => {
                    if !json {
                        println!("  [ok] host '{}' reachable (API {v})", h.name);
                    }
                    results.push(serde_json::json!({"host": h.name, "ok": true, "api_version": v}));
                }
                Err(e) => {
                    failures += 1;
                    if !json {
                        println!(
                            "  [!!] host '{}' connect ok but version failed: {e}",
                            h.name
                        );
                    }
                    results.push(
                        serde_json::json!({"host": h.name, "ok": false, "error": e.to_string()}),
                    );
                }
            },
            Err(e) => {
                failures += 1;
                if !json {
                    println!("  [!!] host '{}' unreachable: {e}", h.name);
                }
                results
                    .push(serde_json::json!({"host": h.name, "ok": false, "error": e.to_string()}));
            }
        }
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "healthy": failures == 0,
                "hosts": results,
            }))?
        );
    }
    Ok(if failures == 0 { 0 } else { 2 })
}

/// `dockersmith notify-test`
pub async fn run_notify_test(cfg: Config) -> Result<()> {
    let Some(url) = cfg.notify.url.as_deref() else {
        anyhow::bail!("no notify URL configured (set [notify] url in config.toml)");
    };
    println!("Sending test notification to {} …", redact_url(url));
    crate::notify::notify(
        url,
        cfg.notify.kind,
        "DockerSmith test",
        "If you can read this, notifications are configured correctly.",
    )
    .await?;
    println!("Sent.");
    Ok(())
}

fn redact_url(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .map(|mut parsed| {
            if parsed.query().is_some() {
                parsed.set_query(Some("redacted"));
            }
            let segments: Vec<_> = parsed
                .path_segments()
                .map(|segments| segments.collect())
                .unwrap_or_default();
            if !segments.is_empty() {
                parsed.set_path("/…");
            }
            parsed.to_string()
        })
        .unwrap_or_else(|| "<redacted>".to_string())
}

pub async fn run_watch(
    cfg: Config,
    host: Option<String>,
    interval: Option<u64>,
    json: bool,
) -> Result<()> {
    let minutes = interval.unwrap_or(cfg.schedule.interval_minutes);
    if !(1..=525_600).contains(&minutes) {
        anyhow::bail!("watch interval must be between 1 and 525600 minutes");
    }
    loop {
        match run_check(cfg.clone(), host.clone(), json, true).await {
            Ok(_) => {}
            Err(error) => eprintln!("watch check failed: {error:#}"),
        }
        tokio::time::sleep(std::time::Duration::from_secs(minutes * 60)).await;
    }
}

pub fn generate_completions(shell: clap_complete::Shell) {
    let mut command = Cli::command();
    clap_complete::generate(shell, &mut command, "dockersmith", &mut std::io::stdout());
}
