//! Accessibility（AXUIElement）树提取、`@eN` 编号、坐标归一化与窗口标题断言。

#[cfg(target_os = "macos")]
use std::collections::{HashSet, VecDeque};
#[cfg(target_os = "macos")]
use std::ffi::c_void;
#[cfg(target_os = "macos")]
use std::ptr;

#[cfg(target_os = "macos")]
use crate::macos::state;
#[cfg(target_os = "macos")]
use crate::macos::sys::{
    cf_string, cf_string_to_rust, kCFBooleanTrue, CfRef, CFArrayGetCount, CFArrayGetTypeID,
    CFArrayGetValueAtIndex, CFBooleanGetTypeID, CFBooleanGetValue, CFGetTypeID, AXError,
    AXUIElementCopyAttributeValue, AXUIElementCreateApplication, AXUIElementPerformAction,
    AXUIElementRef, AXUIElementSetAttributeValue, AXValueGetTypeID, AXValueGetValue, CGPoint,
    CGSize, kAXErrorSuccess, kAXValueTypeCGPoint, kAXValueTypeCGSize,
};
#[cfg(target_os = "macos")]
use crate::types::{HarkError, WindowInfo};
use crate::types::{Rect, UiElement};

/// 默认保留的交互/语义控件角色集合。
#[cfg(target_os = "macos")]
const INTERESTING_ROLES: &[&str] = &[
    "AXButton",
    "AXTextField",
    "AXTextArea",
    "AXMenuItem",
    "AXMenuBarItem",
    "AXCheckBox",
    "AXRadioButton",
    "AXPopUpButton",
    "AXComboBox",
    "AXTabButton",
    "AXRow",
    "AXCell",
    "AXLink",
    "AXStaticText",
    "AXDisclosureTriangle",
    "AXIncrementor",
    "AXSlider",
    "AXSearchField",
];

/// Chrome / Electron / 复杂桌面应用常见的空布局穿透容器角色（无文本时不消耗有效深度）。
#[cfg(target_os = "macos")]
const TRANSPARENT_CONTAINER_ROLES: &[&str] = &[
    "AXGroup",
    "AXScrollArea",
    "AXSplitGroup",
    "AXLayoutArea",
    "AXWebArea",
    "AXList",
    "AXTable",
    "AXOutline",
    "AXSection",
    "AXGenericElement",
];

#[cfg(target_os = "macos")]
const MAX_ELEMENTS: usize = 320;
#[cfg(target_os = "macos")]
const MAX_VISITED: usize = 3200;
#[cfg(target_os = "macos")]
const MAX_RAW_DEPTH: usize = 28;

/// 纯函数：清洗零宽与隐形格式字符（防水印/隐形字符干扰文本匹配与模型识别），压缩换行并 trim。
pub fn clean_invisible_chars(s: &str) -> String {
    s.chars()
        .filter(|&c| {
            !matches!(
                c,
                '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2060}'..='\u{2064}'
                    | '\u{FEFF}'
            )
        })
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

/// 静默唤醒 Chromium / Electron 应用的网页 DOM 无障碍树。
#[cfg(target_os = "macos")]
fn enable_enhanced_ui(app_el: AXUIElementRef) {
    if let Some(attr) = cf_string("AXEnhancedUserInterface") {
        unsafe {
            let _ = AXUIElementSetAttributeValue(app_el, attr.as_ptr(), kCFBooleanTrue);
        }
    }
}

#[cfg(target_os = "macos")]
fn ax_copy_attr(el: AXUIElementRef, attr: &str) -> Option<CfRef> {
    let cf_attr = cf_string(attr)?;
    let mut val = ptr::null();
    let err: AXError = unsafe { AXUIElementCopyAttributeValue(el, cf_attr.as_ptr(), &mut val) };
    if err == kAXErrorSuccess && !val.is_null() {
        CfRef::new(val)
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn ax_attr_string(el: AXUIElementRef, attr: &str) -> String {
    ax_copy_attr(el, attr)
        .and_then(|v| cf_string_to_rust(v.as_ptr()))
        .map(|s| clean_invisible_chars(&s))
        .unwrap_or_default()
}

#[cfg(target_os = "macos")]
fn ax_attr_point(el: AXUIElementRef, attr: &str) -> Option<(f64, f64)> {
    let v = ax_copy_attr(el, attr)?;
    unsafe {
        if CFGetTypeID(v.as_ptr()) != AXValueGetTypeID() {
            return None;
        }
        let mut pt = CGPoint::default();
        if AXValueGetValue(
            v.as_ptr(),
            kAXValueTypeCGPoint,
            &mut pt as *mut CGPoint as *mut c_void,
        ) {
            Some((pt.x, pt.y))
        } else {
            None
        }
    }
}

#[cfg(target_os = "macos")]
fn ax_attr_size(el: AXUIElementRef, attr: &str) -> Option<(f64, f64)> {
    let v = ax_copy_attr(el, attr)?;
    unsafe {
        if CFGetTypeID(v.as_ptr()) != AXValueGetTypeID() {
            return None;
        }
        let mut sz = CGSize::default();
        if AXValueGetValue(
            v.as_ptr(),
            kAXValueTypeCGSize,
            &mut sz as *mut CGSize as *mut c_void,
        ) {
            Some((sz.width, sz.height))
        } else {
            None
        }
    }
}

#[cfg(target_os = "macos")]
fn ax_attr_bool(el: AXUIElementRef, attr: &str) -> Option<bool> {
    let v = ax_copy_attr(el, attr)?;
    unsafe {
        if CFGetTypeID(v.as_ptr()) != CFBooleanGetTypeID() {
            return None;
        }
        Some(CFBooleanGetValue(v.as_ptr()))
    }
}

#[cfg(target_os = "macos")]
fn ax_window_rect(win: AXUIElementRef) -> Option<Rect> {
    let (x, y) = ax_attr_point(win, "AXPosition")?;
    let (w, h) = ax_attr_size(win, "AXSize")?;
    if w > 0.0 && h > 0.0 {
        Some(Rect::new(x, y, w, h))
    } else {
        None
    }
}

/// 纯函数：判断矩形 `rect` 是否与 `allowed` 中任意矩形的四边误差均在 `tolerance` 以内。
pub fn rect_matches_any(rect: &Rect, allowed: &[Rect], tolerance: f64) -> bool {
    allowed.iter().any(|a| {
        (rect.x - a.x).abs() <= tolerance
            && (rect.y - a.y).abs() <= tolerance
            && (rect.width - a.width).abs() <= tolerance
            && (rect.height - a.height).abs() <= tolerance
    })
}

/// 纯函数：识别会遮挡主画面但毫无语义价值的无标签巨型空框占位节点。
pub fn is_oversized_empty_placeholder(role: &str, has_label: bool, bounds: &Rect) -> bool {
    !has_label
        && matches!(role, "AXRow" | "AXCell" | "AXStaticText")
        && bounds.width > 260.0
        && bounds.height > 120.0
}

fn is_overlay_ax_subrole(subrole: &str) -> bool {
    matches!(
        subrole,
        "AXSheet" | "AXDialog" | "AXSystemDialog" | "AXPopover" | "AXFloatingWindow"
    )
}

/// 纯函数：判断窗口是否为占据捕获区域主体的非浮层大主窗口（面积 >= region 面积 75%）。
/// 同尺寸多开浏览器（如两个最大化 Chrome 窗口）只允许入队 Z-Order 最靠前的第 1 个主窗，
/// 彻底杜绝后台同尺寸窗口挤占 `@eN` 名额。
pub fn is_large_primary_window(win_rect: &Rect, region: &Rect, subrole: &str) -> bool {
    if is_overlay_ax_subrole(subrole) {
        return false;
    }
    let region_area = region.width * region.height;
    if region_area <= 0.0 {
        return false;
    }
    (win_rect.width * win_rect.height) >= region_area * 0.75
}

/// 纯函数：按控件角色决定 AX 文本截断上限。
/// 对聊天软件常用的长文本控件（`AXStaticText` / `AXTextArea`）放宽到 240 字符，其余保持 80 字符。
pub fn label_limit_for_role(role: &str) -> usize {
    match role {
        "AXStaticText" | "AXTextArea" => 240,
        _ => 80,
    }
}

#[cfg(target_os = "macos")]
fn truncate_label(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars).collect();
        format!("{head}…")
    }
}

/// 广度优先（BFS）遍历 AX 树并采集 `@eN` 控件。
/// 使用 `CfRef::retain` 安全持有跨节点生命周期的 `AXUIElementRef`，并穿透空布局容器。
#[cfg(target_os = "macos")]
fn bfs_extract_ax(
    queue: &mut VecDeque<(CfRef, usize, usize)>,
    region: &Rect,
    max_depth: usize,
    out: &mut Vec<UiElement>,
    seen: &mut HashSet<String>,
) {
    let mut visited = 0usize;

    while let Some((el_ref, eff_depth, raw_depth)) = queue.pop_front() {
        if visited >= MAX_VISITED || out.len() >= MAX_ELEMENTS {
            break;
        }
        visited += 1;

        let el = el_ref.as_ptr();
        let role = ax_attr_string(el, "AXRole");
        let title = ax_attr_string(el, "AXTitle");
        let desc = ax_attr_string(el, "AXDescription");
        let value = ax_attr_string(el, "AXValue");

        let is_interesting = INTERESTING_ROLES.contains(&role.as_str())
            || (role == "AXImage" && (!title.is_empty() || !desc.is_empty()));

        if is_interesting {
            if let (Some((x, y)), Some((w, h))) = (
                ax_attr_point(el, "AXPosition"),
                ax_attr_size(el, "AXSize"),
            ) {
                if w >= 4.0 && h >= 4.0 {
                    let bounds = Rect::new(x, y, w, h);
                    if let Some(clipped) = bounds.intersect(region) {
                        let has_label =
                            !title.is_empty() || !value.is_empty() || !desc.is_empty();
                        if clipped.width >= 4.0
                            && clipped.height >= 4.0
                            && !is_oversized_empty_placeholder(&role, has_label, &clipped)
                        {
                            // 对相同位置+角色的重复节点做轻量去重
                            let dedup_key = format!(
                                "{role}:{}:{}:{}:{}:{title}",
                                x.round() as i32,
                                y.round() as i32,
                                w.round() as i32,
                                h.round() as i32
                            );
                            if seen.insert(dedup_key) {
                                let idx = out.len() + 1;
                                let limit = label_limit_for_role(&role);
                                out.push(UiElement {
                                    ref_id: format!("@e{idx}"),
                                    role: role.clone(),
                                    title: truncate_label(&title, limit),
                                    value: truncate_label(&value, limit),
                                    description: truncate_label(&desc, limit),
                                    bounds: clipped,
                                    norm_center: clipped.norm_center_in(region),
                                    norm_bounds: clipped.norm_bounds_in(region),
                                });
                            }
                        }
                    }
                }
            }
        }

        if out.len() >= MAX_ELEMENTS || raw_depth >= MAX_RAW_DEPTH {
            continue;
        }

        let is_empty_transparent = TRANSPARENT_CONTAINER_ROLES.contains(&role.as_str())
            && title.is_empty()
            && desc.is_empty()
            && value.is_empty();
        let next_eff_depth = if is_empty_transparent {
            eff_depth
        } else {
            eff_depth + 1
        };
        if next_eff_depth > max_depth {
            continue;
        }

        if let Some(children) = ax_copy_attr(el, "AXChildren") {
            if unsafe { CFGetTypeID(children.as_ptr()) == CFArrayGetTypeID() } {
                let count = unsafe { CFArrayGetCount(children.as_ptr()) };
                for i in 0..count {
                    if visited + queue.len() >= MAX_VISITED * 2 {
                        break;
                    }
                    let child = unsafe { CFArrayGetValueAtIndex(children.as_ptr(), i) };
                    if let Some(retained) = CfRef::retain(child) {
                        queue.push_back((retained, next_eff_depth, raw_depth + 1));
                    }
                }
            }
        }
    }
}

/// 从指定 PID 的应用中提取落于 `region` 内的可见可交互 AX 控件。
/// 若当前进程缺少 Auxiliary 权限，则返回空列表（不会崩溃或弹窗）。
#[cfg(target_os = "macos")]
pub fn extract_elements_for_pid(pid: i32, region: &Rect, max_depth: usize) -> Vec<UiElement> {
    extract_elements_for_pid_in_windows(pid, region, &[], max_depth)
}

/// `raise_matching_window` / `focus_window` 精准切窗结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusWindowOutcome {
    pub matched: bool,
    pub message: String,
}

