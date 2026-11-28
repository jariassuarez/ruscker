//! Container security baseline policy: minimal capabilities, `NO_NEW_PRIVS`,
//! and classic BPF `seccomp` denylist generation (FR-6 / Phase 6).

use serde::{Deserialize, Serialize};

use crate::domain::error::{DomainError, DomainResult};

/// Standard Linux capability numbers retained in the default container profile.
pub const CAP_CHOWN: u32 = 0;
pub const CAP_DAC_OVERRIDE: u32 = 1;
pub const CAP_FOWNER: u32 = 3;
pub const CAP_FSETID: u32 = 4;
pub const CAP_KILL: u32 = 5;
pub const CAP_SETGID: u32 = 6;
pub const CAP_SETUID: u32 = 7;
pub const CAP_SETPCAP: u32 = 8;
pub const CAP_NET_BIND_SERVICE: u32 = 10;
pub const CAP_NET_ADMIN: u32 = 12;
pub const CAP_NET_RAW: u32 = 13;
pub const CAP_SYS_CHROOT: u32 = 18;
pub const CAP_SYS_PTRACE: u32 = 19;
pub const CAP_SYS_ADMIN: u32 = 21;
pub const CAP_SYS_TIME: u32 = 25;
pub const CAP_MKNOD: u32 = 27;
pub const CAP_AUDIT_WRITE: u32 = 29;
pub const CAP_SETFCAP: u32 = 31;

/// Per-node security customization options passed from CLI/gRPC into `ruscker-init`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityOptions {
    #[serde(default)]
    pub cap_add: Vec<String>,
    #[serde(default)]
    pub cap_drop: Vec<String>,
    #[serde(default)]
    pub seccomp_unconfined: bool,
}

/// Parse a Linux capability name (case-insensitive, optional `CAP_` prefix) into its bit number.
pub fn parse_capability_name(raw: &str) -> DomainResult<u32> {
    let norm = raw.trim().to_ascii_uppercase();
    let short = norm.strip_prefix("CAP_").unwrap_or(&norm);
    match short {
        "CHOWN" => Ok(CAP_CHOWN),
        "DAC_OVERRIDE" => Ok(CAP_DAC_OVERRIDE),
        "FOWNER" => Ok(CAP_FOWNER),
        "FSETID" => Ok(CAP_FSETID),
        "KILL" => Ok(CAP_KILL),
        "SETGID" => Ok(CAP_SETGID),
        "SETUID" => Ok(CAP_SETUID),
        "SETPCAP" => Ok(CAP_SETPCAP),
        "NET_BIND_SERVICE" => Ok(CAP_NET_BIND_SERVICE),
        "NET_ADMIN" => Ok(CAP_NET_ADMIN),
        "NET_RAW" => Ok(CAP_NET_RAW),
        "SYS_CHROOT" => Ok(CAP_SYS_CHROOT),
        "SYS_PTRACE" => Ok(CAP_SYS_PTRACE),
        "SYS_ADMIN" => Ok(CAP_SYS_ADMIN),
        "SYS_TIME" => Ok(CAP_SYS_TIME),
        "MKNOD" => Ok(CAP_MKNOD),
        "AUDIT_WRITE" => Ok(CAP_AUDIT_WRITE),
        "SETFCAP" => Ok(CAP_SETFCAP),
        _ => Err(DomainError::InvalidConfig(format!(
            "unknown or unsupported Linux capability '{raw}'"
        ))),
    }
}

/// Classic BPF instruction (`struct sock_filter` wire layout).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BpfInstruction {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

/// Declarative security profile applied to container processes before `exec`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityProfile {
    pub no_new_privs: bool,
    pub retained_caps: Vec<u32>,
    pub blocked_syscalls: Vec<u32>,
}

