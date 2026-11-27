# Technical Specifications — `ruscker`

This document defines the concrete contracts for the CLI, container runtime, image format, `Rusckerfile` builder, networking, `cgroups v2`, and state persistence.

---

## Spec 0001: CLI Surface (`ruscker` & `rusckerd`)

### Daemon (`rusckerd`)
- `--socket <PATH>`: Unix domain socket path for gRPC (default: `/run/ruscker/rusckerd.sock`).
- `--listen <ADDR:PORT>`: Optional TCP gRPC bind address (disabled by default).
- `--root <PATH>`: State directory (default: `/var/lib/ruscker`).
- `--log-level <error|warn|info|debug>`: Diagnostic logging level (default: `info`).

### Client (`ruscker`)
Global flags:
- `--endpoint <URI>`: Daemon gRPC endpoint (default: `unix:///run/ruscker/rusckerd.sock`; also supports `http://<host>:<port>`).
- `--log-level <error|warn|info|debug>`: Diagnostic logging level (default: `warn`).

### Commands

| Command | gRPC Service / RPC | Key Flags |
| :--- | :--- | :--- |
| `ruscker run [OPTS] <IMAGE> [CMD...]` | `NodeService.CreateNode` + `StartNode` (+ `Attach`/`Logs`) | `--name`, `--hostname`, `-d/--detach`, `-e KEY=VAL`, `-w <DIR>`, `-v SRC:DST[:ro]`, `--net <NAME\|none>`, `-p HOST:CONT`, `--memory <SIZE>`, `--cpus <FLOAT>`, `--pids-limit <N>`, `--rm` |
| `ruscker ps [-a]` | `NodeService.ListNodes` | `-a/--all`, `--json` |
| `ruscker exec [OPTS] <NODE> <CMD...>` | `NodeService.Exec` / `ExecStream` | `-i/--interactive`, `-e KEY=VAL`, `-w <DIR>` |
| `ruscker stop <NODE>` | `NodeService.StopNode` | `-t/--time <SECONDS>` |
| `ruscker rm [-f] <NODE>` | `NodeService.RemoveNode` | `-f/--force` |
| `ruscker logs <NODE>` | `NodeService.StreamLogs` | `-f/--follow` |
| `ruscker link create <A>:<IF_A> <B>:<IF_B>` | `LinkService.CreateLink` | `--ip-a <CIDR>`, `--ip-b <CIDR>`, `--mtu <N>` |
| `ruscker link ls` | `LinkService.ListLinks` | `--node <NODE>`, `--json` |
| `ruscker link rm <LINK_ID>` | `LinkService.DeleteLink` | — |
| `ruscker net create <NAME>` | `NetworkService.CreateNetwork` | `--subnet <CIDR>` (auto-allocated if omitted) |
| `ruscker net ls` | `NetworkService.ListNetworks` | `--json` |
| `ruscker net rm <NAME>` | `NetworkService.RemoveNetwork` | — |
| `ruscker image import <TARBALL> <NAME:TAG>` | `ImageService.ImportImage` | — |
| `ruscker image ls` | `ImageService.ListImages` | `--json` |
| `ruscker image rm [-f] <NAME:TAG>` | `ImageService.RemoveImage` | `-f/--force` |
| `ruscker build -t <NAME:TAG> <CONTEXT_DIR>` | `ImageService.BuildImage` | `-f/--file <PATH>` (default `<CONTEXT_DIR>/Rusckerfile`), `-t/--tag` |

### Exit Codes
- `0`: Success (or container exited with `0`).
- `125`: `ruscker` internal/CLI/setup error.
- `126`: Container command found but not executable.
- `127`: Container command not found.
- `128 + N`: Container terminated by signal `N`.
- Otherwise: Exact exit code of the container's PID 1 process.

---

## Spec 0002: Container Runtime & Namespaces

### Namespace Flags
Every container creates:
- `CLONE_NEWPID` (isolated PID tree; container entrypoint is PID 1)
- `CLONE_NEWUTS` (isolated hostname & domainname)
- `CLONE_NEWNS` (isolated mount table; root marked `MS_REC | MS_PRIVATE`)
- `CLONE_NEWIPC` (isolated SysV IPC & POSIX message queues)
- `CLONE_NEWNET` (isolated network stack, unless explicitly sharing host net—not enabled by default)

### Rootfs & Mount Sequence (Inside Child)
1. Remount `/` with `MS_REC | MS_PRIVATE`.
2. Ensure `merged` (or `rootfs`) is a bind-mount point (`MS_BIND | MS_REC`).
3. Apply user bind mounts (`-v host:container[:ro]`) relative to `merged` before `pivot_root`, validating that `container` path does not escape `merged`.
4. `pivot_root(merged, merged/.pivot_old)` and `chdir("/")`.
5. Mount `/proc` (`proc`, flags: `MS_NOSUID | MS_NOEXEC | MS_NODEV`).
6. Mount `/sys` (`sysfs`, flags: `MS_RDONLY | MS_NOSUID | MS_NOEXEC | MS_NODEV`).
7. Mount `/dev` as `tmpfs` (mode `0755`, size `64k`, `MS_NOSUID | MS_STRICTATIME`) and create minimal device nodes via `mknod`:
   - `/dev/null` (char 1:3, `0666`)
   - `/dev/zero` (char 1:5, `0666`)
   - `/dev/full` (char 1:7, `0666`)
   - `/dev/random` (char 1:8, `0666`)
   - `/dev/urandom` (char 1:9, `0666`)
   - `/dev/tty` (char 5:0, `0666`)
   - `/dev/pts` (`devpts`) and symlinks `/dev/fd`, `/dev/stdin`, `/dev/stdout`, `/dev/stderr`.
