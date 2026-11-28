use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::ipam::{parse_port_mapping, render_etc_hosts, Ipv4Cidr, PortMapping};
use crate::domain::netem::NetemSpec;
use crate::domain::ports::{
    BridgeAttachSpec, IdGenerator, LinkKind, LinkRecord, LinkStore, NetOps, NetworkStore,
    NodeStatus, NodeStore, P2pVethSpec,
};

const MAX_IFNAME_LEN: usize = 15;

/// Input specification for creating a direct container-to-container `veth` link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateP2pLinkSpec {
    pub node_a: String,
    pub if_a: String,
    pub ip_a: Option<String>,
    pub node_b: String,
    pub if_b: String,
    pub ip_b: Option<String>,
    pub mtu: Option<u32>,
}

/// Per-direction `tc netem` impairment specification for updating a link.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinkImpairmentUpdate {
    pub end_a: NetemSpec,
    pub end_b: NetemSpec,
}

impl LinkImpairmentUpdate {
    /// Resolve per-end overrides with an optional shared fallback (defaulting to clear).
    pub fn resolve(
        shared: Option<NetemSpec>,
        end_a: Option<NetemSpec>,
        end_b: Option<NetemSpec>,
    ) -> Self {
        let fallback = shared.unwrap_or_default();
        Self {
            end_a: end_a.unwrap_or_else(|| fallback.clone()),
            end_b: end_b.unwrap_or(fallback),
        }
    }

    pub fn validate(&self) -> DomainResult<()> {
        self.end_a.validate()?;
        self.end_b.validate()?;
        Ok(())
    }
}

/// Single link update item within a batch link-update request.
#[derive(Debug, Clone, PartialEq)]
pub struct BatchLinkUpdateItem {
    pub link_id: String,
    pub update: LinkImpairmentUpdate,
}

/// Per-item outcome returned by `LinkManager::batch_update_links`.
#[derive(Debug)]
pub struct BatchLinkUpdateOutcome {
    pub link_id: String,
    pub result: DomainResult<LinkRecord>,
}

/// Domain service for managing bridge attachments and direct point-to-point `veth` links.
pub struct LinkManager<LS, NS, NetS, Net, I> {
    links: Arc<LS>,
    nodes: Arc<NS>,
    networks: Arc<NetS>,
    net: Arc<Net>,
    id_gen: Arc<I>,
    update_lock: Mutex<()>,
}

