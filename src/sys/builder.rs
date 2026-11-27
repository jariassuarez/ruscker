use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use nix::mount::{mount, umount2, MntFlags, MsFlags};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::image::format_overlay_lowerdir;
use crate::domain::ports::{BuildOps, IdGenerator};
use crate::sys::id::RandomIdGenerator;

/// Wire payload passed from `rusckerd` to `ruscker-init build-run`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildRunSpec {
    pub rootfs: PathBuf,
    pub command: String,
    pub env: Vec<String>,
    pub workdir: String,
}

/// Concrete Linux builder executing `COPY` and `RUN` steps and committing
/// content-addressed SHA-256 layers under `<root>/images/layers/`.
pub struct LinuxBuildOps {
    root: PathBuf,
    init_bin: PathBuf,
    ids: RandomIdGenerator,
}

impl LinuxBuildOps {
    pub fn new(root: PathBuf, init_bin: PathBuf) -> Self {
        Self {
            root,
            init_bin,
            ids: RandomIdGenerator::new(),
        }
    }

    pub fn discover(root: PathBuf) -> DomainResult<Self> {
        let init_bin = if let Ok(p) = std::env::var("RUSCKER_INIT_BIN") {
            PathBuf::from(p)
        } else {
            let exe = std::env::current_exe()
                .map_err(|e| DomainError::System(format!("locate current_exe: {e}")))?;
            exe.parent()
                .ok_or_else(|| DomainError::System("current_exe has no parent dir".into()))?
                .join("ruscker-init")
        };
        Ok(Self::new(root, init_bin))
    }

    fn layers_dir(&self) -> PathBuf {
        self.root.join("images").join("layers")
    }

    /// Deterministically hash `src_dir` and commit it into `<root>/images/layers/<sha256>/`.
    pub fn commit_directory(&self, src_dir: &Path) -> DomainResult<String> {
        let hex = hash_directory(src_dir)?;
        let digest = format!("sha256:{hex}");
        let layers_dir = self.layers_dir();
        fs::create_dir_all(&layers_dir)
            .map_err(|e| DomainError::System(format!("create layers dir: {e}")))?;

        let dest = layers_dir.join(&hex);
        if dest.is_dir() {
            return Ok(digest);
        }

        let tmp = layers_dir.join(format!(".{hex}.{}.tmp", self.ids.next_id()));
        fs::create_dir_all(&tmp)
            .map_err(|e| DomainError::System(format!("create temp layer dir: {e}")))?;

        if let Err(err) = copy_recursive(src_dir, &tmp) {
            let _ = fs::remove_dir_all(&tmp);
            return Err(err);
        }

        if let Err(e) = fs::rename(&tmp, &dest) {
            let _ = fs::remove_dir_all(&tmp);
            if !dest.is_dir() {
                return Err(DomainError::System(format!("commit layer dir: {e}")));
            }
        }

        Ok(digest)
    }
}

