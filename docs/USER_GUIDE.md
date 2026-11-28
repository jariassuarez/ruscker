# User & Operator Guide — `ruscker`

This guide covers building, running, and operating `rusckerd` and `ruscker` for container lifecycle management, custom layered image builds, and multi-node virtual networking.

---

## 1. Starting the Daemon (`rusckerd`)

`rusckerd` performs all privileged Linux kernel operations and serves the `ruscker.v1` gRPC API.

```bash
# Default: Unix domain socket at /run/ruscker/rusckerd.sock, state at /var/lib/ruscker
sudo ./target/release/rusckerd

# Custom socket & state root (useful for local development)
sudo ./target/release/rusckerd \
  --socket /tmp/rusckerd.sock \
  --root /tmp/ruscker-state

# Optional TCP listener with mutual TLS (mTLS)
sudo ./target/release/rusckerd \
  --listen 0.0.0.0:50051 \
  --root /var/lib/ruscker \
  --tls-cert /etc/ruscker/server.pem \
  --tls-key /etc/ruscker/server-key.pem \
  --tls-ca /etc/ruscker/ca.pem
```

| Flag | Default | Description |
| :--- | :--- | :--- |
| `--socket <PATH>` | `/run/ruscker/rusckerd.sock` | Unix domain socket path for gRPC. |
| `--listen <ADDR:PORT>` | *(disabled)* | Optional TCP bind address (e.g. `127.0.0.1:50051`). |
| `--root <PATH>` | `/var/lib/ruscker` | Persistent state directory for images, nodes, networks, links, and logs. |
| `--tls-cert <PATH>` | *(disabled)* | Server TLS certificate PEM for TCP `--listen`. |
| `--tls-key <PATH>` | *(disabled)* | Server TLS private key PEM for TCP `--listen`. |
| `--tls-ca <PATH>` | *(disabled)* | Client CA certificate PEM to enforce mutual TLS (mTLS). |
| `--metrics-listen <ADDR:PORT>` | *(disabled)* | Optional HTTP bind address serving Prometheus `/metrics` and `/healthz` (e.g. `127.0.0.1:9100`). |

`rusckerd` automatically discovers `ruscker-init` in the same directory as its own executable (or override with `RUSCKER_INIT_BIN=/path/to/ruscker-init`). On startup, `rusckerd` reconciles persisted node state against live OS PIDs, marking dead nodes `Stopped` and cleaning residual cgroups.

For production hosts running systemd, install the included unit file [`deploy/rusckerd.service`](../deploy/rusckerd.service):
```bash
sudo install -m 0755 target/release/{rusckerd,ruscker,ruscker-init} /usr/local/bin/
sudo install -m 0644 deploy/rusckerd.service /etc/systemd/system/rusckerd.service
sudo systemctl daemon-reload && sudo systemctl enable --now rusckerd
```

---

## 2. Connecting with `ruscker` CLI

All `ruscker` subcommands accept global connection and TLS flags:
- Unix socket (default): `--endpoint unix:///run/ruscker/rusckerd.sock`
- Plain TCP: `--endpoint http://127.0.0.1:50051`
- TLS / mTLS TCP: `--endpoint https://127.0.0.1:50051 --tls-ca ca.pem --tls-cert client.pem --tls-key client-key.pem [--tls-domain rusckerd.local]`

---

## 3. Image Management & Custom Builds

### Importing a Base Rootfs Tarball or Pulling from an OCI Registry
Download an Alpine Linux minirootfs tarball (`.tar` or `.tar.gz`) and import it into the content-addressed layer store, **or** pull directly from Docker Hub / GHCR / any OCI Distribution v2 registry:

```bash
# Option 1: Import local tarball
ruscker image import ./alpine-minirootfs-3.24.4-x86_64.tar.gz alpine:3.24

# Option 2: Pull from an OCI registry (Docker Hub default or custom host)
ruscker image pull alpine:latest
ruscker image pull ghcr.io/org/app:v1

ruscker image ls
```

### Building Custom Images with a `Rusckerfile`
Create a build context directory with a `Rusckerfile`:

```dockerfile
# Example Rusckerfile
FROM alpine:3.24
WORKDIR /app
ENV APP_MODE=production
COPY hello.sh /app/hello.sh
RUN chmod +x /app/hello.sh && echo "built-ok" > /app/stamp.txt
CMD ["/app/hello.sh"]
```

Build and stream step-by-step progress over gRPC:
```bash
ruscker build -t my-app:v1 ./context-dir
# Or specify an alternate recipe file:
ruscker build -t my-app:v1 -f ./custom.Rusckerfile ./context-dir
```

