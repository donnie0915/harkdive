#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, WebviewWindow};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};
use tokio::process::Command;

const EXPANDED_WIDTH: f64 = 644.0;
const EXPANDED_MIN_HEIGHT: f64 = 160.0;
const EXPANDED_MAX_HEIGHT: f64 = 404.0;
const COMPACT_WIDTH: f64 = 404.0;
const COMPACT_HEIGHT: f64 = 78.0;
const BOTTOM_MARGIN: f64 = 90.0;
const COMPACT_TOP_Y: f64 = 48.0;
const COMPACT_RIGHT_MARGIN: f64 = 24.0;
const COMPACT_BOTTOM_MARGIN: f64 = 28.0;
const KEEP_LAST_TRACES: usize = 10;
const MAX_PASTED_IMAGE_BYTES: usize = 15 * 1024 * 1024;
const KEEP_LAST_INPUT_CLIPS: usize = 40;

/// 托管展开态窗口的最后拖拽锚点坐标（逻辑像素），防止执行完成后打回默认居中位置。
#[derive(Default)]
struct OverlayAnchorState(std::sync::Mutex<Option<(f64, f64)>>);

/// 纯函数：将窗口逻辑左上角坐标钳制在屏幕可见安全区内，防止展开面板时越出屏幕底边。
pub fn clamp_window_position(
    pos: (f64, f64),
    win_size: (f64, f64),
    monitor_size: (f64, f64),
) -> (f64, f64) {
    let max_x = (monitor_size.0 - win_size.0 - 8.0).max(8.0);
    let max_y = (monitor_size.1 - win_size.1 - 12.0).max(36.0);
    (pos.0.clamp(8.0, max_x), pos.1.clamp(36.0, max_y))
}

/// 解析用户粘贴截图缓存目录（macOS/Linux: `~/.cache/harkdive/clips`，Windows: `%LOCALAPPDATA%/harkdive/clips`）。
pub fn resolve_input_clips_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let trimmed = local.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("harkdive").join("clips");
            }
        }
        std::env::temp_dir().join("harkdive-clips")
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join(".cache")
                    .join("harkdive")
                    .join("clips");
            }
        }
        std::env::temp_dir().join("harkdive-clips")
    }
}

/// 纯标准库 Base64 解码（跳过 ASCII 空白，支持剥离 `data:...;base64,` 前缀）。
pub fn decode_base64_image(raw: &str) -> Result<Vec<u8>, String> {
    let trimmed = raw.trim();
    let payload = if let Some(rest) = trimmed.strip_prefix("data:") {
        let (_, b64) = rest
            .split_once(";base64,")
            .ok_or_else(|| "data URI 缺少 ;base64, 标记".to_string())?;
        b64
    } else {
        trimmed
    };

    let mut clean: Vec<u8> = Vec::with_capacity(payload.len());
    for b in payload.bytes() {
        if !b.is_ascii_whitespace() {
            clean.push(b);
        }
    }
    if clean.is_empty() {
        return Err("粘贴图片数据为空".to_string());
    }
    if !clean.len().is_multiple_of(4) {
        return Err("Base64 长度无效".to_string());
    }

    fn val(b: u8) -> Result<u8, String> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(format!("Base64 包含非法字符: {}", b as char)),
        }
    }

    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for &[a, b, c, d] in clean.as_chunks::<4>().0 {
        if a == b'=' || b == b'=' {
            return Err("Base64 填充位置非法".to_string());
        }
        let v0 = val(a)?;
        let v1 = val(b)?;
        out.push((v0 << 2) | (v1 >> 4));
        if c != b'=' {
            let v2 = val(c)?;
            out.push((v1 << 4) | (v2 >> 2));
            if d != b'=' {
                let v3 = val(d)?;
                out.push((v2 << 6) | v3);
            }
        } else if d != b'=' {
            return Err("Base64 填充格式非法".to_string());
        }
    }
    Ok(out)
}

/// 根据常见图片文件魔数识别扩展名。
pub fn detect_image_extension(bytes: &[u8]) -> Result<&'static str, String> {
    if bytes.is_empty() {
        return Err("粘贴图片内容为空".to_string());
    }
    if bytes.len() > MAX_PASTED_IMAGE_BYTES {
        return Err("粘贴图片超过 15MB 大小限制".to_string());
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Ok("png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Ok("jpg");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Ok("webp");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Ok("gif");
    }
    Err("不支持的图片格式（仅支持 PNG / JPEG / WebP / GIF）".to_string())
}

fn prune_old_input_clips(dir: &Path, keep_last: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if !p.is_file() {
                return None;
            }
            let name = p.file_name()?.to_str()?.to_string();
            if name.starts_with("input-") {
                Some((name, p))
            } else {
                None
            }
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    if files.len() > keep_last {
        let remove_count = files.len() - keep_last;
        for (_, old_path) in files.into_iter().take(remove_count) {
            let _ = std::fs::remove_file(old_path);
        }
    }
}