impl<LS, NS, NetS, Net, I> LinkManager<LS, NS, NetS, Net, I>
where
    LS: LinkStore,
    NS: NodeStore,
    NetS: NetworkStore,
    Net: NetOps,
    I: IdGenerator,
{
    pub fn new(
        links: Arc<LS>,
        nodes: Arc<NS>,
        networks: Arc<NetS>,
        net: Arc<Net>,
        id_gen: Arc<I>,
    ) -> Self {
        Self {
            links,
            nodes,
            networks,
            net,
            id_gen,
            update_lock: Mutex::new(()),
        }
    }

    pub fn create_p2p_link(&self, spec: CreateP2pLinkSpec) -> DomainResult<LinkRecord> {
        validate_ifname(&spec.if_a)?;
        validate_ifname(&spec.if_b)?;

        let node_a = self.nodes.get(&spec.node_a)?;
        let node_b = self.nodes.get(&spec.node_b)?;

        if node_a.node_id == node_b.node_id {
            return Err(DomainError::InvalidConfig(
                "cannot create point-to-point link from a node to itself".into(),
            ));
        }

        let pid_a = require_running_pid(&node_a)?;
        let pid_b = require_running_pid(&node_b)?;

        let ip_a_parsed = parse_optional_if_cidr(spec.ip_a.as_deref())?;
        let ip_b_parsed = parse_optional_if_cidr(spec.ip_b.as_deref())?;

        self.ensure_interface_unused(&node_a.node_id, &spec.if_a)?;
        self.ensure_interface_unused(&node_b.node_id, &spec.if_b)?;

        let link_id = self.id_gen.next_id();
        let veth_spec = P2pVethSpec {
            link_id: link_id.clone(),
            pid_a,
            if_a: spec.if_a.clone(),
            ip_a: ip_a_parsed.map(|c| (c.addr, c.prefix)),
            pid_b,
            if_b: spec.if_b.clone(),
            ip_b: ip_b_parsed.map(|c| (c.addr, c.prefix)),
            mtu: spec.mtu,
        };

        self.net.create_p2p_veth(&veth_spec)?;

        let record = LinkRecord {
            link_id: link_id.clone(),
            kind: LinkKind::P2pVeth,
            node_a: node_a.node_id.clone(),
            if_a: spec.if_a.clone(),
            ip_a: ip_a_parsed.map(|c| format!("{}/{}", c.addr, c.prefix)),
            node_b: Some(node_b.node_id),
            if_b: Some(spec.if_b),
            ip_b: ip_b_parsed.map(|c| format!("{}/{}", c.addr, c.prefix)),
            network_name: None,
            host_veth: None,
            mtu: spec.mtu,
            ports: Vec::new(),
            impairment_a: None,
            impairment_b: None,
        };

        if let Err(err) = self.links.insert(record.clone()) {
            let _ = self.net.delete_netns_link(pid_a, &spec.if_a);
            return Err(err);
        }

        Ok(record)
    }

    pub fn attach_bridge(
        &self,
        node_id_or_name: &str,
        network_name: &str,
        if_name: Option<&str>,
        ports: &[String],
    ) -> DomainResult<LinkRecord> {
        let target_if = if_name.filter(|s| !s.is_empty()).unwrap_or("eth0");
        validate_ifname(target_if)?;

        let parsed_ports: Vec<PortMapping> = ports
            .iter()
            .map(|p| parse_port_mapping(p))
            .collect::<DomainResult<Vec<_>>>()?;

        let node = self.nodes.get(node_id_or_name)?;
        let pid = require_running_pid(&node)?;
        self.ensure_interface_unused(&node.node_id, target_if)?;

        let mut network = self.networks.get(network_name)?;
        if network.leases.contains_key(&node.node_id) {
            return Err(DomainError::AlreadyExists(format!(
                "node '{}' is already attached to network '{}'",
                node.name, network_name
            )));
        }

        let cidr = Ipv4Cidr::parse_network(&network.subnet)?;
        let used: BTreeSet<_> = network.leases.values().copied().collect();
        let ip = cidr.allocate_next(&used)?;

        let link_id = self.id_gen.next_id();
        let short: String = link_id.chars().take(8).collect();
        let host_veth = format!("veth{short}");

        let attach_spec = BridgeAttachSpec {
            bridge_name: network.bridge_name.clone(),
            host_veth: host_veth.clone(),
            node_pid: pid,
            if_name: target_if.to_string(),
            ip,
            prefix: network.prefix,
            gateway: network.gateway,
        };

        self.net.attach_to_bridge(&attach_spec)?;

        for mapping in &parsed_ports {
            if let Err(err) = self.net.add_port_forward(&link_id, ip, *mapping) {
                let _ = self.net.remove_port_forwards(&link_id);
                let _ = self.net.delete_host_link(&host_veth);
                return Err(err);
            }
        }

        network.leases.insert(node.node_id.clone(), ip);
        if let Err(err) = self.networks.update(network.clone()) {
            let _ = self.net.remove_port_forwards(&link_id);
            let _ = self.net.delete_host_link(&host_veth);
            return Err(err);
        }

        // Best-effort update of /etc/hosts inside attached nodes on this bridge.
        self.sync_bridge_etc_hosts(&network);

        let record = LinkRecord {
            link_id: link_id.clone(),
            kind: LinkKind::Bridge,
            node_a: node.node_id.clone(),
            if_a: target_if.to_string(),
            ip_a: Some(format!("{ip}/{}", network.prefix)),
            node_b: None,
            if_b: None,
            ip_b: None,
            network_name: Some(network.name.clone()),
            host_veth: Some(host_veth.clone()),
            mtu: None,
            ports: ports.to_vec(),
            impairment_a: None,
            impairment_b: None,
        };

        if let Err(err) = self.links.insert(record.clone()) {
            let _ = self.net.remove_port_forwards(&link_id);
            let _ = self.net.delete_host_link(&host_veth);
            network.leases.remove(&node.node_id);
            let _ = self.networks.update(network);
            return Err(err);
        }

        Ok(record)
    }

    fn sync_bridge_etc_hosts(&self, network: &crate::domain::ports::NetworkRecord) {
        let mut entries = Vec::new();
        for (nid, ip) in &network.leases {
            if let Ok(n) = self.nodes.get(nid) {
                entries.push((n.name.clone(), *ip));
                if n.hostname != n.name {
                    entries.push((n.hostname.clone(), *ip));
                }
            }
        }
        let hosts_txt = render_etc_hosts(&entries);
        let resolv_txt = format!("nameserver {}\nsearch {}\n", network.gateway, network.name);
        for nid in network.leases.keys() {
            if let Ok(n) = self.nodes.get(nid) {
                let etc_dir = n.rootfs.join("etc");
                if etc_dir.is_dir() {
                    let _ = std::fs::write(etc_dir.join("hosts"), &hosts_txt);
                    let _ = std::fs::write(etc_dir.join("resolv.conf"), &resolv_txt);
                }
            }
        }
    }

    pub fn delete_link(&self, link_id: &str) -> DomainResult<String> {
        let link = self.links.get(link_id)?;

        match link.kind {
            LinkKind::P2pVeth => {
                if let Ok(node_a) = self.nodes.get(&link.node_a) {
                    if let Some(pid) = node_a.pid {
                        let _ = self.net.delete_netns_link(pid, &link.if_a);
                    }
                }
            }
            LinkKind::Bridge => {
                if !link.ports.is_empty() {
                    let _ = self.net.remove_port_forwards(link_id);
                }
                if let Some(ref hv) = link.host_veth {
                    let _ = self.net.delete_host_link(hv);
                }
                if let Some(ref net_name) = link.network_name {
                    if let Ok(mut net) = self.networks.get(net_name) {
                        net.leases.remove(&link.node_a);
                        let _ = self.networks.update(net.clone());
                        self.sync_bridge_etc_hosts(&net);
                    }
                }
            }
        }

        self.links.remove(link_id)?;
        Ok(link_id.to_string())
    }

    pub fn update_link(
        &self,
        link_id: &str,
        update: &LinkImpairmentUpdate,
    ) -> DomainResult<LinkRecord> {
        let _guard = self
            .update_lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;
        self.update_link_inner(link_id, update)
    }

    pub fn batch_update_links(
        &self,
        updates: &[BatchLinkUpdateItem],
    ) -> DomainResult<Vec<BatchLinkUpdateOutcome>> {
        if updates.is_empty() {
            return Err(DomainError::InvalidConfig(
                "batch_update_links requires at least one update".into(),
            ));
        }

        let _guard = self
            .update_lock
            .lock()
            .map_err(|e| DomainError::System(e.to_string()))?;

        let mut results = Vec::with_capacity(updates.len());
        for item in updates {
            let result = self.update_link_inner(&item.link_id, &item.update);
            results.push(BatchLinkUpdateOutcome {
                link_id: item.link_id.clone(),
                result,
            });
        }
        Ok(results)
    }

    fn update_link_inner(
        &self,
        link_id: &str,
        update: &LinkImpairmentUpdate,
    ) -> DomainResult<LinkRecord> {
        update.validate()?;
        let mut link = self.links.get(link_id)?;

        let node_a = self.nodes.get(&link.node_a)?;
        let pid_a = require_running_pid(&node_a)?;

        let end_b_target = if link.kind == LinkKind::P2pVeth {
            if let (Some(ref nb_id), Some(ref if_b)) = (&link.node_b, &link.if_b) {
                let node_b = self.nodes.get(nb_id)?;
                let pid_b = require_running_pid(&node_b)?;
                Some((pid_b, if_b.clone()))
            } else {
                None
            }
        } else {
            None
        };

        self.net.apply_netem(pid_a, &link.if_a, &update.end_a)?;
        if let Some((pid_b, ref if_b)) = end_b_target {
            self.net.apply_netem(pid_b, if_b, &update.end_b)?;
        }

        link.impairment_a = (!update.end_a.is_clear()).then(|| update.end_a.clone());
        link.impairment_b = if end_b_target.is_some() {
            (!update.end_b.is_clear()).then(|| update.end_b.clone())
        } else {
            None
        };
        self.links.update(link.clone())?;

        Ok(link)
    }

    pub fn list_links(&self, node_filter: Option<&str>) -> DomainResult<Vec<LinkRecord>> {
        let all = self.links.list()?;
        let Some(filter) = node_filter.filter(|s| !s.is_empty()) else {
            return Ok(all);
        };

        let resolved_id = self
            .nodes
            .get(filter)
            .map(|n| n.node_id)
            .unwrap_or_else(|_| filter.to_string());

        Ok(all
            .into_iter()
            .filter(|l| {
                l.node_a == resolved_id || l.node_b.as_deref() == Some(resolved_id.as_str())
            })
            .collect())
    }

    fn ensure_interface_unused(&self, node_id: &str, if_name: &str) -> DomainResult<()> {
        let existing = self.links.list()?;
        let in_use = existing.iter().any(|l| {
            (l.node_a == node_id && l.if_a == if_name)
                || (l.node_b.as_deref() == Some(node_id) && l.if_b.as_deref() == Some(if_name))
        });
        if in_use {
            return Err(DomainError::AlreadyExists(format!(
                "interface '{if_name}' is already in use on node '{node_id}'"
            )));
        }
        Ok(())
    }
}

