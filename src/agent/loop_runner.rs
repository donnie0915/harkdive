//! 混合感知 → 路由规划 → 批量执行 → 帧差结算 → 闭环终止（支持 dry-run 与 trace 落盘）。

use std::fmt;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
#[cfg(target_os = "macos")]
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::Utc;

use crate::agent::executor::{
    execute_batch_with_progress, BatchExecState, BatchOutcome, ExecOptions, SessionMemory,
};
use crate::config::{redact_secrets, write_private_file};
use crate::platform::ax;
use crate::platform::input::InputController;
use crate::platform::screen::{self, FrameStability};
use crate::platform::state;
use crate::provider::{
    build_system_prompt, build_user_prompt_with_context, parse_action_batch, ModelRequest,
    ProviderRouter, StepRouteContext,
};
use crate::types::{
    Action, ActionLog, ExitCode, HarkError, Observation, Rect, RunResult, RunStatus, StepRecord,
    TokenUsage,
};

/// 观测器抽象，生产使用 `DefaultObserver`（macOS 为 `MacOsObserver`，Windows 为 `WindowsObserver`），测试使用 Mock 实现。
pub trait Observer: Send + Sync {
    fn preflight(&self, idle_threshold: f64) -> Result<(), HarkError>;
    fn observe(
        &self,
        app_filter: Option<&str>,
        fullscreen: bool,
        max_depth: usize,
        need_image: bool,
    ) -> Result<Observation, HarkError>;
    /// 单轮闭环观测：生产环境在 `allow_ax_only` 时可先探测纯内存富 AX 树以省去截屏编码，Mock 测试默认单次调用 `observe`。
    fn observe_step(
        &self,
        app_filter: Option<&str>,
        fullscreen: bool,
        max_depth: usize,
        allow_ax_only: bool,
    ) -> Result<Observation, HarkError> {
        let _ = allow_ax_only;
        self.observe(app_filter, fullscreen, max_depth, true)
    }
    fn assert_window(&self, app_filter: Option<&str>, contains: &str) -> Result<(), HarkError>;
    /// 轻量帧差缩略图采集（默认回退到 `observe`，生产实现可跳过 AX/JPEG/SoM）。
    fn capture_thumb(&self, app_filter: Option<&str>, fullscreen: bool) -> Option<Vec<u8>> {
        self.observe(app_filter, fullscreen, 1, true)
            .ok()
            .and_then(|o| o.diff_thumb)
    }
    /// 检测目标应用是否已有可见窗口（用于 `--app` 零模型预激活判断）。
    fn has_target_window(&self, _app_filter: &str) -> bool {
        true
    }
    /// 返回桌面可见窗口摘要 `[App | Title]`（供跨应用任务切窗参考）。
    fn visible_windows_summary(&self) -> Vec<String> {
        Vec::new()
    }
}

/// 当 `--app` 对应的目标窗口尚未出现时，在首轮调用模型前先执行一次零模型 `open_app` 预激活并短轮询等待。
/// 返回 `true` 表示已触发预激活启动，`false` 表示目标窗口原本已存在。
pub fn preactivate_target_app(
    app: &str,
    observer: &dyn Observer,
    input: &dyn InputController,
    poll_interval: Duration,
    max_wait: Duration,
) -> bool {
    if observer.has_target_window(app) {
        return false;
    }
    // 启动失败时不中断闭环，交由首轮模型兜底处理
    let _ = input.open_app(app);
    let start = Instant::now();
    while start.elapsed() < max_wait {
        if observer.has_target_window(app) {
            std::thread::sleep(Duration::from_millis(120));
            return true;
        }
        std::thread::sleep(poll_interval);
    }
    true
}

/// 纯函数：当未显式指定 `--app` 时，从任务开头的明确“打开/启动/切换到 <应用>”意图中推断首步预激活应用，
/// 省去首轮截取空桌面等待大模型返回 `open_app` 的整轮往返延迟。
pub fn infer_preactivate_app_from_task(task: &str) -> Option<&'static str> {
    let mut s = task.trim();
    for polite in ["请帮我", "麻烦帮我", "帮我", "麻烦", "请先", "请", "先"] {
        if let Some(rest) = s.strip_prefix(polite) {
            s = rest.trim_start();
        }
    }
    let lower_head = s.to_lowercase();
    if let Some(rest) = lower_head.strip_prefix("please ") {
        let consumed = s.len() - rest.len();
        s = s[consumed..].trim_start();
    }

    const VERB_PREFIXES: &[&str] = &[
        "切换到",
        "切到",
        "打开",
        "启动",
        "唤醒",
        "进入",
        "使用",
        "去",
        "在",
        "用",
        "switch to ",
        "launch ",
        "start ",
        "open ",
    ];

    let lower = s.to_lowercase();
    let mut after_verb: Option<&str> = None;
    for vp in VERB_PREFIXES {
        if lower.starts_with(vp) {
            after_verb = Some(&s[vp.len()..]);
            break;
        }
    }
    let rest = after_verb?.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | '“' | '”' | '「' | '」' | '【' | '】')
    });
    if rest.is_empty() {
        return None;
    }
    let rest_lower = rest.to_lowercase();

    const KNOWN_APPS: &[(&str, &str)] = &[
        ("google chrome", "Google Chrome"),
        ("microsoft edge", "Microsoft Edge"),
        ("activity monitor", "Activity Monitor"),
        ("system settings", "System Settings"),
        ("文件资源管理器", "explorer"),
        ("活动监视器", "Activity Monitor"),
        ("企业微信", "企业微信"),
        ("系统设置", "System Settings"),
        ("腾讯会议", "TencentMeeting"),
        ("提醒事项", "Reminders"),
        ("文本编辑", "TextEdit"),
        ("计算器", "Calculator"),
        ("calculator", "Calculator"),
        ("calc", "Calculator"),
        ("备忘录", "Notes"),
        ("记事本", "Notepad"),
        ("notepad", "Notepad"),
        ("微信", "WeChat"),
        ("wechat", "WeChat"),
        ("钉钉", "DingTalk"),
        ("dingtalk", "DingTalk"),
        ("飞书", "Feishu"),
        ("feishu", "Feishu"),
        ("lark", "Lark"),
        ("访达", "Finder"),
        ("finder", "Finder"),
        ("日历", "Calendar"),
        ("calendar", "Calendar"),
        ("终端", "Terminal"),
        ("terminal", "Terminal"),
        ("iterm2", "iTerm2"),
        ("iterm", "iTerm2"),
        ("safari", "Safari"),
        ("chrome", "Google Chrome"),
        ("edge", "Microsoft Edge"),
        ("notes", "Notes"),
        ("preview", "Preview"),
        ("keynote", "Keynote"),
    ];

    for &(kw, canonical) in KNOWN_APPS {
        if let Some(tail) = rest_lower.strip_prefix(kw) {
            if kw.chars().last().is_some_and(|c| c.is_ascii_alphanumeric())
                && tail.chars().next().is_some_and(|next| {
                    next.is_ascii_alphanumeric() || matches!(next, '_' | '-' | '.' | '/')
                })
            {
                continue;
            }
            return Some(canonical);
        }
    }
    None
}

/// 纯函数：从任务开头的明确“打开/访问/浏览 <URL>”意图中提取首步直达网址与可选目标浏览器，
/// 省去首轮截屏调用大模型再返回 `open_url` 的整轮往返延迟。
pub fn infer_preactivate_url_from_task(task: &str) -> Option<(String, Option<&'static str>)> {
    let trimmed = task.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_lowercase();
    let url_pos = lower
        .find("https://")
        .into_iter()
        .chain(lower.find("http://"))
        .min()?;

    // URL 必须出现在任务前半段（<= 48 字节偏移），且前缀包含明确的打开/访问动词（排除“把链接发给某人”）
    if url_pos > 48 {
        return None;
    }
    let prefix = trimmed[..url_pos].trim();
    let prefix_lower = prefix.to_lowercase();
    if !prefix.is_empty() {
        const URL_VERBS: &[&str] = &[
            "打开",
            "访问",
            "浏览",
            "进入",
            "查看",
            "检查",
            "测试",
            "看看",
            "去",
            "open",
            "visit",
            "browse",
            "go to",
            "goto",
            "navigate",
        ];
        if !URL_VERBS.iter().any(|v| prefix_lower.contains(v)) {
            return None;
        }
        if ["发给", "发送给", "回复", "转发"].iter().any(|k| prefix.contains(k)) {
            return None;
        }
    }

    let after_url = &trimmed[url_pos..];
    let raw_token: String = after_url
        .chars()
        .take_while(|&c| {
            !c.is_whitespace()
                && !matches!(
                    c,
                    '"' | '\'' | '“' | '”' | '「' | '」' | '【' | '】' | '，' | '。' | '；'
                        | '！' | '？' | '）' | ')' | '>' | ']'
                )
                && (c as u32) < 0x2E80 // 遇到紧贴的中文字符（如 "https://example.com看看"）立即截断
        })
        .collect();
    let clean_url = raw_token
        .trim_end_matches(['.', ',', ';', ':', '!', '?'])
        .to_string();
    if clean_url.len() <= "https://a.b".len() || clean_url.chars().any(|c| c.is_control()) {
        return None;
    }

    let browser = if prefix_lower.contains("chrome") {
        Some("Google Chrome")
    } else if prefix_lower.contains("safari") {
        Some("Safari")
    } else if prefix_lower.contains("edge") {
        Some("Microsoft Edge")
    } else {
        None
    };

    Some((clean_url, browser))
}

/// 纯函数：判断一批动作是否需要执行帧差收敛等待。
/// 仅包含 `Wait` / `AssertWindow` / `Move` / `ReadClipboard` / `WriteClipboardImage` / `WriteClipboardFiles` / `FindRecentFiles` / `Remember` 时不会引发显著 UI 状态切换，跳过等待以提速。
pub fn batch_needs_frame_settle(actions: &[Action]) -> bool {
    actions.iter().any(|a| {
        !matches!(
            a,
            Action::Wait { .. }
                | Action::AssertWindow { .. }
                | Action::Move { .. }
                | Action::ReadClipboard
                | Action::WriteClipboardImage { .. }
                | Action::WriteClipboardFiles { .. }
                | Action::FindRecentFiles { .. }
                | Action::Remember { .. }
        )
    })
}

