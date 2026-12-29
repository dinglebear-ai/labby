//! What this machine and its networks offer: addresses to listen on, free
//! ports, its Tailscale network, and other machines Labby can reach.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use super::{SettingsChoice, add};
use crate::config::LabConfig;
use crate::proxy::tailscale::{TailscaleStatus, run_checked};

/// Ports tried after the usual one until enough are free.
const PORTS_TRIED: usize = 40;
const PORTS_OFFERED: usize = 4;
const LOOKUP: Duration = Duration::from_secs(2);

pub(in crate::dispatch) struct Tailnet {
    pub own_name: String,
    pub peers: Vec<Peer>,
}

pub(in crate::dispatch) struct Peer {
    pub name: String,
    pub address: IpAddr,
    pub online: bool,
    pub system: String,
}

/// This machine's Tailscale network; `None` when it has no Tailscale.
pub(in crate::dispatch) async fn tailnet() -> Result<Option<Tailnet>, String> {
    let executable = PathBuf::from("tailscale");
    if !on_path(&executable) {
        return Ok(None);
    }
    let status = run_checked(&executable, ["status", "--json"])
        .await
        .and_then(|raw| TailscaleStatus::parse(&raw))
        .map_err(|_| "Tailscale is installed here but did not answer.".to_owned())?;
    if status.require_online().is_err() {
        return Err("Tailscale is installed here but not connected.".to_owned());
    }
    let peers = status
        .peers()
        .filter_map(|peer| {
            Some(Peer {
                name: peer.short_name()?,
                address: peer.address()?,
                online: peer.online,
                system: peer.os.clone(),
            })
        })
        .collect();
    Ok(Some(Tailnet {
        own_name: status.dns_name().trim_end_matches('.').to_owned(),
        peers,
    }))
}

fn on_path(program: &std::path::Path) -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|directory| directory.join(program).is_file())
    })
}

/// Tailscale hands out addresses from 100.64.0.0/10.
pub(super) fn is_tailscale(address: IpAddr) -> bool {
    matches!(address, IpAddr::V4(address) if address.octets()[0] == 100 && address.octets()[1] & 0xc0 == 64)
}

/// The name this machine calls itself.
#[cfg(unix)]
pub(super) fn own_name() -> Option<String> {
    let name = rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .to_ascii_lowercase();
    (!name.is_empty() && name != "localhost").then_some(name)
}

#[cfg(not(unix))]
pub(super) fn own_name() -> Option<String> {
    std::env::var("COMPUTERNAME")
        .ok()
        .map(|name| name.to_ascii_lowercase())
}

/// Every address this machine has, with its network's name.
#[cfg(unix)]
pub(super) fn interfaces() -> Result<Vec<(String, IpAddr)>, String> {
    let listed = nix::ifaddrs::getifaddrs()
        .map_err(|_| "This machine's networks could not be listed.".to_owned())?;
    let mut found: Vec<(String, IpAddr)> = Vec::new();
    for interface in listed {
        let Some(address) = interface.address else {
            continue;
        };
        let address = if let Some(v4) = address.as_sockaddr_in() {
            IpAddr::V4(v4.ip())
        } else if let Some(v6) = address.as_sockaddr_in6() {
            // A link-local address means nothing without its network.
            if v6.ip().is_unicast_link_local() {
                continue;
            }
            IpAddr::V6(v6.ip())
        } else {
            continue;
        };
        if !found.iter().any(|(_, known)| *known == address) {
            found.push((interface.interface_name, address));
        }
    }
    Ok(found)
}

#[cfg(not(unix))]
pub(super) fn interfaces() -> Result<Vec<(String, IpAddr)>, String> {
    Err("This machine's networks cannot be listed on this system.".to_owned())
}

pub(super) fn listen_addresses(problem: &mut Option<String>) -> Vec<SettingsChoice> {
    const SCOPE: &str = "Who can connect";
    const NETWORK: &str = "One network only";
    let mut choices = vec![
        SettingsChoice::new("127.0.0.1", "This computer only")
            .detail("127.0.0.1")
            .group(SCOPE),
        SettingsChoice::new("0.0.0.0", "Every network")
            .detail("0.0.0.0: anyone on a network this machine is on")
            .group(SCOPE),
    ];
    match interfaces() {
        Ok(found) => {
            for (name, address) in found {
                if address.is_loopback() {
                    continue;
                }
                let label = if is_tailscale(address) {
                    "Tailscale only".to_owned()
                } else {
                    format!("Network {name}")
                };
                choices.push(
                    SettingsChoice::new(address.to_string(), label)
                        .detail(format!("{address} on {name}"))
                        .group(NETWORK),
                );
            }
        }
        Err(error) => *problem = Some(error),
    }
    choices
}

/// Whether nothing else on this machine uses `port`.
pub(super) async fn is_free(host: IpAddr, port: u16) -> bool {
    tokio::net::TcpListener::bind(SocketAddr::new(host, port))
        .await
        .is_ok()
}

