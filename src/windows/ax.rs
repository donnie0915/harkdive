//! Windows UI Automation（`IUIAutomation`）原生控件树提取、标准角色映射与窗口置顶/断言。

use std::collections::VecDeque;

use windows::core::Interface;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationValuePattern,
    UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId,
    UIA_DataItemControlTypeId, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
    UIA_HyperlinkControlTypeId, UIA_ListItemControlTypeId, UIA_MenuItemControlTypeId,
    UIA_RadioButtonControlTypeId, UIA_SliderControlTypeId, UIA_SpinnerControlTypeId,
    UIA_TabControlTypeId, UIA_TabItemControlTypeId, UIA_TextControlTypeId,
    UIA_ToolBarControlTypeId, UIA_TreeItemControlTypeId, UIA_ValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE,
};

pub use crate::macos::ax::{
    clean_invisible_chars, filter_elements_for_task, format_elements_for_prompt,
    format_elements_for_prompt_filtered, is_cramped_browser_tab, is_oversized_empty_placeholder,
    is_top_browser_tab, label_limit_for_role, matches_window_substr, needle_matches_app_identity,
    FocusWindowOutcome,
};
use crate::types::{HarkError, Rect, UiElement, WindowInfo};
use crate::windows::state;

const MAX_ELEMENTS: usize = 320;
const MAX_VISITED: usize = 3200;

/// 将 UI Automation `ControlTypeId` 映射为与 Prompt 一致的标准语义角色名。
pub fn uia_control_type_to_role(control_type: i32) -> Option<&'static str> {
    match control_type {
        x if x == UIA_ButtonControlTypeId.0 => Some("AXButton"),
        x if x == UIA_EditControlTypeId.0 => Some("AXTextField"),
        x if x == UIA_DocumentControlTypeId.0 => Some("AXTextArea"),
        x if x == UIA_CheckBoxControlTypeId.0 => Some("AXCheckBox"),
        x if x == UIA_RadioButtonControlTypeId.0 => Some("AXRadioButton"),
        x if x == UIA_ComboBoxControlTypeId.0 => Some("AXComboBox"),
        x if x == UIA_HyperlinkControlTypeId.0 => Some("AXLink"),
        x if x == UIA_MenuItemControlTypeId.0 => Some("AXMenuItem"),
        x if x == UIA_TabItemControlTypeId.0 => Some("AXTab"),
        x if x == UIA_TextControlTypeId.0 => Some("AXStaticText"),
        x if x == UIA_ListItemControlTypeId.0 => Some("AXRow"),
        x if x == UIA_DataItemControlTypeId.0 => Some("AXCell"),
        x if x == UIA_TreeItemControlTypeId.0 => Some("AXRow"),
        x if x == UIA_SliderControlTypeId.0 => Some("AXSlider"),
        x if x == UIA_SpinnerControlTypeId.0 => Some("AXIncrementor"),
        _ => None,
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect()
    }
}

