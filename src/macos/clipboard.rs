//! 原生剪贴板感知（JXA NSPasteboard，支持 Files/Image/Text 优先级与无损落盘）及近期文件发现。

use std::fs;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::Command;
use std::time::SystemTime;
#[cfg(target_os = "macos")]
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::types::HarkError;

/// 剪贴板文本最大保留字符数。
pub const MAX_CLIPBOARD_TEXT_CHARS: usize = 4000;
/// 剪贴板图片默认最大保留数量。
pub const MAX_SAVED_CLIPS: usize = 50;
/// 剪贴板图片默认最大保留时长（24 小时）。
pub const MAX_CLIP_AGE_SECS: u64 = 24 * 3600;
/// 近期文件扫描默认每根目录最大访问条目数（配合 BFS + 子目录 mtime 优先避免历史大目录饿死新文件）。
const MAX_SCAN_ITEMS: usize = 6000;
/// 近期文件默认最大扫描深度。
const MAX_SCAN_DEPTH: usize = 2;

/// 剪贴板内容类型（严格优先级：Files > Image > Text > Empty）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardKind {
    Empty,
    Text,
    Image,
    Files,
}

/// 剪贴板只读快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardSnapshot {
    pub change_count: i64,
    pub kind: ClipboardKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_size: Option<(u32, u32)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_paths: Vec<String>,
}

impl ClipboardSnapshot {
    pub fn empty(change_count: i64) -> Self {
        Self {
            change_count,
            kind: ClipboardKind::Empty,
            text: None,
            image_path: None,
            image_size: None,
            file_paths: Vec::new(),
        }
    }
}

/// 近期下载/接收到的本地文件摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentFile {
    pub path: String,
    pub size_bytes: u64,
    pub modified_secs_ago: u64,
}

/// 默认剪贴板图片落盘目录（`$HOME/.cache/harkdive/clips`，回退 `/tmp/harkdive-clips`）。
pub fn default_clips_dir() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed)
                .join(".cache")
                .join("harkdive")
                .join("clips");
        }
    }
    PathBuf::from("/tmp/harkdive-clips")
}

/// 按字符数截断文本，完整保留换行符。
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect()
    }
}

/// 解析 JXA 输出的剪贴板 JSON 快照（纯函数，便于单元测试）。
pub fn parse_clipboard_jxa_output(raw: &str) -> Result<ClipboardSnapshot, HarkError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(HarkError::System("读取剪贴板返回空输出".to_string()));
    }
    let mut snap: ClipboardSnapshot = serde_json::from_str(trimmed)
        .map_err(|e| HarkError::System(format!("解析剪贴板快照失败: {e}")))?;
    if let Some(ref text) = snap.text {
        if text.chars().count() > MAX_CLIPBOARD_TEXT_CHARS {
            snap.text = Some(truncate_chars(text, MAX_CLIPBOARD_TEXT_CHARS));
        }
    }
    Ok(snap)
}

#[cfg(target_os = "macos")]
fn new_osascript_jxa(script: &str) -> Command {
    let mut cmd = Command::new("/usr/bin/osascript");
    cmd.arg("-l")
        .arg("JavaScript")
        .arg("-e")
        .arg(script)
        .env("LANG", "en_US.UTF-8")
        .env("LC_ALL", "en_US.UTF-8")
        .env("LC_CTYPE", "UTF-8");
    cmd
}

/// 轻量读取 macOS 剪贴板 `changeCount`（失败返回 `None`）。
#[cfg(target_os = "macos")]
pub fn read_clipboard_change_count() -> Option<i64> {
    let script = r#"ObjC.import("AppKit"); String(Number($.NSPasteboard.generalPasteboard.changeCount));"#;
    let out = new_osascript_jxa(script).output().ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<i64>()
        .ok()
}

