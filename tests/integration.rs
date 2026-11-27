//! Privileged Linux kernel integration tests.
//!
//! Run with:
//! `sudo -E cargo test --test integration -- --ignored`

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn find_alpine_tarball() -> PathBuf {
    if let Ok(path) = std::env::var("RUSCKER_TEST_ROOTFS_TAR") {
        return PathBuf::from(path);
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    fs::read_dir(&manifest_dir)
        .expect("read manifest dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("alpine-minirootfs") && n.ends_with(".tar.gz"))
                .unwrap_or(false)
        })
        .expect("alpine-minirootfs*.tar.gz not found in repo root (or set RUSCKER_TEST_ROOTFS_TAR)")
}

fn wait_for_socket(socket: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if socket.exists() {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for daemon socket {}", socket.display());
}

#[test]
#[ignore = "requires root: sudo -E cargo test --test integration -- --ignored"]
fn phase1_grpc_node_isolation_and_exec() {
    let tarball = find_alpine_tarball();
    let test_dir = std::env::temp_dir().join(format!("ruscker-int-{}", std::process::id()));
    let rootfs = test_dir.join("rootfs");
    let state_root = test_dir.join("state");
    let socket = test_dir.join("rusckerd.sock");

    let _ = fs::remove_dir_all(&test_dir);
    fs::create_dir_all(&rootfs).expect("create temp rootfs");

    let tar_status = Command::new("tar")
        .args(["-xzf"])
        .arg(&tarball)
        .arg("-C")
        .arg(&rootfs)
        .status()
        .expect("extract alpine rootfs");
    assert!(tar_status.success(), "tar extraction failed");

    let daemon_bin = PathBuf::from(env!("CARGO_BIN_EXE_rusckerd"));
    let cli_bin = PathBuf::from(env!("CARGO_BIN_EXE_ruscker"));
    let init_bin = PathBuf::from(env!("CARGO_BIN_EXE_ruscker-init"));

    let _daemon = ChildGuard(
        Command::new(&daemon_bin)
            .env("RUSCKER_INIT_BIN", &init_bin)
            .arg("--socket")
            .arg(&socket)
            .arg("--root")
            .arg(&state_root)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn rusckerd"),
    );

    wait_for_socket(&socket, Duration::from_secs(5));
    let endpoint = format!("unix://{}", socket.display());

    // 1. Run isolated node
    let run_out = Command::new(&cli_bin)
        .args([
            "--endpoint",
            &endpoint,
            "run",
            "--name",
            "int-node",
            "--hostname",
            "isolated-box",
            "--rootfs",
        ])
        .arg(&rootfs)
        .args(["/bin/sleep", "60"])
        .output()
        .expect("ruscker run");
    assert!(
        run_out.status.success(),
        "ruscker run failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );

    // 2. Verify UTS namespace isolation via gRPC Exec
    let host_out = Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "exec", "int-node", "/bin/hostname"])
        .output()
        .expect("ruscker exec hostname");
    assert!(host_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&host_out.stdout).trim(),
        "isolated-box"
    );

    // 3. Verify PID namespace isolation (/proc/1/cmdline is /bin/sleep)
    let pid1_out = Command::new(&cli_bin)
        .args([
            "--endpoint",
            &endpoint,
            "exec",
            "int-node",
            "/bin/cat",
            "/proc/1/cmdline",
        ])
        .output()
        .expect("ruscker exec /proc/1/cmdline");
    assert!(pid1_out.status.success());
    let cmdline = String::from_utf8_lossy(&pid1_out.stdout);
    assert!(
        cmdline.contains("sleep"),
        "expected PID 1 to be sleep, got: {cmdline:?}"
    );

    // 4. Verify pivot_root isolation (Alpine rootfs active)
    let release_out = Command::new(&cli_bin)
        .args([
            "--endpoint",
            &endpoint,
            "exec",
            "int-node",
            "/bin/cat",
            "/etc/alpine-release",
        ])
        .output()
        .expect("ruscker exec alpine-release");
    assert!(release_out.status.success());

    // 5. Stop & remove node
    let stop_status = Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "stop", "-t", "1", "int-node"])
        .status()
        .expect("ruscker stop");
    assert!(stop_status.success());

    let rm_status = Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "rm", "int-node"])
        .status()
        .expect("ruscker rm");
    assert!(rm_status.success());

    let _ = fs::remove_dir_all(&test_dir);
}

