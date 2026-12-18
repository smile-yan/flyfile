use std::net::IpAddr;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Parser;

use crate::server::SharedFile;
use crate::supervisor::ShareConfig;

/// 同时支持局域网与公网的二维码文件共享
#[derive(Debug, Parser)]
#[command(
    name = "flyfile",
    version,
    about = "同时支持局域网与公网的二维码文件共享（手机扫码即可下载）"
)]
pub struct Cli {
    /// 要共享的文件路径（支持传入多个文件）
    #[arg(required = true, value_name = "FILE")]
    pub files: Vec<PathBuf>,

    /// HTTP 服务端口（若被占用则自动选择可用端口）
    #[arg(short, long, default_value_t = 8080, value_name = "PORT")]
    pub port: u16,

    /// 局域网模式绑定地址（默认 0.0.0.0 允许局域网设备访问）
    #[arg(short, long, default_value = "0.0.0.0", value_name = "IP")]
    pub bind: IpAddr,

    /// 启动时同时开启公网隧道（需安装 cloudflared，运行中可在弹窗内独立开关）
    #[arg(short, long)]
    pub tunnel: bool,

    /// 启动时仅开启公网分享（本地仅监听 127.0.0.1，不开放局域网直连）
    #[arg(long, conflicts_with = "tunnel")]
    pub public_only: bool,
}

impl Cli {
    /// 根据命令行参数计算初始分享开关状态
    pub fn initial_config(&self) -> ShareConfig {
        if self.public_only {
            ShareConfig {
                lan: false,
                public: true,
            }
        } else {
            ShareConfig {
                lan: true,
                public: self.tunnel,
            }
        }
    }
}

/// 校验共享路径并读取文件元数据
pub fn validate_files(paths: &[PathBuf]) -> Result<Vec<SharedFile>> {
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        let metadata =
            std::fs::metadata(path).with_context(|| format!("无法访问文件: {}", path.display()))?;
        if !metadata.is_file() {
            bail!("不支持共享目录或非普通文件: {}", path.display());
        }
        let canonical = path
            .canonicalize()
            .with_context(|| format!("无法解析文件路径: {}", path.display()))?;
        let name = canonical
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "download".to_string());

        files.push(SharedFile {
            path: canonical,
            name,
            size: metadata.len(),
            downloads: Default::default(),
        });
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn rejects_missing_and_directory_paths() {
        let dir = std::env::temp_dir().join(format!("flyfile-cli-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();

        assert!(validate_files(&[dir.join("missing.txt")]).is_err());
        assert!(validate_files(std::slice::from_ref(&dir)).is_err());

        let file = dir.join("你好 test.txt");
        fs::write(&file, b"hello").unwrap();
        let shared = validate_files(&[file]).unwrap();
        assert_eq!(shared.len(), 1);
        assert_eq!(shared[0].name, "你好 test.txt");
        assert_eq!(shared[0].size, 5);

        fs::remove_dir_all(&dir).unwrap();
    }
}