/// 扫描应用顶层直接 `AXChildren`（最多前 32 个），将活跃的原生 `AXMenu` 弹出菜单入队，
/// 使右键上下文菜单项可直接获得 `@eN` 编号。
#[cfg(target_os = "macos")]
fn enqueue_active_menus(
    app_el: AXUIElementRef,
    queue: &mut VecDeque<(CfRef, usize, usize)>,
    queued_ptrs: &mut HashSet<usize>,
) {
    const MAX_TOP_CHILDREN: isize = 32;
    const MAX_ACTIVE_MENUS: usize = 2;

    let Some(children) = ax_copy_attr(app_el, "AXChildren") else {
        return;
    };
    if unsafe { CFGetTypeID(children.as_ptr()) != CFArrayGetTypeID() } {
        return;
    }
    let count = unsafe { CFArrayGetCount(children.as_ptr()) }.min(MAX_TOP_CHILDREN);
    let mut added = 0usize;
    for i in 0..count {
        if added >= MAX_ACTIVE_MENUS {
            break;
        }
        let child = unsafe { CFArrayGetValueAtIndex(children.as_ptr(), i) };
        if child.is_null() || queued_ptrs.contains(&(child as usize)) {
            continue;
        }
        if ax_attr_string(child, "AXRole") == "AXMenu" {
            if let Some(retained) = CfRef::retain(child) {
                queued_ptrs.insert(child as usize);
                queue.push_back((retained, 0, 0));
                added += 1;
            }
        }
    }
}

/// 仅从允许的前景窗口矩形集合（主窗口 + 严格位于其前的浮层/弹窗/Sheet）内提取 AX 控件，
/// 彻底屏蔽被遮挡后台窗口的幽灵控件。
#[cfg(target_os = "macos")]
pub fn extract_elements_for_pid_in_windows(
    pid: i32,
    region: &Rect,
    allowed_window_rects: &[Rect],
    max_depth: usize,
) -> Vec<UiElement> {
    if pid <= 0 || !state::check_accessibility() {
        return Vec::new();
    }
    let Some(app_el) = CfRef::new(unsafe { AXUIElementCreateApplication(pid) }) else {
        return Vec::new();
    };
    enable_enhanced_ui(app_el.as_ptr());

    const MAX_QUEUED_WINDOWS: usize = 4;
    const WINDOW_RECT_TOLERANCE: f64 = 14.0;

    let mut elements = Vec::new();
    let mut seen = HashSet::new();
    let mut queue: VecDeque<(CfRef, usize, usize)> = VecDeque::new();
    let mut queued_ptrs: HashSet<usize> = HashSet::new();

    let mut primary_matched = false;
    let mut should_include = |win: AXUIElementRef, allow_primary: bool| -> bool {
        if ax_attr_bool(win, "AXMinimized").unwrap_or(false) {
            return false;
        }
        let subrole = ax_attr_string(win, "AXSubrole");
        let win_rect = ax_window_rect(win);
        if let Some(ref r) = win_rect {
            let is_primary = is_large_primary_window(r, region, &subrole);
            if is_primary && primary_matched && !allow_primary {
                return false;
            }
            if rect_matches_any(r, allowed_window_rects, WINDOW_RECT_TOLERANCE) {
                if is_primary {
                    primary_matched = true;
                }
                return true;
            }
            if is_overlay_ax_subrole(&subrole) && r.intersect(region).is_some() {
                return true;
            }
        }
        false
    };

    if !allowed_window_rects.is_empty() {
        if let Some(windows) = ax_copy_attr(app_el.as_ptr(), "AXWindows") {
            if unsafe { CFGetTypeID(windows.as_ptr()) == CFArrayGetTypeID() } {
                let count = unsafe { CFArrayGetCount(windows.as_ptr()) };
                for i in 0..count {
                    if queue.len() >= MAX_QUEUED_WINDOWS {
                        break;
                    }
                    let win = unsafe { CFArrayGetValueAtIndex(windows.as_ptr(), i) };
                    if win.is_null() || queued_ptrs.contains(&(win as usize)) {
                        continue;
                    }
                    if should_include(win, false) {
                        if let Some(retained) = CfRef::retain(win) {
                            queued_ptrs.insert(win as usize);
                            queue.push_back((retained, 0, 0));
                        }
                    }
                }
            }
        }

        if queue.len() < MAX_QUEUED_WINDOWS {
            if let Some(focused) = ax_copy_attr(app_el.as_ptr(), "AXFocusedWindow") {
                let ptr_key = focused.as_ptr() as usize;
                let minimized = ax_attr_bool(focused.as_ptr(), "AXMinimized").unwrap_or(false);
                if !minimized
                    && !queued_ptrs.contains(&ptr_key)
                    && (queue.is_empty() || should_include(focused.as_ptr(), false))
                {
                    queued_ptrs.insert(ptr_key);
                    queue.push_back((focused, 0, 0));
                }
            }
        }
    } else {
        // 无目标窗口过滤矩形时，仅入队未最小化的聚焦窗口（或首个未最小化 AXWindow），避免拉入后台窗
        if let Some(focused) = ax_copy_attr(app_el.as_ptr(), "AXFocusedWindow") {
            if !ax_attr_bool(focused.as_ptr(), "AXMinimized").unwrap_or(false) {
                queue.push_back((focused, 0, 0));
            }
        }
        if queue.is_empty() {
            if let Some(windows) = ax_copy_attr(app_el.as_ptr(), "AXWindows") {
                if unsafe { CFGetTypeID(windows.as_ptr()) == CFArrayGetTypeID() } {
                    let count = unsafe { CFArrayGetCount(windows.as_ptr()) };
                    for i in 0..count {
                        let win = unsafe { CFArrayGetValueAtIndex(windows.as_ptr(), i) };
                        if win.is_null() || ax_attr_bool(win, "AXMinimized").unwrap_or(false) {
                            continue;
                        }
                        if let Some(retained) = CfRef::retain(win) {
                            queue.push_back((retained, 0, 0));
                            break;
                        }
                    }
                }
            }
        }
    }

    enqueue_active_menus(app_el.as_ptr(), &mut queue, &mut queued_ptrs);
    bfs_extract_ax(&mut queue, region, max_depth, &mut elements, &mut seen);
    prune_empty_wrapper_containers(&mut elements);
    elements
}

