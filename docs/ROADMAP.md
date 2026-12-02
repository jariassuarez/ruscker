# Roadmap — `ruscker`

This roadmap sequences `ruscker` into small, independently verifiable phases. Every phase follows the six-stage TDD workflow in [AGENTS.md](../AGENTS.md) and keeps each change focused on a single concern.

---

## Phase Status Summary

| Phase | Scope | Status | PR |
| :--- | :--- | :---: | :---: |
| **Phase 0** | Project foundation, `NodeService` proto, layered skeleton, CI gates | **Done** | #1 |
| **Phase 1** | `rusckerd` gRPC daemon, `ruscker-init` isolation, `ruscker` CLI, unary `Exec` | **Done** | #2 |
| **Phase 2** | Content-addressed images (`ImageService`), `overlayfs` layering, tar safety | **Done** | #3 |
| **Phase 3** | Bridge networks (`NetworkService`), direct P2P `veth` links (`LinkService`), IPAM, `rtnetlink` | **Done** | #5 |
| **Phase 4** | `cgroups v2` limits, container log capture/`StreamLogs`, bidirectional `ExecStream` | **Done** | #6 |
| **Phase 5** | `Rusckerfile` parser, `LinuxBuildOps`, streaming `ImageService.BuildImage`, default `CMD` inheritance | **Done** | #7 |
| **Phase 6** | Capability dropping, `PR_SET_NO_NEW_PRIVS`, classic BPF `seccomp` denylist | **Done** | #8 |
| **v0.2.0 Extensions** | `nftables` NAT & `-p` DNAT + `/etc/hosts`, OCI `image pull`, YAML `topo up\|down`, TCP TLS/mTLS, `tc netem` impairment, batch gRPC/CLI commands, startup reconciliation & systemd unit | **Done** | #12–#19 |
| **v0.3.0 Extensions** | Parallel `BatchExec`, `stop-many`/`rm-many`, `topo status\|exec` + YAML `netem`, embedded bridge UDP DNS, live `cgroups v2` `stats` | **Done** | #22–#26 |
| **v0.4.0 Extensions** | Prometheus `/metrics` & `/healthz` HTTP endpoint, `ruscker commit` snapshots (`CommitNode`), persistent named volumes (`VolumeService`), per-node `--cap-add` / `--cap-drop` / `--seccomp-unconfined` | **Done** | #28–#31 |
| **v0.4.1 Enhancements** | Per-direction `LinkService` impairment (`impairment_a` / `impairment_b` + `LinkSummary` observability) and `BatchUpdateLinks` RPC | **Done** | #35 |

> **Deferred Stretch Goals (not yet implemented):** Rootless mode (`CLONE_NEWUSER` + `pasta`) and strict allowlist `seccomp` profile.

## Phase Overview

```mermaid
flowchart LR
    P0["Phase 0: Foundation, Protobuf & CI"] --> P1["Phase 1: gRPC Daemon + Core Node Runtime"]
    P1 --> P2["Phase 2: Images & overlayfs"]
    P2 --> P3["Phase 3: Bridge Networks & P2P Veth Links"]
    P3 --> P4["Phase 4: cgroups v2, Streaming Exec & Lifecycle"]
    P4 --> P5["Phase 5: Custom Image Builder"]
    P5 --> P6["Phase 6: Security Hardening & Polish"]
```

---

## Phase 0: Project Foundation, Protobuf Contract & Tooling
**Goal:** Establish the Rust workspace, `.proto` schemas, layered module boundaries, error types, and CI/quality gates with zero runtime behavior yet.

- **Deliverables:**
  - `Cargo.toml` with minimal dependencies (`clap`, `tonic`, `prost`, `tokio`, `nix`, `serde`, `serde_json`, `thiserror`) and `build.rs` for `tonic-build`.
  - Initial `proto/ruscker/v1/` definitions (`node.proto`, `link.proto`, `network.proto`, `image.proto`).
  - Empty layered module skeleton (`cli/`, `grpc/`, `domain/`, `sys/`) and binary entrypoints (`ruscker`, `rusckerd`, `ruscker-init`) enforcing dependency direction.
  - Port traits defined in `domain/ports.rs` (only what Phase 1 needs — YAGNI).
  - Test harness setup: fast unprivileged unit tests + gated `#[ignore]` root integration test harness.
