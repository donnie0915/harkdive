//! Anthropic Messages API 多模态适配器（`/v1/messages`）。

use std::collections::BTreeMap;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use reqwest::Client;
use serde_json::{json, Value};

use crate::config::{redact_secrets, ProviderConfig};
use crate::provider::{BoxFuture, ModelProvider, ModelRequest, ModelResponse};
use crate::types::{HarkError, TokenUsage};

pub const DEFAULT_ANTHROPIC_BASE_URL: &str = "https://api.anthropic.com";
pub const DEFAULT_ANTHROPIC_MODEL: &str = "claude-sonnet-4-20250514";
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

pub struct AnthropicProvider {
    name: String,
    endpoint: String,
    model: String,
    api_key: String,
    extra_headers: BTreeMap<String, String>,
    temperature: Option<f64>,
    max_tokens: u32,
    client: Client,
    secrets: Vec<String>,
}

impl AnthropicProvider {
    pub fn new(
        name: &str,
        cfg: &ProviderConfig,
        model_override: Option<&str>,
        mut secrets: Vec<String>,
    ) -> Result<Self, HarkError> {
        let base = cfg
            .base_url
            .as_deref()
            .unwrap_or(DEFAULT_ANTHROPIC_BASE_URL)
            .trim_end_matches('/');
        let endpoint = if base.ends_with("/v1/messages") {
            base.to_string()
        } else if base.ends_with("/v1") {
            format!("{base}/messages")
        } else {
            format!("{base}/v1/messages")
        };
        let api_key = cfg.resolve_api_key().ok_or_else(|| {
            HarkError::Config(format!(
                "provider {name} (anthropic) 缺少 API Key（请设置 api_key_env 或 api_key）"
            ))
        })?;
        secrets.push(api_key.clone());
        let model = model_override
            .or(cfg.model.as_deref())
            .unwrap_or(DEFAULT_ANTHROPIC_MODEL)
            .to_string();
        let client = Client::builder()
            .timeout(Duration::from_secs(cfg.timeout_secs.max(1)))
            .build()
            .map_err(|e| HarkError::Provider(format!("创建 HTTP 客户端失败: {e}")))?;

        Ok(Self {
            name: name.to_string(),
            endpoint,
            model,
            api_key,
            extra_headers: cfg.extra_headers.clone(),
            temperature: cfg.temperature,
            max_tokens: cfg.max_tokens.unwrap_or(1024),
            client,
            secrets,
        })
    }

    fn redact(&self, s: &str) -> String {
        redact_secrets(s, &self.secrets)
    }
}

fn extract_anthropic_text(body: &Value) -> Option<String> {
    let arr = body.get("content")?.as_array()?;
    let joined: Vec<&str> = arr
        .iter()
        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
        .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
        .collect();
    if joined.is_empty() {
        None
    } else {
        Some(joined.join("\n"))
    }
}

