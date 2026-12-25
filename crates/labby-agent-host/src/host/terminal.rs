//! A shell in a pseudo-terminal, and what a client sees of it.
//!
//! Each terminal's shell leads an operating-system session of its own, so
//! everything started from it can be found again and stopped with it. One task
//! follows each shell: it hands output on no faster than the clients that
//! watch it take it, says when the shell exits, and then stops what is left.

use ahp_types::commands::CreateTerminalParams;
use serde_json::Value;

use super::server::Dispatcher;
use super::state::{ConnId, RpcError};

#[cfg(unix)]
pub(super) use unix::Shell;
#[cfg(not(unix))]
pub(super) use unsupported::Shell;

/// Most bytes in one `terminal/data`.
const FRAME: usize = 64 * 1024;

/// Most typed bytes that wait for a program that does not read them.
const MAX_UNREAD_INPUT: usize = 1 << 20;

/// Open a terminal for a client. `workspace` is the folder of a session that
/// named none.
pub(super) async fn create(
    dispatcher: &Dispatcher,
    conn: ConnId,
    raw: &Value,
    workspace: impl Fn(&str) -> Option<std::path::PathBuf>,
) -> Result<(), RpcError> {
    use ahp_types::errors::json_rpc_error_codes as rpc_codes;

    let invalid = |message: String| super::state::rpc_error(rpc_codes::INVALID_PARAMS, message);
    let params: CreateTerminalParams = serde_json::from_value(raw.clone())
        .map_err(|error| invalid(format!("invalid params: {error}")))?;
    let mut plan = dispatcher.lock().plan_terminal(conn, params)?;
    let folder = plan
        .folder
        .take()
        .or_else(|| plan.session().and_then(workspace))
        .or_else(|| std::env::var_os("HOME").map(Into::into))
        .unwrap_or_else(|| "/".into());
    if !tokio::fs::metadata(&folder)
        .await
        .is_ok_and(|found| found.is_dir())
    {
        return Err(invalid(format!(
            "not a folder on this host: {}",
            folder.display()
        )));
    }
    plan.set_folder(&folder);
    let (shell, follower) = Shell::start(&folder, plan.size).map_err(|error| {
        super::state::rpc_error(
            rpc_codes::INTERNAL_ERROR,
            format!("could not start a shell: {error}"),
        )
    })?;
    // Refused now, the shell stops when it is dropped here.
    let (inc, open) = dispatcher.lock().add_terminal(conn, &plan, shell)?;
    follower.spawn(dispatcher.clone(), plan.uri, inc, open);
    Ok(())
}

/// Turns what a program writes into text for `terminal/data`: whole characters
/// only, and without the marks that shell integration leaves for a terminal
/// (OSC 133 and 633), which AHP keeps out of the data.
#[derive(Default)]
struct Decoder {
    /// The start of a character or a mark whose rest has not come yet.
    held: Vec<u8>,
}

impl Decoder {
    /// A longer mark is not one.
    const MAX_MARK: usize = 8 * 1024;

    fn text(&mut self, bytes: &[u8]) -> String {
        self.held.extend_from_slice(bytes);
        let held = std::mem::take(&mut self.held);
        let mut kept = Vec::with_capacity(held.len());
        let mut rest = held.as_slice();
        while let Some(at) = rest.iter().position(|byte| *byte == 0x1b) {
            kept.extend_from_slice(&rest[..at]);
            rest = &rest[at..];
            match mark(rest) {
                Mark::Whole(length) => rest = &rest[length..],
                Mark::Started if rest.len() <= Self::MAX_MARK => {
                    self.held = rest.to_vec();
                    rest = &[];
                }
                Mark::Started | Mark::No => {
                    kept.push(rest[0]);
                    rest = &rest[1..];
                }
            }
        }
        kept.extend_from_slice(rest);
        if self.held.is_empty() {
            let whole = kept.len() - unfinished(&kept);
            self.held = kept.split_off(whole);
        }
        String::from_utf8_lossy(&kept).into_owned()
    }

    /// What was held back when the output ended.
    fn end(&mut self) -> String {
        String::from_utf8_lossy(&std::mem::take(&mut self.held)).into_owned()
    }
}

enum Mark {
    No,
    Started,
    Whole(usize),
}

/// Whether `bytes`, which start with an escape, start with a shell mark.
fn mark(bytes: &[u8]) -> Mark {
    const MARKS: [&[u8]; 2] = [b"\x1b]133;", b"\x1b]633;"];
    if MARKS.iter().any(|mark| mark.starts_with(bytes)) {
        return Mark::Started;
    }
    if !MARKS.iter().any(|mark| bytes.starts_with(mark)) {
        return Mark::No;
    }
    let end = bytes.iter().enumerate().skip(1).find_map(|(at, byte)| {
        match (byte, bytes.get(at + 1)) {
            (0x07, _) => Some(Mark::Whole(at + 1)),
            (0x1b, Some(b'\\')) => Some(Mark::Whole(at + 2)),
            // Another escape ends it unfinished, as terminals have it.
            (0x1b, Some(_)) => Some(Mark::Whole(at)),
            _ => None,
        }
    });
    end.unwrap_or(Mark::Started)
}

