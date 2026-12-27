//! 纯 Rust 原生 MCP stdio Server（`harkdive mcp`）。
//!
//! 逐行读取 stdin NDJSON（JSON-RPC 2.0），逐行写入 stdout NDJSON；
//! 所有诊断日志仅输出到 stderr，绝不污染 stdout 协议通道。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::daemon::{try_send_request, DaemonClientError, DaemonResponse};
use crate::provider::BoxFuture;

pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// 执行底层 CLI 命令的抽象接口（生产直连本地 daemon，测试可注入 Mock）。
pub trait McpCommandRunner: Send + Sync {
    fn run<'a>(&'a self, args: Vec<String>) -> BoxFuture<'a, Result<DaemonResponse, String>>;
}

/// 生产实现：优先直连常驻已授权的 `HarkDive.app` daemon。
pub struct DaemonMcpRunner {
    socket_path: PathBuf,
}

impl DaemonMcpRunner {
    pub fn new(socket_path: PathBuf) -> Self {
        Self { socket_path }
    }
}

impl McpCommandRunner for DaemonMcpRunner {
    fn run<'a>(&'a self, args: Vec<String>) -> BoxFuture<'a, Result<DaemonResponse, String>> {
        Box::pin(async move {
            match try_send_request(&self.socket_path, args).await {
                Ok(resp) => Ok(resp),
                Err(DaemonClientError::Unavailable(_)) => Err(format!(
                    "本地常驻热服务未运行（{}），请先运行 `harkdive daemon start` 启动常驻热服务",
                    self.socket_path.display()
                )),
                Err(DaemonClientError::Protocol(msg)) => {
                    Err(format!("与本地 daemon 通信失败: {msg}"))
                }
            }
        })
    }
}

/// 返回 MCP 暴露的 8 个标准桌面工具定义及 JSON Schema。
pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "desktop_doctor",
            "description": "检查 HarkDive 系统权限（Accessibility / Screen Recording）、锁屏状态、常驻热服务、前台应用与可用模型。",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "desktop_windows",
            "description": "只读列出当前桌面去重活跃应用列表与可见窗口标题/坐标（毫秒级返回，不占用桌面执行锁）。",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "desktop_models",
            "description": "动态列出本机所有可用多模态模型分组（Antigravity / Codex / 自定义 API）、就绪状态及支持的思考等级（毫秒级返回，不占桌面锁）。",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "desktop_status",
            "description": "查询 HarkDive 本地常驻服务运行状态、当前活动任务进度与后台双热池就绪状态。",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "desktop_cancel",
            "description": "紧急中止当前正在执行的 HarkDive 桌面自动化任务。",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "desktop_snapshot",
            "description": "提取当前目标窗口或全屏的 AX 编号控件树（@e1..）；设置 include_image=true 时额外返回带 SoM 标注框的 JPEG 图片。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app": { "type": "string", "description": "目标应用名称或窗口标题子串" },
                    "screen": { "type": "boolean", "description": "是否捕获全屏而非单窗口" },
                    "include_image": { "type": "boolean", "description": "是否附带带 SoM 标注框的 JPEG base64 图片" },
                    "max_depth": { "type": "integer", "minimum": 1, "description": "AX 树最大遍历深度" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "desktop_exec",
            "description": "零模型确定性执行一批原子桌面动作（open_app / open_url / focus_window / assert_window / read_clipboard / write_clipboard_image / write_clipboard_files / find_recent_files / remember / click / move / drag / type_text / press_key / repeat_keys / scroll / wait）。",
            "inputSchema": {
                "type": "object",
                "required": ["actions"],
                "properties": {
                    "actions": {
                        "type": "array",
                        "description": "原子动作数组",
                        "items": { "type": "object" }
                    },
                    "app": { "type": "string", "description": "目标应用名称或窗口标题子串" },
                    "assert_window": { "type": "string", "description": "每个物理交互动作前断言窗口标题包含该子串" },
                    "human": { "type": "boolean", "description": "是否启用拟人化贝塞尔轨迹与随机延迟" },
                    "idle": { "type": "number", "description": "要求的最小键鼠空闲秒数" },
                    "dry_run": { "type": "boolean", "description": "干跑模式：只解析与校验，不发送真实键鼠事件" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "desktop_run",
            "description": "运行自主多步视觉闭环任务并返回结构化 JSON 执行结果与最终 answer。",
            "inputSchema": {
                "type": "object",
                "required": ["task"],
                "properties": {
                    "task": { "type": "string", "description": "要完成的桌面任务指令" },
                    "app": { "type": "string", "description": "目标应用名称或窗口标题子串" },
                    "assert_window": { "type": "string", "description": "运行期间断言窗口标题包含该子串" },
                    "provider": { "type": "string", "description": "指定主模型 Provider 名称" },
                    "model": { "type": "string", "description": "覆盖具体模型 ID（如 gemini-helium、gemini-4-carbon、gpt-6.3-astra）" },
                    "effort": { "type": "string", "enum": ["low", "medium", "high", "xhigh"], "description": "思考等级覆盖（low / medium / high / xhigh）" },
                    "fast_provider": { "type": "string", "description": "指定 Fast-First 快速模型 Provider 名称" },
                    "max_steps": { "type": "integer", "minimum": 1, "description": "最大执行步数" },
                    "human": { "type": "boolean", "description": "是否启用拟人化轨迹" },
                    "idle": { "type": "number", "description": "要求的最小键鼠空闲秒数" },
                    "dry_run": { "type": "boolean", "description": "干跑模式：只规划不执行真实键鼠事件" }
                },
                "additionalProperties": false
            }
        }
    ])
}

