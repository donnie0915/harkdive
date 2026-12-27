//! ModelProvider 统一抽象、System Prompt 构建、严格 JSON 动作解析与 fast/smart 双模型路由。

pub mod agy_acp;
pub mod anthropic;
pub mod codex_app_server;
pub mod gemini;
pub mod local_cli;
pub mod openai;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::config::{ProviderConfig, ProviderKind};
use crate::types::{ActionBatch, HarkError, TokenUsage};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 模型单轮返回结果（包含文本与可选官方精确 Token 用量）。
#[derive(Debug, Clone)]
pub struct ModelResponse {
    pub text: String,
    pub usage: Option<TokenUsage>,
}

/// 发送给视觉/决策模型的单轮请求上下文。
#[derive(Debug, Clone)]
pub struct ModelRequest {
    pub task: String,
    pub system_prompt: String,
    pub user_prompt: String,
    /// 带 SoM 标注的 JPEG 图像（优先使用）；若无则退化到原始截图
    pub image_jpeg: Option<Vec<u8>>,
    pub step: usize,
}

/// 所有模型适配器统一实现的异步接口。
pub trait ModelProvider: Send + Sync {
    fn name(&self) -> &str;
    fn model(&self) -> &str;
    fn complete<'a>(&'a self, req: &'a ModelRequest) -> BoxFuture<'a, Result<String, HarkError>>;
    fn complete_with_usage<'a>(
        &'a self,
        req: &'a ModelRequest,
    ) -> BoxFuture<'a, Result<ModelResponse, HarkError>> {
        Box::pin(async move {
            let text = self.complete(req).await?;
            Ok(ModelResponse { text, usage: None })
        })
    }
}

