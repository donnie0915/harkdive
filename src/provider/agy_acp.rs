//! 常驻 `agy acp --include-default-customizations=false` JSON-RPC 热连接池与 `WarmAgyAcpProvider`。
//!
//! 通过原生 ACP stdio 协议内联 JPEG base64 截图并复用任务级 session（吃满 Prefix Cache），
//! 跳过每次 `agy -p` 冷启动与额外 `read_file` 读图开销；发生断连/EOF/崩溃时自动清理并自愈重建。

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use crate::config::{redact_secrets, ProviderConfig};
use crate::provider::local_cli::{apply_system_proxy_envs, find_cli_in_path};
use crate::provider::{BoxFuture, ModelProvider, ModelRequest, ModelResponse};
use crate::types::{HarkError, TokenUsage};

/// 单个 ACP 会话最大复用轮数（超限自动轮换至干净新会话，防止累积过多历史大图拖慢云端推理）。
pub const MAX_TURNS_PER_ACP_SESSION: usize = 5;

/// 任务级 ACP 会话句柄：跟踪当前 `session_id` 及已执行的推理轮数。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AgyTaskSession {
    pub session_id: Option<String>,
    pub turns_used: usize,
}

/// `session/new` 返回的原始 AGY 模型条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgyRawModel {
    #[serde(rename = "modelId")]
    pub model_id: String,
    pub name: String,
}

/// AGY 思考档位标准顺序。
const AGY_EFFORT_ORDER: &[&str] = &["low", "medium", "high", "xhigh"];

/// 当 daemon 尚未预热完或离线冷启动时的内置标准 AGY 模型保底列表。
pub fn default_agy_raw_models() -> Vec<AgyRawModel> {
    let entries = [
        ("gemini-helium-low", "Gemini Helium (Low)"),
        ("gemini-helium-medium", "Gemini Helium (Medium)"),
        ("gemini-helium-high", "Gemini Helium (High)"),
        ("gemini-helium-xhigh", "Gemini Helium (XHigh)"),
        ("gemini-4-carbon-low", "Gemini Carbon (Low)"),
        ("gemini-4-carbon-medium", "Gemini Carbon (Medium)"),
        ("gemini-4-carbon-high", "Gemini Carbon (High)"),
        ("gemini-4-neon-low", "Gemini Neon (Low)"),
        ("gemini-4-neon-medium", "Gemini Neon (Medium)"),
        ("gemini-4-neon-high", "Gemini Neon (High)"),
        ("gemini-4-neon-xhigh", "Gemini Neon (XHigh)"),
        ("gemini-4-hydrogen-low", "Gemini Hydrogen (Low)"),
        ("gemini-4-hydrogen-medium", "Gemini Hydrogen (Medium)"),
        ("gemini-4-hydrogen-high", "Gemini Hydrogen (High)"),
        ("gemini-4-hydrogen-xhigh", "Gemini Hydrogen (XHigh)"),
        ("claude-sonnet-5-5-low", "Claude Sonnet 5.5 (Low)"),
        ("claude-sonnet-5-5-medium", "Claude Sonnet 5.5 (Medium)"),
        ("claude-sonnet-5-5-high", "Claude Sonnet 5.5 (High)"),
        ("claude-opus-5-5-low", "Claude Opus 5.5 (Low)"),
        ("claude-opus-5-5-medium", "Claude Opus 5.5 (Medium)"),
        ("claude-opus-5-5-high", "Claude Opus 5.5 (High)"),
        ("gemini-pro-orchestrator", "Orchestrator (Carbon)"),
        ("gemini-pro-orchestrator-neon", "Orchestrator (Neon)"),
    ];
    entries
        .into_iter()
        .map(|(id, name)| AgyRawModel {
            model_id: id.to_string(),
            name: name.to_string(),
        })
        .collect()
}

/// 剥离 AGY 模型 ID 尾部的 `-low`/`-medium`/`-high`/`-xhigh` 后缀，返回 `(base, suffix)`。
pub fn strip_agy_effort_suffix(model_id: &str) -> (&str, Option<&str>) {
    let trimmed = model_id.trim();
    for eff in AGY_EFFORT_ORDER {
        let suf = format!("-{eff}");
        if let Some(base) = trimmed.strip_suffix(&suf) {
            if !base.is_empty() {
                return (base, Some(eff));
            }
        }
    }
    (trimmed, None)
}

/// 剥离 AGY 显示名尾部的 ` (Low)` / ` (Medium)` / ` (High)` / ` (XHigh)`。
fn strip_agy_name_effort(name: &str) -> &str {
    let trimmed = name.trim();
    for suf in [" (Low)", " (Medium)", " (High)", " (XHigh)", " (low)", " (medium)", " (high)", " (xhigh)"] {
        if let Some(base) = trimmed.strip_suffix(suf) {
            return base.trim();
        }
    }
    trimmed
}

fn effort_rank(eff: &str) -> usize {
    match eff.to_ascii_lowercase().as_str() {
        "low" => 0,
        "medium" => 1,
        "high" => 2,
        "xhigh" => 3,
        _ => 1,
    }
}

/// 根据目标档位及模型族实际支持的档位列表，解析最终 AGY 模型 ID。
/// - 若 `effort` 为空，原样返回 `model`；
/// - 若 `supported_efforts` 为空且 `model` 本身无后缀（如 `gemini-pro-orchestrator`），不拼接后缀；
/// - 若请求的 `effort` 超出 `supported_efforts`，平滑对齐到最近可用档位（如 `xhigh` → `high`）。
pub fn resolve_agy_model_with_effort(
    model: &str,
    effort: Option<&str>,
    supported_efforts: &[String],
) -> String {
    let trimmed = model.trim();
    let Some(req_raw) = effort.map(str::trim).filter(|s| !s.is_empty()) else {
        return trimmed.to_string();
    };
    let req_eff = req_raw.to_ascii_lowercase();
    let (base, orig_suffix) = strip_agy_effort_suffix(trimmed);

    if supported_efforts.is_empty() && orig_suffix.is_none() {
        return trimmed.to_string();
    }

    let chosen = if supported_efforts.is_empty() {
        if AGY_EFFORT_ORDER.contains(&req_eff.as_str()) {
            req_eff.as_str()
        } else {
            return trimmed.to_string();
        }
    } else if let Some(exact) = supported_efforts
        .iter()
        .find(|e| e.eq_ignore_ascii_case(&req_eff))
    {
        exact.as_str()
    } else {
        // 对齐到最接近的可用档位（距离相等时取更高档位）
        let target_rank = effort_rank(&req_eff) as isize;
        supported_efforts
            .iter()
            .min_by_key(|e| {
                let r = effort_rank(e) as isize;
                ((r - target_rank).abs(), -r)
            })
            .map(String::as_str)
            .unwrap_or(req_eff.as_str())
    };

    format!("{base}-{chosen}")
}