8. Unmount `/.pivot_old` with `MNT_DETACH` and remove `/.pivot_old`.

### `exec` Specification
1. Look up container in state store; verify status is `Running` and PID is alive.
2. Open `/proc/<pid>/ns/{ipc,uts,net,pid,mnt}`.
3. Join each namespace via `setns()` in order (`ipc`, `uts`, `net`, `pid`, `mnt`), then `fork()` so the exec'd process enters the container's PID namespace.
4. Join the container's `cgroup` (`cgroup.procs`), apply working directory and environment, drop capabilities, and `execvp`.

---

## Spec 0003: Image Format & `Rusckerfile` Builder

### Image Manifest Schema (`images/manifests/<name>_<tag>.json`)
```json
{
  "schema_version": 1,
  "name": "my-app",
  "tag": "latest",
  "created_at": "2026-11-27T21:00:00Z",
  "layers": [
    "sha256:a1b2c3...",
    "sha256:d4e5f6..."
  ],
  "config": {
    "cmd": ["/bin/sh"],
    "env": ["PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"],
    "workdir": "/"
  }
}
```
- `layers` is ordered bottom-to-top (index `0` is the base layer).
- When passed to `overlayfs`, `lowerdir` is formatted top-to-bottom (`layer[n-1]:...:layer[0]`).

### `Rusckerfile` Grammar (Minimal Subset)
Supported instructions (case-insensitive keywords, `#` comments, blank lines ignored):
- `FROM <image:tag>` — Required as the first non-comment instruction. Sets base layers and inherited config.
- `WORKDIR <path>` — Sets working directory for subsequent `RUN`/`COPY` and final image config.
- `ENV <KEY>=<VALUE>` — Adds/overrides an environment variable.
- `COPY <src> <dst>` — Copies files/directories from `<CONTEXT_DIR>/<src>` (rejecting path traversal outside `<CONTEXT_DIR>`) into the new layer at `<dst>`.
- `RUN <shell command>` — Executes `/bin/sh -c "<shell command>"` in an isolated build container with current layers mounted; commits non-empty `upperdir` as a new SHA-256 layer.
- `CMD ["exe", "arg1", ...]` — Sets default container command (JSON array syntax).

---

## Spec 0004: Networking, IPAM & Port Forwarding

### Default Network
- Name: `bridge` (kernel interface: `ruscker0`).
- Default subnet: `172.20.0.0/16`, gateway: `172.20.0.1`.
- User-created networks auto-allocate non-overlapping `/24` subnets from `172.21.0.0/16` unless `--subnet` is specified.

### IPAM Rules
- Gateway always takes `.1` (first usable host address).
- Container leases start at `.2` and skip already-allocated addresses.
- Lease state is persisted atomically under `networks/<name>.json` with file locking (`flock`).
- Deleting a container releases its IP lease.

### Interface Naming & Plumbing

#### Bridge Attachment
- Host veth name: `veth<first 8 chars of container_id>` (max 15 chars, Linux `IFNAMSIZ - 1`).
- Container veth name: `eth0`.
- Inside container `NET` namespace:
  - Bring `lo` UP (`127.0.0.1/8`).
  - Assign `<ip>/<prefix>` to `eth0` and bring `eth0` UP.
  - Add default route `0.0.0.0/0 via <gateway_ip> dev eth0`.
- On host:
  - Enable `net.ipv4.ip_forward = 1` (or warn/fail clearly if disabled).
  - Add `nftables` `ruscker` table with `postrouting` MASQUERADE rule for `<subnet>` leaving non-bridge interfaces.
  - For `-p host_port:container_port`, add `prerouting` and `output` DNAT rules redirecting `tcp dport <host_port>` to `<container_ip>:<container_port>`.

