# Architecture — `ruscker`

This document describes the layered architecture, module boundaries, kernel interactions, on-disk layout, and core design tradeoffs of `ruscker`.

---

## 1. Architectural Style: Client–Daemon over gRPC + Hexagonal Core

To satisfy **Separation of Concerns**, **SOLID (SRP & DIP)**, **privilege separation**, and **unprivileged TDD**, `ruscker` splits into an unprivileged CLI client (`ruscker`) and a privileged daemon (`rusckerd`) communicating over **gRPC (`tonic` + `prost`)**. Inside `rusckerd`, pure orchestration logic is isolated from Linux kernel syscalls via narrow traits (ports):

```mermaid
flowchart TD
    subgraph Clients["Clients (Unprivileged)"]
        C1["ruscker CLI (clap + tonic client)"]
        C2["External gRPC Clients / Orchestrators"]
    end

    subgraph Daemon["rusckerd Daemon (Privileged)"]
        subgraph Transport["gRPC Transport Layer (src/grpc)"]
            G1["NodeService (Create, Start, Stop, Rm, List, Exec)"]
            G2["LinkService (CreateLink, DeleteLink, ListLinks)"]
            G3["NetworkService & ImageService"]
        end

        subgraph Domain["Domain & Orchestration Layer (src/domain)"]
            D1["Node / Container Lifecycle Service"]
            D2["Image & Build Service"]
            D3["Network, Link & IPAM Service"]
            D4["Resource Limit Planner"]
            P1["Ports / Traits (RuntimeOps, MountOps, NetOps, CgroupOps, StateStore)"]
        end

        subgraph Adapters["OS & Kernel Adapter Layer (src/sys)"]
            A1["Process Spawner & ruscker-init Helper (nix)"]
            A2["Mount, pivot_root & overlayfs (nix)"]
            A3["Netlink Bridge, P2P Veth & nftables (rtnetlink)"]
            A4["cgroups v2 Filesystem Writer"]
            A5["JSON State & Content-Addressed Store"]
        end
    end

    subgraph Kernel["Linux Kernel"]
        K1["Namespaces (PID, MNT, UTS, IPC, NET)"]
        K2["VFS / overlayfs"]
        K3["Netfilter / Bridge / Veth"]
        K4["cgroups v2"]
    end

    C1 -->|"gRPC (UDS / TCP)"| G1
    C1 -->|"gRPC (UDS / TCP)"| G2
    C1 -->|"gRPC (UDS / TCP)"| G3
    C2 -->|"gRPC (UDS / TCP)"| G1
    C2 -->|"gRPC (UDS / TCP)"| G2

    G1 --> D1
    G2 --> D3
    G3 --> D2
    G3 --> D3
    D1 --> P1
    D2 --> P1
    D3 --> P1
    D4 --> P1

    A1 -. "implements" .-> P1
    A2 -. "implements" .-> P1
    A3 -. "implements" .-> P1
    A4 -. "implements" .-> P1
    A5 -. "implements" .-> P1

    A1 --> K1
    A2 --> K2
    A3 --> K3
    A4 --> K4
```

### Dependency Rules
1. `proto/` defines the authoritative gRPC service and message schemas shared by `ruscker` and `rusckerd`.
2. `src/cli` depends only on the generated gRPC client stubs and formatting helpers—zero syscalls or domain logic.
3. `src/grpc` depends on `src/domain` and translates Protobuf ↔ domain types and `DomainError` ↔ `tonic::Status`.
4. `src/domain` **never** imports `tonic`, `nix`, `rtnetlink`, or kernel-specific paths. It depends only on `std`, `serde`, `thiserror`, and its own port traits.
5. `src/sys` implements `src/domain` port traits and isolates all `unsafe` syscalls and the single-threaded `ruscker-init` helper.
6. Unit tests inject fake/in-memory port implementations into `src/domain` and `src/grpc` and run without `root`.

---

## 2. Node Startup & Execution Lifecycle

