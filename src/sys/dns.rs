//! Lightweight embedded UDP DNS responder bound to bridge gateway IPs.
//!
//! Resolves `<node>` and `<node>.<network>` A records directly from persisted
//! `NetworkStore` + `NodeStore` state and forwards non-local queries upstream.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::task::JoinHandle;

use crate::domain::dns::{
    build_a_response, build_nxdomain_response, parse_dns_query, parse_upstream_nameserver,
    resolve_local_name, DEFAULT_TTL_SECS, DNS_CLASS_IN, DNS_TYPE_A,
};
use crate::domain::ports::{NetworkStore, NodeStore};

const DEFAULT_UPSTREAM_DNS: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);

/// Spawns a single-network UDP DNS server bound to `bind_addr`.
/// Returns the bound local address and background task handle.
pub async fn spawn_dns_listener<NetS, NS>(
    bind_addr: SocketAddr,
    network_name: String,
    net_store: Arc<NetS>,
    node_store: Arc<NS>,
    upstream: Option<SocketAddr>,
) -> std::io::Result<(SocketAddr, JoinHandle<()>)>
where
    NetS: NetworkStore + 'static,
    NS: NodeStore + 'static,
{
    let socket = UdpSocket::bind(bind_addr).await?;
    let local_addr = socket.local_addr()?;

    let handle = tokio::spawn(async move {
        let mut buf = [0u8; 512];
        while let Ok((len, peer)) = socket.recv_from(&mut buf).await {
            let packet = &buf[..len];
            let Some(query) = parse_dns_query(packet) else {
                continue;
            };

            let mut local_records = Vec::new();
            if let Ok(net) = net_store.get(&network_name) {
                for (node_id, ip) in net.leases {
                    if let Ok(node) = node_store.get(&node_id) {
                        local_records.push((node.name, ip));
                    }
                }
            }

            let response = if query.qtype == DNS_TYPE_A && query.qclass == DNS_CLASS_IN {
                if let Some(ip) = resolve_local_name(&query.qname, &network_name, &local_records) {
                    build_a_response(packet, query.question_end, ip, DEFAULT_TTL_SECS)
                } else if let Some(up_addr) = upstream {
                    forward_upstream(packet, up_addr)
                        .await
                        .unwrap_or_else(|| build_nxdomain_response(packet, query.question_end))
                } else {
                    build_nxdomain_response(packet, query.question_end)
                }
            } else if let Some(up_addr) = upstream {
                forward_upstream(packet, up_addr)
                    .await
                    .unwrap_or_else(|| build_nxdomain_response(packet, query.question_end))
            } else {
                build_nxdomain_response(packet, query.question_end)
            };

            let _ = socket.send_to(&response, peer).await;
        }
    });

    Ok((local_addr, handle))
}

async fn forward_upstream(query: &[u8], upstream: SocketAddr) -> Option<Vec<u8>> {
    let sock = UdpSocket::bind("0.0.0.0:0").await.ok()?;
    sock.send_to(query, upstream).await.ok()?;
    let mut resp = [0u8; 512];
    let (len, _) = tokio::time::timeout(Duration::from_secs(2), sock.recv_from(&mut resp))
        .await
        .ok()?
        .ok()?;
    Some(resp[..len].to_vec())
}

/// Background reconciler in `rusckerd` that binds a UDP DNS listener on `<gateway>:53`
/// for every active bridge network and aborts listeners when a network is removed.
pub fn spawn_bridge_dns_reconciler<NetS, NS>(
    net_store: Arc<NetS>,
    node_store: Arc<NS>,
) -> JoinHandle<()>
where
    NetS: NetworkStore + 'static,
    NS: NodeStore + 'static,
{
    let upstream_ip = std::fs::read_to_string("/etc/resolv.conf")
        .ok()
        .and_then(|s| parse_upstream_nameserver(&s))
        .unwrap_or(DEFAULT_UPSTREAM_DNS);
    let upstream = Some(SocketAddr::from((upstream_ip, 53)));

    tokio::spawn(async move {
        let mut active: HashMap<String, JoinHandle<()>> = HashMap::new();
        loop {
            if let Ok(networks) = net_store.list() {
                let current_names: std::collections::HashSet<String> =
                    networks.iter().map(|n| n.name.clone()).collect();

                // Stop listeners for removed networks.
                active.retain(|name, handle| {
                    if current_names.contains(name) {
                        true
                    } else {
                        handle.abort();
                        false
                    }
                });

                // Start listeners for newly created networks.
                for net in networks {
                    let net_name = net.name.clone();
                    if let std::collections::hash_map::Entry::Vacant(e) = active.entry(net.name) {
                        let bind_addr = SocketAddr::from((net.gateway, 53));
                        if let Ok((_, handle)) = spawn_dns_listener(
                            bind_addr,
                            net_name,
                            Arc::clone(&net_store),
                            Arc::clone(&node_store),
                            upstream,
                        )
                        .await
                        {
                            e.insert(handle);
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::net::{Ipv4Addr, SocketAddr};
    use std::path::PathBuf;
    use std::sync::Arc;

    use tokio::net::UdpSocket;

    use super::spawn_dns_listener;
    use crate::domain::dns::{DNS_CLASS_IN, DNS_TYPE_A};
    use crate::domain::network::test_support::InMemoryNetworkStore;
    use crate::domain::node::test_support::InMemoryStore;
    use crate::domain::ports::{NetworkRecord, NetworkStore, NodeRecord, NodeStatus, NodeStore};

    #[tokio::test]
    async fn embedded_udp_dns_answers_local_node_queries() {
        let nodes = Arc::new(InMemoryStore::default());
        nodes
            .insert(NodeRecord {
                node_id: "n1".into(),
                name: "api".into(),
                hostname: "api".into(),
                rootfs: PathBuf::from("/tmp/r"),
                image: None,
                overlay_mounted: false,
                limits: Default::default(),
                security: Default::default(),
                command: vec!["/bin/sh".into()],
                env: vec![],
                workdir: PathBuf::from("/"),
                mounts: vec![],
                status: NodeStatus::Running,
                pid: Some(100),
                exit_code: None,
            })
            .unwrap();

        let nets = Arc::new(InMemoryNetworkStore::default());
        let mut leases = BTreeMap::new();
        leases.insert("n1".into(), Ipv4Addr::new(172, 28, 0, 2));
        nets.insert(NetworkRecord {
            name: "appnet".into(),
            bridge_name: "rbr-appnet".into(),
            subnet: "172.28.0.0/24".into(),
            gateway: Ipv4Addr::new(172, 28, 0, 1),
            prefix: 24,
            nat_enabled: false,
            leases,
        })
        .unwrap();

        let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let (addr, handle) = spawn_dns_listener(bind, "appnet".into(), nets, nodes, None)
            .await
            .unwrap();

        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut query = vec![
            0xAB, 0xCD, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 3, b'a', b'p',
            b'i', 6, b'a', b'p', b'p', b'n', b'e', b't', 0,
        ];
        query.extend_from_slice(&DNS_TYPE_A.to_be_bytes());
        query.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());

        client.send_to(&query, addr).await.unwrap();
        let mut resp = [0u8; 512];
        let (n, _) = client.recv_from(&mut resp).await.unwrap();
        assert_eq!(&resp[0..2], &[0xAB, 0xCD]);
        assert_eq!(&resp[n - 4..n], &[172, 28, 0, 2]);

        handle.abort();
    }
}
