use std::io::{Read, Write};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc;

const TUNNEL_TIMEOUT: Duration = Duration::from_secs(30);
const WATCHDOG_GRACE: Duration = Duration::from_secs(3);

/// 单条公网链接的有效期：到期后自动重建隧道并生成新地址，
/// 有效期内切换标签页或再次点击“公网二维码”都会复用同一条隧道与链接。
pub const PUBLIC_LINK_TTL: Duration = Duration::from_secs(30 * 60);

/// 公网隧道状态，供 GUI 线程低频轮询刷新
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelStatus {
    Disabled,
    Starting,
    Ready(String),
    Failed(String),
}

pub struct Tunnel {
    pub url: String,
    child: Child,
    /// 看门狗 stdin 生命线写端：保持打开维持隧道；关闭（或父进程以任何方式退出）时看门狗自动回收 cloudflared
    lifeline: Option<ChildStdin>,
}

impl Tunnel {
    /// 通过看门狗子进程启动 Cloudflare Quick Tunnel，将本地端口映射为公网 HTTPS 地址
    pub async fn start(local_port: u16) -> Result<Self> {
        let exe = std::env::current_exe().context("获取当前可执行文件路径失败")?;
        let mut cmd = Command::new(exe);
        cmd.arg("__tunnel_watchdog")
            .arg(local_port.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // 不设置 kill_on_drop(true)：直接强杀看门狗会跳过其对 cloudflared 的清理。
        // 只要关闭 lifeline（stdin 写端），看门狗就会主动清理 cloudflared 后退出。

        let mut child = cmd.spawn().context("启动隧道看门狗进程失败")?;
        let lifeline = child.stdin.take().context("无法创建隧道生命线")?;
        let stdout = child.stdout.take().context("无法读取隧道 stdout")?;
        let stderr = child.stderr.take().context("无法读取隧道 stderr")?;

        // 看门狗将 cloudflared 的日志原样转发到 stderr/stdout
        let (tx, mut rx) = mpsc::channel::<String>(64);
        tokio::spawn(forward_lines(stdout, tx.clone()));
        tokio::spawn(forward_lines(stderr, tx));

        let deadline = Instant::now() + TUNNEL_TIMEOUT;
        let mut recent_logs: Vec<String> = Vec::new();

        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let mut tunnel = Self {
                    url: String::new(),
                    child,
                    lifeline: Some(lifeline),
                };
                tunnel.close_lifeline_and_wait().await;
                bail!(
                    "等待 Cloudflare 公网隧道超时（{} 秒）。最近输出：\n{}",
                    TUNNEL_TIMEOUT.as_secs(),
                    recent_logs.join("\n")
                );
            }

            match tokio::time::timeout(remaining, rx.recv()).await {
                Ok(Some(line)) => {
                    if let Some(url) = extract_public_url(&line) {
                        tokio::spawn(async move { while rx.recv().await.is_some() {} });
                        return Ok(Self {
                            url,
                            child,
                            lifeline: Some(lifeline),
                        });
                    }
                    if recent_logs.len() >= 10 {
                        recent_logs.remove(0);
                    }
                    recent_logs.push(line);
                }
                Ok(None) => {
                    let status = child.wait().await.ok();
                    bail!(
                        "隧道进程意外退出 ({status:?})：\n{}",
                        recent_logs.join("\n")
                    );
                }
                Err(_) => {
                    let mut tunnel = Self {
                        url: String::new(),
                        child,
                        lifeline: Some(lifeline),
                    };
                    tunnel.close_lifeline_and_wait().await;
                    bail!(
                        "等待 Cloudflare 公网隧道超时（{} 秒）。最近输出：\n{}",
                        TUNNEL_TIMEOUT.as_secs(),
                        recent_logs.join("\n")
                    );
                }
            }
        }
    }

    pub async fn shutdown(mut self) {
        self.close_lifeline_and_wait().await;
    }

    /// 等待隧道子进程退出（用于实时感知 cloudflared 异常退出，而不是长期展示失效链接）
    async fn wait_exit(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.child.wait().await
    }

    async fn close_lifeline_and_wait(&mut self) {
        if let Some(mut stdin) = self.lifeline.take() {
            let _ = stdin.shutdown().await;
            drop(stdin);
        }
        if tokio::time::timeout(WATCHDOG_GRACE, self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.kill().await;
            let _ = self.child.wait().await;
        }
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        // 若启动中途被取消（如用户关闭开关），丢弃 lifeline 触发看门狗自动回收 cloudflared
        self.lifeline.take();
    }
}