#[tauri::command]
fn save_pasted_image(base64_data: String) -> Result<String, String> {
    let bytes = decode_base64_image(&base64_data)?;
    let ext = detect_image_extension(&bytes)?;
    let dir = resolve_input_clips_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建粘贴图片缓存目录失败: {e}"))?;

    let unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let mut target = dir.join(format!("input-{unix_ms}.{ext}"));
    let mut seq = 1usize;
    while target.exists() {
        target = dir.join(format!("input-{unix_ms}-{seq:02}.{ext}"));
        seq += 1;
    }

    std::fs::write(&target, &bytes).map_err(|e| format!("写入粘贴图片失败: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600));
    }
    prune_old_input_clips(&dir, KEEP_LAST_INPUT_CLIPS);
    Ok(target.to_string_lossy().into_owned())
}

const MAX_ATTACHMENT_ITEMS: usize = 8;

/// 纯函数：校验本地文件路径并分类为 `(绝对/规范路径, 文件名, 是否图片)`。
/// 忽略目录与不存在的路径。
pub fn classify_attachment_path(path: &Path) -> Option<(String, String, bool)> {
    if !path.is_file() {
        return None;
    }
    let abs_path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let name = abs_path.file_name()?.to_str()?.to_string();
    let is_image = abs_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"
            )
        })
        .unwrap_or(false);
    Some((abs_path.to_string_lossy().into_owned(), name, is_image))
}

#[tauri::command]
fn resolve_dropped_files(paths: Vec<String>) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((abs, name, is_image)) = classify_attachment_path(Path::new(trimmed)) {
            if seen.insert(abs.clone()) {
                out.push(json!({
                    "path": abs,
                    "name": name,
                    "kind": if is_image { "image" } else { "file" }
                }));
                if out.len() >= MAX_ATTACHMENT_ITEMS {
                    break;
                }
            }
        }
    }
    out
}

#[tauri::command]
fn read_pasteboard_files() -> Vec<Value> {
    #[cfg(target_os = "macos")]
    {
        let script = r#"
ObjC.import("AppKit");
const pb = $.NSPasteboard.generalPasteboard;
const rawTypes = pb.types ? ObjC.unwrap(pb.types) : [];
const types = Array.isArray(rawTypes) ? rawTypes.map(t => String(ObjC.unwrap(t))) : [];
const hasType = t => types.indexOf(t) >= 0;
let paths = [];
if (hasType("public.file-url") || hasType("NSFilenamesPboardType")) {
  try {
    const opts = $({NSPasteboardURLReadingFileURLsOnlyKey: true});
    const objs = pb.readObjectsForClassesOptions($([$.NSURL]), opts);
    if (objs && !objs.isNil()) {
      const cnt = Number(objs.count);
      for (let i = 0; i < cnt; i++) {
        const p = ObjC.unwrap(objs.objectAtIndex(i).path);
        if (p) paths.push(String(p));
      }
    }
  } catch (e) {}
  if (paths.length === 0 && hasType("NSFilenamesPboardType")) {
    try {
      const pl = pb.propertyListForType("NSFilenamesPboardType");
      if (pl && !pl.isNil()) {
        const arr = ObjC.unwrap(pl);
        if (Array.isArray(arr)) {
          for (const item of arr) {
            const p = ObjC.unwrap(item);
            if (p) paths.push(String(p));
          }
        }
      }
    } catch (e) {}
  }
}
JSON.stringify(paths);
"#;
        let Ok(out) = std::process::Command::new("/usr/bin/osascript")
            .env("LANG", "en_US.UTF-8")
            .env("LC_ALL", "en_US.UTF-8")
            .arg("-l")
            .arg("JavaScript")
            .arg("-e")
            .arg(script)
            .output()
        else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let Ok(raw_paths) = serde_json::from_str::<Vec<String>>(stdout.trim()) else {
            return Vec::new();
        };
        resolve_dropped_files(raw_paths)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

/// 解析执行记录（trace）根目录（macOS/Linux: `~/.cache/harkdive/traces`，Windows: `%LOCALAPPDATA%/harkdive/traces`）。
pub fn resolve_traces_root() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let trimmed = local.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("harkdive").join("traces");
            }
        }
        std::env::temp_dir().join("harkdive-traces")
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join(".cache")
                    .join("harkdive")
                    .join("traces");
            }
        }
        std::env::temp_dir().join("harkdive-traces")
    }
}

/// 在 `root` 下创建新的 `run-*` 目录，并按目录名排序删除超出最近 `keep_last` 个的旧目录。
pub fn prepare_run_trace_dir(root: &Path, keep_last: usize) -> Option<PathBuf> {
    std::fs::create_dir_all(root).ok()?;
    let unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);

    let mut target = root.join(format!("run-{unix_ms}"));
    let mut seq = 1usize;
    while target.exists() {
        target = root.join(format!("run-{unix_ms}-{seq:02}"));
        seq += 1;
    }
    std::fs::create_dir_all(&target).ok()?;

    if let Ok(entries) = std::fs::read_dir(root) {
        let mut run_dirs: Vec<(String, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                if !path.is_dir() {
                    return None;
                }
                let name = path.file_name()?.to_str()?.to_string();
                if name.starts_with("run-") {
                    Some((name, path))
                } else {
                    None
                }
            })
            .collect();
        run_dirs.sort_by(|a, b| a.0.cmp(&b.0));
        let keep = keep_last.max(1);
        if run_dirs.len() > keep {
            let remove_count = run_dirs.len() - keep;
            for (_, old_path) in run_dirs.into_iter().take(remove_count) {
                let _ = std::fs::remove_dir_all(old_path);
            }
        }
    }

    Some(target)
}

