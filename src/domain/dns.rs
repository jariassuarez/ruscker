//! Pure RFC 1035 UDP DNS query parser, A-record response builder, and local resolver.
//!
//! Zero OS/network I/O — used by `src/sys/dns.rs` to serve `<node>` and `<node>.<network>`
//! queries on each bridge gateway.

use std::net::Ipv4Addr;

pub const DNS_TYPE_A: u16 = 1;
pub const DNS_CLASS_IN: u16 = 1;
pub const DEFAULT_TTL_SECS: u32 = 30;

/// Parsed single-question DNS query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsQuery {
    pub id: u16,
    pub qname: String,
    pub qtype: u16,
    pub qclass: u16,
    pub question_end: usize,
}

/// Parse an RFC 1035 DNS query packet (header + first question).
pub fn parse_dns_query(packet: &[u8]) -> Option<DnsQuery> {
    if packet.len() < 12 {
        return None;
    }
    let id = u16::from_be_bytes([packet[0], packet[1]]);
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    // QR bit (bit 15) must be 0 for a query.
    if (flags & 0x8000) != 0 {
        return None;
    }
    let qdcount = u16::from_be_bytes([packet[4], packet[5]]);
    if qdcount == 0 {
        return None;
    }

    let mut pos = 12usize;
    let mut labels = Vec::new();
    loop {
        if pos >= packet.len() {
            return None;
        }
        let len = packet[pos] as usize;
        pos += 1;
        if len == 0 {
            break;
        }
        // Reject compression pointers in question section.
        if (len & 0xC0) != 0 || pos + len > packet.len() {
            return None;
        }
        let label = std::str::from_utf8(&packet[pos..pos + len]).ok()?;
        labels.push(label.to_ascii_lowercase());
        pos += len;
    }

    if pos + 4 > packet.len() {
        return None;
    }
    let qtype = u16::from_be_bytes([packet[pos], packet[pos + 1]]);
    let qclass = u16::from_be_bytes([packet[pos + 2], packet[pos + 3]]);
    let question_end = pos + 4;

    Some(DnsQuery {
        id,
        qname: labels.join("."),
        qtype,
        qclass,
        question_end,
    })
}

/// Resolve `<node>` or `<node>.<network>` against the active IPAM records for a bridge.
pub fn resolve_local_name(
    qname: &str,
    network_name: &str,
    records: &[(String, Ipv4Addr)],
) -> Option<Ipv4Addr> {
    let q = qname.trim_end_matches('.').to_ascii_lowercase();
    let net_suffix = format!(".{}", network_name.to_ascii_lowercase());
    let candidate = q.strip_suffix(&net_suffix).unwrap_or(&q);

    records
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(candidate))
        .map(|(_, ip)| *ip)
}

/// Build an RFC 1035 DNS A-record response packet for `query_packet`.
pub fn build_a_response(
    query_packet: &[u8],
    question_end: usize,
    ip: Ipv4Addr,
    ttl: u32,
) -> Vec<u8> {
    let mut resp = Vec::with_capacity(question_end + 16);
    resp.extend_from_slice(&query_packet[..question_end]);

    // Flags: QR=1 (0x8000), AA=1 (0x0400), preserve RD (0x0100), RA=1 (0x0080), RCODE=0.
    let rd = u16::from_be_bytes([query_packet[2], query_packet[3]]) & 0x0100;
    let flags = 0x8480 | rd;
    resp[2..4].copy_from_slice(&flags.to_be_bytes());
    // QDCOUNT = 1, ANCOUNT = 1, NSCOUNT = 0, ARCOUNT = 0
    resp[4..6].copy_from_slice(&1u16.to_be_bytes());
    resp[6..8].copy_from_slice(&1u16.to_be_bytes());
    resp[8..10].copy_from_slice(&0u16.to_be_bytes());
    resp[10..12].copy_from_slice(&0u16.to_be_bytes());

    // Answer RR: pointer to offset 12 (0xC00C), TYPE A, CLASS IN, TTL, RDLENGTH 4, IPv4 octets.
    resp.extend_from_slice(&[0xC0, 0x0C]);
    resp.extend_from_slice(&DNS_TYPE_A.to_be_bytes());
    resp.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());
    resp.extend_from_slice(&ttl.to_be_bytes());
    resp.extend_from_slice(&4u16.to_be_bytes());
    resp.extend_from_slice(&ip.octets());
    resp
}

