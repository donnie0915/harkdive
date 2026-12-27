//! Windows Win32 `SendInput` 拟人化/极速键鼠执行、虚拟桌面归一化坐标与物理中断检测。

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use rand::Rng;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
    MOUSEINPUT, VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1,
    VK_F10, VK_F11, VK_F12, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_HOME,
    VK_LEFT, VK_LMENU, VK_LWIN, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE,
    VK_TAB, VK_UP,
};

use crate::macos::ax::FocusWindowOutcome;
use crate::macos::human;
pub use crate::macos::input::{
    app_name_aliases, expand_key_tokens, ordered_app_launch_names,
    should_use_direct_unicode_typing, validate_open_url, InputController, TAKEOVER_THRESHOLD_PX,
};
use crate::types::{HarkError, MouseButton, Rect};
use crate::windows::clipboard::{self, ClipboardSnapshot, RecentFile};
use crate::windows::state;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 纯函数：将屏幕坐标映射到 `SendInput` 虚拟桌面归一化坐标 `[0, 65535]`。
pub fn normalize_virtual_coord(pt: (f64, f64), vscreen: &Rect) -> (i32, i32) {
    let w = (vscreen.width - 1.0).max(1.0);
    let h = (vscreen.height - 1.0).max(1.0);
    let nx = (((pt.0 - vscreen.x) / w) * 65535.0)
        .round()
        .clamp(0.0, 65535.0) as i32;
    let ny = (((pt.1 - vscreen.y) / h) * 65535.0)
        .round()
        .clamp(0.0, 65535.0) as i32;
    (nx, ny)
}

