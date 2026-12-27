//! HarkDive CLI 入口：支持 doctor / config init / snapshot / exec / run / serve，以及 --out / --exit-file / --client-only。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use clap::{Parser, Subcommand};
use tokio::sync::Mutex;

use harkdive::agent::executor::{default_window_checker, execute_batch, BatchOutcome, ExecOptions};
use harkdive::agent::loop_runner::{
    empty_observation, run_loop_with_progress, DefaultObserver, LoopConfig, ProgressCallback,
};
use harkdive::config::{
    init_default_config, load_config, redact_secrets, resolve_config_path, ProviderKind,
};
use harkdive::daemon::{
    probe_socket_alive, resolve_socket_path, run_server, try_send_request, DaemonClientError,
    DaemonResponse, DAEMON_UNAVAILABLE_EXIT,
};
use harkdive::platform::ax;
use harkdive::platform::state;
use harkdive::platform::PlatformInput;
use harkdive::mcp;
use harkdive::models_catalog::{
    build_models_catalog_live, format_models_catalog_human, probe_claude_cli_authenticated,
};
use harkdive::provider::agy_acp::{
    default_agy_raw_models, group_agy_models, resolve_agy_model_with_effort,
    strip_agy_effort_suffix, AgyAcpPool, AgyTaskSession, WarmAgyAcpProvider,
};
use harkdive::provider::codex_app_server::{CodexAppServerPool, WarmCodexProvider};
use harkdive::provider::{build_provider, local_cli::find_cli_in_path, ModelProvider, ProviderRouter};
use harkdive::types::{
    Action, ActionBatch, DaemonStatusReport, DoctorReport, ExecResult, ExitCode, HarkError,
    LocalCliEntry, LocalCliStatus, ProviderStatus, RunStatus, WindowInfo, WindowSummary,
    WindowsReport,
};

#[derive(Parser, Debug)]
#[command(
    name = "harkdive",
    version,
    about = "轻量、高速、拟人化的 macOS / Windows 全桌面 Computer Use Agent CLI"
)]
struct Cli {
    /// 覆盖配置文件路径（也可通过环境变量 HARKDIVE_CONFIG 指定）
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    /// 输出结构化 JSON
    #[arg(long, global = true)]
    json: bool,

    /// 内部参数：仅作为客户端转发至本地 daemon（连接失败返回退出码 125）
    #[arg(long, global = true, hide = true)]
    client_only: bool,

    /// 内部参数：将 stdout 重定向写入文件（供 HarkDive.app wrapper 使用）
    #[arg(long, global = true, hide = true)]
    out: Option<PathBuf>,

    /// 内部参数：将退出码写入文件（供 HarkDive.app wrapper 使用）
    #[arg(long, global = true, hide = true)]
    exit_file: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// 检查权限、锁屏、空闲时间、前台窗口、Provider 配置与本机 CLI/daemon 可用性
    Doctor,

    /// 配置文件管理
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },

    /// 提取当前目标窗口或全屏的 AX 编号控件树（@e1..）及可选截图/SoM 标注图
    Snapshot {
        /// 目标应用名称或窗口标题子串
        #[arg(long)]
        app: Option<String>,
        /// 捕获全屏而非单窗口
        #[arg(long)]
        screen: bool,
        /// 保存压缩后的原始截图（JPEG）
        #[arg(long)]
        save_image: Option<PathBuf>,
        /// 保存带 SoM 编号标注的截图（JPEG）
        #[arg(long)]
        som: Option<PathBuf>,
        /// AX 树最大遍历深度
        #[arg(long, default_value_t = 8)]
        max_depth: usize,
    },

    /// 零模型确定性执行一批 JSON 动作（支持文件路径或直接传入 JSON 字符串）
    Exec {
        /// 目标应用名称或窗口标题子串
        #[arg(long)]
        app: Option<String>,
        /// 执行前断言目标窗口包含指定子串
        #[arg(long)]
        assert_window: Option<String>,
        /// 启用拟人化贝塞尔轨迹与延迟
        #[arg(long, conflicts_with = "instant")]
        human: bool,
        /// 禁用拟人化（瞬时动作）
        #[arg(long, conflicts_with = "human")]
        instant: bool,
        /// 要求的最小键鼠空闲秒数（低于此值返回退出码 4）
        #[arg(long)]
        idle: Option<f64>,
        /// 干跑模式：只解析与记录，不发送真实鼠键事件
        #[arg(long)]
        dry_run: bool,
        /// JSON 字符串或动作 JSON 文件路径
        actions: String,
    },

    /// 运行完整闭环 Computer Use 任务
    Run {
        /// 任务指令
        #[arg(long)]
        task: String,
        /// 目标应用名称或窗口标题子串
        #[arg(long)]
        app: Option<String>,
        /// 运行期间要求窗口标题包含指定子串
        #[arg(long)]
        assert_window: Option<String>,
        /// 捕获全屏而非单窗口
        #[arg(long)]
        screen: bool,
        /// 指定主 Provider 名称
        #[arg(long)]
        provider: Option<String>,
        /// 指定 Fast-First 快速 Provider 名称（解析失败/停滞自动升级主 Provider）
        #[arg(long)]
        fast_provider: Option<String>,
        /// 启用「思考 Agent + 执行 Agent」双核协同（即使指定了 --provider/--model 也挂载 fast_provider 跑腿）
        #[arg(long, conflicts_with = "no_fast")]
        dual_agent: bool,
        /// 强制单核模式（禁用 fast_provider，全程仅使用主模型）
        #[arg(long, conflicts_with = "dual_agent")]
        no_fast: bool,
        /// 临时覆盖主 Provider 模型名
        #[arg(long)]
        model: Option<String>,
        /// 覆盖模型推理思考等级（low / medium / high / xhigh）
        #[arg(long)]
        effort: Option<String>,
        /// 最大执行步数
        #[arg(long)]
        max_steps: Option<usize>,
        /// AX 树最大遍历深度
        #[arg(long, default_value_t = 8)]
        max_depth: usize,
        /// 启用拟人化轨迹
        #[arg(long, conflicts_with = "instant")]
        human: bool,
        /// 禁用拟人化
        #[arg(long, conflicts_with = "human")]
        instant: bool,
        /// 要求的最小键鼠空闲秒数
        #[arg(long)]
        idle: Option<f64>,
        /// 干跑模式：只规划与校验，不发送真实鼠键事件
        #[arg(long)]
        dry_run: bool,
        /// 保存每轮 trace JSON 与 SoM 截图到指定目录
        #[arg(long)]
        save_trace: Option<PathBuf>,
        /// 以 NDJSON 行流式输出每步事件与最终结果
        #[arg(long)]
        stream: bool,
    },

    /// 启动常驻本地 0600 Unix Socket 守护服务（预热 codex app-server）
    Serve {
        /// 覆盖监听的 Unix Socket 路径
        #[arg(long)]
        socket: Option<PathBuf>,
        /// 启动时不自动预热 codex app-server
        #[arg(long)]
        no_prewarm: bool,
    },

    /// 列出当前桌面所有可见应用与窗口标题（纯只读、毫秒级）
    Windows,

    /// 动态列出本机所有可用多模态模型分组及支持的思考等级（纯只读、毫秒级）
    Models,

    /// 启动纯 Rust 原生 MCP stdio Server（JSON-RPC 2.0 NDJSON）
    Mcp {
        /// 覆盖连接的 daemon Unix Socket 路径
        #[arg(long)]
        socket: Option<PathBuf>,
    },

    /// 管理常驻热启动守护服务（start / stop / restart / status / logs / cancel）
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },

    /// 在常驻守护服务后台免锁录制屏幕演示视频（MP4）
    Record {
        #[command(subcommand)]
        action: RecordAction,
    },
}

#[derive(Subcommand, Debug)]
enum DaemonAction {
    /// 查看守护服务与当前任务实时状态
    Status,
    /// 立即向运行中的任务发送急停取消信号
    Cancel,
    /// 启动常驻守护服务
    Start,
    /// 停止常驻守护服务
    Stop,
    /// 重启常驻守护服务
    Restart,
    /// 查看守护服务最近日志
    Logs {
        /// 每个日志文件显示的末尾行数
        #[arg(short = 'n', long, default_value_t = 50)]
        lines: usize,
    },
}

#[derive(Subcommand, Debug)]
enum ConfigAction {
    /// 生成默认配置文件（权限 0600）
    Init {
        /// 强制覆盖已有配置
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand, Debug)]
enum RecordAction {
    /// 开始后台抓帧录屏（不阻塞桌面任务锁）
    Start {
        /// 输出 MP4 文件路径
        #[arg(long)]
        output: PathBuf,
        /// 目标最大帧率（1~30）
        #[arg(long, default_value_t = 12)]
        fps: u32,
        /// 最大自动停止录制秒数
        #[arg(long, default_value_t = 30)]
        max_secs: u64,
        /// 可选裁剪区域 x,y,w,h（逻辑像素，如 0,38,1512,944）
        #[arg(long)]
        rect: Option<String>,
    },
    /// 停止录制并编码输出 H.264 MP4
    Stop,
    /// 查看当前录制状态
    Status,
}

struct RecorderResult {
    temp_dir: PathBuf,
    frames: Vec<(String, f64)>,
    elapsed_ms: u64,
}

struct ActiveRecorder {
    output: PathBuf,
    fps: u32,
    started_at: Instant,
    stop_flag: Arc<AtomicBool>,
    join_handle: std::thread::JoinHandle<RecorderResult>,
}

#[derive(Clone, Debug)]
struct ActiveTaskState {
    summary: String,
    current_step: usize,
    last_thought: Option<String>,
    active_tokens: u64,
}

#[derive(Clone, Default)]
struct RuntimeContext {
    codex_pool: Option<Arc<CodexAppServerPool>>,
    agy_pool: Option<Arc<AgyAcpPool>>,
    cancel_flag: Option<Arc<AtomicBool>>,
    active_task: Option<Arc<Mutex<Option<ActiveTaskState>>>>,
    recorder: Option<Arc<std::sync::Mutex<Option<ActiveRecorder>>>>,
    via_daemon: bool,
    socket_path: Option<PathBuf>,
}

/// RAII 守卫：确保任务异常或提前返回时也必然清空 `active_task`。
struct ActiveTaskGuard {
    slot: Option<Arc<Mutex<Option<ActiveTaskState>>>>,
}

impl Drop for ActiveTaskGuard {
    fn drop(&mut self) {
        if let Some(slot) = self.slot.take() {
            let locked = match slot.try_lock() {
                Ok(mut g) => {
                    *g = None;
                    true
                }
                Err(_) => false,
            };
            if !locked {
                tokio::spawn(async move {
                    let mut g = slot.lock().await;
                    *g = None;
                });
            }
        }
    }
}

