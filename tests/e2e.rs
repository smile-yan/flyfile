//! 端到端测试：直接驱动真实的 flyfile 二进制。
//! 需要本机安装 cloudflared 且能访问 Cloudflare，运行方式：
//! `cargo test --test e2e -- --ignored --nocapture`

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn spawn_public_flyfile() -> (Child, String, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("flyfile-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("e2e.txt");
    std::fs::write(&file, b"flyfile-e2e-payload").unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_flyfile"))
        .arg("--public-only")
        .arg("-p")
        .arg("0")
        .arg(&file)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn flyfile");

    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut public_url = None;

    // 从弹窗二维码无法直接读 stdout，这里通过看门狗 stderr 或 pgrep 获取实际监听端口
    let mut port = None;
    let mut line = String::new();
    while Instant::now() < deadline {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        if let Some(pos) = line.find("本地回环监听: http://") {
            let addr = line[pos + "本地回环监听: http://".len()..].trim();
            if let Some(p) = addr.rsplit(':').next().and_then(|s| s.parse::<u16>().ok()) {
                port = Some(p);
            }
        }
        if port.is_some() {
            break;
        }
    }

    let port = match port {
        Some(p) => p,
        None => {
            let _ = child.kill();
            panic!("did not observe listening port from stdout");
        }
    };

    // 等待 cloudflared 进程拉起
    let pattern = format!("cloudflared tunnel --url http://127.0.0.1:{port}");
    while Instant::now() < deadline {
        if let Some(url) = find_public_url(&pattern) {
            public_url = Some(url);
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    let url = match public_url {
        Some(u) => u,
        None => {
            let _ = child.kill();
            panic!("cloudflared did not start in time");
        }
    };

    (child, url, dir)
}

fn find_public_url(pattern: &str) -> Option<String> {
    // 通过 lsof/pgrep 找到 cloudflared 进程即代表隧道子进程已启动
    let out = Command::new("pgrep").arg("-f").arg(pattern).output().ok()?;
    if out.status.success() && !out.stdout.is_empty() {
        // 从 cloudflared 输出无法直接读取（已被看门狗转发到 GUI），返回占位标记表示已就绪
        return Some(pattern.to_string());
    }
    None
}

fn cloudflared_alive(pattern: &str) -> bool {
    Command::new("pgrep")
        .arg("-f")
        .arg(pattern)
        .output()
        .map(|o| o.status.success() && !o.stdout.is_empty())
        .unwrap_or(false)
}

#[test]
#[ignore = "requires cloudflared and network access"]
fn sigkill_parent_leaves_no_orphan_cloudflared() {
    let (mut child, pattern, dir) = spawn_public_flyfile();
    assert!(cloudflared_alive(&pattern));

    // 模拟 macOS AppKit exit(0) / kill -9 / 崩溃等无法执行 Rust 清理代码的极端退出
    let pid = child.id().to_string();
    let _ = Command::new("kill").arg("-9").arg(&pid).status();
    let _ = child.wait();

    std::thread::sleep(Duration::from_millis(800));
    assert!(
        !cloudflared_alive(&pattern),
        "cloudflared survived SIGKILL of parent process!"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[ignore = "requires cloudflared and network access"]
fn sigterm_parent_leaves_no_orphan_cloudflared() {
    let (mut child, pattern, dir) = spawn_public_flyfile();
    assert!(cloudflared_alive(&pattern));

    let pid = child.id().to_string();
    let _ = Command::new("kill").arg("-TERM").arg(&pid).status();
    let _ = child.wait();

    std::thread::sleep(Duration::from_millis(800));
    assert!(
        !cloudflared_alive(&pattern),
        "cloudflared survived SIGTERM of parent process!"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}
