//! 实时 AX 网格自校准追踪器与 64 位位棋盘 Expectimax 2048 求解引擎。
//!
//! 无需任何特定网站硬编码：通过物理正方形网格等距不变量自动从 `UiElement` 列表聚类出 4×4 棋盘，
//! 并使用查表加速的 Expectimax + 角落蛇形单调梯度评估在 `< 1.5ms` 内选出每一步最优方向键。

use std::sync::OnceLock;

use crate::macos::ax;
use crate::types::UiElement;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridDir {
    Down,
    Right,
    Left,
    Up,
}

impl GridDir {
    pub fn key_name(self) -> &'static str {
        match self {
            GridDir::Down => "ArrowDown",
            GridDir::Right => "ArrowRight",
            GridDir::Left => "ArrowLeft",
            GridDir::Up => "ArrowUp",
        }
    }

    pub const ALL: [GridDir; 4] = [GridDir::Down, GridDir::Right, GridDir::Left, GridDir::Up];
}

struct MoveTables {
    row_left: Box<[u16; 65536]>,
    row_right: Box<[u16; 65536]>,
    row_heur: Box<[f64; 65536]>,
}

static TABLES: OnceLock<MoveTables> = OnceLock::new();

fn reverse_row(row: u16) -> u16 {
    ((row & 0x000F) << 12) | ((row & 0x00F0) << 4) | ((row & 0x0F00) >> 4) | ((row & 0xF000) >> 12)
}

fn transpose(x: u64) -> u64 {
    let a1 = x & 0xF0F0_0F0F_F0F0_0F0F;
    let a2 = x & 0x0000_F0F0_0000_F0F0;
    let a3 = x & 0x0F0F_0000_0F0F_0000;
    let a = a1 | (a2 << 12) | (a3 >> 12);
    let b1 = a & 0xFF00_FF00_00FF_00FF;
    let b2 = a & 0x00FF_00FF_0000_0000;
    let b3 = a & 0x0000_0000_FF00_FF00;
    b1 | (b2 >> 24) | (b3 << 24)
}

fn tables() -> &'static MoveTables {
    TABLES.get_or_init(|| {
        let mut row_left = Box::new([0u16; 65536]);
        let mut row_right = Box::new([0u16; 65536]);
        let mut row_heur = Box::new([0.0f64; 65536]);

        for row in 0u32..65536 {
            let mut line = [
                (row & 0xF) as u8,
                ((row >> 4) & 0xF) as u8,
                ((row >> 8) & 0xF) as u8,
                ((row >> 12) & 0xF) as u8,
            ];

            // 计算该行的单调性、空格数、合并潜力与总和评分（CMA-ES 经典高胜率参数）
            let mut sum = 0.0f64;
            let mut empty = 0u32;
            let mut merges = 0u32;
            let mut prev = 0u8;
            let mut counter = 0u32;
            for &rank in &line {
                sum += (rank as f64).powf(3.5);
                if rank == 0 {
                    empty += 1;
                } else {
                    if prev == rank {
                        counter += 1;
                    } else if counter > 0 {
                        merges += 1 + counter;
                        counter = 0;
                    }
                    prev = rank;
                }
            }
            if counter > 0 {
                merges += 1 + counter;
            }

            let mut mono_left = 0.0f64;
            let mut mono_right = 0.0f64;
            for i in 1..4 {
                let r1 = line[i - 1] as f64;
                let r2 = line[i] as f64;
                let v1 = r1.powf(4.0);
                let v2 = r2.powf(4.0);
                if r1 > r2 {
                    mono_left += v1 - v2;
                } else {
                    mono_right += v2 - v1;
                }
            }

            row_heur[row as usize] = 200_000.0
                + empty as f64 * 270.0
                + merges as f64 * 700.0
                - mono_left.min(mono_right) * 47.0
                - sum * 11.0;

            // 模拟单行向左滑动与合并
            let mut i = 0usize;
            while i < 3 {
                let mut j = i + 1;
                while j < 4 && line[j] == 0 {
                    j += 1;
                }
                if j == 4 {
                    break;
                }
                if line[i] == 0 {
                    line[i] = line[j];
                    line[j] = 0;
                    continue;
                } else if line[i] == line[j] {
                    line[i] = (line[i] + 1).min(15);
                    line[j] = 0;
                }
                i += 1;
            }

            let moved = (line[0] as u16)
                | ((line[1] as u16) << 4)
                | ((line[2] as u16) << 8)
                | ((line[3] as u16) << 12);
            let rev_row = reverse_row(row as u16);
            let rev_moved = reverse_row(moved);
            row_left[row as usize] = moved;
            row_right[rev_row as usize] = rev_moved;
        }

        MoveTables {
            row_left,
            row_right,
            row_heur,
        }
    })
}

