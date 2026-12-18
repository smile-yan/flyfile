# FlyFile

基于 Rust 的文件共享工具。启动后自动弹出原生窗口，可直接在弹窗中多选或拖入要共享的文件，也可通过命令行指定文件；手机扫码即可打开下载页，将文件流式下载到移动端。

**局域网分享与公网分享相互独立，可在弹窗内随时单独开启或关闭，也可同时开启：**
- **局域网分享（默认开启）**：手机与电脑连接同一 Wi-Fi 时直接传输，速度取决于本地 Wi-Fi，数据不经过云端。
- **公网分享（按需开启）**：通过 Cloudflare Quick Tunnel 生成公网 `https://` 链接，手机使用 5G/4G 或任意网络均可访问，可绕开局域网 AP 隔离、内网 DNS 异常及微信裸 IP 拦截等问题。文件仍从本机实时流式发出，不在云端落盘存储。
  - 若仅开启公网分享而关闭局域网分享，本地服务会自动切换为仅监听 `127.0.0.1`，不再对局域网开放端口。
  - 若两者均关闭，本地监听端口与公网隧道都会完全停止。

## 功能特性

- **双通道独立开关**：弹窗顶部提供局域网与公网两个独立开关，运行中实时启停，无需重启程序。
- **双二维码切换**：支持在「局域网二维码」与「公网二维码」之间一键切换，分别复制对应链接。
- **弹窗选文件与多文件共享**：启动时无需指定路径，在弹窗中调起系统文件框多选文件，或直接拖入窗口；分享过程中可随时添加、移除文件，自动去重并保留各文件下载次数。
- **原生弹窗展示**：基于 `eframe/egui` 弹出独立桌面窗口，展示高清二维码、访问链接与实时下载次数，支持中文文件名显示。
- **移动端友好下载页**：自适应手机屏幕（支持深色模式），点击按钮即可下载。
- **大文件流式传输**：边读边发，不会将大文件一次性载入内存；自动处理中文文件名的下载编码。
- **端口自动回退**：默认使用 `8080` 端口，若被占用则自动分配可用端口。

## 下载与安装

