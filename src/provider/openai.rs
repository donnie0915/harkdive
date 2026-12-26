//! OpenAI 兼容多模态适配器（默认 Chat Completions，可选 `wire_api = "responses"` 走 `/v1/responses`）。

use std::collections::BTreeMap;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use reqwest::Client;
use serde_json::{json, Value};

use crate::config::{redact_secrets, ProviderConfig};
use crate::provider::{BoxFuture, ModelProvider, ModelRequest, ModelResponse};
use crate::types::{HarkError, TokenUsage};

pub const DEFAULT_OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const DEFAULT_OPENAI_MODEL: &str = "gpt-4o";

pub struct OpenAiProvider {
    name: String,
    endpoint: String,
    use_responses_api: bool,
    model: String,
    api_key: Option<String>,
    extra_headers: BTreeMap<String, String>,
    temperature: Option<f64>,
    max_tokens: Option<u32>,
    reasoning_effort: Option<String>,
    client: Client,
    secrets: Vec<String>,
}

impl OpenAiProvider {
    pub fn new(
        name: &str,
        cfg: &ProviderConfig,
        model_override: Option<&str>,
        mut secrets: Vec<String>,
    ) -> Result<Self, HarkError> {
        let base = cfg
            .base_url
            .as_deref()
            .unwrap_or(DEFAULT_OPENAI_BASE_URL)
            .trim_end_matches('/');
        let use_responses_api = cfg
            .wire_api
            .as_deref()
            .map(|s| s.eq_ignore_ascii_case("responses"))
            .unwrap_or(false);
        let endpoint = if use_responses_api {
            resolve_responses_url(base)
        } else {
            resolve_chat_completions_url(base)
        };
        let model = model_override
            .or(cfg.model.as_deref())
            .unwrap_or(DEFAULT_OPENAI_MODEL)
            .to_string();
        let api_key = cfg.resolve_api_key();
        if let Some(ref k) = api_key {
            secrets.push(k.clone());
        }
        let client = Client::builder()
            .timeout(Duration::from_secs(cfg.timeout_secs.max(1)))
            .build()
            .map_err(|e| HarkError::Provider(format!("创建 HTTP 客户端失败: {e}")))?;

        Ok(Self {
            name: name.to_string(),
            endpoint,
            use_responses_api,
            model,
            api_key,
            extra_headers: cfg.extra_headers.clone(),
            temperature: cfg.temperature,
            max_tokens: cfg.max_tokens,
            reasoning_effort: cfg.reasoning_effort.clone(),
            client,
            secrets,
        })
    }

    fn redact(&self, s: &str) -> String {
        redact_secrets(s, &self.secrets)
    }
}

pub fn resolve_chat_completions_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else if trimmed.ends_with("/v1") {
        format!("{trimmed}/chat/completions")
    } else {
        format!("{trimmed}/v1/chat/completions")
    }
}

pub fn resolve_responses_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    if trimmed.ends_with("/responses") {
        trimmed.to_string()
    } else if trimmed.ends_with("/v1") {
        format!("{trimmed}/responses")
    } else {
        format!("{trimmed}/v1/responses")
    }
}

fn extract_openai_text(body: &Value) -> Option<String> {
    let content = body.get("choices")?.get(0)?.get("message")?.get("content")?;
    if let Some(s) = content.as_str() {
        return Some(s.to_string());
    }
    if let Some(arr) = content.as_array() {
        let joined: Vec<&str> = arr
            .iter()
            .filter_map(|item| item.get("text").and_then(|t| t.as_str()))
            .collect();
        if !joined.is_empty() {
            return Some(joined.join("\n"));
        }
    }
    None
}

