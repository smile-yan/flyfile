use std::path::{Path as FsPath, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::task::{Context as TaskContext, Poll};

use anyhow::{Context, Result, bail};
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use tokio::io::{AsyncRead, ReadBuf};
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
    pub id: u64,
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub downloads: Arc<AtomicU64>,
}

impl SharedFile {
    /// 校验共享路径并读取文件元数据（ID 在加入 AppState 时统一分配）
    pub fn from_path(path: &FsPath) -> Result<Self> {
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

        Ok(Self {
            id: 0,
            path: canonical,
            name,
            size: metadata.len(),
            downloads: Arc::new(AtomicU64::new(0)),
        })
    }

    /// 同名文件冲突时用于区分的上级目录名
    pub fn parent_label(&self) -> Option<String> {
        self.path
            .parent()
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
    }
}

/// 批量添加文件的结果统计
#[derive(Debug, Default)]
pub struct AddFilesOutcome {
    pub added: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct AppState {
    inner: Arc<RwLock<SharedFiles>>,
}

#[derive(Debug, Default)]
struct SharedFiles {
    next_id: u64,
    files: Vec<SharedFile>,
}

impl AppState {
    pub fn new(mut files: Vec<SharedFile>) -> Self {
        for (idx, file) in files.iter_mut().enumerate() {
            file.id = idx as u64;
        }
        Self {
            inner: Arc::new(RwLock::new(SharedFiles {
                next_id: files.len() as u64,
                files,
            })),
        }
    }

    /// 获取当前文件列表快照（浅克隆，避免流式传输期间持有读锁）
    pub fn snapshot(&self) -> Vec<SharedFile> {
        self.inner
            .read()
            .map(|guard| guard.files.clone())
            .unwrap_or_default()
    }

    pub fn get(&self, id: u64) -> Option<SharedFile> {
        self.inner
            .read()
            .ok()
            .and_then(|guard| guard.files.iter().find(|f| f.id == id).cloned())
    }

    /// 批量添加文件：按规范化路径去重，保留已有文件的下载计数
    pub fn add_paths(&self, paths: &[PathBuf]) -> AddFilesOutcome {
        let mut outcome = AddFilesOutcome::default();
        let mut candidates = Vec::new();
        for path in paths {
            match SharedFile::from_path(path) {
                Ok(file) => candidates.push(file),
                Err(err) => outcome.errors.push(format!("{err:#}")),
            }
        }
        if candidates.is_empty() {
            return outcome;
        }

        if let Ok(mut guard) = self.inner.write() {
            for mut file in candidates {
                if guard.files.iter().any(|f| f.path == file.path) {
                    outcome.skipped += 1;
                    continue;
                }
                file.id = guard.next_id;
                guard.next_id += 1;
                guard.files.push(file);
                outcome.added += 1;
            }
        } else {
            outcome.errors.push("文件列表锁已损坏".to_string());
        }
        outcome
    }

    /// 按 ID 移除文件，不影响其他文件的下载链接
    pub fn remove(&self, id: u64) -> bool {
        if let Ok(mut guard) = self.inner.write() {
            let before = guard.files.len();
            guard.files.retain(|f| f.id != id);
            return guard.files.len() != before;
        }
        false
    }
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index_handler))
        .route("/download/{id}", get(download_handler))
        .with_state(state)
}

async fn index_handler(State(state): State<AppState>) -> Html<String> {
    Html(render_index_page(&state.snapshot()))
}

async fn download_handler(
    method: Method,
    State(state): State<AppState>,
    Path(id): Path<u64>,
) -> Result<Response, StatusCode> {
    let file = state.get(id).ok_or(StatusCode::NOT_FOUND)?;

    let tokio_file = tokio::fs::File::open(&file.path)
        .await
        .map_err(|_| StatusCode::NOT_FOUND)?;
    let size = tokio_file
        .metadata()
        .await
        .map(|m| m.len())
        .unwrap_or(file.size);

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

    // HEAD 仅用于探测元信息，不产生实际下载，也不计数
    if method == Method::HEAD {
        return Ok((StatusCode::OK, headers, Body::empty()).into_response());
    }

    // 仅在响应完整传输完毕（读到 EOF）时计数，客户端中断不计数
    let reader = CountingReader::new(tokio_file, file.downloads.clone());
    let stream = ReaderStream::new(reader);
    Ok((StatusCode::OK, headers, Body::from_stream(stream)).into_response())
}

/// 读取到 EOF 时才累加下载计数的包装器；发生读取错误或提前断开会自动放弃计数
struct CountingReader {
    inner: tokio::fs::File,
    counter: Option<Arc<AtomicU64>>,
}

impl CountingReader {
    fn new(inner: tokio::fs::File, counter: Arc<AtomicU64>) -> Self {
        Self {
            inner,
            counter: Some(counter),
        }
    }
}

