use std::net::IpAddr;
use std::path::PathBuf;

use anyhow::Result;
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
    /// 要共享的文件路径（支持传入多个文件；留空则在弹窗中选择）
    #[arg(value_name = "FILE")]
    pub files: Vec<PathBuf>,

    /// HTTP 服务端口（若被占用则自动选择可用端口）
    #[arg(short, long, default_value_t = 9236, value_name = "PORT")]
    pub port: u16,

    /// 局域网模式绑定地址（默认 0.0.0.0 允许局域网设备访问）
    #[arg(short, long, default_value = "0.0.0.0", value_name = "IP")]
    pub bind: IpAddr,

    /// 启动时同时开启公网隧道（需安装 cloudflared；默认也可在弹窗中点击「公网二维码」标签页按需开启）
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
    paths
        .iter()
        .map(|path| SharedFile::from_path(path))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn allows_empty_files_and_parses_multiple_files() {
        let cli = Cli::try_parse_from(["flyfile"]).unwrap();
        assert!(cli.files.is_empty());
        assert_eq!(cli.port, 9236);

        let cli = Cli::try_parse_from(["flyfile", "--tunnel", "a.pdf", "b.zip"]).unwrap();
        assert_eq!(
            cli.files,
            vec![PathBuf::from("a.pdf"), PathBuf::from("b.zip")]
        );
        assert!(cli.initial_config().lan);
        assert!(cli.initial_config().public);
    }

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
