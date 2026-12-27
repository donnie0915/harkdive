//! Windows Win32 GDI 极速截屏（`GetDC` + `CreateDIBSection` + `BitBlt`）并复用跨平台图像处理管线。

use std::path::Path;

use image::{DynamicImage, RgbaImage};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
};

use crate::macos::screen as shared;
pub use crate::macos::screen::{
    compute_mad, compute_mad_bytes, count_meaningful_ax_elements, draw_coordinate_grid,
    draw_som_overlay, draw_som_overlay_ex, encode_jpeg, has_meaningful_frame_change,
    make_diff_thumb, resize_to_max_edge, select_image_profile, FrameStability,
    DEFAULT_JPEG_QUALITY, DEFAULT_MAX_EDGE,
};
use crate::types::{HarkError, Rect};
use crate::windows::state;

/// 使用 Win32 GDI 截取指定屏幕逻辑/物理矩形为 `DynamicImage`。
pub fn capture_rect_to_image(rect: &Rect) -> Result<DynamicImage, HarkError> {
    state::ensure_dpi_aware();
    let vscreen = state::virtual_screen_rect();
    let clipped = rect.intersect(&vscreen).unwrap_or(vscreen);
    let x = clipped.x.round() as i32;
    let y = clipped.y.round() as i32;
    let w = (clipped.width.round() as i32).max(1);
    let h = (clipped.height.round() as i32).max(1);

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return Err(HarkError::System("获取桌面 DC 失败".to_string()));
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            return Err(HarkError::System("创建兼容内存 DC 失败".to_string()));
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // 负高度表示 top-down DIB，无需再翻转行
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let bitmap = match CreateDIBSection(screen_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
        {
            Ok(bm) => bm,
            Err(e) => {
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(None, screen_dc);
                return Err(HarkError::System(format!("CreateDIBSection 失败: {e}")));
            }
        };

        let old_obj = SelectObject(mem_dc, bitmap);
        let blt_res = BitBlt(mem_dc, 0, 0, w, h, screen_dc, x, y, SRCCOPY);
        let mut rgba_bytes = vec![0u8; (w as usize) * (h as usize) * 4];
        if blt_res.is_ok() && !bits_ptr.is_null() {
            let src = std::slice::from_raw_parts(bits_ptr as *const u8, rgba_bytes.len());
            for (dst_px, src_px) in rgba_bytes
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<4>().0.iter())
            {
                // BGRA -> RGBA（Alpha 固定为 255 防止透明窗口变黑）
                dst_px[0] = src_px[2];
                dst_px[1] = src_px[1];
                dst_px[2] = src_px[0];
                dst_px[3] = 255;
            }
        }

        let _ = SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(bitmap);
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);

        if let Err(e) = blt_res {
            return Err(HarkError::System(format!("BitBlt 截屏失败: {e}")));
        }

        let img = RgbaImage::from_raw(w as u32, h as u32, rgba_bytes)
            .ok_or_else(|| HarkError::System("构建截屏 RgbaImage 失败".to_string()))?;
        Ok(DynamicImage::ImageRgba8(img))
    }
}

/// 捕获指定窗口 ID 或全屏图像。
pub fn capture_window_or_screen(window_id: Option<u32>) -> Result<DynamicImage, HarkError> {
    if let Some(wid) = window_id {
        let hwnd = windows::Win32::Foundation::HWND(wid as usize as *mut std::ffi::c_void);
        if let Some(rect) = state::get_window_rect(hwnd) {
            return capture_rect_to_image(&rect);
        }
    }
    capture_rect_to_image(&state::main_screen_rect())
}

/// 兼容 `capture_to_file` 接口（保存 PNG 文件）。
pub fn capture_to_file(window_id: Option<u32>, out_path: &Path) -> Result<(), HarkError> {
    let img = capture_window_or_screen(window_id)?;
    let _ = shared::DEFAULT_MAX_EDGE;
    img.save(out_path)
        .map_err(|e| HarkError::System(format!("保存截图失败: {e}")))
}

/// 兼容 `capture_rect_to_file` 接口（保存 PNG 文件）。
pub fn capture_rect_to_file(rect: &Rect, out_path: &Path) -> Result<(), HarkError> {
    let img = capture_rect_to_image(rect)?;
    img.save(out_path)
        .map_err(|e| HarkError::System(format!("保存区域截图失败: {e}")))
}
