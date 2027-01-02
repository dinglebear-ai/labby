//! Machines Labby installs itself on over SSH, and whose agent host it opens.
//!
//! The one thing done beforehand is that this Labby's OS user can sign in to
//! the machine with an SSH key (see `docs/design/AGENT_HOST_DEVICES.md`).
//! Installing, removing and every connection go through the system `ssh`
//! (`ssh`); the Labby there listens on loopback only. The key is already a
//! full shell there, so no other credential is stored: each connection reads
//! that Labby's own token and forgets it.
//!
//! A device belongs to whoever added it. Its chats there are one owner's, the
//! static token's, so another person here must not open them through it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, Limited};
use labby_agent_host::host::Rights;
use labby_agent_host::{OwnerId, SecretValue};
use labby_gateway::upstream::agent_host_peer::peer_limits;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::process::Child;
use tokio::sync::OnceCell;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest as _};
use tokio_util::sync::CancellationToken;

use super::SERVICE;
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{optional_str, require_str};
use downloads::{Downloads, PLATFORMS, Parcel};
use hosts::Linked;
use ssh::{Ssh, failed, quoted};

mod downloads;
pub(super) mod hosts;
pub(super) mod sharing;
pub(crate) mod ssh;

/// Installs or removes Labby on the machine it runs on, reads its token, or
/// downloads what a device needs.
const SETUP: &str = include_str!("../../../../../scripts/device-setup.sh");
/// The same with this Labby's own installer, so a device need not trust one it
/// downloads.
const INSTALL: &str = concat!(
    "labby_installer() {\ncat <<'LABBY_INSTALLER_ENDS'\n",
    include_str!("../../../../../scripts/install.sh"),
    "\nLABBY_INSTALLER_ENDS\n}\n",
    include_str!("../../../../../scripts/device-setup.sh"),
);
/// Take Labby's program or a kit there. The setup script moves it on, or
/// deletes it.
const TAKE_LABBY: &str =
    "umask 077 && mkdir -p \"$HOME/.labby-device\" && cat >\"$HOME/.labby-device/.sent-labby\"";
const TAKE_KIT: &str =
    "umask 077 && mkdir -p \"$HOME/.labby-device\" && cat >\"$HOME/.labby-device/.sent-kit\"";
/// What the setup script takes in place of a digest: to say whether it is
/// missing there, or to have the device download it.
const ASK: &str = "ask";
const FETCH: &str = "fetch";
const VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));
const LATEST: &str = "latest";
/// Where the releases of this Labby's version are.
const CHANNEL: &str = if env!("CARGO_PKG_VERSION_PRE").is_empty() {
    "stable"
} else {
    "dev"
};
/// What its `error` lines can say (`docs/design/AGENT_HOST_DEVICES.md`).
const SETUP_ERRORS: [&str; 5] = [
    "unsupported",
    "missing_tool",
    "download_failed",
    "service_failed",
    "not_ready",
];

/// Enough to download Labby, Node and the adapters, or to send them.
const INSTALL_LIMIT: Duration = Duration::from_mins(60);
const REMOVE_LIMIT: Duration = Duration::from_mins(3);
const QUESTION_LIMIT: Duration = Duration::from_secs(30);
/// Longer than a device waits for Claude to take a sign-in code.
const CALL_LIMIT: Duration = Duration::from_secs(90);
/// How old an answer gets before `list` asks the device again. One that is away
/// is asked after twice as long each time, up to the second.
const ASK_AGAIN: Duration = Duration::from_secs(15);
const LONGEST_WAIT: Duration = Duration::from_secs(60);
/// How long `list` still shows an answer once it is time to ask again.
const SHOWN_FOR: Duration = Duration::from_secs(60);
/// After this many failures in a row, chats are refused at once until the next
/// try is due.
const AWAY_AFTER: u32 = 3;
/// The header in which a Labby says that whoever asked it to open this one's
/// agent host may not answer an agent's question for good. It only ever takes
/// that right away.
pub const ONCE: &str = "x-labby-answers-once";
const MAX_ANSWER: usize = 4 << 20;
/// The most characters kept of what a device says went wrong.
const MAX_MESSAGE: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Installing,
    Ready,
    Removing,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Failure {
    kind: String,
    message: String,
}

/// Where the Labby on a device is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Place {
    version: String,
    port: u16,
    home: String,
}

/// What the setup script came to on a device.
enum SetUp {
    /// Where its Labby is, and its ID.
    Ready(Place, Option<String>),
    /// What it lacks, for a device of this platform.
    Wants {
        platform: &'static str,
        labby: bool,
        kit: bool,
    },
    /// No release is this Labby's version, or it lacks what a device needs.
    Unreleased,
    /// The program that was sent does not run there.
    Unusable,
}

/// One machine, as kept in `devices.json`. It holds no secret.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Device {
    owner: String,
    name: String,
    ssh: String,
    /// The installation ID of the Labby there: one machine can have more than
    /// one name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    labby: Option<String>,
    state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    place: Option<Place>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<Failure>,
    /// What only this process knows.
    #[serde(skip)]
    live: Live,
}

#[derive(Clone, Debug, Default)]
struct Live {
    step: Option<String>,
    /// Why the device downloads something itself.
    note: Option<String>,
    seen: Option<Seen>,
    checking: bool,
    /// Ends the open connections when the device is removed.
    gone: CancellationToken,
}

/// How the device last answered.
#[derive(Clone, Debug)]
struct Seen {
    /// When this was kept. What began before it says nothing newer.
    at: Instant,
    /// When it is worth asking again.
    again: Instant,
    /// Why it did not answer, and how often in a row.
    away: Option<(Failure, u32)>,
}

impl Seen {
    fn new(before: Option<&Self>, answer: Result<(), &ToolError>) -> Self {
        let at = Instant::now();
        let failures = before
            .and_then(|seen| seen.away.as_ref())
            .map_or(0, |(_, n)| *n);
        let Err(error) = answer else {
            return Self {
                at,
                again: at + ASK_AGAIN,
                away: None,
            };
        };
        let wait = ASK_AGAIN
            .saturating_mul(1 << failures.min(8))
            .min(LONGEST_WAIT);
        Self {
            at,
            // Not all of them at once when the network is back.
            again: at + wait + crate::proxy::oauth::bounded_jitter(wait / 4),
            away: Some((Failure::new(error), failures.saturating_add(1))),
        }
    }
}