/// 构造系统提示词（要求模型严格输出 JSON 动作批）。
pub fn build_system_prompt() -> String {
    r#"你是 HarkDive，一个精确、谨慎、拟人化的 macOS 桌面 Computer Use Agent。
【零工具直出铁律】当前屏幕截图已直接作为多模态视觉图像内联提供给你，你绝对禁止调用 read_file、run_command 或任何宿主内置工具（严禁读取或引用 .user_uploaded/ 下的系统内部临时图片路径！业务截图获取必须通过界面复制 + read_clipboard 落盘到 clips/ 目录），每一轮必须零工具调用、直接输出唯一一个 JSON 动作对象！
每一轮你会收到：用户任务、当前窗口信息、AX 编号控件列表（@e1, @e2...）以及带 SoM 编号框的截图（坐标归一化范围 0..1000，左上角为 [0,0]，右下角为 [1000,1000]）。

你必须严格只输出一个 JSON 对象，不要附加解释文字（允许用 ```json 代码块包裹）。格式如下：
{
  "thought": "简短一步思考",
  "actions": [ ... ]
}

支持的动作类型：
- {"type":"open_app","name":"Calculator"}
- {"type":"open_url","url":"https://example.com/erp","app":"Google Chrome"}
- {"type":"focus_window","app":"iTerm2","title_contains":"红色root"}
- {"type":"assert_window","contains":"目标窗口标题子串"}
- {"type":"read_clipboard"}
- {"type":"write_clipboard_image","path":"/path/to/clip.png"}
- {"type":"write_clipboard_files","paths":["/abs/file1.xlsx"]}
- {"type":"find_recent_files","minutes":1440,"query":"可选文件名或后缀关键词"}
- {"type":"remember","key":"issue_summary","value":"已采集到的关键文字或结论"}
- {"type":"click","target":{"ref":"@e5"},"button":"left","count":1}
- {"type":"click","target":{"norm":[500,320]},"button":"left","count":1}
- {"type":"move","target":{"norm":[400,400]}}
- {"type":"drag","from":{"norm":[100,100]},"to":{"norm":[400,400]}}
- {"type":"type_text","text":"你好，这是测试内容","submit":true}
- {"type":"press_key","keys":["cmd","v"]}
- {"type":"repeat_keys","keys":["ArrowDown","ArrowRight"],"fallback_keys":["ArrowLeft"],"max_rounds":35,"interval_ms":38,"stop_texts":["Game Over","You win","2048"]}
- {"type":"scroll","target":{"norm":[500,500]},"dx":0,"dy":-300}
- {"type":"wait","ms":400}
- {"type":"done","answer":"任务已完成的结果摘要"}
- {"type":"fail","reason":"无法继续的原因"}

规则：
1. 若 AX 控件列表中有目标，优先用 {"ref":"@eN"} 定位，准确率最高；否则使用截图上的归一化坐标 {"norm":[x,y]}。当截图带有 100..900 坐标参考网格时，请直接参照网格刻度估算精准的 {"norm":[x,y]} 坐标。注意：截图上的深灰编号角标（e1, e2...）与中性细虚线框仅为系统叠加的定位辅助标记，不代表控件本身颜色；当任务按颜色区分目标（如“红色root”标签页、彩色边框或状态按钮）时，请严格观察控件自身的原始边框或背景颜色。
2. 涉及敏感操作或特定聊天窗口时，先发 assert_window 断言窗口标题。
3. 极速批处理、双核协同零停顿循环与算式直输：只要所有目标控件都在当前画面/AX 树中已明确可见（例如多步表单、点击输入框+输入+提交），尽量在单轮 actions 中一次性输出全部连续动作以将模型往返降至最少；当遇到 **2048 等方向键游戏、长列表连续翻页、批量按键清理** 等高频连续按键任务时：
   - **一键启动本地智能连续执行**：玩 2048 时，若当前正停在上一局残留的 `Game Over!` 弹窗上，先点击 1 次 `Play Again` 开启本局（否则先 `click` 棋盘聚焦），同一轮紧跟 `{"type":"repeat_keys","keys":["ArrowDown","ArrowRight"],"fallback_keys":["ArrowLeft"],"max_rounds":40,"interval_ms":85,"stop_texts":["Game Over","You win","2048"]}`（本地内置实时 AX 4×4 网格 Expectimax 求解引擎会自动接管，毫秒级连续算步走完一整局直至合出 2048 或终局！）；
   - **【单局结束立停铁律】**：一旦历史记录显示 `repeat_keys` 已因 `reason=stop_text:2048`、`reason=stop_text:you win`、`reason=stop_text:game over`、`reason=game_over` 或 `reason=no_more_moves` 结束（即本局已完结），下一轮**必须立即输出 `done` 汇报本局最终得分与最大合成方块，绝对禁止擅自点击 `Play Again` / `Try Again` 重开新一局**（除非用户原始指令明确要求“输了自动重开直到合出2048”）！同时严禁在未触发 `stall_yield_for_planner` 时无故手动穿插 `ArrowUp`；
   - 在计算器（Calculator）中，优先直接输出 1 条 {"type":"type_text","text":"1237*4565=","submit":false}（注意 text 末尾已含 = 时 submit 必须设为 false，否则额外回车会触发计算器重复运算！）；当本轮未附带截图（富 AX 纯文本极速通道）时，AX 控件列表已完整反映当前窗口所有按键与显示屏数值，请直接依据 AX 树规划动作或读取结果输出 done。
4. 严禁抢跑猜测结果：当任务要求读取计算结果、查询信息或确认发送成功时，绝对不要把 done 与尚未执行的 click/type_text/press_key 混在同一轮 actions 中，必须先执行动作，在下一轮亲眼看到最新画面上的真实结果后再输出 done。
5. 若当前画面上已经真实显示了满足任务要求的最终结果，再输出 done。
6. 跨应用深度回溯、附件采集与终端贴图铁律：
   - **精准回溯当前话题（绝不被5分钟时间戳截断，也不混入已完结旧话题）**：
     - 聊天软件里的 `今天 HH:MM` / `XX分钟前` 只是间隔几分钟自动插入的时间戳，**不是**新话题起点；只要上下消息属于**同一个未解决的问题/同一业务主题**，必须继续向上滚动（每次 `dy: 700`~`800`）直到看全该话题的真正起点；
     - **但一旦遇到以下任一明确边界必须立刻停止回溯，绝不把无关旧话题混进来**（除非用户明确说「汇总今天所有话题/全部历史」）：
       (a) 上方已是**明显不同的业务主题，且我方已对该旧话题给出结果/回发修改文件/明确回复完结**（例如已回发「核对标记版」文件并问「看看对吗？」，而下方最新消息问的是另一件事）；
       (b) 出现明确**跨天分割线**（如 `昨天` / `前天` / 更早日期）且更早消息与当前话题无关；
       (c) 已滚到聊天最顶（滚动后画面无变化）；
     - 仅采集**当前最新未解决这一个完整话题**的全部文字（按时间从早到晚拼接）、全部图片与全部文件，绝不夹带前面已处理完的旧话题文字、旧图或旧文件；
   - **未下载文件自己下载 + 一次搜全多文件**：
     - 在钉钉等应用中点击文件卡片的「下载 / 另存为 / ↓」往往会弹出系统「保存」对话框（Sheet）而非直接静默落盘；因此**点击「下载」按钮后本轮必须立刻结束（严禁在同一轮混入 scroll 或点击图片打开大图预览，以免遮挡或错过「保存」弹窗）**；
     - 下一轮若看到系统「保存」对话框，立即点击「保存」（或按 Enter）→ wait(1500) → find_recent_files(minutes=10) 确认拿到文件绝对路径后，再去向上滚动或点开大图预览采集图片；
     - `find_recent_files` 默认支持 24 小时（`minutes: 1440`），且传入非空 `query` 关键词时若首轮未命中会自动回溯 7 天，查找已知文件名时直接传核心词 `query` 即可；不传 `query` 时建议传宽范围以免漏掉 `.XLS` 与其他附件，一次拿全所有相关文件；
     - **【严禁误点打开】**对于聊天窗口中已下载/已发送的文件卡片（显示「打开」或文件名），**绝对禁止左键点击「打开」或双击文件卡片**（否则会唤醒 Excel / Numbers / WPS 加载大文件并抢走窗口焦点！）；若 `find_recent_files` 未扫到自定义目录，必须对文件卡片使用**右键点击（`button: "right"`）**弹出上下文菜单再点「在访达中显示」→ 在 Finder 中 Cmd+C → `read_clipboard` 通杀拿到任意目录真实绝对路径，绝不左键点「打开」！
   - **逐张获取全部图片（钉钉直走大图预览快通道）**：
     - 区分图片消息与文件卡片；在**钉钉**聊天窗口采集图片时（尤其是图文混排消息），直接左键点击图片本体打开大图预览 → Cmd+C + read_clipboard 无损落盘原图，有多张图时在大图预览中直接点击「下一张」按钮连续 Cmd+C + read_clipboard 收齐，最后按 Esc 关闭大图（避免先右键弹出消息菜单白耗 2 步）；
     - 微信或其他聊天软件继续支持右键点击图片本体后本轮立刻结束，等下一轮看清右键菜单再点击「复制」，紧跟 read_clipboard 无损落盘为 .png；若右键菜单没有「复制」，同样左键点开大图预览 → Cmd+C 或点击预览窗底部「复制/下载」→ read_clipboard / find_recent_files(minutes=5) → 按 Esc 关闭大图；多张图片逐张采集到工作台；
   - **严禁盲粘贴与误发标签页**：
     - 严禁未用 read_clipboard 确认更新就盲目跨应用 Cmd+V；
     - 切到多标签终端（如 iTerm2 指定 root 标签页）时，先单独 focus_window，不要把 focus_window 与 type_text 写在同一轮（以免目标在另一个 Tab 时误发）；在下一轮确认点中目标 Tab 后再输入；
   - **向 Antigravity CLI / Claude Code 终端贴图 + 发文件路径 + 发完整文字**：
     - 对工作台 saved_images 中的每一张落盘图片，依次执行 write_clipboard_image(path) + press_key(["ctrl", "v"]) + wait(650)，将图片直接作为 Media 附件贴入终端；
     - 再用 type_text 一次性输入所有相关文件的本地绝对路径 + 按时间顺序完整回溯到的全部问题文字 + 用户后续指令：若用户指令明确要求「发送 / 执行 / 排查 / 优化」，必须设 `submit: true` 直接发送；仅当用户明确说「先别发 / 放进输入框等我确认 / 仅填入」时才设 `submit: false`；
     - 下一轮确认终端已接收并开始处理即可立即 done，不要反复 wait 等终端跑完。
7. Web 浏览器与复杂 ERP 后台极速操作铁律：
   - 已知目标网址（http:// 或 https://）需要打开时，直接调用 open_url 一步直达，不要手动点 + 新建标签页再敲地址栏；在常见网站（Google / GitHub / X / YouTube / 百度 / 必应等）搜索某关键词时，优先直接构造搜索结果页 URL 调用 open_url 一步直达（例如 https://x.com/search?q=...&f=live 或 https://www.google.com/search?q=...），避免在未聚焦搜索框时按键误触网页单键快捷键（如 X 的 n 发帖键）；
   - 在左侧有大量折叠菜单（15+ 项）的 Web / ERP 管理后台查找特定功能模块（如“小包订单”）时：若页面顶部/侧栏有菜单搜索框（如 搜索 / ⌘K），优先点击或按快捷键用菜单搜索框直接搜功能名一步直达；若需展开父菜单查看，只点击父级折叠项展开看子菜单文字，严禁盲目逐个点进名称明显不符的子页面试错等待加载，也不要在普通菜单点击后附带多余的 wait(1000~1500)；
   - 填写多字段网页表单或执行连续页面操作（如点击搜索框+输入关键词+回车、依次填写用户名密码并点击登录、勾选多个选项后点击确定）时，只要目标 @eN 控件在当前列表中已可见，必须在同一轮 actions 中一次性输出整批连续动作，将原本 4~6 轮的网页交互压缩至 1~2 轮完成；
   - 向微信/钉钉/飞书某人回复本地文件或图片时：先确认目标聊天窗口标题无误，文件用 write_clipboard_files + 点击聊天输入框 + press_key(["cmd","v"])（图片用 write_clipboard_image + press_key(["cmd","v"])），弹出发送确认框或贴入输入框后按 return / 点击发送按钮完成发送。"#
        .to_string()
}

/// 构造每轮用户提示词（无跨应用窗口列表与工作台记忆的兼容封装）。
#[allow(clippy::too_many_arguments)]
pub fn build_user_prompt(
    task: &str,
    step: usize,
    max_steps: usize,
    app_name: Option<&str>,
    window_title: Option<&str>,
    elements_text: &str,
    history_lines: &[String],
    assert_window: Option<&str>,
) -> String {
    build_user_prompt_with_context(
        task,
        step,
        max_steps,
        app_name,
        window_title,
        elements_text,
        history_lines,
        assert_window,
        &[],
        None,
    )
}

/// 构造包含桌面可见窗口摘要与跨步工作台记忆的用户提示词。
#[allow(clippy::too_many_arguments)]
pub fn build_user_prompt_with_context(
    task: &str,
    step: usize,
    max_steps: usize,
    app_name: Option<&str>,
    window_title: Option<&str>,
    elements_text: &str,
    history_lines: &[String],
    assert_window: Option<&str>,
    visible_windows: &[String],
    session_memory: Option<&str>,
) -> String {
    let mut parts = vec![
        format!("任务: {task}"),
        format!("进度: 第 {step}/{max_steps} 步"),
    ];
    if let Some(app) = app_name {
        parts.push(format!("当前应用: {app}"));
    }
    if let Some(title) = window_title {
        parts.push(format!("当前窗口标题: {title}"));
    }
    if let Some(assert_sub) = assert_window {
        parts.push(format!("安全约束: 必须确保窗口包含 \"{assert_sub}\""));
    }
    if !visible_windows.is_empty() {
        parts.push(format!(
            "当前桌面可见窗口摘要（跨应用任务可直接使用 focus_window 精准切窗）:\n{}",
            visible_windows.join("\n")
        ));
    }
    if let Some(mem) = session_memory.filter(|s| !s.trim().is_empty()) {
        parts.push(mem.to_string());
    }
    if !history_lines.is_empty() {
        parts.push(format!("最近动作历史:\n{}", history_lines.join("\n")));
    }
    parts.push(format!("当前 AX 控件列表:\n{elements_text}"));
    parts.push("请直接根据当前内联画面与控件列表输出下一步严格 JSON 动作批（严禁调用 read_file 等任何工具，严禁在普通极速点击/输入末尾附加多余的 wait）。".to_string());
    parts.join("\n\n")
}

/// 提取 markdown 代码块内容（优先 ```json）。
fn extract_code_fence(raw: &str) -> Option<&str> {
    if let Some(start) = raw.find("```json") {
        let rest = &raw[start + "```json".len()..];
        let end = rest.find("```")?;
        return Some(rest[..end].trim());
    }
    if let Some(start) = raw.find("```") {
        let rest = &raw[start + "```".len()..];
        let end = rest.find("```")?;
        let inner = rest[..end].trim();
        if inner.starts_with('{') {
            return Some(inner);
        }
    }
    None
}

/// 从混合文本中提取第一个括号平衡的 JSON 对象子串（忽略字符串内花括号）。
fn extract_first_json_object(raw: &str) -> Option<&str> {
    let start = raw.find('{')?;
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    for (idx, ch) in raw[start..].char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&raw[start..=start + idx]);
                }
            }
            _ => {}
        }
    }
    None
}