- **Exit Criteria:**
  - `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test` all pass.

---

## Phase 1: gRPC Daemon (`rusckerd`) & Core Node Runtime
**Goal:** Run a node from a local rootfs directory via gRPC (`NodeService.CreateNode`, `StartNode`, `Exec`) inside isolated `PID`, `UTS`, `MNT`, `IPC`, and `NET` namespaces.

- **Deliverables:**
  - `rusckerd` listening on `/run/ruscker/rusckerd.sock` (and optional `--listen` TCP) serving `NodeService`.
  - `ruscker` CLI client (`run`, `exec` unary) calling `rusckerd` over gRPC.
  - Single-threaded `ruscker-init` helper executing `unshare`, sync pipe handshake, `pivot_root`, private mount propagation, `/proc`, read-only `/sys`, minimal `/dev` nodes, and `execvp`.
  - Unary `NodeService.Exec` entering a running node's namespaces via `setns()`.
  - Accurate error-to-`tonic::Status` mapping and exit code propagation.
- **TDD & Verification:**
  - *Unit tests:* CLI parsing, env/bind-mount validation, path traversal rejection, gRPC `NodeService` handler tests with mocked `RuntimeOps`/`MountOps`.
  - *Root integration tests:* Start `rusckerd` on a temp socket, create/start a node via gRPC, verify PID 1, custom hostname, isolated `/proc`, host `/` unreachable, and `Exec` returns command stdout/exit code.
- **Explicit Non-Goals:** No images/overlayfs, no bridge/veth links, no cgroups, no bidirectional interactive streaming yet.

---

## Phase 2: Images & `overlayfs` Layering
**Goal:** Replace raw `--rootfs` directories with immutable, content-addressed image layers mounted via `overlayfs`, managed over `ImageService` gRPC.

- **Deliverables:**
  - `ImageService` (`ImportImage`, `ListImages`, `RemoveImage`) and CLI `ruscker image import|ls|rm`.
  - SHA-256 content-addressed layer storage under `<root>/images/layers/`.
  - `overlayfs` mount/unmount with RAII cleanup guard on failure or node exit.
  - Update `NodeService.CreateNode` to accept `image:tag` and mount image layers as `lowerdir` + per-node `upperdir`.
- **TDD & Verification:**
  - *Unit tests:* Manifest serialization, layer ordering (`lowerdir` formatting), reference counting before `RemoveImage`, tar path-traversal (`../`) rejection.
  - *Root integration tests:* Two nodes from the same image write different files to `/tmp/test` without seeing each other's changes or mutating the base layer.

---

## Phase 3: Bridge Networks & Point-to-Point `veth` Links (gRPC `LinkService` & `NetworkService`)
**Goal:** Interconnect nodes via both managed Linux bridges and direct container-to-container point-to-point `veth` pairs, driven over gRPC.

- **Deliverables:**
  - `NetworkService` (`CreateNetwork`, `ListNetworks`, `RemoveNetwork`) + default `ruscker0` bridge.
  - `LinkService` (`CreateLink`, `DeleteLink`, `ListLinks`) supporting **direct point-to-point `veth` pairs between any two running nodes** (with custom interface names, optional IPs/CIDR, and MTU) as well as bridge attachment.
  - Persistent IPAM allocator (CIDR parsing, lease allocation/release, concurrency safety).
  - Netlink (`rtnetlink`) adapter for bridge creation, `veth` pairs, moving peers into target `NET` namespaces, setting IPs/routes and `lo`.
  - Managed `/etc/hosts` for node-to-node name resolution on the same bridge network.
  - `nftables` NAT masquerading (outbound internet) and `-p host:container` DNAT port forwarding.
  - `--net none` air-gapped mode (ideal for nodes wired exclusively via explicit P2P `veth` links).
- **TDD & Verification:**
  - *Unit tests:* CIDR math, IPAM exhaustion/reuse/conflict tests, P2P link validation (duplicate interface names, stopped node, self-loop), port-mapping parser, `/etc/hosts` renderer, `LinkService`/`NetworkService` gRPC tests with mock `NetOps`.
  - *Root integration tests:* Node A pings Node B over a bridge (by IP and name); Node A pings Node B directly over a `LinkService.CreateLink` P2P `veth` (`--net none` on both nodes); deleting the link tears down interfaces in both namespaces; host reaches node TCP service via `-p`.

