//! CGEvent 拟人化鼠键执行、中文剪贴板备份/粘贴/恢复与物理中断检测。

#[cfg(target_os = "macos")]
use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
#[cfg(target_os = "macos")]
use std::ptr;
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "macos")]
use std::sync::Arc;
#[cfg(target_os = "macos")]
use std::thread;
#[cfg(target_os = "macos")]
use std::time::Duration;

#[cfg(target_os = "macos")]
use rand::Rng;

use crate::macos::ax::FocusWindowOutcome;
use crate::macos::clipboard::{ClipboardSnapshot, RecentFile};
#[cfg(target_os = "macos")]
use crate::macos::clipboard;
#[cfg(target_os = "macos")]
use crate::macos::human;
#[cfg(target_os = "macos")]
use crate::macos::sys::{
    self, CfRef, CFTypeRef, CGEventCreateKeyboardEvent, CGEventCreateMouseEvent,
    CGEventCreateScrollWheelEvent2, CGEventFlags, CGEventKeyboardSetUnicodeString, CGEventPost,
    CGEventRef, CGEventSetFlags, CGEventSetIntegerValueField, CGEventSourceCreate, CGKeyCode,
    CGPoint, kCGEventFlagMaskAlternate, kCGEventFlagMaskCommand, kCGEventFlagMaskControl,
    kCGEventFlagMaskShift, kCGEventLeftMouseDown, kCGEventLeftMouseDragged, kCGEventLeftMouseUp,
    kCGEventMouseMoved, kCGEventOtherMouseDown, kCGEventOtherMouseDragged, kCGEventOtherMouseUp,
    kCGEventRightMouseDown, kCGEventRightMouseDragged, kCGEventRightMouseUp,
    kCGEventSourceStateHIDSystemState, kCGHIDEventTap, kCGMouseButtonCenter, kCGMouseButtonLeft,
    kCGMouseButtonRight, kCGMouseEventClickState, kCGScrollEventUnitPixel,
};
use crate::types::{HarkError, MouseButton};

/// 物理鼠标接管检测阈值（像素）。
pub const TAKEOVER_THRESHOLD_PX: f64 = 25.0;
/// macOS Escape 虚拟键码。
#[cfg(target_os = "macos")]
const KEY_ESCAPE: CGKeyCode = 53;

/// 输入控制抽象，方便 `executor` 注入 Mock 进行无副作用单元测试。
pub trait InputController: Send + Sync {
    fn open_app(&self, name: &str) -> Result<(), HarkError>;
    fn open_url(&self, _url: &str, _app: Option<&str>) -> Result<(), HarkError> {
        Ok(())
    }
    fn move_mouse(&self, to: (f64, f64), human_mode: bool) -> Result<(), HarkError>;
    fn click(
        &self,
        at: (f64, f64),
        button: MouseButton,
        count: u32,
        human_mode: bool,
    ) -> Result<(), HarkError>;
    fn drag(&self, from: (f64, f64), to: (f64, f64), human_mode: bool) -> Result<(), HarkError>;
    fn type_text(&self, text: &str, submit: bool, human_mode: bool) -> Result<(), HarkError>;
    fn press_key(&self, keys: &[String], human_mode: bool) -> Result<(), HarkError>;
    fn scroll(
        &self,
        at: (f64, f64),
        dx: i32,
        dy: i32,
        human_mode: bool,
    ) -> Result<(), HarkError>;
    fn focus_window(
        &self,
        app: &str,
        _title_contains: Option<&str>,
    ) -> Result<FocusWindowOutcome, HarkError> {
        self.open_app(app)?;
        Ok(FocusWindowOutcome {
            matched: true,
            message: format!("已激活 {app}"),
        })
    }
    fn read_clipboard(&self) -> Result<ClipboardSnapshot, HarkError> {
        Ok(ClipboardSnapshot::empty(0))
    }
    fn write_clipboard_image(&self, _path: &Path) -> Result<i64, HarkError> {
        Ok(0)
    }
    fn write_clipboard_files(&self, _paths: &[PathBuf]) -> Result<i64, HarkError> {
        Ok(0)
    }
    fn clipboard_change_count(&self) -> Option<i64> {
        None
    }
    fn find_recent_files(&self, _minutes: u64, _query: Option<&str>) -> Vec<RecentFile> {
        Vec::new()
    }
    fn find_recent_files_with_denied(
        &self,
        minutes: u64,
        query: Option<&str>,
    ) -> (Vec<RecentFile>, Vec<String>) {
        (self.find_recent_files(minutes, query), Vec::new())
    }
}

/// 真实 macOS CGEvent 输入控制器。
#[cfg(target_os = "macos")]
#[derive(Debug, Default, Clone)]
pub struct MacOsInput {
    pub cancel_flag: Option<Arc<AtomicBool>>,
}

#[cfg(target_os = "macos")]
impl MacOsInput {
    pub fn with_cancel_flag(flag: Arc<AtomicBool>) -> Self {
        Self {
            cancel_flag: Some(flag),
        }
    }