fn summarize_task(cmd: &Commands) -> Option<String> {
    match cmd {
        Commands::Run { task, .. } => {
            let short: String = task.chars().take(40).collect();
            Some(format!("run: {short}"))
        }
        Commands::Exec { actions, .. } => {
            let preview: String = actions.chars().take(24).collect();
            Some(format!("exec: {preview}"))
        }
        Commands::Snapshot { app, screen, .. } => Some(format!(
            "snapshot: {}",
            if *screen {
                "screen"
            } else {
                app.as_deref().unwrap_or("frontmost")
            }
        )),
        _ => None,
    }
}

/// 纯函数：用户未显式传 `--max-steps` 时，对持续闯关游戏/批量循环任务自动放宽步数上限至 60。
fn resolve_effective_max_steps(explicit: Option<usize>, cfg_default: usize, task: &str) -> usize {
    if let Some(m) = explicit {
        return m;
    }
    let low = task.to_lowercase();
    let is_continuous_task = low.contains("2048")
        || low.contains("通关")
        || low.contains("一直玩")
        || low.contains("连续玩")
        || (low.contains("玩") && low.contains("游戏"))
        || (low.contains("play ") && (low.contains("game") || low.contains("until")));
    if is_continuous_task {
        cfg_default.max(60)
    } else {
        cfg_default
    }
}

#[cfg(unix)]
fn current_uid_string() -> Result<String, HarkError> {
    let out = std::process::Command::new("/usr/bin/id")
        .arg("-u")
        .output()
        .map_err(|e| HarkError::System(format!("获取当前用户 UID 失败: {e}")))?;
    let uid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if uid.is_empty() || !uid.chars().all(|c| c.is_ascii_digit()) {
        return Err(HarkError::System(format!("无法解析有效 UID: {uid}")));
    }
    Ok(uid)
}

#[cfg(unix)]
fn daemon_plist_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home).join("Library/LaunchAgents/com.harkdive.daemon.plist")
}

fn daemon_log_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            if !local.trim().is_empty() {
                return PathBuf::from(local).join("harkdive").join("logs");
            }
        }
        let home = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(home).join(".harkdive").join("logs")
    }
    #[cfg(not(target_os = "windows"))]
    {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
        PathBuf::from(home).join("Library/Logs")
    }
}

