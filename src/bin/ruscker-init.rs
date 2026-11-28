//! Single-threaded helper binary spawned by `rusckerd` to perform Linux
//! namespace isolation (`unshare`, `setns`, `fork`, `pivot_root`, `execvp`)
//! safely outside the multi-threaded `tokio` daemon.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::Command;

use nix::sched::{setns, unshare, CloneFlags};
use nix::sys::wait::{waitpid, WaitStatus};
use nix::unistd::{chdir, dup2, fork, pipe, sethostname, ForkResult};

use ruscker::domain::ports::SpawnSpec;
use ruscker::domain::security::SecurityProfile;
use ruscker::sys::builder::BuildRunSpec;
use ruscker::sys::network::{
    apply_current_netns_netem, configure_current_netns, delete_current_netns_link, NetConfigSpec,
    NetDelSpec, NetemRunSpec,
};
use ruscker::sys::rootfs::setup_rootfs;
use ruscker::sys::runtime::ExecSpec;
use ruscker::sys::security::apply_security_profile;

const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    let res = match mode.as_str() {
        "spawn" => run_spawn(),
        "exec" => run_exec(),
        "build-run" => run_build_step(),
        "net-config" => run_net_config(),
        "net-del" => run_net_del(),
        "net-netem" => run_net_netem(),
        other => Err(format!("unknown ruscker-init mode '{other}'")),
    };

    if let Err(err) = res {
        eprintln!("ruscker-init error: {err}");
        std::process::exit(1);
    }
}

fn run_spawn() -> Result<(), String> {
    let stdin = io::stdin();
    let mut lines = stdin.lock().lines();

    let spec_line = lines
        .next()
        .ok_or_else(|| "missing spawn spec on stdin".to_string())?
        .map_err(|e| format!("read spawn spec: {e}"))?;
    let spec: SpawnSpec =
        serde_json::from_str(&spec_line).map_err(|e| format!("parse spawn spec: {e}"))?;

    let flags = CloneFlags::CLONE_NEWUTS
        | CloneFlags::CLONE_NEWPID
        | CloneFlags::CLONE_NEWNS
        | CloneFlags::CLONE_NEWIPC
        | CloneFlags::CLONE_NEWNET;
    unshare(flags).map_err(|e| format!("unshare: {e}"))?;

    let (read_fd, write_fd) = pipe().map_err(|e| format!("pipe: {e}"))?;

    // SAFETY: `ruscker-init` is strictly single-threaded; no other threads exist before fork().
    match unsafe { fork().map_err(|e| format!("fork: {e}"))? } {
        ForkResult::Parent { child } => {
            drop(read_fd);
            let mut stdout = io::stdout().lock();
            writeln!(stdout, "{}", child.as_raw()).map_err(|e| format!("write pid: {e}"))?;
            stdout.flush().map_err(|e| format!("flush pid: {e}"))?;

            // Wait for daemon "READY" handshake before letting child exec.
            let ready = lines
                .next()
                .ok_or_else(|| "daemon closed stdin before READY".to_string())?
                .map_err(|e| format!("read READY: {e}"))?;
            if ready.trim() != "READY" {
                return Err(format!("expected READY, got '{}'", ready.trim()));
            }

            let mut writer = File::from(write_fd);
            writer
                .write_all(b"1")
                .map_err(|e| format!("signal child GO: {e}"))?;
            Ok(())
        }
        ForkResult::Child => {
            drop(write_fd);
            let mut reader = File::from(read_fd);
            let mut buf = [0u8; 1];
            if let Err(err) = reader.read_exact(&mut buf) {
                eprintln!("child sync read failed: {err}");
                std::process::exit(1);
            }
            drop(reader);

            if let Err(err) = init_child_and_exec(&spec) {
                eprintln!("child init failed: {err}");
                std::process::exit(1);
            }
            unreachable!("exec should replace child process")
        }
    }
}

