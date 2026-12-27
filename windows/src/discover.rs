//! mDNS: list hosts that advertise `_omlx._tcp`, and resolve `.local` names.
//! Finding a host never pairs with it; the key only comes from a pairing code.

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use mdns_sd::{HostnameResolutionEvent, ServiceDaemon, ServiceEvent};

const SERVICE: &str = "_omlx._tcp.local.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host {
    pub name: String,
    pub address: String,
}

/// Browse for `duration`, reporting the list each time it changes.
pub fn find(duration: Duration, mut report: impl FnMut(Vec<Host>)) -> Result<(), String> {
    let daemon = ServiceDaemon::new().map_err(|e| e.to_string())?;
    let events = daemon.browse(SERVICE).map_err(|e| e.to_string())?;
    let deadline = Instant::now() + duration;
    let mut found: BTreeMap<String, String> = BTreeMap::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Ok(event) = events.recv_timeout(left) else {
            break;
        };
        match event {
            ServiceEvent::ServiceResolved(s) => {
                let host = s.get_hostname().trim_end_matches('.');
                found.insert(s.fullname.clone(), format!("{host}:{}", s.get_port()));
            }
            ServiceEvent::ServiceRemoved(_, fullname) => {
                found.remove(&fullname);
            }
            _ => continue,
        }
        report(
            found
                .iter()
                .map(|(full, address)| Host {
                    name: instance_name(full),
                    address: address.clone(),
                })
                .collect(),
        );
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

pub fn resolve_ipv4(host: &str) -> Option<Ipv4Addr> {
    if !host.to_ascii_lowercase().ends_with(".local") {
        return None;
    }
    let daemon = ServiceDaemon::new().ok()?;
    let events = daemon
        .resolve_hostname(&format!("{host}."), Some(3000))
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut answer = None;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match events.recv_timeout(left) {
            Ok(HostnameResolutionEvent::AddressesFound(_, addresses)) => {
                answer = addresses.iter().find_map(|a| match a.to_ip_addr() {
                    std::net::IpAddr::V4(v4) if !v4.is_loopback() => Some(v4),
                    _ => None,
                });
                if answer.is_some() {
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
