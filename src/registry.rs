//! Registry-adjacent helpers: fetching changelogs from GitHub Releases, and
//! reading remote image metadata (version label + creation date) from the
//! registry without pulling any layers.

use anyhow::{anyhow, Context, Result};
use base64::Engine;
use bollard::auth::DockerCredentials;
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;

use crate::util::ImageRef;

/// Labels checked, in priority order, for a human-readable image version.
pub const VERSION_LABELS: &[&str] = &[
    "org.opencontainers.image.version",
    "build_version",
    "version",
    "org.label-schema.version",
    "app.version",
];

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;

fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent("dockersmith")
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .context("building HTTP client")
}

/// Pick the first non-empty version label from a label map.
pub fn version_from_labels(labels: &serde_json::Map<String, Value>) -> Option<String> {
    VERSION_LABELS.iter().find_map(|key| {
        labels
            .get(*key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
    })
}

/// Pick the first non-empty version label from a plain string map (image labels).
pub fn version_from_str_map(labels: &std::collections::HashMap<String, String>) -> Option<String> {
    VERSION_LABELS
        .iter()
        .find_map(|key| labels.get(*key).filter(|v| !v.is_empty()).cloned())
}

/// A single GitHub release entry.
#[derive(Debug, Clone, Deserialize)]
pub struct Release {
    #[serde(default)]
    pub name: Option<String>,
    pub tag_name: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
}

/// Resolve the GitHub `owner/repo` to use for an image's changelog.
///
/// Uses a pinned override if provided, otherwise guesses from the image name.
pub fn resolve_source(image: &str, pinned: Option<&str>) -> Option<String> {
    if let Some(repo) = pinned {
        return Some(repo.to_string());
    }
    ImageRef::parse(image).guess_github_repo()
}

/// Fetch the most recent releases for a GitHub `owner/repo`.
pub async fn fetch_releases(repo: &str, token: Option<&str>, limit: usize) -> Result<Vec<Release>> {
    let limit = limit.clamp(1, 100);
    let url = format!("https://api.github.com/repos/{repo}/releases?per_page={limit}");
    let client = http_client()?;

    let mut req = client
        .get(&url)
        .header("Accept", "application/vnd.github+json");
    if let Some(t) = token {
        req = req.header("Authorization", format!("Bearer {t}"));
    }

    let resp = send_with_retry(req)
        .await
        .context("requesting GitHub releases")?;
    if !resp.status().is_success() {
        anyhow::bail!("GitHub API returned {} for {repo}", resp.status());
    }
    let releases: Vec<Release> = serde_json::from_value(read_json_limited(resp).await?)
        .context("parsing GitHub releases")?;
    Ok(releases.into_iter().take(limit).collect())
}

/// Remote image metadata read from the registry (no layers pulled).
#[derive(Debug, Clone)]
pub struct RemoteImageMeta {
    /// Version label of the latest image, if published.
    pub version: Option<String>,
    /// Creation date (YYYY-MM-DD) of the latest image, if available.
    pub created: Option<String>,
    /// Config digest of the selected platform manifest (also the local image id).
    pub config_digest: String,
    /// Digest of the top-level manifest or index returned for the tag.
    pub index_digest: Option<String>,
    /// Selected platform-manifest digest when the top level is an index.
    pub platform_digest: Option<String>,
    /// Compressed bytes described by the selected manifest.
    pub size: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct RegistryPlatform {
    pub os: String,
    pub architecture: String,
    pub variant: Option<String>,
}

/// Load credentials for an image registry from the standard Docker CLI config.
pub fn docker_credentials(image: &str) -> Option<DockerCredentials> {
    let image_ref = ImageRef::try_parse(image).ok()?;
    let config_dir = std::env::var_os("DOCKER_CONFIG")
        .map(std::path::PathBuf::from)
        .or_else(|| directories::BaseDirs::new().map(|dirs| dirs.home_dir().join(".docker")))?;
    let value: Value =
        serde_json::from_str(&std::fs::read_to_string(config_dir.join("config.json")).ok()?)
            .ok()?;
    let registry = image_ref.registry.as_str();
    let server = if registry == "index.docker.io" || registry == "docker.io" {
        "https://index.docker.io/v1/"
    } else {
        registry
    };
    let auths = value.get("auths").and_then(Value::as_object);
    let entry = auths.and_then(|auths| {
        auths
            .get(server)
            .or_else(|| auths.get(registry))
            .or_else(|| auths.get(&format!("https://{registry}")))
    });
    if let Some(credentials) = entry.and_then(|entry| inline_credentials(entry, registry)) {
        return Some(credentials);
    }

    let helper = value
        .get("credHelpers")
        .and_then(Value::as_object)
        .and_then(|helpers| {
            helpers
                .get(server)
                .or_else(|| helpers.get(registry))
                .and_then(Value::as_str)
        })
        .or_else(|| value.get("credsStore").and_then(Value::as_str))?;
    helper_credentials(helper, server, registry)
}

fn inline_credentials(entry: &Value, registry: &str) -> Option<DockerCredentials> {
    let auth = entry
        .get("auth")
        .and_then(Value::as_str)
        .map(str::to_string);
    let (username, password) = auth
        .as_deref()
        .and_then(|encoded| {
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .ok()
        })
        .and_then(|decoded| String::from_utf8(decoded).ok())
        .and_then(|decoded| {
            decoded
                .split_once(':')
                .map(|(user, pass)| (Some(user.to_string()), Some(pass.to_string())))
        })
        .unwrap_or_default();
    let credentials = DockerCredentials {
        username,
        password,
        auth,
        serveraddress: Some(registry.to_string()),
        identitytoken: entry
            .get("identitytoken")
            .and_then(Value::as_str)
            .map(str::to_string),
        registrytoken: entry
            .get("registrytoken")
            .and_then(Value::as_str)
            .map(str::to_string),
        ..Default::default()
    };
    (credentials.auth.is_some()
        || credentials.identitytoken.is_some()
        || credentials.registrytoken.is_some())
    .then_some(credentials)
}

fn helper_credentials(helper: &str, server: &str, registry: &str) -> Option<DockerCredentials> {
    let helper = helper.to_string();
    let server = server.to_string();
    let registry = registry.to_string();
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = sender.send(run_credential_helper(&helper, &server, &registry));
    });
    receiver.recv_timeout(Duration::from_secs(5)).ok().flatten()
}

