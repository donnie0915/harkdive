//! 截屏（/usr/sbin/screencapture）、缩放压缩、纯像素 SoM 标注框绘制与 MAD 帧差检测。

use std::io::Cursor;
#[cfg(target_os = "macos")]
use std::path::Path;
#[cfg(target_os = "macos")]
use std::process::Command;

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, RgbaImage};

use crate::types::{HarkError, Rect, UiElement};

pub const DEFAULT_MAX_EDGE: u32 = 1344;
pub const DEFAULT_JPEG_QUALITY: u8 = 72;
pub const AX_ASSISTED_MAX_EDGE: u32 = 1280;
pub const AX_ASSISTED_JPEG_QUALITY: u8 = 62;
pub const AX_RICH_ELEMENT_THRESHOLD: usize = 5;
pub const DOM_RICH_MAX_EDGE: u32 = 960;
pub const DOM_RICH_JPEG_QUALITY: u8 = 54;
pub const DOM_RICH_ELEMENT_THRESHOLD: usize = 35;
pub const DIFF_THUMB_SIZE: u32 = 160;

/// 统计排除窗口标题栏红/黄/绿按钮（`<= 16x16` 的 `AXButton`）后的有效 AX 业务控件数。
/// WeChat 4.x 等自绘应用每打开一个子窗口都会暴露 3 个 `12x14` 的窗口按钮，内容区控件仍为 0。
pub fn count_meaningful_ax_elements(elements: &[UiElement]) -> usize {
    elements
        .iter()
        .filter(|el| {
            !(el.role == "AXButton" && el.bounds.width <= 16.0 && el.bounds.height <= 16.0)
        })
        .count()
}

/// 根据当前有效 AX 控件数量自适应选择截图分辨率与 JPEG 质量。
/// AX / DOM 控件越丰富，定位越依赖精确 `@eN` 而非像素估算，自动收紧图像体积以减少传输与云端视觉编码延迟。
pub fn select_image_profile(element_count: usize) -> (u32, u8) {
    if element_count >= DOM_RICH_ELEMENT_THRESHOLD {
        (DOM_RICH_MAX_EDGE, DOM_RICH_JPEG_QUALITY)
    } else if element_count >= AX_RICH_ELEMENT_THRESHOLD {
        (AX_ASSISTED_MAX_EDGE, AX_ASSISTED_JPEG_QUALITY)
    } else {
        (DEFAULT_MAX_EDGE, DEFAULT_JPEG_QUALITY)
    }
}

#[cfg(target_os = "macos")]
fn is_jpeg_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"))
}

/// 调起 macOS 原生 `/usr/sbin/screencapture -x` 捕获全屏或单窗口截图。
/// 捕获单窗口时附加 `-o` 排除窗口阴影，确保图像像素边界与 `CGWindowBounds` 严格一致；
/// 若目标路径为 `.jpg`/`.jpeg`，附加 `-t jpg` 原生直出 JPEG，免去数 MB 无损 Retina PNG 落盘与解码。
#[cfg(target_os = "macos")]
pub fn capture_to_file(window_id: Option<u32>, out_path: &Path) -> Result<(), HarkError> {
    let mut cmd = Command::new("/usr/sbin/screencapture");
    cmd.arg("-x"); // 静音无快门声
    if is_jpeg_extension(out_path) {
        cmd.args(["-t", "jpg"]);
    }
    if let Some(wid) = window_id {
        cmd.arg("-o").arg("-l").arg(wid.to_string());
    }
    cmd.arg(out_path);

    let output = cmd
        .output()
        .map_err(|e| HarkError::System(format!("执行 screencapture 失败: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(HarkError::System(format!(
            "screencapture 退出异常 ({}): {}",
            output.status,
            stderr.trim()
        )));
    }
    Ok(())
}