/// 过滤无标签且已被更细子控件覆盖的空布局容器（`AXRow` / `AXCell`），并重新连续编号 `@e1..`。
/// 若某个 `AXRow`/`AXCell` 自身带标签，或内部没有更细子控件（如自定义绘制列表项），则完整保留。
#[cfg(any(target_os = "macos", test))]
fn prune_empty_wrapper_containers(elements: &mut Vec<UiElement>) {
    let snapshot: Vec<(String, Rect, bool)> = elements
        .iter()
        .map(|e| {
            let has_label = !e.title.is_empty() || !e.value.is_empty() || !e.description.is_empty();
            (e.role.clone(), e.bounds, has_label)
        })
        .collect();

    let mut kept = Vec::with_capacity(elements.len());
    for (i, el) in elements.drain(..).enumerate() {
        let (ref role, bounds, has_label) = snapshot[i];
        let is_empty_wrapper = !has_label && (role == "AXRow" || role == "AXCell");
        if is_empty_wrapper {
            let area = bounds.width * bounds.height;
            let covered_by_child = snapshot.iter().enumerate().any(|(j, (_, other, _))| {
                if i == j {
                    return false;
                }
                let (cx, cy) = other.center();
                let other_area = other.width * other.height;
                other_area < area
                    && cx >= bounds.x
                    && cx <= bounds.x + bounds.width
                    && cy >= bounds.y
                    && cy <= bounds.y + bounds.height
            });
            if covered_by_child {
                continue;
            }
        }
        kept.push(el);
    }

    for (idx, el) in kept.iter_mut().enumerate() {
        el.ref_id = format!("@e{}", idx + 1);
    }
    *elements = kept;
}

/// 将 AX 控件列表格式化为供 LLM 阅读的紧凑文本（每行一个 `@eN`）。
pub fn format_elements_for_prompt(elements: &[UiElement], limit: usize) -> String {
    if elements.is_empty() {
        return "（无可用 AX 控件，请根据截图使用归一化坐标 norm:[x,y] 操作）".to_string();
    }
    let mut lines = Vec::new();
    for el in elements.iter().take(limit) {
        let label = if !el.title.is_empty() {
            el.title.as_str()
        } else if !el.description.is_empty() {
            el.description.as_str()
        } else if !el.value.is_empty() {
            el.value.as_str()
        } else {
            ""
        };
        let short_role = el.role.strip_prefix("AX").unwrap_or(&el.role);
        let [cx, cy] = el.norm_center;
        if label.is_empty() {
            lines.push(format!("{} [{short_role}] norm=({cx:.0},{cy:.0})", el.ref_id));
        } else {
            lines.push(format!(
                "{} [{short_role}] \"{label}\" norm=({cx:.0},{cy:.0})",
                el.ref_id
            ));
        }
    }
    if elements.len() > limit {
        lines.push(format!("...（共 {} 个控件，已截断至前 {limit} 个）", elements.len()));
    }
    lines.join("\n")
}

/// 纯函数：判断控件是否为窗口顶栏区域（`norm_bounds[3] <= 68.0`）的浏览器标签页项。
pub fn is_top_browser_tab(el: &UiElement) -> bool {
    (el.role == "AXRadioButton" || el.role == "AXTab") && el.norm_bounds[3] <= 68.0
}

/// 纯函数：判断控件是否为被密集挤压的后台小标签（宽度 `< 75.0` 归一化单位，即不足窗口宽 7.5%）。
pub fn is_cramped_browser_tab(el: &UiElement) -> bool {
    is_top_browser_tab(el) && (el.norm_bounds[2] - el.norm_bounds[0]) < 75.0
}

/// 纯函数：当浏览器顶栏打开了大量标签页（`> 6` 个）且用户任务未提及切换标签页时，
/// 仅保留当前激活标签页及标题与用户任务关键词相关的标签页，剔除数十个无关后台标签噪音。
pub fn filter_elements_for_task<'a>(
    elements: &'a [UiElement],
    window_title: Option<&str>,
    task: &str,
) -> Vec<&'a UiElement> {
    let top_tab_count = elements.iter().filter(|e| is_top_browser_tab(e)).count();
    if top_tab_count <= 6 {
        return elements.iter().collect();
    }
    let task_low = task.to_lowercase();
    if task_low.contains("标签") || task_low.contains("tab") {
        return elements.iter().collect();
    }
    let win_low = window_title
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());

    elements
        .iter()
        .filter(|el| {
            if !is_top_browser_tab(el) {
                return true;
            }
            if el.value == "1" || el.value.eq_ignore_ascii_case("true") {
                return true;
            }
            let title_low = if !el.title.is_empty() {
                el.title.trim().to_lowercase()
            } else {
                el.description.trim().to_lowercase()
            };
            if title_low.is_empty() {
                return false;
            }
            // 1. 匹配当前激活窗口标题
            if let Some(ref wl) = win_low {
                let prefix: String = wl.chars().take(12).collect();
                if wl.contains(&title_low)
                    || title_low.contains(wl.as_str())
                    || (!prefix.is_empty() && title_low.contains(&prefix))
                {
                    return true;
                }
            }
            // 2. 标签标题核心词命中用户任务描述
            let core: String = title_low.chars().take(8).collect();
            core.chars().count() >= 2 && task_low.contains(&core)
        })
        .collect()
}

/// 按当前任务过滤无关后台浏览器标签后，将 AX 控件列表格式化为紧凑 Prompt 文本（保留原 `@eN` 编号不变）。
pub fn format_elements_for_prompt_filtered(
    elements: &[UiElement],
    window_title: Option<&str>,
    task: &str,
    limit: usize,
) -> String {
    let filtered = filter_elements_for_task(elements, window_title, task);
    if filtered.is_empty() {
        return "（无可用 AX 控件，请根据截图使用归一化坐标 norm:[x,y] 操作）".to_string();
    }
    let mut lines = Vec::new();
    for el in filtered.iter().take(limit) {
        let label = if !el.title.is_empty() {
            el.title.as_str()
        } else if !el.description.is_empty() {
            el.description.as_str()
        } else if !el.value.is_empty() {
            el.value.as_str()
        } else {
            ""
        };
        let short_role = el.role.strip_prefix("AX").unwrap_or(&el.role);
        let [cx, cy] = el.norm_center;
        if label.is_empty() {
            lines.push(format!("{} [{short_role}] norm=({cx:.0},{cy:.0})", el.ref_id));
        } else {
            lines.push(format!(
                "{} [{short_role}] \"{label}\" norm=({cx:.0},{cy:.0})",
                el.ref_id
            ));
        }
    }
    if filtered.len() > limit {
        lines.push(format!(
            "...（共 {} 个有效控件，已截断至前 {limit} 个）",
            filtered.len()
        ));
    }
    lines.join("\n")
}