/// 纯函数：将 MCP `tools/call` 工具名与参数映射为 `harkdive` CLI 参数数组。
pub fn build_cli_args_for_tool(
    name: &str,
    arguments: &Value,
    som_out_path: Option<&Path>,
) -> Result<Vec<String>, String> {
    let obj = arguments
        .as_object()
        .ok_or_else(|| "arguments 必须是 JSON 对象".to_string())?;

    match name {
        "desktop_doctor" => Ok(vec!["doctor".to_string(), "--json".to_string()]),
        "desktop_windows" => Ok(vec!["windows".to_string(), "--json".to_string()]),
        "desktop_models" => Ok(vec!["models".to_string(), "--json".to_string()]),
        "desktop_status" => Ok(vec![
            "daemon".to_string(),
            "status".to_string(),
            "--json".to_string(),
        ]),
        "desktop_cancel" => Ok(vec!["daemon".to_string(), "cancel".to_string()]),
        "desktop_snapshot" => {
            let mut args = vec!["snapshot".to_string(), "--json".to_string()];
            if let Some(app) = obj
                .get("app")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                args.push("--app".to_string());
                args.push(app.to_string());
            }
            if obj.get("screen").and_then(|v| v.as_bool()).unwrap_or(false) {
                args.push("--screen".to_string());
            }
            if let Some(depth) = obj.get("max_depth").and_then(|v| v.as_u64()) {
                args.push("--max-depth".to_string());
                args.push(depth.to_string());
            }
            if let Some(som_path) = som_out_path {
                args.push("--som".to_string());
                args.push(som_path.to_string_lossy().into_owned());
            }
            Ok(args)
        }
        "desktop_exec" => {
            let actions = obj
                .get("actions")
                .and_then(|v| v.as_array())
                .ok_or_else(|| "desktop_exec 缺少必填数组参数: actions".to_string())?;
            if actions.is_empty() {
                return Err("desktop_exec 的 actions 数组不能为空".to_string());
            }
            let actions_json = serde_json::to_string(actions)
                .map_err(|e| format!("序列化 actions 失败: {e}"))?;

            let mut args = vec!["exec".to_string(), "--json".to_string()];
            if let Some(app) = obj
                .get("app")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                args.push("--app".to_string());
                args.push(app.to_string());
            }
            if let Some(sub) = obj
                .get("assert_window")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                args.push("--assert-window".to_string());
                args.push(sub.to_string());
            }
            if let Some(human) = obj.get("human").and_then(|v| v.as_bool()) {
                args.push(if human { "--human" } else { "--instant" }.to_string());
            }
            if let Some(idle) = obj.get("idle").and_then(|v| v.as_f64()) {
                args.push("--idle".to_string());
                args.push(idle.to_string());
            }
            if obj.get("dry_run").and_then(|v| v.as_bool()).unwrap_or(false) {
                args.push("--dry-run".to_string());
            }
            args.push(actions_json);
            Ok(args)
        }
        "desktop_run" => {
            let task = obj
                .get("task")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "desktop_run 缺少必填非空字符串参数: task".to_string())?;

            let mut args = vec![
                "run".to_string(),
                "--json".to_string(),
                "--task".to_string(),
                task.to_string(),
            ];
            if let Some(app) = obj
                .get("app")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                args.push("--app".to_string());
                args.push(app.to_string());
            }
            if let Some(sub) = obj
                .get("assert_window")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                args.push("--assert-window".to_string());
                args.push(sub.to_string());
            }
            if let Some(prov) = obj
                .get("provider")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                args.push("--provider".to_string());
                args.push(prov.to_string());
            }
            if let Some(model) = obj
                .get("model")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                args.push("--model".to_string());
                args.push(model.to_string());
            }
            if let Some(effort) = obj
                .get("effort")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                args.push("--effort".to_string());
                args.push(effort.to_string());
            }
            if let Some(fast) = obj
                .get("fast_provider")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                args.push("--fast-provider".to_string());
                args.push(fast.to_string());
            }
            if let Some(steps) = obj.get("max_steps").and_then(|v| v.as_u64()) {
                args.push("--max-steps".to_string());
                args.push(steps.to_string());
            }
            if let Some(human) = obj.get("human").and_then(|v| v.as_bool()) {
                args.push(if human { "--human" } else { "--instant" }.to_string());
            }
            if let Some(idle) = obj.get("idle").and_then(|v| v.as_f64()) {
                args.push("--idle".to_string());
                args.push(idle.to_string());
            }
            if obj.get("dry_run").and_then(|v| v.as_bool()).unwrap_or(false) {
                args.push("--dry-run".to_string());
            }
            Ok(args)
        }
        other => Err(format!("未知工具: {other}")),
    }
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn jsonrpc_err(id: Value, code: i32, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into()
        }
    })
}

