//! Narrow port traits implemented by `src/sys/` adapters.
//!
//! Only traits required by the active phase are defined here (YAGNI).

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::domain::cgroup::{CgroupStats, ResourceLimits};
use crate::domain::error::DomainResult;
use crate::domain::ipam::PortMapping;
use crate::domain::netem::NetemSpec;
use crate::domain::security::SecurityOptions;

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
    #[serde(default)]
    pub limits: ResourceLimits,
    #[serde(default)]
    pub security: SecurityOptions,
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
    #[serde(default)]
    pub log_dir: Option<PathBuf>,
    #[serde(default)]
    pub security: SecurityOptions,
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
    fn import_directory(&self, _dir: &Path) -> DomainResult<String> {
        Err(crate::domain::error::DomainError::System(
            "directory layer import not supported".into(),
        ))
    }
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

/// Persisted bridge network metadata and IPAM leases (`networks/<name>.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkRecord {
    pub name: String,
    pub bridge_name: String,
    pub subnet: String,
    pub gateway: Ipv4Addr,
    pub prefix: u8,
    #[serde(default)]
    pub nat_enabled: bool,
    /// Map of `node_id -> allocated IPv4 address`.
    pub leases: BTreeMap<String, Ipv4Addr>,
}

/// Kind of virtual link between namespaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LinkKind {
    P2pVeth,
    Bridge,
}

/// Persisted link record (`links/<link_id>.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkRecord {
    pub link_id: String,
    pub kind: LinkKind,
    pub node_a: String,
    pub if_a: String,
    pub ip_a: Option<String>,
    pub node_b: Option<String>,
    pub if_b: Option<String>,
    pub ip_b: Option<String>,
    pub network_name: Option<String>,
    pub host_veth: Option<String>,
    pub mtu: Option<u32>,
    #[serde(default)]
    pub ports: Vec<String>,
    #[serde(default)]
    pub impairment_a: Option<NetemSpec>,
    #[serde(default)]
    pub impairment_b: Option<NetemSpec>,
}

/// Parameters for creating a direct container-to-container point-to-point `veth` link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct P2pVethSpec {
    pub link_id: String,
    pub pid_a: i32,
    pub if_a: String,
    pub ip_a: Option<(Ipv4Addr, u8)>,
    pub pid_b: i32,
    pub if_b: String,
    pub ip_b: Option<(Ipv4Addr, u8)>,
    pub mtu: Option<u32>,
}

/// Parameters for attaching a running node to a Linux bridge network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeAttachSpec {
    pub bridge_name: String,
    pub host_veth: String,
    pub node_pid: i32,
    pub if_name: String,
    pub ip: Ipv4Addr,
    pub prefix: u8,
    pub gateway: Ipv4Addr,
}

/// Port for Linux kernel networking (bridges, P2P `veth` pairs, IP/routes).
pub trait NetOps: Send + Sync {
    fn create_bridge(&self, bridge_name: &str, gateway: Ipv4Addr, prefix: u8) -> DomainResult<()>;
    fn delete_bridge(&self, bridge_name: &str) -> DomainResult<()>;
    fn create_p2p_veth(&self, spec: &P2pVethSpec) -> DomainResult<()>;
    fn attach_to_bridge(&self, spec: &BridgeAttachSpec) -> DomainResult<()>;
    fn delete_netns_link(&self, pid: i32, if_name: &str) -> DomainResult<()>;
    fn delete_host_link(&self, if_name: &str) -> DomainResult<()>;
    fn enable_nat(&self, _bridge_name: &str, _subnet: &str) -> DomainResult<()> {
        Ok(())
    }
    fn disable_nat(&self, _bridge_name: &str) -> DomainResult<()> {
        Ok(())
    }
    fn add_port_forward(
        &self,
        _link_id: &str,
        _container_ip: Ipv4Addr,
        _mapping: PortMapping,
    ) -> DomainResult<()> {
        Ok(())
    }
    fn remove_port_forwards(&self, _link_id: &str) -> DomainResult<()> {
        Ok(())
    }
    fn apply_netem(&self, _pid: i32, _if_name: &str, _spec: &NetemSpec) -> DomainResult<()> {
        Ok(())
    }
}

/// Port for persisting bridge network metadata & IPAM leases.
pub trait NetworkStore: Send + Sync {
    fn insert(&self, network: NetworkRecord) -> DomainResult<()>;
    fn get(&self, name: &str) -> DomainResult<NetworkRecord>;
    fn update(&self, network: NetworkRecord) -> DomainResult<()>;
    fn remove(&self, name: &str) -> DomainResult<()>;
    fn list(&self) -> DomainResult<Vec<NetworkRecord>>;
}

/// Port for persisting active link records.
pub trait LinkStore: Send + Sync {
    fn insert(&self, link: LinkRecord) -> DomainResult<()>;
    fn get(&self, link_id: &str) -> DomainResult<LinkRecord>;
    fn update(&self, link: LinkRecord) -> DomainResult<()>;
    fn remove(&self, link_id: &str) -> DomainResult<()>;
    fn list(&self) -> DomainResult<Vec<LinkRecord>>;
}

/// Port for `cgroups v2` resource limits and telemetry per node.
pub trait CgroupOps: Send + Sync {
    fn apply_limits(&self, node_id: &str, pid: i32, limits: &ResourceLimits) -> DomainResult<()>;
    fn remove_cgroup(&self, node_id: &str) -> DomainResult<()>;
    fn read_stats(&self, _node_id: &str) -> DomainResult<CgroupStats> {
        Ok(CgroupStats::default())
    }
}

/// Port for executing `Rusckerfile` build steps (`COPY`, `RUN`) and committing immutable layers.
pub trait BuildOps: Send + Sync {
    fn copy_layer(
        &self,
        context_dir: &Path,
        src: &str,
        dst: &str,
        workdir: &str,
    ) -> DomainResult<String>;
    fn run_build_step(
        &self,
        lower_dirs: &[PathBuf],
        command: &str,
        env: &[String],
        workdir: &str,
    ) -> DomainResult<(String, Vec<u8>)>;
}

/// Port for pulling OCI images from remote container registries.
pub trait RegistryOps: Send + Sync {
    fn pull_image(
        &self,
        reference: &str,
        image_store: &dyn ImageStore,
    ) -> DomainResult<ImageManifest>;
}