/// The port in use, when there is one, and a few that are free.
pub(super) async fn ports(current: Option<u16>) -> Vec<SettingsChoice> {
    let mut choices: Vec<SettingsChoice> = current
        .map(|port| {
            let mut now = SettingsChoice::new(port, port.to_string()).detail("Set now");
            now.current = true;
            now
        })
        .into_iter()
        .collect();
    if current != Some(8765) && is_free(Ipv4Addr::LOCALHOST.into(), 8765).await {
        choices.push(
            SettingsChoice::new(8765, "8765")
                .detail("The usual one, free")
                .recommended(),
        );
    }
    for port in (8766..).take(PORTS_TRIED) {
        if choices.len() > PORTS_OFFERED {
            break;
        }
        if Some(port) != current && is_free(Ipv4Addr::LOCALHOST.into(), port).await {
            choices.push(SettingsChoice::new(port, port.to_string()).detail("Free"));
        }
    }
    choices
}

/// Names and numbers in a file laid out like /etc/passwd or /etc/group.
pub(super) fn accounts(text: &str) -> Vec<(String, u32)> {
    let mut found: Vec<(String, u32)> = text
        .lines()
        .filter_map(|line| {
            let mut parts = line.split(':');
            let name = parts.next().filter(|name| !name.is_empty())?;
            Some((name.to_owned(), parts.nth(1)?.parse().ok()?))
        })
        .collect();
    // People and services made here have high numbers and come first.
    found.sort_by_key(|(_, id)| std::cmp::Reverse(*id));
    found
}

pub(super) fn people_of(file: &str, problem: &mut Option<String>) -> Vec<SettingsChoice> {
    match std::fs::read_to_string(file) {
        Ok(text) => accounts(&text)
            .into_iter()
            .map(|(name, id)| SettingsChoice::new(id, name).detail(format!("Number {id}")))
            .collect(),
        Err(_) => {
            *problem = Some("The accounts of this machine could not be listed.".to_owned());
            Vec::new()
        }
    }
}

/// Programs that servers waiting to be added start, and those on this machine
/// whose name starts with what was typed.
pub(super) fn programs(config: &LabConfig, query: Option<&str>) -> Vec<SettingsChoice> {
    let mut choices = Vec::new();
    for upstream in &config.upstream_pending {
        if let Some(command) = &upstream.command {
            add(
                &mut choices,
                SettingsChoice::new(command.clone(), command.clone()).detail(format!(
                    "Starts {}, which waits for your yes",
                    upstream.name
                )),
            );
        }
    }
    let Some(typed) = query.filter(|typed| !typed.is_empty()) else {
        return choices;
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    for directory in std::env::split_paths(&path) {
        for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
            if let Ok(name) = entry.file_name().into_string()
                && name.starts_with(typed)
                && entry.path().is_file()
            {
                let place = entry.path().display().to_string();
                add(
                    &mut choices,
                    SettingsChoice::new(name.clone(), name).detail(place),
                );
            }
        }
    }
    choices.sort_by_key(|choice| choice.label.len());
    choices
}

/// Machines Labby could reach. With `by_address` the value is the Tailscale
/// address, which is what a sign-in relay connects to; otherwise the name.
pub(super) async fn reachable(
    config: &LabConfig,
    by_address: bool,
    problem: &mut Option<String>,
) -> Vec<SettingsChoice> {
    let mut choices = Vec::new();
    match tailnet().await {
        Ok(Some(tailnet)) => {
            for peer in tailnet.peers {
                let value = if by_address {
                    peer.address.to_string()
                } else {
                    peer.name.clone()
                };
                let seen = if peer.online { "online" } else { "offline now" };
                add(
                    &mut choices,
                    SettingsChoice::new(value, peer.name)
                        .detail(format!("{}, {}, {seen}", peer.address, peer.system))
                        .group("On your Tailscale network"),
                );
            }
        }
        Ok(None) => {
            *problem = Some(
                "Tailscale does not run where Labby does, so its machines are not listed."
                    .to_owned(),
            );
        }
        Err(error) => *problem = Some(error),
    }
    #[cfg(feature = "gateway")]
    for host in labby_gateway::gateway::ssh_hosts().unwrap_or_default() {
        named(&mut choices, &host, "In Labby's SSH settings", by_address).await;
    }
    for upstream in &config.upstream {
        let host = upstream
            .url
            .as_deref()
            .and_then(|url| url::Url::parse(url).ok())
            .and_then(|url| url.host_str().map(str::to_owned));
        if let Some(host) = host
            && (host.parse::<IpAddr>().is_ok_and(is_tailscale) || host.ends_with(".ts.net"))
        {
            named(&mut choices, &host, "Runs one of your servers", by_address).await;
        }
    }
    choices
}

async fn named(
    choices: &mut Vec<SettingsChoice>,
    host: &str,
    group: &'static str,
    by_address: bool,
) {
    let label = host
        .split('.')
        .next()
        .filter(|_| host.parse::<IpAddr>().is_err());
    let label = label.unwrap_or(host).to_owned();
    if !by_address {
        add(
            choices,
            SettingsChoice::new(host, label).detail(host).group(group),
        );
        return;
    }
    let looked_up = tokio::time::timeout(LOOKUP, tokio::net::lookup_host((host, 0))).await;
    let Ok(Ok(addresses)) = looked_up else {
        return;
    };
    if let Some(address) = addresses
        .map(|found| found.ip())
        .find(|ip| is_tailscale(*ip))
    {
        add(
            choices,
            SettingsChoice::new(address.to_string(), label)
                .detail(address.to_string())
                .group(group),
        );
    }
}
