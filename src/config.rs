//! 配置文件解析、环境变量覆盖、初始化与凭据脱敏。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::types::HarkError;

/// 默认配置模板（不包含任何真实密钥）。
pub const DEFAULT_CONFIG_TOML: &str = r#"# HarkDive 配置文件（权限建议保持 0600）
# 支持环境变量 HARKDIVE_CONFIG 或 CLI 参数 --config 覆盖本文件路径

default_provider = "agy_helium"
# 默认开启 Fast-First 双档极速路由：本机存在 codex 时常规步骤优先走 codex_fast（低思考 fast 队列），
# 遇复杂跨应用采集、界面停滞或解析异常自动升级至 default_provider；若未安装 codex 会自动静默回退主模型
fast_provider = "codex_fast"

human_mode = false
# 默认 0.0 便于终端手动运行开箱即用；无人值守后台守护/定时任务建议显式传 --idle 20
idle_threshold_secs = 0.0
max_steps = 20
frame_diff_threshold = 1.5
frame_settle_max_ms = 900
frame_settle_interval_ms = 100

[providers.codex]
kind = "codex_cli"
# model = "gpt-5"
reasoning_effort = "medium"
service_tier = "fast"
timeout_secs = 120

[providers.codex_fast]
kind = "codex_cli"
# model = "gpt-5"
reasoning_effort = "low"
service_tier = "fast"
timeout_secs = 90

[providers.claude]
kind = "claude_cli"
model = "sonnet"
reasoning_effort = "low"
timeout_secs = 120

[providers.claude_fast]
kind = "claude_cli"
model = "haiku"
reasoning_effort = "low"
timeout_secs = 60

# 本机 Antigravity CLI 账号（gemini-helium-medium 已含档位，勿再传冲突 reasoning_effort）
[providers.agy_helium]
kind = "agy_cli"
model = "gemini-helium-medium"
timeout_secs = 90

[providers.agy_neon]
kind = "agy_cli"
model = "gemini-4-neon-low"
timeout_secs = 120

# OpenAI 兼容端点示例（任意中转站 / 本地 vLLM / Ollama；设为 wire_api = "responses" 可走 /v1/responses）
# [providers.openai]
# kind = "openai"
# base_url = "https://api.openai.com/v1"
# api_key_env = "OPENAI_API_KEY"
# model = "gpt-4o"
# # wire_api = "responses"
# timeout_secs = 60

# Anthropic Messages API 示例
# [providers.anthropic]
# kind = "anthropic"
# base_url = "https://api.anthropic.com"
# api_key_env = "ANTHROPIC_API_KEY"
# model = "claude-sonnet-4-20250514"
# timeout_secs = 60

# Google Gemini API 示例
# [providers.gemini]
# kind = "gemini"
# base_url = "https://generativelanguage.googleapis.com"
# api_key_env = "GEMINI_API_KEY"
# model = "gemini-2.5-flash"
# timeout_secs = 60
"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_provider_name")]
    pub default_provider: String,
    #[serde(default)]
    pub fast_provider: Option<String>,
    #[serde(default = "default_human_mode")]
    pub human_mode: bool,
    #[serde(default = "default_idle_threshold")]
    pub idle_threshold_secs: f64,
    #[serde(default = "default_max_steps")]
    pub max_steps: usize,
    #[serde(default = "default_frame_diff_threshold")]
    pub frame_diff_threshold: f64,
    #[serde(default = "default_frame_settle_max_ms")]
    pub frame_settle_max_ms: u64,
    #[serde(default = "default_frame_settle_interval_ms")]
    pub frame_settle_interval_ms: u64,
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
}

fn default_provider_name() -> String {
    "agy_helium".to_string()
}
fn default_human_mode() -> bool {
    false
}
fn default_idle_threshold() -> f64 {
    0.0
}
fn default_max_steps() -> usize {
    20
}
fn default_frame_diff_threshold() -> f64 {
    1.5
}
fn default_frame_settle_max_ms() -> u64 {
    900
}
fn default_frame_settle_interval_ms() -> u64 {
    100
}

