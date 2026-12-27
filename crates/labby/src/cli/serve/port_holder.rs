//! Say which process holds the port that `labby serve` wants. It is never
//! signalled: another Labby installation can be serving on it.

/// The bind failure on `addr`, naming the process that holds `port` when that
/// can be read.
pub(super) fn bind_error(error: std::io::Error, addr: &str, port: u16) -> anyhow::Error {
    let in_use = error.kind() == std::io::ErrorKind::AddrInUse;
    let error = anyhow::Error::from(error);
    if !in_use {
        return error.context(format!("failed to bind HTTP listener on `{addr}`"));
    }
    let holder = holder(port);
    tracing::warn!(
        subsystem = "api_server",
        phase = "listener.port_conflict",
        port,
        holder,
        "port is in use"
    );
    error.context(format!(
        "failed to bind HTTP listener on `{addr}`: port {port} is in use by {holder}; stop it, or choose another port with --port"
    ))
}

#[cfg(target_os = "linux")]
fn holder(port: u16) -> String {
    let Some(pid) = linux::pid_listening_on(port) else {
        return "another process".into();
    };
    crate::process::unix::exe_path(pid).map_or_else(
        || format!("another process (pid {pid})"),
        |executable| describe(pid, &executable),
    )
}

#[cfg(not(target_os = "linux"))]
fn holder(_port: u16) -> String {
    "another process".into()
}

#[cfg(any(target_os = "linux", test))]
fn describe(pid: u32, executable: &std::path::Path) -> String {
    let executable = executable.display().to_string();
    // The kernel marks a running executable that was replaced on disk.
    let executable = executable.strip_suffix(" (deleted)").unwrap_or(&executable);
    let name = executable.rsplit('/').next().unwrap_or(executable);
    if name == "labby" {
        format!("another Labby server (pid {pid}, {executable})")
    } else {
        format!("`{name}` (pid {pid}, {executable})")
    }
}

#[cfg(target_os = "linux")]
mod linux {
    /// Walk `/proc/net/tcp` and `/proc/net/tcp6` to find the inode for a
    /// listening port, then resolve it to a PID by scanning `/proc/*/fd/`.
    pub(super) fn pid_listening_on(port: u16) -> Option<u32> {
        let hex_port = format!("{port:04X}");
        let inode = ["/proc/net/tcp", "/proc/net/tcp6"]
            .into_iter()
            .find_map(|path| find_listening_inode(path, &hex_port))?;

        let target = format!("socket:[{inode}]");
        for entry in std::fs::read_dir("/proc").ok()?.flatten() {
            let pid_str = entry.file_name();
            let Ok(pid) = pid_str.to_string_lossy().parse::<u32>() else {
                continue;
            };
            let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
                continue;
            };
            for fd in fds.flatten() {
                if let Ok(link) = std::fs::read_link(fd.path())
                    && link.to_string_lossy() == target
                {
                    return Some(pid);
                }
            }
        }
        None
    }

    fn find_listening_inode(path: &str, hex_port: &str) -> Option<u64> {
        let table = std::fs::read_to_string(path).ok()?;
        table.lines().skip(1).find_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            let local = cols.get(1)?;
            let state = cols.get(3)?;
            let inode_col = cols.get(9)?;
            let port_part = local.split(':').nth(1)?;
            if state.eq_ignore_ascii_case("0A") && port_part.eq_ignore_ascii_case(hex_port) {
                inode_col.parse::<u64>().ok()
            } else {
                None
            }
        })
    }
}

#[cfg(test)]
#[path = "port_holder_tests.rs"]
mod tests;