/// 纯函数：判断一批动作是否包含会对目标窗口发送真实点击/键鼠输入的动作。
fn batch_has_physical_input(actions: &[Action]) -> bool {
    actions.iter().any(|a| {
        matches!(
            a,
            Action::Click { .. }
                | Action::Drag { .. }
                | Action::TypeText { .. }
                | Action::PressKey { .. }
                | Action::RepeatKeys { .. }
                | Action::Scroll { .. }
        )
    })
}

/// 纯函数：计算动作批的规范化签名（用于死循环重复动作检测）。
pub fn actions_signature(actions: &[Action]) -> String {
    serde_json::to_string(actions).unwrap_or_default()
}

/// 纯函数：判断当前轮次是否允许尝试“纯 AX 树免截图”极速通道。
/// 仅在极速模式（`!human_mode`）、无解析失败、无停滞，且任务不涉及颜色/截图/UI 外观检查时启用。
pub fn can_try_ax_only_fast_path(
    task: &str,
    human_mode: bool,
    fullscreen: bool,
    last_parse_failed: bool,
    consecutive_stagnant_steps: usize,
) -> bool {
    if human_mode || fullscreen || last_parse_failed || consecutive_stagnant_steps > 0 {
        return false;
    }
    let lower = task.to_lowercase();
    const VISUAL_KEYWORDS: &[&str] = &[
        "图片",
        "截图",
        "看图",
        "颜色",
        "红",
        "绿",
        "蓝",
        "黄",
        "橙",
        "紫",
        "规范",
        "样式",
        "布局",
        "外观",
        "圆角",
        "图标",
        "image",
        "screenshot",
        "photo",
        "picture",
        "color",
        "visual",
        "layout",
        "style",
    ];
    !VISUAL_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

/// 纯函数：判断单窗口观测到的 AX 控件树是否已具备足够高密度的原生语义标签，可免传截图。
/// 排除浏览器与聊天自绘宿主，要求有效业务控件 >= 10 且带可读文本（title/value/description）占比 >= 85%。
pub fn is_ax_tree_self_sufficient(obs: &Observation) -> bool {
    if obs.is_fullscreen {
        return false;
    }
    let Some(ref app) = obs.app_name else {
        return false;
    };
    let app_lower = app.trim().to_lowercase();
    if app_lower.is_empty() {
        return false;
    }
    const EXCLUDED_APPS: &[&str] = &[
        "chrome",
        "safari",
        "edge",
        "msedge",
        "firefox",
        "arc",
        "brave",
        "opera",
        "wechat",
        "微信",
        "dingtalk",
        "钉钉",
        "feishu",
        "飞书",
        "lark",
        "wecom",
        "wxwork",
        "企业微信",
        "iterm",
        "terminal",
        "终端",
    ];
    if EXCLUDED_APPS.iter().any(|ex| app_lower.contains(ex)) {
        return false;
    }

    let mut meaningful_total = 0usize;
    let mut labeled_count = 0usize;
    for el in &obs.elements {
        // 排除 macOS 窗口左上角红/黄/绿 <=16x16 无标签窗口按钮
        if el.role == "AXButton" && el.bounds.width <= 16.0 && el.bounds.height <= 16.0 {
            continue;
        }
        meaningful_total += 1;
        if !el.title.trim().is_empty()
            || !el.value.trim().is_empty()
            || !el.description.trim().is_empty()
        {
            labeled_count += 1;
        }
    }

    meaningful_total >= 10 && labeled_count * 100 >= meaningful_total * 85
}

/// 纯函数：判断判断是否触发死循环自动熔断。
/// - 连续 3 轮以上画面无变化且连续重复发出相同动作序列（streak >= 2）
/// - 或连续 4 轮以上画面完全无任何变化
pub fn should_trip_loop_breaker(consecutive_stagnant: usize, repeated_action_streak: usize) -> bool {
    (consecutive_stagnant >= 3 && repeated_action_streak >= 2) || consecutive_stagnant >= 4
}

fn is_cancelled(flag: Option<&Arc<AtomicBool>>) -> bool {
    flag.map(|f| f.load(Ordering::SeqCst)).unwrap_or(false)
}

/// 单步进度回调类型别名。
pub type StepCallback = Arc<dyn Fn(&StepRecord) + Send + Sync>;

fn notify_step(cb: Option<&StepCallback>, rec: &StepRecord) {
    if let Some(f) = cb {
        f(rec);
    }
}

/// 真实 macOS 混合感知观测器（AX-First + screencapture + SoM）。
#[cfg(target_os = "macos")]
#[derive(Debug, Default)]
pub struct MacOsObserver;

#[cfg(target_os = "macos")]
impl MacOsObserver {
    /// 供 `snapshot` 子命令复用：执行单次观测，同时可选返回原图与 SoM JPEG。
    pub fn observe_full(
        app_filter: Option<&str>,
        fullscreen: bool,
        max_depth: usize,
        need_image: bool,
    ) -> Result<Observation, HarkError> {
        Self::observe_with_image_flags(app_filter, fullscreen, max_depth, need_image, need_image)
    }

    /// 并发感知观测（`screencapture` 截屏与 `AX` 树提取并行执行），按需编码原图/SoM JPEG。
    fn observe_with_image_flags(
        app_filter: Option<&str>,
        fullscreen: bool,
        max_depth: usize,
        need_raw_jpeg: bool,
        need_som_jpeg: bool,
    ) -> Result<Observation, HarkError> {
        struct TempPngGuard(PathBuf);
        impl Drop for TempPngGuard {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }

        let target_win = if fullscreen {
            None
        } else {
            state::find_target_window(app_filter)
        };
        let (region, has_overlay, allowed_rects) = if let Some(ref win) = target_win {
            let overlays = state::list_same_pid_overlay_windows(win.pid);
            let screen_bounds = state::main_screen_rect();
            let (r, ho) = state::compute_capture_region(win, &overlays, &screen_bounds);
            let allowed = state::collect_foreground_window_rects(win, &overlays);
            (r, ho, allowed)
        } else {
            (state::main_screen_rect(), false, Vec::new())
        };

        let need_capture = (need_raw_jpeg || need_som_jpeg) && state::check_screen_recording();
        let target_wid = target_win.as_ref().map(|w| w.id);

        // 并行执行：线程 A 进行 screencapture + image::open（RAII 自动清理临时 PNG），
        // 当前线程同步提取 AX 控件树，缩短每轮感知耗时。
        let (elements, raw_img_opt) = std::thread::scope(|s| {
            let cap_handle = if need_capture {
                Some(s.spawn(move || {
                    let nanos = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_nanos())
                        .unwrap_or(0);
                    let tmp_jpg = std::env::temp_dir()
                        .join(format!("harkdive-cap-{}-{nanos}.jpg", std::process::id()));
                    let _jpg_guard = TempPngGuard(tmp_jpg.clone());
                    let cap_res = if has_overlay {
                        screen::capture_rect_to_file(&region, &tmp_jpg)
                    } else {
                        screen::capture_to_file(target_wid, &tmp_jpg)
                    };
                    if cap_res.is_ok() {
                        image::open(&tmp_jpg).ok()
                    } else {
                        None
                    }
                }))
            } else {
                None
            };

            let elems = if let Some(ref win) = target_win {
                ax::extract_elements_for_pid_in_windows(
                    win.pid,
                    &region,
                    &allowed_rects,
                    max_depth,
                )
            } else if let Some(front) = state::frontmost_window() {
                let overlays = state::list_same_pid_overlay_windows(front.pid);
                let allowed = state::collect_foreground_window_rects(&front, &overlays);
                ax::extract_elements_for_pid_in_windows(front.pid, &region, &allowed, max_depth)
            } else {
                Vec::new()
            };

            let img = cap_handle.and_then(|h| h.join().ok().flatten());
            (elems, img)
        });

        let mut image_jpeg = None;
        let mut som_jpeg = None;
        let mut diff_thumb = None;
        let mut image_width = None;
        let mut image_height = None;

        if let Some(raw_img) = raw_img_opt {
            let menu_item_count = elements.iter().filter(|e| e.role == "AXMenuItem").count();
            // 检测到弹出层/右键菜单但缺少原生 AXMenuItem（常见于 Electron 自绘菜单），
            // 强制启用高清档与 100..900 坐标参考网格，避免点歪菜单项。
            let force_overlay_grid = has_overlay && menu_item_count < 2;
            let meaningful_ax = screen::count_meaningful_ax_elements(&elements);
            let (max_edge, quality) = if force_overlay_grid {
                (screen::DEFAULT_MAX_EDGE, screen::DEFAULT_JPEG_QUALITY)
            } else {
                screen::select_image_profile(meaningful_ax)
            };
            let resized = screen::resize_to_max_edge(&raw_img, max_edge);
            image_width = Some(resized.width());
            image_height = Some(resized.height());
            diff_thumb = Some(screen::make_diff_thumb(&resized));
            if need_raw_jpeg {
                image_jpeg = screen::encode_jpeg(&resized, quality).ok();
            }
            if need_som_jpeg {
                let som_img =
                    screen::draw_som_overlay_ex(&resized, &elements, force_overlay_grid);
                som_jpeg = screen::encode_jpeg(&som_img, quality).ok();
            }
        }

        Ok(Observation {
            timestamp: Utc::now().to_rfc3339(),
            app_name: target_win.as_ref().map(|w| w.owner_name.clone()),
            window_title: target_win.as_ref().map(|w| w.title.clone()),
            window_id: target_win.as_ref().map(|w| w.id),
            region,
            is_fullscreen: fullscreen || target_win.is_none(),
            elements,
            image_width,
            image_height,
            image_jpeg,
            som_jpeg,
            diff_thumb,
        })
    }
}

