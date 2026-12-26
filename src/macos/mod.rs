//! macOS 原生系统能力封装与跨平台共享纯算法（权限与状态、AX 树、截图/SoM/帧差、拟人化算法、键鼠执行）。

pub mod ax;
pub mod clipboard;
pub mod human;
pub mod input;
pub mod screen;
pub mod state;
#[cfg(target_os = "macos")]
pub mod sys;