/// 严格解析模型输出的 `ActionBatch`（兼容纯 JSON、markdown 代码块与前后杂音文字）。
pub fn parse_action_batch(raw: &str) -> Result<ActionBatch, HarkError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(HarkError::ParseAction("模型返回空内容".to_string()));
    }

    let mut candidates = Vec::new();
    candidates.push(trimmed);
    if let Some(fenced) = extract_code_fence(trimmed) {
        candidates.push(fenced);
    }
    if let Some(obj) = extract_first_json_object(trimmed) {
        candidates.push(obj);
    }

    let mut last_err = None;
    for cand in candidates {
        match serde_json::from_str::<ActionBatch>(cand) {
            Ok(batch) => {
                if batch.actions.is_empty() {
                    return Err(HarkError::ParseAction(
                        "模型返回的 actions 数组为空".to_string(),
                    ));
                }
                return Ok(batch);
            }
            Err(e) => last_err = Some(e.to_string()),
        }
    }

    let preview: String = trimmed.chars().take(180).collect();
    Err(HarkError::ParseAction(format!(
        "无法解析动作 JSON（{}），原文摘要: {preview}",
        last_err.unwrap_or_else(|| "未知格式错误".to_string())
    )))
}

/// 根据配置构建具体的 Provider 实例。
pub fn build_provider(
    name: &str,
    cfg: &ProviderConfig,
    model_override: Option<&str>,
    secrets: Vec<String>,
) -> Result<Arc<dyn ModelProvider>, HarkError> {
    match cfg.kind {
        ProviderKind::Openai => Ok(Arc::new(openai::OpenAiProvider::new(
            name,
            cfg,
            model_override,
            secrets,
        )?)),
        ProviderKind::Anthropic => Ok(Arc::new(anthropic::AnthropicProvider::new(
            name,
            cfg,
            model_override,
            secrets,
        )?)),
        ProviderKind::Gemini => Ok(Arc::new(gemini::GeminiProvider::new(
            name,
            cfg,
            model_override,
            secrets,
        )?)),
        ProviderKind::CodexCli => Ok(Arc::new(local_cli::LocalCliProvider::codex(
            name,
            cfg,
            model_override,
            secrets,
        ))),
        ProviderKind::ClaudeCli => Ok(Arc::new(local_cli::LocalCliProvider::claude(
            name,
            cfg,
            model_override,
            secrets,
        ))),
        ProviderKind::AgyCli => Ok(Arc::new(local_cli::LocalCliProvider::agy(
            name,
            cfg,
            model_override,
            secrets,
        ))),
    }
}