/// 检测剪贴板当前是否包含文件或图片等非纯文本内容（用于保护 `type_text` 的 `ClipboardGuard`）。
#[cfg(target_os = "macos")]
pub fn clipboard_has_non_text() -> bool {
    let script = r#"
ObjC.import("AppKit");
const pb = $.NSPasteboard.generalPasteboard;
const rawTypes = pb.types ? ObjC.unwrap(pb.types) : [];
const types = Array.isArray(rawTypes) ? rawTypes.map(t => String(ObjC.unwrap(t))) : [];
const nonText = ["public.file-url", "NSFilenamesPboardType", "public.png", "public.tiff"];
types.some(t => nonText.indexOf(t) >= 0) ? "1" : "0";
"#;
    match new_osascript_jxa(script).output() {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).trim() == "1",
        _ => false,
    }
}

#[cfg(unix)]
fn set_unix_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

#[cfg(all(target_os = "macos", not(unix)))]
fn set_unix_mode(_path: &Path, _mode: u32) {}

/// 清理 `save_dir` 中超过 `max_files` 个或早于 `max_age_secs` 的旧 `clip-*.png` 文件。
pub fn prune_old_clips(save_dir: &Path, max_files: usize, max_age_secs: u64) {
    let Ok(entries) = fs::read_dir(save_dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut clips: Vec<(PathBuf, u64)> = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !(name.starts_with("clip-") && name.ends_with(".png")) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let age_secs = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        clips.push((path, age_secs));
    }

    // 最新的排在前面
    clips.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)));
    for (idx, (path, age_secs)) in clips.into_iter().enumerate() {
        if idx >= max_files || age_secs > max_age_secs {
            let _ = fs::remove_file(path);
        }
    }
}

/// 只读检查系统剪贴板快照（绝不修改剪贴板内容）。
/// 优先级：Files (`public.file-url`) > Image (`public.png` / `public.tiff`) > Text (`public.utf8-plain-text`) > Empty。
#[cfg(target_os = "macos")]
pub fn inspect_clipboard(save_dir: &Path) -> Result<ClipboardSnapshot, HarkError> {
    fs::create_dir_all(save_dir)
        .map_err(|e| HarkError::System(format!("创建剪贴板缓存目录失败: {e}")))?;
    set_unix_mode(save_dir, 0o700);
    prune_old_clips(save_dir, MAX_SAVED_CLIPS, MAX_CLIP_AGE_SECS);

    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let image_path = save_dir.join(format!("clip-{unix_ms}-{}.png", std::process::id()));

    let script = r#"
ObjC.import("AppKit");
ObjC.import("Foundation");
const env = $.NSProcessInfo.processInfo.environment;
const imgPathObj = env.objectForKey("HARKDIVE_CLIP_IMAGE_PATH");
const imgPath = imgPathObj ? String(ObjC.unwrap(imgPathObj)) : "";
const pb = $.NSPasteboard.generalPasteboard;
const changeCount = Number(pb.changeCount);
const rawTypes = pb.types ? ObjC.unwrap(pb.types) : [];
const types = Array.isArray(rawTypes) ? rawTypes.map(t => String(ObjC.unwrap(t))) : [];
const hasType = t => types.indexOf(t) >= 0;

let result = {
  change_count: changeCount,
  kind: "empty",
  text: null,
  image_path: null,
  image_size: null,
  file_paths: []
};

if (hasType("public.file-url") || hasType("NSFilenamesPboardType")) {
  let paths = [];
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
  if (paths.length > 0) {
    result.kind = "files";
    result.file_paths = paths;
  }
}

if (result.kind === "empty" && (hasType("public.png") || hasType("public.tiff"))) {
  let saved = false;
  let w = 0;
  let h = 0;
  try {
    const img = $.NSImage.alloc.initWithPasteboard(pb);
    if (img && !img.isNil()) {
      const tiff = img.TIFFRepresentation;
      if (tiff && !tiff.isNil()) {
        const rep = $.NSBitmapImageRep.imageRepWithData(tiff);
        if (rep && !rep.isNil()) {
          w = Number(rep.pixelsWide);
          h = Number(rep.pixelsHigh);
          const pngData = rep.representationUsingTypeProperties($.NSPNGFileType, $({}));
          if (pngData && !pngData.isNil() && imgPath) {
            saved = Boolean(pngData.writeToFileAtomically(imgPath, true));
          }
        }
      }
    }
  } catch (e) {}
  if (!saved && imgPath && hasType("public.png")) {
    try {
      const rawPng = pb.dataForType("public.png");
      if (rawPng && !rawPng.isNil()) {
        saved = Boolean(rawPng.writeToFileAtomically(imgPath, true));
      }
    } catch (e) {}
  }
  if (saved) {
    result.kind = "image";
    result.image_path = imgPath;
    if (w > 0 && h > 0) {
      result.image_size = [w, h];
    }
  }
}

if (result.kind === "empty" && (hasType("public.utf8-plain-text") || hasType("NSStringPboardType"))) {
  try {
    const s = pb.stringForType($.NSPasteboardTypeString);
    if (s && !s.isNil()) {
      const str = ObjC.unwrap(s);
      if (typeof str === "string" && str.length > 0) {
        result.kind = "text";
        result.text = str.length > 4000 ? str.slice(0, 4000) : str;
      }
    }
  } catch (e) {}
}

JSON.stringify(result);
"#;

    let out = new_osascript_jxa(script)
        .env("HARKDIVE_CLIP_IMAGE_PATH", &image_path)
        .output()
        .map_err(|e| HarkError::System(format!("调用 osascript 读取剪贴板失败: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(HarkError::System(format!(
            "读取剪贴板失败: {}",
            if stderr.is_empty() {
                out.status.to_string()
            } else {
                stderr
            }
        )));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut snap = parse_clipboard_jxa_output(&stdout)?;

    if snap.kind == ClipboardKind::Image {
        if let Some(ref p) = snap.image_path {
            let saved_path = Path::new(p);
            if saved_path.is_file() {
                set_unix_mode(saved_path, 0o600);
                if snap.image_size.is_none() {
                    if let Ok((w, h)) = image::image_dimensions(saved_path) {
                        snap.image_size = Some((w, h));
                    }
                }
            }
        }
    }

    Ok(snap)
}