#[cfg(windows)]
async fn start_windows_daemon(sock_path: &Path) -> Result<u32, HarkError> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;

    let exe = std::env::current_exe()
        .map_err(|e| HarkError::System(format!("获取当前可执行文件路径失败: {e}")))?;
    let log_dir = daemon_log_dir();
    let _ = fs::create_dir_all(&log_dir);
    let stdout_file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_dir.join("harkdive-daemon.stdout.log"))
        .ok();
    let stderr_file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_dir.join("harkdive-daemon.stderr.log"))
        .ok();

    let mut cmd = std::process::Command::new(exe);
    cmd.args(["serve", "--socket"])
        .arg(sock_path)
        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    if let Some(f) = stdout_file {
        cmd.stdout(std::process::Stdio::from(f));
    } else {
        cmd.stdout(std::process::Stdio::null());
    }
    if let Some(f) = stderr_file {
        cmd.stderr(std::process::Stdio::from(f));
    } else {
        cmd.stderr(std::process::Stdio::null());
    }
    let child = cmd
        .spawn()
        .map_err(|e| HarkError::System(format!("后台启动 harkdive serve 失败: {e}")))?;
    let pid = child.id();

    for _ in 0..40 {
        if probe_socket_alive(sock_path).await {
            return Ok(pid);
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Err(HarkError::System(
        "启动 harkdive serve 后 2s 内未检测到监听端口".to_string(),
    ))
}

#[cfg(windows)]
fn stop_windows_daemon(sock_path: &Path) -> Result<Option<u32>, HarkError> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let ep = harkdive::daemon::read_daemon_endpoint(sock_path);
    let pid_opt = ep.map(|e| e.pid);
    if let Some(pid) = pid_opt {
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    let _ = fs::remove_file(sock_path);
    Ok(pid_opt)
}

fn read_tail_lines(path: &Path, count: usize) -> String {
    let Ok(content) = fs::read_to_string(path) else {
        return format!("（日志不存在: {}）", path.display());
    };
    let all: Vec<&str> = content.lines().collect();
    let start = all.len().saturating_sub(count);
    all[start..].join("\n")
}

#[cfg(unix)]
const DAEMON_LABEL: &str = "com.harkdive.daemon";

async fn handle_daemon_action(
    action: DaemonAction,
    json: bool,
    runtime: &RuntimeContext,
) -> (String, String, ExitCode) {
    let sock_path = runtime
        .socket_path
        .clone()
        .unwrap_or_else(|| resolve_socket_path(None));

    match action {
        DaemonAction::Status => {
            let report = if runtime.via_daemon {
                let active_state = if let Some(ref slot) = runtime.active_task {
                    slot.lock().await.clone()
                } else {
                    None
                };
                DaemonStatusReport {
                    running: true,
                    pid: Some(std::process::id()),
                    busy: active_state.is_some(),
                    current_step: active_state.as_ref().map(|s| s.current_step).unwrap_or(0),
                    last_thought: active_state.as_ref().and_then(|s| s.last_thought.clone()),
                    active_tokens: active_state
                        .as_ref()
                        .and_then(|s| if s.active_tokens > 0 { Some(s.active_tokens) } else { None }),
                    active_task: active_state.map(|s| s.summary),
                    warm_codex_ready: runtime
                        .codex_pool
                        .as_ref()
                        .map(|p| p.is_ready())
                        .unwrap_or(false),
                    warm_agy_ready: runtime
                        .agy_pool
                        .as_ref()
                        .map(|p| p.is_ready())
                        .unwrap_or(false),
                    socket: sock_path.to_string_lossy().into_owned(),
                }
            } else {
                let mut req_args = vec!["daemon".to_string(), "status".to_string()];
                if json {
                    req_args.push("--json".to_string());
                }
                if let Ok(resp) = try_send_request(&sock_path, req_args).await {
                    return (resp.stdout, resp.stderr, exit_code_from_i32(resp.exit_code));
                }
                DaemonStatusReport {
                    running: false,
                    pid: None,
                    busy: false,
                    active_task: None,
                    current_step: 0,
                    last_thought: None,
                    active_tokens: None,
                    warm_codex_ready: false,
                    warm_agy_ready: false,
                    socket: sock_path.to_string_lossy().into_owned(),
                }
            };

            let text = if json {
                serde_json::to_string_pretty(&report).unwrap() + "\n"
            } else if report.running {
                format!(
                    "running=true pid={} busy={} active_task={} warm_codex_ready={} warm_agy_ready={} socket={}\n",
                    report.pid.map(|p| p.to_string()).unwrap_or_else(|| "-".to_string()),
                    report.busy,
                    report.active_task.as_deref().unwrap_or("-"),
                    report.warm_codex_ready,
                    report.warm_agy_ready,
                    report.socket
                )
            } else {
                format!("running=false socket={}\n", report.socket)
            };
            (text, String::new(), ExitCode::Ok)
        }

        DaemonAction::Cancel => {
            if runtime.via_daemon {
                if let Some(ref cf) = runtime.cancel_flag {
                    cf.store(true, Ordering::SeqCst);
                }
                let was_busy = if let Some(ref slot) = runtime.active_task {
                    slot.lock().await.is_some()
                } else {
                    false
                };
                let text = if json {
                    serde_json::to_string_pretty(&serde_json::json!({
                        "cancelled": true,
                        "was_busy": was_busy
                    }))
                    .unwrap()
                        + "\n"
                } else {
                    format!("已发送取消信号 (was_busy={was_busy})\n")
                };
                (text, String::new(), ExitCode::Ok)
            } else {
                let mut req_args = vec!["daemon".to_string(), "cancel".to_string()];
                if json {
                    req_args.push("--json".to_string());
                }
                match try_send_request(&sock_path, req_args).await {
                    Ok(resp) => (resp.stdout, resp.stderr, exit_code_from_i32(resp.exit_code)),
                    Err(_) => {
                        let msg = "本地常驻守护服务未运行，无需取消";
                        (
                            format_error(json, ExitCode::Error, msg),
                            String::new(),
                            ExitCode::Error,
                        )
                    }
                }
            }
        }

        DaemonAction::Start => {
            #[cfg(windows)]
            {
                if probe_socket_alive(&sock_path).await {
                    let text = if json {
                        serde_json::to_string_pretty(&serde_json::json!({"status": "already_running"})).unwrap() + "\n"
                    } else {
                        "守护服务已在运行中\n".to_string()
                    };
                    return (text, String::new(), ExitCode::Ok);
                }
                match start_windows_daemon(&sock_path).await {
                    Ok(pid) => {
                        let text = if json {
                            serde_json::to_string_pretty(&serde_json::json!({"status": "started", "pid": pid})).unwrap() + "\n"
                        } else {
                            format!("已启动守护服务 (pid={pid})\n")
                        };
                        (text, String::new(), ExitCode::Ok)
                    }
                    Err(e) => (
                        format_error(json, ExitCode::Error, &e.to_string()),
                        String::new(),
                        ExitCode::Error,
                    ),
                }
            }
            #[cfg(unix)]
            {
                let plist = daemon_plist_path();
                if !plist.is_file() {
                    return (
                        format_error(
                            json,
                            ExitCode::Error,
                            &format!("未找到 launchd 配置: {}", plist.display()),
                        ),
                        String::new(),
                        ExitCode::Error,
                    );
                }
                let uid = match current_uid_string() {
                    Ok(u) => u,
                    Err(e) => return (format_error(json, ExitCode::Error, &e.to_string()), String::new(), ExitCode::Error),
                };
                let domain = format!("gui/{uid}");
                let target = format!("{domain}/{DAEMON_LABEL}");
                let boot = std::process::Command::new("/bin/launchctl")
                    .args(["bootstrap", &domain, &plist.to_string_lossy()])
                    .output();
                let ok = match boot {
                    Ok(o) if o.status.success() => true,
                    _ => std::process::Command::new("/bin/launchctl")
                        .args(["kickstart", &target])
                        .output()
                        .map(|o| o.status.success())
                        .unwrap_or(false),
                };
                if ok {
                    let text = if json {
                        serde_json::to_string_pretty(&serde_json::json!({"status": "started", "target": target})).unwrap() + "\n"
                    } else {
                        format!("已启动守护服务: {target}\n")
                    };
                    (text, String::new(), ExitCode::Ok)
                } else {
                    (
                        format_error(json, ExitCode::Error, &format!("启动 {target} 失败")),
                        String::new(),
                        ExitCode::Error,
                    )
                }
            }
        }

        DaemonAction::Stop => {
            #[cfg(windows)]
            {
                match stop_windows_daemon(&sock_path) {
                    Ok(pid_opt) => {
                        let text = if json {
                            serde_json::to_string_pretty(&serde_json::json!({"status": "stopped", "pid": pid_opt})).unwrap() + "\n"
                        } else {
                            format!("已停止守护服务 (pid={:?})\n", pid_opt)
                        };
                        (text, String::new(), ExitCode::Ok)
                    }
                    Err(e) => (
                        format_error(json, ExitCode::Error, &e.to_string()),
                        String::new(),
                        ExitCode::Error,
                    ),
                }
            }
            #[cfg(unix)]
            {
                let uid = match current_uid_string() {
                    Ok(u) => u,
                    Err(e) => return (format_error(json, ExitCode::Error, &e.to_string()), String::new(), ExitCode::Error),
                };
                let target = format!("gui/{uid}/{DAEMON_LABEL}");
                match std::process::Command::new("/bin/launchctl")
                    .args(["bootout", &target])
                    .output()
                {
                    Ok(o) if o.status.success() => {
                        let text = if json {
                            serde_json::to_string_pretty(&serde_json::json!({"status": "stopped", "target": target})).unwrap() + "\n"
                        } else {
                            format!("已停止守护服务: {target}\n")
                        };
                        (text, String::new(), ExitCode::Ok)
                    }
                    Ok(o) => {
                        let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
                        (
                            format_error(json, ExitCode::Error, &format!("停止 {target} 失败: {err}")),
                            String::new(),
                            ExitCode::Error,
                        )
                    }
                    Err(e) => (
                        format_error(json, ExitCode::Error, &format!("执行 launchctl 失败: {e}")),
                        String::new(),
                        ExitCode::Error,
                    ),
                }
            }
        }

        DaemonAction::Restart => {
            #[cfg(windows)]
            {
                let _ = stop_windows_daemon(&sock_path);
                tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                match start_windows_daemon(&sock_path).await {
                    Ok(pid) => {
                        let text = if json {
                            serde_json::to_string_pretty(&serde_json::json!({"status": "restarted", "pid": pid})).unwrap() + "\n"
                        } else {
                            format!("已重启守护服务 (pid={pid})\n")
                        };
                        (text, String::new(), ExitCode::Ok)
                    }
                    Err(e) => (
                        format_error(json, ExitCode::Error, &e.to_string()),
                        String::new(),
                        ExitCode::Error,
                    ),
                }
            }
            #[cfg(unix)]
            {
                let plist = daemon_plist_path();
                if !plist.is_file() {
                    return (
                        format_error(
                            json,
                            ExitCode::Error,
                            &format!("未找到 launchd 配置: {}", plist.display()),
                        ),
                        String::new(),
                        ExitCode::Error,
                    );
                }
                let uid = match current_uid_string() {
                    Ok(u) => u,
                    Err(e) => return (format_error(json, ExitCode::Error, &e.to_string()), String::new(), ExitCode::Error),
                };
                let domain = format!("gui/{uid}");
                let target = format!("{domain}/{DAEMON_LABEL}");
                let kick = std::process::Command::new("/bin/launchctl")
                    .args(["kickstart", "-k", &target])
                    .output();
                let ok = match kick {
                    Ok(o) if o.status.success() => true,
                    _ => std::process::Command::new("/bin/launchctl")
                        .args(["bootstrap", &domain, &plist.to_string_lossy()])
                        .output()
                        .map(|o| o.status.success())
                        .unwrap_or(false),
                };
                if ok {
                    let text = if json {
                        serde_json::to_string_pretty(&serde_json::json!({"status": "restarted", "target": target})).unwrap() + "\n"
                    } else {
                        format!("已重启守护服务: {target}\n")
                    };
                    (text, String::new(), ExitCode::Ok)
                } else {
                    (
                        format_error(json, ExitCode::Error, &format!("重启 {target} 失败")),
                        String::new(),
                        ExitCode::Error,
                    )
                }
            }
        }

        DaemonAction::Logs { lines } => {
            let log_dir = daemon_log_dir();
            let stderr_path = log_dir.join("harkdive-daemon.stderr.log");
            let stdout_path = log_dir.join("harkdive-daemon.stdout.log");
            let stderr_tail = read_tail_lines(&stderr_path, lines);
            let stdout_tail = read_tail_lines(&stdout_path, lines);
            let text = if json {
                serde_json::to_string_pretty(&serde_json::json!({
                    "stderr_log": stderr_path.to_string_lossy(),
                    "stderr": stderr_tail,
                    "stdout_log": stdout_path.to_string_lossy(),
                    "stdout": stdout_tail,
                }))
                .unwrap()
                    + "\n"
            } else {
                format!(
                    "=== {} ===\n{}\n\n=== {} ===\n{}\n",
                    stderr_path.display(),
                    stderr_tail,
                    stdout_path.display(),
                    stdout_tail
                )
            };
            (text, String::new(), ExitCode::Ok)
        }
    }
}

fn capture_record_frame(rect_opt: Option<&str>, frame_path: &Path) -> Result<(), HarkError> {
    #[cfg(target_os = "macos")]
    {
        let mut cmd = std::process::Command::new("/usr/sbin/screencapture");
        cmd.args(["-x", "-C"]);
        if let Some(r) = rect_opt {
            cmd.args(["-R", r]);
        } else {
            cmd.arg("-m");
        }
        cmd.args(["-t", "jpg"]).arg(frame_path);
        let out = cmd
            .output()
            .map_err(|e| HarkError::System(format!("执行 screencapture 失败: {e}")))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(HarkError::System(format!(
                "screencapture 抓帧失败: {}",
                err.trim()
            )));
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(r) = rect_opt {
            let nums: Vec<f64> = r
                .split(',')
                .filter_map(|s| s.trim().parse::<f64>().ok())
                .collect();
            if nums.len() == 4 {
                let rect = harkdive::types::Rect::new(nums[0], nums[1], nums[2], nums[3]);
                return harkdive::platform::screen::capture_rect_to_file(&rect, frame_path);
            }
        }
        harkdive::platform::screen::capture_to_file(None, frame_path)
    }
}

fn resolve_ffmpeg_binary() -> Option<PathBuf> {
    if let Some(p) = find_cli_in_path("ffmpeg") {
        return Some(p);
    }
    for cand in ["/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg"] {
        let p = PathBuf::from(cand);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

async fn handle_record_action(
    action: RecordAction,
    json: bool,
    runtime: &RuntimeContext,
) -> (String, String, ExitCode) {
    let sock_path = runtime
        .socket_path
        .clone()
        .unwrap_or_else(|| resolve_socket_path(None));

    if !runtime.via_daemon {
        let mut req_args = vec!["record".to_string()];
        if json {
            req_args.push("--json".to_string());
        }
        match action {
            RecordAction::Start {
                output,
                fps,
                max_secs,
                rect,
            } => {
                let abs_out = if output.is_absolute() {
                    output
                } else {
                    std::env::current_dir()
                        .unwrap_or_else(|_| PathBuf::from("."))
                        .join(output)
                };
                req_args.extend([
                    "start".to_string(),
                    "--output".to_string(),
                    abs_out.to_string_lossy().into_owned(),
                    "--fps".to_string(),
                    fps.to_string(),
                    "--max-secs".to_string(),
                    max_secs.to_string(),
                ]);
                if let Some(r) = rect {
                    req_args.extend(["--rect".to_string(), r]);
                }
            }
            RecordAction::Stop => req_args.push("stop".to_string()),
            RecordAction::Status => req_args.push("status".to_string()),
        }
        return match try_send_request(&sock_path, req_args).await {
            Ok(resp) => (resp.stdout, resp.stderr, exit_code_from_i32(resp.exit_code)),
            Err(e) => (
                format_error(
                    json,
                    ExitCode::Error,
                    &format!("屏幕录制需要常驻守护服务在线: {e:?}"),
                ),
                String::new(),
                ExitCode::Error,
            ),
        };
    }

    let Some(ref slot) = runtime.recorder else {
        return (
            format_error(json, ExitCode::Error, "当前运行上下文未初始化录屏槽位"),
            String::new(),
            ExitCode::Error,
        );
    };

    match action {
        RecordAction::Status => {
            let guard = slot.lock().unwrap();
            if let Some(ref active) = *guard {
                let elapsed_ms = active.started_at.elapsed().as_millis() as u64;
                let out_str = active.output.to_string_lossy().into_owned();
                let fps = active.fps;
                drop(guard);
                let text = if json {
                    serde_json::to_string_pretty(&serde_json::json!({
                        "recording": true,
                        "output": out_str,
                        "fps": fps,
                        "elapsed_ms": elapsed_ms
                    }))
                    .unwrap()
                        + "\n"
                } else {
                    format!("recording=true output={out_str} fps={fps} elapsed={elapsed_ms}ms\n")
                };
                (text, String::new(), ExitCode::Ok)
            } else {
                drop(guard);
                let text = if json {
                    serde_json::to_string_pretty(&serde_json::json!({ "recording": false }))
                        .unwrap()
                        + "\n"
                } else {
                    "recording=false\n".to_string()
                };
                (text, String::new(), ExitCode::Ok)
            }
        }

        RecordAction::Start {
            output,
            fps,
            max_secs,
            rect,
        } => {
            let fps = fps.clamp(1, 30);
            let max_secs = max_secs.clamp(1, 300);
            {
                let guard = slot.lock().unwrap();
                if guard.is_some() {
                    return (
                        format_error(
                            json,
                            ExitCode::Error,
                            "已有正在进行的录屏会话，请先执行 harkdive record stop",
                        ),
                        String::new(),
                        ExitCode::Error,
                    );
                }
            }
            if resolve_ffmpeg_binary().is_none() {
                return (
                    format_error(json, ExitCode::Error, "未找到 ffmpeg，无法合成 MP4 视频"),
                    String::new(),
                    ExitCode::Error,
                );
            }

            let temp_dir = std::env::temp_dir().join(format!(
                "harkdive-rec-{}-{}",
                std::process::id(),
                chrono::Utc::now().timestamp_millis()
            ));
            if let Err(e) = fs::create_dir_all(&temp_dir) {
                return (
                    format_error(
                        json,
                        ExitCode::Error,
                        &format!("创建临时帧目录失败: {e}"),
                    ),
                    String::new(),
                    ExitCode::Error,
                );
            }

            // 先试抓首帧，立即检验屏幕录制权限与区域参数是否合法
            let first_name = "frame_00000.jpg".to_string();
            let first_path = temp_dir.join(&first_name);
            if let Err(e) = capture_record_frame(rect.as_deref(), &first_path) {
                let _ = fs::remove_dir_all(&temp_dir);
                return (
                    format_error(json, ExitCode::PermissionDenied, &e.to_string()),
                    String::new(),
                    ExitCode::PermissionDenied,
                );
            }

            let stop_flag = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop_flag);
            let dir_bg = temp_dir.clone();
            let rect_bg = rect.clone();
            let started_at = Instant::now();
            let interval = std::time::Duration::from_millis((1000 / fps) as u64);
            let max_dur = std::time::Duration::from_secs(max_secs);

            let join_handle = std::thread::spawn(move || {
                let t0 = Instant::now();
                let mut frames = vec![(first_name, 0.0f64)];
                let mut idx: usize = 1;
                while !stop_bg.load(Ordering::SeqCst) && t0.elapsed() < max_dur {
                    let tick_start = Instant::now();
                    let elapsed_before = t0.elapsed().as_secs_f64();
                    let fname = format!("frame_{idx:05}.jpg");
                    let fpath = dir_bg.join(&fname);
                    if capture_record_frame(rect_bg.as_deref(), &fpath).is_ok() {
                        frames.push((fname, elapsed_before));
                        idx += 1;
                    }
                    let spent = tick_start.elapsed();
                    if spent < interval {
                        let mut remain = interval - spent;
                        let step = std::time::Duration::from_millis(10);
                        while remain > std::time::Duration::ZERO
                            && !stop_bg.load(Ordering::SeqCst)
                        {
                            let s = remain.min(step);
                            std::thread::sleep(s);
                            remain = remain.saturating_sub(s);
                        }
                    }
                }
                RecorderResult {
                    temp_dir: dir_bg,
                    frames,
                    elapsed_ms: t0.elapsed().as_millis() as u64,
                }
            });

            let out_str = output.to_string_lossy().into_owned();
            {
                let mut guard = slot.lock().unwrap();
                *guard = Some(ActiveRecorder {
                    output,
                    fps,
                    started_at,
                    stop_flag,
                    join_handle,
                });
            }

            let text = if json {
                serde_json::to_string_pretty(&serde_json::json!({
                    "status": "recording",
                    "output": out_str,
                    "fps": fps,
                    "max_secs": max_secs
                }))
                .unwrap()
                    + "\n"
            } else {
                format!("已开始屏幕录制 -> {out_str} (fps={fps}, max_secs={max_secs})\n")
            };
            (text, String::new(), ExitCode::Ok)
        }

        RecordAction::Stop => {
            let active_opt = {
                let mut guard = slot.lock().unwrap();
                guard.take()
            };
            let Some(active) = active_opt else {
                return (
                    format_error(json, ExitCode::Error, "当前没有正在进行的录屏会话"),
                    String::new(),
                    ExitCode::Error,
                );
            };
            active.stop_flag.store(true, Ordering::SeqCst);
            let encode_res = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
                let rec = active
                    .join_handle
                    .join()
                    .map_err(|_| "录屏抓帧线程异常退出".to_string())?;
                if rec.frames.is_empty() {
                    let _ = fs::remove_dir_all(&rec.temp_dir);
                    return Err("未采集到任何有效视频帧".to_string());
                }
                let ffmpeg = resolve_ffmpeg_binary()
                    .ok_or_else(|| "未找到 ffmpeg 可执行文件".to_string())?;
                if let Some(parent) = active.output.parent() {
                    if !parent.as_os_str().is_empty() {
                        let _ = fs::create_dir_all(parent);
                    }
                }

                let total_secs = (rec.elapsed_ms as f64 / 1000.0).max(0.1);
                let mut concat_body = String::from("ffconcat version 1.0\n");
                for i in 0..rec.frames.len() {
                    let (ref fname, ts) = rec.frames[i];
                    let next_ts = if i + 1 < rec.frames.len() {
                        rec.frames[i + 1].1
                    } else {
                        total_secs.max(ts + 0.12)
                    };
                    let dur = (next_ts - ts).max(0.02);
                    concat_body.push_str(&format!("file '{fname}'\nduration {dur:.4}\n"));
                }
                if let Some((ref last_name, _)) = rec.frames.last() {
                    concat_body.push_str(&format!("file '{last_name}'\n"));
                }
                let concat_path = rec.temp_dir.join("concat.txt");
                fs::write(&concat_path, concat_body)
                    .map_err(|e| format!("写入 concat 清单失败: {e}"))?;

                let vf = "fps=24,scale=trunc(iw/2)*2:trunc(ih/2)*2";
                let out = std::process::Command::new(ffmpeg)
                    .args(["-y", "-f", "concat", "-safe", "0", "-i"])
                    .arg(&concat_path)
                    .args([
                        "-vf",
                        vf,
                        "-c:v",
                        "libx264",
                        "-preset",
                        "fast",
                        "-crf",
                        "20",
                        "-pix_fmt",
                        "yuv420p",
                        "-movflags",
                        "+faststart",
                    ])
                    .arg(&active.output)
                    .output()
                    .map_err(|e| format!("调用 ffmpeg 失败: {e}"))?;
                let frame_count = rec.frames.len();
                let elapsed_ms = rec.elapsed_ms;
                let _ = fs::remove_dir_all(&rec.temp_dir);
                if !out.status.success() {
                    let err = String::from_utf8_lossy(&out.stderr);
                    return Err(format!("ffmpeg 编码失败: {}", err.trim()));
                }
                let bytes = fs::metadata(&active.output).map(|m| m.len()).unwrap_or(0);
                Ok(serde_json::json!({
                    "status": "saved",
                    "output": active.output.to_string_lossy(),
                    "frames": frame_count,
                    "duration_ms": elapsed_ms,
                    "bytes": bytes
                }))
            })
            .await;

            match encode_res {
                Ok(Ok(val)) => {
                    let text = if json {
                        serde_json::to_string_pretty(&val).unwrap() + "\n"
                    } else {
                        format!(
                            "录屏已保存: {} (frames={}, duration={}ms, bytes={})\n",
                            val["output"].as_str().unwrap_or("-"),
                            val["frames"].as_u64().unwrap_or(0),
                            val["duration_ms"].as_u64().unwrap_or(0),
                            val["bytes"].as_u64().unwrap_or(0)
                        )
                    };
                    (text, String::new(), ExitCode::Ok)
                }
                Ok(Err(msg)) => (
                    format_error(json, ExitCode::Error, &msg),
                    String::new(),
                    ExitCode::Error,
                ),
                Err(e) => (
                    format_error(json, ExitCode::Error, &format!("编码任务异常: {e}")),
                    String::new(),
                    ExitCode::Error,
                ),
            }
        }
    }
}

