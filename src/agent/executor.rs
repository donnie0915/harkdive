//! 确定性动作批执行器：解析 `@eN` / `norm` / `point`、执行 `assert_window`、驱动 `InputController`。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::platform::ax;
use crate::platform::clipboard::{truncate_chars, ClipboardKind, ClipboardSnapshot, MAX_CLIPBOARD_TEXT_CHARS};
use crate::platform::human;
use crate::platform::input::InputController;
use crate::types::{
    norm_to_point, Action, ActionLog, HarkError, Observation, Target, UiElement,
};

const MAX_MEMORY_NOTES: usize = 16;
const MAX_MEMORY_IMAGES: usize = 16;
const MAX_MEMORY_FILES: usize = 20;

/// 跨步工作台记忆：在多应用搬运任务中保存已采集的剪贴板版本、文字笔记、图片与文件绝对路径。
#[derive(Debug, Default, Clone)]
pub struct SessionMemory {
    pub last_clipboard_change_count: Option<i64>,
    pub notes: Vec<(String, String)>,
    pub saved_images: Vec<String>,
    pub saved_files: Vec<String>,
}

impl SessionMemory {
    /// 仅记录初始剪贴板 `changeCount` 基线，绝不读取用户隐私旧内容。
    pub fn with_initial_clipboard(change_count: Option<i64>) -> Self {
        Self {
            last_clipboard_change_count: change_count,
            ..Self::default()
        }
    }

    pub fn record_note(&mut self, key: String, value: String) {
        let k = key.trim();
        if k.is_empty() {
            return;
        }
        let v = truncate_chars(value.trim(), MAX_CLIPBOARD_TEXT_CHARS);
        if let Some(pos) = self.notes.iter().position(|(existing, _)| existing == k) {
            self.notes[pos].1 = v;
        } else {
            if self.notes.len() >= MAX_MEMORY_NOTES {
                self.notes.remove(0);
            }
            self.notes.push((k.to_string(), v));
        }
    }

    pub fn record_image(&mut self, path: String) {
        let p = path.trim();
        if p.is_empty() || self.saved_images.iter().any(|x| x == p) {
            return;
        }
        if self.saved_images.len() >= MAX_MEMORY_IMAGES {
            self.saved_images.remove(0);
        }
        self.saved_images.push(p.to_string());
    }

    pub fn record_file(&mut self, path: String) {
        let p = path.trim();
        if p.is_empty() || self.saved_files.iter().any(|x| x == p) {
            return;
        }
        if self.saved_files.len() >= MAX_MEMORY_FILES {
            self.saved_files.remove(0);
        }
        self.saved_files.push(p.to_string());
    }

    /// 校验剪贴板 `changeCount` 是否更新；未更新时拒绝写入旧内容并返回警告。
    pub fn apply_clipboard(&mut self, snap: &ClipboardSnapshot) -> (bool, String) {
        if self.last_clipboard_change_count == Some(snap.change_count) {
            return (
                false,
                "[警告] 剪贴板未发生变化（changeCount 未更新），上一轮复制操作未生效！严禁直接 Cmd+V 粘贴旧内容，请重试右键复制或直接读取画面/AX文字并 remember".to_string(),
            );
        }
        self.last_clipboard_change_count = Some(snap.change_count);
        match snap.kind {
            ClipboardKind::Files => {
                for p in &snap.file_paths {
                    self.record_file(p.clone());
                }
                (
                    true,
                    format!(
                        "read_clipboard ok [files]: {}",
                        snap.file_paths.join(", ")
                    ),
                )
            }
            ClipboardKind::Image => {
                let path = snap.image_path.clone().unwrap_or_default();
                if !path.is_empty() {
                    self.record_image(path.clone());
                }
                let size_str = snap
                    .image_size
                    .map(|(w, h)| format!("{w}x{h}"))
                    .unwrap_or_else(|| "unknown".to_string());
                (true, format!("read_clipboard ok [image {size_str}]: {path}"))
            }
            ClipboardKind::Text => {
                let text = snap.text.clone().unwrap_or_default();
                let total_chars = text.chars().count();
                let preview = truncate_chars(&text, 160).replace('\n', " ");
                self.record_note("clipboard_text".to_string(), text);
                (
                    true,
                    format!("read_clipboard ok [text {total_chars} chars]: {preview}"),
                )
            }
            ClipboardKind::Empty => (true, "read_clipboard: 剪贴板为空".to_string()),
        }
    }

    /// 格式化为注入 Prompt 的工作台记忆区块；全空时返回 `None`。
    pub fn format_for_prompt(&self) -> Option<String> {
        if self.notes.is_empty() && self.saved_images.is_empty() && self.saved_files.is_empty() {
            return None;
        }
        let mut lines = vec!["工作台已采集记忆（跨步保留，切窗后可直接引用）:".to_string()];
        if !self.notes.is_empty() {
            lines.push("- 文字笔记:".to_string());
            for (k, v) in &self.notes {
                lines.push(format!("  [{k}]: {v}"));
            }
        }
        if !self.saved_images.is_empty() {
            lines.push("- 已落盘图片绝对路径:".to_string());
            for p in &self.saved_images {
                lines.push(format!("  {p}"));
            }
        }
        if !self.saved_files.is_empty() {
            lines.push("- 已获取文件绝对路径:".to_string());
            for p in &self.saved_files {
                lines.push(format!("  {p}"));
            }
        }
        Some(lines.join("\n"))
    }
}

#[derive(Debug, Clone)]
pub struct ExecOptions<'a> {
    pub app_filter: Option<&'a str>,
    pub assert_window: Option<&'a str>,
    pub human_mode: bool,
    pub dry_run: bool,
}

/// 一批动作执行完后的终态或继续信号。
#[derive(Debug, Clone)]
pub enum BatchOutcome {
    Continue,
    Done { answer: String },
    Failed { reason: String },
}

/// 解析目标为屏幕绝对坐标 `(x, y)` 与人类可读说明。
pub fn resolve_target(
    target: &Target,
    obs: &Observation,
    human_mode: bool,
) -> Result<((f64, f64), String), HarkError> {
    match target {
        Target::Ref { ref_id } => {
            let el: &UiElement = obs
                .elements
                .iter()
                .find(|e| e.ref_id.eq_ignore_ascii_case(ref_id))
                .ok_or_else(|| {
                    HarkError::InvalidInput(format!("在当前观测中未找到控件引用 {ref_id}"))
                })?;
            let pt = if human_mode {
                let mut rng = rand::thread_rng();
                human::sample_point_in_rect(&el.bounds, &mut rng)
            } else {
                el.bounds.center()
            };
            Ok((pt, format!("{ref_id}->({:.0},{:.0})", pt.0, pt.1)))
        }
        Target::Norm { norm } => {
            let pt = norm_to_point(*norm, &obs.region);
            Ok((
                pt,
                format!("norm({:.1},{:.1})->({:.0},{:.0})", norm[0], norm[1], pt.0, pt.1),
            ))
        }
        Target::Point { point } => Ok(((point[0], point[1]), format!("pt({:.0},{:.0})", point[0], point[1]))),
    }
}

/// 执行动作批（无跨步记忆兼容封装）。
pub fn execute_batch<F>(
    actions: &[Action],
    obs: &Observation,
    input: &dyn InputController,
    opts: &ExecOptions<'_>,
    window_checker: F,
    logs: &mut Vec<ActionLog>,
) -> Result<BatchOutcome, HarkError>
where
    F: Fn(Option<&str>, &str) -> Result<(), HarkError>,
{
    let mut mem = SessionMemory::default();
    execute_batch_with_memory(actions, obs, input, opts, window_checker, &mut mem, logs)
}