/// 将原始 AGY 模型列表按基座模型族聚合，并按常用顺手顺序排列。
pub fn group_agy_models(
    raw: &[AgyRawModel],
    provider_name: &str,
    available: bool,
) -> Vec<crate::types::ModelCatalogItem> {
    use std::collections::BTreeMap;
    use crate::types::ModelCatalogItem;

    // base_id -> (display_label, efforts)
    let mut map: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    for entry in raw {
        let mid = entry.model_id.trim();
        if mid.is_empty() {
            continue;
        }
        let (base, suffix) = strip_agy_effort_suffix(mid);
        let label = strip_agy_name_effort(&entry.name);
        let slot = map
            .entry(base.to_string())
            .or_insert_with(|| (label.to_string(), Vec::new()));
        if let Some(eff) = suffix {
            if !slot.1.iter().any(|x| x == eff) {
                slot.1.push(eff.to_string());
            }
        }
    }

    let mut items: Vec<ModelCatalogItem> = map
        .into_iter()
        .map(|(base, (label, mut efforts))| {
            efforts.sort_by_key(|e| effort_rank(e));
            let default_effort = if efforts.is_empty() {
                None
            } else if efforts.iter().any(|e| e == "medium") {
                Some("medium".to_string())
            } else {
                Some(efforts[0].clone())
            };
            ModelCatalogItem {
                id: format!("agy:{base}"),
                label,
                provider: provider_name.to_string(),
                model: Some(base),
                efforts,
                default_effort,
                available,
            }
        })
        .collect();

    fn sort_priority(base_id: &str) -> usize {
        match base_id {
            "gemini-helium" => 0,
            "gemini-4-carbon" => 1,
            "gemini-4-neon" => 2,
            "claude-sonnet-5-5" => 3,
            "claude-opus-5-5" => 4,
            "gemini-4-hydrogen" => 5,
            "gemini-pro-orchestrator" => 6,
            "gemini-pro-orchestrator-neon" => 7,
            _ if base_id.contains("orchestrator") => 8,
            _ => 20,
        }
    }

    items.sort_by(|a, b| {
        let aid = a.model.as_deref().unwrap_or("");
        let bid = b.model.as_deref().unwrap_or("");
        sort_priority(aid)
            .cmp(&sort_priority(bid))
            .then_with(|| a.label.cmp(&b.label))
    });
    items
}

/// 构造 `agy acp` 启动参数。
pub fn build_acp_args() -> Vec<String> {
    vec![
        "acp".to_string(),
        "--include-default-customizations=false".to_string(),
    ]
}

/// 构造 ACP `initialize` JSON-RPC 请求。
pub fn build_acp_initialize_req(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {}
        }
    })
}

/// 构造 ACP `session/new` JSON-RPC 请求。
pub fn build_acp_session_new_req(id: u64, cwd: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/new",
        "params": {
            "cwd": cwd,
            "mcpServers": []
        }
    })
}

/// 构造 ACP `session/set_model` JSON-RPC 请求。
pub fn build_acp_set_model_req(id: u64, session_id: &str, model_id: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/set_model",
        "params": {
            "sessionId": session_id,
            "modelId": model_id
        }
    })
}

/// 构造 ACP `session/prompt` JSON-RPC 请求（支持内联 JPEG base64 图片）。
pub fn build_acp_prompt_req(
    id: u64,
    session_id: &str,
    text: &str,
    image_jpeg: Option<&[u8]>,
) -> Value {
    let mut prompt = Vec::new();
    if let Some(jpeg) = image_jpeg {
        prompt.push(json!({
            "type": "image",
            "mimeType": "image/jpeg",
            "data": BASE64.encode(jpeg)
        }));
    }
    prompt.push(json!({
        "type": "text",
        "text": text
    }));
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/prompt",
        "params": {
            "sessionId": session_id,
            "prompt": prompt
        }
    })
}

/// 纯函数：解析 Antigravity ACP 响应或 `usage_update` 中的精确 Token 用量。
pub fn parse_agy_usage(u: &Value) -> Option<TokenUsage> {
    if !u.is_object() {
        return None;
    }
    let input_tokens = u.get("inputTokens").and_then(|v| v.as_u64()).unwrap_or(0);
    let output_tokens = u.get("outputTokens").and_then(|v| v.as_u64()).unwrap_or(0);
    let cached_tokens = u
        .get("cachedReadTokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let reasoning_tokens = u.get("thoughtTokens").and_then(|v| v.as_u64()).unwrap_or(0);
    let raw_total = u.get("totalTokens").and_then(|v| v.as_u64()).unwrap_or(0);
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

/// ACP stdio 单行消息分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpIncoming {
    Response {
        id: u64,
        result: Option<Value>,
        error: Option<String>,
        usage: Option<TokenUsage>,
    },
    ServerRequest {
        id: Value,
        method: String,
    },
    AgentTextChunk(String),
    UsageUpdate(TokenUsage),
    Ignore,
}

/// 纯函数：解析 ACP stdout 输出的单行 JSON-RPC 消息。
/// 仅采集 `agent_message_chunk` 文本，严格忽略 `agent_thought_chunk`。
pub fn parse_acp_line(line: &str) -> AcpIncoming {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return AcpIncoming::Ignore;
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return AcpIncoming::Ignore;
    };

    // 同时包含 id 与 method：服务端反向请求（如 session/request_permission）
    if let (Some(id), Some(method)) = (val.get("id"), val.get("method").and_then(|m| m.as_str())) {
        if !id.is_null() {
            return AcpIncoming::ServerRequest {
                id: id.clone(),
                method: method.to_string(),
            };
        }
    }

    // 带 id 且无 method：JSON-RPC 响应
    if val.get("method").is_none() {
        if let Some(id) = val.get("id").and_then(|v| v.as_u64()) {
            if let Some(err) = val.get("error") {
                let msg = err
                    .get("message")
                    .and_then(|m| m.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| err.to_string());
                return AcpIncoming::Response {
                    id,
                    result: None,
                    error: Some(msg),
                    usage: None,
                };
            }
            if let Some(res_val) = val.get("result") {
                let usage = res_val.get("usage").and_then(parse_agy_usage);
                return AcpIncoming::Response {
                    id,
                    result: Some(res_val.clone()),
                    error: None,
                    usage,
                };
            }
        }
    }

    // 通知：采集 agent_message_chunk 的 text 或 usage_update 的 turnUsage，忽略 agent_thought_chunk
    if let Some(update) = val.get("params").and_then(|p| p.get("update")) {
        match update.get("sessionUpdate").and_then(|s| s.as_str()) {
            Some("agent_message_chunk") => {
                if let Some(content) = update.get("content") {
                    if content.get("type").and_then(|t| t.as_str()) == Some("text") {
                        if let Some(text) = content.get("text").and_then(|t| t.as_str()) {
                            return AcpIncoming::AgentTextChunk(text.to_string());
                        }
                    }
                }
            }
            Some("usage_update") => {
                if let Some(turn_usage) = update
                    .get("_meta")
                    .and_then(|m| m.get("antigravity"))
                    .and_then(|a| a.get("turnUsage"))
                    .and_then(parse_agy_usage)
                {
                    return AcpIncoming::UsageUpdate(turn_usage);
                }
            }
            _ => {}
        }
    }

    AcpIncoming::Ignore
}

