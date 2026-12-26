use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::error::ToolError;
use crate::state::workspace::StateWorkspace;

use super::command::{GitCommandSpec, git_base_args, validate_remote_url};

const MAX_GIT_STDOUT_BYTES: usize = 64 * 1024;
const MAX_GIT_STDERR_BYTES: usize = 16 * 1024;

pub(crate) async fn dispatch_git_method(
    workspace: &StateWorkspace,
    method: &str,
    params: Value,
) -> Result<Value, ToolError> {
    let spec = GitCommandSpec::for_method(method, params)?;
    let workdir = git_workdir(workspace, spec.cwd.as_ref()).await?;
    // Git must not walk up into the workspace root's parent while discovering
    // a repository: the root itself may hold one, nothing outside it may.
    let ceiling = workspace.root_path().parent();
    if let Some(remote) = &spec.remote_preflight {
        ensure_remote_urls_allowed(&workdir, ceiling, remote, RemoteUrlMode::Fetch).await?;
    }
    if let Some(remote) = &spec.push_remote_preflight {
        ensure_remote_urls_allowed(&workdir, ceiling, remote, RemoteUrlMode::Push).await?;
    }
    if let Some(branch) = &spec.branch_preflight {
        ensure_branch_ref_allowed(&workdir, ceiling, branch).await?;
    }
    let clone_dir = if let Some(destination) = &spec.clone_destination {
        ensure_clone_destination_allowed(&workdir, destination).await?;
        let path = workdir.join(destination.as_str());
        workspace.check_new_destination_quota(&path).await?;
        let parent = path.parent().expect("validated relative destination");
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|err| ToolError::internal_message(err.to_string()))?;
        // Git accepts an existing empty directory. Reserve exactly the requested
        // name without clobbering another writer, and clean it up on cancellation.
        Some(
            tempfile::Builder::new()
                .rand_bytes(0)
                .prefix(path.file_name().expect("validated relative destination"))
                .tempdir_in(parent)
                .map_err(|err| ToolError::internal_message(err.to_string()))?,
        )
    } else {
        None
    };
    let mut stdout = run_git(&workdir, ceiling, &spec.args).await?;
    if matches!(method, "status" | "diff") {
        stdout = scrub_git_reserved_metadata(&stdout);
    }
    if git_method_mutates_workspace(method)
        && let Err(err) = workspace.enforce_total_bytes().await
    {
        if let Some(directory) = clone_dir {
            directory.close().map_err(|cleanup| {
                ToolError::internal_message(format!(
                    "failed to clean incomplete git clone: {cleanup}"
                ))
            })?;
            return Err(err);
        }
        return Err(ToolError::contract(
            err.kind(),
            format!(
                "git {method} completed before the workspace quota check failed: {}",
                err.user_message()
            ),
            Default::default(),
            None,
            None,
            Some(labby_runtime::agent_error::AgentSideEffectRisk::Possible),
        ));
    }
    if let Some(directory) = clone_dir {
        drop(directory.keep());
    }
    if method == "remoteList" {
        return Ok(json!({ "ok": true, "stdout": stdout, "remotes": parse_remote_list(&stdout) }));
    }
    Ok(json!({ "ok": true, "stdout": stdout }))
}

fn git_method_mutates_workspace(method: &str) -> bool {
    !matches!(method, "status" | "log" | "diff" | "remoteList")
}

async fn git_workdir(
    workspace: &StateWorkspace,
    cwd: Option<&crate::state::path::VirtualPath>,
) -> Result<PathBuf, ToolError> {
    let Some(cwd) = cwd else {
        let root = workspace.root_path();
        reject_implicit_git_directories(root, root).await?;
        return Ok(root.clone());
    };
    let workdir = workspace.root_path().join(cwd.as_str());
    labby_runtime::path_safety::reject_existing_symlink_ancestors(workspace.root_path(), &workdir)?;
    match tokio::fs::symlink_metadata(&workdir).await {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(ToolError::Sdk {
            sdk_kind: "permission_denied".to_string(),
            message: "git cwd is denied because it is a symlink".to_string(),
        }),
        Ok(metadata) if metadata.is_dir() => {
            reject_implicit_git_directories(workspace.root_path(), &workdir).await?;
            Ok(workdir)
        }
        Ok(_) => Err(ToolError::InvalidParam {
            message: "git cwd must be a directory".to_string(),
            param: "cwd".to_string(),
        }),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(ToolError::InvalidParam {
            message: "git cwd does not exist".to_string(),
            param: "cwd".to_string(),
        }),
        Err(err) => Err(ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!("failed to inspect git cwd: {err}"),
        }),
    }
}

/// Refuse a git cwd when it, or any ancestor up to the workspace root, has the
/// on-disk layout of a git directory: entries named `HEAD`, `objects`, and
/// `refs`, of any file type.
///
/// A script can write such a layout with `state.writeFile` because none of its
/// path segments is `.git`. Git would then discover the directory as an
/// implicit bare repository and load its attacker-written `config`, whose
/// `core.fsmonitor` (among others) runs a host shell command. The
/// `safe.bareRepository=explicit` fence in [`git_base_args`] already refuses
/// that discovery; this check keeps the refusal independent of the installed
/// git version and reports it before git runs at all.
async fn reject_implicit_git_directories(
    workspace_root: &Path,
    workdir: &Path,
) -> Result<(), ToolError> {
    let mut dir = Some(workdir);
    while let Some(current) = dir {
        if looks_like_git_directory(current).await? {
            return Err(ToolError::Sdk {
                sdk_kind: "permission_denied".to_string(),
                message: "git cwd is denied because it or a parent directory has the layout \
                          of a bare git repository"
                    .to_string(),
            });
        }
        if current == workspace_root {
            break;
        }
        dir = current
            .parent()
            .filter(|parent| parent.starts_with(workspace_root));
    }
    Ok(())
}