impl Default for Config {
    fn default() -> Self {
        let mut providers = BTreeMap::new();
        providers.insert(
            "codex".to_string(),
            ProviderConfig {
                kind: ProviderKind::CodexCli,
                base_url: None,
                api_key: None,
                api_key_env: None,
                model: None,
                reasoning_effort: Some("medium".to_string()),
                service_tier: Some("fast".to_string()),
                timeout_secs: 120,
                extra_headers: BTreeMap::new(),
                cli_path: None,
                temperature: None,
                max_tokens: None,
                wire_api: None,
            },
        );
        providers.insert(
            "codex_fast".to_string(),
            ProviderConfig {
                kind: ProviderKind::CodexCli,
                base_url: None,
                api_key: None,
                api_key_env: None,
                model: None,
                reasoning_effort: Some("low".to_string()),
                service_tier: Some("fast".to_string()),
                timeout_secs: 90,
                extra_headers: BTreeMap::new(),
                cli_path: None,
                temperature: None,
                max_tokens: None,
                wire_api: None,
            },
        );
        providers.insert(
            "claude".to_string(),
            ProviderConfig {
                kind: ProviderKind::ClaudeCli,
                base_url: None,
                api_key: None,
                api_key_env: None,
                model: Some("sonnet".to_string()),
                reasoning_effort: Some("low".to_string()),
                service_tier: None,
                timeout_secs: 120,
                extra_headers: BTreeMap::new(),
                cli_path: None,
                temperature: None,
                max_tokens: None,
                wire_api: None,
            },
        );
        providers.insert(
            "claude_fast".to_string(),
            ProviderConfig {
                kind: ProviderKind::ClaudeCli,
                base_url: None,
                api_key: None,
                api_key_env: None,
                model: Some("haiku".to_string()),
                reasoning_effort: Some("low".to_string()),
                service_tier: None,
                timeout_secs: 60,
                extra_headers: BTreeMap::new(),
                cli_path: None,
                temperature: None,
                max_tokens: None,
                wire_api: None,
            },
        );
        providers.insert(
            "agy_helium".to_string(),
            ProviderConfig {
                kind: ProviderKind::AgyCli,
                base_url: None,
                api_key: None,
                api_key_env: None,
                model: Some("gemini-helium-medium".to_string()),
                reasoning_effort: None,
                service_tier: None,
                timeout_secs: 90,
                extra_headers: BTreeMap::new(),
                cli_path: None,
                temperature: None,
                max_tokens: None,
                wire_api: None,
            },
        );
        providers.insert(
            "agy_neon".to_string(),
            ProviderConfig {
                kind: ProviderKind::AgyCli,
                base_url: None,
                api_key: None,
                api_key_env: None,
                model: Some("gemini-4-neon-low".to_string()),
                reasoning_effort: None,
                service_tier: None,
                timeout_secs: 120,
                extra_headers: BTreeMap::new(),
                cli_path: None,
                temperature: None,
                max_tokens: None,
                wire_api: None,
            },
        );
        Self {
            default_provider: default_provider_name(),
            fast_provider: Some("codex_fast".to_string()),
            human_mode: false,
            idle_threshold_secs: default_idle_threshold(),
            max_steps: default_max_steps(),
            frame_diff_threshold: default_frame_diff_threshold(),
            frame_settle_max_ms: default_frame_settle_max_ms(),
            frame_settle_interval_ms: default_frame_settle_interval_ms(),
            providers,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Openai,
    Anthropic,
    Gemini,
    CodexCli,
    ClaudeCli,
    AgyCli,
}

impl ProviderKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ProviderKind::Openai => "openai",
            ProviderKind::Anthropic => "anthropic",
            ProviderKind::Gemini => "gemini",
            ProviderKind::CodexCli => "codex_cli",
            ProviderKind::ClaudeCli => "claude_cli",
            ProviderKind::AgyCli => "agy_cli",
        }
    }

    pub fn is_local_cli(&self) -> bool {
        matches!(
            self,
            ProviderKind::CodexCli | ProviderKind::ClaudeCli | ProviderKind::AgyCli
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub kind: ProviderKind,
    #[serde(default)]
    pub base_url: Option<String>,
    /// 不建议直接写明文，优先使用 api_key_env；若填写会被全局脱敏。
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// 思考档位（如 "none", "low", "medium", "high"），向后兼容旧配置
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// 服务层级（如 "fast", "default"），向后兼容旧配置
    #[serde(default)]
    pub service_tier: Option<String>,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub extra_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub cli_path: Option<String>,
    #[serde(default)]
    pub temperature: Option<f64>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    /// 仅 openai 使用：默认 "chat_completions"，设为 "responses" 时走 /v1/responses
    #[serde(default)]
    pub wire_api: Option<String>,
}

fn default_timeout_secs() -> u64 {
    60
}

impl ProviderConfig {
    /// 解析有效 API Key（环境变量覆盖优先，其次 config.api_key）。
    pub fn resolve_api_key(&self) -> Option<String> {
        if let Some(env_name) = &self.api_key_env {
            if let Ok(val) = std::env::var(env_name) {
                if !val.trim().is_empty() {
                    return Some(val);
                }
            }
        }
        self.api_key
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string())
    }
}

