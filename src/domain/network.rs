use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::sync::Arc;

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::ipam::Ipv4Cidr;
use crate::domain::ports::{NetOps, NetworkRecord, NetworkStore};

/// Domain service for bridge network lifecycle and subnet IPAM.
pub struct NetworkManager<NS, Net> {
    store: Arc<NS>,
    net: Arc<Net>,
}

impl<NS, Net> NetworkManager<NS, Net>
where
    NS: NetworkStore,
    Net: NetOps,
{
    pub fn new(store: Arc<NS>, net: Arc<Net>) -> Self {
        Self { store, net }
    }

    pub fn create_network(
        &self,
        name: &str,
        subnet: Option<&str>,
        enable_nat: bool,
    ) -> DomainResult<NetworkRecord> {
        validate_network_name(name)?;

        let existing = self.store.list()?;
        if existing.iter().any(|n| n.name == name) {
            return Err(DomainError::AlreadyExists(format!(
                "network '{name}' already exists"
            )));
        }

        let cidr = match subnet {
            Some(s) if !s.is_empty() => {
                let parsed = Ipv4Cidr::parse_network(s)?;
                for other in &existing {
                    if let Ok(other_cidr) = Ipv4Cidr::parse_network(&other.subnet) {
                        if parsed.overlaps(&other_cidr) {
                            return Err(DomainError::AlreadyExists(format!(
                                "subnet '{s}' overlaps existing network '{}' ({})",
                                other.name, other.subnet
                            )));
                        }
                    }
                }
                parsed
            }
            _ => allocate_auto_subnet(&existing)?,
        };

        let bridge_name = make_bridge_name(name);
        let gateway = cidr.gateway();
        let canonical_subnet = format!("{}/{}", cidr.network_addr(), cidr.prefix);

        self.net.create_bridge(&bridge_name, gateway, cidr.prefix)?;
        if enable_nat {
            if let Err(err) = self.net.enable_nat(&bridge_name, &canonical_subnet) {
                let _ = self.net.delete_bridge(&bridge_name);
                return Err(err);
            }
        }

        let record = NetworkRecord {
            name: name.to_string(),
            bridge_name: bridge_name.clone(),
            subnet: canonical_subnet,
            gateway,
            prefix: cidr.prefix,
            nat_enabled: enable_nat,
            leases: BTreeMap::new(),
        };

        if let Err(err) = self.store.insert(record.clone()) {
            if enable_nat {
                let _ = self.net.disable_nat(&bridge_name);
            }
            let _ = self.net.delete_bridge(&bridge_name);
            return Err(err);
        }

        Ok(record)
    }

    pub fn list_networks(&self) -> DomainResult<Vec<NetworkRecord>> {
        self.store.list()
    }

    pub fn remove_network(&self, name: &str) -> DomainResult<String> {
        let net = self.store.get(name)?;
        if !net.leases.is_empty() {
            return Err(DomainError::InvalidState(format!(
                "network '{name}' still has {} attached node(s)",
                net.leases.len()
            )));
        }
        if net.nat_enabled {
            let _ = self.net.disable_nat(&net.bridge_name);
        }
        self.net.delete_bridge(&net.bridge_name)?;
        self.store.remove(name)?;
        Ok(name.to_string())
    }
}

fn validate_network_name(name: &str) -> DomainResult<()> {
    if name.is_empty() || name.len() > 32 {
        return Err(DomainError::InvalidConfig(
            "network name must be 1..=32 characters".into(),
        ));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(DomainError::InvalidConfig(format!(
            "network name '{name}' contains invalid characters"
        )));
    }
    Ok(())
}

fn make_bridge_name(name: &str) -> String {
    let prefix = "rbr-";
    let max_suffix = 15 - prefix.len();
    let suffix: String = name.chars().take(max_suffix).collect();
    format!("{prefix}{suffix}")
}

