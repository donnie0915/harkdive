//! Windows 系统状态检查：Per-Monitor DPI V2 初始化、锁屏/空闲秒数、Esc/光标探测与顶层窗口枚举。

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;
use std::sync::Once;

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, BOOL, HWND, LPARAM, POINT, RECT};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, SwitchDesktop, DESKTOP_SWITCHDESKTOP,
};
use windows::Win32::System::SystemInformation::{GetTickCount, GetVersionExW, OSVERSIONINFOW};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetLastInputInfo, LASTINPUTINFO, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowLongW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, SetProcessDPIAware, GWL_EXSTYLE, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WS_EX_TOOLWINDOW,
};

use crate::macos::ax::clean_invisible_chars;
use crate::macos::input::app_name_aliases;
pub use crate::macos::state::{
    collect_foreground_window_rects, compute_capture_region, is_narrow_popup_overlay,
    select_primary_window_from_list, SessionState,
};
use crate::types::{Rect, WindowInfo};

/// 幂等初始化 Per-Monitor DPI Aware V2（失败时优雅回退到 `SetProcessDPIAware`）。
pub fn ensure_dpi_aware() {
    static INIT: Once = Once::new();
    INIT.call_once(|| unsafe {
        if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_err() {
            let _ = SetProcessDPIAware();
        }
    });
}

/// Windows 平台无需 macOS TCC 辅助功能授权，默认返回 `true`。
pub fn check_accessibility() -> bool {
    ensure_dpi_aware();
    true
}

/// Windows 平台无需 macOS TCC 屏幕录制授权，默认返回 `true`。
pub fn check_screen_recording() -> bool {
    ensure_dpi_aware();
    true
}

/// 判断当前输入桌面是否处于锁屏/安全桌面状态。
pub fn is_screen_locked() -> bool {
    unsafe {
        match OpenInputDesktop(Default::default(), false, DESKTOP_SWITCHDESKTOP) {
            Ok(desk) => {
                let can_switch = SwitchDesktop(desk).is_ok();
                let _ = CloseDesktop(desk);
                !can_switch
            }
            Err(_) => true,
        }
    }
}

/// 返回会话状态（锁屏 + 控制台活跃）。
pub fn session_state() -> SessionState {
    let locked = is_screen_locked();
    SessionState {
        screen_locked: locked,
        on_console: true,
    }
}

/// 返回距离用户上一次键鼠输入经过的秒数。
pub fn idle_seconds() -> f64 {
    unsafe {
        let mut lii = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if !GetLastInputInfo(&mut lii).as_bool() {
            return 0.0;
        }
        let now = GetTickCount();
        let diff_ms = now.wrapping_sub(lii.dwTime);
        (diff_ms as f64) / 1000.0
    }
}

/// 检测物理 Escape 键是否正处于按下状态。
pub fn is_escape_pressed() -> bool {
    unsafe { (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x8000) != 0 }
}

/// 获取当前光标绝对屏幕坐标（物理像素）。
pub fn current_mouse_pos() -> Option<(f64, f64)> {
    ensure_dpi_aware();
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            Some((pt.x as f64, pt.y as f64))
        } else {
            None
        }
    }
}

/// 返回主显示器像素矩形。
pub fn main_screen_rect() -> Rect {
    ensure_dpi_aware();
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN).max(1) as f64;
        let h = GetSystemMetrics(SM_CYSCREEN).max(1) as f64;
        Rect::new(0.0, 0.0, w, h)
    }
}

/// 返回跨多显示器的虚拟桌面矩形 `(x, y, width, height)`。
pub fn virtual_screen_rect() -> Rect {
    ensure_dpi_aware();
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN) as f64;
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN) as f64;
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1) as f64;
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1) as f64;
        Rect::new(x, y, w, h)
    }
}

/// 返回 Windows 版本号字符串。
pub fn os_version() -> String {
    unsafe {
        let mut info = OSVERSIONINFOW {
            dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        if GetVersionExW(&mut info).is_ok() {
            format!(
                "Windows {}.{}.{}",
                info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber
            )
        } else {
            "Windows".to_string()
        }
    }
}

/// 读取窗口标题（清洗零宽隐形字符）。
pub fn get_window_title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        if copied <= 0 {
            return String::new();
        }
        let raw = OsString::from_wide(&buf[..copied as usize])
            .to_string_lossy()
            .into_owned();
        clean_invisible_chars(&raw)
    }
}

/// 通过进程 ID 解析进程短名称（如 `chrome`、`WeChat`、`notepad`）。
pub fn get_process_name(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = vec![0u16; 1024];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || size == 0 {
            return String::new();
        }
        let full = OsString::from_wide(&buf[..size as usize])
            .to_string_lossy()
            .into_owned();
        Path::new(&full)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(clean_invisible_chars)
            .unwrap_or_default()
    }
}

