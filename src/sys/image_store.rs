use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use tar::Archive;

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::ports::{ImageManifest, ImageStore};

/// Filesystem-backed content-addressed image layer & manifest store.
///
/// Layout:
/// - `<root>/images/manifests/<name>_<tag>.json`
/// - `<root>/images/layers/<sha256_hex>/`
pub struct FsImageStore {
    manifests_dir: PathBuf,
    layers_dir: PathBuf,
    lock: Mutex<()>,
}

impl FsImageStore {
    pub fn new(root: &Path) -> DomainResult<Self> {
        let manifests_dir = root.join("images").join("manifests");
        let layers_dir = root.join("images").join("layers");
        fs::create_dir_all(&manifests_dir)
            .map_err(|e| DomainError::System(format!("create manifests dir: {e}")))?;
        fs::create_dir_all(&layers_dir)
            .map_err(|e| DomainError::System(format!("create layers dir: {e}")))?;
        Ok(Self {
            manifests_dir,
            layers_dir,
            lock: Mutex::new(()),
        })
    }

    fn manifest_path(&self, name: &str, tag: &str) -> PathBuf {
        self.manifests_dir.join(format!("{name}_{tag}.json"))
    }
}

impl ImageStore for FsImageStore {
    fn import_tarball(&self, tarball: &Path) -> DomainResult<String> {
        if !tarball.is_file() {
            return Err(DomainError::NotFound(format!(
                "tarball not found: {}",
                tarball.display()
            )));
        }

        let digest_hex = sha256_file(tarball)?;
        let digest = format!("sha256:{digest_hex}");
        let dest = self.layers_dir.join(&digest_hex);

        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;

        // Content-addressed deduplication: reuse existing extracted layer.
        if dest.is_dir() {
            return Ok(digest);
        }

        let tmp_dest = self.layers_dir.join(format!(".{digest_hex}.tmp"));
        if tmp_dest.exists() {
            let _ = fs::remove_dir_all(&tmp_dest);
        }
        fs::create_dir_all(&tmp_dest)
            .map_err(|e| DomainError::System(format!("create temp layer dir: {e}")))?;

        let extract_res = extract_tar_safely(tarball, &tmp_dest);
        if let Err(err) = extract_res {
            let _ = fs::remove_dir_all(&tmp_dest);
            return Err(err);
        }

        fs::rename(&tmp_dest, &dest)
            .map_err(|e| DomainError::System(format!("commit layer dir: {e}")))?;

        Ok(digest)
    }

    fn import_directory(&self, dir: &Path) -> DomainResult<String> {
        if !dir.is_dir() {
            return Err(DomainError::NotFound(format!(
                "layer directory not found: {}",
                dir.display()
            )));
        }
        let tmp_tar = self.layers_dir.join(format!(
            ".commit-{}-{}.tar",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let build_res = (|| -> DomainResult<()> {
            let file = File::create(&tmp_tar)
                .map_err(|e| DomainError::System(format!("create commit tar: {e}")))?;
            let mut builder = tar::Builder::new(file);
            builder.follow_symlinks(false);
            builder
                .append_dir_all(".", dir)
                .map_err(|e| DomainError::System(format!("pack commit layer: {e}")))?;
            builder
                .finish()
                .map_err(|e| DomainError::System(format!("finish commit tar: {e}")))?;
            Ok(())
        })();
        if let Err(err) = build_res {
            let _ = fs::remove_file(&tmp_tar);
            return Err(err);
        }
        let res = self.import_tarball(&tmp_tar);
        let _ = fs::remove_file(&tmp_tar);
        res
    }

    fn save_manifest(&self, manifest: ImageManifest) -> DomainResult<()> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;

        let final_path = self.manifest_path(&manifest.name, &manifest.tag);
        let tmp_path = self
            .manifests_dir
            .join(format!(".{}_{}.json.tmp", manifest.name, manifest.tag));
        let payload = serde_json::to_vec_pretty(&manifest)
            .map_err(|e| DomainError::System(format!("serialize manifest: {e}")))?;

        let mut f = File::create(&tmp_path)
            .map_err(|e| DomainError::System(format!("create temp manifest: {e}")))?;
        f.write_all(&payload)
            .map_err(|e| DomainError::System(format!("write temp manifest: {e}")))?;
        f.sync_all()
            .map_err(|e| DomainError::System(format!("fsync temp manifest: {e}")))?;
        fs::rename(&tmp_path, &final_path)
            .map_err(|e| DomainError::System(format!("commit manifest: {e}")))?;
        Ok(())
    }

    fn get_manifest(&self, name: &str, tag: &str) -> DomainResult<ImageManifest> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        let path = self.manifest_path(name, tag);
        if !path.is_file() {
            return Err(DomainError::NotFound(format!(
                "image '{name}:{tag}' not found"
            )));
        }
        let bytes =
            fs::read(&path).map_err(|e| DomainError::System(format!("read manifest: {e}")))?;
        serde_json::from_slice(&bytes)
            .map_err(|e| DomainError::System(format!("corrupt manifest: {e}")))
    }

