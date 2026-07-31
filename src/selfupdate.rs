//! Self-update: replace the running binary with the latest GitHub release asset.
//!
//! Safe by construction: the new binary is written to a temp file next to the
//! current executable and atomically renamed over it only after a successful,
//! complete download.

use std::io::Write;

use anyhow::{Context, Result};

use crate::registry;

/// The GitHub repo DockerSmith releases are published to.
const RELEASE_REPO: &str = "Kardzhilov/DockerSmith";

/// Check for a newer release and, if found, download and swap the binary in place.
pub async fn run(token: Option<&str>) -> Result<()> {
    let current = env!("CARGO_PKG_VERSION");
    println!("DockerSmith {current} — checking for updates…");

    let releases = registry::fetch_releases(RELEASE_REPO, token, 1)
        .await
        .context("fetching latest release")?;
    let Some(latest) = releases.into_iter().next() else {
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
        .build()?;
    let resp = client
        .get(&asset_url)
        .send()
        .await
        .context("downloading asset")?;
    if !resp.status().is_success() {
        anyhow::bail!("no prebuilt asset for {target} ({})", resp.status());
    }
    let bytes = resp.bytes().await.context("reading asset bytes")?;

    // Verify the download against the published `<asset>.sha256` before installing.
    let sums_url = format!("{asset_url}.sha256");
    match client.get(&sums_url).send().await {
        Ok(r) if r.status().is_success() => {
            let text = r.text().await.context("reading checksum")?;
            let expected = text.split_whitespace().next().unwrap_or("").to_lowercase();
            let actual = sha256_hex(&bytes);
            if expected.is_empty() {
                anyhow::bail!("published checksum was empty; aborting");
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
    let tmp = exe.with_extension("new");
    {
        let mut f =
            std::fs::File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
        f.write_all(&bytes)?;
        f.flush()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = f.metadata()?.permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&tmp, perms)?;
        }
    }
    std::fs::rename(&tmp, &exe).context("replacing current executable")?;
    println!("Updated to {latest_tag}. Restart DockerSmith to use it.");
    Ok(())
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
    match (arch, os) {
        ("x86_64", "linux") => "x86_64-unknown-linux-gnu".to_string(),
        ("aarch64", "linux") => "aarch64-unknown-linux-gnu".to_string(),
        ("x86_64", "macos") => "x86_64-apple-darwin".to_string(),
        ("aarch64", "macos") => "aarch64-apple-darwin".to_string(),
        _ => format!("{arch}-{os}"),
    }
}
