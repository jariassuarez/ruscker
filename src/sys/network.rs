use std::io::Write;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::ipam::PortMapping;
use crate::domain::netem::{build_tc_netem_args, NetemSpec};
use crate::domain::ports::{BridgeAttachSpec, NetOps, P2pVethSpec};
use crate::sys::nftables;

/// Wire payload passed from `rusckerd` to `ruscker-init net-netem` over stdin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetemRunSpec {
    pub target_pid: i32,
    pub ifname: String,
    pub spec: NetemSpec,
}

/// Apply `tc netem` inside the *current* network namespace (called by `ruscker-init`).
pub fn apply_current_netns_netem(run_spec: &NetemRunSpec) -> DomainResult<()> {
    let args = build_tc_netem_args(&run_spec.ifname, &run_spec.spec);
    let out = Command::new("tc")
        .args(&args)
        .output()
        .map_err(|e| DomainError::System(format!("spawn tc: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        // Deleting a non-existent root qdisc when clearing impairment is idempotent.
        if run_spec.spec.is_clear()
            && (stderr.contains("No such file") || stderr.contains("Cannot delete qdisc"))
        {
            return Ok(());
        }
        return Err(DomainError::System(format!("tc failed: {stderr}")));
    }
    Ok(())
}

/// Wire payload passed from `rusckerd` to `ruscker-init net-config` over stdin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetConfigSpec {
    pub target_pid: i32,
    pub old_ifname: String,
    pub new_ifname: String,
    pub ip: Option<(Ipv4Addr, u8)>,
    pub gateway: Option<Ipv4Addr>,
    pub mtu: Option<u32>,
}

/// Wire payload passed from `rusckerd` to `ruscker-init net-del` over stdin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetDelSpec {
    pub target_pid: i32,
    pub ifname: String,
}

/// Concrete Linux Netlink (`rtnetlink`) networking adapter.
///
/// Host-namespace operations (bridge create/delete, veth create, bridge attach,
/// move peer to target PID netns) execute directly over `rtnetlink`.
/// Target-namespace operations (`lo` up, rename, IP/route/MTU, delete in netns)
/// delegate to the single-threaded `ruscker-init` helper so `rusckerd` never
/// calls `setns()` inside its multi-threaded `tokio` runtime.
pub struct LinuxNetOps {
    init_bin: PathBuf,
}

impl LinuxNetOps {
    pub fn new(init_bin: PathBuf) -> Self {
        Self { init_bin }
    }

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

    fn run_init_net<T: Serialize>(&self, subcmd: &str, payload: &T) -> DomainResult<()> {
        let mut child = Command::new(&self.init_bin)
            .arg(subcmd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                DomainError::System(format!(
                    "failed to spawn {} {subcmd}: {e}",
                    self.init_bin.display()
                ))
            })?;

        if let Some(mut stdin) = child.stdin.take() {
            let json = serde_json::to_string(payload)
                .map_err(|e| DomainError::System(format!("serialize {subcmd} spec: {e}")))?;
            writeln!(stdin, "{json}")
                .map_err(|e| DomainError::System(format!("write {subcmd} spec: {e}")))?;
        }

        let output = child
            .wait_with_output()
            .map_err(|e| DomainError::System(format!("wait {subcmd}: {e}")))?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
            if err.contains("EPERM") || err.contains("Permission") {
                return Err(DomainError::PermissionDenied(err));
            }
            return Err(DomainError::System(format!("ruscker-init {subcmd}: {err}")));
        }
        Ok(())
    }
}

fn run_rtnetlink<F, Fut, T>(f: F) -> DomainResult<T>
where
    F: FnOnce(rtnetlink::Handle) -> Fut,
    Fut: std::future::Future<Output = DomainResult<T>>,
{
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()
        .map_err(|e| DomainError::System(format!("create netlink runtime: {e}")))?;
    rt.block_on(async move {
        let (connection, handle, _) = rtnetlink::new_connection()
            .map_err(|e| DomainError::System(format!("open rtnetlink socket: {e}")))?;
        tokio::spawn(connection);
        f(handle).await
    })
}

async fn find_link_index(handle: &rtnetlink::Handle, name: &str) -> DomainResult<Option<u32>> {
    let mut links = handle.link().get().match_name(name.to_string()).execute();
    match links.try_next().await {
        Ok(Some(msg)) => Ok(Some(msg.header.index)),
        Ok(None) => Ok(None),
        Err(rtnetlink::Error::NetlinkError(e)) if e.raw_code() == -19 => Ok(None), // ENODEV
        Err(e) => Err(DomainError::System(format!("query link '{name}': {e}"))),
    }
}

