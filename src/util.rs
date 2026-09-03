//! Small pure helpers, kept free of I/O so they are easy to unit-test.

use humansize::{format_size, DECIMAL};

/// Format a byte count as a short human-readable string (e.g. `1.5 GB`).
pub fn format_bytes(bytes: i64) -> String {
    if bytes < 0 {
        return "-".to_string();
    }
    format_size(bytes as u64, DECIMAL)
}

/// Format a past timestamp as a short relative string (e.g. `3h ago`).
pub fn format_relative(dt: chrono::DateTime<chrono::Utc>) -> String {
    let secs = chrono::Utc::now().signed_duration_since(dt).num_seconds();
    if secs < 0 {
        let future = secs.unsigned_abs();
        return if future < 60 {
            format!("in {future}s")
        } else if future < 3600 {
            format!("in {}m", future / 60)
        } else if future < 86_400 {
            format!("in {}h", future / 3600)
        } else {
            format!("in {}d", future / 86_400)
        };
    }
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

/// Strip ANSI escape sequences and stray control characters from a line so it
/// renders cleanly in the TUI (container logs often contain color codes and
/// carriage returns that otherwise corrupt the display).
pub fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.peek() {
                // CSI sequence: consume until a final byte in 0x40..=0x7E.
                Some('[') => {
                    chars.next();
                    while let Some(&c2) = chars.peek() {
                        chars.next();
                        if ('@'..='~').contains(&c2) {
                            break;
                        }
                    }
                }
                // OSC sequence: consume until BEL or String Terminator.
                Some(']') => {
                    chars.next();
                    while let Some(&c2) = chars.peek() {
                        chars.next();
                        if c2 == '\u{7}' || (c2 == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\t' => out.push(' '),
            '\r' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// A parsed OCI image reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    pub registry: String,
    pub repository: String,
    pub tag: String,
    pub digest: Option<String>,
}

impl ImageRef {
    /// Validate and parse an image reference used for registry operations.
    pub fn try_parse(reference: &str) -> anyhow::Result<Self> {
        if reference.is_empty()
            || reference.chars().any(char::is_whitespace)
            || reference.chars().any(char::is_control)
        {
            anyhow::bail!("image reference must be non-empty and contain no whitespace");
        }
        if reference.matches('@').count() > 1 {
            anyhow::bail!("image reference contains multiple digest separators");
        }
        let (name, digest) = reference
            .split_once('@')
            .map_or((reference, None), |(name, digest)| (name, Some(digest)));
        if name.is_empty() || name.split('/').any(str::is_empty) {
            anyhow::bail!("image reference contains an empty name component");
        }
        let last = name.rsplit('/').next().unwrap_or_default();
        if last.ends_with(':') {
            anyhow::bail!("image reference contains an empty tag");
        }
        if let Some(digest) = digest {
            let (algorithm, encoded) = digest
                .split_once(':')
                .ok_or_else(|| anyhow::anyhow!("image digest must be algorithm:encoded"))?;
            if algorithm.is_empty()
                || !algorithm.chars().all(|character| {
                    character.is_ascii_alphanumeric() || "+._-".contains(character)
                })
                || encoded.is_empty()
                || !encoded
                    .chars()
                    .all(|character| character.is_ascii_hexdigit())
                || (algorithm.eq_ignore_ascii_case("sha256") && encoded.len() != 64)
            {
                anyhow::bail!("image reference contains an invalid digest");
            }
        }
        Ok(Self::parse(reference))
    }

    /// Parse an image reference like `ghcr.io/owner/app:1.2` or `redis`.
    ///
    /// Applies Docker Hub normalization: bare names get the `library/` prefix
    /// and the `index.docker.io` registry; a missing tag defaults to `latest`.
    pub fn parse(reference: &str) -> Self {
        // Split off digest if present (`repo@sha256:...`) — tag/digest both dropped for repo.
        let (ref_no_digest, digest) = match reference.split_once('@') {
            Some((r, d)) => (r, (!d.is_empty()).then(|| d.to_string())),
            None => (reference, None),
        };

        // Determine registry vs repository by inspecting the first path segment.
        // A registry host is only possible when the reference contains a `/`;
        // otherwise a `:` belongs to the tag (e.g. `postgres:17-alpine`).
        let first_segment = ref_no_digest.split('/').next().unwrap_or("");
        let has_registry = ref_no_digest.contains('/')
            && (first_segment.contains('.')
                || first_segment.contains(':')
                || first_segment == "localhost");

        let (registry, remainder) = if has_registry {
            let (reg, rest) = ref_no_digest.split_once('/').unwrap_or((first_segment, ""));
            (reg.to_string(), rest.to_string())
        } else {
            ("index.docker.io".to_string(), ref_no_digest.to_string())
        };

        // Split repository:tag on the LAST segment only (registry may contain a port colon).
        let (repository, tag) = match remainder.rsplit_once(':') {
            // Guard against the colon belonging to a path (it never should after split above).
            Some((repo, tag)) if !tag.contains('/') => (repo.to_string(), tag.to_string()),
            _ => (remainder.clone(), "latest".to_string()),
        };

        // Docker Hub official images need the library/ prefix.
        let repository = if registry == "index.docker.io" && !repository.contains('/') {
            format!("library/{repository}")
        } else {
            repository
        };

        ImageRef {
            registry,
            repository,
            tag,
            digest,
        }
    }

    /// Manifest selector used for registry requests: a pinned digest wins over a tag.
    pub fn manifest_reference(&self) -> &str {
        self.digest.as_deref().unwrap_or(&self.tag)
    }

    /// Best-guess GitHub `owner/repo` for changelog lookup.
    ///
    /// - `ghcr.io/owner/repo` -> `owner/repo`
    /// - `library/redis` -> `redis/redis`
    /// - `owner/app` -> `owner/app`
    pub fn guess_github_repo(&self) -> Option<String> {
        if self.registry == "ghcr.io" {
            return Some(self.repository.clone());
        }
        if let Some(name) = self.repository.strip_prefix("library/") {
            return Some(format!("{name}/{name}"));
        }
        if self.repository.contains('/') {
            return Some(self.repository.clone());
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bare_official_image() {
        let r = ImageRef::parse("redis");
        assert_eq!(r.registry, "index.docker.io");
        assert_eq!(r.repository, "library/redis");
        assert_eq!(r.tag, "latest");
    }

    #[test]
    fn parses_bare_official_image_with_tag() {
        // Regression: the tag colon must not be mistaken for a registry port.
        let r = ImageRef::parse("postgres:17-alpine");
        assert_eq!(r.registry, "index.docker.io");
        assert_eq!(r.repository, "library/postgres");
        assert_eq!(r.tag, "17-alpine");
    }

    #[test]
    fn parses_user_image_with_tag() {
        let r = ImageRef::parse("grafana/grafana:10.2.0");
        assert_eq!(r.registry, "index.docker.io");
        assert_eq!(r.repository, "grafana/grafana");
        assert_eq!(r.tag, "10.2.0");
    }

    #[test]
    fn parses_ghcr_with_registry() {
        let r = ImageRef::parse("ghcr.io/owner/app:1.2.3");
        assert_eq!(r.registry, "ghcr.io");
        assert_eq!(r.repository, "owner/app");
        assert_eq!(r.tag, "1.2.3");
    }

    #[test]
    fn parses_registry_with_port() {
        let r = ImageRef::parse("localhost:5000/team/app:dev");
        assert_eq!(r.registry, "localhost:5000");
        assert_eq!(r.repository, "team/app");
        assert_eq!(r.tag, "dev");
    }

    #[test]
    fn preserves_digest_manifest_reference() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let r = ImageRef::try_parse(&format!("ghcr.io/owner/app@{digest}")).unwrap();
        assert_eq!(r.digest.as_deref(), Some(digest.as_str()));
        assert_eq!(r.manifest_reference(), digest);
    }

    #[test]
    fn rejects_malformed_image_references() {
        for reference in [
            "",
            "repo:",
            "repo@",
            "repo//image",
            "repo@@sha256:abc",
            "repo name:latest",
            "repo@sha256:abc",
        ] {
            assert!(
                ImageRef::try_parse(reference).is_err(),
                "accepted {reference:?}"
            );
        }
    }

    #[test]
    fn guesses_github_repo() {
        assert_eq!(
            ImageRef::parse("ghcr.io/owner/app:1").guess_github_repo(),
            Some("owner/app".to_string())
        );
        assert_eq!(
            ImageRef::parse("redis").guess_github_repo(),
            Some("redis/redis".to_string())
        );
    }

    #[test]
    fn formats_bytes_readably() {
        assert_eq!(format_bytes(0), "0 B");
        assert!(format_bytes(1_500_000_000).contains("GB"));
    }

    #[test]
    fn strips_ansi_and_control_chars() {
        assert_eq!(strip_ansi("\u{1b}[31mred\u{1b}[0m"), "red");
        assert_eq!(strip_ansi("a\rb"), "ab");
        assert_eq!(strip_ansi("tab\tsep"), "tab sep");
        assert_eq!(strip_ansi("plain"), "plain");
        assert_eq!(strip_ansi("a\u{1b}]0;title\u{1b}\\b"), "ab");
    }
}