    fn check_user_interrupt(&self, expected: Option<(f64, f64)>) -> Result<(), HarkError> {
        if let Some(ref flag) = self.cancel_flag {
            if flag.load(Ordering::SeqCst) {
                return Err(HarkError::SafetyAbort("任务已被外部取消".to_string()));
            }
        }
        if sys::is_key_pressed(KEY_ESCAPE) {
            return Err(HarkError::SafetyAbort(
                "检测到用户按下 Esc 键，已安全中止".to_string(),
            ));
        }
        if let Some(exp) = expected {
            if let Some(actual) = sys::current_mouse_location() {
                if human::should_abort_mouse_takeover(exp, actual, TAKEOVER_THRESHOLD_PX) {
                    return Err(HarkError::SafetyAbort(format!(
                        "检测到物理鼠标被用户移动（预期 ({:.0},{:.0})，实际 ({:.0},{:.0})），已安全中止",
                        exp.0, exp.1, actual.0, actual.1
                    )));
                }
            }
        }
        Ok(())
    }

    fn post_mouse(
        &self,
        event_type: u32,
        pt: (f64, f64),
        button: u32,
        click_state: Option<i64>,
    ) -> Result<(), HarkError> {
        let src = CfRef::new(unsafe { CGEventSourceCreate(kCGEventSourceStateHIDSystemState) } as CFTypeRef);
        let src_ptr = src.as_ref().map(|s| s.as_ptr() as *mut _).unwrap_or(ptr::null_mut());
        let ev = CfRef::new(unsafe {
            CGEventCreateMouseEvent(
                src_ptr,
                event_type,
                CGPoint { x: pt.0, y: pt.1 },
                button,
            )
        } as CFTypeRef)
        .ok_or_else(|| HarkError::System("创建 CGEvent 鼠标事件失败".to_string()))?;
        if let Some(cs) = click_state {
            unsafe {
                CGEventSetIntegerValueField(ev.as_ptr() as CGEventRef, kCGMouseEventClickState, cs);
            }
        }
        unsafe { CGEventPost(kCGHIDEventTap, ev.as_ptr() as CGEventRef) };
        Ok(())
    }

    fn post_key(&self, key_code: CGKeyCode, down: bool, flags: CGEventFlags) -> Result<(), HarkError> {
        let src = CfRef::new(unsafe { CGEventSourceCreate(kCGEventSourceStateHIDSystemState) } as CFTypeRef);
        let src_ptr = src.as_ref().map(|s| s.as_ptr() as *mut _).unwrap_or(ptr::null_mut());
        let ev = CfRef::new(
            unsafe { CGEventCreateKeyboardEvent(src_ptr, key_code, down) } as CFTypeRef,
        )
        .ok_or_else(|| HarkError::System("创建 CGEvent 键盘事件失败".to_string()))?;
        unsafe {
            CGEventSetFlags(ev.as_ptr() as CGEventRef, flags);
            CGEventPost(kCGHIDEventTap, ev.as_ptr() as CGEventRef);
        }
        Ok(())
    }

    fn post_unicode_char(&self, ch: char, fast: bool) -> Result<(), HarkError> {
        let mut utf16 = [0u16; 2];
        let slice = ch.encode_utf16(&mut utf16);
        let src = CfRef::new(unsafe { CGEventSourceCreate(kCGEventSourceStateHIDSystemState) } as CFTypeRef);
        let src_ptr = src.as_ref().map(|s| s.as_ptr() as *mut _).unwrap_or(ptr::null_mut());
        let gap_ms = if fast { 2 } else { 8 };

        for down in [true, false] {
            let ev = CfRef::new(unsafe { CGEventCreateKeyboardEvent(src_ptr, 0, down) } as CFTypeRef)
                .ok_or_else(|| HarkError::System("创建 Unicode 键盘事件失败".to_string()))?;
            unsafe {
                CGEventKeyboardSetUnicodeString(
                    ev.as_ptr() as CGEventRef,
                    slice.len(),
                    slice.as_ptr(),
                );
                CGEventPost(kCGHIDEventTap, ev.as_ptr() as CGEventRef);
            }
            thread::sleep(Duration::from_millis(gap_ms));
        }
        Ok(())
    }

    fn post_scroll(&self, dx: i32, dy: i32) -> Result<(), HarkError> {
        let src = CfRef::new(unsafe { CGEventSourceCreate(kCGEventSourceStateHIDSystemState) } as CFTypeRef);
        let src_ptr = src.as_ref().map(|s| s.as_ptr() as *mut _).unwrap_or(ptr::null_mut());
        // 使用固定参数版 CGEventCreateScrollWheelEvent2，避免 ARM64 变参 ABI 错位
        let ev = CfRef::new(unsafe {
            CGEventCreateScrollWheelEvent2(src_ptr, kCGScrollEventUnitPixel, 2, dy, dx, 0)
        } as CFTypeRef)
        .ok_or_else(|| HarkError::System("创建 CGEvent 滚动事件失败".to_string()))?;
        unsafe { CGEventPost(kCGHIDEventTap, ev.as_ptr() as CGEventRef) };
        Ok(())
    }