/// 纯函数：格式化 `screencapture -R <x>,<y>,<w>,<h>` 区域参数（四舍五入取整，宽高至少为 1）。
pub fn format_screencapture_rect_arg(rect: &Rect) -> String {
    let x = rect.x.round() as i32;
    let y = rect.y.round() as i32;
    let w = (rect.width.round() as i32).max(1);
    let h = (rect.height.round() as i32).max(1);
    format!("{x},{y},{w},{h}")
}

/// 调起 `/usr/sbin/screencapture -x -R <x>,<y>,<w>,<h>` 捕获指定联合区域（用于包含右键菜单/弹出层）。
#[cfg(target_os = "macos")]
pub fn capture_rect_to_file(rect: &Rect, out_path: &Path) -> Result<(), HarkError> {
    let rect_arg = format_screencapture_rect_arg(rect);
    let mut cmd = Command::new("/usr/sbin/screencapture");
    cmd.arg("-x");
    if is_jpeg_extension(out_path) {
        cmd.args(["-t", "jpg"]);
    }
    let output = cmd
        .arg("-R")
        .arg(&rect_arg)
        .arg(out_path)
        .output()
        .map_err(|e| HarkError::System(format!("执行 screencapture -R 失败: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(HarkError::System(format!(
            "screencapture -R {rect_arg} 退出异常 ({}): {}",
            output.status,
            stderr.trim()
        )));
    }
    Ok(())
}

/// 等比缩小图像，使长边不超过 `max_edge`（不放大）。
pub fn resize_to_max_edge(img: &DynamicImage, max_edge: u32) -> DynamicImage {
    let (w, h) = img.dimensions();
    let longest = w.max(h);
    if longest <= max_edge || max_edge == 0 {
        return img.clone();
    }
    let scale = max_edge as f64 / longest as f64;
    let nw = ((w as f64 * scale).round() as u32).max(1);
    let nh = ((h as f64 * scale).round() as u32).max(1);
    img.resize_exact(nw, nh, FilterType::Triangle)
}

/// 编码为 JPEG 字节流（质量 1..=100）。
pub fn encode_jpeg(img: &DynamicImage, quality: u8) -> Result<Vec<u8>, HarkError> {
    let rgb = img.to_rgb8();
    let mut buf = Cursor::new(Vec::new());
    let mut encoder = JpegEncoder::new_with_quality(&mut buf, quality);
    encoder
        .encode_image(&rgb)
        .map_err(|e| HarkError::System(format!("JPEG 编码失败: {e}")))?;
    Ok(buf.into_inner())
}

/// 生成用于帧差 MAD 计算的 160x160 灰度缩略图字节数组。
pub fn make_diff_thumb(img: &DynamicImage) -> Vec<u8> {
    img.resize_exact(DIFF_THUMB_SIZE, DIFF_THUMB_SIZE, FilterType::Nearest)
        .to_luma8()
        .into_raw()
}

/// 计算两帧缩略图的平均绝对像素差（MAD，范围 0.0..=255.0）。
pub fn compute_mad_bytes(a: &[u8], b: &[u8]) -> f64 {
    let len = a.len().min(b.len());
    if len == 0 {
        return 0.0;
    }
    let sum: u64 = a
        .iter()
        .zip(b.iter())
        .map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs() as u64)
        .sum();
    sum as f64 / len as f64
}

/// 计算两帧缩略图的全局 MAD，并结合局部显著变化像素数判断画面是否发生了有效推进。
/// 在大窗口（95% 静态背景）中执行局部交互（如 2048 移动单个方块、输入框打字、单元格更新）时，
/// 全图平均 MAD 常被稀释至 0.3~1.3（低于 `global_threshold = 1.5`）；
/// 通过统计灰度差 `>= 20` 的显著像素数（`>= max(16, total / 1000)`，160x160 下即 >= 25px），
/// 既能过滤 1~3px 的闪烁光标噪声，又能 100% 识别局部有效变化而不误触发熔断。
pub fn has_meaningful_frame_change(
    prev: &[u8],
    curr: &[u8],
    global_threshold: f64,
) -> (f64, bool) {
    let len = prev.len().min(curr.len());
    if len == 0 {
        return (0.0, false);
    }
    let mut sum: u64 = 0;
    let mut significant_pixels: usize = 0;
    for (&x, &y) in prev.iter().zip(curr.iter()) {
        let diff = (x as i32 - y as i32).unsigned_abs();
        sum += diff as u64;
        if diff >= 20 {
            significant_pixels += 1;
        }
    }
    let mad = sum as f64 / len as f64;
    let min_local_pixels = (len / 1000).max(16);
    let changed = mad >= global_threshold || significant_pixels >= min_local_pixels;
    (mad, changed)
}

