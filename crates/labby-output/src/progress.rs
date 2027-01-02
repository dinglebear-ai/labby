//! Bounded progress feedback for long-running interactive CLI phases.

use std::time::Duration;

use indicatif::{ProgressBar, ProgressStyle};

use super::theme::{OutputFormat, SymbolMode};

/// A progress phase that is hidden for machine, redirected, plain, dumb, and CI output.
#[derive(Debug)]
pub struct ProgressPhase {
    bar: ProgressBar,
}

impl ProgressPhase {
    #[must_use]
    pub fn spinner(format: OutputFormat, message: impl Into<String>) -> Self {
        let context = format.render_context();
        let bar = if format.is_human() && context.animations_enabled() {
            ProgressBar::new_spinner()
        } else {
            ProgressBar::hidden()
        };
        const UNICODE_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        const ASCII_FRAMES: &[&str] = &["-", "\\", "|", "/"];
        let frames = match context.symbols {
            SymbolMode::Unicode => UNICODE_FRAMES,
            SymbolMode::Ascii => ASCII_FRAMES,
        };
        let style = ProgressStyle::with_template("{spinner:.cyan} {msg}")
            .expect("static progress template is valid")
            .tick_strings(frames);
        bar.set_style(style);
        bar.set_message(message.into());
        bar.enable_steady_tick(Duration::from_millis(100));
        Self { bar }
    }
}

impl Drop for ProgressPhase {
    fn drop(&mut self) {
        self.bar.finish_and_clear();
    }
}

#[cfg(test)]
mod tests;