/// 跨平台键名 -> Windows 虚拟键码映射。
/// 贴心兼容：`"cmd"` / `"command"` 自动映射为 `VK_CONTROL`；显式 `"win"` / `"super"` / `"meta"` 映射为 `VK_LWIN`。
pub fn key_name_to_vk(name: &str) -> Option<u16> {
    if name == " " {
        return Some(VK_SPACE.0);
    }
    let low = name.trim().to_ascii_lowercase();
    let vk = match low.as_str() {
        "cmd" | "command" | "ctrl" | "control" => VK_CONTROL.0,
        "win" | "windows" | "super" | "meta" => VK_LWIN.0,
        "alt" | "option" | "opt" => VK_LMENU.0,
        "shift" => VK_SHIFT.0,
        "enter" | "return" | "numpadenter" => VK_RETURN.0,
        "tab" => VK_TAB.0,
        "space" | "spacebar" => VK_SPACE.0,
        "esc" | "escape" => VK_ESCAPE.0,
        "backspace" | "bksp" | "delete_back" => VK_BACK.0,
        "delete" | "del" | "forwarddelete" | "forward_delete" => VK_DELETE.0,
        "home" => VK_HOME.0,
        "end" => VK_END.0,
        "pageup" | "page_up" | "page-up" | "pgup" | "prior" => VK_PRIOR.0,
        "pagedown" | "page_down" | "page-down" | "pgdn" | "next" => VK_NEXT.0,
        "up" | "arrowup" | "arrow_up" | "arrow-up" => VK_UP.0,
        "down" | "arrowdown" | "arrow_down" | "arrow-down" => VK_DOWN.0,
        "left" | "arrowleft" | "arrow_left" | "arrow-left" => VK_LEFT.0,
        "right" | "arrowright" | "arrow_right" | "arrow-right" => VK_RIGHT.0,
        "f1" => VK_F1.0,
        "f2" => VK_F2.0,
        "f3" => VK_F3.0,
        "f4" => VK_F4.0,
        "f5" => VK_F5.0,
        "f6" => VK_F6.0,
        "f7" => VK_F7.0,
        "f8" => VK_F8.0,
        "f9" => VK_F9.0,
        "f10" => VK_F10.0,
        "f11" => VK_F11.0,
        "f12" => VK_F12.0,
        "+" | "plus" | "add" => 0xBB,
        "-" | "minus" | "subtract" | "hyphen" => 0xBD,
        "=" | "equal" | "equals" => 0xBB,
        "*" | "multiply" | "asterisk" | "star" => 0x6A,
        "," | "comma" => 0xBC,
        "." | "period" | "dot" | "decimal" => 0xBE,
        "/" | "slash" | "divide" => 0xBF,
        ";" | "semicolon" => 0xBA,
        "'" | "quote" | "apostrophe" => 0xDE,
        "\\" | "backslash" => 0xDC,
        "[" | "bracketleft" | "leftbracket" => 0xDB,
        "]" | "bracketright" | "rightbracket" => 0xDD,
        "`" | "backquote" | "grave" => 0xC0,
        s if s.len() == 1 => {
            let b = s.as_bytes()[0];
            if b.is_ascii_alphanumeric() {
                b.to_ascii_uppercase() as u16
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(vk)
}

/// 判断按键名是否属于修饰键。
fn is_modifier_vk(vk: u16) -> bool {
    matches!(
        vk,
        x if x == VK_CONTROL.0 || x == VK_SHIFT.0 || x == VK_LMENU.0 || x == VK_LWIN.0
    )
}

/// 真实 Windows `SendInput` 输入控制器。
#[derive(Debug, Default, Clone)]
pub struct WindowsInput {
    pub cancel_flag: Option<Arc<AtomicBool>>,
}

impl WindowsInput {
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
        if state::is_escape_pressed() {
            return Err(HarkError::SafetyAbort(
                "检测到用户按下 Esc 键，已安全中止".to_string(),
            ));
        }
        if let Some(exp) = expected {
            if let Some(actual) = state::current_mouse_pos() {
                if human::is_user_takeover(exp, actual, TAKEOVER_THRESHOLD_PX) {
                    return Err(HarkError::SafetyAbort(format!(
                        "检测到用户物理接管鼠标（预期 ({:.0},{:.0})，实际 ({:.0},{:.0})）",
                        exp.0, exp.1, actual.0, actual.1
                    )));
                }
            }
        }
        Ok(())
    }

    fn send_inputs(inputs: &[INPUT]) -> Result<(), HarkError> {
        if inputs.is_empty() {
            return Ok(());
        }
        let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
        if sent == 0 {
            return Err(HarkError::System("SendInput 发送输入事件失败".to_string()));
        }
        Ok(())
    }

    fn make_mouse_input(dx: i32, dy: i32, data: i32, flags: u32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data as u32,
                    dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn make_vk_input(vk: u16, key_up: bool) -> INPUT {
        let flags = if key_up {
            KEYEVENTF_KEYUP
        } else {
            Default::default()
        };
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn post_mouse_abs(&self, pt: (f64, f64), extra_flags: u32) -> Result<(), HarkError> {
        let vscreen = state::virtual_screen_rect();
        let (dx, dy) = normalize_virtual_coord(pt, &vscreen);
        let flags =
            MOUSEEVENTF_MOVE.0 | MOUSEEVENTF_ABSOLUTE.0 | MOUSEEVENTF_VIRTUALDESK.0 | extra_flags;
        Self::send_inputs(&[Self::make_mouse_input(dx, dy, 0, flags)])
    }

    fn send_unicode_string(&self, text: &str, fast: bool) -> Result<(), HarkError> {
        let units: Vec<u16> = text.encode_utf16().collect();
        if units.is_empty() {
            return Ok(());
        }
        if fast {
            let mut batch = Vec::with_capacity(units.len() * 2);
            for u in units {
                batch.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0),
                            wScan: u,
                            dwFlags: KEYEVENTF_UNICODE,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                });
                batch.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0),
                            wScan: u,
                            dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                });
            }
            return Self::send_inputs(&batch);
        }

        let mut rng = rand::thread_rng();
        for u in units {
            self.check_user_interrupt(None)?;
            let down = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: u,
                        dwFlags: KEYEVENTF_UNICODE,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            let up = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: u,
                        dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            Self::send_inputs(&[down, up])?;
            thread::sleep(Duration::from_millis(rng.gen_range(12..=38)));
        }
        Ok(())
    }
}