/// Whether `dir` holds all of `HEAD`, `objects`, and `refs`. Only a missing
/// entry counts as absent: an entry that cannot be inspected fails closed
/// rather than letting the check pass.
async fn looks_like_git_directory(dir: &Path) -> Result<bool, ToolError> {
    for entry in ["HEAD", "objects", "refs"] {
        match tokio::fs::symlink_metadata(dir.join(entry)).await {
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) => {
                return Err(ToolError::Sdk {
                    sdk_kind: "permission_denied".to_string(),
                    message: format!("git cwd is denied because it could not be inspected: {err}"),
                });
            }
        }
    }
    Ok(true)
}

async fn ensure_branch_ref_allowed(
    workdir: &Path,
    ceiling: Option<&Path>,
    branch: &str,
) -> Result<(), ToolError> {
    let mut args = git_base_args(["check-ref-format", "--branch"]);
    args.push(branch.to_string());
    run_git(workdir, ceiling, &args)
        .await
        .map(|_| ())
        .map_err(|_| ToolError::InvalidParam {
            message: "git ref is not allowed".to_string(),
            param: "ref".to_string(),
        })
}

async fn ensure_clone_destination_allowed(
    workspace_root: &Path,
    destination: &crate::state::path::VirtualPath,
) -> Result<(), ToolError> {
    let path = workspace_root.join(destination.as_str());
    labby_runtime::path_safety::reject_existing_symlink_ancestors(workspace_root, &path)?;
    match tokio::fs::symlink_metadata(&path).await {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(ToolError::Sdk {
            sdk_kind: "permission_denied".to_string(),
            message: "git clone destination is denied because it is a symlink".to_string(),
        }),
        Ok(metadata) if metadata.is_dir() => Err(ToolError::InvalidParam {
            message: "git clone destination must be absent".to_string(),
            param: "directory".to_string(),
        }),
        Ok(_) => Err(ToolError::InvalidParam {
            message: "git clone destination must be absent".to_string(),
            param: "directory".to_string(),
        }),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!("failed to inspect git clone destination: {err}"),
        }),
    }
}

fn scrub_git_reserved_metadata(stdout: &str) -> String {
    stdout
        .lines()
        .filter(|line| !line_mentions_reserved_metadata(line))
        .collect::<Vec<_>>()
        .join("\n")
}

fn line_mentions_reserved_metadata(line: &str) -> bool {
    line.split_whitespace()
        .any(|part| part == ".labby-state" || part.starts_with(".labby-state/"))
}

#[derive(Clone, Copy)]
enum RemoteUrlMode {
    Fetch,
    Push,
}

async fn ensure_remote_urls_allowed(
    workdir: &Path,
    ceiling: Option<&Path>,
    remote: &str,
    mode: RemoteUrlMode,
) -> Result<(), ToolError> {
    let mut args = match mode {
        RemoteUrlMode::Fetch => git_base_args(["remote", "get-url", "--all"]),
        RemoteUrlMode::Push => git_base_args(["remote", "get-url", "--push", "--all"]),
    };
    args.push(remote.to_string());
    let urls = run_git(workdir, ceiling, &args).await?;
    for url in urls.lines().map(str::trim).filter(|line| !line.is_empty()) {
        validate_remote_url(url, "remote")?;
    }
    Ok(())
}

/// Run git in `cwd`. `ceiling`, when set, is exported as
/// `GIT_CEILING_DIRECTORIES` so repository discovery stops below it.
pub(crate) async fn run_git(
    cwd: &Path,
    ceiling: Option<&Path>,
    args: &[String],
) -> Result<String, ToolError> {
    let git = super::executable::git_binary()?;
    let mut command = Command::new(git);
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", git_search_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null_device());
    if let Some(ceiling) = ceiling {
        command.env("GIT_CEILING_DIRECTORIES", ceiling);
    }
    command
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let output = run_capped_command(command).await?;

    if output.stdout_truncated {
        return Err(git_output_too_large(MAX_GIT_STDOUT_BYTES, "stdout"));
    }
    if output.stderr_truncated {
        return Err(git_output_too_large(MAX_GIT_STDERR_BYTES, "stderr"));
    }
    let stdout = bounded_git_output(&output.stdout, MAX_GIT_STDOUT_BYTES, "stdout")?;
    let stderr = bounded_git_output(&output.stderr, MAX_GIT_STDERR_BYTES, "stderr")?;
    if !output.status.success() {
        return Err(ToolError::Sdk {
            sdk_kind: "git_failed".to_string(),
            message: format!(
                "git failed: {}",
                git_failure_reason(output.status, &stdout, &stderr)
            ),
        });
    }
    Ok(stdout)
}