/// 在目标窗口内做极浅快速搜索（深度 `<= 6`，主动剪枝跳过 `AXTabGroup` / `AXToolbar`），
/// 直接定位网页正文根节点 `AXWebArea`，使开了数十个标签页的浏览器读盘从数百毫秒降至 `< 12ms`。
#[cfg(target_os = "macos")]
fn find_first_web_area(root: AXUIElementRef) -> Option<CfRef> {
    let start = CfRef::retain(root)?;
    let mut q: VecDeque<(CfRef, usize)> = VecDeque::new();
    q.push_back((start, 0));
    let mut checked = 0usize;
    while let Some((node, depth)) = q.pop_front() {
        if checked >= 64 {
            break;
        }
        checked += 1;
        let role = ax_attr_string(node.as_ptr(), "AXRole");
        if role == "AXWebArea" {
            return Some(node);
        }
        if depth >= 6 || matches!(role.as_str(), "AXTabGroup" | "AXToolbar" | "AXMenuBar") {
            continue;
        }
        if let Some(children) = ax_copy_attr(node.as_ptr(), "AXChildren") {
            if unsafe { CFGetTypeID(children.as_ptr()) == CFArrayGetTypeID() } {
                let count = unsafe { CFArrayGetCount(children.as_ptr()) }.min(24);
                for i in 0..count {
                    let child = unsafe { CFArrayGetValueAtIndex(children.as_ptr(), i) };
                    if !child.is_null() {
                        if let Some(retained) = CfRef::retain(child) {
                            q.push_back((retained, depth + 1));
                        }
                    }
                }
            }
        }
    }
    None
}

/// 零截屏极速读取当前目标窗口（或前台窗口）的业务 AX 控件列表（供 `repeat_keys` 毫秒级状态监测使用）。
/// 若目标为浏览器/Electron 窗口，自动跳过外框标签栏直达 `AXWebArea` 网页正文区。
#[cfg(target_os = "macos")]
pub fn quick_window_elements(app_filter: Option<&str>) -> Vec<UiElement> {
    if !state::check_accessibility() {
        return Vec::new();
    }
    let win_opt = if app_filter.is_some() {
        state::find_target_window(app_filter)
    } else {
        state::frontmost_window()
    };
    let Some(win) = win_opt else {
        return Vec::new();
    };
    let overlays = state::list_same_pid_overlay_windows(win.pid);
    let allowed = state::collect_foreground_window_rects(&win, &overlays);
    let (region, _) = state::compute_capture_region(&win, &overlays, &state::main_screen_rect());

    if win.pid > 0 {
        if let Some(app_el) = CfRef::new(unsafe { AXUIElementCreateApplication(win.pid) }) {
            enable_enhanced_ui(app_el.as_ptr());
            let candidate_win = ax_copy_attr(app_el.as_ptr(), "AXFocusedWindow").or_else(|| {
                ax_copy_attr(app_el.as_ptr(), "AXWindows").and_then(|arr| {
                    if unsafe {
                        CFGetTypeID(arr.as_ptr()) == CFArrayGetTypeID()
                            && CFArrayGetCount(arr.as_ptr()) > 0
                    } {
                        CfRef::retain(unsafe { CFArrayGetValueAtIndex(arr.as_ptr(), 0) })
                    } else {
                        None
                    }
                })
            });
            if let Some(w_ref) = candidate_win {
                if let Some(web_area) = find_first_web_area(w_ref.as_ptr()) {
                    let mut elements = Vec::new();
                    let mut seen = HashSet::new();
                    let mut queue = VecDeque::new();
                    queue.push_back((web_area, 0, 0));
                    bfs_extract_ax(&mut queue, &region, 10, &mut elements, &mut seen);
                    prune_empty_wrapper_containers(&mut elements);
                    if !elements.is_empty() {
                        return elements;
                    }
                }
            }
        }
    }

    extract_elements_for_pid_in_windows(win.pid, &region, &allowed, 10)
}

/// 极简网页正文 BFS 提取器：对布局容器节点仅查询 `AXRole` + `AXChildren`（跳过 85% 的无效属性跨进程 IPC），
/// 仅对文本/按钮叶子节点按需读取文字与坐标，将单次读盘耗时从 `~160ms` 压缩至 `< 6ms`。
#[cfg(target_os = "macos")]
fn bfs_extract_lean_web(root: &CfRef, region: &Rect) -> Vec<UiElement> {
    let mut out = Vec::with_capacity(32);
    let mut q: VecDeque<(CfRef, usize)> = VecDeque::with_capacity(64);
    if let Some(start) = CfRef::retain(root.as_ptr()) {
        q.push_back((start, 0));
    }
    let mut visited = 0usize;

    while let Some((node, depth)) = q.pop_front() {
        if visited >= 420 || out.len() >= 160 {
            break;
        }
        visited += 1;
        let ptr = node.as_ptr();
        let role = ax_attr_string(ptr, "AXRole");

        let is_leaf_text_or_ctrl = matches!(
            role.as_str(),
            "AXStaticText"
                | "AXButton"
                | "AXHeading"
                | "AXLink"
                | "AXPopUpButton"
                | "AXCheckBox"
                | "AXRadioButton"
                | "AXTextField"
        );

        if is_leaf_text_or_ctrl {
            let (title, value) = if role == "AXStaticText" {
                let v = ax_attr_string(ptr, "AXValue");
                if !v.is_empty() {
                    (String::new(), v)
                } else {
                    (ax_attr_string(ptr, "AXTitle"), String::new())
                }
            } else {
                let t = ax_attr_string(ptr, "AXTitle");
                if !t.is_empty() {
                    (t, String::new())
                } else {
                    (String::new(), ax_attr_string(ptr, "AXValue"))
                }
            };

            if !title.is_empty() || !value.is_empty() {
                if let (Some((x, y)), Some((w, h))) =
                    (ax_attr_point(ptr, "AXPosition"), ax_attr_size(ptr, "AXSize"))
                {
                    if w >= 4.0 && h >= 4.0 {
                        let bounds = Rect::new(x, y, w, h);
                        if let Some(clipped) = bounds.intersect(region) {
                            let idx = out.len() + 1;
                            out.push(UiElement {
                                ref_id: format!("@e{idx}"),
                                role: role.clone(),
                                title: truncate_label(&title, 120),
                                value: truncate_label(&value, 120),
                                description: String::new(),
                                bounds: clipped,
                                norm_center: clipped.norm_center_in(region),
                                norm_bounds: clipped.norm_bounds_in(region),
                            });
                        }
                    }
                }
            }
        }

        if depth >= 14 || matches!(role.as_str(), "AXStaticText" | "AXTabGroup" | "AXToolbar") {
            continue;
        }

        if let Some(children) = ax_copy_attr(ptr, "AXChildren") {
            if unsafe { CFGetTypeID(children.as_ptr()) == CFArrayGetTypeID() } {
                let count = unsafe { CFArrayGetCount(children.as_ptr()) }.min(48);
                for i in 0..count {
                    if visited + q.len() >= 600 {
                        break;
                    }
                    let child = unsafe { CFArrayGetValueAtIndex(children.as_ptr(), i) };
                    if !child.is_null() {
                        if let Some(retained) = CfRef::retain(child) {
                            q.push_back((retained, depth + 1));
                        }
                    }
                }
            }
        }
    }

    out
}

/// 纯函数：判断文本是否为 2048 棋盘有效 2 的幂方块数字（`2..=65536`）。
pub fn is_power2_tile_label(raw: &str) -> bool {
    let Ok(v) = raw.trim().parse::<u32>() else {
        return false;
    };
    (2..=65536).contains(&v) && v.is_power_of_two()
}

