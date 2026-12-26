//! 本机已登录 CLI 账号适配器：`codex exec --json` 流式早停、`claude -p` 与 `agy -p`。

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use crate::config::{redact_secrets, write_private_file, ProviderConfig};
use crate::provider::{BoxFuture, ModelProvider, ModelRequest};
use crate::types::HarkError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalCliKind {
    Codex,
    Claude,
    Agy,
}

pub struct LocalCliProvider {
    name: String,
    kind: LocalCliKind,
    cli_path: PathBuf,
    model: Option<String>,
    reasoning_effort: Option<String>,
    service_tier: Option<String>,
    timeout: Duration,
    secrets: Vec<String>,
}

impl LocalCliProvider {
    pub fn codex(
        name: &str,
        cfg: &ProviderConfig,
        model_override: Option<&str>,
        secrets: Vec<String>,
    ) -> Self {
        let cli_path = cfg
            .cli_path
            .as_deref()
            .map(PathBuf::from)
            .or_else(|| find_cli_in_path("codex"))
            .unwrap_or_else(|| PathBuf::from("codex"));
        Self {
            name: name.to_string(),
            kind: LocalCliKind::Codex,
            cli_path,
            model: model_override
                .or(cfg.model.as_deref())
                .map(|s| s.to_string()),
            reasoning_effort: cfg.reasoning_effort.clone(),
            service_tier: cfg.service_tier.clone(),
            timeout: Duration::from_secs(cfg.timeout_secs.max(5)),
            secrets,
        }
    }

    pub fn claude(
        name: &str,
        cfg: &ProviderConfig,
        model_override: Option<&str>,
        secrets: Vec<String>,
    ) -> Self {
        let cli_path = cfg
            .cli_path
            .as_deref()
            .map(PathBuf::from)
            .or_else(|| find_cli_in_path("claude"))
            .unwrap_or_else(|| PathBuf::from("claude"));
        Self {
            name: name.to_string(),
            kind: LocalCliKind::Claude,
            cli_path,
            model: model_override
                .or(cfg.model.as_deref())
                .map(|s| s.to_string()),
            reasoning_effort: cfg.reasoning_effort.clone(),
            service_tier: cfg.service_tier.clone(),
            timeout: Duration::from_secs(cfg.timeout_secs.max(5)),
            secrets,
        }
    }

    pub fn agy(
        name: &str,
        cfg: &ProviderConfig,
        model_override: Option<&str>,
        secrets: Vec<String>,
    ) -> Self {
        let cli_path = cfg
            .cli_path
            .as_deref()
            .map(PathBuf::from)
            .or_else(|| find_cli_in_path("agy"))
            .unwrap_or_else(|| PathBuf::from("agy"));
        Self {
            name: name.to_string(),
            kind: LocalCliKind::Agy,
            cli_path,
            model: model_override
                .or(cfg.model.as_deref())
                .map(|s| s.to_string()),
            reasoning_effort: cfg.reasoning_effort.clone(),
            service_tier: cfg.service_tier.clone(),
            timeout: Duration::from_secs(cfg.timeout_secs.max(5)),
            secrets,
        }
    }

    fn redact(&self, s: &str) -> String {
        redact_secrets(s, &self.secrets)
    }
}