#[cfg(target_os = "macos")]
impl Observer for MacOsObserver {
    fn preflight(&self, idle_threshold: f64) -> Result<(), HarkError> {
        let mut missing = Vec::new();
        if !state::check_accessibility() {
            missing.push("Accessibility（辅助功能）");
        }
        if !state::check_screen_recording() {
            missing.push("Screen Recording（屏幕录制）");
        }
        if !missing.is_empty() {
            return Err(HarkError::PermissionDenied(format!(
                "缺少权限: {}，请在 系统设置 → 隐私与安全性 中授权 HarkDive.app",
                missing.join("、")
            )));
        }
        let sess = state::session_state();
        if sess.screen_locked || !sess.on_console {
            return Err(HarkError::ScreenLocked(format!(
                "locked={}, on_console={}",
                sess.screen_locked, sess.on_console
            )));
        }
        if idle_threshold > 0.0 {
            let idle = state::idle_seconds();
            if idle < idle_threshold {
                return Err(HarkError::UserActive {
                    idle,
                    threshold: idle_threshold,
                });
            }
        }
        Ok(())
    }

    fn observe(
        &self,
        app_filter: Option<&str>,
        fullscreen: bool,
        max_depth: usize,
        need_image: bool,
    ) -> Result<Observation, HarkError> {
        // 闭环推理仅需 SoM JPEG，跳过冗余的原图 JPEG 编码
        Self::observe_with_image_flags(app_filter, fullscreen, max_depth, false, need_image)
    }

    fn observe_step(
        &self,
        app_filter: Option<&str>,
        fullscreen: bool,
        max_depth: usize,
        allow_ax_only: bool,
    ) -> Result<Observation, HarkError> {
        if allow_ax_only {
            let fast_obs =
                Self::observe_with_image_flags(app_filter, fullscreen, max_depth, false, false)?;
            if is_ax_tree_self_sufficient(&fast_obs) {
                return Ok(fast_obs);
            }
        }
        Self::observe_with_image_flags(app_filter, fullscreen, max_depth, false, true)
    }

    fn assert_window(&self, app_filter: Option<&str>, contains: &str) -> Result<(), HarkError> {
        ax::assert_window_title(app_filter, contains).map(|_| ())
    }

    fn has_target_window(&self, app_filter: &str) -> bool {
        state::is_target_window_frontmost(app_filter)
    }

    fn visible_windows_summary(&self) -> Vec<String> {
        let mut out = Vec::new();
        for w in state::list_windows(true) {
            let entry = if w.title.is_empty() {
                format!("[{}]", w.owner_name)
            } else {
                format!("[{} | {}]", w.owner_name, w.title)
            };
            if !out.contains(&entry) {
                out.push(entry);
                if out.len() >= 12 {
                    break;
                }
            }
        }
        out
    }

    fn capture_thumb(&self, app_filter: Option<&str>, fullscreen: bool) -> Option<Vec<u8>> {
        if !state::check_screen_recording() {
            return None;
        }
        let wid = if fullscreen {
            None
        } else {
            state::find_target_window(app_filter).map(|w| w.id)
        };
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp_jpg = std::env::temp_dir()
            .join(format!("harkdive-thumb-{}-{nanos}.jpg", std::process::id()));
        let thumb = if screen::capture_to_file(wid, &tmp_jpg).is_ok() {
            image::open(&tmp_jpg)
                .ok()
                .map(|img| screen::make_diff_thumb(&img))
        } else {
            None
        };
        let _ = fs::remove_file(&tmp_jpg);
        thumb
    }
}

/// 真实 Windows 混合感知观测器（UI Automation + GDI 截屏 + SoM）。
#[cfg(target_os = "windows")]
#[derive(Debug, Default)]
pub struct WindowsObserver;

#[cfg(target_os = "windows")]
impl WindowsObserver {
    /// 供 `snapshot` 子命令复用：执行单次观测，同时可选返回原图与 SoM JPEG。
    pub fn observe_full(
        app_filter: Option<&str>,
        fullscreen: bool,
        max_depth: usize,
        need_image: bool,
    ) -> Result<Observation, HarkError> {
        Self::observe_with_image_flags(app_filter, fullscreen, max_depth, need_image, need_image)
    }

    fn observe_with_image_flags(
        app_filter: Option<&str>,
        fullscreen: bool,
        max_depth: usize,
        need_raw_jpeg: bool,
        need_som_jpeg: bool,
    ) -> Result<Observation, HarkError> {
        state::ensure_dpi_aware();
        let target_win = if fullscreen {
            None
        } else {
            state::find_target_window(app_filter)
        };
        let region = target_win
            .as_ref()
            .map(|w| w.bounds)
            .unwrap_or_else(state::main_screen_rect);
        let target_wid = target_win.as_ref().map(|w| w.id);
        let need_capture = (need_raw_jpeg || need_som_jpeg) && state::check_screen_recording();

        let (elements, raw_img_opt) = std::thread::scope(|s| {
            let cap_handle = if need_capture {
                Some(s.spawn(move || screen::capture_window_or_screen(target_wid).ok()))
            } else {
                None
            };
            let elems = ax::extract_elements_for_window(target_wid, &region, max_depth);
            let img = cap_handle.and_then(|h| h.join().ok().flatten());
            (elems, img)
        });

        let mut image_jpeg = None;
        let mut som_jpeg = None;
        let mut diff_thumb = None;
        let mut image_width = None;
        let mut image_height = None;

        if let Some(raw_img) = raw_img_opt {
            let meaningful_ax = screen::count_meaningful_ax_elements(&elements);
            let (max_edge, quality) = screen::select_image_profile(meaningful_ax);
            let resized = screen::resize_to_max_edge(&raw_img, max_edge);
            image_width = Some(resized.width());
            image_height = Some(resized.height());
            diff_thumb = Some(screen::make_diff_thumb(&resized));
            if need_raw_jpeg {
                image_jpeg = screen::encode_jpeg(&resized, quality).ok();
            }
            if need_som_jpeg {
                let som_img = screen::draw_som_overlay_ex(&resized, &elements, false);
                som_jpeg = screen::encode_jpeg(&som_img, quality).ok();
            }
        }

        Ok(Observation {
            timestamp: Utc::now().to_rfc3339(),
            app_name: target_win.as_ref().map(|w| w.owner_name.clone()),
            window_title: target_win.as_ref().map(|w| w.title.clone()),
            window_id: target_wid,
            region,
            is_fullscreen: fullscreen || target_win.is_none(),
            elements,
            image_width,
            image_height,
            image_jpeg,
            som_jpeg,
            diff_thumb,
        })
    }
}

#[cfg(target_os = "windows")]
impl Observer for WindowsObserver {
    fn preflight(&self, idle_threshold: f64) -> Result<(), HarkError> {
        let sess = state::session_state();
        if sess.screen_locked || !sess.on_console {
            return Err(HarkError::ScreenLocked(format!(
                "locked={}, on_console={}",
                sess.screen_locked, sess.on_console
            )));
        }
        if idle_threshold > 0.0 {
            let idle = state::idle_seconds();
            if idle < idle_threshold {
                return Err(HarkError::UserActive {
                    idle,
                    threshold: idle_threshold,
                });
            }
        }
        Ok(())
    }

    fn observe(
        &self,
        app_filter: Option<&str>,
        fullscreen: bool,
        max_depth: usize,
        need_image: bool,
    ) -> Result<Observation, HarkError> {
        Self::observe_with_image_flags(app_filter, fullscreen, max_depth, false, need_image)
    }

    fn observe_step(
        &self,
        app_filter: Option<&str>,
        fullscreen: bool,
        max_depth: usize,
        allow_ax_only: bool,
    ) -> Result<Observation, HarkError> {
        if allow_ax_only {
            let fast_obs =
                Self::observe_with_image_flags(app_filter, fullscreen, max_depth, false, false)?;
            if is_ax_tree_self_sufficient(&fast_obs) {
                return Ok(fast_obs);
            }
        }
        Self::observe_with_image_flags(app_filter, fullscreen, max_depth, false, true)
    }

    fn assert_window(&self, app_filter: Option<&str>, contains: &str) -> Result<(), HarkError> {
        ax::assert_window_title(app_filter, contains).map(|_| ())
    }

    fn has_target_window(&self, app_filter: &str) -> bool {
        state::is_target_window_frontmost(app_filter)
    }

    fn visible_windows_summary(&self) -> Vec<String> {
        let mut out = Vec::new();
        for w in state::list_windows(true) {
            let entry = if w.title.is_empty() {
                format!("[{}]", w.owner_name)
            } else {
                format!("[{} | {}]", w.owner_name, w.title)
            };
            if !out.contains(&entry) {
                out.push(entry);
                if out.len() >= 12 {
                    break;
                }
            }
        }
        out
    }

    fn capture_thumb(&self, app_filter: Option<&str>, fullscreen: bool) -> Option<Vec<u8>> {
        let wid = if fullscreen {
            None
        } else {
            state::find_target_window(app_filter).map(|w| w.id)
        };
        screen::capture_window_or_screen(wid)
            .ok()
            .map(|img| screen::make_diff_thumb(&img))
    }
}

#[cfg(target_os = "macos")]
pub type DefaultObserver = MacOsObserver;
#[cfg(target_os = "windows")]
pub type DefaultObserver = WindowsObserver;

/// 构造无截图的空白观测对象（供 `exec --dry-run` 等零权限场景使用）。
pub fn empty_observation() -> Observation {
    Observation {
        timestamp: Utc::now().to_rfc3339(),
        app_name: None,
        window_title: None,
        window_id: None,
        region: Rect::new(0.0, 0.0, 1440.0, 900.0),
        is_fullscreen: true,
        elements: Vec::new(),
        image_width: None,
        image_height: None,
        image_jpeg: None,
        som_jpeg: None,
        diff_thumb: None,
    }
}

/// `loop_runner` 运行参数。
#[derive(Clone)]
pub struct LoopConfig {
    pub task: String,
    pub app_filter: Option<String>,
    pub assert_window: Option<String>,
    pub fullscreen: bool,
    pub max_steps: usize,
    pub max_depth: usize,
    pub human_mode: bool,
    pub idle_threshold_secs: f64,
    pub dry_run: bool,
    pub frame_diff_threshold: f64,
    pub frame_settle_max_ms: u64,
    pub frame_settle_interval_ms: u64,
    pub save_trace: Option<PathBuf>,
    pub secrets: Vec<String>,
    pub cancel_flag: Option<Arc<AtomicBool>>,
    pub on_step: Option<StepCallback>,
}