fn init_com_for_thread() {
    // 忽略 RPC_E_CHANGED_MODE（当前线程已被初始化为 STA 等模式，仍可正常使用 UIA）
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn read_value_pattern(el: &IUIAutomationElement) -> String {
    unsafe {
        let Ok(pat) = el.GetCurrentPattern(UIA_ValuePatternId) else {
            return String::new();
        };
        let Ok(vp) = pat.cast::<IUIAutomationValuePattern>() else {
            return String::new();
        };
        vp.CurrentValue()
            .map(|b| clean_invisible_chars(&b.to_string()))
            .unwrap_or_default()
    }
}

/// 使用 UI Automation 对指定窗口 `HWND`（或桌面）执行带深度与数量上限的 BFS 提取。
pub fn extract_elements_for_window(
    window_id: Option<u32>,
    region: &Rect,
    max_depth: usize,
) -> Vec<UiElement> {
    state::ensure_dpi_aware();
    init_com_for_thread();

    let automation: IUIAutomation = unsafe {
        match CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) {
            Ok(a) => a,
            Err(_) => return Vec::new(),
        }
    };

    let root = unsafe {
        if let Some(wid) = window_id {
            let hwnd = HWND(wid as usize as *mut std::ffi::c_void);
            match automation.ElementFromHandle(hwnd) {
                Ok(el) => el,
                Err(_) => return Vec::new(),
            }
        } else {
            match automation.GetRootElement() {
                Ok(el) => el,
                Err(_) => return Vec::new(),
            }
        }
    };

    let walker = unsafe {
        match automation.ControlViewWalker() {
            Ok(w) => w,
            Err(_) => return Vec::new(),
        }
    };

    let mut queue: VecDeque<(IUIAutomationElement, usize)> = VecDeque::new();
    queue.push_back((root, 0));
    let mut elements = Vec::new();
    let mut visited = 0usize;
    let effective_max_depth = max_depth.clamp(1, 20);

    while let Some((node, depth)) = queue.pop_front() {
        if elements.len() >= MAX_ELEMENTS || visited >= MAX_VISITED {
            break;
        }
        visited += 1;

        let (role_opt, bounds_opt, title, value) = unsafe {
            let ct = node.CurrentControlType().map(|c| c.0).unwrap_or(-1);
            let role = uia_control_type_to_role(ct);
            let rect = node.CurrentBoundingRectangle().ok().and_then(|r| {
                let w = (r.right - r.left) as f64;
                let h = (r.bottom - r.top) as f64;
                if w >= 2.0 && h >= 2.0 && w.is_finite() && h.is_finite() {
                    Some(Rect::new(r.left as f64, r.top as f64, w, h))
                } else {
                    None
                }
            });
            let name = node
                .CurrentName()
                .map(|b| clean_invisible_chars(&b.to_string()))
                .unwrap_or_default();
            let val = if matches!(role, Some("AXTextField" | "AXTextArea" | "AXComboBox")) {
                read_value_pattern(&node)
            } else {
                String::new()
            };
            (role, rect, name, val)
        };

        if let (Some(role), Some(bounds)) = (role_opt, bounds_opt) {
            if depth > 0 && region.intersect(&bounds).is_some() {
                let limit = label_limit_for_role(role);
                let title_t = truncate_chars(&title, limit);
                let value_t = truncate_chars(&value, limit);
                let has_label = !title_t.is_empty() || !value_t.is_empty();
                let is_input = matches!(
                    role,
                    "AXTextField" | "AXTextArea" | "AXComboBox" | "AXCheckBox" | "AXRadioButton"
                );
                if (has_label || is_input)
                    && !is_oversized_empty_placeholder(role, has_label, &bounds)
                {
                    let ref_id = format!("@e{}", elements.len() + 1);
                    let norm_center = bounds.norm_center_in(region);
                    let norm_bounds = bounds.norm_bounds_in(region);
                    elements.push(UiElement {
                        ref_id,
                        role: role.to_string(),
                        title: title_t,
                        value: value_t,
                        description: String::new(),
                        bounds,
                        norm_center,
                        norm_bounds,
                    });
                }
            }
        }

        if depth < effective_max_depth && elements.len() < MAX_ELEMENTS && visited < MAX_VISITED {
            unsafe {
                let mut child_opt = walker.GetFirstChildElement(&node).ok();
                while let Some(child) = child_opt {
                    if visited + queue.len() >= MAX_VISITED {
                        break;
                    }
                    let next = walker.GetNextSiblingElement(&child).ok();
                    queue.push_back((child, depth + 1));
                    child_opt = next;
                }
            }
        }
    }

    elements
}

