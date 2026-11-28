# gRPC API Reference — `ruscker.v1`

All control-plane communication with `rusckerd` uses **gRPC over HTTP/2 with Protobuf v3** (`proto/ruscker/v1/*.proto`). External tools, topology orchestrators, and test harnesses can generate clients in any language (Rust, Go, Python, etc.) directly from `proto/ruscker/v1/`.

- **Default Endpoint:** Unix domain socket `unix:///run/ruscker/rusckerd.sock`
- **Optional TCP Endpoint:** `http://<host>:<port>` or `https://<host>:<port>` with TLS/mTLS (when `rusckerd --listen <addr:port> [--tls-cert ... --tls-key ... --tls-ca ...]` is configured)
- **Proto Package:** `ruscker.v1`

---

## 1. Error & Status Code Mapping

All services translate typed `DomainError` variants into standard gRPC status codes:

| `DomainError` | gRPC `Code` | Typical Causes |
| :--- | :--- | :--- |
| `InvalidConfig` | `INVALID_ARGUMENT` (3) | Invalid name/hostname, malformed CIDR/memory/CPU limit, path traversal (`..`), invalid `Rusckerfile` syntax |
| `NotFound` | `NOT_FOUND` (5) | Unknown node, image, network, link, or tarball path |
| `AlreadyExists` | `ALREADY_EXISTS` (6) | Duplicate node/network name, overlapping subnet, interface name already attached to node |
| `InvalidState` | `FAILED_PRECONDITION` (9) | `Exec`/`CreateLink` on non-running node, `RemoveNode` on running node without `force`, `RemoveNetwork` with active leases, exhausted IPAM subnet |
| `PermissionDenied` | `PERMISSION_DENIED` (7) | Missing Linux capabilities (`CAP_SYS_ADMIN` / `CAP_NET_ADMIN`) |
| `System` | `INTERNAL` (13) | Unexpected kernel/OS or I/O failure |

---

## 2. `NodeService` (`proto/ruscker/v1/node.proto`)

| RPC | Streaming | Request → Response | Description |
| :--- | :--- | :--- | :--- |
| `CreateNode` | Unary | `CreateNodeRequest` → `CreateNodeResponse` | Validates config, resolves named volumes in `mounts`, mounts `overlayfs` (when `image` is set), inherits image defaults (`cmd`, `env`, `workdir`), applies optional `security` (`cap_add`, `cap_drop`, `seccomp_unconfined`), and persists `Created` state. |
| `StartNode` | Unary | `StartNodeRequest` → `StartNodeResponse` | Spawns isolated node via `ruscker-init`, applies `cgroups v2` limits, transitions to `Running` and returns `pid`. |
| `StopNode` | Unary | `StopNodeRequest` → `StopNodeResponse` | Sends `SIGTERM`, waits `timeout_seconds` (default 10s), then `SIGKILL`; updates state to `Stopped`. |
| `RemoveNode` | Unary | `RemoveNodeRequest` → `RemoveNodeResponse` | Stops node if `force=true`, removes cgroup, unmounts `overlayfs`, deletes state directory. |
| `ListNodes` | Unary | `ListNodesRequest` → `ListNodesResponse` | Refreshes process liveness and returns `NodeSummary` list (`include_stopped` controls filtering). |
| `InspectNode` | Unary | `InspectNodeRequest` → `InspectNodeResponse` | Returns full config, `summary`, `mounts`, `exit_code`, and `limits`. |
| `Exec` | Unary | `ExecRequest` → `ExecResponse` | Runs a non-interactive command inside a running node's namespaces; returns `exit_code`, `stdout`, `stderr`. |
| `ExecStream` | Bi-di | `stream ExecStreamInput` → `stream ExecStreamOutput` | Interactive command execution. First client message **must** be `ExecStart`; subsequent messages carry `stdin` bytes. Server streams `stdout`/`stderr` chunks and terminates with `exit_code`. |
| `StreamLogs` | Server | `StreamLogsRequest` → `stream LogChunk` | Streams captured `stdout.log` / `stderr.log` chunks (`is_stderr` flag). When `follow=true`, tails live output until the node stops. |
| `BatchCreateNodes` | Unary | `BatchCreateNodesRequest` → `BatchCreateNodesResponse` | Creates (and optionally starts when `start=true`) multiple nodes in one request, returning per-item results (`node_id`, `name`, `pid`, `error`). |
| `BatchExec` | Unary | `BatchExecRequest` → `BatchExecResponse` | Executes one or many commands concurrently across one or many running nodes (preserving input order), returning per-`(node, command)` results. |
| `BatchStopNodes` | Unary | `BatchStopNodesRequest` → `BatchStopNodesResponse` | Stops multiple nodes in one request, returning per-node action results. |
| `BatchRemoveNodes` | Unary | `BatchRemoveNodesRequest` → `BatchRemoveNodesResponse` | Removes multiple nodes in one request (supports `force=true`), returning per-node action results. |
| `GetNodeStats` | Unary | `GetNodeStatsRequest` → `GetNodeStatsResponse` | Reads live `cgroups v2` memory, CPU (`usage_usec`), and PID usage for a specific node or all running nodes. |

### `NodeStatus` Enum
`NODE_STATUS_UNSPECIFIED (0)`, `NODE_STATUS_CREATED (1)`, `NODE_STATUS_RUNNING (2)`, `NODE_STATUS_STOPPED (3)`, `NODE_STATUS_FAILED (4)`.

---

## 3. `ImageService` (`proto/ruscker/v1/image.proto`)

