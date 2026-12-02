# ruscker

**ruscker** is a minimal, spec-driven Linux container runtime written in Rust on top of Linux kernel primitives (`unshare`/`setns` namespaces, `pivot_root`, `overlayfs`, `rtnetlink` bridges and direct container-to-container `veth` links, `cgroups v2`, capability dropping, `PR_SET_NO_NEW_PRIVS`, and classic BPF `seccomp`), controlled via a versioned **gRPC (`tonic`/Protobuf)** API.

> **Status:** `v0.4.1` — Phases 0–6 plus NAT/DNAT, embedded bridge UDP DNS, OCI `pull`, declarative YAML topologies (`up|down|status|exec` + YAML `netem`), TLS/mTLS, symmetric & per-direction `tc netem` impairment + `BatchUpdateLinks`, parallel batch gRPC/CLI commands, live `cgroups v2` `stats`, Prometheus `/metrics` & `/healthz`, `ruscker commit` snapshots, named volumes (`VolumeService`), per-node security options (`--cap-add`, `--cap-drop`, `--seccomp-unconfined`), and systemd/startup reconciliation.

---

## Architecture at a Glance

```mermaid
flowchart LR
    CLI["ruscker CLI / External gRPC Clients"] -->|"gRPC (UDS / TCP)"| D["rusckerd Daemon (tonic + domain)"]
    D -->|"spawn / exec / build / net"| INIT["ruscker-init (Single-threaded Helper)"]
    D -->|"rtnetlink / overlayfs / cgroups v2"| KERNEL["Linux Kernel"]
    INIT -->|"unshare / setns / pivot_root / seccomp"| KERNEL
```

- **`rusckerd`**: Privileged daemon exposing `NodeService`, `ImageService`, `NetworkService`, `LinkService`, and `VolumeService` over `/run/ruscker/rusckerd.sock` (or optional TCP) plus an optional Prometheus `/metrics` & `/healthz` HTTP endpoint (`--metrics-listen`).
- **`ruscker`**: Thin, unprivileged CLI client talking to `rusckerd` over gRPC.
- **`ruscker-init`**: Minimal single-threaded helper subprocess for safe `unshare`, `fork`, `setns`, `pivot_root`, `net-config`, and `seccomp`/capability hardening (zero `fork()`/`setns()` inside the multi-threaded `tokio` daemon).

---

## Key Capabilities

- **Userspace & Process Isolation**: `PID`, `UTS`, `MNT`, `IPC`, and `NET` namespaces, `pivot_root`, private mount propagation, `/proc`, read-only `/sys`, minimal `tmpfs` `/dev`, host bind mounts, and persistent named volumes (`ruscker volume create|ls|rm`, `-v mydata:/data`).
- **Content-Addressed Images, OCI Pull, `overlayfs` & Snapshots**: Import `.tar` / `.tar.gz` rootfs archives or pull directly from OCI Distribution v2 registries (`ruscker image pull alpine:latest`) with SHA-256 deduplication and path-traversal protection; mount per-node copy-on-write `overlayfs` layers and snapshot running/stopped nodes into new images (`ruscker commit <node> <name:tag>`).
- **Custom Image Builder (`Rusckerfile`)**: Build layered images with `FROM`, `WORKDIR`, `ENV`, `COPY`, `RUN`, and `CMD` via streaming `ImageService.BuildImage`.
- **Flexible Container Networking (`rtnetlink`, `nftables`, `tc netem`)**:
  - **Direct point-to-point `veth` links** between arbitrary pairs of running containers (`ruscker link create node-a:eth1 node-b:eth1 --ip-a ... --ip-b ...`).
  - **Managed Linux bridge networks** with persistent IPv4 IPAM, optional outbound `nftables` NAT (`--nat`), host-to-container DNAT port forwarding (`-p`), and automatic `/etc/hosts` sync (`ruscker net create`, `ruscker link attach`).
  - **Live link impairment** via `tc netem` (`ruscker link impair <id> --delay-ms ... --loss-pct ... --rate-kbps ...`).
- **Declarative Topologies & Batch Operations**:
  - Deploy/teardown multi-node topologies from YAML (`ruscker topo up examples/lab-mesh.yaml`, `ruscker topo down ...`).
  - Batch gRPC/CLI commands for creating multiple nodes, executing one or many commands across multiple nodes, and wiring multiple P2P links (`ruscker create-many`, `ruscker exec-many`, `ruscker link create-many`).