pub fn execute_move_u64(board: u64, dir: GridDir) -> u64 {
    let t = tables();
    match dir {
        GridDir::Left => {
            let r0 = t.row_left[(board & 0xFFFF) as usize] as u64;
            let r1 = t.row_left[((board >> 16) & 0xFFFF) as usize] as u64;
            let r2 = t.row_left[((board >> 32) & 0xFFFF) as usize] as u64;
            let r3 = t.row_left[((board >> 48) & 0xFFFF) as usize] as u64;
            r0 | (r1 << 16) | (r2 << 32) | (r3 << 48)
        }
        GridDir::Right => {
            let r0 = t.row_right[(board & 0xFFFF) as usize] as u64;
            let r1 = t.row_right[((board >> 16) & 0xFFFF) as usize] as u64;
            let r2 = t.row_right[((board >> 32) & 0xFFFF) as usize] as u64;
            let r3 = t.row_right[((board >> 48) & 0xFFFF) as usize] as u64;
            r0 | (r1 << 16) | (r2 << 32) | (r3 << 48)
        }
        GridDir::Up => {
            let tr = transpose(board);
            let m = execute_move_u64(tr, GridDir::Left);
            transpose(m)
        }
        GridDir::Down => {
            let tr = transpose(board);
            let m = execute_move_u64(tr, GridDir::Right);
            transpose(m)
        }
    }
}

fn count_empty(board: u64) -> u32 {
    let mut x = board;
    x |= (x >> 2) & 0x3333_3333_3333_3333;
    x |= x >> 1;
    x = !x & 0x1111_1111_1111_1111;
    x.count_ones()
}

/// 综合评估棋盘：行列 CMA-ES 单调合并分 + 右下角蛇形梯度锚定分（确保最大块死锁在底角）。
fn eval_board(board: u64) -> f64 {
    const SNAKE_WEIGHTS: [f64; 16] = [
        0.05, 0.1, 0.2, 0.4,
        3.2, 1.6, 0.8, 0.5,
        6.4, 12.8, 25.6, 51.2,
        409.6, 819.2, 1638.4, 3276.8,
    ];
    let t = tables();
    let tr = transpose(board);
    let row_col_score = t.row_heur[(board & 0xFFFF) as usize]
        + t.row_heur[((board >> 16) & 0xFFFF) as usize]
        + t.row_heur[((board >> 32) & 0xFFFF) as usize]
        + t.row_heur[((board >> 48) & 0xFFFF) as usize]
        + t.row_heur[(tr & 0xFFFF) as usize]
        + t.row_heur[((tr >> 16) & 0xFFFF) as usize]
        + t.row_heur[((tr >> 32) & 0xFFFF) as usize]
        + t.row_heur[((tr >> 48) & 0xFFFF) as usize];

    let mut snake = 0.0f64;
    for (i, &w) in SNAKE_WEIGHTS.iter().enumerate() {
        let rank = ((board >> (i * 4)) & 0xF) as u32;
        if rank > 0 {
            snake += ((1u32 << rank) as f64) * w * 0.18;
        }
    }
    row_col_score + snake
}

fn score_move_node(board: u64, depth: u32, cprob: f64) -> f64 {
    if depth == 0 || cprob < 0.0004 {
        return eval_board(board);
    }
    let mut best = 0.0f64;
    for dir in GridDir::ALL {
        let next = execute_move_u64(board, dir);
        if next != board {
            let s = score_chance_node(next, depth - 1, cprob);
            if s > best {
                best = s;
            }
        }
    }
    best
}

fn score_chance_node(board: u64, depth: u32, cprob: f64) -> f64 {
    let empty = count_empty(board);
    if empty == 0 || depth == 0 || cprob < 0.0004 {
        return eval_board(board);
    }
    let prob_per_cell = cprob / (empty as f64);
    let mut total = 0.0f64;
    let mut tmp = board;
    let mut tile_2 = 1u64;
    while tile_2 != 0 {
        if (tmp & 0xF) == 0 {
            total += score_move_node(board | tile_2, depth, prob_per_cell * 0.9) * 0.9;
            total += score_move_node(board | (tile_2 << 1), depth, prob_per_cell * 0.1) * 0.1;
        }
        tmp >>= 4;
        tile_2 <<= 4;
    }
    total / (empty as f64)
}