fn extract_result_text_fallback(result: Option<&Value>) -> Option<String> {
    let r = result?;
    if let Some(s) = r.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(s.to_string());
    }
    for key in ["text", "output", "message"] {
        if let Some(s) = r.get(key).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
            return Some(s.to_string());
        }
    }
    if let Some(arr) = r.get("content").and_then(|v| v.as_array()) {
        let mut buf = String::new();
        for item in arr {
            if item.get("type").and_then(|t| t.as_str()) == Some("text") {
                if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                    buf.push_str(t);
                }
            }
        }
        if !buf.trim().is_empty() {
            return Some(buf);
        }
    }
    None
}

/// 纯函数：判断 ACP 返回的错误消息是否属于可重试的瞬时网络/上游抖动错误。
pub fn is_transient_acp_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "eof",
        "connection reset",
        "broken pipe",
        "timed out",
        "timeout",
        "unavailable",
        "502",
        "503",
        "504",
        "bad gateway",
        "overloaded",
        "temporarily",
        "connection refused",
    ];
    PATTERNS.iter().any(|p| lower.contains(p))
}

enum AcpTurnFailure {
    BrokenConnection(HarkError),
    LogicError(HarkError),
}

struct AcpProcess {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    next_id: u64,
}

impl AcpProcess {
    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    async fn send_json(&mut self, val: &Value) -> Result<(), HarkError> {
        let line = format!("{val}\n");
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| HarkError::Provider(format!("写入 agy acp 失败: {e}")))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| HarkError::Provider(format!("flush agy acp 失败: {e}")))?;
        Ok(())
    }

    async fn reject_server_request(&mut self, id: Value) -> Result<(), HarkError> {
        let reply = json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32601,
                "message": "tool execution disabled in HarkDive JSON mode"
            }
        });
        self.send_json(&reply).await
    }

    fn kill_bg(mut self) {
        let _ = self.child.start_kill();
        tokio::spawn(async move {
            let _ = self.child.wait().await;
        });
    }
}

struct AcpState {
    proc: Option<AcpProcess>,
    ready_session_id: Option<String>,
    last_session_id: Option<String>,
    current_model: Option<String>,
}

/// 可跨多次 `harkdive run` 共享的常驻 `agy acp` 热连接池。
pub struct AgyAcpPool {
    cli_path: PathBuf,
    default_model: Option<String>,
    state: Mutex<AcpState>,
    available_models: std::sync::RwLock<Vec<AgyRawModel>>,
    ready: AtomicBool,
}

impl AgyAcpPool {
    pub fn new(cli_path: Option<PathBuf>) -> Self {
        Self::with_default_model(cli_path, None)
    }

    pub fn with_default_model(cli_path: Option<PathBuf>, default_model: Option<String>) -> Self {
        let path = cli_path
            .or_else(|| find_cli_in_path("agy"))
            .unwrap_or_else(|| PathBuf::from("agy"));
        let clean_model = default_model
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Self {
            cli_path: path,
            default_model: clean_model,
            state: Mutex::new(AcpState {
                proc: None,
                ready_session_id: None,
                last_session_id: None,
                current_model: None,
            }),
            available_models: std::sync::RwLock::new(Vec::new()),
            ready: AtomicBool::new(false),
        }
    }

    /// 返回从最近一次 `session/new` 响应顺手缓存的账号真实模型列表（可能为空）。
    pub fn cached_models(&self) -> Vec<AgyRawModel> {
        self.available_models
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }

    fn reset_state(&self, st: &mut AcpState) {
        if let Some(p) = st.proc.take() {
            p.kill_bg();
        }
        st.ready_session_id = None;
        st.last_session_id = None;
        st.current_model = None;
        self.ready.store(false, Ordering::SeqCst);
    }

    async fn ensure_process_locked(&self, st: &mut AcpState) -> Result<(), HarkError> {
        if let Some(ref mut proc_ref) = st.proc {
            if matches!(proc_ref.child.try_wait(), Ok(Some(_))) {
                self.reset_state(st);
            } else {
                return Ok(());
            }
        }

        let args = build_acp_args();
        let mut cmd = Command::new(&self.cli_path);
        cmd.args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        apply_system_proxy_envs(&mut cmd);

        let mut child = cmd.spawn().map_err(|e| {
            HarkError::Provider(format!(
                "启动 agy acp ({}) 失败: {e}",
                self.cli_path.display()
            ))
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| HarkError::Provider("无法获取 agy acp stdin".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| HarkError::Provider("无法获取 agy acp stdout".to_string()))?;

        let mut proc_obj = AcpProcess {
            child,
            stdin,
            lines: BufReader::new(stdout).lines(),
            next_id: 1,
        };

        let init_id = proc_obj.alloc_id();
        let init_req = build_acp_initialize_req(init_id);
        if let Err(e) = proc_obj.send_json(&init_req).await {
            proc_obj.kill_bg();
            return Err(e);
        }

        let init_res = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match proc_obj.lines.next_line().await {
                    Ok(Some(line)) => match parse_acp_line(&line) {
                        AcpIncoming::Response { id, error: None, .. } if id == init_id => {
                            return Ok(());
                        }
                        AcpIncoming::Response {
                            id,
                            error: Some(msg),
                            ..
                        } if id == init_id => {
                            return Err(HarkError::Provider(format!(
                                "agy acp initialize 失败: {msg}"
                            )));
                        }
                        AcpIncoming::ServerRequest { id, .. } => {
                            proc_obj.reject_server_request(id).await?;
                        }
                        _ => {}
                    },
                    Ok(None) => {
                        return Err(HarkError::Provider(
                            "agy acp initialize 时连接意外关闭".to_string(),
                        ));
                    }
                    Err(e) => {
                        return Err(HarkError::Provider(format!(
                            "agy acp initialize 读取失败: {e}"
                        )));
                    }
                }
            }
        })
        .await;