---

## Phase 4: `cgroups v2`, Streaming `Exec`/`Logs` & Full Node Lifecycle
**Goal:** Enforce resource limits and complete the full node lifecycle over gRPC (`StopNode`, `RemoveNode`, `ListNodes`, `InspectNode`, `ExecStream`, `StreamLogs`).

- **Deliverables:**
  - `cgroups v2` adapter (`--memory`, `--cpus`, `--pids-limit`) with cleanup on exit.
  - Bidirectional streaming `NodeService.ExecStream` for interactive shells (`ruscker exec -i`) and server-streaming `StreamLogs` (`ruscker logs -f`).
  - `ruscker ps [-a]`, `ruscker stop`, `ruscker rm [-f]` wired to `NodeService`.
  - Process reaper in `rusckerd` tracking node exits and updating persisted state atomically.
- **TDD & Verification:**
  - *Unit tests:* Byte/CPU limit parser (`256m`, `1.5`), state machine transition guards (cannot `rm` running without `-f`, cannot `exec` stopped), atomic state file persistence.
  - *Root integration tests:* Memory limit triggers OOM kill, `pids.max` rejects fork bomb, interactive `ExecStream` relays stdin/stdout/exit code, `stop` + `rm` leaves zero residual mounts/veths/cgroups.

---

## Phase 5: Custom Image Builder (`Rusckerfile`)
**Goal:** Build custom layered images from a declarative `Rusckerfile` via `ImageService.BuildImage` (server-streaming progress logs).

- **Deliverables:**
  - `Rusckerfile` lexer/parser (`FROM`, `WORKDIR`, `ENV`, `COPY`, `RUN`, `CMD`).
  - `ImageService.BuildImage` & `ruscker build -t <NAME:TAG> <CONTEXT_DIR>` executing each `RUN` in an isolated build node and committing `upperdir` diffs as immutable SHA-256 layers.
  - Layer deduplication when identical layer content is produced.
- **TDD & Verification:**
  - *Unit tests:* Parser valid/invalid syntax, line-number error reporting, `COPY` context-escape rejection, build plan generation.
  - *Root integration tests:* Build a multi-step image (`FROM alpine` → `RUN` → `COPY` → `CMD`), verify resulting node runs default `CMD` with expected files and env vars.

---

## Phase 6: Security Hardening & Optional Extensions
**Goal:** Harden the runtime boundary and evaluate stretch goals.

- **Deliverables:**
  - Drop Linux capabilities to a minimal safe set; enforce `PR_SET_NO_NEW_PRIVS`.
  - Default `seccomp` BPF filter blocking dangerous syscalls (`kexec_load`, `mount`, `reboot`, `ptrace`, etc.).
  - Optional stretch goals (only if promoted to formal specs):
    - Embedded DNS server on bridge gateway replacing `/etc/hosts`.
    - OCI Registry `pull` (Docker Hub / GHCR).
    - mTLS authentication for TCP gRPC listeners.
    - Rootless mode (`CLONE_NEWUSER` + UID/GID mapping + `pasta`).

---

## Risk Register & Mitigations

| Risk | Impact | Mitigation |
| :--- | :--- | :--- |
| **Calling `fork()` inside multi-threaded `tokio` daemon** | Deadlocks or UB when holding allocator/runtime locks | Never call `fork()` in `rusckerd`; spawn a dedicated single-threaded `ruscker-init` helper subprocess. |
| **Leaked host mounts / veths / cgroups on daemon crash** | Host networking or mount table left dirty | Wrap host resources in RAII drop guards; add startup reconciliation in `rusckerd` and cleanup in `RemoveNode`/`DeleteLink`. |
| **Host lacks `cgroups v2` or `overlayfs`** | Runtime failures with cryptic `ENOENT`/`EINVAL` | Add explicit preflight checks in `sys/` adapters mapped to clear gRPC `FailedPrecondition` errors. |
| **Privileged tests unrunnable in sandboxed CI** | Regressions at kernel boundary | Maximize unprivileged unit test coverage (domain + gRPC handlers via mocked ports); run root integration suite on a Linux VM/runner with `CAP_SYS_ADMIN` + `CAP_NET_ADMIN`. |