/// 看门狗子进程入口（通过隐藏参数 `__tunnel_watchdog <port>` 启动）
///
/// 负责拉起 cloudflared 并转发日志，同时监听自身 stdin：
/// 一旦父进程关闭 stdin（正常停止）或因 Cmd+Q / exit(0) / SIGKILL / 崩溃退出，
/// 操作系统都会关闭管道写端使 stdin 读到 EOF，看门狗随即终止 cloudflared 并退出。
pub fn watchdog_main(local_port: u16) -> Result<()> {
    let mut child = cloudflared_command()
        .arg("tunnel")
        .arg("--url")
        .arg(format!("http://127.0.0.1:{local_port}"))
        .arg("--no-autoupdate")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("启动 cloudflared 失败，请确认安装包完整或已安装 cloudflared（macOS 可执行 `brew install cloudflared`）")?;

    let mut cf_stdout = child.stdout.take().context("无法读取 cloudflared stdout")?;
    let mut cf_stderr = child.stderr.take().context("无法读取 cloudflared stderr")?;

    let out_thread = std::thread::spawn(move || {
        let _ = std::io::copy(&mut cf_stdout, &mut std::io::stdout());
        let _ = std::io::stdout().flush();
    });
    let err_thread = std::thread::spawn(move || {
        let _ = std::io::copy(&mut cf_stderr, &mut std::io::stderr());
        let _ = std::io::stderr().flush();
    });

    let (eof_tx, eof_rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 256];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        let _ = eof_tx.send(());
    });

    loop {
        if eof_rx.try_recv().is_ok() {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }

    let _ = out_thread.join();
    let _ = err_thread.join();
    Ok(())
}

/// 构造 cloudflared 命令：优先使用随安装包内置的副本，找不到时回退到系统 PATH。
///
/// 查找顺序：
/// 1. 当前可执行文件同目录（macOS `.app/Contents/MacOS/`、Windows 安装目录、便携压缩包）
/// 2. `../libexec/flyfile/cloudflared` 与 `../lib/flyfile/cloudflared`（Linux 系统安装目录）
/// 3. 系统 PATH 中的 `cloudflared`
fn cloudflared_command() -> std::process::Command {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
        && let Some(path) = bundled_cloudflared_candidates(dir)
            .into_iter()
            .find(|p| p.is_file())
    {
        return std::process::Command::new(path);
    }
    std::process::Command::new("cloudflared")
}

fn bundled_cloudflared_candidates(exe_dir: &std::path::Path) -> [std::path::PathBuf; 3] {
    let exe_name = if cfg!(windows) {
        "cloudflared.exe"
    } else {
        "cloudflared"
    };
    [
        exe_dir.join(exe_name),
        exe_dir.join("../libexec/flyfile").join(exe_name),
        exe_dir.join("../lib/flyfile").join(exe_name),
    ]
}

async fn forward_lines<R>(reader: R, tx: mpsc::Sender<String>)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if tx.send(line).await.is_err() {
            break;
        }
    }
}