fn emit_output(out_path: Option<&Path>, text: &str) {
    if let Some(p) = out_path {
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = fs::create_dir_all(parent);
            }
        }
        if fs::write(p, text).is_ok() {
            return;
        }
    }
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(text.as_bytes());
    let _ = stdout.flush();
}

fn finish(
    out_path: Option<&Path>,
    exit_file: Option<&Path>,
    stdout_text: &str,
    stderr_text: &str,
    code: ExitCode,
) -> ! {
    emit_output(out_path, stdout_text);
    if !stderr_text.is_empty() {
        let mut stderr = std::io::stderr().lock();
        let _ = stderr.write_all(stderr_text.as_bytes());
        let _ = stderr.flush();
    }
    if let Some(ef) = exit_file {
        let _ = fs::write(ef, format!("{}\n", code.as_i32()));
    }
    std::process::exit(code.as_i32());
}

fn exit_code_from_i32(raw: i32) -> ExitCode {
    match raw {
        0 => ExitCode::Ok,
        2 => ExitCode::PermissionDenied,
        3 => ExitCode::ScreenLocked,
        4 => ExitCode::UserActive,
        5 => ExitCode::SafetyAbort,
        _ => ExitCode::Error,
    }
}

async fn build_doctor_report(
    cfg_path: &Path,
    runtime: &RuntimeContext,
) -> Result<DoctorReport, HarkError> {
    let (cfg, config_exists) = load_config(cfg_path)?;
    let ax_trusted = state::check_accessibility();
    let screen_recording = state::check_screen_recording();
    let sess = state::session_state();
    let idle_seconds = state::idle_seconds();
    let front = state::frontmost_window();

    let codex_path = find_cli_in_path("codex");
    let claude_path = find_cli_in_path("claude");
    let agy_path = find_cli_in_path("agy");

    let mut providers = Vec::new();
    for (name, pcfg) in &cfg.providers {
        let (has_credential, available, note) = match pcfg.kind {
            ProviderKind::CodexCli => {
                let found = pcfg
                    .cli_path
                    .as_deref()
                    .map(Path::new)
                    .map(|p| p.is_file())
                    .unwrap_or_else(|| codex_path.is_some());
                (
                    found,
                    found,
                    if found {
                        Some("使用本机 codex CLI 账号".to_string())
                    } else {
                        Some("未找到 codex 可执行文件".to_string())
                    },
                )
            }
            ProviderKind::ClaudeCli => {
                let resolved_path = pcfg
                    .cli_path
                    .as_deref()
                    .map(PathBuf::from)
                    .filter(|p| p.is_file())
                    .or_else(|| claude_path.clone());
                match resolved_path {
                    Some(path) => {
                        if probe_claude_cli_authenticated(&path) {
                            (
                                true,
                                true,
                                Some("使用本机 claude CLI 账号".to_string()),
                            )
                        } else {
                            (
                                false,
                                false,
                                Some(
                                    "检测到 claude CLI 但未登录或登录已过期（请运行 claude auth login）"
                                        .to_string(),
                                ),
                            )
                        }
                    }
                    None => (false, false, Some("未找到 claude 可执行文件".to_string())),
                }
            }
            ProviderKind::AgyCli => {
                let found = pcfg
                    .cli_path
                    .as_deref()
                    .map(Path::new)
                    .map(|p| p.is_file())
                    .unwrap_or_else(|| agy_path.is_some());
                (
                    found,
                    found,
                    if found {
                        Some("使用本机 agy CLI 账号".to_string())
                    } else {
                        Some("未找到 agy 可执行文件".to_string())
                    },
                )
            }
            ProviderKind::Openai => {
                let has_key = pcfg.resolve_api_key().is_some();
                let is_local = pcfg
                    .base_url
                    .as_deref()
                    .map(|u| u.contains("127.0.0.1") || u.contains("localhost"))
                    .unwrap_or(false);
                (
                    has_key,
                    has_key || is_local,
                    if has_key {
                        None
                    } else if is_local {
                        Some("本地端点无 Key 模式".to_string())
                    } else {
                        Some("缺少 API Key".to_string())
                    },
                )
            }
            ProviderKind::Anthropic | ProviderKind::Gemini => {
                let has_key = pcfg.resolve_api_key().is_some();
                (
                    has_key,
                    has_key,
                    if has_key {
                        None
                    } else {
                        Some("缺少 API Key".to_string())
                    },
                )
            }
        };
        providers.push(ProviderStatus {
            name: name.clone(),
            kind: pcfg.kind.as_str().to_string(),
            model: pcfg.model.clone(),
            base_url: pcfg.base_url.clone(),
            has_credential,
            available,
            note,
        });
    }

    let mut missing = Vec::new();
    if !ax_trusted {
        missing.push("Accessibility（辅助功能）权限未授予".to_string());
    }
    if !screen_recording {
        missing.push("Screen Recording（屏幕录制）权限未授予".to_string());
    }
    if sess.screen_locked {
        missing.push("当前处于锁屏状态".to_string());
    }
    if !sess.on_console {
        missing.push("当前不在控制台图形会话".to_string());
    }

    let sock_path = runtime
        .socket_path
        .clone()
        .unwrap_or_else(|| resolve_socket_path(None));
    let (daemon_running, warm_codex_ready, warm_agy_ready) = if runtime.via_daemon {
        let warm_codex = runtime
            .codex_pool
            .as_ref()
            .map(|p| p.is_ready())
            .unwrap_or(false);
        let warm_agy = runtime
            .agy_pool
            .as_ref()
            .map(|p| p.is_ready())
            .unwrap_or(false);
        (true, warm_codex, warm_agy)
    } else {
        (probe_socket_alive(&sock_path).await, false, false)
    };

    let ready = missing.is_empty();
    Ok(DoctorReport {
        os_version: state::os_version(),
        ax_trusted,
        screen_recording,
        screen_locked: sess.screen_locked,
        on_console: sess.on_console,
        idle_seconds,
        frontmost_app: front.as_ref().map(|w| w.owner_name.clone()),
        frontmost_window: front.as_ref().map(|w| w.title.clone()),
        config_path: cfg_path.to_string_lossy().into_owned(),
        config_exists,
        providers,
        local_clis: LocalCliStatus {
            codex: LocalCliEntry {
                found: codex_path.is_some(),
                path: codex_path.map(|p| p.to_string_lossy().into_owned()),
            },
            claude: LocalCliEntry {
                found: claude_path.is_some(),
                path: claude_path.map(|p| p.to_string_lossy().into_owned()),
            },
            agy: LocalCliEntry {
                found: agy_path.is_some(),
                path: agy_path.map(|p| p.to_string_lossy().into_owned()),
            },
        },
        daemon_running,
        warm_codex_ready,
        warm_agy_ready,
        daemon_socket: Some(sock_path.to_string_lossy().into_owned()),
        ready,
        missing,
    })
}