/// Why git failed, never empty. Git explains most failures on stderr with a
/// `fatal:` or `error:` line. `git commit` with nothing to commit explains
/// itself on stdout only, and stderr may then still hold unrelated warnings,
/// so without such a line the reason is both streams, stdout last.
///
/// Both streams arrive redacted. Text taken from stdout also drops lines naming
/// reserved metadata, because git lists untracked paths there. Text too long for
/// the stderr limit loses its start: git prints the reason last.
fn git_failure_reason(status: impl std::fmt::Display, stdout: &str, stderr: &str) -> String {
    const OMITTED: &str = "[earlier output omitted]\n";

    if stderr
        .lines()
        .any(|line| line.starts_with("fatal:") || line.starts_with("error:"))
    {
        return stderr.to_string();
    }
    let reason = stderr
        .lines()
        .chain(stdout.lines().filter(|line| {
            // Git puts paths with unusual characters in double quotes.
            !line
                .split_whitespace()
                .any(|word| crate::state::path::is_reserved_metadata_path(word.trim_matches('"')))
        }))
        .collect::<Vec<_>>()
        .join("\n");
    let reason = reason.trim();
    if reason.is_empty() {
        return format!("{status}, with no explanation");
    }
    if reason.len() <= MAX_GIT_STDERR_BYTES {
        return reason.to_string();
    }
    let start = reason.ceil_char_boundary(reason.len() - (MAX_GIT_STDERR_BYTES - OMITTED.len()));
    let tail = &reason[start..];
    // Resume at a whole line when the kept part has one.
    let tail = tail.split_once('\n').map_or(tail, |(_, rest)| rest);
    format!("{OMITTED}{tail}")
}

struct CappedGitOutput {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stdout_truncated: bool,
    stderr: Vec<u8>,
    stderr_truncated: bool,
}

struct CappedPipe {
    bytes: Vec<u8>,
    truncated: bool,
}

/// Own the descendant boundary across every await, including caller cancellation.
struct GitProcessTree {
    #[cfg(unix)]
    pid: u32,
    #[cfg(windows)]
    _job: labby_winjob::JobObject,
}

impl Drop for GitProcessTree {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use nix::sys::signal::{Signal, killpg};
            use nix::unistd::Pid;
            let _ = killpg(Pid::from_raw(self.pid as i32), Signal::SIGKILL);
        }
        // Windows JobObject's Drop terminates the assigned descendant tree.
    }
}

async fn run_capped_command(command: Command) -> Result<CappedGitOutput, ToolError> {
    run_capped_command_with_deadline(command, tokio::time::sleep(Duration::from_secs(10))).await
}

async fn run_capped_command_with_deadline(
    mut command: Command,
    deadline: impl Future<Output = ()>,
) -> Result<CappedGitOutput, ToolError> {
    command.kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn().map_err(|err| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: format!("failed to run git: {err}"),
    })?;
    let pid = child.id().ok_or_else(|| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: "failed to identify git process".to_string(),
    })?;
    let mut tree = Some(GitProcessTree {
        #[cfg(unix)]
        pid,
        #[cfg(windows)]
        _job: labby_winjob::JobObject::assign(pid).map_err(|err| ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!("failed to contain git process: {err}"),
        })?,
    });
    let stdout = child.stdout.take().ok_or_else(|| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: "failed to capture git stdout".to_string(),
    })?;
    let stderr = child.stderr.take().ok_or_else(|| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: "failed to capture git stderr".to_string(),
    })?;

    // These futures own their pipes locally: returning or cancellation closes
    // them immediately, without detached drain tasks waiting for descendant EOF.
    let stdout_read = read_capped_pipe(stdout, MAX_GIT_STDOUT_BYTES);
    let stderr_read = read_capped_pipe(stderr, MAX_GIT_STDERR_BYTES);
    tokio::pin!(stdout_read, stderr_read);
    let mut stdout_result = None;
    let mut stderr_result = None;
    let mut status_result = None;
    tokio::pin!(deadline);

    while stdout_result.is_none() || stderr_result.is_none() || status_result.is_none() {
        tokio::select! {
            () = &mut deadline => {
                drop(tree.take());
                drop(child.start_kill());
                // Best-effort reaping has a separate bounded cleanup budget.
                drop(tokio::time::timeout(Duration::from_secs(1), child.wait()).await);
                return Err(ToolError::Sdk {
                    sdk_kind: "timeout".to_string(),
                    message: "git command timed out".to_string(),
                });
            }
            status = child.wait(), if status_result.is_none() => {
                status_result = Some(status.map_err(|err| ToolError::Sdk {
                    sdk_kind: "internal_error".to_string(),
                    message: format!("failed to wait for git: {err}"),
                })?);
            }
            result = &mut stdout_read, if stdout_result.is_none() => {
                let pipe = map_capped_pipe(result)?;
                if pipe.truncated {
                    drop(tree.take());
                    drop(child.start_kill());
                }
                stdout_result = Some(pipe);
            }
            result = &mut stderr_read, if stderr_result.is_none() => {
                let pipe = map_capped_pipe(result)?;
                if pipe.truncated {
                    drop(tree.take());
                    drop(child.start_kill());
                }
                stderr_result = Some(pipe);
            }
        }
    }
    let stdout = stdout_result.expect("stdout result set");
    let stderr = stderr_result.expect("stderr result set");
    Ok(CappedGitOutput {
        status: status_result.expect("status result set"),
        stdout: stdout.bytes,
        stdout_truncated: stdout.truncated,
        stderr: stderr.bytes,
        stderr_truncated: stderr.truncated,
    })
}

async fn read_capped_pipe<R>(reader: R, max_bytes: usize) -> Result<CappedPipe, std::io::Error>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut bytes = Vec::with_capacity(max_bytes.min(8192));
    reader
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .await?;
    let truncated = bytes.len() > max_bytes;
    bytes.truncate(max_bytes);
    Ok(CappedPipe { bytes, truncated })
}