impl Default for SecurityProfile {
    fn default() -> Self {
        Self {
            no_new_privs: true,
            retained_caps: vec![
                CAP_CHOWN,
                CAP_DAC_OVERRIDE,
                CAP_FOWNER,
                CAP_FSETID,
                CAP_KILL,
                CAP_SETGID,
                CAP_SETUID,
                CAP_SETPCAP,
                CAP_NET_BIND_SERVICE,
                CAP_NET_RAW,
                CAP_AUDIT_WRITE,
                CAP_SETFCAP,
            ],
            blocked_syscalls: default_blocked_syscalls(),
        }
    }
}

impl SecurityProfile {
    /// Build a concrete `SecurityProfile` by applying `cap_drop`, `cap_add`,
    /// and `seccomp_unconfined` on top of the hardened default profile.
    pub fn from_options(opts: &SecurityOptions) -> DomainResult<Self> {
        let mut profile = Self::default();
        for cap_name in &opts.cap_drop {
            if cap_name.trim().eq_ignore_ascii_case("ALL") {
                profile.retained_caps.clear();
            } else {
                let cap = parse_capability_name(cap_name)?;
                profile.retained_caps.retain(|&c| c != cap);
            }
        }
        for cap_name in &opts.cap_add {
            let cap = parse_capability_name(cap_name)?;
            if !profile.retained_caps.contains(&cap) {
                profile.retained_caps.push(cap);
            }
        }
        if opts.seccomp_unconfined {
            profile.blocked_syscalls.clear();
        }
        Ok(profile)
    }

    pub fn retains_cap(&self, cap: u32) -> bool {
        self.retained_caps.contains(&cap)
    }

    /// Compute the 64-bit capability bitmask for `capset`.
    pub fn capability_mask(&self) -> u64 {
        let mut mask = 0u64;
        for &cap in &self.retained_caps {
            if cap < 64 {
                mask |= 1u64 << cap;
            }
        }
        mask
    }
}

#[cfg(target_arch = "x86_64")]
fn default_blocked_syscalls() -> Vec<u32> {
    vec![
        101, // ptrace
        165, // mount
        166, // umount2
        167, // swapon
        168, // swapoff
        169, // reboot
        175, // init_module
        176, // delete_module
        246, // kexec_load
        313, // finit_module
        321, // bpf
    ]
}