/// 激活并置顶匹配 `app_name`（及可选 `title_contains`）的目标窗口。
/// 若目标窗口最小化，自动调用 `ShowWindow(hwnd, SW_RESTORE)` 恢复。
pub fn raise_matching_window(
    app_name: &str,
    title_contains: Option<&str>,
) -> Result<FocusWindowOutcome, HarkError> {
    state::ensure_dpi_aware();
    let trimmed_app = app_name.trim();
    if trimmed_app.is_empty() {
        return Err(HarkError::InvalidInput("focus_window 缺少 app 参数".to_string()));
    }
    let needles = state::build_app_needles(trimmed_app);
    let title_needle = title_contains
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase());

    let windows = state::list_windows(false);
    let mut app_windows: Vec<&WindowInfo> = windows
        .iter()
        .filter(|w| {
            let owner = w.owner_name.to_lowercase();
            let title = w.title.to_lowercase();
            needles
                .iter()
                .any(|n| owner == *n || owner.contains(n) || title.contains(n))
        })
        .collect();

    if app_windows.is_empty() {
        return Ok(FocusWindowOutcome {
            matched: false,
            message: format!("未找到运行中的目标应用窗口: {trimmed_app}"),
        });
    }

    // 若指定了 title_contains，优先精确匹配标题
    let chosen: Option<&WindowInfo> = if let Some(ref tn) = title_needle {
        app_windows
            .iter()
            .copied()
            .find(|w| w.title.to_lowercase().contains(tn))
            .or_else(|| {
                app_windows
                    .iter()
                    .copied()
                    .find(|w| needle_matches_app_identity(trimmed_app, &w.owner_name, tn))
            })
    } else {
        // 未指定标题时按窗口面积从大到小选主窗口
        app_windows.sort_by(|a, b| {
            let area_a = a.bounds.width * a.bounds.height;
            let area_b = b.bounds.width * b.bounds.height;
            area_b
                .partial_cmp(&area_a)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        app_windows.first().copied()
    };

    let Some(win) = chosen else {
        let titles: Vec<String> = app_windows
            .iter()
            .filter(|w| !w.title.is_empty())
            .take(6)
            .map(|w| w.title.clone())
            .collect();
        return Ok(FocusWindowOutcome {
            matched: false,
            message: format!(
                "未匹配到标题包含 \"{}\" 的窗口；当前可见窗口: {}",
                title_contains.unwrap_or(""),
                titles.join(" | ")
            ),
        });
    };

    let hwnd = HWND(win.id as usize as *mut std::ffi::c_void);
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
    }

    let label = if win.title.is_empty() {
        format!("[{}]", win.owner_name)
    } else {
        format!("[{} | {}]", win.owner_name, win.title)
    };
    Ok(FocusWindowOutcome {
        matched: true,
        message: format!("已置顶窗口 {label}"),
    })
}

/// 断言当前目标窗口标题/应用名包含 `substr`；否则返回 `SafetyAbort`（退出码 5）。
pub fn assert_window_title(app_filter: Option<&str>, substr: &str) -> Result<WindowInfo, HarkError> {
    let win = state::find_target_window(app_filter).ok_or_else(|| {
        HarkError::SafetyAbort(format!(
            "窗口断言失败：未找到可见目标窗口（预期包含 \"{substr}\"）"
        ))
    })?;
    if matches_window_substr(&win.owner_name, &win.title, substr) {
        Ok(win)
    } else {
        Err(HarkError::SafetyAbort(format!(
            "窗口断言失败：当前窗口为 [{} | {}]，不包含 \"{}\"",
            win.owner_name, win.title, substr
        )))
    }
}