        match init_res {
            Ok(Ok(())) => {
                st.proc = Some(proc_obj);
                Ok(())
            }
            Ok(Err(e)) => {
                proc_obj.kill_bg();
                Err(e)
            }
            Err(_) => {
                proc_obj.kill_bg();
                Err(HarkError::Provider("agy acp initialize 超时（>15s）".to_string()))
            }
        }
    }

    async fn create_session_locked(&self, st: &mut AcpState) -> Result<String, HarkError> {
        let proc_ref = st
            .proc
            .as_mut()
            .ok_or_else(|| HarkError::Provider("agy acp 进程未启动".to_string()))?;
        let req_id = proc_ref.alloc_id();
        let req = build_acp_session_new_req(req_id, "/tmp");
        if let Err(e) = proc_ref.send_json(&req).await {
            self.reset_state(st);
            return Err(e);
        }

        let res = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match proc_ref.lines.next_line().await {
                    Ok(Some(line)) => match parse_acp_line(&line) {
                        AcpIncoming::Response {
                            id,
                            result,
                            error: None,
                            ..
                        } if id == req_id => {
                            if let Some(arr) = result
                                .as_ref()
                                .and_then(|r| r.get("models"))
                                .and_then(|m| m.get("availableModels"))
                                .and_then(|a| a.as_array())
                            {
                                let parsed: Vec<AgyRawModel> = arr
                                    .iter()
                                    .filter_map(|item| {
                                        serde_json::from_value::<AgyRawModel>(item.clone()).ok()
                                    })
                                    .filter(|m| !m.model_id.trim().is_empty())
                                    .collect();
                                if !parsed.is_empty() {
                                    if let Ok(mut guard) = self.available_models.write() {
                                        *guard = parsed;
                                    }
                                }
                            }
                            let sid = result
                                .as_ref()
                                .and_then(|r| {
                                    r.get("sessionId")
                                        .or_else(|| r.get("session_id"))
                                        .and_then(|v| v.as_str())
                                })
                                .map(String::from);
                            return sid.ok_or_else(|| {
                                HarkError::Provider(
                                    "agy acp session/new 响应缺少 sessionId".to_string(),
                                )
                            });
                        }
                        AcpIncoming::Response {
                            id,
                            error: Some(msg),
                            ..
                        } if id == req_id => {
                            return Err(HarkError::Provider(format!(
                                "agy acp session/new 失败: {msg}"
                            )));
                        }
                        AcpIncoming::ServerRequest { id, .. } => {
                            proc_ref.reject_server_request(id).await?;
                        }
                        _ => {}
                    },
                    Ok(None) => {
                        return Err(HarkError::Provider(
                            "agy acp session/new 时连接意外关闭".to_string(),
                        ));
                    }
                    Err(e) => {
                        return Err(HarkError::Provider(format!(
                            "agy acp session/new 读取失败: {e}"
                        )));
                    }
                }
            }
        })
        .await;

        match res {
            Ok(Ok(sid)) => Ok(sid),
            Ok(Err(e)) => {
                self.reset_state(st);
                Err(e)
            }
            Err(_) => {
                self.reset_state(st);
                Err(HarkError::Provider("agy acp session/new 超时（>15s）".to_string()))
            }
        }
    }

    async fn set_model_locked(
        &self,
        st: &mut AcpState,
        session_id: &str,
        model_id: &str,
    ) -> Result<(), AcpTurnFailure> {
        let proc_ref = st
            .proc
            .as_mut()
            .ok_or_else(|| AcpTurnFailure::BrokenConnection(HarkError::Provider("agy acp 进程未启动".to_string())))?;
        let req_id = proc_ref.alloc_id();
        let req = build_acp_set_model_req(req_id, session_id, model_id);
        if let Err(e) = proc_ref.send_json(&req).await {
            self.reset_state(st);
            return Err(AcpTurnFailure::BrokenConnection(e));
        }

        let res = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match proc_ref.lines.next_line().await {
                    Ok(Some(line)) => match parse_acp_line(&line) {
                        AcpIncoming::Response { id, error: None, .. } if id == req_id => {
                            return Ok(());
                        }
                        AcpIncoming::Response {
                            id,
                            error: Some(msg),
                            ..
                        } if id == req_id => {
                            return Err(AcpTurnFailure::LogicError(HarkError::Provider(format!(
                                "agy acp session/set_model 失败: {msg}"
                            ))));
                        }
                        AcpIncoming::ServerRequest { id, .. } => {
                            proc_ref
                                .reject_server_request(id)
                                .await
                                .map_err(AcpTurnFailure::BrokenConnection)?;
                        }
                        _ => {}
                    },
                    Ok(None) => {
                        return Err(AcpTurnFailure::BrokenConnection(HarkError::Provider(
                            "agy acp session/set_model 时连接意外关闭".to_string(),
                        )));
                    }
                    Err(e) => {
                        return Err(AcpTurnFailure::BrokenConnection(HarkError::Provider(
                            format!("agy acp session/set_model 读取失败: {e}"),
                        )));
                    }
                }
            }
        })
        .await;

        match res {
            Ok(Ok(())) => {
                st.last_session_id = Some(session_id.to_string());
                st.current_model = Some(model_id.to_string());
                Ok(())
            }
            Ok(Err(AcpTurnFailure::BrokenConnection(e))) => {
                self.reset_state(st);
                Err(AcpTurnFailure::BrokenConnection(e))
            }
            Ok(Err(AcpTurnFailure::LogicError(e))) => Err(AcpTurnFailure::LogicError(e)),
            Err(_) => {
                self.reset_state(st);
                Err(AcpTurnFailure::BrokenConnection(HarkError::Provider(
                    "agy acp session/set_model 超时（>10s）".to_string(),
                )))
            }
        }
    }

    /// 预热常驻 `agy acp` 进程并提前创建一个干净的 `ready_session_id`（若配置了默认模型则同步预绑定）。
    pub async fn warmup(&self) -> Result<(), HarkError> {
        let mut st = self.state.lock().await;
        self.ensure_process_locked(&mut st).await?;
        if st.ready_session_id.is_none() {
            let sid = self.create_session_locked(&mut st).await?;
            if let Some(ref dm) = self.default_model {
                let _ = self.set_model_locked(&mut st, &sid, dm).await;
            }
            st.ready_session_id = Some(sid);
        }
        self.ready.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// 在后台异步补齐下一个空闲 `ready_session_id`，不阻塞当前任务返回。
    pub fn prewarm_async(self: &Arc<Self>) {
        let pool = Arc::clone(self);
        tokio::spawn(async move {
            let _ = pool.warmup().await;
        });
    }

    /// 执行一轮 ACP 推理并返回 `(文本, 可选 TokenUsage)`；超 `MAX_TURNS_PER_ACP_SESSION` 自动轮换新会话；
    /// 遇到断连/EOF/崩溃时自动清空任务 session、重建子进程并重试 1 次。
    pub async fn complete_turn_with_usage(
        &self,
        task_session: &Mutex<AgyTaskSession>,
        model: Option<&str>,
        prompt: &str,
        image_jpeg: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<(String, Option<TokenUsage>), HarkError> {
        let (res, _rotated) = self
            .complete_turn_with_fallback(
                task_session,
                model,
                prompt,
                prompt,
                image_jpeg,
                timeout,
            )
            .await;
        res
    }

    /// 执行一轮 ACP 推理，仅返回回复文本（兼容旧调用方）。
    pub async fn complete_turn(
        &self,
        task_session: &Mutex<AgyTaskSession>,
        model: Option<&str>,
        prompt: &str,
        image_jpeg: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<String, HarkError> {
        self.complete_turn_with_usage(task_session, model, prompt, image_jpeg, timeout)
            .await
            .map(|(text, _)| text)
    }

    async fn complete_turn_with_fallback(
        &self,
        task_session: &Mutex<AgyTaskSession>,
        model: Option<&str>,
        prompt: &str,
        fallback_full_prompt: &str,
        image_jpeg: Option<&[u8]>,
        timeout: Duration,
    ) -> (Result<(String, Option<TokenUsage>), HarkError>, bool) {
        let mut rotated = false;
        {
            let mut ts = task_session.lock().await;
            if ts.turns_used >= MAX_TURNS_PER_ACP_SESSION {
                ts.session_id = None;
                ts.turns_used = 0;
                rotated = true;
            }
        }
        let effective_prompt = if rotated { fallback_full_prompt } else { prompt };

        match self
            .run_turn_once(task_session, model, effective_prompt, image_jpeg, timeout)
            .await
        {
            Ok(out) => (Ok(out), rotated),
            Err(AcpTurnFailure::LogicError(e)) => (Err(e), rotated),
            Err(AcpTurnFailure::BrokenConnection(_)) => {
                // 清空失效的任务级 session，使用重建后的新进程和新 session 携带完整提示词重试 1 次
                {
                    let mut ts = task_session.lock().await;
                    ts.session_id = None;
                    ts.turns_used = 0;
                }
                let retry_res = match self
                    .run_turn_once(
                        task_session,
                        model,
                        fallback_full_prompt,
                        image_jpeg,
                        timeout,
                    )
                    .await
                {
                    Ok(out) => Ok(out),
                    Err(AcpTurnFailure::BrokenConnection(e))
                    | Err(AcpTurnFailure::LogicError(e)) => Err(e),
                };
                (retry_res, true)
            }
        }
    }

    async fn run_turn_once(
        &self,
        task_session: &Mutex<AgyTaskSession>,
        model: Option<&str>,
        prompt: &str,
        image_jpeg: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<(String, Option<TokenUsage>), AcpTurnFailure> {
        let mut st = self.state.lock().await;
        self.ensure_process_locked(&mut st)
            .await
            .map_err(AcpTurnFailure::BrokenConnection)?;

        // 1. 优先复用任务内既有 session_id；首步或轮换后优先 take 预热 session_id（0ms 延迟）
        let sid = {
            let mut ts = task_session.lock().await;
            if let Some(ref existing) = ts.session_id {
                existing.clone()
            } else if let Some(prewarmed) = st.ready_session_id.take() {
                ts.session_id = Some(prewarmed.clone());
                ts.turns_used = 0;
                prewarmed
            } else {
                let fresh = self
                    .create_session_locked(&mut st)
                    .await
                    .map_err(AcpTurnFailure::BrokenConnection)?;
                self.ready.store(true, Ordering::SeqCst);
                ts.session_id = Some(fresh.clone());
                ts.turns_used = 0;
                fresh
            }
        };

        // 2. 若指定了 model 且与当前 session 记录的 model 不同，发送 session/set_model（0ms）
        if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
            let already_set =
                st.last_session_id.as_deref() == Some(sid.as_str())
                    && st.current_model.as_deref() == Some(m);
            if !already_set {
                self.set_model_locked(&mut st, &sid, m).await?;
            }
        }

        // 3. 发送 session/prompt 并循环收集 agent_message_chunk
        let proc_ref = st
            .proc
            .as_mut()
            .ok_or_else(|| AcpTurnFailure::BrokenConnection(HarkError::Provider("agy acp 进程未启动".to_string())))?;
        let req_id = proc_ref.alloc_id();
        let req = build_acp_prompt_req(req_id, &sid, prompt, image_jpeg);
        if let Err(e) = proc_ref.send_json(&req).await {
            self.reset_state(&mut st);
            return Err(AcpTurnFailure::BrokenConnection(e));
        }

        let mut chunks = String::new();
        let mut last_usage: Option<TokenUsage> = None;
        let res = tokio::time::timeout(timeout, async {
            loop {
                match proc_ref.lines.next_line().await {
                    Ok(Some(line)) => match parse_acp_line(&line) {
                        AcpIncoming::AgentTextChunk(t) => {
                            chunks.push_str(&t);
                        }
                        AcpIncoming::UsageUpdate(u) => {
                            last_usage = Some(u);
                        }
                        AcpIncoming::ServerRequest { id, .. } => {
                            proc_ref
                                .reject_server_request(id)
                                .await
                                .map_err(AcpTurnFailure::BrokenConnection)?;
                        }
                        AcpIncoming::Response {
                            id,
                            result,
                            error: None,
                            usage,
                        } if id == req_id => {
                            let final_text = if !chunks.trim().is_empty() {
                                chunks
                            } else if let Some(fb) = extract_result_text_fallback(result.as_ref()) {
                                fb
                            } else {
                                return Err(AcpTurnFailure::LogicError(HarkError::Provider(
                                    "agy acp session/prompt 完成但未返回文本".to_string(),
                                )));
                            };
                            return Ok((final_text, usage.or(last_usage)));
                        }
                        AcpIncoming::Response {
                            id,
                            error: Some(msg),
                            ..
                        } if id == req_id => {
                            if is_transient_acp_error(&msg) {
                                return Err(AcpTurnFailure::BrokenConnection(
                                    HarkError::Provider(format!(
                                        "agy acp 瞬时网络/上游错误: {msg}"
                                    )),
                                ));
                            }
                            return Err(AcpTurnFailure::LogicError(HarkError::Provider(format!(
                                "agy acp session/prompt 失败: {msg}"
                            ))));
                        }
                        _ => {}
                    },
                    Ok(None) => {
                        return Err(AcpTurnFailure::BrokenConnection(HarkError::Provider(
                            "agy acp 连接在 prompt 执行期间意外关闭".to_string(),
                        )));
                    }
                    Err(e) => {
                        return Err(AcpTurnFailure::BrokenConnection(HarkError::Provider(
                            format!("读取 agy acp 输出流失败: {e}"),
                        )));
                    }
                }
            }
        })
        .await;

        match res {
            Ok(Ok(text)) => {
                task_session.lock().await.turns_used += 1;
                Ok(text)
            }
            Ok(Err(AcpTurnFailure::BrokenConnection(e))) => {
                self.reset_state(&mut st);
                Err(AcpTurnFailure::BrokenConnection(e))
            }
            Ok(Err(AcpTurnFailure::LogicError(e))) => Err(AcpTurnFailure::LogicError(e)),
            Err(_) => {
                self.reset_state(&mut st);
                Err(AcpTurnFailure::BrokenConnection(HarkError::Provider(format!(
                    "agy acp session/prompt 超时（>{}s）",
                    timeout.as_secs()
                ))))
            }
        }
    }

    /// 优雅关闭常驻 `agy acp` 子进程。
    pub async fn shutdown(&self) {
        let mut st = self.state.lock().await;
        if let Some(mut proc_obj) = st.proc.take() {
            let _ = proc_obj.child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), proc_obj.child.wait()).await;
        }
        st.ready_session_id = None;
        st.last_session_id = None;
        st.current_model = None;
        self.ready.store(false, Ordering::SeqCst);
    }
}