/// 纯函数：判断任务是否属于跨应用/多素材采集/深度回溯的复杂任务（需要直接启用高智商主模型）。
pub fn is_complex_task(task: &str, app_filter: Option<&str>) -> bool {
    let lower = task.trim().to_lowercase();
    if lower.is_empty() {
        return false;
    }

    // 1. 跨应用连接信号：未锁死单应用且同时提及 >= 2 个常见应用组
    if app_filter.map(str::trim).filter(|s| !s.is_empty()).is_none() {
        const APP_GROUPS: &[&[&str]] = &[
            &["钉钉", "dingtalk"],
            &["微信", "wechat"],
            &["飞书", "feishu", "lark"],
            &["iterm", "终端", "terminal"],
            &["chrome", "浏览器"],
            &["finder", "访达"],
            &["excel", "wps"],
            &["备忘录", "notes"],
            &["slack"],
            &["telegram"],
        ];
        let matched_apps = APP_GROUPS
            .iter()
            .filter(|group| group.iter().any(|kw| lower.contains(kw)))
            .count();
        if matched_apps >= 2 {
            return true;
        }
    }

    // 2. 多媒体/全量采集信号：包含素材/深度检索词且任务较长或带跨目标动作词
    const MEDIA_OR_DEEP_KEYWORDS: &[&str] = &[
        "图片", "截图", "文件", "附件", "表格", "下载", "聊天记录", "所有", "全部", "转发", "搬运",
        "拷贝", "粘贴", "排查",
    ];
    const TARGET_VERBS: &[&str] = &["终端", "标签", "发送", "加到", "放到"];

    let has_media_or_deep = MEDIA_OR_DEEP_KEYWORDS.iter().any(|kw| lower.contains(kw));
    if has_media_or_deep {
        let len = task.chars().count();
        let has_target_verb = TARGET_VERBS.iter().any(|kw| lower.contains(kw));
        if len >= 18 || has_target_verb {
            return true;
        }
    }

    false
}