/// Configure an interface inside the *current* network namespace (called by `ruscker-init`).
pub fn configure_current_netns(spec: &NetConfigSpec) -> DomainResult<()> {
    run_rtnetlink(|handle| async move {
        // Ensure loopback `lo` is UP.
        if let Some(lo_idx) = find_link_index(&handle, "lo").await? {
            let _ = handle.link().set(lo_idx).up().execute().await;
        }

        let idx = find_link_index(&handle, &spec.old_ifname)
            .await?
            .ok_or_else(|| {
                DomainError::NotFound(format!(
                    "interface '{}' not found in target netns",
                    spec.old_ifname
                ))
            })?;

        if spec.old_ifname != spec.new_ifname {
            handle
                .link()
                .set(idx)
                .name(spec.new_ifname.clone())
                .execute()
                .await
                .map_err(|e| {
                    DomainError::System(format!(
                        "rename '{}' -> '{}': {e}",
                        spec.old_ifname, spec.new_ifname
                    ))
                })?;
        }

        if let Some(mtu) = spec.mtu {
            handle
                .link()
                .set(idx)
                .mtu(mtu)
                .execute()
                .await
                .map_err(|e| DomainError::System(format!("set mtu {mtu}: {e}")))?;
        }

        if let Some((ip, prefix)) = spec.ip {
            handle
                .address()
                .add(idx, IpAddr::V4(ip), prefix)
                .execute()
                .await
                .map_err(|e| DomainError::System(format!("add ip {ip}/{prefix}: {e}")))?;
        }

        handle
            .link()
            .set(idx)
            .up()
            .execute()
            .await
            .map_err(|e| DomainError::System(format!("set '{}' up: {e}", spec.new_ifname)))?;

        if let Some(gw) = spec.gateway {
            let _ = handle
                .route()
                .add()
                .v4()
                .gateway(gw)
                .output_interface(idx)
                .execute()
                .await;
        }

        Ok(())
    })
}

/// Delete an interface inside the *current* network namespace (called by `ruscker-init`).
pub fn delete_current_netns_link(ifname: &str) -> DomainResult<()> {
    let name = ifname.to_string();
    run_rtnetlink(|handle| async move {
        if let Some(idx) = find_link_index(&handle, &name).await? {
            handle
                .link()
                .del(idx)
                .execute()
                .await
                .map_err(|e| DomainError::System(format!("delete link '{name}': {e}")))?;
        }
        Ok(())
    })
}

impl NetOps for LinuxNetOps {
    fn create_bridge(&self, bridge_name: &str, gateway: Ipv4Addr, prefix: u8) -> DomainResult<()> {
        let name = bridge_name.to_string();
        run_rtnetlink(|handle| async move {
            handle
                .link()
                .add()
                .bridge(name.clone())
                .execute()
                .await
                .map_err(|e| DomainError::System(format!("create bridge '{name}': {e}")))?;

            let idx = find_link_index(&handle, &name).await?.ok_or_else(|| {
                DomainError::System(format!("bridge '{name}' missing after creation"))
            })?;

            handle
                .address()
                .add(idx, IpAddr::V4(gateway), prefix)
                .execute()
                .await
                .map_err(|e| {
                    DomainError::System(format!("assign {gateway}/{prefix} to '{name}': {e}"))
                })?;

            handle
                .link()
                .set(idx)
                .up()
                .execute()
                .await
                .map_err(|e| DomainError::System(format!("bring bridge '{name}' up: {e}")))?;

            Ok(())
        })
    }

    fn delete_bridge(&self, bridge_name: &str) -> DomainResult<()> {
        self.delete_host_link(bridge_name)
    }

    fn create_p2p_veth(&self, spec: &P2pVethSpec) -> DomainResult<()> {
        let short: String = spec.link_id.chars().take(8).collect();
        let tmp_a = format!("rp{short}a");
        let tmp_b = format!("rp{short}b");

        let (ta, tb) = (tmp_a.clone(), tmp_b.clone());
        let (pid_a, pid_b) = (spec.pid_a as u32, spec.pid_b as u32);
        run_rtnetlink(|handle| async move {
            handle
                .link()
                .add()
                .veth(ta.clone(), tb.clone())
                .execute()
                .await
                .map_err(|e| DomainError::System(format!("create p2p veth: {e}")))?;

            let idx_a = find_link_index(&handle, &ta)
                .await?
                .ok_or_else(|| DomainError::System(format!("veth '{ta}' missing")))?;
            let idx_b = find_link_index(&handle, &tb)
                .await?
                .ok_or_else(|| DomainError::System(format!("veth '{tb}' missing")))?;

            if let Err(e) = handle.link().set(idx_a).setns_by_pid(pid_a).execute().await {
                let _ = handle.link().del(idx_a).execute().await;
                return Err(DomainError::System(format!(
                    "move veth '{ta}' to pid {pid_a}: {e}"
                )));
            }

            if let Err(e) = handle.link().set(idx_b).setns_by_pid(pid_b).execute().await {
                let _ = handle.link().del(idx_b).execute().await;
                return Err(DomainError::System(format!(
                    "move veth '{tb}' to pid {pid_b}: {e}"
                )));
            }

            Ok(())
        })?;

        self.run_init_net(
            "net-config",
            &NetConfigSpec {
                target_pid: spec.pid_a,
                old_ifname: tmp_a,
                new_ifname: spec.if_a.clone(),
                ip: spec.ip_a,
                gateway: None,
                mtu: spec.mtu,
            },
        )?;

        if let Err(err) = self.run_init_net(
            "net-config",
            &NetConfigSpec {
                target_pid: spec.pid_b,
                old_ifname: tmp_b,
                new_ifname: spec.if_b.clone(),
                ip: spec.ip_b,
                gateway: None,
                mtu: spec.mtu,
            },
        ) {
            let _ = self.delete_netns_link(spec.pid_a, &spec.if_a);
            return Err(err);
        }

        Ok(())
    }

