//! Machines Labby installs itself on over SSH, and whose agent host it opens.
//!
//! The one thing done beforehand is that this Labby's OS user can sign in to
//! the machine with an SSH key (see `docs/design/AGENT_HOST_DEVICES.md`).
//! Installing, removing and every connection go through the system `ssh`
//! ([`ssh`]); the Labby there listens on loopback only. The key is already a
//! full shell there, so no other credential is stored: each connection reads
//! that Labby's own token and forgets it.
//!
//! A device belongs to whoever added it. Its chats there are one owner's, the
//! static token's, so another person here must not open them through it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full, Limited};
use labby_agent_host::{OwnerId, SecretValue};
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
use ssh::{Ssh, failed, quoted};

mod ssh;

/// Installs, reports or removes Labby on the machine it runs on.
const SETUP: &str = include_str!("../../../../../scripts/device-setup.sh");

/// Downloads Labby, Node and the adapters over the device's own connection.
const INSTALL_LIMIT: Duration = Duration::from_secs(20 * 60);
const REMOVE_LIMIT: Duration = Duration::from_secs(3 * 60);
const QUESTION_LIMIT: Duration = Duration::from_secs(30);
/// Longer than a device waits for Claude to take a sign-in code.
const CALL_LIMIT: Duration = Duration::from_secs(90);
/// How old an answer gets before `list` asks the device again, and before it
/// says nothing any more.
const ASK_AGAIN: Duration = Duration::from_secs(15);
const ONLINE_FOR: Duration = Duration::from_secs(60);
const MAX_ANSWER: usize = 4 << 20;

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

/// One machine, as kept in `devices.json`. It holds no secret.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Device {
    owner: String,
    name: String,
    ssh: String,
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
    online: Option<(Instant, bool)>,
    checking: bool,
    /// Ends the open connections when the device is removed.
    gone: CancellationToken,
}

impl Device {
    fn view(&self) -> Value {
        let mut view = json!({ "name": self.name, "ssh": self.ssh, "state": self.state });
        if let Some(step) = &self.live.step {
            view["step"] = json!(step);
        }
        if let Some(error) = &self.error {
            view["error"] = json!(error);
        }
        if let Some(place) = &self.place {
            view["version"] = json!(place.version);
        }
        if self.state == State::Ready
            && let Some((at, online)) = self.live.online
            && at.elapsed() <= ONLINE_FOR
        {
            view["online"] = json!(online);
        }
        view
    }

    fn is(&self, owner: &OwnerId, name: &str) -> bool {
        self.owner == owner.as_str() && self.name == name
    }
}

/// The installation's devices.
#[derive(Clone, Debug)]
pub struct Devices {
    file: PathBuf,
    ssh: Ssh,
    devices: Arc<Mutex<Vec<Device>>>,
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
            devices: Arc::new(Mutex::new(devices)),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Device>> {
        self.devices.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn save(&self, devices: &[Device]) -> Result<(), ToolError> {
        let bytes = serde_json::to_vec_pretty(devices)
            .map_err(|error| ToolError::internal_message(error.to_string()))?;
        crate::installation::secure_file::replace_journal(&self.file, &bytes).map_err(|error| {
            ToolError::internal_message(format!("the devices could not be saved: {error}"))
        })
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
    /// linked Labby has a name already.
    pub(super) async fn dispatch(
        &self,
        owner: &OwnerId,
        action: &str,
        params: &Value,
        taken: impl AsyncFnOnce(&str) -> bool,
    ) -> Result<Value, ToolError> {
        match action {
            "agent_host.devices.check" => self.check(destination(params)?).await,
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
                self.remove(owner, require_str(params, "name")?, forget)
            }
            unknown => Err(super::unknown_action(unknown)),
        }
    }

    /// What HOST is and whether this Labby can sign in to it.
    async fn check(&self, host: &str) -> Result<Value, ToolError> {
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
                Ok(json!({ "host_key": { "known": true }, "signed_in": true,
                    "os": os, "arch": arch, "user": user }))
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
    async fn reach(&self, host: &str, confirmed: Option<&str>) -> Result<(), ToolError> {
        let ask = || self.ssh.run(host, "exit 0\n", &[], QUESTION_LIMIT, |_| {});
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
                self.ssh.trust(&key).map_err(|error| {
                    ToolError::internal_message(format!("the host key could not be kept: {error}"))
                })?;
                tracing::info!(
                    service = SERVICE,
                    host,
                    fingerprint = key.fingerprint,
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
        self.reach(host, confirmed).await?;
        let device = Device {
            owner: owner.as_str().to_string(),
            name: name.to_string(),
            ssh: host.to_string(),
            state: State::Installing,
            place: None,
            error: None,
            live: Live::default(),
        };
        {
            let mut devices = self.lock();
            // Somebody may have added it while this Labby signed in.
            check_free(&devices, owner, name, host)?;
            let mut next = devices.clone();
            for before in next.extract_if(.., |device| device.is(owner, name)) {
                before.live.gone.cancel();
            }
            next.push(device.clone());
            self.save(&next)?;
            *devices = next;
        }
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
            this.change(&owner, &name, |device| {
                device.live.step = None;
                match installed {
                    Ok(place) => {
                        device.state = State::Ready;
                        device.place = Some(place);
                    }
                    Err(error) => device.fail(&error),
                }
            });
        }));
        Ok(device.view())
    }