/// 计算两张图像之间的 MAD 帧差。
pub fn compute_mad(a: &DynamicImage, b: &DynamicImage) -> f64 {
    let ta = make_diff_thumb(a);
    let tb = make_diff_thumb(b);
    compute_mad_bytes(&ta, &tb)
}

/// 帧稳定判断器：跟踪连续变化量并判断是否已收敛或画面停滞。
#[derive(Debug, Clone)]
pub struct FrameStability {
    pub threshold: f64,
    pub required_stable_ticks: usize,
    stable_ticks: usize,
    last_mad: f64,
}

impl FrameStability {
    pub fn new(threshold: f64, required_stable_ticks: usize) -> Self {
        Self {
            threshold,
            required_stable_ticks: required_stable_ticks.max(1),
            stable_ticks: 0,
            last_mad: 0.0,
        }
    }

    /// 输入本轮相邻采样帧的 MAD，返回是否已经稳定。
    pub fn update(&mut self, mad: f64) -> bool {
        self.last_mad = mad;
        if mad < self.threshold {
            self.stable_ticks += 1;
        } else {
            self.stable_ticks = 0;
        }
        self.stable_ticks >= self.required_stable_ticks
    }

    pub fn last_mad(&self) -> f64 {
        self.last_mad
    }
}

/// 极简 3x5 位图字体（覆盖 0-9, e, @），零系统字体路径依赖。
fn glyph_3x5(ch: char) -> [u8; 5] {
    match ch {
        '0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        '1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        '2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        '3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        '4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        '5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        '6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        '7' => [0b111, 0b001, 0b001, 0b010, 0b010],
        '8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        '9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        'e' | 'E' => [0b111, 0b100, 0b111, 0b100, 0b111],
        '@' => [0b111, 0b101, 0b111, 0b100, 0b111],
        _ => [0b000, 0b000, 0b000, 0b000, 0b000],
    }
}

/// 绘制中性半透明 1px 细虚线外框（3px 亮 / 4px 透），避免用彩色粗实线覆盖控件原本的红/绿/蓝色边框。
fn draw_dashed_rect_alpha(
    img: &mut RgbaImage,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    rgb: [u8; 3],
    alpha: f32,
) {
    let w = img.width() as i32;
    let h = img.height() as i32;
    let cx1 = x1.clamp(0, w - 1);
    let cy1 = y1.clamp(0, h - 1);
    let cx2 = x2.clamp(0, w - 1);
    let cy2 = y2.clamp(0, h - 1);
    if cx2 <= cx1 || cy2 <= cy1 {
        return;
    }

    for (step, x) in (cx1..=cx2).enumerate() {
        if step % 7 < 3 {
            blend_pixel(img, x as u32, cy1 as u32, rgb, alpha);
            blend_pixel(img, x as u32, cy2 as u32, rgb, alpha);
        }
    }
    for (step, y) in (cy1..=cy2).enumerate() {
        if step % 7 < 3 {
            blend_pixel(img, cx1 as u32, y as u32, rgb, alpha);
            blend_pixel(img, cx2 as u32, y as u32, rgb, alpha);
        }
    }
}