fn format_doctor_human(r: &DoctorReport) -> String {
    let flag = |ok: bool| if ok { "OK" } else { "MISSING" };
    let mut lines = vec![
        format!("HarkDive 诊断报告 (macOS {})", r.os_version),
        format!("  Accessibility 权限 : {}", flag(r.ax_trusted)),
        format!("  Screen Recording   : {}", flag(r.screen_recording)),
        format!(
            "  会话状态           : locked={}, on_console={}",
            r.screen_locked, r.on_console
        ),
        format!("  键鼠空闲           : {:.2}s", r.idle_seconds),
        format!(
            "  前台窗口           : {} | {}",
            r.frontmost_app.as_deref().unwrap_or("(无)"),
            r.frontmost_window.as_deref().unwrap_or("")
        ),
        format!(
            "  配置文件           : {} ({})",
            r.config_path,
            if r.config_exists { "已存在" } else { "使用默认内存配置" }
        ),
        format!(
            "  本机 CLI           : codex={}, claude={}, agy={}",
            r.local_clis.codex.path.as_deref().unwrap_or("未找到"),
            r.local_clis.claude.path.as_deref().unwrap_or("未找到"),
            r.local_clis.agy.path.as_deref().unwrap_or("未找到")
        ),
        format!(
            "  守护服务           : running={}, warm_codex_ready={}, warm_agy_ready={}, socket={}",
            r.daemon_running,
            r.warm_codex_ready,
            r.warm_agy_ready,
            r.daemon_socket.as_deref().unwrap_or("-")
        ),
        "  已配置 Providers   :".to_string(),
    ];
    for p in &r.providers {
        lines.push(format!(
            "    - {} ({}) available={} note={}",
            p.name,
            p.kind,
            p.available,
            p.note.as_deref().unwrap_or("-")
        ));
    }
    if !r.missing.is_empty() {
        lines.push(format!("  缺失项: {}", r.missing.join("；")));
    }
    lines.push(format!("  就绪状态: {}", if r.ready { "READY" } else { "NOT READY" }));
    lines.join("\n") + "\n"
}

fn build_windows_report(windows: Vec<WindowInfo>) -> WindowsReport {
    let mut apps: Vec<String> = Vec::new();
    let mut summaries = Vec::with_capacity(windows.len());
    for w in windows {
        let app = w.owner_name.trim().to_string();
        if !app.is_empty() && !apps.iter().any(|existing| existing == &app) {
            apps.push(app.clone());
        }
        summaries.push(WindowSummary {
            id: w.id,
            app,
            title: w.title,
            bounds: w.bounds,
        });
    }
    WindowsReport {
        apps,
        windows: summaries,
    }
}

fn format_windows_human(report: &WindowsReport) -> String {
    let mut lines = vec![format!("活跃应用 ({}): {}", report.apps.len(), report.apps.join(", "))];
    for w in &report.windows {
        if w.title.is_empty() {
            lines.push(format!(
                "  [{}] {} ({:.0}x{:.0})",
                w.id, w.app, w.bounds.width, w.bounds.height
            ));
        } else {
            lines.push(format!(
                "  [{}] {} | {} ({:.0}x{:.0})",
                w.id, w.app, w.title, w.bounds.width, w.bounds.height
            ));
        }
    }
    lines.join("\n") + "\n"
}

fn load_actions_input(input: &str) -> Result<Vec<Action>, HarkError> {
    let path = Path::new(input);
    let raw = if path.is_file() {
        fs::read_to_string(path)
            .map_err(|e| HarkError::InvalidInput(format!("读取动作文件 {} 失败: {e}", path.display())))?
    } else {
        input.to_string()
    };
    let trimmed = raw.trim();
    if trimmed.starts_with('[') {
        serde_json::from_str::<Vec<Action>>(trimmed)
            .map_err(|e| HarkError::InvalidInput(format!("解析动作数组 JSON 失败: {e}")))
    } else {
        let batch = serde_json::from_str::<ActionBatch>(trimmed)
            .map_err(|e| HarkError::InvalidInput(format!("解析 ActionBatch JSON 失败: {e}")))?;
        Ok(batch.actions)
    }
}

fn format_error(json: bool, code: ExitCode, msg: &str) -> String {
    if json {
        serde_json::to_string_pretty(&serde_json::json!({
            "status": "error",
            "exit_code": code.as_i32(),
            "error": msg
        }))
        .unwrap_or_else(|_| format!("{{\"error\":\"{msg}\"}}\n"))
            + "\n"
    } else {
        format!("错误 [{}]: {msg}\n", code.as_i32())
    }
}