impl Config {
    /// 收集所有可能敏感的明文字符串（API Key、Authorization 类 header），用于日志/错误脱敏。
    pub fn all_secrets(&self) -> Vec<String> {
        let mut secrets = Vec::new();
        for prov in self.providers.values() {
            if let Some(k) = &prov.api_key {
                if !k.trim().is_empty() {
                    secrets.push(k.clone());
                }
            }
            if let Some(env_name) = &prov.api_key_env {
                if let Ok(v) = std::env::var(env_name) {
                    if !v.trim().is_empty() {
                        secrets.push(v);
                    }
                }
            }
            for (hk, hv) in &prov.extra_headers {
                let lower = hk.to_ascii_lowercase();
                if (lower.contains("auth") || lower.contains("key") || lower.contains("token"))
                    && !hv.trim().is_empty()
                {
                    secrets.push(hv.clone());
                }
            }
        }
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        secrets.dedup();
        secrets
    }

    /// 返回按名称查到的 Provider 配置；若未找到返回友好错误。
    pub fn get_provider(&self, name: &str) -> Result<&ProviderConfig, HarkError> {
        self.providers
            .get(name)
            .ok_or_else(|| HarkError::Config(format!("未在配置中找到 provider: {name}")))
    }
}

/// 将文本中出现的所有敏感字符串替换为 `[REDACTED]`。
pub fn redact_secrets(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_string();
    for secret in secrets {
        if secret.len() >= 4 && out.contains(secret.as_str()) {
            out = out.replace(secret.as_str(), "[REDACTED]");
        }
    }
    out
}