/// How many bytes at the end of `bytes` start a character without ending it.
fn unfinished(bytes: &[u8]) -> usize {
    (1..=bytes.len().min(3))
        .find(|back| bytes[bytes.len() - back] & 0b1100_0000 != 0b1000_0000)
        .filter(|back| {
            let length = match bytes[bytes.len() - back] {
                0b1100_0000..=0b1101_1111 => 2,
                0b1110_0000..=0b1110_1111 => 3,
                0b1111_0000..=0b1111_0111 => 4,
                _ => 1,
            };
            *back < length
        })
        .unwrap_or(0)
}

#[cfg(unix)]
mod unix {
    use std::os::fd::{AsFd as _, OwnedFd};
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use pty_process::{OwnedReadPty, OwnedWritePty, Size};
    use rustix::process::{Pid, Signal};
    use rustix::termios::Winsize;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::process::Child;
    use tokio::sync::{mpsc, oneshot};

    use super::{Decoder, Dispatcher, FRAME, MAX_UNREAD_INPUT};

    /// The least time between two `terminal/data` of one terminal.
    const PACE: Duration = Duration::from_millis(10);
    /// How long programs get to stop by themselves when a terminal closes.
    const GRACE: Duration = Duration::from_secs(1);
    /// How long what a shell printed last may take to arrive after its exit.
    const LAST_OUTPUT: Duration = Duration::from_secs(1);

    /// The host's hold on a running shell. Dropping it closes the terminal.
    pub(in crate::host) struct Shell {
        input: mpsc::UnboundedSender<Vec<u8>>,
        unread: Arc<AtomicUsize>,
        screen: OwnedFd,
        /// Its follower stops the shell once this is dropped.
        _open: oneshot::Sender<()>,
    }

    /// What follows a shell until it has stopped.
    pub(in crate::host) struct Follower {
        shell: Running,
        output: OwnedReadPty,
        keyboard: OwnedWritePty,
        input: mpsc::UnboundedReceiver<Vec<u8>>,
        unread: Arc<AtomicUsize>,
        closed: oneshot::Receiver<()>,
    }

    /// A shell process. Dropping it stops the shell and all it started.
    struct Running {
        child: Child,
        leader: Option<Pid>,
    }

    impl Shell {
        /// Start the login shell of the user Labby runs as in `folder`.
        pub(in crate::host) fn start(
            folder: &Path,
            (columns, rows): (u16, u16),
        ) -> Result<(Self, Follower), String> {
            let program = std::env::var_os("SHELL")
                .filter(|shell| !shell.is_empty())
                .unwrap_or_else(|| "/bin/sh".into());
            let failed = |error: pty_process::Error| error.to_string();
            let (terminal, inside) = pty_process::open().map_err(failed)?;
            terminal.resize(Size::new(rows, columns)).map_err(failed)?;
            let screen = terminal
                .as_fd()
                .try_clone_to_owned()
                .map_err(|error| error.to_string())?;
            // Labby's own environment holds its secrets, so only what an agent
            // gets of it goes in.
            let child = pty_process::Command::new(&program)
                .arg("-l")
                .current_dir(folder)
                .env_clear()
                .envs(crate::provider::inherited_env(std::env::vars()))
                .env("TERM", "xterm-256color")
                .kill_on_drop(true)
                .spawn(inside)
                .map_err(failed)?;
            let leader = child
                .id()
                .and_then(|id| i32::try_from(id).ok())
                .and_then(Pid::from_raw);
            let (output, keyboard) = terminal.into_split();
            let (input, typed) = mpsc::unbounded_channel();
            let (open, closed) = oneshot::channel();
            let unread = Arc::new(AtomicUsize::new(0));
            let shell = Self {
                input,
                unread: Arc::clone(&unread),
                screen,
                _open: open,
            };
            let follower = Follower {
                shell: Running { child, leader },
                output,
                keyboard,
                input: typed,
                unread,
                closed,
            };
            Ok((shell, follower))
        }

        /// Whether `keys` still fit behind what the program has not read.
        pub(in crate::host) fn takes(&self, keys: &str) -> bool {
            self.unread.load(Ordering::Acquire) + keys.len() <= MAX_UNREAD_INPUT
        }