    fn read_clipboard() -> Option<String> {
        let out = Command::new("/usr/bin/pbpaste")
            .env("LANG", "en_US.UTF-8")
            .env("LC_ALL", "en_US.UTF-8")
            .env("LC_CTYPE", "UTF-8")
            .output()
            .ok()?;
        if out.status.success() {
            Some(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            None
        }
    }

    fn write_clipboard(text: &str) -> Result<(), HarkError> {
        let mut child = Command::new("/usr/bin/pbcopy")
            .env("LANG", "en_US.UTF-8")
            .env("LC_ALL", "en_US.UTF-8")
            .env("LC_CTYPE", "UTF-8")
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| HarkError::System(format!("调用 pbcopy 失败: {e}")))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(text.as_bytes())
                .map_err(|e| HarkError::System(format!("写入 pbcopy stdin 失败: {e}")))?;
        }
        let status = child
            .wait()
            .map_err(|e| HarkError::System(format!("等待 pbcopy 失败: {e}")))?;
        if !status.success() {
            return Err(HarkError::System("pbcopy 退出异常".to_string()));
        }
        Ok(())
    }
}

/// 纯函数：判断 `type_text` 是否可走零剪贴板极速直打通道（不派生任何子进程、不污染剪贴板）。
pub fn should_use_direct_unicode_typing(text: &str, human_mode: bool) -> bool {
    !human_mode
        && !text.is_empty()
        && text.is_ascii()
        && !text.contains('\n')
        && !text.contains('\r')
        && text.len() <= 64
}

/// 纯函数：校验 `open_url` 的目标网址，仅放行安全的 `http://` 或 `https://` URL。
pub fn validate_open_url(url: &str) -> Result<String, HarkError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(HarkError::InvalidInput("open_url 的 url 不能为空".to_string()));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(HarkError::InvalidInput("open_url 的 url 包含非法控制字符".to_string()));
    }
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(HarkError::InvalidInput(format!(
            "open_url 仅支持 http:// 或 https:// 协议，收到: {trimmed}"
        )));
    }
    Ok(trimmed.to_string())
}

