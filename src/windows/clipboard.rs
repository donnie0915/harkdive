//! Windows Win32 原生多格式剪贴板（`CF_HDROP` / `CF_DIB` / `CF_UNICODETEXT`）及近期文件发现。

use std::ffi::OsString;
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use image::{DynamicImage, GenericImageView, RgbaImage};
use windows::Win32::Foundation::{BOOL, HANDLE, HGLOBAL, POINT};
use windows::Win32::Graphics::Gdi::BITMAPINFOHEADER;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::Shell::{DragQueryFileW, DROPFILES, HDROP};

pub use crate::macos::clipboard::{
    find_recent_files_in_dirs, find_recent_files_in_dirs_with_denied, prune_old_clips,
    truncate_chars, ClipboardKind, ClipboardSnapshot, RecentFile, MAX_CLIPBOARD_TEXT_CHARS,
    MAX_CLIP_AGE_SECS, MAX_SAVED_CLIPS,
};
use crate::types::HarkError;

/// RAII 守卫：确保 `OpenClipboard` 成功后必定调用 `CloseClipboard`。
struct ClipboardLock;

impl ClipboardLock {
    fn open() -> Result<Self, HarkError> {
        unsafe {
            OpenClipboard(None)
                .map_err(|e| HarkError::System(format!("打开 Windows 剪贴板失败: {e}")))?;
        }
        Ok(Self)
    }
}

impl Drop for ClipboardLock {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// 返回 Windows 剪贴板默认图片落盘目录（`%LOCALAPPDATA%\harkdive\clips`）。
pub fn default_clips_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let trimmed = local.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("harkdive").join("clips");
        }
    }
    std::env::temp_dir().join("harkdive-clips")
}

/// 读取剪贴板序列号（等效于 macOS `changeCount`）。
pub fn read_clipboard_change_count() -> Option<i64> {
    Some(unsafe { GetClipboardSequenceNumber() as i64 })
}

/// 检测剪贴板当前是否包含文件或图片等非纯文本内容。
pub fn clipboard_has_non_text() -> bool {
    unsafe {
        IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok()
            || IsClipboardFormatAvailable(CF_DIB.0 as u32).is_ok()
    }
}

/// 只读读取剪贴板纯文本（`CF_UNICODETEXT`）。
pub fn read_clipboard_text_raw() -> Option<String> {
    let _lock = ClipboardLock::open().ok()?;
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err() {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
        let hglobal = HGLOBAL(handle.0);
        let ptr = GlobalLock(hglobal) as *const u16;
        if ptr.is_null() {
            return None;
        }
        let byte_len = GlobalSize(hglobal);
        let max_u16 = byte_len / 2;
        let slice = std::slice::from_raw_parts(ptr, max_u16);
        let nul_pos = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        let text = OsString::from_wide(&slice[..nul_pos])
            .to_string_lossy()
            .into_owned();
        let _ = GlobalUnlock(hglobal);
        Some(text)
    }
}

/// 将纯文本写入剪贴板（`CF_UNICODETEXT`）。
pub fn write_clipboard_text(text: &str) -> Result<i64, HarkError> {
    let utf16: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = utf16.len() * 2;
    let _lock = ClipboardLock::open()?;
    unsafe {
        EmptyClipboard()
            .map_err(|e| HarkError::System(format!("清空剪贴板失败: {e}")))?;
        let hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, byte_len)
            .map_err(|e| HarkError::System(format!("分配剪贴板内存失败: {e}")))?;
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            return Err(HarkError::System("锁定剪贴板内存失败".to_string()));
        }
        std::ptr::copy_nonoverlapping(utf16.as_ptr(), ptr, utf16.len());
        let _ = GlobalUnlock(hmem);
        SetClipboardData(CF_UNICODETEXT.0 as u32, HANDLE(hmem.0))
            .map_err(|e| HarkError::System(format!("写入剪贴板文本失败: {e}")))?;
    }
    Ok(unsafe { GetClipboardSequenceNumber() as i64 })
}

