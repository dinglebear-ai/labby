//! How Labby's command line writes: results to standard output, colors, symbols,
//! tables and progress.

pub mod progress;
pub mod render;
pub mod stdout;
pub mod theme;

pub use render::print;
pub use stdout::{OutputError, write_line, write_text};
pub use theme::{ColorPolicy, OutputFormat, RenderEnv, human_output_styling_enabled};
