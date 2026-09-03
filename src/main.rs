//! DockerSmith — a full-screen terminal UI suite for Docker.
//!
//! Entry point: parses CLI args, sets up the terminal, and runs the async app.

mod cli;
mod config;
mod docker;
mod md;
mod notify;
mod registry;
mod selfupdate;
mod theme;
mod tui;
mod util;

use anyhow::Result;
use clap::Parser;
use std::process::ExitCode;

use crate::cli::{Cli, Command};

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::from(2)
        }
    }
}

async fn run() -> Result<u8> {
    let cli = Cli::parse();
    if let Some(path) = &cli.config {
        std::env::set_var("DOCKERSMITH_CONFIG", path);
    }
    if let Some(path) = &cli.state {
        std::env::set_var("DOCKERSMITH_STATE", path);
    }
    match &cli.command {
        Some(Command::Completions { shell }) => {
            cli::generate_completions(*shell);
            return Ok(0);
        }
        Some(Command::Man) => {
            cli::generate_man()?;
            return Ok(0);
        }
        _ => {}
    }

    // Load (or create) the user config early so both TUI and headless paths share it.
    let cfg = config::Config::load()?;

    match cli.command {
        Some(Command::Check { host, json }) => {
            return cli::run_check(cfg, host, json, false).await;
        }
        Some(Command::Space { host, json }) => {
            cli::run_space(cfg, host, json).await?;
        }
        Some(Command::Apply { container, host }) => {
            cli::run_apply(cfg, container, host).await?;
        }
        Some(Command::Doctor { json }) => {
            return cli::run_doctor(cfg, json).await;
        }
        Some(Command::NotifyTest) => {
            cli::run_notify_test(cfg).await?;
        }
        Some(Command::SelfUpdate { checksum_only }) => {
            selfupdate::run(cfg.github_token.as_deref(), !checksum_only).await?;
        }
        Some(Command::Watch {
            host,
            interval,
            json,
        }) => {
            cli::run_watch(cfg, host, interval, json).await?;
        }
        Some(Command::Completions { .. } | Command::Man) => unreachable!(),
        None => {
            // Default: launch the full-screen TUI.
            tui::run(cfg).await?;
        }
    }

    Ok(0)
}