impl fmt::Debug for LoopConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoopConfig")
            .field("task", &self.task)
            .field("app_filter", &self.app_filter)
            .field("assert_window", &self.assert_window)
            .field("fullscreen", &self.fullscreen)
            .field("max_steps", &self.max_steps)
            .field("dry_run", &self.dry_run)
            .finish()
    }
}

/// 单步内部长耗时动作（如 2048 高频连招）实时进度回调 `(step, status_summary)`。
pub type ProgressCallback = Arc<dyn Fn(usize, &str) + Send + Sync>;

/// 执行完整闭环。
pub async fn run_loop(
    cfg: &LoopConfig,
    router: &ProviderRouter,
    observer: &dyn Observer,
    input: &dyn InputController,
) -> RunResult {
    run_loop_with_progress(cfg, router, observer, input, None).await
}

/// 执行完整闭环并支持单步内高频子动作实时状态刷新。
pub async fn run_loop_with_progress(
    cfg: &LoopConfig,
    router: &ProviderRouter,
    observer: &dyn Observer,
    input: &dyn InputController,
    on_progress: Option<&ProgressCallback>,
) -> RunResult {
    let run_start = Instant::now();
    let mut steps = Vec::new();
    let mut history_lines = Vec::new();
    let mut total_usage: Option<TokenUsage> = None;

    if !cfg.dry_run {
        if let Err(err) = observer.preflight(cfg.idle_threshold_secs) {
            let code = err.exit_code();
            let msg = redact_secrets(&err.to_string(), &cfg.secrets);
            return RunResult {
                status: RunStatus::Aborted,
                exit_code: code.as_i32(),
                answer: None,
                error: Some(msg),
                steps_taken: 0,
                total_elapsed_ms: run_start.elapsed().as_millis() as u64,
                total_usage: None,
                dry_run: false,
                steps,
            };
        }
        if let Some(ref app) = cfg.app_filter {
            preactivate_target_app(
                app,
                observer,
                input,
                Duration::from_millis(80),
                Duration::from_millis(1200),
            );
        } else if let Some((url, browser_opt)) = infer_preactivate_url_from_task(&cfg.task) {
            if input.open_url(&url, browser_opt).is_ok() {
                std::thread::sleep(Duration::from_millis(550));
            }
        } else if let Some(inferred_app) = infer_preactivate_app_from_task(&cfg.task) {
            preactivate_target_app(
                inferred_app,
                observer,
                input,
                Duration::from_millis(80),
                Duration::from_millis(1200),
            );
        }
    }

    if let Some(ref trace_dir) = cfg.save_trace {
        let _ = fs::create_dir_all(trace_dir);
    }

    let system_prompt = build_system_prompt();
    // 仅记录初始剪贴板 changeCount 基线，绝不读取用户隐私旧内容
    let mut memory = SessionMemory::with_initial_clipboard(if cfg.dry_run {
        None
    } else {
        input.clipboard_change_count()
    });
    let mut last_parse_failed = false;
    let mut parse_failures_in_row = 0usize;
    let mut action_errors_in_row = 0usize;
    let mut needs_planner_rescue = false;
    let mut consecutive_stagnant_steps = 0usize;
    let mut last_action_sig: Option<String> = None;
    let mut repeated_action_streak = 0usize;
    let mut prev_thumb: Option<Vec<u8>> = None;
    let mut prev_elements_text: Option<String> = None;

    for step in 1..=cfg.max_steps.max(1) {
        if is_cancelled(cfg.cancel_flag.as_ref()) {
            return RunResult {
                status: RunStatus::Aborted,
                exit_code: ExitCode::SafetyAbort.as_i32(),
                answer: None,
                error: Some("任务已被外部取消".to_string()),
                steps_taken: steps.len(),
                total_elapsed_ms: run_start.elapsed().as_millis() as u64,
                total_usage,
                dry_run: cfg.dry_run,
                steps,
            };
        }

        let step_start = Instant::now();

        let try_ax_only = can_try_ax_only_fast_path(
            &cfg.task,
            cfg.human_mode,
            cfg.fullscreen,
            last_parse_failed,
            consecutive_stagnant_steps,
        );
        let obs = match observer.observe_step(
            cfg.app_filter.as_deref(),
            cfg.fullscreen,
            cfg.max_depth,
            try_ax_only,
        ) {
            Ok(o) => o,
            Err(err) => {
                let code = err.exit_code();
                let msg = redact_secrets(&err.to_string(), &cfg.secrets);
                return RunResult {
                    status: RunStatus::Failed,
                    exit_code: code.as_i32(),
                    answer: None,
                    error: Some(msg),
                    steps_taken: steps.len(),
                    total_elapsed_ms: run_start.elapsed().as_millis() as u64,
                    total_usage,
                    dry_run: cfg.dry_run,
                    steps,
                };
            }
        };

        let elements_text = ax::format_elements_for_prompt_filtered(
            &obs.elements,
            obs.window_title.as_deref(),
            &cfg.task,
            260,
        );
        let used_ax_only =
            try_ax_only && obs.diff_thumb.is_none() && obs.som_jpeg.is_none() && !obs.elements.is_empty();
        let ax_changed = match (&prev_elements_text, obs.elements.is_empty()) {
            (Some(prev_ax), false) => prev_ax != &elements_text,
            _ => false,
        };

        // 计算与上一轮观察之间的画面变化（融合全局 MAD + 局部显著像素块 + AX 树文本变化），更新连续停滞计数
        let mad_since_prev = match (&prev_thumb, &obs.diff_thumb) {
            (Some(prev), Some(curr)) => {
                let (m, frame_changed) =
                    screen::has_meaningful_frame_change(prev, curr, cfg.frame_diff_threshold);
                if frame_changed || ax_changed {
                    consecutive_stagnant_steps = 0;
                } else {
                    consecutive_stagnant_steps += 1;
                }
                Some(m)
            }
            _ if used_ax_only => {
                if let Some(ref prev_ax) = prev_elements_text {
                    if prev_ax == &elements_text {
                        consecutive_stagnant_steps += 1;
                    } else {
                        consecutive_stagnant_steps = 0;
                    }
                }
                None
            }
            _ => None,
        };
        prev_thumb = obs.diff_thumb.clone();
        prev_elements_text = if obs.elements.is_empty() {
            None
        } else {
            Some(elements_text.clone())
        };
        let visible_windows = if cfg.app_filter.is_none() {
            observer.visible_windows_summary()
        } else {
            Vec::new()
        };
        let memory_block = memory.format_for_prompt();
        let user_prompt = build_user_prompt_with_context(
            &cfg.task,
            step,
            cfg.max_steps,
            obs.app_name.as_deref(),
            obs.window_title.as_deref(),
            &elements_text,
            &history_lines,
            cfg.assert_window.as_deref(),
            &visible_windows,
            memory_block.as_deref(),
        );

        let req = ModelRequest {
            task: cfg.task.clone(),
            system_prompt: system_prompt.clone(),
            user_prompt,
            image_jpeg: obs.som_jpeg.clone().or_else(|| obs.image_jpeg.clone()),
            step,
        };

        let route_ctx = StepRouteContext {
            task: &cfg.task,
            app_filter: cfg.app_filter.as_deref(),
            step,
            last_parse_failed,
            consecutive_stagnant_steps,
            needs_planner_rescue,
        };
        let (provider_name, model_name, route_reason, model_res) =
            router.complete_step_dual(&route_ctx, &req).await;

        let (raw_output, step_usage) = match model_res {
            Ok(resp) => {
                let u = resp.usage.filter(|x| !x.is_zero());
                if let Some(ref usage_val) = u {
                    total_usage
                        .get_or_insert_with(TokenUsage::default)
                        .accumulate(usage_val);
                }
                (resp.text, u)
            }
            Err(err) => {
                let msg = redact_secrets(&err.to_string(), &cfg.secrets);
                steps.push(StepRecord {
                    step,
                    provider: provider_name,
                    model: model_name,
                    route_reason: route_reason.to_string(),
                    thought: String::new(),
                    actions: Vec::new(),
                    action_results: Vec::new(),
                    mad_diff: mad_since_prev,
                    elapsed_ms: step_start.elapsed().as_millis() as u64,
                    usage: None,
                    error: Some(msg.clone()),
                });
                notify_step(cfg.on_step.as_ref(), steps.last().unwrap());
                save_step_trace(cfg, step, &obs, steps.last().unwrap());
                return RunResult {
                    status: RunStatus::Failed,
                    exit_code: ExitCode::Error.as_i32(),
                    answer: None,
                    error: Some(msg),
                    steps_taken: steps.len(),
                    total_elapsed_ms: run_start.elapsed().as_millis() as u64,
                    total_usage,
                    dry_run: cfg.dry_run,
                    steps,
                };
            }
        };

        if is_cancelled(cfg.cancel_flag.as_ref()) {
            return RunResult {
                status: RunStatus::Aborted,
                exit_code: ExitCode::SafetyAbort.as_i32(),
                answer: None,
                error: Some("任务已被外部取消".to_string()),
                steps_taken: steps.len(),
                total_elapsed_ms: run_start.elapsed().as_millis() as u64,
                total_usage,
                dry_run: cfg.dry_run,
                steps,
            };
        }

        let batch = match parse_action_batch(&raw_output) {
            Ok(b) => {
                last_parse_failed = false;
                parse_failures_in_row = 0;
                b
            }
            Err(err) => {
                last_parse_failed = true;
                parse_failures_in_row += 1;
                let msg = redact_secrets(&err.to_string(), &cfg.secrets);
                steps.push(StepRecord {
                    step,
                    provider: provider_name,
                    model: model_name,
                    route_reason: route_reason.to_string(),
                    thought: String::new(),
                    actions: Vec::new(),
                    action_results: Vec::new(),
                    mad_diff: mad_since_prev,
                    elapsed_ms: step_start.elapsed().as_millis() as u64,
                    usage: step_usage.clone(),
                    error: Some(msg.clone()),
                });
                notify_step(cfg.on_step.as_ref(), steps.last().unwrap());
                save_step_trace(cfg, step, &obs, steps.last().unwrap());
                if parse_failures_in_row >= 2 {
                    return RunResult {
                        status: RunStatus::Failed,
                        exit_code: ExitCode::Error.as_i32(),
                        answer: None,
                        error: Some(format!("连续解析动作失败: {msg}")),
                        steps_taken: steps.len(),
                        total_elapsed_ms: run_start.elapsed().as_millis() as u64,
                        total_usage,
                        dry_run: cfg.dry_run,
                        steps,
                    };
                }
                history_lines.push(format!("第 {step} 步输出 JSON 无效，请严格遵守 schema。"));
                continue;
            }
        };

        if is_cancelled(cfg.cancel_flag.as_ref()) {
            return RunResult {
                status: RunStatus::Aborted,
                exit_code: ExitCode::SafetyAbort.as_i32(),
                answer: None,
                error: Some("任务已被外部取消".to_string()),
                steps_taken: steps.len(),
                total_elapsed_ms: run_start.elapsed().as_millis() as u64,
                total_usage,
                dry_run: cfg.dry_run,
                steps,
            };
        }

        let mut logs: Vec<ActionLog> = Vec::new();
        let exec_opts = ExecOptions {
            app_filter: cfg.app_filter.as_deref(),
            assert_window: cfg.assert_window.as_deref(),
            human_mode: cfg.human_mode,
            dry_run: cfg.dry_run,
        };
        // 若模型思考期间目标窗口被切到后台，执行物理点击/输入前自动将其重新置顶聚焦
        if !cfg.dry_run && batch_has_physical_input(&batch.actions) {
            if let Some(ref app) = cfg.app_filter {
                preactivate_target_app(
                    app,
                    observer,
                    input,
                    Duration::from_millis(60),
                    Duration::from_millis(600),
                );
            }
        }
        let step_progress_fn = on_progress.map(|cb| {
            let cb = Arc::clone(cb);
            move |msg: &str| {
                cb(step, msg);
            }
        });
        let outcome = execute_batch_with_progress(
            &batch.actions,
            &obs,
            input,
            &exec_opts,
            |af, sub| observer.assert_window(af, sub),
            BatchExecState {
                memory: &mut memory,
                logs: &mut logs,
                on_progress: step_progress_fn
                    .as_ref()
                    .map(|f| f as &(dyn Fn(&str) + Send + Sync)),
            },
        );

        match outcome {
            Ok(BatchOutcome::Done { answer }) => {
                let clean_answer = redact_secrets(&answer, &cfg.secrets);
                let action_results: Vec<String> = logs
                    .iter()
                    .map(|l| redact_secrets(&l.resolved, &cfg.secrets))
                    .collect();
                steps.push(StepRecord {
                    step,
                    provider: provider_name,
                    model: model_name,
                    route_reason: route_reason.to_string(),
                    thought: redact_secrets(&batch.thought, &cfg.secrets),
                    actions: batch.actions.clone(),
                    action_results,
                    mad_diff: mad_since_prev,
                    elapsed_ms: step_start.elapsed().as_millis() as u64,
                    usage: step_usage.clone(),
                    error: None,
                });
                notify_step(cfg.on_step.as_ref(), steps.last().unwrap());
                save_step_trace(cfg, step, &obs, steps.last().unwrap());
                return RunResult {
                    status: if cfg.dry_run {
                        RunStatus::DryRun
                    } else {
                        RunStatus::Done
                    },
                    exit_code: ExitCode::Ok.as_i32(),
                    answer: Some(clean_answer),
                    error: None,
                    steps_taken: steps.len(),
                    total_elapsed_ms: run_start.elapsed().as_millis() as u64,
                    total_usage,
                    dry_run: cfg.dry_run,
                    steps,
                };
            }
            Ok(BatchOutcome::Failed { reason }) => {
                let clean_reason = redact_secrets(&reason, &cfg.secrets);
                let action_results: Vec<String> = logs
                    .iter()
                    .map(|l| redact_secrets(&l.resolved, &cfg.secrets))
                    .collect();
                steps.push(StepRecord {
                    step,
                    provider: provider_name,
                    model: model_name,
                    route_reason: route_reason.to_string(),
                    thought: redact_secrets(&batch.thought, &cfg.secrets),
                    actions: batch.actions.clone(),
                    action_results,
                    mad_diff: mad_since_prev,
                    elapsed_ms: step_start.elapsed().as_millis() as u64,
                    usage: step_usage.clone(),
                    error: Some(clean_reason.clone()),
                });
                notify_step(cfg.on_step.as_ref(), steps.last().unwrap());
                save_step_trace(cfg, step, &obs, steps.last().unwrap());
                return RunResult {
                    status: RunStatus::Failed,
                    exit_code: ExitCode::Error.as_i32(),
                    answer: None,
                    error: Some(clean_reason),
                    steps_taken: steps.len(),
                    total_elapsed_ms: run_start.elapsed().as_millis() as u64,
                    total_usage,
                    dry_run: cfg.dry_run,
                    steps,
                };
            }
            Ok(BatchOutcome::Continue) => {
                action_errors_in_row = 0;
                let sig = actions_signature(&batch.actions);
                if last_action_sig.as_deref() == Some(sig.as_str()) {
                    repeated_action_streak += 1;
                } else {
                    last_action_sig = Some(sig);
                    repeated_action_streak = 0;
                }

                let summary: Vec<String> = logs.iter().map(|l| l.resolved.clone()).collect();
                needs_planner_rescue = logs
                    .iter()
                    .any(|l| l.resolved.contains("reason=stall_yield_for_planner"));
                let game_or_loop_finished = logs.iter().any(|l| {
                    l.resolved.contains("reason=stop_text:")
                        || l.resolved.contains("reason=game_over")
                        || l.resolved.contains("reason=no_more_moves")
                });
                if needs_planner_rescue {
                    history_lines.push(format!(
                        "第 {step} 步: {} [双核协同提示：安全方向均已锁死，已暂停盲按并切换思考 Agent 救场——请观察当前盘面数字分布走出解围步，修好阵型后可继续下一段 repeat_keys]",
                        summary.join("; ")
                    ));
                } else if game_or_loop_finished {
                    history_lines.push(format!(
                        "第 {step} 步: {} [系统完成提示：本轮高频循环已达成目标或单局结束，除非用户原始任务明确要求重开下一局，否则本轮必须立即输出 done 汇报当前最终结果，严禁擅自点击 Play Again 重开！]",
                        summary.join("; ")
                    ));
                } else {
                    history_lines.push(format!("第 {step} 步: {}", summary.join("; ")));
                }
                if history_lines.len() > 14 {
                    history_lines.remove(0);
                }

                // 若非 dry-run、配置了帧差结算且动作批会引起画面变化，等待 UI 画面收敛：
                // 极速模式（!human_mode）下仅做 120ms 轻量渲染缓冲，跳过多次截屏轮询以最大化速度。
                let settle_mad = if !cfg.dry_run
                    && cfg.frame_settle_max_ms > 0
                    && batch_needs_frame_settle(&batch.actions)
                {
                    if !cfg.human_mode {
                        if !matches!(batch.actions.last(), Some(Action::Wait { .. })) {
                            std::thread::sleep(Duration::from_millis(120));
                        }
                        None
                    } else {
                        wait_for_frame_settle(cfg, observer)
                    }
                } else {
                    None
                };

                let tripped =
                    should_trip_loop_breaker(consecutive_stagnant_steps, repeated_action_streak);
                let trip_msg = "检测到连续多轮界面停滞且操作无效，已自动熔断中止".to_string();

                let action_results: Vec<String> = logs
                    .iter()
                    .map(|l| redact_secrets(&l.resolved, &cfg.secrets))
                    .collect();
                steps.push(StepRecord {
                    step,
                    provider: provider_name,
                    model: model_name,
                    route_reason: route_reason.to_string(),
                    thought: redact_secrets(&batch.thought, &cfg.secrets),
                    actions: batch.actions.clone(),
                    action_results,
                    mad_diff: mad_since_prev.or(settle_mad),
                    elapsed_ms: step_start.elapsed().as_millis() as u64,
                    usage: step_usage.clone(),
                    error: if tripped {
                        Some(trip_msg.clone())
                    } else {
                        None
                    },
                });
                notify_step(cfg.on_step.as_ref(), steps.last().unwrap());
                save_step_trace(cfg, step, &obs, steps.last().unwrap());

                if tripped {
                    return RunResult {
                        status: RunStatus::Failed,
                        exit_code: ExitCode::Error.as_i32(),
                        answer: None,
                        error: Some(trip_msg),
                        steps_taken: steps.len(),
                        total_elapsed_ms: run_start.elapsed().as_millis() as u64,
                        total_usage,
                        dry_run: cfg.dry_run,
                        steps,
                    };
                }
            }
            Err(err) => {
                let is_recoverable_input_err = matches!(err, HarkError::InvalidInput(_));
                let code = err.exit_code();
                let clean_err = redact_secrets(&err.to_string(), &cfg.secrets);
                let action_results: Vec<String> = logs
                    .iter()
                    .map(|l| redact_secrets(&l.resolved, &cfg.secrets))
                    .collect();
                steps.push(StepRecord {
                    step,
                    provider: provider_name,
                    model: model_name,
                    route_reason: route_reason.to_string(),
                    thought: redact_secrets(&batch.thought, &cfg.secrets),
                    actions: batch.actions.clone(),
                    action_results,
                    mad_diff: mad_since_prev,
                    elapsed_ms: step_start.elapsed().as_millis() as u64,
                    usage: step_usage,
                    error: Some(clean_err.clone()),
                });
                notify_step(cfg.on_step.as_ref(), steps.last().unwrap());
                save_step_trace(cfg, step, &obs, steps.last().unwrap());

                if is_recoverable_input_err {
                    action_errors_in_row += 1;
                    last_parse_failed = true;
                    if action_errors_in_row < 2 && step < cfg.max_steps.max(1) {
                        history_lines.push(format!(
                            "第 {step} 步动作参数错误（请改用标准按键名或最新可见 @eN 重试）: {clean_err}"
                        ));
                        if history_lines.len() > 14 {
                            history_lines.remove(0);
                        }
                        continue;
                    }
                    return RunResult {
                        status: RunStatus::Failed,
                        exit_code: ExitCode::Error.as_i32(),
                        answer: None,
                        error: Some(clean_err),
                        steps_taken: steps.len(),
                        total_elapsed_ms: run_start.elapsed().as_millis() as u64,
                        total_usage,
                        dry_run: cfg.dry_run,
                        steps,
                    };
                }

                return RunResult {
                    status: RunStatus::Aborted,
                    exit_code: code.as_i32(),
                    answer: None,
                    error: Some(clean_err),
                    steps_taken: steps.len(),
                    total_elapsed_ms: run_start.elapsed().as_millis() as u64,
                    total_usage,
                    dry_run: cfg.dry_run,
                    steps,
                };
            }
        }
    }

    RunResult {
        status: RunStatus::MaxSteps,
        exit_code: ExitCode::Error.as_i32(),
        answer: None,
        error: Some(format!("已达到最大步数限制 ({})", cfg.max_steps)),
        steps_taken: steps.len(),
        total_elapsed_ms: run_start.elapsed().as_millis() as u64,
        total_usage,
        dry_run: cfg.dry_run,
        steps,
    }
}

