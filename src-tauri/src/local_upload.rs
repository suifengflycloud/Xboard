//! 本地图床：图片只保存在本机 `%LOCALAPPDATA%/x-board/uploads`，
//! 通过仅监听 127.0.0.1 的只读静态服务提供访问链接，不依赖账号、不联网。

use base64::Engine;
use sha2::Digest;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const B64: base64::engine::general_purpose::GeneralPurpose = base64::engine::general_purpose::STANDARD;
const MAX_BYTES: usize = 32 * 1024 * 1024;

static SERVER_PORT: OnceLock<u16> = OnceLock::new();
static PORT_LOCK: Mutex<()> = Mutex::new(());

pub fn default_uploads_dir() -> PathBuf {
    crate::settings::app_data_dir().join("uploads")
}

/// 图床存储目录：优先使用用户在「图床 → 存储位置」中自定义的目录，否则用默认目录
pub fn uploads_dir() -> PathBuf {
    if let Some(custom) = crate::settings::get_setting("image_bed_dir") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    default_uploads_dir()
}

/// 校验并创建目录，返回可写性检查结果
fn ensure_writable_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("创建目录失败: {e}"))?;
    let probe = dir.join(".xb_write_test");
    fs::write(&probe, b"ok").map_err(|e| format!("目录不可写: {e}"))?;
    let _ = fs::remove_file(&probe);
    Ok(())
}

#[tauri::command]
pub fn image_bed_get_dir() -> String {
    uploads_dir().to_string_lossy().to_string()
}

pub(crate) fn is_image_file(name: &str) -> bool {
    matches!(
        name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "avif"
    )
}

/// 切换存储目录时把旧目录里的图床图片迁移到新目录（同名文件不覆盖，跨盘自动回退复制+删除）
fn migrate_images(from: &Path, to: &Path) -> usize {
    if from == to {
        return 0;
    }
    let Ok(rd) = fs::read_dir(from) else {
        return 0;
    };
    let mut moved = 0;
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_image_file(&name) {
            continue;
        }
        let dest = to.join(&name);
        if dest.exists() {
            // 目标已有同名文件：内容一致则删除源文件（剪切完成），不一致则保留源文件避免覆盖
            let same = match (fs::read(&path), fs::read(&dest)) {
                (Ok(a), Ok(b)) => a == b,
                _ => false,
            };
            if same {
                let _ = fs::remove_file(&path);
                moved += 1;
            }
            continue;
        }
        if fs::rename(&path, &dest).is_ok() {
            moved += 1;
        } else if fs::copy(&path, &dest).is_ok() {
            let _ = fs::remove_file(&path);
            moved += 1;
        }
    }
    moved
}

/// 设置图床存储目录；传 None/空字符串恢复默认目录。切换时会把已有图片一起迁移过去。
#[tauri::command]
pub fn image_bed_set_dir(path: Option<String>) -> Result<String, String> {
    let custom = path.unwrap_or_default().trim().to_string();
    let old_dir = uploads_dir();
    let target = if custom.is_empty() {
        default_uploads_dir()
    } else {
        PathBuf::from(&custom)
    };
    ensure_writable_dir(&target)?;
    if target != old_dir {
        migrate_images(&old_dir, &target);
    }
    if custom.is_empty() {
        crate::settings::remove_setting("image_bed_dir")?;
    } else {
        crate::settings::set_setting("image_bed_dir", &custom)?;
    }
    Ok(target.to_string_lossy().to_string())
}

/// 应用启动时拉起本地图床服务，保证历史图片链接无需重新上传也能访问
pub fn init_on_startup() {
    let _ = ensure_server();
}

pub(crate) fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 120
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !name.contains("..")
}

fn content_type_for(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "avif" => "image/avif",
        _ => "application/octet-stream",
    }
}

fn ext_from_mime(mime: &str) -> Option<&'static str> {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "image/bmp" => Some("bmp"),
        "image/svg+xml" => Some("svg"),
        "image/x-icon" | "image/vnd.microsoft.icon" => Some("ico"),
        "image/avif" => Some("avif"),
        _ => None,
    }
}

fn ext_from_filename(filename: &str) -> Option<&'static str> {
    let ext = filename.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("png"),
        "jpg" | "jpeg" => Some("jpg"),
        "gif" => Some("gif"),
        "webp" => Some("webp"),
        "bmp" => Some("bmp"),
        "svg" => Some("svg"),
        "ico" => Some("ico"),
        "avif" => Some("avif"),
        _ => None,
    }
}

