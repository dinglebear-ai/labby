//! Which machines this Labby has already, so that it neither offers one as a
//! new device nor sets it up again under another name.
//!
//! A machine is known by the installation ID of its Labby, once this Labby
//! signed in there; before that by its address or, for one that joined over the
//! relay and so has none here, by its name.

use std::collections::HashSet;
use std::net::{IpAddr, UdpSocket};
use std::time::Duration;

use futures::{StreamExt as _, stream};
use labby_agent_host::OwnerId;
use serde_json::{Value, json};

use super::{Devices, QUESTION_LIMIT, SETUP, State, labby_id};
use crate::dispatch::error::ToolError;

const NAME_LIMIT: Duration = Duration::from_secs(2);
/// How many hosts are looked up at the same time.
const AT_ONCE: usize = 16;

/// A Labby this one is linked with.
#[derive(Clone, Debug, Default)]
pub(in crate::dispatch::agent_host) struct Linked {
    pub(in crate::dispatch::agent_host) name: String,
    pub(in crate::dispatch::agent_host) installation: Option<String>,
    /// Where it was reached. A public address can be another machine's, which
    /// passes requests on, so only one with a port of its own counts.
    pub(in crate::dispatch::agent_host) url: Option<String>,
}

impl Linked {
    fn direct(&self) -> Option<(String, u16)> {
        let url = url::Url::parse(self.url.as_deref()?).ok()?;
        Some((
            url.host_str()?.trim_matches(['[', ']']).to_string(),
            url.port()?,
        ))
    }
}

/// Where SSH goes for a destination.
#[derive(Debug, Default, PartialEq, Eq)]
struct Route {
    host: String,
    /// Through another machine, where an address can mean something else.
    jumps: bool,
}

impl Route {
    /// What `ssh -G` prints.
    fn parse(lines: &[String]) -> Self {
        let mut route = Self::default();
        for line in lines {
            match line.split_once(' ') {
                Some(("hostname", host)) => route.host = host.to_string(),
                Some(("proxyjump" | "proxycommand", by)) => route.jumps |= by != "none",
                _ => {}
            }
        }
        route
    }
}

/// The first part of a host's name, or all of an address.
fn short(host: &str) -> String {
    let host = host.rsplit('@').next().unwrap_or(host);
    let name = if host.parse::<IpAddr>().is_ok() {
        host
    } else {
        host.split('.').next().unwrap_or(host)
    };
    name.to_ascii_lowercase()
}

async fn addresses(host: &str) -> HashSet<IpAddr> {
    let looked_up = tokio::time::timeout(NAME_LIMIT, tokio::net::lookup_host((host, 0))).await;
    match looked_up {
        Ok(Ok(found)) => found.map(|address| address.ip().to_canonical()).collect(),
        _ => HashSet::new(),
    }
}

/// Whether ADDRESS is one of this machine's: no other can be bound here.
fn is_own(address: &IpAddr) -> bool {
    address.is_loopback() || UdpSocket::bind((*address, 0)).is_ok()
}

impl Devices {
    async fn route(&self, host: &str) -> Route {
        Route::parse(&self.ssh.settings(host).await)
    }

    /// Those of HOSTS that OWNER can still add, LINKED being theirs.
    pub(in crate::dispatch::agent_host) async fn new_hosts(
        &self,
        owner: &OwnerId,
        hosts: Vec<String>,
        linked: &[Linked],
    ) -> Vec<String> {
        let devices: Vec<_> = {
            let devices = self.lock();
            let theirs = devices.iter().filter(|it| it.owner == owner.as_str());
            theirs
                .map(|it| (it.ssh.clone(), it.labby.clone()))
                .collect()
        };
        let names: HashSet<String> = linked.iter().map(|it| short(&it.name)).collect();
        let mut ids: HashSet<&str> = linked
            .iter()
            .filter_map(|it| it.installation.as_deref())
            .chain(devices.iter().filter_map(|(_, labby)| labby.as_deref()))
            .collect();
        let own = self.own_id().await;
        ids.extend(own.as_deref());
        let mut taken = HashSet::new();
        for (ssh, _) in &devices {
            let route = self.route(ssh).await;
            if !route.jumps {
                taken.extend(addresses(&route.host).await);
            }
        }
        for (host, _) in linked.iter().filter_map(Linked::direct) {
            taken.extend(addresses(&host).await);
        }
        // What signed in before showed which Labby it has.
        let seen = self.seen_labbys();
        let is_new = async |host: String| {
            let known = devices.iter().any(|(ssh, _)| *ssh == host)
                || names.contains(&short(&host))
                || seen
                    .get(&host)
                    .is_some_and(|found| found.iter().any(|id| ids.contains(id.as_str())));
            if known {
                return None;
            }
            let route = self.route(&host).await;
            if names.contains(&short(&route.host)) {
                return None;
            }
            if !route.jumps {
                let at = addresses(&route.host).await;
                if at.iter().any(|at| taken.contains(at) || is_own(at)) {
                    return None;
                }
            }
            Some(host)
        };
        stream::iter(hosts)
            .map(is_new)
            .buffered(AT_ONCE)
            .filter_map(async |host| host)
            .collect()
            .await
    }

