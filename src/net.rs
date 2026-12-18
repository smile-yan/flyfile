use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use anyhow::{Context, Result};
use tokio::net::TcpListener;

/// 绑定 HTTP 监听端口；若首选端口被占用则自动回退到系统分配的可用端口。
pub async fn bind_listener(bind: IpAddr, preferred_port: u16) -> Result<(TcpListener, SocketAddr)> {
    match TcpListener::bind((bind, preferred_port)).await {
        Ok(listener) => {
            let addr = listener.local_addr().context("获取本地监听地址失败")?;
            Ok((listener, addr))
        }
        Err(err) if preferred_port != 0 && err.kind() == ErrorKind::AddrInUse => {
            let listener = TcpListener::bind((bind, 0))
                .await
                .context("首选端口被占用，且自动分配可用端口失败")?;
            let addr = listener.local_addr().context("获取本地监听地址失败")?;
            Ok((listener, addr))
        }
        Err(err) => Err(err).with_context(|| format!("无法绑定地址 {bind}:{preferred_port}")),
    }
}

/// 根据绑定地址生成手机可访问的分享 URL。
/// 返回 (URL, 是否成功获取到局域网 IP)。
pub fn share_url(bind_addr: SocketAddr) -> (String, bool) {
    let ip = bind_addr.ip();
    if ip.is_unspecified() {
        match lan_ipv4() {
            Some(lan) => (format!("http://{lan}:{}", bind_addr.port()), true),
            None => (format!("http://127.0.0.1:{}", bind_addr.port()), false),
        }
    } else {
        (
            format!("http://{ip}:{}", bind_addr.port()),
            !ip.is_loopback(),
        )
    }
}

/// 探测本机局域网 IPv4 地址（优先无线/有线网卡出口地址）。
pub fn lan_ipv4() -> Option<Ipv4Addr> {
    match local_ip_address::local_ip() {
        Ok(IpAddr::V4(v4)) if !v4.is_loopback() => Some(v4),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn falls_back_when_port_occupied() {
        let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let occupied = first.local_addr().unwrap().port();

        let (second, addr) = bind_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), occupied)
            .await
            .unwrap();
        assert_ne!(addr.port(), occupied);
        assert_ne!(addr.port(), 0);
        drop(second);
        drop(first);

        let (exact, addr_exact) = bind_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), occupied)
            .await
            .unwrap();
        assert_eq!(addr_exact.port(), occupied);
        drop(exact);
    }

    #[test]
    fn formats_share_urls() {
        let (url, is_lan) = share_url("127.0.0.1:8080".parse().unwrap());
        assert_eq!(url, "http://127.0.0.1:8080");
        assert!(!is_lan);

        let (url, _) = share_url("192.168.1.10:9000".parse().unwrap());
        assert_eq!(url, "http://192.168.1.10:9000");
    }
}
