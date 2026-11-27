//! `nftables` adapter for outbound NAT masquerading and inbound DNAT port forwarding.
//!
//! Uses `nft -f -` as documented in `docs/ARCHITECTURE.md` (KISS tradeoff over raw
//! `nf_tables` netlink framing). All script generation is pure and unit-tested.

use std::fs;
use std::io::Write;
use std::net::Ipv4Addr;
use std::process::{Command, Stdio};

use crate::domain::error::{DomainError, DomainResult};
use crate::domain::ipam::PortMapping;

const NFT_TABLE: &str = "ruscker";

/// Build an idempotent `nftables` script enabling outbound NAT masquerading
/// for `subnet` leaving interfaces other than `bridge_name`.
pub fn build_enable_nat_script(bridge_name: &str, subnet: &str) -> String {
    format!(
        "add table ip {NFT_TABLE}\n\
         add chain ip {NFT_TABLE} postrouting {{ type nat hook postrouting priority srcnat; policy accept; }}\n\
         add rule ip {NFT_TABLE} postrouting ip saddr {subnet} oifname != \"{bridge_name}\" masquerade comment \"nat:{bridge_name}\"\n"
    )
}

/// Build an idempotent `nftables` script adding prerouting & output DNAT rules
/// redirecting TCP `host_port` to `container_ip:container_port`.
pub fn build_dnat_script(link_id: &str, container_ip: Ipv4Addr, mapping: PortMapping) -> String {
    let host_port = mapping.host_port;
    let container_port = mapping.container_port;
    format!(
        "add table ip {NFT_TABLE}\n\
         add chain ip {NFT_TABLE} prerouting {{ type nat hook prerouting priority dstnat; policy accept; }}\n\
         add chain ip {NFT_TABLE} output {{ type nat hook output priority -100; policy accept; }}\n\
         add rule ip {NFT_TABLE} prerouting tcp dport {host_port} dnat to {container_ip}:{container_port} comment \"link:{link_id}\"\n\
         add rule ip {NFT_TABLE} output fib daddr type local tcp dport {host_port} dnat to {container_ip}:{container_port} comment \"link:{link_id}\"\n"
    )
}

/// Enable IPv4 forwarding and apply NAT masquerade rules for a bridge network.
pub fn enable_bridge_nat(bridge_name: &str, subnet: &str) -> DomainResult<()> {
    let _ = fs::write("/proc/sys/net/ipv4/ip_forward", "1\n");
    let script = build_enable_nat_script(bridge_name, subnet);
    apply_nft_script(&script)
}

/// Remove all `nftables` rules tagged with `comment_tag` from the `ruscker` table.
pub fn delete_rules_by_comment(chain: &str, comment_tag: &str) -> DomainResult<()> {
    let list = Command::new("nft")
        .args(["-a", "list", "chain", "ip", NFT_TABLE, chain])
        .output();
    let Ok(out) = list else {
        return Ok(());
    };
    if !out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let needle = format!("comment \"{comment_tag}\"");
    let mut script = String::new();
    for line in text.lines() {
        if line.contains(&needle) {
            if let Some(handle) = line.rsplit_once("# handle ").map(|(_, h)| h.trim()) {
                script.push_str(&format!(
                    "delete rule ip {NFT_TABLE} {chain} handle {handle}\n"
                ));
            }
        }
    }
    if !script.is_empty() {
        apply_nft_script(&script)?;
    }
    Ok(())
}

/// Apply DNAT port-forwarding rules for a container link.
pub fn add_port_forward(
    link_id: &str,
    container_ip: Ipv4Addr,
    mapping: PortMapping,
) -> DomainResult<()> {
    let script = build_dnat_script(link_id, container_ip, mapping);
    apply_nft_script(&script)
}

fn apply_nft_script(script: &str) -> DomainResult<()> {
    let mut child = Command::new("nft")
        .args(["-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| DomainError::System(format!("failed to spawn nft: {e}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(script.as_bytes())
            .map_err(|e| DomainError::System(format!("write nft script: {e}")))?;
    }

    let out = child
        .wait_with_output()
        .map_err(|e| DomainError::System(format!("wait nft: {e}")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if err.contains("Operation not permitted") {
            return Err(DomainError::PermissionDenied(err));
        }
        return Err(DomainError::System(format!("nft failed: {err}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::{build_dnat_script, build_enable_nat_script};
    use crate::domain::ipam::PortMapping;

    #[test]
    fn builds_valid_nat_and_dnat_nft_scripts() {
        let nat = build_enable_nat_script("rbr-lab", "172.25.0.0/24");
        assert!(nat.contains("add table ip ruscker"));
        assert!(nat.contains("ip saddr 172.25.0.0/24 oifname != \"rbr-lab\" masquerade"));
        assert!(nat.contains("comment \"nat:rbr-lab\""));

        let dnat = build_dnat_script(
            "link-1",
            Ipv4Addr::new(172, 25, 0, 2),
            PortMapping {
                host_port: 8080,
                container_port: 80,
            },
        );
        assert!(dnat.contains("tcp dport 8080 dnat to 172.25.0.2:80"));
        assert!(dnat.contains("comment \"link:link-1\""));
    }
}