    fn list_manifests(&self) -> DomainResult<Vec<ImageManifest>> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        let entries = fs::read_dir(&self.manifests_dir)
            .map_err(|e| DomainError::System(format!("read manifests dir: {e}")))?;
        let mut manifests = Vec::new();
        for entry in entries {
            let path = entry
                .map_err(|e| DomainError::System(format!("read manifest entry: {e}")))?
                .path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let bytes =
                fs::read(&path).map_err(|e| DomainError::System(format!("read manifest: {e}")))?;
            let m: ImageManifest = serde_json::from_slice(&bytes)
                .map_err(|e| DomainError::System(format!("corrupt manifest: {e}")))?;
            manifests.push(m);
        }
        manifests.sort_by(|a, b| (&a.name, &a.tag).cmp(&(&b.name, &b.tag)));
        Ok(manifests)
    }

    fn delete_manifest(&self, name: &str, tag: &str) -> DomainResult<ImageManifest> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        let path = self.manifest_path(name, tag);
        if !path.is_file() {
            return Err(DomainError::NotFound(format!(
                "image '{name}:{tag}' not found"
            )));
        }
        let bytes =
            fs::read(&path).map_err(|e| DomainError::System(format!("read manifest: {e}")))?;
        let manifest: ImageManifest = serde_json::from_slice(&bytes)
            .map_err(|e| DomainError::System(format!("corrupt manifest: {e}")))?;
        fs::remove_file(&path).map_err(|e| DomainError::System(format!("remove manifest: {e}")))?;
        Ok(manifest)
    }

    fn delete_layer(&self, digest: &str) -> DomainResult<()> {
        let _guard = self
            .lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        let path = self.layer_path(digest);
        if path.exists() {
            fs::remove_dir_all(&path)
                .map_err(|e| DomainError::System(format!("remove layer dir: {e}")))?;
        }
        Ok(())
    }

    fn layer_path(&self, digest: &str) -> PathBuf {
        let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
        self.layers_dir.join(hex)
    }
}

fn sha256_file(path: &Path) -> DomainResult<String> {
    let mut file =
        File::open(path).map_err(|e| DomainError::System(format!("open tarball: {e}")))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| DomainError::System(format!("hash tarball: {e}")))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn is_gzip(path: &Path) -> DomainResult<bool> {
    let mut f = File::open(path).map_err(|e| DomainError::System(format!("open tarball: {e}")))?;
    let mut magic = [0u8; 2];
    let n = f
        .read(&mut magic)
        .map_err(|e| DomainError::System(format!("read tarball header: {e}")))?;
    Ok(n == 2 && magic == [0x1f, 0x8b])
}

fn extract_tar_safely(tarball: &Path, dest: &Path) -> DomainResult<()> {
    let gz = is_gzip(tarball)?;
    let file =
        File::open(tarball).map_err(|e| DomainError::System(format!("open tarball: {e}")))?;
    if gz {
        extract_archive(Archive::new(GzDecoder::new(file)), dest)
    } else {
        extract_archive(Archive::new(file), dest)
    }
}

