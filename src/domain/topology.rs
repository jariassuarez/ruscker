//! Declarative YAML multi-node topology specification & validator (`ruscker topo up|down`).

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::netem::NetemSpec;

/// Top-level declarative topology file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopologySpec {
    pub name: String,
    #[serde(default)]
    pub networks: BTreeMap<String, TopoNetworkSpec>,
    pub nodes: BTreeMap<String, TopoNodeSpec>,
    #[serde(default)]
    pub links: Vec<TopoLinkSpec>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopoNetworkSpec {
    pub subnet: Option<String>,
    #[serde(default)]
    pub nat: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopoNodeSpec {
    pub image: String,
    #[serde(default)]
    pub hostname: Option<String>,
    #[serde(default)]
    pub command: Vec<String>,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub workdir: Option<String>,
    #[serde(default)]
    pub memory: Option<String>,
    #[serde(default)]
    pub cpus: Option<String>,
    #[serde(default)]
    pub pids_limit: Option<u64>,
    #[serde(default)]
    pub networks: Vec<TopoBridgeAttachSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopoBridgeAttachSpec {
    pub network: String,
    #[serde(default)]
    pub if_name: Option<String>,
    #[serde(default)]
    pub ports: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopoLinkSpec {
    /// Endpoint A in `<node>:<ifname>` format.
    pub a: String,
    /// Endpoint B in `<node>:<ifname>` format.
    pub b: String,
    #[serde(default)]
    pub ip_a: Option<String>,
    #[serde(default)]
    pub ip_b: Option<String>,
    #[serde(default)]
    pub mtu: Option<u32>,
    #[serde(default)]
    pub netem: Option<NetemSpec>,
}

/// Parse and semantically validate a YAML topology file.
pub fn parse_topology_yaml(yaml: &str) -> DomainResult<TopologySpec> {
    let spec: TopologySpec = serde_yaml_ng::from_str(yaml)
        .map_err(|e| DomainError::InvalidConfig(format!("invalid topology YAML: {e}")))?;
    validate_topology(&spec)?;
    Ok(spec)
}

fn validate_topology(spec: &TopologySpec) -> DomainResult<()> {
    if spec.name.trim().is_empty() {
        return Err(DomainError::InvalidConfig(
            "topology name must not be empty".into(),
        ));
    }
    if spec.nodes.is_empty() {
        return Err(DomainError::InvalidConfig(
            "topology must define at least one node".into(),
        ));
    }

    let node_names: HashSet<&str> = spec.nodes.keys().map(String::as_str).collect();
    let net_names: HashSet<&str> = spec.networks.keys().map(String::as_str).collect();

    for (node_name, node) in &spec.nodes {
        if node.image.trim().is_empty() {
            return Err(DomainError::InvalidConfig(format!(
                "node '{node_name}' must specify an image"
            )));
        }
        for attach in &node.networks {
            if !net_names.contains(attach.network.as_str()) {
                return Err(DomainError::InvalidConfig(format!(
                    "node '{node_name}' references undefined network '{}'",
                    attach.network
                )));
            }
        }
    }

    for (idx, link) in spec.links.iter().enumerate() {
        let (node_a, if_a) = split_ep(&link.a, idx)?;
        let (node_b, if_b) = split_ep(&link.b, idx)?;
        if !node_names.contains(node_a) {
            return Err(DomainError::InvalidConfig(format!(
                "link #{idx} references undefined node '{node_a}'"
            )));
        }
        if !node_names.contains(node_b) {
            return Err(DomainError::InvalidConfig(format!(
                "link #{idx} references undefined node '{node_b}'"
            )));
        }
        if node_a == node_b {
            return Err(DomainError::InvalidConfig(format!(
                "link #{idx} cannot connect node '{node_a}' to itself"
            )));
        }
        if if_a.is_empty() || if_b.is_empty() {
            return Err(DomainError::InvalidConfig(format!(
                "link #{idx} has empty interface name"
            )));
        }
        if let Some(ref netem) = link.netem {
            netem.validate()?;
        }
    }

    Ok(())
}

fn split_ep(raw: &str, idx: usize) -> DomainResult<(&str, &str)> {
    raw.split_once(':').ok_or_else(|| {
        DomainError::InvalidConfig(format!(
            "link #{idx} endpoint '{raw}' must use <node>:<ifname> format"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::parse_topology_yaml;
    use crate::domain::error::DomainError;

    #[test]
    fn parses_valid_multi_node_topology_yaml() {
        let yaml = r#"
name: lab-mesh
networks:
  mgmt:
    subnet: 172.26.0.0/24
    nat: true
nodes:
  r1:
    image: alpine:latest
    command: ["/bin/sleep", "300"]
    memory: 64m
    networks:
      - network: mgmt
        ports: ["8080:80"]
  r2:
    image: alpine:latest
    command: ["/bin/sleep", "300"]
    networks:
      - network: mgmt
links:
  - a: r1:eth1
    b: r2:eth1
    ip_a: 10.0.0.1/30
    ip_b: 10.0.0.2/30
    mtu: 1400
"#;
        let topo = parse_topology_yaml(yaml).unwrap();
        assert_eq!(topo.name, "lab-mesh");
        assert_eq!(topo.nodes.len(), 2);
        assert_eq!(topo.links.len(), 1);
        assert!(topo.networks["mgmt"].nat);
    }

    #[test]
    fn rejects_undefined_node_or_network_in_topology() {
        let bad_link = r#"
name: broken
nodes:
  r1:
    image: alpine:latest
links:
  - a: r1:eth1
    b: missing:eth1
"#;
        assert!(matches!(
            parse_topology_yaml(bad_link),
            Err(DomainError::InvalidConfig(_))
        ));

        let bad_net = r#"
name: broken-net
nodes:
  r1:
    image: alpine:latest
    networks:
      - network: nonexistent
"#;
        assert!(matches!(
            parse_topology_yaml(bad_net),
            Err(DomainError::InvalidConfig(_))
        ));
    }

    #[test]
    fn parses_and_validates_link_netem_in_topology() {
        let valid = r#"
name: wan-lab
nodes:
  r1:
    image: alpine:latest
  r2:
    image: alpine:latest
links:
  - a: r1:eth1
    b: r2:eth1
    netem:
      delay_ms: 25.0
      jitter_ms: 5.0
      loss_percent: 1.5
      rate_kbit: 10000
"#;
        let topo = parse_topology_yaml(valid).unwrap();
        let netem = topo.links[0].netem.as_ref().expect("netem parsed");
        assert_eq!(netem.delay_ms, 25.0);
        assert_eq!(netem.rate_kbit, 10000);

        let invalid = r#"
name: bad-wan
nodes:
  r1:
    image: alpine:latest
  r2:
    image: alpine:latest
links:
  - a: r1:eth1
    b: r2:eth1
    netem:
      loss_percent: 150.0
"#;
        assert!(matches!(
            parse_topology_yaml(invalid),
            Err(DomainError::InvalidConfig(_))
        ));
    }
}