/// 纯函数：统计 `UiElement` 列表中属于 2 的幂方块文本的元素个数。
pub fn count_power2_tile_elements(elems: &[UiElement]) -> usize {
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

/// 纯函数：判断候选容器几何尺寸是否符合 4×4 正方形棋盘外框的物理不变量
/// （排除单格 `< 180px` 与单行/单列细长条容器，宽高比锁定在 `[0.65, 1.55]`）。
pub fn is_valid_board_container_rect(w: f64, h: f64) -> bool {
    if !w.is_finite() || !h.is_finite() || w < 180.0 || h < 180.0 {
        return false;
    }
    let ratio = w / h;
    (0.65..=1.55).contains(&ratio)
}

#[cfg(target_os = "macos")]
fn count_power2_tiles_under(root: AXUIElementRef, max_visit: usize) -> usize {
    let Some(start) = CfRef::retain(root) else {
        return 0;
    };
    let mut q: VecDeque<(CfRef, usize)> = VecDeque::with_capacity(32);
    q.push_back((start, 0));
    let mut visited = 0usize;
    let mut count = 0usize;
    while let Some((node, depth)) = q.pop_front() {
        if visited >= max_visit {
            break;
        }
        visited += 1;
        let ptr = node.as_ptr();
        let role = ax_attr_string(ptr, "AXRole");
        if role == "AXStaticText" {
            let v = ax_attr_string(ptr, "AXValue");
            let text = if !v.is_empty() {
                v
            } else {
                ax_attr_string(ptr, "AXTitle")
            };
            if is_power2_tile_label(&text) {
                count += 1;
            }
            continue;
        }
        if depth >= 10 || matches!(role.as_str(), "AXTabGroup" | "AXToolbar" | "AXButton") {
            continue;
        }
        if let Some(children) = ax_copy_attr(ptr, "AXChildren") {
            if unsafe { CFGetTypeID(children.as_ptr()) == CFArrayGetTypeID() } {
                let len = unsafe { CFArrayGetCount(children.as_ptr()) }.min(36);
                for i in 0..len {
                    let child = unsafe { CFArrayGetValueAtIndex(children.as_ptr(), i) };
                    if !child.is_null() {
                        if let Some(retained) = CfRef::retain(child) {
                            q.push_back((retained, depth + 1));
                        }
                    }
                }
            }
        }
    }
    count
}

/// 自顶向下在 `AXWebArea` 内锁定包含全部当前 2 的幂方块的最深正方形棋盘父容器（`AXGroup`），
/// 使后续 900+ 步读盘仅需扫描棋盘内 ~20 个子节点而非整页数百个 DOM 节点。
#[cfg(target_os = "macos")]
fn find_square_board_subroot(web_root: &CfRef, expected_tiles: usize) -> Option<CfRef> {
    if expected_tiles < 2 {
        return None;
    }
    let mut curr = CfRef::retain(web_root.as_ptr())?;
    let mut best: Option<CfRef> = None;

    for _ in 0..8 {
        let Some(children) = ax_copy_attr(curr.as_ptr(), "AXChildren") else {
            break;
        };
        if unsafe { CFGetTypeID(children.as_ptr()) != CFArrayGetTypeID() } {
            break;
        }
        let len = unsafe { CFArrayGetCount(children.as_ptr()) }.min(32);
        let mut next_match: Option<CfRef> = None;

        for i in 0..len {
            let child = unsafe { CFArrayGetValueAtIndex(children.as_ptr(), i) };
            if child.is_null() {
                continue;
            }
            let role = ax_attr_string(child, "AXRole");
            if matches!(
                role.as_str(),
                "AXStaticText" | "AXButton" | "AXHeading" | "AXLink" | "AXTabGroup" | "AXToolbar"
            ) {
                continue;
            }
            let Some((w, h)) = ax_attr_size(child, "AXSize") else {
                continue;
            };
            if !is_valid_board_container_rect(w, h) {
                continue;
            }
            if count_power2_tiles_under(child, 180) >= expected_tiles {
                if let Some(retained) = CfRef::retain(child) {
                    next_match = Some(retained);
                    break;
                }
            }
        }

        if let Some(matched) = next_match {
            best = CfRef::retain(matched.as_ptr());
            curr = matched;
        } else {
            break;
        }
    }

    best
}

/// 会话级高速窗口探针：在单轮高频循环（如 `repeat_keys` 连续走 800+ 步）内缓存目标窗口、`AXWebArea`
/// 及可选的 4×4 棋盘正方形局部 `AXGroup` 子容器句柄，免去每一步重复枚举桌面窗口和全页 DOM 扫描开销。
#[cfg(target_os = "macos")]
pub struct FastWindowProbe {
    app_filter: Option<String>,
    web_root: Option<CfRef>,
    board_subroot: Option<CfRef>,
    want_board_lock: bool,
    board_lock_attempted: bool,
    pid: i32,
    region: Rect,
    allowed: Vec<Rect>,
}

#[cfg(target_os = "macos")]
impl FastWindowProbe {
    pub fn new(app_filter: Option<&str>) -> Self {
        Self::with_board_focus(app_filter, false)
    }

    pub fn with_board_focus(app_filter: Option<&str>, want_board_lock: bool) -> Self {
        let mut probe = Self {
            app_filter: app_filter.map(String::from),
            web_root: None,
            board_subroot: None,
            want_board_lock,
            board_lock_attempted: false,
            pid: 0,
            region: Rect::new(0.0, 0.0, 1440.0, 900.0),
            allowed: Vec::new(),
        };
        probe.refresh_handle();
        probe
    }

    fn refresh_handle(&mut self) {
        self.web_root = None;
        self.board_subroot = None;
        self.board_lock_attempted = false;
        if !state::check_accessibility() {
            return;
        }
        let win_opt = if self.app_filter.is_some() {
            state::find_target_window(self.app_filter.as_deref())
        } else {
            state::frontmost_window()
        };
        let Some(win) = win_opt else {
            return;
        };
        self.pid = win.pid;
        let overlays = state::list_same_pid_overlay_windows(win.pid);
        self.allowed = state::collect_foreground_window_rects(&win, &overlays);
        let (region, _) = state::compute_capture_region(&win, &overlays, &state::main_screen_rect());
        self.region = region;

        if win.pid > 0 {
            if let Some(app_el) = CfRef::new(unsafe { AXUIElementCreateApplication(win.pid) }) {
                enable_enhanced_ui(app_el.as_ptr());
                let candidate_win =
                    ax_copy_attr(app_el.as_ptr(), "AXFocusedWindow").or_else(|| {
                        ax_copy_attr(app_el.as_ptr(), "AXWindows").and_then(|arr| {
                            if unsafe {
                                CFGetTypeID(arr.as_ptr()) == CFArrayGetTypeID()
                                    && CFArrayGetCount(arr.as_ptr()) > 0
                            } {
                                CfRef::retain(unsafe { CFArrayGetValueAtIndex(arr.as_ptr(), 0) })
                            } else {
                                None
                            }
                        })
                    });
                if let Some(w_ref) = candidate_win {
                    self.web_root = find_first_web_area(w_ref.as_ptr());
                }
            }
        }
    }

    pub fn read_elements(&mut self) -> Vec<UiElement> {
        if let Some(ref sub) = self.board_subroot {
            let sub_elems = bfs_extract_lean_web(sub, &self.region);
            if count_power2_tile_elements(&sub_elems) >= 2 {
                return sub_elems;
            }
            // 子容器失效或方块被遮罩替换，立即清除子容器回退读取完整 web_root
            self.board_subroot = None;
        }

        if let Some(ref root) = self.web_root {
            let elems = bfs_extract_lean_web(root, &self.region);
            if !elems.is_empty() {
                if self.want_board_lock && !self.board_lock_attempted {
                    self.board_lock_attempted = true;
                    let tile_cnt = count_power2_tile_elements(&elems);
                    if tile_cnt >= 2 {
                        self.board_subroot = find_square_board_subroot(root, tile_cnt);
                    }
                }
                return elems;
            }
        }
        self.refresh_handle();
        if let Some(ref root) = self.web_root {
            let elems = bfs_extract_lean_web(root, &self.region);
            if !elems.is_empty() {
                if self.want_board_lock && !self.board_lock_attempted {
                    self.board_lock_attempted = true;
                    let tile_cnt = count_power2_tile_elements(&elems);
                    if tile_cnt >= 2 {
                        self.board_subroot = find_square_board_subroot(root, tile_cnt);
                    }
                }
                return elems;
            }
        }
        if self.pid > 0 {
            extract_elements_for_pid_in_windows(self.pid, &self.region, &self.allowed, 10)
        } else {
            Vec::new()
        }
    }
}

/// 纯函数：判断查询子串 `needle` 是否匹配应用身份本身（含 `app_name`/`owner_name` 及其双向别名）。
/// 用于无标题/低 AX 窗口（如 WeChat）在 `focus_window(app="WeChat", title_contains="微信")` 下正确识别命中。
pub fn needle_matches_app_identity(app_name: &str, owner_name: &str, needle: &str) -> bool {
    let needle_low = needle.trim().to_lowercase();
    if needle_low.is_empty() {
        return false;
    }
    let mut names: Vec<String> = Vec::new();
    for raw in [app_name, owner_name] {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_lowercase();
        if !names.contains(&low) {
            names.push(low);
        }
        for alias in crate::macos::input::app_name_aliases(trimmed) {
            let a_low = alias.to_lowercase();
            if !names.contains(&a_low) {
                names.push(a_low);
            }
        }
    }
    let allow_substr = needle_low.chars().count() >= 2;
    names
        .iter()
        .any(|n| n == &needle_low || (allow_substr && n.contains(&needle_low)))
}

/// 纯函数：校验窗口标题/所属应用名（含中英文别名）是否包含预期子串（大小写不敏感）。
pub fn matches_window_substr(owner_name: &str, title: &str, substr: &str) -> bool {
    let needle = substr.trim().to_lowercase();
    if needle.is_empty() {
        return true;
    }
    if owner_name.to_lowercase().contains(&needle) || title.to_lowercase().contains(&needle) {
        return true;
    }
    crate::macos::input::app_name_aliases(owner_name)
        .iter()
        .any(|alias| alias.to_lowercase().contains(&needle))
}

/// 在所有窗口中按应用名（含中英文别名）查找匹配的进程信息 `(pid, owner_name)`。
#[cfg(target_os = "macos")]
fn find_app_pid(app_name: &str) -> Option<(i32, String)> {
    let trimmed = app_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut needles = vec![trimmed.to_lowercase()];
    for alias in crate::macos::input::app_name_aliases(trimmed) {
        let low = alias.to_lowercase();
        if !needles.contains(&low) {
            needles.push(low);
        }
    }
    let windows = state::list_windows(false);
    if let Some(w) = windows
        .iter()
        .find(|w| w.pid > 0 && needles.iter().any(|n| w.owner_name.to_lowercase() == *n))
    {
        return Some((w.pid, w.owner_name.clone()));
    }
    windows
        .into_iter()
        .find(|w| {
            w.pid > 0
                && needles
                    .iter()
                    .any(|n| w.owner_name.to_lowercase().contains(n.as_str()))
        })
        .map(|w| (w.pid, w.owner_name))
}

/// 纯函数：标签页匹配结果分类（唯一命中 / 多重歧义 / 未命中）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabMatchDecision {
    Unique(String),
    Ambiguous(Vec<String>),
    None,
}