fn is_ignored_temp_file(name: &str) -> bool {
    if name.starts_with('.') {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    if lower == "node_modules" || lower == ".git" || lower.ends_with(".app") {
        return true;
    }
    const IGNORED_SUFFIXES: &[&str] = &[
        ".download",
        ".crdownload",
        ".part",
        ".tmp",
        ".db",
        ".db-wal",
        ".db-shm",
        ".db_fts",
        ".db_fts-wal",
        ".sqlite",
        ".sqlite-wal",
        ".sqlite-shm",
        ".log",
        ".holmes",
    ];
    IGNORED_SUFFIXES.iter().any(|suf| lower.ends_with(suf))
}

/// 广度优先（BFS）浅层扫描，并将同层子目录按最近修改时间（mtime）降序入队，
/// 确保刚下载文件的子目录（如 `~/Downloads/reports/`）优先被扫，不被历史大子目录饿死。
fn scan_dir_shallow(
    root: &Path,
    max_depth: usize,
    max_age_secs: u64,
    now: SystemTime,
    out: &mut Vec<RecentFile>,
) {
    use std::collections::VecDeque;

    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
    queue.push_back((root.to_path_buf(), 0));
    let mut visited = 0usize;

    while let Some((dir, depth)) = queue.pop_front() {
        if depth > max_depth || visited >= MAX_SCAN_ITEMS {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut subdirs: Vec<(u64, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            if visited >= MAX_SCAN_ITEMS {
                break;
            }
            visited += 1;

            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if is_ignored_temp_file(name) {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let modified_secs_ago = meta
                .modified()
                .ok()
                .and_then(|m| now.duration_since(m).ok())
                .map(|d| d.as_secs())
                .unwrap_or(u64::MAX);
            if meta.is_dir() {
                if depth < max_depth {
                    subdirs.push((modified_secs_ago, path));
                }
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            if modified_secs_ago <= max_age_secs {
                out.push(RecentFile {
                    path: path.to_string_lossy().into_owned(),
                    size_bytes: meta.len(),
                    modified_secs_ago,
                });
            }
        }
        // 最新修改的子目录排在前面，优先进入下一层 BFS
        subdirs.sort_by_key(|(age, _)| *age);
        for (_, sub) in subdirs {
            queue.push_back((sub, depth + 1));
        }
    }
}

/// 在给定目录列表中浅层扫描近期新增/修改的文件，同时返回因权限拒绝（`PermissionDenied`）无法读取的目录列表。
/// 当传入非空 `query` 且首轮在 `minutes` 窗口内无匹配时，自动放宽至 7 天（10_080 分钟）补扫一次，防止跨时段追问漏检。
pub fn find_recent_files_in_dirs_with_denied(
    dirs: &[PathBuf],
    minutes: u64,
    query: Option<&str>,
    limit: usize,
) -> (Vec<RecentFile>, Vec<String>) {
    const SEVEN_DAYS_SECS: u64 = 7 * 86_400;
    let max_age_secs = minutes.clamp(1, 10_080) * 60;
    let cap = limit.clamp(1, 30);
    let needle = query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase());
    let now = SystemTime::now();

    let scan_once = |age_secs: u64| -> (Vec<RecentFile>, Vec<String>) {
        let mut found = Vec::new();
        let mut denied = Vec::new();
        for dir in dirs {
            match fs::read_dir(dir) {
                Ok(_) => {
                    scan_dir_shallow(dir, MAX_SCAN_DEPTH, age_secs, now, &mut found);
                }
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    denied.push(dir.to_string_lossy().into_owned());
                }
                Err(_) => {}
            }
        }
        if let Some(ref q) = needle {
            found.retain(|f| f.path.to_lowercase().contains(q));
        }
        (found, denied)
    };

    let (mut found, denied) = scan_once(max_age_secs);
    if found.is_empty() && needle.is_some() && max_age_secs < SEVEN_DAYS_SECS {
        let (widened, _) = scan_once(SEVEN_DAYS_SECS);
        found = widened;
    }

    found.sort_by(|a, b| {
        a.modified_secs_ago
            .cmp(&b.modified_secs_ago)
            .then_with(|| a.path.cmp(&b.path))
    });
    found.truncate(cap);
    (found, denied)
}

/// 将本地图片文件写入系统剪贴板（同时声明 `public.png` 与 `public.tiff` 以确保 CLI/桌面应用稳定识别为图片），
/// 返回写入后的最新 `changeCount`。
#[cfg(target_os = "macos")]
pub fn write_clipboard_image(path: &Path) -> Result<i64, HarkError> {
    if !path.is_file() {
        return Err(HarkError::InvalidInput(format!(
            "write_clipboard_image 图片文件不存在: {}",
            path.display()
        )));
    }

    let script = r#"
ObjC.import("AppKit");
ObjC.import("Foundation");
const env = $.NSProcessInfo.processInfo.environment;
const imgPathObj = env.objectForKey("HARKDIVE_CLIP_IMAGE_PATH");
const imgPath = imgPathObj ? String(ObjC.unwrap(imgPathObj)) : "";
if (!imgPath) {
  throw new Error("缺少图片路径环境变量");
}

let pngData = null;
let tiffData = null;
const img = $.NSImage.alloc.initWithContentsOfFile(imgPath);
if (img && !img.isNil()) {
  const tiff = img.TIFFRepresentation;
  if (tiff && !tiff.isNil()) {
    tiffData = tiff;
    const rep = $.NSBitmapImageRep.imageRepWithData(tiff);
    if (rep && !rep.isNil()) {
      const converted = rep.representationUsingTypeProperties($.NSPNGFileType, $({}));
      if (converted && !converted.isNil()) {
        pngData = converted;
      }
    }
  }
}

if (!pngData && imgPath.toLowerCase().endsWith(".png")) {
  const raw = $.NSData.dataWithContentsOfFile(imgPath);
  if (raw && !raw.isNil()) {
    pngData = raw;
  }
}

if (!pngData) {
  throw new Error("无法将文件解码为 PNG 图片数据");
}

const pb = $.NSPasteboard.generalPasteboard;
pb.clearContents;
if (tiffData) {
  pb.declareTypesOwner($(["public.png", "public.tiff"]), null);
  const okPng = Boolean(pb.setDataForType(pngData, "public.png"));
  pb.setDataForType(tiffData, "public.tiff");
  if (!okPng) {
    throw new Error("写入剪贴板 public.png 失败");
  }
} else {
  pb.declareTypesOwner($(["public.png"]), null);
  const okPng = Boolean(pb.setDataForType(pngData, "public.png"));
  if (!okPng) {
    throw new Error("写入剪贴板 public.png 失败");
  }
}
String(Number(pb.changeCount));
"#;

    let out = new_osascript_jxa(script)
        .env("HARKDIVE_CLIP_IMAGE_PATH", path)
        .output()
        .map_err(|e| HarkError::System(format!("调用 osascript 写入剪贴板图片失败: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(HarkError::System(format!(
            "写入剪贴板图片失败: {}",
            if stderr.is_empty() {
                out.status.to_string()
            } else {
                stderr
            }
        )));
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    raw.trim()
        .parse::<i64>()
        .map_err(|e| HarkError::System(format!("解析剪贴板 changeCount 失败: {e} ({})", raw.trim())))
}

/// 将一组本地文件写入系统剪贴板（以 `NSURL` 文件对象形式写入 `NSPasteboard`），
/// 供微信/钉钉/飞书等应用直接 `Cmd+V` 一键回发 Excel / Word / PDF 等附件。
/// 通过环境变量传入 JSON 编码路径数组，避免特殊字符/括号/中文转义风险。
#[cfg(target_os = "macos")]
pub fn write_clipboard_files(paths: &[PathBuf]) -> Result<i64, HarkError> {
    if paths.is_empty() {
        return Err(HarkError::InvalidInput(
            "write_clipboard_files 的 paths 不能为空".to_string(),
        ));
    }
    let mut abs_paths = Vec::with_capacity(paths.len());
    for p in paths {
        if !p.is_file() {
            return Err(HarkError::InvalidInput(format!(
                "write_clipboard_files 文件不存在: {}",
                p.display()
            )));
        }
        let abs = fs::canonicalize(p).unwrap_or_else(|_| p.clone());
        abs_paths.push(abs.to_string_lossy().into_owned());
    }
    let paths_json = serde_json::to_string(&abs_paths)
        .map_err(|e| HarkError::System(format!("序列化文件路径数组失败: {e}")))?;

    let script = r#"
ObjC.import("AppKit");
ObjC.import("Foundation");
const env = $.NSProcessInfo.processInfo.environment;
const jsonObj = env.objectForKey("HARKDIVE_CLIP_FILES_JSON");
const rawJson = jsonObj ? String(ObjC.unwrap(jsonObj)) : "[]";
const paths = JSON.parse(rawJson);
if (!Array.isArray(paths) || paths.length === 0) {
  throw new Error("文件路径数组为空");
}
const urls = $.NSMutableArray.alloc.init;
for (const p of paths) {
  const url = $.NSURL.fileURLWithPath(String(p));
  if (!url || url.isNil()) {
    throw new Error("无法创建文件 URL: " + p);
  }
  urls.addObject(url);
}
const pb = $.NSPasteboard.generalPasteboard;
pb.clearContents;
const ok = Boolean(pb.writeObjects(urls));
if (!ok) {
  throw new Error("写入剪贴板文件对象失败");
}
String(Number(pb.changeCount));
"#;

    let out = new_osascript_jxa(script)
        .env("HARKDIVE_CLIP_FILES_JSON", paths_json)
        .output()
        .map_err(|e| HarkError::System(format!("调用 osascript 写入剪贴板文件失败: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(HarkError::System(format!(
            "写入剪贴板文件失败: {}",
            if stderr.is_empty() {
                out.status.to_string()
            } else {
                stderr
            }
        )));
    }
    let raw = String::from_utf8_lossy(&out.stdout);
    raw.trim()
        .parse::<i64>()
        .map_err(|e| HarkError::System(format!("解析剪贴板 changeCount 失败: {e} ({})", raw.trim())))
}

/// 在给定目录列表中浅层扫描近期新增/修改的文件（纯函数，便于单元测试）。
/// 当 `query` 非空时，仅保留路径或文件名包含 `query`（大小写不敏感）的命中项。
pub fn find_recent_files_in_dirs(
    dirs: &[PathBuf],
    minutes: u64,
    query: Option<&str>,
    limit: usize,
) -> Vec<RecentFile> {
    find_recent_files_in_dirs_with_denied(dirs, minutes, query, limit).0
}

#[cfg(target_os = "macos")]
fn collect_default_recent_dirs() -> Vec<PathBuf> {
    use std::collections::HashSet;

    let mut raw_dirs = Vec::new();
    let Ok(home) = std::env::var("HOME") else {
        return raw_dirs;
    };
    let home_path = PathBuf::from(home);
    raw_dirs.push(home_path.join("Downloads"));
    raw_dirs.push(home_path.join("Desktop"));

    // 钉钉容器 Downloads 通配目录
    let containers = home_path.join("Library").join("Containers");
    if let Ok(entries) = fs::read_dir(&containers) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with("com.alibaba.DingTalkMac") {
                let dl = entry.path().join("Data").join("Downloads");
                if dl.is_dir() {
                    raw_dirs.push(dl);
                }
            }
        }
    }

    // 微信本地消息数据目录（浅层寻找常见 File 子目录）
    let wechat_root = home_path
        .join("Library")
        .join("Containers")
        .join("com.tencent.xinWeChat")
        .join("Data")
        .join("Library")
        .join("Application Support")
        .join("com.tencent.xinWeChat");
    if wechat_root.is_dir() {
        let mut scanned = 0usize;
        collect_wechat_file_dirs(&wechat_root, 0, 4, &mut scanned, &mut raw_dirs);
    }

    // 按规范真实路径去重，避免容器内软链指向 ~/Downloads 导致重复扫描和重复路径
    let mut seen = HashSet::new();
    let mut dirs = Vec::new();
    for d in raw_dirs {
        let key = fs::canonicalize(&d).unwrap_or_else(|_| d.clone());
        if seen.insert(key) {
            dirs.push(d);
        }
    }
    dirs
}