    fn attach_to_bridge(&self, spec: &BridgeAttachSpec) -> DomainResult<()> {
        let tmp_peer = format!("{}p", &spec.host_veth[..spec.host_veth.len().min(14)]);
        let host_veth = spec.host_veth.clone();
        let bridge_name = spec.bridge_name.clone();
        let peer_clone = tmp_peer.clone();
        let node_pid = spec.node_pid as u32;

        run_rtnetlink(|handle| async move {
            let br_idx = find_link_index(&handle, &bridge_name)
                .await?
                .ok_or_else(|| {
                    DomainError::NotFound(format!("bridge '{bridge_name}' not found"))
                })?;

            handle
                .link()
                .add()
                .veth(host_veth.clone(), peer_clone.clone())
                .execute()
                .await
                .map_err(|e| DomainError::System(format!("create bridge veth: {e}")))?;

            let host_idx = find_link_index(&handle, &host_veth)
                .await?
                .ok_or_else(|| DomainError::System(format!("veth '{host_veth}' missing")))?;
            let peer_idx = find_link_index(&handle, &peer_clone)
                .await?
                .ok_or_else(|| DomainError::System(format!("veth '{peer_clone}' missing")))?;

            if let Err(e) = handle
                .link()
                .set(host_idx)
                .controller(br_idx)
                .up()
                .execute()
                .await
            {
                let _ = handle.link().del(host_idx).execute().await;
                return Err(DomainError::System(format!(
                    "attach '{host_veth}' to '{bridge_name}': {e}"
                )));
            }

            if let Err(e) = handle
                .link()
                .set(peer_idx)
                .setns_by_pid(node_pid)
                .execute()
                .await
            {
                let _ = handle.link().del(host_idx).execute().await;
                return Err(DomainError::System(format!(
                    "move peer veth to pid {node_pid}: {e}"
                )));
            }

            Ok(())
        })?;

        if let Err(err) = self.run_init_net(
            "net-config",
            &NetConfigSpec {
                target_pid: spec.node_pid,
                old_ifname: tmp_peer,
                new_ifname: spec.if_name.clone(),
                ip: Some((spec.ip, spec.prefix)),
                gateway: Some(spec.gateway),
                mtu: None,
            },
        ) {
            let _ = self.delete_host_link(&spec.host_veth);
            return Err(err);
        }

        Ok(())
    }

    fn delete_netns_link(&self, pid: i32, if_name: &str) -> DomainResult<()> {
        self.run_init_net(
            "net-del",
            &NetDelSpec {
                target_pid: pid,
                ifname: if_name.to_string(),
            },
        )
    }

    fn delete_host_link(&self, if_name: &str) -> DomainResult<()> {
        let name = if_name.to_string();
        run_rtnetlink(|handle| async move {
            if let Some(idx) = find_link_index(&handle, &name).await? {
                handle
                    .link()
                    .del(idx)
                    .execute()
                    .await
                    .map_err(|e| DomainError::System(format!("delete host link '{name}': {e}")))?;
            }
            Ok(())
        })
    }

    fn enable_nat(&self, bridge_name: &str, subnet: &str) -> DomainResult<()> {
        nftables::enable_bridge_nat(bridge_name, subnet)
    }

    fn disable_nat(&self, bridge_name: &str) -> DomainResult<()> {
        nftables::delete_rules_by_comment("postrouting", &format!("nat:{bridge_name}"))
    }

    fn add_port_forward(
        &self,
        link_id: &str,
        container_ip: Ipv4Addr,
        mapping: PortMapping,
    ) -> DomainResult<()> {
        nftables::add_port_forward(link_id, container_ip, mapping)
    }

    fn remove_port_forwards(&self, link_id: &str) -> DomainResult<()> {
        let tag = format!("link:{link_id}");
        let _ = nftables::delete_rules_by_comment("prerouting", &tag);
        nftables::delete_rules_by_comment("output", &tag)
    }

    fn apply_netem(&self, pid: i32, if_name: &str, spec: &NetemSpec) -> DomainResult<()> {
        self.run_init_net(
            "net-netem",
            &NetemRunSpec {
                target_pid: pid,
                ifname: if_name.to_string(),
                spec: spec.clone(),
            },
        )
    }
}