#### Point-to-Point (`veth`) Links Between Container Pairs
- Triggered via `LinkService.CreateLink` (`ruscker link create <node_a>:<if_a> <node_b>:<if_b>`).
- Validation:
  - Both `node_a` and `node_b` must be `Running` (distinct nodes; self-loops rejected unless explicitly allowed).
  - Interface names (`if_a`, `if_b`) must be valid Linux interface names (1–15 chars, no duplicates inside the target node's `NET` namespace).
- Kernel steps (via `rtnetlink`):
  1. Create a `veth` pair with temporary unique host names (`tmp_<id>a`, `tmp_<id>b`) and optional MTU.
  2. Move end A into `node_a`'s `NET` namespace (by PID/netns FD) and rename to `if_a`.
  3. Move end B into `node_b`'s `NET` namespace (by PID/netns FD) and rename to `if_b`.
  4. Inside each node's `NET` namespace, assign optional IPv4/CIDR (`ip_a`, `ip_b`) and set both interfaces `UP`.
  5. Persist link metadata (`link_id`, endpoints, IPs, MTU) in state store; on `DeleteLink` or when either endpoint node stops, delete the interface (Linux automatically tears down the peer `veth` end) and remove link metadata.

---

## Spec 0005: `cgroups v2` Resource Limits

- Requires unified `cgroups v2` mounted at `/sys/fs/cgroup`.
- Parent slice: `/sys/fs/cgroup/ruscker` with `+cpu +memory +pids` enabled in `cgroup.subtree_control`.
- Per-container cgroup: `/sys/fs/cgroup/ruscker/<container_id>`.

| CLI Flag | Format | cgroup v2 File | Value Mapping |
| :--- | :--- | :--- | :--- |
| `--memory` | `<N>[k\|m\|g]` (e.g. `256m`) | `memory.max` | Exact bytes (e.g. `268435456`) |
| `--cpus` | Positive float (e.g. `0.5`, `2.0`) | `cpu.max` | `<quota> 100000` where `quota = round(cpus * 100000)` |
| `--pids-limit` | Positive integer (e.g. `64`) | `pids.max` | `<N>` |

---

## Spec 0006: Container State Machine

```mermaid
stateDiagram-v2
    [*] --> Created: allocate ID, state, overlayfs
    Created --> Running: fork, setup cgroup/net, exec
    Created --> Failed: setup error (rollback resources)
    Running --> Stopped: process exits or stop()
    Stopped --> [*]: rm() (cleanup overlayfs, IP, state)
    Failed --> [*]: automatic rollback
```

State transitions are persisted atomically (write to `state.json.tmp`, `fsync`, `rename` to `state.json`) under an exclusive file lock.

---

## Spec 0007: gRPC Control Plane (`ruscker.v1`)

All client–daemon interactions use Protobuf v3 (`proto/ruscker/v1/*.proto`) served via `tonic`.

### Services & RPCs

| Service | RPC | Kind | Purpose |
| :--- | :--- | :--- | :--- |
| **`NodeService`** | `CreateNode` | Unary | Validate config, allocate ID/overlayfs, persist `Created` state |
| | `StartNode` | Unary | Spawn `ruscker-init`, attach cgroup & initial network, transition to `Running` |
| | `StopNode` | Unary | Send `SIGTERM` → grace timeout → `SIGKILL`, update state to `Stopped` |
| | `RemoveNode` | Unary | Teardown links, mounts, cgroup, IP leases, and state directory |
| | `ListNodes` | Unary | Return node summaries (filterable by status) |
| | `InspectNode` | Unary | Return full node config, runtime PID, interfaces, and cgroup limits |
| | `Exec` | Unary | Run a non-interactive command inside a running node; returns `stdout`, `stderr`, `exit_code` |
| | `ExecStream` | Bi-di Stream | Interactive command execution (client sends `stdin`/window resize; server streams `stdout`/`stderr`/exit) |
| | `StreamLogs` | Server Stream | Stream historical and optionally live (`follow`) stdout/stderr log chunks |
| **`LinkService`** | `CreateLink` | Unary | Create a point-to-point `veth` link between two running nodes (or attach a node to a bridge) |
| | `DeleteLink` | Unary | Remove an active link and clean up kernel interfaces |
| | `ListLinks` | Unary | List all active links (optionally filtered by `node_id`) |
| **`NetworkService`** | `CreateNetwork` | Unary | Create a Linux bridge and initialize its IPAM subnet |
| | `ListNetworks` | Unary | List bridge networks, CIDRs, and attached node counts |
| | `RemoveNetwork` | Unary | Delete bridge and IPAM state (fails with `FailedPrecondition` if nodes are attached) |
| **`ImageService`** | `ImportImage` | Client Stream / Unary | Import a local rootfs tarball into content-addressed layer storage |
| | `ListImages` | Unary | List local image manifests |
| | `RemoveImage` | Unary | Remove manifest and unreferenced layers |
| | `BuildImage` | Server Stream | Execute `Rusckerfile` steps and stream build progress logs |

### Domain Error → gRPC Status Mapping
| `DomainError` Variant | `tonic::Code` |
| :--- | :--- |
| `InvalidConfig` / `ValidationError` | `InvalidArgument` |
| `NotFound` (node, link, network, image) | `NotFound` |
| `AlreadyExists` (name, interface, IP conflict) | `AlreadyExists` |
| `InvalidState` (e.g., `Exec` on stopped node, `RemoveNetwork` in use) | `FailedPrecondition` |
| `PermissionDenied` (missing kernel capability) | `PermissionDenied` |
| `SystemError` / `IoError` | `Internal` |