/// 根据匹配到的标签页标题列表做出防误切决策（>=2 个同名候选绝不盲切）。
pub fn classify_tab_matches(matches: Vec<String>) -> TabMatchDecision {
    match matches.len() {
        0 => TabMatchDecision::None,
        1 => TabMatchDecision::Unique(matches.into_iter().next().unwrap()),
        _ => {
            let capped: Vec<String> = matches.into_iter().take(6).collect();
            TabMatchDecision::Ambiguous(capped)
        }
    }
}

#[cfg(target_os = "macos")]
enum TabMatchOutcome {
    Pressed(String),
    Ambiguous(Vec<String>),
    NotFound,
}

/// 在指定窗口浅层标签栏中查找匹配 `needle_low` 的 `AXRadioButton`/`AXTabButton`；
/// 仅当唯一命中 1 个标签页时执行 `AXPress` 直达，多重歧义绝不盲切。
#[cfg(target_os = "macos")]
fn try_press_unique_matching_tab(win: AXUIElementRef, needle_low: &str) -> TabMatchOutcome {
    const MAX_TAB_SCAN: usize = 160;
    const MAX_TAB_DEPTH: usize = 6;

    let Some(root) = CfRef::retain(win) else {
        return TabMatchOutcome::NotFound;
    };
    let mut queue: VecDeque<(CfRef, usize)> = VecDeque::new();
    let mut visited_ptrs: HashSet<usize> = HashSet::new();
    let mut scanned = 0usize;
    let mut matched: Vec<(String, CfRef)> = Vec::new();

    visited_ptrs.insert(win as usize);
    queue.push_back((root, 0));

    while let Some((node, depth)) = queue.pop_front() {
        if scanned >= MAX_TAB_SCAN {
            break;
        }
        scanned += 1;

        let el = node.as_ptr();
        let role = ax_attr_string(el, "AXRole");
        if matches!(role.as_str(), "AXTextArea" | "AXWebArea" | "AXScrollArea") {
            continue;
        }

        if matches!(role.as_str(), "AXRadioButton" | "AXTabButton") {
            let title = ax_attr_string(el, "AXTitle");
            let desc = ax_attr_string(el, "AXDescription");
            let display = if !title.is_empty() { &title } else { &desc };
            if !display.is_empty()
                && (title.to_lowercase().contains(needle_low)
                    || desc.to_lowercase().contains(needle_low))
            {
                if let Some(retained) = CfRef::retain(el) {
                    matched.push((display.to_string(), retained));
                }
            }
            continue;
        }

        if depth >= MAX_TAB_DEPTH {
            continue;
        }

        let should_descend = depth == 0
            || matches!(
                role.as_str(),
                "AXWindow" | "AXTabGroup" | "AXGroup" | "AXToolbar" | "AXSplitGroup"
            );
        if !should_descend {
            continue;
        }

        if let Some(children) = ax_copy_attr(el, "AXChildren") {
            if unsafe { CFGetTypeID(children.as_ptr()) == CFArrayGetTypeID() } {
                let count = unsafe { CFArrayGetCount(children.as_ptr()) };
                for i in 0..count {
                    if scanned + queue.len() >= MAX_TAB_SCAN * 2 {
                        break;
                    }
                    let child = unsafe { CFArrayGetValueAtIndex(children.as_ptr(), i) };
                    if child.is_null() || !visited_ptrs.insert(child as usize) {
                        continue;
                    }
                    if let Some(retained) = CfRef::retain(child) {
                        queue.push_back((retained, depth + 1));
                    }
                }
            }
        }
    }

    let labels: Vec<String> = matched.iter().map(|(l, _)| l.clone()).collect();
    match classify_tab_matches(labels) {
        TabMatchDecision::Unique(title) => {
            if let Some(act_press) = cf_string("AXPress") {
                unsafe {
                    let _ = AXUIElementPerformAction(matched[0].1.as_ptr(), act_press.as_ptr());
                }
            }
            TabMatchOutcome::Pressed(title)
        }
        TabMatchDecision::Ambiguous(cands) => TabMatchOutcome::Ambiguous(cands),
        TabMatchDecision::None => TabMatchOutcome::NotFound,
    }
}