impl BuildOps for LinuxBuildOps {
    fn copy_layer(
        &self,
        context_dir: &Path,
        src: &str,
        dst: &str,
        workdir: &str,
    ) -> DomainResult<String> {
        let canon_ctx = fs::canonicalize(context_dir).map_err(|e| {
            DomainError::InvalidConfig(format!(
                "invalid build context '{}': {e}",
                context_dir.display()
            ))
        })?;
        let candidate = context_dir.join(src);
        let canon_src = fs::canonicalize(&candidate).map_err(|e| {
            DomainError::NotFound(format!("COPY source '{src}' not found in context: {e}"))
        })?;

        if !canon_src.starts_with(&canon_ctx) {
            return Err(DomainError::InvalidConfig(format!(
                "COPY source '{src}' escapes build context directory"
            )));
        }

        let staging = self
            .root
            .join("build")
            .join(format!("copy-{}", self.ids.next_id()));
        fs::create_dir_all(&staging)
            .map_err(|e| DomainError::System(format!("create COPY staging dir: {e}")))?;

        let resolved_dst = if Path::new(dst).is_absolute() {
            PathBuf::from(dst)
        } else {
            Path::new(workdir).join(dst)
        };
        let rel_dst = resolved_dst.strip_prefix("/").unwrap_or(&resolved_dst);
        let target = staging.join(rel_dst);

        let copy_res = if canon_src.is_dir() {
            fs::create_dir_all(&target)
                .map_err(|e| DomainError::System(format!("create COPY target dir: {e}")))
                .and_then(|()| copy_recursive(&canon_src, &target))
        } else {
            let final_file = if dst.ends_with('/') {
                let name = canon_src.file_name().ok_or_else(|| {
                    DomainError::InvalidConfig("COPY source has no filename".into())
                })?;
                target.join(name)
            } else {
                target
            };
            if let Some(parent) = final_file.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| DomainError::System(format!("create COPY parent dir: {e}")))?;
            }
            fs::copy(&canon_src, &final_file)
                .map(|_| ())
                .map_err(|e| DomainError::System(format!("COPY file '{src}': {e}")))
        };

        let digest_res = copy_res.and_then(|()| self.commit_directory(&staging));
        let _ = fs::remove_dir_all(&staging);
        digest_res
    }

    fn run_build_step(
        &self,
        lower_dirs: &[PathBuf],
        command: &str,
        env: &[String],
        workdir: &str,
    ) -> DomainResult<(String, Vec<u8>)> {
        let lowerdir = format_overlay_lowerdir(lower_dirs)?;
        let build_dir = self
            .root
            .join("build")
            .join(format!("run-{}", self.ids.next_id()));
        let upper = build_dir.join("upper");
        let work = build_dir.join("work");
        let merged = build_dir.join("merged");

        for d in [&upper, &work, &merged] {
            fs::create_dir_all(d)
                .map_err(|e| DomainError::System(format!("create build overlay dir: {e}")))?;
        }

        let opts = format!(
            "lowerdir={lowerdir},upperdir={},workdir={}",
            upper.display(),
            work.display()
        );
        mount(
            Some("overlay"),
            &merged,
            Some("overlay"),
            MsFlags::empty(),
            Some(opts.as_str()),
        )
        .map_err(|e| {
            let _ = fs::remove_dir_all(&build_dir);
            DomainError::System(format!("mount build overlayfs: {e}"))
        })?;

        let spec = BuildRunSpec {
            rootfs: merged.clone(),
            command: command.to_string(),
            env: env.to_vec(),
            workdir: workdir.to_string(),
        };
        let payload = serde_json::to_string(&spec)
            .map_err(|e| DomainError::System(format!("serialize build-run spec: {e}")))?;

        let output = Command::new(&self.init_bin)
            .arg("build-run")
            .env("RUSCKER_BUILD_SPEC", payload)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output();

        let _ = umount2(&merged, MntFlags::MNT_DETACH);

        let output = match output {
            Ok(out) => out,
            Err(e) => {
                let _ = fs::remove_dir_all(&build_dir);
                return Err(DomainError::System(format!("spawn build-run: {e}")));
            }
        };

        let mut combined = output.stdout;
        combined.extend_from_slice(&output.stderr);

        if !output.status.success() {
            let _ = fs::remove_dir_all(&build_dir);
            return Err(DomainError::System(format!(
                "RUN '{command}' failed with {}: {}",
                output.status,
                String::from_utf8_lossy(&combined).trim()
            )));
        }

        let digest_res = self.commit_directory(&upper);
        let _ = fs::remove_dir_all(&build_dir);
        let digest = digest_res?;
        Ok((digest, combined))
    }
}