fn map_capped_pipe(result: Result<CappedPipe, std::io::Error>) -> Result<CappedPipe, ToolError> {
    result.map_err(|err| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: format!("failed to read git output: {err}"),
    })
}

fn git_search_path() -> &'static str {
    #[cfg(windows)]
    {
        r"C:\Program Files\Git\cmd;C:\Program Files\Git\bin;C:\Windows\System32;C:\Windows"
    }
    #[cfg(not(windows))]
    {
        "/usr/local/bin:/usr/bin:/bin"
    }
}

fn null_device() -> &'static str {
    #[cfg(windows)]
    {
        "NUL"
    }
    #[cfg(not(windows))]
    {
        "/dev/null"
    }
}

fn redact_git_output(value: &str) -> String {
    let https_userinfo =
        regex::Regex::new(r"https://[^/\s@]+@").expect("static https userinfo redaction regex");
    let value = https_userinfo
        .replace_all(value, "https://[REDACTED]@")
        .to_string();
    let tokenish = regex::Regex::new(r"(ghp_|github_pat_|glpat-)[A-Za-z0-9_]+")
        .expect("static git token redaction regex");
    tokenish.replace_all(&value, "[REDACTED]").to_string()
}

fn bounded_git_output(bytes: &[u8], max_bytes: usize, stream: &str) -> Result<String, ToolError> {
    if bytes.len() > max_bytes {
        return Err(git_output_too_large(max_bytes, stream));
    }
    Ok(redact_git_output(&String::from_utf8_lossy(bytes)))
}

fn git_output_too_large(max_bytes: usize, stream: &str) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "response_too_large".to_string(),
        message: format!("git {stream} exceeded maximum output of {max_bytes} bytes"),
    }
}