Supported `Rusckerfile` instructions:
- `FROM <name[:tag]>` (must be first instruction)
- `WORKDIR <abs-path>` (no `..`)
- `ENV <KEY>=<VALUE>`
- `COPY <relative-src> <dst>` (canonicalized inside context dir; escapes rejected)
- `RUN <shell-command>` (runs `/bin/sh -c` in an isolated build namespace and commits the `overlayfs` `upperdir` diff)
- `CMD ["exe", "arg1", ...]` (JSON array; inherited automatically by `ruscker run --image`)

### Snapshotting a Node into an Image (`commit`)
Capture a node's writable `overlayfs` `upperdir` diff into a new immutable SHA-256 layer and register a new local image:
```bash
ruscker commit worker-1 my-app:snapshot
ruscker run --name worker-2 --image my-app:snapshot
```

### Removing Images
```bash
ruscker image rm my-app:v1
# Force removal even if referenced by an existing node:
ruscker image rm -f my-app:v1
```
Unreferenced SHA-256 layers are automatically pruned when no remaining image manifest points to them.

---

## 4. Node Lifecycle, Resource Limits, Logs & Exec

### Running a Node
```bash
# Run from a local image (inherits image CMD, WORKDIR, and ENV if command is omitted)
ruscker run --name web --image my-app:v1

# Override command, hostname, env, workdir, bind mounts / named volumes,
# cgroups v2 limits, and per-node security options
ruscker run \
  --name worker-1 \
  --hostname worker-1 \
  --image alpine:3.24 \
  -e ROLE=worker \
  -w /tmp \
  -v /host/data:/mnt/data:ro \
  -v app-data:/var/data \
  --memory 128m \
  --cpus 0.5 \
  --pids-limit 64 \
  --cap-drop NET_RAW \
  /bin/sh -c "echo started && sleep 300"

# Need extra capabilities (e.g. for a router node) or unconfined seccomp:
ruscker run --name router-1 --image alpine:3.24 --cap-add NET_ADMIN /bin/sleep 300
ruscker run --name debug-1 --image alpine:3.24 --seccomp-unconfined /bin/sleep 300

# Or run directly from an extracted rootfs directory (without overlayfs)
ruscker run --name raw-node --rootfs /tmp/alpine-rootfs /bin/sleep 60
```

### Persistent Named Volumes (`volume`)
Create host-managed persistent volumes stored under `<root>/volumes/<name>/data` and mount them into any node by name (`-v <name>:<target>[:ro]`):
```bash
ruscker volume create app-data
ruscker volume ls
ruscker run --name db --image alpine:3.24 -v app-data:/data /bin/sleep 300
ruscker volume rm app-data      # Fails if referenced by an existing node (use -f to force)
```

### Listing, Logs, Exec, Stop & Remove
```bash
ruscker ps                 # Running nodes only
ruscker ps -a              # All nodes (Created, Running, Stopped, Failed)

ruscker logs worker-1      # Dump captured stdout/stderr logs
ruscker logs -f worker-1   # Follow live log output
ruscker stats              # Live cgroups v2 memory, CPU, and PID usage for running nodes
ruscker stats worker-1     # Live stats for a specific node

# Unary exec (captures stdout/stderr/exit code)
ruscker exec worker-1 /bin/hostname
ruscker exec -e DEBUG=1 -w /tmp worker-1 /bin/sh -c "pwd && echo \$DEBUG"

# Interactive bidirectional streaming exec (relays stdin <-> stdout/stderr)
echo "hello stream" | ruscker exec -i worker-1 /bin/cat

ruscker stop -t 5 worker-1 # SIGTERM, wait 5s, then SIGKILL
ruscker rm worker-1        # Cleanup overlayfs, cgroup, and state
ruscker rm -f worker-1     # Force stop + remove
```

### Prometheus Metrics & Health Check
When `rusckerd` is started with `--metrics-listen 127.0.0.1:9100`, it exposes two lightweight HTTP endpoints:
```bash
curl http://127.0.0.1:9100/healthz   # returns "ok" (HTTP 200)
curl http://127.0.0.1:9100/metrics   # Prometheus 0.0.4 text format
```
Exported metrics include `ruscker_nodes_total{status=...}`, `ruscker_node_memory_bytes`, `ruscker_node_memory_limit_bytes`, `ruscker_node_cpu_usage_usec_total`, and `ruscker_node_pids_current`.

---

## 5. Multi-Node Networking Topologies

