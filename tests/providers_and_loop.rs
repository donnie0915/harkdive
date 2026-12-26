//! 本地 Mock HTTP Server 契约测试与 Mock Provider 闭环测试（零真实云端 API、零真实桌面操作）。

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use harkdive::agent::loop_runner::{run_loop, LoopConfig, Observer};
use harkdive::config::{ProviderConfig, ProviderKind};
use harkdive::platform::input::InputController;
use harkdive::provider::{
    build_provider, BoxFuture, ModelProvider, ModelRequest, ProviderRouter,
};
use harkdive::types::{
    HarkError, MouseButton, Observation, Rect, RunStatus, UiElement,
};

#[derive(Debug, Clone)]
struct CapturedRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

/// 启动一次性本地 HTTP/1.1 Mock Server，返回 `(base_url, 接收到的请求记录句柄)`。
async fn start_mock_server(
    status_code: u16,
    resp_body: String,
) -> (String, tokio::sync::oneshot::Receiver<CapturedRequest>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();

    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let mut header_end = None;
        let mut content_len = 0usize;

        loop {
            let n = socket.read(&mut tmp).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if header_end.is_none() {
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = Some(pos + 4);
                    let hdr_str = String::from_utf8_lossy(&buf[..pos]);
                    for line in hdr_str.lines().skip(1) {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.trim().eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                }
            }
            if let Some(end) = header_end {
                if buf.len() >= end + content_len {
                    break;
                }
            }
        }

        let end = header_end.unwrap_or(buf.len());
        let hdr_str = String::from_utf8_lossy(&buf[..end]).into_owned();
        let mut lines = hdr_str.lines();
        let req_line = lines.next().unwrap_or("");
        let mut parts = req_line.split_whitespace();
        let method = parts.next().unwrap_or("").to_string();
        let path = parts.next().unwrap_or("").to_string();
        let mut headers = HashMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        let body = String::from_utf8_lossy(&buf[end..]).into_owned();
        let _ = tx.send(CapturedRequest {
            method,
            path,
            headers,
            body,
        });

        let status_text = if status_code == 200 { "OK" } else { "Internal Server Error" };
        let http_resp = format!(
            "HTTP/1.1 {status_code} {status_text}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            resp_body.len(),
            resp_body
        );
        let _ = socket.write_all(http_resp.as_bytes()).await;
    });

    (format!("http://127.0.0.1:{}", addr.port()), rx)
}

fn dummy_provider_cfg(kind: ProviderKind, base_url: &str, api_key: &str, model: &str) -> ProviderConfig {
    ProviderConfig {
        kind,
        base_url: Some(base_url.to_string()),
        api_key: Some(api_key.to_string()),
        api_key_env: None,
        model: Some(model.to_string()),
        reasoning_effort: None,
        service_tier: None,
        timeout_secs: 10,
        extra_headers: std::collections::BTreeMap::new(),
        cli_path: None,
        temperature: Some(0.1),
        max_tokens: Some(256),
        wire_api: None,
    }
}

fn sample_req() -> ModelRequest {
    ModelRequest {
        task: "点击发送".to_string(),
        system_prompt: "输出 JSON".to_string(),
        user_prompt: "请看图操作".to_string(),
        image_jpeg: Some(vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]),
        step: 1,
    }
}