Because `rusckerd` runs a multi-threaded `tokio`/`tonic` runtime, it **never calls raw `fork()` directly**. Instead, it spawns a lightweight single-threaded **`ruscker-init`** helper process (re-exec) and coordinates with it over a sync pipe so `rusckerd` can attach **cgroups** and **veth networking** *before* the node `exec`s its entrypoint:

```mermaid
sequenceDiagram
    participant Client as ruscker CLI / gRPC Client
    participant Daemon as rusckerd (gRPC + Domain)
    participant Net as Netlink / Cgroups / Store
    participant Init as ruscker-init (Single-threaded Helper -> PID 1)

    Client->>Daemon: gRPC CreateNode / StartNode
    Daemon->>Net: Resolve image layers & mount overlayfs (merged)
    Daemon->>Daemon: Create sync pipe (daemon <-> init)
    Daemon->>Init: Spawn ruscker-init (unshare PID, UTS, MNT, IPC, NET + fork)

    par Daemon Setup (Host Namespace)
        Daemon->>Net: Create cgroup v2 & add node PID to cgroup.procs
        Daemon->>Net: Create veth pair (bridge or P2P) & move peer into node NET NS
        Daemon->>Net: Persist node state (Running, PID, IPs)
        Daemon->>Init: Write "READY" token to sync pipe
    and Init Wait (New Namespaces)
        Init->>Init: Block reading sync pipe
    end

    Init->>Init: Configure loopback (lo) & interface IP + routes
    Init->>Init: sethostname() & write /etc/hosts, /etc/resolv.conf
    Init->>Init: setup_rootfs(): MS_PRIVATE, pivot_root, mount /proc, /sys, /dev
    Init->>Init: Drop capabilities, PR_SET_NO_NEW_PRIVS, seccomp
    Init->>Init: execvp(entrypoint, args)

    Daemon-->>Client: gRPC StartNodeResponse (node_id, pid, ips)
    Note over Client,Init: Subsequent gRPC Exec / CreateLink calls target the running node's PID namespaces
```

> **Why `ruscker-init` + sync pipe matters:**
> 1. Calling `fork()` in a multi-threaded `tokio` process risks deadlocks on allocator/mutex locks; spawning a single-threaded helper subprocess eliminates that class of UB.
> 2. Blocking `ruscker-init` on the sync pipe guarantees `cgroups v2` limits and initial `veth` interfaces are attached before the container's workload executes its first instruction.

---

## 3. Networking Topology (Bridge & Point-to-Point Links)

`rusckerd` supports two complementary link modes over `LinkService` / `NetworkService`:
1. **Bridge-attached links**: Container `eth0` ↔ host `veth` ↔ Linux bridge (`ruscker0` or user bridge) with IPAM, `/etc/hosts` resolution, NAT, and port forwarding.
2. **Direct point-to-point (P2P) `veth` links**: A `veth` pair whose two ends live directly inside **Container A's `NET` namespace** and **Container B's `NET` namespace**—no bridge required—allowing arbitrary mesh, ring, or router/switch topologies.

```mermaid
flowchart LR
    subgraph Internet["External Network"]
        EXT["Host NIC (eth0 / wlan0)"]
    end

    subgraph Host["Host Network Namespace"]
        NFT["nftables (NAT MASQUERADE & DNAT Port Forward)"]
        BR["Linux Bridge (ruscker0: 172.20.0.1/16)"]
        VH1["veth-n1 (host peer)"]
        VH2["veth-n2 (host peer)"]
        BR --- VH1
        BR --- VH2
        EXT --- NFT
        NFT --- BR
    end

    subgraph N1["Node 1 (NET NS)"]
        N1E0["eth0 (172.20.0.2/16)"]
        N1E1["eth1 (10.0.0.1/30)"]
        LO1["lo (127.0.0.1)"]
    end

    subgraph N2["Node 2 (NET NS)"]
        N2E0["eth0 (172.20.0.3/16)"]
        N2E1["eth1 (10.0.0.2/30)"]
        LO2["lo (127.0.0.1)"]
    end

    VH1 <-->|"bridge veth"| N1E0
    VH2 <-->|"bridge veth"| N2E0
    N1E1 <-->|"direct P2P veth link"| N2E1
```

