use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use tokio_util::io::ReaderStream;

/// RFC 5987 attr-char：保留 ALPHA / DIGIT / "!#$&+-.^_`|~"，其余字符百分号编码
const RFC5987_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'%')
    .add(b'\'')
    .add(b'(')
    .add(b')')
    .add(b'*')
    .add(b',')
    .add(b'/')
    .add(b':')
    .add(b';')
    .add(b'<')
    .add(b'=')
    .add(b'>')
    .add(b'?')
    .add(b'@')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'{')
    .add(b'}')
    .add(0x7f);

#[derive(Debug, Clone)]
pub struct SharedFile {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub downloads: Arc<AtomicU64>,
}

#[derive(Debug, Clone)]
pub struct AppState {
    pub files: Arc<Vec<SharedFile>>,
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index_handler))
        .route("/download/{index}", get(download_handler))
        .with_state(state)
}

async fn index_handler(State(state): State<AppState>) -> Html<String> {
    Html(render_index_page(&state.files))
}

async fn download_handler(
    State(state): State<AppState>,
    Path(index): Path<usize>,
) -> Result<Response, StatusCode> {
    let file = state.files.get(index).ok_or(StatusCode::NOT_FOUND)?;

    let tokio_file = tokio::fs::File::open(&file.path)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let size = tokio_file
        .metadata()
        .await
        .map(|m| m.len())
        .unwrap_or(file.size);

    file.downloads.fetch_add(1, Ordering::Relaxed);

    let mime = mime_guess::from_path(&file.path).first_or_octet_stream();
    let disposition = content_disposition(&file.name);

    let mut headers = HeaderMap::new();
    if let Ok(value) = HeaderValue::from_str(mime.as_ref()) {
        headers.insert(header::CONTENT_TYPE, value);
    }
    if let Ok(value) = HeaderValue::from_str(&size.to_string()) {
        headers.insert(header::CONTENT_LENGTH, value);
    }
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }

    let stream = ReaderStream::new(tokio_file);
    Ok((StatusCode::OK, headers, Body::from_stream(stream)).into_response())
}

