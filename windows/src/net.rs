//! This PC's network adapters, which of a host's addresses are worth trying, and
//! text from the network made safe to show.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adapter {
    pub name: String,
    pub ip: Ipv4Addr,
    pub prefix: u8,
}

/// The IPv4 adapters that are up, without loopback and link-local ones.
pub fn adapters() -> Vec<Adapter> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| {
            matches!(
                i.oper_status,
                if_addrs::IfOperStatus::Up | if_addrs::IfOperStatus::Unknown
            )
        })
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(a) if usable(a.ip) => Some(Adapter {
                name: clean_name(&i.name),
                ip: a.ip,
                prefix: u32::from(a.netmask).count_ones() as u8,
            }),
            _ => None,
        })
        .collect()
}

fn usable(ip: Ipv4Addr) -> bool {
    !(ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast())
}

fn mask(prefix: u8) -> u32 {
    u32::MAX
        .checked_shl(32 - u32::from(prefix.min(32)))
        .unwrap_or(0)
}

fn same_subnet(a: &Adapter, ip: Ipv4Addr) -> bool {
    a.prefix > 0 && u32::from(a.ip) & mask(a.prefix) == u32::from(ip) & mask(a.prefix)
}

/// The addresses worth trying, those on one of this PC's subnets first.
pub fn order(addresses: impl IntoIterator<Item = Ipv4Addr>, adapters: &[Adapter]) -> Vec<Ipv4Addr> {
    let mut seen = BTreeSet::new();
    let mut out: Vec<Ipv4Addr> = addresses
        .into_iter()
        .filter(|ip| usable(*ip) && seen.insert(*ip))
        .collect();
    out.sort_by_key(|ip| !adapters.iter().any(|a| same_subnet(a, *ip)));
    out
}

/// What "Search harder" asks: the private subnets this PC is on, no more than the
/// /24 around its own address on each. Public and VPN-style ranges are left alone.
pub fn sweep_targets(adapters: &[Adapter]) -> Vec<Ipv4Addr> {
    let own: BTreeSet<Ipv4Addr> = adapters.iter().map(|a| a.ip).collect();
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for a in adapters.iter().filter(|a| a.ip.is_private()) {
        let mask = mask(a.prefix.max(24));
        let first = u32::from(a.ip) & mask;
        // the network and broadcast addresses are not hosts
        for n in first + 1..first | !mask {
            let ip = Ipv4Addr::from(n);
            if !own.contains(&ip) && seen.insert(ip) {
                out.push(ip);
            }
        }
    }
    out
}

/// The system's answer and, for a name mDNS can know, mDNS's too: a VPN or DNS
/// server may answer wrongly for `.local`.
pub fn resolve(host: &str) -> Vec<Ipv4Addr> {
    if let Ok(ip) = host.parse() {
        return vec![ip];
    }
    let mut found: Vec<Ipv4Addr> = (host, 0)
        .to_socket_addrs()
        .into_iter()
        .flatten()
        .filter_map(|a| match a.ip() {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) => None,
        })
        .collect();
    let local = if host.contains('.') {
        host.to_string()
    } else {
        format!("{host}.local")
    };
    found.extend(crate::discover::resolve(&local));
    order(found, &adapters())
}

/// A typed address: an IPv4 address or host name, optionally `:port`.
pub fn parse_address(text: &str) -> Option<(String, Option<u16>)> {
    let text = text.trim();
    let (host, port) = match text.split_once(':') {
        Some((host, port)) => {
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (host, Some(port.parse::<u16>().ok().filter(|p| *p > 0)?))
        }
        None => (text, None),
    };
    let allowed = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_');
    if host.is_empty() || host.len() > 253 || !host.bytes().all(allowed) {
        return None;
    }
    // a key pasted by mistake must not go out as a name to look up
    if port.is_none() && !host.contains('.') && host.len() > 32 {
        return None;
    }
    let numeric = host.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    if numeric && host.parse::<Ipv4Addr>().is_err() {
        return None;
    }
    Some((host.to_string(), port))
}

const MAX_NAME: usize = 40;

/// Names arrive from the network: drop control, bidirectional and other invisible
/// formatting characters, and keep them short.
pub fn clean_name(text: &str) -> String {
    let hidden = |c: char| {
        c.is_control()
            || matches!(c,
                '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
                | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
    };
    let kept: String = text.chars().filter(|c| !hidden(*c)).collect();
    let short: String = kept.trim().chars().take(MAX_NAME).collect();
    short.trim_end().to_string()
}