pub fn grid_to_bitboard(grid: &[u32; 16]) -> u64 {
    let mut b = 0u64;
    for (i, &val) in grid.iter().enumerate() {
        let rank = if val >= 2 {
            val.trailing_zeros().min(15) as u64
        } else {
            0
        };
        b |= rank << (i * 4);
    }
    b
}

/// 对当前 4×4 棋盘按 Expectimax 期望得分从高到低返回所有合法移动方向。
pub fn ranked_2048_moves(grid: &[u32; 16]) -> Vec<GridDir> {
    let board = grid_to_bitboard(grid);
    let empty = count_empty(board);
    let depth = if empty >= 7 {
        2
    } else if empty >= 4 {
        3
    } else {
        4
    };

    let mut scored: Vec<(GridDir, f64)> = Vec::with_capacity(4);
    for dir in GridDir::ALL {
        let next = execute_move_u64(board, dir);
        if next != board {
            let s = score_chance_node(next, depth, 1.0);
            scored.push((dir, s));
        }
    }
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    scored.into_iter().map(|(d, _)| d).collect()
}

fn parse_power_of_two_tile(text: &str) -> Option<u32> {
    let t = text.trim();
    if t.is_empty() || t.len() > 5 || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val: u32 = t.parse().ok()?;
    if (2..=65536).contains(&val) && val.is_power_of_two() {
        Some(val)
    } else {
        None
    }
}

/// 纯函数：判断当前 `repeat_keys` 任务是否应启用实时 AX 4×4 网格智能求解器。
pub fn should_use_2048_grid_solver(
    keys: &[String],
    stop_texts: &[String],
    init_elems: &[UiElement],
) -> bool {
    let has_arrow = keys.iter().any(|k| {
        matches!(
            k.trim().to_ascii_lowercase().as_str(),
            "up" | "down" | "left" | "right" | "arrowup" | "arrowdown" | "arrowleft" | "arrowright"
        )
    });
    if !has_arrow {
        return false;
    }

    let stop_mentions_2048 = stop_texts.iter().any(|s| {
        let low = s.trim().to_lowercase();
        low == "2048" || low == "4096" || low.contains("2048")
    });
    let page_mentions_2048 = init_elems.iter().any(|e| {
        !ax::is_top_browser_tab(e)
            && (e.title.contains("2048") || e.value.contains("2048") || e.description.contains("2048"))
    });
    if !stop_mentions_2048 && !page_mentions_2048 {
        return false;
    }

    let power_tiles = init_elems
        .iter()
        .filter(|e| !ax::is_top_browser_tab(e))
        .filter_map(|e| {
            let raw = if !e.title.is_empty() {
                e.title.as_str()
            } else if !e.value.is_empty() {
                e.value.as_str()
            } else {
                e.description.as_str()
            };
            parse_power_of_two_tile(raw)
        })
        .count();

    power_tiles >= 2
}

/// 基于物理正方形网格不变量的 4×4 棋盘自校准追踪器。
#[derive(Debug, Default, Clone)]
pub struct Grid4x4Tracker {
    seen_x: Vec<f64>,
    seen_y: Vec<f64>,
    pitch: Option<f64>,
}

impl Grid4x4Tracker {
    fn merge_cluster(clusters: &mut Vec<f64>, val: f64, tol: f64) {
        if let Some(existing) = clusters.iter_mut().find(|c| (**c - val).abs() <= tol) {
            *existing = *existing * 0.8 + val * 0.2;
        } else {
            clusters.push(val);
            clusters.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        }
    }