/// 生成兼容中文文件名的 RFC 5987 Content-Disposition 头
pub fn content_disposition(filename: &str) -> String {
    let ascii_fallback: String = filename
        .chars()
        .map(|c| {
            if c == ' ' || (c.is_ascii_graphic() && c != '"' && c != '\\') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let encoded = utf8_percent_encode(filename, RFC5987_ENCODE_SET);
    format!("attachment; filename=\"{ascii_fallback}\"; filename*=UTF-8''{encoded}")
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if size >= 100.0 {
        format!("{size:.0} {}", UNITS[unit])
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn render_index_page(files: &[SharedFile]) -> String {
    let mut items = String::new();
    for (idx, file) in files.iter().enumerate() {
        let name = escape_html(&file.name);
        let size = human_size(file.size);
        items.push_str(&format!(
            r#"<li class="file-card">
  <div class="file-icon" aria-hidden="true">
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><polyline points="14 2 14 8 20 8"/></svg>
  </div>
  <div class="file-meta">
    <div class="file-name">{name}</div>
    <div class="file-size">{size}</div>
  </div>
  <a class="download-btn" href="/download/{idx}" download="{name}">
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="7 10 12 15 17 10"/><line x1="12" y1="15" x2="12" y2="3"/></svg>
    下载
  </a>
</li>"#
        ));
    }

    format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>FlyFile · 文件下载</title>
<style>
  :root {{
    color-scheme: light dark;
    --bg: #f4f6fb;
    --card: #ffffff;
    --text: #1c2333;
    --muted: #6b7280;
    --border: #e5e7eb;
    --accent: #2563eb;
    --accent-pressed: #1d4ed8;
    --icon-bg: #eff6ff;
  }}
  @media (prefers-color-scheme: dark) {{
    :root {{
      --bg: #0f172a;
      --card: #1e293b;
      --text: #f1f5f9;
      --muted: #94a3b8;
      --border: #334155;
      --accent: #3b82f6;
      --accent-pressed: #2563eb;
      --icon-bg: #1e3a8a55;
    }}
  }}
  * {{ box-sizing: border-box; }}
  body {{
    margin: 0;
    min-height: 100vh;
    background: var(--bg);
    color: var(--text);
    font-family: -apple-system, BlinkMacSystemFont, "PingFang SC", "Segoe UI", Roboto, "Helvetica Neue", Arial, sans-serif;
    display: flex;
    flex-direction: column;
    align-items: center;
    padding: 32px 16px calc(24px + env(safe-area-inset-bottom));
  }}
  main {{ width: 100%; max-width: 520px; }}
  header {{ text-align: center; margin-bottom: 24px; }}
  .logo {{
    width: 52px; height: 52px; margin: 0 auto 12px;
    border-radius: 14px; background: var(--accent); color: #fff;
    display: flex; align-items: center; justify-content: center;
  }}
  .logo svg {{ width: 28px; height: 28px; }}
  h1 {{ font-size: 20px; margin: 0 0 6px; font-weight: 600; }}
  .subtitle {{ margin: 0; font-size: 13px; color: var(--muted); line-height: 1.5; }}
  ul {{ list-style: none; padding: 0; margin: 0; display: flex; flex-direction: column; gap: 12px; }}
  .file-card {{
    background: var(--card);
    border: 1px solid var(--border);
    border-radius: 14px;
    padding: 16px;
    display: flex;
    align-items: center;
    gap: 12px;
  }}
  .file-icon {{
    flex-shrink: 0; width: 42px; height: 42px; border-radius: 10px;
    background: var(--icon-bg); color: var(--accent);
    display: flex; align-items: center; justify-content: center;
  }}
  .file-icon svg {{ width: 22px; height: 22px; }}
  .file-meta {{ flex: 1; min-width: 0; }}
  .file-name {{ font-size: 15px; font-weight: 500; word-break: break-all; line-height: 1.4; }}
  .file-size {{ font-size: 12px; color: var(--muted); margin-top: 4px; }}
  .download-btn {{
    flex-shrink: 0;
    display: inline-flex; align-items: center; gap: 5px;
    background: var(--accent); color: #fff; text-decoration: none;
    font-size: 14px; font-weight: 500;
    padding: 9px 14px; border-radius: 10px;
    -webkit-tap-highlight-color: transparent;
  }}
  .download-btn:active {{ background: var(--accent-pressed); }}
  .download-btn svg {{ width: 16px; height: 16px; }}
  footer {{ text-align: center; margin-top: 24px; font-size: 12px; color: var(--muted); }}
</style>
</head>
<body>
<main>
  <header>
    <div class="logo">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M4 14.899A7 7 0 1 1 15.71 8h1.79a4.5 4.5 0 0 1 2.5 8.242"/><path d="M12 12v9"/><path d="m8 17 4 4 4-4"/></svg>
    </div>
    <h1>FlyFile 局域网共享</h1>
    <p class="subtitle">共 {count} 个文件 · 数据仅在当前局域网内直接传输</p>
  </header>
  <ul>
    {items}
  </ul>
  <footer>由 FlyFile 提供支持 · 下载完成后可在电脑端关闭窗口停止共享</footer>
</main>
</body>
</html>"#,
        count = files.len(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use tower::ServiceExt;

    fn test_state() -> (AppState, PathBuf) {
        let dir = std::env::temp_dir().join(format!("flyfile-server-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("中文 文件.txt");
        std::fs::write(&path, b"flyfile-payload").unwrap();
        let size = std::fs::metadata(&path).unwrap().len();
        let state = AppState {
            files: Arc::new(vec![SharedFile {
                path: path.clone(),
                name: "中文 文件.txt".into(),
                size,
                downloads: Arc::new(AtomicU64::new(0)),
            }]),
        };
        (state, dir)
    }

    #[test]
    fn encodes_content_disposition_and_escapes_html() {
        let cd = content_disposition("中文 \"a\".txt");
        assert!(cd.starts_with("attachment; filename=\"__ _a_.txt\";"));
        assert!(cd.contains("filename*=UTF-8''%E4%B8%AD%E6%96%87%20%22a%22.txt"));
        assert_eq!(escape_html("<b>&\"x\""), "&lt;b&gt;&amp;&quot;x&quot;");
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(2048), "2.0 KB");
    }

    #[tokio::test]
    async fn serves_index_and_streams_download_with_headers() {
        let (state, dir) = test_state();
        let counter = state.files[0].downloads.clone();
        let app = build_router(state);

        let res = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let html = String::from_utf8(
            to_bytes(res.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(html.contains("中文 文件.txt"));
        assert!(html.contains("/download/0"));

        let res = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/download/0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let cd = res.headers()[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .to_string();
        assert!(cd.contains("filename*=UTF-8''"));
        assert_eq!(
            res.headers()[header::CONTENT_LENGTH],
            b"flyfile-payload".len().to_string()
        );
        let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        assert_eq!(&bytes[..], b"flyfile-payload");
        assert_eq!(counter.load(Ordering::Relaxed), 1);

        let res = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/download/99")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
