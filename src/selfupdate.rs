//! Self-update: replace the running binary with the latest GitHub release asset.
//!
//! Safe by construction: the new binary is written to a temp file next to the
//! current executable and atomically renamed over it only after a successful,
//! complete download.

use std::fs::OpenOptions;
use std::io::Write;
use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::StreamExt;

use crate::registry;

/// The GitHub repo DockerSmith releases are published to.
const RELEASE_REPO: &str = "Kardzhilov/DockerSmith";
const MAX_ASSET_BYTES: usize = 200 * 1024 * 1024;
const MAX_CHECKSUM_BYTES: usize = 16 * 1024;

/// Check for a newer release and, if found, download and swap the binary in place.
pub async fn run(token: Option<&str>, verify_attestation: bool) -> Result<()> {
    let current = env!("CARGO_PKG_VERSION");
    println!("DockerSmith {current} — checking for updates…");

    let releases = registry::fetch_releases(RELEASE_REPO, token, 10)
        .await
        .context("fetching latest release")?;
    let Some(latest) = releases
        .into_iter()
        .find(|release| !release.draft && !release.prerelease)
    else {
        println!("No releases published yet.");
        return Ok(());
    };

    let latest_tag = latest.tag_name.trim_start_matches('v');
    // Only update when the release is strictly newer. Guards against the binary
    // re-downloading itself forever when versions are equal or the local build
    // predates the release scheme.
    if let (Some(l), Some(c)) = (parse_version(latest_tag), parse_version(current)) {
        if l <= c {
            println!("Already up to date ({current}).");
            return Ok(());
        }
    } else if latest_tag == current {
        println!("Already up to date ({current}).");
        return Ok(());
    }
    println!("New version available: {latest_tag} (current {current})");

    // Determine the asset URL for this platform.
    let target = current_target();
    let asset_name = format!("dockersmith-{target}-{}", latest.tag_name);
    let asset_url = format!(
        "https://github.com/{RELEASE_REPO}/releases/download/{}/{asset_name}",
        latest.tag_name
    );

    println!("Downloading {asset_name}…");
    let client = reqwest::Client::builder()
        .user_agent("dockersmith")
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(5 * 60))
        .build()?;
    let resp = client
        .get(&asset_url)
        .send()
        .await
        .context("downloading asset")?;
    if !resp.status().is_success() {
        anyhow::bail!("no prebuilt asset for {target} ({})", resp.status());
    }
    let bytes = read_limited(resp, MAX_ASSET_BYTES)
        .await
        .context("reading asset bytes")?;

    // Verify the download against the published `<asset>.sha256` before installing.
    let sums_url = format!("{asset_url}.sha256");
    match client.get(&sums_url).send().await {
        Ok(r) if r.status().is_success() => {
            let text = String::from_utf8(read_limited(r, MAX_CHECKSUM_BYTES).await?)
                .context("checksum is not UTF-8")?;
            let expected = text.split_whitespace().next().unwrap_or("").to_lowercase();
            let actual = sha256_hex(&bytes);
            if expected.len() != 64 || !expected.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                anyhow::bail!("published checksum is not a SHA-256 digest; aborting");
            }
            if expected != actual {
                anyhow::bail!("checksum mismatch (expected {expected}, got {actual}); aborting");
            }
            println!("Checksum verified.");
        }
        _ => anyhow::bail!(
            "no checksum published for {asset_name}; aborting for safety. \
             Releases published before checksum support cannot be auto-updated — \
             download the binary manually from the releases page instead."
        ),
    }

    // Write to a temp file beside the current executable, then rename over it.
    let exe = std::env::current_exe().context("locating current executable")?;
    let parent = exe.parent().context("executable path has no parent")?;
    let file_name = exe
        .file_name()
        .and_then(|name| name.to_str())
        .context("executable has an invalid file name")?;
    let mut temp = None;
    for attempt in 0..100u32 {
        let candidate = parent.join(format!(
            ".{file_name}.update-{}-{attempt}",
            std::process::id()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                temp = Some((candidate, file));
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).context("creating update temporary file"),
        }
    }
    let (tmp, mut file) = temp.context("could not allocate update temporary file")?;
    let install = (|| -> Result<()> {
        file.write_all(&bytes)?;
        file.flush()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = file.metadata()?.permissions();
            perms.set_mode(0o755);
            file.set_permissions(perms)?;
        }
        file.sync_all()?;
        drop(file);
        if verify_attestation {
            verify_release_attestation(&tmp, token)?;
            println!("GitHub build provenance verified.");
        }
        std::fs::rename(&tmp, &exe).context("replacing current executable")?;
        if let Ok(directory) = std::fs::File::open(parent) {
            let _ = directory.sync_all();
        }
        Ok(())
    })();
    if install.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    install?;
    println!("Updated to {latest_tag}. Restart DockerSmith to use it.");
    Ok(())
}

fn verify_release_attestation(path: &std::path::Path, token: Option<&str>) -> Result<()> {
    let mut command = std::process::Command::new("gh");
    command
        .args(["attestation", "verify"])
        .arg(path)
        .args(["--repo", RELEASE_REPO]);
    if let Some(token) = token {
        command.env("GH_TOKEN", token);
    }
    let status = command.status().with_context(|| {
        "starting `gh attestation verify`; install GitHub CLI or rerun with \
         `dockersmith self-update --checksum-only`"
    })?;
    if !status.success() {
        anyhow::bail!(
            "GitHub build-provenance verification failed; the current binary was not replaced"
        );
    }
    Ok(())
}

async fn read_limited(response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        anyhow::bail!("download exceeds the {limit}-byte limit");
    }
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("reading download")?;
        if bytes.len().saturating_add(chunk.len()) > limit {
            anyhow::bail!("download exceeds the {limit}-byte limit");
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Lowercase hex SHA-256 of a byte slice.
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Parse a `major.minor.patch` version (ignoring any `-pre`/`+build` suffix).
fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let core = v.trim_start_matches('v').split(['-', '+']).next()?;
    let mut it = core.split('.');
    let major = it.next()?.parse().ok()?;
    let minor = it.next().unwrap_or("0").parse().ok()?;
    let patch = it.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

/// The Rust target triple this binary was built for.
fn current_target() -> String {
    let arch = std::env::consts::ARCH;
    let os = std::env::consts::OS;
    let environment = std::env::consts::FAMILY;
    match (arch, os, environment) {
        ("x86_64", "linux", _) if cfg!(target_env = "musl") => {
            "x86_64-unknown-linux-musl".to_string()
        }
        ("aarch64", "linux", _) if cfg!(target_env = "musl") => {
            "aarch64-unknown-linux-musl".to_string()
        }
        ("arm", "linux", _) if cfg!(target_env = "musl") => {
            "armv7-unknown-linux-musleabihf".to_string()
        }
        ("x86_64", "linux", _) => "x86_64-unknown-linux-gnu".to_string(),
        ("aarch64", "linux", _) => "aarch64-unknown-linux-gnu".to_string(),
        ("x86_64", "macos", _) => "x86_64-apple-darwin".to_string(),
        ("aarch64", "macos", _) => "aarch64-apple-darwin".to_string(),
        _ => format!("{arch}-{os}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_release_versions_and_suffixes() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.2.3-beta+build"), Some((1, 2, 3)));
        assert_eq!(parse_version("invalid"), None);
    }

    #[test]
    fn computes_known_sha256() {
        assert_eq!(
            sha256_hex(b"dockersmith"),
            "53ee3abb0cd7b8b5c6b75e20ba43b204b0babfbefaf0bf411e50d66ac6a825e4"
        );
    }
}
