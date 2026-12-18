use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use eframe::egui::{self, Color32, FontData, FontDefinitions, FontFamily, RichText, TextureHandle};

use crate::server::{AppState, human_size};
use crate::supervisor::Controller;
use crate::tunnel::TunnelStatus;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShareTab {
    Lan,
    Public,
}

pub fn run(controller: Controller, state: AppState) -> Result<()> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../packaging/icon.png"))
        .map_err(|err| anyhow!("加载应用图标失败: {err}"))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("FlyFile · 文件共享")
            .with_inner_size([440.0, 740.0])
            .with_min_inner_size([360.0, 560.0])
            .with_icon(icon),
        ..Default::default()
    };

    eframe::run_native(
        "flyfile",
        options,
        Box::new(move |cc| Ok(Box::new(FlyFileApp::new(cc, controller, state)))),
    )
    .map_err(|err| anyhow!("图形窗口运行失败: {err}"))
}

type TabAction<'a> = (&'a str, fn(&Controller));

struct FlyFileApp {
    controller: Controller,
    state: AppState,
    selected_tab: ShareTab,
    user_picked_tab: bool,
    qr_texture: Option<TextureHandle>,
    qr_url: Option<String>,
    copied_key: Option<(&'static str, Instant)>,
    frames_rendered: u32,
    auto_pick_pending: bool,
    notice: Option<(String, bool, Instant)>,
}

impl FlyFileApp {
    fn new(cc: &eframe::CreationContext<'_>, controller: Controller, state: AppState) -> Self {
        install_cjk_fonts(&cc.egui_ctx);
        let cfg = controller.config();
        let auto_pick_pending = state.snapshot().is_empty();
        Self {
            controller,
            state,
            selected_tab: if cfg.lan || !cfg.public {
                ShareTab::Lan
            } else {
                ShareTab::Public
            },
            user_picked_tab: false,
            qr_texture: None,
            qr_url: None,
            copied_key: None,
            frames_rendered: 0,
            auto_pick_pending,
            notice: None,
        }
    }

    /// 调起系统原生多选文件框（在 egui 主线程中以模态方式运行）
    fn pick_files(&mut self) {
        let paths = rfd::FileDialog::new()
            .set_title("选择要分享的文件（可多选）")
            .pick_files();
        if let Some(paths) = paths {
            self.add_paths(&paths);
        }
    }

    fn add_paths(&mut self, paths: &[std::path::PathBuf]) {
        if paths.is_empty() {
            return;
        }
        let outcome = self.state.add_paths(paths);
        let mut parts = Vec::new();
        if outcome.added > 0 {
            parts.push(format!("已添加 {} 个文件", outcome.added));
        }
        if outcome.skipped > 0 {
            parts.push(format!("跳过 {} 个重复文件", outcome.skipped));
        }
        if !outcome.errors.is_empty() {
            parts.push(format!("{} 个无效项未添加", outcome.errors.len()));
        }

        let is_error = outcome.added == 0 && !outcome.errors.is_empty();
        let mut message = if parts.is_empty() {
            "未添加任何文件".to_string()
        } else {
            parts.join("，")
        };
        if let Some(first) = outcome.errors.first() {
            message.push_str(&format!("：{first}"));
        }
        self.notice = Some((message, is_error, Instant::now()));
    }

    fn sync_qr(&mut self, ctx: &egui::Context, url: Option<&str>) {
        let target = url.map(str::to_string);
        if target != self.qr_url {
            self.qr_texture = target.as_deref().and_then(|u| build_qr_texture(ctx, u));
            self.qr_url = target;
        }
    }

    fn copy_button(&mut self, ui: &mut egui::Ui, key: &'static str, text: &str) {
        let just_copied = self
            .copied_key
            .is_some_and(|(k, t)| k == key && t.elapsed() < Duration::from_secs(2));
        let label = if just_copied { "已复制" } else { "复制" };
        ui.add_space(6.0);
        if ui.button(label).clicked() {
            ui.ctx().copy_text(text.to_string());
            self.copied_key = Some((key, Instant::now()));
        }
    }

    fn link_row(&mut self, ui: &mut egui::Ui, key: &'static str, label: &str, url: &str) {
        ui.horizontal(|ui| {
            ui.label(RichText::new(label).strong());
            ui.add(
                egui::Label::new(RichText::new(url).monospace().size(13.0))
                    .selectable(true)
                    .truncate(),
            );
            self.copy_button(ui, key, url);
        });
    }

