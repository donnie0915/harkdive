//! 拟人化算法（纯函数设计，可注入 RNG 进行确定性单元测试）：
//! - 三次贝塞尔曲线鼠标轨迹（含 ease-in-out 与微抖动）
//! - 目标框内高斯截断随机落点
//! - 拟人化打字节奏
//! - 分段平滑滚动步列
//! - 物理鼠标接管偏差判定

use std::f64::consts::PI;

use rand::Rng;

use crate::types::Rect;

/// 计算三次贝塞尔曲线上参数 `t` (`0.0..=1.0`) 处的点。
pub fn bezier_point(
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    p3: (f64, f64),
    t: f64,
) -> (f64, f64) {
    let t = t.clamp(0.0, 1.0);
    let mt = 1.0 - t;
    let x = mt.powi(3) * p0.0
        + 3.0 * mt.powi(2) * t * p1.0
        + 3.0 * mt * t.powi(2) * p2.0
        + t.powi(3) * p3.0;
    let y = mt.powi(3) * p0.1
        + 3.0 * mt.powi(2) * t * p1.1
        + 3.0 * mt * t.powi(2) * p2.1
        + t.powi(3) * p3.1;
    (x, y)
}

/// 三次缓入缓出时间映射函数，将线性进度映射到自然加减速曲线。
pub fn ease_in_out_cubic(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// 生成从 `start` 到 `end` 的拟人化鼠标移动轨迹点列。
/// 不变量：首点严格等于 `start`，末点严格等于 `end`，长度在 `[8, 65]`（极短距离可更短但 ≥ 2）。
pub fn generate_mouse_path<R: Rng + ?Sized>(
    start: (f64, f64),
    end: (f64, f64),
    rng: &mut R,
) -> Vec<(f64, f64)> {
    let dx = end.0 - start.0;
    let dy = end.1 - start.1;
    let dist = (dx * dx + dy * dy).sqrt();
    if dist < 2.0 {
        return vec![start, end];
    }

    let steps = ((dist / 16.0).round() as usize).clamp(8, 65);
    // 计算垂直于连线的单位法向量，用于构造自然弧线控制点
    let nx = -dy / dist;
    let ny = dx / dist;
    let curve_scale = (dist * 0.18).clamp(8.0, 90.0);
    let side = if rng.gen_bool(0.5) { 1.0 } else { -1.0 };

    let offset1 = side * rng.gen_range(0.25..1.0) * curve_scale;
    let offset2 = side * rng.gen_range(-0.35..0.85) * curve_scale;
    let p1 = (
        start.0 + dx * rng.gen_range(0.20..0.38) + nx * offset1,
        start.1 + dy * rng.gen_range(0.20..0.38) + ny * offset1,
    );
    let p2 = (
        start.0 + dx * rng.gen_range(0.62..0.82) + nx * offset2,
        start.1 + dy * rng.gen_range(0.62..0.82) + ny * offset2,
    );

    let mut path = Vec::with_capacity(steps + 1);
    path.push(start);
    for i in 1..steps {
        let linear_t = i as f64 / steps as f64;
        let eased_t = ease_in_out_cubic(linear_t);
        let (bx, by) = bezier_point(start, p1, p2, end, eased_t);
        // 仅在中间段叠加 ±1.5px 的微抖动，靠近端点逐渐收敛
        let jitter_amp = (1.0 - (2.0 * linear_t - 1.0).abs()).clamp(0.0, 1.0) * 1.5;
        let jx = rng.gen_range(-jitter_amp..=jitter_amp);
        let jy = rng.gen_range(-jitter_amp..=jitter_amp);
        path.push((bx + jx, by + jy));
    }
    path.push(end);
    path
}

/// 判断鼠标实际位置相对预期位置是否超出物理接管阈值。
pub fn is_user_takeover(expected: (f64, f64), actual: (f64, f64), threshold_px: f64) -> bool {
    let dx = actual.0 - expected.0;
    let dy = actual.1 - expected.1;
    (dx * dx + dy * dy).sqrt() > threshold_px
}

/// 生成单步鼠标移动延时（毫秒）：起止较慢、中段较快。
pub fn mouse_step_delay_ms<R: Rng + ?Sized>(index: usize, total: usize, rng: &mut R) -> u64 {
    if total <= 1 {
        return 4;
    }
    let progress = index as f64 / total as f64;
    let edge_factor = (2.0 * progress - 1.0).abs(); // 0=中段，1=起止
    let base = 4.0 + edge_factor * 7.0;
    let jitter = rng.gen_range(-1.5..=2.5);
    (base + jitter).round().clamp(2.0, 18.0) as u64
}

/// 标准正态采样（Box-Muller 变换，避免引入额外 rand_distr 依赖）。
fn sample_standard_normal<R: Rng + ?Sized>(rng: &mut R) -> f64 {
    let u1: f64 = rng.gen_range(1e-6_f64..1.0_f64);
    let u2: f64 = rng.gen_range(0.0_f64..1.0_f64);
    (-2.0 * u1.ln()).sqrt() * (2.0 * PI * u2).cos()
}

/// 在目标矩形内采样截断高斯随机落点，严格落在矩形内且避开极边缘。
pub fn sample_point_in_rect<R: Rng + ?Sized>(rect: &Rect, rng: &mut R) -> (f64, f64) {
    let (cx, cy) = rect.center();
    if rect.width <= 4.0 || rect.height <= 4.0 {
        return (cx, cy);
    }
    let margin_x = (rect.width * 0.12).min(6.0);
    let margin_y = (rect.height * 0.12).min(6.0);
    let min_x = rect.x + margin_x;
    let max_x = rect.right() - margin_x;
    let min_y = rect.y + margin_y;
    let max_y = rect.bottom() - margin_y;

    let sigma_x = rect.width * 0.16;
    let sigma_y = rect.height * 0.16;

    let x = (cx + sample_standard_normal(rng) * sigma_x).clamp(min_x, max_x);
    let y = (cy + sample_standard_normal(rng) * sigma_y).clamp(min_y, max_y);
    (x, y)
}

/// 拟人化按键间隔（毫秒）。
pub fn typing_delay_ms<R: Rng + ?Sized>(ch: char, rng: &mut R) -> u64 {
    match ch {
        '\n' | '\r' => rng.gen_range(120..=260),
        '.' | ',' | '!' | '?' | ';' | ':' | '。' | '，' | '！' | '？' => rng.gen_range(95..=210),
        ' ' => rng.gen_range(55..=125),
        _ => rng.gen_range(35..=115),
    }
}

/// 将一次滚动拆分成多段缓入缓出平滑小步，严格保证 `sum(steps) == (total_dx, total_dy)`。
pub fn split_scroll_steps<R: Rng + ?Sized>(
    total_dx: i32,
    total_dy: i32,
    rng: &mut R,
) -> Vec<(i32, i32)> {
    let mag = (total_dx.abs().max(total_dy.abs())) as f64;
    if mag < 1.0 {
        return Vec::new();
    }
    let steps = ((mag / 45.0).ceil() as usize).clamp(3, 14);
    let mut acc_x = 0i32;
    let mut acc_y = 0i32;
    let mut out = Vec::with_capacity(steps);

    for i in 1..=steps {
        let target_ratio = if i == steps {
            1.0
        } else {
            let base = ease_in_out_cubic(i as f64 / steps as f64);
            (base + rng.gen_range(-0.03..=0.03)).clamp(0.0, 1.0)
        };
        let next_x = if i == steps {
            total_dx
        } else {
            (total_dx as f64 * target_ratio).round() as i32
        };
        let next_y = if i == steps {
            total_dy
        } else {
            (total_dy as f64 * target_ratio).round() as i32
        };
        let sx = next_x - acc_x;
        let sy = next_y - acc_y;
        acc_x = next_x;
        acc_y = next_y;
        if sx != 0 || sy != 0 {
            out.push((sx, sy));
        }
    }
    // 防御性保证总和精确相等
    if acc_x != total_dx || acc_y != total_dy {
        out.push((total_dx - acc_x, total_dy - acc_y));
    }
    out
}

/// 判断真实鼠标位置相对预期位置是否发生物理接管（欧氏距离 > threshold）。
pub fn should_abort_mouse_takeover(expected: (f64, f64), actual: (f64, f64), threshold: f64) -> bool {
    let dx = actual.0 - expected.0;
    let dy = actual.1 - expected.1;
    (dx * dx + dy * dy).sqrt() > threshold
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::StdRng;
    use rand::SeedableRng;

    #[test]
    fn test_mouse_path_endpoints_and_bounds() {
        let mut rng = StdRng::seed_from_u64(42);
        let start = (100.0, 150.0);
        let end = (820.0, 610.0);
        let path = generate_mouse_path(start, end, &mut rng);

        assert!(path.len() >= 8 && path.len() <= 66);
        assert_eq!(path.first().copied(), Some(start));
        assert_eq!(path.last().copied(), Some(end));
        for (x, y) in &path {
            assert!(x.is_finite() && y.is_finite());
        }
    }

    #[test]
    fn test_sample_point_in_rect_stays_inside_and_varies() {
        let mut rng = StdRng::seed_from_u64(7);
        let rect = Rect::new(200.0, 300.0, 120.0, 44.0);
        let mut saw_non_center = false;
        let center = rect.center();
        for _ in 0..200 {
            let (x, y) = sample_point_in_rect(&rect, &mut rng);
            assert!(x >= rect.x && x <= rect.right());
            assert!(y >= rect.y && y <= rect.bottom());
            if (x - center.0).abs() > 1.0 || (y - center.1).abs() > 1.0 {
                saw_non_center = true;
            }
        }
        assert!(saw_non_center, "高斯随机落点不应永远落在正中心");
    }

    #[test]
    fn test_split_scroll_steps_sums_exactly() {
        let mut rng = StdRng::seed_from_u64(123);
        let steps = split_scroll_steps(45, -320, &mut rng);
        assert!(!steps.is_empty());
        let sum_x: i32 = steps.iter().map(|s| s.0).sum();
        let sum_y: i32 = steps.iter().map(|s| s.1).sum();
        assert_eq!(sum_x, 45);
        assert_eq!(sum_y, -320);
    }

    #[test]
    fn test_takeover_detection() {
        assert!(!should_abort_mouse_takeover((100.0, 100.0), (110.0, 110.0), 25.0));
        assert!(should_abort_mouse_takeover((100.0, 100.0), (130.0, 100.0), 25.0));
    }

    #[test]
    fn test_ease_in_out_cubic_boundaries() {
        assert_eq!(ease_in_out_cubic(0.0), 0.0);
        assert!((ease_in_out_cubic(0.5) - 0.5).abs() < 1e-9);
        assert_eq!(ease_in_out_cubic(1.0), 1.0);
    }
}