pub fn extract_responses_text(body: &Value) -> Option<String> {
    if let Some(text) = body
        .get("output_text")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(text.to_string());
    }
    let output = body.get("output")?.as_array()?;
    let mut parts = Vec::new();
    for item in output {
        if let Some(content) = item.get("content").and_then(|c| c.as_array()) {
            for block in content {
                let kind = block.get("type").and_then(|t| t.as_str());
                if matches!(kind, Some("output_text") | Some("text")) {
                    if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                        parts.push(text);
                    }
                }
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

/// 提取 OpenAI 响应中的精确 Token 用量（兼容 Chat Completions 与 Responses API）。
pub fn extract_openai_usage(body: &Value) -> Option<TokenUsage> {
    let u = body.get("usage")?;
    let input_tokens = u
        .get("prompt_tokens")
        .or_else(|| u.get("input_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let output_tokens = u
        .get("completion_tokens")
        .or_else(|| u.get("output_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cached_tokens = u
        .get("prompt_tokens_details")
        .or_else(|| u.get("input_tokens_details"))
        .and_then(|d| d.get("cached_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let reasoning_tokens = u
        .get("completion_tokens_details")
        .or_else(|| u.get("output_tokens_details"))
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let raw_total = u.get("total_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
    let total_tokens = if raw_total > 0 {
        raw_total
    } else {
        input_tokens.saturating_add(output_tokens)
    };
    let usage = TokenUsage {
        input_tokens,
        output_tokens,
        cached_tokens,
        reasoning_tokens,
        total_tokens,
    };
    if usage.is_zero() {
        None
    } else {
        Some(usage)
    }
}

impl ModelProvider for OpenAiProvider {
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
            let payload = if self.use_responses_api {
                let mut input_content = vec![json!({
                    "type": "input_text",
                    "text": req.user_prompt
                })];
                if let Some(ref img_bytes) = req.image_jpeg {
                    let b64 = BASE64.encode(img_bytes);
                    input_content.push(json!({
                        "type": "input_image",
                        "image_url": format!("data:image/jpeg;base64,{b64}")
                    }));
                }
                let mut body = json!({
                    "model": self.model,
                    "instructions": req.system_prompt,
                    "input": [{
                        "role": "user",
                        "content": input_content
                    }]
                });
                if let Some(temp) = self.temperature {
                    body["temperature"] = json!(temp);
                }
                if let Some(max_tok) = self.max_tokens {
                    body["max_output_tokens"] = json!(max_tok);
                }
                if let Some(ref eff) = self.reasoning_effort {
                    if !eff.trim().is_empty() {
                        body["reasoning"] = json!({ "effort": eff.trim() });
                    }
                }
                body
            } else {
                let mut user_content = vec![json!({
                    "type": "text",
                    "text": req.user_prompt
                })];
                if let Some(ref img_bytes) = req.image_jpeg {
                    let b64 = BASE64.encode(img_bytes);
                    user_content.push(json!({
                        "type": "image_url",
                        "image_url": {
                            "url": format!("data:image/jpeg;base64,{b64}")
                        }
                    }));
                }
                let mut body = json!({
                    "model": self.model,
                    "messages": [
                        { "role": "system", "content": req.system_prompt },
                        { "role": "user", "content": user_content }
                    ]
                });
                if let Some(temp) = self.temperature {
                    body["temperature"] = json!(temp);
                }
                if let Some(max_tok) = self.max_tokens {
                    body["max_tokens"] = json!(max_tok);
                }
                body
            };

            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            if let Some(ref key) = self.api_key {
                let val = HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| {
                    HarkError::Config(format!("provider {} 的 API Key 含非法 HTTP header 字符", self.name))
                })?;
                headers.insert(AUTHORIZATION, val);
            }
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
                        "OpenAI 兼容接口请求失败 ({}): {e}",
                        self.endpoint
                    )))
                })?;

            let status = resp.status();
            let text = resp.text().await.map_err(|e| {
                HarkError::Provider(self.redact(&format!("读取 OpenAI 响应体失败: {e}")))
            })?;
            if !status.is_success() {
                let snippet: String = self.redact(&text).chars().take(300).collect();
                return Err(HarkError::Provider(format!(
                    "OpenAI 兼容接口返回 HTTP {status}: {snippet}"
                )));
            }

            let parsed: Value = serde_json::from_str(&text).map_err(|e| {
                let snippet: String = self.redact(&text).chars().take(200).collect();
                HarkError::Provider(format!("解析 OpenAI 响应 JSON 失败 ({e}): {snippet}"))
            })?;
            let extracted = if self.use_responses_api {
                extract_responses_text(&parsed)
            } else {
                extract_openai_text(&parsed)
            };
            let text = extracted.ok_or_else(|| {
                let expected = if self.use_responses_api {
                    "output_text 或 output[].content[].text"
                } else {
                    "choices[0].message.content"
                };
                HarkError::Provider(format!(
                    "OpenAI 响应缺少 {expected}: {}",
                    self.redact(&text).chars().take(200).collect::<String>()
                ))
            })?;
            let usage = extract_openai_usage(&parsed);
            Ok(ModelResponse { text, usage })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_openai_usage_chat_and_responses() {
        let chat = json!({
            "usage": {
                "prompt_tokens": 1200,
                "completion_tokens": 45,
                "total_tokens": 1245,
                "prompt_tokens_details": { "cached_tokens": 800 },
                "completion_tokens_details": { "reasoning_tokens": 12 }
            }
        });
        assert_eq!(
            extract_openai_usage(&chat),
            Some(TokenUsage {
                input_tokens: 1200,
                output_tokens: 45,
                cached_tokens: 800,
                reasoning_tokens: 12,
                total_tokens: 1245,
            })
        );

        let responses = json!({
            "usage": {
                "input_tokens": 500,
                "output_tokens": 25,
                "input_tokens_details": { "cached_tokens": 100 },
                "output_tokens_details": { "reasoning_tokens": 5 }
            }
        });
        assert_eq!(
            extract_openai_usage(&responses),
            Some(TokenUsage {
                input_tokens: 500,
                output_tokens: 25,
                cached_tokens: 100,
                reasoning_tokens: 5,
                total_tokens: 525,
            })
        );

        assert_eq!(extract_openai_usage(&json!({})), None);
        assert_eq!(
            extract_openai_usage(&json!({"usage": {"prompt_tokens": 0, "completion_tokens": 0}})),
            None
        );
    }
}