/// 纯函数：计算动作批中 `Action::Wait { ms }` 的实际等待毫秒数。
/// - 拟人模式（`human_mode = true`）：仅做 `30_000ms` 安全封顶；
/// - 极速模式（`human_mode = false`）：
///   - 贴图组合（本批 `idx` 之前出现过 `WriteClipboardImage`）：保持 `capped`（不削减 `650ms` 终端异步贴图缓冲）；
///   - 紧跟 `FindRecentFiles` 或整批仅含唯一 `Wait`（原地等 Loading 骨架屏）：封顶 `1200ms`；
///   - 普通交互末尾 `Wait`：压缩至 `<= 150ms`；批中间过渡 `Wait`：压缩至 `<= 250ms`。
pub fn effective_wait_ms(raw_ms: u64, idx: usize, actions: &[Action], human_mode: bool) -> u64 {
    let capped = raw_ms.min(30_000);
    if human_mode {
        return capped;
    }
    let has_prior_image_paste = actions[..idx]
        .iter()
        .any(|a| matches!(a, Action::WriteClipboardImage { .. }));
    if has_prior_image_paste {
        return capped;
    }
    let followed_by_recent_files = matches!(
        actions.get(idx + 1),
        Some(Action::FindRecentFiles { .. })
    );
    let is_solo_wait = actions.len() == 1;
    if followed_by_recent_files || is_solo_wait {
        return capped.min(1200);
    }
    if idx + 1 == actions.len() {
        capped.min(150)
    } else {
        capped.min(250)
    }
}

/// 单步长耗时动作（如 `repeat_keys` 连续合成 2048）的实时进度回调签名。
pub type ActionProgressFn<'a> = &'a (dyn Fn(&str) + Send + Sync);

/// 批量动作执行可变状态容器（记忆、日志与可选实时进度回调）。
pub struct BatchExecState<'a, 'p> {
    pub memory: &'a mut SessionMemory,
    pub logs: &'a mut Vec<ActionLog>,
    pub on_progress: Option<ActionProgressFn<'p>>,
}

/// `repeat_keys` 高频循环执行参数。
#[derive(Debug, Clone)]
pub struct RepeatKeysParams<'a> {
    pub keys: &'a [String],
    pub fallback_keys: &'a [String],
    pub max_rounds: u32,
    pub gap_ms: u64,
    pub stop_texts: &'a [String],
    pub human_mode: bool,
}

/// 执行动作批并维护跨步工作台记忆 `SessionMemory`。
pub fn execute_batch_with_memory<F>(
    actions: &[Action],
    obs: &Observation,
    input: &dyn InputController,
    opts: &ExecOptions<'_>,
    window_checker: F,
    memory: &mut SessionMemory,
    logs: &mut Vec<ActionLog>,
) -> Result<BatchOutcome, HarkError>
where
    F: Fn(Option<&str>, &str) -> Result<(), HarkError>,
{
    execute_batch_with_progress(
        actions,
        obs,
        input,
        opts,
        window_checker,
        BatchExecState {
            memory,
            logs,
            on_progress: None,
        },
    )
}