/// 核心 CLI 命令分发函数（直跑模式与 daemon 服务模式复用同一实现）。
async fn execute_cli(cli: Cli, runtime: &RuntimeContext) -> (String, String, ExitCode) {
    let cfg_path = resolve_config_path(cli.config.as_deref());

    match cli.command {
        Commands::Doctor => match build_doctor_report(&cfg_path, runtime).await {
            Ok(report) => {
                let text = if cli.json {
                    serde_json::to_string_pretty(&report).unwrap() + "\n"
                } else {
                    format_doctor_human(&report)
                };
                (text, String::new(), ExitCode::Ok)
            }
            Err(err) => {
                let code = err.exit_code();
                (
                    format_error(cli.json, code, &err.to_string()),
                    String::new(),
                    code,
                )
            }
        },

        Commands::Config { action } => match action {
            ConfigAction::Init { force } => match init_default_config(&cfg_path, force) {
                Ok(()) => {
                    let msg = if cli.json {
                        serde_json::to_string_pretty(&serde_json::json!({
                            "status": "ok",
                            "config_path": cfg_path.to_string_lossy(),
                            "mode": "0600"
                        }))
                        .unwrap()
                            + "\n"
                    } else {
                        format!("已生成配置文件（权限 0600）: {}\n", cfg_path.display())
                    };
                    (msg, String::new(), ExitCode::Ok)
                }
                Err(err) => {
                    let code = err.exit_code();
                    (
                        format_error(cli.json, code, &err.to_string()),
                        String::new(),
                        code,
                    )
                }
            },
        },

        Commands::Snapshot {
            app,
            screen,
            save_image,
            som,
            max_depth,
        } => {
            let need_img = save_image.is_some() || som.is_some();
            match DefaultObserver::observe_full(app.as_deref(), screen, max_depth, need_img) {
                Ok(obs) => {
                    if let Some(ref p) = save_image {
                        if let Some(ref bytes) = obs.image_jpeg {
                            let _ = fs::write(p, bytes);
                        }
                    }
                    if let Some(ref p) = som {
                        if let Some(ref bytes) = obs.som_jpeg {
                            let _ = fs::write(p, bytes);
                        }
                    }
                    let text = if cli.json {
                        serde_json::to_string_pretty(&obs).unwrap() + "\n"
                    } else {
                        let header = format!(
                            "窗口: {} | {} (region={:.0}x{:.0} @ {:.0},{:.0}) elements={}\n",
                            obs.app_name.as_deref().unwrap_or("(全屏)"),
                            obs.window_title.as_deref().unwrap_or(""),
                            obs.region.width,
                            obs.region.height,
                            obs.region.x,
                            obs.region.y,
                            obs.elements.len()
                        );
                        format!(
                            "{header}{}\n",
                            ax::format_elements_for_prompt(&obs.elements, 150)
                        )
                    };
                    (text, String::new(), ExitCode::Ok)
                }
                Err(err) => {
                    let code = err.exit_code();
                    (
                        format_error(cli.json, code, &err.to_string()),
                        String::new(),
                        code,
                    )
                }
            }
        }

        Commands::Exec {
            app,
            assert_window,
            human,
            instant,
            idle,
            dry_run,
            actions,
        } => {
            let start = Instant::now();
            let (cfg, _) = match load_config(&cfg_path) {
                Ok(c) => c,
                Err(err) => {
                    let code = err.exit_code();
                    return (
                        format_error(cli.json, code, &err.to_string()),
                        String::new(),
                        code,
                    );
                }
            };
            let secrets = cfg.all_secrets();
            let action_list = match load_actions_input(&actions) {
                Ok(list) => list,
                Err(err) => {
                    let code = err.exit_code();
                    return (
                        format_error(cli.json, code, &redact_secrets(&err.to_string(), &secrets)),
                        String::new(),
                        code,
                    );
                }
            };

            let human_mode = if human {
                true
            } else if instant {
                false
            } else {
                cfg.human_mode
            };

            if !dry_run {
                let observer = DefaultObserver::default();
                if let Err(err) = observer.preflight_check(idle.unwrap_or(cfg.idle_threshold_secs)) {
                    let code = err.exit_code();
                    return (
                        format_error(cli.json, code, &redact_secrets(&err.to_string(), &secrets)),
                        String::new(),
                        code,
                    );
                }
            }

            let obs = if dry_run {
                empty_observation()
            } else {
                DefaultObserver::observe_full(app.as_deref(), false, 8, false)
                    .unwrap_or_else(|_| empty_observation())
            };

            let mut logs = Vec::new();
            let input = PlatformInput {
                cancel_flag: runtime.cancel_flag.clone(),
            };
            let opts = ExecOptions {
                app_filter: app.as_deref(),
                assert_window: assert_window.as_deref(),
                human_mode,
                dry_run,
            };
            let outcome = execute_batch(
                &action_list,
                &obs,
                &input,
                &opts,
                default_window_checker,
                &mut logs,
            );

            let (res, code) = match outcome {
                Ok(BatchOutcome::Done { answer }) => (
                    ExecResult {
                        status: if dry_run {
                            RunStatus::DryRun
                        } else {
                            RunStatus::Done
                        },
                        exit_code: ExitCode::Ok.as_i32(),
                        dry_run,
                        total_elapsed_ms: start.elapsed().as_millis() as u64,
                        answer: Some(redact_secrets(&answer, &secrets)),
                        error: None,
                        logs,
                    },
                    ExitCode::Ok,
                ),
                Ok(BatchOutcome::Continue) => (
                    ExecResult {
                        status: if dry_run {
                            RunStatus::DryRun
                        } else {
                            RunStatus::Done
                        },
                        exit_code: ExitCode::Ok.as_i32(),
                        dry_run,
                        total_elapsed_ms: start.elapsed().as_millis() as u64,
                        answer: None,
                        error: None,
                        logs,
                    },
                    ExitCode::Ok,
                ),
                Ok(BatchOutcome::Failed { reason }) => (
                    ExecResult {
                        status: RunStatus::Failed,
                        exit_code: ExitCode::Error.as_i32(),
                        dry_run,
                        total_elapsed_ms: start.elapsed().as_millis() as u64,
                        answer: None,
                        error: Some(redact_secrets(&reason, &secrets)),
                        logs,
                    },
                    ExitCode::Error,
                ),
                Err(err) => {
                    let c = err.exit_code();
                    (
                        ExecResult {
                            status: RunStatus::Aborted,
                            exit_code: c.as_i32(),
                            dry_run,
                            total_elapsed_ms: start.elapsed().as_millis() as u64,
                            answer: None,
                            error: Some(redact_secrets(&err.to_string(), &secrets)),
                            logs,
                        },
                        c,
                    )
                }
            };

            let text = if cli.json {
                serde_json::to_string_pretty(&res).unwrap() + "\n"
            } else {
                let mut lines: Vec<String> =
                    res.logs.iter().map(|l| format!("  - {}", l.resolved)).collect();
                if let Some(ref e) = res.error {
                    lines.push(format!("错误: {e}"));
                }
                format!(
                    "status={:?} exit_code={}\n{}\n",
                    res.status,
                    res.exit_code,
                    lines.join("\n")
                )
            };
            (text, String::new(), code)
        }

        Commands::Run {
            task,
            app,
            assert_window,
            screen,
            provider,
            fast_provider,
            dual_agent,
            no_fast,
            model,
            effort,
            max_steps,
            max_depth,
            human,
            instant,
            idle,
            dry_run,
            save_trace,
            stream,
        } => {
            let (cfg, _) = match load_config(&cfg_path) {
                Ok(c) => c,
                Err(err) => {
                    let code = err.exit_code();
                    return (
                        format_error(cli.json, code, &err.to_string()),
                        String::new(),
                        code,
                    );
                }
            };
            let secrets = cfg.all_secrets();

            // 同一轮 run 内主/快两档 Provider 各自拥有独立任务级会话，跨任务与主快之间严格隔离
            let task_thread_id: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
            let fast_task_thread_id: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
            let mut used_warm_codex = false;
            let task_agy_session: Arc<Mutex<AgyTaskSession>> =
                Arc::new(Mutex::new(AgyTaskSession::default()));
            let fast_task_agy_session: Arc<Mutex<AgyTaskSession>> =
                Arc::new(Mutex::new(AgyTaskSession::default()));
            let mut used_warm_agy = false;

            let primary_name = provider.as_deref().unwrap_or(&cfg.default_provider);
            let primary_cfg_orig = match cfg.get_provider(primary_name) {
                Ok(p) => p,
                Err(err) => {
                    let code = err.exit_code();
                    return (
                        format_error(cli.json, code, &redact_secrets(&err.to_string(), &secrets)),
                        String::new(),
                        code,
                    );
                }
            };
            let clean_effort = effort
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());

            // 仅对 CodexCli / ClaudeCli 克隆覆盖 reasoning_effort；
            // AgyCli 通过模型 ID 后缀表达档位，严禁向其 reasoning_effort 注入冲突值。
            let mut primary_cfg_owned = primary_cfg_orig.clone();
            let resolved_agy_model: Option<String> = if primary_cfg_orig.kind == ProviderKind::AgyCli
            {
                let base_or_full = model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or(primary_cfg_orig.model.as_deref());
                base_or_full.map(|raw_m| {
                    let agy_raw = runtime
                        .agy_pool
                        .as_ref()
                        .map(|p| p.cached_models())
                        .filter(|v| !v.is_empty())
                        .unwrap_or_else(default_agy_raw_models);
                    let grouped = group_agy_models(&agy_raw, primary_name, true);
                    let (base, existing_suf) = strip_agy_effort_suffix(raw_m);
                    let matched_item = grouped.iter().find(|i| i.model.as_deref() == Some(base));
                    let supported = matched_item
                        .map(|i| i.efforts.as_slice())
                        .unwrap_or(&[]);
                    let effective_effort = clean_effort.or_else(|| {
                        if existing_suf.is_none() && !supported.is_empty() {
                            matched_item
                                .and_then(|i| i.default_effort.as_deref())
                                .or(Some("medium"))
                        } else {
                            None
                        }
                    });
                    if effective_effort.is_none() {
                        return raw_m.to_string();
                    }
                    resolve_agy_model_with_effort(raw_m, effective_effort, supported)
                })
            } else {
                if let Some(eff) = clean_effort {
                    if matches!(
                        primary_cfg_orig.kind,
                        ProviderKind::CodexCli | ProviderKind::ClaudeCli
                    ) {
                        primary_cfg_owned.reasoning_effort = Some(eff.to_string());
                    }
                }
                None
            };
            let primary_cfg = &primary_cfg_owned;
            let primary_model_override = if primary_cfg.kind == ProviderKind::AgyCli {
                resolved_agy_model.as_deref()
            } else {
                model.as_deref()
            };

            let primary_prov: Arc<dyn ModelProvider> = match primary_cfg.kind {
                ProviderKind::CodexCli if runtime.codex_pool.is_some() => {
                    used_warm_codex = true;
                    Arc::new(WarmCodexProvider::new(
                        primary_name,
                        primary_cfg,
                        primary_model_override,
                        Arc::clone(runtime.codex_pool.as_ref().unwrap()),
                        Arc::clone(&task_thread_id),
                        secrets.clone(),
                    ))
                }
                ProviderKind::AgyCli if runtime.agy_pool.is_some() => {
                    used_warm_agy = true;
                    Arc::new(WarmAgyAcpProvider::new(
                        primary_name,
                        primary_cfg,
                        primary_model_override,
                        Arc::clone(runtime.agy_pool.as_ref().unwrap()),
                        Arc::clone(&task_agy_session),
                        secrets.clone(),
                    ))
                }
                _ => match build_provider(
                    primary_name,
                    primary_cfg,
                    primary_model_override,
                    secrets.clone(),
                ) {
                    Ok(p) => p,
                    Err(err) => {
                        let code = err.exit_code();
                        return (
                            format_error(
                                cli.json,
                                code,
                                &redact_secrets(&err.to_string(), &secrets),
                            ),
                            String::new(),
                            code,
                        );
                    }
                },
            };

            // 若用户显式用 --provider / --model / --effort 指定了特定模型且未显式指定 --fast-provider，
            // 则尊重用户选择不自动套用全局 default fast_provider，避免 Fast-First 劫持显式指定模型。
            let explicit_fast = fast_provider.is_some();
            let fast_name = if no_fast {
                None
            } else if explicit_fast {
                fast_provider.as_deref()
            } else if dual_agent {
                cfg.fast_provider.as_deref()
            } else if provider
                .as_deref()
                .map(|p| p != cfg.default_provider)
                .unwrap_or(false)
                || model.is_some()
                || effort.is_some()
            {
                None
            } else {
                cfg.fast_provider.as_deref()
            };
            let fast_prov: Option<Arc<dyn ModelProvider>> = match fast_name {
                Some(fn_name) if !fn_name.trim().is_empty() => {
                    let fcfg_opt = match cfg.get_provider(fn_name) {
                        Ok(p) => Some(p),
                        Err(_) if !explicit_fast => None,
                        Err(err) => {
                            let code = err.exit_code();
                            return (
                                format_error(
                                    cli.json,
                                    code,
                                    &redact_secrets(&err.to_string(), &secrets),
                                ),
                                String::new(),
                                code,
                            );
                        }
                    };
                    if let Some(fcfg) = fcfg_opt {
                        let cli_available = match fcfg.kind {
                            ProviderKind::CodexCli => {
                                runtime.codex_pool.as_ref().is_some_and(|p| p.is_ready())
                                    || fcfg
                                        .cli_path
                                        .as_deref()
                                        .is_some_and(|p| Path::new(p).is_file())
                                    || find_cli_in_path("codex").is_some()
                            }
                            ProviderKind::AgyCli => {
                                runtime.agy_pool.as_ref().is_some_and(|p| p.is_ready())
                                    || fcfg
                                        .cli_path
                                        .as_deref()
                                        .is_some_and(|p| Path::new(p).is_file())
                                    || find_cli_in_path("agy").is_some()
                            }
                            ProviderKind::ClaudeCli => {
                                fcfg.cli_path
                                    .as_deref()
                                    .is_some_and(|p| Path::new(p).is_file())
                                    || find_cli_in_path("claude").is_some()
                            }
                            _ => true,
                        };
                        if !cli_available && !explicit_fast {
                            None
                        } else {
                            match fcfg.kind {
                                ProviderKind::CodexCli if runtime.codex_pool.is_some() => {
                                    used_warm_codex = true;
                                    Some(Arc::new(WarmCodexProvider::new(
                                        fn_name,
                                        fcfg,
                                        None,
                                        Arc::clone(runtime.codex_pool.as_ref().unwrap()),
                                        Arc::clone(&fast_task_thread_id),
                                        secrets.clone(),
                                    )))
                                }
                                ProviderKind::AgyCli if runtime.agy_pool.is_some() => {
                                    used_warm_agy = true;
                                    Some(Arc::new(WarmAgyAcpProvider::new(
                                        fn_name,
                                        fcfg,
                                        None,
                                        Arc::clone(runtime.agy_pool.as_ref().unwrap()),
                                        Arc::clone(&fast_task_agy_session),
                                        secrets.clone(),
                                    )))
                                }
                                _ => match build_provider(fn_name, fcfg, None, secrets.clone()) {
                                    Ok(p) => Some(p),
                                    Err(_) if !explicit_fast => None,
                                    Err(err) => {
                                        let code = err.exit_code();
                                        return (
                                            format_error(
                                                cli.json,
                                                code,
                                                &redact_secrets(&err.to_string(), &secrets),
                                            ),
                                            String::new(),
                                            code,
                                        );
                                    }
                                },
                            }
                        }
                    } else {
                        None
                    }
                }
                _ => None,
            };

            let router = ProviderRouter::new(primary_prov, fast_prov);
            let human_mode = if human {
                true
            } else if instant {
                false
            } else {
                cfg.human_mode
            };
            let stream_buf: Arc<std::sync::Mutex<String>> =
                Arc::new(std::sync::Mutex::new(String::new()));
            let on_step: Option<harkdive::agent::loop_runner::StepCallback> =
                if stream || runtime.active_task.is_some() {
                    let via_daemon = runtime.via_daemon;
                    let buf = Arc::clone(&stream_buf);
                    let active_slot = runtime.active_task.clone();
                    Some(Arc::new(move |rec| {
                        if let Some(ref slot) = active_slot {
                            let thought_summary = {
                                let t = rec.thought.trim();
                                if !t.is_empty() {
                                    t.chars().take(60).collect::<String>()
                                } else {
                                    rec.actions
                                        .first()
                                        .and_then(|a| serde_json::to_value(a).ok())
                                        .and_then(|v| {
                                            v.get("type").and_then(|k| k.as_str()).map(String::from)
                                        })
                                        .unwrap_or_else(|| "执行动作".to_string())
                                }
                            };
                            let step_num = rec.step;
                            let step_tokens = rec.usage.as_ref().map(|u| u.total_tokens).unwrap_or(0);
                            let locked = match slot.try_lock() {
                                Ok(mut guard) => {
                                    if let Some(ref mut st) = *guard {
                                        st.current_step = step_num;
                                        st.last_thought = Some(thought_summary.clone());
                                        st.active_tokens = st.active_tokens.saturating_add(step_tokens);
                                    }
                                    true
                                }
                                Err(_) => false,
                            };
                            if !locked {
                                let slot_bg = Arc::clone(slot);
                                tokio::spawn(async move {
                                    let mut guard = slot_bg.lock().await;
                                    if let Some(ref mut st) = *guard {
                                        st.current_step = step_num;
                                        st.last_thought = Some(thought_summary);
                                        st.active_tokens = st.active_tokens.saturating_add(step_tokens);
                                    }
                                });
                            }
                        }

                        if stream {
                            let event = serde_json::json!({ "event": "step", "step": rec });
                            if let Ok(line) = serde_json::to_string(&event) {
                                if via_daemon {
                                    buf.lock().unwrap().push_str(&line);
                                    buf.lock().unwrap().push('\n');
                                } else {
                                    let mut stdout = std::io::stdout().lock();
                                    let _ = stdout.write_all(line.as_bytes());
                                    let _ = stdout.write_all(b"\n");
                                    let _ = stdout.flush();
                                }
                            }
                        }
                    }))
                } else {
                    None
                };

            let effective_max_steps =
                resolve_effective_max_steps(max_steps, cfg.max_steps, &task);
            let loop_cfg = LoopConfig {
                task,
                app_filter: app,
                assert_window,
                fullscreen: screen,
                max_steps: effective_max_steps,
                max_depth,
                human_mode,
                idle_threshold_secs: idle.unwrap_or(cfg.idle_threshold_secs),
                dry_run,
                frame_diff_threshold: cfg.frame_diff_threshold,
                frame_settle_max_ms: cfg.frame_settle_max_ms,
                frame_settle_interval_ms: cfg.frame_settle_interval_ms,
                save_trace,
                secrets,
                cancel_flag: runtime.cancel_flag.clone(),
                on_step,
            };
            let on_progress: Option<ProgressCallback> = runtime.active_task.as_ref().map(|slot| {
                let slot = Arc::clone(slot);
                Arc::new(move |step_num: usize, msg: &str| {
                    let summary: String = msg.trim().chars().take(60).collect();
                    if summary.is_empty() {
                        return;
                    }
                    if let Ok(mut guard) = slot.try_lock() {
                        if let Some(ref mut st) = *guard {
                            st.current_step = step_num;
                            st.last_thought = Some(summary);
                        }
                    }
                }) as ProgressCallback
            });
            let observer = DefaultObserver::default();
            let input = PlatformInput {
                cancel_flag: runtime.cancel_flag.clone(),
            };
            let res =
                run_loop_with_progress(&loop_cfg, &router, &observer, &input, on_progress.as_ref())
                    .await;

            // 本次 run 结束后后台提前预热下一条干净隔离 thread / session
            if used_warm_codex {
                if let Some(ref pool) = runtime.codex_pool {
                    let pool_bg = Arc::clone(pool);
                    tokio::spawn(async move {
                        let _ = pool_bg.warm_up().await;
                    });
                }
            }
            if used_warm_agy {
                if let Some(ref pool) = runtime.agy_pool {
                    pool.prewarm_async();
                }
            }

            let code = exit_code_from_i32(res.exit_code);
            let text = if stream {
                let mut out = if runtime.via_daemon {
                    stream_buf.lock().unwrap().clone()
                } else {
                    String::new()
                };
                if let Ok(line) =
                    serde_json::to_string(&serde_json::json!({ "event": "result", "result": res }))
                {
                    out.push_str(&line);
                    out.push('\n');
                }
                out
            } else if cli.json {
                serde_json::to_string_pretty(&res).unwrap() + "\n"
            } else {
                let mut out = format!(
                    "status={:?} exit_code={} steps={} elapsed={}ms answer={} error={}\n",
                    res.status,
                    res.exit_code,
                    res.steps_taken,
                    res.total_elapsed_ms,
                    res.answer.as_deref().unwrap_or("-"),
                    res.error.as_deref().unwrap_or("-")
                );
                if let Some(ref u) = res.total_usage {
                    out.push_str(&format!(
                        "tokens: total={} (in={}, out={}, thought={}, cached={})\n",
                        u.total_tokens,
                        u.input_tokens,
                        u.output_tokens,
                        u.reasoning_tokens,
                        u.cached_tokens
                    ));
                }
                out
            };
            (text, String::new(), code)
        }

        Commands::Windows => {
            let report = build_windows_report(state::list_windows(true));
            let text = if cli.json {
                serde_json::to_string_pretty(&report).unwrap() + "\n"
            } else {
                format_windows_human(&report)
            };
            (text, String::new(), ExitCode::Ok)
        }

        Commands::Models => {
            let (cfg, _) = match load_config(&cfg_path) {
                Ok(c) => c,
                Err(err) => {
                    let code = err.exit_code();
                    return (
                        format_error(cli.json, code, &err.to_string()),
                        String::new(),
                        code,
                    );
                }
            };
            let agy_cached = runtime
                .agy_pool
                .as_ref()
                .map(|p| p.cached_models())
                .unwrap_or_default();
            let agy_avail = find_cli_in_path("agy").is_some()
                || runtime
                    .agy_pool
                    .as_ref()
                    .map(|p| p.is_ready())
                    .unwrap_or(false);
            let codex_avail = find_cli_in_path("codex").is_some()
                || runtime
                    .codex_pool
                    .as_ref()
                    .map(|p| p.is_ready())
                    .unwrap_or(false);
            let claude_avail = find_cli_in_path("claude")
                .map(|p| probe_claude_cli_authenticated(&p))
                .unwrap_or(false);
            let report =
                build_models_catalog_live(&cfg, agy_cached, agy_avail, codex_avail, claude_avail);
            let text = if cli.json {
                serde_json::to_string_pretty(&report).unwrap() + "\n"
            } else {
                format_models_catalog_human(&report)
            };
            (text, String::new(), ExitCode::Ok)
        }

        Commands::Daemon { action } => handle_daemon_action(action, cli.json, runtime).await,

        Commands::Record { action } => handle_record_action(action, cli.json, runtime).await,

        Commands::Mcp { .. } => (
            format_error(cli.json, ExitCode::Error, "不能在 daemon 内部嵌套调用 mcp"),
            String::new(),
            ExitCode::Error,
        ),

        Commands::Serve { .. } => (
            format_error(cli.json, ExitCode::Error, "不能在 daemon 内部嵌套调用 serve"),
            String::new(),
            ExitCode::Error,
        ),
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut sigterm) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = sigterm.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[tokio::main]
async fn main() {
    #[cfg(target_os = "windows")]
    harkdive::windows::state::ensure_dpi_aware();

    // 若显式指定 --client-only，剥离该标志后将原始参数直接转发至本地 daemon
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if raw_args.iter().any(|a| a == "--client-only") {
        let forward_args: Vec<String> = raw_args
            .into_iter()
            .filter(|a| a != "--client-only")
            .collect();
        let sock = resolve_socket_path(None);
        match try_send_request(&sock, forward_args).await {
            Ok(resp) => {
                if !resp.stdout.is_empty() {
                    let mut stdout = std::io::stdout().lock();
                    let _ = stdout.write_all(resp.stdout.as_bytes());
                    let _ = stdout.flush();
                }
                if !resp.stderr.is_empty() {
                    let mut stderr = std::io::stderr().lock();
                    let _ = stderr.write_all(resp.stderr.as_bytes());
                    let _ = stderr.flush();
                }
                std::process::exit(resp.exit_code);
            }
            Err(DaemonClientError::Unavailable(_)) => {
                std::process::exit(DAEMON_UNAVAILABLE_EXIT);
            }
            Err(DaemonClientError::Protocol(msg)) => {
                eprintln!("错误 [1]: daemon 通信异常: {msg}");
                std::process::exit(1);
            }
        }
    }

    let cli = Cli::parse();
    let out_path = cli.out.clone();
    let exit_file = cli.exit_file.clone();

    if let Commands::Mcp { socket } = cli.command {
        let sock_path = resolve_socket_path(socket.as_deref());
        if let Err(err) = mcp::run_stdio_server(sock_path).await {
            eprintln!("错误 [1]: harkdive mcp 异常: {err}");
            std::process::exit(1);
        }
        return;
    }

    if let Commands::Serve {
        socket,
        no_prewarm,
    } = cli.command
    {
        let sock_path = resolve_socket_path(socket.as_deref());
        let cfg_path = resolve_config_path(cli.config.as_deref());
        let loaded_cfg = load_config(&cfg_path).ok().map(|(cfg, _)| cfg);
        let (codex_cli_path, service_tier) = loaded_cfg
            .as_ref()
            .and_then(|cfg| {
                let p = cfg
                    .providers
                    .get("codex")
                    .or_else(|| cfg.providers.get("codex_fast"))?;
                if p.kind == ProviderKind::CodexCli {
                    Some((
                        p.cli_path.as_deref().map(PathBuf::from),
                        p.service_tier.clone().or_else(|| Some("fast".to_string())),
                    ))
                } else {
                    None
                }
            })
            .unwrap_or((None, Some("fast".to_string())));

        let agy_cli_path = loaded_cfg
            .as_ref()
            .and_then(|cfg| {
                cfg.providers
                    .values()
                    .find(|p| p.kind == ProviderKind::AgyCli)
                    .and_then(|p| p.cli_path.as_deref().map(PathBuf::from))
            })
            .or_else(|| find_cli_in_path("agy"));

        let pool = Arc::new(CodexAppServerPool::new(codex_cli_path, service_tier));
        if !no_prewarm {
            let pool_bg = Arc::clone(&pool);
            tokio::spawn(async move {
                let _ = pool_bg.warm_up().await;
            });
        }

        let agy_default_model = loaded_cfg.as_ref().and_then(|cfg| {
            cfg.providers
                .get(&cfg.default_provider)
                .filter(|p| p.kind == ProviderKind::AgyCli)
                .and_then(|p| p.model.clone())
                .or_else(|| {
                    cfg.providers
                        .values()
                        .find(|p| p.kind == ProviderKind::AgyCli)
                        .and_then(|p| p.model.clone())
                })
        });

        let agy_pool = agy_cli_path
            .map(|p| Arc::new(AgyAcpPool::with_default_model(Some(p), agy_default_model)));
        if !no_prewarm {
            if let Some(ref ap) = agy_pool {
                ap.prewarm_async();
            }
        }

        let desktop_lock = Arc::new(Mutex::new(()));
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let active_task = Arc::new(Mutex::new(None));
        let recorder = Arc::new(std::sync::Mutex::new(None));
        let runtime = RuntimeContext {
            codex_pool: Some(Arc::clone(&pool)),
            agy_pool: agy_pool.clone(),
            cancel_flag: Some(Arc::clone(&cancel_flag)),
            active_task: Some(Arc::clone(&active_task)),
            recorder: Some(Arc::clone(&recorder)),
            via_daemon: true,
            socket_path: Some(sock_path.clone()),
        };

        let log_dir = daemon_log_dir();
        const MAX_DAEMON_LOG_BYTES: u64 = 5 * 1024 * 1024;
        maybe_rotate_log_file(&log_dir.join("harkdive-daemon.stderr.log"), MAX_DAEMON_LOG_BYTES);
        maybe_rotate_log_file(&log_dir.join("harkdive-daemon.stdout.log"), MAX_DAEMON_LOG_BYTES);
        eprintln!(
            "[{}] HarkDive daemon 正在监听: {}",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
            sock_path.display()
        );
        let srv_res = run_server(
            &sock_path,
            move |req| {
                let rt = runtime.clone();
                let dlock = Arc::clone(&desktop_lock);
                async move {
                    let mut argv = Vec::with_capacity(req.args.len() + 1);
                    argv.push("harkdive".to_string());
                    argv.extend(req.args);
                    let parsed = match Cli::try_parse_from(argv) {
                        Ok(c) => c,
                        Err(e) => {
                            let is_help = e.exit_code() == 0;
                            let text = e.to_string();
                            let (stdout, stderr) = if is_help {
                                (text, String::new())
                            } else {
                                (String::new(), text)
                            };
                            return DaemonResponse {
                                exit_code: if is_help { 0 } else { 1 },
                                stdout,
                                stderr,
                            };
                        }
                    };
                    let needs_desktop = matches!(
                        parsed.command,
                        Commands::Snapshot { .. } | Commands::Exec { .. } | Commands::Run { .. }
                    );
                    let (stdout, stderr, code) = if needs_desktop {
                        let _guard = dlock.lock().await;
                        if matches!(parsed.command, Commands::Exec { .. } | Commands::Run { .. }) {
                            if let Some(ref cf) = rt.cancel_flag {
                                cf.store(false, Ordering::SeqCst);
                            }
                        }
                        let _active_guard = if let Some(ref slot) = rt.active_task {
                            let state = summarize_task(&parsed.command).map(|summary| ActiveTaskState {
                                summary,
                                current_step: 0,
                                last_thought: None,
                                active_tokens: 0,
                            });
                            *slot.lock().await = state;
                            Some(ActiveTaskGuard {
                                slot: Some(Arc::clone(slot)),
                            })
                        } else {
                            None
                        };
                        execute_cli(parsed, &rt).await
                    } else {
                        execute_cli(parsed, &rt).await
                    };
                    DaemonResponse {
                        exit_code: code.as_i32(),
                        stdout,
                        stderr,
                    }
                }
            },
            shutdown_signal(),
        )
        .await;

        pool.shutdown().await;
        if let Some(ref ap) = agy_pool {
            ap.shutdown().await;
        }
        match srv_res {
            Ok(()) => finish(out_path.as_deref(), exit_file.as_deref(), "", "", ExitCode::Ok),
            Err(err) => {
                let msg = format!("错误 [1]: {err}\n");
                finish(out_path.as_deref(), exit_file.as_deref(), "", &msg, ExitCode::Error);
            }
        }
    }

    let runtime = RuntimeContext::default();
    let (stdout, stderr, code) = execute_cli(cli, &runtime).await;
    finish(out_path.as_deref(), exit_file.as_deref(), &stdout, &stderr, code);
}