/// 从 cloudflared 日志行中提取 https://*.trycloudflare.com 地址
pub fn extract_public_url(line: &str) -> Option<String> {
    let start = line.find("https://")?;
    let rest = &line[start..];
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '|')
        .unwrap_or(rest.len());
    let candidate = &rest[..end];
    let host = candidate.strip_prefix("https://")?;
    if let Some(subdomain) = host.strip_suffix(".trycloudflare.com") {
        // 排除 API 域名（cloudflared 报错日志中可能包含 https://api.trycloudflare.com）
        if !subdomain.is_empty() && subdomain != "api" {
            return Some(candidate.to_string());
        }
    }
    None
}

/// 在后台运行公网隧道；收到停止信号或发送端关闭时立即终止 cloudflared。
///
/// 单条链接在 [`PUBLIC_LINK_TTL`] 内保持有效，到期后自动重建下一代隧道；
/// 若 cloudflared 异常退出，则上报失败状态，交由界面提示重试。
pub async fn run_generation<F>(
    local_port: u16,
    on_status: F,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) where
    F: Fn(TunnelStatus) + Send + Sync,
{
    enum WaitOutcome {
        Stop,
        Expired,
        Exited(std::io::Result<std::process::ExitStatus>),
    }

    loop {
        if *stop_rx.borrow() {
            return;
        }
        on_status(TunnelStatus::Starting);

        let start_fut = Tunnel::start(local_port);
        tokio::pin!(start_fut);

        let mut tunnel = tokio::select! {
            res = &mut start_fut => match res {
                Ok(tunnel) => tunnel,
                Err(err) => {
                    on_status(TunnelStatus::Failed(format!("{err:#}")));
                    return;
                }
            },
            _ = stop_rx.changed() => {
                // start_fut 被丢弃，Tunnel 的 Drop 会关闭 lifeline，看门狗自动清理 cloudflared
                return;
            }
        };

        if *stop_rx.borrow() {
            tunnel.shutdown().await;
            return;
        }

        on_status(TunnelStatus::Ready(tunnel.url.clone()));

        let expires_at = tokio::time::Instant::now() + PUBLIC_LINK_TTL;
        let outcome = tokio::select! {
            _ = stop_rx.changed() => WaitOutcome::Stop,
            _ = tokio::time::sleep_until(expires_at) => WaitOutcome::Expired,
            exit = tunnel.wait_exit() => WaitOutcome::Exited(exit),
        };

        match outcome {
            WaitOutcome::Stop => {
                tunnel.shutdown().await;
                return;
            }
            WaitOutcome::Expired => {
                // 有效期结束：终止旧隧道后立即重建，新链接会在就绪后通知界面刷新
                tunnel.shutdown().await;
            }
            WaitOutcome::Exited(status) => {
                let detail = match status {
                    Ok(status) => format!("退出状态: {status}"),
                    Err(err) => format!("等待进程失败: {err}"),
                };
                on_status(TunnelStatus::Failed(format!(
                    "公网隧道进程已退出（{detail}），请重试"
                )));
                // 看门狗进程已退出，丢弃 Tunnel 会关闭 lifeline 并触发看门狗侧清理逻辑
                drop(tunnel);
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_cloudflared_lookup_order() {
        let dir = std::path::Path::new("/opt/flyfile/bin");
        let candidates = bundled_cloudflared_candidates(dir);
        let exe_name = if cfg!(windows) {
            "cloudflared.exe"
        } else {
            "cloudflared"
        };
        assert_eq!(candidates[0], dir.join(exe_name));
        assert!(candidates[1].ends_with(format!("libexec/flyfile/{exe_name}")));
        assert!(candidates[2].ends_with(format!("lib/flyfile/{exe_name}")));
    }

    #[test]
    fn extracts_url_from_cloudflared_banner() {
        let line = "2026-12-18T05:40:00Z INF |  https://swift-otter-42.trycloudflare.com     |";
        assert_eq!(
            extract_public_url(line).as_deref(),
            Some("https://swift-otter-42.trycloudflare.com")
        );

        let plain = "INF https://api.trycloudflare.com ignored";
        assert_eq!(extract_public_url(plain), None);
        assert_eq!(extract_public_url("no url here"), None);
    }
}