/// Fast-First（乐观快启动）双模型路由器：
/// - 无 `fast_provider` → 始终使用主 provider
/// - 上一轮 JSON 解析失败 → 升级主 provider
/// - 连续 2 轮画面 MAD 无明显变化 → 升级主 provider
/// - 跨应用/多素材采集/深度回溯复杂任务 → 直接走主 provider (`complex_task_primary`)
/// - 首步（step <= 1）→ 乐观使用 fast_provider (`fast_first`)
/// - 其他常规续步 → 使用 fast_provider (`fast_continue`)
pub struct ProviderRouter {
    pub primary: Arc<dyn ModelProvider>,
    pub fast: Option<Arc<dyn ModelProvider>>,
}

/// 单轮推理路由决策上下文。
#[derive(Debug, Clone, Copy)]
pub struct StepRouteContext<'a> {
    pub task: &'a str,
    pub app_filter: Option<&'a str>,
    pub step: usize,
    pub last_parse_failed: bool,
    pub consecutive_stagnant_steps: usize,
    pub needs_planner_rescue: bool,
}

impl ProviderRouter {
    pub fn new(primary: Arc<dyn ModelProvider>, fast: Option<Arc<dyn ModelProvider>>) -> Self {
        Self { primary, fast }
    }

    /// 返回 `(选中 Provider, 路由原因标记)`（无任务复杂度分析的兼容入口）。
    pub fn select(
        &self,
        step: usize,
        last_parse_failed: bool,
        consecutive_stagnant_steps: usize,
    ) -> (&Arc<dyn ModelProvider>, &'static str) {
        self.select_for_task("", None, step, last_parse_failed, consecutive_stagnant_steps)
    }