/// Build an RFC 1035 NXDOMAIN response packet for `query_packet`.
pub fn build_nxdomain_response(query_packet: &[u8], question_end: usize) -> Vec<u8> {
    let mut resp = query_packet[..question_end].to_vec();
    let rd = u16::from_be_bytes([query_packet[2], query_packet[3]]) & 0x0100;
    let flags = 0x8483 | rd; // QR=1, AA=1, RA=1, RCODE=3 (NXDOMAIN)
    resp[2..4].copy_from_slice(&flags.to_be_bytes());
    resp[4..6].copy_from_slice(&1u16.to_be_bytes());
    resp[6..8].copy_from_slice(&0u16.to_be_bytes());
    resp[8..10].copy_from_slice(&0u16.to_be_bytes());
    resp[10..12].copy_from_slice(&0u16.to_be_bytes());
    resp
}

/// Parse the first IPv4 `nameserver` entry from `/etc/resolv.conf` content.
pub fn parse_upstream_nameserver(resolv_conf: &str) -> Option<Ipv4Addr> {
    for line in resolv_conf.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("nameserver") {
            if let Some(token) = rest.split_whitespace().next() {
                if let Ok(ip) = token.parse::<Ipv4Addr>() {
                    if !ip.is_loopback() {
                        return Some(ip);
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::{
        build_a_response, build_nxdomain_response, parse_dns_query, parse_upstream_nameserver,
        resolve_local_name, DEFAULT_TTL_SECS, DNS_CLASS_IN, DNS_TYPE_A,
    };

    fn make_query(name: &str) -> Vec<u8> {
        let mut pkt = vec![
            0x12, 0x34, // ID
            0x01, 0x00, // RD=1
            0x00, 0x01, // QDCOUNT=1
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        for label in name.split('.') {
            pkt.push(label.len() as u8);
            pkt.extend_from_slice(label.as_bytes());
        }
        pkt.push(0);
        pkt.extend_from_slice(&DNS_TYPE_A.to_be_bytes());
        pkt.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());
        pkt
    }

    #[test]
    fn parses_dns_query_resolves_local_and_builds_a_response() {
        let pkt = make_query("web.labnet");
        let q = parse_dns_query(&pkt).expect("valid query");
        assert_eq!(q.id, 0x1234);
        assert_eq!(q.qname, "web.labnet");
        assert_eq!(q.qtype, DNS_TYPE_A);
        assert_eq!(q.qclass, DNS_CLASS_IN);

        let records = vec![
            ("web".into(), Ipv4Addr::new(172, 25, 0, 2)),
            ("db".into(), Ipv4Addr::new(172, 25, 0, 3)),
        ];
        assert_eq!(
            resolve_local_name(&q.qname, "labnet", &records),
            Some(Ipv4Addr::new(172, 25, 0, 2))
        );
        assert_eq!(
            resolve_local_name("db", "labnet", &records),
            Some(Ipv4Addr::new(172, 25, 0, 3))
        );
        assert_eq!(resolve_local_name("unknown", "labnet", &records), None);

        let resp = build_a_response(
            &pkt,
            q.question_end,
            Ipv4Addr::new(172, 25, 0, 2),
            DEFAULT_TTL_SECS,
        );
        assert_eq!(&resp[0..2], &[0x12, 0x34]);
        assert_eq!(u16::from_be_bytes([resp[6], resp[7]]), 1); // ANCOUNT=1
        assert_eq!(&resp[resp.len() - 4..], &[172, 25, 0, 2]);

        let nx = build_nxdomain_response(&pkt, q.question_end);
        assert_eq!(nx[3] & 0x0F, 3); // RCODE=NXDOMAIN
    }

    #[test]
    fn parses_first_non_loopback_upstream_nameserver() {
        let conf = "# comment\nnameserver 127.0.0.53\nnameserver 8.8.8.8\n";
        assert_eq!(
            parse_upstream_nameserver(conf),
            Some(Ipv4Addr::new(8, 8, 8, 8))
        );
    }
}