### Container-to-Container Name Resolution
- **Phase 3 (KISS MVP):** Maintain a managed `/etc/hosts` bind-mounted into each container on the same network, updated when containers join/leave.
- **Phase 5 (Optional Upgrade):** Lightweight embedded UDP DNS responder bound to the bridge gateway IP (`172.20.0.1:53`) forwarding external queries to the host's upstream resolver.

---

## 4. Image Layering & `overlayfs`

Images are ordered stacks of immutable, content-addressed directories. Each running container gets its own writable `upperdir`, so multiple containers share base layers with zero copy overhead.

```mermaid
flowchart BT
    L0["Layer 0: sha256:aaa... (Alpine base rootfs - read-only)"]
    L1["Layer 1: sha256:bbb... (RUN apk add curl - read-only)"]
    L2["Layer 2: sha256:ccc... (COPY app /app - read-only)"]
    UP["Container upperdir (copy-on-write diff - read-write)"]
    WK["Container workdir (kernel internal scratch)"]
    MG["overlayfs merged view (container /)"]

    L0 --> MG
    L1 --> MG
    L2 --> MG
    UP --> MG
    WK -.-> MG
```

When building a new layer during `ruscker build`:
1. Mount `overlayfs` with existing image layers as `lowerdir` and a fresh `upperdir`.
2. Run the `RUN` command (or copy files for `COPY`) inside the mounted view.
3. Unmount `overlayfs`, hash and archive `upperdir` into a new immutable layer directory under `layers/sha256/<digest>/`, and record the new layer list in the image manifest.

---

## 5. On-Disk State Layout

All persistent state lives under `<root>` (default `/var/lib/ruscker`):

```text
/var/lib/ruscker/
├── images/
│   ├── manifests/
│   │   └── <name>_<tag>.json       # Image manifest (ordered layer digests, default CMD/ENV/WORKDIR)
│   └── layers/
│       └── <sha256>/               # Immutable extracted layer directory
├── containers/
│   └── <container_id>/
│       ├── config.json             # Immutable container spec (image, cmd, mounts, limits, net)
│       ├── state.json              # Mutable runtime state (Created|Running|Stopped, pid, ip, exit_code)
│       ├── upper/                  # overlayfs upperdir
│       ├── work/                   # overlayfs workdir
│       ├── merged/                 # overlayfs mountpoint
│       ├── hosts                   # Managed /etc/hosts for container networking
│       └── logs/
│           ├── stdout.log
│           └── stderr.log
└── networks/
    └── <network_name>.json         # Bridge name, CIDR subnet, gateway IP, allocated IP leases
└── volumes/
    └── <volume_name>/
        └── data/                   # Persistent named volume mountpoint
```

---

## 6. Module Structure

