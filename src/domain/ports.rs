//! Narrow port traits implemented by `src/sys/` adapters.
//!
//! Only traits required by the active phase are defined here (YAGNI).

use std::path::PathBuf;

use crate::domain::error::DomainResult;

/// Specification for spawning an isolated node process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnSpec {
    pub node_id: String,
    pub hostname: String,
    pub rootfs: PathBuf,
    pub command: Vec<String>,
    pub env: Vec<String>,
    pub workdir: PathBuf,
}

/// Output captured from a unary command execution inside a running node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutput {
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Port for OS-level node process isolation and execution.
pub trait RuntimeOps: Send + Sync {
    fn spawn_node(&self, spec: &SpawnSpec) -> DomainResult<i32>;
    fn exec_in_node(
        &self,
        pid: i32,
        command: &[String],
        env: &[String],
        workdir: &str,
    ) -> DomainResult<ExecOutput>;
    fn signal_node(&self, pid: i32, signal: i32) -> DomainResult<()>;
}