fn copy_recursive(src: &Path, dst: &Path) -> DomainResult<()> {
    for entry in fs::read_dir(src).map_err(|e| DomainError::System(format!("read dir: {e}")))? {
        let entry = entry.map_err(|e| DomainError::System(format!("read dir entry: {e}")))?;
        let path = entry.path();
        let target = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| DomainError::System(format!("stat '{}': {e}", path.display())))?;

        if meta.file_type().is_symlink() {
            let link_target = fs::read_link(&path)
                .map_err(|e| DomainError::System(format!("readlink '{}': {e}", path.display())))?;
            let _ = std::os::unix::fs::symlink(link_target, &target);
        } else if meta.is_dir() {
            fs::create_dir_all(&target)
                .map_err(|e| DomainError::System(format!("mkdir '{}': {e}", target.display())))?;
            let _ = fs::set_permissions(&target, meta.permissions());
            copy_recursive(&path, &target)?;
        } else if meta.is_file() {
            fs::copy(&path, &target)
                .map_err(|e| DomainError::System(format!("copy '{}': {e}", path.display())))?;
            let _ = fs::set_permissions(&target, meta.permissions());
        }
    }
    Ok(())
}

fn hash_directory(root: &Path) -> DomainResult<String> {
    let mut paths = Vec::new();
    collect_relative_paths(root, root, &mut paths)?;
    paths.sort();

    let mut hasher = Sha256::new();
    for rel in paths {
        let full = root.join(&rel);
        let meta = fs::symlink_metadata(&full)
            .map_err(|e| DomainError::System(format!("stat '{}': {e}", full.display())))?;
        hasher.update(rel.to_string_lossy().as_bytes());
        hasher.update(b"\0");
        hasher.update(meta.permissions().mode().to_le_bytes());

        if meta.file_type().is_symlink() {
            hasher.update(b"L");
            let target =
                fs::read_link(&full).map_err(|e| DomainError::System(format!("readlink: {e}")))?;
            hasher.update(target.to_string_lossy().as_bytes());
        } else if meta.is_dir() {
            hasher.update(b"D");
        } else if meta.is_file() {
            hasher.update(b"F");
            let mut f = fs::File::open(&full)
                .map_err(|e| DomainError::System(format!("open file to hash: {e}")))?;
            let mut buf = [0u8; 32 * 1024];
            loop {
                let n = f
                    .read(&mut buf)
                    .map_err(|e| DomainError::System(format!("read file to hash: {e}")))?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
        }
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn collect_relative_paths(base: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> DomainResult<()> {
    for entry in fs::read_dir(dir).map_err(|e| DomainError::System(format!("read dir: {e}")))? {
        let entry = entry.map_err(|e| DomainError::System(format!("read dir entry: {e}")))?;
        let path = entry.path();
        let rel = path
            .strip_prefix(base)
            .map_err(|e| DomainError::System(e.to_string()))?
            .to_path_buf();
        out.push(rel);
        if entry
            .file_type()
            .map_err(|e| DomainError::System(e.to_string()))?
            .is_dir()
        {
            collect_relative_paths(base, &path, out)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::LinuxBuildOps;
    use crate::domain::ports::{BuildOps, IdGenerator};
    use crate::sys::id::RandomIdGenerator;

    #[test]
    fn copy_layer_commits_deterministic_deduplicated_layers() {
        let uid = RandomIdGenerator::new().next_id();
        let root = std::env::temp_dir().join(format!("ruscker-build-test-{uid}"));
        let ctx = root.join("ctx");
        fs::create_dir_all(&ctx).unwrap();
        fs::write(ctx.join("hello.txt"), "world\n").unwrap();

        let ops = LinuxBuildOps::new(root.clone(), PathBuf::from("/bin/true"));
        let d1 = ops
            .copy_layer(&ctx, "hello.txt", "/app/hello.txt", "/")
            .unwrap();
        let d2 = ops
            .copy_layer(&ctx, "hello.txt", "/app/hello.txt", "/")
            .unwrap();
        assert_eq!(d1, d2);
        assert!(d1.starts_with("sha256:"));

        let hex = d1.strip_prefix("sha256:").unwrap();
        let committed = root.join("images/layers").join(hex).join("app/hello.txt");
        assert_eq!(fs::read_to_string(committed).unwrap(), "world\n");

        let _ = fs::remove_dir_all(&root);
    }
}
