//! 本地 `0600` Unix Socket 守护服务与极速客户端（`harkdive serve`）。

use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use crate::types::HarkError;

/// wrapper 收到此退出码时自动无感回退到 `/usr/bin/open -W` 冷启动路径。
pub const DAEMON_UNAVAILABLE_EXIT: i32 = 125;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonRequest {
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonResponse {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug)]
pub enum DaemonClientError {
    Unavailable(String),
    Protocol(String),
}

/// 解析 Unix Socket 路径：
/// 显式传入 > `HARKDIVE_SOCKET` > `$HOME/.cache/harkdive/daemon.sock` > `/tmp/harkdive-daemon.sock`。
pub fn resolve_socket_path(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }
    if let Ok(val) = std::env::var("HARKDIVE_SOCKET") {
        if !val.trim().is_empty() {
            return PathBuf::from(val);
        }
    }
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

/// 快速探活 socket 是否被活跃 daemon 监听（超时 200ms）。
pub async fn probe_socket_alive(socket_path: &Path) -> bool {
    if !socket_path.exists() {
        return false;
    }
    tokio::time::timeout(Duration::from_millis(200), UnixStream::connect(socket_path))
        .await
        .map(|res| res.is_ok())
        .unwrap_or(false)
}

/// 客户端向本地 daemon 发送单行 JSON 请求并读取单行 JSON 响应。
pub async fn try_send_request(
    socket_path: &Path,
    args: Vec<String>,
) -> Result<DaemonResponse, DaemonClientError> {
    if !socket_path.exists() {
        return Err(DaemonClientError::Unavailable(format!(
            "socket 不存在: {}",
            socket_path.display()
        )));
    }

    let mut stream = tokio::time::timeout(Duration::from_millis(500), UnixStream::connect(socket_path))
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

    let req = DaemonRequest { args };
    let line = serde_json::to_string(&req)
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

/// 启动本地 `0600` Unix Socket 服务；退出信号触发后清理 socket 文件。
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
                HarkError::System(format!("创建 socket 目录 {} 失败: {e}", parent.display()))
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
        // 清理僵尸残留 socket 文件
        let _ = fs::remove_file(socket_path);
    }

    let listener = UnixListener::bind(socket_path).map_err(|e| {
        HarkError::System(format!("绑定 Unix Socket {} 失败: {e}", socket_path.display()))
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600)).map_err(|e| {
            HarkError::System(format!("设置 socket 权限 0600 失败: {e}"))
        })?;
    }

    let handler = Arc::new(handler);
    tokio::pin!(shutdown_sig);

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
                    let (read_half, mut write_half) = stream.into_split();
                    let mut reader = BufReader::new(read_half);
                    let mut line = String::new();
                    let resp = match reader.read_line(&mut line).await {
                        Ok(n) if n > 0 => match serde_json::from_str::<DaemonRequest>(line.trim()) {
                            Ok(req) => h(req).await,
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
                });
            }
        }
    }

    let _ = fs::remove_file(socket_path);
    Ok(())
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

        // 等待 socket 就绪
        let mut ready = false;
        for _ in 0..40 {
            if probe_socket_alive(&sock).await {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(ready, "daemon socket 应在短时间内就绪");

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
        assert!(!sock.exists(), "退出后应清理 socket 文件");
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