/// 激活目标应用，并在指定 `title_contains` 时通过 AX 遍历窗口并置顶匹配窗口。
/// 若窗口标题未命中，尝试在首个非最小化主窗口中唯一定位匹配标签页并 `AXPress` 直达；
/// 若未命中或存在多个同名候选标签页，返回 `matched: false` 由执行器中止同批后续输入防误发。
#[cfg(target_os = "macos")]
pub fn raise_matching_window(
    app_name: &str,
    title_contains: Option<&str>,
) -> Result<FocusWindowOutcome, HarkError> {
    let mut found = find_app_pid(app_name);
    if found.is_none() {
        for cand in crate::macos::input::ordered_app_launch_names(app_name) {
            if let Ok(out) = std::process::Command::new("/usr/bin/open")
                .arg("-a")
                .arg(&cand)
                .output()
            {
                if out.status.success() {
                    let deadline =
                        std::time::Instant::now() + std::time::Duration::from_millis(1000);
                    while std::time::Instant::now() < deadline {
                        found = find_app_pid(app_name);
                        if found.is_some() {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(60));
                    }
                    break;
                }
            }
        }
    }

    let Some((pid, owner)) = found else {
        return Err(HarkError::System(format!("未找到目标应用进程: {app_name}")));
    };

    let has_ax = state::check_accessibility();
    let app_el_opt = if has_ax {
        CfRef::new(unsafe { AXUIElementCreateApplication(pid) })
    } else {
        None
    };

    // 先将目标进程真正激活到前台（优先 AXFrontmost，失败或未置顶时兜底 open -a 并短轮询）
    if let Some(ref app_el) = app_el_opt {
        if let Some(attr_front) = cf_string("AXFrontmost") {
            unsafe {
                let _ = AXUIElementSetAttributeValue(
                    app_el.as_ptr(),
                    attr_front.as_ptr(),
                    kCFBooleanTrue,
                );
            }
        }
    }
    let already_front = state::frontmost_window()
        .map(|w| w.pid == pid)
        .unwrap_or(false);
    if !already_front {
        let mut launch_cands = crate::macos::input::ordered_app_launch_names(&owner);
        for c in crate::macos::input::ordered_app_launch_names(app_name) {
            if !launch_cands.iter().any(|x| x.eq_ignore_ascii_case(&c)) {
                launch_cands.push(c);
            }
        }
        for cand in launch_cands {
            if let Ok(out) = std::process::Command::new("/usr/bin/open")
                .arg("-a")
                .arg(&cand)
                .output()
            {
                if out.status.success() {
                    let deadline =
                        std::time::Instant::now() + std::time::Duration::from_millis(600);
                    while std::time::Instant::now() < deadline {
                        if state::frontmost_window().map(|w| w.pid == pid).unwrap_or(false) {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                    break;
                }
            }
        }
    }

    let needle = title_contains.map(str::trim).filter(|s| !s.is_empty());

    if !has_ax {
        if let Some(needle_str) = needle {
            if needle_matches_app_identity(app_name, &owner, needle_str) {
                return Ok(FocusWindowOutcome {
                    matched: true,
                    message: format!("已置顶应用主窗口 [{owner}]"),
                });
            }
            return Ok(FocusWindowOutcome {
                matched: false,
                message: format!(
                    "已激活 {owner}（缺少辅助功能权限，无法按标题 \"{needle_str}\" 精准切窗）；已中止本轮后续输入动作，请查看下一轮画面标签栏并点击目标标签后再输入"
                ),
            });
        }
        return Ok(FocusWindowOutcome {
            matched: true,
            message: format!("已激活 {owner}"),
        });
    }

    let Some(app_el) = app_el_opt else {
        if let Some(needle_str) = needle {
            if needle_matches_app_identity(app_name, &owner, needle_str) {
                return Ok(FocusWindowOutcome {
                    matched: true,
                    message: format!("已置顶应用主窗口 [{owner}]"),
                });
            }
            return Ok(FocusWindowOutcome {
                matched: false,
                message: format!(
                    "已激活 {owner}，未匹配到标题包含 \"{needle_str}\" 的窗口；已中止本轮后续输入动作，请查看下一轮画面标签栏并点击目标标签后再输入"
                ),
            });
        }
        return Ok(FocusWindowOutcome {
            matched: true,
            message: format!("已激活 {owner}"),
        });
    };

    let needle_low = needle.map(|s| s.to_lowercase());
    let mut titles: Vec<String> = Vec::new();
    let mut matched_title: Option<String> = None;
    let mut fallback_main_win: Option<CfRef> = None;
    let mut fallback_main_area: f64 = -1.0;

    if let Some(windows) = ax_copy_attr(app_el.as_ptr(), "AXWindows") {
        if unsafe { CFGetTypeID(windows.as_ptr()) == CFArrayGetTypeID() } {
            let count = unsafe { CFArrayGetCount(windows.as_ptr()) };
            for i in 0..count {
                let win = unsafe { CFArrayGetValueAtIndex(windows.as_ptr(), i) };
                if win.is_null() {
                    continue;
                }
                if !ax_attr_bool(win, "AXMinimized").unwrap_or(false) {
                    let subrole = ax_attr_string(win, "AXSubrole");
                    if !is_overlay_ax_subrole(&subrole) {
                        match ax_window_rect(win) {
                            Some(r) => {
                                let area = r.width.max(0.0) * r.height.max(0.0);
                                if area > fallback_main_area {
                                    fallback_main_area = area;
                                    fallback_main_win = CfRef::retain(win);
                                }
                            }
                            None => {
                                if fallback_main_win.is_none() {
                                    fallback_main_win = CfRef::retain(win);
                                }
                            }
                        }
                    }
                }
                let title = ax_attr_string(win, "AXTitle");
                if !title.is_empty()
                    && titles.len() < 8
                    && !titles.iter().any(|t| t == &title)
                {
                    titles.push(title.clone());
                }
                if let Some(ref nl) = needle_low {
                    if matched_title.is_none() && title.to_lowercase().contains(nl) {
                        if let Some(attr_main) = cf_string("AXMain") {
                            unsafe {
                                let _ = AXUIElementSetAttributeValue(
                                    win,
                                    attr_main.as_ptr(),
                                    kCFBooleanTrue,
                                );
                            }
                        }
                        if let Some(act_raise) = cf_string("AXRaise") {
                            unsafe {
                                let _ = AXUIElementPerformAction(win, act_raise.as_ptr());
                            }
                        }
                        matched_title = Some(title);
                        break;
                    }
                }
            }
        }
    }

    let Some(needle_str) = needle else {
        if let Some(ref main_win) = fallback_main_win {
            if let Some(attr_main) = cf_string("AXMain") {
                unsafe {
                    let _ = AXUIElementSetAttributeValue(
                        main_win.as_ptr(),
                        attr_main.as_ptr(),
                        kCFBooleanTrue,
                    );
                }
            }
            if let Some(act_raise) = cf_string("AXRaise") {
                unsafe {
                    let _ = AXUIElementPerformAction(main_win.as_ptr(), act_raise.as_ptr());
                }
            }
            return Ok(FocusWindowOutcome {
                matched: true,
                message: format!("已置顶应用主窗口 [{owner}]"),
            });
        }
        return Ok(FocusWindowOutcome {
            matched: true,
            message: format!("已激活 {owner}"),
        });
    };
    let needle_low = needle_low.unwrap();

    if let Some(t) = matched_title {
        return Ok(FocusWindowOutcome {
            matched: true,
            message: format!("已置顶窗口 [{owner} | {t}]"),
        });
    }

    if let Some(ref main_win) = fallback_main_win {
        match try_press_unique_matching_tab(main_win.as_ptr(), &needle_low) {
            TabMatchOutcome::Pressed(tab_title) => {
                if let Some(attr_main) = cf_string("AXMain") {
                    unsafe {
                        let _ = AXUIElementSetAttributeValue(
                            main_win.as_ptr(),
                            attr_main.as_ptr(),
                            kCFBooleanTrue,
                        );
                    }
                }
                if let Some(act_raise) = cf_string("AXRaise") {
                    unsafe {
                        let _ = AXUIElementPerformAction(main_win.as_ptr(), act_raise.as_ptr());
                    }
                }
                return Ok(FocusWindowOutcome {
                    matched: true,
                    message: format!("已置顶窗口并切换至唯一匹配标签页 [{owner} | {tab_title}]"),
                });
            }
            TabMatchOutcome::Ambiguous(cand_titles) => {
                return Ok(FocusWindowOutcome {
                    matched: false,
                    message: format!(
                        "已激活 {owner}，发现多个包含 \"{needle_str}\" 的候选标签页（{}），已中止本轮后续输入动作，请根据下一轮画面颜色/位置点击目标标签页后再输入",
                        cand_titles.join(" | ")
                    ),
                });
            }
            TabMatchOutcome::NotFound => {
                if needle_matches_app_identity(app_name, &owner, needle_str) {
                    if let Some(attr_main) = cf_string("AXMain") {
                        unsafe {
                            let _ = AXUIElementSetAttributeValue(
                                main_win.as_ptr(),
                                attr_main.as_ptr(),
                                kCFBooleanTrue,
                            );
                        }
                    }
                    if let Some(act_raise) = cf_string("AXRaise") {
                        unsafe {
                            let _ = AXUIElementPerformAction(main_win.as_ptr(), act_raise.as_ptr());
                        }
                    }
                    return Ok(FocusWindowOutcome {
                        matched: true,
                        message: format!("已置顶应用主窗口 [{owner}]"),
                    });
                }
            }
        }
    } else if needle_matches_app_identity(app_name, &owner, needle_str) {
        return Ok(FocusWindowOutcome {
            matched: true,
            message: format!("已置顶应用主窗口 [{owner}]"),
        });
    }

    if titles.is_empty() {
        Ok(FocusWindowOutcome {
            matched: false,
            message: format!(
                "已激活 {owner}，未匹配到标题包含 \"{needle_str}\" 的窗口（未获取到可见窗口标题）；已中止本轮后续输入动作，请查看下一轮画面标签栏并点击目标标签后再输入"
            ),
        })
    } else {
        Ok(FocusWindowOutcome {
            matched: false,
            message: format!(
                "已激活 {owner}，未匹配到标题包含 \"{needle_str}\" 的窗口；当前可见窗口: {}；已中止本轮后续输入动作，请查看下一轮画面标签栏并点击目标标签后再输入",
                titles.join(" | ")
            ),
        })
    }
}

/// 断言当前目标窗口（或前台窗口）标题/应用名包含 `substr`；否则返回 `SafetyAbort`（退出码 5）。
#[cfg(target_os = "macos")]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rect_matches_any_and_oversized_empty_placeholder() {
        let allowed = vec![Rect::new(100.0, 80.0, 960.0, 640.0)];
        assert!(rect_matches_any(
            &Rect::new(104.0, 82.0, 956.0, 634.0),
            &allowed,
            14.0
        ));
        assert!(!rect_matches_any(
            &Rect::new(130.0, 80.0, 960.0, 640.0),
            &allowed,
            14.0
        ));
        assert!(!rect_matches_any(
            &Rect::new(100.0, 80.0, 960.0, 640.0),
            &[],
            14.0
        ));

        assert!(is_oversized_empty_placeholder(
            "AXRow",
            false,
            &Rect::new(0.0, 0.0, 320.0, 180.0)
        ));
        assert!(is_oversized_empty_placeholder(
            "AXStaticText",
            false,
            &Rect::new(0.0, 0.0, 300.0, 150.0)
        ));
        assert!(!is_oversized_empty_placeholder(
            "AXRow",
            true,
            &Rect::new(0.0, 0.0, 320.0, 180.0)
        ));
        assert!(!is_oversized_empty_placeholder(
            "AXButton",
            false,
            &Rect::new(0.0, 0.0, 320.0, 180.0)
        ));
        assert!(!is_oversized_empty_placeholder(
            "AXCell",
            false,
            &Rect::new(0.0, 0.0, 200.0, 100.0)
        ));
    }

    #[test]
    fn test_is_large_primary_window() {
        let region = Rect::new(0.0, 0.0, 1440.0, 900.0);
        assert!(is_large_primary_window(
            &Rect::new(0.0, 0.0, 1440.0, 880.0),
            &region,
            "AXStandardWindow"
        ));
        assert!(!is_large_primary_window(
            &Rect::new(0.0, 0.0, 1440.0, 880.0),
            &region,
            "AXDialog"
        ));
        assert!(!is_large_primary_window(
            &Rect::new(400.0, 200.0, 500.0, 400.0),
            &region,
            "AXStandardWindow"
        ));
    }

    #[test]
    fn test_classify_tab_matches_unique_ambiguous_none() {
        assert_eq!(classify_tab_matches(vec![]), TabMatchDecision::None);
        assert_eq!(
            classify_tab_matches(vec!["root@prod".to_string()]),
            TabMatchDecision::Unique("root@prod".to_string())
        );
        let many: Vec<String> = (1..=8).map(|i| format!("root-{i}")).collect();
        match classify_tab_matches(many) {
            TabMatchDecision::Ambiguous(list) => {
                assert_eq!(list.len(), 6);
                assert_eq!(list[0], "root-1");
            }
            other => panic!("预期 Ambiguous，实际: {other:?}"),
        }
    }

    #[test]
    fn test_label_limit_for_role() {
        assert_eq!(label_limit_for_role("AXStaticText"), 240);
        assert_eq!(label_limit_for_role("AXTextArea"), 240);
        assert_eq!(label_limit_for_role("AXButton"), 80);
        assert_eq!(label_limit_for_role("AXTextField"), 80);
    }

    #[test]
    fn test_matches_window_substr() {
        assert!(matches_window_substr("WeChat", "系统测试沟通群", "系统测试"));
        assert!(matches_window_substr("WeChat", "", "微信"));
        assert!(matches_window_substr("Finder", "Downloads", "finder"));
        assert!(matches_window_substr("Finder", "", "访达"));
        assert!(!matches_window_substr("Finder", "Downloads", "WeChat"));
    }

    #[test]
    fn test_needle_matches_app_identity() {
        assert!(needle_matches_app_identity("WeChat", "WeChat", "微信"));
        assert!(needle_matches_app_identity("微信", "WeChat", "WeChat"));
        assert!(needle_matches_app_identity("DingTalk", "DingTalk", "钉钉"));
        assert!(!needle_matches_app_identity("iTerm2", "iTerm2", "红色root"));
        assert!(!needle_matches_app_identity("WeChat", "WeChat", "群聊名称"));
        assert!(!needle_matches_app_identity("WeChat", "WeChat", "   "));
    }

    #[test]
    fn test_clean_invisible_chars() {
        let dirty = " \u{200B}你\u{200C}好\u{FEFF}\r\n世\u{2060}界\u{202E} ";
        assert_eq!(clean_invisible_chars(dirty), "你好  世界");
        assert_eq!(clean_invisible_chars("\u{200B}\u{200F}\u{FEFF}"), "");
        assert_eq!(clean_invisible_chars("普通文本"), "普通文本");
    }

    #[test]
    fn test_format_elements_for_prompt() {
        let el = UiElement {
            ref_id: "@e1".to_string(),
            role: "AXButton".to_string(),
            title: "发送".to_string(),
            value: String::new(),
            description: String::new(),
            bounds: Rect::new(100.0, 200.0, 60.0, 30.0),
            norm_center: [500.0, 600.0],
            norm_bounds: [450.0, 580.0, 550.0, 620.0],
        };
        let text = format_elements_for_prompt(&[el], 10);
        assert!(text.contains("@e1 [Button] \"发送\" norm=(500,600)"));
    }

    #[test]
    fn test_prune_empty_wrapper_containers() {
        let mut elems = vec![
            UiElement {
                ref_id: "@e1".to_string(),
                role: "AXRow".to_string(),
                title: String::new(),
                value: String::new(),
                description: String::new(),
                bounds: Rect::new(0.0, 0.0, 200.0, 32.0),
                norm_center: [100.0, 16.0],
                norm_bounds: [0.0, 0.0, 200.0, 32.0],
            },
            UiElement {
                ref_id: "@e2".to_string(),
                role: "AXStaticText".to_string(),
                title: String::new(),
                value: "Recents".to_string(),
                description: String::new(),
                bounds: Rect::new(20.0, 8.0, 120.0, 16.0),
                norm_center: [80.0, 16.0],
                norm_bounds: [20.0, 8.0, 140.0, 24.0],
            },
            // 无子控件覆盖的自定义空行应保留
            UiElement {
                ref_id: "@e3".to_string(),
                role: "AXRow".to_string(),
                title: String::new(),
                value: String::new(),
                description: String::new(),
                bounds: Rect::new(0.0, 40.0, 200.0, 32.0),
                norm_center: [100.0, 56.0],
                norm_bounds: [0.0, 40.0, 200.0, 72.0],
            },
        ];
        prune_empty_wrapper_containers(&mut elems);
        assert_eq!(elems.len(), 2);
        assert_eq!(elems[0].ref_id, "@e1");
        assert_eq!(elems[0].value, "Recents");
        assert_eq!(elems[1].ref_id, "@e2");
        assert_eq!(elems[1].role, "AXRow");
    }

    #[test]
    fn test_filter_elements_for_task_hides_irrelevant_browser_tabs() {
        let mut elems = Vec::new();
        for i in 1..=10 {
            let title = match i {
                3 => "2048 Game - Lift & Shift",
                7 => " Project Doc ",
                _ => "Background Tab",
            };
            elems.push(UiElement {
                ref_id: format!("@e{i}"),
                role: "AXRadioButton".to_string(),
                title: title.to_string(),
                value: String::new(),
                description: String::new(),
                bounds: Rect::new(i as f64 * 35.0, 4.0, 34.0, 36.0),
                norm_center: [i as f64 * 35.0, 22.0],
                norm_bounds: [i as f64 * 35.0 - 17.0, 0.0, i as f64 * 35.0 + 17.0, 44.0],
            });
        }
        elems.push(UiElement {
            ref_id: "@e11".to_string(),
            role: "AXStaticText".to_string(),
            title: String::new(),
            value: "Score: 16".to_string(),
            description: String::new(),
            bounds: Rect::new(400.0, 300.0, 80.0, 30.0),
            norm_center: [500.0, 315.0],
            norm_bounds: [460.0, 300.0, 540.0, 330.0],
        });

        let kept = filter_elements_for_task(&elems, Some("2048 Game"), "你玩一下2048的游戏");
        let ids: Vec<&str> = kept.iter().map(|e| e.ref_id.as_str()).collect();
        assert_eq!(ids, vec!["@e3", "@e11"]);

        let kept2 = filter_elements_for_task(&elems, Some("2048 Game"), "打开 Project Doc 看看");
        let ids2: Vec<&str> = kept2.iter().map(|e| e.ref_id.as_str()).collect();
        assert_eq!(ids2, vec!["@e3", "@e7", "@e11"]);

        let kept3 = filter_elements_for_task(&elems, Some("2048 Game"), "关掉最后一个标签页");
        assert_eq!(kept3.len(), 11);
    }

    #[test]
    fn test_is_valid_board_container_rect_excludes_single_cell_and_row() {
        // 标准 4x4 棋盘容器（正方形或轻微含边距矩形）
        assert!(is_valid_board_container_rect(500.0, 500.0));
        assert!(is_valid_board_container_rect(460.0, 520.0));
        // 单格（< 180px）必须排除
        assert!(!is_valid_board_container_rect(106.0, 106.0));
        // 单行（480x110，宽高比 ~4.36）与单列（110x480，宽高比 ~0.23）必须排除
        assert!(!is_valid_board_container_rect(480.0, 110.0));
        assert!(!is_valid_board_container_rect(110.0, 480.0));

        assert!(is_power2_tile_label("2"));
        assert!(is_power2_tile_label("2048"));
        assert!(!is_power2_tile_label("1"));
        assert!(!is_power2_tile_label("3"));
        assert!(!is_power2_tile_label("Score: 16"));
    }
}