/// 绘制中性深灰底白字半透明编号角标（外带 1px 浅灰细描边以兼顾纯黑/纯白背景，绝不使用高饱和彩色背景误导模型）。
fn draw_neutral_badge(img: &mut RgbaImage, origin_x: i32, origin_y: i32, text: &str) {
    let scale = 2i32;
    let char_w = 3 * scale;
    let char_h = 5 * scale;
    let gap = scale;
    let pad = 2i32;
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return;
    }
    let total_w = chars.len() as i32 * char_w + (chars.len() as i32 - 1) * gap + pad * 2;
    let total_h = char_h + pad * 2;

    let max_x = (img.width() as i32 - total_w - 1).max(0);
    let max_y = (img.height() as i32 - total_h - 1).max(0);
    let bx = origin_x.clamp(0, max_x);
    let by = origin_y.clamp(0, max_y);

    fill_rect_alpha(
        img,
        bx,
        by,
        bx + total_w - 1,
        by + total_h - 1,
        [15, 23, 42],
        0.78,
    );
    draw_dashed_rect_alpha(
        img,
        bx,
        by,
        bx + total_w - 1,
        by + total_h - 1,
        [203, 213, 225],
        0.45,
    );

    let w = img.width() as i32;
    let h = img.height() as i32;
    for (ci, ch) in chars.iter().enumerate() {
        let rows = glyph_3x5(*ch);
        let gx = bx + pad + ci as i32 * (char_w + gap);
        let gy = by + pad;
        for (ry, bits) in rows.iter().enumerate() {
            for rx in 0..3 {
                if (bits >> (2 - rx)) & 1 == 1 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = gx + rx * scale + sx;
                            let py = gy + ry as i32 * scale + sy;
                            if px >= 0 && px < w && py >= 0 && py < h {
                                blend_pixel(img, px as u32, py as u32, [248, 250, 252], 0.96);
                            }
                        }
                    }
                }
            }
        }
    }
}

/// 轻量 alpha 混合单个像素，避免辅助网格遮挡底层文字。
fn blend_pixel(img: &mut RgbaImage, x: u32, y: u32, rgb: [u8; 3], alpha: f32) {
    if x >= img.width() || y >= img.height() {
        return;
    }
    let a = alpha.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    let p = img.get_pixel_mut(x, y);
    p[0] = (p[0] as f32 * inv + rgb[0] as f32 * a).round() as u8;
    p[1] = (p[1] as f32 * inv + rgb[1] as f32 * a).round() as u8;
    p[2] = (p[2] as f32 * inv + rgb[2] as f32 * a).round() as u8;
}

fn fill_rect_alpha(img: &mut RgbaImage, x1: i32, y1: i32, x2: i32, y2: i32, rgb: [u8; 3], alpha: f32) {
    let w = img.width() as i32;
    let h = img.height() as i32;
    let cx1 = x1.clamp(0, w - 1);
    let cy1 = y1.clamp(0, h - 1);
    let cx2 = x2.clamp(0, w - 1);
    let cy2 = y2.clamp(0, h - 1);
    for y in cy1..=cy2 {
        for x in cx1..=cx2 {
            blend_pixel(img, x as u32, y as u32, rgb, alpha);
        }
    }
}

fn draw_grid_label(img: &mut RgbaImage, origin_x: i32, origin_y: i32, text: &str) {
    let scale = 2i32;
    let char_w = 3 * scale;
    let char_h = 5 * scale;
    let gap = scale;
    let pad = 2i32;
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return;
    }
    let total_w = chars.len() as i32 * char_w + (chars.len() as i32 - 1) * gap + pad * 2;
    let total_h = char_h + pad * 2;
    let max_x = (img.width() as i32 - total_w - 1).max(0);
    let max_y = (img.height() as i32 - total_h - 1).max(0);
    let bx = origin_x.clamp(0, max_x);
    let by = origin_y.clamp(0, max_y);

    fill_rect_alpha(img, bx, by, bx + total_w - 1, by + total_h - 1, [12, 18, 28], 0.72);
    for (ci, ch) in chars.iter().enumerate() {
        let rows = glyph_3x5(*ch);
        let gx = bx + pad + ci as i32 * (char_w + gap);
        let gy = by + pad;
        for (ry, bits) in rows.iter().enumerate() {
            for rx in 0..3 {
                if (bits >> (2 - rx)) & 1 == 1 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            blend_pixel(
                                img,
                                (gx + rx * scale + sx) as u32,
                                (gy + ry as i32 * scale + sy) as u32,
                                [245, 250, 255],
                                0.95,
                            );
                        }
                    }
                }
            }
        }
    }
}

