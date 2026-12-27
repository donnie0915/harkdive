//! HarkDive 核心数据类型、动作协议与统一退出码定义。

use std::fmt;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// CLI 统一退出码，与 spec.md 第 4.1 节保持一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i32)]
pub enum ExitCode {
    /// 成功（Done 或诊断/操作完成）
    Ok = 0,
    /// 一般失败 / 模型或参数错误
    Error = 1,
    /// 缺少必需系统权限（Accessibility / Screen Recording）
    PermissionDenied = 2,
    /// 当前锁屏 / 息屏跳过
    ScreenLocked = 3,
    /// 用户键鼠正在活跃（未达到 --idle 阈值）跳过
    UserActive = 4,
    /// 窗口断言失败（AssertWindow 不匹配）或检测到用户物理接管安全中止
    SafetyAbort = 5,
}

impl ExitCode {
    pub fn as_i32(self) -> i32 {
        self as i32
    }
}

/// HarkDive 结构化错误类型，可直接映射到统一退出码。
#[derive(Debug, Error)]
pub enum HarkError {
    #[error("缺少系统权限: {0}")]
    PermissionDenied(String),
    #[error("当前屏幕已锁定或不在控制台会话: {0}")]
    ScreenLocked(String),
    #[error("用户键鼠正在活跃（空闲 {idle:.1}s < 阈值 {threshold:.1}s）")]
    UserActive { idle: f64, threshold: f64 },
    #[error("安全中止: {0}")]
    SafetyAbort(String),
    #[error("参数错误: {0}")]
    InvalidInput(String),
    #[error("配置错误: {0}")]
    Config(String),
    #[error("模型调用失败: {0}")]
    Provider(String),
    #[error("动作解析失败: {0}")]
    ParseAction(String),
    #[error("系统操作失败: {0}")]
    System(String),
}

impl HarkError {
    pub fn exit_code(&self) -> ExitCode {
        match self {
            HarkError::PermissionDenied(_) => ExitCode::PermissionDenied,
            HarkError::ScreenLocked(_) => ExitCode::ScreenLocked,
            HarkError::UserActive { .. } => ExitCode::UserActive,
            HarkError::SafetyAbort(_) => ExitCode::SafetyAbort,
            _ => ExitCode::Error,
        }
    }
}

/// 二维矩形（屏幕逻辑点 / 像素坐标系，左上角为原点）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn center(&self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    pub fn right(&self) -> f64 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f64 {
        self.y + self.height
    }

    pub fn is_valid(&self) -> bool {
        self.width > 0.0 && self.height > 0.0 && self.width.is_finite() && self.height.is_finite()
    }

    /// 将当前矩形与目标区域求交，若无重叠返回 None。
    pub fn intersect(&self, other: &Rect) -> Option<Rect> {
        let x1 = self.x.max(other.x);
        let y1 = self.y.max(other.y);
        let x2 = self.right().min(other.right());
        let y2 = self.bottom().min(other.bottom());
        if x2 > x1 && y2 > y1 {
            Some(Rect::new(x1, y1, x2 - x1, y2 - y1))
        } else {
            None
        }
    }

    /// 将自身绝对坐标点归一化到参考区域 [0, 1000]。
    pub fn norm_center_in(&self, region: &Rect) -> [f64; 2] {
        let (cx, cy) = self.center();
        point_to_norm((cx, cy), region)
    }

    /// 将自身边界归一化到参考区域 [x1, y1, x2, y2]，范围 [0, 1000]。
    pub fn norm_bounds_in(&self, region: &Rect) -> [f64; 4] {
        let [x1, y1] = point_to_norm((self.x, self.y), region);
        let [x2, y2] = point_to_norm((self.right(), self.bottom()), region);
        [x1, y1, x2, y2]
    }
}

