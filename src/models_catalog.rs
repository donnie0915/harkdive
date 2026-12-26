//! 动态模型目录聚合：合并 Antigravity 账号模型、Codex 账号缓存与 `config.toml` 自定义/Claude CLI 模型。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::config::{Config, ProviderKind};
use crate::provider::agy_acp::{
    default_agy_raw_models, group_agy_models, strip_agy_effort_suffix, AgyRawModel,
};
use crate::types::{ModelCatalogGroup, ModelCatalogItem, ModelsCatalogReport};

const STANDARD_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh"];

fn effort_zh(effort: &str) -> &'static str {
    match effort.to_ascii_lowercase().as_str() {
        "low" => "低",
        "medium" => "中",
        "high" => "高",
        "xhigh" => "超高",
        _ => "默认",
    }
}

fn friendly_codex_label(slug: &str) -> String {
    slug.split('-')
        .map(|part| {
            if part.eq_ignore_ascii_case("gpt") {
                "GPT".to_string()
            } else {
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// 当 `~/.codex/models_cache.json` 不存在或解析失败时的常用多模态主力保底模型。
pub fn default_codex_catalog_items(provider_name: &str, available: bool) -> Vec<ModelCatalogItem> {
    let efforts = vec![
        "low".to_string(),
        "medium".to_string(),
        "high".to_string(),
        "xhigh".to_string(),
    ];
    vec![
        ModelCatalogItem {
            id: "codex:gpt-6.3-astra".to_string(),
            label: "GPT-6.3-Astra".to_string(),
            provider: provider_name.to_string(),
            model: Some("gpt-6.3-astra".to_string()),
            efforts: efforts.clone(),
            default_effort: Some("medium".to_string()),
            available,
        },
        ModelCatalogItem {
            id: "codex:gpt-6-sol".to_string(),
            label: "GPT-6-Sol".to_string(),
            provider: provider_name.to_string(),
            model: Some("gpt-6-sol".to_string()),
            efforts,
            default_effort: Some("medium".to_string()),
            available,
        },
    ]
}

/// 只读解析 `~/.codex/models_cache.json` 内容（纯函数，便于单元测试）。
/// 仅保留 `visibility == "list"` 且 `input_modalities` 含 `"image"`（若缺字段则默认保留）的模型。
pub fn parse_codex_models_cache(
    raw_json: &str,
    provider_name: &str,
    available: bool,
) -> Vec<ModelCatalogItem> {
    let Ok(val) = serde_json::from_str::<Value>(raw_json) else {
        return Vec::new();
    };
    let arr = val
        .get("models")
        .and_then(|v| v.as_array())
        .or_else(|| val.as_array());
    let Some(models) = arr else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for m in models {
        let vis = m.get("visibility").and_then(|v| v.as_str()).unwrap_or("");
        if vis != "list" {
            continue;
        }
        if let Some(mods) = m.get("input_modalities").and_then(|v| v.as_array()) {
            let supports_image = mods.iter().any(|x| x.as_str() == Some("image"));
            if !supports_image {
                continue;
            }
        }
        let Some(slug) = m
            .get("slug")
            .or_else(|| m.get("id"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let label = m
            .get("display_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| friendly_codex_label(slug));

        let mut efforts: Vec<String> = Vec::new();
        if let Some(levels) = m.get("supported_reasoning_levels").and_then(|v| v.as_array()) {
            for lvl in levels {
                let eff = lvl
                    .get("effort")
                    .and_then(|v| v.as_str())
                    .or_else(|| lvl.as_str())
                    .map(|s| s.trim().to_ascii_lowercase());
                if let Some(e) = eff {
                    if STANDARD_EFFORTS.contains(&e.as_str()) && !efforts.contains(&e) {
                        efforts.push(e);
                    }
                }
            }
        }
        if efforts.is_empty() {
            efforts = vec!["low".to_string(), "medium".to_string(), "high".to_string()];
        } else {
            efforts.sort_by_key(|e| {
                STANDARD_EFFORTS
                    .iter()
                    .position(|s| s == &e.as_str())
                    .unwrap_or(99)
            });
        }
        let default_effort = if efforts.iter().any(|e| e == "medium") {
            Some("medium".to_string())
        } else {
            efforts.first().cloned()
        };

        out.push(ModelCatalogItem {
            id: format!("codex:{slug}"),
            label,
            provider: provider_name.to_string(),
            model: Some(slug.to_string()),
            efforts,
            default_effort,
            available,
        });
    }
    out
}

fn read_codex_models_cache_file() -> Option<String> {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()?;
    let path = PathBuf::from(home).join(".codex").join("models_cache.json");
    fs::read_to_string(path).ok()
}

fn compute_default_label(cfg: &Config, agy_items: &[ModelCatalogItem]) -> String {
    let def_name = cfg.default_provider.as_str();
    let Some(def_cfg) = cfg.providers.get(def_name) else {
        return format!("默认（{def_name}）");
    };
    match def_cfg.kind {
        ProviderKind::AgyCli => {
            let raw_model = def_cfg.model.as_deref().unwrap_or("");
            let (base, suf) = strip_agy_effort_suffix(raw_model);
            let base_label = agy_items
                .iter()
                .find(|i| i.model.as_deref() == Some(base))
                .map(|i| i.label.as_str())
                .unwrap_or(base);
            if let Some(eff) = suf {
                format!("默认（{base_label} · {}）", effort_zh(eff))
            } else if !base_label.is_empty() {
                format!("默认（{base_label}）")
            } else {
                format!("默认（{def_name}）")
            }
        }
        ProviderKind::CodexCli => {
            let eff = def_cfg.reasoning_effort.as_deref().unwrap_or("medium");
            if let Some(m) = def_cfg.model.as_deref().filter(|s| !s.trim().is_empty()) {
                format!("默认（{} · {}）", friendly_codex_label(m), effort_zh(eff))
            } else {
                format!("默认（Codex · {}）", effort_zh(eff))
            }
        }
        ProviderKind::ClaudeCli => {
            let m = def_cfg.model.as_deref().unwrap_or("Claude");
            format!("默认（Claude {m}）")
        }
        _ => {
            if let Some(m) = def_cfg.model.as_deref().filter(|s| !s.trim().is_empty()) {
                format!("默认（{def_name} · {m}）")
            } else {
                format!("默认（{def_name}）")
            }
        }
    }
}

/// 纯函数：聚合三大分组（Antigravity 账号 / Codex 账号 / 其他与自定义 API）。
pub fn build_models_catalog(
    cfg: &Config,
    agy_raw: &[AgyRawModel],
    codex_cache_json: Option<&str>,
    agy_available: bool,
    codex_available: bool,
    claude_available: bool,
) -> ModelsCatalogReport {
    let agy_provider = cfg
        .providers
        .iter()
        .find(|(_, p)| p.kind == ProviderKind::AgyCli)
        .map(|(k, _)| k.clone())
        .unwrap_or_else(|| "agy_helium".to_string());

    let codex_provider = cfg
        .providers
        .iter()
        .find(|(k, p)| k.as_str() == "codex" && p.kind == ProviderKind::CodexCli)
        .or_else(|| {
            cfg.providers
                .iter()
                .find(|(_, p)| p.kind == ProviderKind::CodexCli)
        })
        .map(|(k, _)| k.clone())
        .unwrap_or_else(|| "codex".to_string());

    let effective_agy = if agy_raw.is_empty() {
        default_agy_raw_models()
    } else {
        agy_raw.to_vec()
    };
    let agy_items = group_agy_models(&effective_agy, &agy_provider, agy_available);

    let parsed_codex = codex_cache_json
        .map(|raw| parse_codex_models_cache(raw, &codex_provider, codex_available))
        .unwrap_or_default();
    let codex_items = if parsed_codex.is_empty() {
        default_codex_catalog_items(&codex_provider, codex_available)
    } else {
        parsed_codex
    };

    let mut other_items = Vec::new();
    for (name, p) in &cfg.providers {
        match p.kind {
            ProviderKind::ClaudeCli => {
                let model_label = p
                    .model
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|m| format!("Claude {m}"))
                    .unwrap_or_else(|| name.clone());
                other_items.push(ModelCatalogItem {
                    id: format!("cfg:{name}"),
                    label: model_label,
                    provider: name.clone(),
                    model: None,
                    efforts: vec!["low".to_string(), "medium".to_string(), "high".to_string()],
                    default_effort: p
                        .reasoning_effort
                        .clone()
                        .or_else(|| Some("low".to_string())),
                    available: claude_available,
                });
            }
            ProviderKind::Openai | ProviderKind::Anthropic | ProviderKind::Gemini => {
                let has_key = p.resolve_api_key().is_some();
                let label = match p.model.as_deref().filter(|s| !s.trim().is_empty()) {
                    Some(m) => format!("{name} ({m})"),
                    None => name.clone(),
                };
                other_items.push(ModelCatalogItem {
                    id: format!("cfg:{name}"),
                    label,
                    provider: name.clone(),
                    model: None,
                    efforts: Vec::new(),
                    default_effort: None,
                    available: has_key,
                });
            }
            ProviderKind::AgyCli | ProviderKind::CodexCli => {}
        }
    }

    let default_label = compute_default_label(cfg, &agy_items);
    let mut groups = vec![
        ModelCatalogGroup {
            group: "Antigravity 账号".to_string(),
            items: agy_items,
        },
        ModelCatalogGroup {
            group: "Codex 账号".to_string(),
            items: codex_items,
        },
    ];
    if !other_items.is_empty() {
        groups.push(ModelCatalogGroup {
            group: "其他 / 自定义 API".to_string(),
            items: other_items,
        });
    }

    ModelsCatalogReport {
        default_provider: cfg.default_provider.clone(),
        default_label,
        groups,
    }
}

/// 解析 `claude auth status` 输出 JSON 中的 `loggedIn` 布尔状态。
/// 返回 `Some(true)` / `Some(false)` 表示明确结果，`None` 表示无法解析（如旧版 CLI 不支持）。
pub fn parse_claude_auth_status(raw_json: &str) -> Option<bool> {
    let val = serde_json::from_str::<Value>(raw_json.trim()).ok()?;
    val.get("loggedIn").and_then(|v| v.as_bool())
}

/// 探测本机 `claude` CLI 的真实登录态（含环境变量快捷放行与 60s 进程内 TTL 缓存）。
pub fn probe_claude_cli_authenticated(cli_path: &Path) -> bool {
    if std::env::var("ANTHROPIC_API_KEY")
        .ok()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false)
        || std::env::var("CLAUDE_CODE_OAUTH_TOKEN")
            .ok()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
    {
        return true;
    }

    type AuthCache = Option<(Instant, PathBuf, bool)>;
    static CACHE: OnceLock<Mutex<AuthCache>> = OnceLock::new();
    const TTL: Duration = Duration::from_secs(60);

    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((ts, ref cached_path, logged_in)) = *guard {
            if cached_path == cli_path && ts.elapsed() < TTL {
                return logged_in;
            }
        }
    }

    let mut logged_in = true;
    if let Ok(mut child) = Command::new(cli_path)
        .args(["auth", "status"])
        .env("LANG", "en_US.UTF-8")
        .env("LC_ALL", "en_US.UTF-8")
        .env("LC_CTYPE", "UTF-8")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        let deadline = Instant::now() + Duration::from_millis(1200);
        let mut exited = false;
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(_)) => {
                    exited = true;
                    break;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(30)),
                Err(_) => break,
            }
        }
        if !exited {
            let _ = child.kill();
            let _ = child.wait();
        } else if let Ok(out) = child.wait_with_output() {
            let stdout = String::from_utf8_lossy(&out.stdout);
            if let Some(flag) = parse_claude_auth_status(&stdout) {
                logged_in = flag;
            }
        }
    }

    if let Ok(mut guard) = cache.lock() {
        *guard = Some((Instant::now(), cli_path.to_path_buf(), logged_in));
    }
    logged_in
}