/// 执行动作批并支持实时子步骤进度汇报（供悬浮胶囊刷新步数与最大方块状态）。
pub fn execute_batch_with_progress<F>(
    actions: &[Action],
    obs: &Observation,
    input: &dyn InputController,
    opts: &ExecOptions<'_>,
    window_checker: F,
    state: BatchExecState<'_, '_>,
) -> Result<BatchOutcome, HarkError>
where
    F: Fn(Option<&str>, &str) -> Result<(), HarkError>,
{
    let BatchExecState {
        memory,
        logs,
        on_progress,
    } = state;
    // 防止连续多图贴入或紧跟 type_text 覆写剪贴板导致终端尚未异步读完上一张图片
    const IMAGE_PASTE_SETTLE: Duration = Duration::from_millis(650);
    let mut clipboard_has_pending_image = false;
    let mut last_image_paste_at: Option<Instant> = None;
    let mut dirty_clipboard_from_typing = false;

    let flush_dirty_clipboard =
        |dirty: &mut bool, input: &dyn InputController, memory: &mut SessionMemory| {
            if *dirty {
                if let Some(cc) = input.clipboard_change_count() {
                    memory.last_clipboard_change_count = Some(cc);
                }
                *dirty = false;
            }
        };

    for (idx, action) in actions.iter().enumerate() {
        let start = Instant::now();
        match action {
            Action::OpenApp { name } => {
                if !opts.dry_run {
                    input.open_app(name)?;
                }
                logs.push(ActionLog {
                    action: action.clone(),
                    resolved: if opts.dry_run {
                        format!("[dry-run] open_app {name}")
                    } else {
                        format!("open_app {name}")
                    },
                    dry_run: opts.dry_run,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                });
            }
            Action::OpenUrl { url, app } => {
                let valid = crate::platform::input::validate_open_url(url)?;
                if !opts.dry_run {
                    input.open_url(&valid, app.as_deref())?;
                }
                logs.push(ActionLog {
                    action: action.clone(),
                    resolved: match (opts.dry_run, app.as_deref().filter(|s| !s.trim().is_empty())) {
                        (true, Some(a)) => format!("[dry-run] open_url {valid} (app={a})"),
                        (true, None) => format!("[dry-run] open_url {valid}"),
                        (false, Some(a)) => format!("open_url ok: {valid} (app={a})"),
                        (false, None) => format!("open_url ok: {valid}"),
                    },
                    dry_run: opts.dry_run,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                });
            }
            Action::FocusWindow {
                app,
                title_contains,
            } => {
                if opts.dry_run {
                    let resolved = match title_contains.as_deref().filter(|s| !s.trim().is_empty()) {
                        Some(t) => format!("[dry-run] focus_window {app} title_contains=\"{t}\""),
                        None => format!("[dry-run] focus_window {app}"),
                    };
                    logs.push(ActionLog {
                        action: action.clone(),
                        resolved,
                        dry_run: true,
                        elapsed_ms: start.elapsed().as_millis() as u64,
                    });
                } else {
                    let outcome = input.focus_window(app, title_contains.as_deref())?;
                    logs.push(ActionLog {
                        action: action.clone(),
                        resolved: outcome.message,
                        dry_run: false,
                        elapsed_ms: start.elapsed().as_millis() as u64,
                    });
                    if !outcome.matched {
                        let remaining = actions.len().saturating_sub(idx + 1);
                        if remaining > 0 {
                            logs.push(ActionLog {
                                action: action.clone(),
                                resolved: format!(
                                    "已跳过同轮剩余 {remaining} 个动作以防误发到无关窗口/标签页"
                                ),
                                dry_run: false,
                                elapsed_ms: 0,
                            });
                        }
                        break;
                    }
                }
            }
            Action::ReadClipboard => {
                let resolved = if opts.dry_run {
                    "[dry-run] read_clipboard".to_string()
                } else {
                    // 仅在紧邻 ReadClipboard 前按需同步一次脏剪贴板基线
                    flush_dirty_clipboard(&mut dirty_clipboard_from_typing, input, memory);
                    let snap = input.read_clipboard()?;
                    let (_changed, msg) = memory.apply_clipboard(&snap);
                    msg
                };
                logs.push(ActionLog {
                    action: action.clone(),
                    resolved,
                    dry_run: opts.dry_run,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                });
            }
            Action::WriteClipboardImage { path } => {
                let resolved = if path.contains("/.user_uploaded/") {
                    "[拦截] 禁止将内部观测截图路径 (.user_uploaded) 写入剪贴板；若需转发画面中的某张图片，请右键复制或截图并通过 read_clipboard 获取 clips/ 路径".to_string()
                } else if opts.dry_run {
                    format!("[dry-run] write_clipboard_image {path}")
                } else {
                    if let Some(sub) = opts.assert_window {
                        window_checker(opts.app_filter, sub)?;
                    }
                    if let Some(prev_paste) = last_image_paste_at {
                        let elapsed = prev_paste.elapsed();
                        if elapsed < IMAGE_PASTE_SETTLE {
                            std::thread::sleep(IMAGE_PASTE_SETTLE - elapsed);
                        }
                    }
                    let new_cc = input.write_clipboard_image(Path::new(path))?;
                    memory.last_clipboard_change_count = Some(new_cc);
                    dirty_clipboard_from_typing = false;
                    clipboard_has_pending_image = true;
                    last_image_paste_at = None;
                    format!("write_clipboard_image ok: {path}")
                };
                logs.push(ActionLog {
                    action: action.clone(),
                    resolved,
                    dry_run: opts.dry_run,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                });
            }
            Action::WriteClipboardFiles { paths } => {
                let resolved = if opts.dry_run {
                    format!("[dry-run] write_clipboard_files count={}", paths.len())
                } else {
                    if let Some(sub) = opts.assert_window {
                        window_checker(opts.app_filter, sub)?;
                    }
                    let bufs: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
                    let new_cc = input.write_clipboard_files(&bufs)?;
                    memory.last_clipboard_change_count = Some(new_cc);
                    dirty_clipboard_from_typing = false;
                    clipboard_has_pending_image = false;
                    format!("write_clipboard_files ok ({}): {}", paths.len(), paths.join(", "))
                };
                logs.push(ActionLog {
                    action: action.clone(),
                    resolved,
                    dry_run: opts.dry_run,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                });
            }
            Action::FindRecentFiles { minutes, query } => {
                let query_desc = query
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let resolved = if opts.dry_run {
                    match query_desc {
                        Some(q) => format!("[dry-run] find_recent_files minutes={minutes} query=\"{q}\""),
                        None => format!("[dry-run] find_recent_files minutes={minutes}"),
                    }
                } else {
                    let (files, denied_dirs) =
                        input.find_recent_files_with_denied(*minutes, query_desc);
                    let perm_hint = if denied_dirs.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "；[权限提示] 无权读取目录 [{}]，请改用右键文件「拷贝」/「在访达中显示」+ Cmd+C + read_clipboard 获取路径，或在系统设置→隐私与安全性→文件与文件夹/完全磁盘访问权限中授权 HarkDive",
                            denied_dirs.join(", ")
                        )
                    };
                    if files.is_empty() {
                        match query_desc {
                            Some(q) => format!(
                                "find_recent_files({minutes}m, query=\"{q}\"): 未发现匹配文件{perm_hint}"
                            ),
                            None => format!(
                                "find_recent_files({minutes}m): 未发现近期新增或修改文件{perm_hint}"
                            ),
                        }
                    } else {
                        let summary: Vec<String> = files
                            .iter()
                            .map(|f| {
                                memory.record_file(f.path.clone());
                                format!("{} ({}B, {}s前)", f.path, f.size_bytes, f.modified_secs_ago)
                            })
                            .collect();
                        match query_desc {
                            Some(q) => format!(
                                "find_recent_files ok (query=\"{q}\"): {}{perm_hint}",
                                summary.join(", ")
                            ),
                            None => format!("find_recent_files ok: {}{perm_hint}", summary.join(", ")),
                        }
                    }
                };
                logs.push(ActionLog {
                    action: action.clone(),
                    resolved,
                    dry_run: opts.dry_run,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                });
            }
            Action::Remember { key, value } => {
                let resolved = if opts.dry_run {
                    format!("[dry-run] remember {key} (len={})", value.chars().count())
                } else {
                    let char_len = value.chars().count();
                    memory.record_note(key.clone(), value.clone());
                    format!("remember ok [{key}] ({char_len} chars)")
                };
                logs.push(ActionLog {
                    action: action.clone(),
                    resolved,
                    dry_run: opts.dry_run,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                });
            }
            Action::AssertWindow { contains } => {
                if opts.dry_run {
                    logs.push(ActionLog {
                        action: action.clone(),
                        resolved: format!("[dry-run] assert_window contains \"{contains}\""),
                        dry_run: true,
                        elapsed_ms: start.elapsed().as_millis() as u64,
                    });
                } else {
                    window_checker(opts.app_filter, contains)?;
                    logs.push(ActionLog {
                        action: action.clone(),
                        resolved: format!("assert_window ok \"{contains}\""),
                        dry_run: false,
                        elapsed_ms: start.elapsed().as_millis() as u64,
                    });
                }
            }
            Action::Click {
                target,
                button,
                count,
            } => {
                if !opts.dry_run {
                    if let Some(sub) = opts.assert_window {
                        window_checker(opts.app_filter, sub)?;
                    }
                }
                let (pt, desc) = resolve_target(target, obs, opts.human_mode)?;
                if !opts.dry_run {
                    input.click(pt, *button, *count, opts.human_mode)?;
                }
                logs.push(ActionLog {
                    action: action.clone(),
                    resolved: if opts.dry_run {
                        format!("[dry-run] click {desc} ({button:?} x{count})")
                    } else {
                        format!("click {desc} ({button:?} x{count})")
                    },
                    dry_run: opts.dry_run,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                });
            }
            Action::Move { target } => {
                let (pt, desc) = resolve_target(target, obs, opts.human_mode)?;
                if !opts.dry_run {
                    input.move_mouse(pt, opts.human_mode)?;
                }
                logs.push(ActionLog {
                    action: action.clone(),
                    resolved: if opts.dry_run {
                        format!("[dry-run] move {desc}")
                    } else {
                        format!("move {desc}")
                    },
                    dry_run: opts.dry_run,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                });
            }
            Action::Drag { from, to } => {
                if !opts.dry_run {
                    if let Some(sub) = opts.assert_window {
                        window_checker(opts.app_filter, sub)?;
                    }
                }
                let (pt_from, d_from) = resolve_target(from, obs, opts.human_mode)?;
                let (pt_to, d_to) = resolve_target(to, obs, opts.human_mode)?;
                if !opts.dry_run {
                    input.drag(pt_from, pt_to, opts.human_mode)?;
                }
                logs.push(ActionLog {
                    action: action.clone(),
                    resolved: if opts.dry_run {
                        format!("[dry-run] drag {d_from} -> {d_to}")
                    } else {
                        format!("drag {d_from} -> {d_to}")
                    },
                    dry_run: opts.dry_run,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                });
            }
            Action::TypeText { text, submit } => {
                if !opts.dry_run {
                    if let Some(sub) = opts.assert_window {
                        window_checker(opts.app_filter, sub)?;
                    }
                    if let Some(prev_paste) = last_image_paste_at {
                        let elapsed = prev_paste.elapsed();
                        if elapsed < IMAGE_PASTE_SETTLE {
                            std::thread::sleep(IMAGE_PASTE_SETTLE - elapsed);
                        }
                        last_image_paste_at = None;
                    }
                    clipboard_has_pending_image = false;
                    input.type_text(text, *submit, opts.human_mode)?;
                    // 仅当确实可能动用剪贴板时标记脏位，批量末尾/遇 ReadClipboard 再统一同步 1 次
                    if !crate::platform::input::should_use_direct_unicode_typing(text, opts.human_mode)
                    {
                        dirty_clipboard_from_typing = true;
                    }
                }
                logs.push(ActionLog {
                    action: action.clone(),
                    resolved: if opts.dry_run {
                        format!("[dry-run] type_text len={} submit={submit}", text.chars().count())
                    } else {
                        format!("type_text len={} submit={submit}", text.chars().count())
                    },
                    dry_run: opts.dry_run,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                });
            }
            Action::PressKey { keys } => {
                if !opts.dry_run {
                    if let Some(sub) = opts.assert_window {
                        window_checker(opts.app_filter, sub)?;
                    }
                    input.press_key(keys, opts.human_mode)?;
                    if clipboard_has_pending_image && is_paste_key_combo(keys) {
                        clipboard_has_pending_image = false;
                        last_image_paste_at = Some(Instant::now());
                    }
                }
                logs.push(ActionLog {
                    action: action.clone(),
                    resolved: if opts.dry_run {
                        format!("[dry-run] press_key {}", keys.join("+"))
                    } else {
                        format!("press_key {}", keys.join("+"))
                    },
                    dry_run: opts.dry_run,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                });
            }
            Action::RepeatKeys {
                keys,
                fallback_keys,
                max_rounds,
                interval_ms,
                stop_texts,
            } => {
                if crate::platform::input::expand_key_tokens(keys).is_empty() {
                    return Err(HarkError::InvalidInput(
                        "repeat_keys 的 keys 不能为空".to_string(),
                    ));
                }
                let rounds = (*max_rounds).clamp(1, 300);
                let gap_ms = if opts.human_mode {
                    (*interval_ms).max(80).clamp(80, 2000)
                } else {
                    (*interval_ms).clamp(18, 2000)
                };
                let resolved = if opts.dry_run {
                    format!(
                        "[dry-run] repeat_keys keys=[{}] fallback=[{}] max_rounds={rounds} interval_ms={gap_ms}",
                        keys.join(","),
                        fallback_keys.join(",")
                    )
                } else {
                    if let Some(sub) = opts.assert_window {
                        window_checker(opts.app_filter, sub)?;
                    }
                    let mut fast_probe = ax::FastWindowProbe::with_board_focus(opts.app_filter, true);
                    let rk_params = RepeatKeysParams {
                        keys,
                        fallback_keys,
                        max_rounds: rounds,
                        gap_ms,
                        stop_texts,
                        human_mode: opts.human_mode,
                    };
                    run_repeat_keys_with_probe_and_progress(
                        input,
                        &rk_params,
                        || fast_probe.read_elements(),
                        on_progress,
                    )?
                };
                logs.push(ActionLog {
                    action: action.clone(),
                    resolved,
                    dry_run: opts.dry_run,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                });
            }
            Action::Scroll { target, dx, dy } => {
                if !opts.dry_run {
                    if let Some(sub) = opts.assert_window {
                        window_checker(opts.app_filter, sub)?;
                    }
                }
                let (pt, desc) = match target {
                    Some(t) => resolve_target(t, obs, opts.human_mode)?,
                    None => {
                        let c = obs.region.center();
                        (c, format!("center->({:.0},{:.0})", c.0, c.1))
                    }
                };
                if !opts.dry_run {
                    input.scroll(pt, *dx, *dy, opts.human_mode)?;
                }
                logs.push(ActionLog {
                    action: action.clone(),
                    resolved: if opts.dry_run {
                        format!("[dry-run] scroll {desc} ({dx},{dy})")
                    } else {
                        format!("scroll {desc} ({dx},{dy})")
                    },
                    dry_run: opts.dry_run,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                });
            }
            Action::Wait { ms } => {
                let actual_ms = effective_wait_ms(*ms, idx, actions, opts.human_mode);
                if !opts.dry_run && actual_ms > 0 {
                    std::thread::sleep(Duration::from_millis(actual_ms));
                }
                let base_msg = if actual_ms != *ms {
                    format!("wait {actual_ms}ms (fast-capped from {ms}ms)")
                } else {
                    format!("wait {actual_ms}ms")
                };
                logs.push(ActionLog {
                    action: action.clone(),
                    resolved: if opts.dry_run {
                        format!("[dry-run] {base_msg}")
                    } else {
                        base_msg
                    },
                    dry_run: opts.dry_run,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                });
            }
            Action::Done { answer } => {
                if !opts.dry_run {
                    flush_dirty_clipboard(&mut dirty_clipboard_from_typing, input, memory);
                }
                logs.push(ActionLog {
                    action: action.clone(),
                    resolved: "done".to_string(),
                    dry_run: opts.dry_run,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                });
                return Ok(BatchOutcome::Done {
                    answer: answer.clone(),
                });
            }
            Action::Fail { reason } => {
                if !opts.dry_run {
                    flush_dirty_clipboard(&mut dirty_clipboard_from_typing, input, memory);
                }
                logs.push(ActionLog {
                    action: action.clone(),
                    resolved: format!("fail: {reason}"),
                    dry_run: opts.dry_run,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                });
                return Ok(BatchOutcome::Failed {
                    reason: reason.clone(),
                });
            }
        }
    }
    if !opts.dry_run {
        flush_dirty_clipboard(&mut dirty_clipboard_from_typing, input, memory);
    }
    Ok(BatchOutcome::Continue)
}