/// 零截屏极速读取当前目标窗口（或前台窗口）的 UIA 控件列表（供 `repeat_keys` 毫秒级状态监测使用）。
/// 若窗口内含有浏览器网页正文 `Document` 节点，自动剪枝跳过标签栏/工具栏直达正文。
pub fn quick_window_elements(app_filter: Option<&str>) -> Vec<UiElement> {
    let Some(win) = state::find_target_window(app_filter) else {
        return Vec::new();
    };
    state::ensure_dpi_aware();
    init_com_for_thread();

    let automation: IUIAutomation = unsafe {
        match CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) {
            Ok(a) => a,
            Err(_) => return Vec::new(),
        }
    };
    let hwnd = HWND(win.id as usize as *mut std::ffi::c_void);
    let Ok(win_root) = (unsafe { automation.ElementFromHandle(hwnd) }) else {
        return Vec::new();
    };
    let Ok(walker) = (unsafe { automation.ControlViewWalker() }) else {
        return Vec::new();
    };

    // 浅层查找网页正文 Document 节点，跳过 Tab / ToolBar
    let mut doc_root: Option<IUIAutomationElement> = None;
    let mut search_q: VecDeque<(IUIAutomationElement, usize)> = VecDeque::new();
    search_q.push_back((win_root.clone(), 0));
    let mut checked = 0usize;
    while let Some((node, d)) = search_q.pop_front() {
        if checked >= 64 {
            break;
        }
        checked += 1;
        let ct = unsafe { node.CurrentControlType().map(|c| c.0).unwrap_or(-1) };
        if ct == UIA_DocumentControlTypeId.0 {
            doc_root = Some(node);
            break;
        }
        if d >= 6 || ct == UIA_TabControlTypeId.0 || ct == UIA_ToolBarControlTypeId.0 {
            continue;
        }
        unsafe {
            let mut c_opt = walker.GetFirstChildElement(&node).ok();
            let mut count = 0;
            while let Some(c) = c_opt {
                if count >= 24 {
                    break;
                }
                count += 1;
                let next = walker.GetNextSiblingElement(&c).ok();
                search_q.push_back((c, d + 1));
                c_opt = next;
            }
        }
    }

    if let Some(doc) = doc_root {
        let mut queue: VecDeque<(IUIAutomationElement, usize)> = VecDeque::new();
        queue.push_back((doc, 1));
        let mut elements = Vec::new();
        let mut visited = 0usize;
        while let Some((node, depth)) = queue.pop_front() {
            if elements.len() >= MAX_ELEMENTS || visited >= MAX_VISITED {
                break;
            }
            visited += 1;
            let (role_opt, bounds_opt, title, value) = unsafe {
                let ct = node.CurrentControlType().map(|c| c.0).unwrap_or(-1);
                let role = uia_control_type_to_role(ct);
                let rect = node.CurrentBoundingRectangle().ok().and_then(|r| {
                    let w = (r.right - r.left) as f64;
                    let h = (r.bottom - r.top) as f64;
                    if w >= 2.0 && h >= 2.0 && w.is_finite() && h.is_finite() {
                        Some(Rect::new(r.left as f64, r.top as f64, w, h))
                    } else {
                        None
                    }
                });
                let name = node
                    .CurrentName()
                    .map(|b| clean_invisible_chars(&b.to_string()))
                    .unwrap_or_default();
                let val = if matches!(role, Some("AXTextField" | "AXTextArea" | "AXComboBox")) {
                    read_value_pattern(&node)
                } else {
                    String::new()
                };
                (role, rect, name, val)
            };
            if let (Some(role), Some(bounds)) = (role_opt, bounds_opt) {
                if win.bounds.intersect(&bounds).is_some() && (!title.is_empty() || !value.is_empty()) {
                    let ref_id = format!("@e{}", elements.len() + 1);
                    elements.push(UiElement {
                        ref_id,
                        role: role.to_string(),
                        title: truncate_chars(&title, label_limit_for_role(role)),
                        value: truncate_chars(&value, label_limit_for_role(role)),
                        description: String::new(),
                        bounds,
                        norm_center: bounds.norm_center_in(&win.bounds),
                        norm_bounds: bounds.norm_bounds_in(&win.bounds),
                    });
                }
            }
            if depth < 10 {
                unsafe {
                    let mut child_opt = walker.GetFirstChildElement(&node).ok();
                    while let Some(child) = child_opt {
                        if visited + queue.len() >= MAX_VISITED {
                            break;
                        }
                        let next = walker.GetNextSiblingElement(&child).ok();
                        queue.push_back((child, depth + 1));
                        child_opt = next;
                    }
                }
            }
        }
        if !elements.is_empty() {
            return elements;
        }
    }

    extract_elements_for_window(Some(win.id), &win.bounds, 10)
}

fn is_power2_tile_label(raw: &str) -> bool {
    let Ok(v) = raw.trim().parse::<u32>() else {
        return false;
    };
    (2..=65536).contains(&v) && v.is_power_of_two()
}

fn count_power2_tile_elements(elems: &[UiElement]) -> usize {
    elems
        .iter()
        .filter(|el| {
            let text = if !el.value.is_empty() {
                el.value.as_str()
            } else {
                el.title.as_str()
            };
            is_power2_tile_label(text)
        })
        .count()
}

