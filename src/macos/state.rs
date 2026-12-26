//! 系统状态检查：AX 权限、录屏权限、锁屏状态、空闲秒数、窗口与前台应用查询。

#[cfg(target_os = "macos")]
use std::process::Command;

#[cfg(target_os = "macos")]
use crate::macos::sys::{
    self, cf_dict_get_bool, cf_dict_get_i64, cf_dict_get_rect, cf_dict_get_string, CfRef,
    CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex, CFDictionaryGetTypeID, CFGetTypeID,
    CGEventSourceSecondsSinceLastEventType, CGPreflightScreenCaptureAccess,
    CGSessionCopyCurrentDictionary, CGWindowListCopyWindowInfo, kCGAnyInputEventType,
    kCGEventSourceStateHIDSystemState, kCGWindowListExcludeDesktopElements,
    kCGWindowListOptionAll, kCGWindowListOptionOnScreenOnly, kCGNullWindowID, AXIsProcessTrusted,
};
use crate::types::{Rect, WindowInfo};

#[derive(Debug, Clone, Copy)]
pub struct SessionState {
    pub screen_locked: bool,
    pub on_console: bool,
}

/// 检查辅助功能（Accessibility）权限。
#[cfg(target_os = "macos")]
pub fn check_accessibility() -> bool {
    unsafe { AXIsProcessTrusted() }
}

/// 检查屏幕录制（Screen Recording）权限（零弹窗预检）。
#[cfg(target_os = "macos")]
pub fn check_screen_recording() -> bool {
    unsafe { CGPreflightScreenCaptureAccess() }
}

/// 检查锁屏状态与是否在控制台会话。
#[cfg(target_os = "macos")]
pub fn session_state() -> SessionState {
    let dict = CfRef::new(unsafe { CGSessionCopyCurrentDictionary() });
    let Some(dict) = dict else {
        return SessionState {
            screen_locked: false,
            on_console: true,
        };
    };
    let screen_locked = cf_dict_get_bool(dict.as_ptr(), "CGSSessionScreenIsLocked").unwrap_or(false);
    let on_console = cf_dict_get_bool(dict.as_ptr(), "kCGSessionOnConsoleKey").unwrap_or(true);
    SessionState {
        screen_locked,
        on_console,
    }
}

/// 返回用户距离上一次键鼠输入事件经过的秒数。
#[cfg(target_os = "macos")]
pub fn idle_seconds() -> f64 {
    let secs = unsafe {
        CGEventSourceSecondsSinceLastEventType(
            kCGEventSourceStateHIDSystemState,
            kCGAnyInputEventType,
        )
    };
    if secs.is_finite() && secs >= 0.0 {
        (secs * 100.0).round() / 100.0
    } else {
        0.0
    }
}

/// 枚举窗口列表（保持 macOS Z-Order，从前到后）。
#[cfg(target_os = "macos")]
pub fn list_windows(on_screen_only: bool) -> Vec<WindowInfo> {
    let opts = if on_screen_only {
        kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements
    } else {
        kCGWindowListOptionAll
    };
    let arr = CfRef::new(unsafe { CGWindowListCopyWindowInfo(opts, kCGNullWindowID) });
    let Some(arr) = arr else {
        return Vec::new();
    };
    if unsafe { CFGetTypeID(arr.as_ptr()) != CFArrayGetTypeID() } {
        return Vec::new();
    }
    let count = unsafe { CFArrayGetCount(arr.as_ptr()) };
    let mut windows = Vec::new();
    for i in 0..count {
        let dict = unsafe { CFArrayGetValueAtIndex(arr.as_ptr(), i) };
        if dict.is_null() || unsafe { CFGetTypeID(dict) != CFDictionaryGetTypeID() } {
            continue;
        }
        let layer = cf_dict_get_i64(dict, "kCGWindowLayer").unwrap_or(0) as i32;
        // 仅保留常规应用窗口（跳过状态栏、屏保等系统层）
        if layer != 0 {
            continue;
        }
        let bounds = cf_dict_get_rect(dict, "kCGWindowBounds").unwrap_or(Rect::new(0.0, 0.0, 0.0, 0.0));
        if bounds.width < 20.0 || bounds.height < 20.0 {
            continue;
        }
        let id = cf_dict_get_i64(dict, "kCGWindowNumber").unwrap_or(0) as u32;
        let pid = cf_dict_get_i64(dict, "kCGWindowOwnerPID").unwrap_or(0) as i32;
        let owner_name = cf_dict_get_string(dict, "kCGWindowOwnerName")
            .map(|s| crate::macos::ax::clean_invisible_chars(&s))
            .unwrap_or_default();
        let title = cf_dict_get_string(dict, "kCGWindowName")
            .map(|s| crate::macos::ax::clean_invisible_chars(&s))
            .unwrap_or_default();
        let is_on_screen = cf_dict_get_bool(dict, "kCGWindowIsOnscreen").unwrap_or(on_screen_only);
        if owner_name.is_empty() && title.is_empty() {
            continue;
        }
        // 跳过极常见的纯后台不可见覆盖层
        if owner_name == "Window Server" || owner_name == "Dock" || owner_name == "Control Center" {
            continue;
        }
        windows.push(WindowInfo {
            id,
            pid,
            owner_name,
            title,
            bounds,
            layer,
            is_on_screen,
        });
    }
    windows
}