#[test]
#[ignore = "requires root: sudo -E cargo test --test integration -- --ignored"]
fn phase2_image_import_and_overlayfs_isolation() {
    let tarball = find_alpine_tarball();
    let test_dir = std::env::temp_dir().join(format!("ruscker-p2-{}", std::process::id()));
    let state_root = test_dir.join("state");
    let socket = test_dir.join("rusckerd.sock");

    let _ = fs::remove_dir_all(&test_dir);
    fs::create_dir_all(&state_root).expect("create state dir");

    let daemon_bin = PathBuf::from(env!("CARGO_BIN_EXE_rusckerd"));
    let cli_bin = PathBuf::from(env!("CARGO_BIN_EXE_ruscker"));
    let init_bin = PathBuf::from(env!("CARGO_BIN_EXE_ruscker-init"));

    let _daemon = ChildGuard(
        Command::new(&daemon_bin)
            .env("RUSCKER_INIT_BIN", &init_bin)
            .arg("--socket")
            .arg(&socket)
            .arg("--root")
            .arg(&state_root)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn rusckerd"),
    );

    wait_for_socket(&socket, Duration::from_secs(5));
    let endpoint = format!("unix://{}", socket.display());

    // 1. Import Alpine tarball as alpine:test
    let imp = Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "image", "import"])
        .arg(&tarball)
        .arg("alpine:test")
        .output()
        .expect("image import");
    assert!(
        imp.status.success(),
        "image import failed: {}",
        String::from_utf8_lossy(&imp.stderr)
    );

    // 2. Start two nodes sharing the same alpine:test image via overlayfs
    for name in ["ovl-a", "ovl-b"] {
        let out = Command::new(&cli_bin)
            .args([
                "--endpoint",
                &endpoint,
                "run",
                "--name",
                name,
                "--image",
                "alpine:test",
                "/bin/sleep",
                "60",
            ])
            .output()
            .expect("run overlay node");
        assert!(
            out.status.success(),
            "run {name} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 3. Write distinct files in each node and verify overlayfs copy-on-write isolation
    let wa = Command::new(&cli_bin)
        .args([
            "--endpoint",
            &endpoint,
            "exec",
            "ovl-a",
            "/bin/sh",
            "-c",
            "echo from-a > /tmp/only-a",
        ])
        .status()
        .expect("write in ovl-a");
    assert!(wa.success());

    let check_b = Command::new(&cli_bin)
        .args([
            "--endpoint",
            &endpoint,
            "exec",
            "ovl-b",
            "/bin/sh",
            "-c",
            "test ! -e /tmp/only-a",
        ])
        .status()
        .expect("check isolation in ovl-b");
    assert!(
        check_b.success(),
        "ovl-b should not see ovl-a's upperdir file"
    );

    // 4. Stop and remove both nodes, then remove image
    for name in ["ovl-a", "ovl-b"] {
        assert!(Command::new(&cli_bin)
            .args(["--endpoint", &endpoint, "stop", "-t", "1", name])
            .status()
            .expect("stop")
            .success());
        assert!(Command::new(&cli_bin)
            .args(["--endpoint", &endpoint, "rm", name])
            .status()
            .expect("rm")
            .success());
    }

    assert!(Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "image", "rm", "alpine:test"])
        .status()
        .expect("image rm")
        .success());

    let _ = fs::remove_dir_all(&test_dir);
}

