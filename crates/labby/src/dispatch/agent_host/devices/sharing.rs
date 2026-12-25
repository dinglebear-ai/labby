//! Lets a device borrow the accounts its owner shares here, over the relay
//! ([`crate::dispatch::agent_host::relay`]).
//!
//! SSH goes from this Labby to the device and is there while a chat is open.
//! Borrowing needs the other direction, also between chats, so the device
//! joins this Labby as any other machine would; only the code is handed over
//! through SSH instead of by a person. It joins to borrow and nothing else:
//! its chats keep opening over SSH, and it opens no other machine's.

use labby_agent_host::OwnerId;
use labby_agent_host::accounts::{Machine, MadeBy};
use serde_json::{Value, json};

use super::super::SERVICE;
use super::super::relay::Relay;
use super::{Devices, failed};
use crate::dispatch::error::ToolError;

/// Let OWNER's device NAME borrow, reaching this Labby at URL or at its own
/// public address.
pub(in crate::dispatch::agent_host) async fn start(
    devices: &Devices,
    relay: &Relay,
    owner: &OwnerId,
    made_by: Option<MadeBy>,
    name: &str,
    url: Option<&str>,
) -> Result<Value, ToolError> {
    // Two at once would void each other's code.
    let _one = devices.sharing.lock().await;
    let labby = devices.only_theirs(owner, name)?;
    let before = relay.machine(owner, name).await?;
    if before.as_ref().is_some_and(|it| it.installation != labby) {
        return Err(ToolError::Conflict {
            message: format!(
                "another machine joined this Labby as `{name}`: remove it first with agent_host.relay.remove, or add the device under another name"
            ),
            existing_id: name.to_string(),
        });
    }
    if let Some(before) = &before
        && relay.hub.is_connected(&before.id)
    {
        return Ok(view(relay, before));
    }
    let invite = relay.code_for(owner, name, made_by, url).await?;
    let joined = match devices.join(owner, name, &invite).await {
        // The device can be removed, or this turned off, while it joins.
        Ok(()) => match relay.machine(owner, name).await {
            Ok(Some(machine))
                if machine.installation == labby
                    && devices
                        .only_theirs(owner, name)
                        .is_ok_and(|now| now == labby) =>
            {
                Ok(machine)
            }
            Ok(_) => Err(failed(
                "device_join_failed",
                format!("`{name}` was removed or changed while it joined: try again"),
            )),
            Err(error) => Err(error),
        },
        Err(error) => Err(error),
    };
    match joined {
        Ok(machine) => {
            tracing::info!(
                service = SERVICE,
                event = "device.share",
                outcome = "started",
                device = name,
                "a device can borrow the accounts shared here"
            );
            Ok(view(relay, &machine))
        }
        Err(error) => {
            tracing::warn!(
                service = SERVICE,
                event = "device.share",
                outcome = "failed",
                device = name,
                kind = error.kind(),
                "a device cannot borrow the accounts shared here"
            );
            // A device that borrowed already and only did not answer now goes on.
            // It can have joined again, when just its answer was lost.
            let same = relay.machine(owner, name).await;
            let same = matches!(same, Ok(Some(machine)) if machine.installation == labby);
            let left = if before.is_some() && same && devices.has_alone(owner, name, &labby) {
                relay.withdraw_code(owner, name).await
            } else {
                // Whatever has the name now came in with this code.
                let reason = "it could not be let in to borrow accounts";
                end(relay, owner, name, None, reason).await.map(|_| ())
            };
            if let Err(left) = left {
                tracing::error!(
                    service = SERVICE,
                    event = "device.share",
                    outcome = "not_undone",
                    device = name,
                    kind = left.kind(),
                    "a device that failed to join may still be a joined machine; see agent_host.relay.status"
                );
            }
            Err(error)
        }
    }
}

/// End what [`start`] began: the device's code, its key and all it has open.
/// LABBY is the installation there and REASON is for the log; a machine of the same name that is another
/// one stays. Returns whether the device was borrowing.
pub(in crate::dispatch::agent_host) async fn stop(
    relay: &Relay,
    owner: &OwnerId,
    name: &str,
    labby: Option<&str>,
    reason: &str,
) -> Result<bool, ToolError> {
    let Some(labby) = labby else {
        return Ok(false);
    };
    let machine = relay.machine(owner, name).await?;
    if machine.is_some_and(|it| it.installation != labby) {
        return Ok(false);
    }
    end(relay, owner, name, Some(labby), reason).await
}

/// With LABBY, only when the machine is that installation.
async fn end(
    relay: &Relay,
    owner: &OwnerId,
    name: &str,
    labby: Option<&str>,
    reason: &str,
) -> Result<bool, ToolError> {
    // First, or the device could still join after this looked.
    relay.withdraw_code(owner, name).await?;
    let machine = relay.machine(owner, name).await?;
    match machine.filter(|it| labby.is_none_or(|labby| it.installation == labby)) {
        Some(machine) => relay.hub.remove_joined(&machine, reason).await,
        None => Ok(false),
    }
}

/// End the borrowing of every device that somebody else here added since: both
/// are one user there, so the other one could use the accounts.
pub(in crate::dispatch::agent_host) async fn end_for_two(devices: &Devices, relay: &Relay) {
    let reason = "somebody else here added the same machine, and could use the accounts there";
    for (owner, name, labby) in devices.of_two() {
        match stop(relay, &owner, &name, Some(&labby), reason).await {
            Ok(false) => {}
            Ok(true) => tracing::warn!(
                service = SERVICE,
                event = "device.share",
                outcome = "ended",
                device = name,
                reason,
                "a device cannot borrow accounts any more"
            ),
            Err(error) => tracing::error!(
                service = SERVICE,
                event = "device.share",
                outcome = "not_ended",
                device = name,
                kind = error.kind(),
                "a device of two people may still borrow the accounts of one; see agent_host.relay.status"
            ),
        }
    }
}

/// Say in LIST, the answer of `agent_host.devices.list`, which devices borrow.
pub(in crate::dispatch::agent_host) async fn describe(
    devices: &Devices,
    relay: &Relay,
    owner: &OwnerId,
    list: &mut Value,
) -> Result<(), ToolError> {
    let labbys = devices.labbys(owner);
    let machines = relay.machines(owner).await?;
    for device in list["devices"].as_array_mut().into_iter().flatten() {
        let name = device["name"].as_str().unwrap_or_default();
        let machine = machines
            .iter()
            .find(|it| it.name == name && labbys.get(name) == Some(&it.installation));
        if let Some(machine) = machine {
            device["sharing"] = view(relay, machine)["sharing"].take();
        }
    }
    Ok(())
}

fn view(relay: &Relay, machine: &Machine) -> Value {
    json!({ "name": machine.name, "sharing": {
        "connected": relay.hub.is_connected(&machine.id),
        "seen_at": machine.seen_at,
        "loans": machine.loans,
    } })
}