/// 实时构建本机模型目录报告（只读缓存 + 保底族谱，毫秒级返回）。
pub fn build_models_catalog_live(
    cfg: &Config,
    agy_cached: Vec<AgyRawModel>,
    agy_available: bool,
    codex_available: bool,
    claude_available: bool,
) -> ModelsCatalogReport {
    let codex_json = read_codex_models_cache_file();
    build_models_catalog(
        cfg,
        &agy_cached,
        codex_json.as_deref(),
        agy_available,
        codex_available,
        claude_available,
    )
}

/// 将模型目录报告格式化为人类可读多行输出。
pub fn format_models_catalog_human(report: &ModelsCatalogReport) -> String {
    let mut lines = vec![format!(
        "默认模型: {} ({})",
        report.default_label, report.default_provider
    )];
    for g in &report.groups {
        lines.push(format!("\n[{}]", g.group));
        for item in &g.items {
            let eff = if item.efforts.is_empty() {
                "固定".to_string()
            } else {
                item.efforts.join("/")
            };
            let status = if item.available { "就绪" } else { "未就绪" };
            let m = item.model.as_deref().unwrap_or("-");
            lines.push(format!(
                "  - {:<24} provider={:<11} model={:<26} efforts={:<22} [{}]",
                item.label, item.provider, m, eff, status
            ));
        }
    }
    lines.push(String::new());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_codex_models_cache_filters_hidden() {
        let json_raw = r#"{
            "models": [
                {
                    "slug": "gpt-6.3-astra",
                    "display_name": "GPT-6.3-Astra",
                    "visibility": "list",
                    "input_modalities": ["text", "image"],
                    "supported_reasoning_levels": [
                        {"effort": "low"},
                        {"effort": "medium"},
                        {"effort": "high"},
                        {"effort": "xhigh"}
                    ]
                },
                {
                    "slug": "internal-hidden-model",
                    "visibility": "hide",
                    "input_modalities": ["text", "image"],
                    "supported_reasoning_levels": [{"effort": "low"}]
                },
                {
                    "slug": "text-only-model",
                    "visibility": "list",
                    "input_modalities": ["text"],
                    "supported_reasoning_levels": [{"effort": "low"}]
                }
            ]
        }"#;

        let items = parse_codex_models_cache(json_raw, "codex", true);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "codex:gpt-6.3-astra");
        assert_eq!(items[0].label, "GPT-6.3-Astra");
        assert_eq!(items[0].efforts, vec!["low", "medium", "high", "xhigh"]);
        assert_eq!(items[0].default_effort.as_deref(), Some("medium"));
        assert!(items[0].available);

        // 非法 JSON 安全返回空
        assert!(parse_codex_models_cache("not-json", "codex", true).is_empty());
    }

    #[test]
    fn test_parse_claude_auth_status() {
        assert_eq!(
            parse_claude_auth_status(r#"{"loggedIn": true, "authMethod": "oauth"}"#),
            Some(true)
        );
        assert_eq!(
            parse_claude_auth_status(r#"{"loggedIn": false}"#),
            Some(false)
        );
        assert_eq!(parse_claude_auth_status(r#"{"status": "unknown"}"#), None);
        assert_eq!(parse_claude_auth_status("not-json"), None);
    }
}