    /// 结合任务复杂度返回 `(选中 Provider, 路由原因标记)`。
    pub fn select_for_task(
        &self,
        task: &str,
        app_filter: Option<&str>,
        step: usize,
        last_parse_failed: bool,
        consecutive_stagnant_steps: usize,
    ) -> (&Arc<dyn ModelProvider>, &'static str) {
        self.select_dual_agent(
            task,
            app_filter,
            step,
            last_parse_failed,
            consecutive_stagnant_steps,
            false,
        )
    }

    pub fn select_dual_agent(
        &self,
        task: &str,
        app_filter: Option<&str>,
        step: usize,
        last_parse_failed: bool,
        consecutive_stagnant_steps: usize,
        needs_planner_rescue: bool,
    ) -> (&Arc<dyn ModelProvider>, &'static str) {
        let Some(ref fast) = self.fast else {
            return (&self.primary, "primary_only");
        };
        if fast.name() == self.primary.name() && fast.model() == self.primary.model() {
            return (&self.primary, "primary_only");
        }
        if needs_planner_rescue {
            return (&self.primary, "planner_rescue");
        }
        if last_parse_failed {
            return (&self.primary, "parse_failure_escalation");
        }
        if consecutive_stagnant_steps >= 2 {
            return (&self.primary, "stagnant_escalation");
        }
        if is_complex_task(task, app_filter) {
            if step <= 1 {
                return (&self.primary, "complex_task_primary");
            }
            return (fast, "actor_execute");
        }
        if step <= 1 {
            return (fast, "fast_first");
        }
        (fast, "fast_continue")
    }