    fn qr_panel(&self, ui: &mut egui::Ui, size: f32) {
        ui.vertical_centered(|ui| {
            // 始终使用白底黑码，保证深色模式下手机摄像头也能稳定识别
            egui::Frame::new()
                .fill(Color32::WHITE)
                .corner_radius(14.0)
                .inner_margin(egui::Margin::same(12))
                .show(ui, |ui| {
                    if let Some(texture) = &self.qr_texture {
                        ui.add(egui::Image::new((texture.id(), egui::vec2(size, size))));
                    } else {
                        ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
                        ui.colored_label(Color32::BLACK, "二维码生成失败，请手动输入上方链接");
                    }
                });
        });
    }

    fn placeholder(
        &self,
        ui: &mut egui::Ui,
        title: &str,
        hint: &str,
        action: Option<TabAction<'_>>,
    ) {
        ui.add_space(18.0);
        ui.vertical_centered(|ui| {
            ui.allocate_space(egui::vec2(1.0, 20.0));
            ui.label(RichText::new(title).size(16.0).strong());
            ui.add_space(6.0);
            ui.label(RichText::new(hint).size(12.5).weak());
            if let Some((btn, callback)) = action {
                ui.add_space(14.0);
                if ui.button(RichText::new(btn).size(14.0)).clicked() {
                    callback(&self.controller);
                }
            }
            ui.allocate_space(egui::vec2(1.0, 20.0));
        });
    }

    fn picker_card(&mut self, ui: &mut egui::Ui) {
        ui.add_space(16.0);
        egui::Frame::group(ui.style())
            .inner_margin(egui::Margin::symmetric(16, 24))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    ui.add_space(8.0);
                    ui.label(RichText::new("选择要分享的文件").size(17.0).strong());
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("支持同时选择多个文件\n也可以直接将文件拖入窗口任意位置")
                            .size(12.5)
                            .weak(),
                    );
                    ui.add_space(16.0);
                    if ui
                        .add_sized(
                            [210.0, 38.0],
                            egui::Button::new(
                                RichText::new("选择文件（可多选）")
                                    .size(14.5)
                                    .color(Color32::WHITE),
                            )
                            .fill(Color32::from_rgb(37, 99, 235)),
                        )
                        .clicked()
                    {
                        self.pick_files();
                    }
                    ui.add_space(8.0);
                });
            });
    }

    fn notice_banner(&mut self, ui: &mut egui::Ui) {
        let active = self.notice.as_ref().and_then(|(msg, is_error, at)| {
            (at.elapsed() < Duration::from_secs(5)).then(|| (msg.clone(), *is_error))
        });
        if self.notice.is_some() && active.is_none() {
            self.notice = None;
        }
        if let Some((msg, is_error)) = active {
            let color = if is_error {
                ui.visuals().error_fg_color
            } else {
                ui.visuals().hyperlink_color
            };
            ui.add_space(4.0);
            ui.label(RichText::new(msg).size(12.0).color(color));
        }
    }
}

