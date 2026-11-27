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
        .args(["--endpoint", &endpoint, "stop", "int-node"])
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
