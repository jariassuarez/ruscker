use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use nix::sys::signal::{kill, Signal};
use nix::unistd::Pid;
use serde::{Deserialize, Serialize};

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::ports::{ExecOutput, RuntimeOps, SpawnSpec};

/// Wire payload passed from `rusckerd` to `ruscker-init exec` over stdin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecSpec {
    pub target_pid: i32,
    pub command: Vec<String>,
    pub env: Vec<String>,
    pub workdir: String,
}

/// Linux runtime adapter that delegates all `unshare`/`fork`/`setns`/`pivot_root`
/// operations to the single-threaded `ruscker-init` helper subprocess.
pub struct LinuxRuntime {
    init_bin: PathBuf,
}

impl LinuxRuntime {
    pub fn new(init_bin: PathBuf) -> Self {
        Self { init_bin }
    }

    /// Locate `ruscker-init` via `RUSCKER_INIT_BIN` or sibling of the current executable.
    pub fn discover() -> DomainResult<Self> {
        if let Ok(path) = std::env::var("RUSCKER_INIT_BIN") {
            return Ok(Self::new(PathBuf::from(path)));
        }
        let exe = std::env::current_exe()
            .map_err(|e| DomainError::System(format!("failed to locate current_exe: {e}")))?;
        let dir = exe
            .parent()
            .ok_or_else(|| DomainError::System("current_exe has no parent dir".into()))?;
        Ok(Self::new(dir.join("ruscker-init")))
    }
}

impl RuntimeOps for LinuxRuntime {
    fn spawn_node(&self, spec: &SpawnSpec) -> DomainResult<i32> {
        if !spec.rootfs.is_dir() {
            return Err(DomainError::InvalidConfig(format!(
                "rootfs does not exist or is not a directory: {}",
                spec.rootfs.display()
            )));
        }

        let mut child = Command::new(&self.init_bin)
            .arg("spawn")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                DomainError::System(format!("failed to spawn {}: {e}", self.init_bin.display()))
            })?;

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| DomainError::System("missing init stdin pipe".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| DomainError::System("missing init stdout pipe".into()))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| DomainError::System("missing init stderr pipe".into()))?;

        let payload = serde_json::to_string(spec)
            .map_err(|e| DomainError::System(format!("serialize spawn spec: {e}")))?;
        writeln!(stdin, "{payload}")
            .map_err(|e| DomainError::System(format!("write spawn spec to init: {e}")))?;
        stdin
            .flush()
            .map_err(|e| DomainError::System(format!("flush spawn spec to init: {e}")))?;

        let mut reader = BufReader::new(stdout);
        let mut pid_line = String::new();
        let bytes_read = reader
            .read_line(&mut pid_line)
            .map_err(|e| DomainError::System(format!("read child pid from init: {e}")))?;

        if bytes_read == 0 {
            let mut err_msg = String::new();
            let _ = stderr.read_to_string(&mut err_msg);
            let _ = child.wait();
            if err_msg.contains("EPERM") || err_msg.contains("Permission") {
                return Err(DomainError::PermissionDenied(err_msg.trim().to_string()));
            }
            return Err(DomainError::System(format!(
                "ruscker-init failed before reporting pid: {}",
                err_msg.trim()
            )));
        }

        let pid: i32 = pid_line.trim().parse().map_err(|e| {
            DomainError::System(format!("invalid pid '{}' from init: {e}", pid_line.trim()))
        })?;

        // Signal init helper that host-side setup (cgroups/net in later phases) is ready.
        writeln!(stdin, "READY")
            .map_err(|e| DomainError::System(format!("write READY to init: {e}")))?;
        drop(stdin);

        let status = child
            .wait()
            .map_err(|e| DomainError::System(format!("wait for ruscker-init: {e}")))?;
        if !status.success() {
            let mut err_msg = String::new();
            let _ = stderr.read_to_string(&mut err_msg);
            return Err(DomainError::System(format!(
                "ruscker-init exited with {status}: {}",
                err_msg.trim()
            )));
        }

        Ok(pid)
    }

    fn exec_in_node(
        &self,
        pid: i32,
        command: &[String],
        env: &[String],
        workdir: &str,
    ) -> DomainResult<ExecOutput> {
        let exec_spec = ExecSpec {
            target_pid: pid,
            command: command.to_vec(),
            env: env.to_vec(),
            workdir: workdir.to_string(),
        };

        let mut child = Command::new(&self.init_bin)
            .arg("exec")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                DomainError::System(format!(
                    "failed to spawn {} exec: {e}",
                    self.init_bin.display()
                ))
            })?;

        if let Some(mut stdin) = child.stdin.take() {
            let payload = serde_json::to_string(&exec_spec)
                .map_err(|e| DomainError::System(format!("serialize exec spec: {e}")))?;
            writeln!(stdin, "{payload}")
                .map_err(|e| DomainError::System(format!("write exec spec: {e}")))?;
        }

        let output = child
            .wait_with_output()
            .map_err(|e| DomainError::System(format!("wait for exec helper: {e}")))?;

        let exit_code = output.status.code().unwrap_or(1);
        Ok(ExecOutput {
            exit_code,
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }

    fn signal_node(&self, pid: i32, signal: i32) -> DomainResult<()> {
        let sig = Signal::try_from(signal)
            .map_err(|e| DomainError::InvalidConfig(format!("invalid signal {signal}: {e}")))?;
        kill(Pid::from_raw(pid), sig).map_err(|e| match e {
            nix::Error::ESRCH => DomainError::NotFound(format!("process {pid} not found")),
            nix::Error::EPERM => DomainError::PermissionDenied(format!("cannot signal {pid}: {e}")),
            other => DomainError::System(format!("kill({pid}, {sig}): {other}")),
        })
    }

    fn is_process_alive(&self, pid: i32) -> bool {
        if kill(Pid::from_raw(pid), None).is_err() {
            return false;
        }
        // Treat zombie processes as no longer alive.
        if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) {
            if let Some(after_comm) = stat.rsplit_once(')') {
                if after_comm.1.trim_start().starts_with('Z') {
                    return false;
                }
            }
        }
        true
    }
}