/// 读取窗口边界矩形。
pub fn get_window_rect(hwnd: HWND) -> Option<Rect> {
    unsafe {
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() {
            return None;
        }
        let w = (r.right - r.left) as f64;
        let h = (r.bottom - r.top) as f64;
        if w > 0.0 && h > 0.0 {
            Some(Rect::new(r.left as f64, r.top as f64, w, h))
        } else {
            None
        }
    }
}

struct EnumCtx {
    on_screen_only: bool,
    windows: Vec<WindowInfo>,
}

unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumCtx);
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    let iconic = IsIconic(hwnd).as_bool();
    if ctx.on_screen_only && iconic {
        return BOOL(1);
    }
    let title = get_window_title(hwnd);
    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 && title.is_empty() {
        return BOOL(1);
    }
    let bounds = match get_window_rect(hwnd) {
        Some(r) => r,
        None if !ctx.on_screen_only && iconic => Rect::new(0.0, 0.0, 0.0, 0.0),
        None => return BOOL(1),
    };
    if ctx.on_screen_only && (bounds.width < 16.0 || bounds.height < 16.0) {
        return BOOL(1);
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let owner_name = get_process_name(pid);
    if owner_name.is_empty() && title.is_empty() {
        return BOOL(1);
    }

    ctx.windows.push(WindowInfo {
        id: hwnd.0 as usize as u32,
        pid: pid as i32,
        owner_name,
        title,
        bounds,
        layer: 0,
        is_on_screen: !iconic,
    });
    BOOL(1)
}

/// 枚举当前桌面顶层可见窗口（按 Z-Order 从前到后排序）。
pub fn list_windows(on_screen_only: bool) -> Vec<WindowInfo> {
    ensure_dpi_aware();
    let mut ctx = EnumCtx {
        on_screen_only,
        windows: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_windows_proc), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.windows
}

/// 返回当前前台窗口信息。
pub fn frontmost_window() -> Option<WindowInfo> {
    ensure_dpi_aware();
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    let owner_name = get_process_name(pid);
    let title = get_window_title(hwnd);
    let bounds = get_window_rect(hwnd).unwrap_or_else(main_screen_rect);
    Some(WindowInfo {
        id: hwnd.0 as usize as u32,
        pid: pid as i32,
        owner_name,
        title,
        bounds,
        layer: 0,
        is_on_screen: true,
    })
}

/// 构建含中英文别名的匹配关键词列表（小写去重）。
pub fn build_app_needles(filter: &str) -> Vec<String> {
    let trimmed = filter.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut needles = vec![trimmed.to_lowercase()];
    for alias in app_name_aliases(trimmed) {
        let low = alias.to_lowercase();
        if !needles.contains(&low) {
            needles.push(low);
        }
    }
    needles
}

/// 按可选应用名/标题子串查找最佳目标窗口。
pub fn find_target_window(app_filter: Option<&str>) -> Option<WindowInfo> {
    let windows = list_windows(true);
    let Some(filter) = app_filter.map(str::trim).filter(|s| !s.is_empty()) else {
        return frontmost_window().or_else(|| select_primary_window_from_list(&windows));
    };
    let needles = build_app_needles(filter);

    if let Some(w) = windows.iter().find(|w| {
        let owner = w.owner_name.to_lowercase();
        needles.contains(&owner) && !is_narrow_popup_overlay(w)
    }) {
        return Some(w.clone());
    }
    windows
        .into_iter()
        .find(|w| {
            let owner = w.owner_name.to_lowercase();
            let title = w.title.to_lowercase();
            needles
                .iter()
                .any(|n| owner.contains(n) || title.contains(n))
                && !is_narrow_popup_overlay(w)
        })
}

/// 判断目标应用是否已处于前台。
pub fn is_target_window_frontmost(app_filter: &str) -> bool {
    let Some(front) = frontmost_window() else {
        return false;
    };
    let needles = build_app_needles(app_filter);
    let owner = front.owner_name.to_lowercase();
    let title = front.title.to_lowercase();
    needles
        .iter()
        .any(|n| owner == *n || owner.contains(n) || title.contains(n))
}

/// 枚举与 `pid` 同进程的可见小浮层/弹出窗口（如右键菜单/对话框）。
pub fn list_same_pid_overlay_windows(pid: i32) -> Vec<WindowInfo> {
    list_windows(true)
        .into_iter()
        .filter(|w| w.pid == pid && w.bounds.width >= 40.0 && w.bounds.height >= 24.0)
        .collect()
}