/// 绑定单次 `harkdive run` 任务的温热 `agy acp` Provider。
pub struct WarmAgyAcpProvider {
    name: String,
    model: Option<String>,
    pool: Arc<AgyAcpPool>,
    task_session: Arc<Mutex<AgyTaskSession>>,
    timeout: Duration,
    secrets: Vec<String>,
}

impl WarmAgyAcpProvider {
    pub fn new(
        name: &str,
        cfg: &ProviderConfig,
        model_override: Option<&str>,
        pool: Arc<AgyAcpPool>,
        task_session: Arc<Mutex<AgyTaskSession>>,
        secrets: Vec<String>,
    ) -> Self {
        Self {
            name: name.to_string(),
            model: model_override
                .or(cfg.model.as_deref())
                .map(|s| s.to_string()),
            pool,
            task_session,
            timeout: Duration::from_secs(cfg.timeout_secs.max(5)),
            secrets,
        }
    }
}

impl ModelProvider for WarmAgyAcpProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn model(&self) -> &str {
        self.model.as_deref().unwrap_or("agy-acp-warm")
    }

    fn complete<'a>(&'a self, req: &'a ModelRequest) -> BoxFuture<'a, Result<String, HarkError>> {
        Box::pin(async move { self.complete_with_usage(req).await.map(|r| r.text) })
    }

    fn complete_with_usage<'a>(
        &'a self,
        req: &'a ModelRequest,
    ) -> BoxFuture<'a, Result<ModelResponse, HarkError>> {
        Box::pin(async move {
            let full_prompt = format!("{}\n\n---\n\n{}", req.system_prompt, req.user_prompt);
            let needs_full_prompt = {
                let ts = self.task_session.lock().await;
                ts.session_id.is_none() || ts.turns_used >= MAX_TURNS_PER_ACP_SESSION
            };
            // 续步复用已有 session，吃满 Prefix Cache 并省掉重复 system_prompt token；
            // 首步或达到轮换阈值开新 session 时重新携带完整 system_prompt。
            let prompt = if needs_full_prompt {
                full_prompt.clone()
            } else {
                format!(
                    "严格保持上述 JSON 动作协议不变，勿调用任何内置文件/终端工具，只输出严格 JSON。\n\n{}",
                    req.user_prompt
                )
            };
            let (res, rotated) = self
                .pool
                .complete_turn_with_fallback(
                    &self.task_session,
                    self.model.as_deref(),
                    &prompt,
                    &full_prompt,
                    req.image_jpeg.as_deref(),
                    self.timeout,
                )
                .await;
            if rotated {
                self.pool.prewarm_async();
            }
            res.map(|(text, usage)| ModelResponse { text, usage })
                .map_err(|e| HarkError::Provider(redact_secrets(&e.to_string(), &self.secrets)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(unix)]
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn test_build_acp_requests_and_parse_lines() {
        assert_eq!(
            build_acp_args(),
            vec!["acp", "--include-default-customizations=false"]
        );

        let init = build_acp_initialize_req(1);
        assert_eq!(init["method"], "initialize");
        assert_eq!(init["params"]["protocolVersion"], 1);
        assert_eq!(init["params"]["clientCapabilities"], json!({}));

        let snew = build_acp_session_new_req(2, "/tmp");
        assert_eq!(snew["method"], "session/new");
        assert_eq!(snew["params"]["cwd"], "/tmp");
        assert_eq!(snew["params"]["mcpServers"], json!([]));

        let smod = build_acp_set_model_req(3, "sess-1", "gemini-helium-medium");
        assert_eq!(smod["method"], "session/set_model");
        assert_eq!(smod["params"]["sessionId"], "sess-1");
        assert_eq!(smod["params"]["modelId"], "gemini-helium-medium");

        let jpeg = b"\xff\xd8\xff\xe0test";
        let prompt = build_acp_prompt_req(4, "sess-1", "点击按钮", Some(jpeg));
        assert_eq!(prompt["method"], "session/prompt");
        assert_eq!(prompt["params"]["prompt"][0]["type"], "image");
        assert_eq!(prompt["params"]["prompt"][0]["mimeType"], "image/jpeg");
        assert_eq!(prompt["params"]["prompt"][0]["data"], BASE64.encode(jpeg));
        assert_eq!(prompt["params"]["prompt"][1]["type"], "text");
        assert_eq!(prompt["params"]["prompt"][1]["text"], "点击按钮");

        // agent_message_chunk 收集
        let msg_line = r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"{\"thought\":"}}}}"#;
        assert_eq!(
            parse_acp_line(msg_line),
            AcpIncoming::AgentTextChunk("{\"thought\":".to_string())
        );

        // agent_thought_chunk 严格忽略
        let thought_line = r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"思考过程不能混入"}}}}"#;
        assert_eq!(parse_acp_line(thought_line), AcpIncoming::Ignore);

        // 服务端反向请求识别
        let rev_req = r#"{"jsonrpc":"2.0","id":99,"method":"session/request_permission","params":{"tool":"bash"}}"#;
        assert_eq!(
            parse_acp_line(rev_req),
            AcpIncoming::ServerRequest {
                id: json!(99),
                method: "session/request_permission".to_string()
            }
        );

        // 响应识别（含 usage 解析）
        let resp_ok = r#"{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn","usage":{"inputTokens":12277,"outputTokens":18,"cachedReadTokens":500,"cachedWriteTokens":0,"thoughtTokens":16,"totalTokens":12295}}}"#;
        assert_eq!(
            parse_acp_line(resp_ok),
            AcpIncoming::Response {
                id: 4,
                result: Some(json!({
                    "stopReason": "end_turn",
                    "usage": {
                        "inputTokens": 12277,
                        "outputTokens": 18,
                        "cachedReadTokens": 500,
                        "cachedWriteTokens": 0,
                        "thoughtTokens": 16,
                        "totalTokens": 12295
                    }
                })),
                error: None,
                usage: Some(TokenUsage {
                    input_tokens: 12277,
                    output_tokens: 18,
                    cached_tokens: 500,
                    reasoning_tokens: 16,
                    total_tokens: 12295,
                }),
            }
        );

        // usage_update 通知解析
        let usage_update = r#"{"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"usage_update","_meta":{"antigravity":{"turnUsage":{"inputTokens":1000,"outputTokens":20,"cachedReadTokens":300,"thoughtTokens":15}}}}}}"#;
        assert_eq!(
            parse_acp_line(usage_update),
            AcpIncoming::UsageUpdate(TokenUsage {
                input_tokens: 1000,
                output_tokens: 20,
                cached_tokens: 300,
                reasoning_tokens: 15,
                total_tokens: 1035,
            })
        );
        assert_eq!(parse_agy_usage(&json!({"inputTokens": 0, "outputTokens": 0})), None);

        let resp_err = r#"{"jsonrpc":"2.0","id":5,"error":{"code":-32000,"message":"boom"}}"#;
        assert_eq!(
            parse_acp_line(resp_err),
            AcpIncoming::Response {
                id: 5,
                result: None,
                error: Some("boom".to_string()),
                usage: None,
            }
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_agy_acp_pool_mock_warmup_reuse_and_self_heal() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("harkdive-mock-agy-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let script_path = dir.join("mock_agy.py");
        let counter_path = dir.join("turn_count.txt");

        let script = format!(
            r#"#!/usr/bin/env python3
import json, os, sys

counter_file = {counter:?}
pid = os.getpid()
seq = 0

def read_count():
    try:
        return int(open(counter_file).read().strip())
    except Exception:
        return 0

def write_count(n):
    open(counter_file, "w").write(str(n))

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"protocolVersion": 1}}}})
    elif method == "session/new":
        seq += 1
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"sessionId": f"s-{{pid}}-{{seq}}"}}}})
    elif method == "session/set_model":
        send({{"jsonrpc": "2.0", "id": mid, "result": {{}}}})
    elif method == "session/prompt":
        c = read_count() + 1
        write_count(c)
        # 第 2 轮模拟进程突然崩溃，验证客户端自动重建自愈
        if c == 2:
            os._exit(1)
        sid = msg["params"]["sessionId"]
        # 故意先发一次反向请求 session/request_permission，验证不会死锁
        send({{"jsonrpc": "2.0", "id": 777, "method": "session/request_permission", "params": {{}}}})
        reply = json.loads(sys.stdin.readline())
        assert reply.get("id") == 777 and "error" in reply
        # 发一段 thought chunk，应被严格忽略
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"update": {{"sessionUpdate": "agent_thought_chunk", "content": {{"type": "text", "text": "IGNORE_ME"}}}}}}}})
        # 再发两段 message chunk
        payload = json.dumps({{"thought": f"pid={{pid}},sid={{sid}},c={{c}}", "actions": [{{"type": "done", "answer": f"{{pid}}|{{sid}}|{{c}}"}}]}})
        half = len(payload) // 2
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": payload[:half]}}}}}}}})
        send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": payload[half:]}}}}}}}})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"stopReason": "end_turn"}}}})
