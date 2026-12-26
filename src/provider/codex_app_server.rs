//! 常驻 `codex app-server` JSON-RPC 热连接池与 `WarmCodexProvider`。
//!
//! 跨多次 `run` 任务复用同一个预热的 `codex app-server` 子进程和干净隔离的预建 thread，
//! 消除冷启动开销；发生 IO 断连/超时/EOF 时自动 kill 清理并在下次请求时自愈重建。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use crate::config::{redact_secrets, write_private_file, ProviderConfig};
use crate::provider::local_cli::{find_cli_in_path, sanitize_cli_token};
use crate::provider::{BoxFuture, ModelProvider, ModelRequest, ModelResponse};
use crate::types::{HarkError, TokenUsage};

/// 构造 `codex app-server` 启动参数。
pub fn build_app_server_args(service_tier: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "app-server".to_string(),
        "--disable".to_string(),
        "apps".to_string(),
        "--disable".to_string(),
        "hooks".to_string(),
        "--disable".to_string(),
        "plugins".to_string(),
        "-c".to_string(),
        "mcp_servers={}".to_string(),
        "-c".to_string(),
        "notify=[]".to_string(),
    ];
    if let Some(tier) = service_tier.and_then(sanitize_cli_token) {
        args.push("-c".to_string());
        args.push(format!("service_tier=\"{tier}\""));
    }
    args
}

/// 构造 `initialize` JSON-RPC 请求。
pub fn build_initialize_request(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "clientInfo": {
                "name": "harkdive",
                "version": env!("CARGO_PKG_VERSION")
            }
        }
    })
}

/// 构造 `thread/start` JSON-RPC 请求（干净隔离只读临时会话）。
pub fn build_thread_start_request(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "thread/start",
        "params": {
            "cwd": "/tmp",
            "ephemeral": true,
            "sandbox": "read-only",
            "approvalPolicy": "never"
        }
    })
}

/// 构造 `turn/start` JSON-RPC 请求。
pub fn build_turn_start_request(
    id: u64,
    thread_id: &str,
    prompt: &str,
    image_path: Option<&Path>,
    model: Option<&str>,
    effort: Option<&str>,
) -> Value {
    let mut input = Vec::new();
    if let Some(p) = image_path {
        input.push(json!({
            "type": "localImage",
            "path": p.to_string_lossy()
        }));
    }
    input.push(json!({
        "type": "text",
        "text": prompt
    }));

    let mut params = json!({
        "threadId": thread_id,
        "input": input
    });
    if let Some(eff) = effort.and_then(sanitize_cli_token) {
        params["effort"] = json!(eff);
    }
    if let Some(m) = model.filter(|s| !s.trim().is_empty()) {
        params["model"] = json!(m);
    }
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "turn/start",
        "params": params
    })
}

