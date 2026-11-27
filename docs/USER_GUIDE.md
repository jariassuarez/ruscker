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

# Optional TCP listener (overrides --socket when set)
sudo ./target/release/rusckerd --listen 127.0.0.1:50051 --root /var/lib/ruscker
```

| Flag | Default | Description |
| :--- | :--- | :--- |
| `--socket <PATH>` | `/run/ruscker/rusckerd.sock` | Unix domain socket path for gRPC. |
| `--listen <ADDR:PORT>` | *(disabled)* | Optional TCP bind address (e.g. `127.0.0.1:50051`). |
| `--root <PATH>` | `/var/lib/ruscker` | Persistent state directory for images, nodes, networks, links, and logs. |

`rusckerd` automatically discovers `ruscker-init` in the same directory as its own executable, or you can override the path with `RUSCKER_INIT_BIN=/path/to/ruscker-init`.

---

## 2. Connecting with `ruscker` CLI

All `ruscker` subcommands accept a global `--endpoint` flag:
- Unix socket (default): `--endpoint unix:///run/ruscker/rusckerd.sock`
- TCP: `--endpoint http://127.0.0.1:50051`

---

## 3. Image Management & Custom Builds

### Importing a Base Rootfs Tarball
Download an Alpine Linux minirootfs tarball (`.tar` or `.tar.gz`) and import it into the content-addressed layer store:

```bash
ruscker image import ./alpine-minirootfs-3.24.4-x86_64.tar.gz alpine:3.24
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

# Override command, hostname, env, workdir, bind mounts, and cgroups v2 limits
ruscker run \
  --name worker-1 \
  --hostname worker-1 \
  --image alpine:3.24 \
  -e ROLE=worker \
  -w /tmp \
  -v /host/data:/mnt/data:ro \
  --memory 128m \
  --cpus 0.5 \
  --pids-limit 64 \
  /bin/sh -c "echo started && sleep 300"

# Or run directly from an extracted rootfs directory (without overlayfs)
ruscker run --name raw-node --rootfs /tmp/alpine-rootfs /bin/sleep 60
```

### Listing, Logs, Exec, Stop & Remove
```bash
ruscker ps                 # Running nodes only
ruscker ps -a              # All nodes (Created, Running, Stopped, Failed)

ruscker logs worker-1      # Dump captured stdout/stderr logs
ruscker logs -f worker-1   # Follow live log output

# Unary exec (captures stdout/stderr/exit code)
ruscker exec worker-1 /bin/hostname
ruscker exec -e DEBUG=1 -w /tmp worker-1 /bin/sh -c "pwd && echo \$DEBUG"

# Interactive bidirectional streaming exec (relays stdin <-> stdout/stderr)
echo "hello stream" | ruscker exec -i worker-1 /bin/cat

ruscker stop -t 5 worker-1 # SIGTERM, wait 5s, then SIGKILL
ruscker rm worker-1        # Cleanup overlayfs, cgroup, and state
ruscker rm -f worker-1     # Force stop + remove
```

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

### Option B: Managed Linux Bridge Networks with IPAM
```bash
# Create a bridge network (auto-allocates /24 from 172.21.0.0/16 if --subnet is omitted)
ruscker net create labnet --subnet 172.25.0.0/24
ruscker net ls

# Attach running nodes (allocates sequential IPs starting at .2 and sets default route via .1)
ruscker link attach app-a labnet
ruscker link attach app-b labnet --if-name eth0

ruscker exec app-a /bin/ping -c 2 172.25.0.3

# Cleanup: delete links first, then remove the network
ruscker link ls
ruscker link rm <link_id_a>
ruscker link rm <link_id_b>
ruscker net rm labnet
```

---

## 6. Troubleshooting

| Symptom | Cause | Fix |
| :--- | :--- | :--- |
| `PermissionDenied` on `StartNode`, `CreateNetwork`, or `CreateLink` | `rusckerd` is not running as `root` (needs `CAP_SYS_ADMIN` / `CAP_NET_ADMIN`). | Start `rusckerd` with `sudo`. |
| `sudo cargo test` fails with `rustup could not choose a version` | `sudo` resets `HOME` to `/root`. | Build as your normal user (`cargo test --test integration --no-run`) and run only the compiled test binary with `sudo`. |
| `mount overlayfs: EINVAL` | Host state directory (`--root`) is on a filesystem that does not support `overlayfs` upperdir (e.g. certain NFS or nested overlayfs mounts). | Point `--root` to a local `ext4`, `xfs`, or `tmpfs` path (e.g. `/var/lib/ruscker` or `/tmp/ruscker-state`). |
| `stop` takes 10 seconds on `/bin/sleep` | Linux PID 1 ignores `SIGTERM` unless it installs a custom signal handler, so `stop` waits the default 10s grace period before `SIGKILL`. | Pass `-t 1` (`ruscker stop -t 1 <node>`) when stopping processes that don't handle `SIGTERM`. |