#[tokio::test]
async fn test_openai_provider_contract_and_error_redaction() {
    let secret = "sk-openai-mock-secret-xyz";
    let resp = r#"{"choices":[{"message":{"content":"{\"thought\":\"ok\",\"actions\":[{\"type\":\"done\",\"answer\":\"openai完成\"}]}"}}]}"#.to_string();
    let (base, rx) = start_mock_server(200, resp).await;

    let cfg = dummy_provider_cfg(ProviderKind::Openai, &base, secret, "gpt-mock");
    let prov = build_provider("openai", &cfg, None, vec![secret.to_string()]).unwrap();
    let out = prov.complete(&sample_req()).await.unwrap();
    assert!(out.contains("openai完成"));

    let req = rx.await.unwrap();
    assert_eq!(req.method, "POST");
    assert_eq!(req.path, "/v1/chat/completions");
    assert_eq!(req.headers.get("authorization").map(String::as_str), Some("Bearer sk-openai-mock-secret-xyz"));
    assert!(req.body.contains("data:image/jpeg;base64,"));

    // 非 2xx 且响应体回显 key 时，报错必须脱敏
    let err_body = format!(r#"{{"error":"invalid key {secret}"}}"#);
    let (err_base, _) = start_mock_server(500, err_body).await;
    let err_cfg = dummy_provider_cfg(ProviderKind::Openai, &err_base, secret, "gpt-mock");
    let err_prov = build_provider("openai", &err_cfg, None, vec![secret.to_string()]).unwrap();
    let err = err_prov.complete(&sample_req()).await.unwrap_err().to_string();
    assert!(!err.contains(secret), "报错信息绝不能泄露 API Key: {err}");
    assert!(err.contains("[REDACTED]"));
}

#[tokio::test]
async fn test_anthropic_provider_contract() {
    let secret = "sk-ant-mock-secret-1234";
    let resp = r#"{"content":[{"type":"text","text":"{\"thought\":\"ok\",\"actions\":[{\"type\":\"done\",\"answer\":\"anthropic完成\"}]}"}]}"#.to_string();
    let (base, rx) = start_mock_server(200, resp).await;

    let cfg = dummy_provider_cfg(ProviderKind::Anthropic, &base, secret, "claude-mock");
    let prov = build_provider("anthropic", &cfg, None, vec![secret.to_string()]).unwrap();
    let out = prov.complete(&sample_req()).await.unwrap();
    assert!(out.contains("anthropic完成"));

    let req = rx.await.unwrap();
    assert_eq!(req.path, "/v1/messages");
    assert_eq!(req.headers.get("x-api-key").map(String::as_str), Some(secret));
    assert_eq!(req.headers.get("anthropic-version").map(String::as_str), Some("2023-06-01"));
    assert!(req.body.contains("\"media_type\":\"image/jpeg\""));
}

#[tokio::test]
async fn test_gemini_provider_contract() {
    let secret = "AIzaMockSecretKey5678";
    let resp = r#"{"candidates":[{"content":{"parts":[{"text":"{\"thought\":\"ok\",\"actions\":[{\"type\":\"done\",\"answer\":\"gemini完成\"}]}"}]}}]}"#.to_string();
    let (base, rx) = start_mock_server(200, resp).await;

    let cfg = dummy_provider_cfg(ProviderKind::Gemini, &base, secret, "gemini-mock");
    let prov = build_provider("gemini", &cfg, None, vec![secret.to_string()]).unwrap();
    let out = prov.complete(&sample_req()).await.unwrap();
    assert!(out.contains("gemini完成"));

    let req = rx.await.unwrap();
    assert_eq!(req.path, "/v1beta/models/gemini-mock:generateContent");
    assert!(!req.path.contains(secret), "API Key 不应拼接在 URL query 中");
    assert_eq!(req.headers.get("x-goog-api-key").map(String::as_str), Some(secret));
    assert!(req.body.contains("\"inlineData\""));
}

struct MockObserver {
    thumbs: Mutex<VecDeque<Vec<u8>>>,
    window_title: String,
    preflight_ok: bool,
}

impl MockObserver {
    fn new(window_title: &str, thumbs: Vec<Vec<u8>>) -> Self {
        Self {
            thumbs: Mutex::new(thumbs.into()),
            window_title: window_title.to_string(),
            preflight_ok: true,
        }
    }
}

impl Observer for MockObserver {
    fn preflight(&self, _idle_threshold: f64) -> Result<(), HarkError> {
        if self.preflight_ok {
            Ok(())
        } else {
            Err(HarkError::PermissionDenied("模拟无权限".to_string()))
        }
    }

    fn observe(
        &self,
        _app_filter: Option<&str>,
        _fullscreen: bool,
        _max_depth: usize,
        _need_image: bool,
    ) -> Result<Observation, HarkError> {
        let thumb = self
            .thumbs
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| vec![10u8; 64]);
        Ok(Observation {
            timestamp: "2026-12-25T00:00:00Z".to_string(),
            app_name: Some("MockApp".to_string()),
            window_title: Some(self.window_title.clone()),
            window_id: Some(100),
            region: Rect::new(0.0, 0.0, 1000.0, 800.0),
            is_fullscreen: false,
            elements: vec![UiElement {
                ref_id: "@e1".to_string(),
                role: "AXButton".to_string(),
                title: "确定".to_string(),
                value: String::new(),
                description: String::new(),
                bounds: Rect::new(400.0, 300.0, 100.0, 40.0),
                norm_center: [450.0, 400.0],
                norm_bounds: [400.0, 375.0, 500.0, 425.0],
            }],
            image_width: Some(1000),
            image_height: Some(800),
            image_jpeg: Some(vec![1, 2, 3]),
            som_jpeg: Some(vec![4, 5, 6]),
            diff_thumb: Some(thumb),
        })
    }

    fn assert_window(&self, _app_filter: Option<&str>, contains: &str) -> Result<(), HarkError> {
        if self.window_title.contains(contains) {
            Ok(())
        } else {
            Err(HarkError::SafetyAbort(format!(
                "断言失败: {} 不包含 {}",
                self.window_title, contains
            )))
        }
    }
}