/// 纯函数：解析 `codex app-server` `thread/tokenUsage/updated` 通知中的精确 Token 用量。
/// 优先读取 `tokenUsage.last`（若无则回退 `tokenUsage.total`）。
pub fn parse_codex_token_usage(val: &Value) -> Option<TokenUsage> {
    let tu = val
        .get("tokenUsage")
        .or_else(|| val.get("params").and_then(|p| p.get("tokenUsage")))
        .unwrap_or(val);
    let bucket = tu.get("last").or_else(|| tu.get("total")).unwrap_or(tu);
    if !bucket.is_object() {
        return None;
    }
    let input_tokens = bucket
        .get("inputTokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let output_tokens = bucket
        .get("outputTokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cached_tokens = bucket
        .get("cachedInputTokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let reasoning_tokens = bucket
        .get("reasoningOutputTokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let raw_total = bucket
        .get("totalTokens")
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

/// `codex app-server` 单行通知/响应分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppServerEvent {
    ResponseOk { id: u64, result: Value },
    ResponseErr { id: u64, message: String },
    AgentMessage(String),
    TokenUsageUpdated(TokenUsage),
    TurnCompleted { failed_error: Option<String> },
    Ignore,
}

/// 纯函数：解析 `codex app-server` 输出的单行 JSON-RPC 消息。
pub fn parse_app_server_line(line: &str) -> AppServerEvent {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return AppServerEvent::Ignore;
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return AppServerEvent::Ignore;
    };

    // 带 id 且无 method：RPC 响应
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
                return AppServerEvent::ResponseErr { id, message: msg };
            }
            let result = val.get("result").cloned().unwrap_or(Value::Null);
            return AppServerEvent::ResponseOk { id, result };
        }
    }

    match val.get("method").and_then(|m| m.as_str()) {
        Some("item/completed") => {
            if let Some(item) = val.get("params").and_then(|p| p.get("item")) {
                if item.get("type").and_then(|t| t.as_str()) == Some("agentMessage") {
                    if let Some(text) = item
                        .get("text")
                        .and_then(|t| t.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        return AppServerEvent::AgentMessage(text.to_string());
                    }
                }
            }
            AppServerEvent::Ignore
        }
        Some("thread/tokenUsage/updated") => {
            if let Some(usage) = val.get("params").and_then(parse_codex_token_usage) {
                AppServerEvent::TokenUsageUpdated(usage)
            } else {
                AppServerEvent::Ignore
            }
        }
        Some("turn/completed") => {
            let turn = val.get("params").and_then(|p| p.get("turn"));
            let status = turn
                .and_then(|t| t.get("status"))
                .and_then(|s| s.as_str())
                .unwrap_or("");
            if status.eq_ignore_ascii_case("failed") {
                let err_msg = turn
                    .and_then(|t| t.get("error"))
                    .and_then(|e| {
                        e.get("message")
                            .and_then(|m| m.as_str())
                            .or_else(|| e.as_str())
                    })
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("turn 执行失败")
                    .to_string();
                AppServerEvent::TurnCompleted {
                    failed_error: Some(err_msg),
                }
            } else {
                AppServerEvent::TurnCompleted { failed_error: None }
            }
        }
        _ => AppServerEvent::Ignore,
    }
}

/// 内部错误分类：区分连接损坏（需自愈重建与重试）与普通业务错误。
#[derive(Debug)]
enum TurnFailure {
    BrokenConnection(HarkError),
    LogicError(HarkError),
}

struct WarmSession {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    next_id: u64,
}

impl WarmSession {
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
            .map_err(|e| HarkError::Provider(format!("写入 codex app-server 失败: {e}")))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| HarkError::Provider(format!("flush codex app-server 失败: {e}")))?;
        Ok(())
    }

    fn kill_bg(mut self) {
        let _ = self.child.start_kill();
        tokio::spawn(async move {
            let _ = self.child.wait().await;
        });
    }
}

struct AppServerState {
    session: Option<WarmSession>,
    prewarmed_thread: Option<String>,
}

/// 独占临时目录守卫，Drop 时自动清理截图文件。
struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self, HarkError> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir)
            .map_err(|e| HarkError::System(format!("创建临时目录失败: {e}")))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 可跨多次 `harkdive run` 共享的常驻 `codex app-server` 热连接池。
pub struct CodexAppServerPool {
    cli_path: PathBuf,
    service_tier: Option<String>,
    state: Mutex<AppServerState>,
    ready: AtomicBool,
}

impl CodexAppServerPool {
    pub fn new(cli_path: Option<PathBuf>, service_tier: Option<String>) -> Self {
        let path = cli_path
            .or_else(|| find_cli_in_path("codex"))
            .unwrap_or_else(|| PathBuf::from("codex"));
        Self {
            cli_path: path,
            service_tier,
            state: Mutex::new(AppServerState {
                session: None,
                prewarmed_thread: None,
            }),
            ready: AtomicBool::new(false),
        }
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }

    fn reset_state(&self, st: &mut AppServerState) {
        if let Some(sess) = st.session.take() {
            sess.kill_bg();
        }
        st.prewarmed_thread = None;
        self.ready.store(false, Ordering::SeqCst);
    }

    async fn ensure_session_locked(&self, st: &mut AppServerState) -> Result<(), HarkError> {
        if let Some(ref mut sess) = st.session {
            if matches!(sess.child.try_wait(), Ok(Some(_))) {
                self.reset_state(st);
            } else {
                return Ok(());
            }
        }
        let args = build_app_server_args(self.service_tier.as_deref());
        let mut cmd = Command::new(&self.cli_path);
        cmd.args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        crate::provider::local_cli::apply_system_proxy_envs(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| {
                HarkError::Provider(format!(
                    "启动 codex app-server ({}) 失败: {e}",
                    self.cli_path.display()
                ))
            })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| HarkError::Provider("无法获取 codex app-server stdin".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| HarkError::Provider("无法获取 codex app-server stdout".to_string()))?;

        let mut sess = WarmSession {
            child,
            stdin,
            lines: BufReader::new(stdout).lines(),
            next_id: 1,
        };

        let init_id = sess.alloc_id();
        let init_req = build_initialize_request(init_id);
        if let Err(e) = sess.send_json(&init_req).await {
            sess.kill_bg();
            return Err(e);
        }

        let init_res = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match sess.lines.next_line().await {
                    Ok(Some(line)) => match parse_app_server_line(&line) {
                        AppServerEvent::ResponseOk { id, .. } if id == init_id => {
                            return Ok(());
                        }
                        AppServerEvent::ResponseErr { id, message } if id == init_id => {
                            return Err(HarkError::Provider(format!(
                                "codex app-server initialize 失败: {message}"
                            )));
                        }
                        _ => {}
                    },
                    Ok(None) => {
                        return Err(HarkError::Provider(
                            "codex app-server initialize 时连接意外关闭".to_string(),
                        ));
                    }
                    Err(e) => {
                        return Err(HarkError::Provider(format!(
                            "codex app-server initialize 读取失败: {e}"
                        )));
                    }
                }
            }
        })
        .await;

        match init_res {
            Ok(Ok(())) => {
                st.session = Some(sess);
                Ok(())
            }
            Ok(Err(e)) => {
                sess.kill_bg();
                Err(e)
            }
            Err(_) => {
                sess.kill_bg();
                Err(HarkError::Provider(
                    "codex app-server initialize 超时（>15s）".to_string(),
                ))
            }
        }
    }

    async fn start_thread_locked(&self, st: &mut AppServerState) -> Result<String, HarkError> {
        let sess = st
            .session
            .as_mut()
            .ok_or_else(|| HarkError::Provider("codex app-server 会话未建立".to_string()))?;
        let req_id = sess.alloc_id();
        let req = build_thread_start_request(req_id);
        if let Err(e) = sess.send_json(&req).await {
            self.reset_state(st);
            return Err(e);
        }

        let res = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match sess.lines.next_line().await {
                    Ok(Some(line)) => match parse_app_server_line(&line) {
                        AppServerEvent::ResponseOk { id, result } if id == req_id => {
                            let tid = result
                                .get("thread")
                                .and_then(|t| t.get("id"))
                                .and_then(|v| v.as_str())
                                .or_else(|| result.get("threadId").and_then(|v| v.as_str()))
                                .map(String::from);
                            return tid.ok_or_else(|| {
                                HarkError::Provider(
                                    "codex app-server thread/start 响应缺少 thread.id".to_string(),
                                )
                            });
                        }
                        AppServerEvent::ResponseErr { id, message } if id == req_id => {
                            return Err(HarkError::Provider(format!(
                                "codex app-server thread/start 失败: {message}"
                            )));
                        }
                        _ => {}
                    },
                    Ok(None) => {
                        return Err(HarkError::Provider(
                            "codex app-server thread/start 时连接意外关闭".to_string(),
                        ));
                    }
                    Err(e) => {
                        return Err(HarkError::Provider(format!(
                            "codex app-server thread/start 读取失败: {e}"
                        )));
                    }
                }
            }
        })
        .await;

        match res {
            Ok(Ok(tid)) => Ok(tid),
            Ok(Err(e)) => {
                self.reset_state(st);
                Err(e)
            }
            Err(_) => {
                self.reset_state(st);
                Err(HarkError::Provider(
                    "codex app-server thread/start 超时（>10s）".to_string(),
                ))
            }
        }
    }

    /// 预热常驻会话并提前建好一条干净隔离的 `thread_id`。
    pub async fn warm_up(&self) -> Result<(), HarkError> {
        let mut st = self.state.lock().await;
        self.ensure_session_locked(&mut st).await?;
        if st.prewarmed_thread.is_none() {
            let tid = self.start_thread_locked(&mut st).await?;
            st.prewarmed_thread = Some(tid);
        }
        self.ready.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// 优先零等待复用 `prewarmed_thread`，若无则立即新建一条 thread。
    pub async fn acquire_thread(&self) -> Result<String, HarkError> {
        let mut st = self.state.lock().await;
        self.ensure_session_locked(&mut st).await?;
        if let Some(tid) = st.prewarmed_thread.take() {
            return Ok(tid);
        }
        let tid = self.start_thread_locked(&mut st).await?;
        self.ready.store(true, Ordering::SeqCst);
        Ok(tid)
    }

    /// 在指定 `thread_id` 上执行一轮推理，返回 `(最终回复文本, 可选 TokenUsage)`。
    #[allow(clippy::too_many_arguments)]
    pub async fn run_turn_with_usage(
        &self,
        thread_id: &str,
        prompt: &str,
        image_jpeg: Option<&[u8]>,
        model: Option<&str>,
        effort: Option<&str>,
        timeout: Duration,
        secrets: &[String],
    ) -> Result<(String, Option<TokenUsage>), HarkError> {
        match self
            .run_turn_inner(thread_id, prompt, image_jpeg, model, effort, timeout, secrets)
            .await
        {
            Ok(out) => Ok(out),
            Err(TurnFailure::BrokenConnection(e)) | Err(TurnFailure::LogicError(e)) => Err(e),
        }
    }

    /// 在指定 `thread_id` 上执行一轮推理，并返回最终回复文本。
    #[allow(clippy::too_many_arguments)]
    pub async fn run_turn(
        &self,
        thread_id: &str,
        prompt: &str,
        image_jpeg: Option<&[u8]>,
        model: Option<&str>,
        effort: Option<&str>,
        timeout: Duration,
        secrets: &[String],
    ) -> Result<String, HarkError> {
        self.run_turn_with_usage(thread_id, prompt, image_jpeg, model, effort, timeout, secrets)
            .await
            .map(|(text, _)| text)
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_turn_inner(
        &self,
        thread_id: &str,
        prompt: &str,
        image_jpeg: Option<&[u8]>,
        model: Option<&str>,
        effort: Option<&str>,
        timeout: Duration,
        secrets: &[String],
    ) -> Result<(String, Option<TokenUsage>), TurnFailure> {
        let _tmp_guard = if image_jpeg.is_some() {
            Some(TempDirGuard::new("harkdive-warm-codex").map_err(TurnFailure::LogicError)?)
        } else {
            None
        };
        let img_path = if let (Some(bytes), Some(tmp)) = (image_jpeg, _tmp_guard.as_ref()) {
            let p = tmp.path().join("observation.jpg");
            write_private_file(&p, bytes).map_err(TurnFailure::LogicError)?;
            Some(p)
        } else {
            None
        };

        let mut st = self.state.lock().await;
        self.ensure_session_locked(&mut st)
            .await
            .map_err(TurnFailure::BrokenConnection)?;

        let sess = st.session.as_mut().unwrap();
        let req_id = sess.alloc_id();
        let req = build_turn_start_request(
            req_id,
            thread_id,
            prompt,
            img_path.as_deref(),
            model,
            effort,
        );
        if let Err(e) = sess.send_json(&req).await {
            self.reset_state(&mut st);
            return Err(TurnFailure::BrokenConnection(e));
        }

        let mut last_text = String::new();
        let mut last_usage: Option<TokenUsage> = None;
        let turn_res = tokio::time::timeout(timeout, async {
            loop {
                match sess.lines.next_line().await {
                    Ok(Some(line)) => match parse_app_server_line(&line) {
                        AppServerEvent::ResponseErr { id, message } if id == req_id => {
                            let clean = redact_secrets(&message, secrets);
                            return Err(TurnFailure::LogicError(HarkError::Provider(format!(
                                "codex app-server turn/start 失败: {clean}"
                            ))));
                        }
                        AppServerEvent::AgentMessage(text) => {
                            last_text = text;
                        }
                        AppServerEvent::TokenUsageUpdated(u) => {
                            last_usage = Some(u);
                        }
                        AppServerEvent::TurnCompleted { failed_error } => {
                            if let Some(err) = failed_error {
                                let clean = redact_secrets(&err, secrets);
                                return Err(TurnFailure::LogicError(HarkError::Provider(format!(
                                    "codex app-server turn 执行失败: {clean}"
                                ))));
                            }
                            if last_text.trim().is_empty() {
                                return Err(TurnFailure::LogicError(HarkError::Provider(
                                    "codex app-server turn 完成但未返回任何消息".to_string(),
                                )));
                            }
                            return Ok((last_text, last_usage));
                        }
                        _ => {}
                    },
                    Ok(None) => {
                        return Err(TurnFailure::BrokenConnection(HarkError::Provider(
                            "codex app-server 连接在 turn 执行期间意外关闭".to_string(),
                        )));
                    }
                    Err(e) => {
                        return Err(TurnFailure::BrokenConnection(HarkError::Provider(format!(
                            "读取 codex app-server 输出流失败: {e}"
                        ))));
                    }
                }
            }
        })
        .await;

        match turn_res {
            Ok(Ok(text)) => Ok(text),
            Ok(Err(TurnFailure::BrokenConnection(e))) => {
                self.reset_state(&mut st);
                Err(TurnFailure::BrokenConnection(e))
            }
            Ok(Err(TurnFailure::LogicError(e))) => Err(TurnFailure::LogicError(e)),
            Err(_) => {
                self.reset_state(&mut st);
                Err(TurnFailure::BrokenConnection(HarkError::Provider(format!(
                    "codex app-server turn 执行超时（>{}s）",
                    timeout.as_secs()
                ))))
            }
        }
    }

    /// 优雅关闭常驻子进程（供 daemon 收到退出信号时清理）。
    pub async fn shutdown(&self) {
        let mut st = self.state.lock().await;
        if let Some(mut sess) = st.session.take() {
            let _ = sess.child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), sess.child.wait()).await;
        }
        st.prewarmed_thread = None;
        self.ready.store(false, Ordering::SeqCst);
    }
}