    fn free(&self, owner: &OwnerId, name: &str, host: &str) -> Result<(), ToolError> {
        check_free(&self.lock(), owner, name, host)
    }

    async fn install(&self, owner: &OwnerId, name: &str, host: &str) -> Result<Place, ToolError> {
        let version = concat!("v", env!("CARGO_PKG_VERSION"));
        let channel = if version.contains('-') {
            "dev"
        } else {
            "stable"
        };
        let mut place = None;
        self.setup(
            host,
            &["install", version, channel],
            INSTALL_LIMIT,
            |line| {
                if let Some(step) = line.strip_prefix("step ") {
                    let mut devices = self.lock();
                    if let Some(device) = devices.iter_mut().find(|device| device.is(owner, name)) {
                        device.live.step = Some(step.chars().take(32).collect());
                    }
                } else if let Some(ready) = line.strip_prefix("ready ") {
                    place = Place::parse(ready);
                }
            },
        )
        .await?;
        let place = place.ok_or_else(|| {
            failed(
                "device_not_ready",
                format!("`{host}` did not say where its Labby is"),
            )
        })?;
        // Its service runs; this is the way chats will reach it.
        self.answers(host, &place).await?;
        Ok(place)
    }

    /// Run the setup script, with its own error in place of `ssh`'s.
    async fn setup(
        &self,
        host: &str,
        args: &[&str],
        limit: Duration,
        mut line: impl FnMut(&str),
    ) -> Result<(), ToolError> {
        let mut said = None;
        let done = self
            .ssh
            .run(host, SETUP, args, limit, |text| {
                match text.strip_prefix("error ").and_then(|e| e.split_once(' ')) {
                    Some((kind, message)) => {
                        said = Some(failed(&format!("device_{kind}"), message));
                    }
                    None => line(text),
                }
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
            let stale = device
                .live
                .online
                .is_none_or(|(at, _)| at.elapsed() > ASK_AGAIN);
            if device.state == State::Ready && stale && !device.live.checking {
                device.live.checking = true;
                let (this, device) = (self.clone(), device.clone());
                drop(tokio::spawn(async move { this.look(&device).await }));
            }
            views.push(device.view());
        }
        json!({ "devices": views })
    }

    /// See whether DEVICE answers, for the next `list`.
    async fn look(&self, device: &Device) {
        let online = match &device.place {
            Some(place) => self.answers(&device.ssh, place).await.is_ok(),
            None => false,
        };
        let owner = OwnerId::new(&device.owner);
        let mut devices = self.lock();
        if let Some(device) = devices.iter_mut().find(|d| d.is(&owner, &device.name)) {
            device.live.online = Some((Instant::now(), online));
            device.live.checking = false;
        }
    }

    fn remove(&self, owner: &OwnerId, name: &str, forget: bool) -> Result<Value, ToolError> {
        let mut devices = self.lock();
        let device = devices
            .iter()
            .find(|device| device.is(owner, name))
            .cloned()
            .ok_or_else(|| unknown(name))?;
        if device.state == State::Installing {
            return Err(ToolError::Conflict {
                message: format!("`{name}` is still being set up: remove it when that is done"),
                existing_id: name.to_string(),
            });
        }
        // Somebody else here may use the same Labby there.
        let shared = devices.iter().any(|other| {
            other.ssh == device.ssh && !device.is(&OwnerId::new(&other.owner), &other.name)
        });
        let mut next = devices.clone();
        if forget || shared {
            next.retain(|device| !device.is(owner, name));
        } else if let Some(device) = next.iter_mut().find(|device| device.is(owner, name)) {
            device.state = State::Removing;
            device.error = None;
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
        let mut view = device.view();
        view["state"] = json!(State::Removing);
        if !forget && !shared {
            let (this, owner) = (self.clone(), owner.clone());
            drop(tokio::spawn(async move {
                this.uninstall(&owner, &device).await
            }));
        }
        Ok(view)
    }

    async fn uninstall(&self, owner: &OwnerId, device: &Device) {
        let removed = self
            .setup(&device.ssh, &["remove"], REMOVE_LIMIT, |_| {})
            .await;
        tracing::info!(
            service = SERVICE,
            device = device.name,
            host = device.ssh,
            kind = removed.as_ref().err().map(ToolError::kind),
            "a device was removed or failed"
        );
        if let Err(error) = removed {
            self.change(owner, &device.name, |device| device.fail(&error));
            return;
        }
        let mut devices = self.lock();
        devices.retain(|other| !other.is(owner, &device.name));
        if let Err(error) = self.save(&devices) {
            tracing::error!(service = SERVICE, device = device.name, %error, "a removed device was not forgotten");
        }
    }

    /// OWNER's device NAME, once its Labby is there.
    fn ready(&self, owner: &OwnerId, name: &str) -> Result<(Device, Place), ToolError> {
        let device = self.find(owner, name).ok_or_else(|| unknown(name))?;
        match (&device.state, &device.place) {
            (State::Ready, Some(place)) => {
                let place = place.clone();
                Ok((device, place))
            }
            _ => Err(failed(
                "device_not_ready",
                format!("`{name}` is not set up: see agent_host.devices.list"),
            )),
        }
    }

    /// The token the Labby at PLACE takes, from its own environment file.
    async fn token(&self, host: &str, place: &Place) -> Result<SecretValue, ToolError> {
        let script = format!(
            "sed -n 's/^LABBY_MCP_HTTP_TOKEN=//p' {}/.env\n",
            quoted(&place.home)
        );
        let mut token = None;
        self.ssh
            .run(host, &script, &[], QUESTION_LIMIT, |line| {
                token = Some(SecretValue::new(line.trim().trim_matches(['"', '\''])));
            })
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
    pub async fn open_socket(&self, owner: &OwnerId, name: &str) -> Result<OpenDevice, ToolError> {
        let (device, place) = self.ready(owner, name)?;
        let host = &device.ssh;
        let token = self.token(host, &place).await?;
        let mut request = format!("ws://127.0.0.1:{}/v1/agent-host", place.port)
            .into_client_request()
            .map_err(|error| ToolError::internal_message(error.to_string()))?;
        request
            .headers_mut()
            .insert(axum::http::header::AUTHORIZATION, bearer(host, &token)?);
        let tunnel = self.ssh.tunnel(host, place.port)?;
        let opening = tokio_tungstenite::client_async(request, tunnel.stream);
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
                    gone: device.live.gone,
                    ssh: tunnel.ssh,
                })
            }
            Ok(Err(tungstenite::Error::Http(response))) => Err(refused(name, response.status())),
            _ => Err(ssh::tunnel_refusal(host, tunnel.ssh).await),
        }
    }

    /// Hand an account action to the agent host of OWNER's device NAME.
    pub async fn call(
        &self,
        owner: &OwnerId,
        name: &str,
        action: &str,
        params: &Value,
    ) -> Result<(axum::http::StatusCode, Value), ToolError> {
        // Its own devices and links are not this Labby's to change.
        if !action.starts_with("agent_host.accounts.") {
            return Err(ToolError::InvalidParam {
                message: "a device takes only the agent_host.accounts actions".into(),
                param: "action".into(),
            });
        }
        let (device, place) = self.ready(owner, name)?;
        let token = self.token(&device.ssh, &place).await?;
        let body = json!({ "action": action, "params": params }).to_string();
        let request = axum::http::Request::post("/v1/agent-host")
            .header(
                axum::http::header::AUTHORIZATION,
                bearer(&device.ssh, &token)?,
            )
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(body)));
        let (status, body) = self.http(&device.ssh, &place, request).await?;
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
        let (status, _) = self.http(host, place, request).await?;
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
        match tokio::time::timeout(CALL_LIMIT, asking).await {
            Ok(Some(answer)) => Ok(answer),
            _ => Err(ssh::tunnel_refusal(host, tunnel.ssh).await),
        }
    }
}

impl Device {
    fn fail(&mut self, error: &ToolError) {
        self.state = State::Failed;
        self.error = Some(Failure {
            kind: error.kind().to_string(),
            message: error.user_message().to_string(),
        });
    }
}

impl Place {
    /// `VERSION PORT LABBY_HOME`; only the last can hold a space.
    fn parse(line: &str) -> Option<Self> {
        let mut words = line.splitn(3, ' ');
        let (version, port, home) = (words.next()?, words.next()?, words.next()?);
        (home.starts_with('/') && !home.contains(char::is_control)).then_some(())?;
        Some(Self {
            version: version.chars().take(64).collect(),
            port: port.parse().ok().filter(|port| *port != 0)?,
            home: home.to_string(),
        })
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
        Some(device) if device.state == State::Ready || device.ssh != host => {
            Err(in_use(name, "a device of yours"))
        }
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