fn wait_for_frame_settle(cfg: &LoopConfig, observer: &dyn Observer) -> Option<f64> {
    let start = Instant::now();
    let interval = Duration::from_millis(cfg.frame_settle_interval_ms.max(40));
    let max_wait = Duration::from_millis(cfg.frame_settle_max_ms);
    let mut checker = FrameStability::new(cfg.frame_diff_threshold, 2);

    let mut last_thumb = observer.capture_thumb(cfg.app_filter.as_deref(), cfg.fullscreen)?;

    while start.elapsed() < max_wait {
        std::thread::sleep(interval);
        let next_thumb = observer.capture_thumb(cfg.app_filter.as_deref(), cfg.fullscreen)?;
        let mad = screen::compute_mad_bytes(&last_thumb, &next_thumb);
        last_thumb = next_thumb;
        if checker.update(mad) {
            return Some(mad);
        }
    }
    Some(checker.last_mad())
}

fn save_step_trace(cfg: &LoopConfig, step: usize, obs: &Observation, record: &StepRecord) {
    let Some(ref dir) = cfg.save_trace else {
        return;
    };
    if let Ok(json_bytes) = serde_json::to_vec_pretty(record) {
        let raw = String::from_utf8_lossy(&json_bytes);
        let clean = redact_secrets(&raw, &cfg.secrets);
        let _ = write_private_file(&dir.join(format!("step-{step:02}.json")), clean.as_bytes());
    }
    if let Some(ref jpg) = obs.som_jpeg {
        let _ = write_private_file(&dir.join(format!("step-{step:02}-som.jpg")), jpg);
    } else if let Some(ref jpg) = obs.image_jpeg {
        let _ = write_private_file(&dir.join(format!("step-{step:02}.jpg")), jpg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Target;

    #[test]
    fn test_batch_needs_frame_settle() {
        let passive = vec![
            Action::AssertWindow {
                contains: "Finder".to_string(),
            },
            Action::Move {
                target: Target::Norm { norm: [500.0, 500.0] },
            },
            Action::Wait { ms: 100 },
            Action::ReadClipboard,
            Action::FindRecentFiles {
                minutes: 10,
                query: None,
            },
            Action::Remember {
                key: "k".to_string(),
                value: "v".to_string(),
            },
        ];
        assert!(!batch_needs_frame_settle(&passive));
        assert!(!batch_needs_frame_settle(&[]));

        let mut with_click = passive.clone();
        with_click.push(Action::Click {
            target: Target::Ref {
                ref_id: "@e1".to_string(),
            },
            button: crate::types::MouseButton::Left,
            count: 1,
        });
        assert!(batch_needs_frame_settle(&with_click));

        assert!(batch_needs_frame_settle(&[Action::TypeText {
            text: "hi".to_string(),
            submit: false,
        }]));
        assert!(batch_needs_frame_settle(&[Action::Scroll {
            target: None,
            dx: 0,
            dy: -120,
        }]));
    }

    #[test]
    fn test_preactivate_target_app_opens_only_when_missing_and_polls_early() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct FakeObs {
            checks: AtomicUsize,
            ready_at_check: usize,
        }
        impl Observer for FakeObs {
            fn preflight(&self, _idle_threshold: f64) -> Result<(), HarkError> {
                Ok(())
            }
            fn observe(
                &self,
                _app_filter: Option<&str>,
                _fullscreen: bool,
                _max_depth: usize,
                _need_image: bool,
            ) -> Result<Observation, HarkError> {
                Ok(empty_observation())
            }
            fn assert_window(&self, _app_filter: Option<&str>, _contains: &str) -> Result<(), HarkError> {
                Ok(())
            }
            fn has_target_window(&self, _app_filter: &str) -> bool {
                let n = self.checks.fetch_add(1, Ordering::SeqCst) + 1;
                n >= self.ready_at_check
            }
        }

        struct CountInput(AtomicUsize);
        impl InputController for CountInput {
            fn open_app(&self, _name: &str) -> Result<(), HarkError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            fn move_mouse(&self, _to: (f64, f64), _h: bool) -> Result<(), HarkError> {
                Ok(())
            }
            fn click(&self, _at: (f64, f64), _b: crate::types::MouseButton, _c: u32, _h: bool) -> Result<(), HarkError> {
                Ok(())
            }
            fn drag(&self, _f: (f64, f64), _t: (f64, f64), _h: bool) -> Result<(), HarkError> {
                Ok(())
            }
            fn type_text(&self, _t: &str, _s: bool, _h: bool) -> Result<(), HarkError> {
                Ok(())
            }
            fn press_key(&self, _k: &[String], _h: bool) -> Result<(), HarkError> {
                Ok(())
            }
            fn scroll(&self, _at: (f64, f64), _dx: i32, _dy: i32, _h: bool) -> Result<(), HarkError> {
                Ok(())
            }
        }

        // 1. 窗口尚未存在，第 3 次检查出现：触发 1 次 open_app 并提前返回 true
        let obs_missing = FakeObs {
            checks: AtomicUsize::new(0),
            ready_at_check: 3,
        };
        let input1 = CountInput(AtomicUsize::new(0));
        let started = preactivate_target_app(
            "Calculator",
            &obs_missing,
            &input1,
            Duration::from_millis(5),
            Duration::from_millis(500),
        );
        assert!(started);
        assert_eq!(input1.0.load(Ordering::SeqCst), 1);
        assert_eq!(obs_missing.checks.load(Ordering::SeqCst), 3);

        // 2. 窗口已存在：不触发 open_app，返回 false
        let obs_present = FakeObs {
            checks: AtomicUsize::new(0),
            ready_at_check: 1,
        };
        let input2 = CountInput(AtomicUsize::new(0));
        let started2 = preactivate_target_app(
            "Calculator",
            &obs_present,
            &input2,
            Duration::from_millis(5),
            Duration::from_millis(500),
        );
        assert!(!started2);
        assert_eq!(input2.0.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn test_run_loop_dry_run_skips_preactivate() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use crate::provider::{BoxFuture, ModelProvider};

        struct MissingObs;
        impl Observer for MissingObs {
            fn preflight(&self, _idle_threshold: f64) -> Result<(), HarkError> {
                Ok(())
            }
            fn observe(
                &self,
                _app_filter: Option<&str>,
                _fullscreen: bool,
                _max_depth: usize,
                _need_image: bool,
            ) -> Result<Observation, HarkError> {
                Ok(empty_observation())
            }
            fn assert_window(&self, _app_filter: Option<&str>, _contains: &str) -> Result<(), HarkError> {
                Ok(())
            }
            fn has_target_window(&self, _app_filter: &str) -> bool {
                false
            }
        }

        struct CountInput(AtomicUsize);
        impl InputController for CountInput {
            fn open_app(&self, _name: &str) -> Result<(), HarkError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            fn move_mouse(&self, _to: (f64, f64), _h: bool) -> Result<(), HarkError> {
                Ok(())
            }
            fn click(&self, _at: (f64, f64), _b: crate::types::MouseButton, _c: u32, _h: bool) -> Result<(), HarkError> {
                Ok(())
            }
            fn drag(&self, _f: (f64, f64), _t: (f64, f64), _h: bool) -> Result<(), HarkError> {
                Ok(())
            }
            fn type_text(&self, _t: &str, _s: bool, _h: bool) -> Result<(), HarkError> {
                Ok(())
            }
            fn press_key(&self, _k: &[String], _h: bool) -> Result<(), HarkError> {
                Ok(())
            }
            fn scroll(&self, _at: (f64, f64), _dx: i32, _dy: i32, _h: bool) -> Result<(), HarkError> {
                Ok(())
            }
        }

        struct DoneProvider;
        impl ModelProvider for DoneProvider {
            fn name(&self) -> &str {
                "done"
            }
            fn model(&self) -> &str {
                "done"
            }
            fn complete<'a>(&'a self, _req: &'a ModelRequest) -> BoxFuture<'a, Result<String, HarkError>> {
                Box::pin(async { Ok(r#"{"thought":"ok","actions":[{"type":"done","answer":"dry"}]}"#.to_string()) })
            }
        }

        let cfg = LoopConfig {
            task: "dry".to_string(),
            app_filter: Some("Calculator".to_string()),
            assert_window: None,
            fullscreen: false,
            max_steps: 2,
            max_depth: 4,
            human_mode: false,
            idle_threshold_secs: 0.0,
            dry_run: true,
            frame_diff_threshold: 1.5,
            frame_settle_max_ms: 0,
            frame_settle_interval_ms: 50,
            save_trace: None,
            secrets: Vec::new(),
            cancel_flag: None,
            on_step: None,
        };
        let router = ProviderRouter::new(Arc::new(DoneProvider), None);
        let input = CountInput(AtomicUsize::new(0));
        let res = run_loop(&cfg, &router, &MissingObs, &input).await;
        assert_eq!(res.status, RunStatus::DryRun);
        assert_eq!(input.0.load(Ordering::SeqCst), 0, "dry_run 绝不能触发预激活 open_app");
    }

    #[test]
    fn test_should_trip_loop_breaker() {
        assert!(!should_trip_loop_breaker(0, 0));
        assert!(!should_trip_loop_breaker(2, 5));
        assert!(!should_trip_loop_breaker(3, 1));
        assert!(should_trip_loop_breaker(3, 2));
        assert!(should_trip_loop_breaker(4, 0));
    }

    #[tokio::test]
    async fn test_loop_breaker_and_on_step_callback() {
        use std::sync::Mutex;
        use crate::provider::{BoxFuture, ModelProvider};

        struct StagnantObs;
        impl Observer for StagnantObs {
            fn preflight(&self, _idle_threshold: f64) -> Result<(), HarkError> { Ok(()) }
            fn observe(&self, _a: Option<&str>, _f: bool, _d: usize, _i: bool) -> Result<Observation, HarkError> {
                let mut o = empty_observation();
                o.diff_thumb = Some(vec![42u8; 64]);
                Ok(o)
            }
            fn assert_window(&self, _a: Option<&str>, _c: &str) -> Result<(), HarkError> { Ok(()) }
        }
        struct NoopInput;
        impl InputController for NoopInput {
            fn open_app(&self, _name: &str) -> Result<(), HarkError> { Ok(()) }
            fn move_mouse(&self, _to: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn click(&self, _at: (f64, f64), _b: crate::types::MouseButton, _c: u32, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn drag(&self, _f: (f64, f64), _t: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn type_text(&self, _t: &str, _s: bool, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn press_key(&self, _k: &[String], _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn scroll(&self, _at: (f64, f64), _dx: i32, _dy: i32, _h: bool) -> Result<(), HarkError> { Ok(()) }
        }
        struct RepeatProvider;
        impl ModelProvider for RepeatProvider {
            fn name(&self) -> &str { "rep" }
            fn model(&self) -> &str { "rep" }
            fn complete<'a>(&'a self, _req: &'a ModelRequest) -> BoxFuture<'a, Result<String, HarkError>> {
                Box::pin(async {
                    Ok(r#"{"thought":"retry","actions":[{"type":"wait","ms":1}]}"#.to_string())
                })
            }
        }

        let seen_steps = Arc::new(Mutex::new(Vec::new()));
        let seen_cb = Arc::clone(&seen_steps);
        let cfg = LoopConfig {
            task: "stagnant".to_string(),
            app_filter: None,
            assert_window: None,
            fullscreen: true,
            max_steps: 10,
            max_depth: 4,
            human_mode: false,
            idle_threshold_secs: 0.0,
            dry_run: true,
            frame_diff_threshold: 1.5,
            frame_settle_max_ms: 0,
            frame_settle_interval_ms: 50,
            save_trace: None,
            secrets: Vec::new(),
            cancel_flag: None,
            on_step: Some(Arc::new(move |rec| {
                seen_cb.lock().unwrap().push(rec.step);
            })),
        };
        let router = ProviderRouter::new(Arc::new(RepeatProvider), None);
        let res = run_loop(&cfg, &router, &StagnantObs, &NoopInput).await;
        assert_eq!(res.status, RunStatus::Failed);
        assert_eq!(res.exit_code, ExitCode::Error.as_i32());
        assert!(res.error.as_deref().unwrap_or("").contains("自动熔断"));
        assert_eq!(res.steps_taken, 4);
        assert_eq!(*seen_steps.lock().unwrap(), vec![1, 2, 3, 4]);
    }

    #[tokio::test]
    async fn test_cancel_flag_aborts_immediately_with_exit_5() {
        use crate::provider::{BoxFuture, ModelProvider};

        struct DummyObs;
        impl Observer for DummyObs {
            fn preflight(&self, _idle_threshold: f64) -> Result<(), HarkError> { Ok(()) }
            fn observe(&self, _a: Option<&str>, _f: bool, _d: usize, _i: bool) -> Result<Observation, HarkError> {
                Ok(empty_observation())
            }
            fn assert_window(&self, _a: Option<&str>, _c: &str) -> Result<(), HarkError> { Ok(()) }
        }
        struct NoopInput;
        impl InputController for NoopInput {
            fn open_app(&self, _name: &str) -> Result<(), HarkError> { Ok(()) }
            fn move_mouse(&self, _to: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn click(&self, _at: (f64, f64), _b: crate::types::MouseButton, _c: u32, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn drag(&self, _f: (f64, f64), _t: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn type_text(&self, _t: &str, _s: bool, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn press_key(&self, _k: &[String], _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn scroll(&self, _at: (f64, f64), _dx: i32, _dy: i32, _h: bool) -> Result<(), HarkError> { Ok(()) }
        }
        struct NeverCalledProvider;
        impl ModelProvider for NeverCalledProvider {
            fn name(&self) -> &str { "never" }
            fn model(&self) -> &str { "never" }
            fn complete<'a>(&'a self, _req: &'a ModelRequest) -> BoxFuture<'a, Result<String, HarkError>> {
                panic!("取消后不应再调用模型");
            }
        }

        let flag = Arc::new(AtomicBool::new(true));
        let cfg = LoopConfig {
            task: "cancel".to_string(),
            app_filter: None,
            assert_window: None,
            fullscreen: true,
            max_steps: 5,
            max_depth: 4,
            human_mode: false,
            idle_threshold_secs: 0.0,
            dry_run: true,
            frame_diff_threshold: 1.5,
            frame_settle_max_ms: 0,
            frame_settle_interval_ms: 50,
            save_trace: None,
            secrets: Vec::new(),
            cancel_flag: Some(flag),
            on_step: None,
        };
        let router = ProviderRouter::new(Arc::new(NeverCalledProvider), None);
        let res = run_loop(&cfg, &router, &DummyObs, &NoopInput).await;
        assert_eq!(res.status, RunStatus::Aborted);
        assert_eq!(res.exit_code, 5);
        assert_eq!(res.error.as_deref(), Some("任务已被外部取消"));
    }

    #[tokio::test]
    async fn test_cross_step_clipboard_memory_and_focus_window() {
        use std::sync::Mutex;
        use crate::platform::clipboard::{ClipboardKind, ClipboardSnapshot};
        use crate::provider::{BoxFuture, ModelProvider};

        struct MultiWinObs;
        impl Observer for MultiWinObs {
            fn preflight(&self, _idle_threshold: f64) -> Result<(), HarkError> { Ok(()) }
            fn observe(&self, _a: Option<&str>, _f: bool, _d: usize, _i: bool) -> Result<Observation, HarkError> {
                Ok(empty_observation())
            }
            fn assert_window(&self, _a: Option<&str>, _c: &str) -> Result<(), HarkError> { Ok(()) }
            fn visible_windows_summary(&self) -> Vec<String> {
                vec![
                    "[DingTalk | 张三]".to_string(),
                    "[iTerm2 | 红色root]".to_string(),
                ]
            }
        }

        struct FakeTransferInput {
            focused: Mutex<Vec<(String, Option<String>)>>,
        }
        impl InputController for FakeTransferInput {
            fn open_app(&self, _name: &str) -> Result<(), HarkError> { Ok(()) }
            fn move_mouse(&self, _to: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn click(&self, _at: (f64, f64), _b: crate::types::MouseButton, _c: u32, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn drag(&self, _f: (f64, f64), _t: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn type_text(&self, _t: &str, _s: bool, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn press_key(&self, _k: &[String], _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn scroll(&self, _at: (f64, f64), _dx: i32, _dy: i32, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn clipboard_change_count(&self) -> Option<i64> { Some(100) }
            fn read_clipboard(&self) -> Result<ClipboardSnapshot, HarkError> {
                Ok(ClipboardSnapshot {
                    change_count: 101,
                    kind: ClipboardKind::Image,
                    text: None,
                    image_path: Some("/tmp/harkdive-test-shot.png".to_string()),
                    image_size: Some((1024, 768)),
                    file_paths: Vec::new(),
                })
            }
            fn focus_window(
                &self,
                app: &str,
                title_contains: Option<&str>,
            ) -> Result<crate::platform::ax::FocusWindowOutcome, HarkError> {
                self.focused
                    .lock()
                    .unwrap()
                    .push((app.to_string(), title_contains.map(String::from)));
                Ok(crate::platform::ax::FocusWindowOutcome {
                    matched: true,
                    message: format!("已置顶窗口 [{app} | {}]", title_contains.unwrap_or("")),
                })
            }
        }

        struct ScriptedProvider {
            prompts: Arc<Mutex<Vec<String>>>,
        }
        impl ModelProvider for ScriptedProvider {
            fn name(&self) -> &str { "scripted" }
            fn model(&self) -> &str { "scripted" }
            fn complete<'a>(&'a self, req: &'a ModelRequest) -> BoxFuture<'a, Result<String, HarkError>> {
                self.prompts.lock().unwrap().push(req.user_prompt.clone());
                let resp = match req.step {
                    1 => r#"{"thought":"采集图片并记录文字","actions":[{"type":"read_clipboard"},{"type":"remember","key":"problem","value":"接口超时报错"},{"type":"focus_window","app":"iTerm2","title_contains":"红色root"}]}"#,
                    _ => r#"{"thought":"确认记忆已注入","actions":[{"type":"done","answer":"ok"}]}"#,
                };
                Box::pin(async move { Ok(resp.to_string()) })
            }
        }

        let prompts = Arc::new(Mutex::new(Vec::new()));
        let provider = Arc::new(ScriptedProvider {
            prompts: Arc::clone(&prompts),
        });
        let router = ProviderRouter::new(provider, None);
        let input = FakeTransferInput {
            focused: Mutex::new(Vec::new()),
        };
        let cfg = LoopConfig {
            task: "跨应用搬运".to_string(),
            app_filter: None,
            assert_window: None,
            fullscreen: true,
            max_steps: 4,
            max_depth: 4,
            human_mode: false,
            idle_threshold_secs: 0.0,
            dry_run: false,
            frame_diff_threshold: 1.5,
            frame_settle_max_ms: 0,
            frame_settle_interval_ms: 50,
            save_trace: None,
            secrets: Vec::new(),
            cancel_flag: None,
            on_step: None,
        };
        let res = run_loop(&cfg, &router, &MultiWinObs, &input).await;
        assert_eq!(res.status, RunStatus::Done);
        assert_eq!(
            *input.focused.lock().unwrap(),
            vec![("iTerm2".to_string(), Some("红色root".to_string()))]
        );
        let captured = prompts.lock().unwrap();
        assert_eq!(captured.len(), 2);
        // 第 1 步应包含桌面可见窗口摘要
        assert!(captured[0].contains("[DingTalk | 张三]"));
        assert!(captured[0].contains("[iTerm2 | 红色root]"));
        // 第 2 步应包含跨步记忆（文字 + 图片绝对路径）
        assert!(captured[1].contains("接口超时报错"));
        assert!(captured[1].contains("/tmp/harkdive-test-shot.png"));
    }

    #[tokio::test]
    async fn test_run_loop_accumulates_token_usage() {
        use crate::provider::{BoxFuture, ModelProvider, ModelResponse};

        struct DummyObs;
        impl Observer for DummyObs {
            fn preflight(&self, _idle_threshold: f64) -> Result<(), HarkError> { Ok(()) }
            fn observe(&self, _a: Option<&str>, _f: bool, _d: usize, _i: bool) -> Result<Observation, HarkError> {
                Ok(empty_observation())
            }
            fn assert_window(&self, _a: Option<&str>, _c: &str) -> Result<(), HarkError> { Ok(()) }
        }
        struct NoopInput;
        impl InputController for NoopInput {
            fn open_app(&self, _name: &str) -> Result<(), HarkError> { Ok(()) }
            fn move_mouse(&self, _to: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn click(&self, _at: (f64, f64), _b: crate::types::MouseButton, _c: u32, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn drag(&self, _f: (f64, f64), _t: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn type_text(&self, _t: &str, _s: bool, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn press_key(&self, _k: &[String], _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn scroll(&self, _at: (f64, f64), _dx: i32, _dy: i32, _h: bool) -> Result<(), HarkError> { Ok(()) }
        }
        struct MeteredProvider;
        impl ModelProvider for MeteredProvider {
            fn name(&self) -> &str { "metered" }
            fn model(&self) -> &str { "m1" }
            fn complete<'a>(&'a self, _req: &'a ModelRequest) -> BoxFuture<'a, Result<String, HarkError>> {
                panic!("应优先调用 complete_with_usage");
            }
            fn complete_with_usage<'a>(&'a self, req: &'a ModelRequest) -> BoxFuture<'a, Result<ModelResponse, HarkError>> {
                let resp = if req.step == 1 {
                    ModelResponse {
                        text: r#"{"thought":"wait","actions":[{"type":"wait","ms":1}]}"#.to_string(),
                        usage: Some(TokenUsage {
                            input_tokens: 1200,
                            output_tokens: 20,
                            cached_tokens: 0,
                            reasoning_tokens: 10,
                            total_tokens: 1230,
                        }),
                    }
                } else {
                    ModelResponse {
                        text: r#"{"thought":"finish","actions":[{"type":"done","answer":"ok"}]}"#.to_string(),
                        usage: Some(TokenUsage {
                            input_tokens: 1500,
                            output_tokens: 30,
                            cached_tokens: 1000,
                            reasoning_tokens: 5,
                            total_tokens: 1535,
                        }),
                    }
                };
                Box::pin(async move { Ok(resp) })
            }
        }

        let cfg = LoopConfig {
            task: "usage".to_string(),
            app_filter: None,
            assert_window: None,
            fullscreen: true,
            max_steps: 4,
            max_depth: 4,
            human_mode: false,
            idle_threshold_secs: 0.0,
            dry_run: true,
            frame_diff_threshold: 1.5,
            frame_settle_max_ms: 0,
            frame_settle_interval_ms: 50,
            save_trace: None,
            secrets: Vec::new(),
            cancel_flag: None,
            on_step: None,
        };
        let router = ProviderRouter::new(Arc::new(MeteredProvider), None);
        let res = run_loop(&cfg, &router, &DummyObs, &NoopInput).await;
        assert_eq!(res.status, RunStatus::DryRun);
        assert_eq!(res.steps.len(), 2);
        assert_eq!(res.steps[0].usage.as_ref().unwrap().total_tokens, 1230);
        assert_eq!(res.steps[1].usage.as_ref().unwrap().cached_tokens, 1000);
        assert_eq!(
            res.total_usage,
            Some(TokenUsage {
                input_tokens: 2700,
                output_tokens: 50,
                cached_tokens: 1000,
                reasoning_tokens: 15,
                total_tokens: 2765,
            })
        );
    }

    #[test]
    fn test_infer_preactivate_app_from_task() {
        assert_eq!(
            infer_preactivate_app_from_task("打开计算器计算 1237 * 4565"),
            Some("Calculator")
        );
        assert_eq!(
            infer_preactivate_app_from_task("请帮我打开微信查看消息"),
            Some("WeChat")
        );
        assert_eq!(
            infer_preactivate_app_from_task("open Calculator and compute 2+2"),
            Some("Calculator")
        );
        assert_eq!(
            infer_preactivate_app_from_task("Open calc.xlsx"),
            None
        );
        assert_eq!(
            infer_preactivate_app_from_task("计算 1+1"),
            None
        );

        assert_eq!(
            infer_preactivate_url_from_task("打开https://example.com/home 看看页面有什么问题"),
            Some(("https://example.com/home".to_string(), None))
        );
        assert_eq!(
            infer_preactivate_url_from_task("用 Chrome 打开 https://github.com/trending，查看第一名"),
            Some(("https://github.com/trending".to_string(), Some("Google Chrome")))
        );
        assert_eq!(
            infer_preactivate_url_from_task("把链接发给张三 https://example.com"),
            None
        );
    }

    #[tokio::test]
    async fn test_local_tile_change_and_invalid_input_self_heal() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::Mutex;
        use crate::provider::{BoxFuture, ModelProvider};

        struct Game2048Obs {
            step_idx: AtomicUsize,
        }
        impl Observer for Game2048Obs {
            fn preflight(&self, _idle: f64) -> Result<(), HarkError> {
                Ok(())
            }
            fn observe(
                &self,
                _a: Option<&str>,
                _f: bool,
                _d: usize,
                _i: bool,
            ) -> Result<Observation, HarkError> {
                let idx = self.step_idx.fetch_add(1, Ordering::SeqCst);
                let mut thumb = vec![240u8; 25_600];
                let offset = (idx * 200) % 20_000;
                for p in &mut thumb[offset..offset + 120] {
                    *p = 150;
                }
                let mut o = empty_observation();
                o.diff_thumb = Some(thumb);
                Ok(o)
            }
            fn assert_window(&self, _a: Option<&str>, _c: &str) -> Result<(), HarkError> {
                Ok(())
            }
        }

        struct StrictKeyInput;
        impl InputController for StrictKeyInput {
            fn open_app(&self, _name: &str) -> Result<(), HarkError> { Ok(()) }
            fn move_mouse(&self, _to: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn click(&self, _at: (f64, f64), _b: crate::types::MouseButton, _c: u32, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn drag(&self, _f: (f64, f64), _t: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn type_text(&self, _t: &str, _s: bool, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn press_key(&self, keys: &[String], _h: bool) -> Result<(), HarkError> {
                if keys.iter().any(|k| k == "BOGUS_KEY") {
                    return Err(HarkError::InvalidInput("不支持的按键名: BOGUS_KEY".to_string()));
                }
                Ok(())
            }
            fn scroll(&self, _at: (f64, f64), _dx: i32, _dy: i32, _h: bool) -> Result<(), HarkError> { Ok(()) }
        }

        struct Game2048Provider {
            calls: AtomicUsize,
            seen_prompts: Mutex<Vec<String>>,
        }
        impl ModelProvider for Game2048Provider {
            fn name(&self) -> &str { "mock" }
            fn model(&self) -> &str { "mock-2048" }
            fn complete<'a>(&'a self, req: &'a ModelRequest) -> BoxFuture<'a, Result<String, HarkError>> {
                self.seen_prompts.lock().unwrap().push(req.user_prompt.clone());
                let c = self.calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    let json = match c {
                        0 => r#"{"thought":"step1 bad key","actions":[{"type":"press_key","keys":["BOGUS_KEY"]}]}"#,
                        1..=4 => r#"{"thought":"down+right","actions":[{"type":"press_key","keys":["down"]},{"type":"press_key","keys":["right"]}]}"#,
                        _ => r#"{"thought":"finish","actions":[{"type":"done","answer":"2048得分64"}]}"#,
                    };
                    Ok(json.to_string())
                })
            }
        }

        let prov = Arc::new(Game2048Provider {
            calls: AtomicUsize::new(0),
            seen_prompts: Mutex::new(Vec::new()),
        });
        let router = ProviderRouter::new(prov.clone(), None);
        let cfg = LoopConfig {
            task: "玩一下2048游戏".to_string(),
            app_filter: None,
            assert_window: None,
            fullscreen: true,
            max_steps: 10,
            max_depth: 5,
            human_mode: false,
            idle_threshold_secs: 0.0,
            dry_run: false,
            frame_diff_threshold: 1.5,
            frame_settle_max_ms: 0,
            frame_settle_interval_ms: 50,
            save_trace: None,
            secrets: Vec::new(),
            cancel_flag: None,
            on_step: None,
        };
        let res = run_loop(&cfg, &router, &Game2048Obs { step_idx: AtomicUsize::new(0) }, &StrictKeyInput).await;
        assert_eq!(res.status, RunStatus::Done);
        assert_eq!(res.answer.as_deref(), Some("2048得分64"));
        assert_eq!(res.steps_taken, 6);
        let prompts = prov.seen_prompts.lock().unwrap();
        assert!(
            prompts[1].contains("BOGUS_KEY"),
            "第 2 步提示词应收到第 1 步的参数错误反馈以完成自愈"
        );
    }
}