fn init_child_and_exec(spec: &SpawnSpec) -> Result<(), String> {
    // Open host-side log files *before* pivot_root so open FDs remain valid inside container.
    let log_files = if let Some(ref log_dir) = spec.log_dir {
        std::fs::create_dir_all(log_dir).map_err(|e| format!("create log dir: {e}"))?;
        let out = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_dir.join("stdout.log"))
            .map_err(|e| format!("open stdout.log: {e}"))?;
        let err = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_dir.join("stderr.log"))
            .map_err(|e| format!("open stderr.log: {e}"))?;
        Some((out, err))
    } else {
        None
    };

    sethostname(&spec.hostname).map_err(|e| format!("sethostname: {e}"))?;
    setup_rootfs(&spec.rootfs, &spec.mounts).map_err(|e| e.to_string())?;
    chdir(&spec.workdir).map_err(|e| format!("chdir workdir: {e}"))?;

    let devnull = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")
        .map_err(|e| format!("open /dev/null: {e}"))?;
    let null_fd = devnull.as_raw_fd();
    let _ = dup2(null_fd, 0);

    if let Some((out, err)) = log_files {
        let _ = dup2(out.as_raw_fd(), 1);
        let _ = dup2(err.as_raw_fd(), 2);
    } else {
        let _ = dup2(null_fd, 1);
        let _ = dup2(null_fd, 2);
    }

    let sec_profile = SecurityProfile::from_options(&spec.security).map_err(|e| e.to_string())?;
    apply_security_profile(&sec_profile).map_err(|e| e.to_string())?;
    exec_command(&spec.command, &spec.env)
}

fn run_exec() -> Result<(), String> {
    let raw = std::env::var("RUSCKER_EXEC_SPEC")
        .map_err(|_| "missing RUSCKER_EXEC_SPEC environment variable".to_string())?;
    let spec: ExecSpec = serde_json::from_str(&raw).map_err(|e| format!("parse exec spec: {e}"))?;

    let ns_order = [
        ("ipc", CloneFlags::CLONE_NEWIPC),
        ("uts", CloneFlags::CLONE_NEWUTS),
        ("net", CloneFlags::CLONE_NEWNET),
        ("pid", CloneFlags::CLONE_NEWPID),
        ("mnt", CloneFlags::CLONE_NEWNS),
    ];

    for (ns_name, flag) in ns_order {
        let ns_path = format!("/proc/{}/ns/{ns_name}", spec.target_pid);
        let file = File::open(&ns_path).map_err(|e| format!("open {ns_path}: {e}"))?;
        setns(&file, flag).map_err(|e| format!("setns {ns_name}: {e}"))?;
    }

    // SAFETY: `ruscker-init` is strictly single-threaded; fork enters the target PID namespace.
    match unsafe { fork().map_err(|e| format!("fork for exec: {e}"))? } {
        ForkResult::Parent { child } => match waitpid(child, None) {
            Ok(WaitStatus::Exited(_, code)) => std::process::exit(code),
            Ok(WaitStatus::Signaled(_, sig, _)) => std::process::exit(128 + sig as i32),
            Ok(_) => std::process::exit(1),
            Err(e) => Err(format!("waitpid: {e}")),
        },
        ForkResult::Child => {
            if !spec.workdir.is_empty() {
                chdir(spec.workdir.as_str()).map_err(|e| format!("chdir exec workdir: {e}"))?;
            }
            apply_security_profile(&SecurityProfile::default()).map_err(|e| e.to_string())?;
            if let Err(err) = exec_command(&spec.command, &spec.env) {
                eprintln!("exec failed: {err}");
                std::process::exit(127);
            }
            unreachable!("exec should replace child process")
        }
    }
}

fn exec_command(command: &[String], env: &[String]) -> Result<(), String> {
    let program = command.first().ok_or_else(|| "empty command".to_string())?;
    let mut cmd = Command::new(program);
    cmd.args(&command[1..])
        .env_clear()
        .env("PATH", DEFAULT_PATH)
        .env("TERM", "xterm-256color");

    for entry in env {
        if let Some((k, v)) = entry.split_once('=') {
            cmd.env(k, v);
        }
    }

    let err = cmd.exec();
    Err(format!("execvp {program}: {err}"))
}