/// 跨平台候选路径解析（纯函数，便于单元测试）。
fn select_harkdive_bin(
    env_override: Option<&str>,
    candidates: &[PathBuf],
    fallback: &str,
) -> PathBuf {
    if let Some(val) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(val);
    }
    for p in candidates {
        if p.is_file() {
            return p.clone();
        }
    }
    PathBuf::from(fallback)
}

/// 跨平台查找 `harkdive` 可执行文件。
pub fn locate_harkdive_bin() -> PathBuf {
    let env_bin = std::env::var("HARKDIVE_BIN").ok();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));

    let mut candidates = Vec::new();
    #[cfg(target_os = "windows")]
    {
        if let Some(ref d) = exe_dir {
            candidates.push(d.join("harkdive.exe"));
        }
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let local_p = PathBuf::from(&local);
            candidates.push(local_p.join("Programs").join("HarkDive").join("harkdive.exe"));
            candidates.push(local_p.join("harkdive").join("harkdive.exe"));
        }
        select_harkdive_bin(env_bin.as_deref(), &candidates, "harkdive.exe")
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(home) = std::env::var("HOME") {
            candidates.push(PathBuf::from(home).join(".local/bin/harkdive"));
        }
        candidates.push(PathBuf::from("/opt/homebrew/bin/harkdive"));
        if let Some(ref d) = exe_dir {
            candidates.push(d.join("harkdive"));
            if let Some(contents) = d.parent() {
                if let Some(app_bundle) = contents.parent() {
                    if let Some(dist_dir) = app_bundle.parent() {
                        candidates.push(dist_dir.join("HarkDive.app/Contents/MacOS/harkdive"));
                    }
                }
            }
        }
        select_harkdive_bin(env_bin.as_deref(), &candidates, "harkdive")
    }
}

/// `harkdive run` CLI 参数构造规格。
#[derive(Debug, Clone, Copy)]
pub struct RunArgsSpec<'a> {
    pub task: &'a str,
    pub app: Option<&'a str>,
    pub provider: Option<&'a str>,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub dual_agent: Option<bool>,
    pub human: bool,
    pub dry_run: bool,
    pub trace_dir: Option<&'a Path>,
}

/// 纯函数：构建 `harkdive run` CLI 参数数组。
#[allow(clippy::too_many_arguments)]
pub fn build_run_args(
    task: &str,
    app: Option<&str>,
    provider: Option<&str>,
    model: Option<&str>,
    effort: Option<&str>,
    human: bool,
    dry_run: bool,
    trace_dir: Option<&Path>,
) -> Vec<String> {
    build_run_args_from_spec(&RunArgsSpec {
        task,
        app,
        provider,
        model,
        effort,
        dual_agent: None,
        human,
        dry_run,
        trace_dir,
    })
}

pub fn build_run_args_from_spec(spec: &RunArgsSpec<'_>) -> Vec<String> {
    let mut args = vec![
        "run".to_string(),
        "--json".to_string(),
        "--task".to_string(),
        spec.task.trim().to_string(),
    ];
    if let Some(a) = spec.app.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--app".to_string());
        args.push(a.to_string());
    }
    if let Some(p) = spec.provider.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--provider".to_string());
        args.push(p.to_string());
    }
    if let Some(m) = spec.model.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--model".to_string());
        args.push(m.to_string());
    }
    if let Some(e) = spec.effort.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--effort".to_string());
        args.push(e.to_string());
    }
    match spec.dual_agent {
        Some(true) => args.push("--dual-agent".to_string()),
        Some(false) => args.push("--no-fast".to_string()),
        None => {}
    }
    args.push(if spec.human { "--human" } else { "--instant" }.to_string());
    if spec.dry_run {
        args.push("--dry-run".to_string());
    }
    if let Some(dir) = spec.trace_dir {
        args.push("--save-trace".to_string());
        args.push(dir.to_string_lossy().into_owned());
    }
    args
}

fn new_harkdive_cmd(args: &[String]) -> Command {
    let mut cmd = Command::new(locate_harkdive_bin());
    cmd.args(args);
    #[cfg(target_os = "windows")]
    {
        // Windows 下不弹出黑色控制台窗口
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

async fn exec_harkdive_raw(args: &[String]) -> Result<(i32, String, String), String> {
    let out = new_harkdive_cmd(args)
        .output()
        .await
        .map_err(|e| format!("调用 harkdive 失败: {e}"))?;
    let code = out.status.code().unwrap_or(1);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    Ok((code, stdout, stderr))
}

fn primary_monitor_logical_size(win: &WebviewWindow) -> (f64, f64) {
    if let Ok(Some(m)) = win.primary_monitor() {
        let scale = m.scale_factor();
        let sz = m.size();
        return (sz.width as f64 / scale, sz.height as f64 / scale);
    }
    (1440.0, 900.0)
}

fn position_bottom_center(win: &WebviewWindow, width: f64, height: f64) {
    let (mw, mh) = primary_monitor_logical_size(win);
    let x = ((mw - width) / 2.0).max(0.0);
    let y = (mh - height - BOTTOM_MARGIN).max(COMPACT_TOP_Y);
    let _ = win.set_position(LogicalPosition::new(x, y));
}

fn position_bottom_right(win: &WebviewWindow, width: f64, height: f64) {
    let (mw, mh) = primary_monitor_logical_size(win);
    let x = (mw - width - COMPACT_RIGHT_MARGIN).max(0.0);
    let y = (mh - height - COMPACT_BOTTOM_MARGIN).max(COMPACT_TOP_Y);
    let _ = win.set_position(LogicalPosition::new(x, y));
}

fn toggle_overlay(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let visible = win.is_visible().unwrap_or(false);
        if visible {
            let _ = win.hide();
        } else {
            let _ = win.show();
            let _ = win.set_focus();
            let _ = win.emit("overlay-focus", ());
        }
    }
}

fn open_daemon_logs() {
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let log_path = PathBuf::from(home).join("Library/Logs/harkdive-daemon.stderr.log");
            let _ = std::process::Command::new("/usr/bin/open")
                .arg(log_path)
                .spawn();
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let log_dir = PathBuf::from(local).join("harkdive");
            let _ = std::process::Command::new("explorer").arg(log_dir).spawn();
        }
    }
}