#[derive(Default)]
struct RecordingInput {
    calls: Mutex<Vec<String>>,
}

impl InputController for RecordingInput {
    fn open_app(&self, name: &str) -> Result<(), HarkError> {
        self.calls.lock().unwrap().push(format!("open_app:{name}"));
        Ok(())
    }
    fn move_mouse(&self, to: (f64, f64), _human: bool) -> Result<(), HarkError> {
        self.calls.lock().unwrap().push(format!("move:{:.0},{:.0}", to.0, to.1));
        Ok(())
    }
    fn click(&self, at: (f64, f64), _b: MouseButton, _c: u32, _h: bool) -> Result<(), HarkError> {
        self.calls.lock().unwrap().push(format!("click:{:.0},{:.0}", at.0, at.1));
        Ok(())
    }
    fn drag(&self, _from: (f64, f64), _to: (f64, f64), _h: bool) -> Result<(), HarkError> {
        self.calls.lock().unwrap().push("drag".to_string());
        Ok(())
    }
    fn type_text(&self, text: &str, submit: bool, _h: bool) -> Result<(), HarkError> {
        self.calls.lock().unwrap().push(format!("type:{text}:{submit}"));
        Ok(())
    }
    fn press_key(&self, keys: &[String], _h: bool) -> Result<(), HarkError> {
        self.calls.lock().unwrap().push(format!("key:{}", keys.join("+")));
        Ok(())
    }
    fn scroll(&self, _at: (f64, f64), dx: i32, dy: i32, _h: bool) -> Result<(), HarkError> {
        self.calls.lock().unwrap().push(format!("scroll:{dx},{dy}"));
        Ok(())
    }
}

struct ScriptedProvider {
    name: &'static str,
    replies: Mutex<VecDeque<String>>,
}

impl ScriptedProvider {
    fn new(name: &'static str, replies: Vec<&str>) -> Self {
        Self {
            name,
            replies: Mutex::new(replies.into_iter().map(String::from).collect()),
        }
    }
}

impl ModelProvider for ScriptedProvider {
    fn name(&self) -> &str {
        self.name
    }
    fn model(&self) -> &str {
        self.name
    }
    fn complete<'a>(&'a self, _req: &'a ModelRequest) -> BoxFuture<'a, Result<String, HarkError>> {
        let next = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| r#"{"thought":"fallback","actions":[{"type":"done","answer":"ok"}]}"#.to_string());
        Box::pin(async move { Ok(next) })
    }
}

fn base_loop_cfg(dry_run: bool, assert_window: Option<&str>, trace_dir: Option<std::path::PathBuf>) -> LoopConfig {
    LoopConfig {
        task: "模拟闭环任务".to_string(),
        app_filter: Some("MockApp".to_string()),
        assert_window: assert_window.map(String::from),
        fullscreen: false,
        max_steps: 6,
        max_depth: 6,
        human_mode: false,
        idle_threshold_secs: 0.0,
        dry_run,
        frame_diff_threshold: 1.5,
        frame_settle_max_ms: 0,
        frame_settle_interval_ms: 50,
        save_trace: trace_dir,
        secrets: vec!["sk-trace-secret-0000".to_string()],
        cancel_flag: None,
        on_step: None,
    }
}

#[tokio::test]
async fn test_loop_runner_success_and_trace_redaction() {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let trace_dir = std::env::temp_dir().join(format!("harkdive-trace-{nanos}"));

    let smart: Arc<dyn ModelProvider> = Arc::new(ScriptedProvider::new(
        "smart",
        vec![
            r#"{"thought":"点击 @e1 含 sk-trace-secret-0000","actions":[{"type":"click","target":{"ref":"@e1"}}]}"#,
            r#"{"thought":"完成","actions":[{"type":"done","answer":"一切就绪 sk-trace-secret-0000"}]}"#,
        ],
    ));
    let router = ProviderRouter::new(smart, None);
    let obs = MockObserver::new("测试窗口", vec![vec![0u8; 64], vec![80u8; 64]]);
    let input = RecordingInput::default();
    let cfg = base_loop_cfg(false, Some("测试窗口"), Some(trace_dir.clone()));

    let res = run_loop(&cfg, &router, &obs, &input).await;
    assert_eq!(res.status, RunStatus::Done);
    assert_eq!(res.exit_code, 0);
    assert_eq!(res.steps_taken, 2);
    assert!(!res.answer.as_deref().unwrap_or("").contains("sk-trace-secret-0000"));
    assert_eq!(input.calls.lock().unwrap().len(), 1);

    let trace_json = fs::read_to_string(trace_dir.join("step-01.json")).unwrap();
    assert!(!trace_json.contains("sk-trace-secret-0000"));
    assert!(trace_dir.join("step-01-som.jpg").is_file());
    let _ = fs::remove_dir_all(&trace_dir);
}