/// 在 `PATH` 及常见用户目录下探测可执行文件（Windows 自动兼容 `.exe`/`.cmd`/`.bat`）。
pub fn find_cli_in_path(bin: &str) -> Option<PathBuf> {
    fn check_dir(dir: &Path, bin: &str) -> Option<PathBuf> {
        let exact = dir.join(bin);
        if exact.is_file() {
            return Some(exact);
        }
        #[cfg(target_os = "windows")]
        {
            for ext in ["exe", "cmd", "bat"] {
                let candidate = dir.join(format!("{bin}.{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if let Some(found) = check_dir(&dir, bin) {
                return Some(found);
            }
        }
    }
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        let local_bin = PathBuf::from(&home).join(".local").join("bin");
        if let Some(found) = check_dir(&local_bin, bin) {
            return Some(found);
        }
        #[cfg(target_os = "windows")]
        {
            let npm_bin = PathBuf::from(&home)
                .join("AppData")
                .join("Roaming")
                .join("npm");
            if let Some(found) = check_dir(&npm_bin, bin) {
                return Some(found);
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    for extra in ["/opt/homebrew/bin", "/usr/local/bin"] {
        if let Some(found) = check_dir(Path::new(extra), bin) {
            return Some(found);
        }
    }
    None
}

/// 校验 CLI 参数 token（仅允许 ASCII 字母、数字、`_`、`-`），防止拼接 `-c` 参数时注入。
pub fn sanitize_cli_token(val: &str) -> Option<&str> {
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        Some(trimmed)
    } else {
        None
    }
}

/// `codex exec --json` 单行流式事件分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexStreamEvent {
    AgentMessage(String),
    Error(String),
    Ignore,
}

/// 纯函数：解析 `codex exec --json` 单行事件，支持收到 `agent_message` 立即早停返回。
pub fn parse_codex_stream_line(line: &str) -> CodexStreamEvent {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return CodexStreamEvent::Ignore;
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return CodexStreamEvent::Ignore;
    };
    match val.get("type").and_then(|t| t.as_str()) {
        Some("item.completed") => {
            if let Some(item) = val.get("item") {
                if item.get("type").and_then(|t| t.as_str()) == Some("agent_message") {
                    if let Some(text) = item
                        .get("text")
                        .and_then(|t| t.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        return CodexStreamEvent::AgentMessage(text.to_string());
                    }
                }
            }
            CodexStreamEvent::Ignore
        }
        Some("error") => {
            if let Some(msg) = val
                .get("message")
                .and_then(|m| m.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                CodexStreamEvent::Error(msg.to_string())
            } else {
                CodexStreamEvent::Ignore
            }
        }
        Some("turn.failed") => {
            if let Some(msg) = val
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                CodexStreamEvent::Error(msg.to_string())
            } else {
                CodexStreamEvent::Ignore
            }
        }
        _ => CodexStreamEvent::Ignore,
    }
}

/// 纯函数：构造 `codex exec --json` 极速流式早停命令参数（保留 `$CODEX_HOME` 认证，prompt 通过 stdin `-` 传递）。
pub fn build_codex_args(
    image_path: Option<&Path>,
    model: Option<&str>,
    reasoning_effort: Option<&str>,
    service_tier: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "exec".to_string(),
        "-C".to_string(),
        "/tmp".to_string(),
        "--skip-git-repo-check".to_string(),
        "--sandbox".to_string(),
        "read-only".to_string(),
        "--ephemeral".to_string(),
        "--no-subagents".to_string(),
        "--ignore-rules".to_string(),
        "--json".to_string(),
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
    if let Some(eff) = reasoning_effort.and_then(sanitize_cli_token) {
        args.push("-c".to_string());
        args.push(format!("model_reasoning_effort=\"{eff}\""));
    }
    if let Some(tier) = service_tier.and_then(sanitize_cli_token) {
        args.push("-c".to_string());
        args.push(format!("service_tier=\"{tier}\""));
    }
    if let Some(m) = model.filter(|s| !s.trim().is_empty()) {
        args.push("-m".to_string());
        args.push(m.to_string());
    }
    if let Some(img) = image_path {
        args.push("-i".to_string());
        args.push(img.to_string_lossy().into_owned());
    }
    args.push("-".to_string());
    args
}

/// 纯函数：构造 `agy` 命令参数（全局选项必须位于 `-p` 之前）。
pub fn build_agy_args(
    image_dir: Option<&Path>,
    model: Option<&str>,
    reasoning_effort: Option<&str>,
    prompt: &str,
) -> Vec<String> {
    let mut args = vec![
        "--disable-slash-commands".to_string(),
        "--output-format".to_string(),
        "json".to_string(),
    ];
    if let Some(m) = model.filter(|s| !s.trim().is_empty()) {
        args.push("--model".to_string());
        args.push(m.to_string());
    }
    if let Some(eff) = reasoning_effort.and_then(sanitize_cli_token) {
        args.push("--effort".to_string());
        args.push(eff.to_string());
    }
    if let Some(dir) = image_dir {
        args.push("--add-dir".to_string());
        args.push(dir.to_string_lossy().into_owned());
    }
    args.push("-p".to_string());
    args.push(prompt.to_string());
    args
}

/// 纯函数：解析 `agy --output-format json` 输出（兼容纯文本回退）。
pub fn parse_agy_json_output(stdout: &str) -> Result<String, HarkError> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err(HarkError::Provider("agy CLI 未返回任何输出".to_string()));
    }

    let parsed = serde_json::from_str::<Value>(trimmed).ok().or_else(|| {
        trimmed
            .lines()
            .rev()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .find_map(|l| serde_json::from_str::<Value>(l).ok())
    });

    if let Some(val) = parsed {
        if val
            .get("status")
            .and_then(|s| s.as_str())
            .map(|s| s.eq_ignore_ascii_case("ERROR"))
            .unwrap_or(false)
        {
            let err_msg = val
                .get("error")
                .and_then(|e| e.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("未知错误");
            return Err(HarkError::Provider(format!("agy CLI 返回错误: {err_msg}")));
        }
        if let Some(resp) = val
            .get("response")
            .and_then(|r| r.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Ok(resp.to_string());
        }
        return Err(HarkError::Provider("agy CLI JSON 响应缺少非空 response 字段".to_string()));
    }

    Ok(trimmed.to_string())
}