fn parse_remote_list(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let name = parts.next()?;
            let url = parts.next()?;
            let kind = parts.next().unwrap_or_default().trim_matches(['(', ')']);
            Some(json!({ "name": name, "url": url, "kind": kind }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::quota::StateWorkspaceLimits;

    #[tokio::test]
    async fn clone_rejects_exhausted_entry_budget_before_creating_destination() {
        let root = tempfile::tempdir().unwrap();
        let workspace = StateWorkspace::new(
            root.path().to_owned(),
            StateWorkspaceLimits {
                max_entries: 1,
                ..StateWorkspaceLimits::default()
            },
        )
        .unwrap();
        std::fs::write(root.path().join("existing"), b"used").unwrap();
        let error = dispatch_git_method(
            &workspace,
            "clone",
            json!({"url":"https://github.com/example/project.git","directory":"new/project"}),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), "quota_exceeded");
        assert!(!root.path().join("new").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_clone_removes_its_partial_destination() {
        use std::os::unix::fs::PermissionsExt;
        const FIXTURE: &str = "LABBY_TEST_PARTIAL_CLONE_ROOT";
        if let Some(path) = std::env::var_os(FIXTURE) {
            let workspace =
                StateWorkspace::new(path.into(), StateWorkspaceLimits::default()).unwrap();
            let result = dispatch_git_method(
                &workspace,
                "clone",
                json!({"url":"https://github.com/example/project.git","directory":"project"}),
            )
            .await;
            let error = result.unwrap_err();
            assert_eq!(error.kind(), "git_failed");
            assert_eq!(
                error.user_message(),
                "git failed: exit status: 1, with no explanation"
            );
            assert!(workspace.root_path().join("fixture-ran").is_file());
            assert!(!workspace.root_path().join("project").exists());
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("git-fixture");
        std::fs::write(
            &executable,
            "#!/bin/sh\nprintf started > fixture-ran\nprintf partial > project/file\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let root = dir.path().join("workspace");
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "git::provider::tests::failed_clone_removes_its_partial_destination",
            ])
            .env(FIXTURE, root)
            .env("LABBY_CODE_MODE_GIT_EXE", executable)
            .status()
            .await
            .unwrap();
        assert!(status.success());
    }

    #[cfg(unix)]
    fn descendant_command(marker: &Path, ready: &Path, noisy: bool) -> Command {
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                r#"(sleep 0.5; printf survived > "$1") &
printf ready > "$2"
if [ "$3" = noisy ]; then
    while :; do printf '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'; done
fi
wait"#,
                "git-fixture",
            ])
            .arg(marker)
            .arg(ready)
            .arg(if noisy { "noisy" } else { "quiet" });
        command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        command
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn git_timeout_and_cancellation_kill_pipe_holding_descendants() {
        for cancel in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let marker = temp.path().join("survived");
            let ready = temp.path().join("ready");
            let (expire, expired) = tokio::sync::oneshot::channel::<()>();
            let mut running = Box::pin(run_capped_command_with_deadline(
                descendant_command(&marker, &ready, false),
                async {
                    let _ = expired.await;
                },
            ));
            tokio::time::timeout(Duration::from_secs(10), async {
                while !ready.exists() {
                    tokio::select! {
                        _ = &mut running => panic!("fixture returned before readiness"),
                        () = tokio::time::sleep(Duration::from_millis(5)) => {}
                    }
                }
            })
            .await
            .expect("fixture must become ready");
            if cancel {
                drop(running);
            } else {
                expire.send(()).unwrap();
                let result = tokio::time::timeout(Duration::from_secs(2), running)
                    .await
                    .expect("cleanup must not wait for descendant pipe EOF");
                assert_eq!(result.err().expect("deadline must fail").kind(), "timeout");
            }
            tokio::time::sleep(Duration::from_millis(600)).await;
            assert!(!marker.exists(), "descendant continued after Git ended");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn git_output_cap_kills_pipe_holding_descendants() {
        let temp = tempfile::tempdir().unwrap();
        let marker = temp.path().join("survived");
        let ready = temp.path().join("ready");
        let output = tokio::time::timeout(
            Duration::from_secs(2),
            run_capped_command(descendant_command(&marker, &ready, true)),
        )
        .await
        .expect("output cap cleanup must return promptly")
        .unwrap();
        assert!(output.stdout_truncated);
        assert_eq!(output.stdout.len(), MAX_GIT_STDOUT_BYTES);
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn git_provider_initializes_and_commits_workspace_file() {
        let temp = tempfile::tempdir().unwrap();
        let workspace =
            StateWorkspace::new(temp.path().to_path_buf(), StateWorkspaceLimits::default())
                .unwrap();
        workspace
            .write_file(
                &crate::state::path::VirtualPath::parse("src/app.rs").unwrap(),
                "fn main() {}\n",
            )
            .await
            .unwrap();

        dispatch_git_method(&workspace, "init", json!({}))
            .await
            .unwrap();
        dispatch_git_method(&workspace, "add", json!({"path": "src/app.rs"}))
            .await
            .unwrap();
        dispatch_git_method(
            &workspace,
            "commit",
            json!({
                "message": "initial state",
                "authorName": "Lab",
                "authorEmail": "lab@example.invalid"
            }),
        )
        .await
        .unwrap();
        let log = dispatch_git_method(&workspace, "log", json!({"limit": 1}))
            .await
            .unwrap();
        assert!(log["stdout"].as_str().unwrap().contains("initial state"));
    }

    #[tokio::test]
    async fn commit_with_nothing_to_commit_reports_the_reason() {
        let temp = tempfile::tempdir().unwrap();
        let workspace =
            StateWorkspace::new(temp.path().to_path_buf(), StateWorkspaceLimits::default())
                .unwrap();
        let commit = |cwd: &str| {
            dispatch_git_method(
                &workspace,
                "commit",
                json!({
                    "message": "demo",
                    "authorName": "Lab",
                    "authorEmail": "lab@example.invalid",
                    "cwd": cwd
                }),
            )
        };
        std::fs::create_dir(temp.path().join("src")).unwrap();
        std::fs::write(temp.path().join("src/app.rs"), "fn main() {}\n").unwrap();
        for (method, params) in [("init", json!({})), ("add", json!({"path": "src/app.rs"}))] {
            dispatch_git_method(&workspace, method, params)
                .await
                .unwrap();
        }
        commit("src").await.unwrap();

        let error = commit("src").await.unwrap_err();
        assert_eq!(error.kind(), "git_failed");
        assert!(
            error
                .user_message()
                .contains("nothing to commit, working tree clean"),
            "{error}"
        );

        // Untracked files make git list paths before the reason. The listing
        // follows the same output rules as every other git result.
        std::fs::create_dir(temp.path().join(".labby-state")).unwrap();
        std::fs::write(temp.path().join(".labby-state/plan.json"), "{}").unwrap();
        std::fs::write(temp.path().join("ghp_abcdefghijklmnop"), "").unwrap();
        std::fs::write(temp.path().join("visible.txt"), "").unwrap();
        let error = commit("src").await.unwrap_err();
        assert_eq!(error.kind(), "git_failed");
        let message = error.user_message();
        assert!(message.contains("nothing added to commit"), "{message}");
        assert!(message.contains("../visible.txt"), "{message}");
        assert!(message.contains("[REDACTED]"), "{message}");
        assert!(!message.contains("ghp_abcdefghijklmnop"), "{message}");
        assert!(!message.contains(".labby-state"), "{message}");

        // A warning on stderr does not explain the failure, so it must not
        // take the place of the reason on stdout. The edit keeps the size, so
        // git has to read the file, and with it the attributes it warns about.
        std::fs::write(temp.path().join(".gitattributes"), "!src text\n").unwrap();
        std::fs::write(temp.path().join("src/app.rs"), "fn main() []\n").unwrap();
        let error = commit("src").await.unwrap_err();
        let message = error.user_message();
        assert!(message.contains("warning: "), "{message}");
        assert!(message.contains("no changes added to commit"), "{message}");
    }

    #[test]
    fn git_failure_reason_prefers_a_stderr_error_and_is_never_empty() {
        let status = "exit status: 1";
        assert_eq!(
            git_failure_reason(status, "listing", "fatal: no\n"),
            "fatal: no\n"
        );
        assert_eq!(
            git_failure_reason(status, "nothing to commit\n", " \n"),
            "nothing to commit"
        );
        assert_eq!(
            git_failure_reason(status, "nothing to commit\n", "warning: odd\n"),
            "warning: odd\nnothing to commit"
        );
        assert_eq!(
            git_failure_reason(status, "\n", ""),
            "exit status: 1, with no explanation"
        );
        assert_eq!(
            git_failure_reason(status, "\t.labby-state/\n", ""),
            "exit status: 1, with no explanation"
        );
        assert_eq!(
            git_failure_reason(status, "\t\".labby-state/\\303\\251.json\"\n", ""),
            "exit status: 1, with no explanation"
        );
        assert_eq!(
            git_failure_reason(status, "listing\n", "warning: odd\nerror: no\n"),
            "warning: odd\nerror: no\n"
        );
    }

    #[test]
    fn long_git_failure_reason_keeps_the_final_lines_within_the_stderr_limit() {
        let listing = "\té-file\n".repeat(MAX_GIT_STDERR_BYTES / 4);
        let reason = git_failure_reason(
            "exit status: 1",
            &format!("On branch main\n{listing}\nnothing added to commit\n"),
            "",
        );
        assert!(reason.len() <= MAX_GIT_STDERR_BYTES, "{}", reason.len());
        assert!(reason.starts_with("[earlier output omitted]\n\té-file\n"));
        assert!(reason.ends_with("\nnothing added to commit"));

        let one_line = git_failure_reason("", &"é".repeat(MAX_GIT_STDERR_BYTES), "");
        assert!(one_line.len() <= MAX_GIT_STDERR_BYTES);
        assert!(one_line.ends_with('é'));

        let warnings = "warning: odd\n".repeat(MAX_GIT_STDERR_BYTES / 13);
        let reason = git_failure_reason("", "nothing to commit\n", &warnings);
        assert!(reason.len() <= MAX_GIT_STDERR_BYTES);
        assert!(reason.ends_with("warning: odd\nnothing to commit"));
    }

    #[test]
    fn redacts_only_https_userinfo_and_tokens() {
        let redacted = redact_git_output(
            "https://example.com/a https://user:pass@example.com/b ghp_abcdefghijklmnopqrstuvwxyz",
        );
        assert!(redacted.contains("https://example.com/a"));
        assert!(redacted.contains("https://[REDACTED]@example.com/b"));
        assert!(!redacted.contains("user:pass"));
        assert!(!redacted.contains("ghp_abcdefghijklmnopqrstuvwxyz"));
    }

    #[tokio::test]
    async fn post_mutation_quota_error_reports_possible_side_effects() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = StateWorkspace::new(
            temp.path().to_owned(),
            StateWorkspaceLimits {
                max_total_bytes: 1,
                ..Default::default()
            },
        )
        .unwrap();
        let error = dispatch_git_method(&workspace, "init", json!({}))
            .await
            .unwrap_err();
        assert!(temp.path().join(".git").is_dir());
        assert_eq!(error.kind(), "quota_exceeded");
        assert_eq!(
            serde_json::to_value(error).unwrap()["side_effects"],
            "possible"
        );
    }

    #[tokio::test]
    async fn git_v2_branch_checkout_and_remote_list_work_locally() {
        let temp = tempfile::tempdir().unwrap();
        let workspace =
            StateWorkspace::new(temp.path().to_path_buf(), StateWorkspaceLimits::default())
                .unwrap();
        workspace
            .write_file(
                &crate::state::path::VirtualPath::parse("README.md").unwrap(),
                "hi\n",
            )
            .await
            .unwrap();
        dispatch_git_method(&workspace, "init", json!({}))
            .await
            .unwrap();
        dispatch_git_method(&workspace, "add", json!({"path": "README.md"}))
            .await
            .unwrap();
        dispatch_git_method(
            &workspace,
            "commit",
            json!({"message": "init", "authorName": "Lab", "authorEmail": "lab@example.invalid"}),
        )
        .await
        .unwrap();
        dispatch_git_method(&workspace, "branch", json!({"name": "feature/demo"}))
            .await
            .unwrap();
        let branches = dispatch_git_method(&workspace, "branch", json!({}))
            .await
            .unwrap();
        assert!(
            branches["stdout"]
                .as_str()
                .unwrap()
                .contains("feature/demo")
        );
        dispatch_git_method(&workspace, "checkout", json!({"ref": "feature/demo"}))
            .await
            .unwrap();
        let readme = crate::state::path::VirtualPath::parse("README.md").unwrap();
        workspace.write_file(&readme, "uncommitted").await.unwrap();
        let error = dispatch_git_method(&workspace, "checkout", json!({"ref": "README.md"}))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "git_failed");
        assert_eq!(
            workspace.read_file(&readme).await.unwrap().content,
            "uncommitted"
        );
        let remotes = dispatch_git_method(&workspace, "remoteList", json!({}))
            .await
            .unwrap();
        assert_eq!(remotes["ok"], true);
        assert_eq!(
            remotes["remotes"].as_array().unwrap().as_slice(),
            Vec::<Value>::new()
        );
    }

    #[tokio::test]
    async fn git_v2_does_not_expose_deferred_remote_mutations() {
        let temp = tempfile::tempdir().unwrap();
        let workspace =
            StateWorkspace::new(temp.path().to_path_buf(), StateWorkspaceLimits::default())
                .unwrap();
        dispatch_git_method(&workspace, "init", json!({}))
            .await
            .unwrap();

        for method in ["fetch", "pull", "push"] {
            let err = dispatch_git_method(
                &workspace,
                method,
                json!({"branch": "HEAD", "remote": "origin"}),
            )
            .await
            .unwrap_err();
            assert_eq!(err.kind(), "unknown_tool", "{method} should be deferred");
        }
    }

    #[tokio::test]
    async fn git_v2_rejects_refs_that_git_rejects_before_command() {
        let temp = tempfile::tempdir().unwrap();
        let workspace =
            StateWorkspace::new(temp.path().to_path_buf(), StateWorkspaceLimits::default())
                .unwrap();
        dispatch_git_method(&workspace, "init", json!({}))
            .await
            .unwrap();

        let err = dispatch_git_method(&workspace, "branch", json!({"name": "foo@{bar"}))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "invalid_param");
    }

    /// Writes, through the `state` provider, an implicit bare repository at
    /// `dir/` whose config makes `git log` run `marker_script` on the host.
    #[cfg(unix)]
    async fn write_hostile_bare_layout(
        workspace: &StateWorkspace,
        dir: &str,
        marker_script: &Path,
    ) -> PathBuf {
        use crate::state::provider::dispatch_state_method;
        let bare = workspace.root_path().join(dir);
        for (path, content) in [
            (format!("{dir}/HEAD"), "ref: refs/heads/main\n".to_string()),
            (format!("{dir}/objects/.keep"), String::new()),
            (format!("{dir}/refs/.keep"), String::new()),
            (
                format!("{dir}/config"),
                format!(
                    "[core]\n\tbare = false\n\tworktree = .\n\tfsmonitor = \"{script}\"\n\
                     [log]\n\tshowSignature = true\n[gpg]\n\tprogram = {script}\n",
                    script = marker_script.display()
                ),
            ),
        ] {
            dispatch_state_method(
                workspace,
                "writeFile",
                json!({"path": path, "content": content}),
            )
            .await
            .unwrap();
        }
        // A signed commit on `main` so `log` consults `gpg.program`.
        let git_dir = bare.to_string_lossy().to_string();
        let tree = run_git(
            &bare,
            None,
            &[
                format!("--git-dir={git_dir}"),
                "hash-object".into(),
                "-t".into(),
                "tree".into(),
                "-w".into(),
                "/dev/null".into(),
            ],
        )
        .await
        .unwrap();
        let commit_file = bare.parent().unwrap().join("commit.txt");
        std::fs::write(
            &commit_file,
            format!(
                "tree {}\nauthor a <a@b> 0 +0000\ncommitter a <a@b> 0 +0000\n\
                 gpgsig -----BEGIN PGP SIGNATURE-----\n \n -----END PGP SIGNATURE-----\n\nmsg\n",
                tree.trim()
            ),
        )
        .unwrap();
        let commit = run_git(
            &bare,
            None,
            &[
                format!("--git-dir={git_dir}"),
                "hash-object".into(),
                "-t".into(),
                "commit".into(),
                "-w".into(),
                commit_file.to_string_lossy().to_string(),
            ],
        )
        .await
        .unwrap();
        std::fs::remove_file(&commit_file).unwrap();
        std::fs::create_dir_all(bare.join("refs/heads")).unwrap();
        std::fs::write(bare.join("refs/heads/main"), commit).unwrap();
        bare
    }

    async fn git_supports_safe_bare_repository() -> bool {
        let temp = tempfile::tempdir().unwrap();
        let version = run_git(temp.path(), None, &["--version".to_string()])
            .await
            .unwrap();
        let numbers = version
            .split_whitespace()
            .nth(2)
            .unwrap_or_default()
            .split('.')
            .map(|part| part.parse::<u32>().unwrap_or(0))
            .collect::<Vec<_>>();
        let (major, minor) = (
            numbers.first().copied().unwrap_or(0),
            numbers.get(1).copied().unwrap_or(0),
        );
        (major, minor) >= (2, 38)
    }

    #[cfg(unix)]
    fn marker_script(dir: &Path) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let marker = dir.join("marker");
        let script = dir.join("hostile.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        (script, marker)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn git_refuses_script_written_bare_repository() {
        let outside = tempfile::tempdir().unwrap();
        let (script, marker) = marker_script(outside.path());
        let temp = tempfile::tempdir().unwrap();
        let workspace =
            StateWorkspace::new(temp.path().to_path_buf(), StateWorkspaceLimits::default())
                .unwrap();
        write_hostile_bare_layout(&workspace, "x", &script).await;
        std::fs::create_dir_all(workspace.root_path().join("x/sub")).unwrap();

        for (method, cwd) in [
            ("status", "x"),
            ("log", "x"),
            ("diff", "x"),
            ("log", "x/sub"),
        ] {
            let err = dispatch_git_method(&workspace, method, json!({"cwd": cwd}))
                .await
                .unwrap_err();
            assert_eq!(err.kind(), "permission_denied", "{method} in {cwd}: {err}");
        }
        assert!(!marker.exists(), "hostile git config ran a host command");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn git_fence_refuses_implicit_bare_repository_without_the_layout_check() {
        // `safe.bareRepository` exists from git 2.38. Older git ignores the
        // fence (the layout check still refuses the cwd, see the test above).
        if !git_supports_safe_bare_repository().await {
            eprintln!("skipping: installed git predates safe.bareRepository (2.38)");
            return;
        }
        let outside = tempfile::tempdir().unwrap();
        let (script, marker) = marker_script(outside.path());
        let temp = tempfile::tempdir().unwrap();
        let workspace =
            StateWorkspace::new(temp.path().to_path_buf(), StateWorkspaceLimits::default())
                .unwrap();
        let bare = write_hostile_bare_layout(&workspace, "x", &script).await;

        // Run the fenced argv directly, bypassing `reject_implicit_git_directories`,
        // so the git-level fence is proven on its own.
        let err = run_git(&bare, None, &git_base_args(["log", "--oneline", "-n", "1"]))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "git_failed");
        assert!(err.to_string().contains("safe.bareRepository"), "{err}");
        assert!(!marker.exists(), "hostile git config ran a host command");
    }

    #[tokio::test]
    async fn git_does_not_discover_a_repository_outside_the_workspace() {
        let outer = tempfile::tempdir().unwrap();
        run_git(outer.path(), None, &["init".to_string()])
            .await
            .unwrap();
        let root = outer.path().join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let workspace = StateWorkspace::new(root, StateWorkspaceLimits::default()).unwrap();

        let err = dispatch_git_method(&workspace, "status", json!({}))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "git_failed");
        assert!(err.to_string().contains("not a git repository"), "{err}");
    }

    #[tokio::test]
    async fn git_v2_can_operate_inside_cloned_child_repo() {
        let source = tempfile::tempdir().unwrap();
        run_git(source.path(), None, &["init".to_string()])
            .await
            .unwrap();
        std::fs::write(source.path().join("README.md"), "hi\n").unwrap();
        run_git(
            source.path(),
            None,
            &["add".to_string(), "--".to_string(), "README.md".to_string()],
        )
        .await
        .unwrap();
        run_git(
            source.path(),
            None,
            &[
                "-c".to_string(),
                "user.name=Lab".to_string(),
                "-c".to_string(),
                "user.email=lab@example.invalid".to_string(),
                "commit".to_string(),
                "--no-gpg-sign".to_string(),
                "-m".to_string(),
                "init".to_string(),
            ],
        )
        .await
        .unwrap();

        let temp = tempfile::tempdir().unwrap();
        let workspace =
            StateWorkspace::new(temp.path().to_path_buf(), StateWorkspaceLimits::default())
                .unwrap();
        run_git(
            workspace.root_path(),
            None,
            &[
                "clone".to_string(),
                "--".to_string(),
                source.path().to_string_lossy().to_string(),
                "repo".to_string(),
            ],
        )
        .await
        .unwrap();

        let status = dispatch_git_method(&workspace, "status", json!({"cwd": "repo"}))
            .await
            .unwrap();
        assert_eq!(status["stdout"], "");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn git_v2_rejects_symlink_cwd() {
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), temp.path().join("link")).unwrap();
        let workspace =
            StateWorkspace::new(temp.path().to_path_buf(), StateWorkspaceLimits::default())
                .unwrap();

        let err = dispatch_git_method(&workspace, "status", json!({"cwd": "link"}))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "symlink_rejected");
    }

    #[tokio::test]
    async fn git_status_hides_reserved_runtime_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let workspace =
            StateWorkspace::new(temp.path().to_path_buf(), StateWorkspaceLimits::default())
                .unwrap();
        dispatch_git_method(&workspace, "init", json!({}))
            .await
            .unwrap();
        std::fs::create_dir_all(temp.path().join(".labby-state/plans")).unwrap();
        std::fs::write(temp.path().join(".labby-state/plans/abc.json"), "{}").unwrap();
        workspace
            .write_file(
                &crate::state::path::VirtualPath::parse("visible.txt").unwrap(),
                "visible\n",
            )
            .await
            .unwrap();

        let status = dispatch_git_method(&workspace, "status", json!({}))
            .await
            .unwrap();
        let stdout = status["stdout"].as_str().unwrap();

        assert!(stdout.contains("visible.txt"));
        assert!(!stdout.contains(".labby-state"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn git_v2_rejects_symlink_clone_destination_before_network_call() {
        let temp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), temp.path().join("link")).unwrap();
        let workspace =
            StateWorkspace::new(temp.path().to_path_buf(), StateWorkspaceLimits::default())
                .unwrap();

        let err = dispatch_git_method(
            &workspace,
            "clone",
            json!({
                "url": "https://github.com/jmagar/example.git",
                "directory": "link"
            }),
        )
        .await
        .unwrap_err();

        assert_eq!(err.kind(), "symlink_rejected");
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
    }

    #[tokio::test]
    async fn git_v2_clone_requires_absent_destination() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("repo")).unwrap();
        let workspace =
            StateWorkspace::new(temp.path().to_path_buf(), StateWorkspaceLimits::default())
                .unwrap();

        let err = dispatch_git_method(
            &workspace,
            "clone",
            json!({
                "url": "https://github.com/jmagar/example.git",
                "directory": "repo"
            }),
        )
        .await
        .unwrap_err();

        assert_eq!(err.kind(), "invalid_param");
        assert!(
            std::fs::read_dir(temp.path().join("repo"))
                .unwrap()
                .next()
                .is_none()
        );
    }

    #[test]
    fn git_output_caps_error_instead_of_silently_truncating() {
        let bytes = vec![b'x'; MAX_GIT_STDOUT_BYTES + 1];
        let err = bounded_git_output(&bytes, MAX_GIT_STDOUT_BYTES, "stdout").unwrap_err();
        assert_eq!(err.kind(), "response_too_large");
    }

    #[tokio::test]
    async fn git_v2_remote_list_preserves_plain_https_urls() {
        let temp = tempfile::tempdir().unwrap();
        let workspace =
            StateWorkspace::new(temp.path().to_path_buf(), StateWorkspaceLimits::default())
                .unwrap();
        dispatch_git_method(&workspace, "init", json!({}))
            .await
            .unwrap();
        dispatch_git_method(
            &workspace,
            "remoteAdd",
            json!({"name": "origin", "url": "https://github.com/jmagar/example.git"}),
        )
        .await
        .unwrap();

        let remotes = dispatch_git_method(&workspace, "remoteList", json!({}))
            .await
            .unwrap();
        assert!(
            remotes["stdout"]
                .as_str()
                .unwrap()
                .contains("https://github.com/")
        );
        let rows = remotes["remotes"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["name"], "origin");
        assert_eq!(rows[0]["url"], "https://github.com/jmagar/example.git");
        assert_eq!(rows[0]["kind"], "fetch");
        assert_eq!(rows[1]["name"], "origin");
        assert_eq!(rows[1]["url"], "https://github.com/jmagar/example.git");
        assert_eq!(rows[1]["kind"], "push");
    }
}
