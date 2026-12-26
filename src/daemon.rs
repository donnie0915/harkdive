//! 本地守护服务与极速客户端（`harkdive serve`）。
//! - macOS / Unix：`0600` Unix Domain Socket。
//! - Windows：仅绑定 `127.0.0.1:0` 回环 TCP + 32 字节随机 Token（持久化于 `%LOCALAPPDATA%\harkdive\daemon.json`）。

use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
#[cfg(windows)]
use tokio::net::{TcpListener, TcpStream};

use crate::types::HarkError;

/// wrapper 收到此退出码时自动无感回退到冷启动路径。
pub const DAEMON_UNAVAILABLE_EXIT: i32 = 125;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonRequest {
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonResponse {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Windows 回环 TCP daemon 的本地发现元数据（存放在 `daemon.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonEndpoint {
    pub port: u16,
    pub token: String,
    pub pid: u32,
}

#[derive(Debug)]
pub enum DaemonClientError {
    Unavailable(String),
    Protocol(String),
}

/// 生成 32 字节（64 位十六进制）加密随机 Token（复用已有 `rand` 依赖，零新增 crate）。
pub fn generate_daemon_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    let mut hex = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// 常量时间 Token 校验，避免时序侧信道。
pub fn verify_daemon_token(expected: &str, provided: Option<&str>) -> bool {
    let Some(cand) = provided else {
        return false;
    };
    let a = expected.as_bytes();
    let b = cand.as_bytes();
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// 解析本地 daemon 通信端点路径：
/// - 显式传入 > `HARKDIVE_SOCKET`
/// - Unix 默认：`$HOME/.cache/harkdive/daemon.sock`（回退 `/tmp/harkdive-daemon.sock`）
/// - Windows 默认：`%LOCALAPPDATA%\harkdive\daemon.json`（回退 `%USERPROFILE%\.cache\harkdive\daemon.json`）
pub fn resolve_socket_path(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }
    if let Ok(val) = std::env::var("HARKDIVE_SOCKET") {
        if !val.trim().is_empty() {
            return PathBuf::from(val);
        }
    }
    #[cfg(windows)]
    {
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            if !local_app_data.trim().is_empty() {
                return PathBuf::from(local_app_data)
                    .join("harkdive")
                    .join("daemon.json");
            }
        }
        if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
            if !home.trim().is_empty() {
                return PathBuf::from(home)
                    .join(".cache")
                    .join("harkdive")
                    .join("daemon.json");
            }
        }
        std::env::temp_dir().join("harkdive-daemon.json")
    }
    #[cfg(not(windows))]
    {
        if let Ok(home) = std::env::var("HOME") {
            if !home.trim().is_empty() {
                return PathBuf::from(home)
                    .join(".cache")
                    .join("harkdive")
                    .join("daemon.sock");
            }
        }
        PathBuf::from("/tmp/harkdive-daemon.sock")
    }
}

/// 从 `daemon.json` 读取 Windows 回环端点配置。
#[cfg(any(windows, test))]
pub fn read_daemon_endpoint(path: &Path) -> Option<DaemonEndpoint> {
    let raw = fs::read_to_string(path).ok()?;
    let ep: DaemonEndpoint = serde_json::from_str(raw.trim()).ok()?;
    if ep.port == 0 || ep.token.trim().is_empty() {
        return None;
    }
    Some(ep)
}

/// 快速探活 daemon 是否在监听（超时 200ms）。
pub async fn probe_socket_alive(socket_path: &Path) -> bool {
    if !socket_path.exists() {
        return false;
    }
    #[cfg(unix)]
    {
        tokio::time::timeout(Duration::from_millis(200), UnixStream::connect(socket_path))
            .await
            .map(|res| res.is_ok())
            .unwrap_or(false)
    }
    #[cfg(windows)]
    {
        let Some(ep) = read_daemon_endpoint(socket_path) else {
            return false;
        };
        tokio::time::timeout(
            Duration::from_millis(200),
            TcpStream::connect(("127.0.0.1", ep.port)),
        )
        .await
        .map(|res| res.is_ok())
        .unwrap_or(false)
    }
}

/// 客户端向本地 daemon 发送单行 JSON 请求并读取单行 JSON 响应。
pub async fn try_send_request(
    socket_path: &Path,
    args: Vec<String>,
) -> Result<DaemonResponse, DaemonClientError> {
    if !socket_path.exists() {
        return Err(DaemonClientError::Unavailable(format!(
            "daemon 端点不存在: {}",
            socket_path.display()
        )));
    }

    #[cfg(unix)]
    {
        let stream =
            tokio::time::timeout(Duration::from_millis(500), UnixStream::connect(socket_path))
                .await
                .map_err(|_| {
                    DaemonClientError::Unavailable(format!(
                        "连接 daemon socket 超时: {}",
                        socket_path.display()
                    ))
                })?
                .map_err(|e| {
                    DaemonClientError::Unavailable(format!(
                        "连接 daemon socket 失败 ({}): {e}",
                        socket_path.display()
                    ))
                })?;

        let req = DaemonRequest { args, token: None };
        send_request_over_stream(stream, &req).await
    }

    #[cfg(windows)]
    {
        let ep = read_daemon_endpoint(socket_path).ok_or_else(|| {
            DaemonClientError::Unavailable(format!(
                "daemon 端点元数据无效: {}",
                socket_path.display()
            ))
        })?;
        let stream = tokio::time::timeout(
            Duration::from_millis(500),
            TcpStream::connect(("127.0.0.1", ep.port)),
        )
        .await
        .map_err(|_| {
            DaemonClientError::Unavailable(format!(
                "连接 daemon 回环端口 {} 超时",
                ep.port
            ))
        })?
        .map_err(|e| {
            DaemonClientError::Unavailable(format!(
                "连接 daemon 回环端口 {} 失败: {e}",
                ep.port
            ))
        })?;

        let req = DaemonRequest {
            args,
            token: Some(ep.token),
        };
        send_request_over_stream(stream, &req).await
    }
}

async fn send_request_over_stream<S>(
    mut stream: S,
    req: &DaemonRequest,
) -> Result<DaemonResponse, DaemonClientError>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let line = serde_json::to_string(req)
        .map_err(|e| DaemonClientError::Protocol(format!("序列化请求失败: {e}")))?
        + "\n";

    stream
        .write_all(line.as_bytes())
        .await
        .map_err(|e| DaemonClientError::Unavailable(format!("发送请求到 daemon 失败: {e}")))?;
    let _ = stream.shutdown().await;

    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    let n = reader
        .read_line(&mut resp_line)
        .await
        .map_err(|e| DaemonClientError::Protocol(format!("读取 daemon 响应失败: {e}")))?;
    if n == 0 || resp_line.trim().is_empty() {
        return Err(DaemonClientError::Protocol(
            "daemon 未返回任何响应数据".to_string(),
        ));
    }

    serde_json::from_str::<DaemonResponse>(resp_line.trim())
        .map_err(|e| DaemonClientError::Protocol(format!("解析 daemon 响应 JSON 失败: {e}")))
}

/// 启动本地守护服务；退出信号触发后清理 socket / `daemon.json`。
pub async fn run_server<F, Fut, S>(
    socket_path: &Path,
    handler: F,
    shutdown_sig: S,
) -> Result<(), HarkError>
where
    F: Fn(DaemonRequest) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = DaemonResponse> + Send + 'static,
    S: Future<Output = ()> + Send,
{
    if let Some(parent) = socket_path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::create_dir_all(parent).map_err(|e| {
                HarkError::System(format!("创建 daemon 目录 {} 失败: {e}", parent.display()))
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
    }

    if socket_path.exists() {
        if probe_socket_alive(socket_path).await {
            return Err(HarkError::System(format!(
                "已有活跃 daemon 正在监听: {}",
                socket_path.display()
            )));
        }
        // 清理僵尸残留端点文件
        let _ = fs::remove_file(socket_path);
    }

    let handler = Arc::new(handler);
    tokio::pin!(shutdown_sig);

    #[cfg(unix)]
    {
        let listener = UnixListener::bind(socket_path).map_err(|e| {
            HarkError::System(format!(
                "绑定 Unix Socket {} 失败: {e}",
                socket_path.display()
            ))
        })?;

        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600))
            .map_err(|e| HarkError::System(format!("设置 socket 权限 0600 失败: {e}")))?;

        loop {
            tokio::select! {
                _ = &mut shutdown_sig => {
                    break;
                }
                accepted = listener.accept() => {
                    let (stream, _) = match accepted {
                        Ok(pair) => pair,
                        Err(_) => continue,
                    };
                    let h = Arc::clone(&handler);
                    tokio::spawn(async move {
                        handle_stream(stream, None, h).await;
                    });
                }
            }
        }
    }

    #[cfg(windows)]
    {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| {
            HarkError::System(format!("绑定回环 TCP 端口失败: {e}"))
        })?;
        let port = listener
            .local_addr()
            .map_err(|e| HarkError::System(format!("读取监听端口失败: {e}")))?
            .port();
        let token = generate_daemon_token();
        let endpoint = DaemonEndpoint {
            port,
            token: token.clone(),
            pid: std::process::id(),
        };
        let content = serde_json::to_string_pretty(&endpoint)
            .map_err(|e| HarkError::System(format!("序列化 daemon.json 失败: {e}")))?;
        crate::config::write_private_file(socket_path, content.as_bytes())?;

        loop {
            tokio::select! {
                _ = &mut shutdown_sig => {
                    break;
                }
                accepted = listener.accept() => {
                    let (stream, _) = match accepted {
                        Ok(pair) => pair,
                        Err(_) => continue,
                    };
                    let h = Arc::clone(&handler);
                    let expected_tok = token.clone();
                    tokio::spawn(async move {
                        handle_stream(stream, Some(expected_tok), h).await;
                    });
                }
            }
        }
    }

    let _ = fs::remove_file(socket_path);
    Ok(())
}

async fn handle_stream<S, F, Fut>(stream: S, required_token: Option<String>, handler: Arc<F>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    F: Fn(DaemonRequest) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = DaemonResponse> + Send + 'static,
{
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    let resp = match reader.read_line(&mut line).await {
        Ok(n) if n > 0 => match serde_json::from_str::<DaemonRequest>(line.trim()) {
            Ok(req) => {
                if let Some(ref expected) = required_token {
                    if !verify_daemon_token(expected, req.token.as_deref()) {
                        DaemonResponse {
                            exit_code: 1,
                            stdout: String::new(),
                            stderr: "daemon 鉴权失败：token 无效或缺失\n".to_string(),
                        }
                    } else {
                        handler(req).await
                    }
                } else {
                    handler(req).await
                }
            }
            Err(e) => DaemonResponse {
                exit_code: 1,
                stdout: String::new(),
                stderr: format!("daemon 请求 JSON 无效: {e}\n"),
            },
        },
        _ => return,
    };
    if let Ok(encoded) = serde_json::to_string(&resp) {
        let out = format!("{encoded}\n");
        let _ = write_half.write_all(out.as_bytes()).await;
        let _ = write_half.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tokio::sync::oneshot;

    fn temp_sock(name: &str) -> (PathBuf, PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("harkdive-sock-test-{nanos}"));
        let sock = dir.join(name);
        (dir, sock)
    }

    #[test]
    fn test_daemon_token_generation_and_verification() {
        let tok1 = generate_daemon_token();
        let tok2 = generate_daemon_token();
        assert_eq!(tok1.len(), 64);
        assert!(tok1.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(tok1, tok2);
        assert!(verify_daemon_token(&tok1, Some(&tok1)));
        assert!(!verify_daemon_token(&tok1, Some(&tok2)));
        assert!(!verify_daemon_token(&tok1, None));
        assert!(!verify_daemon_token(&tok1, Some("")));
        assert!(!verify_daemon_token("", Some("")));
    }

    #[test]
    fn test_read_daemon_endpoint_validation() {
        let (dir, ep_path) = temp_sock("daemon.json");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&ep_path, r#"{"port":54321,"token":"abc123","pid":99}"#).unwrap();
        assert_eq!(
            read_daemon_endpoint(&ep_path),
            Some(DaemonEndpoint {
                port: 54321,
                token: "abc123".to_string(),
                pid: 99
            })
        );
        fs::write(&ep_path, r#"{"port":0,"token":"abc123","pid":99}"#).unwrap();
        assert_eq!(read_daemon_endpoint(&ep_path), None);
        fs::write(&ep_path, r#"{"port":54321,"token":"","pid":99}"#).unwrap();
        assert_eq!(read_daemon_endpoint(&ep_path), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_handle_stream_rejects_invalid_token() {
        let (client, server) = tokio::io::duplex(4096);
        let handler = Arc::new(|_req: DaemonRequest| async move {
            DaemonResponse {
                exit_code: 0,
                stdout: "secret-ok".to_string(),
                stderr: String::new(),
            }
        });
        let srv = tokio::spawn(async move {
            handle_stream(server, Some("expected-tok".to_string()), handler).await;
        });
        let bad_req = DaemonRequest {
            args: vec!["doctor".to_string()],
            token: Some("wrong-tok".to_string()),
        };
        let resp = send_request_over_stream(client, &bad_req)
            .await
            .expect("应返回鉴权失败响应");
        assert_eq!(resp.exit_code, 1);
        assert!(resp.stderr.contains("token"));
        assert!(resp.stdout.is_empty());
        srv.await.unwrap();
    }

    #[tokio::test]
    async fn test_daemon_socket_0600_roundtrip_and_stale_cleanup() {
        let (dir, sock) = temp_sock("daemon.sock");
        fs::create_dir_all(&dir).unwrap();
        // 预先放一个僵尸残留文件，验证会被自动清理覆盖
        fs::write(&sock, b"stale").unwrap();

        let (tx, rx) = oneshot::channel::<()>();
        let sock_srv = sock.clone();
        let server_task = tokio::spawn(async move {
            run_server(
                &sock_srv,
                |req| async move {
                    DaemonResponse {
                        exit_code: 0,
                        stdout: format!("echo:{}", req.args.join(" ")),
                        stderr: String::new(),
                    }
                },
                async move {
                    let _ = rx.await;
                },
            )
            .await
        });

        // 等待端点就绪
        let mut ready = false;
        for _ in 0..40 {
            if probe_socket_alive(&sock).await {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(ready, "daemon 端点应在短时间内就绪");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "socket 文件权限应为 0600");
        }

        let resp = try_send_request(&sock, vec!["doctor".to_string(), "--json".to_string()])
            .await
            .expect("请求应成功");
        assert_eq!(resp.exit_code, 0);
        assert_eq!(resp.stdout, "echo:doctor --json");

        // 第二次尝试启动同路径应拒绝双开
        let dup_err = run_server(
            &sock,
            |_req| async move {
                DaemonResponse {
                    exit_code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                }
            },
            std::future::ready(()),
        )
        .await;
        assert!(dup_err.is_err(), "活跃 daemon 已存在时应拒绝双开");

        let _ = tx.send(());
        server_task.await.unwrap().expect("server 应优雅退出");
        assert!(!sock.exists(), "退出后应清理端点文件");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_client_missing_socket_returns_unavailable() {
        let (dir, sock) = temp_sock("missing.sock");
        let res = try_send_request(&sock, vec!["doctor".to_string()]).await;
        assert!(matches!(res, Err(DaemonClientError::Unavailable(_))));
        let _ = fs::remove_dir_all(&dir);
    }
}
