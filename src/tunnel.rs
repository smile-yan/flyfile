use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

const TUNNEL_TIMEOUT: Duration = Duration::from_secs(30);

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
}

impl Tunnel {
    /// 通过 Cloudflare Quick Tunnel 将本地端口映射为公网 HTTPS 地址
    pub async fn start(local_port: u16) -> Result<Self> {
        let mut cmd = Command::new("cloudflared");
        cmd.arg("tunnel")
            .arg("--url")
            .arg(format!("http://127.0.0.1:{local_port}"))
            .arg("--no-autoupdate")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().context(
            "未找到 cloudflared，请先执行 `brew install cloudflared` 安装后再使用 --tunnel",
        )?;

        let stdout = child.stdout.take().context("无法读取 cloudflared stdout")?;
        let stderr = child.stderr.take().context("无法读取 cloudflared stderr")?;

        // cloudflared 默认将访问链接输出到 stderr；同时排空两个管道避免缓冲区写满阻塞
        let (tx, mut rx) = mpsc::channel::<String>(64);
        tokio::spawn(forward_lines(stdout, tx.clone()));
        tokio::spawn(forward_lines(stderr, tx));

        let deadline = Instant::now() + TUNNEL_TIMEOUT;
        let mut recent_logs: Vec<String> = Vec::new();

        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let _ = child.kill().await;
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
                        return Ok(Self { url, child });
                    }
                    if recent_logs.len() >= 10 {
                        recent_logs.remove(0);
                    }
                    recent_logs.push(line);
                }
                Ok(None) => {
                    let status = child.wait().await.ok();
                    bail!(
                        "cloudflared 进程意外退出 ({status:?})：\n{}",
                        recent_logs.join("\n")
                    );
                }
                Err(_) => {
                    let _ = child.kill().await;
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
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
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

/// 在后台运行一代公网隧道；收到停止信号或发送端关闭时立即终止 cloudflared
pub async fn run_generation<F>(
    local_port: u16,
    on_status: F,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) where
    F: Fn(TunnelStatus) + Send + Sync,
{
    if *stop_rx.borrow() {
        return;
    }
    on_status(TunnelStatus::Starting);

    let start_fut = Tunnel::start(local_port);
    tokio::pin!(start_fut);

    let tunnel = tokio::select! {
        res = &mut start_fut => match res {
            Ok(tunnel) => tunnel,
            Err(err) => {
                on_status(TunnelStatus::Failed(format!("{err:#}")));
                return;
            }
        },
        _ = stop_rx.changed() => {
            // start_fut 被丢弃，内部 kill_on_drop(true) 会自动终止已拉起的 cloudflared
            return;
        }
    };

    if *stop_rx.borrow() {
        tunnel.shutdown().await;
        return;
    }

    on_status(TunnelStatus::Ready(tunnel.url.clone()));

    let _ = stop_rx.changed().await;
    tunnel.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;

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
