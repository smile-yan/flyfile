mod cli;
mod gui;
mod net;
mod server;
mod supervisor;
mod tunnel;

use anyhow::{Context, Result};
use clap::Parser;
use tokio::sync::watch;

use crate::cli::Cli;
use crate::server::AppState;
use crate::supervisor::{Controller, run_supervisor};

fn main() -> Result<()> {
    // 内部自举的隧道看门狗子进程入口（不经过 clap 解析）
    let mut raw_args = std::env::args();
    if raw_args.nth(1).as_deref() == Some("__tunnel_watchdog") {
        let port = raw_args
            .next()
            .and_then(|s| s.parse::<u16>().ok())
            .context("看门狗缺少有效端口号")?;
        return tunnel::watchdog_main(port);
    }

    let cli = Cli::parse();
    let files = cli::validate_files(&cli.files)?;
    let state = AppState::new(files);
    let initial_cfg = cli.initial_config();

    let (controller, config_rx, refresh_rx, _) = Controller::new(initial_cfg);
    let server_controller = controller.clone();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (stop_tx, stop_rx) = watch::channel(false);

    let bind = cli.bind;
    let preferred_port = cli.port;
    let server_state = state.clone();

    let server_thread = std::thread::Builder::new()
        .name("flyfile-supervisor".to_string())
        .spawn(move || -> Result<()> {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .context("创建 Tokio 运行时失败")?;

            runtime.block_on(run_supervisor(
                bind,
                preferred_port,
                server_state,
                config_rx,
                refresh_rx,
                server_controller.status_handle(),
                ready_tx,
                stop_rx,
            ))
        })
        .context("启动后台服务线程失败")?;

    let ready_addr = ready_rx
        .recv()
        .context("服务启动通道意外关闭")?
        .map_err(|err| anyhow::anyhow!(err))?;

    let initial_files = state.snapshot();
    if initial_files.is_empty() {
        println!("FlyFile 已启动，请在弹窗中选择要共享的文件（支持多选或拖入文件）");
    } else {
        println!("FlyFile 已启动，待共享 {} 个文件", initial_files.len());
        for file in &initial_files {
            println!("  - {} ({})", file.name, server::human_size(file.size));
        }
    }
    if initial_cfg.lan {
        println!("局域网分享: 已开启（监听 http://{ready_addr}）");
    } else if initial_cfg.public {
        println!("本地回环监听: http://{ready_addr}");
    }
    if initial_cfg.public {
        println!("公网分享: 已开启（Cloudflare 隧道建立后弹窗将显示公网二维码）");
    }
    println!(
        "默认展示局域网二维码，点击「公网二维码」标签页可按需开启公网隧道，关闭弹窗即退出程序。\n"
    );

    // macOS 要求 GUI 事件循环运行在主线程
    let gui_result = gui::run(controller, state);

    // 窗口关闭后停止调度循环，等待本地端口与隧道进程释放
    let _ = stop_tx.send(true);
    match server_thread.join() {
        Ok(Ok(())) => {}
        Ok(Err(err)) => eprintln!("后台服务退出时发生错误: {err:#}"),
        Err(_) => eprintln!("后台服务线程异常终止"),
    }

    gui_result
}