#[tauri::command]
async fn get_status() -> Value {
    let args = vec![
        "daemon".to_string(),
        "status".to_string(),
        "--json".to_string(),
    ];
    match exec_harkdive_raw(&args).await {
        Ok((_, stdout, _)) => serde_json::from_str::<Value>(stdout.trim()).unwrap_or_else(|_| {
            json!({
                "running": false,
                "busy": false,
                "warm_codex_ready": false,
                "warm_agy_ready": false,
                "current_step": 0
            })
        }),
        Err(_) => json!({
            "running": false,
            "busy": false,
            "warm_codex_ready": false,
            "warm_agy_ready": false,
            "current_step": 0
        }),
    }
}

#[tauri::command]
async fn get_doctor() -> Value {
    let args = vec!["doctor".to_string(), "--json".to_string()];
    match exec_harkdive_raw(&args).await {
        Ok((_, stdout, _)) => serde_json::from_str::<Value>(stdout.trim()).unwrap_or_else(|_| {
            json!({
                "ready": false,
                "providers": []
            })
        }),
        Err(_) => json!({
            "ready": false,
            "providers": []
        }),
    }
}

#[tauri::command]
async fn get_models() -> Value {
    let args = vec!["models".to_string(), "--json".to_string()];
    match exec_harkdive_raw(&args).await {
        Ok((_, stdout, _)) => serde_json::from_str::<Value>(stdout.trim()).unwrap_or_else(|_| {
            json!({
                "default_provider": "",
                "default_label": "自动（推荐）",
                "groups": []
            })
        }),
        Err(_) => json!({
            "default_provider": "",
            "default_label": "自动（推荐）",
            "groups": []
        }),
    }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn run_task(
    task: String,
    app: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    dual_agent: Option<bool>,
    human: bool,
    dry_run: bool,
) -> Result<Value, String> {
    if task.trim().is_empty() {
        return Err("任务指令不能为空".to_string());
    }
    let trace_dir = if dry_run {
        None
    } else {
        prepare_run_trace_dir(&resolve_traces_root(), KEEP_LAST_TRACES)
    };
    let args = build_run_args_from_spec(&RunArgsSpec {
        task: &task,
        app: app.as_deref(),
        provider: provider.as_deref(),
        model: model.as_deref(),
        effort: effort.as_deref(),
        dual_agent,
        human,
        dry_run,
        trace_dir: trace_dir.as_deref(),
    });
    let (code, stdout, stderr) = exec_harkdive_raw(&args).await?;
    if let Ok(mut parsed) = serde_json::from_str::<Value>(stdout.trim()) {
        if let (Some(ref dir), Value::Object(ref mut map)) = (&trace_dir, &mut parsed) {
            map.insert(
                "trace_dir".to_string(),
                Value::String(dir.to_string_lossy().into_owned()),
            );
        }
        return Ok(parsed);
    }
    let err_msg = if !stderr.trim().is_empty() {
        stderr.trim().to_string()
    } else if !stdout.trim().is_empty() {
        stdout.trim().to_string()
    } else {
        format!("harkdive 退出码 {code}")
    };
    Ok(json!({
        "status": "failed",
        "exit_code": code,
        "error": err_msg,
        "steps_taken": 0,
        "total_elapsed_ms": 0
    }))
}

#[tauri::command]
async fn cancel_task() -> Value {
    let args = vec![
        "daemon".to_string(),
        "cancel".to_string(),
        "--json".to_string(),
    ];
    match exec_harkdive_raw(&args).await {
        Ok((_, stdout, _)) => serde_json::from_str::<Value>(stdout.trim())
            .unwrap_or_else(|_| json!({ "cancelled": false, "was_busy": false })),
        Err(e) => json!({ "cancelled": false, "was_busy": false, "error": e }),
    }
}

#[tauri::command]
async fn restart_daemon() -> Result<String, String> {
    let args = vec!["daemon".to_string(), "restart".to_string()];
    let (code, stdout, stderr) = exec_harkdive_raw(&args).await?;
    if code == 0 {
        Ok(stdout.trim().to_string())
    } else {
        Err(if !stderr.trim().is_empty() {
            stderr.trim().to_string()
        } else {
            stdout.trim().to_string()
        })
    }
}

#[tauri::command]
async fn list_running_apps() -> Value {
    let args = vec!["windows".to_string(), "--json".to_string()];
    match exec_harkdive_raw(&args).await {
        Ok((_, stdout, _)) => serde_json::from_str::<Value>(stdout.trim())
            .unwrap_or_else(|_| json!({ "apps": [], "windows": [] })),
        Err(_) => json!({ "apps": [], "windows": [] }),
    }
}

#[cfg(target_os = "windows")]
const REG_RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(target_os = "windows")]
const REG_RUN_VALUE: &str = "HarkDiveOverlay";