/// 绑定单次 `harkdive run` 任务的温热 Codex Provider。
/// 同一任务内主/快两档可共享 `task_thread_id` 与常驻热连接池，跨任务严格隔离。
pub struct WarmCodexProvider {
    name: String,
    pool: Arc<CodexAppServerPool>,
    task_thread_id: Arc<Mutex<Option<String>>>,
    model: Option<String>,
    reasoning_effort: Option<String>,
    timeout: Duration,
    secrets: Vec<String>,
}

impl WarmCodexProvider {
    pub fn new(
        name: &str,
        cfg: &ProviderConfig,
        model_override: Option<&str>,
        pool: Arc<CodexAppServerPool>,
        task_thread_id: Arc<Mutex<Option<String>>>,
        secrets: Vec<String>,
    ) -> Self {
        Self {
            name: name.to_string(),
            pool,
            task_thread_id,
            model: model_override
                .or(cfg.model.as_deref())
                .map(|s| s.to_string()),
            reasoning_effort: cfg.reasoning_effort.clone(),
            timeout: Duration::from_secs(cfg.timeout_secs.max(5)),
            secrets,
        }
    }

    async fn get_or_acquire_thread(&self) -> Result<String, HarkError> {
        let mut guard = self.task_thread_id.lock().await;
        if let Some(ref tid) = *guard {
            return Ok(tid.clone());
        }
        let tid = self.pool.acquire_thread().await?;
        *guard = Some(tid.clone());
        Ok(tid)
    }
}