/// 纯函数：将组合键字符串（如 `"cmd+v"`、`"Cmd+Shift+S"`）展开为独立按键 token；
/// 单独的 `"+"` 原样保留不拆分。
pub fn expand_key_tokens(keys: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in keys {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.len() > 1 && trimmed.contains('+') {
            for part in trimmed.split('+') {
                let p = part.trim();
                if !p.is_empty() {
                    out.push(p.to_string());
                }
            }
        } else {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// 纯函数：常见中英文应用名双向别名映射（用于 `open -a` 失败时的自动回退）。
pub fn app_name_aliases(name: &str) -> &'static [&'static str] {
    match name.trim().to_lowercase().as_str() {
        "微信" => &["WeChat"],
        "wechat" => &["微信"],
        "计算器" => &["Calculator"],
        "calculator" => &["计算器"],
        "访达" => &["Finder"],
        "finder" => &["访达"],
        "备忘录" => &["Notes"],
        "notes" => &["备忘录"],
        "提醒事项" => &["Reminders"],
        "reminders" => &["提醒事项"],
        "日历" => &["Calendar"],
        "calendar" => &["日历"],
        "终端" => &["Terminal"],
        "terminal" => &["终端"],
        "系统设置" | "设置" => &["System Settings"],
        "system settings" => &["系统设置"],
        "钉钉" => &["DingTalk"],
        "dingtalk" => &["钉钉"],
        "飞书" => &["Feishu", "Lark"],
        "feishu" => &["飞书", "Lark"],
        "企业微信" => &["WeCom", "WXWork"],
        "wecom" => &["企业微信"],
        "iterm2" => &["iTerm"],
        "iterm" => &["iTerm2"],
        "chrome" => &["Google Chrome"],
        "google chrome" => &["Chrome"],
        "预览" => &["Preview"],
        "preview" => &["预览"],
        "邮件" => &["Mail"],
        "mail" => &["邮件"],
        "信息" => &["Messages"],
        "messages" => &["信息"],
        "照片" => &["Photos"],
        "photos" => &["照片"],
        "音乐" => &["Music"],
        "music" => &["音乐"],
        "文本编辑" => &["TextEdit"],
        "textedit" => &["文本编辑"],
        "活动监视器" => &["Activity Monitor"],
        "activity monitor" => &["活动监视器"],
        "浏览器" => &["Safari", "Google Chrome"],
        "safari" => &["浏览器"],
        "腾讯会议" => &["TencentMeeting"],
        "tencentmeeting" => &["腾讯会议"],
        "wps" => &["wpsoffice"],
        "wpsoffice" => &["WPS"],
        "calc" => &["Calculator", "计算器"],
        "记事本" => &["notepad", "Notepad"],
        "notepad" => &["记事本"],
        "文件资源管理器" | "资源管理器" => &["explorer"],
        "explorer" => &["文件资源管理器", "Finder"],
        "edge" => &["msedge", "Microsoft Edge"],
        "msedge" => &["Microsoft Edge", "edge"],
        "powershell" => &["WindowsTerminal", "powershell"],
        "cmd" => &["WindowsTerminal", "cmd"],
        "windowsterminal" => &["WindowsTerminal", "powershell", "cmd"],
        _ => &[],
    }
}

/// 纯函数：生成 `open -a` 候选名称列表并去重。
/// 若输入为常见中文系统/跨语言应用名（如 `"备忘录"`、`"微信"`、`"计算器"`），
/// 将英文 `.app` 别名排在原名之前，避免英文系统上先失败一次并刷 stderr。
pub fn ordered_app_launch_names(name: &str) -> Vec<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let aliases = app_name_aliases(trimmed);
    let mut out = Vec::with_capacity(aliases.len() + 1);
    let prefer_alias_first = !trimmed.is_ascii() && !aliases.is_empty();
    if prefer_alias_first {
        for a in aliases {
            if !out.iter().any(|x: &String| x.eq_ignore_ascii_case(a)) {
                out.push((*a).to_string());
            }
        }
        if !out.iter().any(|x| x.eq_ignore_ascii_case(trimmed)) {
            out.push(trimmed.to_string());
        }
    } else {
        out.push(trimmed.to_string());
        for a in aliases {
            if !out.iter().any(|x| x.eq_ignore_ascii_case(a)) {
                out.push((*a).to_string());
            }
        }
    }
    out
}

#[cfg(target_os = "macos")]
impl InputController for MacOsInput {
    fn open_app(&self, name: &str) -> Result<(), HarkError> {
        let candidates = ordered_app_launch_names(name);
        if candidates.is_empty() {
            return Err(HarkError::InvalidInput("open_app 的应用名不能为空".to_string()));
        }

        let mut last_err: Option<String> = None;
        for cand in &candidates {
            match Command::new("/usr/bin/open").arg("-a").arg(cand).output() {
                Ok(out) if out.status.success() => {
                    // 短轮询等待目标应用切至前台，消除 open_app 后紧跟 assert_window 的竞态
                    let deadline = std::time::Instant::now() + Duration::from_millis(1200);
                    while std::time::Instant::now() < deadline {
                        if crate::macos::state::is_target_window_frontmost(name) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(60));
                    }
                    return Ok(());
                }
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    let snippet: String = stderr.chars().take(120).collect();
                    last_err = Some(if snippet.is_empty() {
                        format!("open -a {cand} 返回状态 {}", out.status)
                    } else {
                        format!("open -a {cand} 失败: {snippet}")
                    });
                }
                Err(e) => {
                    last_err = Some(format!("启动应用 {cand} 失败: {e}"));
                }
            }
        }

        Err(HarkError::System(
            last_err.unwrap_or_else(|| format!("启动应用 {name} 失败")),
        ))
    }

    fn open_url(&self, url: &str, app: Option<&str>) -> Result<(), HarkError> {
        let valid_url = validate_open_url(url)?;
        let app_trimmed = app.map(str::trim).filter(|s| !s.is_empty());

        if let Some(app_name) = app_trimmed {
            let candidates = ordered_app_launch_names(app_name);
            let mut last_err: Option<String> = None;
            for cand in &candidates {
                match Command::new("/usr/bin/open")
                    .arg("-a")
                    .arg(cand)
                    .arg(&valid_url)
                    .output()
                {
                    Ok(out) if out.status.success() => {
                        let deadline = std::time::Instant::now() + Duration::from_millis(800);
                        while std::time::Instant::now() < deadline {
                            if crate::macos::state::is_target_window_frontmost(app_name) {
                                break;
                            }
                            thread::sleep(Duration::from_millis(60));
                        }
                        return Ok(());
                    }
                    Ok(out) => {
                        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                        last_err = Some(if stderr.is_empty() {
                            format!("open -a {cand} 返回状态 {}", out.status)
                        } else {
                            format!("open -a {cand} 打开 URL 失败: {stderr}")
                        });
                    }
                    Err(e) => {
                        last_err = Some(format!("调用 open -a {cand} 失败: {e}"));
                    }
                }
            }
            return Err(HarkError::System(
                last_err.unwrap_or_else(|| format!("无法使用 {app_name} 打开 {valid_url}")),
            ));
        }

        let out = Command::new("/usr/bin/open")
            .arg(&valid_url)
            .output()
            .map_err(|e| HarkError::System(format!("调用 open 打开 URL 失败: {e}")))?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(HarkError::System(format!(
                "open 打开 URL 失败: {}",
                if stderr.is_empty() {
                    out.status.to_string()
                } else {
                    stderr
                }
            )));
        }
        thread::sleep(Duration::from_millis(200));
        Ok(())
    }

    fn move_mouse(&self, to: (f64, f64), human_mode: bool) -> Result<(), HarkError> {
        self.check_user_interrupt(None)?;
        if !human_mode {
            self.post_mouse(kCGEventMouseMoved, to, kCGMouseButtonLeft, None)?;
            // 给 WindowServer 短暂时间同步光标坐标，避免紧随的点击落在旧坐标上
            thread::sleep(Duration::from_millis(8));
            return Ok(());
        }

        let start = sys::current_mouse_location().unwrap_or(to);
        let mut rng = rand::thread_rng();
        let path = human::generate_mouse_path(start, to, &mut rng);
        let total = path.len();
        let mut expected = start;

        for (i, pt) in path.iter().enumerate() {
            self.check_user_interrupt(Some(expected))?;
            self.post_mouse(kCGEventMouseMoved, *pt, kCGMouseButtonLeft, None)?;
            expected = *pt;
            let delay = human::mouse_step_delay_ms(i, total, &mut rng);
            thread::sleep(Duration::from_millis(delay));
        }
        Ok(())
    }

    fn click(
        &self,
        at: (f64, f64),
        button: MouseButton,
        count: u32,
        human_mode: bool,
    ) -> Result<(), HarkError> {
        self.move_mouse(at, human_mode)?;
        let (down_ev, up_ev, cg_btn) = match button {
            MouseButton::Left => (kCGEventLeftMouseDown, kCGEventLeftMouseUp, kCGMouseButtonLeft),
            MouseButton::Right => (
                kCGEventRightMouseDown,
                kCGEventRightMouseUp,
                kCGMouseButtonRight,
            ),
            MouseButton::Middle => (
                kCGEventOtherMouseDown,
                kCGEventOtherMouseUp,
                kCGMouseButtonCenter,
            ),
        };
        let clicks = count.clamp(1, 3);
        let mut rng = rand::thread_rng();
        if human_mode {
            thread::sleep(Duration::from_millis(rng.gen_range(25..=70)));
        }
        for c in 1..=clicks {
            // 拟人模式下同时校验物理鼠标抢动（>25px）与 Esc；
            // 极速瞬移模式下仅校验 Esc，避免 WindowServer 异步光标更新滞后触发误报。
            self.check_user_interrupt(if human_mode { Some(at) } else { None })?;
            self.post_mouse(down_ev, at, cg_btn, Some(c as i64))?;
            thread::sleep(Duration::from_millis(if human_mode {
                rng.gen_range(35..=85)
            } else {
                10
            }));
            self.post_mouse(up_ev, at, cg_btn, Some(c as i64))?;
            if c < clicks {
                thread::sleep(Duration::from_millis(if human_mode {
                    rng.gen_range(45..=105)
                } else {
                    30
                }));
            }
        }
        if !human_mode {
            // 保证连续快速点击时 macOS AppKit / Electron 稳定消化每次点击，不丢键
            thread::sleep(Duration::from_millis(15));
        }
        Ok(())
    }

    fn drag(&self, from: (f64, f64), to: (f64, f64), human_mode: bool) -> Result<(), HarkError> {
        self.move_mouse(from, human_mode)?;
        self.post_mouse(kCGEventLeftMouseDown, from, kCGMouseButtonLeft, Some(1))?;
        thread::sleep(Duration::from_millis(if human_mode { 60 } else { 15 }));

        if human_mode {
            let mut rng = rand::thread_rng();
            let path = human::generate_mouse_path(from, to, &mut rng);
            let total = path.len();
            let mut expected = from;
            for (i, pt) in path.iter().enumerate() {
                self.check_user_interrupt(Some(expected))?;
                self.post_mouse(kCGEventLeftMouseDragged, *pt, kCGMouseButtonLeft, None)?;
                expected = *pt;
                thread::sleep(Duration::from_millis(human::mouse_step_delay_ms(
                    i, total, &mut rng,
                )));
            }
        } else {
            self.post_mouse(kCGEventLeftMouseDragged, to, kCGMouseButtonLeft, None)?;
        }
        let _ = (kCGEventRightMouseDragged, kCGEventOtherMouseDragged);
        self.post_mouse(kCGEventLeftMouseUp, to, kCGMouseButtonLeft, Some(1))?;
        Ok(())
    }

    fn type_text(&self, text: &str, submit: bool, human_mode: bool) -> Result<(), HarkError> {
        self.check_user_interrupt(None)?;
        if should_use_direct_unicode_typing(text, human_mode) {
            // 极速纯 ASCII 短单行文本直打：零剪贴板、零子进程派生、不改变 changeCount
            thread::sleep(Duration::from_millis(12));
            for ch in text.chars() {
                self.check_user_interrupt(None)?;
                self.post_unicode_char(ch, true)?;
                thread::sleep(Duration::from_millis(1));
            }
            if submit {
                thread::sleep(Duration::from_millis(15));
                self.press_key(&["return".to_string()], false)?;
            }
            return Ok(());
        }

        let use_clipboard =
            !text.is_ascii() || text.contains('\n') || text.contains('\r') || text.len() > 16 || !human_mode;
        let mut rng = rand::thread_rng();

        if use_clipboard {
            struct ClipboardGuard {
                backup: Option<String>,
            }
            impl Drop for ClipboardGuard {
                fn drop(&mut self) {
                    if let Some(ref prev) = self.backup {
                        let _ = MacOsInput::write_clipboard(prev);
                    }
                }
            }

            let _clip_guard = ClipboardGuard {
                // 若原剪贴板包含图片或文件引用，不把 pbpaste 的空/文件名文本强行恢复覆盖用户内容
                backup: if clipboard::clipboard_has_non_text() {
                    None
                } else {
                    Self::read_clipboard().filter(|s| !s.is_empty())
                },
            };
            Self::write_clipboard(text)?;
            thread::sleep(Duration::from_millis(if human_mode {
                rng.gen_range(90..=180)
            } else {
                20
            }));
            self.press_key(&["cmd".to_string(), "v".to_string()], human_mode)?;
            thread::sleep(Duration::from_millis(if human_mode {
                rng.gen_range(160..=320)
            } else {
                55
            }));
            if submit {
                self.press_key(&["return".to_string()], human_mode)?;
            }
            // 延迟后由 ClipboardGuard::drop 恢复原剪贴板，确保提前 Err/中断也必然恢复
            thread::sleep(Duration::from_millis(if human_mode { 180 } else { 65 }));
            Ok(())
        } else {
            for ch in text.chars() {
                self.check_user_interrupt(None)?;
                self.post_unicode_char(ch, false)?;
                thread::sleep(Duration::from_millis(human::typing_delay_ms(ch, &mut rng)));
            }
            if submit {
                thread::sleep(Duration::from_millis(rng.gen_range(100..=220)));
                self.press_key(&["return".to_string()], human_mode)?;
            }
            Ok(())
        }
    }

    fn press_key(&self, keys: &[String], human_mode: bool) -> Result<(), HarkError> {
        let expanded = expand_key_tokens(keys);
        if expanded.is_empty() {
            return Err(HarkError::InvalidInput("press_key 的 keys 不能为空".to_string()));
        }
        self.check_user_interrupt(None)?;
        let mut flags: CGEventFlags = 0;
        let mut main_keys: Vec<CGKeyCode> = Vec::new();

        for k in &expanded {
            let lower = k.trim().to_ascii_lowercase();
            match lower.as_str() {
                "cmd" | "command" | "meta" | "super" | "win" | "windows" => {
                    flags |= kCGEventFlagMaskCommand
                }
                "ctrl" | "control" => flags |= kCGEventFlagMaskControl,
                "alt" | "opt" | "option" => flags |= kCGEventFlagMaskAlternate,
                "shift" => flags |= kCGEventFlagMaskShift,
                other => {
                    let code = key_name_to_code(other).ok_or_else(|| {
                        HarkError::InvalidInput(format!("不支持的按键名: {k}"))
                    })?;
                    main_keys.push(code);
                }
            }
        }

        if main_keys.is_empty() {
            return Err(HarkError::InvalidInput(format!(
                "press_key 缺少主键: {keys:?}"
            )));
        }

        let mut rng = rand::thread_rng();
        let total = main_keys.len();
        for (idx, code) in main_keys.into_iter().enumerate() {
            if idx > 0 {
                self.check_user_interrupt(None)?;
            }
            self.post_key(code, true, flags)?;
            thread::sleep(Duration::from_millis(if human_mode {
                rng.gen_range(28..=70)
            } else if flags == 0 {
                3
            } else {
                12
            }));
            self.post_key(code, false, flags)?;
            if idx + 1 < total {
                thread::sleep(Duration::from_millis(if human_mode {
                    rng.gen_range(55..=95)
                } else {
                    42
                }));
            }
        }
        Ok(())
    }

    fn scroll(
        &self,
        at: (f64, f64),
        dx: i32,
        dy: i32,
        human_mode: bool,
    ) -> Result<(), HarkError> {
        self.move_mouse(at, human_mode)?;
        if !human_mode {
            return self.post_scroll(dx, dy);
        }
        let mut rng = rand::thread_rng();
        let steps = human::split_scroll_steps(dx, dy, &mut rng);
        for (sx, sy) in steps {
            self.check_user_interrupt(Some(at))?;
            self.post_scroll(sx, sy)?;
            thread::sleep(Duration::from_millis(rng.gen_range(16..=40)));
        }
        Ok(())
    }

    fn focus_window(
        &self,
        app: &str,
        title_contains: Option<&str>,
    ) -> Result<FocusWindowOutcome, HarkError> {
        crate::macos::ax::raise_matching_window(app, title_contains)
    }

    fn read_clipboard(&self) -> Result<ClipboardSnapshot, HarkError> {
        clipboard::inspect_clipboard(&clipboard::default_clips_dir())
    }

    fn write_clipboard_image(&self, path: &Path) -> Result<i64, HarkError> {
        clipboard::write_clipboard_image(path)
    }

    fn write_clipboard_files(&self, paths: &[PathBuf]) -> Result<i64, HarkError> {
        clipboard::write_clipboard_files(paths)
    }

    fn clipboard_change_count(&self) -> Option<i64> {
        clipboard::read_clipboard_change_count()
    }

    fn find_recent_files(&self, minutes: u64, query: Option<&str>) -> Vec<RecentFile> {
        clipboard::find_recent_files(minutes, query, 10)
    }

    fn find_recent_files_with_denied(
        &self,
        minutes: u64,
        query: Option<&str>,
    ) -> (Vec<RecentFile>, Vec<String>) {
        clipboard::find_recent_files_with_denied(minutes, query, 10)
    }
}