impl AsyncRead for CountingReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        match &result {
            Poll::Ready(Ok(())) => {
                if buf.filled().len() == before
                    && let Some(counter) = self.counter.take()
                {
                    counter.fetch_add(1, Ordering::Relaxed);
                }
            }
            Poll::Ready(Err(_)) => {
                self.counter.take();
            }
            Poll::Pending => {}
        }
        result
    }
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
    // 空列表时让手机页定时刷新，电脑端添加文件后无需手动刷新即可看到列表
    let refresh_meta = if files.is_empty() {
        "<meta http-equiv=\"refresh\" content=\"3\">"
    } else {
        ""
    };

    let mut items = String::new();
    for file in files {
        let name = escape_html(&file.name);
        let mut size = human_size(file.size);
        if files.iter().filter(|f| f.name == file.name).count() > 1
            && let Some(parent) = file.parent_label()
        {
            size.push_str(&format!(" · 来自 {}", escape_html(&parent)));
        }
        items.push_str(&format!(
            r#"<li class="file-card">
  <div class="file-icon" aria-hidden="true">
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><polyline points="14 2 14 8 20 8"/></svg>
  </div>
  <div class="file-meta">
    <div class="file-name">{name}</div>
    <div class="file-size">{size}</div>
  </div>
  <a class="download-btn" href="/download/{id}" download="{name}">
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="7 10 12 15 17 10"/><line x1="12" y1="15" x2="12" y2="3"/></svg>
    下载
  </a>
</li>"#,
            id = file.id,
        ));
    }

    let (subtitle, content) = if files.is_empty() {
        (
            "等待分享者添加文件".to_string(),
            r#"<div class="empty-card">
    <p class="empty-title">暂未选择共享文件</p>
    <p class="empty-hint">请在电脑端的 FlyFile 窗口中选择文件<br>本页面将每 3 秒自动刷新</p>
  </div>"#
                .to_string(),
        )
    } else {
        (
            format!("共 {} 个文件 · 点击按钮即可下载", files.len()),
            format!("<ul>\n{items}\n  </ul>"),
        )
    };

    format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
{refresh_meta}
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
  .empty-card {{
    background: var(--card);
    border: 1px dashed var(--border);
    border-radius: 14px;
    padding: 36px 20px;
    text-align: center;
  }}
  .empty-title {{ font-size: 15px; font-weight: 500; margin: 0 0 8px; }}
  .empty-hint {{ font-size: 13px; color: var(--muted); margin: 0; line-height: 1.6; }}
  footer {{ text-align: center; margin-top: 24px; font-size: 12px; color: var(--muted); }}
</style>
</head>
<body>
<main>
  <header>
    <div class="logo">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M4 14.899A7 7 0 1 1 15.71 8h1.79a4.5 4.5 0 0 1 2.5 8.242"/><path d="M12 12v9"/><path d="m8 17 4 4 4-4"/></svg>
    </div>
    <h1>FlyFile 文件共享</h1>
    <p class="subtitle">{subtitle}</p>
  </header>
  {content}
  <footer>由 FlyFile 提供支持 · 下载完成后可在电脑端关闭窗口停止共享</footer>
</main>
</body>
</html>"#,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use tower::ServiceExt;

    fn test_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("flyfile-server-test-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn test_state() -> (AppState, PathBuf) {
        let dir = test_dir("single");
        let path = dir.join("中文 文件.txt");
        std::fs::write(&path, b"flyfile-payload").unwrap();
        let state = AppState::new(vec![SharedFile::from_path(&path).unwrap()]);
        (state, dir)
    }

    async fn get_body(app: &Router, uri: &str) -> (StatusCode, String) {
        let res = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = res.status();
        let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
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
        let counter = state.get(0).unwrap().downloads;
        let app = build_router(state.clone());

        let (status, html) = get_body(&app, "/").await;
        assert_eq!(status, StatusCode::OK);
        assert!(!html.contains("http-equiv=\"refresh\""));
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
        // 尚未读取响应体时不计数
        assert_eq!(counter.load(Ordering::Relaxed), 0);
        let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        assert_eq!(&bytes[..], b"flyfile-payload");
        assert_eq!(counter.load(Ordering::Relaxed), 1);

        // HEAD 探测不计入下载次数
        let res = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method(Method::HEAD)
                    .uri("/download/0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        assert!(bytes.is_empty());
        assert_eq!(counter.load(Ordering::Relaxed), 1);

        // 响应体未读完即丢弃（下载中断）不计数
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
        drop(res);
        assert_eq!(counter.load(Ordering::Relaxed), 1);

        // 移除唯一文件后回到空状态，手机页开启自动刷新
        assert!(state.remove(0));
        let (status, html) = get_body(&app, "/").await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("http-equiv=\"refresh\" content=\"3\""));
        assert!(html.contains("暂未选择共享文件"));

        let (status, _) = get_body(&app, "/download/99").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn add_dedup_and_remove_keep_stable_download_ids() {
        let dir = test_dir("multi");
        let dir_a = dir.join("a");
        let dir_b = dir.join("b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let file_a = dir_a.join("report.txt");
        let file_b = dir_b.join("report.txt");
        std::fs::write(&file_a, b"from-a").unwrap();
        std::fs::write(&file_b, b"from-b").unwrap();

        let state = AppState::new(Vec::new());
        let app = build_router(state.clone());

        let outcome = state.add_paths(&[
            file_a.clone(),
            file_b.clone(),
            file_a.clone(),
            dir_a.clone(),
        ]);
        assert_eq!(outcome.added, 2);
        assert_eq!(outcome.skipped, 1);
        assert_eq!(outcome.errors.len(), 1);

        let files = state.snapshot();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].id, 0);
        assert_eq!(files[1].id, 1);

        let (_, html) = get_body(&app, "/").await;
        assert!(html.contains("/download/0"));
        assert!(html.contains("/download/1"));
        assert!(html.contains("来自 a"));
        assert!(html.contains("来自 b"));

        // 移除靠前的文件后，其余文件的下载 ID 不发生偏移
        assert!(state.remove(0));
        assert!(!state.remove(0));
        let (status, _) = get_body(&app, "/download/0").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, body) = get_body(&app, "/download/1").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "from-b");

        // 重新添加同一路径会分配新 ID，不覆盖已有计数
        let outcome = state.add_paths(std::slice::from_ref(&file_a));
        assert_eq!(outcome.added, 1);
        assert_eq!(state.get(2).unwrap().name, "report.txt");
        let (status, body) = get_body(&app, "/download/2").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "from-a");

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