impl ModelProvider for WarmCodexProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn model(&self) -> &str {
        self.model.as_deref().unwrap_or("codex-warm")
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
            let is_reused_thread = self.task_thread_id.lock().await.is_some();
            // 同一任务复用同一个 thread 时，第 2 轮起无需重复发送完整 system_prompt，减少输入 token 与延迟
            let prompt = if is_reused_thread && req.step > 1 {
                req.user_prompt.clone()
            } else {
                full_prompt.clone()
            };
            let tid = self.get_or_acquire_thread().await?;
            match self
                .pool
                .run_turn_inner(
                    &tid,
                    &prompt,
                    req.image_jpeg.as_deref(),
                    self.model.as_deref(),
                    self.reasoning_effort.as_deref(),
                    self.timeout,
                    &self.secrets,
                )
                .await
            {
                Ok((text, usage)) => Ok(ModelResponse { text, usage }),
                Err(TurnFailure::BrokenConnection(_)) => {
                    // 连接损坏时清空旧 thread，使用重建后的新 session 并携带完整 system_prompt 自动重试一次
                    {
                        let mut guard = self.task_thread_id.lock().await;
                        *guard = None;
                    }
                    let new_tid = self.get_or_acquire_thread().await?;
                    self.pool
                        .run_turn_with_usage(
                            &new_tid,
                            &full_prompt,
                            req.image_jpeg.as_deref(),
                            self.model.as_deref(),
                            self.reasoning_effort.as_deref(),
                            self.timeout,
                            &self.secrets,
                        )
                        .await
                        .map(|(text, usage)| ModelResponse { text, usage })
                }
                Err(TurnFailure::LogicError(e)) => {
                    let msg = e.to_string();
                    let is_effort_unsupported = msg.contains("unsupported_value")
                        && msg.contains("reasoning.effort")
                        && self.reasoning_effort.as_deref() != Some("low");
                    if is_effort_unsupported {
                        self.pool
                            .run_turn_with_usage(
                                &tid,
                                &prompt,
                                req.image_jpeg.as_deref(),
                                self.model.as_deref(),
                                Some("low"),
                                self.timeout,
                                &self.secrets,
                            )
                            .await
                            .map(|(text, usage)| ModelResponse { text, usage })
                    } else {
                        Err(e)
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_json_rpc_request_builders() {
        let args = build_app_server_args(Some("fast"));
        assert_eq!(
            args,
            vec![
                "app-server",
                "--disable",
                "apps",
                "--disable",
                "hooks",
                "--disable",
                "plugins",
                "-c",
                "mcp_servers={}",
                "-c",
                "notify=[]",
                "-c",
                "service_tier=\"fast\""
            ]
        );
        let injected = build_app_server_args(Some("fast\";id"));
        assert!(!injected.iter().any(|a| a.contains("service_tier")));

        let init = build_initialize_request(1);
        assert_eq!(init["method"], "initialize");
        assert_eq!(init["id"], 1);
        assert_eq!(init["params"]["clientInfo"]["name"], "harkdive");

        let ts = build_thread_start_request(2);
        assert_eq!(ts["method"], "thread/start");
        assert_eq!(ts["params"]["cwd"], "/tmp");
        assert_eq!(ts["params"]["ephemeral"], true);
        assert_eq!(ts["params"]["sandbox"], "read-only");
        assert_eq!(ts["params"]["approvalPolicy"], "never");

        let turn = build_turn_start_request(
            3,
            "thr-1",
            "点击发送",
            Some(Path::new("/tmp/obs.jpg")),
            Some("gpt-5"),
            Some("none"),
        );
        assert_eq!(turn["method"], "turn/start");
        assert_eq!(turn["params"]["threadId"], "thr-1");
        assert_eq!(turn["params"]["model"], "gpt-5");
        assert_eq!(turn["params"]["effort"], "none");
        let input = turn["params"]["input"].as_array().unwrap();
        assert_eq!(input.len(), 2);
        assert_eq!(input[0]["type"], "localImage");
        assert_eq!(input[0]["path"], "/tmp/obs.jpg");
        assert_eq!(input[1]["type"], "text");
        assert_eq!(input[1]["text"], "点击发送");
    }

    #[test]
    fn test_parse_app_server_line_variants() {
        let ok = r#"{"jsonrpc":"2.0","id":2,"result":{"thread":{"id":"t-123"}}}"#;
        assert_eq!(
            parse_app_server_line(ok),
            AppServerEvent::ResponseOk {
                id: 2,
                result: json!({"thread":{"id":"t-123"}})
            }
        );

        let err = r#"{"jsonrpc":"2.0","id":3,"error":{"code":-32000,"message":"boom"}}"#;
        assert_eq!(
            parse_app_server_line(err),
            AppServerEvent::ResponseErr {
                id: 3,
                message: "boom".to_string()
            }
        );

        let msg = r#"{"jsonrpc":"2.0","method":"item/completed","params":{"item":{"type":"agentMessage","text":"  hello  "}}}"#;
        assert_eq!(
            parse_app_server_line(msg),
            AppServerEvent::AgentMessage("hello".to_string())
        );

        let done_ok = r#"{"jsonrpc":"2.0","method":"turn/completed","params":{"turn":{"status":"completed"}}}"#;
        assert_eq!(
            parse_app_server_line(done_ok),
            AppServerEvent::TurnCompleted { failed_error: None }
        );

        let done_fail = r#"{"jsonrpc":"2.0","method":"turn/completed","params":{"turn":{"status":"failed","error":{"message":"bad auth"}}}}"#;
        assert_eq!(
            parse_app_server_line(done_fail),
            AppServerEvent::TurnCompleted {
                failed_error: Some("bad auth".to_string())
            }
        );

        let tok_line = r#"{"method":"thread/tokenUsage/updated","params":{"tokenUsage":{"last":{"totalTokens":14034,"inputTokens":14029,"cachedInputTokens":11520,"cacheWriteInputTokens":0,"outputTokens":5,"reasoningOutputTokens":0},"total":{"totalTokens":28000,"inputTokens":27990,"cachedInputTokens":23000,"outputTokens":10}}}}"#;
        assert_eq!(
            parse_app_server_line(tok_line),
            AppServerEvent::TokenUsageUpdated(TokenUsage {
                input_tokens: 14029,
                output_tokens: 5,
                cached_tokens: 11520,
                reasoning_tokens: 0,
                total_tokens: 14034,
            })
        );
        // 缺少 last 时回退到 total
        let total_only = json!({
            "tokenUsage": {
                "total": {
                    "inputTokens": 2000,
                    "outputTokens": 40,
                    "cachedInputTokens": 1000,
                    "reasoningOutputTokens": 10,
                    "totalTokens": 2050
                }
            }
        });
        assert_eq!(
            parse_codex_token_usage(&total_only),
            Some(TokenUsage {
                input_tokens: 2000,
                output_tokens: 40,
                cached_tokens: 1000,
                reasoning_tokens: 10,
                total_tokens: 2050,
            })
        );
        assert_eq!(parse_codex_token_usage(&json!({"tokenUsage": {"last": {}}})), None);

        assert_eq!(parse_app_server_line("not-json"), AppServerEvent::Ignore);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_pool_warmup_reuse_and_crash_self_heal() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("harkdive-mock-appserver-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("mock_codex.sh");

        // 模拟 codex app-server：
        // - initialize 返回 ok
        // - thread/start 返回递增 thread id
        // - 第 1、2 次 turn 正常返回回复
        // - 第 3 次 turn（含 "CRASH_NOW"）直接退出模拟子进程崩溃
        // - 重建后恢复正常返回
        let body = r#"#!/usr/bin/env bash
set -u
COUNT=0
while IFS= read -r line; do
  if [[ "$line" == *'"method":"initialize"'* ]]; then
    id="$(printf '%s' "$line" | sed -E 's/.*"id":([0-9]+).*/\1/')"
    printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
  elif [[ "$line" == *'"method":"thread/start"'* ]]; then
    COUNT=$((COUNT + 1))
    id="$(printf '%s' "$line" | sed -E 's/.*"id":([0-9]+).*/\1/')"
    printf '{"jsonrpc":"2.0","id":%s,"result":{"thread":{"id":"thr-%d-%d"}}}\n' "$id" "$$" "$COUNT"
  elif [[ "$line" == *'"method":"turn/start"'* ]]; then
    if [[ "$line" == *'CRASH_NOW'* ]]; then
      exit 1
    fi
    id="$(printf '%s' "$line" | sed -E 's/.*"id":([0-9]+).*/\1/')"
    printf '{"jsonrpc":"2.0","id":%s,"result":{"accepted":true}}\n' "$id"
    printf '{"jsonrpc":"2.0","method":"item/completed","params":{"item":{"type":"agentMessage","text":"reply-from-pid-%d"}}}\n' "$$"
    printf '{"jsonrpc":"2.0","method":"turn/completed","params":{"turn":{"status":"completed"}}}\n'
  fi
done
"#;
        fs::write(&script, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let pool = CodexAppServerPool::new(Some(script.clone()), Some("fast".to_string()));
        assert!(!pool.is_ready());
        pool.warm_up().await.expect("warm_up 应成功");
        assert!(pool.is_ready());

        // 首次 acquire_thread 复用预热 thread（序号为 1）
        let t1 = pool.acquire_thread().await.unwrap();
        assert!(t1.ends_with("-1"), "应复用预热 thread: {t1}");

        // 连续 2 轮复用同一子进程 PID
        let r1 = pool
            .run_turn(&t1, "step1", None, None, Some("none"), Duration::from_secs(5), &[])
            .await
            .unwrap();
        let r2 = pool
            .run_turn(&t1, "step2", None, None, Some("low"), Duration::from_secs(5), &[])
            .await
            .unwrap();
        assert_eq!(r1, r2, "两轮应由同一热进程处理");

        // 模拟子进程崩溃
        let crash_res = pool
            .run_turn(&t1, "CRASH_NOW", None, None, None, Duration::from_secs(5), &[])
            .await;
        assert!(crash_res.is_err());
        assert!(!pool.is_ready(), "崩溃后 ready 应置为 false");

        // 自动重建并恢复（新 PID）
        let t2 = pool.acquire_thread().await.unwrap();
        let r3 = pool
            .run_turn(&t2, "after-heal", None, None, None, Duration::from_secs(5), &[])
            .await
            .unwrap();
        assert!(r3.starts_with("reply-from-pid-"));
        assert_ne!(r3, r1, "自愈后应为新建子进程 PID");
        assert!(pool.is_ready());

        pool.shutdown().await;
        assert!(!pool.is_ready());
        let _ = fs::remove_dir_all(&dir);
    }
}
