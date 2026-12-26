//! Google Gemini `generateContent` 多模态适配器。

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

pub const DEFAULT_GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com";
pub const DEFAULT_GEMINI_MODEL: &str = "gemini-2.5-flash";

pub struct GeminiProvider {
    name: String,
    endpoint: String,
    model: String,
    api_key: String,
    extra_headers: BTreeMap<String, String>,
    temperature: Option<f64>,
    max_tokens: Option<u32>,
    client: Client,
    secrets: Vec<String>,
}

impl GeminiProvider {
    pub fn new(
        name: &str,
        cfg: &ProviderConfig,
        model_override: Option<&str>,
        mut secrets: Vec<String>,
    ) -> Result<Self, HarkError> {
        let base = cfg
            .base_url
            .as_deref()
            .unwrap_or(DEFAULT_GEMINI_BASE_URL)
            .trim_end_matches('/');
        let model = model_override
            .or(cfg.model.as_deref())
            .unwrap_or(DEFAULT_GEMINI_MODEL)
            .to_string();
        let endpoint = if base.contains(":generateContent") {
            base.to_string()
        } else {
            format!("{base}/v1beta/models/{model}:generateContent")
        };
        let api_key = cfg.resolve_api_key().ok_or_else(|| {
            HarkError::Config(format!(
                "provider {name} (gemini) 缺少 API Key（请设置 api_key_env 或 api_key）"
            ))
        })?;
        secrets.push(api_key.clone());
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
            max_tokens: cfg.max_tokens,
            client,
            secrets,
        })
    }

    fn redact(&self, s: &str) -> String {
        redact_secrets(s, &self.secrets)
    }
}

fn extract_gemini_text(body: &Value) -> Option<String> {
    let parts = body
        .get("candidates")?
        .get(0)?
        .get("content")?
        .get("parts")?
        .as_array()?;
    let joined: Vec<&str> = parts
        .iter()
        .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
        .collect();
    if joined.is_empty() {
        None
    } else {
        Some(joined.join("\n"))
    }
}

/// 提取 Gemini `generateContent` 响应中的精确 Token 用量。
pub fn extract_gemini_usage(body: &Value) -> Option<TokenUsage> {
    let u = body.get("usageMetadata")?;
    let input_tokens = u
        .get("promptTokenCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let output_tokens = u
        .get("candidatesTokenCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cached_tokens = u
        .get("cachedContentTokenCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let reasoning_tokens = u
        .get("thoughtsTokenCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let raw_total = u
        .get("totalTokenCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let total_tokens = if raw_total > 0 {
        raw_total
    } else {
        input_tokens
            .saturating_add(output_tokens)
            .saturating_add(reasoning_tokens)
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

impl ModelProvider for GeminiProvider {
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
            let mut parts = vec![json!({ "text": req.user_prompt })];
            if let Some(ref img_bytes) = req.image_jpeg {
                parts.push(json!({
                    "inlineData": {
                        "mimeType": "image/jpeg",
                        "data": BASE64.encode(img_bytes)
                    }
                }));
            }

            let mut payload = json!({
                "systemInstruction": {
                    "parts": [{ "text": req.system_prompt }]
                },
                "contents": [{
                    "role": "user",
                    "parts": parts
                }]
            });
            let mut gen_cfg = serde_json::Map::new();
            if let Some(temp) = self.temperature {
                gen_cfg.insert("temperature".to_string(), json!(temp));
            }
            if let Some(max_tok) = self.max_tokens {
                gen_cfg.insert("maxOutputTokens".to_string(), json!(max_tok));
            }
            if !gen_cfg.is_empty() {
                payload["generationConfig"] = Value::Object(gen_cfg);
            }

            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            // 通过请求头而非 URL query 传递 Key，防止日志/代理记录明文凭据
            let key_val = HeaderValue::from_str(&self.api_key).map_err(|_| {
                HarkError::Config(format!("provider {} 的 API Key 含非法 header 字符", self.name))
            })?;
            headers.insert(HeaderName::from_static("x-goog-api-key"), key_val);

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
                        "Gemini 接口请求失败 ({}): {e}",
                        self.endpoint
                    )))
                })?;

            let status = resp.status();
            let text = resp.text().await.map_err(|e| {
                HarkError::Provider(self.redact(&format!("读取 Gemini 响应体失败: {e}")))
            })?;
            if !status.is_success() {
                let snippet: String = self.redact(&text).chars().take(300).collect();
                return Err(HarkError::Provider(format!(
                    "Gemini 接口返回 HTTP {status}: {snippet}"
                )));
            }

            let parsed: Value = serde_json::from_str(&text).map_err(|e| {
                let snippet: String = self.redact(&text).chars().take(200).collect();
                HarkError::Provider(format!("解析 Gemini 响应 JSON 失败 ({e}): {snippet}"))
            })?;
            let text = extract_gemini_text(&parsed).ok_or_else(|| {
                HarkError::Provider(format!(
                    "Gemini 响应缺少 candidates[0].content.parts[].text: {}",
                    self.redact(&text).chars().take(200).collect::<String>()
                ))
            })?;
            let usage = extract_gemini_usage(&parsed);
            Ok(ModelResponse { text, usage })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_gemini_usage() {
        let body = json!({
            "usageMetadata": {
                "promptTokenCount": 900,
                "candidatesTokenCount": 40,
                "cachedContentTokenCount": 300,
                "thoughtsTokenCount": 20,
                "totalTokenCount": 960
            }
        });
        assert_eq!(
            extract_gemini_usage(&body),
            Some(TokenUsage {
                input_tokens: 900,
                output_tokens: 40,
                cached_tokens: 300,
                reasoning_tokens: 20,
                total_tokens: 960,
            })
        );

        let no_total = json!({
            "usageMetadata": {
                "promptTokenCount": 100,
                "candidatesTokenCount": 10,
                "thoughtsTokenCount": 5
            }
        });
        assert_eq!(
            extract_gemini_usage(&no_total).unwrap().total_tokens,
            115
        );

        assert_eq!(extract_gemini_usage(&json!({})), None);
        assert_eq!(
            extract_gemini_usage(&json!({"usageMetadata": {"totalTokenCount": 0}})),
            None
        );
    }
}
