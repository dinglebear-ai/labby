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
    let lease = dispatcher.enter_terminal_work().ok_or_else(|| {
        super::state::rpc_error(
            rpc_codes::INTERNAL_ERROR,
            "Labby update admission is paused; try again after the update",
        )
    })?;
    let (shell, follower) = Shell::start(
        &folder,
        plan.size,
        lease,
        dispatcher.terminal_exit_uncertainty.clone(),
    )
    .map_err(|error| {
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
                Mark::Started => {
                    // What a mark says is not needed, only how it goes on.
                    self.held = rest[..rest.len().min(MARK_START)].to_vec();
                    if rest.len() > MARK_START && rest.ends_with(b"\x1b") {
                        self.held.push(0x1b);
                    }
                    rest = &[];
                }
                Mark::No => {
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

    /// What was held back when the output ended, but for a mark.
    fn end(&mut self) -> String {
        let held = std::mem::take(&mut self.held);
        if held.len() >= MARK_START {
            return String::new();
        }
        String::from_utf8_lossy(&held).into_owned()
    }
}

/// How many bytes tell a mark from other sequences.
const MARK_START: usize = 6;

enum Mark {
    No,
    Started,
    Whole(usize),
}

/// Whether `bytes`, which start with an escape, start with a shell mark.
fn mark(bytes: &[u8]) -> Mark {
    const MARKS: [&[u8; MARK_START]; 2] = [b"\x1b]133;", b"\x1b]633;"];
    if MARKS.iter().any(|mark| mark.starts_with(bytes)) {
        return Mark::Started;
    }
    if !MARKS.iter().any(|mark| bytes.starts_with(*mark)) {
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
    use crate::host::exit_evidence::{ExitUncertainty, ScopeObservation};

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
        update_lease: super::super::UpdateLease,
        exit_uncertainty: ExitUncertainty,
        child_reaped: bool,
    }

    impl Shell {
        /// Start the login shell of the user Labby runs as in `folder`.
        pub(in crate::host) fn start(
            folder: &Path,
            (columns, rows): (u16, u16),
            update_lease: super::super::UpdateLease,
            exit_uncertainty: ExitUncertainty,
        ) -> Result<(Self, Follower), String> {
            let program = std::env::var_os("SHELL")
                // The tests need a shell whose language they know.
                .filter(|shell| !shell.is_empty() && !cfg!(test))
                .unwrap_or_else(|| "/bin/sh".into());
            let failed = |error: pty_process::Error| error.to_string();
            let (terminal, inside) = pty_process::open().map_err(failed)?;
            terminal.resize(Size::new(rows, columns)).map_err(failed)?;
            let screen = terminal
                .as_fd()
                .try_clone_to_owned()
                .map_err(|error| error.to_string())?;
            take_ignored_signals();
            // Labby's own environment holds its secrets, so only what an agent
            // gets of it goes in.
            let child = pty_process::Command::new(&program)
                .arg("-l")
                .current_dir(folder)
                .env_clear()
                .envs(crate::provider::inherited_env(std::env::vars()))
                .env("TERM", "xterm-256color")
                // Nor do they wait for the start files of whoever runs them.
                .envs(cfg!(test).then(|| ("HOME", std::env::temp_dir())))
                .kill_on_drop(true)
                .spawn(inside)
                .map_err(failed)?;
            crate::stop_before_labby(child.id());
            let leader = child
                .id()
                .and_then(|id| i32::try_from(id).ok())
                .and_then(Pid::from_raw);
            if leader.is_none() {
                exit_uncertainty.retain(update_lease.clone());
            }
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
                shell: Running {
                    child,
                    leader,
                    update_lease,
                    exit_uncertainty,
                    child_reaped: false,
                },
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
            if keys.is_empty() {
                return;
            }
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

    /// Handle the signals of a terminal that Labby was started to ignore, as
    /// `nohup` and a script that starts it in the background do. Programs
    /// inherit an ignored signal, and Ctrl-C would stop none of them; one that
    /// Labby handles, they get as usual. For Labby nothing changes: it does
    /// nothing on them.
    fn take_ignored_signals() {
        use tokio::signal::unix::{SignalKind, signal};

        let ignored = ignored_signals();
        for ours in [Signal::HUP, Signal::INT, Signal::QUIT, Signal::TSTP] {
            let number = ours.as_raw();
            if ignored & (1 << (number - 1)) == 0 {
                continue;
            }
            // It stays handled when what listens for it is dropped.
            if let Err(error) = signal(SignalKind::from_raw(number)) {
                tracing::warn!(number, %error, "the programs of a terminal ignore a signal");
            }
        }
    }

    /// The signals this process ignores, the first in the lowest bit.
    #[cfg(target_os = "linux")]
    fn ignored_signals() -> u64 {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let mask = status.lines().find_map(|line| line.strip_prefix("SigIgn:"));
        mask.and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
            .unwrap_or_default()
    }

    /// Nothing tells them here.
    #[cfg(not(target_os = "linux"))]
    fn ignored_signals() -> u64 {
        0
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
                drop(typing.await);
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
        shell.child_reaped |= status.is_ok();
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
            // Never waits here: a caller that stops waiting would lose what is
            // in the frame.
            tokio::select! {
                biased;
                more = output.read(&mut frame[filled..]) => match more {
                    Ok(read @ 1..) => filled += read,
                    _ => break,
                },
                () = std::future::ready(()) => break,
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
                let lease = self.update_lease.clone();
                let observation = self.exit_uncertainty.observing(self.update_lease.clone());
                let ended = tokio::task::spawn_blocking(move || {
                    let _lease = lease;
                    end_session(leader)
                })
                .await;
                observation.finish(matches!(ended, Ok(ScopeObservation::NoMembersObserved)));
                // Only now: stopped waiting for, it is waited for again.
                self.leader = None;
            } else if !self.child_reaped {
                // No session leader was available, or prior cleanup did not
                // prove the child ended. No fabricated session observation.
                self.exit_uncertainty.retain(self.update_lease.clone());
            }
            // The exact Child wait is separate from scoped member observation.
            let observation = self.exit_uncertainty.observing(self.update_lease.clone());
            let reaped = tokio::time::timeout(GRACE, self.child.wait())
                .await
                .is_ok_and(|result| result.is_ok());
            self.child_reaped |= reaped;
            observation.finish(reaped);
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            if self.leader.is_some() || !self.child_reaped {
                self.exit_uncertainty.retain(self.update_lease.clone());
            }
            if let Some(leader) = self.leader.take() {
                // Not waited for: nobody is left to tell.
                let lease = self.update_lease.clone();
                drop(std::thread::Builder::new().spawn(move || {
                    let _lease = lease;
                    end_session(leader)
                }));
            }
        }
    }

    /// Stop every process of the session that `leader` leads: as a closed
    /// terminal does, and by force after [`GRACE`]. A program that made a
    /// session of its own is no longer in this one, and goes on.
    fn end_session(leader: Pid) -> ScopeObservation {
        const LOOK: Duration = Duration::from_millis(20);
        let start = std::time::Instant::now();
        let mut asked = false;
        loop {
            let waited = start.elapsed();
            let members = members(leader);
            let signals: &[Signal] = match &members {
                Some(members) if members.is_empty() => return ScopeObservation::NoMembersObserved,
                // A stopped job acts on the first signal once it goes on.
                Some(_) if !asked => &[Signal::HUP, Signal::CONT],
                Some(_) if waited > GRACE => &[Signal::KILL],
                _ => &[],
            };
            asked |= members.is_some();
            for signal in signals {
                for member in members.iter().flatten() {
                    // It may be gone already.
                    let _ = rustix::process::kill_process(*member, *signal);
                }
            }
            if waited > 2 * GRACE {
                let left = members.map(|members| members.len());
                tracing::warn!(?left, "a closed terminal may have left programs running");
                return ScopeObservation::Unknown;
            }
            std::thread::sleep(LOOK);
        }
    }

    /// The live processes of the session that `leader` leads. `None` when the
    /// system did not list its processes.
    fn members(leader: Pid) -> Option<Vec<Pid>> {
        let processes = processes().ok()?.into_iter();
        let members = processes.filter(|(_, session)| *session == Some(leader));
        Some(members.map(|(pid, _)| pid).collect())
    }

    /// Every process that has not ended, and its session. A kernel thread's is
    /// 0, which `rustix::process::getsid` cannot give, so there is none.
    #[cfg(target_os = "linux")]
    fn processes() -> std::io::Result<Vec<(Pid, Option<Pid>)>> {
        let live = std::fs::read_dir("/proc")?.flatten().filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse().ok()?;
            let stat = match std::fs::read(entry.path().join("stat")) {
                Ok(stat) => stat,
                Err(error) if out_of_files(&error) => return Some(Err(error)),
                // It has ended.
                Err(_) => return None,
            };
            // The command's name comes first, in parentheses, and can hold
            // any bytes.
            let stat = String::from_utf8_lossy(&stat);
            let (_, state) = stat.rsplit_once(") ")?;
            if state.starts_with(['Z', 'X']) {
                return None;
            }
            // The state, the parent, the process group and the session.
            let session = state.split(' ').nth(3)?.parse().ok()?;
            Some(Ok((Pid::from_raw(pid)?, Pid::from_raw(session))))
        });
        live.collect()
    }

    #[cfg(target_os = "linux")]
    fn out_of_files(error: &std::io::Error) -> bool {
        use rustix::io::Errno;
        [Errno::MFILE, Errno::NFILE]
            .iter()
            .any(|errno| error.raw_os_error() == Some(errno.raw_os_error()))
    }

    #[cfg(not(target_os = "linux"))]
    fn processes() -> std::io::Result<Vec<(Pid, Option<Pid>)>> {
        let listed = std::process::Command::new("/bin/ps")
            .args(["-axo", "pid=,stat="])
            .env_clear()
            .output()?;
        if !listed.status.success() {
            return Err(std::io::Error::other("ps failed"));
        }
        let live = String::from_utf8_lossy(&listed.stdout)
            .lines()
            .filter_map(|line| {
                let (pid, state) = line.trim().split_once(' ')?;
                if state.trim().starts_with('Z') {
                    return None;
                }
                let pid = Pid::from_raw(pid.parse().ok()?)?;
                Some((pid, rustix::process::getsid(Some(pid)).ok()))
            })
            .collect();
        Ok(live)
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
        pub(in crate::host) fn start(
            _: &Path,
            _: (u16, u16),
            _: super::super::UpdateLease,
            _: crate::host::exit_evidence::ExitUncertainty,
        ) -> Result<(Self, Follower), String> {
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
    fn a_long_mark_is_left_out_and_not_kept() {
        let mut decoder = Decoder::default();
        assert_eq!(decoder.text(b"a\x1b]633;E;"), "a");
        for _ in 0..100 {
            assert_eq!(decoder.text(&[b'x'; 1024]), "");
            assert!(decoder.held.len() <= 7);
        }
        assert_eq!(decoder.text(b"\x1b"), "");
        assert_eq!(decoder.text(b"\\b"), "b");
        assert_eq!(decoder.text(b"\x1b]133;D"), "");
        assert_eq!(decoder.end(), "");
    }
}