/// 判断窗口是否为无标题窄弹出菜单/右键菜单等小浮层（避免被误选为捕获主窗口）。
pub fn is_narrow_popup_overlay(win: &WindowInfo) -> bool {
    win.title.trim().is_empty() && (win.bounds.width < 420.0 || win.bounds.height < 200.0)
}

/// 从按 Z-Order 从前到后排列的可见窗口列表中选择真正的目标主窗口。
/// 若最前方窗口是无标题窄弹出菜单（如钉钉右键菜单），且同 PID 后方存在标准主窗口，
/// 则返回同 PID 主窗口作为 `target_win`，让该弹出菜单自然作为前置 `overlay` 参与合并与网格绘制。
pub fn select_primary_window_from_list(windows: &[WindowInfo]) -> Option<WindowInfo> {
    let top_idx = windows
        .iter()
        .position(|w| w.bounds.width >= 100.0 && w.bounds.height >= 80.0)?;
    let top = &windows[top_idx];
    if is_narrow_popup_overlay(top) {
        if let Some(main_win) = windows[top_idx + 1..].iter().find(|w| {
            w.pid == top.pid && w.bounds.width >= 420.0 && w.bounds.height >= 260.0
        }) {
            return Some(main_win.clone());
        }
    }
    Some(top.clone())
}

/// 查找前台最上层可见普通应用窗口。
#[cfg(target_os = "macos")]
pub fn frontmost_window() -> Option<WindowInfo> {
    let windows = list_windows(true);
    select_primary_window_from_list(&windows)
}

/// 按应用名/标题子串查找目标窗口（大小写不敏感，自动兼容常见中英文应用别名）。
#[cfg(target_os = "macos")]
pub fn find_target_window(app_filter: Option<&str>) -> Option<WindowInfo> {
    let windows = list_windows(true);
    let Some(filter) = app_filter.map(str::trim).filter(|s| !s.is_empty()) else {
        return select_primary_window_from_list(&windows);
    };
    let mut needles = vec![filter.to_lowercase()];
    for alias in crate::macos::input::app_name_aliases(filter) {
        let low = alias.to_lowercase();
        if !needles.contains(&low) {
            needles.push(low);
        }
    }
    // 优先 owner_name 精确匹配，其次 owner_name 子串，最后 title 子串；
    // 同应用存在前置无标题右键菜单时同样自动跳过窄浮层选中主窗口。
    let exact_owner: Vec<WindowInfo> = windows
        .iter()
        .filter(|w| {
            let owner = w.owner_name.to_lowercase();
            needles.contains(&owner) && w.bounds.width >= 80.0
        })
        .cloned()
        .collect();
    if let Some(w) = select_primary_window_from_list(&exact_owner) {
        return Some(w);
    }
    let contains_owner: Vec<WindowInfo> = windows
        .iter()
        .filter(|w| {
            let owner = w.owner_name.to_lowercase();
            needles.iter().any(|n| owner.contains(n.as_str())) && w.bounds.width >= 80.0
        })
        .cloned()
        .collect();
    if let Some(w) = select_primary_window_from_list(&contains_owner) {
        return Some(w);
    }
    windows.into_iter().find(|w| {
        let title = w.title.to_lowercase();
        needles.iter().any(|n| title.contains(n.as_str()))
    })
}

/// 判断 `app_filter` 对应的目标应用窗口是否已经存在且处于前台最顶层。
/// 若目标窗口仅在后台被其他应用遮挡，返回 `false`，以便预激活将其置顶聚焦。
#[cfg(target_os = "macos")]
pub fn is_target_window_frontmost(app_filter: &str) -> bool {
    let Some(target) = find_target_window(Some(app_filter)) else {
        return false;
    };
    let Some(front) = frontmost_window() else {
        return false;
    };
    target.id == front.id || (target.pid > 0 && target.pid == front.pid)
}