在 [GitHub Releases](https://github.com/smile-yan/flyfile/releases) 页面可下载各平台的安装包。**安装包已内置 `cloudflared`**，无需额外安装即可使用公网分享：

| 平台 | 安装包 | 说明 |
| --- | --- | --- |
| **macOS**（Apple Silicon / Intel 通用） | `FlyFile-<版本>-macos-universal.dmg` | 打开后将 `FlyFile.app` 拖入「应用程序」 |
| | `flyfile-<版本>-macos-universal.tar.gz` | 命令行便携版，保持 `flyfile` 与 `cloudflared` 同目录 |
| **Windows**（x86_64） | `FlyFile-<版本>-windows-x86_64-setup.exe` | 安装向导，支持开始菜单/桌面快捷方式、可选加入 `PATH` |
| | `flyfile-<版本>-windows-x86_64.zip` | 免安装版，解压后运行 `flyfile.exe` |
| **Linux**（x86_64） | `.deb` / `.rpm` | 分别适用于 Debian/Ubuntu 与 Fedora/RHEL/openSUSE |
| | `flyfile-<版本>-linux-x86_64.tar.gz` | 通用便携版（需系统具备 GTK3 / OpenGL 运行库） |

每个版本均附带 `SHA256SUMS.txt` 供校验文件完整性。

> **macOS 首次运行提示**：当前安装包未使用 Apple 开发者证书公证。若系统提示“无法打开”或“已损坏”，请在终端执行：
> ```bash
> xattr -dr com.apple.quarantine /Applications/FlyFile.app
> ```
> 若希望在终端直接使用 `flyfile` 命令，可建立软链接：
> ```bash
> sudo ln -sf /Applications/FlyFile.app/Contents/MacOS/flyfile /usr/local/bin/flyfile
> ```
>
> **Windows SmartScreen 提示**：未签名程序可能触发 SmartScreen 拦截，点击「更多信息」→「仍要运行」即可。

## 构建

需要安装 Rust 工具链（[rustup](https://rustup.rs/)）：

```bash
cargo build --release
```

编译产物位于 `target/release/flyfile`。

如需使用公网分享，还需安装 `cloudflared`（使用上方 Release 安装包则已内置，无需单独安装）：

```bash
brew install cloudflared
```

## 使用方法

通过命令行参数指定**启动时的初始开关状态**（文件路径可留空，稍后在弹窗中选择），运行中可随时在弹窗顶部调整：

```bash
# 推荐：不指定文件，启动后在弹窗中选择（支持多选、拖入文件）
flyfile

# 默认：仅开启局域网分享
flyfile ./document.pdf

# 启动时同时开启局域网 + 公网分享（也可不带文件，稍后在弹窗中选择）
flyfile --tunnel ./document.pdf

# 启动时仅开启公网分享（本地仅监听 127.0.0.1）
flyfile --public-only ./document.pdf

# 同时共享多个文件并指定端口
flyfile --tunnel -p 12093 ./photo.zip ./视频.mp4
```

运行后：
1. 若启动时未指定文件，会自动弹出系统文件选择框（可用 `Cmd` / `Ctrl` 或 `Shift` 多选）；取消后也可在窗口中点击“选择文件（可多选）”，或直接将多个文件拖入窗口。若手机提前扫码打开下载页，页面会提示等待并每 3 秒自动刷新。
2. 在弹窗顶部通过开关控制「局域网分享」与「公网分享」，公网隧道建立通常需要 5~15 秒，失败时可点击“重试公网连接”。
3. 切换下方 Tab 选择「局域网二维码」或「公网二维码」，用手机相机或浏览器（推荐 Safari / Chrome）扫码。
4. 打开下载页后点击“下载”即可。分享过程中可点击文件列表右上角的“＋ 添加文件”继续追加，或点击单个文件右侧的“移除”停止共享该文件，弹窗中会实时显示每个文件的下载次数。
5. 下载完成后，在电脑端关闭弹窗（或点击“停止共享并退出”）即可停止本地服务并关闭隧道。

> **macOS 提示**：首次运行时，如果系统弹出“是否允许 flyfile 接受传入网络连接？”的防火墙提示，请选择**允许**。
>
> **排障提示**：如果局域网模式扫码提示“无法解析域名”或无法连接，通常是路由器开启了 AP 隔离、手机开启了 VPN/私人 DNS，或使用了微信内置浏览器。开启公网分享并用系统浏览器打开即可解决绝大多数此类问题。

## 开发与测试

```bash
cargo test
cargo clippy
cargo fmt
```

## 发布新版本

仓库配置了 GitHub Actions 发版流水线（[`.github/workflows/release.yml`](.github/workflows/release.yml)）：

1. 修改 `Cargo.toml` 中的 `version`（例如 `0.1.0`），提交并推送到 `main` 分支。
2. 创建并推送与版本号一致的 `v*` 标签：
   ```bash
   git tag v0.1.0
   git push origin v0.1.0
   ```
3. 流水线会自动执行代码格式检查、Clippy 与测试，随后在 macOS、Windows、Linux 三个平台并行构建安装包（自动下载并内置对应平台的 `cloudflared`），最后创建 GitHub Release 并上传全部安装包与 `SHA256SUMS.txt`。
   - 若标签版本与 `Cargo.toml` 不一致，流水线会在准备阶段直接报错终止。
   - 版本号包含 `-`（如 `0.2.0-rc.1`）时会自动标记为 Pre-release。
4. **手动试跑**：也可在 GitHub 仓库的 **Actions → Release → Run workflow** 中手动触发。不填标签时仅构建并上传构建产物（Artifacts），不会发布 Release；填写已有标签（如 `v0.1.0`）则可补发或覆盖更新该 Release 的安装包。

打包相关配置位于 `packaging/` 目录：
- `macos/`：`Info.plist` 与 `build-dmg.sh`（生成通用二进制、ad-hoc 签名 `.app`、DMG 与便携压缩包，可在 macOS 本地直接运行）
- `windows/`：`installer.iss`（Inno Setup 安装脚本）
- `linux/`：`flyfile.desktop`（桌面入口）；`.deb` / `.rpm` 文件清单配置在 `Cargo.toml` 的 `[package.metadata.deb]` 与 `[package.metadata.generate-rpm]` 中
