# ruscker

**ruscker** is a minimal, spec-driven Linux container runtime written in Rust on top of Linux kernel primitives (`unshare`/`setns` namespaces, `pivot_root`, `overlayfs`, `rtnetlink` bridges and direct container-to-container `veth` links, `cgroups v2`, capability dropping, `PR_SET_NO_NEW_PRIVS`, and classic BPF `seccomp`), controlled via a versioned **gRPC (`tonic`/Protobuf)** API.

> **Status:** Phases 0–6 implemented on `develop` (PRs #1–#8).

---

## Architecture at a Glance

```mermaid
flowchart LR
    CLI["ruscker CLI / External gRPC Clients"] -->|"gRPC (UDS / TCP)"| D["rusckerd Daemon (tonic + domain)"]
    D -->|"spawn / exec / build / net"| INIT["ruscker-init (Single-threaded Helper)"]
    D -->|"rtnetlink / overlayfs / cgroups v2"| KERNEL["Linux Kernel"]
    INIT -->|"unshare / setns / pivot_root / seccomp"| KERNEL
```

- **`rusckerd`**: Privileged daemon exposing `NodeService`, `ImageService`, `NetworkService`, and `LinkService` over `/run/ruscker/rusckerd.sock` (or optional TCP).
- **`ruscker`**: Thin, unprivileged CLI client talking to `rusckerd` over gRPC.
- **`ruscker-init`**: Minimal single-threaded helper subprocess for safe `unshare`, `fork`, `setns`, `pivot_root`, `net-config`, and `seccomp`/capability hardening (zero `fork()`/`setns()` inside the multi-threaded `tokio` daemon).

---

## Key Capabilities

- **Userspace & Process Isolation**: `PID`, `UTS`, `MNT`, `IPC`, and `NET` namespaces, `pivot_root`, private mount propagation, `/proc`, read-only `/sys`, minimal `tmpfs` `/dev`, and read-only/read-write bind mounts (`-v`).
- **Content-Addressed Images & `overlayfs`**: Import `.tar` / `.tar.gz` rootfs archives with SHA-256 deduplication and path-traversal protection; mount per-node copy-on-write `overlayfs` layers.
- **Custom Image Builder (`Rusckerfile`)**: Build layered images with `FROM`, `WORKDIR`, `ENV`, `COPY`, `RUN`, and `CMD` via streaming `ImageService.BuildImage`.
- **Flexible Container Networking (`rtnetlink`)**:
  - **Direct point-to-point `veth` links** between arbitrary pairs of running containers (`ruscker link create node-a:eth1 node-b:eth1 --ip-a ... --ip-b ...`).
  - **Managed Linux bridge networks** with persistent IPv4 IPAM (`ruscker net create`, `ruscker link attach`).
- **Resource Limits & Streaming**: `cgroups v2` (`--memory`, `--cpus`, `--pids-limit`), captured container logs (`ruscker logs [-f]`), and unary or interactive bidirectional streaming `exec` (`ruscker exec [-i]`).
- **Security Hardening**: Minimal default Linux capability set, `PR_SET_NO_NEW_PRIVS`, and classic BPF `seccomp` denylist applied before `execvp`.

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
# Fast unprivileged unit test suite (39 tests)
cargo test

# Privileged Linux kernel integration suite (6 tests, Phases 1–6)
cargo test --test integration --no-run
sudo <printed-integration-binary-path> --ignored --nocapture --test-threads=1
```

---

## Documentation Index

| Document | Purpose |
| :--- | :--- |
| [docs/USER_GUIDE.md](docs/USER_GUIDE.md) | Complete operator guide: daemon setup, CLI reference, `Rusckerfile` recipes, P2P & bridge networking walkthroughs, and troubleshooting. |
| [docs/GRPC_API.md](docs/GRPC_API.md) | Complete `ruscker.v1` gRPC / Protobuf API reference (`NodeService`, `ImageService`, `NetworkService`, `LinkService`), streaming protocols, and status code mapping. |
| [docs/SECURITY.md](docs/SECURITY.md) | Security architecture, privilege separation, capability baseline, `NO_NEW_PRIVS`, `seccomp` BPF denylist, input validation, and threat model. |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Hexagonal layered architecture, Mermaid diagrams, module layout, on-disk state schema, and architectural tradeoffs. |
| [docs/REQUIREMENTS.md](docs/REQUIREMENTS.md) | Functional & non-functional requirements, platform constraints, and explicit non-goals. |
| [docs/SPECS.md](docs/SPECS.md) | Detailed technical specifications (Specs 0001–0007). |
| [docs/ROADMAP.md](docs/ROADMAP.md) | Phased delivery roadmap (Phases 0–6 completed, plus deferred stretch goals). |
| [AGENTS.md](AGENTS.md) | Normative engineering principles (KISS, DRY, SOLID, SoC, YAGNI), branch/PR policy, 6-stage TDD workflow, and Definition of Done. |