/// 为低 AX 控件应用叠加淡色 `100..900` 归一化坐标参考虚线网格与边缘刻度标。
pub fn draw_coordinate_grid(img: &mut RgbaImage) {
    const GRID_RGB: [u8; 3] = [14, 116, 144];
    const GRID_ALPHA: f32 = 0.32;
    let w = img.width();
    let h = img.height();
    if w < 100 || h < 100 {
        return;
    }

    for step in (100..=900).step_by(100) {
        let gx = ((step as f64 / 1000.0) * w as f64).round() as u32;
        if gx < w {
            for y in 0..h {
                if (y / 6) % 2 == 0 {
                    blend_pixel(img, gx, y, GRID_RGB, GRID_ALPHA);
                }
            }
            let label = step.to_string();
            draw_grid_label(img, gx as i32 - 13, 2, &label);
        }

        let gy = ((step as f64 / 1000.0) * h as f64).round() as u32;
        if gy < h {
            for x in 0..w {
                if (x / 6) % 2 == 0 {
                    blend_pixel(img, x, gy, GRID_RGB, GRID_ALPHA);
                }
            }
            let label = step.to_string();
            draw_grid_label(img, 2, gy as i32 - 7, &label);
        }
    }
}

/// 在截图上绘制 Set-of-Mark（SoM）高对比度边框与编号标签（使用 `norm_bounds` 0..1000 映射）。
/// 当有效业务 AX 控件数量少于 `AX_RICH_ELEMENT_THRESHOLD`（如 WeChat 4.x / 纯视觉窗口）时，自动叠加淡色 `100..900` 坐标参考网格。
pub fn draw_som_overlay(img: &DynamicImage, elements: &[UiElement]) -> DynamicImage {
    draw_som_overlay_ex(img, elements, false)
}