/// 便捷扩展方法供 `exec` 调用 `preflight`。
trait PreflightExt {
    fn preflight_check(&self, idle_threshold: f64) -> Result<(), HarkError>;
}

impl PreflightExt for DefaultObserver {
    fn preflight_check(&self, idle_threshold: f64) -> Result<(), HarkError> {
        use harkdive::agent::loop_runner::Observer;
        self.preflight(idle_threshold)
    }
}

/// 当日志文件大小超过 `max_bytes` 时，保留尾部约 2/5 字节（按 UTF-8 行边界对齐）写回，防止常驻服务日志无限膨胀。
fn maybe_rotate_log_file(path: &Path, max_bytes: u64) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    let len = meta.len();
    if len <= max_bytes || max_bytes == 0 {
        return;
    }
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let keep_bytes = ((max_bytes as usize) * 2 / 5).max(1);
    let mut start = bytes.len().saturating_sub(keep_bytes);
    if start > 0 {
        if let Some(rel_nl) = bytes[start..].iter().position(|&b| b == b'\n') {
            start += rel_nl + 1;
        } else {
            while start < bytes.len() && (bytes[start] & 0xC0) == 0x80 {
                start += 1;
            }
        }
    }
    let tail = &bytes[start..];
    let tmp_path = path.with_extension("log.rot.tmp");
    if std::fs::write(&tmp_path, tail).is_ok()
        && std::fs::rename(&tmp_path, path).is_err()
    {
        let _ = std::fs::write(path, tail);
        let _ = std::fs::remove_file(&tmp_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harkdive::types::Rect;

    #[test]
    fn test_maybe_rotate_log_file_trims_to_tail_on_line_boundary() {
        let tmp = std::env::temp_dir().join(format!(
            "harkdive-log-rot-{}.log",
            std::process::id()
        ));
        let mut content = String::new();
        for i in 0..400 {
            content.push_str(&format!("[2026-12-25] line-{i:04}-payload-text-中文\n"));
        }
        std::fs::write(&tmp, content.as_bytes()).unwrap();
        let orig_len = std::fs::metadata(&tmp).unwrap().len();
        assert!(orig_len > 2000);

        // 未超阈值时不改动
        maybe_rotate_log_file(&tmp, orig_len + 1024);
        assert_eq!(std::fs::metadata(&tmp).unwrap().len(), orig_len);

        // 超阈值（max_bytes=2000）时裁剪到尾部约 800 字节并按换行对齐
        maybe_rotate_log_file(&tmp, 2000);
        let after = std::fs::read_to_string(&tmp).expect("裁剪后必须为合法 UTF-8");
        assert!((after.len() as u64) <= 800);
        assert!(after.starts_with("[2026-12-25] line-"), "必须对齐到行首: {after:?}");
        assert!(after.ends_with("line-0399-payload-text-中文\n"));

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn test_build_windows_report_dedups_preserving_order() {
        let mk = |id, owner: &str, title: &str| WindowInfo {
            id,
            pid: id as i32,
            owner_name: owner.to_string(),
            title: title.to_string(),
            bounds: Rect::new(0.0, 0.0, 800.0, 600.0),
            layer: 0,
            is_on_screen: true,
        };
        let report = build_windows_report(vec![
            mk(1, "WeChat", "群聊"),
            mk(2, "Google Chrome", "文档"),
            mk(3, "WeChat", "图片预览"),
            mk(4, "Finder", "下载"),
            mk(5, "  ", "无主窗口"),
        ]);
        assert_eq!(report.apps, vec!["WeChat", "Google Chrome", "Finder"]);
        assert_eq!(report.windows.len(), 5);
        assert_eq!(report.windows[0].app, "WeChat");
    }

    #[test]
    fn test_resolve_effective_max_steps_expands_for_continuous_games() {
        assert_eq!(resolve_effective_max_steps(Some(12), 20, "玩一下2048的游戏"), 12);
        assert_eq!(resolve_effective_max_steps(None, 20, "打开计算器算 1+1"), 20);
        assert_eq!(resolve_effective_max_steps(None, 20, "你玩一下2048的游戏"), 60);
        assert_eq!(resolve_effective_max_steps(None, 20, "play 2048 until game over"), 60);
    }
}