    pub async fn complete_step(
        &self,
        task: &str,
        app_filter: Option<&str>,
        step: usize,
        last_parse_failed: bool,
        consecutive_stagnant_steps: usize,
        req: &ModelRequest,
    ) -> (String, String, &'static str, Result<ModelResponse, HarkError>) {
        let ctx = StepRouteContext {
            task,
            app_filter,
            step,
            last_parse_failed,
            consecutive_stagnant_steps,
            needs_planner_rescue: false,
        };
        self.complete_step_dual(&ctx, req).await
    }

    pub async fn complete_step_dual(
        &self,
        ctx: &StepRouteContext<'_>,
        req: &ModelRequest,
    ) -> (String, String, &'static str, Result<ModelResponse, HarkError>) {
        let (provider, route_reason) = self.select_dual_agent(
            ctx.task,
            ctx.app_filter,
            ctx.step,
            ctx.last_parse_failed,
            ctx.consecutive_stagnant_steps,
            ctx.needs_planner_rescue,
        );
        let provider_name = provider.name().to_string();
        let model_name = provider.model().to_string();
        let res = provider.complete_with_usage(req).await;
        (provider_name, model_name, route_reason, res)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Action;

    #[test]
    fn test_parse_plain_json_action_batch() {
        let raw = r#"{"thought":"打开计算器","actions":[{"type":"open_app","name":"Calculator"},{"type":"wait","ms":200}]}"#;
        let batch = parse_action_batch(raw).unwrap();
        assert_eq!(batch.thought, "打开计算器");
        assert_eq!(batch.actions.len(), 2);
        assert!(matches!(&batch.actions[0], Action::OpenApp { name } if name == "Calculator"));
    }

    #[test]
    fn test_parse_markdown_fenced_and_noisy_output() {
        let raw = r#"好的，我来执行下一步：
```json
{
  "thought": "点击发送按钮",
  "actions": [
    {"type": "click", "target": {"ref": "@e5"}, "button": "left", "count": 1},
    {"type": "type_text", "text": "你好 {测试}", "submit": true}
  ]
}
```
请查收。"#;
        let batch = parse_action_batch(raw).unwrap();
        assert_eq!(batch.actions.len(), 2);
        assert!(matches!(&batch.actions[1], Action::TypeText { text, submit: true } if text == "你好 {测试}"));
    }

    #[test]
    fn test_parse_invalid_or_empty_actions_rejected() {
        assert!(parse_action_batch("").is_err());
        assert!(parse_action_batch("完全不是 JSON").is_err());
        assert!(parse_action_batch(r#"{"thought":"空","actions":[]}"#).is_err());
    }

    #[test]
    fn test_parse_m11_transfer_actions() {
        let raw = r#"{
            "thought": "采集后切到 iTerm2",
            "actions": [
                {"type": "read_clipboard"},
                {"type": "find_recent_files"},
                {"type": "find_recent_files", "minutes": 30, "query": "xlsx"},
                {"type": "remember", "key": "desc", "value": "用户反馈"},
                {"type": "focus_window", "app": "iTerm2", "title_contains": "root"}
            ]
        }"#;
        let batch = parse_action_batch(raw).unwrap();
        assert_eq!(batch.actions.len(), 5);
        assert!(matches!(batch.actions[0], Action::ReadClipboard));
        assert!(matches!(
            &batch.actions[1],
            Action::FindRecentFiles { minutes: 1440, query: None }
        ));
        assert!(matches!(
            &batch.actions[2],
            Action::FindRecentFiles { minutes: 30, query: Some(q) } if q == "xlsx"
        ));
        assert!(matches!(
            &batch.actions[3],
            Action::Remember { key, value } if key == "desc" && value == "用户反馈"
        ));
        assert!(matches!(
            &batch.actions[4],
            Action::FocusWindow { app, title_contains: Some(t) } if app == "iTerm2" && t == "root"
        ));
    }

    #[test]
    fn test_provider_router_escalation_policy() {
        struct Dummy(&'static str);
        impl ModelProvider for Dummy {
            fn name(&self) -> &str {
                self.0
            }
            fn model(&self) -> &str {
                self.0
            }
            fn complete<'a>(&'a self, _req: &'a ModelRequest) -> BoxFuture<'a, Result<String, HarkError>> {
                Box::pin(async { Ok(String::new()) })
            }
        }
        let smart: Arc<dyn ModelProvider> = Arc::new(Dummy("smart"));
        let fast: Arc<dyn ModelProvider> = Arc::new(Dummy("fast"));
        let router = ProviderRouter::new(smart, Some(fast));

        let (p1, r1) = router.select(1, false, 0);
        assert_eq!(p1.name(), "fast");
        assert_eq!(r1, "fast_first");

        let (p2, r2) = router.select(2, false, 0);
        assert_eq!(p2.name(), "fast");
        assert_eq!(r2, "fast_continue");

        let (p3, r3) = router.select(3, true, 0);
        assert_eq!(p3.name(), "smart");
        assert_eq!(r3, "parse_failure_escalation");

        let (p4, r4) = router.select(4, false, 2);
        assert_eq!(p4.name(), "smart");
        assert_eq!(r4, "stagnant_escalation");
    }

    #[test]
    fn test_is_complex_task_and_router_escalation() {
        struct Dummy(&'static str);
        impl ModelProvider for Dummy {
            fn name(&self) -> &str { self.0 }
            fn model(&self) -> &str { self.0 }
            fn complete<'a>(&'a self, _req: &'a ModelRequest) -> BoxFuture<'a, Result<String, HarkError>> {
                Box::pin(async { Ok(String::new()) })
            }
        }

        // 简单单步任务 -> false
        assert!(!is_complex_task("打开计算器计算 123+456", None));
        assert!(!is_complex_task("点击确定按钮", None));
        assert!(!is_complex_task("打开微信看下新消息", None));
        // 锁定单应用且短文本 -> false
        assert!(!is_complex_task("打开钉钉看微信", Some("DingTalk")));

        // 跨应用多素材采集任务 -> true
        let complex = "打开钉钉，把张三的问题包括图片和文件，加到iterm2 标题红色root的终端里，然后发送排查优化";
        assert!(is_complex_task(complex, None));
        assert!(is_complex_task("把所有图片和表格下载后发到终端", Some("DingTalk")));

        let router = ProviderRouter::new(
            Arc::new(Dummy("smart")),
            Some(Arc::new(Dummy("fast"))),
        );
        let (p_simple, r_simple) =
            router.select_for_task("打开计算器计算 123+456", None, 1, false, 0);
        assert_eq!(p_simple.name(), "fast");
        assert_eq!(r_simple, "fast_first");

        let (p_complex, r_complex) = router.select_for_task(complex, None, 1, false, 0);
        assert_eq!(p_complex.name(), "smart");
        assert_eq!(r_complex, "complex_task_primary");

        let (p_complex_s2, r_complex_s2) = router.select_dual_agent(complex, None, 2, false, 0, false);
        assert_eq!(p_complex_s2.name(), "fast");
        assert_eq!(r_complex_s2, "actor_execute");

        let (p_rescue, r_rescue) = router.select_dual_agent("玩2048", None, 2, false, 0, true);
        assert_eq!(p_rescue.name(), "smart");
        assert_eq!(r_rescue, "planner_rescue");
    }
}