### Option A: Direct Point-to-Point `veth` Links (Container-to-Container)
Connect any two running nodes directly without a host bridge (ideal for router/switch/mesh topologies):

```bash
# Create a direct P2P veth pair: r1:eth1 (10.0.0.1/30) <--> r2:eth1 (10.0.0.2/30)
LINK_ID=$(ruscker link create r1:eth1 r2:eth1 \
  --ip-a 10.0.0.1/30 \
  --ip-b 10.0.0.2/30 \
  --mtu 1500)

ruscker link ls
ruscker link ls --node r1

ruscker exec r1 /bin/ping -c 2 10.0.0.2

# Tear down both ends cleanly
ruscker link rm "$LINK_ID"
```

### Option B: Managed Linux Bridge Networks with IPAM, NAT, Port Forwarding & `/etc/hosts`
```bash
# Create a bridge network with outbound nftables NAT masquerading
ruscker net create labnet --subnet 172.25.0.0/24 --nat
ruscker net ls

# Attach running nodes (allocates sequential IPs starting at .2, sets default route via .1,
# syncs peer names into /etc/hosts, and optionally forwards host ports via nftables DNAT)
ruscker link attach app-a labnet -p 8080:80/tcp
ruscker link attach app-b labnet --if-name eth0

ruscker exec app-a /bin/ping -c 2 app-b

# Cleanup: delete links first, then remove the network
ruscker link ls
ruscker link rm <link_id_a>
ruscker link rm <link_id_b>
ruscker net rm labnet
```

### Option C: Live Link Impairment (`tc netem`)
Simulate WAN latency, jitter, packet loss, or bandwidth throttling on any P2P or bridge link:
```bash
ruscker link impair "$LINK_ID" --delay-ms 40 --jitter-ms 5 --loss 1.5 --rate-kbit 10000
# Clear impairment back to lossless wire speed (all values default to 0):
ruscker link impair "$LINK_ID"
```

### Option D: Declarative Multi-Node Topologies (`topo up|down|status|exec`)
Describe bridges, nodes, port forwards, P2P links, and optional per-link `netem` impairment in a single YAML file (see [`examples/lab-mesh.yaml`](../examples/lab-mesh.yaml)):
```bash
ruscker topo up examples/lab-mesh.yaml
ruscker topo status examples/lab-mesh.yaml
ruscker topo exec examples/lab-mesh.yaml --cmd "hostname"
ruscker topo down examples/lab-mesh.yaml
```

### Option E: Batch Operations (Create, Exec, Stop, Remove Many)
```bash
# Create and start multiple nodes in a single RPC (pass --no-start to only create)
ruscker create-many --names r1,r2,r3 --image alpine:latest /bin/sleep 3600

# Wire multiple P2P links in a single RPC
ruscker link create-many \
  --spec r1:eth1=10.10.12.1/30--r2:eth1=10.10.12.2/30 \
  --spec r2:eth2=10.10.23.1/30--r3:eth1=10.10.23.2/30

# Execute one or many commands concurrently across one or many running nodes
ruscker exec-many --nodes r1,r2,r3 --cmd "hostname" --cmd "ip -o addr show"

# Batch teardown
ruscker link rm-many --ids <link_id_1>,<link_id_2>
ruscker stop-many --nodes r1,r2,r3 -t 1
ruscker rm-many --nodes r1,r2,r3
```

---

## 6. Troubleshooting

| Symptom | Cause | Fix |
| :--- | :--- | :--- |
| `PermissionDenied` on `StartNode`, `CreateNetwork`, or `CreateLink` | `rusckerd` is not running as `root` (needs `CAP_SYS_ADMIN` / `CAP_NET_ADMIN`). | Start `rusckerd` with `sudo`. |
| `sudo cargo test` fails with `rustup could not choose a version` | `sudo` resets `HOME` to `/root`. | Build as your normal user (`cargo test --test integration --no-run`) and run only the compiled test binary with `sudo`. |
| `mount overlayfs: EINVAL` | Host state directory (`--root`) is on a filesystem that does not support `overlayfs` upperdir (e.g. certain NFS or nested overlayfs mounts). | Point `--root` to a local `ext4`, `xfs`, or `tmpfs` path (e.g. `/var/lib/ruscker` or `/tmp/ruscker-state`). |
| `stop` takes 10 seconds on `/bin/sleep` | Linux PID 1 ignores `SIGTERM` unless it installs a custom signal handler, so `stop` waits the default 10s grace period before `SIGKILL`. | Pass `-t 1` (`ruscker stop -t 1 <node>`) when stopping processes that don't handle `SIGTERM`. |