impl Device {
    fn view(&self) -> Value {
        let mut view = json!({ "name": self.name, "ssh": self.ssh, "state": self.state });
        if let Some(step) = &self.live.step {
            view["step"] = json!(step);
        }
        if let Some(note) = &self.live.note {
            view["note"] = json!(note);
        }
        if let Some(error) = &self.error {
            view["error"] = json!(error);
        }
        if let Some(place) = &self.place {
            view["version"] = json!(place.version);
        }
        if self.state == State::Ready
            && let Some(seen) = &self.live.seen
            && seen.again + SHOWN_FOR >= Instant::now()
        {
            view["online"] = json!(seen.away.is_none());
            if let Some((why, _)) = &seen.away {
                view["error"] = json!(why);
            }
        }
        view
    }

    fn is(&self, owner: &OwnerId, name: &str) -> bool {
        self.owner == owner.as_str() && self.name == name
    }

    /// Whether a device reached as HOST, with Labby ID there, is this machine.
    fn is_at(&self, host: &str, id: Option<&str>) -> bool {
        self.ssh == host || (id.is_some() && self.labby.as_deref() == id)
    }

    /// Whether another of DEVICES is this machine: somebody else here may use
    /// the same Labby there.
    fn is_shared(&self, devices: &[Self]) -> bool {
        devices.iter().any(|other| {
            other.is_at(&self.ssh, self.labby.as_deref())
                && !(other.owner == self.owner && other.name == self.name)
        })
    }
}

/// Whether another person here added the machine of DEVICE too.
fn is_somebody_elses_too(devices: &[Device], device: &Device) -> bool {
    devices.iter().any(|other| {
        other.owner != device.owner && other.is_at(&device.ssh, device.labby.as_deref())
    })
}

/// The installation's devices.
#[derive(Clone, Debug)]
pub struct Devices {
    file: PathBuf,
    ssh: Ssh,
    /// The program of this Labby.
    program: PathBuf,
    /// What devices need, downloaded here once.
    downloads: Downloads,
    devices: Arc<Mutex<Vec<Device>>>,
    /// The installation IDs last found on each host that was checked.
    found: Arc<Mutex<HashMap<String, Vec<String>>>>,
    /// Held while a device joins the relay.
    sharing: Arc<tokio::sync::Mutex<()>>,
    /// Told when the setup of a device is over.
    set_up: tokio::sync::watch::Sender<()>,
}

/// A device's agent host, open. Dropping it closes the connection.
pub struct OpenDevice {
    /// The device's `/v1/agent-host`.
    pub socket:
        WebSocketStream<tokio::io::Join<tokio::process::ChildStdout, tokio::process::ChildStdin>>,
    /// Cancelled when the device is removed here.
    pub gone: CancellationToken,
    /// The `ssh` that carries it.
    pub ssh: Child,
}

/// The installation's devices, read once from `<root>/agent-host/`.
pub async fn installation_devices() -> Result<Devices, ToolError> {
    static DEVICES: OnceCell<Devices> = OnceCell::const_new();
    DEVICES
        .get_or_try_init(|| async {
            tokio::task::spawn_blocking(|| {
                let paths = crate::installation::InstallationPaths::resolve()
                    .map_err(super::open_failed)?;
                Devices::open(&paths.root().join("agent-host"), "ssh".into())
                    .map_err(super::open_failed)
            })
            .await
            .map_err(super::open_failed)?
        })
        .await
        .cloned()
}