- **Resource Limits, Telemetry & Daemon Ergonomics**: `cgroups v2` (`--memory`, `--cpus`, `--pids-limit`), live `ruscker stats`, optional Prometheus `/metrics` & `/healthz` HTTP endpoint (`--metrics-listen`), captured container logs (`ruscker logs [-f]`), unary or interactive bidirectional streaming `exec` (`ruscker exec [-i]`), startup orphan reconciliation, and a ready-to-use `deploy/rusckerd.service` systemd unit.
- **Security Hardening & mTLS**: Minimal default Linux capability set with per-node overrides (`--cap-add`, `--cap-drop`, `--seccomp-unconfined`), `PR_SET_NO_NEW_PRIVS`, classic BPF `seccomp` denylist, and optional TLS / mutual TLS (`--tls-cert`, `--tls-key`, `--tls-ca`) for TCP gRPC listeners.

---

## Quick Start

### Prerequisites
- Linux kernel >= 5.10 with `overlayfs`, `cgroups v2`, and `rtnetlink`
- Rust stable >= 1.78 (`cargo`, `rustfmt`, `clippy`) and `protoc` (`sudo apt install protobuf-compiler`)
- `root` privileges for `rusckerd` (the `ruscker` CLI itself runs unprivileged)

### Build & Run
```bash
# 1. Build all three binaries (rusckerd, ruscker, ruscker-init)
cargo build --release

# 2. Start the privileged daemon (in terminal 1)
sudo ./target/release/rusckerd --socket /tmp/rusckerd.sock --root /tmp/ruscker-state

# 3. Import an Alpine minirootfs tarball (in terminal 2)
./target/release/ruscker --endpoint unix:///tmp/rusckerd.sock \
  image import ./alpine-minirootfs.tar.gz alpine:latest

# 4. Run two isolated nodes and interconnect them with a direct P2P veth link
./target/release/ruscker --endpoint unix:///tmp/rusckerd.sock \
  run --name node-a --image alpine:latest --memory 64m --pids-limit 32 /bin/sleep 300
./target/release/ruscker --endpoint unix:///tmp/rusckerd.sock \
  run --name node-b --image alpine:latest --memory 64m --pids-limit 32 /bin/sleep 300

./target/release/ruscker --endpoint unix:///tmp/rusckerd.sock \
  link create node-a:eth1 node-b:eth1 --ip-a 10.10.0.1/30 --ip-b 10.10.0.2/30

# 5. Verify connectivity via gRPC Exec
./target/release/ruscker --endpoint unix:///tmp/rusckerd.sock \
  exec node-a /bin/ping -c 2 10.10.0.2
```

### Running Tests
```bash
# Fast unprivileged unit test suite (60 tests)
cargo test

# Privileged Linux kernel integration suite (11 tests)
BIN=$(cargo test --test integration --no-run --message-format=json \
  | python3 -c "import sys,json; print([json.loads(l)['executable'] for l in sys.stdin if json.loads(l).get('target',{}).get('name')=='integration' and json.loads(l).get('executable')][0])")
sudo "$BIN" --ignored --nocapture --test-threads=1
```

---

## Documentation Index

| Document | Purpose |
| :--- | :--- |
| [docs/USER_GUIDE.md](docs/USER_GUIDE.md) | Complete operator guide: daemon setup, CLI reference, `Rusckerfile` recipes, P2P & bridge networking walkthroughs, and troubleshooting. |
| [docs/GRPC_API.md](docs/GRPC_API.md) | Complete `ruscker.v1` gRPC / Protobuf API reference (`NodeService`, `ImageService`, `NetworkService`, `LinkService`, `VolumeService`), streaming protocols, and status code mapping. |
| [docs/SECURITY.md](docs/SECURITY.md) | Security architecture, privilege separation, capability baseline, `NO_NEW_PRIVS`, `seccomp` BPF denylist, input validation, and threat model. |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Hexagonal layered architecture, Mermaid diagrams, module layout, on-disk state schema, and architectural tradeoffs. |
| [docs/REQUIREMENTS.md](docs/REQUIREMENTS.md) | Functional & non-functional requirements, platform constraints, and explicit non-goals. |
| [docs/SPECS.md](docs/SPECS.md) | Detailed technical specifications (Specs 0001–0007). |
| [docs/ROADMAP.md](docs/ROADMAP.md) | Phased delivery roadmap (Phases 0–6 completed, plus deferred stretch goals). |
| [AGENTS.md](AGENTS.md) | Normative engineering principles (KISS, DRY, SOLID, SoC, YAGNI), branch/PR policy, 6-stage TDD workflow, and Definition of Done. |
