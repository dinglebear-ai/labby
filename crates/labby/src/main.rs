#![recursion_limit = "256"]

use std::process::ExitCode;
use std::time::Duration;

/// Stack for the runtime thread and every tokio worker. Debug builds of the
/// Code Mode call path (MCP dispatch → runner → upstream fan-out → result
/// shaping) need about 2 MiB on their own, which is tokio's default worker
/// stack, so a serve-mode request could abort the daemon with a stack overflow.
const CLI_STACK_SIZE: usize = 8 * 1024 * 1024;
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

fn run() -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(CLI_STACK_SIZE)
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("failed to start labby async runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    let exit_code = runtime.block_on(labby::run());
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
    exit_code
}

fn main() -> ExitCode {
    labby::cli::serve::hold_reload_signal(std::env::args_os());
    // Before the listener is taken: this may start the program over.
    labby::dispatch::setup::settings_restart::before_start();
    labby::restart_listener::receive();
    let runner = std::thread::Builder::new()
        .name("labby-main".into())
        .stack_size(CLI_STACK_SIZE)
        .spawn(run);
    match runner {
        Ok(runner) => runner.join().unwrap_or_else(|_| {
            eprintln!("labby runtime thread panicked");
            ExitCode::FAILURE
        }),
        Err(error) => {
            eprintln!("failed to start labby runtime thread: {error}");
            ExitCode::FAILURE
        }
    }
}