    fn infer_four_centers(clusters: &[f64], pitch: f64, align_end: bool) -> [f64; 4] {
        match clusters.len() {
            0 => [100.0, 100.0 + pitch, 100.0 + 2.0 * pitch, 100.0 + 3.0 * pitch],
            4 => [clusters[0], clusters[1], clusters[2], clusters[3]],
            _ => {
                let first = clusters[0];
                let last = *clusters.last().unwrap();
                let span_steps = ((last - first) / pitch).round().clamp(0.0, 3.0) as usize;
                // 若跨度已经达到 3 个步距（即首尾正是第 0 格和第 3 格），直接由 first 起算！
                if span_steps == 3 {
                    return [first, first + pitch, first + 2.0 * pitch, first + 3.0 * pitch];
                }
                if align_end {
                    [last - 3.0 * pitch, last - 2.0 * pitch, last - pitch, last]
                } else {
                    [first, first + pitch, first + 2.0 * pitch, first + 3.0 * pitch]
                }
            }
        }
    }

    /// 从当前帧 AX 元素提取 `(4x4 棋盘数组, 最大方块值)`。
    pub fn extract(&mut self, elems: &[UiElement], last_dir: Option<GridDir>) -> Option<([u32; 16], u32)> {
        let mut raw_tiles: Vec<(u32, f64, f64, f64)> = Vec::new();
        for el in elems {
            if ax::is_top_browser_tab(el) || el.norm_bounds[3] <= 95.0 {
                continue;
            }
            let raw = if !el.title.is_empty() {
                el.title.as_str()
            } else if !el.value.is_empty() {
                el.value.as_str()
            } else {
                el.description.as_str()
            };
            if let Some(val) = parse_power_of_two_tile(raw) {
                let (cx, cy) = el.bounds.center();
                raw_tiles.push((val, cx, cy, el.bounds.height));
            }
        }

        if raw_tiles.len() < 2 {
            return None;
        }

        // 按中位数高度过滤非棋盘数字
        if raw_tiles.len() >= 3 {
            let mut hs: Vec<f64> = raw_tiles.iter().map(|t| t.3).collect();
            hs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let med_h = hs[hs.len() / 2].max(8.0);
            raw_tiles.retain(|t| t.3 >= med_h * 0.5 && t.3 <= med_h * 1.8);
        }
        if raw_tiles.len() < 2 {
            return None;
        }

        let tol = self.pitch.map(|p| (p * 0.34).max(20.0)).unwrap_or(26.0);
        for &(_, cx, cy, _) in &raw_tiles {
            Self::merge_cluster(&mut self.seen_x, cx, tol);
            Self::merge_cluster(&mut self.seen_y, cy, tol);
        }

        // 若窗口被用户拖动导致聚类超过 4 列/行，立即用当前帧重新校准
        if self.seen_x.len() > 4 || self.seen_y.len() > 4 {
            self.seen_x.clear();
            self.seen_y.clear();
            for &(_, cx, cy, _) in &raw_tiles {
                Self::merge_cluster(&mut self.seen_x, cx, 26.0);
                Self::merge_cluster(&mut self.seen_y, cy, 26.0);
            }
        }

        // 更新正方形物理格子间距 pitch
        if self.seen_x.len() == 4 {
            self.pitch = Some(((self.seen_x[3] - self.seen_x[0]) / 3.0).max(40.0));
        } else if self.seen_y.len() == 4 {
            self.pitch = Some(((self.seen_y[3] - self.seen_y[0]) / 3.0).max(40.0));
        } else {
            let mut min_gap = f64::MAX;
            for w in self.seen_x.windows(2) {
                let d = w[1] - w[0];
                if d >= 36.0 && d < min_gap {
                    min_gap = d;
                }
            }
            for w in self.seen_y.windows(2) {
                let d = w[1] - w[0];
                if d >= 36.0 && d < min_gap {
                    min_gap = d;
                }
            }
            if min_gap < f64::MAX {
                self.pitch = Some(match self.pitch {
                    Some(prev) => prev.min(min_gap),
                    None => min_gap,
                });
            }
        }

        let pitch = self.pitch.unwrap_or(110.0);
        let align_right = !matches!(last_dir, Some(GridDir::Left));
        let align_bottom = !matches!(last_dir, Some(GridDir::Up));
        let cols = Self::infer_four_centers(&self.seen_x, pitch, align_right);
        let rows = Self::infer_four_centers(&self.seen_y, pitch, align_bottom);

        let mut grid = [0u32; 16];
        let mut max_tile = 0u32;
        for (val, cx, cy, _) in raw_tiles {
            let (best_c, dist_x) = cols
                .iter()
                .enumerate()
                .map(|(i, &c)| (i, (cx - c).abs()))
                .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap())
                .unwrap();
            let (best_r, dist_y) = rows
                .iter()
                .enumerate()
                .map(|(i, &r)| (i, (cy - r).abs()))
                .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap())
                .unwrap();
            if dist_x <= pitch * 0.75 && dist_y <= pitch * 0.75 {
                let slot = &mut grid[best_r * 4 + best_c];
                if val > *slot {
                    *slot = val;
                }
                if val > max_tile {
                    max_tile = val;
                }
            }
        }

        if max_tile == 0 {
            None
        } else {
            Some((grid, max_tile))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Rect;

    #[test]
    fn test_grid_4x4_tracker_calibrates_partial_rows_accurately() {
        let mk = |val: &str, x: f64, y: f64, w: f64| UiElement {
            ref_id: "@e1".to_string(),
            role: "AXStaticText".to_string(),
            title: String::new(),
            value: val.to_string(),
            description: String::new(),
            bounds: Rect::new(x, y, w, 39.0),
            norm_center: [500.0, 700.0],
            norm_bounds: [350.0, 400.0, 650.0, 850.0],
        };
        // 真实浏览器采样坐标：仅第 2、3 行有块，第 0、1 行全空
        let elems = vec![
            mk("2", 565.0, 665.0, 19.0),
            mk("2", 687.0, 665.0, 19.0),
            mk("4", 807.0, 665.0, 23.0),
            mk("8", 929.0, 665.0, 22.0),
            mk("4", 685.0, 787.0, 23.0),
            mk("8", 807.0, 787.0, 22.0),
            mk("16", 924.0, 787.0, 33.0),
        ];
        let mut tracker = Grid4x4Tracker::default();
        let (grid, max_tile) = tracker.extract(&elems, Some(GridDir::Down)).unwrap();
        assert_eq!(max_tile, 16);
        assert_eq!(
            grid,
            [
                0, 0, 0, 0,
                0, 0, 0, 0,
                2, 2, 4, 8,
                0, 4, 8, 16,
            ]
        );
    }

    #[test]
    fn test_expectimax_reaches_2048_in_full_simulated_game() {
        // 用确定性伪随机种子跑一局完整 2048（90% 刷 2，10% 刷 4），验证 Expectimax 轻松合出 2048！
        let mut rng_state: u64 = 0x2048_CAFE_BEEF_1234;
        let mut next_u64 = || -> u64 {
            rng_state ^= rng_state << 13;
            rng_state ^= rng_state >> 7;
            rng_state ^= rng_state << 17;
            rng_state
        };

        let mut board: u64 = 0;
        let spawn = |b: u64, next_rand: &mut dyn FnMut() -> u64| -> u64 {
            let mut empties = Vec::new();
            for i in 0..16 {
                if ((b >> (i * 4)) & 0xF) == 0 {
                    empties.push(i);
                }
            }
            if empties.is_empty() {
                return b;
            }
            let pos = empties[(next_rand() as usize) % empties.len()];
            let rank: u64 = if (next_rand() % 10) == 0 { 2 } else { 1 };
            b | (rank << (pos * 4))
        };

        board = spawn(board, &mut next_u64);
        board = spawn(board, &mut next_u64);

        let mut max_rank = 0u64;
        let mut moves = 0usize;
        while moves < 1500 {
            let mut grid = [0u32; 16];
            for (i, slot) in grid.iter_mut().enumerate() {
                let r = (board >> (i * 4)) & 0xF;
                if r > max_rank {
                    max_rank = r;
                }
                *slot = if r == 0 { 0 } else { 1u32 << r };
            }
            if max_rank >= 11 {
                // 2^11 == 2048!
                break;
            }
            // 测试期间使用快速 2 层搜索即可在 <150ms 跑完 1000 步并合出 2048
            let mut best_dir = None;
            let mut best_score = -1.0f64;
            for dir in GridDir::ALL {
                let nb = execute_move_u64(board, dir);
                if nb != board {
                    let s = score_chance_node(nb, 2, 1.0);
                    if s > best_score {
                        best_score = s;
                        best_dir = Some(dir);
                    }
                }
            }
            let Some(d) = best_dir else { break };
            board = execute_move_u64(board, d);
            board = spawn(board, &mut next_u64);
            moves += 1;
        }

        assert!(
            max_rank >= 11,
            "Expectimax 引擎应在单局内稳稳合出 2048 (2^11)，实际最高 2^{max_rank} (moves={moves})"
        );
    }
}
