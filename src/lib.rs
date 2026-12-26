//! HarkDive 核心库入口（供 CLI 与集成测试共享）。

pub mod agent;
pub mod config;
pub mod daemon;
pub mod macos;
pub mod mcp;
pub mod models_catalog;
pub mod platform;
pub mod provider;
pub mod types;
#[cfg(target_os = "windows")]
pub mod windows;