#[test]
#[ignore = "requires root: sudo -E cargo test --test integration -- --ignored"]
fn phase3_p2p_veth_and_bridge_interconnection() {
    let tarball = find_alpine_tarball();
    let test_dir = std::env::temp_dir().join(format!("ruscker-p3-{}", std::process::id()));
    let state_root = test_dir.join("state");
    let socket = test_dir.join("rusckerd.sock");

    let _ = fs::remove_dir_all(&test_dir);
    fs::create_dir_all(&state_root).expect("create state dir");

    let daemon_bin = PathBuf::from(env!("CARGO_BIN_EXE_rusckerd"));
    let cli_bin = PathBuf::from(env!("CARGO_BIN_EXE_ruscker"));
    let init_bin = PathBuf::from(env!("CARGO_BIN_EXE_ruscker-init"));

    let _daemon = ChildGuard(
        Command::new(&daemon_bin)
            .env("RUSCKER_INIT_BIN", &init_bin)
            .arg("--socket")
            .arg(&socket)
            .arg("--root")
            .arg(&state_root)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn rusckerd"),
    );

    wait_for_socket(&socket, Duration::from_secs(5));
    let endpoint = format!("unix://{}", socket.display());

    // 1. Import image & start two isolated nodes
    assert!(Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "image", "import"])
        .arg(&tarball)
        .arg("alpine:net")
        .status()
        .expect("image import")
        .success());

    for name in ["net-a", "net-b"] {
        assert!(Command::new(&cli_bin)
            .args([
                "--endpoint",
                &endpoint,
                "run",
                "--name",
                name,
                "--image",
                "alpine:net",
                "/bin/sleep",
                "60",
            ])
            .status()
            .expect("run node")
            .success());
    }

    // 2. Create direct point-to-point veth link between net-a and net-b
    let p2p_out = Command::new(&cli_bin)
        .args([
            "--endpoint",
            &endpoint,
            "link",
            "create",
            "net-a:eth1",
            "net-b:eth1",
            "--ip-a",
            "10.99.0.1/30",
            "--ip-b",
            "10.99.0.2/30",
        ])
        .output()
        .expect("link create");
    assert!(
        p2p_out.status.success(),
        "link create failed: {}",
        String::from_utf8_lossy(&p2p_out.stderr)
    );
    let p2p_id = String::from_utf8_lossy(&p2p_out.stdout).trim().to_string();

    // Verify net-a can ping net-b directly over the P2P veth pair
    let ping_p2p = Command::new(&cli_bin)
        .args([
            "--endpoint",
            &endpoint,
            "exec",
            "net-a",
            "/bin/ping",
            "-c",
            "1",
            "-W",
            "2",
            "10.99.0.2",
        ])
        .output()
        .expect("ping over p2p");
    assert!(
        ping_p2p.status.success(),
        "p2p ping failed: {}",
        String::from_utf8_lossy(&ping_p2p.stderr)
    );

    // Delete P2P link
    assert!(Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "link", "rm", &p2p_id])
        .status()
        .expect("link rm")
        .success());

    // 3. Create a bridge network and attach both nodes
    let net_name = format!("t{}", std::process::id() % 10000);
    assert!(Command::new(&cli_bin)
        .args([
            "--endpoint",
            &endpoint,
            "net",
            "create",
            &net_name,
            "--subnet",
            "172.29.0.0/24",
        ])
        .status()
        .expect("net create")
        .success());

    let att_a = Command::new(&cli_bin)
        .args([
            "--endpoint",
            &endpoint,
            "link",
            "attach",
            "net-a",
            &net_name,
        ])
        .output()
        .expect("attach a");
    assert!(att_a.status.success());
    let link_a = String::from_utf8_lossy(&att_a.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();

    let att_b = Command::new(&cli_bin)
        .args([
            "--endpoint",
            &endpoint,
            "link",
            "attach",
            "net-b",
            &net_name,
        ])
        .output()
        .expect("attach b");
    assert!(att_b.status.success());
    let link_b = String::from_utf8_lossy(&att_b.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();

    // Verify net-a (172.29.0.2) can ping net-b (172.29.0.3) over the bridge
    let ping_br = Command::new(&cli_bin)
        .args([
            "--endpoint",
            &endpoint,
            "exec",
            "net-a",
            "/bin/ping",
            "-c",
            "1",
            "-W",
            "2",
            "172.29.0.3",
        ])
        .output()
        .expect("ping over bridge");
    assert!(
        ping_br.status.success(),
        "bridge ping failed: {}",
        String::from_utf8_lossy(&ping_br.stderr)
    );

    // 4. Clean up links, network, nodes, and image
    for lid in [link_a, link_b] {
        assert!(Command::new(&cli_bin)
            .args(["--endpoint", &endpoint, "link", "rm", &lid])
            .status()
            .expect("link rm")
            .success());
    }
    assert!(Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "net", "rm", &net_name])
        .status()
        .expect("net rm")
        .success());
    for name in ["net-a", "net-b"] {
        assert!(Command::new(&cli_bin)
            .args(["--endpoint", &endpoint, "stop", "-t", "1", name])
            .status()
            .expect("stop")
            .success());
        assert!(Command::new(&cli_bin)
            .args(["--endpoint", &endpoint, "rm", name])
            .status()
            .expect("rm")
            .success());
    }
    assert!(Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "image", "rm", "alpine:net"])
        .status()
        .expect("image rm")
        .success());

    let _ = fs::remove_dir_all(&test_dir);
}