/// 纯函数：构造 `claude -p` 单轮 `stream-json` 内联图片模式命令参数（零工具初始化、零额外 Read 往返）。
pub fn build_claude_args(model: Option<&str>, reasoning_effort: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "-p".to_string(),
        "--verbose".to_string(),
        "--no-session-persistence".to_string(),
        "--disable-slash-commands".to_string(),
        "--tools".to_string(),
        String::new(),
        "--input-format".to_string(),
        "stream-json".to_string(),
        "--output-format".to_string(),
        "stream-json".to_string(),
    ];
    if let Some(m) = model.filter(|s| !s.trim().is_empty()) {
        args.push("--model".to_string());
        args.push(m.to_string());
    }
    if let Some(eff) = reasoning_effort.and_then(sanitize_cli_token) {
        args.push("--effort".to_string());
        args.push(eff.to_string());
    }
    args
}

/// 纯函数：构造 `claude --input-format stream-json` 单行 NDJSON 输入（末尾含 `\n`）。
pub fn build_claude_stream_input(prompt: &str, image_jpeg: Option<&[u8]>) -> String {
    let mut content = Vec::new();
    if let Some(img) = image_jpeg {
        content.push(json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": "image/jpeg",
                "data": BASE64.encode(img)
            }
        }));
    }
    content.push(json!({
        "type": "text",
        "text": prompt
    }));
    let payload = json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": content
        }
    });
    format!("{payload}\n")
}

/// 纯函数：解析 macOS `scutil --proxy` 输出，生成可供 Go/Node/Python 子进程继承的代理环境变量列表。
/// 若系统未启用代理则返回空列表；启用代理时同步注入 `NO_PROXY=localhost,127.0.0.1,::1` 保障本地服务直连。
pub fn parse_macos_scutil_proxy(stdout: &str) -> Vec<(String, String)> {
    let mut http_enable = false;
    let mut http_host = String::new();
    let mut http_port = String::new();
    let mut https_enable = false;
    let mut https_host = String::new();
    let mut https_port = String::new();
    let mut socks_enable = false;
    let mut socks_host = String::new();
    let mut socks_port = String::new();

    for line in stdout.lines() {
        let Some((raw_k, raw_v)) = line.split_once(':') else {
            continue;
        };
        let k = raw_k.trim();
        let v = raw_v.trim();
        match k {
            "HTTPEnable" => http_enable = v == "1",
            "HTTPProxy" => http_host = v.to_string(),
            "HTTPPort" => http_port = v.to_string(),
            "HTTPSEnable" => https_enable = v == "1",
            "HTTPSProxy" => https_host = v.to_string(),
            "HTTPSPort" => https_port = v.to_string(),
            "SOCKSEnable" => socks_enable = v == "1",
            "SOCKSProxy" => socks_host = v.to_string(),
            "SOCKSPort" => socks_port = v.to_string(),
            _ => {}
        }
    }

    let mut envs = Vec::new();
    if https_enable && !https_host.is_empty() && !https_port.is_empty() {
        let url = format!("http://{https_host}:{https_port}");
        envs.push(("HTTPS_PROXY".to_string(), url.clone()));
        envs.push(("https_proxy".to_string(), url));
    }
    if http_enable && !http_host.is_empty() && !http_port.is_empty() {
        let url = format!("http://{http_host}:{http_port}");
        envs.push(("HTTP_PROXY".to_string(), url.clone()));
        envs.push(("http_proxy".to_string(), url));
    }
    if socks_enable && !socks_host.is_empty() && !socks_port.is_empty() {
        let url = format!("socks5://{socks_host}:{socks_port}");
        envs.push(("ALL_PROXY".to_string(), url.clone()));
        envs.push(("all_proxy".to_string(), url));
    }
    if !envs.is_empty() {
        let bypass = "localhost,127.0.0.1,::1".to_string();
        envs.push(("NO_PROXY".to_string(), bypass.clone()));
        envs.push(("no_proxy".to_string(), bypass));
    }
    envs
}