/// 常见按键名（含 Web `KeyboardEvent.key` / Playwright 标准别名）→ macOS 虚拟键码映射。
#[cfg(target_os = "macos")]
pub fn key_name_to_code(name: &str) -> Option<CGKeyCode> {
    let trimmed = name.trim();
    if trimmed == " " {
        return Some(49);
    }
    let code = match trimmed.to_ascii_lowercase().as_str() {
        "a" => 0,
        "s" => 1,
        "d" => 2,
        "f" => 3,
        "h" => 4,
        "g" => 5,
        "z" => 6,
        "x" => 7,
        "c" => 8,
        "v" => 9,
        "b" => 11,
        "q" => 12,
        "w" => 13,
        "e" => 14,
        "r" => 15,
        "y" => 16,
        "t" => 17,
        "1" => 18,
        "2" => 19,
        "3" => 20,
        "4" => 21,
        "6" => 22,
        "5" => 23,
        "=" | "equal" | "equals" => 24,
        "9" => 25,
        "7" => 26,
        "-" | "minus" | "subtract" | "hyphen" => 27,
        "8" => 28,
        "0" => 29,
        "]" | "bracketright" | "rightbracket" => 30,
        "o" => 31,
        "u" => 32,
        "[" | "bracketleft" | "leftbracket" => 33,
        "i" => 34,
        "p" => 35,
        "return" | "enter" | "numpadenter" => 36,
        "l" => 37,
        "j" => 38,
        "'" | "quote" | "apostrophe" => 39,
        "k" => 40,
        ";" | "semicolon" => 41,
        "\\" | "backslash" => 42,
        "," | "comma" => 43,
        "/" | "slash" | "divide" => 44,
        "n" => 45,
        "m" => 46,
        "." | "period" | "dot" | "decimal" => 47,
        "tab" => 48,
        "space" | "spacebar" => 49,
        "`" | "backquote" | "grave" => 50,
        "backspace" | "bksp" | "delete" | "delete_back" => 51,
        "esc" | "escape" => 53,
        "f1" => 122,
        "f2" => 120,
        "f3" => 99,
        "f4" => 118,
        "f5" => 96,
        "f6" => 97,
        "f7" => 98,
        "f8" => 100,
        "f9" => 101,
        "f10" => 109,
        "f11" => 103,
        "f12" => 111,
        "home" => 115,
        "pageup" | "page_up" | "page-up" | "pgup" | "prior" => 116,
        "forwarddelete" | "forward_delete" | "del" => 117,
        "end" => 119,
        "pagedown" | "page_down" | "page-down" | "pgdn" | "next" => 121,
        "left" | "arrowleft" | "arrow_left" | "arrow-left" => 123,
        "right" | "arrowright" | "arrow_right" | "arrow-right" => 124,
        "down" | "arrowdown" | "arrow_down" | "arrow-down" => 125,
        "up" | "arrowup" | "arrow_up" | "arrow-up" => 126,
        "+" | "plus" | "add" => 69,
        "*" | "multiply" | "asterisk" | "star" => 67,
        _ => return None,
    };
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn test_key_name_to_code_mappings() {
        assert_eq!(key_name_to_code("v"), Some(9));
        assert_eq!(key_name_to_code("Return"), Some(36));
        assert_eq!(key_name_to_code("esc"), Some(53));
        assert_eq!(key_name_to_code("+"), Some(69));
        assert_eq!(key_name_to_code("plus"), Some(69));
        assert_eq!(key_name_to_code("*"), Some(67));
        assert_eq!(key_name_to_code("multiply"), Some(67));
        assert_eq!(key_name_to_code("ARROWDOWN"), Some(125));
        assert_eq!(key_name_to_code("ArrowUp"), Some(126));
        assert_eq!(key_name_to_code("arrow_left"), Some(123));
        assert_eq!(key_name_to_code("Arrow-Right"), Some(124));
        assert_eq!(key_name_to_code("Page_Down"), Some(121));
        assert_eq!(key_name_to_code("pgup"), Some(116));
        assert_eq!(key_name_to_code("Spacebar"), Some(49));
        assert_eq!(key_name_to_code("del"), Some(117));
        assert_eq!(key_name_to_code("unknown_key"), None);
    }

    #[test]
    fn test_expand_key_tokens() {
        let input: Vec<String> = ["cmd+v", " Cmd + Shift + S ", "+", "  ", "enter"]
            .into_iter()
            .map(String::from)
            .collect();
        assert_eq!(
            expand_key_tokens(&input),
            vec!["cmd", "v", "Cmd", "Shift", "S", "+", "enter"]
        );
        assert_eq!(
            expand_key_tokens(&["cmd+".to_string()]),
            vec!["cmd"]
        );
    }

    #[test]
    fn test_app_name_aliases() {
        assert_eq!(app_name_aliases("微信"), &["WeChat"]);
        assert_eq!(app_name_aliases("WeChat"), &["微信"]);
        assert_eq!(app_name_aliases(" 计算器 "), &["Calculator"]);
        assert_eq!(app_name_aliases("设置"), &["System Settings"]);
        assert_eq!(app_name_aliases("飞书"), &["Feishu", "Lark"]);
        assert_eq!(app_name_aliases("企业微信"), &["WeCom", "WXWork"]);
        assert_eq!(app_name_aliases("iterm2"), &["iTerm"]);
        assert_eq!(app_name_aliases("iTerm"), &["iTerm2"]);
        assert_eq!(app_name_aliases("chrome"), &["Google Chrome"]);
        assert_eq!(app_name_aliases("Google Chrome"), &["Chrome"]);
        assert_eq!(app_name_aliases("预览"), &["Preview"]);
        assert_eq!(app_name_aliases("Preview"), &["预览"]);
        assert_eq!(app_name_aliases("邮件"), &["Mail"]);
        assert_eq!(app_name_aliases("Mail"), &["邮件"]);
        assert_eq!(app_name_aliases("信息"), &["Messages"]);
        assert_eq!(app_name_aliases("Messages"), &["信息"]);
        assert_eq!(app_name_aliases("照片"), &["Photos"]);
        assert_eq!(app_name_aliases("Photos"), &["照片"]);
        assert_eq!(app_name_aliases("音乐"), &["Music"]);
        assert_eq!(app_name_aliases("Music"), &["音乐"]);
        assert_eq!(app_name_aliases("文本编辑"), &["TextEdit"]);
        assert_eq!(app_name_aliases("TextEdit"), &["文本编辑"]);
        assert_eq!(app_name_aliases("活动监视器"), &["Activity Monitor"]);
        assert_eq!(app_name_aliases("Activity Monitor"), &["活动监视器"]);
        assert_eq!(app_name_aliases("浏览器"), &["Safari", "Google Chrome"]);
        assert_eq!(app_name_aliases("Safari"), &["浏览器"]);
        assert_eq!(app_name_aliases("腾讯会议"), &["TencentMeeting"]);
        assert_eq!(app_name_aliases("TencentMeeting"), &["腾讯会议"]);
        assert_eq!(app_name_aliases("wps"), &["wpsoffice"]);
        assert_eq!(app_name_aliases("wpsoffice"), &["WPS"]);
        assert!(app_name_aliases("NonExistentApp").is_empty());
    }

    #[test]
    fn test_ordered_app_launch_names() {
        assert_eq!(ordered_app_launch_names("备忘录"), vec!["Notes", "备忘录"]);
        assert_eq!(ordered_app_launch_names("微信"), vec!["WeChat", "微信"]);
        assert_eq!(ordered_app_launch_names("飞书"), vec!["Feishu", "Lark", "飞书"]);
        assert_eq!(ordered_app_launch_names("Calculator"), vec!["Calculator", "计算器"]);
        assert_eq!(ordered_app_launch_names("Safari"), vec!["Safari", "浏览器"]);
        assert_eq!(ordered_app_launch_names("SomeUnknownApp"), vec!["SomeUnknownApp"]);
        assert!(ordered_app_launch_names("   ").is_empty());
    }

    #[test]
    fn test_should_use_direct_unicode_typing() {
        assert!(should_use_direct_unicode_typing("10", false));
        assert!(should_use_direct_unicode_typing("TEST-PARCEL-20261225-01", false));
        assert!(should_use_direct_unicode_typing(&"a".repeat(64), false));
        // 拟人模式、空串、中文、换行、>64 字节走原路径
        assert!(!should_use_direct_unicode_typing("10", true));
        assert!(!should_use_direct_unicode_typing("", false));
        assert!(!should_use_direct_unicode_typing("测试商品", false));
        assert!(!should_use_direct_unicode_typing("line1\nline2", false));
        assert!(!should_use_direct_unicode_typing("line1\rline2", false));
        assert!(!should_use_direct_unicode_typing(&"a".repeat(65), false));
    }

    #[test]
    fn test_validate_open_url() {
        assert_eq!(
            validate_open_url(" https://erp.example.com/orders ").unwrap(),
            "https://erp.example.com/orders"
        );
        assert_eq!(
            validate_open_url("HTTP://localhost:3000").unwrap(),
            "HTTP://localhost:3000"
        );
        assert!(validate_open_url("").is_err());
        assert!(validate_open_url("file:///etc/passwd").is_err());
        assert!(validate_open_url("javascript:alert(1)").is_err());
        assert!(validate_open_url("https://example.com\nrm -rf /").is_err());
    }
}