"#,
            counter = counter_path.to_string_lossy()
        );
        fs::write(&script_path, script).unwrap();
        let mut perms = fs::metadata(&script_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script_path, perms).unwrap();

        let pool = Arc::new(AgyAcpPool::new(Some(script_path)));
        assert!(!pool.is_ready());
        pool.warmup().await.expect("warmup 应成功");
        assert!(pool.is_ready());

        let task_sid = Mutex::new(AgyTaskSession::default());
        // 第 1 轮：拿到预热 session 并成功忽略 thought chunk + 回复反向请求不死锁
        let out1 = pool
            .complete_turn(
                &task_sid,
                Some("gemini-helium-medium"),
                "step1",
                Some(b"jpg"),
                Duration::from_secs(5),
            )
            .await
            .expect("第 1 轮应成功");
        assert!(!out1.contains("IGNORE_ME"));
        let v1: Value = serde_json::from_str(&out1).unwrap();
        let ans1 = v1["actions"][0]["answer"].as_str().unwrap().to_string();
        let parts1: Vec<&str> = ans1.split('|').collect();
        let pid1 = parts1[0];
        let sid1 = parts1[1];
        assert_eq!(task_sid.lock().await.session_id.as_deref(), Some(sid1));
        assert_eq!(task_sid.lock().await.turns_used, 1);

        // 第 2 轮：模拟 c==2 崩溃后自动重建自愈（c==3 成功），生成新的 PID 与 sessionId
        let out2 = pool
            .complete_turn(
                &task_sid,
                Some("gemini-helium-medium"),
                "step2",
                None,
                Duration::from_secs(5),
            )
            .await
            .expect("崩溃后应自动重建自愈成功");
        let v2: Value = serde_json::from_str(&out2).unwrap();
        let ans2 = v2["actions"][0]["answer"].as_str().unwrap().to_string();
        let parts2: Vec<&str> = ans2.split('|').collect();
        assert_ne!(parts2[0], pid1, "自愈后应切换至新子进程 PID");
        assert_eq!(parts2[2], "3");
        let sid2 = parts2[1].to_string();

        // 第 3 轮：同一任务继续复用同一个热 PID 与同一个 sessionId（吃满 Prefix Cache）
        let out3 = pool
            .complete_turn(
                &task_sid,
                Some("gemini-helium-medium"),
                "step3",
                None,
                Duration::from_secs(5),
            )
            .await
            .expect("第 3 轮应复用同一热 session 成功");
        let v3: Value = serde_json::from_str(&out3).unwrap();
        let ans3 = v3["actions"][0]["answer"].as_str().unwrap().to_string();
        let parts3: Vec<&str> = ans3.split('|').collect();
        assert_eq!(parts3[0], parts2[0], "第 3 轮应复用同一子进程 PID");
        assert_eq!(parts3[1], sid2, "同一任务续步应复用同一 sessionId");
        assert_eq!(parts3[2], "4");

        pool.shutdown().await;
        assert!(!pool.is_ready());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_is_transient_acp_error() {
        assert!(is_transient_acp_error("unexpected EOF reading stream"));
        assert!(is_transient_acp_error("HTTP 503 Service Unavailable"));
        assert!(is_transient_acp_error("upstream 502 Bad Gateway"));
        assert!(is_transient_acp_error("request timed out after 30s"));
        assert!(is_transient_acp_error("connection reset by peer"));
        assert!(is_transient_acp_error("server overloaded, retry later"));
        assert!(!is_transient_acp_error("invalid model id: foo-bar"));
        assert!(!is_transient_acp_error("unauthorized: invalid api key"));
        assert!(!is_transient_acp_error("bad request: missing sessionId"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_agy_acp_pool_retries_on_transient_eof_response() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "harkdive-mock-agy-eof-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let script_path = dir.join("mock_agy_eof.py");
        let counter_path = dir.join("eof_count.txt");

        let script = format!(
            r#"#!/usr/bin/env python3
import json, os, sys

counter_file = {counter:?}
pid = os.getpid()

def read_count():
    try:
        return int(open(counter_file).read().strip())
    except Exception:
        return 0

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"protocolVersion": 1}}}})
    elif method == "session/new":
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"sessionId": f"s-{{pid}}"}}}})
    elif method == "session/set_model":
        send({{"jsonrpc": "2.0", "id": mid, "result": {{}}}})
    elif method == "session/prompt":
        c = read_count() + 1
        open(counter_file, "w").write(str(c))
        if c == 1:
            send({{"jsonrpc": "2.0", "id": mid, "error": {{"code": -32001, "message": "stream error: unexpected EOF"}}}})
        else:
            payload = json.dumps({{"thought": "recovered", "actions": [{{"type": "done", "answer": f"ok-{{pid}}-{{c}}"}}]}})
            send({{"jsonrpc": "2.0", "method": "session/update", "params": {{"update": {{"sessionUpdate": "agent_message_chunk", "content": {{"type": "text", "text": payload}}}}}}}})
            send({{"jsonrpc": "2.0", "id": mid, "result": {{"stopReason": "end_turn"}}}})