fn run_net_config() -> Result<(), String> {
    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .map_err(|e| format!("read net-config spec: {e}"))?;
    let spec: NetConfigSpec =
        serde_json::from_str(&line).map_err(|e| format!("parse net-config spec: {e}"))?;

    let ns_path = format!("/proc/{}/ns/net", spec.target_pid);
    let file = File::open(&ns_path).map_err(|e| format!("open {ns_path}: {e}"))?;
    setns(&file, CloneFlags::CLONE_NEWNET).map_err(|e| format!("setns net: {e}"))?;

    configure_current_netns(&spec).map_err(|e| e.to_string())
}

fn run_net_del() -> Result<(), String> {
    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .map_err(|e| format!("read net-del spec: {e}"))?;
    let spec: NetDelSpec =
        serde_json::from_str(&line).map_err(|e| format!("parse net-del spec: {e}"))?;

    let ns_path = format!("/proc/{}/ns/net", spec.target_pid);
    let file = File::open(&ns_path).map_err(|e| format!("open {ns_path}: {e}"))?;
    setns(&file, CloneFlags::CLONE_NEWNET).map_err(|e| format!("setns net: {e}"))?;

    delete_current_netns_link(&spec.ifname).map_err(|e| e.to_string())
}

fn run_net_netem() -> Result<(), String> {
    let mut line = String::new();
    io::stdin()
        .read_line(&mut line)
        .map_err(|e| format!("read net-netem spec: {e}"))?;
    let spec: NetemRunSpec =
        serde_json::from_str(&line).map_err(|e| format!("parse net-netem spec: {e}"))?;

    let ns_path = format!("/proc/{}/ns/net", spec.target_pid);
    let file = File::open(&ns_path).map_err(|e| format!("open {ns_path}: {e}"))?;
    setns(&file, CloneFlags::CLONE_NEWNET).map_err(|e| format!("setns net: {e}"))?;

    apply_current_netns_netem(&spec).map_err(|e| e.to_string())
}

fn run_build_step() -> Result<(), String> {
    let raw = std::env::var("RUSCKER_BUILD_SPEC")
        .map_err(|_| "missing RUSCKER_BUILD_SPEC environment variable".to_string())?;
    let spec: BuildRunSpec =
        serde_json::from_str(&raw).map_err(|e| format!("parse build-run spec: {e}"))?;

    let flags = CloneFlags::CLONE_NEWUTS
        | CloneFlags::CLONE_NEWPID
        | CloneFlags::CLONE_NEWNS
        | CloneFlags::CLONE_NEWIPC
        | CloneFlags::CLONE_NEWNET;
    unshare(flags).map_err(|e| format!("unshare: {e}"))?;

    // SAFETY: `ruscker-init` is strictly single-threaded; fork enters new PID namespace.
    match unsafe { fork().map_err(|e| format!("fork: {e}"))? } {
        ForkResult::Parent { child } => match waitpid(child, None) {
            Ok(WaitStatus::Exited(_, code)) => std::process::exit(code),
            Ok(WaitStatus::Signaled(_, sig, _)) => std::process::exit(128 + sig as i32),
            Ok(_) => std::process::exit(1),
            Err(e) => Err(format!("waitpid: {e}")),
        },
        ForkResult::Child => {
            sethostname("ruscker-build").map_err(|e| format!("sethostname: {e}"))?;
            setup_rootfs(&spec.rootfs, &[]).map_err(|e| e.to_string())?;
            if !spec.workdir.is_empty() {
                std::fs::create_dir_all(&spec.workdir)
                    .map_err(|e| format!("mkdir workdir: {e}"))?;
                chdir(spec.workdir.as_str()).map_err(|e| format!("chdir workdir: {e}"))?;
            }
            let cmd = vec!["/bin/sh".to_string(), "-c".to_string(), spec.command];
            if let Err(err) = exec_command(&cmd, &spec.env) {
                eprintln!("build-run exec failed: {err}");
                std::process::exit(127);
            }
            unreachable!("exec should replace child process")
        }
    }
}