impl eframe::App for FlyFileApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 低频刷新以响应开关状态、隧道状态、下载计数与“已复制”提示
        ctx.request_repaint_after(Duration::from_millis(400));

        // 处理拖入窗口的文件
        let (hovering_files, dropped_paths, dropped_count) = ctx.input(|i| {
            let dropped: Vec<std::path::PathBuf> = i
                .raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect();
            (
                !i.raw.hovered_files.is_empty(),
                dropped,
                i.raw.dropped_files.len(),
            )
        });
        if !dropped_paths.is_empty() {
            self.add_paths(&dropped_paths);
        } else if dropped_count > 0 {
            self.notice = Some((
                "仅支持拖入本地文件，请点击按钮从系统文件框中选择".to_string(),
                true,
                Instant::now(),
            ));
        }

        let cfg = self.controller.config();
        let status = self.controller.status();
        let files = self.state.snapshot();

        // 公网隧道首次就绪且用户未手动切换过时，自动切到公网二维码
        if !self.user_picked_tab
            && matches!(status.public, TunnelStatus::Ready(_))
            && self.selected_tab != ShareTab::Public
        {
            self.selected_tab = ShareTab::Public;
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(2.0);
            ui.vertical_centered(|ui| {
                ui.heading(RichText::new("FlyFile 文件共享").size(21.0));
                ui.label(
                    RichText::new("独立控制局域网与公网分享，手机扫码即可下载")
                        .size(12.5)
                        .weak(),
                );
            });

            ui.add_space(10.0);
            egui::Frame::group(ui.style())
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(RichText::new("局域网分享").strong().size(14.0));
                            let lan_hint = if status.lan_active {
                                "同一 Wi-Fi 设备可直连，速度最快"
                            } else {
                                "已关闭，局域网设备无法访问"
                            };
                            ui.label(RichText::new(lan_hint).size(11.5).weak());
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if toggle_switch(ui, cfg.lan).clicked() {
                                self.controller.set_lan(!cfg.lan);
                            }
                        });
                    });
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(RichText::new("公网分享").strong().size(14.0));
                            let (text, color) = match &status.public {
                                TunnelStatus::Disabled => (
                                    "未开启 · 开启后生成公网 HTTPS 链接".to_string(),
                                    ui.visuals().weak_text_color(),
                                ),
                                TunnelStatus::Starting => (
                                    "正在建立 Cloudflare 隧道...".to_string(),
                                    ui.visuals().hyperlink_color,
                                ),
                                TunnelStatus::Ready(_) => (
                                    "已连接 · 手机使用任意网络均可访问".to_string(),
                                    Color32::from_rgb(52, 168, 83),
                                ),
                                TunnelStatus::Failed(_) => (
                                    "连接失败 · 点击下方重试".to_string(),
                                    ui.visuals().error_fg_color,
                                ),
                            };
                            ui.label(RichText::new(text).size(11.5).color(color));
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if toggle_switch(ui, cfg.public).clicked() {
                                self.controller.set_public(!cfg.public);
                            }
                        });
                    });
                });

            if files.is_empty() {
                self.sync_qr(ctx, None);
                self.picker_card(ui);
                self.notice_banner(ui);

                if let Some(err) = &status.listen_error {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!("监听错误: {err}"))
                            .size(11.5)
                            .color(ui.visuals().error_fg_color),
                    );
                }

                // 弹性占位将底部按钮推到窗口底部，与分享中的布局保持一致
                let remaining = (ui.available_height() - 52.0).max(0.0);
                ui.allocate_space(egui::vec2(1.0, remaining));
            } else {
                ui.add_space(10.0);
                ui.vertical_centered(|ui| {
                    ui.horizontal(|ui| {
                        if ui
                            .selectable_label(self.selected_tab == ShareTab::Lan, "局域网二维码")
                            .clicked()
                        {
                            self.selected_tab = ShareTab::Lan;
                            self.user_picked_tab = true;
                        }
                        ui.add_space(8.0);
                        if ui
                            .selectable_label(self.selected_tab == ShareTab::Public, "公网二维码")
                            .clicked()
                        {
                            self.selected_tab = ShareTab::Public;
                            self.user_picked_tab = true;
                        }
                    });
                });
                ui.add_space(8.0);

                match self.selected_tab {
                    ShareTab::Lan => {
                        if cfg.lan && status.lan_active {
                            if let Some(url) = status.lan_url.as_deref() {
                                self.sync_qr(ctx, Some(url));
                                self.link_row(ui, "lan", "链接", url);
                                ui.add_space(10.0);
                                self.qr_panel(ui, 190.0);
                            }
                        } else if cfg.lan {
                            self.sync_qr(ctx, None);
                            self.placeholder(ui, "正在启动局域网服务...", "正在绑定监听端口", None);
                        } else {
                            self.sync_qr(ctx, None);
                            self.placeholder(
                                ui,
                                "局域网分享已关闭",
                                "开启后，同一 Wi-Fi 下的手机可直接高速下载",
                                Some(("开启局域网分享", |c| c.set_lan(true))),
                            );
                        }
                    }
                    ShareTab::Public => match &status.public {
                        TunnelStatus::Ready(url) => {
                            self.sync_qr(ctx, Some(url));
                            self.link_row(ui, "public", "公网", url);
                            ui.add_space(10.0);
                            self.qr_panel(ui, 190.0);
                        }
                        TunnelStatus::Starting => {
                            self.sync_qr(ctx, None);
                            ui.add_space(28.0);
                            ui.vertical_centered(|ui| {
                                ui.spinner();
                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new("正在建立 Cloudflare 公网隧道...")
                                        .size(15.0)
                                        .strong(),
                                );
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new("通常需要 5~15 秒，就绪后自动生成公网二维码")
                                        .size(12.0)
                                        .weak(),
                                );
                            });
                            ui.add_space(28.0);
                        }
                        TunnelStatus::Failed(err) => {
                            self.sync_qr(ctx, None);
                            ui.add_space(12.0);
                            ui.vertical_centered(|ui| {
                                ui.label(RichText::new("公网隧道建立失败").size(15.0).strong());
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new(err)
                                        .size(11.5)
                                        .color(ui.visuals().error_fg_color),
                                );
                                ui.add_space(12.0);
                                if ui.button("重试公网连接").clicked() {
                                    self.controller.retry_public();
                                }
                            });
                            ui.add_space(12.0);
                        }
                        TunnelStatus::Disabled => {
                            self.sync_qr(ctx, None);
                            self.placeholder(
                                ui,
                                "公网分享已关闭",
                                "开启后生成公网 HTTPS 链接，无需同一 Wi-Fi，5G 也能下载",
                                Some(("开启公网分享", |c| c.set_public(true))),
                            );
                        }
                    },
                }

                if let Some(err) = &status.listen_error {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!("监听错误: {err}"))
                            .size(11.5)
                            .color(ui.visuals().error_fg_color),
                    );
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                let total_size: u64 = files.iter().map(|f| f.size).sum();
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "共享文件（{} 个，共 {}）",
                            files.len(),
                            human_size(total_size)
                        ))
                        .strong()
                        .size(14.0),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("＋ 添加文件").clicked() {
                            self.pick_files();
                        }
                    });
                });
                self.notice_banner(ui);
                ui.add_space(4.0);

                let bottom_height = 52.0;
                egui::ScrollArea::vertical()
                    .max_height((ui.available_height() - bottom_height).max(50.0))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let mut remove_id = None;
                        for file in &files {
                            let count = file.downloads.load(Ordering::Relaxed);
                            let has_same_name =
                                files.iter().filter(|f| f.name == file.name).count() > 1;
                            let mut meta = human_size(file.size);
                            if has_same_name && let Some(parent) = file.parent_label() {
                                meta.push_str(&format!(" · 来自 {parent}"));
                            }

                            egui::Frame::group(ui.style())
                                .inner_margin(egui::Margin::symmetric(10, 8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui.small_button("移除").clicked() {
                                                remove_id = Some(file.id);
                                            }
                                            ui.add_space(4.0);
                                            let status = if count > 0 {
                                                RichText::new(format!("已下载 {count} 次"))
                                                    .size(12.0)
                                                    .color(ui.visuals().hyperlink_color)
                                            } else {
                                                RichText::new("待下载").size(12.0).weak()
                                            };
                                            ui.label(status);
                                            ui.add_space(8.0);

                                            let remaining = ui.available_width();
                                            ui.allocate_ui(egui::vec2(remaining, 0.0), |ui| {
                                                ui.vertical(|ui| {
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(&file.name)
                                                                .size(14.0)
                                                                .strong(),
                                                        )
                                                        .truncate(),
                                                    )
                                                    .on_hover_text(file.path.display().to_string());
                                                    ui.label(RichText::new(meta).size(12.0).weak());
                                                });
                                            });
                                        },
                                    );
                                });
                            ui.add_space(4.0);
                        }
                        if let Some(id) = remove_id {
                            self.state.remove(id);
                        }
                    });
            }

            ui.add_space(8.0);
            ui.vertical_centered(|ui| {
                let quit_label = if files.is_empty() {
                    "退出"
                } else {
                    "停止共享并退出"
                };
                if ui
                    .add_sized(
                        [ui.available_width() - 24.0, 34.0],
                        egui::Button::new(RichText::new(quit_label).size(14.0)),
                    )
                    .clicked()
                {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });

        // 文件拖入悬停时显示高亮遮罩提示
        if hovering_files {
            let screen = ctx.screen_rect();
            egui::Area::new(egui::Id::new("flyfile-drop-overlay"))
                .order(egui::Order::Foreground)
                .interactable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .show(ctx, |ui| {
                    ui.painter().rect_filled(
                        screen,
                        0.0,
                        Color32::from_rgba_unmultiplied(15, 23, 42, 150),
                    );
                    let box_rect = egui::Rect::from_center_size(
                        screen.center(),
                        egui::vec2((screen.width() - 48.0).max(200.0), 140.0),
                    );
                    ui.painter().rect_filled(
                        box_rect,
                        14.0,
                        Color32::from_rgba_unmultiplied(30, 41, 59, 245),
                    );
                    ui.painter().rect_stroke(
                        box_rect,
                        14.0,
                        egui::Stroke::new(2.0_f32, Color32::from_rgb(96, 165, 250)),
                        egui::StrokeKind::Inside,
                    );
                    ui.scope_builder(
                        egui::UiBuilder::new().max_rect(box_rect).layout(
                            egui::Layout::centered_and_justified(egui::Direction::TopDown),
                        ),
                        |ui| {
                            ui.label(
                                RichText::new("松开鼠标，添加文件到共享列表")
                                    .size(16.0)
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                        },
                    );
                });
        }

        // 首帧先渲染主窗口，第二帧再自动弹出多选框，确保窗口已在屏幕就位
        self.frames_rendered += 1;
        if self.auto_pick_pending && self.frames_rendered >= 2 {
            self.auto_pick_pending = false;
            self.pick_files();
        }
    }
}

