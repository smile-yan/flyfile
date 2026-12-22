use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use tokio::sync::watch;

use crate::net;
use crate::server::{AppState, build_router};
use crate::tunnel::{TunnelStatus, run_generation};

/// 局域网与公网分享开关（两者相互独立，可同时开启）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShareConfig {
    pub lan: bool,
    pub public: bool,
}

#[derive(Debug, Clone)]
pub struct ShareStatus {
    pub lan_active: bool,
    pub lan_url: Option<String>,
    pub public: TunnelStatus,
    pub listen_error: Option<String>,
}

impl ShareStatus {
    fn stopped() -> Self {
        Self {
            lan_active: false,
            lan_url: None,
            public: TunnelStatus::Disabled,
            listen_error: None,
        }
    }
}

pub type SharedStatus = Arc<Mutex<ShareStatus>>;

/// GUI 侧控制器：修改开关并读取实时运行状态
#[derive(Clone)]
pub struct Controller {
    config_tx: watch::Sender<ShareConfig>,
    /// 公网隧道刷新信号：每次递增都会要求调度循环重建隧道并生成新地址
    refresh_tx: watch::Sender<u64>,
    status: SharedStatus,
}

impl Controller {
    pub fn new(
        initial: ShareConfig,
    ) -> (
        Self,
        watch::Receiver<ShareConfig>,
        watch::Receiver<u64>,
        SharedStatus,
    ) {
        let (config_tx, config_rx) = watch::channel(initial);
        let (refresh_tx, refresh_rx) = watch::channel(0_u64);
        let status = Arc::new(Mutex::new(ShareStatus {
            public: if initial.public {
                TunnelStatus::Starting
            } else {
                TunnelStatus::Disabled
            },
            ..ShareStatus::stopped()
        }));
        (
            Self {
                config_tx,
                refresh_tx,
                status: status.clone(),
            },
            config_rx,
            refresh_rx,
            status,
        )
    }

    pub fn config(&self) -> ShareConfig {
        *self.config_tx.borrow()
    }

    pub fn set_lan(&self, enabled: bool) {
        let mut cfg = self.config();
        if cfg.lan != enabled {
            cfg.lan = enabled;
            let _ = self.config_tx.send(cfg);
        }
    }

    pub fn set_public(&self, enabled: bool) {
        let mut cfg = self.config();
        if cfg.public != enabled {
            cfg.public = enabled;
            let _ = self.config_tx.send(cfg);
        }
    }

    /// 请求立即重建公网隧道并生成新的公网链接与二维码；
    /// 若当前未开启公网分享，则同时开启
    pub fn refresh_public(&self) {
        self.set_public(true);
        let next = self.refresh_tx.borrow().wrapping_add(1);
        let _ = self.refresh_tx.send(next);
    }

    pub fn retry_public(&self) {
        self.refresh_public();
    }

    pub fn status_handle(&self) -> SharedStatus {
        self.status.clone()
    }

    pub fn status(&self) -> ShareStatus {
        self.status
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| ShareStatus {
                listen_error: Some("状态锁已损坏".to_string()),
                ..ShareStatus::stopped()
            })
    }
}

fn write_status(status: &SharedStatus, next: ShareStatus) {
    if let Ok(mut guard) = status.lock() {
        *guard = next;
    }
}

fn update_status(status: &SharedStatus, f: impl FnOnce(&mut ShareStatus)) {
    if let Ok(mut guard) = status.lock() {
        f(&mut guard);
    }
}