/// 提取 Anthropic Messages API 响应中的精确 Token 用量。
/// 注意 Anthropic 的 `input_tokens` 仅包含未命中缓存部分，总输入需加上 cache_read 与 cache_creation。
pub fn extract_anthropic_usage(body: &Value) -> Option<TokenUsage> {
    let u = body.get("usage")?;
    let base_input = u.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
    let cache_read = u
        .get("cache_read_input_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cache_creation = u
        .get("cache_creation_input_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let output_tokens = u.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
    let input_tokens = base_input
        .saturating_add(cache_read)
        .saturating_add(cache_creation);
    let total_tokens = input_tokens.saturating_add(output_tokens);
    let usage = TokenUsage {
        input_tokens,
        output_tokens,
        cached_tokens: cache_read,
        reasoning_tokens: 0,
        total_tokens,
    };
    if usage.is_zero() {
        None
    } else {
        Some(usage)
    }
}

impl ModelProvider for AnthropicProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn complete<'a>(&'a self, req: &'a ModelRequest) -> BoxFuture<'a, Result<String, HarkError>> {
        Box::pin(async move { self.complete_with_usage(req).await.map(|r| r.text) })
    }

    fn complete_with_usage<'a>(
        &'a self,
        req: &'a ModelRequest,
    ) -> BoxFuture<'a, Result<ModelResponse, HarkError>> {
        Box::pin(async move {
            let mut content = Vec::new();
            if let Some(ref img_bytes) = req.image_jpeg {
                content.push(json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": "image/jpeg",
                        "data": BASE64.encode(img_bytes)
                    }
                }));
            }
            content.push(json!({
                "type": "text",
                "text": req.user_prompt
            }));

            let mut payload = json!({
                "model": self.model,
                "max_tokens": self.max_tokens,
                "system": req.system_prompt,
                "messages": [
                    { "role": "user", "content": content }
                ]
            });
            if let Some(temp) = self.temperature {
                payload["temperature"] = json!(temp);
            }

            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            headers.insert(
                HeaderName::from_static("anthropic-version"),
                HeaderValue::from_static(ANTHROPIC_VERSION),
            );
            let key_val = HeaderValue::from_str(&self.api_key).map_err(|_| {
                HarkError::Config(format!("provider {} 的 API Key 含非法 header 字符", self.name))
            })?;
            headers.insert(HeaderName::from_static("x-api-key"), key_val);

            for (hk, hv) in &self.extra_headers {
                let name = HeaderName::from_bytes(hk.as_bytes()).map_err(|_| {
                    HarkError::Config(format!("provider {} 的 extra_header 名无效: {hk}", self.name))
                })?;
                let val = HeaderValue::from_str(hv).map_err(|_| {
                    HarkError::Config(format!("provider {} 的 extra_header {hk} 值无效", self.name))
                })?;
                headers.insert(name, val);
            }

            let resp = self
                .client
                .post(&self.endpoint)
                .headers(headers)
                .json(&payload)
                .send()
                .await
                .map_err(|e| {
                    HarkError::Provider(self.redact(&format!(
                        "Anthropic 接口请求失败 ({}): {e}",
                        self.endpoint
                    )))
                })?;

            let status = resp.status();
            let text = resp.text().await.map_err(|e| {
                HarkError::Provider(self.redact(&format!("读取 Anthropic 响应体失败: {e}")))
            })?;
            if !status.is_success() {
                let snippet: String = self.redact(&text).chars().take(300).collect();
                return Err(HarkError::Provider(format!(
                    "Anthropic 接口返回 HTTP {status}: {snippet}"
                )));
            }

            let parsed: Value = serde_json::from_str(&text).map_err(|e| {
                let snippet: String = self.redact(&text).chars().take(200).collect();
                HarkError::Provider(format!("解析 Anthropic 响应 JSON 失败 ({e}): {snippet}"))
            })?;
            let text = extract_anthropic_text(&parsed).ok_or_else(|| {
                HarkError::Provider(format!(
                    "Anthropic 响应缺少 content[].text: {}",
                    self.redact(&text).chars().take(200).collect::<String>()
                ))
            })?;
            let usage = extract_anthropic_usage(&parsed);
            Ok(ModelResponse { text, usage })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_anthropic_usage() {
        let body = json!({
            "usage": {
                "input_tokens": 200,
                "cache_read_input_tokens": 1000,
                "cache_creation_input_tokens": 300,
                "output_tokens": 55
            }
        });
        assert_eq!(
            extract_anthropic_usage(&body),
            Some(TokenUsage {
                input_tokens: 1500,
                output_tokens: 55,
                cached_tokens: 1000,
                reasoning_tokens: 0,
                total_tokens: 1555,
            })
        );
        assert_eq!(extract_anthropic_usage(&json!({})), None);
        assert_eq!(
            extract_anthropic_usage(&json!({"usage": {"input_tokens": 0, "output_tokens": 0}})),
            None
        );
    }
}
