use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::ports::{ImageConfig, ImageManifest, ImageStore, NodeStore};

const MAX_REF_PART_LEN: usize = 64;

/// Parsed `<name>:<tag>` image reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    pub name: String,
    pub tag: String,
}

impl ImageRef {
    pub fn canonical(&self) -> String {
        format!("{}:{}", self.name, self.tag)
    }
}

/// Parse `<name>[:<tag>]`, defaulting tag to `latest` when omitted.
pub fn parse_image_ref(reference: &str) -> DomainResult<ImageRef> {
    if reference.is_empty() {
        return Err(DomainError::InvalidConfig(
            "image reference must not be empty".into(),
        ));
    }

    let mut parts = reference.split(':');
    let name = parts.next().unwrap_or_default();
    let tag = parts.next().unwrap_or("latest");
    if parts.next().is_some() {
        return Err(DomainError::InvalidConfig(format!(
            "invalid image reference '{reference}': too many ':' separators"
        )));
    }

    validate_ref_part(name, "image name")?;
    validate_ref_part(tag, "image tag")?;

    Ok(ImageRef {
        name: name.to_string(),
        tag: tag.to_string(),
    })
}

fn validate_ref_part(value: &str, label: &str) -> DomainResult<()> {
    if value.is_empty() || value.len() > MAX_REF_PART_LEN {
        return Err(DomainError::InvalidConfig(format!(
            "{label} must be 1..={MAX_REF_PART_LEN} characters"
        )));
    }
    let mut chars = value.chars();
    let first_ok = chars
        .next()
        .map(|c| c.is_ascii_alphanumeric())
        .unwrap_or(false);
    let rest_ok = chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if !first_ok || !rest_ok || value.contains("..") {
        return Err(DomainError::InvalidConfig(format!(
            "{label} '{value}' contains invalid characters"
        )));
    }
    Ok(())
}

/// Format bottom-to-top `lower_dirs` into top-to-bottom `overlayfs` `lowerdir` option string.
pub fn format_overlay_lowerdir(lower_dirs: &[PathBuf]) -> DomainResult<String> {
    if lower_dirs.is_empty() {
        return Err(DomainError::InvalidConfig(
            "overlayfs requires at least one lower layer".into(),
        ));
    }
    let formatted: Vec<String> = lower_dirs
        .iter()
        .rev()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    Ok(formatted.join(":"))
}

/// Domain service for local image import, listing, and reference-checked removal.
pub struct ImageManager<IS, NS> {
    images: Arc<IS>,
    nodes: Arc<NS>,
}