fn handle_client(mut stream: TcpStream) {
    let dir = uploads_dir();
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let mut buf = [0u8; 4096];
    let Ok(n) = stream.read(&mut buf) else {
        return;
    };
    if n == 0 {
        return;
    }
    let req = String::from_utf8_lossy(&buf[..n]);
    let first_line = req.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_path = parts.next().unwrap_or("");
    if method != "GET" && method != "HEAD" {
        let _ = write_response(&mut stream, 405, "text/plain; charset=utf-8", b"Method Not Allowed", method == "HEAD");
        return;
    }
    let path = raw_path.split('?').next().unwrap_or("");
    let name = path.trim_start_matches('/');
    if !is_safe_name(name) {
        let _ = write_response(&mut stream, 404, "text/plain; charset=utf-8", b"Not Found", method == "HEAD");
        return;
    }
    // 当前目录找不到时回退默认目录（兼容切换目录前的历史图片链接）
    let mut file = dir.join(name);
    if !file.is_file() {
        let fallback = default_uploads_dir().join(name);
        if fallback.is_file() {
            file = fallback;
        }
    }
    let Ok(bytes) = fs::read(&file) else {
        let _ = write_response(&mut stream, 404, "text/plain; charset=utf-8", b"Not Found", method == "HEAD");
        return;
    };
    let _ = write_response(&mut stream, 200, content_type_for(name), &bytes, method == "HEAD");
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
    head_only: bool,
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: max-age=31536000, immutable\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    if !head_only {
        stream.write_all(body)?;
    }
    let _ = stream.flush();
    Ok(())
}

fn ensure_server() -> Result<u16, String> {
    if let Some(port) = SERVER_PORT.get() {
        return Ok(*port);
    }
    let _guard = PORT_LOCK
        .lock()
        .map_err(|_| "启动本地图床服务失败".to_string())?;
    if let Some(port) = SERVER_PORT.get() {
        return Ok(*port);
    }
    let _ = fs::create_dir_all(uploads_dir());
    // 优先使用固定端口，保证重启后历史图片链接仍可访问；被占用时回退随机端口
    let listener = TcpListener::bind("127.0.0.1:18765")
        .or_else(|_| TcpListener::bind("127.0.0.1:0"))
        .map_err(|e| format!("启动本地图床服务失败: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("启动本地图床服务失败: {e}"))?
        .port();
    std::thread::Builder::new()
        .name("xb-local-upload".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                handle_client(stream);
            }
        })
        .map_err(|e| format!("启动本地图床服务失败: {e}"))?;
    let _ = SERVER_PORT.set(port);
    Ok(port)
}

/// 把 base64 图片保存到本机图床目录，返回本机可访问的 http://127.0.0.1:<port>/<file> 链接。
pub fn save_image(filename: &str, mime: &str, data: &str) -> Result<String, String> {
    let trimmed = data.trim();
    let payload = match trimmed.find(";base64,") {
        Some(idx) => &trimmed[idx + 8..],
        None => trimmed,
    };
    let bytes = B64
        .decode(payload.as_bytes())
        .map_err(|_| "图片数据解析失败".to_string())?;
    if bytes.is_empty() {
        return Err("图片内容为空".to_string());
    }
    if bytes.len() > MAX_BYTES {
        return Err("图片超过 32MB 限制".to_string());
    }
    let ext = ext_from_mime(mime)
        .or_else(|| ext_from_filename(filename))
        .unwrap_or("png");
    // 按图片内容哈希命名：同一张图片重复上传会复用同一个文件与链接，不再每次生成新文件
    let digest = sha2::Sha256::digest(&bytes);
    let hash: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    let name = format!("{hash}.{ext}");
    let dir = uploads_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("创建图床目录失败: {e}"))?;
    let dest = dir.join(&name);
    if !dest.is_file() {
        fs::write(&dest, &bytes).map_err(|e| format!("保存图片失败: {e}"))?;
    }
    let port = ensure_server()?;
    Ok(format!("http://127.0.0.1:{port}/{name}"))
}

/// 返回本机图床目录和已保存文件列表（供后续扩展/排查使用）
#[allow(dead_code)]
pub fn list_uploads() -> Vec<String> {
    let dir = uploads_dir();
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if is_safe_name(&name) {
                Some(name)
            } else {
                None
            }
        })
        .collect()
}
