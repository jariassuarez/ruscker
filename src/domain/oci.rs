//! Pure OCI Distribution Spec v2 reference parsing, Bearer challenge parsing,
//! and multi-arch manifest index selection.

use crate::domain::error::{DomainError, DomainResult};

pub const DEFAULT_REGISTRY: &str = "registry-1.docker.io";

/// Parsed OCI image reference (`<registry>/<repository>:<tag>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OciImageRef {
    pub registry: String,
    pub repository: String,
    pub local_name: String,
    pub tag: String,
}

/// Parse an OCI reference like `alpine:3.21`, `library/alpine`, or `ghcr.io/org/app:v1`.
pub fn parse_oci_ref(raw: &str) -> DomainResult<OciImageRef> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DomainError::InvalidConfig(
            "OCI image reference must not be empty".into(),
        ));
    }

    // Split tag after the last '/' so registry ports (e.g. localhost:5000/app:v1) are preserved.
    let last_slash = trimmed.rfind('/');
    let (name_part, tag) = match trimmed.rfind(':') {
        Some(colon) if last_slash.map(|s| colon > s).unwrap_or(true) => {
            (&trimmed[..colon], &trimmed[colon + 1..])
        }
        _ => (trimmed, "latest"),
    };

    if name_part.is_empty() || tag.is_empty() {
        return Err(DomainError::InvalidConfig(format!(
            "invalid OCI image reference '{raw}'"
        )));
    }

    let (registry, repository) = match name_part.split_once('/') {
        Some((first, rest))
            if first.contains('.') || first.contains(':') || first == "localhost" =>
        {
            (first.to_string(), rest.to_string())
        }
        Some(_) => (DEFAULT_REGISTRY.to_string(), name_part.to_string()),
        None => (DEFAULT_REGISTRY.to_string(), format!("library/{name_part}")),
    };

    if repository.is_empty() || repository.contains("..") {
        return Err(DomainError::InvalidConfig(format!(
            "invalid OCI repository in '{raw}'"
        )));
    }

    let local_name = name_part.replace('/', "_");
    Ok(OciImageRef {
        registry,
        repository,
        local_name,
        tag: tag.to_string(),
    })
}

/// Parsed `WWW-Authenticate: Bearer realm="...",service="...",scope="..."` challenge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BearerChallenge {
    pub realm: String,
    pub service: Option<String>,
    pub scope: Option<String>,
}

/// Parse an HTTP `WWW-Authenticate` Bearer challenge header.
pub fn parse_bearer_challenge(header: &str) -> Option<BearerChallenge> {
    let rest = header.trim().strip_prefix("Bearer ")?;
    let mut realm = None;
    let mut service = None;
    let mut scope = None;

    for part in rest.split(',') {
        let Some((k, v)) = part.trim().split_once('=') else {
            continue;
        };
        let unquoted = v.trim().trim_matches('"').to_string();
        match k.trim() {
            "realm" => realm = Some(unquoted),
            "service" => service = Some(unquoted),
            "scope" => scope = Some(unquoted),
            _ => {}
        }
    }

    Some(BearerChallenge {
        realm: realm?,
        service,
        scope,
    })
}

/// Select the `linux/<target_arch>` manifest digest from an OCI Image Index or Docker Manifest List.
pub fn select_platform_digest(index_json: &serde_json::Value, target_arch: &str) -> Option<String> {
    let manifests = index_json.get("manifests")?.as_array()?;
    for entry in manifests {
        let os = entry
            .get("platform")
            .and_then(|p| p.get("os"))
            .and_then(|v| v.as_str());
        let arch = entry
            .get("platform")
            .and_then(|p| p.get("architecture"))
            .and_then(|v| v.as_str());
        if os == Some("linux") && arch == Some(target_arch) {
            if let Some(digest) = entry.get("digest").and_then(|d| d.as_str()) {
                return Some(digest.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{parse_bearer_challenge, parse_oci_ref, select_platform_digest, DEFAULT_REGISTRY};

    #[test]
    fn parses_docker_hub_and_custom_registry_refs() {
        let r1 = parse_oci_ref("alpine:3.21").unwrap();
        assert_eq!(r1.registry, DEFAULT_REGISTRY);
        assert_eq!(r1.repository, "library/alpine");
        assert_eq!(r1.tag, "3.21");

        let r2 = parse_oci_ref("ghcr.io/org/app:v2").unwrap();
        assert_eq!(r2.registry, "ghcr.io");
        assert_eq!(r2.repository, "org/app");
        assert_eq!(r2.tag, "v2");

        let r3 = parse_oci_ref("localhost:5000/myimg").unwrap();
        assert_eq!(r3.registry, "localhost:5000");
        assert_eq!(r3.repository, "myimg");
        assert_eq!(r3.tag, "latest");

        assert!(parse_oci_ref("").is_err());
    }

    #[test]
    fn parses_www_authenticate_bearer_challenge() {
        let hdr = r#"Bearer realm="https://auth.docker.io/token",service="registry.docker.io",scope="repository:library/alpine:pull""#;
        let ch = parse_bearer_challenge(hdr).unwrap();
        assert_eq!(ch.realm, "https://auth.docker.io/token");
        assert_eq!(ch.service.as_deref(), Some("registry.docker.io"));
        assert_eq!(ch.scope.as_deref(), Some("repository:library/alpine:pull"));
    }

    #[test]
    fn selects_matching_linux_platform_from_manifest_index() {
        let idx = serde_json::json!({
            "manifests": [
                { "digest": "sha256:arm", "platform": { "os": "linux", "architecture": "arm64" } },
                { "digest": "sha256:x86", "platform": { "os": "linux", "architecture": "amd64" } }
            ]
        });
        assert_eq!(
            select_platform_digest(&idx, "amd64").as_deref(),
            Some("sha256:x86")
        );
        assert_eq!(
            select_platform_digest(&idx, "arm64").as_deref(),
            Some("sha256:arm")
        );
    }
}