#[cfg(target_os = "macos")]
fn collect_wechat_file_dirs(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    scanned: &mut usize,
    out: &mut Vec<PathBuf>,
) {
    if depth > max_depth || *scanned >= MAX_SCAN_ITEMS {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *scanned >= MAX_SCAN_ITEMS {
            break;
        }
        *scanned += 1;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        if name == "File" || name == "FileStorage" {
            out.push(path);
        } else if depth < max_depth {
            collect_wechat_file_dirs(&path, depth + 1, max_depth, scanned, out);
        }
    }
}

/// 扫描常见本机下载与聊天软件接收目录中的近期文件，并报告因 macOS TCC 权限受限被拒绝的目录。
#[cfg(target_os = "macos")]
pub fn find_recent_files_with_denied(
    minutes: u64,
    query: Option<&str>,
    limit: usize,
) -> (Vec<RecentFile>, Vec<String>) {
    let dirs = collect_default_recent_dirs();
    find_recent_files_in_dirs_with_denied(&dirs, minutes, query, limit)
}

/// 扫描常见本机下载与聊天软件接收目录中的近期文件。
#[cfg(target_os = "macos")]
pub fn find_recent_files(minutes: u64, query: Option<&str>, limit: usize) -> Vec<RecentFile> {
    find_recent_files_with_denied(minutes, query, limit).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_clipboard_jxa_output_all_kinds() {
        let files_json = r#"{"change_count":12,"kind":"files","text":null,"image_path":null,"image_size":null,"file_paths":["/tmp/a.pdf","/tmp/b.png"]}"#;
        let files = parse_clipboard_jxa_output(files_json).unwrap();
        assert_eq!(files.change_count, 12);
        assert_eq!(files.kind, ClipboardKind::Files);
        assert_eq!(files.file_paths, vec!["/tmp/a.pdf", "/tmp/b.png"]);

        let img_json = r#"{"change_count":13,"kind":"image","image_path":"/tmp/clip.png","image_size":[800,600]}"#;
        let img = parse_clipboard_jxa_output(img_json).unwrap();
        assert_eq!(img.kind, ClipboardKind::Image);
        assert_eq!(img.image_path.as_deref(), Some("/tmp/clip.png"));
        assert_eq!(img.image_size, Some((800, 600)));

        let long_text = "中".repeat(4500);
        let text_json = serde_json::json!({
            "change_count": 14,
            "kind": "text",
            "text": long_text,
        })
        .to_string();
        let text = parse_clipboard_jxa_output(&text_json).unwrap();
        assert_eq!(text.kind, ClipboardKind::Text);
        assert_eq!(text.text.as_deref().unwrap().chars().count(), MAX_CLIPBOARD_TEXT_CHARS);

        let empty_json = r#"{"change_count":15,"kind":"empty"}"#;
        let empty = parse_clipboard_jxa_output(empty_json).unwrap();
        assert_eq!(empty.kind, ClipboardKind::Empty);
        assert!(parse_clipboard_jxa_output("  ").is_err());
    }

    #[test]
    fn test_find_recent_files_in_dirs_filters_and_sorts() {
        let root = std::env::temp_dir().join(format!(
            "harkdive-recent-files-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let sub = root.join("sub");
        fs::create_dir_all(&sub).unwrap();

        let keep1 = root.join("report.pdf");
        let keep2 = sub.join("shot.png");
        let hidden = root.join(".secret");
        let part = root.join("big.zip.crdownload");
        let tmp = root.join("temp.TMP");

        fs::write(&keep1, b"pdf-content").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&keep2, b"png").unwrap();
        fs::write(&hidden, b"hidden").unwrap();
        fs::write(&part, b"partial").unwrap();
        fs::write(&tmp, b"tmp").unwrap();

        let results = find_recent_files_in_dirs(std::slice::from_ref(&root), 10, None, 10);
        assert_eq!(results.len(), 2);
        let paths: Vec<&str> = results.iter().map(|r| r.path.as_str()).collect();
        assert!(paths.iter().any(|p| p.ends_with("report.pdf")));
        assert!(paths.iter().any(|p| p.ends_with("shot.png")));
        assert!(results.iter().all(|r| !r.path.contains(".secret")));
        assert!(results.iter().all(|r| !r.path.contains(".crdownload")));
        assert!(results.iter().all(|r| !r.path.contains(".TMP")));
        assert!(results[0].modified_secs_ago <= results[1].modified_secs_ago);

        // limit 截断
        let limited = find_recent_files_in_dirs(std::slice::from_ref(&root), 10, None, 1);
        assert_eq!(limited.len(), 1);

        // 清理临时目录
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_find_recent_files_query_filter_and_ignores_db_logs() {
        let root = std::env::temp_dir().join(format!(
            "harkdive-recent-query-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let sub = root.join("reports");
        let app_bundle = root.join("Fake.app").join("Contents");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&app_bundle).unwrap();

        fs::write(sub.join("分析表_FINAL.XLSX"), b"xlsx").unwrap();
        fs::write(root.join("other.pdf"), b"pdf").unwrap();
        fs::write(root.join("cache.sqlite"), b"db").unwrap();
        fs::write(root.join("index.db-wal"), b"wal").unwrap();
        fs::write(root.join("debug.log"), b"log").unwrap();
        fs::write(app_bundle.join("inside_app.xlsx"), b"skip").unwrap();

        let matched =
            find_recent_files_in_dirs(std::slice::from_ref(&root), 180, Some("xlsx"), 10);
        assert_eq!(matched.len(), 1);
        assert!(matched[0].path.ends_with("分析表_FINAL.XLSX"));

        let all = find_recent_files_in_dirs(std::slice::from_ref(&root), 180, Some("  "), 10);
        assert_eq!(all.len(), 2);
        assert!(all.iter().all(|f| !f.path.contains(".sqlite")));
        assert!(all.iter().all(|f| !f.path.contains(".db-wal")));
        assert!(all.iter().all(|f| !f.path.contains(".log")));
        assert!(all.iter().all(|f| !f.path.contains("Fake.app")));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_prune_old_clips_respects_max_files() {
        let root = std::env::temp_dir().join(format!(
            "harkdive-prune-clips-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        for i in 0..5 {
            let p = root.join(format!("clip-1000{i}-1.png"));
            fs::write(&p, b"img").unwrap();
        }
        // 非 clip-*.png 文件应保留
        let other = root.join("notes.txt");
        fs::write(&other, b"keep").unwrap();

        prune_old_clips(&root, 2, MAX_CLIP_AGE_SECS);
        let remaining: Vec<String> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        let clip_count = remaining
            .iter()
            .filter(|n| n.starts_with("clip-") && n.ends_with(".png"))
            .count();
        assert_eq!(clip_count, 2);
        assert!(remaining.contains(&"notes.txt".to_string()));

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_write_clipboard_image_missing_file_returns_error() {
        let missing = std::env::temp_dir().join("harkdive-definitely-missing-clip-12345.png");
        let err = write_clipboard_image(&missing).expect_err("不存在的文件应返回 InvalidInput 错误");
        assert!(matches!(err, HarkError::InvalidInput(_)));
        assert!(err.to_string().contains("不存在"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn test_write_clipboard_files_validates_empty_and_missing() {
        let empty_err = write_clipboard_files(&[]).expect_err("空数组应返回 InvalidInput");
        assert!(matches!(empty_err, HarkError::InvalidInput(_)));
        assert!(empty_err.to_string().contains("不能为空"));

        let missing = std::env::temp_dir().join("harkdive-missing-file-98765.xlsx");
        let missing_err =
            write_clipboard_files(std::slice::from_ref(&missing)).expect_err("缺失文件应返回 InvalidInput");
        assert!(matches!(missing_err, HarkError::InvalidInput(_)));
        assert!(missing_err.to_string().contains("不存在"));
    }

    #[test]
    fn test_find_recent_files_query_auto_widens_to_seven_days() {
        let root = std::env::temp_dir().join(format!(
            "harkdive-recent-widen-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let old_file_path = root.join("出货订单分摊非融通达汇总.xlsx");
        let f = fs::File::create(&old_file_path).unwrap();
        let four_hours_ago = SystemTime::now() - std::time::Duration::from_secs(4 * 3600);
        f.set_modified(four_hours_ago).unwrap();
        drop(f);

        // 无 query 且 minutes=180 -> 严格遵守时间窗口，不命中 4 小时前文件
        let no_query = find_recent_files_in_dirs(std::slice::from_ref(&root), 180, None, 10);
        assert!(no_query.is_empty(), "无 query 时必须严格遵守 minutes 窗口");

        // 有 query 且 minutes=180 -> 自动放宽至 7 天，成功命中 4 小时前文件
        let with_query = find_recent_files_in_dirs(
            std::slice::from_ref(&root),
            180,
            Some("出货订单分摊非融通达"),
            10,
        );
        assert_eq!(with_query.len(), 1);
        assert!(with_query[0].path.ends_with("出货订单分摊非融通达汇总.xlsx"));

        // 超过 7 天的文件即使带 query 也不命中
        let very_old = root.join("旧账单_十天前.xlsx");
        let f2 = fs::File::create(&very_old).unwrap();
        f2.set_modified(SystemTime::now() - std::time::Duration::from_secs(10 * 86_400))
            .unwrap();
        drop(f2);
        let too_old =
            find_recent_files_in_dirs(std::slice::from_ref(&root), 180, Some("十天前"), 10);
        assert!(too_old.is_empty());

        let _ = fs::remove_dir_all(&root);
    }
}