fn extract_archive<R: Read>(mut archive: Archive<R>, dest: &Path) -> DomainResult<()> {
    archive.set_preserve_permissions(true);
    let entries = archive
        .entries()
        .map_err(|e| DomainError::InvalidConfig(format!("invalid tar archive: {e}")))?;

    for entry in entries {
        let mut entry =
            entry.map_err(|e| DomainError::InvalidConfig(format!("corrupt tar entry: {e}")))?;
        let rel_path = entry
            .path()
            .map_err(|e| DomainError::InvalidConfig(format!("invalid tar entry path: {e}")))?
            .into_owned();

        if rel_path.is_absolute()
            || rel_path
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(DomainError::InvalidConfig(format!(
                "tar entry '{}' escapes destination directory",
                rel_path.display()
            )));
        }

        entry
            .unpack_in(dest)
            .map_err(|e| DomainError::System(format!("unpack '{}': {e}", rel_path.display())))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::io::Write;

    use flate2::write::GzEncoder;
    use flate2::Compression;
    use tar::{Builder, Header};

    use super::FsImageStore;
    use crate::domain::error::DomainError;
    use crate::domain::ports::{IdGenerator, ImageStore};
    use crate::sys::id::RandomIdGenerator;

    #[test]
    fn imports_gzip_tarball_deduplicates_and_rejects_path_traversal() {
        let uid = RandomIdGenerator::new().next_id();
        let root = std::env::temp_dir().join(format!("ruscker-img-test-{uid}"));
        fs::create_dir_all(&root).unwrap();

        let store = FsImageStore::new(&root).unwrap();

        // Build a valid .tar.gz
        let valid_tar = root.join("valid.tar.gz");
        {
            let file = File::create(&valid_tar).unwrap();
            let enc = GzEncoder::new(file, Compression::default());
            let mut builder = Builder::new(enc);
            let data = b"hello ruscker\n";
            let mut header = Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, "etc/hello.txt", &data[..])
                .unwrap();
            builder.into_inner().unwrap().finish().unwrap();
        }

        let d1 = store.import_tarball(&valid_tar).unwrap();
        let d2 = store.import_tarball(&valid_tar).unwrap();
        assert_eq!(d1, d2);
        assert!(d1.starts_with("sha256:"));
        let extracted = store.layer_path(&d1).join("etc/hello.txt");
        assert_eq!(fs::read_to_string(extracted).unwrap(), "hello ruscker\n");

        // Build a malicious tar containing `../escape.txt`
        let evil_tar = root.join("evil.tar");
        {
            let mut file = File::create(&evil_tar).unwrap();
            let mut header = Header::new_gnu();
            let data = b"pwned";
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            // Write raw path bytes bypassing tar::Builder's own check
            let path_bytes = b"../escape.txt";
            header.as_gnu_mut().unwrap().name[..path_bytes.len()].copy_from_slice(path_bytes);
            header.set_cksum();
            file.write_all(header.as_bytes()).unwrap();
            file.write_all(data).unwrap();
            // Pad to 512-byte boundary + two zero blocks
            let pad = vec![0u8; (512 - data.len()) + 1024];
            file.write_all(&pad).unwrap();
        }

        let err = store.import_tarball(&evil_tar).unwrap_err();
        assert!(matches!(err, DomainError::InvalidConfig(_)));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn commit_node_snapshots_upperdir_into_layered_image() {
        use std::sync::Arc;

        use crate::domain::image::ImageManager;
        use crate::domain::node::test_support::InMemoryStore;
        use crate::domain::ports::{ImageConfig, ImageManifest, NodeRecord, NodeStatus, NodeStore};

        let uid = RandomIdGenerator::new().next_id();
        let root = std::env::temp_dir().join(format!("ruscker-commit-test-{uid}"));
        let store = Arc::new(FsImageStore::new(&root).unwrap());
        let nodes = Arc::new(InMemoryStore::default());

        // Seed base image manifest
        store
            .save_manifest(ImageManifest {
                schema_version: 1,
                name: "base".into(),
                tag: "v1".into(),
                created_at: "0".into(),
                layers: vec!["sha256:0000".into()],
                config: ImageConfig::default(),
            })
            .unwrap();

        // Populate node's overlayfs upperdir
        let upper = root.join("containers/node-snap/upper/app");
        fs::create_dir_all(&upper).unwrap();
        fs::write(upper.join("state.txt"), "snapshotted\n").unwrap();

        nodes
            .insert(NodeRecord {
                node_id: "node-snap".into(),
                name: "worker".into(),
                hostname: "worker".into(),
                rootfs: root.join("containers/node-snap/merged"),
                image: Some("base:v1".into()),
                overlay_mounted: true,
                limits: Default::default(),
                security: Default::default(),
                command: vec!["/bin/sh".into()],
                env: vec!["K=V".into()],
                workdir: "/app".into(),
                mounts: vec![],
                status: NodeStatus::Stopped,
                pid: None,
                exit_code: None,
            })
            .unwrap();

        let mgr = ImageManager::new(store.clone(), nodes);
        let committed = mgr.commit_node("worker", "snap:v1", &root).unwrap();
        assert_eq!(committed.name, "snap");
        assert_eq!(committed.tag, "v1");
        assert_eq!(committed.layers.len(), 2);
        assert_eq!(committed.layers[0], "sha256:0000");
        let saved_file = store.layer_path(&committed.layers[1]).join("app/state.txt");
        assert_eq!(fs::read_to_string(saved_file).unwrap(), "snapshotted\n");

        let _ = fs::remove_dir_all(&root);
    }
}