fn read_dib_to_rgba(bytes: &[u8]) -> Option<RgbaImage> {
    if bytes.len() < std::mem::size_of::<BITMAPINFOHEADER>() {
        return None;
    }
    let header = unsafe { std::ptr::read_unaligned(bytes.as_ptr() as *const BITMAPINFOHEADER) };
    let w = header.biWidth;
    let h_raw = header.biHeight;
    let bpp = header.biBitCount;
    if w <= 0 || h_raw == 0 || (bpp != 24 && bpp != 32) {
        return None;
    }
    let top_down = h_raw < 0;
    let h = h_raw.unsigned_abs();
    let uw = w as u32;
    let color_bytes = if header.biClrUsed > 0 {
        (header.biClrUsed as usize) * 4
    } else {
        0
    };
    let offset = (header.biSize as usize).saturating_add(color_bytes);
    if offset >= bytes.len() {
        return None;
    }
    let stride = ((uw as usize) * (bpp as usize)).div_ceil(32) * 4;
    let required = stride.checked_mul(h as usize)?;
    if offset + required > bytes.len() {
        return None;
    }
    let src_all = &bytes[offset..offset + required];
    let mut out = vec![0u8; (uw as usize) * (h as usize) * 4];
    for row in 0..(h as usize) {
        let src_row_idx = if top_down { row } else { (h as usize) - 1 - row };
        let src_row = &src_all[src_row_idx * stride..(src_row_idx + 1) * stride];
        let dst_row = &mut out[row * (uw as usize) * 4..(row + 1) * (uw as usize) * 4];
        if bpp == 32 {
            for (d, s) in dst_row
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src_row.as_chunks::<4>().0.iter())
            {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = 255;
            }
        } else {
            for (d, s) in dst_row
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src_row.as_chunks::<3>().0.iter())
            {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = 255;
            }
        }
    }
    RgbaImage::from_raw(uw, h, out)
}

/// 按严格优先级 `Files (CF_HDROP) > Image (CF_DIB) > Text (CF_UNICODETEXT) > Empty` 读取剪贴板快照。
pub fn inspect_clipboard(save_dir: &Path) -> Result<ClipboardSnapshot, HarkError> {
    let change_count = read_clipboard_change_count().unwrap_or(0);
    let _lock = ClipboardLock::open()?;

    unsafe {
        // 1. CF_HDROP 文件列表
        if IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() {
            if let Ok(handle) = GetClipboardData(CF_HDROP.0 as u32) {
                let hdrop = HDROP(handle.0);
                let count = DragQueryFileW(hdrop, u32::MAX, None);
                let mut paths = Vec::new();
                for i in 0..count {
                    let len = DragQueryFileW(hdrop, i, None);
                    if len == 0 {
                        continue;
                    }
                    let mut buf = vec![0u16; (len as usize) + 1];
                    let copied = DragQueryFileW(hdrop, i, Some(&mut buf));
                    if copied > 0 {
                        paths.push(
                            OsString::from_wide(&buf[..copied as usize])
                                .to_string_lossy()
                                .into_owned(),
                        );
                    }
                }
                if !paths.is_empty() {
                    return Ok(ClipboardSnapshot {
                        change_count,
                        kind: ClipboardKind::Files,
                        text: None,
                        image_path: None,
                        image_size: None,
                        file_paths: paths,
                    });
                }
            }
        }

        // 2. CF_DIB 位图无损保存为 PNG
        if IsClipboardFormatAvailable(CF_DIB.0 as u32).is_ok() {
            if let Ok(handle) = GetClipboardData(CF_DIB.0 as u32) {
                let hglobal = HGLOBAL(handle.0);
                let ptr = GlobalLock(hglobal) as *const u8;
                if !ptr.is_null() {
                    let size = GlobalSize(hglobal);
                    let raw = std::slice::from_raw_parts(ptr, size).to_vec();
                    let _ = GlobalUnlock(hglobal);
                    if let Some(rgba) = read_dib_to_rgba(&raw) {
                        let _ = fs::create_dir_all(save_dir);
                        prune_old_clips(save_dir, MAX_SAVED_CLIPS, MAX_CLIP_AGE_SECS);
                        let nanos = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_nanos())
                            .unwrap_or(0);
                        let img_path = save_dir.join(format!("clip-{nanos}.png"));
                        let dims = rgba.dimensions();
                        if DynamicImage::ImageRgba8(rgba).save(&img_path).is_ok() {
                            return Ok(ClipboardSnapshot {
                                change_count,
                                kind: ClipboardKind::Image,
                                text: None,
                                image_path: Some(img_path.to_string_lossy().into_owned()),
                                image_size: Some(dims),
                                file_paths: Vec::new(),
                            });
                        }
                    }
                }
            }
        }

        // 3. CF_UNICODETEXT 文本
        if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok() {
            if let Ok(handle) = GetClipboardData(CF_UNICODETEXT.0 as u32) {
                let hglobal = HGLOBAL(handle.0);
                let ptr = GlobalLock(hglobal) as *const u16;
                if !ptr.is_null() {
                    let max_u16 = GlobalSize(hglobal) / 2;
                    let slice = std::slice::from_raw_parts(ptr, max_u16);
                    let nul_pos = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                    let text = OsString::from_wide(&slice[..nul_pos])
                        .to_string_lossy()
                        .into_owned();
                    let _ = GlobalUnlock(hglobal);
                    if !text.is_empty() {
                        return Ok(ClipboardSnapshot {
                            change_count,
                            kind: ClipboardKind::Text,
                            text: Some(truncate_chars(&text, MAX_CLIPBOARD_TEXT_CHARS)),
                            image_path: None,
                            image_size: None,
                            file_paths: Vec::new(),
                        });
                    }
                }
            }
        }
    }

    Ok(ClipboardSnapshot::empty(change_count))
}