/// 屏幕绝对坐标 → 参考区域归一化坐标 [0..1000]。
pub fn point_to_norm(pt: (f64, f64), region: &Rect) -> [f64; 2] {
    if region.width <= 0.0 || region.height <= 0.0 {
        return [0.0, 0.0];
    }
    let nx = ((pt.0 - region.x) / region.width * 1000.0).clamp(0.0, 1000.0);
    let ny = ((pt.1 - region.y) / region.height * 1000.0).clamp(0.0, 1000.0);
    [(nx * 10.0).round() / 10.0, (ny * 10.0).round() / 10.0]
}

/// 参考区域归一化坐标 [0..1000] → 屏幕绝对坐标。
pub fn norm_to_point(norm: [f64; 2], region: &Rect) -> (f64, f64) {
    let nx = norm[0].clamp(0.0, 1000.0) / 1000.0;
    let ny = norm[1].clamp(0.0, 1000.0) / 1000.0;
    (region.x + nx * region.width, region.y + ny * region.height)
}

/// AX 提取并编号后的 UI 控件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiElement {
    /// 短编号，如 "@e1"
    pub ref_id: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub bounds: Rect,
    /// 相对捕获区域的归一化中心坐标 [0..1000]
    pub norm_center: [f64; 2],
    /// 相对捕获区域的归一化边界 [x1, y1, x2, y2]
    pub norm_bounds: [f64; 4],
}

/// 可见窗口信息。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub id: u32,
    pub pid: i32,
    pub owner_name: String,
    pub title: String,
    pub bounds: Rect,
    pub layer: i32,
    pub is_on_screen: bool,
}

/// 单轮观测结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Observation {
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u32>,
    pub region: Rect,
    pub is_fullscreen: bool,
    pub elements: Vec<UiElement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_height: Option<u32>,
    /// 压缩后的原始截图 JPEG（不写入 JSON 输出）
    #[serde(skip)]
    pub image_jpeg: Option<Vec<u8>>,
    /// 带 SoM 标注框的 JPEG（不写入 JSON 输出）
    #[serde(skip)]
    pub som_jpeg: Option<Vec<u8>>,
    /// 160x160 灰度缩略图，供帧差 MAD 快速计算
    #[serde(skip)]
    pub diff_thumb: Option<Vec<u8>>,
}

/// 动作目标定位方式。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Target {
    Ref {
        #[serde(rename = "ref")]
        ref_id: String,
    },
    Norm {
        norm: [f64; 2],
    },
    Point {
        point: [f64; 2],
    },
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Target::Ref { ref_id } => write!(f, "{ref_id}"),
            Target::Norm { norm } => write!(f, "norm({:.1},{:.1})", norm[0], norm[1]),
            Target::Point { point } => write!(f, "pt({:.1},{:.1})", point[0], point[1]),
        }
    }
}

/// 鼠标按键类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

fn default_click_count() -> u32 {
    1
}

fn default_recent_minutes() -> u64 {
    1440
}

fn default_repeat_max_rounds() -> u32 {
    40
}

fn default_repeat_interval_ms() -> u64 {
    45
}

/// 原子动作协议。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    OpenApp {
        name: String,
    },
    OpenUrl {
        url: String,
        #[serde(default)]
        app: Option<String>,
    },
    FocusWindow {
        app: String,
        #[serde(default)]
        title_contains: Option<String>,
    },
    AssertWindow {
        contains: String,
    },
    ReadClipboard,
    FindRecentFiles {
        #[serde(default = "default_recent_minutes")]
        minutes: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
    },
    Remember {
        key: String,
        value: String,
    },
    WriteClipboardImage {
        path: String,
    },
    WriteClipboardFiles {
        paths: Vec<String>,
    },
    Click {
        target: Target,
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "default_click_count")]
        count: u32,
    },
    Move {
        target: Target,
    },
    Drag {
        from: Target,
        to: Target,
    },
    TypeText {
        text: String,
        #[serde(default)]
        submit: bool,
    },
    PressKey {
        keys: Vec<String>,
    },
    RepeatKeys {
        keys: Vec<String>,
        #[serde(default)]
        fallback_keys: Vec<String>,
        #[serde(default = "default_repeat_max_rounds")]
        max_rounds: u32,
        #[serde(default = "default_repeat_interval_ms")]
        interval_ms: u64,
        #[serde(default)]
        stop_texts: Vec<String>,
    },
    Scroll {
        #[serde(default)]
        target: Option<Target>,
        #[serde(default)]
        dx: i32,
        #[serde(default)]
        dy: i32,
    },
    Wait {
        ms: u64,
    },
    Done {
        #[serde(default)]
        answer: String,
    },
    Fail {
        reason: String,
    },
}

