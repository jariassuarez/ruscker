use std::collections::BTreeSet;
use std::net::Ipv4Addr;

use crate::domain::error::{DomainError, DomainResult};

/// Parsed IPv4 CIDR block (`addr/prefix`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ipv4Cidr {
    pub addr: Ipv4Addr,
    pub prefix: u8,
}

/// Parsed `-p host_port:container_port` mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortMapping {
    pub host_port: u16,
    pub container_port: u16,
}

impl Ipv4Cidr {
    pub fn parse_network(input: &str) -> DomainResult<Self> {
        let cidr = parse_cidr_raw(input)?;
        if !(1..=30).contains(&cidr.prefix) {
            return Err(DomainError::InvalidConfig(format!(
                "network CIDR '{input}' prefix must be in 1..=30"
            )));
        }
        Ok(Self {
            addr: cidr.network_addr(),
            prefix: cidr.prefix,
        })
    }

    pub fn parse_interface(input: &str) -> DomainResult<Self> {
        let cidr = parse_cidr_raw(input)?;
        if !(1..=32).contains(&cidr.prefix) {
            return Err(DomainError::InvalidConfig(format!(
                "interface CIDR '{input}' prefix must be in 1..=32"
            )));
        }
        Ok(cidr)
    }

    pub fn network_addr(&self) -> Ipv4Addr {
        let mask = prefix_to_mask(self.prefix);
        Ipv4Addr::from(u32::from(self.addr) & mask)
    }

    pub fn broadcast_addr(&self) -> Ipv4Addr {
        let mask = prefix_to_mask(self.prefix);
        Ipv4Addr::from(u32::from(self.network_addr()) | !mask)
    }

    pub fn gateway(&self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.network_addr()).saturating_add(1))
    }

    pub fn overlaps(&self, other: &Self) -> bool {
        let a_start = u32::from(self.network_addr());
        let a_end = u32::from(self.broadcast_addr());
        let b_start = u32::from(other.network_addr());
        let b_end = u32::from(other.broadcast_addr());
        a_start <= b_end && b_start <= a_end
    }

    pub fn allocate_next(&self, allocated: &BTreeSet<Ipv4Addr>) -> DomainResult<Ipv4Addr> {
        let start = u32::from(self.network_addr()).saturating_add(2);
        let end = u32::from(self.broadcast_addr());
        for raw in start..end {
            let candidate = Ipv4Addr::from(raw);
            if !allocated.contains(&candidate) {
                return Ok(candidate);
            }
        }
        Err(DomainError::InvalidState(format!(
            "subnet {}/{} has no available IP addresses",
            self.network_addr(),
            self.prefix
        )))
    }
}

fn parse_cidr_raw(input: &str) -> DomainResult<Ipv4Cidr> {
    let (ip_str, prefix_str) = input.split_once('/').ok_or_else(|| {
        DomainError::InvalidConfig(format!("invalid CIDR '{input}': expected A.B.C.D/PREFIX"))
    })?;
    let addr: Ipv4Addr = ip_str
        .parse()
        .map_err(|_| DomainError::InvalidConfig(format!("invalid IPv4 address '{ip_str}'")))?;
    let prefix: u8 = prefix_str
        .parse()
        .map_err(|_| DomainError::InvalidConfig(format!("invalid CIDR prefix '{prefix_str}'")))?;
    Ok(Ipv4Cidr { addr, prefix })
}

pub fn prefix_to_mask(prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        !0u32 << (32 - prefix)
    }
}

pub fn parse_port_mapping(spec: &str) -> DomainResult<PortMapping> {
    let (host_str, container_str) = spec.split_once(':').ok_or_else(|| {
        DomainError::InvalidConfig(format!(
            "invalid port mapping '{spec}': expected HOST:CONTAINER"
        ))
    })?;
    let host_port: u16 = host_str
        .parse()
        .map_err(|_| DomainError::InvalidConfig(format!("invalid host port '{host_str}'")))?;
    let container_port: u16 = container_str.parse().map_err(|_| {
        DomainError::InvalidConfig(format!("invalid container port '{container_str}'"))
    })?;
    if host_port == 0 || container_port == 0 {
        return Err(DomainError::InvalidConfig(format!(
            "port numbers must be non-zero in '{spec}'"
        )));
    }
    Ok(PortMapping {
        host_port,
        container_port,
    })
}

pub fn render_etc_hosts(entries: &[(String, Ipv4Addr)]) -> String {
    let mut out = String::from("127.0.0.1 localhost\n::1 localhost\n");
    for (name, ip) in entries {
        out.push_str(&format!("{ip} {name}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::net::Ipv4Addr;

    use super::{parse_port_mapping, render_etc_hosts, Ipv4Cidr};
    use crate::domain::error::DomainError;

    #[test]
    fn parses_cidr_computes_gateway_and_allocates_ips() {
        let cidr = Ipv4Cidr::parse_network("172.25.0.0/30").unwrap();
        assert_eq!(cidr.network_addr(), Ipv4Addr::new(172, 25, 0, 0));
        assert_eq!(cidr.gateway(), Ipv4Addr::new(172, 25, 0, 1));
        assert_eq!(cidr.broadcast_addr(), Ipv4Addr::new(172, 25, 0, 3));

        let mut used = BTreeSet::new();
        let ip1 = cidr.allocate_next(&used).unwrap();
        assert_eq!(ip1, Ipv4Addr::new(172, 25, 0, 2));
        used.insert(ip1);

        // /30 has only .1 (gateway) and .2 (host), so next allocation exhausts subnet
        assert!(matches!(
            cidr.allocate_next(&used),
            Err(DomainError::InvalidState(_))
        ));
    }

    #[test]
    fn detects_overlapping_subnets() {
        let a = Ipv4Cidr::parse_network("172.20.0.0/16").unwrap();
        let b = Ipv4Cidr::parse_network("172.20.5.0/24").unwrap();
        let c = Ipv4Cidr::parse_network("172.21.0.0/24").unwrap();
        assert!(a.overlaps(&b));
        assert!(b.overlaps(&a));
        assert!(!a.overlaps(&c));
    }

    #[test]
    fn parses_port_mapping_and_renders_hosts() {
        let pm = parse_port_mapping("8080:80").unwrap();
        assert_eq!(pm.host_port, 8080);
        assert_eq!(pm.container_port, 80);
        assert!(matches!(
            parse_port_mapping("0:80"),
            Err(DomainError::InvalidConfig(_))
        ));

        let hosts = render_etc_hosts(&[
            ("node-a".into(), Ipv4Addr::new(172, 20, 0, 2)),
            ("node-b".into(), Ipv4Addr::new(172, 20, 0, 3)),
        ]);
        assert!(hosts.contains("127.0.0.1 localhost"));
        assert!(hosts.contains("172.20.0.2 node-a"));
        assert!(hosts.contains("172.20.0.3 node-b"));
    }
}
