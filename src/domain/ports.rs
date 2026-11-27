//! Narrow port traits implemented by `src/sys/` adapters.
//!
//! Only traits required by the active phase are defined here (YAGNI).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::domain::error::DomainResult;

/// Default container configuration embedded in an image manifest (Spec 0003).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageConfig {
    pub cmd: Vec<String>,
    pub env: Vec<String>,
    pub workdir: String,
}

impl Default for ImageConfig {
    fn default() -> Self {
        Self {
            cmd: vec!["/bin/sh".into()],
            env: vec!["PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into()],
            workdir: "/".into(),
        }
    }
}

/// Image manifest persisted under `<root>/images/manifests/<name>_<tag>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageManifest {
    pub schema_version: u32,
    pub name: String,
    pub tag: String,
    pub created_at: String,
    /// Ordered bottom-to-top (`index 0` is base layer).
    pub layers: Vec<String>,
    pub config: ImageConfig,
}

/// Bind mount specification (`host_source:container_target[:ro]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindMountSpec {
    pub source: PathBuf,
    pub target: PathBuf,
    pub read_only: bool,
}

/// Lifecycle state of a node (Spec 0006).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeStatus {
    Created,
    Running,
    Stopped,
    Failed,
}

/// Persisted node metadata and runtime state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRecord {
    pub node_id: String,
    pub name: String,
    pub hostname: String,
    pub rootfs: PathBuf,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub overlay_mounted: bool,
    pub command: Vec<String>,
    pub env: Vec<String>,
    pub workdir: PathBuf,
    pub mounts: Vec<BindMountSpec>,
    pub status: NodeStatus,
    pub pid: Option<i32>,
    pub exit_code: Option<i32>,
}

/// Specification for spawning an isolated node process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnSpec {
    pub node_id: String,
    pub hostname: String,
    pub rootfs: PathBuf,
    pub command: Vec<String>,
    pub env: Vec<String>,
    pub workdir: PathBuf,
    pub mounts: Vec<BindMountSpec>,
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
    fn is_process_alive(&self, pid: i32) -> bool;
}

/// Port for persisting and querying node records.
pub trait NodeStore: Send + Sync {
    fn insert(&self, node: NodeRecord) -> DomainResult<()>;
    fn get(&self, id_or_name: &str) -> DomainResult<NodeRecord>;
    fn update(&self, node: NodeRecord) -> DomainResult<()>;
    fn remove(&self, node_id: &str) -> DomainResult<()>;
    fn list(&self) -> DomainResult<Vec<NodeRecord>>;
}

/// Port for deterministic / pluggable node ID generation.
pub trait IdGenerator: Send + Sync {
    fn next_id(&self) -> String;
}

/// Port for content-addressed image layer & manifest storage.
pub trait ImageStore: Send + Sync {
    fn import_tarball(&self, tarball: &Path) -> DomainResult<String>;
    fn save_manifest(&self, manifest: ImageManifest) -> DomainResult<()>;
    fn get_manifest(&self, name: &str, tag: &str) -> DomainResult<ImageManifest>;
    fn list_manifests(&self) -> DomainResult<Vec<ImageManifest>>;
    fn delete_manifest(&self, name: &str, tag: &str) -> DomainResult<ImageManifest>;
    fn delete_layer(&self, digest: &str) -> DomainResult<()>;
    fn layer_path(&self, digest: &str) -> PathBuf;
}

/// Port for per-node `overlayfs` mount/unmount lifecycle.
pub trait OverlayOps: Send + Sync {
    /// Mount `overlayfs` with `lower_dirs` (ordered bottom-to-top) and return the `merged` path.
    fn mount_overlay(&self, node_id: &str, lower_dirs: &[PathBuf]) -> DomainResult<PathBuf>;
    fn unmount_overlay(&self, node_id: &str) -> DomainResult<()>;
}