fn allocate_auto_subnet(existing: &[NetworkRecord]) -> DomainResult<Ipv4Cidr> {
    let existing_cidrs: Vec<Ipv4Cidr> = existing
        .iter()
        .filter_map(|n| Ipv4Cidr::parse_network(&n.subnet).ok())
        .collect();

    for third_octet in 0u8..=255 {
        let candidate = Ipv4Cidr {
            addr: Ipv4Addr::new(172, 21, third_octet, 0),
            prefix: 24,
        };
        if !existing_cidrs.iter().any(|c| c.overlaps(&candidate)) {
            return Ok(candidate);
        }
    }

    Err(DomainError::InvalidState(
        "no available /24 subnets in 172.21.0.0/16".into(),
    ))
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::HashMap;
    use std::net::Ipv4Addr;
    use std::sync::Mutex;

    use crate::domain::error::{DomainError, DomainResult};
    use crate::domain::netem::NetemSpec;
    use crate::domain::ports::{
        BridgeAttachSpec, LinkRecord, LinkStore, NetOps, NetworkRecord, NetworkStore, P2pVethSpec,
    };

    #[derive(Default)]
    pub struct InMemoryNetworkStore {
        pub nets: Mutex<HashMap<String, NetworkRecord>>,
    }

    impl NetworkStore for InMemoryNetworkStore {
        fn insert(&self, network: NetworkRecord) -> DomainResult<()> {
            let mut map = self.nets.lock().unwrap();
            if map.contains_key(&network.name) {
                return Err(DomainError::AlreadyExists(format!(
                    "network '{}' already exists",
                    network.name
                )));
            }
            map.insert(network.name.clone(), network);
            Ok(())
        }

        fn get(&self, name: &str) -> DomainResult<NetworkRecord> {
            self.nets
                .lock()
                .unwrap()
                .get(name)
                .cloned()
                .ok_or_else(|| DomainError::NotFound(format!("network '{name}' not found")))
        }

        fn update(&self, network: NetworkRecord) -> DomainResult<()> {
            let mut map = self.nets.lock().unwrap();
            if !map.contains_key(&network.name) {
                return Err(DomainError::NotFound(format!(
                    "network '{}' not found",
                    network.name
                )));
            }
            map.insert(network.name.clone(), network);
            Ok(())
        }

        fn remove(&self, name: &str) -> DomainResult<()> {
            self.nets
                .lock()
                .unwrap()
                .remove(name)
                .map(|_| ())
                .ok_or_else(|| DomainError::NotFound(format!("network '{name}' not found")))
        }

        fn list(&self) -> DomainResult<Vec<NetworkRecord>> {
            let mut items: Vec<_> = self.nets.lock().unwrap().values().cloned().collect();
            items.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(items)
        }
    }

    #[derive(Default)]
    pub struct InMemoryLinkStore {
        pub links: Mutex<HashMap<String, LinkRecord>>,
    }

    impl LinkStore for InMemoryLinkStore {
        fn insert(&self, link: LinkRecord) -> DomainResult<()> {
            self.links
                .lock()
                .unwrap()
                .insert(link.link_id.clone(), link);
            Ok(())
        }

        fn get(&self, link_id: &str) -> DomainResult<LinkRecord> {
            self.links
                .lock()
                .unwrap()
                .get(link_id)
                .cloned()
                .ok_or_else(|| DomainError::NotFound(format!("link '{link_id}' not found")))
        }

        fn update(&self, link: LinkRecord) -> DomainResult<()> {
            let mut map = self.links.lock().unwrap();
            if !map.contains_key(&link.link_id) {
                return Err(DomainError::NotFound(format!(
                    "link '{}' not found",
                    link.link_id
                )));
            }
            map.insert(link.link_id.clone(), link);
            Ok(())
        }

        fn remove(&self, link_id: &str) -> DomainResult<()> {
            self.links
                .lock()
                .unwrap()
                .remove(link_id)
                .map(|_| ())
                .ok_or_else(|| DomainError::NotFound(format!("link '{link_id}' not found")))
        }

        fn list(&self) -> DomainResult<Vec<LinkRecord>> {
            let mut items: Vec<_> = self.links.lock().unwrap().values().cloned().collect();
            items.sort_by(|a, b| a.link_id.cmp(&b.link_id));
            Ok(items)
        }
    }

    #[derive(Default)]
    pub struct FakeNetOps {
        pub bridges: Mutex<Vec<String>>,
        pub p2p_links: Mutex<Vec<P2pVethSpec>>,
        pub bridge_attachments: Mutex<Vec<BridgeAttachSpec>>,
        pub deleted_netns_links: Mutex<Vec<(i32, String)>>,
        pub deleted_host_links: Mutex<Vec<String>>,
        pub netem_calls: Mutex<Vec<(i32, String, NetemSpec)>>,
    }

    impl NetOps for FakeNetOps {
        fn create_bridge(
            &self,
            bridge_name: &str,
            _gateway: Ipv4Addr,
            _prefix: u8,
        ) -> DomainResult<()> {
            self.bridges.lock().unwrap().push(bridge_name.to_string());
            Ok(())
        }

        fn delete_bridge(&self, bridge_name: &str) -> DomainResult<()> {
            self.bridges.lock().unwrap().retain(|b| b != bridge_name);
            Ok(())
        }

        fn create_p2p_veth(&self, spec: &P2pVethSpec) -> DomainResult<()> {
            self.p2p_links.lock().unwrap().push(spec.clone());
            Ok(())
        }

        fn attach_to_bridge(&self, spec: &BridgeAttachSpec) -> DomainResult<()> {
            self.bridge_attachments.lock().unwrap().push(spec.clone());
            Ok(())
        }

        fn delete_netns_link(&self, pid: i32, if_name: &str) -> DomainResult<()> {
            self.deleted_netns_links
                .lock()
                .unwrap()
                .push((pid, if_name.to_string()));
            Ok(())
        }

        fn delete_host_link(&self, if_name: &str) -> DomainResult<()> {
            self.deleted_host_links
                .lock()
                .unwrap()
                .push(if_name.to_string());
            Ok(())
        }

        fn apply_netem(&self, pid: i32, if_name: &str, spec: &NetemSpec) -> DomainResult<()> {
            self.netem_calls
                .lock()
                .unwrap()
                .push((pid, if_name.to_string(), spec.clone()));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::test_support::{FakeNetOps, InMemoryNetworkStore};
    use super::NetworkManager;
    use crate::domain::error::DomainError;

    #[test]
    fn creates_lists_and_removes_networks_with_overlap_check() {
        let store = Arc::new(InMemoryNetworkStore::default());
        let net = Arc::new(FakeNetOps::default());
        let mgr = NetworkManager::new(store, net.clone());

        let n1 = mgr
            .create_network("lab1", Some("172.25.0.0/24"), true)
            .unwrap();
        assert_eq!(n1.bridge_name, "rbr-lab1");
        assert_eq!(n1.gateway.to_string(), "172.25.0.1");
        assert!(n1.nat_enabled);

        // Overlapping subnet rejected
        assert!(matches!(
            mgr.create_network("lab2", Some("172.25.0.0/25"), false),
            Err(DomainError::AlreadyExists(_))
        ));

        // Auto-allocated subnet succeeds
        let n2 = mgr.create_network("auto1", None, false).unwrap();
        assert_eq!(n2.subnet, "172.21.0.0/24");
        assert_eq!(mgr.list_networks().unwrap().len(), 2);

        mgr.remove_network("lab1").unwrap();
        assert_eq!(mgr.list_networks().unwrap().len(), 1);
    }
}