#[cfg(target_arch = "aarch64")]
fn default_blocked_syscalls() -> Vec<u32> {
    vec![
        117, // ptrace
        40,  // mount
        39,  // umount2
        224, // swapon
        225, // swapoff
        142, // reboot
        105, // init_module
        106, // delete_module
        104, // kexec_load
        273, // finit_module
        280, // bpf
    ]
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn default_blocked_syscalls() -> Vec<u32> {
    Vec::new()
}

const BPF_LD_W_ABS: u16 = 0x20;
const BPF_JMP_JEQ_K: u16 = 0x15;
const BPF_RET_K: u16 = 0x06;
const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;

/// Build a classic BPF `seccomp` denylist program that:
/// 1. Validates `seccomp_data.arch == expected_arch` (kills on mismatch).
/// 2. Returns `SECCOMP_RET_ERRNO | EPERM` for every syscall in `blocked_syscalls`.
/// 3. Allows all other syscalls (`SECCOMP_RET_ALLOW`).
pub fn build_seccomp_denylist_bpf(
    expected_arch: u32,
    blocked_syscalls: &[u32],
    errno_eperm: u32,
) -> Vec<BpfInstruction> {
    let n = blocked_syscalls.len();
    let mut prog = Vec::with_capacity(n + 6);

    // 0: load seccomp_data.arch (offset 4)
    prog.push(BpfInstruction {
        code: BPF_LD_W_ABS,
        jt: 0,
        jf: 0,
        k: 4,
    });
    // 1: if arch == expected_arch, jump 1 over KILL
    prog.push(BpfInstruction {
        code: BPF_JMP_JEQ_K,
        jt: 1,
        jf: 0,
        k: expected_arch,
    });
    // 2: kill process on architecture mismatch
    prog.push(BpfInstruction {
        code: BPF_RET_K,
        jt: 0,
        jf: 0,
        k: SECCOMP_RET_KILL_PROCESS,
    });
    // 3: load seccomp_data.nr (offset 0)
    prog.push(BpfInstruction {
        code: BPF_LD_W_ABS,
        jt: 0,
        jf: 0,
        k: 0,
    });

    // 4..4+n: check each blocked syscall number
    for (idx, &nr) in blocked_syscalls.iter().enumerate() {
        let jump_to_errno = (n - idx) as u8;
        prog.push(BpfInstruction {
            code: BPF_JMP_JEQ_K,
            jt: jump_to_errno,
            jf: 0,
            k: nr,
        });
    }

    // 4+n: allow
    prog.push(BpfInstruction {
        code: BPF_RET_K,
        jt: 0,
        jf: 0,
        k: SECCOMP_RET_ALLOW,
    });
    // 4+n+1: return -EPERM
    prog.push(BpfInstruction {
        code: BPF_RET_K,
        jt: 0,
        jf: 0,
        k: SECCOMP_RET_ERRNO | (errno_eperm & 0xffff),
    });

    prog
}

#[cfg(test)]
mod tests {
    use super::{
        build_seccomp_denylist_bpf, SecurityProfile, CAP_CHOWN, CAP_NET_RAW, CAP_SYS_ADMIN,
    };

    #[test]
    fn default_profile_enables_no_new_privs_and_drops_dangerous_caps() {
        let profile = SecurityProfile::default();
        assert!(profile.no_new_privs);
        assert!(profile.retains_cap(CAP_CHOWN));
        assert!(profile.retains_cap(CAP_NET_RAW));
        assert!(!profile.retains_cap(CAP_SYS_ADMIN));

        let mask = profile.capability_mask();
        assert_ne!(mask & (1u64 << CAP_CHOWN), 0);
        assert_ne!(mask & (1u64 << CAP_NET_RAW), 0);
        assert_eq!(mask & (1u64 << CAP_SYS_ADMIN), 0);
        assert!(!profile.blocked_syscalls.is_empty());
    }

    #[test]
    fn builds_seccomp_denylist_bpf_with_arch_check_and_jumps() {
        let arch = 0xc000_003e; // AUDIT_ARCH_X86_64
        let blocked = [165u32, 169, 246]; // mount, reboot, kexec_load
        let prog = build_seccomp_denylist_bpf(arch, &blocked, 1);

        // Header (4 insns) + 3 syscall checks + ALLOW + ERRNO(EPERM) = 9 instructions
        assert_eq!(prog.len(), 9);
        // Arch constant checked in instruction 1
        assert_eq!(prog[1].k, arch);
        // First blocked syscall jumps to the final ERRNO instruction
        assert_eq!(prog[4].k, 165);
        assert_eq!(prog[4].jt, 3);
        // Last blocked syscall jumps 1 over ALLOW to ERRNO
        assert_eq!(prog[6].k, 246);
        assert_eq!(prog[6].jt, 1);
        // ALLOW then ERRNO(1)
        assert_eq!(prog[7].k, 0x7fff_0000);
        assert_eq!(prog[8].k, 0x0005_0001);
    }

    #[test]
    fn custom_security_options_add_drop_caps_and_toggle_seccomp() {
        use super::{SecurityOptions, CAP_NET_ADMIN};

        let opts = SecurityOptions {
            cap_drop: vec!["ALL".into()],
            cap_add: vec!["NET_ADMIN".into(), "CAP_NET_RAW".into()],
            seccomp_unconfined: true,
        };
        let profile = SecurityProfile::from_options(&opts).unwrap();
        assert!(profile.retains_cap(CAP_NET_ADMIN));
        assert!(profile.retains_cap(CAP_NET_RAW));
        assert!(!profile.retains_cap(CAP_CHOWN));
        assert!(profile.blocked_syscalls.is_empty());

        let bad = SecurityOptions {
            cap_add: vec!["CAP_NOT_A_REAL_CAP".into()],
            ..Default::default()
        };
        assert!(SecurityProfile::from_options(&bad).is_err());
    }
}