impl Devices {
    pub(super) fn open(directory: &Path, program: PathBuf) -> std::io::Result<Self> {
        let file = directory.join("devices.json");
        let mut devices: Vec<Device> = match crate::installation::secure_file::read_private(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        for device in &mut devices {
            let again = match device.state {
                State::Installing => "add",
                State::Removing => "remove",
                State::Ready | State::Failed => continue,
            };
            device.state = State::Failed;
            device.error = Some(Failure {
                kind: "device_interrupted".to_string(),
                message: format!("Labby restarted before it was done: {again} the device again"),
            });
        }
        Ok(Self {
            file,
            ssh: Ssh {
                program,
                known_hosts: ssh::known_hosts(directory),
            },
            program: own_program()?,
            downloads: Downloads::open(directory.join("device-downloads")),
            devices: Arc::new(Mutex::new(devices)),
            found: Arc::default(),
            sharing: Arc::default(),
            set_up: tokio::sync::watch::Sender::default(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Device>> {
        self.devices.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn seen_labbys(&self) -> HashMap<String, Vec<String>> {
        let found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
        found.clone()
    }

    fn saw_labbys(&self, host: &str, labbys: Vec<String>) {
        let mut found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
        // Typed hosts are few; this only bounds what a script could do.
        if found.len() >= 1000 {
            found.clear();
        }
        found.insert(host.to_string(), labbys);
    }

    fn save(&self, devices: &[Device]) -> Result<(), ToolError> {
        let bytes = serde_json::to_vec_pretty(devices)
            .map_err(|error| ToolError::internal_message(error.to_string()))?;
        crate::installation::secure_file::replace_journal(&self.file, &bytes).map_err(|error| {
            ToolError::internal_message(format!("the devices could not be saved: {error}"))
        })
    }

    /// WORK writes a file, which must not hold up what else this thread runs.
    async fn write<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Self) -> Result<T, ToolError> + Send + 'static,
    ) -> Result<T, ToolError> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || work(&this))
            .await
            .map_err(|error| ToolError::internal_message(error.to_string()))?
    }

    /// Change one device, if it is still there, and keep the change.
    fn change(&self, owner: &OwnerId, name: &str, change: impl FnOnce(&mut Device)) {
        let mut devices = self.lock();
        if let Some(device) = devices.iter_mut().find(|device| device.is(owner, name)) {
            change(device);
            if let Err(error) = self.save(&devices) {
                tracing::error!(service = SERVICE, device = name, %error, "a device's state was not saved");
            }
        }
    }

    fn find(&self, owner: &OwnerId, name: &str) -> Option<Device> {
        let devices = self.lock();
        devices
            .iter()
            .find(|device| device.is(owner, name))
            .cloned()
    }

    /// Whether OWNER has a device called NAME.
    pub fn has(&self, owner: &OwnerId, name: &str) -> bool {
        self.find(owner, name).is_some()
    }

    /// Run one of the `agent_host.devices.*` actions. TAKEN says whether a
    /// linked Labby has a name already, and LINKED which Labbys are OWNER's.
    pub(super) async fn dispatch(
        &self,
        owner: &OwnerId,
        action: &str,
        params: &Value,
        linked: &[Linked],
        taken: impl AsyncFnOnce(&str) -> bool,
    ) -> Result<Value, ToolError> {
        match action {
            "agent_host.devices.check" => self.check(owner, destination(params)?, linked).await,
            "agent_host.devices.hosts" => {
                let hosts = labby_gateway::gateway::ssh_hosts()?;
                Ok(json!({ "hosts": self.new_hosts(owner, hosts, linked).await }))
            }
            "agent_host.devices.list" => Ok(self.list(owner)),
            "agent_host.devices.add" => {
                let name = require_str(params, "name")?;
                if !valid_name(name) {
                    return Err(ToolError::InvalidParam {
                        message: "a device's name is 1 to 64 lower case letters, digits, `-` and `_`, starting with a letter or digit".into(),
                        param: "name".into(),
                    });
                }
                if taken(name).await {
                    return Err(in_use(name, "a linked server"));
                }
                let host = destination(params)?;
                let confirmed = optional_str(params, "host_key_fingerprint")?;
                self.add(owner, name, host, confirmed).await
            }
            "agent_host.devices.remove" => {
                let forget = match params.get("forget") {
                    None | Some(Value::Null) => false,
                    Some(Value::Bool(forget)) => *forget,
                    Some(_) => {
                        return Err(ToolError::InvalidParam {
                            message: "forget is true or false".into(),
                            param: "forget".into(),
                        });
                    }
                };
                let (owner, name) = (owner.clone(), require_str(params, "name")?.to_string());
                self.write(move |this| this.remove(&owner, &name, forget))
                    .await
            }
            unknown => Err(super::unknown_action(unknown)),
        }
    }

    /// What HOST is, whether this Labby can sign in to it and whether OWNER has
    /// it already, LINKED being theirs.
    async fn check(
        &self,
        owner: &OwnerId,
        host: &str,
        linked: &[Linked],
    ) -> Result<Value, ToolError> {
        let mut said = Vec::new();
        let asked = self
            .ssh
            .run(
                host,
                "uname -s; uname -m; id -un\n",
                &[],
                QUESTION_LIMIT,
                |line| {
                    said.push(line.to_string());
                },
            )
            .await;
        match asked {
            Ok(()) => {
                let mut said = said.into_iter();
                let (os, arch, user) = (said.next(), said.next(), said.next());
                let mut answer = json!({ "host_key": { "known": true }, "signed_in": true,
                    "os": os, "arch": arch, "user": user });
                // Only a help: a machine that cannot say it can still be added.
                if let Ok(Some(known)) = self.known_as(owner, host, linked).await {
                    answer["already"] = known;
                }
                Ok(answer)
            }
            Err(error) if error.kind() == ssh::SIGN_IN_REFUSED => {
                Ok(json!({ "host_key": { "known": true }, "signed_in": false }))
            }
            Err(error) if error.kind() == ssh::HOST_KEY_UNKNOWN => {
                let key = self.ssh.offered_key(host).await?;
                Ok(json!({ "signed_in": false, "host_key": {
                    "known": false, "type": key.kind, "fingerprint": key.fingerprint } }))
            }
            Err(error) => Err(error),
        }
    }

    /// Sign in to HOST, first keeping its key if CONFIRMED is its fingerprint.
    /// Returns the ID of a Labby installed there before.
    async fn reach(
        &self,
        host: &str,
        confirmed: Option<&str>,
    ) -> Result<Option<String>, ToolError> {
        let ask = async || {
            let mut id = None;
            let script = "cat \"$HOME/.labby-device/installation-id\" 2>/dev/null; exit 0\n";
            self.ssh
                .run(host, script, &[], QUESTION_LIMIT, |line| {
                    id = labby_id(line);
                })
                .await?;
            Ok::<_, ToolError>(id)
        };
        match (ask().await, confirmed) {
            (Err(error), Some(confirmed)) if error.kind() == ssh::HOST_KEY_UNKNOWN => {
                let key = self.ssh.offered_key(host).await?;
                if key.fingerprint != confirmed {
                    return Err(ToolError::InvalidParam {
                        message: format!(
                            "`{host}` offers a host key with another fingerprint than the one confirmed: check it again"
                        ),
                        param: "host_key_fingerprint".into(),
                    });
                }
                let fingerprint = key.fingerprint.clone();
                self.write(move |this| {
                    // One at a time, or one of two keys is lost.
                    let _devices = this.lock();
                    this.ssh.trust(&key).map_err(|error| {
                        ToolError::internal_message(format!(
                            "the host key could not be kept: {error}"
                        ))
                    })
                })
                .await?;
                tracing::info!(
                    service = SERVICE,
                    host,
                    fingerprint,
                    "trusted a device's host key"
                );
                ask().await
            }
            (answer, _) => answer,
        }
    }

    async fn add(
        &self,
        owner: &OwnerId,
        name: &str,
        host: &str,
        confirmed: Option<&str>,
    ) -> Result<Value, ToolError> {
        self.free(owner, name, host)?;
        let labby = self.reach(host, confirmed).await?;
        let device = Device {
            owner: owner.as_str().to_string(),
            name: name.to_string(),
            ssh: host.to_string(),
            labby,
            state: State::Installing,
            place: None,
            error: None,
            live: Live::default(),
        };
        let (new, by) = (device.clone(), owner.clone());
        self.write(move |this| {
            let mut devices = this.lock();
            // Somebody may have added it while this Labby signed in.
            check_free(&devices, &by, &new.name, &new.ssh)?;
            if devices.iter().any(|device| {
                device.state == State::Removing && device.is_at(&new.ssh, new.labby.as_deref())
            }) {
                return Err(ToolError::Conflict {
                    message: format!(
                        "Labby is just being removed from `{}`: add it when that is done",
                        new.ssh
                    ),
                    existing_id: new.name,
                });
            }
            let mut next = devices.clone();
            next.retain(|device| !device.is(&by, &new.name));
            next.push(new);
            this.save(&next)?;
            *devices = next;
            Ok(())
        })
        .await?;
        tracing::info!(service = SERVICE, device = name, host, "adding a device");
        let (this, owner) = (self.clone(), owner.clone());
        let (name, host) = (name.to_string(), host.to_string());
        drop(tokio::spawn(async move {
            let installed = this.install(&owner, &name, &host).await;
            tracing::info!(
                service = SERVICE,
                device = name,
                host,
                kind = installed.as_ref().err().map(ToolError::kind),
                "a device was added or failed"
            );
            let done = this.write(move |this| {
                this.change(&owner, &name, |device| match installed {
                    Ok((place, labby)) => {
                        device.live.step = None;
                        device.live.note = None;
                        device.state = State::Ready;
                        device.place = Some(place);
                        device.labby = labby;
                    }
                    Err(error) => device.fail(&error),
                });
                Ok(())
            });
            drop(done.await);
            this.set_up.send_replace(());
        }));
        Ok(device.view())
    }

    fn free(&self, owner: &OwnerId, name: &str, host: &str) -> Result<(), ToolError> {
        check_free(&self.lock(), owner, name, host)
    }

    /// Where the Labby on HOST is once it runs, and its ID.
    async fn install(
        &self,
        owner: &OwnerId,
        name: &str,
        host: &str,
    ) -> Result<(Place, Option<String>), ToolError> {
        // Only send the portable host setting. Commands, paths, credentials
        // and the device's operating limits belong to that machine.
        let acp_v2 = tokio::task::spawn_blocking(|| {
            crate::config::load_toml(&crate::config::toml_candidates()?)
                .map(|config| config.agent_host.acp_v2)
        })
        .await
        .map_err(super::unavailable)?
        .map_err(super::unavailable)?;
        let acp_v2 = if acp_v2 { "true" } else { "false" };
        let mut version = VERSION;
        let (mut labby, mut kit) = (ASK.to_string(), ASK.to_string());
        // Not once it did not run there.
        let mut own = true;
        // It asks, and then has what it asked for: at most so for this very
        // program, for the release of its version and for the last one.
        for _ in 0..6 {
            let args = ["install", version, CHANNEL, acp_v2, &labby, &kit];
            match self.set_up_with(owner, name, host, &args).await? {
                SetUp::Ready(place, id) => {
                    // Its service runs; this is the way chats will reach it.
                    self.answers(host, &place).await?;
                    return Ok((place, id));
                }
                SetUp::Wants {
                    platform,
                    labby: wants_labby,
                    kit: wants_kit,
                } => {
                    let device = (owner, name, host);
                    self.step(device, "downloads");
                    let mut program = None;
                    if wants_labby {
                        match self.labby_for(platform, version, own).await {
                            Ok(Some((of, parcel))) => {
                                version = of;
                                program = Some(parcel);
                            }
                            Ok(None) => break,
                            Err(error) => {
                                self.left_to_it(device, &error);
                                labby = FETCH.to_string();
                            }
                        }
                    }
                    let mut parcel = None;
                    if wants_kit {
                        match self.downloads.kit(platform).await {
                            Ok(made) => parcel = Some(made),
                            Err(error) => {
                                self.left_to_it(device, &error);
                                kit = FETCH.to_string();
                            }
                        }
                    }
                    if let Some(program) = program {
                        self.step(device, "sending");
                        labby = self.send(host, TAKE_LABBY, program, true).await?;
                    }
                    if let Some(parcel) = parcel {
                        self.step(device, "sending");
                        kit = self.send(host, TAKE_KIT, parcel, false).await?;
                    }
                }
                // Built on a newer system, perhaps, than the release was.
                SetUp::Unusable if own && version != LATEST => {
                    tracing::info!(
                        service = SERVICE,
                        device = name,
                        host,
                        "this Labby's program does not run on a device: it gets the released one"
                    );
                    own = false;
                    (labby, kit) = (ASK.to_string(), ASK.to_string());
                }
                SetUp::Unusable => {
                    return Err(failed(
                        "device_unsupported",
                        format!(
                            "Labby does not run on `{host}`; its system libraries may be too old"
                        ),
                    ));
                }
                SetUp::Unreleased if version != LATEST => {
                    tracing::info!(
                        service = SERVICE,
                        device = name,
                        host,
                        version,
                        "this version of Labby has no release for a device: it gets the last one"
                    );
                    version = LATEST;
                    (labby, kit) = (ASK.to_string(), ASK.to_string());
                }
                SetUp::Unreleased => break,
            }
        }
        Err(failed(
            "device_unsupported",
            format!("Labby {VERSION} has no release that `{host}` can use"),
        ))
    }

    /// Labby for a device of PLATFORM, and its version: this very program where
    /// that runs there and OWN allows it, or else the release of VERSION or the
    /// last one.
    async fn labby_for(
        &self,
        platform: &str,
        version: &'static str,
        own: bool,
    ) -> Result<Option<(&'static str, Parcel)>, ToolError> {
        if own && version != LATEST && own_platform() == Some(platform) {
            let program = self.program.clone();
            let own = tokio::task::spawn_blocking(move || Parcel::open(&program))
                .await
                .map_err(|error| ToolError::internal_message(error.to_string()))?
                .map_err(|error| {
                    ToolError::internal_message(format!(
                        "this Labby could not read its program: {error}"
                    ))
                })?;
            return Ok(Some((version, own)));
        }
        for version in [version, LATEST] {
            let release = self.downloads.labby(version, platform).await?;
            if let Some(release) = release {
                return Ok(Some((version, release)));
            }
        }
        Ok(None)
    }

    /// Put PARCEL on HOST, for `install` with the digest this returns.
    async fn send(
        &self,
        host: &str,
        take: &str,
        parcel: Parcel,
        compress: bool,
    ) -> Result<String, ToolError> {
        let file = tokio::fs::File::from_std(parcel.file);
        let file = tokio::io::BufReader::with_capacity(1 << 20, file);
        self.ssh
            .send(host, take, file, compress, INSTALL_LIMIT)
            .await?;
        Ok(parcel.digest)
    }

    /// This Labby could not get something for a device, so the device
    /// downloads it. The person is told why.
    fn left_to_it(&self, (owner, name, host): (&OwnerId, &str, &str), error: &ToolError) {
        let why = Failure::new(error);
        tracing::warn!(
            service = SERVICE,
            device = name,
            host,
            kind = why.kind,
            error = why.message,
            "this Labby could not download what a device needs: the device does"
        );
        let mut devices = self.lock();
        if let Some(device) = devices.iter_mut().find(|device| device.is(owner, name)) {
            device.live.note = Some(format!(
                "The device downloads some of it itself, because this Labby could not: {}",
                why.message
            ));
        }
    }

    /// Show that the setup of a device is at STEP.
    fn step(&self, (owner, name, host): (&OwnerId, &str, &str), step: &str) {
        let mut devices = self.lock();
        if let Some(device) = devices.iter_mut().find(|device| device.is(owner, name)) {
            let step: String = step.chars().take(32).collect();
            let now = &mut device.live.step;
            // The script checks the device each time it is run there.
            if now.as_ref() == Some(&step) || (step == "checking" && now.is_some()) {
                return;
            }
            tracing::info!(
                service = SERVICE,
                device = name,
                host,
                step,
                "setting up a device"
            );
            *now = Some(step);
        }
    }

    /// Run `install` of the setup script on HOST, OWNER's device NAME.
    async fn set_up_with(
        &self,
        owner: &OwnerId,
        name: &str,
        host: &str,
        args: &[&str],
    ) -> Result<SetUp, ToolError> {
        let mut place = None;
        let mut lacks = None;
        let done = self
            .setup(host, INSTALL, args, INSTALL_LIMIT, |line| {
                if let Some(step) = line.strip_prefix("step ") {
                    self.step((owner, name, host), step);
                } else if let Some(ready) = line.strip_prefix("ready ") {
                    place = Place::parse(ready);
                } else if let Some(wants) = line.strip_prefix("wants ") {
                    lacks = SetUp::wants(wants);
                } else if line.starts_with("unreleased ") {
                    lacks = Some(SetUp::Unreleased);
                } else if line.starts_with("unusable ") {
                    lacks = Some(SetUp::Unusable);
                }
            })
            .await;
        if let Some(lacks) = lacks {
            return Ok(lacks);
        }
        done?;
        let (place, labby) = place.ok_or_else(|| {
            failed(
                "device_not_ready",
                format!("`{host}` did not say where its Labby is"),
            )
        })?;
        Ok(SetUp::Ready(place, labby))
    }

    /// Run the setup script, with its own error in place of `ssh`'s.
    async fn setup(
        &self,
        host: &str,
        script: &str,
        args: &[&str],
        limit: Duration,
        mut line: impl FnMut(&str),
    ) -> Result<(), ToolError> {
        let mut said = None;
        let done = self
            .ssh
            .run(host, script, args, limit, |text| match said_error(text) {
                Some(error) => said = Some(error),
                None => line(text),
            })
            .await;
        match (done, said) {
            (Err(_), Some(error)) => Err(error),
            (done, _) => done,
        }
    }

    fn list(&self, owner: &OwnerId) -> Value {
        let mut devices = self.lock();
        let mut views = Vec::new();
        for device in devices.iter_mut().filter(|d| d.owner == owner.as_str()) {
            let due = device
                .live
                .seen
                .as_ref()
                .is_none_or(|seen| seen.again <= Instant::now());
            if device.state == State::Ready && due && !device.live.checking {
                device.live.checking = true;
                let (this, device) = (self.clone(), device.clone());
                drop(tokio::spawn(async move { this.look(&device).await }));
            }
            views.push(device.view());
        }
        json!({ "devices": views, "downloads": self.downloads.view() })
    }

    /// See whether DEVICE answers, for the next `list`.
    async fn look(&self, device: &Device) {
        if let Some(place) = &device.place {
            let started = Instant::now();
            let answer = self.answers(&device.ssh, place).await;
            self.saw(device, started, answer.as_ref().copied());
        }
        if let Some(device) = device.still_in(&mut self.lock()) {
            device.live.checking = false;
        }
    }

    /// Keep how DEVICE answered what STARTED then, and log when that changed.
    fn saw(&self, device: &Device, started: Instant, answer: Result<(), &ToolError>) {
        let mut devices = self.lock();
        let Some(device) = device.still_in(&mut devices) else {
            return;
        };
        let before = device.live.seen.as_ref();
        // Tries that overlap are one: they fail together.
        if before.is_some_and(|seen| started < seen.at) {
            return;
        }
        let was_away = before.map(|seen| seen.away.is_some());
        device.live.seen = Some(Seen::new(before, answer));
        let (name, host) = (&device.name, &device.ssh);
        match answer {
            Ok(()) if was_away != Some(false) => {
                tracing::info!(service = SERVICE, device = name, host, "a device is online");
            }
            Err(error) if was_away != Some(true) => {
                tracing::warn!(
                    service = SERVICE,
                    device = name,
                    host,
                    kind = error.kind(),
                    error = Failure::new(error).message,
                    "a device is away"
                );
            }
            _ => {}
        }
    }

    /// Keep how a request to DEVICE went, as far as that says whether the
    /// machine is there: one that refuses a request is.
    fn asked<T>(&self, device: &Device, started: Instant, answer: &Result<T, ToolError>) {
        match answer {
            Ok(_) => self.saw(device, started, Ok(())),
            Err(error) if ssh::not_reached(error) => self.saw(device, started, Err(error)),
            Err(_) => {}
        }
    }

    fn remove(&self, owner: &OwnerId, name: &str, forget: bool) -> Result<Value, ToolError> {
        let mut devices = self.lock();
        let mut device = devices
            .iter()
            .find(|device| device.is(owner, name))
            .cloned()
            .ok_or_else(|| unknown(name))?;
        if matches!(device.state, State::Installing | State::Removing) {
            return Err(ToolError::Conflict {
                message: format!(
                    "`{name}` is still being set up or removed: wait until that is done"
                ),
                existing_id: name.to_string(),
            });
        }
        let shared = device.is_shared(&devices);
        let mut next = devices.clone();
        if forget || shared {
            next.retain(|device| !device.is(owner, name));
        } else if let Some(device) = next.iter_mut().find(|device| device.is(owner, name)) {
            device.state = State::Removing;
            device.error = None;
            device.live.step = None;
        }
        self.save(&next)?;
        *devices = next;
        drop(devices);
        device.live.gone.cancel();
        tracing::info!(
            service = SERVICE,
            device = name,
            host = device.ssh,
            forget,
            shared,
            "removing a device"
        );
        device.state = State::Removing;
        device.error = None;
        let view = device.view();
        if !forget && !shared {
            let (this, owner) = (self.clone(), owner.clone());
            drop(tokio::spawn(async move {
                this.uninstall(&owner, &device).await
            }));
        }
        Ok(view)
    }

    async fn uninstall(&self, owner: &OwnerId, device: &Device) {
        let removed = match self.is_last(owner, device).await {
            Ok(true) => {
                self.setup(&device.ssh, SETUP, &["remove"], REMOVE_LIMIT, |_| {})
                    .await
            }
            Ok(false) => Ok(()),
            Err(error) => Err(error),
        };
        tracing::info!(
            service = SERVICE,
            device = device.name,
            host = device.ssh,
            kind = removed.as_ref().err().map(ToolError::kind),
            "a device was removed or failed"
        );
        let (owner, name) = (owner.clone(), device.name.clone());
        let done = self.write(move |this| {
            if let Err(error) = removed {
                this.change(&owner, &name, |device| device.fail(&error));
                return Ok(());
            }
            let mut devices = this.lock();
            devices.retain(|other| !other.is(&owner, &name));
            this.save(&devices)
        });
        if let Err(error) = done.await {
            tracing::error!(service = SERVICE, device = device.name, %error, "a removed device was not forgotten");
        }
    }

    /// The devices of OWNER that Labby is installed on.
    pub fn names(&self, owner: &OwnerId) -> Vec<String> {
        let devices = self.lock();
        let theirs = devices.iter().filter(|device| {
            device.owner == owner.as_str() && device.state == State::Ready && device.place.is_some()
        });
        theirs.map(|device| device.name.clone()).collect()
    }

    /// Whether no other device here is the machine of DEVICE, which is being
    /// removed; if one is, only the record of DEVICE goes. The machine says which
    /// one it is: a setup that failed did not learn that, and another SSH name
    /// can have worked since.
    async fn is_last(&self, owner: &OwnerId, device: &Device) -> Result<bool, ToolError> {
        let id = self.reach(&device.ssh, None).await?;
        let mut devices = self.lock();
        // A first setup knows its machine only at its end.
        if device.labby.is_none()
            && devices
                .iter()
                .any(|other| other.state == State::Installing && other.labby.is_none())
        {
            return Err(ToolError::Conflict {
                message: "another device is being set up, which can be the same machine: remove this one when that is done".into(),
                existing_id: device.name.clone(),
            });
        }
        let Some(kept) = devices
            .iter_mut()
            .find(|other| other.is(owner, &device.name))
        else {
            return Ok(false);
        };
        // An `add` of the same machine waits for this from here on.
        kept.labby = id.or(kept.labby.take());
        let kept = kept.clone();
        let shared = kept.is_shared(&devices);
        if shared {
            // At once, or two that go together each leave the Labby to the other.
            devices.retain(|other| !other.is(owner, &device.name));
        }
        Ok(!shared)
    }

    /// OWNER's device NAME, once its Labby is there.
    fn ready(&self, owner: &OwnerId, name: &str) -> Result<(Device, Place), ToolError> {
        let mut devices = self.lock();
        let device = devices
            .iter_mut()
            .find(|device| device.is(owner, name))
            .ok_or_else(|| unknown(name))?;
        match (&device.state, &device.place) {
            (State::Ready, Some(place)) => {
                if let Some(seen) = &mut device.live.seen
                    && let Some((why, failures)) = &seen.away
                    && *failures >= AWAY_AFTER
                {
                    let now = Instant::now();
                    if let Some(wait) = seen.again.checked_duration_since(now) {
                        return Err(failed(
                            &why.kind,
                            format!(
                                "{} (failed {failures} times in a row; it is tried again in {} seconds)",
                                why.message,
                                wait.as_secs() + 1
                            ),
                        ));
                    }
                    // This one tries it; the others wait for what it finds.
                    seen.again = now + ASK_AGAIN;
                }
                Ok((device.clone(), place.clone()))
            }
            _ => Err(failed(
                "device_not_ready",
                format!("`{name}` is not set up: see agent_host.devices.list"),
            )),
        }
    }

    /// The token the Labby at PLACE takes, once its own user has the port.
    async fn token(&self, host: &str, place: &Place) -> Result<SecretValue, ToolError> {
        let (home, port) = (quoted(&place.home), place.port.to_string());
        let mut token = None;
        self.setup(
            host,
            SETUP,
            &["token", &home, &port],
            QUESTION_LIMIT,
            |line| {
                token = line.strip_prefix("token ").map(SecretValue::new);
            },
        )
        .await?;
        token
            .filter(|token| !token.expose().is_empty())
            .ok_or_else(|| {
                failed(
                    "device_not_ready",
                    format!("the Labby on `{host}` has no token"),
                )
            })
    }

    /// Open the agent host of OWNER's device NAME.
    /// `rights` are those of who asks, for its agents' questions.
    pub async fn open_socket(
        &self,
        owner: &OwnerId,
        name: &str,
        rights: Rights,
    ) -> Result<OpenDevice, ToolError> {
        let (device, place) = self.ready(owner, name)?;
        let started = Instant::now();
        let opened = self.open_ready(&device, &place, rights).await;
        self.asked(&device, started, &opened);
        opened.inspect_err(|error| {
            tracing::warn!(
                service = SERVICE,
                device = name,
                kind = error.kind(),
                error = Failure::new(error).message,
                "a device's agent host did not open"
            );
        })
    }

    async fn open_ready(
        &self,
        device: &Device,
        place: &Place,
        rights: Rights,
    ) -> Result<OpenDevice, ToolError> {
        let (name, host) = (&device.name, &device.ssh);
        let token = self.token(host, place).await?;
        let mut request = format!("ws://127.0.0.1:{}/v1/agent-host", place.port)
            .into_client_request()
            .map_err(|error| ToolError::internal_message(error.to_string()))?;
        request
            .headers_mut()
            .insert(axum::http::header::AUTHORIZATION, bearer(host, &token)?);
        if rights == Rights::Once {
            let yes = axum::http::HeaderValue::from_static("1");
            request.headers_mut().insert(ONCE, yes);
        }
        let tunnel = self.ssh.tunnel(host, place.port)?;
        let opening = tokio_tungstenite::client_async_with_config(
            request,
            tunnel.stream,
            Some(peer_limits()),
        );
        match tokio::time::timeout(QUESTION_LIMIT, opening).await {
            Ok(Ok((socket, _))) => {
                tracing::info!(
                    service = SERVICE,
                    device = name,
                    host,
                    "opened a device's agent host"
                );
                Ok(OpenDevice {
                    socket,
                    gone: device.live.gone.clone(),
                    ssh: tunnel.ssh,
                })
            }
            Ok(Err(tungstenite::Error::Http(response))) => Err(refused(name, response.status())),
            Err(_) => Err(too_slow(host, QUESTION_LIMIT)),
            Ok(Err(_)) => Err(ssh::tunnel_refusal(host, tunnel.ssh).await),
        }
    }

    /// Hand an action on accounts or stored chats to the agent host of OWNER's
    /// device NAME.
    pub async fn call(
        &self,
        owner: &OwnerId,
        name: &str,
        action: &str,
        params: &Value,
    ) -> Result<(axum::http::StatusCode, Value), ToolError> {
        // Its own devices and links are not this Labby's to change.
        if ![
            "agent_host.accounts.",
            "agent_host.chats.",
            super::activity::PREFIX,
        ]
        .iter()
        .any(|taken| action.starts_with(taken))
        {
            return Err(ToolError::InvalidParam {
                message: "a device takes only the agent_host.accounts, agent_host.chats and agent_host.activity actions"
                    .into(),
                param: "action".into(),
            });
        }
        let (device, place) = self.ready(owner, name)?;
        let started = Instant::now();
        let answer = self.call_ready(&device, &place, action, params).await;
        self.asked(&device, started, &answer);
        answer
    }

    /// Have the Labby on OWNER's device NAME join this one. The code goes in the
    /// request's body, through the tunnel: never on a command line, in a log or
    /// in `devices.json`.
    pub(super) async fn join(
        &self,
        owner: &OwnerId,
        name: &str,
        params: &Value,
    ) -> Result<(), ToolError> {
        let (device, place) = self.ready(owner, name)?;
        let started = Instant::now();
        let answer = self
            .call_ready(&device, &place, "agent_host.relay.join", params)
            .await;
        self.asked(&device, started, &answer);
        let (status, body) = answer?;
        if status.is_success() {
            return Ok(());
        }
        let said = |key: &str| body[key].as_str().unwrap_or_default();
        if said("kind") == "unknown_action" {
            return Err(failed(
                "device_outdated",
                format!(
                    "the Labby on `{name}` ({}) is too old to borrow accounts: update it, then try again",
                    place.version
                ),
            ));
        }
        let why: String = said("message").chars().take(MAX_MESSAGE).collect();
        Err(failed(
            "device_join_failed",
            if why.is_empty() {
                format!(
                    "the Labby on `{name}` did not join this one (HTTP {})",
                    status.as_u16()
                )
            } else {
                format!("the Labby on `{name}` did not join this one: {why}")
            },
        ))
    }

    /// The installation ID of the Labby on OWNER's device NAME, if it is ready
    /// and nobody else here has that machine: all of them are one owner there,
    /// so each could use what the others share with it.
    fn only_theirs(&self, owner: &OwnerId, name: &str) -> Result<String, ToolError> {
        let (device, _) = self.ready(owner, name)?;
        if is_somebody_elses_too(&self.lock(), &device) {
            return Err(ToolError::Conflict {
                message: format!(
                    "`{name}` is a device of somebody else here too, who could use your accounts there: share no accounts with it"
                ),
                existing_id: name.to_string(),
            });
        }
        device.labby.ok_or_else(|| {
            failed(
                "device_outdated",
                format!("the Labby on `{name}` did not say which installation it is: remove the device and add it again"),
            )
        })
    }

    /// The installation ID of the Labby on each of OWNER's devices, by name.
    pub(super) fn labbys(&self, owner: &OwnerId) -> HashMap<String, String> {
        self.lock()
            .iter()
            .filter(|device| device.owner == owner.as_str())
            .filter_map(|device| Some((device.name.clone(), device.labby.clone()?)))
            .collect()
    }

    /// Whether OWNER still has the device NAME with the Labby LABBY on it, and
    /// nobody else here does. Unlike [`Self::only_theirs`], also while it is away.
    fn has_alone(&self, owner: &OwnerId, name: &str, labby: &str) -> bool {
        let devices = self.lock();
        devices.iter().any(|device| {
            device.is(owner, name)
                && device.state != State::Removing
                && device.labby.as_deref() == Some(labby)
                && !is_somebody_elses_too(&devices, device)
        })
    }

    /// Returns once the setup of OWNER's device NAME is over, well or not.
    pub(super) async fn settled(&self, owner: &OwnerId, name: &str) {
        let mut set_up = self.set_up.subscribe();
        while self
            .find(owner, name)
            .is_some_and(|device| device.state == State::Installing)
            && set_up.changed().await.is_ok()
        {}
    }

    /// The devices two people here added, each with its owner, its name and the
    /// installation ID of its Labby.
    pub(super) fn of_two(&self) -> Vec<(OwnerId, String, String)> {
        let devices = self.lock();
        devices
            .iter()
            .filter(|device| is_somebody_elses_too(&devices, device))
            .filter_map(|device| {
                let owner = OwnerId::new(device.owner.clone());
                Some((owner, device.name.clone(), device.labby.clone()?))
            })
            .collect()
    }

    async fn call_ready(
        &self,
        device: &Device,
        place: &Place,
        action: &str,
        params: &Value,
    ) -> Result<(axum::http::StatusCode, Value), ToolError> {
        let name = &device.name;
        let token = self.token(&device.ssh, place).await?;
        let body = json!({ "action": action, "params": params }).to_string();
        let request = axum::http::Request::post("/v1/agent-host")
            .header(
                axum::http::header::AUTHORIZATION,
                bearer(&device.ssh, &token)?,
            )
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(body)));
        let (status, body) = self.http(&device.ssh, place, request, CALL_LIMIT).await?;
        // Said of this Labby's sign-in there, not of the caller's here.
        if matches!(status.as_u16(), 401 | 403) {
            return Err(refused(name, status));
        }
        let body = serde_json::from_slice(&body).map_err(|_| refused(name, status))?;
        Ok((status, body))
    }

