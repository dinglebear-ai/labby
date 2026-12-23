//! A program in a pseudo-terminal, and what its screen shows.
//!
//! Claude redraws only the cells that changed, so its output has to be played
//! into a screen before it can be read.

#[cfg(unix)]
pub(super) use unix::Terminal;

#[cfg(not(unix))]
pub(super) use unsupported::Terminal;

/// What an official login may read from Labby's environment besides what an
/// adapter gets: how to reach the network.
#[cfg(unix)]
const NETWORK_ENV: &[&str] = &[
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "https_proxy",
    "http_proxy",
    "all_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "NODE_EXTRA_CA_CERTS",
];

#[cfg(unix)]
mod unix {
    use std::fs::File;
    use std::io::{Read as _, Write as _};
    use std::num::NonZeroU16;
    use std::path::Path;
    use std::process::Stdio;
    use std::sync::Arc;

    use rustix::fs::{Mode, OFlags};
    use rustix::io::FdFlags;
    use rustix::process::{Pid, Signal};
    use rustix::pty::OpenptFlags;
    use rustix::termios::Winsize;
    use tokio::process::{Child, Command};
    use tokio::sync::mpsc;

    use crate::provider::inherited_env;

    const ROWS: NonZeroU16 = NonZeroU16::new(100).unwrap();
    /// Wide enough that neither a link nor a token is wrapped.
    const COLUMNS: NonZeroU16 = NonZeroU16::new(1000).unwrap();
    const CHUNK: usize = 16 * 1024;
    /// Chunks read ahead of the task that follows the screen.
    const BACKLOG: usize = 16;

    pub(crate) struct Terminal {
        child: Child,
        keyboard: Arc<File>,
        output: mpsc::Receiver<Vec<u8>>,
        screen: vt100::Parser,
    }

    impl Terminal {
        /// Run `program` in `folder`, which `variable` names in its environment.
        pub(crate) fn start(
            program: &Path,
            args: &[&str],
            folder: &Path,
            variable: &str,
        ) -> std::io::Result<Self> {
            let master = rustix::pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
            // macOS cannot open it this way in one step.
            rustix::io::fcntl_setfd(&master, FdFlags::CLOEXEC)?;
            rustix::pty::grantpt(&master)?;
            rustix::pty::unlockpt(&master)?;
            let name = rustix::pty::ptsname(&master, Vec::new())?;
            // Labby may lead a session, and must not get this as its terminal.
            let flags = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
            let inside = File::from(rustix::fs::open(name.as_c_str(), flags, Mode::empty())?);
            rustix::termios::tcsetwinsize(
                &inside,
                Winsize {
                    ws_row: ROWS.get(),
                    ws_col: COLUMNS.get(),
                    ws_xpixel: 0,
                    ws_ypixel: 0,
                },
            )?;
            let network =
                std::env::vars().filter(|(name, _)| super::NETWORK_ENV.contains(&name.as_str()));
            let mut command = Command::new(program);
            command
                .args(args)
                .current_dir(folder)
                .env_clear()
                .envs(inherited_env(std::env::vars()))
                .envs(network)
                .env(variable, folder)
                .env("TERM", "xterm-256color")
                // The owner opens the link where they are, not on this host.
                .env("BROWSER", "true")
                .stdin(Stdio::from(inside.try_clone()?))
                .stdout(Stdio::from(inside.try_clone()?))
                .stderr(Stdio::from(inside))
                .process_group(0)
                .kill_on_drop(true);
            let child = command.spawn()?;
            // Only the program holds its side now, so its exit ends the reads.
            drop(command);
            let keyboard = Arc::new(File::from(master));
            let mut from = keyboard.try_clone()?;
            let (sender, output) = mpsc::channel(BACKLOG);
            std::thread::Builder::new()
                .name("agent-sign-in".into())
                .spawn(move || {
                    let mut chunk = vec![0; CHUNK];
                    // Linux ends a closed terminal with an error, macOS with 0.
                    while let Ok(read @ 1..) = from.read(&mut chunk) {
                        if sender.blocking_send(chunk[..read].to_vec()).is_err() {
                            break;
                        }
                    }
                })?;
            Ok(Self {
                child,
                keyboard,
                output,
                screen: vt100::Parser::new(ROWS, COLUMNS, 0),
            })
        }

        /// Take the next output onto the screen; `false` once there is no more.
        pub(crate) async fn read(&mut self) -> bool {
            let Some(chunk) = self.output.recv().await else {
                return false;
            };
            self.screen.process(&chunk);
            while let Ok(chunk) = self.output.try_recv() {
                self.screen.process(&chunk);
            }
            true
        }

        /// The screen's lines, without the spaces around them.
        pub(crate) fn lines(&self) -> Vec<String> {
            self.screen
                .screen()
                .rows(0, COLUMNS.get())
                .map(|line| line.trim().to_owned())
                .collect()
        }

        /// Type `keys`.
        pub(crate) async fn write(&self, keys: &[u8]) -> Result<(), String> {
            let (mut keyboard, keys) = (Arc::clone(&self.keyboard), keys.to_vec());
            tokio::task::spawn_blocking(move || keyboard.write_all(&keys))
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| format!("the sign-in stopped taking input: {error}"))
        }

        /// Whether the program ended well, once its output has.
        pub(crate) async fn succeeded(&mut self) -> bool {
            matches!(self.child.wait().await, Ok(status) if status.success())
        }
    }

    impl Drop for Terminal {
        /// Stop the program and all it started.
        fn drop(&mut self) {
            let running = self.child.id().and_then(|id| i32::try_from(id).ok());
            if let Some(group) = running.and_then(Pid::from_raw) {
                if let Err(error) = rustix::process::kill_process_group(group, Signal::KILL) {
                    tracing::debug!(%error, "agent sign-in was not stopped");
                }
            }
        }
    }
}

#[cfg(not(unix))]
mod unsupported {
    use std::path::Path;

    /// Sign-ins need a pseudo-terminal, which Labby opens only on Unix.
    pub(crate) struct Terminal(std::convert::Infallible);

    impl Terminal {
        pub(crate) fn start(_: &Path, _: &[&str], _: &Path, _: &str) -> std::io::Result<Self> {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "signing in from the browser works only when Labby runs on Linux or macOS",
            ))
        }

        pub(crate) async fn read(&mut self) -> bool {
            match self.0 {}
        }

        pub(crate) fn lines(&self) -> Vec<String> {
            match self.0 {}
        }

        pub(crate) async fn write(&self, _: &[u8]) -> Result<(), String> {
            match self.0 {}
        }

        pub(crate) async fn succeeded(&mut self) -> bool {
            match self.0 {}
        }
    }
}