fn is_valid_board_container_rect(w: f64, h: f64) -> bool {
    if !w.is_finite() || !h.is_finite() || w < 180.0 || h < 180.0 {
        return false;
    }
    let ratio = w / h;
    (0.65..=1.55).contains(&ratio)
}

/// 会话级高速窗口探针（Windows UIA）：缓存目标窗口 `HWND`、网页 `Document` 节点及可选的 4×4 棋盘正方形子容器，减少循环内重复查找开销。
pub struct FastWindowProbe {
    app_filter: Option<String>,
    doc_root: Option<IUIAutomationElement>,
    board_subroot: Option<IUIAutomationElement>,
    want_board_lock: bool,
    board_lock_attempted: bool,
    walker: Option<windows::Win32::UI::Accessibility::IUIAutomationTreeWalker>,
    win_id: Option<u32>,
    region: Rect,
}

impl FastWindowProbe {
    pub fn new(app_filter: Option<&str>) -> Self {
        Self::with_board_focus(app_filter, false)
    }

    pub fn with_board_focus(app_filter: Option<&str>, want_board_lock: bool) -> Self {
        let mut p = Self {
            app_filter: app_filter.map(String::from),
            doc_root: None,
            board_subroot: None,
            want_board_lock,
            board_lock_attempted: false,
            walker: None,
            win_id: None,
            region: Rect::new(0.0, 0.0, 1920.0, 1080.0),
        };
        p.refresh_handle();
        p
    }