fn run_credential_helper(helper: &str, server: &str, registry: &str) -> Option<DockerCredentials> {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};

    let mut child = Command::new(format!("docker-credential-{helper}"))
        .arg("get")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(server.as_bytes()).ok()?;
    let mut stdout = child.stdout.take()?;
    let deadline = std::time::Instant::now() + Duration::from_millis(4_500);
    let status = loop {
        match child.try_wait().ok()? {
            Some(status) => break status,
            None if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    let mut output = Vec::new();
    stdout.read_to_end(&mut output).ok()?;
    let result: Value = serde_json::from_slice(&output).ok()?;
    let username = result.get("Username")?.as_str()?.to_string();
    let password = result.get("Secret")?.as_str()?.to_string();
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"));
    Some(DockerCredentials {
        username: Some(username),
        password: Some(password),
        auth: Some(auth),
        serveraddress: Some(registry.to_string()),
        ..Default::default()
    })
}

/// Media types we accept when fetching a manifest.
const MANIFEST_ACCEPT: &str = "application/vnd.oci.image.manifest.v1+json, \
application/vnd.docker.distribution.manifest.v2+json, \
application/vnd.oci.image.index.v1+json, \
application/vnd.docker.distribution.manifest.list.v2+json";

/// Fetch the config digest, version label, and creation date for the current
/// registry image behind `image`, contacting the registry HTTP API directly.
///
/// Downloads only the manifest and the small config blob (a few KB), never the
/// image layers. Works with anonymous and Bearer-token registries (Docker Hub,
/// GHCR, `lscr.io`, and OCI-compliant private registries that allow anonymous
/// pulls).
pub async fn fetch_remote_meta(
    image: &str,
    platform: Option<&RegistryPlatform>,
) -> Result<RemoteImageMeta> {
    let r = ImageRef::try_parse(image).context("invalid image reference")?;

    // Docker Hub uses distinct hosts for auth and the v2 API.
    let (api_host, is_hub) = if r.registry == "index.docker.io" || r.registry == "docker.io" {
        ("registry-1.docker.io".to_string(), true)
    } else {
        (r.registry.clone(), false)
    };

    let client = http_client()?;

    let credentials = docker_credentials(image);
    let token = get_token(
        &client,
        &api_host,
        &r.repository,
        is_hub,
        credentials.as_ref(),
    )
    .await;

    let base = format!("https://{api_host}/v2/{}", r.repository);

    // Fetch the top-level manifest (may be a single manifest or an index/list).
    let (manifest, index_digest) = fetch_json_with_digest(
        &client,
        &format!("{base}/manifests/{}", r.manifest_reference()),
        token.as_deref(),
        Some(MANIFEST_ACCEPT),
        Some((&r.repository, credentials.as_ref())),
    )
    .await
    .context("fetching manifest")?;

    // Resolve a manifest list/index down to the manifest for this host's arch.
    let (manifest, platform_digest) = if manifest.get("manifests").is_some() {
        let sub_digest = pick_platform_digest(&manifest, platform)
            .ok_or_else(|| anyhow!("no matching platform in manifest index"))?;
        (
            fetch_json(
                &client,
                &format!("{base}/manifests/{sub_digest}"),
                token.as_deref(),
                Some(MANIFEST_ACCEPT),
                Some((&r.repository, credentials.as_ref())),
            )
            .await
            .context("fetching platform manifest")?,
            Some(sub_digest),
        )
    } else {
        (manifest, None)
    };

    let config_digest = manifest
        .get("config")
        .and_then(|c| c.get("digest"))
        .and_then(|d| d.as_str())
        .ok_or_else(|| anyhow!("manifest has no config digest"))?
        .to_string();
    let size = manifest
        .get("layers")
        .and_then(Value::as_array)
        .map(|layers| {
            layers
                .iter()
                .filter_map(|layer| layer.get("size").and_then(Value::as_i64))
                .sum()
        });

    // Fetch the config blob to read labels + creation date.
    let (version, created) = match fetch_json(
        &client,
        &format!("{base}/blobs/{config_digest}"),
        token.as_deref(),
        None,
        Some((&r.repository, credentials.as_ref())),
    )
    .await
    {
        Ok(blob) => {
            let labels = blob
                .get("config")
                .and_then(|c| c.get("Labels"))
                .or_else(|| blob.get("container_config").and_then(|c| c.get("Labels")))
                .and_then(|l| l.as_object());
            let version = labels.and_then(version_from_labels);
            let created = blob
                .get("created")
                .and_then(|c| c.as_str())
                .map(|s| s.chars().take(10).collect::<String>())
                .filter(|s| !s.is_empty());
            (version, created)
        }
        Err(_) => (None, None),
    };

    Ok(RemoteImageMeta {
        version,
        created,
        config_digest,
        index_digest,
        platform_digest,
        size,
    })
}

/// Obtain a Bearer token for the given repository, if the registry requires one.
async fn get_token(
    client: &reqwest::Client,
    api_host: &str,
    repository: &str,
    is_hub: bool,
    credentials: Option<&DockerCredentials>,
) -> Option<String> {
    if let Some(token) = credentials
        .and_then(|credentials| {
            credentials
                .identitytoken
                .as_deref()
                .or(credentials.registrytoken.as_deref())
        })
        .filter(|token| !token.is_empty())
    {
        return Some(token.to_string());
    }
    if is_hub {
        let url = format!(
            "https://auth.docker.io/token?service=registry.docker.io&scope=repository:{repository}:pull"
        );
        return request_token(client, &url, credentials).await;
    }

    // Probe the registry; a 401 carries a Bearer challenge describing where to
    // request a token.
    let probe = client
        .get(format!("https://{api_host}/v2/"))
        .send()
        .await
        .ok()?;
    if probe.status() != reqwest::StatusCode::UNAUTHORIZED {
        return None; // anonymous access allowed
    }
    let header = probe
        .headers()
        .get("www-authenticate")?
        .to_str()
        .ok()?
        .to_string();
    let realm = extract_directive(&header, "realm")?;
    let service = extract_directive(&header, "service").unwrap_or_default();
    // Always request a token scoped to THIS repository. Some registries — notably
    // lscr.io (LinuxServer, proxied to ghcr.io) — return a placeholder scope like
    // `repository:user/image:pull` in the challenge, which would yield a token that
    // 404s on the real manifest. The realm/service from the challenge are correct.
    let scope = format!("repository:{repository}:pull");
    let url = token_url(&realm, &service, &scope)?;
    request_token(client, url.as_str(), credentials).await
}

/// GET a token URL and extract the `token`/`access_token` field.
async fn request_token(
    client: &reqwest::Client,
    url: &str,
    credentials: Option<&DockerCredentials>,
) -> Option<String> {
    let mut request = client.get(url);
    if let Some((username, password)) = credentials.and_then(|credentials| {
        credentials
            .username
            .as_deref()
            .zip(credentials.password.as_deref())
    }) {
        request = request.basic_auth(username, Some(password));
    }
    let resp = send_with_retry(request).await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json = read_json_limited(resp).await.ok()?;
    json.get("token")
        .or_else(|| json.get("access_token"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

/// Parse a `key="value"` directive out of a WWW-Authenticate header.
fn extract_directive(header: &str, key: &str) -> Option<String> {
    header.split(',').find_map(|directive| {
        let directive = directive.trim();
        let directive = directive
            .strip_prefix("Bearer ")
            .or_else(|| directive.strip_prefix("bearer "))
            .unwrap_or(directive);
        let (name, value) = directive.split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case(key)
            .then(|| value.trim().trim_matches('"').to_string())
    })
}

fn token_url(realm: &str, service: &str, scope: &str) -> Option<reqwest::Url> {
    let mut url = reqwest::Url::parse(realm).ok()?;
    url.query_pairs_mut()
        .append_pair("service", service)
        .append_pair("scope", scope);
    Some(url)
}

fn normalize_architecture(architecture: &str) -> &str {
    match architecture {
        "x86_64" | "x86-64" => "amd64",
        "aarch64" => "arm64",
        "i386" | "i686" => "386",
        other => other,
    }
}

/// From a manifest index, pick the digest matching this host's OS/architecture.
fn pick_platform_digest(index: &Value, platform: Option<&RegistryPlatform>) -> Option<String> {
    let host_arch = normalize_architecture(
        platform
            .map(|platform| platform.architecture.as_str())
            .unwrap_or(match std::env::consts::ARCH {
                "x86_64" => "amd64",
                "aarch64" => "arm64",
                "arm" => "arm",
                other => other,
            }),
    );
    let host_os = platform
        .map(|platform| platform.os.as_str())
        .unwrap_or("linux");
    let host_variant = platform.and_then(|platform| platform.variant.as_deref());
    let manifests = index.get("manifests")?.as_array()?;
    manifests
        .iter()
        .find(|m| {
            let is_attestation = m
                .get("annotations")
                .and_then(|annotations| annotations.get("vnd.docker.reference.type"))
                .and_then(Value::as_str)
                == Some("attestation-manifest");
            let p = m.get("platform");
            let arch = p
                .and_then(|p| p.get("architecture"))
                .and_then(|a| a.as_str());
            let os = p.and_then(|p| p.get("os")).and_then(|o| o.as_str());
            let variant = p.and_then(|p| p.get("variant")).and_then(Value::as_str);
            !is_attestation
                && arch == Some(host_arch)
                && os == Some(host_os)
                && host_variant.map_or(true, |expected| variant == Some(expected))
        })
        .and_then(|m| m.get("digest"))
        .and_then(|d| d.as_str())
        .map(|s| s.to_string())
}

/// GET a URL and parse the JSON body, optionally with a token and Accept header.
async fn fetch_json(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
    accept: Option<&str>,
    challenge: Option<(&str, Option<&DockerCredentials>)>,
) -> Result<Value> {
    fetch_json_with_digest(client, url, token, accept, challenge)
        .await
        .map(|(value, _)| value)
}

async fn fetch_json_with_digest(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
    accept: Option<&str>,
    challenge: Option<(&str, Option<&DockerCredentials>)>,
) -> Result<(Value, Option<String>)> {
    let build_request = |bearer: Option<&str>| {
        let mut request = client.get(url);
        if let Some(token) = bearer {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        if let Some(accept) = accept {
            request = request.header("Accept", accept);
        }
        request
    };
    let mut resp = send_with_retry(build_request(token))
        .await
        .context("registry request failed")?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        if let (Some((repository, credentials)), Some(header)) = (
            challenge,
            resp.headers()
                .get(reqwest::header::WWW_AUTHENTICATE)
                .and_then(|header| header.to_str().ok()),
        ) {
            let realm = extract_directive(header, "realm");
            let service = extract_directive(header, "service").unwrap_or_default();
            let scope = format!("repository:{repository}:pull");
            if let Some(url) = realm.and_then(|realm| token_url(&realm, &service, &scope)) {
                if let Some(retry_token) = request_token(client, url.as_str(), credentials).await {
                    resp = send_with_retry(build_request(Some(&retry_token)))
                        .await
                        .context("authenticated registry request failed")?;
                }
            }
        }
    }
    if !resp.status().is_success() {
        anyhow::bail!("registry returned {} for {url}", resp.status());
    }
    let digest = resp
        .headers()
        .get("docker-content-digest")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    Ok((read_json_limited(resp).await?, digest))
}

async fn send_with_retry(request: reqwest::RequestBuilder) -> Result<reqwest::Response> {
    let mut last_error = None;
    for attempt in 0..3u64 {
        let Some(next) = request.try_clone() else {
            return request.send().await.context("HTTP request failed");
        };
        match next.send().await {
            Ok(response)
                if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
                    || response.status().is_server_error() =>
            {
                if attempt == 2 {
                    return Ok(response);
                }
                let retry_after = response
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<u64>().ok())
                    .map(|seconds| Duration::from_secs(seconds.min(5)))
                    .unwrap_or_else(|| Duration::from_millis(250 * (1 << attempt)));
                tokio::time::sleep(retry_after).await;
            }
            Ok(response) => return Ok(response),
            Err(error) => {
                last_error = Some(error);
                tokio::time::sleep(Duration::from_millis(250 * (1 << attempt))).await;
            }
        }
    }
    Err(last_error
        .map(anyhow::Error::from)
        .unwrap_or_else(|| anyhow!("HTTP request failed after retries")))
}

async fn read_json_limited(response: reqwest::Response) -> Result<Value> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_JSON_BYTES as u64)
    {
        anyhow::bail!("HTTP JSON response exceeds {MAX_JSON_BYTES} bytes");
    }
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("reading HTTP response")?;
        if bytes.len().saturating_add(chunk.len()) > MAX_JSON_BYTES {
            anyhow::bail!("HTTP JSON response exceeds {MAX_JSON_BYTES} bytes");
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).context("parsing registry JSON")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_selection_skips_attestations_and_honors_variant() {
        let index = serde_json::json!({ "manifests": [
            { "digest": "sha256:att", "annotations": {
                "vnd.docker.reference.type": "attestation-manifest"
            }, "platform": { "os": "linux", "architecture": "arm" } },
            { "digest": "sha256:v6", "platform": {
                "os": "linux", "architecture": "arm", "variant": "v6"
            } },
            { "digest": "sha256:v7", "platform": {
                "os": "linux", "architecture": "arm", "variant": "v7"
            } }
        ] });
        let platform = RegistryPlatform {
            os: "linux".to_string(),
            architecture: "arm".to_string(),
            variant: Some("v7".to_string()),
        };
        assert_eq!(
            pick_platform_digest(&index, Some(&platform)).as_deref(),
            Some("sha256:v7")
        );
    }

    #[test]
    fn platform_selection_normalizes_docker_architecture_names() {
        let index = serde_json::json!({ "manifests": [
            { "digest": "sha256:amd", "platform": {
                "os": "linux", "architecture": "amd64"
            } }
        ] });
        let platform = RegistryPlatform {
            os: "linux".to_string(),
            architecture: "x86_64".to_string(),
            variant: None,
        };
        assert_eq!(
            pick_platform_digest(&index, Some(&platform)).as_deref(),
            Some("sha256:amd")
        );
    }

    #[test]
    fn token_url_preserves_existing_query_and_encodes_scope() {
        let url = token_url(
            "https://auth.example/token?audience=x",
            "registry",
            "repository:a/b:pull",
        )
        .unwrap();
        assert!(url.as_str().contains("audience=x"));
        assert!(url.as_str().contains("scope=repository%3Aa%2Fb%3Apull"));
    }
}
