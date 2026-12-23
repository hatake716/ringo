//! Pure-Rust POSIX PTY management and shell integration scripts for `ringo-terminal`.

pub mod cwd;
pub mod pty;
pub mod shell_integration;

pub use cwd::foreground_cwd;
pub use pty::{Pty, PtyConfig, PtySize};