"#,
            counter = counter_path.to_string_lossy()
        );
        fs::write(&script_path, script).unwrap();
        let mut perms = fs::metadata(&script_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script_path, perms).unwrap();

        let pool = Arc::new(AgyAcpPool::new(Some(script_path)));
        pool.warmup().await.expect("warmup 应成功");
        let task_sid = Mutex::new(AgyTaskSession::default());
        let out = pool
            .complete_turn(
                &task_sid,
                Some("gemini-helium-medium"),
                "prompt",
                None,
                Duration::from_secs(5),
            )
            .await
            .expect("遇到瞬时 EOF 错误应自动重置并重试成功");
        assert!(out.contains("ok-"));
        assert!(out.contains("-2"));
        assert_eq!(task_sid.lock().await.turns_used, 1);

        pool.shutdown().await;
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_agy_acp_session_rotates_after_max_turns() {
        use std::collections::BTreeMap;
        use crate::config::ProviderKind;

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "harkdive-mock-agy-rot-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let script_path = dir.join("mock_agy_rot.py");

        let script = r#"#!/usr/bin/env python3
import json, sys

seq = 0
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": 1}})
    elif method == "session/new":
        seq += 1
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": f"rot-{seq}"}})
    elif method == "session/set_model":
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "session/prompt":
        sid = msg["params"]["sessionId"]
        text = msg["params"]["prompt"][-1]["text"]
        has_sys = "SYS_MARKER" in text
        payload = json.dumps({"thought": sid, "actions": [{"type": "done", "answer": f"{sid}|{int(has_sys)}"}]})
        send({"jsonrpc": "2.0", "method": "session/update", "params": {"update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": payload}}}})
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#;
        fs::write(&script_path, script).unwrap();
        let mut perms = fs::metadata(&script_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script_path, perms).unwrap();

        let pool = Arc::new(AgyAcpPool::new(Some(script_path)));
        pool.warmup().await.expect("warmup 应成功");
        let task_session = Arc::new(Mutex::new(AgyTaskSession::default()));
        let cfg = ProviderConfig {
            kind: ProviderKind::AgyCli,
            base_url: None,
            api_key: None,
            api_key_env: None,
            model: Some("gemini-helium-medium".to_string()),
            reasoning_effort: None,
            service_tier: None,
            timeout_secs: 10,
            extra_headers: BTreeMap::new(),
            cli_path: None,
            temperature: None,
            max_tokens: None,
            wire_api: None,
        };
        let prov = WarmAgyAcpProvider::new(
            "agy_helium",
            &cfg,
            None,
            Arc::clone(&pool),
            Arc::clone(&task_session),
            Vec::new(),
        );

        let mut results = Vec::new();
        for step in 1..=(MAX_TURNS_PER_ACP_SESSION + 1) {
            let req = ModelRequest {
                task: "long".to_string(),
                system_prompt: "SYS_MARKER".to_string(),
                user_prompt: format!("step-{step}"),
                image_jpeg: None,
                step,
            };
            let raw = prov.complete(&req).await.expect("推理应成功");
            let v: Value = serde_json::from_str(&raw).unwrap();
            results.push(v["actions"][0]["answer"].as_str().unwrap().to_string());
        }

        // 第 1 轮：rot-1 且携带 system_prompt (1)
        assert_eq!(results[0], "rot-1|1");
        // 第 2..=MAX_TURNS 轮：复用 rot-1 且省掉 system_prompt (0)
        for (idx, item) in results.iter().enumerate().take(MAX_TURNS_PER_ACP_SESSION).skip(1) {
            assert_eq!(item, "rot-1|0", "第 {} 轮应复用 rot-1 且不重复发送 system_prompt", idx + 1);
        }
        // 超过阈值后的下一轮：自动轮换为新 sessionId (非 rot-1) 且重新携带 system_prompt (1)
        let rotated = &results[MAX_TURNS_PER_ACP_SESSION];
        assert!(rotated.ends_with("|1"), "轮换后必须重新携带 system_prompt: {rotated}");
        assert!(!rotated.starts_with("rot-1|"), "轮换后必须切换新 sessionId: {rotated}");
        assert_eq!(task_session.lock().await.turns_used, 1);

        pool.shutdown().await;
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_group_agy_models_and_resolve_effort() {
        let raw = default_agy_raw_models();
        assert_eq!(raw.len(), 23);

        let grouped = group_agy_models(&raw, "agy_helium", true);
        assert_eq!(grouped.len(), 8);
        assert_eq!(grouped[0].id, "agy:gemini-helium");
        assert_eq!(grouped[0].label, "Gemini Helium");
        assert_eq!(grouped[0].efforts, vec!["low", "medium", "high", "xhigh"]);
        assert_eq!(grouped[0].default_effort.as_deref(), Some("medium"));

        let carbon = grouped.iter().find(|i| i.id == "agy:gemini-4-carbon").unwrap();
        assert_eq!(carbon.efforts, vec!["low", "medium", "high"]);
        // gemini-4-carbon 不支持 xhigh -> 平滑对齐 high
        assert_eq!(
            resolve_agy_model_with_effort("gemini-4-carbon", Some("xhigh"), &carbon.efforts),
            "gemini-4-carbon-high"
        );
        assert_eq!(
            resolve_agy_model_with_effort("gemini-helium", Some("high"), &grouped[0].efforts),
            "gemini-helium-high"
        );
        assert_eq!(
            resolve_agy_model_with_effort("gemini-helium-low", Some("xhigh"), &grouped[0].efforts),
            "gemini-helium-xhigh"
        );
        assert_eq!(
            resolve_agy_model_with_effort("gemini-helium-low", None, &grouped[0].efforts),
            "gemini-helium-low"
        );

        let orch = grouped
            .iter()
            .find(|i| i.id == "agy:gemini-pro-orchestrator")
            .unwrap();
        assert!(orch.efforts.is_empty());
        assert_eq!(
            resolve_agy_model_with_effort("gemini-pro-orchestrator", Some("high"), &orch.efforts),
            "gemini-pro-orchestrator"
        );
    }
}
