use std::fs;
use std::path::{Path, PathBuf};

use crate::domain::cgroup::ResourceLimits;
use crate::domain::error::{DomainError, DomainResult};
use crate::domain::ports::CgroupOps;

pub const DEFAULT_CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// Concrete `cgroups v2` adapter writing to `<cgroup_root>/ruscker/<node_id>/`.
pub struct LinuxCgroupOps {
    parent_dir: PathBuf,
}

impl LinuxCgroupOps {
    pub fn new(cgroup_root: &Path) -> Self {
        Self {
            parent_dir: cgroup_root.join("ruscker"),
        }
    }

    fn node_dir(&self, node_id: &str) -> PathBuf {
        self.parent_dir.join(node_id)
    }
}

impl CgroupOps for LinuxCgroupOps {
    fn apply_limits(&self, node_id: &str, pid: i32, limits: &ResourceLimits) -> DomainResult<()> {
        fs::create_dir_all(&self.parent_dir).map_err(|e| map_io_err("create cgroup parent", e))?;

        // Enable controllers in parent subtree_control (best-effort if already enabled).
        let subtree = self.parent_dir.join("cgroup.subtree_control");
        if subtree.exists() {
            let _ = fs::write(&subtree, "+cpu +memory +pids");
        }

        let dir = self.node_dir(node_id);
        fs::create_dir_all(&dir).map_err(|e| map_io_err("create node cgroup", e))?;

        if let Some(mem) = limits.memory_bytes {
            fs::write(dir.join("memory.max"), mem.to_string())
                .map_err(|e| map_io_err("write memory.max", e))?;
        }

        if let Some(quota) = limits.cpu_quota_us {
            let val = format!("{quota} {}", limits.cpu_period_us);
            fs::write(dir.join("cpu.max"), val).map_err(|e| map_io_err("write cpu.max", e))?;
        }

        if let Some(pids) = limits.pids_limit {
            fs::write(dir.join("pids.max"), pids.to_string())
                .map_err(|e| map_io_err("write pids.max", e))?;
        }

        fs::write(dir.join("cgroup.procs"), pid.to_string())
            .map_err(|e| map_io_err("write cgroup.procs", e))?;

        Ok(())
    }

    fn remove_cgroup(&self, node_id: &str) -> DomainResult<()> {
        let dir = self.node_dir(node_id);
        match fs::remove_dir(&dir) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => {
                // Fall back to remove_dir_all in mock/tempdir environments.
                let _ = fs::remove_dir_all(&dir);
                Ok(())
            }
        }
    }
}

fn map_io_err(op: &str, err: std::io::Error) -> DomainError {
    if err.kind() == std::io::ErrorKind::PermissionDenied {
        DomainError::PermissionDenied(format!("{op}: {err}"))
    } else {
        DomainError::System(format!("{op}: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::LinuxCgroupOps;
    use crate::domain::cgroup::ResourceLimits;
    use crate::domain::ports::{CgroupOps, IdGenerator};
    use crate::sys::id::RandomIdGenerator;

    #[test]
    fn writes_cgroup_v2_limit_files_and_cleans_up() {
        let uid = RandomIdGenerator::new().next_id();
        let root = std::env::temp_dir().join(format!("ruscker-cg-test-{uid}"));
        let ops = LinuxCgroupOps::new(&root);

        let limits = ResourceLimits {
            memory_bytes: Some(67_108_864),
            cpu_quota_us: Some(50_000),
            cpu_period_us: 100_000,
            pids_limit: Some(16),
        };
        ops.apply_limits("node-cg1", 12345, &limits).unwrap();

        let dir = root.join("ruscker").join("node-cg1");
        assert_eq!(
            fs::read_to_string(dir.join("memory.max")).unwrap(),
            "67108864"
        );
        assert_eq!(
            fs::read_to_string(dir.join("cpu.max")).unwrap(),
            "50000 100000"
        );
        assert_eq!(fs::read_to_string(dir.join("pids.max")).unwrap(), "16");
        assert_eq!(
            fs::read_to_string(dir.join("cgroup.procs")).unwrap(),
            "12345"
        );

        ops.remove_cgroup("node-cg1").unwrap();
        assert!(!dir.exists());

        let _ = fs::remove_dir_all(&root);
    }
}
