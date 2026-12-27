//! Terminal menus that give the cursor back.

/// Show a menu that hides the cursor, and show the cursor again however the
/// menu ends.
///
/// On Ctrl-C the menu library raises SIGINT in the calling thread, whose
/// default action ends the process with the cursor still hidden. The signal
/// waits here until the cursor is back, and then ends the process as usual.
pub(crate) fn menu<T>(show: impl FnOnce() -> dialoguer::Result<T>) -> dialoguer::Result<T> {
    let _held = HeldInterrupt::new();
    let answer = show();
    if answer.is_err() {
        drop(dialoguer::console::Term::stderr().show_cursor());
    }
    answer
}

/// Keeps SIGINT pending for this thread while it lives. Only this thread's mask
/// changes; no handler is installed.
struct HeldInterrupt {
    #[cfg(unix)]
    before: Option<nix::sys::signal::SigSet>,
}

impl HeldInterrupt {
    fn new() -> Self {
        #[cfg(unix)]
        {
            use nix::sys::signal::{SigSet, SigmaskHow, Signal};

            let mut interrupt = SigSet::empty();
            interrupt.add(Signal::SIGINT);
            Self {
                before: interrupt.thread_swap_mask(SigmaskHow::SIG_BLOCK).ok(),
            }
        }
        #[cfg(not(unix))]
        Self {}
    }
}

impl Drop for HeldInterrupt {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(before) = &self.before {
            let _ = before.thread_set_mask();
        }
    }
}

#[cfg(all(test, unix))]
#[path = "prompt_tests.rs"]
mod tests;
