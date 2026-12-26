//! 跨平台原生系统后端统一出口（macOS / Windows）。

#[cfg(target_os = "macos")]
pub use crate::macos::{
    ax, clipboard, human, input, input::MacOsInput as PlatformInput, screen, state,
};

#[cfg(target_os = "windows")]
pub use crate::macos::human;
#[cfg(target_os = "windows")]
pub use crate::windows::{
    ax, clipboard, input, input::WindowsInput as PlatformInput, screen, state,
};