/// RAII 剪贴板恢复守卫（用于长文本/多行粘贴路径）。
struct WinClipboardRestoreGuard {
    previous_text: Option<String>,
}

impl Drop for WinClipboardRestoreGuard {
    fn drop(&mut self) {
        if let Some(ref prev) = self.previous_text {
            let _ = clipboard::write_clipboard_text(prev);
        }
    }
}

impl InputController for WindowsInput {
    fn open_app(&self, name: &str) -> Result<(), HarkError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(HarkError::InvalidInput("open_app 应用名不能为空".to_string()));
        }
        let candidates = ordered_app_launch_names(trimmed);
        let mut last_err = None;
        for cand in candidates {
            let mapped = match cand.to_ascii_lowercase().as_str() {
                "calculator" => "calc",
                "notepad" => "notepad",
                "explorer" => "explorer",
                "chrome" | "google chrome" => "chrome",
                "edge" | "microsoft edge" => "msedge",
                _ => cand.as_str(),
            };
            match Command::new("cmd")
                .args(["/C", "start", "", mapped])
                .creation_flags(CREATE_NO_WINDOW)
                .status()
            {
                Ok(st) if st.success() => {
                    let deadline = std::time::Instant::now() + Duration::from_millis(1200);
                    while std::time::Instant::now() < deadline {
                        if state::is_target_window_frontmost(trimmed) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(80));
                    }
                    return Ok(());
                }
                Ok(st) => {
                    last_err = Some(format!("start {mapped} 退出码 {st}"));
                }
                Err(e) => {
                    last_err = Some(format!("启动 {mapped} 失败: {e}"));
                }
            }
        }
        Err(HarkError::System(
            last_err.unwrap_or_else(|| format!("无法启动应用: {trimmed}")),
        ))
    }

    fn open_url(&self, url: &str, app: Option<&str>) -> Result<(), HarkError> {
        let valid_url = validate_open_url(url)?;
        let app_trimmed = app.map(str::trim).filter(|s| !s.is_empty());
        let status = if let Some(a) = app_trimmed {
            let mapped = match a.to_ascii_lowercase().as_str() {
                "chrome" | "google chrome" => "chrome",
                "edge" | "microsoft edge" => "msedge",
                _ => a,
            };
            Command::new("cmd")
                .args(["/C", "start", "", mapped, &valid_url])
                .creation_flags(CREATE_NO_WINDOW)
                .status()
        } else {
            Command::new("cmd")
                .args(["/C", "start", "", &valid_url])
                .creation_flags(CREATE_NO_WINDOW)
                .status()
        }
        .map_err(|e| HarkError::System(format!("打开 URL 失败: {e}")))?;

        if !status.success() {
            return Err(HarkError::System(format!("打开 URL 返回异常状态: {status}")));
        }
        thread::sleep(Duration::from_millis(250));
        Ok(())
    }

    fn move_mouse(&self, to: (f64, f64), human_mode: bool) -> Result<(), HarkError> {
        self.check_user_interrupt(None)?;
        if !human_mode {
            self.post_mouse_abs(to, 0)?;
            thread::sleep(Duration::from_millis(8));
            return Ok(());
        }
        let start = state::current_mouse_pos().unwrap_or(to);
        let mut rng = rand::thread_rng();
        let path = human::generate_mouse_path(start, to, &mut rng);
        let total = path.len();
        let mut expected = start;
        for (i, pt) in path.iter().enumerate() {
            self.check_user_interrupt(Some(expected))?;
            self.post_mouse_abs(*pt, 0)?;
            expected = *pt;
            thread::sleep(Duration::from_millis(human::mouse_step_delay_ms(
                i, total, &mut rng,
            )));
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
        let (down_flag, up_flag) = match button {
            MouseButton::Left => (MOUSEEVENTF_LEFTDOWN.0, MOUSEEVENTF_LEFTUP.0),
            MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN.0, MOUSEEVENTF_RIGHTUP.0),
            MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN.0, MOUSEEVENTF_MIDDLEUP.0),
        };
        let clicks = count.clamp(1, 3);
        let mut rng = rand::thread_rng();
        for c in 1..=clicks {
            self.check_user_interrupt(if human_mode { Some(at) } else { None })?;
            self.post_mouse_abs(at, down_flag)?;
            thread::sleep(Duration::from_millis(if human_mode {
                rng.gen_range(35..=80)
            } else {
                10
            }));
            self.post_mouse_abs(at, up_flag)?;
            if c < clicks {
                thread::sleep(Duration::from_millis(if human_mode {
                    rng.gen_range(45..=100)
                } else {
                    25
                }));
            }
        }
        if !human_mode {
            thread::sleep(Duration::from_millis(15));
        }
        Ok(())
    }

    fn drag(&self, from: (f64, f64), to: (f64, f64), human_mode: bool) -> Result<(), HarkError> {
        self.move_mouse(from, human_mode)?;
        self.post_mouse_abs(from, MOUSEEVENTF_LEFTDOWN.0)?;
        thread::sleep(Duration::from_millis(if human_mode { 60 } else { 15 }));
        if human_mode {
            let mut rng = rand::thread_rng();
            let path = human::generate_mouse_path(from, to, &mut rng);
            let total = path.len();
            let mut expected = from;
            for (i, pt) in path.iter().enumerate() {
                self.check_user_interrupt(Some(expected))?;
                self.post_mouse_abs(*pt, 0)?;
                expected = *pt;
                thread::sleep(Duration::from_millis(human::mouse_step_delay_ms(
                    i, total, &mut rng,
                )));
            }
        } else {
            self.post_mouse_abs(to, 0)?;
        }
        self.post_mouse_abs(to, MOUSEEVENTF_LEFTUP.0)?;
        Ok(())
    }

    fn type_text(&self, text: &str, submit: bool, human_mode: bool) -> Result<(), HarkError> {
        self.check_user_interrupt(None)?;
        if text.is_empty() {
            if submit {
                self.press_key(&["return".to_string()], human_mode)?;
            }
            return Ok(());
        }

        // 单行短中英文文本或极速模式直接用 KEYEVENTF_UNICODE 零剪贴板注入
        let use_unicode_direct = !text.contains('\n') && !text.contains('\r') && text.len() <= 256;
        if use_unicode_direct {
            thread::sleep(Duration::from_millis(if human_mode { 20 } else { 10 }));
            self.send_unicode_string(text, !human_mode)?;
        } else {
            let has_non_text = clipboard::clipboard_has_non_text();
            let prev = if has_non_text {
                None
            } else {
                clipboard::read_clipboard_text_raw()
            };
            let _guard = WinClipboardRestoreGuard { previous_text: prev };
            clipboard::write_clipboard_text(text)?;
            thread::sleep(Duration::from_millis(if human_mode { 40 } else { 20 }));
            self.press_key(&["ctrl".to_string(), "v".to_string()], human_mode)?;
            thread::sleep(Duration::from_millis(if human_mode { 150 } else { 65 }));
        }

        if submit {
            thread::sleep(Duration::from_millis(if human_mode { 40 } else { 15 }));
            self.press_key(&["return".to_string()], human_mode)?;
        }
        Ok(())
    }

    fn press_key(&self, keys: &[String], human_mode: bool) -> Result<(), HarkError> {
        self.check_user_interrupt(None)?;
        let expanded = expand_key_tokens(keys);
        if expanded.is_empty() {
            return Err(HarkError::InvalidInput("press_key 按键列表为空".to_string()));
        }
        let mut mods = Vec::new();
        let mut main_keys = Vec::new();
        for tok in &expanded {
            let vk = key_name_to_vk(tok)
                .ok_or_else(|| HarkError::InvalidInput(format!("不支持的按键名: {tok}")))?;
            if is_modifier_vk(vk) {
                if !mods.contains(&vk) {
                    mods.push(vk);
                }
            } else {
                main_keys.push(vk);
            }
        }

        if main_keys.is_empty() {
            return Err(HarkError::InvalidInput(format!(
                "press_key 缺少主键: {keys:?}"
            )));
        }

        if mods.is_empty() && main_keys.len() > 1 {
            for (idx, &k) in main_keys.iter().enumerate() {
                if idx > 0 {
                    self.check_user_interrupt(None)?;
                }
                Self::send_inputs(&[Self::make_vk_input(k, false), Self::make_vk_input(k, true)])?;
                if idx + 1 < main_keys.len() {
                    thread::sleep(Duration::from_millis(if human_mode { 65 } else { 42 }));
                }
            }
            return Ok(());
        }

        let mut seq = Vec::new();
        for &m in &mods {
            seq.push(Self::make_vk_input(m, false));
        }
        for &k in &main_keys {
            seq.push(Self::make_vk_input(k, false));
            seq.push(Self::make_vk_input(k, true));
        }
        for &m in mods.iter().rev() {
            seq.push(Self::make_vk_input(m, true));
        }
        Self::send_inputs(&seq)?;
        if human_mode {
            thread::sleep(Duration::from_millis(25));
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
        let send_delta = |sx: i32, sy: i32| -> Result<(), HarkError> {
            let mut inputs = Vec::new();
            if sy != 0 {
                inputs.push(Self::make_mouse_input(0, 0, sy, MOUSEEVENTF_WHEEL.0));
            }
            if sx != 0 {
                inputs.push(Self::make_mouse_input(0, 0, sx, MOUSEEVENTF_HWHEEL.0));
            }
            Self::send_inputs(&inputs)
        };
        if !human_mode {
            return send_delta(dx, dy);
        }
        let mut rng = rand::thread_rng();
        for (sx, sy) in human::split_scroll_steps(dx, dy, &mut rng) {
            self.check_user_interrupt(Some(at))?;
            send_delta(sx, sy)?;
            thread::sleep(Duration::from_millis(rng.gen_range(16..=38)));
        }
        Ok(())
    }

    fn focus_window(
        &self,
        app: &str,
        title_contains: Option<&str>,
    ) -> Result<FocusWindowOutcome, HarkError> {
        crate::windows::ax::raise_matching_window(app, title_contains)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_windows_key_mapping_cmd_maps_to_ctrl() {
        assert_eq!(key_name_to_vk("cmd"), Some(VK_CONTROL.0));
        assert_eq!(key_name_to_vk("command"), Some(VK_CONTROL.0));
        assert_eq!(key_name_to_vk("ctrl"), Some(VK_CONTROL.0));
        assert_eq!(key_name_to_vk("win"), Some(VK_LWIN.0));
        assert_eq!(key_name_to_vk("super"), Some(VK_LWIN.0));
        assert_eq!(key_name_to_vk("meta"), Some(VK_LWIN.0));
        assert_eq!(key_name_to_vk("c"), Some(b'C' as u16));
        assert_eq!(key_name_to_vk("v"), Some(b'V' as u16));
        assert_eq!(key_name_to_vk("enter"), Some(VK_RETURN.0));
        assert_eq!(key_name_to_vk("ARROWDOWN"), Some(VK_DOWN.0));
        assert_eq!(key_name_to_vk("ArrowUp"), Some(VK_UP.0));
        assert_eq!(key_name_to_vk("arrow_left"), Some(VK_LEFT.0));
        assert_eq!(key_name_to_vk("Arrow-Right"), Some(VK_RIGHT.0));
        assert_eq!(key_name_to_vk("PageDown"), Some(VK_NEXT.0));
        assert_eq!(key_name_to_vk("unknown_key"), None);
    }

    #[test]
    fn test_normalize_virtual_coord() {
        // 多显示器：副屏在主屏左侧 (-1920, 0)，总宽 3840，高 1080
        let vscreen = Rect::new(-1920.0, 0.0, 3840.0, 1080.0);
        assert_eq!(normalize_virtual_coord((-1920.0, 0.0), &vscreen), (0, 0));
        assert_eq!(normalize_virtual_coord((1919.0, 1079.0), &vscreen), (65535, 65535));
    }
}
