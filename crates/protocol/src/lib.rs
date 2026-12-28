//! What the `mu` command and MUTHUR's core say to each other: one typed request per command. No rules of MUTHUR and no
//! provider live here. `ipc` carries them from one process to the other; `client` is all there is to `mu.exe`.
pub mod client;
mod command;
pub mod help;
pub mod home;
pub mod ipc;
mod parse;
pub mod platform;

pub use command::*;
pub use parse::parse;

/// An error that means "refused, nothing was changed" (exit 2). Every other error is trouble with the environment (exit 1).
pub fn refuse(msg: impl std::fmt::Display) -> String {
    format!("\u{2}{msg}")
}