/// 模型单轮输出的动作批。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionBatch {
    #[serde(default)]
    pub thought: String,
    pub actions: Vec<Action>,
}

/// 单步动作执行记录。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionLog {
    pub action: Action,
    pub resolved: String,
    pub dry_run: bool,
    pub elapsed_ms: u64,
}

/// 单轮或整次任务的官方精确 Token 用量统计。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
}

impl TokenUsage {
    /// 逐字段饱和累加另一份用量。
    pub fn accumulate(&mut self, other: &TokenUsage) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cached_tokens = self.cached_tokens.saturating_add(other.cached_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(other.reasoning_tokens);
        self.total_tokens = self.total_tokens.saturating_add(other.total_tokens);
    }

    /// 判断所有统计字段是否均为 0。
    pub fn is_zero(&self) -> bool {
        self.input_tokens == 0
            && self.output_tokens == 0
            && self.cached_tokens == 0
            && self.reasoning_tokens == 0
            && self.total_tokens == 0
    }
}

/// 单轮闭环记录。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepRecord {
    pub step: usize,
    pub provider: String,
    pub model: String,
    pub route_reason: String,
    pub thought: String,
    pub actions: Vec<Action>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub action_results: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mad_diff: Option<f64>,
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TokenUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 闭环运行状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Done,
    Failed,
    MaxSteps,
    DryRun,
    Aborted,
}

/// `harkdive run` 结构化返回结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunResult {
    pub status: RunStatus,
    pub exit_code: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub steps_taken: usize,
    pub total_elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_usage: Option<TokenUsage>,
    pub dry_run: bool,
    pub steps: Vec<StepRecord>,
}

/// `harkdive exec` 结构化返回结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecResult {
    pub status: RunStatus,
    pub exit_code: i32,
    pub dry_run: bool,
    pub total_elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub logs: Vec<ActionLog>,
}

/// Provider 健康检查项（绝不含明文 API Key）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderStatus {
    pub name: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    pub has_credential: bool,
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// 本机 CLI 账号工具检测结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalCliEntry {
    pub found: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalCliStatus {
    pub codex: LocalCliEntry,
    pub claude: LocalCliEntry,
    pub agy: LocalCliEntry,
}

/// `harkdive doctor` 诊断报告。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub os_version: String,
    pub ax_trusted: bool,
    pub screen_recording: bool,
    pub screen_locked: bool,
    pub on_console: bool,
    pub idle_seconds: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontmost_app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontmost_window: Option<String>,
    pub config_path: String,
    pub config_exists: bool,
    pub providers: Vec<ProviderStatus>,
    pub local_clis: LocalCliStatus,
    #[serde(default)]
    pub daemon_running: bool,
    #[serde(default)]
    pub warm_codex_ready: bool,
    #[serde(default)]
    pub warm_agy_ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_socket: Option<String>,
    pub ready: bool,
    pub missing: Vec<String>,
}

/// `harkdive windows` 单条窗口摘要。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowSummary {
    pub id: u32,
    pub app: String,
    pub title: String,
    pub bounds: Rect,
}

/// `harkdive windows` 活跃应用与窗口列表报告。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowsReport {
    pub apps: Vec<String>,
    pub windows: Vec<WindowSummary>,
}

/// `harkdive daemon status` 实时状态报告。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStatusReport {
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub busy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_task: Option<String>,
    #[serde(default)]
    pub current_step: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_thought: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tokens: Option<u64>,
    pub warm_codex_ready: bool,
    #[serde(default)]
    pub warm_agy_ready: bool,
    pub socket: String,
}

