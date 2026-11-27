# Requirements — `ruscker`

This document defines the functional requirements, non-functional requirements, platform constraints, security model, and explicit non-goals for `ruscker`.

---

## 1. Problem Statement

Build a self-contained Linux container runtime in Rust that replicates the core mental model of Docker:
- Running processes in isolated Linux userspaces (PID, mount, UTS, IPC, network, and optionally user namespaces).
- Managing and building layered custom container images backed by `overlayfs`.
- Creating isolated virtual networks and interconnecting containers across them with IP addressing, name resolution, outbound internet access (NAT), and port forwarding.
- Enforcing CPU, memory, and PID resource limits via `cgroups v2`.
- Managing container lifecycle (`run`, `ps`, `exec`, `stop`, `rm`, `logs`).

---

## 2. Functional Requirements

### FR-1: Process & Userspace Isolation
- **FR-1.1**: Launch a process inside newly created `PID`, `UTS`, `MNT`, and `IPC` namespaces so the container process observes itself as PID 1 with its own hostname and mount table.
- **FR-1.2**: Switch the container root filesystem using `pivot_root` (not `chroot`) and detach the host root mount so the host filesystem is unreachable.
- **FR-1.3**: Mount essential virtual filesystems inside the container (`/proc`, read-only `/sys`, minimal `/dev` nodes: `null`, `zero`, `full`, `random`, `urandom`, `tty`, `pts`).
- **FR-1.4**: Support configurable hostname, working directory (`-w`), environment variables (`-e`), and read-only/read-write bind mounts (`-v host:container[:ro]`).
- **FR-1.5**: Propagate the container process's exit code to the caller and forward termination signals (`SIGINT`, `SIGTERM`).

### FR-2: Custom Images & Layered Filesystems
- **FR-2.1**: Import a rootfs tarball (e.g., Alpine minirootfs) as a named, tagged local image (`name:tag`).
- **FR-2.2**: Store image layers as immutable, content-addressed directories (SHA-256) so multiple images and containers share common base layers without duplication.
- **FR-2.3**: Mount each container's rootfs using `overlayfs` (`lowerdir` = image layers, `upperdir` = container writable layer, `workdir`, `merged`).
- **FR-2.4**: Build custom images from a minimal declarative recipe (`Rusckerfile`) supporting `FROM`, `WORKDIR`, `ENV`, `COPY`, `RUN`, and `CMD`, committing each `RUN`/`COPY` diff as a new layer.
- **FR-2.5**: List (`image ls`) and remove (`image rm`) local images, refusing to remove layers referenced by existing containers unless forced.