/// 可选强制叠加 `100..900` 坐标参考网格的 SoM 绘制入口（用于自绘右键菜单等低 AX 弹出层）。
/// 采用统一中性半透明 1px 细虚线框与深灰半透明角标，完整保留原界面控件自身的红/绿/蓝色边框与底色。
pub fn draw_som_overlay_ex(
    img: &DynamicImage,
    elements: &[UiElement],
    force_grid: bool,
) -> DynamicImage {
    const NEUTRAL_DASH_RGB: [u8; 3] = [172, 176, 182];
    const NEUTRAL_DASH_ALPHA: f32 = 0.52;

    let mut canvas = img.to_rgba8();
    if force_grid || count_meaningful_ax_elements(elements) < AX_RICH_ELEMENT_THRESHOLD {
        draw_coordinate_grid(&mut canvas);
    }
    let w = canvas.width() as f64;
    let h = canvas.height() as f64;
    let hide_cramped_tabs = elements
        .iter()
        .filter(|e| crate::macos::ax::is_cramped_browser_tab(e))
        .count()
        > 6;

    for el in elements {
        if hide_cramped_tabs && crate::macos::ax::is_cramped_browser_tab(el) {
            continue;
        }
        let [nx1, ny1, nx2, ny2] = el.norm_bounds;
        let x1 = (nx1 / 1000.0 * w).round() as i32;
        let y1 = (ny1 / 1000.0 * h).round() as i32;
        let x2 = (nx2 / 1000.0 * w).round() as i32;
        let y2 = (ny2 / 1000.0 * h).round() as i32;
        if x2 <= x1 + 2 || y2 <= y1 + 2 {
            continue;
        }

        draw_dashed_rect_alpha(
            &mut canvas,
            x1,
            y1,
            x2,
            y2,
            NEUTRAL_DASH_RGB,
            NEUTRAL_DASH_ALPHA,
        );
        let label = el.ref_id.strip_prefix('@').unwrap_or(&el.ref_id);
        let badge_y = if y1 >= 16 { y1 - 15 } else { y1 };
        draw_neutral_badge(&mut canvas, x1, badge_y, label);
    }

    DynamicImage::ImageRgba8(canvas)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Rect;
    use image::Rgba;

    #[test]
    fn test_compute_mad_identical_and_different() {
        let black = DynamicImage::ImageRgba8(RgbaImage::from_pixel(64, 64, Rgba([0, 0, 0, 255])));
        let white =
            DynamicImage::ImageRgba8(RgbaImage::from_pixel(64, 64, Rgba([255, 255, 255, 255])));
        assert_eq!(compute_mad(&black, &black), 0.0);
        let diff = compute_mad(&black, &white);
        assert!((diff - 255.0).abs() < 0.5);

        // 局部小区域变化（25600 像素中仅 150 个像素变化 90，全局 MAD ≈ 0.53 < 1.5）应被识别为有效变化
        let base = vec![240u8; 25_600];
        let mut tile_moved = base.clone();
        for p in tile_moved.iter_mut().take(150) {
            *p = 150;
        }
        let (mad, changed) = has_meaningful_frame_change(&base, &tile_moved, 1.5);
        assert!(mad < 1.5);
        assert!(changed, "2048 局部方块移动不应因全局背景稀释被误判为静止");

        // 仅 3 个像素闪烁（如输入光标）仍应判定为静止
        let mut cursor_blink = base.clone();
        for p in cursor_blink.iter_mut().take(3) {
            *p = 10;
        }
        let (_, blink_changed) = has_meaningful_frame_change(&base, &cursor_blink, 1.5);
        assert!(!blink_changed, "极小光标闪烁不应误判为界面推进");
    }

    #[test]
    fn test_frame_stability_checker() {
        let mut st = FrameStability::new(1.5, 2);
        assert!(!st.update(10.0));
        assert!(!st.update(0.8)); // 第 1 次稳定
        assert!(st.update(0.4)); // 第 2 次稳定 -> 收敛
        assert!(!st.update(5.0)); // 重新变化 -> 重置
    }

    #[test]
    fn test_draw_som_overlay_modifies_pixels() {
        let base =
            DynamicImage::ImageRgba8(RgbaImage::from_pixel(400, 300, Rgba([240, 240, 240, 255])));
        let el = UiElement {
            ref_id: "@e1".to_string(),
            role: "AXButton".to_string(),
            title: "OK".to_string(),
            value: String::new(),
            description: String::new(),
            bounds: Rect::new(40.0, 60.0, 120.0, 60.0),
            norm_center: [250.0, 300.0],
            norm_bounds: [100.0, 200.0, 400.0, 400.0],
        };
        let marked = draw_som_overlay(&base, &[el]);
        let mad = compute_mad(&base, &marked);
        assert!(mad > 0.5, "SoM 标注应实际绘制边框和标签像素");
    }

    #[test]
    fn test_resize_to_max_edge_preserves_aspect() {
        let big =
            DynamicImage::ImageRgba8(RgbaImage::from_pixel(3000, 1500, Rgba([10, 20, 30, 255])));
        let resized = resize_to_max_edge(&big, 1568);
        assert_eq!(resized.width(), 1568);
        assert_eq!(resized.height(), 784);
    }

    #[test]
    fn test_select_image_profile() {
        assert_eq!(select_image_profile(0), (DEFAULT_MAX_EDGE, DEFAULT_JPEG_QUALITY));
        assert_eq!(select_image_profile(4), (DEFAULT_MAX_EDGE, DEFAULT_JPEG_QUALITY));
        assert_eq!(select_image_profile(5), (AX_ASSISTED_MAX_EDGE, AX_ASSISTED_JPEG_QUALITY));
        assert_eq!(select_image_profile(34), (AX_ASSISTED_MAX_EDGE, AX_ASSISTED_JPEG_QUALITY));
        assert_eq!(select_image_profile(42), (DOM_RICH_MAX_EDGE, DOM_RICH_JPEG_QUALITY));
    }

    #[test]
    fn test_format_screencapture_rect_arg() {
        assert_eq!(
            format_screencapture_rect_arg(&Rect::new(10.4, 20.6, 800.2, 600.8)),
            "10,21,800,601"
        );
        assert_eq!(
            format_screencapture_rect_arg(&Rect::new(-5.0, 0.0, 0.2, 0.0)),
            "-5,0,1,1"
        );
    }

    #[test]
    fn test_draw_som_overlay_adds_grid_only_for_low_ax() {
        let base_color = Rgba([240, 240, 240, 255]);
        let base = DynamicImage::ImageRgba8(RgbaImage::from_pixel(500, 400, base_color));

        // 0 个控件 -> 自动绘制坐标网格
        let with_grid = draw_som_overlay(&base, &[]);
        let grid_mad = compute_mad(&base, &with_grid);
        assert!(grid_mad > 0.1, "低 AX 截图应绘制坐标参考网格 (mad={grid_mad})");

        // 6 个集中在左上角小区域的正常业务控件 -> 不画网格，右下角网格线位置保持原像素
        let elems: Vec<UiElement> = (0..6)
            .map(|i| UiElement {
                ref_id: format!("@e{}", i + 1),
                role: "AXButton".to_string(),
                title: "B".to_string(),
                value: String::new(),
                description: String::new(),
                bounds: Rect::new(10.0, (10 + i * 24) as f64, 30.0, 20.0),
                norm_center: [50.0, (30 + i * 30) as f64],
                norm_bounds: [20.0, (20 + i * 30) as f64, 80.0, (45 + i * 30) as f64],
            })
            .collect();
        assert_eq!(count_meaningful_ax_elements(&elems), 6);
        let no_grid = draw_som_overlay(&base, &elems);
        let check_x = (0.5 * 500.0) as u32;
        let check_y = (0.5 * 400.0) as u32;
        assert_eq!(no_grid.to_rgba8().get_pixel(check_x, check_y), &base_color);
        assert_eq!(no_grid.to_rgba8().get_pixel(400, 320), &base_color);

        // 模拟 WeChat 主窗 + 1 子窗：6 个 12x14 窗口交通灯按钮 -> 有效控件为 0，必须触发网格
        let traffic_lights: Vec<UiElement> = (0..6)
            .map(|i| UiElement {
                ref_id: format!("@e{}", i + 1),
                role: "AXButton".to_string(),
                title: String::new(),
                value: String::new(),
                description: String::new(),
                bounds: Rect::new((20 + i * 18) as f64, 12.0, 12.0, 14.0),
                norm_center: [(26 + i * 18) as f64, 19.0],
                norm_bounds: [(20 + i * 18) as f64, 12.0, (32 + i * 18) as f64, 26.0],
            })
            .collect();
        assert_eq!(count_meaningful_ax_elements(&traffic_lights), 0);
        let wechat_grid = draw_som_overlay(&base, &traffic_lights);
        assert_ne!(
            wechat_grid.to_rgba8().get_pixel(check_x, 0),
            &base_color,
            "多窗口微信仅含交通灯按钮时仍应绘制 500 刻度参考线"
        );
    }

    #[test]
    fn test_draw_som_overlay_ex_force_grid_even_with_rich_ax() {
        let base_color = Rgba([240, 240, 240, 255]);
        let base = DynamicImage::ImageRgba8(RgbaImage::from_pixel(500, 400, base_color));
        let elems: Vec<UiElement> = (0..6)
            .map(|i| UiElement {
                ref_id: format!("@e{}", i + 1),
                role: "AXButton".to_string(),
                title: "B".to_string(),
                value: String::new(),
                description: String::new(),
                bounds: Rect::new(10.0, (10 + i * 24) as f64, 30.0, 20.0),
                norm_center: [50.0, (30 + i * 30) as f64],
                norm_bounds: [20.0, (20 + i * 30) as f64, 80.0, (45 + i * 30) as f64],
            })
            .collect();
        assert_eq!(count_meaningful_ax_elements(&elems), 6);
        let forced = draw_som_overlay_ex(&base, &elems, true);
        let check_x = (0.5 * 500.0) as u32;
        assert_ne!(
            forced.to_rgba8().get_pixel(check_x, 0),
            &base_color,
            "force_grid=true 时即使 AX 控件丰富也应强制绘制坐标参考网格"
        );
    }

    #[test]
    fn test_draw_som_overlay_preserves_original_border_hue() {
        let mut canvas = RgbaImage::from_pixel(400, 200, Rgba([30, 32, 38, 255]));
        // 左框原本是灰色边框 [110, 112, 118]，右框原本是红色边框 [235, 72, 72]
        for x in 40..=160 {
            canvas.put_pixel(x, 60, Rgba([110, 112, 118, 255]));
            canvas.put_pixel(x, 100, Rgba([110, 112, 118, 255]));
        }
        for x in 200..=320 {
            canvas.put_pixel(x, 60, Rgba([235, 72, 72, 255]));
            canvas.put_pixel(x, 100, Rgba([235, 72, 72, 255]));
        }
        let img = DynamicImage::ImageRgba8(canvas);
        let mut elems = vec![
            UiElement {
                ref_id: "@e11".to_string(),
                role: "AXRadioButton".to_string(),
                title: "root 6".to_string(),
                value: String::new(),
                description: String::new(),
                bounds: Rect::new(40.0, 60.0, 120.0, 40.0),
                norm_center: [250.0, 400.0],
                norm_bounds: [100.0, 300.0, 400.0, 500.0],
            },
            UiElement {
                ref_id: "@e12".to_string(),
                role: "AXRadioButton".to_string(),
                title: "root 7".to_string(),
                value: String::new(),
                description: String::new(),
                bounds: Rect::new(200.0, 60.0, 120.0, 40.0),
                norm_center: [650.0, 400.0],
                norm_bounds: [500.0, 300.0, 800.0, 500.0],
            },
        ];
        // 补足 >= 5 个有效控件以测试标准 AX-rich 场景（不叠加 100..900 青色参考网格）
        for i in 0..4 {
            elems.push(UiElement {
                ref_id: format!("@e{}", 20 + i),
                role: "AXButton".to_string(),
                title: "other".to_string(),
                value: String::new(),
                description: String::new(),
                bounds: Rect::new(10.0, (140 + i * 12) as f64, 40.0, 18.0),
                norm_center: [60.0, 750.0],
                norm_bounds: [25.0, 700.0, 125.0, 790.0],
            });
        }
        let marked = draw_som_overlay_ex(&img, &elems, false).to_rgba8();

        // 灰色边框不应被染成高饱和色
        let p_gray = marked.get_pixel(100, 100);
        let gray_spread = (p_gray[0] as i32 - p_gray[2] as i32).abs();
        assert!(gray_spread <= 12, "灰色边框不应被染上色相: {:?}", p_gray);

        // 红色边框即使在虚线覆盖点仍保持明显红色主导，在虚线空隙点 100% 保持原红
        let p_red_gap = marked.get_pixel(204, 100);
        assert_eq!(p_red_gap, &Rgba([235, 72, 72, 255]));
        let p_red_dash = marked.get_pixel(200, 100);
        assert!(
            p_red_dash[0] as i32 > p_red_dash[1] as i32 + 50,
            "红色边框应继续保持红色主导: {:?}",
            p_red_dash
        );
    }
}