    /// Whether the Labby at PLACE answers through SSH.
    async fn answers(&self, host: &str, place: &Place) -> Result<(), ToolError> {
        let request = axum::http::Request::get("/health").body(Full::default());
        let (status, _) = self.http(host, place, request, QUESTION_LIMIT).await?;
        if status.is_success() {
            Ok(())
        } else {
            Err(refused(host, status))
        }
    }

    async fn http(
        &self,
        host: &str,
        place: &Place,
        request: axum::http::Result<axum::http::Request<Full<Bytes>>>,
        limit: Duration,
    ) -> Result<(axum::http::StatusCode, Bytes), ToolError> {
        let mut request =
            request.map_err(|error| ToolError::internal_message(error.to_string()))?;
        let authority = axum::http::HeaderValue::from_str(&format!("127.0.0.1:{}", place.port))
            .map_err(|error| ToolError::internal_message(error.to_string()))?;
        request
            .headers_mut()
            .insert(axum::http::header::HOST, authority);
        let tunnel = self.ssh.tunnel(host, place.port)?;
        let stream = hyper_util::rt::TokioIo::new(tunnel.stream);
        let asking = async {
            let (mut sender, connection) =
                hyper::client::conn::http1::handshake(stream).await.ok()?;
            let answer = async {
                let response = sender.send_request(request).await.ok()?;
                let status = response.status();
                let body = Limited::new(response.into_body(), MAX_ANSWER);
                Some((status, body.collect().await.ok()?.to_bytes()))
            };
            tokio::pin!(answer);
            tokio::select! {
                answer = &mut answer => answer,
                // The connection can end with the last of the answer read.
                _ = connection => answer.await,
            }
        };
        match tokio::time::timeout(limit, asking).await {
            Ok(Some(answer)) => Ok(answer),
            Err(_) => Err(too_slow(host, limit)),
            Ok(None) => Err(ssh::tunnel_refusal(host, tunnel.ssh).await),
        }
    }
}