        pub(in crate::host) fn type_in(&self, keys: &str) {
            self.unread.fetch_add(keys.len(), Ordering::AcqRel);
            drop(self.input.send(keys.as_bytes().to_vec()));
        }

        pub(in crate::host) fn resize(&self, (columns, rows): (u16, u16)) {
            let size = Winsize {
                ws_row: rows,
                ws_col: columns,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            if let Err(error) = rustix::termios::tcsetwinsize(&self.screen, size) {
                tracing::debug!(%error, "a terminal was not resized");
            }
        }
    }

    impl Follower {
        /// Follow the shell of terminal `uri` until it has stopped. `open` is
        /// held until then.
        pub(in crate::host) fn spawn(
            self,
            dispatcher: Dispatcher,
            uri: String,
            inc: u64,
            open: mpsc::Sender<()>,
        ) {
            let Self {
                mut shell,
                mut output,
                keyboard,
                input,
                unread,
                closed,
            } = self;
            let typing = tokio::spawn(type_all(keyboard, input, unread));
            tokio::spawn(async move {
                let mut decoder = Decoder::default();
                let exited = tokio::select! {
                    _ = closed => None,
                    code = run(&mut shell, &mut output, &mut decoder, &dispatcher, &uri, inc) => {
                        Some(code)
                    }
                };
                typing.abort();
                if let Some(code) = exited {
                    dispatcher.lock().terminal_exited(&uri, inc, code);
                }
                shell.stop().await;
                drop(open);
            });
        }
    }

    /// Hand the output on until the shell exits. Returns its exit code, `None`
    /// when a signal ended it.
    async fn run(
        shell: &mut Running,
        output: &mut OwnedReadPty,
        decoder: &mut Decoder,
        dispatcher: &Dispatcher,
        uri: &str,
        inc: u64,
    ) -> Option<i64> {
        let mut frame = vec![0; FRAME];
        let status = loop {
            tokio::select! {
                biased;
                status = shell.child.wait() => break status,
                read = read(output, &mut frame) => match read {
                    0 => break shell.child.wait().await,
                    read => {
                        let text = decoder.text(&frame[..read]);
                        dispatcher.show_output(uri, inc, text).await;
                        tokio::time::sleep(PACE).await;
                    }
                },
            }
        };
        // What it left running would keep the terminal open.
        shell.stop().await;
        let deadline = tokio::time::Instant::now() + LAST_OUTPUT;
        while let Ok(read @ 1..) = tokio::time::timeout_at(deadline, read(output, &mut frame)).await
        {
            let text = decoder.text(&frame[..read]);
            dispatcher.show_output(uri, inc, text).await;
        }
        dispatcher.show_output(uri, inc, decoder.end()).await;
        status.ok().and_then(|status| status.code()).map(i64::from)
    }

    /// Read what there is, at least a byte and at most a frame; 0 at the end.
    async fn read(output: &mut OwnedReadPty, frame: &mut [u8]) -> usize {
        // Linux ends a closed terminal with an error, macOS with 0.
        let mut filled = output.read(frame).await.unwrap_or(0);
        while filled > 0 && filled < frame.len() {
            let more = output.read(&mut frame[filled..]);
            match tokio::time::timeout(Duration::ZERO, more).await {
                Ok(Ok(read @ 1..)) => filled += read,
                _ => break,
            }
        }
        filled
    }

    async fn type_all(
        mut keyboard: OwnedWritePty,
        mut input: mpsc::UnboundedReceiver<Vec<u8>>,
        unread: Arc<AtomicUsize>,
    ) {
        while let Some(keys) = input.recv().await {
            if keyboard.write_all(&keys).await.is_err() {
                return;
            }
            unread.fetch_sub(keys.len(), Ordering::AcqRel);
        }
    }

    impl Running {
        /// Stop the shell and everything in its session, and reap it.
        async fn stop(&mut self) {
            if let Some(leader) = self.leader {
                drop(tokio::task::spawn_blocking(move || end_session(leader)).await);
                // Only now: stopped waiting for, it is waited for again.
                self.leader = None;
            }
            // Killed by now, unless the kernel holds it.
            drop(tokio::time::timeout(GRACE, self.child.wait()).await);
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            if let Some(leader) = self.leader.take() {
                // Not waited for: nobody is left to tell.
                drop(std::thread::Builder::new().spawn(move || end_session(leader)));
            }
        }
    }