/// 绘制一个带平滑动画的 iOS 风格开关
fn toggle_switch(ui: &mut egui::Ui, on: bool) -> egui::Response {
    let size = egui::vec2(40.0, 22.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let t = ui.ctx().animate_bool(response.id, on);

    let track_color = if on {
        Color32::from_rgb(52, 199, 89)
    } else {
        ui.visuals().widgets.inactive.bg_fill
    };
    ui.painter()
        .rect_filled(rect, rect.height() / 2.0, track_color);
    ui.painter().rect_stroke(
        rect,
        rect.height() / 2.0,
        ui.visuals().widgets.inactive.bg_stroke,
        egui::StrokeKind::Inside,
    );

    let radius = rect.height() / 2.0 - 2.5;
    let x = egui::lerp(
        (rect.left() + radius + 2.0)..=(rect.right() - radius - 2.0),
        t,
    );
    ui.painter()
        .circle_filled(egui::pos2(x, rect.center().y), radius, Color32::WHITE);

    response
}

/// 将系统 CJK 字体追加为回退字体，保证中文文件名与界面文本正常显示
fn install_cjk_fonts(ctx: &egui::Context) {
    const CANDIDATES: &[&str] = &[
        // macOS
        "/System/Library/Fonts/PingFang.ttc",
        "/System/Library/Fonts/STHeiti Medium.ttc",
        "/System/Library/Fonts/Hiragino Sans GB.ttc",
        "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        // Windows
        "C:\\Windows\\Fonts\\msyh.ttc",
        "C:\\Windows\\Fonts\\simhei.ttf",
        // Linux
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
    ];

    for path in CANDIDATES {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = FontDefinitions::default();
            fonts.font_data.insert(
                "system-cjk".to_string(),
                std::sync::Arc::new(FontData::from_owned(bytes)),
            );
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                if let Some(list) = fonts.families.get_mut(&family) {
                    list.push("system-cjk".to_string());
                }
            }
            ctx.set_fonts(fonts);
            return;
        }
    }
}