/// 纯函数：判断命令行参数是否以开机自启静默模式（`--autostart`）启动。
pub fn is_autostart_launch(args: &[String]) -> bool {
    args.iter().any(|a| a == "--autostart")
}

/// 纯函数：生成 macOS LaunchAgent 自启 plist（附带 `--autostart` 静默参数与 UTF-8/PATH 环境变量）。
pub fn render_macos_autostart_plist(exe: &Path, home: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.harkdive.overlay</string>
    <key>ProgramArguments</key>
    <array>
        <string>{}</string>
        <string>--autostart</string>
    </array>
    <key>EnvironmentVariables</key>
    <dict>
        <key>HOME</key>
        <string>{home}</string>
        <key>PATH</key>
        <string>{home}/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
        <key>LANG</key>
        <string>en_US.UTF-8</string>
        <key>LC_ALL</key>
        <string>en_US.UTF-8</string>
    </dict>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
</dict>
</plist>
"#,
        exe.to_string_lossy()
    )
}

/// 纯函数：生成 Windows 注册表 `Run` 键命令字符串（引号包裹路径 + `--autostart`）。
pub fn format_windows_autostart_command(exe: &Path) -> String {
    format!("\"{}\" --autostart", exe.to_string_lossy())
}

#[cfg(target_os = "macos")]
fn overlay_autostart_plist_path() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    Some(
        PathBuf::from(home)
            .join("Library")
            .join("LaunchAgents")
            .join("com.harkdive.overlay.plist"),
    )
}

#[tauri::command]
fn get_autostart() -> bool {
    #[cfg(target_os = "macos")]
    {
        overlay_autostart_plist_path()
            .map(|p| p.is_file())
            .unwrap_or(false)
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("reg")
            .args(["query", REG_RUN_KEY, "/v", REG_RUN_VALUE])
            .creation_flags(0x0800_0000)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        false
    }
}