/// 若当前环境（如 `launchd` 守护服务）未显式设置代理环境变量，自动读取 macOS 系统代理并注入到子进程。
pub fn apply_system_proxy_envs(cmd: &mut Command) {
    #[cfg(not(target_os = "macos"))]
    let _ = cmd;
    let has_explicit = [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .iter()
    .any(|k| std::env::var(k).map(|v| !v.trim().is_empty()).unwrap_or(false));
    #[cfg(target_os = "macos")]
    {
        if has_explicit {
            return;
        }
        if let Ok(out) = std::process::Command::new("/usr/sbin/scutil")
            .arg("--proxy")
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                for (k, v) in parse_macos_scutil_proxy(&text) {
                    cmd.env(k, v);
                }
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = has_explicit;
}

/// 纯函数：解析 `codex` 输出（优先 `-o` 文件内容，回退 stdout）。
pub fn parse_codex_output(out_file_text: Option<&str>, stdout: &str) -> Result<String, HarkError> {
    if let Some(text) = out_file_text.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(text.to_string());
    }
    let trimmed = stdout.trim();
    if !trimmed.is_empty() {
        return Ok(trimmed.to_string());
    }
    Err(HarkError::Provider("codex CLI 未返回任何输出".to_string()))
}

/// 纯函数：解析 `claude -p --output-format text` 输出。
pub fn parse_claude_output(stdout: &str) -> Result<String, HarkError> {
    let trimmed = stdout.trim();
    if !trimmed.is_empty() {
        Ok(trimmed.to_string())
    } else {
        Err(HarkError::Provider("claude CLI 未返回任何输出".to_string()))
    }
}

/// 纯函数：解析 `claude --output-format stream-json` 输出。
/// 按行倒序优先提取 `result` 事件；若无则回退提取最后一个 `assistant` 事件文本；
/// 若整体非 NDJSON 则回退兼容纯文本 `parse_claude_output`。
pub fn parse_claude_stream_output(stdout: &str) -> Result<String, HarkError> {
    let mut saw_json_line = false;
    let mut last_assistant_text: Option<String> = None;

    for line in stdout.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        saw_json_line = true;

        match val.get("type").and_then(|t| t.as_str()) {
            Some("result") => {
                let is_error = val.get("is_error").and_then(|v| v.as_bool());
                let res_text = val
                    .get("result")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if is_error == Some(true) {
                    let msg = if res_text.is_empty() {
                        "未知错误"
                    } else {
                        res_text
                    };
                    return Err(HarkError::Provider(format!("claude CLI 返回错误: {msg}")));
                }
                if !res_text.is_empty() {
                    return Ok(res_text.to_string());
                }
            }
            Some("assistant") if last_assistant_text.is_none() => {
                if let Some(parts) = val
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(|c| c.as_array())
                {
                    let joined: Vec<&str> = parts
                        .iter()
                        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
                        .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                        .collect();
                    let text = joined.join("\n");
                    let trimmed_text = text.trim();
                    if !trimmed_text.is_empty() {
                        last_assistant_text = Some(trimmed_text.to_string());
                    }
                }
            }
            _ => {}
        }
    }

    if let Some(text) = last_assistant_text {
        return Ok(text);
    }
    if saw_json_line {
        return Err(HarkError::Provider(
            "claude CLI stream-json 未包含有效 result 或 assistant 文本".to_string(),
        ));
    }
    parse_claude_output(stdout)
}

/// 构造本次调用的独占临时目录，并在 Drop 时自动清理。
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