#[test]
#[ignore = "requires root: sudo -E cargo test --test integration -- --ignored"]
fn phase4_cgroups_logs_and_exec_stream() {
    use std::io::Write;

    let tarball = find_alpine_tarball();
    let test_dir = std::env::temp_dir().join(format!("ruscker-p4-{}", std::process::id()));
    let state_root = test_dir.join("state");
    let socket = test_dir.join("rusckerd.sock");

    let _ = fs::remove_dir_all(&test_dir);
    fs::create_dir_all(&state_root).expect("create state dir");

    let daemon_bin = PathBuf::from(env!("CARGO_BIN_EXE_rusckerd"));
    let cli_bin = PathBuf::from(env!("CARGO_BIN_EXE_ruscker"));
    let init_bin = PathBuf::from(env!("CARGO_BIN_EXE_ruscker-init"));

    let _daemon = ChildGuard(
        Command::new(&daemon_bin)
            .env("RUSCKER_INIT_BIN", &init_bin)
            .arg("--socket")
            .arg(&socket)
            .arg("--root")
            .arg(&state_root)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn rusckerd"),
    );

    wait_for_socket(&socket, Duration::from_secs(5));
    let endpoint = format!("unix://{}", socket.display());

    assert!(Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "image", "import"])
        .arg(&tarball)
        .arg("alpine:p4")
        .status()
        .expect("image import")
        .success());

    // 1. Run node with cgroups v2 limits and stdout log output
    let run_out = Command::new(&cli_bin)
        .args([
            "--endpoint",
            &endpoint,
            "run",
            "--name",
            "cg-node",
            "--image",
            "alpine:p4",
            "--memory",
            "64m",
            "--pids-limit",
            "16",
            "/bin/sh",
            "-c",
            "echo hello-from-logs; sleep 60",
        ])
        .output()
        .expect("run cg-node");
    assert!(
        run_out.status.success(),
        "run cg-node failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    let node_id = String::from_utf8_lossy(&run_out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string();

    // Give container shell a moment to flush stdout
    thread::sleep(Duration::from_millis(200));

    // 2. Verify cgroups v2 files were written
    let cg_dir = PathBuf::from("/sys/fs/cgroup/ruscker").join(&node_id);
    assert_eq!(
        fs::read_to_string(cg_dir.join("pids.max")).unwrap().trim(),
        "16"
    );
    assert_eq!(
        fs::read_to_string(cg_dir.join("memory.max"))
            .unwrap()
            .trim(),
        "67108864"
    );

    // 3. Verify StreamLogs returns captured stdout
    let logs_out = Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "logs", "cg-node"])
        .output()
        .expect("ruscker logs");
    assert!(logs_out.status.success());
    assert!(
        String::from_utf8_lossy(&logs_out.stdout).contains("hello-from-logs"),
        "unexpected logs: {}",
        String::from_utf8_lossy(&logs_out.stdout)
    );

    // 4. Verify bidirectional ExecStream relays stdin -> stdout
    let mut exec_child = Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "exec", "-i", "cg-node", "/bin/cat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn exec -i");
    exec_child
        .stdin
        .take()
        .unwrap()
        .write_all(b"ping-stream\n")
        .unwrap();
    let exec_out = exec_child.wait_with_output().expect("wait exec -i");
    assert!(exec_out.status.success());
    assert_eq!(String::from_utf8_lossy(&exec_out.stdout), "ping-stream\n");

    // 5. Cleanup node & verify cgroup directory removed
    assert!(Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "stop", "-t", "1", "cg-node"])
        .status()
        .expect("stop")
        .success());
    assert!(Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "rm", "cg-node"])
        .status()
        .expect("rm")
        .success());
    assert!(!cg_dir.exists(), "cgroup dir should be removed after rm");

    assert!(Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "image", "rm", "alpine:p4"])
        .status()
        .expect("image rm")
        .success());

    let _ = fs::remove_dir_all(&test_dir);
}