fn tool_error_result(msg: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": msg }],
        "isError": true
    })
}

fn make_temp_som_path() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("harkdive-mcp-som-{}-{nanos}.jpg", std::process::id()))
}

/// 核心纯异步 MCP JSON-RPC 请求分发函数（无 `id` 的通知返回 `None`）。
pub async fn handle_mcp_request(raw_line: &str, runner: &dyn McpCommandRunner) -> Option<Value> {
    let trimmed = raw_line.trim();
    if trimmed.is_empty() {
        return None;
    }

    let req: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(e) => return Some(jsonrpc_err(Value::Null, -32700, format!("JSON 解析失败: {e}"))),
    };

    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let id = req.get("id").cloned();

    // 通知消息（无 id 或 notifications/*）：静默忽略
    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let id = id.unwrap();

    match method {
        "initialize" => Some(jsonrpc_ok(
            id,
            json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {
                    "tools": {}
                },
                "serverInfo": {
                    "name": "harkdive",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }),
        )),
        "ping" => Some(jsonrpc_ok(id, json!({}))),
        "tools/list" => Some(jsonrpc_ok(
            id,
            json!({
                "tools": tool_definitions()
            }),
        )),
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
            let tool_name = match params.get("name").and_then(|n| n.as_str()) {
                Some(n) if !n.trim().is_empty() => n.trim(),
                _ => return Some(jsonrpc_err(id, -32602, "tools/call 缺少 params.name")),
            };
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

            let want_image = tool_name == "desktop_snapshot"
                && arguments
                    .get("include_image")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
            let temp_som = if want_image {
                Some(make_temp_som_path())
            } else {
                None
            };

            let cli_args = match build_cli_args_for_tool(tool_name, &arguments, temp_som.as_deref()) {
                Ok(a) => a,
                Err(msg) => return Some(jsonrpc_ok(id, tool_error_result(&msg))),
            };

            let run_res = runner.run(cli_args).await;
            let resp = match run_res {
                Ok(out) => {
                    let mut text = out.stdout.trim_end().to_string();
                    if !out.stderr.trim().is_empty() {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(out.stderr.trim_end());
                    }
                    if text.is_empty() {
                        text = format!("exit_code={}", out.exit_code);
                    }
                    let mut content = vec![json!({
                        "type": "text",
                        "text": text
                    })];
                    if let Some(ref p) = temp_som {
                        if let Ok(bytes) = fs::read(p) {
                            if !bytes.is_empty() {
                                content.push(json!({
                                    "type": "image",
                                    "data": BASE64.encode(bytes),
                                    "mimeType": "image/jpeg"
                                }));
                            }
                        }
                    }
                    json!({
                        "content": content,
                        "isError": out.exit_code != 0
                    })
                }
                Err(err_msg) => tool_error_result(&err_msg),
            };

            if let Some(ref p) = temp_som {
                let _ = fs::remove_file(p);
            }

            Some(jsonrpc_ok(id, resp))
        }
        other => Some(jsonrpc_err(id, -32601, format!("不支持的方法: {other}"))),
    }
}