impl Device {
    /// This device in DEVICES, unless it was removed since, even if another
    /// has its name now.
    fn still_in<'a>(&self, devices: &'a mut [Device]) -> Option<&'a mut Device> {
        if self.live.gone.is_cancelled() {
            return None;
        }
        devices
            .iter_mut()
            .find(|device| device.owner == self.owner && device.name == self.name)
    }

    fn fail(&mut self, error: &ToolError) {
        self.state = State::Failed;
        self.error = Some(Failure::new(error));
    }
}

impl Failure {
    fn new(error: &ToolError) -> Self {
        Self {
            kind: error.kind().to_string(),
            message: error.user_message().chars().take(MAX_MESSAGE).collect(),
        }
    }
}

impl SetUp {
    /// `PLATFORM labby kit`, with only what is missing there.
    fn wants(line: &str) -> Option<Self> {
        let mut words = line.split(' ');
        let said = words.next()?;
        let platform = PLATFORMS.into_iter().find(|known| *known == said)?;
        let (mut labby, mut kit) = (false, false);
        for word in words {
            match word {
                "labby" => labby = true,
                "kit" => kit = true,
                _ => return None,
            }
        }
        (labby || kit).then_some(Self::Wants {
            platform,
            labby,
            kit,
        })
    }
}

/// What an `error KIND MESSAGE` line of the setup script says.
fn said_error(line: &str) -> Option<ToolError> {
    let (kind, message) = line.strip_prefix("error ")?.split_once(' ')?;
    SETUP_ERRORS
        .contains(&kind)
        .then(|| failed(&format!("device_{kind}"), message))
}

