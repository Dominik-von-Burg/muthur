//! What the window needs from the operating system. Each system has a file with the same functions and names.
#[cfg(windows)]
#[path = "platform/windows.rs"]
mod system;
#[cfg(not(windows))]
#[path = "platform/linux.rs"]
mod system;

pub use system::*;

/// The fonts found on this computer.
#[derive(Default)]
pub struct Fonts {
    pub faces: crate::theme::Faces,
    /// Check marks, pencils and the signs of a terminal program, which the text faces lack.
    pub symbols: Option<Vec<u8>>,
    /// The system's own signs for the window buttons.
    pub caption: Option<Vec<u8>>,
}
