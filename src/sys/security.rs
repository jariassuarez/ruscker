use crate::domain::error::{DomainError, DomainResult};
use crate::domain::security::{build_seccomp_denylist_bpf, SecurityProfile};

const LINUX_CAPABILITY_VERSION_3: u32 = 0x2008_0522;
const MAX_LINUX_CAP: u32 = 40;
const SECCOMP_MODE_FILTER: libc::c_long = 2;

#[repr(C)]
struct CapUserHeader {
    version: u32,
    pid: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CapUserData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

#[repr(C)]
struct SockFilter {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

#[repr(C)]
struct SockFprog {
    len: u16,
    filter: *const SockFilter,
}

#[cfg(target_arch = "x86_64")]
const AUDIT_ARCH: u32 = 0xc000_003e;
#[cfg(target_arch = "aarch64")]
const AUDIT_ARCH: u32 = 0xc000_00b7;

/// Apply capability drops, `PR_SET_NO_NEW_PRIVS`, and the default `seccomp`
/// BPF denylist filter to the current process right before `execvp`.
pub fn apply_security_profile(profile: &SecurityProfile) -> DomainResult<()> {
    drop_bounding_caps(profile)?;
    apply_capset(profile)?;

    // SAFETY: `PR_CAP_AMBIENT` with `PR_CAP_AMBIENT_CLEAR_ALL` takes no pointer arguments.
    unsafe {
        let _ = libc::prctl(
            libc::PR_CAP_AMBIENT,
            libc::PR_CAP_AMBIENT_CLEAR_ALL,
            0,
            0,
            0,
        );
    }

    if profile.no_new_privs {
        // SAFETY: `PR_SET_NO_NEW_PRIVS` takes scalar arguments only and is irreversible.
        let rc = unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
        if rc != 0 {
            return Err(DomainError::System(format!(
                "prctl(PR_SET_NO_NEW_PRIVS) failed: {}",
                std::io::Error::last_os_error()
            )));
        }
    }

    if !profile.blocked_syscalls.is_empty() {
        apply_seccomp_filter(&profile.blocked_syscalls)?;
    }

    Ok(())
}

fn drop_bounding_caps(profile: &SecurityProfile) -> DomainResult<()> {
    for cap in 0..=MAX_LINUX_CAP {
        if profile.retains_cap(cap) {
            continue;
        }
        // SAFETY: `PR_CAPBSET_DROP` takes only a scalar capability number.
        let rc = unsafe { libc::prctl(libc::PR_CAPBSET_DROP, cap as libc::c_ulong, 0, 0, 0) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            // EINVAL means the kernel does not know this capability number; stop cleanly.
            if err.raw_os_error() == Some(libc::EINVAL) {
                break;
            }
            return Err(DomainError::System(format!(
                "prctl(PR_CAPBSET_DROP, {cap}) failed: {err}"
            )));
        }
    }
    Ok(())
}

fn apply_capset(profile: &SecurityProfile) -> DomainResult<()> {
    let mask = profile.capability_mask();
    let low = (mask & 0xffff_ffff) as u32;
    let high = ((mask >> 32) & 0xffff_ffff) as u32;

    let mut hdr = CapUserHeader {
        version: LINUX_CAPABILITY_VERSION_3,
        pid: 0,
    };
    let data = [
        CapUserData {
            effective: low,
            permitted: low,
            inheritable: 0,
        },
        CapUserData {
            effective: high,
            permitted: high,
            inheritable: 0,
        },
    ];

    // SAFETY: `hdr` and `data` match Linux's `cap_user_header_t` and `cap_user_data_t[2]`
    // layout for `_LINUX_CAPABILITY_VERSION_3` and live for the duration of the syscall.
    let rc = unsafe { libc::syscall(libc::SYS_capset, &mut hdr, data.as_ptr()) };
    if rc != 0 {
        return Err(DomainError::System(format!(
            "capset failed: {}",
            std::io::Error::last_os_error()
        )));
    }
    Ok(())
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn apply_seccomp_filter(blocked_syscalls: &[u32]) -> DomainResult<()> {
    let insns = build_seccomp_denylist_bpf(AUDIT_ARCH, blocked_syscalls, libc::EPERM as u32);
    let filters: Vec<SockFilter> = insns
        .into_iter()
        .map(|i| SockFilter {
            code: i.code,
            jt: i.jt,
            jf: i.jf,
            k: i.k,
        })
        .collect();

    let prog = SockFprog {
        len: filters.len() as u16,
        filter: filters.as_ptr(),
    };

    // SAFETY: `prog` points to `filters` which lives for the duration of `prctl`,
    // and `PR_SET_NO_NEW_PRIVS` was already set above.
    let rc = unsafe {
        libc::prctl(
            libc::PR_SET_SECCOMP,
            SECCOMP_MODE_FILTER,
            &prog as *const SockFprog,
            0,
            0,
        )
    };
    if rc != 0 {
        return Err(DomainError::System(format!(
            "prctl(PR_SET_SECCOMP) failed: {}",
            std::io::Error::last_os_error()
        )));
    }
    Ok(())
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn apply_seccomp_filter(_blocked_syscalls: &[u32]) -> DomainResult<()> {
    Ok(())
}