### FR-3: Networking, Links & Container Interconnection
- **FR-3.1**: Run each container/node in its own `NET` namespace with a configured loopback (`lo`) interface.
- **FR-3.2**: Create and manage user-defined bridge networks (`net create`, `net ls`, `net rm`), plus a default bridge network (`ruscker0`).
- **FR-3.3**: Attach containers to a bridge network via `veth` pairs (container-side `eth0`, host-side attached to the network's Linux bridge) so containers on the same network can communicate directly over IP.
- **FR-3.4**: Create and delete **direct point-to-point `veth` links between arbitrary pairs of containers/nodes** (`link create`, `link ls`, `link rm`), moving one end into Container A's `NET` namespace and the other end into Container B's `NET` namespace with configurable interface names (e.g., `eth1` ↔ `eth1`) and optional IPv4/CIDR addresses—enabling arbitrary multi-node network topologies without a bridge.
- **FR-3.5**: Allocate unique IPv4 addresses per bridge network via a persistent IPAM allocator and release them when containers are removed.
- **FR-3.6**: Provide container-to-container name resolution within the same bridge network (container name / hostname → IP).
- **FR-3.7**: Support outbound internet access from containers via NAT/masquerading (`nftables`) and inbound host-to-container port forwarding (`-p host_port:container_port`).
- **FR-3.8**: Support `--net none` for completely air-gapped containers (loopback only, ready to receive explicit point-to-point `veth` links).

### FR-4: Resource Limits (`cgroups v2`)
- **FR-4.1**: Create a dedicated `cgroups v2` hierarchy per container under `/sys/fs/cgroup/ruscker/<container_id>`.
- **FR-4.2**: Enforce configurable memory limit (`--memory`), CPU quota (`--cpus`), and max process count (`--pids-limit`).
- **FR-4.3**: Clean up the container's cgroup directory upon container exit/removal.

### FR-5: Container Lifecycle & Inspection
- **FR-5.1**: Support foreground interactive execution and detached background execution (`-d`).
- **FR-5.2**: Persist container metadata (ID, name, image, status, PID, network/IP, timestamps) in a local state store.
- **FR-5.3**: List running and stopped containers (`ps`, `ps -a`).
- **FR-5.4**: Execute additional commands inside a running container's namespaces (`exec` via `setns()`).
- **FR-5.5**: Stop (`stop`) and remove (`rm`) containers, cleaning up mounts, veth interfaces, IP leases, and cgroups.

### FR-6: Security Baseline
- **FR-6.1**: Drop unnecessary Linux capabilities inside the container (retain only a minimal safe bounding/effective set).
- **FR-6.2**: Set `PR_SET_NO_NEW_PRIVS` before `exec`ing the container entrypoint.
- **FR-6.3**: Apply a default `seccomp` allowlist/denylist filter (Phase 6) to block dangerous host-affecting syscalls (e.g., `kexec_load`, `mount`, `reboot`, `init_module`).

### FR-7: gRPC Control Plane (`rusckerd` ↔ Clients)
- **FR-7.1**: All control-plane operations—including node/container creation & lifecycle, bridge & point-to-point `veth` link creation/deletion, command execution (`exec`), and image management—must be exposed over a versioned **gRPC (Protobuf)** API served by the `rusckerd` daemon.
- **FR-7.2**: Listen on a Unix domain socket (`/run/ruscker/rusckerd.sock`) by default, with optional TCP bind (`--listen <addr:port>`) for remote/programmatic clients.
- **FR-7.3**: Support both **unary** command execution (capture stdout/stderr/exit code) and **bidirectional streaming** execution (interactive stdin/stdout/stderr/resize) over gRPC.
- **FR-7.4**: Keep the `ruscker` CLI a thin gRPC client so external tools, scripts, or orchestrators can drive `rusckerd` directly using the same `.proto` contract.

---

## 3. Non-Functional Requirements

| ID | Category | Requirement |
| :--- | :--- | :--- |
| **NFR-1** | **Testability** | 100% of domain/orchestration logic (CLI parsing, recipe parser, IPAM, link topology, state machine, cgroup/mount config builders) and gRPC handlers (with mocked ports) must be unit-testable without `root` privileges. |
| **NFR-2** | **Clean Cleanup** | Failed node or link creations must roll back partial host state (mounts, veths, IP leases, cgroups) via RAII or explicit cleanup. |
| **NFR-3** | **Performance** | Container cold start (from existing local image) should complete in < 200 ms on modern Linux hardware. |
| **NFR-4** | **Observability** | Clear, actionable error messages mapped cleanly to gRPC status codes (`InvalidArgument`, `NotFound`, `AlreadyExists`, `FailedPrecondition`, `Internal`). |
| **NFR-5** | **Safety** | Minimize `unsafe` Rust strictly to OS/syscall boundaries with explicit `// SAFETY:` comments. Never call raw `fork()` inside the multi-threaded `tokio` daemon; use a single-threaded `ruscker-init` helper subprocess. Zero `unwrap()`/`expect()` in non-test code. |
| **NFR-6** | **Privilege Separation** | Only `rusckerd` (and its `ruscker-init` helper) requires root/Linux capabilities; the `ruscker` CLI client runs unprivileged and communicates over the gRPC socket. |

---

## 4. Platform & Environment Constraints

- **Operating System**: Linux only (x86_64 or aarch64).
- **Kernel Version**: Linux >= 5.10 recommended (requires `cgroups v2` unified hierarchy, `overlayfs`, `veth`, `bridge`, `nftables`, `pivot_root`).
- **Privileges**: Requires `root` (or `CAP_SYS_ADMIN`, `CAP_NET_ADMIN`, `CAP_SYS_CHROOT`, `CAP_SETUID`, `CAP_SETGID`) for Phases 1–5. Rootless mode (`USER` namespace + userspace networking) is deferred.
- **Toolchain**: Rust stable (Edition 2021, MSRV >= 1.78).
- **State Directory**: Defaults to `/var/lib/ruscker` (overridable via `--root <path>` for testing and isolation).

---

## 5. Explicit Non-Goals (YAGNI)

To keep scope disciplined and aligned with YAGNI, the following are **explicitly out of scope** unless promoted by a future specification:
- macOS / Windows native support (no VM hypervisor management).
- Multi-host clustering, orchestration, or overlay networking (no Swarm / Kubernetes / VXLAN).
- Full Docker Engine HTTP REST API compatibility or Docker Compose YAML execution.
- Full BuildKit DAG parallel build cache or multi-stage builds (initial builder is linear).
- OCI Registry `push` and private registry OAuth/credential helpers (OCI `pull` is an optional Phase 6 stretch goal).
- AppArmor / SELinux policy generation.
- Rootless networking (`slirp4netns` / `pasta`) in initial phases.