    /// What this Labby has HOST as already, from the Labbys that are there:
    /// `{"as", "name"}`, where `as` is `this`, `linked` or `device`.
    pub(super) async fn known_as(
        &self,
        owner: &OwnerId,
        host: &str,
        linked: &[Linked],
    ) -> Result<Option<Value>, ToolError> {
        let mut found = Vec::new();
        self.setup(host, SETUP, &["labbys"], QUESTION_LIMIT, |line| {
            found.extend(line.strip_prefix("labby ").and_then(labby_id));
        })
        .await?;
        self.saw_labbys(host, found.clone());
        let is_there = |id: Option<&str>| id.is_some_and(|id| found.iter().any(|it| it == id));
        if is_there(self.own_id().await.as_deref()) {
            return Ok(Some(json!({ "as": "this" })));
        }
        // A device that borrows accounts is linked too, but is a device first.
        let devices = self.lock();
        let device = devices.iter().find(|device| {
            device.owner == owner.as_str()
                && device.state != State::Failed
                && is_there(device.labby.as_deref())
        });
        if let Some(device) = device {
            return Ok(Some(json!({ "as": "device", "name": device.name })));
        }
        let link = linked
            .iter()
            .find(|link| is_there(link.installation.as_deref()));
        Ok(link.map(|link| json!({ "as": "linked", "name": link.name })))
    }

    /// The installation ID of this Labby.
    async fn own_id(&self) -> Option<String> {
        let root = self.file.parent()?.parent()?;
        let id = tokio::fs::read_to_string(root.join("installation-id")).await;
        labby_id(&id.ok()?)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_route_is_where_ssh_goes() {
        let said = |lines: &[&str]| {
            let lines: Vec<_> = lines.iter().map(ToString::to_string).collect();
            Route::parse(&lines)
        };
        let direct = said(&["user me", "hostname 10.0.0.5", "port 22"]);
        assert_eq!((direct.host.as_str(), direct.jumps), ("10.0.0.5", false));
        assert!(said(&["hostname a", "proxyjump gate"]).jumps);
        assert!(!said(&["hostname a", "proxyjump none", "proxycommand none"]).jumps);
    }

    #[test]
    fn a_name_is_compared_without_its_domain_or_user() {
        for (host, name) in [
            ("Dev.example.com", "dev"),
            ("me@dev", "dev"),
            ("10.0.0.5", "10.0.0.5"),
            ("me@fd00::1", "fd00::1"),
        ] {
            assert_eq!(short(host), name);
        }
    }

    #[test]
    fn only_a_link_with_a_port_says_which_machine_it_is() {
        let at = |url: &str| {
            let link = Linked {
                url: Some(url.to_string()),
                ..Linked::default()
            };
            link.direct()
        };
        assert_eq!(
            at("http://10.0.0.5:8765/mcp"),
            Some(("10.0.0.5".into(), 8765))
        );
        // It can be a proxy on another machine.
        assert_eq!(at("https://labby.example.com/mcp"), None);
    }

    #[test]
    fn an_address_of_this_machine_is_its_own() {
        assert!(is_own(&"127.0.0.1".parse().unwrap()));
        // Set aside for documentation, so nobody has it.
        assert!(!is_own(&"203.0.113.1".parse().unwrap()));
    }
}