impl Place {
    /// `VERSION PORT ID LABBY_HOME`, with the ID beside the place; only the
    /// last can hold a space.
    fn parse(line: &str) -> Option<(Self, Option<String>)> {
        let mut words = line.splitn(4, ' ');
        let (version, port) = (words.next()?, words.next()?);
        let (id, home) = (words.next()?, words.next()?);
        (home.starts_with('/') && home.len() <= 4096 && !home.contains(char::is_control))
            .then_some(())?;
        let place = Self {
            version: version.chars().take(64).collect(),
            port: port.parse().ok().filter(|port| *port != 0)?,
            home: home.to_string(),
        };
        Some((place, labby_id(id)))
    }
}

/// An installation ID as a device says it; `-` stands for none.
fn labby_id(said: &str) -> Option<String> {
    let id = said.trim();
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    (id != "-" && (1..=64).contains(&id.len()) && id.chars().all(plain)).then(|| id.to_string())
}

/// The program this process runs, also once an update has replaced its file.
fn own_program() -> std::io::Result<PathBuf> {
    if cfg!(target_os = "linux") {
        return Ok("/proc/self/exe".into());
    }
    std::env::current_exe()
}

/// The devices that can run this very program, as the setup script calls them.
fn own_platform() -> Option<&'static str> {
    let musl = cfg!(target_env = "musl");
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") if !musl => Some("linux-x64"),
        ("linux", "aarch64") if !musl => Some("linux-arm64"),
        ("macos", "aarch64") => Some("darwin-arm64"),
        _ => None,
    }
}