fn require_running_pid(node: &crate::domain::ports::NodeRecord) -> DomainResult<i32> {
    if node.status != NodeStatus::Running {
        return Err(DomainError::InvalidState(format!(
            "node '{}' must be running to attach links",
            node.name
        )));
    }
    node.pid.ok_or_else(|| {
        DomainError::InvalidState(format!("running node '{}' has no pid", node.name))
    })
}

fn validate_ifname(name: &str) -> DomainResult<()> {
    if name.is_empty() || name.len() > MAX_IFNAME_LEN || name == "lo" {
        return Err(DomainError::InvalidConfig(format!(
            "invalid interface name '{name}'"
        )));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(DomainError::InvalidConfig(format!(
            "interface name '{name}' contains invalid characters"
        )));
    }
    Ok(())
}

fn parse_optional_if_cidr(raw: Option<&str>) -> DomainResult<Option<Ipv4Cidr>> {
    match raw {
        Some(s) if !s.is_empty() => Ok(Some(Ipv4Cidr::parse_interface(s)?)),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use super::{CreateP2pLinkSpec, LinkManager};
    use crate::domain::error::DomainError;
    use crate::domain::network::test_support::{
        FakeNetOps, InMemoryLinkStore, InMemoryNetworkStore,
    };
    use crate::domain::network::NetworkManager;
    use crate::domain::node::test_support::{InMemoryStore, SeqIdGen};
    use crate::domain::ports::{LinkKind, NodeRecord, NodeStatus, NodeStore};

    fn insert_running_node(store: &InMemoryStore, id: &str, name: &str, pid: i32) {
        store
            .insert(NodeRecord {
                node_id: id.into(),
                name: name.into(),
                hostname: name.into(),
                rootfs: PathBuf::from("/tmp/rootfs"),
                image: None,
                overlay_mounted: false,
                limits: Default::default(),
                security: Default::default(),
                command: vec!["/bin/sleep".into(), "60".into()],
                env: vec![],
                workdir: PathBuf::from("/"),
                mounts: vec![],
                status: NodeStatus::Running,
                pid: Some(pid),
                exit_code: None,
            })
            .unwrap();
    }

    #[test]
    fn p2p_link_validates_endpoints_and_prevents_duplicates() {
        let links = Arc::new(InMemoryLinkStore::default());
        let nodes = Arc::new(InMemoryStore::default());
        let nets = Arc::new(InMemoryNetworkStore::default());
        let net_ops = Arc::new(FakeNetOps::default());
        let ids = Arc::new(SeqIdGen::new());

        insert_running_node(&nodes, "n1", "router-a", 1001);
        insert_running_node(&nodes, "n2", "router-b", 1002);

        let mgr = LinkManager::new(links, nodes, nets, net_ops.clone(), ids);

        // Self-loop rejected
        assert!(matches!(
            mgr.create_p2p_link(CreateP2pLinkSpec {
                node_a: "router-a".into(),
                if_a: "eth1".into(),
                ip_a: None,
                node_b: "router-a".into(),
                if_b: "eth2".into(),
                ip_b: None,
                mtu: None,
            }),
            Err(DomainError::InvalidConfig(_))
        ));

        // Valid P2P link between container pair
        let link = mgr
            .create_p2p_link(CreateP2pLinkSpec {
                node_a: "router-a".into(),
                if_a: "eth1".into(),
                ip_a: Some("10.0.0.1/30".into()),
                node_b: "router-b".into(),
                if_b: "eth1".into(),
                ip_b: Some("10.0.0.2/30".into()),
                mtu: Some(1400),
            })
            .unwrap();
        assert_eq!(link.kind, LinkKind::P2pVeth);
        assert_eq!(net_ops.p2p_links.lock().unwrap().len(), 1);

        // Duplicate interface name on router-a rejected
        assert!(matches!(
            mgr.create_p2p_link(CreateP2pLinkSpec {
                node_a: "router-a".into(),
                if_a: "eth1".into(),
                ip_a: None,
                node_b: "router-b".into(),
                if_b: "eth2".into(),
                ip_b: None,
                mtu: None,
            }),
            Err(DomainError::AlreadyExists(_))
        ));

        // Delete link cleans up
        mgr.delete_link(&link.link_id).unwrap();
        assert!(mgr.list_links(None).unwrap().is_empty());
        assert_eq!(net_ops.deleted_netns_links.lock().unwrap().len(), 1);
    }

    #[test]
    fn bridge_attach_allocates_and_releases_ipam_leases() {
        let links = Arc::new(InMemoryLinkStore::default());
        let nodes = Arc::new(InMemoryStore::default());
        let nets = Arc::new(InMemoryNetworkStore::default());
        let net_ops = Arc::new(FakeNetOps::default());
        let ids = Arc::new(SeqIdGen::new());

        insert_running_node(&nodes, "n1", "app-a", 2001);
        insert_running_node(&nodes, "n2", "app-b", 2002);

        let net_mgr = NetworkManager::new(nets.clone(), net_ops.clone());
        net_mgr
            .create_network("br0", Some("172.25.0.0/24"), false)
            .unwrap();

        let link_mgr = LinkManager::new(links, nodes, nets, net_ops, ids);
        let l1 = link_mgr
            .attach_bridge("app-a", "br0", None, &["8080:80".into()])
            .unwrap();
        let l2 = link_mgr.attach_bridge("app-b", "br0", None, &[]).unwrap();
        assert_eq!(l1.ip_a.as_deref(), Some("172.25.0.2/24"));
        assert_eq!(l1.ports, vec!["8080:80"]);
        assert_eq!(l2.ip_a.as_deref(), Some("172.25.0.3/24"));

        // Network cannot be removed while attached
        assert!(matches!(
            net_mgr.remove_network("br0"),
            Err(DomainError::InvalidState(_))
        ));

        // Removing both links releases leases so network can be removed
        link_mgr.delete_link(&l1.link_id).unwrap();
        link_mgr.delete_link(&l2.link_id).unwrap();
        net_mgr.remove_network("br0").unwrap();
    }

    #[test]
    fn update_link_validates_both_ends_before_applying_netem() {
        use super::{BatchLinkUpdateItem, LinkImpairmentUpdate};
        use crate::domain::netem::NetemSpec;

        let links = Arc::new(InMemoryLinkStore::default());
        let nodes = Arc::new(InMemoryStore::default());
        let nets = Arc::new(InMemoryNetworkStore::default());
        let net_ops = Arc::new(FakeNetOps::default());
        let ids = Arc::new(SeqIdGen::new());

        insert_running_node(&nodes, "n1", "sat", 3001);
        insert_running_node(&nodes, "n2", "gs", 3002);

        let mgr = LinkManager::new(links, nodes, nets, net_ops.clone(), ids);
        let link = mgr
            .create_p2p_link(CreateP2pLinkSpec {
                node_a: "sat".into(),
                if_a: "eth1".into(),
                ip_a: None,
                node_b: "gs".into(),
                if_b: "eth1".into(),
                ip_b: None,
                mtu: None,
            })
            .unwrap();

        // Invalid end_b rejects before touching end_a
        let invalid = LinkImpairmentUpdate::resolve(
            None,
            Some(NetemSpec {
                delay_ms: 10.0,
                jitter_ms: 0.0,
                loss_percent: 0.0,
                rate_kbit: 50_000,
            }),
            Some(NetemSpec {
                delay_ms: 0.0,
                jitter_ms: 2.0, // invalid without delay
                loss_percent: 0.0,
                rate_kbit: 5_000,
            }),
        );
        assert!(matches!(
            mgr.update_link(&link.link_id, &invalid),
            Err(DomainError::InvalidConfig(_))
        ));
        assert!(net_ops.netem_calls.lock().unwrap().is_empty());

        // Empty batch rejected
        assert!(matches!(
            mgr.batch_update_links(&[]),
            Err(DomainError::InvalidConfig(_))
        ));

        // Valid batch applies per-direction specs and persists them
        let outcomes = mgr
            .batch_update_links(&[BatchLinkUpdateItem {
                link_id: link.link_id.clone(),
                update: LinkImpairmentUpdate::resolve(
                    None,
                    Some(NetemSpec {
                        delay_ms: 20.0,
                        jitter_ms: 0.0,
                        loss_percent: 0.0,
                        rate_kbit: 100_000,
                    }),
                    Some(NetemSpec {
                        delay_ms: 20.0,
                        jitter_ms: 0.0,
                        loss_percent: 0.25,
                        rate_kbit: 2_000,
                    }),
                ),
            }])
            .unwrap();
        assert_eq!(outcomes.len(), 1);
        let updated = outcomes[0].result.as_ref().unwrap();
        assert_eq!(updated.impairment_a.as_ref().unwrap().rate_kbit, 100_000);
        assert_eq!(updated.impairment_b.as_ref().unwrap().rate_kbit, 2_000);
    }
}