struct TunnelHandle {
    port: u16,
    stop_tx: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

fn spawn_tunnel(port: u16, status: &SharedStatus) -> TunnelHandle {
    let (stop_tx, stop_rx) = watch::channel(false);
    let tunnel_status = status.clone();
    let task = tokio::spawn(async move {
        run_generation(
            port,
            move |next| {
                update_status(&tunnel_status, |s| s.public = next);
            },
            stop_rx,
        )
        .await;
    });
    TunnelHandle {
        port,
        stop_tx,
        task,
    }
}

async fn stop_tunnel(handle: &mut Option<TunnelHandle>) {
    if let Some(handle) = handle.take() {
        let _ = handle.stop_tx.send(true);
        let _ = handle.task.await;
    }
}

/// 后台调度循环：根据开关状态维护本地 HTTP 监听与 Cloudflare 隧道
#[allow(clippy::too_many_arguments)]
pub async fn run_supervisor(
    bind: IpAddr,
    preferred_port: u16,
    state: AppState,
    mut config_rx: watch::Receiver<ShareConfig>,
    mut refresh_rx: watch::Receiver<u64>,
    status: SharedStatus,
    ready_tx: std::sync::mpsc::Sender<Result<SocketAddr, String>>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    let mut ready_tx = Some(ready_tx);
    let mut actual_port: Option<u16> = None;
    let mut tunnel: Option<TunnelHandle> = None;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        let cfg = *config_rx.borrow();

        // 两者均关闭：完全释放本地监听端口
        if !cfg.lan && !cfg.public {
            stop_tunnel(&mut tunnel).await;
            write_status(&status, ShareStatus::stopped());
            if let Some(tx) = ready_tx.take() {
                let _ = tx.send(Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)));
            }
            tokio::select! {
                _ = config_rx.changed() => continue,
                _ = shutdown_rx.changed() => break,
            }
        }

        // 局域网关闭但公网开启时，仅监听回环地址，禁止局域网直连
        let bind_ip = if cfg.lan {
            bind
        } else {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        };
        let port = actual_port.unwrap_or(preferred_port);
        let (listener, addr) = match net::bind_listener(bind_ip, port).await {
            Ok(ok) => ok,
            Err(err) => {
                stop_tunnel(&mut tunnel).await;
                let msg = format!("{err:#}");
                write_status(
                    &status,
                    ShareStatus {
                        listen_error: Some(msg.clone()),
                        ..ShareStatus::stopped()
                    },
                );
                if let Some(tx) = ready_tx.take() {
                    let _ = tx.send(Err(msg));
                }
                tokio::select! {
                    _ = config_rx.changed() => continue,
                    _ = shutdown_rx.changed() => break,
                }
            }
        };

        actual_port = Some(addr.port());
        if addr.port() != preferred_port && preferred_port != 0 {
            eprintln!(
                "提示: 端口 {preferred_port} 已被占用，已自动切换至端口 {}",
                addr.port()
            );
        }

        let lan_url = if cfg.lan {
            Some(net::share_url(addr).0)
        } else {
            None
        };
        if let Some(tx) = ready_tx.take() {
            let _ = tx.send(Ok(addr));
        }

        update_status(&status, |s| {
            s.lan_active = cfg.lan;
            s.lan_url = lan_url;
            s.listen_error = None;
        });

        // 维护公网隧道：只要仍需要公网且目标端口未变，就复用已有隧道与链接，
        // 不再因局域网开关或标签页切换而重建，避免每次点击都生成新的公网地址
        if cfg.public {
            let reusable = tunnel
                .as_ref()
                .is_some_and(|h| h.port == addr.port() && !h.task.is_finished());
            if !reusable {
                stop_tunnel(&mut tunnel).await;
                tunnel = Some(spawn_tunnel(addr.port(), &status));
            }
        } else {
            stop_tunnel(&mut tunnel).await;
            update_status(&status, |s| s.public = TunnelStatus::Disabled);
        }

        let (gen_stop_tx, gen_stop_rx) = watch::channel(false);
        let app = build_router(state.clone());
        let mut server_task = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let mut rx = gen_stop_rx;
                    if !*rx.borrow() {
                        let _ = rx.changed().await;
                    }
                })
                .await
        });

        let mut server_finished = false;
        loop {
            tokio::select! {
                res = &mut server_task => {
                    server_finished = true;
                    if let Err(err) = res && !err.is_cancelled() {
                        eprintln!("HTTP 服务任务异常退出: {err}");
                    }
                    break;
                }
                _ = config_rx.changed() => break,
                _ = shutdown_rx.changed() => break,
                _ = refresh_rx.changed() => {
                    // 刷新公网二维码：只重建公网隧道并生成新地址，
                    // 不重启本地 HTTP 服务，避免打断正在进行的下载
                    if config_rx.borrow().public {
                        stop_tunnel(&mut tunnel).await;
                        update_status(&status, |s| s.public = TunnelStatus::Starting);
                        tunnel = Some(spawn_tunnel(addr.port(), &status));
                    }
                }
            }
        }

        let stopping = *shutdown_rx.borrow();
        let _ = gen_stop_tx.send(true);

        // 给进行中的请求最多 800ms 优雅结束；若超时则终止任务并等待端口真正释放
        if !server_finished
            && tokio::time::timeout(Duration::from_millis(800), &mut server_task)
                .await
                .is_err()
        {
            server_task.abort();
            let _ = server_task.await;
        }

        if stopping {
            break;
        }
    }

    stop_tunnel(&mut tunnel).await;
    write_status(&status, ShareStatus::stopped());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::SharedFile;

    fn test_dir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("flyfile-sup-test-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn toggling_lan_binds_and_releases_port() {
        let dir = test_dir("toggle");
        let path = dir.join("a.txt");
        std::fs::write(&path, b"supervisor-ok").unwrap();
        let state = AppState::new(vec![SharedFile::from_path(&path).unwrap()]);

        let (controller, config_rx, refresh_rx, status) = Controller::new(ShareConfig {
            lan: true,
            public: false,
        });
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = watch::channel(false);

        let handle = tokio::spawn(run_supervisor(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            0,
            state,
            config_rx,
            refresh_rx,
            status,
            ready_tx,
            stop_rx,
        ));

        let addr = ready_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_ne!(addr.port(), 0);
        let host_port = format!("127.0.0.1:{}", addr.port());
        let body = reqwest_get(&host_port, "/download/0").await;
        assert_eq!(body, "supervisor-ok");
        assert!(controller.status().lan_active);

        // 关闭局域网分享后端口应释放
        controller.set_lan(false);
        wait_until(|| !controller.status().lan_active).await;
        assert!(reqwest_get(&host_port, "/download/0").await.is_empty());

        // 重新开启后使用同一端口恢复服务
        controller.set_lan(true);
        wait_until(|| controller.status().lan_active).await;
        let body = reqwest_get(&host_port, "/download/0").await;
        assert_eq!(body, "supervisor-ok");

        let _ = stop_tx.send(true);
        handle.await.unwrap().unwrap();
        assert!(!controller.status().lan_active);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn serves_files_added_at_runtime_without_restart() {
        let dir = test_dir("dynamic");
        let first = dir.join("first.txt");
        let second = dir.join("second.txt");
        std::fs::write(&first, b"first-payload").unwrap();
        std::fs::write(&second, b"second-payload").unwrap();

        let state = AppState::new(Vec::new());
        let (controller, config_rx, refresh_rx, status) = Controller::new(ShareConfig {
            lan: true,
            public: false,
        });
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = watch::channel(false);

        let handle = tokio::spawn(run_supervisor(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            0,
            state.clone(),
            config_rx,
            refresh_rx,
            status,
            ready_tx,
            stop_rx,
        ));

        let addr = ready_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        let host_port = format!("127.0.0.1:{}", addr.port());

        // 启动时未选择文件：首页提示等待，下载返回 404 空响应
        assert!(
            reqwest_get(&host_port, "/")
                .await
                .contains("暂未选择共享文件")
        );
        assert!(reqwest_get(&host_port, "/download/0").await.is_empty());

        // 运行中追加多个文件，无需重启或切换开关即可下载
        let outcome = state.add_paths(&[first, second]);
        assert_eq!(outcome.added, 2);
        assert_eq!(
            reqwest_get(&host_port, "/download/0").await,
            "first-payload"
        );
        assert_eq!(
            reqwest_get(&host_port, "/download/1").await,
            "second-payload"
        );
        assert!(controller.status().lan_active);

        let _ = stop_tx.send(true);
        handle.await.unwrap().unwrap();

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn refresh_public_bumps_generation_and_enables_share() {
        let (controller, _config_rx, mut refresh_rx, _status) = Controller::new(ShareConfig {
            lan: true,
            public: false,
        });

        controller.refresh_public();
        assert!(controller.config().public);
        assert!(refresh_rx.has_changed().unwrap());
        let generation = *refresh_rx.borrow_and_update();

        controller.refresh_public();
        assert!(refresh_rx.has_changed().unwrap());
        assert_eq!(*refresh_rx.borrow_and_update(), generation.wrapping_add(1));
    }

    async fn wait_until(mut pred: impl FnMut() -> bool) {
        for _ in 0..50 {
            if pred() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("condition not met before timeout");
    }

    async fn reqwest_get(host_port: &str, path: &str) -> String {
        // 使用裸 TCP 发送最小 HTTP/1.0 请求，避免引入额外 HTTP 客户端依赖
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let Ok(Ok(mut stream)) = tokio::time::timeout(
            Duration::from_millis(500),
            tokio::net::TcpStream::connect(host_port),
        )
        .await
        else {
            return String::new();
        };
        let req = format!("GET {path} HTTP/1.0\r\nHost: localhost\r\n\r\n");
        if stream.write_all(req.as_bytes()).await.is_err() {
            return String::new();
        }
        let mut buf = Vec::new();
        let _ =
            tokio::time::timeout(Duration::from_millis(500), stream.read_to_end(&mut buf)).await;
        String::from_utf8_lossy(&buf)
            .split("\r\n\r\n")
            .nth(1)
            .unwrap_or("")
            .to_string()
    }
}