#[tauri::command]
fn set_autostart(enabled: bool) -> Result<bool, String> {
    #[cfg(target_os = "macos")]
    {
        let plist = overlay_autostart_plist_path()
            .ok_or_else(|| "无法解析 HOME 目录".to_string())?;
        if enabled {
            if let Some(parent) = plist.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("创建 LaunchAgents 目录失败: {e}"))?;
            }
            let home = std::env::var("HOME").unwrap_or_default();
            let exe = std::env::current_exe()
                .map_err(|e| format!("获取当前程序路径失败: {e}"))?;
            let content = render_macos_autostart_plist(&exe, &home);
            std::fs::write(&plist, content)
                .map_err(|e| format!("写入自启配置失败: {e}"))?;
            Ok(true)
        } else {
            if plist.exists() {
                std::fs::remove_file(&plist)
                    .map_err(|e| format!("移除自启配置失败: {e}"))?;
            }
            Ok(false)
        }
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("获取当前程序路径失败: {e}"))?;
            let cmd_val = format_windows_autostart_command(&exe);
            let out = std::process::Command::new("reg")
                .args([
                    "add",
                    REG_RUN_KEY,
                    "/v",
                    REG_RUN_VALUE,
                    "/t",
                    "REG_SZ",
                    "/d",
                    &cmd_val,
                    "/f",
                ])
                .creation_flags(0x0800_0000)
                .output()
                .map_err(|e| format!("写入 Windows 自启注册表失败: {e}"))?;
            if out.status.success() {
                Ok(true)
            } else {
                Err(format!(
                    "写入 Windows 自启注册表失败: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ))
            }
        } else {
            if get_autostart() {
                let out = std::process::Command::new("reg")
                    .args(["delete", REG_RUN_KEY, "/v", REG_RUN_VALUE, "/f"])
                    .creation_flags(0x0800_0000)
                    .output()
                    .map_err(|e| format!("移除 Windows 自启注册表失败: {e}"))?;
                if !out.status.success() {
                    return Err(format!(
                        "移除 Windows 自启注册表失败: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    ));
                }
            }
            Ok(false)
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = enabled;
        Err("当前平台暂未实现开机自启".to_string())
    }
}

fn resolve_harkdive_config_path() -> Result<PathBuf, String> {
    if let Ok(custom) = std::env::var("HARKDIVE_CONFIG") {
        if !custom.trim().is_empty() {
            return Ok(PathBuf::from(custom));
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            if !appdata.trim().is_empty() {
                return Ok(PathBuf::from(appdata).join("harkdive").join("config.toml"));
            }
        }
        let base = std::env::var("USERPROFILE")
            .map_err(|_| "无法解析 APPDATA 或 USERPROFILE 目录".to_string())?;
        Ok(PathBuf::from(base).join(".config").join("harkdive").join("config.toml"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let home = std::env::var("HOME").map_err(|_| "无法解析 HOME 目录".to_string())?;
        Ok(PathBuf::from(home).join(".config").join("harkdive").join("config.toml"))
    }
}

#[tauri::command]
async fn open_config_file() -> Result<(), String> {
    let cfg_path = resolve_harkdive_config_path()?;
    if !cfg_path.is_file() {
        let args = vec!["config".to_string(), "init".to_string()];
        let (code, stdout, stderr) = exec_harkdive_raw(&args).await?;
        if code != 0 && !cfg_path.is_file() {
            let msg = if !stderr.trim().is_empty() {
                stderr.trim()
            } else {
                stdout.trim()
            };
            return Err(format!("初始化配置文件失败: {msg}"));
        }
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/open")
            .arg(&cfg_path)
            .spawn()
            .map_err(|e| format!("打开配置文件失败: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", &cfg_path.to_string_lossy()])
            .spawn()
            .map_err(|e| format!("打开配置文件失败: {e}"))?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        std::process::Command::new("xdg-open")
            .arg(&cfg_path)
            .spawn()
            .map_err(|e| format!("打开配置文件失败: {e}"))?;
        Ok(())
    }
}

/// 纯函数：安全校验指定留痕目录是否严格位于 `root` 之下的真实子目录（防路径遍历）。
pub fn validate_trace_subdir(root: &Path, target: &Path) -> Result<PathBuf, String> {
    let canon_root = root
        .canonicalize()
        .map_err(|_| "执行记录根目录不存在".to_string())?;
    let canon_target = target
        .canonicalize()
        .map_err(|_| "指定的留痕目录不存在".to_string())?;
    if !canon_target.is_dir() {
        return Err("指定的留痕路径不是目录".to_string());
    }
    if canon_target == canon_root || !canon_target.starts_with(&canon_root) {
        return Err("拒绝打开执行记录根目录之外的路径".to_string());
    }
    Ok(canon_target)
}

#[tauri::command]
fn open_specific_trace_dir(path: String) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("留痕目录路径为空".to_string());
    }
    let dir = validate_trace_subdir(&resolve_traces_root(), Path::new(trimmed))?;
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/open")
            .arg(&dir)
            .spawn()
            .map_err(|e| format!("打开留痕目录失败: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .arg(&dir)
            .spawn()
            .map_err(|e| format!("打开留痕目录失败: {e}"))?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        std::process::Command::new("xdg-open")
            .arg(&dir)
            .spawn()
            .map_err(|e| format!("打开留痕目录失败: {e}"))?;
        Ok(())
    }
}

#[tauri::command]
fn open_traces_dir() -> Result<(), String> {
    let dir = resolve_traces_root();
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建执行记录目录失败: {e}"))?;
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/open")
            .arg(&dir)
            .spawn()
            .map_err(|e| format!("打开执行记录目录失败: {e}"))?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .arg(&dir)
            .spawn()
            .map_err(|e| format!("打开执行记录目录失败: {e}"))?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        std::process::Command::new("xdg-open")
            .arg(&dir)
            .spawn()
            .map_err(|e| format!("打开执行记录目录失败: {e}"))?;
        Ok(())
    }
}

#[tauri::command]
fn set_overlay_mode(
    win: WebviewWindow,
    state: tauri::State<'_, OverlayAnchorState>,
    compact: bool,
    height: Option<f64>,
    reposition: Option<bool>,
) -> Result<(), String> {
    let scale = win.scale_factor().unwrap_or(1.0).max(0.5);
    let monitor_sz = primary_monitor_logical_size(&win);
    if compact {
        // 在缩小移动为右下角胶囊前，保存展开态用户拖拽位置
        if let (Ok(pos), Ok(sz)) = (win.outer_position(), win.outer_size()) {
            let log_w = sz.width as f64 / scale;
            if log_w > COMPACT_WIDTH + 40.0 {
                let log_pos = (pos.x as f64 / scale, pos.y as f64 / scale);
                if let Ok(mut guard) = state.0.lock() {
                    *guard = Some(log_pos);
                }
            }
        }
        win.set_size(LogicalSize::new(COMPACT_WIDTH, COMPACT_HEIGHT))
            .map_err(|e| e.to_string())?;
        position_bottom_right(&win, COMPACT_WIDTH, COMPACT_HEIGHT);
    } else {
        let h = height
            .unwrap_or(172.0)
            .clamp(EXPANDED_MIN_HEIGHT, EXPANDED_MAX_HEIGHT);
        win.set_size(LogicalSize::new(EXPANDED_WIDTH, h))
            .map_err(|e| e.to_string())?;
        if reposition.unwrap_or(true) {
            let saved = state.0.lock().ok().and_then(|g| *g);
            if let Some(saved_pos) = saved {
                let clamped = clamp_window_position(saved_pos, (EXPANDED_WIDTH, h), monitor_sz);
                let _ = win.set_position(LogicalPosition::new(clamped.0, clamped.1));
            } else {
                position_bottom_center(&win, EXPANDED_WIDTH, h);
            }
        } else if let Ok(pos) = win.outer_position() {
            let cur_pos = (pos.x as f64 / scale, pos.y as f64 / scale);
            let clamped = clamp_window_position(cur_pos, (EXPANDED_WIDTH, h), monitor_sz);
            if clamped.1 < cur_pos.1 - 1.0 {
                let _ = win.set_position(LogicalPosition::new(clamped.0, clamped.1));
                if let Ok(mut guard) = state.0.lock() {
                    *guard = Some(clamped);
                }
            }
        }
    }
    Ok(())
}

fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let toggle_item = MenuItem::with_id(app, "toggle", "显示/隐藏悬浮窗", true, None::<&str>)?;
    let cancel_item = MenuItem::with_id(app, "cancel", "停止当前任务", true, None::<&str>)?;
    let restart_item = MenuItem::with_id(app, "restart", "重启后台服务", true, None::<&str>)?;
    let traces_item = MenuItem::with_id(app, "traces", "打开执行记录", true, None::<&str>)?;
    let config_item = MenuItem::with_id(app, "config", "打开配置文件", true, None::<&str>)?;
    let logs_item = MenuItem::with_id(app, "logs", "查看运行日志", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, "quit", "退出 HarkDive", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &toggle_item,
            &cancel_item,
            &restart_item,
            &traces_item,
            &config_item,
            &logs_item,
            &sep,
            &quit_item,
        ],
    )?;

    let icon = Image::from_bytes(include_bytes!("../icons/32x32.png"))?;
    TrayIconBuilder::with_id("harkdive-tray")
        .icon(icon)
        .tooltip("HarkDive")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_overlay(tray.app_handle());
            }
        })
        .on_menu_event(|app, event| match event.id.as_ref() {
            "toggle" => toggle_overlay(app),
            "cancel" => {
                tauri::async_runtime::spawn(async {
                    let _ = cancel_task().await;
                });
            }
            "restart" => {
                tauri::async_runtime::spawn(async {
                    let _ = restart_daemon().await;
                });
            }
            "traces" => {
                let _ = open_traces_dir();
            }
            "config" => {
                tauri::async_runtime::spawn(async {
                    let _ = open_config_file().await;
                });
            }
            "logs" => open_daemon_logs(),
            "quit" => app.exit(0),
            _ => {}
        })
        .build(app)?;

    Ok(())
}