#[tokio::test]
async fn test_loop_runner_assert_window_abort_returns_5() {
    // 模型未显式发 AssertWindow，直接发 Click + TypeText，但窗口不匹配
    // 必须由执行器在首个物理交互动作前硬校验并安全中止（退出码 5、0 次真实输入）
    let smart: Arc<dyn ModelProvider> = Arc::new(ScriptedProvider::new(
        "smart",
        vec![
            r#"{"thought":"直接点击输入","actions":[{"type":"click","target":{"ref":"@e1"}},{"type":"type_text","text":"危险输入","submit":true}]}"#,
        ],
    ));
    let router = ProviderRouter::new(smart, None);
    let obs = MockObserver::new("错误窗口标题", vec![]);
    let input = RecordingInput::default();
    let cfg = base_loop_cfg(false, Some("系统测试沟通群"), None);

    let res = run_loop(&cfg, &router, &obs, &input).await;
    assert_eq!(res.status, RunStatus::Aborted);
    assert_eq!(res.exit_code, 5);
    assert!(
        input.calls.lock().unwrap().is_empty(),
        "窗口断言失败前不应触发任何点击或输入"
    );
}

#[test]
fn test_scroll_action_without_target_defaults_to_region_center() {
    use harkdive::agent::executor::{execute_batch, BatchOutcome, ExecOptions};
    use harkdive::types::Action;

    let action: Action = serde_json::from_str(r#"{"type":"scroll","dy":-200}"#).unwrap();
    let obs = Observation {
        timestamp: "2026-12-25T00:00:00Z".to_string(),
        app_name: Some("MockApp".to_string()),
        window_title: Some("目标窗口".to_string()),
        window_id: Some(1),
        region: Rect::new(100.0, 200.0, 800.0, 600.0),
        is_fullscreen: false,
        elements: Vec::new(),
        image_width: None,
        image_height: None,
        image_jpeg: None,
        som_jpeg: None,
        diff_thumb: None,
    };
    let input = RecordingInput::default();
    let opts = ExecOptions {
        app_filter: Some("MockApp"),
        assert_window: Some("目标窗口"),
        human_mode: false,
        dry_run: false,
    };
    let mut logs = Vec::new();
    let outcome = execute_batch(
        &[action],
        &obs,
        &input,
        &opts,
        |_af, sub| {
            if sub == "目标窗口" {
                Ok(())
            } else {
                Err(HarkError::SafetyAbort("mismatch".to_string()))
            }
        },
        &mut logs,
    )
    .unwrap();
    assert!(matches!(outcome, BatchOutcome::Continue));
    assert_eq!(logs.len(), 1);
    assert!(logs[0].resolved.contains("center->(500,500)"));
    assert_eq!(input.calls.lock().unwrap().as_slice(), &["scroll:0,-200"]);
}

#[tokio::test]
async fn test_loop_runner_dry_run_skips_real_input() {
    let smart: Arc<dyn ModelProvider> = Arc::new(ScriptedProvider::new(
        "smart",
        vec![
            r#"{"thought":"dry click","actions":[{"type":"click","target":{"ref":"@e1"}},{"type":"done","answer":"dry ok"}]}"#,
        ],
    ));
    let router = ProviderRouter::new(smart, None);
    let obs = MockObserver::new("任意窗口", vec![]);
    let input = RecordingInput::default();
    let cfg = base_loop_cfg(true, None, None);

    let res = run_loop(&cfg, &router, &obs, &input).await;
    assert_eq!(res.status, RunStatus::DryRun);
    assert_eq!(res.exit_code, 0);
    assert!(input.calls.lock().unwrap().is_empty(), "dry-run 绝不能触发真实输入");
}

#[tokio::test]
async fn test_openai_responses_wire_api_contract() {
    let secret = "sk-responses-mock-key-abc";
    // 1. 顶层 output_text 响应格式
    let resp1 = r#"{"output_text":"{\"thought\":\"ok\",\"actions\":[{\"type\":\"done\",\"answer\":\"resp1完成\"}]}"}"#.to_string();
    let (base1, rx1) = start_mock_server(200, resp1).await;

    let mut cfg1 = dummy_provider_cfg(ProviderKind::Openai, &base1, secret, "gpt-resp-mock");
    cfg1.wire_api = Some("responses".to_string());
    cfg1.reasoning_effort = Some("low".to_string());
    let prov1 = build_provider("openai_resp", &cfg1, None, vec![secret.to_string()]).unwrap();
    let out1 = prov1.complete(&sample_req()).await.unwrap();
    assert!(out1.contains("resp1完成"));

    let req1 = rx1.await.unwrap();
    assert_eq!(req1.method, "POST");
    assert_eq!(req1.path, "/v1/responses");
    assert!(req1.body.contains("\"instructions\":\"输出 JSON\""));
    assert!(req1.body.contains("\"type\":\"input_image\""));
    assert!(req1.body.contains("\"type\":\"input_text\""));
    assert!(req1.body.contains("\"max_output_tokens\":256"));
    assert!(req1.body.contains("\"effort\":\"low\""));

    // 2. output[*].content[*].text 嵌套响应格式
    let resp2 = r#"{"output":[{"type":"message","content":[{"type":"output_text","text":"{\"thought\":\"ok\",\"actions\":[{\"type\":\"done\",\"answer\":\"resp2完成\"}]}"}]}]}"#.to_string();
    let (base2, rx2) = start_mock_server(200, resp2).await;
    let mut cfg2 = dummy_provider_cfg(ProviderKind::Openai, &format!("{base2}/v1"), secret, "gpt-resp-mock");
    cfg2.wire_api = Some("responses".to_string());
    let prov2 = build_provider("openai_resp2", &cfg2, None, vec![secret.to_string()]).unwrap();
    let out2 = prov2.complete(&sample_req()).await.unwrap();
    assert!(out2.contains("resp2完成"));
    assert_eq!(rx2.await.unwrap().path, "/v1/responses");
}

#[tokio::test]
async fn test_loop_runner_fast_to_smart_escalation() {
    // Fast-First 场景：
    // step 1 (thumb=10) -> fast（fast_first）
    // step 2 (thumb=50, 变化) -> fast（fast_continue），返回非法 JSON 触发 parse_failure
    // step 3 (thumb=50, 停滞1) -> smart（parse_failure_escalation），正常 wait
    // step 4 (thumb=90, 变化, 重置停滞) -> fast（fast_continue）
    // step 5 (thumb=90, 停滞1) -> fast（fast_continue）
    // step 6 (thumb=90, 停滞2) -> smart（stagnant_escalation），完成任务
    let smart: Arc<dyn ModelProvider> = Arc::new(ScriptedProvider::new(
        "smart",
        vec![
            r#"{"thought":"step3 recover","actions":[{"type":"wait","ms":1}]}"#,
            r#"{"thought":"step6 done","actions":[{"type":"done","answer":"escalated"}]}"#,
        ],
    ));
    let fast: Arc<dyn ModelProvider> = Arc::new(ScriptedProvider::new(
        "fast",
        vec![
            r#"{"thought":"step1","actions":[{"type":"wait","ms":1}]}"#,
            "这不是合法 JSON!!!",
            r#"{"thought":"step4","actions":[{"type":"wait","ms":1}]}"#,
            r#"{"thought":"step5","actions":[{"type":"wait","ms":1}]}"#,
        ],
    ));
    let router = ProviderRouter::new(smart, Some(fast));
    let thumbs = vec![
        vec![10u8; 64],
        vec![50u8; 64],
        vec![50u8; 64],
        vec![90u8; 64],
        vec![90u8; 64],
        vec![90u8; 64],
    ];
    let obs = MockObserver::new("窗口", thumbs);
    let input = RecordingInput::default();
    let cfg = base_loop_cfg(false, None, None);

    let res = run_loop(&cfg, &router, &obs, &input).await;
    assert_eq!(res.status, RunStatus::Done);
    assert_eq!(res.steps.len(), 6);
    assert_eq!(res.steps[0].route_reason, "fast_first");
    assert_eq!(res.steps[1].route_reason, "fast_continue");
    assert_eq!(res.steps[2].route_reason, "parse_failure_escalation");
    assert_eq!(res.steps[3].route_reason, "fast_continue");
    assert_eq!(res.steps[4].route_reason, "fast_continue");
    assert_eq!(res.steps[5].route_reason, "stagnant_escalation");
}