/// 获取 macOS 版本字符串（使用 `sw_vers -productVersion`）。
#[cfg(target_os = "macos")]
pub fn macos_version() -> String {
    Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

/// 跨平台系统版本字符串（macOS 委托给 `macos_version`）。
#[cfg(target_os = "macos")]
pub fn os_version() -> String {
    macos_version()
}

/// 查询指定 PID 在屏可见的弹出层/菜单/对话框窗口（layer `0..=101`，尺寸 `>= 24x24`，按 Z-Order 从前到后）。
#[cfg(target_os = "macos")]
pub fn list_same_pid_overlay_windows(pid: i32) -> Vec<WindowInfo> {
    if pid <= 0 {
        return Vec::new();
    }
    let opts = kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements;
    let arr = CfRef::new(unsafe { CGWindowListCopyWindowInfo(opts, kCGNullWindowID) });
    let Some(arr) = arr else {
        return Vec::new();
    };
    if unsafe { CFGetTypeID(arr.as_ptr()) != CFArrayGetTypeID() } {
        return Vec::new();
    }
    let count = unsafe { CFArrayGetCount(arr.as_ptr()) };
    let mut windows = Vec::new();
    for i in 0..count {
        let dict = unsafe { CFArrayGetValueAtIndex(arr.as_ptr(), i) };
        if dict.is_null() || unsafe { CFGetTypeID(dict) != CFDictionaryGetTypeID() } {
            continue;
        }
        let wpid = cf_dict_get_i64(dict, "kCGWindowOwnerPID").unwrap_or(0) as i32;
        if wpid != pid {
            continue;
        }
        let layer = cf_dict_get_i64(dict, "kCGWindowLayer").unwrap_or(0) as i32;
        if !(0..=101).contains(&layer) {
            continue;
        }
        let bounds =
            cf_dict_get_rect(dict, "kCGWindowBounds").unwrap_or(Rect::new(0.0, 0.0, 0.0, 0.0));
        if bounds.width < 24.0 || bounds.height < 24.0 {
            continue;
        }
        let id = cf_dict_get_i64(dict, "kCGWindowNumber").unwrap_or(0) as u32;
        let owner_name = cf_dict_get_string(dict, "kCGWindowOwnerName")
            .map(|s| crate::macos::ax::clean_invisible_chars(&s))
            .unwrap_or_default();
        let title = cf_dict_get_string(dict, "kCGWindowName")
            .map(|s| crate::macos::ax::clean_invisible_chars(&s))
            .unwrap_or_default();
        let is_on_screen = cf_dict_get_bool(dict, "kCGWindowIsOnscreen").unwrap_or(true);
        windows.push(WindowInfo {
            id,
            pid: wpid,
            owner_name,
            title,
            bounds,
            layer,
            is_on_screen,
        });
    }
    windows
}

/// 纯函数：计算目标主窗口与活跃弹出层/右键菜单/对话框的联合截屏区域，返回 `(region, has_overlay)`。
pub fn compute_capture_region(
    main_win: &WindowInfo,
    same_pid_windows: &[WindowInfo],
    screen_bounds: &Rect,
) -> (Rect, bool) {
    let main_pos = same_pid_windows.iter().position(|w| w.id == main_win.id);
    let mut x1 = main_win.bounds.x;
    let mut y1 = main_win.bounds.y;
    let mut x2 = main_win.bounds.right();
    let mut y2 = main_win.bounds.bottom();
    let mut has_overlay = false;

    for (idx, w) in same_pid_windows.iter().enumerate() {
        if w.id == main_win.id {
            continue;
        }
        let in_front_by_zorder = main_pos.map(|mp| idx < mp).unwrap_or(false);
        if w.layer > main_win.layer || in_front_by_zorder {
            has_overlay = true;
            x1 = x1.min(w.bounds.x);
            y1 = y1.min(w.bounds.y);
            x2 = x2.max(w.bounds.right());
            y2 = y2.max(w.bounds.bottom());
        }
    }

    if !has_overlay {
        return (main_win.bounds, false);
    }

    let union = Rect::new(x1, y1, (x2 - x1).max(1.0), (y2 - y1).max(1.0));
    let clipped = union
        .intersect(screen_bounds)
        .filter(|r| r.width >= 1.0 && r.height >= 1.0)
        .unwrap_or(main_win.bounds);
    (clipped, true)
}

/// 纯函数：收集主窗口及其严格位于前方的同进程浮层/弹窗/菜单窗口边界矩形。
/// 排在 `main_win` 后面的同层级后台普通窗口一律排除，避免其幽灵 AX 控件污染主画面。
pub fn collect_foreground_window_rects(
    main_win: &WindowInfo,
    same_pid_windows: &[WindowInfo],
) -> Vec<Rect> {
    let main_pos = same_pid_windows.iter().position(|w| w.id == main_win.id);
    let mut rects = vec![main_win.bounds];

    for (idx, w) in same_pid_windows.iter().enumerate() {
        if w.id == main_win.id {
            continue;
        }
        let in_front_by_zorder = main_pos.map(|mp| idx < mp).unwrap_or(false);
        if w.layer > main_win.layer || in_front_by_zorder {
            rects.push(w.bounds);
        }
    }
    rects
}

/// 返回主显示器逻辑尺寸。
#[cfg(target_os = "macos")]
pub fn main_screen_rect() -> Rect {
    sys::main_display_bounds()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_win(id: u32, layer: i32, x: f64, y: f64, w: f64, h: f64) -> WindowInfo {
        WindowInfo {
            id,
            pid: 100,
            owner_name: "Chrome".to_string(),
            title: String::new(),
            bounds: Rect::new(x, y, w, h),
            layer,
            is_on_screen: true,
        }
    }

    #[test]
    fn test_compute_capture_region_without_overlay() {
        let screen = Rect::new(0.0, 0.0, 1440.0, 900.0);
        let main = mk_win(10, 0, 100.0, 100.0, 800.0, 600.0);
        let behind = mk_win(11, 0, 50.0, 50.0, 900.0, 700.0);
        let (r, has) = compute_capture_region(&main, &[main.clone(), behind], &screen);
        assert!(!has);
        assert_eq!(r, main.bounds);
    }

    #[test]
    fn test_compute_capture_region_with_menu_and_screen_clip() {
        let screen = Rect::new(0.0, 0.0, 1440.0, 900.0);
        let main = mk_win(10, 0, 100.0, 100.0, 800.0, 600.0);
        // 右键菜单层 101，部分超出右/下屏幕边界
        let menu = mk_win(20, 101, 1300.0, 750.0, 220.0, 200.0);
        let (r, has) = compute_capture_region(&main, &[menu, main.clone()], &screen);
        assert!(has);
        assert_eq!(r, Rect::new(100.0, 100.0, 1340.0, 800.0));
    }

    #[test]
    fn test_compute_capture_region_with_front_dialog_same_layer() {
        let screen = Rect::new(0.0, 0.0, 1440.0, 900.0);
        let main = mk_win(10, 0, 200.0, 200.0, 600.0, 400.0);
        // 同 layer=0 但 Z-Order 在主窗口之前的对话框
        let dialog = mk_win(12, 0, 150.0, 180.0, 300.0, 250.0);
        let (r, has) = compute_capture_region(&main, &[dialog, main.clone()], &screen);
        assert!(has);
        assert_eq!(r, Rect::new(150.0, 180.0, 650.0, 420.0));
    }

    #[test]
    fn test_collect_foreground_window_rects_excludes_background_windows() {
        let main = mk_win(10, 0, 100.0, 100.0, 960.0, 640.0);
        let front_menu = mk_win(20, 101, 200.0, 200.0, 160.0, 120.0);
        let front_dialog = mk_win(21, 0, 150.0, 150.0, 320.0, 220.0);
        let bg_same_layer = mk_win(30, 0, 120.0, 120.0, 960.0, 640.0);
        let bg_same_layer_2 = mk_win(31, 0, 130.0, 130.0, 960.0, 640.0);

        let rects = collect_foreground_window_rects(
            &main,
            &[front_menu.clone(), front_dialog.clone(), main.clone(), bg_same_layer, bg_same_layer_2],
        );
        assert_eq!(rects.len(), 3);
        assert_eq!(rects[0], main.bounds);
        assert_eq!(rects[1], front_menu.bounds);
        assert_eq!(rects[2], front_dialog.bounds);
    }

    #[test]
    fn test_select_primary_window_skips_narrow_context_menu_overlay() {
        let screen = Rect::new(0.0, 0.0, 1440.0, 900.0);
        let mut menu = mk_win(50, 0, 520.0, 260.0, 200.0, 400.0);
        menu.pid = 777;
        menu.owner_name = "DingTalk".to_string();
        menu.title = String::new();

        let mut main = mk_win(51, 0, 40.0, 40.0, 1385.0, 856.0);
        main.pid = 777;
        main.owner_name = "DingTalk".to_string();
        main.title = "钉钉".to_string();

        let list = vec![menu.clone(), main.clone()];
        let picked = select_primary_window_from_list(&list).expect("应选中主窗口");
        assert_eq!(picked.id, main.id);

        let (_region, has_overlay) = compute_capture_region(&picked, &list, &screen);
        assert!(has_overlay, "右键菜单应作为前置 overlay 参与合并与网格绘制");

        // 若无同 PID 标准主窗口，则退回返回 top 本身
        let only_menu = vec![menu.clone()];
        assert_eq!(select_primary_window_from_list(&only_menu).unwrap().id, menu.id);
    }
}
