//! "Copy details": a short plain-text account of why a host cannot be reached,
//! to send to whoever is helping. Never the key or a pairing code.

use std::fmt::Write;
use std::net::{Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use crate::{discover, net, VERSION};

/// What failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Subject {
    /// The message the user saw.
    pub problem: String,
    pub name: Option<String>,
    pub addresses: Vec<Ipv4Addr>,
    pub api_port: u16,
    pub pair_port: u16,
    /// How many hosts the Bonjour search is showing.
    pub found: usize,
}

/// Looks the name up again and tries both ports: takes some seconds.
pub fn build(subject: &Subject) -> String {
    let mut out = format!(
        "oMLX Client {VERSION} ({})\n{}\n\nHosts found on the network: {}\n",
        std::env::consts::OS,
        subject.problem,
        subject.found
    );
    let mut addresses = subject.addresses.clone();
    if let Some(name) = &subject.name {
        if name.parse::<Ipv4Addr>().is_err() {
            let system: Vec<Ipv4Addr> = (name.as_str(), 0)
                .to_socket_addrs()
                .into_iter()
                .flatten()
                .filter_map(|a| match a {
                    SocketAddr::V4(a) => Some(*a.ip()),
                    SocketAddr::V6(_) => None,
                })
                .collect();
            let _ = writeln!(out, "Name lookup of {name}: {}", list(&system));
            let mdns = discover::resolve(name);
            let _ = writeln!(out, "mDNS lookup of {name}: {}", list(&mdns));
            addresses.extend(system);
            addresses.extend(mdns);
        } else {
            addresses.extend(name.parse::<Ipv4Addr>());
        }
    }
    let mut tried = Vec::new();
    for ip in addresses {
        if tried.contains(&ip) || tried.len() == 6 {
            continue;
        }
        tried.push(ip);
        for port in [subject.api_port, subject.pair_port] {
            let _ = writeln!(
                out,
                "Connect to {ip}:{port}: {}",
                connect((ip, port).into())
            );
        }
    }
    if tried.is_empty() {
        out.push_str("No address to connect to.\n");
    }
    out.push_str("This PC's networks:\n");
    for a in net::adapters() {
        let _ = writeln!(out, "  {}/{} ({})", a.ip, a.prefix, a.name);
    }
    out
}

fn list(addresses: &[Ipv4Addr]) -> String {
    if addresses.is_empty() {
        return "no answer".into();
    }
    let all: Vec<String> = addresses.iter().map(Ipv4Addr::to_string).collect();
    all.join(", ")
}

fn connect(address: SocketAddr) -> String {
    let began = Instant::now();
    match TcpStream::connect_timeout(&address, Duration::from_secs(4)) {
        Ok(_) => format!("ok, {} ms", began.elapsed().as_millis()),
        Err(e) => format!("failed ({e})"),
    }
}
