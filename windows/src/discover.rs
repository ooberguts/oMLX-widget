//! mDNS: list hosts that advertise `_omlx._tcp`, and resolve `.local` names.
//! Finding a host never pairs with it; that takes Allow on the host, or its
//! pairing code.

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use mdns_sd::{HostnameResolutionEvent, ServiceDaemon, ServiceEvent};

use crate::net;

const SERVICE: &str = "_omlx._tcp.local.";
/// A browse asks less and less often, and does not see adapters added since.
const ROUND: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host {
    pub name: String,
    /// The `.local` name, empty if unknown.
    pub hostname: String,
    /// The port of the models API.
    pub port: u16,
    /// Best first.
    pub addresses: Vec<Ipv4Addr>,
}

/// Browse until `stop` is set, reporting the list each time it changes.
pub fn browse(stop: &AtomicBool, mut report: impl FnMut(Result<Vec<Host>, String>)) {
    // by full name, with the round each was last seen in
    let mut found: BTreeMap<String, (u64, Host)> = BTreeMap::new();
    for round in 0.. {
        if let Err(e) = browse_round(stop, round, &mut found, &mut report) {
            report(Err(e));
        }
        let before = found.len();
        // a host that stays silent for a whole round has gone
        found.retain(|_, (seen, _)| *seen >= round);
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if found.len() != before {
            report(Ok(list(&found)));
        }
    }
}

fn list(found: &BTreeMap<String, (u64, Host)>) -> Vec<Host> {
    found.values().map(|(_, h)| h.clone()).collect()
}

fn browse_round(
    stop: &AtomicBool,
    round: u64,
    found: &mut BTreeMap<String, (u64, Host)>,
    report: &mut impl FnMut(Result<Vec<Host>, String>),
) -> Result<(), String> {
    let deadline = Instant::now() + ROUND;
    let running = || !stop.load(Ordering::Relaxed) && Instant::now() < deadline;
    let session = ServiceDaemon::new().and_then(|d| d.browse(SERVICE).map(|e| (d, e)));
    let (daemon, events) = match session {
        Ok(s) => s,
        Err(e) => {
            // wait out the round rather than spin
            report(Err(e.to_string()));
            while running() {
                std::thread::sleep(Duration::from_millis(100));
            }
            return Ok(());
        }
    };
    let adapters = net::adapters();
    while running() {
        let Ok(event) = events.recv_timeout(Duration::from_millis(200)) else {
            continue;
        };
        match event {
            ServiceEvent::ServiceResolved(s) => {
                let hostname = s.get_hostname().trim_end_matches('.');
                let hostname = net::parse_address(hostname).map(|(h, _)| h);
                let mut addresses: BTreeSet<Ipv4Addr> = s.get_addresses_v4().into_iter().collect();
                if let Some((seen, old)) = found.get(&s.fullname) {
                    // one answer per adapter may arrive
                    if *seen == round {
                        addresses.extend(&old.addresses);
                    }
                }
                let host = Host {
                    name: net::clean_name(&instance_name(&s.fullname)),
                    hostname: hostname.unwrap_or_default(),
                    port: s.get_port(),
                    addresses: net::order(addresses, &adapters),
                };
                found.insert(s.fullname.clone(), (round, host));
            }
            ServiceEvent::ServiceRemoved(_, fullname) => {
                found.remove(&fullname);
            }
            _ => continue,
        }
        report(Ok(list(found)));
    }
    let _ = daemon.shutdown();
    Ok(())
}

fn instance_name(fullname: &str) -> String {
    fullname
        .strip_suffix(SERVICE)
        .unwrap_or(fullname)
        .trim_end_matches('.')
        .replace("\\.", ".")
        .replace("\\\\", "\\")
}

/// Ask mDNS for a `.local` name; empty if nothing usable answered in time.
pub fn resolve(host: &str) -> Vec<Ipv4Addr> {
    if !host.to_ascii_lowercase().ends_with(".local") {
        return Vec::new();
    }
    let Ok(daemon) = ServiceDaemon::new() else {
        return Vec::new();
    };
    let Ok(events) = daemon.resolve_hostname(&format!("{host}."), Some(2000)) else {
        return Vec::new();
    };
    let deadline = Instant::now() + Duration::from_millis(2500);
    let adapters = net::adapters();
    let mut answer = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match events.recv_timeout(left) {
            Ok(HostnameResolutionEvent::AddressesFound(_, addresses)) => {
                let v4 = addresses.iter().filter_map(|a| match a.to_ip_addr() {
                    std::net::IpAddr::V4(v4) => Some(v4),
                    _ => None,
                });
                answer = net::order(v4, &adapters);
                if !answer.is_empty() {
                    break;
                }
            }
            Ok(HostnameResolutionEvent::SearchTimeout(_)) | Err(_) => break,
            Ok(_) => {}
        }
    }
    let _ = daemon.shutdown();
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_instance_name() {
        assert_eq!(instance_name("Mac mini._omlx._tcp.local."), "Mac mini");
        assert_eq!(instance_name("v2\\.0._omlx._tcp.local."), "v2.0");
    }
}