/// 将本地图片解码为 32-bit BGRA `CF_DIB` 写入系统剪贴板。
pub fn write_clipboard_image(path: &Path) -> Result<i64, HarkError> {
    if !path.is_file() {
        return Err(HarkError::InvalidInput(format!(
            "write_clipboard_image 图片文件不存在: {}",
            path.display()
        )));
    }
    let img = image::open(path)
        .map_err(|e| HarkError::System(format!("读取图片失败 ({}): {e}", path.display())))?;
    let (w, h) = img.dimensions();
    let rgba = img.to_rgba8();
    let header_size = std::mem::size_of::<BITMAPINFOHEADER>();
    let pixels_size = (w as usize) * (h as usize) * 4;
    let total_size = header_size + pixels_size;

    let header = BITMAPINFOHEADER {
        biSize: header_size as u32,
        biWidth: w as i32,
        biHeight: h as i32, // bottom-up DIB 兼容所有 Windows 应用
        biPlanes: 1,
        biBitCount: 32,
        biCompression: 0, // BI_RGB
        biSizeImage: pixels_size as u32,
        ..Default::default()
    };

    let _lock = ClipboardLock::open()?;
    unsafe {
        EmptyClipboard()
            .map_err(|e| HarkError::System(format!("清空剪贴板失败: {e}")))?;
        let hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total_size)
            .map_err(|e| HarkError::System(format!("分配剪贴板位图内存失败: {e}")))?;
        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            return Err(HarkError::System("锁定剪贴板位图内存失败".to_string()));
        }
        std::ptr::copy_nonoverlapping(
            &header as *const _ as *const u8,
            ptr,
            header_size,
        );
        let dst = std::slice::from_raw_parts_mut(ptr.add(header_size), pixels_size);
        let src_raw = rgba.as_raw();
        let stride = (w as usize) * 4;
        for row in 0..(h as usize) {
            let src_row = &src_raw[((h as usize) - 1 - row) * stride..((h as usize) - row) * stride];
            let dst_row = &mut dst[row * stride..(row + 1) * stride];
            for (d, s) in dst_row
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src_row.as_chunks::<4>().0.iter())
            {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = s[3];
            }
        }
        let _ = GlobalUnlock(hmem);
        SetClipboardData(CF_DIB.0 as u32, HANDLE(hmem.0))
            .map_err(|e| HarkError::System(format!("写入剪贴板位图失败: {e}")))?;
    }
    Ok(unsafe { GetClipboardSequenceNumber() as i64 })
}