    /// Stop every process of the session that `leader` leads: as a closed
    /// terminal does, and by force after [`GRACE`]. A program that made a
    /// session of its own is no longer in this one, and goes on.
    fn end_session(leader: Pid) {
        const LOOK: Duration = Duration::from_millis(20);
        let signal = |members: &[Pid], signal| {
            for member in members {
                // It may be gone already.
                let _ = rustix::process::kill_process(*member, signal);
            }
        };
        let mut members = members(leader);
        signal(&members, Signal::HUP);
        // A stopped job acts on the first signal once it goes on.
        signal(&members, Signal::CONT);
        let deadline = std::time::Instant::now() + GRACE;
        while !members.is_empty() {
            std::thread::sleep(LOOK);
            members = self::members(leader);
            if std::time::Instant::now() > deadline + GRACE {
                tracing::warn!(
                    left = members.len(),
                    "a closed terminal left programs running"
                );
                return;
            }
            if std::time::Instant::now() > deadline {
                signal(&members, Signal::KILL);
            }
        }
    }

    /// The live processes of the session that `leader` leads.
    fn members(leader: Pid) -> Vec<Pid> {
        processes()
            .into_iter()
            .filter(|pid| {
                rustix::process::getsid(Some(*pid)).is_ok_and(|session| session == leader)
            })
            .collect()
    }

    /// Every process that has not ended.
    #[cfg(target_os = "linux")]
    fn processes() -> Vec<Pid> {
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let pid = entry.file_name().to_str()?.parse().ok()?;
                let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
                // The command's name comes first, in parentheses, and can hold
                // any text.
                let (_, state) = stat.rsplit_once(") ")?;
                (!state.starts_with(['Z', 'X'])).then(|| Pid::from_raw(pid))?
            })
            .collect()
    }

    #[cfg(not(target_os = "linux"))]
    fn processes() -> Vec<Pid> {
        let listed = std::process::Command::new("/bin/ps")
            .args(["-axo", "pid=,stat="])
            .env_clear()
            .output();
        let listed = listed.map(|listed| listed.stdout).unwrap_or_default();
        String::from_utf8_lossy(&listed)
            .lines()
            .filter_map(|line| {
                let (pid, state) = line.trim().split_once(' ')?;
                (!state.trim().starts_with('Z')).then(|| Pid::from_raw(pid.parse().ok()?))?
            })
            .collect()
    }
}

#[cfg(not(unix))]
mod unsupported {
    use std::path::Path;

    use tokio::sync::mpsc;

    use super::Dispatcher;

    /// Labby opens a pseudo-terminal only on Unix.
    pub(in crate::host) struct Shell(std::convert::Infallible);

    pub(in crate::host) struct Follower(std::convert::Infallible);

    impl Shell {
        pub(in crate::host) fn start(_: &Path, _: (u16, u16)) -> Result<(Self, Follower), String> {
            Err("terminals work only when Labby runs on Linux or macOS".to_owned())
        }

        pub(in crate::host) fn takes(&self, _: &str) -> bool {
            match self.0 {}
        }

        pub(in crate::host) fn type_in(&self, _: &str) {
            match self.0 {}
        }

        pub(in crate::host) fn resize(&self, _: (u16, u16)) {
            match self.0 {}
        }
    }

    impl Follower {
        pub(in crate::host) fn spawn(self, _: Dispatcher, _: String, _: u64, _: mpsc::Sender<()>) {
            match self.0 {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Decoder;

    /// What is shown of `output`, whole and in pieces of every size.
    fn shown(output: &[u8]) -> String {
        let whole = {
            let mut decoder = Decoder::default();
            decoder.text(output) + &decoder.end()
        };
        for size in 1..output.len() {
            let mut decoder = Decoder::default();
            let mut text: String = output.chunks(size).map(|part| decoder.text(part)).collect();
            text += &decoder.end();
            assert_eq!(text, whole, "in pieces of {size}");
        }
        whole
    }

    #[test]
    fn characters_and_colors_come_through_whole() {
        assert_eq!(
            shown("ü €\x1b[31m🦀\x1b]0;title\x07\r\n".as_bytes()),
            "ü €\x1b[31m🦀\x1b]0;title\x07\r\n"
        );
        assert_eq!(shown(b"a\xffb"), "a\u{fffd}b");
        assert_eq!(shown(b"end\x1b"), "end\x1b");
    }

    #[test]
    fn shell_marks_are_left_out() {
        assert_eq!(
            shown(b"\x1b]133;A\x07$ \x1b]133;B\x1b\\ls\x1b]633;E;ls\x07\r\n"),
            "$ ls\r\n"
        );
        assert_eq!(shown(b"\x1b]133;A\x1b[0mx"), "\x1b[0mx");
        assert_eq!(shown(b"\x1b]1337;File=x\x07"), "\x1b]1337;File=x\x07");
    }

    #[test]
    fn a_mark_that_never_ends_does_not_hold_the_output() {
        let mut decoder = Decoder::default();
        let mut long = b"\x1b]133;".to_vec();
        long.resize(Decoder::MAX_MARK + 1, b'x');
        assert_eq!(decoder.text(&long).len(), long.len());
    }
}