#[test]
#[ignore = "requires root: sudo -E cargo test --test integration -- --ignored"]
fn phase5_rusckerfile_build_and_run_default_cmd() {
    let tarball = find_alpine_tarball();
    let test_dir = std::env::temp_dir().join(format!("ruscker-p5-{}", std::process::id()));
    let state_root = test_dir.join("state");
    let ctx_dir = test_dir.join("ctx");
    let socket = test_dir.join("rusckerd.sock");

    let _ = fs::remove_dir_all(&test_dir);
    fs::create_dir_all(&state_root).expect("create state dir");
    fs::create_dir_all(&ctx_dir).expect("create context dir");

    fs::write(ctx_dir.join("greeting.txt"), "hello-from-build\n").expect("write greeting");
    fs::write(
        ctx_dir.join("Rusckerfile"),
        "\
FROM alpine:base
WORKDIR /app
ENV BUILD_MARKER=ok
COPY greeting.txt /app/greeting.txt
RUN echo built-layer > /app/layer.txt
CMD [\"/bin/sh\", \"-c\", \"cat /app/greeting.txt /app/layer.txt && echo $BUILD_MARKER && sleep 60\"]
",
    )
    .expect("write Rusckerfile");

    let daemon_bin = PathBuf::from(env!("CARGO_BIN_EXE_rusckerd"));
    let cli_bin = PathBuf::from(env!("CARGO_BIN_EXE_ruscker"));
    let init_bin = PathBuf::from(env!("CARGO_BIN_EXE_ruscker-init"));

    let _daemon = ChildGuard(
        Command::new(&daemon_bin)
            .env("RUSCKER_INIT_BIN", &init_bin)
            .arg("--socket")
            .arg(&socket)
            .arg("--root")
            .arg(&state_root)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn rusckerd"),
    );

    wait_for_socket(&socket, Duration::from_secs(5));
    let endpoint = format!("unix://{}", socket.display());

    assert!(Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "image", "import"])
        .arg(&tarball)
        .arg("alpine:base")
        .status()
        .expect("import base")
        .success());

    let build_out = Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "build", "-t", "custom:v1"])
        .arg(&ctx_dir)
        .output()
        .expect("ruscker build");
    assert!(
        build_out.status.success(),
        "ruscker build failed: {}",
        String::from_utf8_lossy(&build_out.stderr)
    );

    // Run without specifying CMD (inherits built CMD, WORKDIR, ENV)
    let run_out = Command::new(&cli_bin)
        .args([
            "--endpoint",
            &endpoint,
            "run",
            "--name",
            "built-node",
            "--image",
            "custom:v1",
        ])
        .output()
        .expect("run custom:v1");
    assert!(
        run_out.status.success(),
        "run custom:v1 failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );

    thread::sleep(Duration::from_millis(200));

    let logs = Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "logs", "built-node"])
        .output()
        .expect("logs");
    let log_str = String::from_utf8_lossy(&logs.stdout);
    assert!(log_str.contains("hello-from-build"), "logs: {log_str}");
    assert!(log_str.contains("built-layer"), "logs: {log_str}");
    assert!(log_str.contains("ok"), "logs: {log_str}");

    assert!(Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "stop", "-t", "1", "built-node"])
        .status()
        .expect("stop")
        .success());
    assert!(Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "rm", "built-node"])
        .status()
        .expect("rm")
        .success());
    assert!(Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "image", "rm", "custom:v1"])
        .status()
        .expect("rm custom")
        .success());
    assert!(Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "image", "rm", "alpine:base"])
        .status()
        .expect("rm base")
        .success());

    let _ = fs::remove_dir_all(&test_dir);
}

