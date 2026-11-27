use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use nix::mount::{mount, umount2, MntFlags, MsFlags};
use nix::sys::stat::{makedev, mknod, Mode, SFlag};
use nix::unistd::{chdir, pivot_root};

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::ports::BindMountSpec;

const OLD_ROOT_NAME: &str = ".pivot_old";

/// Switch the container's root filesystem to `new_root` using `pivot_root`
/// and mount essential pseudo-filesystems (`/proc`, read-only `/sys`, minimal `/dev`).
pub fn setup_rootfs(new_root: &Path, bind_mounts: &[BindMountSpec]) -> DomainResult<()> {
    // 1. Prevent mount events from propagating back to the host.
    mount(
        None::<&str>,
        "/",
        None::<&str>,
        MsFlags::MS_REC | MsFlags::MS_PRIVATE,
        None::<&str>,
    )
    .map_err(|e| map_nix_err("remount / private", e))?;

    // 2. Ensure `new_root` is a mount point (required by `pivot_root`).
    mount(
        Some(new_root),
        new_root,
        None::<&str>,
        MsFlags::MS_BIND | MsFlags::MS_REC,
        None::<&str>,
    )
    .map_err(|e| map_nix_err("bind-mount rootfs", e))?;

    // 3. Apply user bind mounts relative to `new_root` before `pivot_root`.
    for bm in bind_mounts {
        let rel_target = bm.target.strip_prefix("/").unwrap_or(&bm.target);
        let dst = new_root.join(rel_target);
        if bm.source.is_dir() {
            fs::create_dir_all(&dst)
                .map_err(|e| DomainError::System(format!("create bind target dir: {e}")))?;
        } else {
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| DomainError::System(format!("create bind target parent: {e}")))?;
            }
            if !dst.exists() {
                fs::File::create(&dst)
                    .map_err(|e| DomainError::System(format!("create bind target file: {e}")))?;
            }
        }
        mount(
            Some(&bm.source),
            &dst,
            None::<&str>,
            MsFlags::MS_BIND | MsFlags::MS_REC,
            None::<&str>,
        )
        .map_err(|e| map_nix_err("bind-mount volume", e))?;

        if bm.read_only {
            mount(
                None::<&str>,
                &dst,
                None::<&str>,
                MsFlags::MS_BIND | MsFlags::MS_REMOUNT | MsFlags::MS_RDONLY,
                None::<&str>,
            )
            .map_err(|e| map_nix_err("remount volume read-only", e))?;
        }
    }

    // 4. Pivot root into `new_root`.
    let put_old = new_root.join(OLD_ROOT_NAME);
    fs::create_dir_all(&put_old)
        .map_err(|e| DomainError::System(format!("create pivot_old dir: {e}")))?;

    pivot_root(new_root, &put_old).map_err(|e| map_nix_err("pivot_root", e))?;
    chdir("/").map_err(|e| map_nix_err("chdir /", e))?;

    // 5. Mount /proc inside the new PID namespace.
    fs::create_dir_all("/proc").map_err(|e| DomainError::System(format!("mkdir /proc: {e}")))?;
    mount(
        Some("proc"),
        "/proc",
        Some("proc"),
        MsFlags::MS_NOSUID | MsFlags::MS_NOEXEC | MsFlags::MS_NODEV,
        None::<&str>,
    )
    .map_err(|e| map_nix_err("mount /proc", e))?;

    // 6. Mount read-only /sys.
    fs::create_dir_all("/sys").map_err(|e| DomainError::System(format!("mkdir /sys: {e}")))?;
    mount(
        Some("sysfs"),
        "/sys",
        Some("sysfs"),
        MsFlags::MS_RDONLY | MsFlags::MS_NOSUID | MsFlags::MS_NOEXEC | MsFlags::MS_NODEV,
        None::<&str>,
    )
    .map_err(|e| map_nix_err("mount /sys", e))?;

    // 7. Mount minimal tmpfs /dev + standard device nodes.
    setup_dev()?;

    // 8. Detach and remove the old host root mount.
    let old_root = format!("/{OLD_ROOT_NAME}");
    umount2(old_root.as_str(), MntFlags::MNT_DETACH)
        .map_err(|e| map_nix_err("umount old_root", e))?;
    fs::remove_dir(&old_root)
        .map_err(|e| DomainError::System(format!("remove old_root dir: {e}")))?;

    Ok(())
}

fn setup_dev() -> DomainResult<()> {
    fs::create_dir_all("/dev").map_err(|e| DomainError::System(format!("mkdir /dev: {e}")))?;
    mount(
        Some("tmpfs"),
        "/dev",
        Some("tmpfs"),
        MsFlags::MS_NOSUID | MsFlags::MS_STRICTATIME,
        Some("mode=755,size=65536k"),
    )
    .map_err(|e| map_nix_err("mount /dev tmpfs", e))?;

    let devices: [(&str, u64, u64); 6] = [
        ("/dev/null", 1, 3),
        ("/dev/zero", 1, 5),
        ("/dev/full", 1, 7),
        ("/dev/random", 1, 8),
        ("/dev/urandom", 1, 9),
        ("/dev/tty", 5, 0),
    ];

    let mode = Mode::from_bits_truncate(0o666);
    for (path, major, minor) in devices {
        mknod(path, SFlag::S_IFCHR, mode, makedev(major, minor))
            .map_err(|e| map_nix_err(&format!("mknod {path}"), e))?;
    }

    fs::create_dir_all("/dev/pts")
        .map_err(|e| DomainError::System(format!("mkdir /dev/pts: {e}")))?;
    mount(
        Some("devpts"),
        "/dev/pts",
        Some("devpts"),
        MsFlags::MS_NOSUID | MsFlags::MS_NOEXEC,
        Some("newinstance,ptmxmode=0666,mode=0620"),
    )
    .map_err(|e| map_nix_err("mount /dev/pts", e))?;

    let links = [
        ("/proc/self/fd", "/dev/fd"),
        ("/proc/self/fd/0", "/dev/stdin"),
        ("/proc/self/fd/1", "/dev/stdout"),
        ("/proc/self/fd/2", "/dev/stderr"),
    ];
    for (src, dst) in links {
        let _ = symlink(src, dst);
    }

    Ok(())
}

fn map_nix_err(op: &str, err: nix::Error) -> DomainError {
    match err {
        nix::Error::EPERM | nix::Error::EACCES => {
            DomainError::PermissionDenied(format!("{op}: {err}"))
        }
        other => DomainError::System(format!("{op}: {other}")),
    }
}
