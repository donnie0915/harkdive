//! Windows 原生桌面能力实现（Win32 状态与窗口枚举、UI Automation、GDI 截屏、多格式剪贴板与 SendInput 键鼠）。

pub mod ax;
pub mod clipboard;
pub mod input;
pub mod screen;
pub mod state;