impl<IS, NS> ImageManager<IS, NS>
where
    IS: ImageStore,
    NS: NodeStore,
{
    pub fn new(images: Arc<IS>, nodes: Arc<NS>) -> Self {
        Self { images, nodes }
    }

    pub fn import_image(&self, tarball: &Path, reference: &str) -> DomainResult<ImageManifest> {
        if tarball.as_os_str().is_empty() {
            return Err(DomainError::InvalidConfig(
                "tarball path must not be empty".into(),
            ));
        }
        let img_ref = parse_image_ref(reference)?;
        let digest = self.images.import_tarball(tarball)?;
        let created_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs().to_string())
            .unwrap_or_else(|_| "0".into());

        let manifest = ImageManifest {
            schema_version: 1,
            name: img_ref.name,
            tag: img_ref.tag,
            created_at,
            layers: vec![digest],
            config: ImageConfig::default(),
        };
        self.images.save_manifest(manifest.clone())?;
        Ok(manifest)
    }

    pub fn list_images(&self) -> DomainResult<Vec<ImageManifest>> {
        self.images.list_manifests()
    }

    pub fn remove_image(&self, reference: &str, force: bool) -> DomainResult<String> {
        let img_ref = parse_image_ref(reference)?;
        let canonical = img_ref.canonical();

        if !force {
            let nodes = self.nodes.list()?;
            if nodes.iter().any(|n| n.image.as_deref() == Some(&canonical)) {
                return Err(DomainError::InvalidState(format!(
                    "image '{canonical}' is in use by an existing node (use force to remove)"
                )));
            }
        }

        let removed = self.images.delete_manifest(&img_ref.name, &img_ref.tag)?;
        let remaining = self.images.list_manifests()?;
        let active_layers: HashSet<&str> = remaining
            .iter()
            .flat_map(|m| m.layers.iter().map(String::as_str))
            .collect();

        for layer in &removed.layers {
            if !active_layers.contains(layer.as_str()) {
                self.images.delete_layer(layer)?;
            }
        }

        Ok(canonical)
    }

    /// Commits a node's writable layer (overlayfs `upper` or raw `rootfs`) as a new local image.
    pub fn commit_node(
        &self,
        id_or_name: &str,
        reference: &str,
        state_root: &Path,
    ) -> DomainResult<ImageManifest> {
        let img_ref = parse_image_ref(reference)?;
        let node = self.nodes.get(id_or_name)?;

        let (mut layers, src_dir) = if node.overlay_mounted {
            let base_layers = match node.image.as_deref() {
                Some(raw) => {
                    let base_ref = parse_image_ref(raw)?;
                    self.images
                        .get_manifest(&base_ref.name, &base_ref.tag)?
                        .layers
                }
                None => Vec::new(),
            };
            let upper = state_root
                .join("containers")
                .join(&node.node_id)
                .join("upper");
            (base_layers, upper)
        } else {
            (Vec::new(), node.rootfs.clone())
        };

        let new_digest = self.images.import_directory(&src_dir)?;
        layers.push(new_digest);

        let created_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs().to_string())
            .unwrap_or_else(|_| "0".into());

        let manifest = ImageManifest {
            schema_version: 1,
            name: img_ref.name,
            tag: img_ref.tag,
            created_at,
            layers,
            config: ImageConfig {
                cmd: node.command,
                env: node.env,
                workdir: node.workdir.to_string_lossy().into_owned(),
            },
        };
        self.images.save_manifest(manifest.clone())?;
        Ok(manifest)
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::{HashMap, HashSet};
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use crate::domain::error::{DomainError, DomainResult};
    use crate::domain::ports::{ImageManifest, ImageStore, OverlayOps};

    #[derive(Default)]
    pub struct InMemoryImageStore {
        pub manifests: Mutex<HashMap<(String, String), ImageManifest>>,
        pub layers: Mutex<HashSet<String>>,
        pub next_digest: Mutex<String>,
    }

    impl InMemoryImageStore {
        pub fn with_digest(digest: &str) -> Self {
            Self {
                manifests: Mutex::new(HashMap::new()),
                layers: Mutex::new(HashSet::new()),
                next_digest: Mutex::new(digest.to_string()),
            }
        }
    }

    impl ImageStore for InMemoryImageStore {
        fn import_tarball(&self, _tarball: &Path) -> DomainResult<String> {
            let digest = self.next_digest.lock().unwrap().clone();
            self.layers.lock().unwrap().insert(digest.clone());
            Ok(digest)
        }

        fn save_manifest(&self, manifest: ImageManifest) -> DomainResult<()> {
            self.manifests
                .lock()
                .unwrap()
                .insert((manifest.name.clone(), manifest.tag.clone()), manifest);
            Ok(())
        }

        fn get_manifest(&self, name: &str, tag: &str) -> DomainResult<ImageManifest> {
            self.manifests
                .lock()
                .unwrap()
                .get(&(name.to_string(), tag.to_string()))
                .cloned()
                .ok_or_else(|| DomainError::NotFound(format!("image '{name}:{tag}' not found")))
        }

        fn list_manifests(&self) -> DomainResult<Vec<ImageManifest>> {
            let mut items: Vec<_> = self.manifests.lock().unwrap().values().cloned().collect();
            items.sort_by(|a, b| (&a.name, &a.tag).cmp(&(&b.name, &b.tag)));
            Ok(items)
        }

        fn delete_manifest(&self, name: &str, tag: &str) -> DomainResult<ImageManifest> {
            self.manifests
                .lock()
                .unwrap()
                .remove(&(name.to_string(), tag.to_string()))
                .ok_or_else(|| DomainError::NotFound(format!("image '{name}:{tag}' not found")))
        }

        fn delete_layer(&self, digest: &str) -> DomainResult<()> {
            self.layers.lock().unwrap().remove(digest);
            Ok(())
        }

        fn layer_path(&self, digest: &str) -> PathBuf {
            let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
            PathBuf::from(format!("/fake/layers/{hex}"))
        }
    }

    #[derive(Default)]
    pub struct FakeOverlayOps {
        pub mounted: Mutex<HashMap<String, Vec<PathBuf>>>,
        pub fail_mount: Mutex<bool>,
    }

    impl OverlayOps for FakeOverlayOps {
        fn mount_overlay(&self, node_id: &str, lower_dirs: &[PathBuf]) -> DomainResult<PathBuf> {
            if *self.fail_mount.lock().unwrap() {
                return Err(DomainError::System("overlay mount failed".into()));
            }
            self.mounted
                .lock()
                .unwrap()
                .insert(node_id.to_string(), lower_dirs.to_vec());
            Ok(PathBuf::from(format!("/fake/containers/{node_id}/merged")))
        }

        fn unmount_overlay(&self, node_id: &str) -> DomainResult<()> {
            self.mounted.lock().unwrap().remove(node_id);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use super::test_support::InMemoryImageStore;
    use super::{format_overlay_lowerdir, parse_image_ref, ImageManager};
    use crate::domain::error::DomainError;
    use crate::domain::node::test_support::InMemoryStore;
    use crate::domain::ports::{NodeRecord, NodeStatus, NodeStore};

    #[test]
    fn parses_valid_image_refs_and_rejects_invalid() {
        let r1 = parse_image_ref("alpine:3.24").unwrap();
        assert_eq!(r1.name, "alpine");
        assert_eq!(r1.tag, "3.24");

        let r2 = parse_image_ref("alpine").unwrap();
        assert_eq!(r2.name, "alpine");
        assert_eq!(r2.tag, "latest");

        assert!(matches!(
            parse_image_ref(""),
            Err(DomainError::InvalidConfig(_))
        ));
        assert!(matches!(
            parse_image_ref("../evil:tag"),
            Err(DomainError::InvalidConfig(_))
        ));
        assert!(matches!(
            parse_image_ref("alpine:a:b"),
            Err(DomainError::InvalidConfig(_))
        ));
    }

    #[test]
    fn formats_overlay_lowerdir_top_to_bottom() {
        let dirs = vec![
            PathBuf::from("/layers/base"),
            PathBuf::from("/layers/mid"),
            PathBuf::from("/layers/top"),
        ];
        assert_eq!(
            format_overlay_lowerdir(&dirs).unwrap(),
            "/layers/top:/layers/mid:/layers/base"
        );
        assert!(matches!(
            format_overlay_lowerdir(&[]),
            Err(DomainError::InvalidConfig(_))
        ));
    }

    #[test]
    fn import_list_and_remove_image_respects_node_and_layer_refs() {
        let img_store = Arc::new(InMemoryImageStore::with_digest("sha256:aaaa"));
        let node_store = Arc::new(InMemoryStore::default());
        let mgr = ImageManager::new(img_store.clone(), node_store.clone());

        let m1 = mgr
            .import_image(Path::new("/tmp/a.tar.gz"), "alpine:3.24")
            .unwrap();
        assert_eq!(m1.name, "alpine");
        assert_eq!(m1.tag, "3.24");
        assert_eq!(m1.layers, vec!["sha256:aaaa"]);

        // Second tag sharing the same layer
        mgr.import_image(Path::new("/tmp/a.tar.gz"), "alpine:latest")
            .unwrap();
        assert_eq!(mgr.list_images().unwrap().len(), 2);

        // Node referencing alpine:3.24 blocks non-forced removal
        node_store
            .insert(NodeRecord {
                node_id: "n1".into(),
                name: "box1".into(),
                hostname: "box1".into(),
                rootfs: PathBuf::from("/fake/merged"),
                image: Some("alpine:3.24".into()),
                overlay_mounted: true,
                limits: Default::default(),
                security: Default::default(),
                command: vec!["/bin/sh".into()],
                env: vec![],
                workdir: PathBuf::from("/"),
                mounts: vec![],
                status: NodeStatus::Running,
                pid: Some(100),
                exit_code: None,
            })
            .unwrap();

        assert!(matches!(
            mgr.remove_image("alpine:3.24", false),
            Err(DomainError::InvalidState(_))
        ));

        // Force removal removes manifest, but keeps shared layer used by alpine:latest
        mgr.remove_image("alpine:3.24", true).unwrap();
        assert!(img_store.layers.lock().unwrap().contains("sha256:aaaa"));

        // Removing the last referencing image prunes the layer
        mgr.remove_image("alpine:latest", false).unwrap();
        assert!(!img_store.layers.lock().unwrap().contains("sha256:aaaa"));
    }
}