/// 将 URL 编码为带 4 模块静区（quiet zone）的高清二维码纹理
fn build_qr_texture(ctx: &egui::Context, url: &str) -> Option<TextureHandle> {
    let code = qrcode::QrCode::new(url.as_bytes()).ok()?;
    let width = code.width();
    let colors = code.to_colors();

    let quiet = 4usize;
    let scale = 8usize;
    let modules = width + quiet * 2;
    let side = modules * scale;
    let mut image = egui::ColorImage::new([side, side], Color32::WHITE);

    for y in 0..width {
        for x in 0..width {
            if colors[y * width + x] == qrcode::Color::Dark {
                for dy in 0..scale {
                    let row_start = ((y + quiet) * scale + dy) * side + (x + quiet) * scale;
                    image.pixels[row_start..row_start + scale].fill(Color32::BLACK);
                }
            }
        }
    }

    Some(ctx.load_texture("flyfile-qr", image, egui::TextureOptions::NEAREST))
}

#[cfg(test)]
mod tests {
    #[test]
    fn generates_qr_matrix_for_url() {
        let code = qrcode::QrCode::new(b"http://192.168.1.5:8080").unwrap();
        assert!(code.width() >= 21);
        assert_eq!(code.to_colors().len(), code.width() * code.width());
    }
}