/// 将多个本地文件以 `CF_HDROP` (`DROPFILES` UTF-16LE 双空终止) 写入 Windows 系统剪贴板。
pub fn write_clipboard_files(paths: &[PathBuf]) -> Result<i64, HarkError> {
    if paths.is_empty() {
        return Err(HarkError::InvalidInput(
            "write_clipboard_files 路径列表不能为空".to_string(),
        ));
    }
    let mut wide_list: Vec<u16> = Vec::new();
    for p in paths {
        if !p.is_file() {
            return Err(HarkError::InvalidInput(format!(
                "write_clipboard_files 文件不存在: {}",
                p.display()
            )));
        }
        let abs = p.canonicalize().unwrap_or_else(|_| p.clone());
        // 剥离 canonicalize 在 Windows 下可能附带的 `\\?\` 扩展前缀，兼容旧版桌面软件
        let display = abs.to_string_lossy();
        let cleaned = display.strip_prefix(r"\\?\").unwrap_or(&display);
        wide_list.extend(Path::new(cleaned).as_os_str().encode_wide());
        wide_list.push(0);
    }
    wide_list.push(0); // 双空终止

    let header_size = std::mem::size_of::<DROPFILES>();
    let total_size = header_size + wide_list.len() * 2;
    let header = DROPFILES {
        pFiles: header_size as u32,
        pt: POINT::default(),
        fNC: BOOL(0),
        fWide: BOOL(1),
    };

    let _lock = ClipboardLock::open()?;
    unsafe {
        EmptyClipboard()
            .map_err(|e| HarkError::System(format!("清空剪贴板失败: {e}")))?;
        let hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total_size)
            .map_err(|e| HarkError::System(format!("分配剪贴板文件内存失败: {e}")))?;
        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            return Err(HarkError::System("锁定剪贴板文件内存失败".to_string()));
        }
        std::ptr::copy_nonoverlapping(
            &header as *const _ as *const u8,
            ptr,
            header_size,
        );
        std::ptr::copy_nonoverlapping(
            wide_list.as_ptr() as *const u8,
            ptr.add(header_size),
            wide_list.len() * 2,
        );
        let _ = GlobalUnlock(hmem);
        SetClipboardData(CF_HDROP.0 as u32, HANDLE(hmem.0))
            .map_err(|e| HarkError::System(format!("写入剪贴板文件列表失败: {e}")))?;
    }
    Ok(unsafe { GetClipboardSequenceNumber() as i64 })
}

fn collect_default_recent_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let Ok(profile) = std::env::var("USERPROFILE") else {
        return dirs;
    };
    let root = PathBuf::from(profile);
    for rel in ["Downloads", "Desktop"] {
        let p = root.join(rel);
        if p.is_dir() {
            dirs.push(p);
        }
    }
    // 浅层查找 WeChat Files\<wxid>\FileStorage\File 与 WXWork
    let wechat_root = root.join("Documents").join("WeChat Files");
    if let Ok(entries) = fs::read_dir(&wechat_root) {
        for entry in entries.flatten() {
            let p = entry.path().join("FileStorage").join("File");
            if p.is_dir() {
                dirs.push(p);
            }
        }
    }
    let wxwork_root = root.join("Documents").join("WXWork");
    if wxwork_root.is_dir() {
        dirs.push(wxwork_root);
    }
    dirs
}

/// 扫描 Windows 默认目录中的近期文件（同时返回无权限目录）。
pub fn find_recent_files_with_denied(
    minutes: u64,
    query: Option<&str>,
    limit: usize,
) -> (Vec<RecentFile>, Vec<String>) {
    let dirs = collect_default_recent_dirs();
    find_recent_files_in_dirs_with_denied(&dirs, minutes, query, limit)
}

/// 扫描 Windows 默认目录中的近期文件。
pub fn find_recent_files(minutes: u64, query: Option<&str>, limit: usize) -> Vec<RecentFile> {
    find_recent_files_with_denied(minutes, query, limit).0
}