/// 生产默认窗口断言函数。
pub fn default_window_checker(app_filter: Option<&str>, substr: &str) -> Result<(), HarkError> {
    ax::assert_window_title(app_filter, substr).map(|_| ())
}

fn extract_content_labels_and_fingerprint(elems: &[UiElement]) -> (Vec<String>, String) {
    let mut labels = Vec::new();
    let mut fp = String::new();
    for el in elems {
        if ax::is_top_browser_tab(el) {
            continue;
        }
        let raw = if !el.title.is_empty() {
            el.title.as_str()
        } else if !el.value.is_empty() {
            el.value.as_str()
        } else {
            el.description.as_str()
        };
        let clean = raw.trim();
        if clean.is_empty() {
            continue;
        }
        labels.push(clean.to_lowercase());
        let [cx, cy] = el.norm_center;
        fp.push_str(clean);
        fp.push('@');
        fp.push_str(&(cx.round() as i32).to_string());
        fp.push(',');
        fp.push_str(&(cy.round() as i32).to_string());
        fp.push('|');
    }
    (labels, fp)
}

fn check_new_stop_text_hit(
    curr_labels: &[String],
    initial_labels: &std::collections::HashSet<String>,
    stop_lows: &[String],
) -> Option<String> {
    if stop_lows.is_empty() {
        return None;
    }
    for lbl in curr_labels {
        if initial_labels.contains(lbl) {
            continue;
        }
        for sw in stop_lows {
            let is_numeric_target = sw.chars().all(|c| c.is_ascii_digit());
            if is_numeric_target {
                if lbl == sw {
                    return Some(sw.clone());
                }
            } else if lbl.contains(sw.as_str()) {
                return Some(sw.clone());
            }
        }
    }
    None
}

fn classify_arrow_dir(token: &str) -> Option<u8> {
    match token.trim().to_ascii_lowercase().as_str() {
        "up" | "arrowup" | "arrow_up" | "arrow-up" => Some(0b0001),
        "down" | "arrowdown" | "arrow_down" | "arrow-down" => Some(0b0010),
        "left" | "arrowleft" | "arrow_left" | "arrow-left" => Some(0b0100),
        "right" | "arrowright" | "arrow_right" | "arrow-right" => Some(0b1000),
        _ => None,
    }
}

/// 纯函数：判断 `keys + fallback_keys` 是否使用了方向键但刻意保留了未授权的危险方向（如 2048 保留 `ArrowUp`）。
pub fn has_withheld_arrow_direction(keys: &[String], fallback_keys: &[String]) -> bool {
    let mut mask = 0u8;
    for tok in crate::platform::input::expand_key_tokens(keys)
        .into_iter()
        .chain(crate::platform::input::expand_key_tokens(fallback_keys))
    {
        if let Some(bit) = classify_arrow_dir(&tok) {
            mask |= bit;
        }
    }
    mask != 0 && mask != 0b1111
}

/// 本地零模型自适应高频循环执行器：
/// 连续敲击 `keys` 序列，结合窗口 AX 状态探针自动识别僵局触发 `fallback_keys` 破局，
/// 并在安全方向全部锁死时自动中断交回思考 Agent 救场（`stall_yield_for_planner`），或命中新增 `stop_texts` 立停。
pub fn run_repeat_keys_with_probe<F>(
    input: &dyn InputController,
    params: &RepeatKeysParams<'_>,
    probe_elements: F,
) -> Result<String, HarkError>
where
    F: FnMut() -> Vec<UiElement>,
{
    run_repeat_keys_with_probe_and_progress(input, params, probe_elements, None)
}