/// 解析配置文件路径：
/// - Unix/macOS: `--config` > `HARKDIVE_CONFIG` > `XDG_CONFIG_HOME/harkdive/config.toml` > `~/.config/harkdive/config.toml`
/// - Windows: `--config` > `HARKDIVE_CONFIG` > `%APPDATA%\harkdive\config.toml` > `%USERPROFILE%\.config\harkdive\config.toml`
pub fn resolve_config_path(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }
    if let Ok(val) = std::env::var("HARKDIVE_CONFIG") {
        if !val.trim().is_empty() {
            return PathBuf::from(val);
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            if !appdata.trim().is_empty() {
                return PathBuf::from(appdata).join("harkdive").join("config.toml");
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            if !profile.trim().is_empty() {
                return PathBuf::from(profile)
                    .join(".config")
                    .join("harkdive")
                    .join("config.toml");
            }
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("harkdive").join("config.toml");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("harkdive")
            .join("config.toml");
    }
    PathBuf::from("harkdive.toml")
}

/// 读取配置；文件不存在时返回内置默认配置（不自动写盘）。
pub fn load_config(path: &Path) -> Result<(Config, bool), HarkError> {
    if !path.exists() {
        return Ok((Config::default(), false));
    }
    let content = fs::read_to_string(path)
        .map_err(|e| HarkError::Config(format!("读取配置文件 {} 失败: {e}", path.display())))?;
    let cfg: Config = toml::from_str(&content)
        .map_err(|e| HarkError::Config(format!("解析配置文件 {} 失败: {e}", path.display())))?;
    Ok((cfg, true))
}

/// 初始化配置文件并设置 0600 权限（父目录 0700）。
pub fn init_default_config(path: &Path, force: bool) -> Result<(), HarkError> {
    if path.exists() && !force {
        return Err(HarkError::Config(format!(
            "配置文件已存在: {}（如需覆盖请加 --force）",
            path.display()
        )));
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::create_dir_all(parent).map_err(|e| {
                HarkError::Config(format!("创建配置目录 {} 失败: {e}", parent.display()))
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
    }
    fs::write(path, DEFAULT_CONFIG_TOML)
        .map_err(|e| HarkError::Config(format!("写入配置文件 {} 失败: {e}", path.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|e| {
            HarkError::Config(format!("设置配置文件权限 0600 失败: {e}"))
        })?;
    }
    Ok(())
}

/// 辅助函数：将文件写入时确保权限安全（用于 trace 或临时凭据文件）。
pub fn write_private_file(path: &Path, content: &[u8]) -> Result<(), HarkError> {
    fs::write(path, content)
        .map_err(|e| HarkError::System(format!("写入文件 {} 失败: {e}", path.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_file(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("harkdive-cfg-test-{nanos}-{name}"))
    }

    #[test]
    fn test_default_config_parses_cleanly() {
        let cfg: Config = toml::from_str(DEFAULT_CONFIG_TOML).expect("默认配置模板应合法");
        assert_eq!(cfg.default_provider, "agy_helium");
        assert_eq!(cfg.fast_provider.as_deref(), Some("codex_fast"));
        assert_eq!(cfg.idle_threshold_secs, 0.0);
        assert_eq!(cfg.frame_settle_max_ms, 900);
        assert_eq!(cfg.frame_settle_interval_ms, 100);
        for name in [
            "codex",
            "codex_fast",
            "claude",
            "claude_fast",
            "agy_helium",
            "agy_neon",
        ] {
            assert!(cfg.providers.contains_key(name), "缺少预设 provider: {name}");
        }
        assert_eq!(cfg.providers["codex"].reasoning_effort.as_deref(), Some("medium"));
        assert_eq!(cfg.providers["codex"].service_tier.as_deref(), Some("fast"));
        assert_eq!(cfg.providers["codex_fast"].reasoning_effort.as_deref(), Some("low"));
        assert_eq!(cfg.providers["claude"].model.as_deref(), Some("sonnet"));
        assert_eq!(cfg.providers["claude_fast"].model.as_deref(), Some("haiku"));
        assert_eq!(cfg.providers["agy_helium"].kind, ProviderKind::AgyCli);
        assert_eq!(cfg.providers["agy_helium"].model.as_deref(), Some("gemini-helium-medium"));
        assert_eq!(cfg.providers["agy_helium"].reasoning_effort, None);
        assert_eq!(cfg.providers["agy_neon"].model.as_deref(), Some("gemini-4-neon-low"));
        assert_eq!(cfg.providers["agy_neon"].reasoning_effort, None);

        let mem_default = Config::default();
        assert_eq!(mem_default.default_provider, "agy_helium");
        assert_eq!(mem_default.idle_threshold_secs, 0.0);
        assert_eq!(mem_default.fast_provider.as_deref(), Some("codex_fast"));
        assert_eq!(mem_default.providers["codex_fast"].reasoning_effort.as_deref(), Some("low"));
        assert_eq!(mem_default.providers["agy_helium"].reasoning_effort, None);
        assert_eq!(mem_default.providers.len(), 6);
    }

    #[test]
    fn test_legacy_config_without_speedup_fields_deserializes() {
        let legacy = r#"
default_provider = "codex"

[providers.codex]
kind = "codex_cli"
timeout_secs = 120
"#;
        let cfg: Config = toml::from_str(legacy).expect("旧配置应向后兼容");
        assert_eq!(cfg.default_provider, "codex");
        assert_eq!(cfg.fast_provider, None);
        assert_eq!(cfg.idle_threshold_secs, 0.0);
        assert_eq!(cfg.frame_settle_max_ms, 900);
        assert_eq!(cfg.frame_settle_interval_ms, 100);
        let codex = cfg.get_provider("codex").unwrap();
        assert_eq!(codex.reasoning_effort, None);
        assert_eq!(codex.service_tier, None);
    }

    #[test]
    fn test_init_config_sets_0600_and_prevents_overwrite() {
        let path = unique_temp_file("config.toml");
        init_default_config(&path, false).expect("首次初始化应成功");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "配置文件权限应为 0600");
        }

        assert!(init_default_config(&path, false).is_err(), "未加 force 应拒绝覆盖");
        assert!(init_default_config(&path, true).is_ok(), "加 force 应允许覆盖");

        let (loaded, exists) = load_config(&path).unwrap();
        assert!(exists);
        assert_eq!(loaded.default_provider, "agy_helium");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn test_secret_redaction_and_env_override() {
        let env_key = "HARKDIVE_TEST_API_KEY_SECRET_ENV";
        std::env::set_var(env_key, "sk-env-super-secret-9999");

        let raw = format!(
            r#"
default_provider = "openai"

[providers.openai]
kind = "openai"
base_url = "http://127.0.0.1:9999/v1"
api_key = "sk-inline-secret-1234"
api_key_env = "{env_key}"
model = "test-model"

[providers.openai.extra_headers]
X-Custom-Token = "tok-header-5678"
"#
        );
        let cfg: Config = toml::from_str(&raw).unwrap();
        let prov = cfg.get_provider("openai").unwrap();
        assert_eq!(
            prov.resolve_api_key().as_deref(),
            Some("sk-env-super-secret-9999"),
            "环境变量应优先于内联 api_key"
        );

        let secrets = cfg.all_secrets();
        let msg = "请求失败: key=sk-inline-secret-1234 env=sk-env-super-secret-9999 hdr=tok-header-5678";
        let clean = redact_secrets(msg, &secrets);
        assert!(!clean.contains("sk-inline-secret-1234"));
        assert!(!clean.contains("sk-env-super-secret-9999"));
        assert!(!clean.contains("tok-header-5678"));
        assert_eq!(clean.matches("[REDACTED]").count(), 3);

        std::env::remove_var(env_key);
    }
}
