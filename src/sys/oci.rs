use std::fs::{self, File};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, AUTHORIZATION, WWW_AUTHENTICATE};

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::oci::{parse_bearer_challenge, parse_oci_ref, select_platform_digest};
use crate::domain::ports::{IdGenerator, ImageConfig, ImageManifest, ImageStore, RegistryOps};
use crate::sys::id::RandomIdGenerator;

const MANIFEST_ACCEPT: &str = "\
    application/vnd.oci.image.manifest.v1+json, \
    application/vnd.oci.image.index.v1+json, \
    application/vnd.docker.distribution.manifest.v2+json, \
    application/vnd.docker.distribution.manifest.list.v2+json";

/// Concrete OCI Distribution Spec v2 registry client (`rustls`, blocking).
pub struct OciRegistryClient {
    root: PathBuf,
    ids: RandomIdGenerator,
}

impl OciRegistryClient {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            ids: RandomIdGenerator::new(),
        }
    }

    fn fetch_token(client: &Client, www_auth: &str) -> DomainResult<Option<String>> {
        let Some(ch) = parse_bearer_challenge(www_auth) else {
            return Ok(None);
        };
        let mut req = client.get(&ch.realm);
        let mut query = Vec::new();
        if let Some(svc) = ch.service {
            query.push(("service", svc));
        }
        if let Some(scope) = ch.scope {
            query.push(("scope", scope));
        }
        if !query.is_empty() {
            req = req.query(&query);
        }
        let resp = req
            .send()
            .map_err(|e| DomainError::System(format!("OCI token request failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(DomainError::PermissionDenied(format!(
                "OCI registry auth failed with HTTP {}",
                resp.status()
            )));
        }
        let json: serde_json::Value = resp
            .json()
            .map_err(|e| DomainError::System(format!("parse OCI token response: {e}")))?;
        let token = json
            .get("token")
            .or_else(|| json.get("access_token"))
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        Ok(token)
    }

    fn get_with_auth(
        client: &Client,
        url: &str,
        accept: Option<&str>,
        token: &mut Option<String>,
    ) -> DomainResult<reqwest::blocking::Response> {
        let send = |tok: &Option<String>| {
            let mut req = client.get(url);
            if let Some(a) = accept {
                req = req.header(ACCEPT, a);
            }
            if let Some(t) = tok {
                req = req.header(AUTHORIZATION, format!("Bearer {t}"));
            }
            req.send()
        };

        let resp = send(token).map_err(|e| DomainError::System(format!("HTTP GET {url}: {e}")))?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            if let Some(hdr) = resp
                .headers()
                .get(WWW_AUTHENTICATE)
                .and_then(|h| h.to_str().ok())
            {
                *token = Self::fetch_token(client, hdr)?;
                let retry = send(token)
                    .map_err(|e| DomainError::System(format!("HTTP GET {url} (authed): {e}")))?;
                return Ok(retry);
            }
        }
        Ok(resp)
    }
}

impl RegistryOps for OciRegistryClient {
    fn pull_image(
        &self,
        reference: &str,
        image_store: &dyn ImageStore,
    ) -> DomainResult<ImageManifest> {
        let oci_ref = parse_oci_ref(reference)?;
        let client = Client::builder()
            .build()
            .map_err(|e| DomainError::System(format!("build HTTP client: {e}")))?;

        let mut token: Option<String> = None;
        let manifest_url = format!(
            "https://{}/v2/{}/manifests/{}",
            oci_ref.registry, oci_ref.repository, oci_ref.tag
        );
        let resp = Self::get_with_auth(&client, &manifest_url, Some(MANIFEST_ACCEPT), &mut token)?;
        if !resp.status().is_success() {
            return Err(DomainError::NotFound(format!(
                "OCI manifest '{reference}' returned HTTP {}",
                resp.status()
            )));
        }

        let mut manifest_json: serde_json::Value = resp
            .json()
            .map_err(|e| DomainError::System(format!("parse OCI manifest: {e}")))?;

        // Resolve multi-arch manifest list / OCI index for host architecture.
        if manifest_json.get("manifests").is_some() {
            let target_arch = match std::env::consts::ARCH {
                "x86_64" => "amd64",
                "aarch64" => "arm64",
                other => other,
            };
            let digest = select_platform_digest(&manifest_json, target_arch).ok_or_else(|| {
                DomainError::NotFound(format!(
                    "no linux/{target_arch} manifest found for '{reference}'"
                ))
            })?;
            let sub_url = format!(
                "https://{}/v2/{}/manifests/{}",
                oci_ref.registry, oci_ref.repository, digest
            );
            let sub_resp =
                Self::get_with_auth(&client, &sub_url, Some(MANIFEST_ACCEPT), &mut token)?;
            if !sub_resp.status().is_success() {
                return Err(DomainError::System(format!(
                    "OCI platform manifest returned HTTP {}",
                    sub_resp.status()
                )));
            }
            manifest_json = sub_resp
                .json()
                .map_err(|e| DomainError::System(format!("parse platform manifest: {e}")))?;
        }

        let layer_entries = manifest_json
            .get("layers")
            .and_then(|l| l.as_array())
            .ok_or_else(|| DomainError::System("OCI manifest missing 'layers' array".into()))?;

        let tmp_dir = self
            .root
            .join("tmp")
            .join(format!("pull-{}", self.ids.next_id()));
        fs::create_dir_all(&tmp_dir)
            .map_err(|e| DomainError::System(format!("create pull tmp dir: {e}")))?;

        let mut layers = Vec::with_capacity(layer_entries.len());
        for (idx, layer) in layer_entries.iter().enumerate() {
            let digest = layer
                .get("digest")
                .and_then(|d| d.as_str())
                .ok_or_else(|| DomainError::System("OCI layer missing digest".into()))?;
            let blob_url = format!(
                "https://{}/v2/{}/blobs/{}",
                oci_ref.registry, oci_ref.repository, digest
            );
            let mut blob_resp = Self::get_with_auth(&client, &blob_url, None, &mut token)?;
            if !blob_resp.status().is_success() {
                let _ = fs::remove_dir_all(&tmp_dir);
                return Err(DomainError::System(format!(
                    "download layer {digest} failed: HTTP {}",
                    blob_resp.status()
                )));
            }
            let blob_path = tmp_dir.join(format!("layer-{idx}.tar.gz"));
            let mut file = File::create(&blob_path)
                .map_err(|e| DomainError::System(format!("create temp layer file: {e}")))?;
            blob_resp
                .copy_to(&mut file)
                .map_err(|e| DomainError::System(format!("write layer blob: {e}")))?;
            drop(file);

            let imported = image_store.import_tarball(&blob_path);
            let _ = fs::remove_file(&blob_path);
            let imported_digest = match imported {
                Ok(d) => d,
                Err(err) => {
                    let _ = fs::remove_dir_all(&tmp_dir);
                    return Err(err);
                }
            };
            layers.push(imported_digest);
        }
        let _ = fs::remove_dir_all(&tmp_dir);

        let created_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs().to_string())
            .unwrap_or_else(|_| "0".into());

        let manifest = ImageManifest {
            schema_version: 1,
            name: oci_ref.local_name,
            tag: oci_ref.tag,
            created_at,
            layers,
            config: ImageConfig::default(),
        };
        image_store.save_manifest(manifest.clone())?;
        Ok(manifest)
    }
}