impl ModelProvider for LocalCliProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn model(&self) -> &str {
        self.model.as_deref().unwrap_or(match self.kind {
            LocalCliKind::Codex => "codex-default",
            LocalCliKind::Claude => "claude-default",
            LocalCliKind::Agy => "agy-default",
        })
    }

    fn complete<'a>(&'a self, req: &'a ModelRequest) -> BoxFuture<'a, Result<String, HarkError>> {
        Box::pin(async move {
            match self.kind {
                LocalCliKind::Codex => {
                    let tmp = TempDirGuard::new("harkdive-cli")?;
                    let img_path = if let Some(ref jpeg) = req.image_jpeg {
                        let p = tmp.path().join("observation.jpg");
                        write_private_file(&p, jpeg)?;
                        Some(p)
                    } else {
                        None
                    };
                    let prompt = format!("{}\n\n---\n\n{}", req.system_prompt, req.user_prompt);
                    let args = build_codex_args(
                        img_path.as_deref(),
                        self.model.as_deref(),
                        self.reasoning_effort.as_deref(),
                        self.service_tier.as_deref(),
                    );

                    let mut cmd = Command::new(&self.cli_path);
                    cmd.args(&args)
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped());
                    apply_system_proxy_envs(&mut cmd);
                    let mut child = cmd.spawn().map_err(|e| {
                            HarkError::Provider(format!(
                                "启动本机 CLI {} 失败: {e}",
                                self.cli_path.display()
                            ))
                        })?;

                    if let Some(mut stdin) = child.stdin.take() {
                        stdin
                            .write_all(prompt.as_bytes())
                            .await
                            .map_err(|e| HarkError::Provider(format!("写入 CLI stdin 失败: {e}")))?;
                        drop(stdin);
                    }

                    let stdout = child
                        .stdout
                        .take()
                        .ok_or_else(|| HarkError::Provider("无法获取 codex stdout 管道".to_string()))?;
                    let mut lines = BufReader::new(stdout).lines();

                    enum StreamOutcome {
                        Message(String),
                        Error(String),
                        Eof,
                        IoErr(String),
                    }

                    let stream_res = tokio::time::timeout(self.timeout, async {
                        loop {
                            match lines.next_line().await {
                                Ok(Some(line)) => match parse_codex_stream_line(&line) {
                                    CodexStreamEvent::AgentMessage(msg) => {
                                        return StreamOutcome::Message(msg);
                                    }
                                    CodexStreamEvent::Error(err) => {
                                        return StreamOutcome::Error(err);
                                    }
                                    CodexStreamEvent::Ignore => {}
                                },
                                Ok(None) => return StreamOutcome::Eof,
                                Err(e) => return StreamOutcome::IoErr(e.to_string()),
                            }
                        }
                    })
                    .await;

                    match stream_res {
                        Ok(StreamOutcome::Message(msg)) => {
                            let _ = child.start_kill();
                            tokio::spawn(async move {
                                let _ = child.wait().await;
                            });
                            drop(tmp);
                            Ok(msg)
                        }
                        Ok(StreamOutcome::Error(err)) => {
                            let _ = child.start_kill();
                            tokio::spawn(async move {
                                let _ = child.wait().await;
                            });
                            drop(tmp);
                            let snip: String = self.redact(&err).chars().take(300).collect();
                            Err(HarkError::Provider(format!("本机 CLI {} 返回错误: {snip}", self.name)))
                        }
                        Err(_) => {
                            let _ = child.start_kill();
                            tokio::spawn(async move {
                                let _ = child.wait().await;
                            });
                            drop(tmp);
                            Err(HarkError::Provider(format!(
                                "本机 CLI {} 执行超时（>{}s）",
                                self.name,
                                self.timeout.as_secs()
                            )))
                        }
                        Ok(StreamOutcome::IoErr(io_err)) => {
                            let _ = child.start_kill();
                            tokio::spawn(async move {
                                let _ = child.wait().await;
                            });
                            drop(tmp);
                            Err(HarkError::Provider(format!(
                                "读取本机 CLI {} 输出流失败: {}",
                                self.name,
                                self.redact(&io_err)
                            )))
                        }
                        Ok(StreamOutcome::Eof) => {
                            let output = child.wait_with_output().await.map_err(|e| {
                                HarkError::Provider(format!("等待本机 CLI 结束失败: {e}"))
                            })?;
                            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
                            drop(tmp);
                            let err_snip: String = self.redact(&stderr).chars().take(300).collect();
                            if !output.status.success() {
                                Err(HarkError::Provider(format!(
                                    "本机 CLI {} 退出码 {:?}: {err_snip}",
                                    self.name,
                                    output.status.code()
                                )))
                            } else if !err_snip.trim().is_empty() {
                                Err(HarkError::Provider(format!(
                                    "codex CLI 流结束未收到回复: {err_snip}"
                                )))
                            } else {
                                Err(HarkError::Provider("codex CLI 未返回任何输出".to_string()))
                            }
                        }
                    }
                }
                LocalCliKind::Claude => {
                    let prompt = format!("{}\n\n---\n\n{}", req.system_prompt, req.user_prompt);
                    let args =
                        build_claude_args(self.model.as_deref(), self.reasoning_effort.as_deref());
                    let ndjson = build_claude_stream_input(&prompt, req.image_jpeg.as_deref());

                    let mut cmd = Command::new(&self.cli_path);
                    cmd.args(&args)
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped());
                    apply_system_proxy_envs(&mut cmd);
                    let mut child = cmd.spawn().map_err(|e| {
                            HarkError::Provider(format!(
                                "启动本机 CLI {} 失败: {e}",
                                self.cli_path.display()
                            ))
                        })?;

                    if let Some(mut stdin) = child.stdin.take() {
                        stdin
                            .write_all(ndjson.as_bytes())
                            .await
                            .map_err(|e| HarkError::Provider(format!("写入 CLI stdin 失败: {e}")))?;
                        drop(stdin);
                    }

                    let output = tokio::time::timeout(self.timeout, child.wait_with_output())
                        .await
                        .map_err(|_| {
                            HarkError::Provider(format!(
                                "本机 CLI {} 执行超时（>{}s）",
                                self.name,
                                self.timeout.as_secs()
                            ))
                        })?
                        .map_err(|e| HarkError::Provider(format!("等待本机 CLI 结束失败: {e}")))?;

                    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
                    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

                    if !output.status.success() {
                        let raw_err = if !stderr.trim().is_empty() {
                            stderr
                        } else {
                            match parse_claude_stream_output(&stdout) {
                                Err(e) => e.to_string(),
                                Ok(s) => s,
                            }
                        };
                        let err_snip: String = self.redact(&raw_err).chars().take(300).collect();
                        return Err(HarkError::Provider(format!(
                            "本机 CLI {} 退出码 {:?}: {err_snip}",
                            self.name,
                            output.status.code()
                        )));
                    }

                    parse_claude_stream_output(&stdout)
                }
                LocalCliKind::Agy => {
                    let (tmp_guard, img_dir, prompt) = if let Some(ref jpeg) = req.image_jpeg {
                        let tmp = TempDirGuard::new("harkdive-agy")?;
                        let img_path = tmp.path().join("observation.jpg");
                        write_private_file(&img_path, jpeg)?;
                        let p = format!(
                            "@{} {}\n\n---\n\n{}",
                            img_path.display(),
                            req.system_prompt,
                            req.user_prompt
                        );
                        (Some(tmp), Some(true), p)
                    } else {
                        let p = format!("{}\n\n---\n\n{}", req.system_prompt, req.user_prompt);
                        (None, None, p)
                    };

                    let dir_ref = match (img_dir, tmp_guard.as_ref()) {
                        (Some(true), Some(t)) => Some(t.path()),
                        _ => None,
                    };
                    let args = build_agy_args(
                        dir_ref,
                        self.model.as_deref(),
                        self.reasoning_effort.as_deref(),
                        &prompt,
                    );

                    let mut cmd = Command::new(&self.cli_path);
                    cmd.args(&args)
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped());
                    apply_system_proxy_envs(&mut cmd);
                    let child = cmd.spawn()
                        .map_err(|e| {
                            HarkError::Provider(format!(
                                "启动本机 CLI {} 失败: {e}",
                                self.cli_path.display()
                            ))
                        })?;

                    let output = tokio::time::timeout(self.timeout, child.wait_with_output())
                        .await
                        .map_err(|_| {
                            HarkError::Provider(format!(
                                "本机 CLI {} 执行超时（>{}s）",
                                self.name,
                                self.timeout.as_secs()
                            ))
                        })?
                        .map_err(|e| HarkError::Provider(format!("等待本机 CLI 结束失败: {e}")))?;

                    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
                    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

                    if !output.status.success() {
                        let raw_err = if !stderr.trim().is_empty() {
                            stderr
                        } else {
                            match parse_agy_json_output(&stdout) {
                                Err(e) => e.to_string(),
                                Ok(s) => s,
                            }
                        };
                        let err_snip: String = self.redact(&raw_err).chars().take(300).collect();
                        drop(tmp_guard);
                        return Err(HarkError::Provider(format!(
                            "本机 CLI {} 退出码 {:?}: {err_snip}",
                            self.name,
                            output.status.code()
                        )));
                    }

                    let res = parse_agy_json_output(&stdout);
                    drop(tmp_guard);
                    res
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sanitize_cli_token() {
        assert_eq!(sanitize_cli_token(" low "), Some("low"));
        assert_eq!(sanitize_cli_token("ultra_fast-1"), Some("ultra_fast-1"));
        assert_eq!(sanitize_cli_token(""), None);
        assert_eq!(sanitize_cli_token("   "), None);
        assert_eq!(sanitize_cli_token("low\"; rm -rf /"), None);
        assert_eq!(sanitize_cli_token("a b"), None);
        assert_eq!(sanitize_cli_token("fast\n"), Some("fast"));
        assert_eq!(sanitize_cli_token("a\nb"), None);
    }

    #[test]
    fn test_build_codex_args() {
        let img = Path::new("/tmp/som.jpg");
        let args = build_codex_args(Some(img), Some("gpt-5"), Some("none"), Some("fast"));
        assert_eq!(
            args,
            vec![
                "exec",
                "-C",
                "/tmp",
                "--skip-git-repo-check",
                "--sandbox",
                "read-only",
                "--ephemeral",
                "--no-subagents",
                "--ignore-rules",
                "--json",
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
                "model_reasoning_effort=\"none\"",
                "-c",
                "service_tier=\"fast\"",
                "-m",
                "gpt-5",
                "-i",
                "/tmp/som.jpg",
                "-"
            ]
        );

        // 非法注入 token 必须被过滤
        let injected = build_codex_args(None, None, Some("low\" -c bad=1"), Some("fast;id"));
        assert!(!injected.iter().any(|a| a.contains("model_reasoning_effort")));
        assert!(!injected.iter().any(|a| a.contains("service_tier")));
        assert!(!injected.iter().any(|a| a == "-o"));
    }

    #[test]
    fn test_parse_codex_stream_line() {
        let msg_line = r#"{"type":"item.completed","item":{"id":"1","type":"agent_message","text":" {\"thought\":\"ok\",\"actions\":[]} "}}"#;
        assert_eq!(
            parse_codex_stream_line(msg_line),
            CodexStreamEvent::AgentMessage("{\"thought\":\"ok\",\"actions\":[]}".to_string())
        );

        let err_line = r#"{"type":"error","message":"rate limit reached"}"#;
        assert_eq!(
            parse_codex_stream_line(err_line),
            CodexStreamEvent::Error("rate limit reached".to_string())
        );

        let turn_failed = r#"{"type":"turn.failed","error":{"message":"auth expired"}}"#;
        assert_eq!(
            parse_codex_stream_line(turn_failed),
            CodexStreamEvent::Error("auth expired".to_string())
        );

        let other_item = r#"{"type":"item.completed","item":{"type":"reasoning","text":"thinking"}}"#;
        assert_eq!(parse_codex_stream_line(other_item), CodexStreamEvent::Ignore);
        assert_eq!(parse_codex_stream_line("not json line"), CodexStreamEvent::Ignore);
        assert_eq!(parse_codex_stream_line("   "), CodexStreamEvent::Ignore);
    }

    #[test]
    fn test_build_agy_args() {
        let dir = Path::new("/tmp/hd-agy");
        let with_all = build_agy_args(Some(dir), Some("gemini-helium-low"), Some("low"), "hello");
        assert_eq!(
            with_all,
            vec![
                "--disable-slash-commands",
                "--output-format",
                "json",
                "--model",
                "gemini-helium-low",
                "--effort",
                "low",
                "--add-dir",
                "/tmp/hd-agy",
                "-p",
                "hello"
            ]
        );

        let minimal = build_agy_args(None, Some("gemini-helium-low"), Some("bad;arg"), "only text");
        assert_eq!(
            minimal,
            vec![
                "--disable-slash-commands",
                "--output-format",
                "json",
                "--model",
                "gemini-helium-low",
                "-p",
                "only text"
            ]
        );
    }

    #[test]
    fn test_parse_agy_json_output() {
        let ok = r#"{"status":"SUCCESS","response":" {\"actions\":[]} "}"#;
        assert_eq!(parse_agy_json_output(ok).unwrap(), "{\"actions\":[]}");

        let err = r#"{"status":"ERROR","error":"quota exceeded"}"#;
        assert!(parse_agy_json_output(err).unwrap_err().to_string().contains("quota exceeded"));

        let empty_resp = r#"{"status":"SUCCESS","response":"   "}"#;
        assert!(parse_agy_json_output(empty_resp).is_err());

        assert_eq!(parse_agy_json_output("  plain fallback \n").unwrap(), "plain fallback");
        assert!(parse_agy_json_output("   ").is_err());
    }

    #[test]
    fn test_build_claude_args() {
        let args = build_claude_args(Some("sonnet"), Some("low"));
        assert_eq!(
            args,
            vec![
                "-p",
                "--verbose",
                "--no-session-persistence",
                "--disable-slash-commands",
                "--tools",
                "",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--model",
                "sonnet",
                "--effort",
                "low"
            ]
        );

        let injected = build_claude_args(None, Some("high;--bad"));
        assert!(!injected.contains(&"--effort".to_string()));
    }

    #[test]
    fn test_build_claude_stream_input() {
        let with_img = build_claude_stream_input("请点击发送", Some(&[0xFF, 0xD8, 0xFF]));
        assert!(with_img.ends_with('\n'));
        assert_eq!(with_img.trim_end().lines().count(), 1, "必须是单行 NDJSON");
        let parsed: Value = serde_json::from_str(with_img.trim()).unwrap();
        assert_eq!(parsed["type"], "user");
        assert_eq!(parsed["message"]["role"], "user");
        let content = parsed["message"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[0]["source"]["type"], "base64");
        assert_eq!(content[0]["source"]["media_type"], "image/jpeg");
        assert_eq!(content[0]["source"]["data"], BASE64.encode([0xFF, 0xD8, 0xFF]));
        assert_eq!(content[1]["type"], "text");
        assert_eq!(content[1]["text"], "请点击发送");

        let no_img = build_claude_stream_input("仅文本", None);
        let parsed_no_img: Value = serde_json::from_str(no_img.trim()).unwrap();
        let c2 = parsed_no_img["message"]["content"].as_array().unwrap();
        assert_eq!(c2.len(), 1);
        assert_eq!(c2[0]["type"], "text");
        assert_eq!(c2[0]["text"], "仅文本");
    }

    #[test]
    fn test_parse_claude_stream_output_variants() {
        // 1. 正常 result
        let stream_ok = concat!(
            r#"{"type":"system","subtype":"init"}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"旧内容"}]}}"#,
            "\n",
            r#"{"type":"result","is_error":false,"result":"{\"thought\":\"ok\",\"actions\":[{\"type\":\"done\",\"answer\":\"done\"}]}"}"#,
            "\n"
        );
        let out = parse_claude_stream_output(stream_ok).unwrap();
        assert!(out.contains("\"answer\":\"done\""));

        // 2. is_error: true
        let stream_err = r#"{"type":"result","is_error":true,"result":"rate limited"}"#;
        let err = parse_claude_stream_output(stream_err).unwrap_err().to_string();
        assert!(err.contains("rate limited"));

        // 3. 回退最后一个 assistant 文本
        let stream_assistant = concat!(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"第一段"}]}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"第二段A"},{"type":"thinking","thinking":"忽略"},{"type":"text","text":"第二段B"}]}}"#,
            "\n"
        );
        assert_eq!(
            parse_claude_stream_output(stream_assistant).unwrap(),
            "第二段A\n第二段B"
        );

        // 4. 非 NDJSON 纯文本回退
        assert_eq!(
            parse_claude_stream_output("  plain text reply \n").unwrap(),
            "plain text reply"
        );

        // 5. 空输出报错
        assert!(parse_claude_stream_output("   \n  ").is_err());
    }

    #[test]
    fn test_parse_codex_and_claude_outputs() {
        assert_eq!(
            parse_codex_output(Some("  {\"actions\":[]} "), "noisy stdout").unwrap(),
            "{\"actions\":[]}"
        );
        assert_eq!(
            parse_codex_output(Some("   "), " fallback stdout ").unwrap(),
            "fallback stdout"
        );
        assert!(parse_codex_output(None, "   ").is_err());

        assert_eq!(parse_claude_output("  hello\n").unwrap(), "hello");
        assert!(parse_claude_output("   ").is_err());
    }

    #[test]
    fn test_parse_macos_scutil_proxy() {
        let enabled = r#"<dictionary> {
  HTTPEnable : 1
  HTTPPort : 7890
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 7890
  HTTPSProxy : 127.0.0.1
  SOCKSEnable : 1
  SOCKSPort : 7890
  SOCKSProxy : 127.0.0.1
}"#;
        let envs = parse_macos_scutil_proxy(enabled);
        assert!(envs.contains(&("HTTPS_PROXY".to_string(), "http://127.0.0.1:7890".to_string())));
        assert!(envs.contains(&("HTTP_PROXY".to_string(), "http://127.0.0.1:7890".to_string())));
        assert!(envs.contains(&("ALL_PROXY".to_string(), "socks5://127.0.0.1:7890".to_string())));
        assert!(envs.contains(&("NO_PROXY".to_string(), "localhost,127.0.0.1,::1".to_string())));

        let disabled = "<dictionary> {\n  HTTPEnable : 0\n  HTTPSEnable : 0\n  SOCKSEnable : 0\n}";
        assert!(parse_macos_scutil_proxy(disabled).is_empty());
    }
}