```text
proto/
└── ruscker/v1/
    ├── node.proto          # NodeService (Create, Start, Stop, Remove, List, Inspect, Exec, ExecStream, StreamLogs, Batch*, GetNodeStats)
    ├── image.proto         # ImageService (Import, Pull, List, Remove, BuildImage, CommitNode)
    ├── network.proto       # NetworkService (Create, List, Remove bridge networks)
    ├── link.proto          # LinkService (CreateLink, AttachBridge, DeleteLink, ListLinks, UpdateLink, Batch*)
    └── volume.proto        # VolumeService (CreateVolume, ListVolumes, RemoveVolume)

src/
├── lib.rs                  # Library root exporting cli, domain, grpc, proto, sys
├── proto.rs                # Generated tonic/prost bindings (ruscker.v1)
├── bin/
│   ├── ruscker.rs          # Unprivileged CLI binary (thin gRPC client)
│   ├── rusckerd.rs         # Privileged daemon binary (tonic gRPC server + composition root)
│   └── ruscker-init.rs     # Single-threaded helper (spawn, exec, build-run, net-config, net-del)
├── cli/
│   └── mod.rs              # Clap CLI definitions & flag parsers (run, ps, exec, logs, stop, rm, image, build, net, link)
├── grpc/
│   ├── mod.rs              # DomainError -> tonic::Status mapping
│   ├── node.rs             # NodeService handler (unary + ExecStream + StreamLogs)
│   ├── image.rs            # ImageService handler (unary + streaming BuildImage)
│   ├── network.rs          # NetworkService handler
│   └── link.rs             # LinkService handler
├── domain/
│   ├── mod.rs
│   ├── error.rs            # Unified typed DomainError (thiserror)
│   ├── ports.rs            # Narrow port traits (RuntimeOps, NodeStore, ImageStore, OverlayOps, NetOps, NetworkStore, LinkStore, CgroupOps, BuildOps)
│   ├── node.rs             # Node lifecycle state machine, validation, overlay & cgroup hooks
│   ├── image.rs            # ImageRef parser, overlay lowerdir formatter, ImageManager
│   ├── builder.rs          # Rusckerfile parser & ImageBuilder orchestration
│   ├── ipam.rs             # IPv4 CIDR math, IPAM lease allocation, port-mapping & /etc/hosts renderer
│   ├── network.rs          # Bridge network lifecycle & overlap prevention
│   ├── link.rs             # Bridge & direct P2P veth link validation & lease tracking
│   ├── cgroup.rs           # Memory/CPU/PID limit parsers & validation
│   └── security.rs         # Default SecurityProfile & classic BPF seccomp denylist builder
└── sys/
    ├── mod.rs
    ├── id.rs               # RandomIdGenerator (12-hex-char IDs)
    ├── store.rs            # Atomic JsonNodeStore
    ├── rootfs.rs           # pivot_root, bind mounts, /proc, /sys, minimal /dev
    ├── runtime.rs          # LinuxRuntime spawning ruscker-init for spawn/exec/signals
    ├── image_store.rs      # FsImageStore (SHA-256 deduplicated layers + safe tar extraction)
    ├── overlay.rs          # LinuxOverlayOps (overlayfs mount/unmount)
    ├── net_store.rs        # Atomic JsonNetworkStore & JsonLinkStore
    ├── network.rs          # LinuxNetOps (pure rtnetlink bridges, P2P veth, IP/route config)
    ├── cgroup.rs           # LinuxCgroupOps (cgroups v2 filesystem writer)
    ├── builder.rs          # LinuxBuildOps (COPY/RUN layer commits)
    └── security.rs         # prctl capability drop, capset, NO_NEW_PRIVS, seccomp BPF loader
```

---

## 7. Key Architectural Tradeoffs

| Decision | Chosen Approach | Alternative | Tradeoff / Rationale |
| :--- | :--- | :--- | :--- |
| **Control Plane** | Privileged `rusckerd` daemon + `ruscker` CLI over **gRPC (`tonic`)** | Daemonless CLI | Clean privilege separation, native streaming for `exec`/`logs`, easy programmatic control for topology builders/orchestrators, and serialized state mutations inside the daemon. Tradeoff: requires running `rusckerd` and maintaining `.proto` contracts. |
| **gRPC Transport** | Unix domain socket (`/run/ruscker/rusckerd.sock`) by default, optional TCP | TCP-only | UDS leverages Linux filesystem permissions (group-based access) with no open network port by default; TCP remains opt-in for remote control. |
| **Isolation Process** | Single-threaded `ruscker-init` subprocess spawned by `rusckerd` | `fork()` inside `rusckerd` | Eliminates multi-threaded `tokio` + `fork()` deadlock/UB hazards while keeping `ruscker-init` tiny and auditable. |
| **Networking API** | Netlink (`rtnetlink`) for bridges, P2P `veth` pairs, addresses, routes | Shelling out to `ip` / `brctl` | No external binary dependencies, structured errors, faster, and supports moving both ends of a `veth` into two distinct container `NET` namespaces cleanly. |
| **Rootfs Switch** | `pivot_root` | `chroot` | Properly replaces the root mount and prevents classic `chroot` escapes. Tradeoff: requires `new_root` to be a mount point and private mount propagation. |
| **Name Resolution** | Managed `/etc/hosts` first | Embedded DNS server | Satisfies KISS & YAGNI for Phase 3; easily swapped behind `NetOps` trait in Phase 6. |