fn destination(params: &Value) -> Result<&str, ToolError> {
    let host = require_str(params, "ssh")?;
    if ssh::valid_destination(host) {
        return Ok(host);
    }
    Err(ToolError::InvalidParam {
        message: "give a host from this Labby's SSH configuration, a host name or user@host".into(),
        param: "ssh".into(),
    })
}

fn valid_name(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Whether OWNER can set up HOST as NAME: a new device, or one of theirs again.
fn check_free(
    devices: &[Device],
    owner: &OwnerId,
    name: &str,
    host: &str,
) -> Result<(), ToolError> {
    match devices.iter().find(|device| device.is(owner, name)) {
        Some(device) if matches!(device.state, State::Installing | State::Removing) => {
            Err(ToolError::Conflict {
                message: format!("`{name}` is still being set up or removed"),
                existing_id: name.to_string(),
            })
        }
        Some(device) if device.state == State::Failed && device.ssh != host => {
            Err(ToolError::Conflict {
                message: format!(
                    "`{name}` is a device of yours that failed, at `{}`: remove or forget that one first, or choose another name",
                    device.ssh
                ),
                existing_id: name.to_string(),
            })
        }
        Some(device) if device.state == State::Ready => Err(in_use(name, "a device of yours")),
        _ => Ok(()),
    }
}

fn in_use(name: &str, what: &str) -> ToolError {
    ToolError::Conflict {
        message: format!("`{name}` is the name of {what} already: choose another"),
        existing_id: name.to_string(),
    }
}

fn unknown(name: &str) -> ToolError {
    ToolError::UnknownInstance {
        message: format!("you have no device named `{name}`"),
        valid: Vec::new(),
    }
}

fn refused(name: &str, status: axum::http::StatusCode) -> ToolError {
    failed(
        "agent_host_peer_refused",
        format!("the Labby on `{name}` refused (HTTP {})", status.as_u16()),
    )
}

fn too_slow(host: &str, limit: Duration) -> ToolError {
    failed(
        "device_not_ready",
        format!(
            "the Labby on `{host}` did not answer within {} seconds",
            limit.as_secs()
        ),
    )
}

fn bearer(host: &str, token: &SecretValue) -> Result<axum::http::HeaderValue, ToolError> {
    let mut value = axum::http::HeaderValue::from_str(&format!("Bearer {}", token.expose()))
        .map_err(|_| {
            failed(
                "device_not_ready",
                format!("the token of the Labby on `{host}` cannot be used"),
            )
        })?;
    value.set_sensitive(true);
    Ok(value)
}

#[cfg(all(test, unix))]
mod tests;