| RPC | Streaming | Request → Response | Description |
| :--- | :--- | :--- | :--- |
| `ImportImage` | Unary | `ImportImageRequest` → `ImportImageResponse` | Hashes `.tar` / `.tar.gz` with SHA-256, safely extracts into deduplicated layer store, and saves manifest (`name:tag`). |
| `ListImages` | Unary | `ListImagesRequest` → `ListImagesResponse` | Lists all local image manifests (`name`, `tag`, `layers`, `created_at`). |
| `RemoveImage` | Unary | `RemoveImageRequest` → `RemoveImageResponse` | Checks active node references (unless `force=true`), removes manifest, and prunes unreferenced SHA-256 layers. |
| `BuildImage` | Server | `BuildImageRequest` → `stream BuildProgress` | Parses `Rusckerfile`, executes `FROM`/`WORKDIR`/`ENV`/`COPY`/`RUN`/`CMD` steps, streams step logs, and sends final `done=true` message with `ImageSummary`. |
| `PullImage` | Unary | `PullImageRequest` → `PullImageResponse` | Pulls an image from an OCI Distribution v2 registry (Docker Hub, GHCR, etc.), downloads/extracts layers into the content-addressed store, and returns `ImageSummary`. |
| `CommitNode` | Unary | `CommitNodeRequest` → `CommitNodeResponse` | Snapshots a node's writable `overlayfs` `upperdir` into a new immutable SHA-256 layer and saves a new image manifest (`name:tag`). |

---

## 4. `NetworkService` (`proto/ruscker/v1/network.proto`)

| RPC | Streaming | Request → Response | Description |
| :--- | :--- | :--- | :--- |
| `CreateNetwork` | Unary | `CreateNetworkRequest` → `CreateNetworkResponse` | Creates a Linux bridge (`rbr-<name>`), assigns `.1` gateway IP, optionally enables outbound `nftables` NAT (`nat=true`), and persists IPAM state. Auto-allocates a non-overlapping `/24` from `172.21.0.0/16` if `subnet` is empty. |
| `ListNetworks` | Unary | `ListNetworksRequest` → `ListNetworksResponse` | Lists bridge networks (`name`, `bridge_name`, `subnet`, `gateway`, `attached_nodes`). |
| `RemoveNetwork` | Unary | `RemoveNetworkRequest` → `RemoveNetworkResponse` | Deletes Linux bridge and IPAM state; fails with `FAILED_PRECONDITION` if nodes are still attached. |

---

## 5. `LinkService` (`proto/ruscker/v1/link.proto`)

| RPC | Streaming | Request → Response | Description |
| :--- | :--- | :--- | :--- |
| `CreateLink` | Unary | `CreateLinkRequest` → `CreateLinkResponse` | Creates a **direct point-to-point `veth` pair** between two distinct running nodes (`node_a:if_a` ↔ `node_b:if_b`) with optional `ip_a`, `ip_b` (CIDR), and `mtu`. |
| `AttachBridge` | Unary | `AttachBridgeRequest` → `AttachBridgeResponse` | Allocates the next IPv4 lease from `network_name`, creates a `veth` pair attached to the host bridge, moves peer into `node_id` as `if_name` (default `eth0`), configures IP + default route, syncs `/etc/hosts`, and installs any requested `ports` (`nftables` DNAT). |
| `DeleteLink` | Unary | `DeleteLinkRequest` → `DeleteLinkResponse` | Removes the kernel `veth` interface (automatically destroying its peer), removes DNAT rules, releases any IPAM lease, and deletes link metadata. |
| `ListLinks` | Unary | `ListLinksRequest` → `ListLinksResponse` | Lists all active links (optionally filtered by `node_id` or node name), including any active per-end `impairment_a` / `impairment_b` profiles. |
| `UpdateLink` | Unary | `UpdateLinkRequest` → `UpdateLinkResponse` | Applies or clears `tc netem` link impairment (`delay_ms`, `jitter_ms`, `loss_percent`, `rate_kbit`) on an existing link. Supports a shared `impairment` fallback and optional per-direction overrides (`impairment_a` for `if_a`, `impairment_b` for `if_b`). |
| `BatchCreateLinks` | Unary | `BatchCreateLinksRequest` → `BatchCreateLinksResponse` | Creates multiple direct P2P `veth` links in a single RPC, returning per-item results (`link_id`, `error`). |
| `BatchDeleteLinks` | Unary | `BatchDeleteLinksRequest` → `BatchDeleteLinksResponse` | Deletes multiple links in a single RPC, returning per-link action results. |
| `BatchUpdateLinks` | Unary | `BatchUpdateLinksRequest` → `BatchUpdateLinksResponse` | Updates `tc netem` impairment (symmetric or per-direction) for multiple links under a single link-update lock, preserving request order and reporting per-link errors without aborting the batch. Rejects empty requests with `INVALID_ARGUMENT`; Tonic's default 4 MiB message limit comfortably accommodates thousands of link updates per request. |

### `LinkKind` Enum
`LINK_KIND_UNSPECIFIED (0)`, `LINK_KIND_P2P_VETH (1)`, `LINK_KIND_BRIDGE (2)`.

---

## 6. `VolumeService` (`proto/ruscker/v1/volume.proto`)

| RPC | Streaming | Request → Response | Description |
| :--- | :--- | :--- | :--- |
| `CreateVolume` | Unary | `CreateVolumeRequest` → `CreateVolumeResponse` | Validates the volume name and creates a persistent host directory under `<root>/volumes/<name>/data`. |
| `ListVolumes` | Unary | `ListVolumesRequest` → `ListVolumesResponse` | Lists all named volumes (`name`, `mountpoint`). |
| `RemoveVolume` | Unary | `RemoveVolumeRequest` → `RemoveVolumeResponse` | Removes a named volume; fails with `FAILED_PRECONDITION` if referenced by an existing node unless `force=true`. |