pub fn run_repeat_keys_with_probe_and_progress<F>(
    input: &dyn InputController,
    params: &RepeatKeysParams<'_>,
    mut probe_elements: F,
    on_progress: Option<ActionProgressFn<'_>>,
) -> Result<String, HarkError>
where
    F: FnMut() -> Vec<UiElement>,
{
    let keys = params.keys;
    let fallback_keys = params.fallback_keys;
    let max_rounds = params.max_rounds;
    let gap_ms = params.gap_ms;
    let stop_texts = params.stop_texts;
    let human_mode = params.human_mode;

    let stop_lows: Vec<String> = stop_texts
        .iter()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let yield_to_planner_on_stall = has_withheld_arrow_direction(keys, fallback_keys);

    let init_elems = probe_elements();
    if crate::agent::grid_2048::should_use_2048_grid_solver(keys, stop_texts, &init_elems) {
        return run_smart_2048_grid_loop(
            input,
            params,
            &stop_lows,
            init_elems,
            probe_elements,
            on_progress,
        );
    }

    let (init_labels_vec, mut prev_fp) = extract_content_labels_and_fingerprint(&init_elems);
    let has_ax = !prev_fp.is_empty();
    let mut initial_labels: std::collections::HashSet<String> =
        init_labels_vec.into_iter().collect();

    let mut executed_rounds = 0u32;
    let mut total_keys = 0u32;
    let mut stalled_rounds = 0u32;
    let mut stop_reason = "max_rounds_reached".to_string();
    let sample_stride = if gap_ms > 0 { 2u32 } else { 1u32 };

    'outer: for round_idx in 0..max_rounds {
        for k in keys {
            input.press_key(std::slice::from_ref(k), human_mode)?;
            total_keys += 1;
            if gap_ms > 0 {
                std::thread::sleep(Duration::from_millis(gap_ms));
            }
        }
        executed_rounds += 1;

        if !has_ax && stop_lows.is_empty() {
            continue;
        }
        let is_last_round = round_idx + 1 == max_rounds;
        if sample_stride > 1
            && stalled_rounds == 0
            && !is_last_round
            && !executed_rounds.is_multiple_of(sample_stride)
        {
            continue;
        }

        let curr_elems = probe_elements();
        let (curr_labels, curr_fp) = extract_content_labels_and_fingerprint(&curr_elems);
        if let Some(hit) = check_new_stop_text_hit(&curr_labels, &initial_labels, &stop_lows) {
            stop_reason = format!("stop_text:{hit}");
            break 'outer;
        }
        let curr_set: std::collections::HashSet<&String> = curr_labels.iter().collect();
        initial_labels.retain(|l| curr_set.contains(l));

        if has_ax && !curr_fp.is_empty() {
            if curr_fp != prev_fp {
                stalled_rounds = 0;
                prev_fp = curr_fp;
                continue;
            }

            let mut broke_stall = false;
            for fb in fallback_keys {
                input.press_key(std::slice::from_ref(fb), human_mode)?;
                total_keys += 1;
                if gap_ms > 0 {
                    std::thread::sleep(Duration::from_millis(gap_ms));
                }
                let fb_elems = probe_elements();
                let (fb_labels, fb_fp) = extract_content_labels_and_fingerprint(&fb_elems);
                if let Some(hit) = check_new_stop_text_hit(&fb_labels, &initial_labels, &stop_lows)
                {
                    stop_reason = format!("stop_text:{hit}");
                    break 'outer;
                }
                if !fb_fp.is_empty() && fb_fp != curr_fp {
                    if let Some(primary_first) = keys.first() {
                        input.press_key(std::slice::from_ref(primary_first), human_mode)?;
                        total_keys += 1;
                        if gap_ms > 0 {
                            std::thread::sleep(Duration::from_millis(gap_ms));
                        }
                    }
                    let after_elems = probe_elements();
                    let (after_labels, after_fp) =
                        extract_content_labels_and_fingerprint(&after_elems);
                    if let Some(hit) =
                        check_new_stop_text_hit(&after_labels, &initial_labels, &stop_lows)
                    {
                        stop_reason = format!("stop_text:{hit}");
                        break 'outer;
                    }
                    prev_fp = if after_fp.is_empty() { fb_fp } else { after_fp };
                    stalled_rounds = 0;
                    broke_stall = true;
                    break;
                }
            }

            if !broke_stall {
                if yield_to_planner_on_stall {
                    stop_reason = "stall_yield_for_planner".to_string();
                    break 'outer;
                }
                stalled_rounds += 1;
                if !fallback_keys.is_empty() || stalled_rounds >= 2 {
                    stop_reason = "no_more_moves".to_string();
                    break 'outer;
                }
            }
        }
    }

    Ok(format!(
        "repeat_keys rounds={executed_rounds} total_keys={total_keys} reason={stop_reason}"
    ))
}

fn run_smart_2048_grid_loop<F>(
    input: &dyn InputController,
    params: &RepeatKeysParams<'_>,
    stop_lows: &[String],
    init_elems: Vec<UiElement>,
    mut probe_elements: F,
    on_progress: Option<ActionProgressFn<'_>>,
) -> Result<String, HarkError>
where
    F: FnMut() -> Vec<UiElement>,
{
    use crate::agent::grid_2048::{ranked_2048_moves, Grid4x4Tracker, GridDir};

    let max_rounds = params.max_rounds;
    let gap_ms = params.gap_ms;
    let human_mode = params.human_mode;

    let step_budget = ((max_rounds as usize) * 35).clamp(800, 2600);
    // 网页 2048 CSS 滑动过渡约需 ~38-50ms 落入靶心圈；将极速首拍设为 38ms + 8ms 细粒度早醒，彻底省去前 35ms 的半路空轮询
    let first_poll_ms = if gap_ms == 0 {
        0
    } else if human_mode {
        95
    } else {
        38
    };
    let poll_interval_ms = 8u64;
    let max_polls = if first_poll_ms == 0 {
        1usize
    } else if human_mode {
        3
    } else {
        8
    };
    let target_tile: Option<u32> = if stop_lows.iter().any(|s| s == "4096") {
        Some(4096)
    } else if stop_lows.iter().any(|s| s == "2048") {
        Some(2048)
    } else {
        None
    };

    let (init_labels_vec, _) = extract_content_labels_and_fingerprint(&init_elems);
    let mut initial_labels: std::collections::HashSet<String> =
        init_labels_vec.into_iter().collect();

    let mut tracker = Grid4x4Tracker::default();
    let mut curr_elems = init_elems;
    let mut last_dir: Option<GridDir> = None;
    let mut total_keys = 0u32;
    let mut best_tile = 0u32;
    let mut last_reported_tile = 0u32;
    let mut stop_reason = "max_rounds_reached".to_string();
    let mut blind_retries = 0u32;

    for step_idx in 0..step_budget {
        let (curr_labels, _) = extract_content_labels_and_fingerprint(&curr_elems);
        if step_idx > 0 {
            if let Some(hit) = check_new_stop_text_hit(&curr_labels, &initial_labels, stop_lows) {
                if let Ok(v) = hit.parse::<u32>() {
                    best_tile = best_tile.max(v);
                }
                stop_reason = format!("stop_text:{hit}");
                break;
            }
            let curr_set: std::collections::HashSet<&String> = curr_labels.iter().collect();
            initial_labels.retain(|l| curr_set.contains(l));
        }

        let Some((grid, max_tile)) = tracker.extract(&curr_elems, last_dir) else {
            blind_retries += 1;
            if blind_retries > 2 {
                stop_reason = "game_over".to_string();
                break;
            }
            if first_poll_ms > 0 {
                std::thread::sleep(Duration::from_millis(35));
            }
            curr_elems = probe_elements();
            continue;
        };
        blind_retries = 0;
        if max_tile > best_tile {
            best_tile = max_tile;
        }
        if let Some(goal) = target_tile {
            if best_tile >= goal {
                stop_reason = format!("stop_text:{goal}");
                break;
            }
        }

        if let Some(cb) = on_progress {
            let milestone = best_tile >= 128 && best_tile > last_reported_tile;
            if milestone || (total_keys > 0 && total_keys.is_multiple_of(20)) {
                last_reported_tile = best_tile;
                cb(&format!(
                    "2048 连招中 · {total_keys} 步 · 最大块 {best_tile}"
                ));
            }
        }

        let ranked = ranked_2048_moves(&grid);
        if ranked.is_empty() {
            stop_reason = "game_over".to_string();
            break;
        }

        let prev_sum: u32 = grid.iter().sum();
        let mut moved = false;
        for cand_dir in ranked {
            let key_str = cand_dir.key_name().to_string();
            input.press_key(std::slice::from_ref(&key_str), human_mode)?;
            total_keys += 1;
            last_dir = Some(cand_dir);
            if first_poll_ms > 0 {
                std::thread::sleep(Duration::from_millis(first_poll_ms));
            }

            let mut settled: Option<([u32; 16], u32, Vec<UiElement>)> = None;
            let mut saw_tiles = false;

            for poll_idx in 0..max_polls {
                let next_elems = probe_elements();
                let (next_labels, _) = extract_content_labels_and_fingerprint(&next_elems);
                if let Some(hit) = check_new_stop_text_hit(&next_labels, &initial_labels, stop_lows)
                {
                    if let Ok(v) = hit.parse::<u32>() {
                        best_tile = best_tile.max(v);
                    }
                    stop_reason = format!("stop_text:{hit}");
                    return Ok(format!(
                        "repeat_keys(smart_grid) moves={total_keys} max_tile={best_tile} reason={stop_reason}"
                    ));
                }

                if let Some((next_grid, next_max, in_motion)) =
                    tracker.extract_with_motion(&next_elems, last_dir)
                {
                    saw_tiles = true;
                    if let Some(goal) = target_tile {
                        if next_max >= goal {
                            best_tile = best_tile.max(next_max);
                            stop_reason = format!("stop_text:{goal}");
                            return Ok(format!(
                                "repeat_keys(smart_grid) moves={total_keys} max_tile={best_tile} reason={stop_reason}"
                            ));
                        }
                    }

                    if !in_motion && next_grid != grid {
                        let next_sum: u32 = next_grid.iter().sum();
                        let sum_conserved = next_sum == prev_sum + 2 || next_sum == prev_sum + 4;
                        settled = Some((next_grid, next_max, next_elems));
                        if sum_conserved || first_poll_ms == 0 {
                            break;
                        }
                    }
                }

                if poll_idx + 1 < max_polls && first_poll_ms > 0 {
                    std::thread::sleep(Duration::from_millis(poll_interval_ms));
                }
            }

            if let Some((_, next_max, next_elems)) = settled {
                if next_max > best_tile {
                    best_tile = next_max;
                }
                curr_elems = next_elems;
                moved = true;
                break;
            } else if !saw_tiles {
                return Ok(format!(
                    "repeat_keys(smart_grid) moves={total_keys} max_tile={best_tile} reason=game_over"
                ));
            }
        }

        if !moved {
            stop_reason = "game_over".to_string();
            break;
        }
    }

    Ok(format!(
        "repeat_keys(smart_grid) moves={total_keys} max_tile={best_tile} reason={stop_reason}"
    ))
}