/// 启动 MCP stdio NDJSON 主循环（stdout 仅输出协议消息，诊断信息走 stderr）。
pub async fn run_stdio_server(socket_path: PathBuf) -> Result<(), String> {
    let runner = DaemonMcpRunner::new(socket_path);
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();

    while let Ok(Some(line)) = lines.next_line().await {
        if let Some(resp) = handle_mcp_request(&line, &runner).await {
            if let Ok(encoded) = serde_json::to_string(&resp) {
                let out = format!("{encoded}\n");
                if let Err(e) = stdout.write_all(out.as_bytes()).await {
                    eprintln!("harkdive mcp 写入 stdout 失败: {e}");
                    break;
                }
                let _ = stdout.flush().await;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct MockRunner {
        reply: Result<DaemonResponse, String>,
        captured: Mutex<Vec<Vec<String>>>,
        write_som_bytes: Option<Vec<u8>>,
    }

    impl MockRunner {
        fn ok(exit_code: i32, stdout: &str, stderr: &str) -> Self {
            Self {
                reply: Ok(DaemonResponse {
                    exit_code,
                    stdout: stdout.to_string(),
                    stderr: stderr.to_string(),
                }),
                captured: Mutex::new(Vec::new()),
                write_som_bytes: None,
            }
        }

        fn with_som(bytes: Vec<u8>) -> Self {
            Self {
                reply: Ok(DaemonResponse {
                    exit_code: 0,
                    stdout: r#"{"elements":[{"ref_id":"@e1"}]}"#.to_string(),
                    stderr: String::new(),
                }),
                captured: Mutex::new(Vec::new()),
                write_som_bytes: Some(bytes),
            }
        }
    }

    impl McpCommandRunner for MockRunner {
        fn run<'a>(&'a self, args: Vec<String>) -> BoxFuture<'a, Result<DaemonResponse, String>> {
            if let Some(ref bytes) = self.write_som_bytes {
                if let Some(idx) = args.iter().position(|a| a == "--som") {
                    if let Some(path) = args.get(idx + 1) {
                        let _ = fs::write(path, bytes);
                    }
                }
            }
            self.captured.lock().unwrap().push(args);
            let res = self.reply.clone();
            Box::pin(async move { res })
        }
    }

    #[tokio::test]
    async fn test_mcp_initialize_notification_ping_and_tools_list() {
        let runner = MockRunner::ok(0, "", "");

        let init = handle_mcp_request(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            &runner,
        )
        .await
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
        assert_eq!(init["result"]["serverInfo"]["name"], "harkdive");

        let notif = handle_mcp_request(
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            &runner,
        )
        .await;
        assert!(notif.is_none());

        let ping = handle_mcp_request(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#, &runner)
            .await
            .unwrap();
        assert_eq!(ping["result"], json!({}));

        let list =
            handle_mcp_request(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#, &runner)
                .await
                .unwrap();
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "desktop_doctor",
                "desktop_windows",
                "desktop_models",
                "desktop_status",
                "desktop_cancel",
                "desktop_snapshot",
                "desktop_exec",
                "desktop_run"
            ]
        );
    }

    #[test]
    fn test_build_cli_args_for_tool_and_validation() {
        let d = build_cli_args_for_tool("desktop_doctor", &json!({}), None).unwrap();
        assert_eq!(d, vec!["doctor", "--json"]);
        assert_eq!(
            build_cli_args_for_tool("desktop_windows", &json!({}), None).unwrap(),
            vec!["windows", "--json"]
        );
        assert_eq!(
            build_cli_args_for_tool("desktop_models", &json!({}), None).unwrap(),
            vec!["models", "--json"]
        );
        let r = build_cli_args_for_tool(
            "desktop_run",
            &json!({"task": "测试", "provider": "agy_helium", "model": "gemini-4-carbon", "effort": "high"}),
            None,
        )
        .unwrap();
        assert_eq!(
            r,
            vec![
                "run",
                "--json",
                "--task",
                "测试",
                "--provider",
                "agy_helium",
                "--model",
                "gemini-4-carbon",
                "--effort",
                "high"
            ]
        );
        assert_eq!(
            build_cli_args_for_tool("desktop_status", &json!({}), None).unwrap(),
            vec!["daemon", "status", "--json"]
        );
        assert_eq!(
            build_cli_args_for_tool("desktop_cancel", &json!({}), None).unwrap(),
            vec!["daemon", "cancel"]
        );

        let s = build_cli_args_for_tool(
            "desktop_snapshot",
            &json!({"app": "Chrome", "screen": true, "max_depth": 6}),
            Some(Path::new("/tmp/x.jpg")),
        )
        .unwrap();
        assert_eq!(
            s,
            vec!["snapshot", "--json", "--app", "Chrome", "--screen", "--max-depth", "6", "--som", "/tmp/x.jpg"]
        );

        let e = build_cli_args_for_tool(
            "desktop_exec",
            &json!({"actions": [{"type": "wait", "ms": 100}], "assert_window": "Test", "human": false, "idle": 5.0, "dry_run": true}),
            None,
        )
        .unwrap();
        assert!(e.contains(&"--assert-window".to_string()));
        assert!(e.contains(&"--instant".to_string()));
        assert!(e.contains(&"--dry-run".to_string()));

        assert!(build_cli_args_for_tool("desktop_exec", &json!({}), None).is_err());
        assert!(build_cli_args_for_tool("desktop_exec", &json!({"actions": []}), None).is_err());
        assert!(build_cli_args_for_tool("desktop_run", &json!({"task": "   "}), None).is_err());
        assert!(build_cli_args_for_tool("unknown_tool", &json!({}), None).is_err());
    }

    #[tokio::test]
    async fn test_mcp_tools_call_snapshot_with_image_and_errors() {
        let img_bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x01, 0x02];
        let runner = MockRunner::with_som(img_bytes.clone());

        let resp = handle_mcp_request(
            r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"desktop_snapshot","arguments":{"app":"Finder","include_image":true}}}"#,
            &runner,
        )
        .await
        .unwrap();

        assert_eq!(resp["result"]["isError"], false);
        let content = resp["result"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["mimeType"], "image/jpeg");
        assert_eq!(content[1]["data"], BASE64.encode(&img_bytes));

        // 确认临时 --som 文件调用后已被清理（先释放锁再继续 await）
        let som_path = {
            let captured = runner.captured.lock().unwrap();
            let args = &captured[0];
            let som_idx = args.iter().position(|a| a == "--som").unwrap();
            args[som_idx + 1].clone()
        };
        assert!(!Path::new(&som_path).exists());

        // 模拟 CLI 退出非 0
        let err_runner = MockRunner::ok(5, "", "assert failed");
        let err_resp = handle_mcp_request(
            r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"desktop_run","arguments":{"task":"test"}}}"#,
            &err_runner,
        )
        .await
        .unwrap();
        assert_eq!(err_resp["result"]["isError"], true);
        assert!(err_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("assert failed"));

        // 模拟 daemon 不可用
        let down_runner = MockRunner {
            reply: Err("请先运行 `harkdive daemon start`".to_string()),
            captured: Mutex::new(Vec::new()),
            write_som_bytes: None,
        };
        let down_resp = handle_mcp_request(
            r#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"desktop_doctor","arguments":{}}}"#,
            &down_runner,
        )
        .await
        .unwrap();
        assert_eq!(down_resp["result"]["isError"], true);
        assert!(down_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("daemon start"));
    }
}
