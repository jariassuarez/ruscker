use std::fs;
use std::path::{Path, PathBuf};

use nix::mount::{mount, umount2, MntFlags, MsFlags};

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::image::format_overlay_lowerdir;
use crate::domain::ports::OverlayOps;

/// Concrete Linux `overlayfs` adapter managing `<root>/containers/<node_id>/{upper,work,merged}`.
pub struct LinuxOverlayOps {
    containers_dir: PathBuf,
}

impl LinuxOverlayOps {
    pub fn new(root: &Path) -> Self {
        Self {
            containers_dir: root.join("containers"),
        }
    }

    fn node_dirs(&self, node_id: &str) -> (PathBuf, PathBuf, PathBuf) {
        let base = self.containers_dir.join(node_id);
        (base.join("upper"), base.join("work"), base.join("merged"))
    }
}

impl OverlayOps for LinuxOverlayOps {
    fn mount_overlay(&self, node_id: &str, lower_dirs: &[PathBuf]) -> DomainResult<PathBuf> {
        let lowerdir = format_overlay_lowerdir(lower_dirs)?;
        let (upper, work, merged) = self.node_dirs(node_id);

        for dir in [&upper, &work, &merged] {
            fs::create_dir_all(dir)
                .map_err(|e| DomainError::System(format!("create overlay dir: {e}")))?;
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
        .map_err(|e| match e {
            nix::Error::EPERM | nix::Error::EACCES => {
                DomainError::PermissionDenied(format!("mount overlayfs: {e}"))
            }
            other => DomainError::System(format!("mount overlayfs ({opts}): {other}")),
        })?;

        Ok(merged)
    }

    fn unmount_overlay(&self, node_id: &str) -> DomainResult<()> {
        let (_, _, merged) = self.node_dirs(node_id);
        if !merged.exists() {
            return Ok(());
        }
        match umount2(&merged, MntFlags::MNT_DETACH) {
            Ok(()) | Err(nix::Error::EINVAL) | Err(nix::Error::ENOENT) => Ok(()),
            Err(nix::Error::EPERM | nix::Error::EACCES) => {
                Err(DomainError::PermissionDenied("umount overlayfs".into()))
            }
            Err(other) => Err(DomainError::System(format!("umount overlayfs: {other}"))),
        }
    }
}