    fn refresh_handle(&mut self) {
        self.doc_root = None;
        self.board_subroot = None;
        self.board_lock_attempted = false;
        self.walker = None;
        let Some(win) = state::find_target_window(self.app_filter.as_deref()) else {
            return;
        };
        self.win_id = Some(win.id);
        self.region = win.bounds;
        state::ensure_dpi_aware();
        init_com_for_thread();

        let Ok(automation): Result<IUIAutomation, _> =
            (unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) })
        else {
            return;
        };
        let hwnd = HWND(win.id as usize as *mut std::ffi::c_void);
        let Ok(win_root) = (unsafe { automation.ElementFromHandle(hwnd) }) else {
            return;
        };
        let Ok(walker) = (unsafe { automation.ControlViewWalker() }) else {
            return;
        };

        let mut search_q: VecDeque<(IUIAutomationElement, usize)> = VecDeque::new();
        search_q.push_back((win_root, 0));
        let mut checked = 0usize;
        while let Some((node, d)) = search_q.pop_front() {
            if checked >= 64 {
                break;
            }
            checked += 1;
            let ct = unsafe { node.CurrentControlType().map(|c| c.0).unwrap_or(-1) };
            if ct == UIA_DocumentControlTypeId.0 {
                self.doc_root = Some(node);
                break;
            }
            if d >= 6 || ct == UIA_TabControlTypeId.0 || ct == UIA_ToolBarControlTypeId.0 {
                continue;
            }
            unsafe {
                let mut c_opt = walker.GetFirstChildElement(&node).ok();
                let mut count = 0;
                while let Some(c) = c_opt {
                    if count >= 24 {
                        break;
                    }
                    count += 1;
                    let next = walker.GetNextSiblingElement(&c).ok();
                    search_q.push_back((c, d + 1));
                    c_opt = next;
                }
            }
        }
        self.walker = Some(walker);
    }

    fn read_from_element(&self, root: &IUIAutomationElement) -> Vec<UiElement> {
        let Some(ref walker) = self.walker else {
            return Vec::new();
        };
        let mut queue: VecDeque<(IUIAutomationElement, usize)> = VecDeque::new();
        queue.push_back((root.clone(), 1));
        let mut elements = Vec::new();
        let mut visited = 0usize;
        while let Some((node, depth)) = queue.pop_front() {
            if elements.len() >= 160 || visited >= 420 {
                break;
            }
            visited += 1;
            let ct = unsafe { node.CurrentControlType().map(|c| c.0).unwrap_or(-1) };
            if let Some(role) = uia_control_type_to_role(ct) {
                let name = unsafe {
                    node.CurrentName()
                        .map(|b| clean_invisible_chars(&b.to_string()))
                        .unwrap_or_default()
                };
                if !name.is_empty() {
                    if let Ok(r) = unsafe { node.CurrentBoundingRectangle() } {
                        let w = (r.right - r.left) as f64;
                        let h = (r.bottom - r.top) as f64;
                        if w >= 2.0 && h >= 2.0 {
                            let bounds = Rect::new(r.left as f64, r.top as f64, w, h);
                            if self.region.intersect(&bounds).is_some() {
                                let ref_id = format!("@e{}", elements.len() + 1);
                                elements.push(UiElement {
                                    ref_id,
                                    role: role.to_string(),
                                    title: truncate_chars(&name, 120),
                                    value: String::new(),
                                    description: String::new(),
                                    bounds,
                                    norm_center: bounds.norm_center_in(&self.region),
                                    norm_bounds: bounds.norm_bounds_in(&self.region),
                                });
                            }
                        }
                    }
                }
            }
            if depth < 12 && ct != UIA_TextControlTypeId.0 {
                unsafe {
                    let mut child_opt = walker.GetFirstChildElement(&node).ok();
                    while let Some(child) = child_opt {
                        if visited + queue.len() >= 600 {
                            break;
                        }
                        let next = walker.GetNextSiblingElement(&child).ok();
                        queue.push_back((child, depth + 1));
                        child_opt = next;
                    }
                }
            }
        }
        elements
    }

    fn try_find_square_board_subroot(&self, expected_tiles: usize) -> Option<IUIAutomationElement> {
        if expected_tiles < 2 {
            return None;
        }
        let (Some(ref doc), Some(ref walker)) = (&self.doc_root, &self.walker) else {
            return None;
        };
        let mut curr = doc.clone();
        let mut best: Option<IUIAutomationElement> = None;

        for _ in 0..8 {
            let mut next_match: Option<IUIAutomationElement> = None;
            unsafe {
                let mut child_opt = walker.GetFirstChildElement(&curr).ok();
                let mut count = 0usize;
                while let Some(child) = child_opt {
                    if count >= 32 {
                        break;
                    }
                    count += 1;
                    let next = walker.GetNextSiblingElement(&child).ok();
                    let ct = child.CurrentControlType().map(|c| c.0).unwrap_or(-1);
                    if ct != UIA_TextControlTypeId.0
                        && ct != UIA_TabControlTypeId.0
                        && ct != UIA_ToolBarControlTypeId.0
                    {
                        if let Ok(r) = child.CurrentBoundingRectangle() {
                            let w = (r.right - r.left) as f64;
                            let h = (r.bottom - r.top) as f64;
                            if is_valid_board_container_rect(w, h) {
                                let sub_elems = self.read_from_element(&child);
                                if count_power2_tile_elements(&sub_elems) >= expected_tiles {
                                    next_match = Some(child);
                                    break;
                                }
                            }
                        }
                    }
                    child_opt = next;
                }
            }
            if let Some(matched) = next_match {
                best = Some(matched.clone());
                curr = matched;
            } else {
                break;
            }
        }
        best
    }

    fn read_from_cached_doc(&mut self) -> Vec<UiElement> {
        if let Some(ref sub) = self.board_subroot {
            let sub_elems = self.read_from_element(sub);
            if count_power2_tile_elements(&sub_elems) >= 2 {
                return sub_elems;
            }
            self.board_subroot = None;
        }
        let Some(ref doc) = self.doc_root else {
            return Vec::new();
        };
        let elems = self.read_from_element(doc);
        if !elems.is_empty() && self.want_board_lock && !self.board_lock_attempted {
            self.board_lock_attempted = true;
            let tile_cnt = count_power2_tile_elements(&elems);
            if tile_cnt >= 2 {
                self.board_subroot = self.try_find_square_board_subroot(tile_cnt);
            }
        }
        elems
    }

    pub fn read_elements(&mut self) -> Vec<UiElement> {
        let fast = self.read_from_cached_doc();
        if !fast.is_empty() {
            return fast;
        }
        self.refresh_handle();
        let retry = self.read_from_cached_doc();
        if !retry.is_empty() {
            return retry;
        }
        extract_elements_for_window(self.win_id, &self.region, 10)
    }
}
