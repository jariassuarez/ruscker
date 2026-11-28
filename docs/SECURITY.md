# Security Architecture & Threat Model — `ruscker`

This document describes the isolation boundaries, privilege-dropping sequence, `seccomp` policy, input validation rules, and known security limitations of `ruscker`.

---

## 1. Privilege Separation

- **`rusckerd` (Privileged):** Runs with `root` / Linux capabilities (`CAP_SYS_ADMIN`, `CAP_NET_ADMIN`, `CAP_SYS_CHROOT`, `CAP_SETUID`, `CAP_SETGID`) to manage namespaces, `overlayfs`, `rtnetlink`, and `cgroups v2`.
- **`ruscker-init` (Short-lived Helper):** Spawned by `rusckerd` as a strictly single-threaded subprocess so `unshare()`, `setns()`, `fork()`, and `pivot_root()` never execute inside the multi-threaded `tokio` daemon. Immediately drops privileges before `execvp()`.
- **`ruscker` (Unprivileged CLI):** Runs as a regular user with zero Linux capabilities and communicates with `rusckerd` exclusively over the gRPC Unix domain socket (or TCP).

---

## 2. Container Isolation Layers

Every container process (`spawn` and `exec`) passes through five kernel isolation layers before `execvp`:

1. **Linux Namespaces:** `CLONE_NEWPID`, `CLONE_NEWUTS`, `CLONE_NEWNS`, `CLONE_NEWIPC`, and `CLONE_NEWNET`.
2. **Filesystem Isolation (`pivot_root`):**
   - Root mount propagation set to `MS_REC | MS_PRIVATE` so container mounts never leak to the host.
   - `pivot_root` swaps the root filesystem and detaches (`MNT_DETACH`) + removes `/.pivot_old` so the host filesystem is unreachable.
   - `/proc` mounted with `MS_NOSUID | MS_NOEXEC | MS_NODEV`.
   - `/sys` mounted read-only (`MS_RDONLY | MS_NOSUID | MS_NOEXEC | MS_NODEV`).
   - `/dev` mounted as a `64 KiB` `tmpfs` containing only minimal character devices (`null`, `zero`, `full`, `random`, `urandom`, `tty`), `/dev/pts`, and `/dev/fd` symlinks—no host block or raw devices exposed.
3. **Linux Capability Drop (`src/domain/security.rs`, `src/sys/security.rs`):**
   - Bounding set stripped via `prctl(PR_CAPBSET_DROP)`.
   - Effective, permitted, and inheritable sets constrained via `capset` (`_LINUX_CAPABILITY_VERSION_3`).
   - Ambient capabilities cleared via `prctl(PR_CAP_AMBIENT, PR_CAP_AMBIENT_CLEAR_ALL)`.
   - **Retained minimal capability set (12):** `CAP_CHOWN`, `CAP_DAC_OVERRIDE`, `CAP_FOWNER`, `CAP_FSETID`, `CAP_KILL`, `CAP_SETGID`, `CAP_SETUID`, `CAP_SETPCAP`, `CAP_NET_BIND_SERVICE`, `CAP_NET_RAW`, `CAP_AUDIT_WRITE`, `CAP_SETFCAP`.
   - **Dropped dangerous capabilities (examples):** `CAP_SYS_ADMIN`, `CAP_NET_ADMIN`, `CAP_SYS_MODULE`, `CAP_SYS_PTRACE`, `CAP_SYS_BOOT`, `CAP_SYS_RAWIO`, `CAP_DAC_READ_SEARCH`, `CAP_BPF`, `CAP_PERFMON`.
   - **Per-node capability overrides (`--cap-add`, `--cap-drop`):** Operators can tailor capabilities per node via `SecurityOptions` (e.g., `--cap-drop ALL`, `--cap-drop NET_RAW`, or `--cap-add NET_ADMIN` for router nodes). `CAP_`-prefixed and bare names are normalized and validated against known Linux capabilities.
4. **`PR_SET_NO_NEW_PRIVS`:** Set irreversibly before `seccomp` and `execvp`, preventing privilege escalation via `setuid`/`setgid` binaries or file capabilities (always enforced, even when `--seccomp-unconfined` is set).
5. **Classic BPF `seccomp` Denylist (`SECCOMP_MODE_FILTER`):**
   - Verifies `seccomp_data.arch` matches the host architecture (`AUDIT_ARCH_X86_64` or `AUDIT_ARCH_AARCH64`); kills the process on mismatch.
   - Returns `SECCOMP_RET_ERRNO | EPERM` for high-risk host-affecting syscalls:
     `ptrace`, `mount`, `umount2`, `swapon`, `swapoff`, `reboot`, `init_module`, `finit_module`, `delete_module`, `kexec_load`, `bpf`.
   - Allows remaining syscalls (`SECCOMP_RET_ALLOW`).
   - Operators may opt out per node with `--seccomp-unconfined` (`SecurityOptions.seccomp_unconfined = true`) when debugging or running specialized workloads.

---

## 3. Boundary Input Validation & Path-Traversal Defenses

- **Tar Layer Import (`src/sys/image_store.rs`):** Inspects every archive entry before unpacking and rejects absolute paths or any `..` (`Component::ParentDir`) component.
- **`Rusckerfile` `COPY` (`src/domain/builder.rs`, `src/sys/builder.rs`):** Rejects absolute or `..` source paths at parse time and verifies `fs::canonicalize(src).starts_with(fs::canonicalize(context_dir))` at copy time to defeat symlink escapes.
- **Bind Mounts & Workdirs (`src/domain/node.rs`):** Enforces absolute container target paths with zero `..` components.
- **Networking (`src/domain/ipam.rs`, `src/domain/link.rs`):** Validates IPv4 CIDR bounds, rejects overlapping bridge subnets, rejects `lo` and >15-char interface names, and rejects self-loop P2P links.

---

## 4. `unsafe` Rust Audit Surface

All `unsafe` blocks are strictly confined to `src/sys/` and `src/bin/ruscker-init.rs`, each carrying an explicit `// SAFETY:` justification:
- `src/bin/ruscker-init.rs`: `fork()` (3 sites in single-threaded helper only).
- `src/sys/security.rs`: `libc::prctl` (4 sites) and `libc::syscall(SYS_capset)` (1 site).

Zero `unsafe` blocks exist in `src/domain/`, `src/grpc/`, `src/cli/`, `src/bin/rusckerd.rs`, or `src/bin/ruscker.rs`.

---

## 5. Transport Security (TLS / mTLS) & Known Limitations

- **TCP gRPC Transport Security (`src/grpc/tls.rs`):** When `--listen <addr:port>` is enabled, `rusckerd` supports server TLS (`--tls-cert`, `--tls-key`) and mutual TLS client certificate verification (`--tls-ca`). Leaving TLS flags unset on `--listen` serves plaintext HTTP/2—only use plaintext on `127.0.0.1` or prefer the default Unix domain socket.
- **Not rootless:** Container UID 0 currently maps to host UID 0 (no `CLONE_NEWUSER` UID/GID remapping yet).
- **No LSM profiles:** AppArmor / SELinux confinement is not configured.
- **Denylist vs. Allowlist `seccomp`:** The current `seccomp` filter blocks specific high-risk syscalls; a strict allowlist (like Docker's default ~300-syscall profile) is a future hardening step.