fn is_paste_key_combo(keys: &[String]) -> bool {
    let expanded = crate::platform::input::expand_key_tokens(keys);
    let has_v = expanded.iter().any(|k| k.eq_ignore_ascii_case("v"));
    let has_mod = expanded.iter().any(|k| {
        matches!(
            k.to_ascii_lowercase().as_str(),
            "ctrl" | "control" | "cmd" | "command" | "meta" | "super"
        )
    });
    has_v && has_mod
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_session_memory_clipboard_change_count_guard() {
        let mut mem = SessionMemory::with_initial_clipboard(Some(10));

        // changeCount 未变化：拒绝写入旧内容并返回警告
        let stale_snap = ClipboardSnapshot {
            change_count: 10,
            kind: ClipboardKind::Text,
            text: Some("旧密码或旧内容".to_string()),
            image_path: None,
            image_size: None,
            file_paths: Vec::new(),
        };
        let (changed, msg) = mem.apply_clipboard(&stale_snap);
        assert!(!changed);
        assert!(msg.contains("未发生变化"));
        assert!(mem.notes.is_empty());
        assert!(mem.format_for_prompt().is_none());

        // changeCount 更新为图片：落盘路径记入 saved_images
        let img_snap = ClipboardSnapshot {
            change_count: 11,
            kind: ClipboardKind::Image,
            text: None,
            image_path: Some("/tmp/clip-1.png".to_string()),
            image_size: Some((640, 480)),
            file_paths: Vec::new(),
        };
        let (changed, msg) = mem.apply_clipboard(&img_snap);
        assert!(changed);
        assert!(msg.contains("image 640x480"));
        assert_eq!(mem.saved_images, vec!["/tmp/clip-1.png"]);

        // 再次读取同一图片 changeCount：依然被拦截
        let (changed2, _) = mem.apply_clipboard(&img_snap);
        assert!(!changed2);

        // changeCount 更新为文件列表
        let files_snap = ClipboardSnapshot {
            change_count: 12,
            kind: ClipboardKind::Files,
            text: None,
            image_path: None,
            image_size: None,
            file_paths: vec!["/tmp/a.pdf".to_string(), "/tmp/b.log".to_string()],
        };
        let (changed3, msg3) = mem.apply_clipboard(&files_snap);
        assert!(changed3);
        assert!(msg3.contains("/tmp/a.pdf"));
        assert_eq!(mem.saved_files, vec!["/tmp/a.pdf", "/tmp/b.log"]);

        // changeCount 更新为文本 + record_note 覆写
        let text_snap = ClipboardSnapshot {
            change_count: 13,
            kind: ClipboardKind::Text,
            text: Some("第一行\n第二行".to_string()),
            image_path: None,
            image_size: None,
            file_paths: Vec::new(),
        };
        let (changed4, _) = mem.apply_clipboard(&text_snap);
        assert!(changed4);
        mem.record_note("issue".to_string(), "旧描述".to_string());
        mem.record_note("issue".to_string(), "新描述".to_string());
        assert_eq!(mem.notes.len(), 2);

        let prompt_block = mem.format_for_prompt().unwrap();
        assert!(prompt_block.contains("/tmp/clip-1.png"));
        assert!(prompt_block.contains("/tmp/a.pdf"));
        assert!(prompt_block.contains("第一行\n第二行"));
        assert!(prompt_block.contains("[issue]: 新描述"));
        assert!(!prompt_block.contains("旧描述"));
    }

    #[test]
    fn test_type_text_syncs_clipboard_baseline_prevents_stale_read() {
        use std::sync::atomic::{AtomicI64, Ordering};
        use crate::agent::loop_runner::empty_observation;
        use crate::types::MouseButton;

        struct MockClipInput {
            change_count: AtomicI64,
        }
        impl InputController for MockClipInput {
            fn open_app(&self, _name: &str) -> Result<(), HarkError> { Ok(()) }
            fn move_mouse(&self, _to: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn click(&self, _at: (f64, f64), _b: MouseButton, _c: u32, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn drag(&self, _f: (f64, f64), _t: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn type_text(&self, _text: &str, _submit: bool, _h: bool) -> Result<(), HarkError> {
                // 模拟 pbcopy 写入 + ClipboardGuard 恢复旧内容导致 changeCount +2
                self.change_count.fetch_add(2, Ordering::SeqCst);
                Ok(())
            }
            fn press_key(&self, _keys: &[String], _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn scroll(&self, _at: (f64, f64), _dx: i32, _dy: i32, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn clipboard_change_count(&self) -> Option<i64> {
                Some(self.change_count.load(Ordering::SeqCst))
            }
            fn read_clipboard(&self) -> Result<ClipboardSnapshot, HarkError> {
                Ok(ClipboardSnapshot {
                    change_count: self.change_count.load(Ordering::SeqCst),
                    kind: ClipboardKind::Text,
                    text: Some("任务开始前的旧剪贴板内容".to_string()),
                    image_path: None,
                    image_size: None,
                    file_paths: Vec::new(),
                })
            }
        }

        let input = MockClipInput {
            change_count: AtomicI64::new(100),
        };
        let obs = empty_observation();
        let opts = ExecOptions {
            app_filter: None,
            assert_window: None,
            human_mode: false,
            dry_run: false,
        };
        let mut mem = SessionMemory::with_initial_clipboard(input.clipboard_change_count());
        let mut logs = Vec::new();
        let actions = vec![
            Action::TypeText {
                text: "张三".to_string(),
                submit: true,
            },
            // 假设紧跟着 Cmd+C 失败，changeCount 没再变化，紧接着 read_clipboard
            Action::ReadClipboard,
        ];
        execute_batch_with_memory(&actions, &obs, &input, &opts, |_, _| Ok(()), &mut mem, &mut logs)
            .unwrap();

        assert_eq!(mem.last_clipboard_change_count, Some(102));
        assert!(mem.notes.is_empty(), "type_text 后的未更新旧剪贴板绝不能写入 SessionMemory");
        assert!(logs[1].resolved.contains("未发生变化"));
    }

    #[test]
    fn test_focus_window_unmatched_aborts_remaining_batch_actions() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use crate::agent::loop_runner::empty_observation;
        use crate::platform::ax::FocusWindowOutcome;
        use crate::types::MouseButton;

        struct UnmatchedFocusInput {
            typed_count: AtomicUsize,
        }
        impl InputController for UnmatchedFocusInput {
            fn open_app(&self, _name: &str) -> Result<(), HarkError> { Ok(()) }
            fn move_mouse(&self, _to: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn click(&self, _at: (f64, f64), _b: MouseButton, _c: u32, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn drag(&self, _f: (f64, f64), _t: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn type_text(&self, _t: &str, _s: bool, _h: bool) -> Result<(), HarkError> {
                self.typed_count.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            fn press_key(&self, _k: &[String], _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn scroll(&self, _at: (f64, f64), _dx: i32, _dy: i32, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn focus_window(&self, app: &str, title: Option<&str>) -> Result<FocusWindowOutcome, HarkError> {
                Ok(FocusWindowOutcome {
                    matched: false,
                    message: format!("已激活 {app}，未匹配到标题包含 \"{}\" 的窗口", title.unwrap_or("")),
                })
            }
        }

        let input = UnmatchedFocusInput {
            typed_count: AtomicUsize::new(0),
        };
        let obs = empty_observation();
        let opts = ExecOptions {
            app_filter: None,
            assert_window: None,
            human_mode: false,
            dry_run: false,
        };
        let mut mem = SessionMemory::default();
        let mut logs = Vec::new();
        let actions = vec![
            Action::FocusWindow {
                app: "iTerm2".to_string(),
                title_contains: Some("红色root".to_string()),
            },
            Action::TypeText {
                text: "危险误发消息".to_string(),
                submit: true,
            },
            Action::PressKey {
                keys: vec!["return".to_string()],
            },
        ];
        let outcome =
            execute_batch_with_memory(&actions, &obs, &input, &opts, |_, _| Ok(()), &mut mem, &mut logs)
                .unwrap();
        assert!(matches!(outcome, BatchOutcome::Continue));
        assert_eq!(input.typed_count.load(Ordering::SeqCst), 0, "未命中窗口时严禁执行后续 type_text");
        assert!(logs.iter().any(|l| l.resolved.contains("已跳过同轮剩余 2 个动作")));
    }

    #[test]
    fn test_write_clipboard_image_syncs_change_count() {
        use crate::agent::loop_runner::empty_observation;
        use crate::types::MouseButton;

        struct MockImgClipInput;
        impl InputController for MockImgClipInput {
            fn open_app(&self, _name: &str) -> Result<(), HarkError> { Ok(()) }
            fn move_mouse(&self, _to: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn click(&self, _at: (f64, f64), _b: MouseButton, _c: u32, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn drag(&self, _f: (f64, f64), _t: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn type_text(&self, _t: &str, _s: bool, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn press_key(&self, _k: &[String], _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn scroll(&self, _at: (f64, f64), _dx: i32, _dy: i32, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn write_clipboard_image(&self, path: &Path) -> Result<i64, HarkError> {
                assert_eq!(path, Path::new("/tmp/test-shot.png"));
                Ok(777)
            }
        }

        let obs = empty_observation();
        let opts = ExecOptions {
            app_filter: None,
            assert_window: None,
            human_mode: false,
            dry_run: false,
        };
        let mut mem = SessionMemory::with_initial_clipboard(Some(100));
        let mut logs = Vec::new();
        execute_batch_with_memory(
            &[Action::WriteClipboardImage {
                path: "/tmp/test-shot.png".to_string(),
            }],
            &obs,
            &MockImgClipInput,
            &opts,
            |_, _| Ok(()),
            &mut mem,
            &mut logs,
        )
        .unwrap();
        assert_eq!(mem.last_clipboard_change_count, Some(777));
        assert!(logs[0].resolved.contains("write_clipboard_image ok: /tmp/test-shot.png"));
    }

    #[test]
    fn test_batch_ascii_type_text_skips_clipboard_sync_and_chinese_batches_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use crate::agent::loop_runner::empty_observation;
        use crate::types::MouseButton;

        struct CountingInput {
            cc_calls: AtomicUsize,
        }
        impl InputController for CountingInput {
            fn open_app(&self, _name: &str) -> Result<(), HarkError> { Ok(()) }
            fn move_mouse(&self, _to: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn click(&self, _at: (f64, f64), _b: MouseButton, _c: u32, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn drag(&self, _f: (f64, f64), _t: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn type_text(&self, _t: &str, _s: bool, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn press_key(&self, _k: &[String], _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn scroll(&self, _at: (f64, f64), _dx: i32, _dy: i32, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn clipboard_change_count(&self) -> Option<i64> {
                self.cc_calls.fetch_add(1, Ordering::SeqCst);
                Some(555)
            }
        }

        let obs = empty_observation();
        let opts = ExecOptions {
            app_filter: None,
            assert_window: None,
            human_mode: false,
            dry_run: false,
        };

        // 1. 连续 3 次 ASCII 短单行输入：0 次剪贴板 changeCount 探测
        let input_ascii = CountingInput { cc_calls: AtomicUsize::new(0) };
        let mut mem1 = SessionMemory::with_initial_clipboard(Some(100));
        let mut logs1 = Vec::new();
        let ascii_actions = vec![
            Action::TypeText { text: "10".to_string(), submit: false },
            Action::TypeText { text: "TEST-PARCEL-01".to_string(), submit: false },
            Action::TypeText { text: "2.5".to_string(), submit: false },
        ];
        execute_batch_with_memory(&ascii_actions, &obs, &input_ascii, &opts, |_, _| Ok(()), &mut mem1, &mut logs1).unwrap();
        assert_eq!(input_ascii.cc_calls.load(Ordering::SeqCst), 0);
        assert_eq!(mem1.last_clipboard_change_count, Some(100));

        // 2. 连续 3 次中文输入：整个 batch 末尾仅同步 1 次
        let input_zh = CountingInput { cc_calls: AtomicUsize::new(0) };
        let mut mem2 = SessionMemory::with_initial_clipboard(Some(100));
        let mut logs2 = Vec::new();
        let zh_actions = vec![
            Action::TypeText { text: "测试商品一".to_string(), submit: false },
            Action::TypeText { text: "测试商品二".to_string(), submit: false },
            Action::TypeText { text: "备注信息".to_string(), submit: false },
        ];
        execute_batch_with_memory(&zh_actions, &obs, &input_zh, &opts, |_, _| Ok(()), &mut mem2, &mut logs2).unwrap();
        assert_eq!(input_zh.cc_calls.load(Ordering::SeqCst), 1);
        assert_eq!(mem2.last_clipboard_change_count, Some(555));
    }

    #[test]
    fn test_write_clipboard_image_blocks_user_uploaded_path() {
        use crate::agent::loop_runner::empty_observation;
        struct FailIfCalledInput;
        impl InputController for FailIfCalledInput {
            fn open_app(&self, _name: &str) -> Result<(), HarkError> { Ok(()) }
            fn move_mouse(&self, _to: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn click(&self, _at: (f64, f64), _b: crate::types::MouseButton, _c: u32, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn drag(&self, _f: (f64, f64), _t: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn type_text(&self, _t: &str, _s: bool, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn press_key(&self, _k: &[String], _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn scroll(&self, _at: (f64, f64), _dx: i32, _dy: i32, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn write_clipboard_image(&self, _path: &Path) -> Result<i64, HarkError> {
                panic!("内部观测图路径 .user_uploaded 绝不能写入剪贴板");
            }
        }

        let obs = empty_observation();
        let opts = ExecOptions {
            app_filter: None,
            assert_window: None,
            human_mode: false,
            dry_run: false,
        };
        let mut mem = SessionMemory::default();
        let mut logs = Vec::new();
        let actions = vec![Action::WriteClipboardImage {
            path: "/Users/test/.gemini/antigravity/.user_uploaded/uploaded_media_123.jpg".to_string(),
        }];
        let res = execute_batch_with_memory(&actions, &obs, &FailIfCalledInput, &opts, |_, _| Ok(()), &mut mem, &mut logs);
        assert!(res.is_ok());
        assert_eq!(logs.len(), 1);
        assert!(logs[0].resolved.contains("[拦截]"));
        assert!(logs[0].resolved.contains(".user_uploaded"));
    }

    #[test]
    fn test_effective_wait_ms_fast_and_human() {
        let click = Action::Click {
            target: Target::Norm { norm: [500.0, 500.0] },
            button: crate::types::MouseButton::Left,
            count: 1,
        };
        let wait_800 = Action::Wait { ms: 800 };
        let wait_2000 = Action::Wait { ms: 2000 };

        // 1. 拟人模式：仅 30_000ms 封顶
        let batch_end = vec![click.clone(), wait_800.clone()];
        assert_eq!(effective_wait_ms(800, 1, &batch_end, true), 800);
        assert_eq!(effective_wait_ms(50_000, 1, &batch_end, true), 30_000);

        // 2. 贴图组合：idx 之前有 WriteClipboardImage，保留 650ms 不削减
        let paste_batch = vec![
            Action::WriteClipboardImage { path: "/tmp/a.png".to_string() },
            Action::PressKey { keys: vec!["ctrl".to_string(), "v".to_string()] },
            Action::Wait { ms: 650 },
        ];
        assert_eq!(effective_wait_ms(650, 2, &paste_batch, false), 650);

        // 3. 紧跟 FindRecentFiles 或单独 Wait：保留 <= 1200ms
        let dl_batch = vec![
            click.clone(),
            wait_2000.clone(),
            Action::FindRecentFiles { minutes: 10, query: None },
        ];
        assert_eq!(effective_wait_ms(2000, 1, &dl_batch, false), 1200);
        assert_eq!(effective_wait_ms(900, 1, &dl_batch, false), 900);

        let solo_wait = vec![wait_2000];
        assert_eq!(effective_wait_ms(2000, 0, &solo_wait, false), 1200);
        let solo_wait_short = vec![wait_800.clone()];
        assert_eq!(effective_wait_ms(800, 0, &solo_wait_short, false), 800);

        // 4. 普通中间过渡 <= 250ms，普通末尾 <= 150ms
        let mid_and_end = vec![click.clone(), wait_800.clone(), click, wait_800];
        assert_eq!(effective_wait_ms(800, 1, &mid_and_end, false), 250);
        assert_eq!(effective_wait_ms(800, 3, &mid_and_end, false), 150);
        assert_eq!(effective_wait_ms(80, 3, &mid_and_end, false), 80);
    }

    #[test]
    fn test_repeat_keys_fallback_breaker_and_smart_stop_text() {
        use std::sync::Mutex;
        use crate::types::Rect;

        struct RecordKeys(Mutex<Vec<String>>);
        impl InputController for RecordKeys {
            fn open_app(&self, _n: &str) -> Result<(), HarkError> { Ok(()) }
            fn move_mouse(&self, _t: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn click(&self, _a: (f64, f64), _b: crate::types::MouseButton, _c: u32, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn drag(&self, _f: (f64, f64), _t: (f64, f64), _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn type_text(&self, _t: &str, _s: bool, _h: bool) -> Result<(), HarkError> { Ok(()) }
            fn press_key(&self, keys: &[String], _h: bool) -> Result<(), HarkError> {
                self.0.lock().unwrap().push(keys.join("+"));
                Ok(())
            }
            fn scroll(&self, _a: (f64, f64), _dx: i32, _dy: i32, _h: bool) -> Result<(), HarkError> { Ok(()) }
        }

        let mk_el = |val: &str, x: f64| UiElement {
            ref_id: "@e1".to_string(),
            role: "AXStaticText".to_string(),
            title: String::new(),
            value: val.to_string(),
            description: String::new(),
            bounds: Rect::new(x, 300.0, 50.0, 40.0),
            norm_center: [x, 400.0],
            norm_bounds: [x - 20.0, 380.0, x + 20.0, 420.0],
        };

        let frames = [
            vec![mk_el("List Header", 500.0), mk_el("Item 3", 370.0)],
            vec![mk_el("List Header", 500.0), mk_el("Total: 999", 500.0), mk_el("Item 5", 450.0)],
            vec![mk_el("List Header", 500.0), mk_el("Total: 999", 500.0), mk_el("Item 5", 450.0)],
            vec![mk_el("List Header", 500.0), mk_el("Total: 999", 500.0), mk_el("Item 5", 370.0)],
            vec![mk_el("List Header", 500.0), mk_el("Total: 999", 500.0), mk_el("Item 7", 370.0)],
            vec![mk_el("List Header", 500.0), mk_el("Total: 1999", 500.0), mk_el("999", 610.0)],
        ];
        let mut cursor = 0usize;
        let rec = RecordKeys(Mutex::new(Vec::new()));
        let primary_keys = ["ArrowDown".to_string(), "ArrowRight".to_string()];
        let fb_keys = ["ArrowLeft".to_string(), "ArrowUp".to_string()];
        let stops = ["999".to_string(), "End of list".to_string()];
        let summary = run_repeat_keys_with_probe(
            &rec,
            &RepeatKeysParams {
                keys: &primary_keys,
                fallback_keys: &fb_keys,
                max_rounds: 20,
                gap_ms: 0,
                stop_texts: &stops,
                human_mode: false,
            },
            || {
                let idx = cursor.min(frames.len() - 1);
                cursor += 1;
                frames[idx].clone()
            },
        )
        .unwrap();

        assert!(summary.contains("reason=stop_text:999"), "summary={summary}");
        let pressed = rec.0.lock().unwrap().clone();
        assert_eq!(
            pressed,
            vec![
                "ArrowDown", "ArrowRight",
                "ArrowDown", "ArrowRight",
                "ArrowLeft", "ArrowDown",
                "ArrowDown", "ArrowRight",
            ]
        );

        let rec_stall = RecordKeys(Mutex::new(Vec::new()));
        let frozen_board = vec![mk_el("2048 Game", 500.0), mk_el("256", 610.0)];
        let stall_keys = ["ArrowDown".to_string(), "ArrowRight".to_string()];
        let stall_fb = ["ArrowLeft".to_string()];
        let stall_stops = ["Game Over".to_string()];
        let yield_summary = run_repeat_keys_with_probe(
            &rec_stall,
            &RepeatKeysParams {
                keys: &stall_keys,
                fallback_keys: &stall_fb,
                max_rounds: 30,
                gap_ms: 0,
                stop_texts: &stall_stops,
                human_mode: false,
            },
            || frozen_board.clone(),
        )
        .unwrap();
        assert!(yield_summary.contains("reason=stall_yield_for_planner"));
    }

    #[test]
    fn test_smart_2048_progress_callback_and_max_tile_log() {
        use crate::types::Rect;
        use std::sync::Mutex;

        struct NoopInput;
        impl InputController for NoopInput {
            fn open_app(&self, _: &str) -> Result<(), HarkError> {
                Ok(())
            }
            fn move_mouse(&self, _: (f64, f64), _: bool) -> Result<(), HarkError> {
                Ok(())
            }
            fn click(&self, _: (f64, f64), _: crate::types::MouseButton, _: u32, _: bool) -> Result<(), HarkError> {
                Ok(())
            }
            fn drag(&self, _: (f64, f64), _: (f64, f64), _: bool) -> Result<(), HarkError> {
                Ok(())
            }
            fn type_text(&self, _: &str, _: bool, _: bool) -> Result<(), HarkError> {
                Ok(())
            }
            fn press_key(&self, _: &[String], _: bool) -> Result<(), HarkError> {
                Ok(())
            }
            fn scroll(&self, _: (f64, f64), _: i32, _: i32, _: bool) -> Result<(), HarkError> {
                Ok(())
            }
        }

        let mk_tile = |val: &str, x: f64, y: f64| UiElement {
            ref_id: "@e1".to_string(),
            role: "AXStaticText".to_string(),
            title: String::new(),
            value: val.to_string(),
            description: String::new(),
            bounds: Rect::new(x, y, 28.0, 39.0),
            norm_center: [x, y],
            norm_bounds: [x - 14.0, y - 19.0, x + 14.0, y + 19.0],
        };

        let frames = [
            vec![mk_tile("1024", 807.0, 787.0), mk_tile("1024", 929.0, 787.0)],
            vec![mk_tile("2", 565.0, 543.0), mk_tile("2048", 929.0, 787.0)],
        ];
        let mut idx = 0usize;
        let progress_msgs: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let keys = ["ArrowRight".to_string()];
        let stops = ["2048".to_string(), "Game Over".to_string()];

        let summary = run_repeat_keys_with_probe_and_progress(
            &NoopInput,
            &RepeatKeysParams {
                keys: &keys,
                fallback_keys: &[],
                max_rounds: 20,
                gap_ms: 0,
                stop_texts: &stops,
                human_mode: false,
            },
            || {
                let cur = idx.min(frames.len() - 1);
                idx += 1;
                frames[cur].clone()
            },
            Some(&|msg: &str| {
                progress_msgs.lock().unwrap().push(msg.to_string());
            }),
        )
        .unwrap();

        assert!(
            summary.contains("max_tile=2048") && summary.contains("reason=stop_text:2048"),
            "提前命中 stop_text:2048 时应同步修正 max_tile=2048: {summary}"
        );
        let msgs = progress_msgs.lock().unwrap().clone();
        assert!(
            msgs.iter().any(|m| m.contains("最大块 1024")),
            "应触发实时里程碑进度回调: {msgs:?}"
        );
    }
}