#[test]
#[ignore = "requires root: sudo -E cargo test --test integration -- --ignored"]
fn phase6_security_hardening_no_new_privs_caps_seccomp() {
    let tarball = find_alpine_tarball();
    let test_dir = std::env::temp_dir().join(format!("ruscker-p6-{}", std::process::id()));
    let state_root = test_dir.join("state");
    let socket = test_dir.join("rusckerd.sock");

    let _ = fs::remove_dir_all(&test_dir);
    fs::create_dir_all(&state_root).expect("create state dir");

    let daemon_bin = PathBuf::from(env!("CARGO_BIN_EXE_rusckerd"));
    let cli_bin = PathBuf::from(env!("CARGO_BIN_EXE_ruscker"));
    let init_bin = PathBuf::from(env!("CARGO_BIN_EXE_ruscker-init"));

    let _daemon = ChildGuard(
        Command::new(&daemon_bin)
            .env("RUSCKER_INIT_BIN", &init_bin)
            .arg("--socket")
            .arg(&socket)
            .arg("--root")
            .arg(&state_root)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn rusckerd"),
    );

    wait_for_socket(&socket, Duration::from_secs(5));
    let endpoint = format!("unix://{}", socket.display());

    assert!(Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "image", "import"])
        .arg(&tarball)
        .arg("alpine:sec")
        .status()
        .expect("image import")
        .success());

    assert!(Command::new(&cli_bin)
        .args([
            "--endpoint",
            &endpoint,
            "run",
            "--name",
            "sec-node",
            "--image",
            "alpine:sec",
            "/bin/sleep",
            "60",
        ])
        .status()
        .expect("run sec-node")
        .success());

    // 1. Verify NoNewPrivs: 1 and Seccomp: 2 (filter mode) in /proc/self/status
    let status_out = Command::new(&cli_bin)
        .args([
            "--endpoint",
            &endpoint,
            "exec",
            "sec-node",
            "/bin/cat",
            "/proc/self/status",
        ])
        .output()
        .expect("exec cat /proc/self/status");
    assert!(status_out.status.success());
    let status_txt = String::from_utf8_lossy(&status_out.stdout);
    assert!(
        status_txt.contains("NoNewPrivs:\t1"),
        "expected NoNewPrivs=1, got:\n{status_txt}"
    );
    assert!(
        status_txt.contains("Seccomp:\t2"),
        "expected Seccomp=2, got:\n{status_txt}"
    );

    // 2. Verify CAP_SYS_ADMIN (bit 21) is dropped in CapEff
    let cap_eff_hex = status_txt
        .lines()
        .find_map(|l| l.strip_prefix("CapEff:\t"))
        .expect("CapEff line present")
        .trim();
    let cap_eff = u64::from_str_radix(cap_eff_hex, 16).expect("parse CapEff hex");
    assert_eq!(
        cap_eff & (1u64 << 21),
        0,
        "CAP_SYS_ADMIN must be dropped (CapEff={cap_eff_hex})"
    );

    // 3. Verify mount syscall is blocked inside container
    let mount_out = Command::new(&cli_bin)
        .args([
            "--endpoint",
            &endpoint,
            "exec",
            "sec-node",
            "/bin/mount",
            "-t",
            "tmpfs",
            "tmpfs",
            "/tmp",
        ])
        .output()
        .expect("exec mount");
    assert!(
        !mount_out.status.success(),
        "mount inside hardened container must be denied"
    );

    assert!(Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "stop", "-t", "1", "sec-node"])
        .status()
        .expect("stop")
        .success());
    assert!(Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "rm", "sec-node"])
        .status()
        .expect("rm")
        .success());
    assert!(Command::new(&cli_bin)
        .args(["--endpoint", &endpoint, "image", "rm", "alpine:sec"])
        .status()
        .expect("image rm")
        .success());

    let _ = fs::remove_dir_all(&test_dir);
}
