//! What a machine must be before provisioning changes anything on it.

/// The release that the package list and the pinned runtimes are for.
const DISTRIBUTION: (&str, &str) = ("ubuntu", "26.04");
const ARCHITECTURE: &str = "x86_64";

#[derive(Debug, Clone)]
pub(super) struct Host {
    os: &'static str,
    arch: &'static str,
    /// The text of `/etc/os-release`.
    os_release: String,
    root: bool,
    systemd: bool,
}

impl Host {
    pub(super) fn current() -> Self {
        Self {
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            os_release: std::fs::read_to_string("/etc/os-release").unwrap_or_default(),
            #[cfg(unix)]
            root: nix::unistd::Uid::effective().is_root(),
            #[cfg(not(unix))]
            root: false,
            // The check of systemd's own sd_booted().
            systemd: std::path::Path::new("/run/systemd/system").is_dir(),
        }
    }

    /// Why this machine cannot be provisioned; empty when it can. With
    /// `skip_deps` only the user and the service are set up, which need no
    /// particular distribution or CPU type.
    pub(super) fn problems(&self, skip_deps: bool) -> Vec<String> {
        if self.os != "linux" {
            return vec![format!(
                "it runs {}; provisioning needs Linux with systemd",
                self.os
            )];
        }
        let mut problems = Vec::new();
        if !skip_deps {
            let found = (self.release("ID"), self.release("VERSION_ID"));
            if found != (Some(DISTRIBUTION.0), Some(DISTRIBUTION.1)) {
                let found = self
                    .release("PRETTY_NAME")
                    .unwrap_or("an unknown Linux distribution");
                problems.push(format!(
                    "it runs {found}; the packages and runtimes are for Ubuntu 26.04 (--skip-deps leaves them out)"
                ));
            }
            if self.arch != ARCHITECTURE {
                problems.push(format!(
                    "its CPU type is {}; the runtimes are for {ARCHITECTURE} (--skip-deps leaves them out)",
                    self.arch
                ));
            }
        }
        if !self.systemd {
            problems.push("systemd does not run on it; the Labby service needs systemd".into());
        }
        if !self.root {
            problems.push("this command does not run as root; use sudo".into());
        }
        problems
    }

    fn release(&self, key: &str) -> Option<&str> {
        self.os_release.lines().find_map(|line| {
            let value = line.strip_prefix(key)?.strip_prefix('=')?.trim();
            Some(value.trim_matches(['"', '\'']))
        })
    }
}

#[cfg(test)]
#[path = "host_tests.rs"]
pub(super) mod tests;