fn main() {
    tauri::Builder::default()
        .manage(OverlayAnchorState::default())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state == ShortcutState::Pressed {
                        toggle_overlay(app);
                    }
                })
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            get_status,
            get_doctor,
            get_models,
            list_running_apps,
            get_autostart,
            set_autostart,
            open_config_file,
            open_traces_dir,
            open_specific_trace_dir,
            save_pasted_image,
            resolve_dropped_files,
            read_pasteboard_files,
            run_task,
            cancel_task,
            restart_daemon,
            set_overlay_mode
        ])
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let launch_args: Vec<String> = std::env::args().collect();
            let silent_autostart = is_autostart_launch(&launch_args);
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.set_shadow(false);
                position_bottom_center(&win, EXPANDED_WIDTH, 172.0);
                if silent_autostart {
                    let _ = win.hide();
                } else {
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            }

            if let Err(e) = setup_tray(app.handle()) {
                eprintln!("[HarkDiveOverlay] 系统托盘初始化失败: {e}");
            }

            if let Ok(shortcut) = "CmdOrCtrl+Shift+H".parse::<Shortcut>() {
                if let Err(e) = app.global_shortcut().register(shortcut) {
                    eprintln!("[HarkDiveOverlay] 注册全局快捷键 CmdOrCtrl+Shift+H 失败: {e}");
                }
            }

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("启动 HarkDiveOverlay 失败");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_run_args() {
        let trace = Path::new("/tmp/harkdive-trace-test");
        let args = build_run_args(
            " 计算 1+1 ",
            Some(" Calculator "),
            Some("agy_helium"),
            Some("gemini-4-carbon"),
            Some("high"),
            false,
            true,
            Some(trace),
        );
        assert_eq!(
            args,
            vec![
                "run",
                "--json",
                "--task",
                "计算 1+1",
                "--app",
                "Calculator",
                "--provider",
                "agy_helium",
                "--model",
                "gemini-4-carbon",
                "--effort",
                "high",
                "--instant",
                "--dry-run",
                "--save-trace",
                "/tmp/harkdive-trace-test"
            ]
        );

        let minimal = build_run_args("打开设置", None, Some("  "), None, Some(""), true, false, None);
        assert_eq!(
            minimal,
            vec!["run", "--json", "--task", "打开设置", "--human"]
        );
    }

    #[test]
    fn test_prepare_run_trace_dir_rotation() {
        let root = std::env::temp_dir().join(format!(
            "harkdive-trace-rotation-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        // 预先创建 4 个旧目录与 1 个非 run- 目录
        for i in 1..=4 {
            std::fs::create_dir_all(root.join(format!("run-1000{i}"))).unwrap();
        }
        std::fs::create_dir_all(root.join("keep-other")).unwrap();

        let created = prepare_run_trace_dir(&root, 3).expect("应成功创建 trace 目录");
        assert!(created.is_dir());

        let mut names: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();

        let run_count = names.iter().filter(|n| n.starts_with("run-")).count();
        assert_eq!(run_count, 3);
        assert!(names.contains(&"keep-other".to_string()));
        assert!(!names.contains(&"run-10001".to_string()));
        assert!(!names.contains(&"run-10002".to_string()));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_select_harkdive_bin_priority() {
        let tmp = std::env::temp_dir().join("harkdive-overlay-bin-test");
        std::fs::create_dir_all(&tmp).unwrap();
        let existing = tmp.join("harkdive-existing");
        std::fs::write(&existing, b"bin").unwrap();

        let from_env = select_harkdive_bin(
            Some("/custom/harkdive"),
            std::slice::from_ref(&existing),
            "harkdive",
        );
        assert_eq!(from_env, PathBuf::from("/custom/harkdive"));

        let from_cand = select_harkdive_bin(
            Some("   "),
            &[tmp.join("nonexistent"), existing.clone()],
            "harkdive",
        );
        assert_eq!(from_cand, existing);

        let fallback = select_harkdive_bin(None, &[tmp.join("nonexistent")], "harkdive");
        assert_eq!(fallback, PathBuf::from("harkdive"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_autostart_helpers() {
        assert!(!is_autostart_launch(&["harkdive-overlay".to_string()]));
        assert!(is_autostart_launch(&[
            "harkdive-overlay".to_string(),
            "--autostart".to_string()
        ]));

        let plist = render_macos_autostart_plist(
            Path::new("/Applications/HarkDiveOverlay.app/Contents/MacOS/harkdive-overlay"),
            "/Users/alice",
        );
        assert!(plist.contains("<string>--autostart</string>"));
        assert!(plist.contains("<string>en_US.UTF-8</string>"));
        assert!(plist.contains("/Users/alice/.local/bin:/opt/homebrew/bin"));
        assert!(plist.contains("<string>/Users/alice</string>"));

        let win_cmd = format_windows_autostart_command(Path::new(
            r"C:\Program Files\HarkDive\harkdive-overlay.exe",
        ));
        assert_eq!(
            win_cmd,
            r#""C:\Program Files\HarkDive\harkdive-overlay.exe" --autostart"#
        );
    }

    #[test]
    fn test_validate_trace_subdir_prevents_traversal() {
        let base = std::env::temp_dir().join(format!(
            "harkdive-validate-trace-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("traces");
        let valid = root.join("run-12345");
        let outside = base.join("outside");
        std::fs::create_dir_all(&valid).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let ok = validate_trace_subdir(&root, &valid).expect("合法子目录应通过校验");
        assert_eq!(ok, valid.canonicalize().unwrap());

        assert!(validate_trace_subdir(&root, &root).is_err(), "不允许直接传入根目录自身");
        assert!(validate_trace_subdir(&root, &outside).is_err(), "不允许打开根目录之外的路径");
        assert!(
            validate_trace_subdir(&root, &root.join("../outside")).is_err(),
            "必须拦截 ../ 路径遍历"
        );
        assert!(
            validate_trace_subdir(&root, &root.join("run-missing")).is_err(),
            "不存在的目录应返回错误"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_clamp_window_position() {
        let mon = (1440.0, 900.0);
        let win = (644.0, 260.0);
        // 合法中间位置原样保留
        assert_eq!(clamp_window_position((300.0, 200.0), win, mon), (300.0, 200.0));
        // 越过左/上边界钳制到最小边距
        assert_eq!(clamp_window_position((-40.0, 5.0), win, mon), (8.0, 36.0));
        // 展开变高导致底边越界时向上平滑托起
        assert_eq!(clamp_window_position((900.0, 720.0), win, mon), (788.0, 628.0));
    }

    #[test]
    fn test_decode_and_detect_pasted_image() {
        let png_header = b"\x89PNG\r\n\x1a\n";
        let uri = "data:image/png;base64,iVBORw0KGgo=";
        let decoded = decode_base64_image(uri).expect("应成功解码 PNG data URI");
        assert_eq!(decoded, png_header);
        assert_eq!(detect_image_extension(&decoded).unwrap(), "png");
        assert_eq!(decode_base64_image("aGVsbG8=").unwrap(), b"hello");

        // JPEG 魔数
        assert_eq!(detect_image_extension(&[0xFF, 0xD8, 0xFF, 0xE0]).unwrap(), "jpg");
        // WebP 魔数
        assert_eq!(detect_image_extension(b"RIFF\x00\x00\x00\x00WEBP").unwrap(), "webp");
        // GIF 魔数
        assert_eq!(detect_image_extension(b"GIF89a\x01\x00").unwrap(), "gif");
        // 非法格式/空数据/非法 base64
        assert!(detect_image_extension(b"").is_err());
        assert!(detect_image_extension(b"not-an-image").is_err());
        assert!(decode_base64_image("data:image/png;no_b64").is_err());
        assert!(decode_base64_image("!!!!").is_err());
    }

    #[test]
    fn test_classify_attachment_path_and_resolve_dropped() {
        let dir = std::env::temp_dir().join(format!(
            "harkdive-attach-classify-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let img = dir.join("shot.PNG");
        let xls = dir.join("汇总表.xlsx");
        let sub = dir.join("folder");
        std::fs::write(&img, b"img").unwrap();
        std::fs::write(&xls, b"xls").unwrap();
        std::fs::create_dir_all(&sub).unwrap();

        let c_img = classify_attachment_path(&img).expect("PNG 应通过");
        assert_eq!(c_img.1, "shot.PNG");
        assert!(c_img.2);

        let c_xls = classify_attachment_path(&xls).expect("xlsx 应通过");
        assert_eq!(c_xls.1, "汇总表.xlsx");
        assert!(!c_xls.2);

        assert!(classify_attachment_path(&sub).is_none(), "目录应被忽略");
        assert!(
            classify_attachment_path(&dir.join("missing.pdf")).is_none(),
            "不存在的文件应被忽略"
        );

        let resolved = resolve_dropped_files(vec![
            img.to_string_lossy().into_owned(),
            img.to_string_lossy().into_owned(), // 重复项应去重
            xls.to_string_lossy().into_owned(),
            sub.to_string_lossy().into_owned(),
        ]);
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0]["kind"], "image");
        assert_eq!(resolved[1]["kind"], "file");
        assert_eq!(resolved[1]["name"], "汇总表.xlsx");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