/// 动态模型目录单项（供悬浮窗分组下拉与思考等级联动使用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCatalogItem {
    /// 前端唯一选择键，如 "agy:gemini-helium" / "codex:gpt-6.3-astra" / "cfg:openai"
    pub id: String,
    /// 人类友好显示名称，如 "Gemini Helium" / "Gemini Carbon" / "GPT-6.3-Astra"
    pub label: String,
    /// 对应传给 `harkdive run --provider` 的 provider 名
    pub provider: String,
    /// 传给 `harkdive run --model` 的基础模型 ID（自定义 provider 无覆盖时可为 None）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 该模型真实支持的思考档位列表（如 ["low","medium","high","xhigh"]；不支持调档则为空数组）
    #[serde(default)]
    pub efforts: Vec<String>,
    /// 推荐默认档位（如 Some("medium")）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    pub available: bool,
}

/// 动态模型目录分组。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCatalogGroup {
    pub group: String,
    pub items: Vec<ModelCatalogItem>,
}

/// `harkdive models` 动态模型目录报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelsCatalogReport {
    pub default_provider: String,
    pub default_label: String,
    pub groups: Vec<ModelCatalogGroup>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_daemon_status_report_backward_compat() {
        let legacy = r#"{"running":true,"pid":123,"busy":true,"active_task":"run: test","warm_codex_ready":true,"socket":"/tmp/s"}"#;
        let parsed: DaemonStatusReport = serde_json::from_str(legacy).expect("旧 JSON 应向后兼容");
        assert!(parsed.running);
        assert!(parsed.busy);
        assert_eq!(parsed.current_step, 0);
        assert_eq!(parsed.last_thought, None);
        assert_eq!(parsed.active_tokens, None);
        assert!(!parsed.warm_agy_ready);

        let full = DaemonStatusReport {
            running: true,
            pid: Some(456),
            busy: true,
            active_task: Some("run: calc".to_string()),
            current_step: 3,
            last_thought: Some("点击等号".to_string()),
            active_tokens: Some(15230),
            warm_codex_ready: true,
            warm_agy_ready: true,
            socket: "/tmp/s".to_string(),
        };
        let encoded = serde_json::to_string(&full).unwrap();
        let decoded: DaemonStatusReport = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.current_step, 3);
        assert_eq!(decoded.last_thought.as_deref(), Some("点击等号"));
        assert_eq!(decoded.active_tokens, Some(15230));
        assert!(decoded.warm_agy_ready);
    }

    #[test]
    fn test_parse_find_recent_files_default_and_query() {
        let def: Action = serde_json::from_str(r#"{"type":"find_recent_files"}"#).unwrap();
        assert_eq!(
            def,
            Action::FindRecentFiles {
                minutes: 1440,
                query: None
            }
        );

        let with_q: Action =
            serde_json::from_str(r#"{"type":"find_recent_files","minutes":60,"query":"xlsx"}"#)
                .unwrap();
        assert_eq!(
            with_q,
            Action::FindRecentFiles {
                minutes: 60,
                query: Some("xlsx".to_string())
            }
        );
    }

    #[test]
    fn test_step_record_action_results_backward_compat() {
        let legacy = r#"{"step":1,"provider":"codex","model":"m","route_reason":"fast_first","thought":"ok","actions":[],"elapsed_ms":120}"#;
        let rec: StepRecord = serde_json::from_str(legacy).expect("旧 StepRecord 应向后兼容");
        assert!(rec.action_results.is_empty());
        assert!(rec.usage.is_none());

        let with_res = StepRecord {
            action_results: vec!["read_clipboard ok [image 800x600]: /tmp/c.png".to_string()],
            usage: Some(TokenUsage {
                input_tokens: 100,
                output_tokens: 20,
                cached_tokens: 50,
                reasoning_tokens: 10,
                total_tokens: 130,
            }),
            ..rec
        };
        let encoded = serde_json::to_string(&with_res).unwrap();
        let decoded: StepRecord = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.action_results.len(), 1);
        assert!(decoded.action_results[0].contains("read_clipboard ok"));
        assert_eq!(decoded.usage.unwrap().total_tokens, 130);
    }

    #[test]
    fn test_token_usage_accumulate_and_is_zero() {
        let mut acc = TokenUsage::default();
        assert!(acc.is_zero());

        let u1 = TokenUsage {
            input_tokens: 1000,
            output_tokens: 50,
            cached_tokens: 200,
            reasoning_tokens: 15,
            total_tokens: 1065,
        };
        let u2 = TokenUsage {
            input_tokens: 800,
            output_tokens: 30,
            cached_tokens: 600,
            reasoning_tokens: 5,
            total_tokens: 835,
        };
        acc.accumulate(&u1);
        assert!(!acc.is_zero());
        acc.accumulate(&u2);
        assert_eq!(
            acc,
            TokenUsage {
                input_tokens: 1800,
                output_tokens: 80,
                cached_tokens: 800,
                reasoning_tokens: 20,
                total_tokens: 1900,
            }
        );

        let mut sat = TokenUsage {
            input_tokens: u64::MAX - 1,
            output_tokens: 0,
            cached_tokens: 0,
            reasoning_tokens: 0,
            total_tokens: u64::MAX,
        };
        sat.accumulate(&u1);
        assert_eq!(sat.input_tokens, u64::MAX);
        assert_eq!(sat.total_tokens, u64::MAX);
    }

    #[test]
    fn test_run_result_total_usage_backward_compat() {
        let legacy = r#"{"status":"done","exit_code":0,"answer":"ok","steps_taken":1,"total_elapsed_ms":500,"dry_run":false,"steps":[]}"#;
        let parsed: RunResult = serde_json::from_str(legacy).expect("旧 RunResult 应向后兼容");
        assert!(parsed.total_usage.is_none());
    }

    #[test]
    fn test_parse_write_clipboard_image_action() {
        let act: Action = serde_json::from_str(
            r#"{"type":"write_clipboard_image","path":"/tmp/harkdive-clip.png"}"#,
        )
        .unwrap();
        assert_eq!(
            act,
            Action::WriteClipboardImage {
                path: "/tmp/harkdive-clip.png".to_string()
            }
        );
    }

    #[test]
    fn test_parse_open_url_and_write_clipboard_files_actions() {
        let open_act: Action = serde_json::from_str(
            r#"{"type":"open_url","url":"https://example.com/erp","app":"Google Chrome"}"#,
        )
        .unwrap();
        assert_eq!(
            open_act,
            Action::OpenUrl {
                url: "https://example.com/erp".to_string(),
                app: Some("Google Chrome".to_string()),
            }
        );

        let files_act: Action = serde_json::from_str(
            r#"{"type":"write_clipboard_files","paths":["/tmp/a.xlsx","/tmp/b.pdf"]}"#,
        )
        .unwrap();
        assert_eq!(
            files_act,
            Action::WriteClipboardFiles {
                paths: vec!["/tmp/a.xlsx".to_string(), "/tmp/b.pdf".to_string()],
            }
        );

        let repeat_act: Action = serde_json::from_str(
            r#"{"type":"repeat_keys","keys":["ArrowDown","ArrowRight"],"fallback_keys":["ArrowLeft","ArrowUp"],"max_rounds":120,"stop_texts":["2048","Game Over"]}"#,
        )
        .unwrap();
        assert_eq!(
            repeat_act,
            Action::RepeatKeys {
                keys: vec!["ArrowDown".to_string(), "ArrowRight".to_string()],
                fallback_keys: vec!["ArrowLeft".to_string(), "ArrowUp".to_string()],
                max_rounds: 120,
                interval_ms: 45,
                stop_texts: vec!["2048".to_string(), "Game Over".to_string()],
            }
        );
    }
}
