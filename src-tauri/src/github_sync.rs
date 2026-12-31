//! GitHub 登录（OAuth Device Flow / Personal Access Token）与私有仓库加密同步：
//! - 连接配置：每条连接完整信息加密后同步（profiles/profiles.json）
//! - 云笔记：整份 JSON 加密后同步（notes/notes.json）
//! - 图床图片：AES-256-GCM 加密后同步（images/<文件名>.enc）
//! 三类数据各自放在同步根目录下的 profiles/、notes/、images/ 子文件夹中；
//! 旧版根目录下的 profiles.json / notes.json 会在同步时自动迁移到新位置并清理。
//! AI 配置与 API Key 不参与任何同步，只保存在本机。

use crate::account::types::CloudNote;
use crate::crypto::{
    local_decrypt, local_encrypt, seal, seal_bytes, sync_key, unseal, unseal_bytes, vault_get,
    vault_remove, vault_set,
};
use crate::settings::{get_setting, remove_setting, set_setting};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

const B64: base64::engine::general_purpose::GeneralPurpose = base64::engine::general_purpose::STANDARD;
const GH_API: &str = "https://api.github.com";
const GH_VERSION: &str = "2022-11-28";
const UA: &str = concat!("Xboard-Desktop/", env!("CARGO_PKG_VERSION"));

const K_TOKEN: &str = "gh_token";
const K_LOGIN: &str = "gh_login";
const K_NAME: &str = "gh_name";
const K_AVATAR: &str = "gh_avatar";
const K_CLIENT_ID: &str = "gh_client_id";
const K_REPO: &str = "gh_sync_repo";
const K_BRANCH: &str = "gh_sync_branch";
const K_PATH: &str = "gh_sync_path";
const K_KEY: &str = "sync:v2:key:github";
const K_BASE: &str = "sync:v2:base:github";
const K_LAST: &str = "gh_sync_last";

fn http() -> &'static reqwest::Client {
    static CLIENT: std::sync::LazyLock<reqwest::Client> = std::sync::LazyLock::new(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
            .user_agent(UA)
            .build()
            .expect("初始化 GitHub HTTP 客户端失败")
    });
    &CLIENT
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let keep = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if keep {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn encode_path(path: &str) -> String {
    path.split('/')
        .filter(|s| !s.is_empty())
        .map(url_encode)
        .collect::<Vec<_>>()
        .join("/")
}

fn authed(req: reqwest::RequestBuilder, token: &str, accept: &str) -> reqwest::RequestBuilder {
    req.header("Authorization", format!("Bearer {token}"))
        .header("Accept", accept)
        .header("X-GitHub-Api-Version", GH_VERSION)
        .header("User-Agent", UA)
}

async fn gh_error_text(resp: reqwest::Response) -> String {
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) {
        if let Some(msg) = v.get("message").and_then(|m| m.as_str()) {
            return format!("GitHub API {}: {msg}", status.as_u16());
        }
    }
    let preview: String = body.chars().take(200).collect();
    format!("GitHub API {}：{}", status.as_u16(), preview)
}

// ---------- 账号与登录 ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GithubUser {
    pub login: String,
    pub name: String,
    pub avatar_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceStart {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DevicePoll {
    pub status: String,
    pub user: Option<GithubUser>,
    pub message: String,
}

fn stored_token() -> Option<String> {
    vault_get(K_TOKEN.to_string())
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn resolve_client_id(input: Option<String>) -> Result<String, String> {
    let given = input.unwrap_or_default().trim().to_string();
    let cid = if given.is_empty() {
        get_setting(K_CLIENT_ID).unwrap_or_default()
    } else {
        given
    };
    let cid = cid.trim().to_string();
    if cid.is_empty() {
        return Err(
            "请先填写 GitHub OAuth App 的 Client ID（GitHub → Settings → Developer settings → OAuth Apps 新建应用即可，Device Flow 不需要回调地址）"
                .into(),
        );
    }
    Ok(cid)
}

async fn save_account(token: &str) -> Result<GithubUser, String> {
    let resp = authed(
        http().get(format!("{GH_API}/user")),
        token,
        "application/vnd.github+json",
    )
    .send()
    .await
    .map_err(|e| format!("连接 GitHub 失败：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub 账号校验失败：{}", gh_error_text(resp).await));
    }
    let v: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("解析 GitHub 用户信息失败：{e}"))?;
    let user = GithubUser {
        login: v["login"].as_str().unwrap_or("").to_string(),
        name: v["name"].as_str().unwrap_or("").to_string(),
        avatar_url: v["avatar_url"].as_str().unwrap_or("").to_string(),
    };
    if user.login.is_empty() {
        return Err("无法读取 GitHub 用户信息".into());
    }
    vault_set(K_TOKEN.to_string(), token.to_string())?;
    let _ = set_setting(K_LOGIN, &user.login);
    let _ = set_setting(K_NAME, &user.name);
    let _ = set_setting(K_AVATAR, &user.avatar_url);
    Ok(user)
}

#[tauri::command]
pub fn github_get_client_id() -> String {
    get_setting(K_CLIENT_ID).unwrap_or_default()
}

#[tauri::command]
pub fn github_set_client_id(client_id: String) -> Result<String, String> {
    let trimmed = client_id.trim().to_string();
    if trimmed.is_empty() {
        let _ = remove_setting(K_CLIENT_ID);
        return Ok(String::new());
    }
    if trimmed.len() > 100 || !trimmed.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
        return Err("Client ID 格式不正确".into());
    }
    set_setting(K_CLIENT_ID, &trimmed)?;
    Ok(trimmed)
}

/// 第一步：请求 GitHub 设备授权码（Device Flow）
#[tauri::command]
pub async fn github_device_start(client_id: Option<String>) -> Result<DeviceStart, String> {
    let cid = resolve_client_id(client_id)?;
    let resp = http()
        .post("https://github.com/login/device/code")
        .header("Accept", "application/json")
        .header("User-Agent", UA)
        .form(&[("client_id", cid.as_str()), ("scope", "repo")])
        .send()
        .await
        .map_err(|e| format!("连接 GitHub 失败：{e}"))?;
    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("请求 GitHub 设备码失败（HTTP {code}）：{}", body.chars().take(200).collect::<String>()));
    }
    let v: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("解析 GitHub 设备码失败：{e}"))?;
    if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
        return Err(format!("GitHub 返回错误：{err}"));
    }
    let device_code = v["device_code"].as_str().unwrap_or("").to_string();
    if device_code.is_empty() {
        return Err("GitHub 未返回设备码".into());
    }
    Ok(DeviceStart {
        device_code,
        user_code: v["user_code"].as_str().unwrap_or("").to_string(),
        verification_uri: v["verification_uri"]
            .as_str()
            .unwrap_or("https://github.com/login/device")
            .to_string(),
        expires_in: v["expires_in"].as_u64().unwrap_or(900),
        interval: v["interval"].as_u64().unwrap_or(5),
    })
}

/// 第二步：轮询获取访问令牌；拿到令牌后保存账号信息
#[tauri::command]
pub async fn github_device_poll(client_id: Option<String>, device_code: String) -> Result<DevicePoll, String> {
    let cid = resolve_client_id(client_id)?;
    let resp = http()
        .post("https://github.com/login/oauth/access_token")
        .header("Accept", "application/json")
        .header("User-Agent", UA)
        .form(&[
            ("client_id", cid.as_str()),
            ("device_code", device_code.as_str()),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ])
        .send()
        .await
        .map_err(|e| format!("连接 GitHub 失败：{e}"))?;
    let status_code = resp.status();
    let body_text = resp.text().await.unwrap_or_default();
    let v: serde_json::Value = serde_json::from_str(&body_text).unwrap_or(serde_json::Value::Null);
    if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
        let status = match err {
            "authorization_pending" => "pending",
            "slow_down" => "slow_down",
            "expired_token" => "expired",
            "access_denied" => "denied",
            _ => "error",
        };
        let message = v
            .get("error_description")
            .and_then(|d| d.as_str())
            .unwrap_or(err)
            .to_string();
        return Ok(DevicePoll {
            status: status.into(),
            user: None,
            message,
        });
    }
    let token = v
        .get("access_token")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if token.is_empty() {
        let preview: String = body_text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(160)
            .collect();
        return Err(format!(
            "GitHub 未返回访问令牌（HTTP {}）：{}",
            status_code.as_u16(),
            preview
        ));
    }
    let user = save_account(&token).await?;
    Ok(DevicePoll {
        status: "ok".into(),
        user: Some(user),
        message: String::new(),
    })
}

/// 备选登录方式：使用 Personal Access Token（细粒度 Token 仅勾选目标仓库 Contents 读写即可）
#[tauri::command]
pub async fn github_login_token(token: String) -> Result<GithubUser, String> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err("请填写 GitHub Personal Access Token".into());
    }
    save_account(trimmed).await
}

#[tauri::command]
pub async fn github_get_account() -> Option<GithubUser> {
    let token = stored_token()?;
    let login = get_setting(K_LOGIN).unwrap_or_default();
    if !login.trim().is_empty() {
        return Some(GithubUser {
            login,
            name: get_setting(K_NAME).unwrap_or_default(),
            avatar_url: get_setting(K_AVATAR).unwrap_or_default(),
        });
    }
    // 已保存 token 但缺少用户信息（例如首次拉取 /user 时网络抖动）：自动补全
    save_account(&token).await.ok()
}

#[tauri::command]
pub fn github_logout() -> Result<(), String> {
    let _ = vault_remove(K_TOKEN.to_string());
    let _ = remove_setting(K_LOGIN);
    let _ = remove_setting(K_NAME);
    let _ = remove_setting(K_AVATAR);
    Ok(())
}

// ---------- 同步配置 ----------

#[derive(Debug, Clone, Serialize)]
pub struct SyncConfigView {
    pub repo: String,
    pub branch: String,
    pub path: String,
    pub has_passphrase: bool,
    pub last_sync: String,
}

fn current_config() -> SyncConfigView {
    let branch = get_setting(K_BRANCH).unwrap_or_default().trim().to_string();
    let path_raw = get_setting(K_PATH).unwrap_or_default().trim().trim_matches('/').to_string();
    SyncConfigView {
        repo: get_setting(K_REPO).unwrap_or_default().trim().to_string(),
        branch: if branch.is_empty() { "main".to_string() } else { branch },
        path: if path_raw.is_empty() { "xboard".to_string() } else { path_raw },
        has_passphrase: get_setting(K_KEY).map(|v| !v.trim().is_empty()).unwrap_or(false),
        last_sync: get_setting(K_LAST).unwrap_or_default(),
    }
}

#[tauri::command]
pub fn github_sync_get_config() -> SyncConfigView {
    current_config()
}

fn valid_segment(s: &str, allow_slash: bool) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && !s.contains("..")
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') || (allow_slash && c == '/')
        })
}

#[tauri::command]
pub fn github_sync_set_config(repo: String, branch: String, path: String) -> Result<SyncConfigView, String> {
    let repo = repo.trim().trim_matches('/').to_string();
    if repo.is_empty() {
        let _ = remove_setting(K_REPO);
        let _ = remove_setting(K_BRANCH);
        let _ = remove_setting(K_PATH);
        return Ok(current_config());
    }
    let parts: Vec<&str> = repo.split('/').collect();
    if parts.len() != 2 || !valid_segment(parts[0], false) || !valid_segment(parts[1], false) {
        return Err("仓库格式应为 owner/repo，例如 myname/xboard-sync".into());
    }
    let branch = if branch.trim().is_empty() { "main".to_string() } else { branch.trim().to_string() };
    if !valid_segment(&branch, true) {
        return Err("分支名称不合法".into());
    }
    let path = path.trim().trim_matches('/').to_string();
    let path = if path.is_empty() { "xboard".to_string() } else { path };
    if !valid_segment(&path, true) {
        return Err("仓库内路径不合法（只能包含字母、数字、- _ . /）".into());
    }
    set_setting(K_REPO, &repo)?;
    set_setting(K_BRANCH, &branch)?;
    set_setting(K_PATH, &path)?;
    Ok(current_config())
}

// ---------- GitHub Contents API（文件读写） ----------

fn contents_url(repo: &str, path: &str, branch: &str) -> String {
    format!(
        "{GH_API}/repos/{repo}/contents/{}?ref={}",
        encode_path(path),
        url_encode(branch)
    )
}

/// 读取文本文件（JSON），返回 (内容, sha)；文件不存在返回 None
pub(crate) async fn gh_get_text(
    token: &str,
    repo: &str,
    branch: &str,
    path: &str,
) -> Result<Option<(String, String)>, String> {
    let url = contents_url(repo, path, branch);
    let resp = authed(http().get(&url), token, "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("连接 GitHub 失败：{e}"))?;
    if resp.status().as_u16() == 404 {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(gh_error_text(resp).await);
    }
    let v: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("解析 GitHub 响应失败：{e}"))?;
    let sha = v["sha"].as_str().unwrap_or("").to_string();
    let content: String = v["content"]
        .as_str()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if let Ok(bytes) = B64.decode(content.as_bytes()) {
        return Ok(Some((String::from_utf8_lossy(&bytes).into_owned(), sha)));
    }
    // GitHub Contents API 对超过 1MB 的文件不在 JSON 中内联内容（content 为空），
    // 此时回退用 raw 媒体类型重新下载，避免大文件（如笔记较多时的 notes.json）同步失败。
    if let Some(bytes) = gh_get_raw(token, repo, branch, path).await? {
        return Ok(Some((String::from_utf8_lossy(&bytes).into_owned(), sha)));
    }
    Ok(None)
}

/// 读取原始二进制文件（图床图片），文件不存在返回 None
pub(crate) async fn gh_get_raw(
    token: &str,
    repo: &str,
    branch: &str,
    path: &str,
) -> Result<Option<Vec<u8>>, String> {
    let url = contents_url(repo, path, branch);
    let resp = authed(http().get(&url), token, "application/vnd.github.raw")
        .send()
        .await
        .map_err(|e| format!("连接 GitHub 失败：{e}"))?;
    if resp.status().as_u16() == 404 {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(gh_error_text(resp).await);
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("下载 GitHub 文件失败：{e}"))?;
    Ok(Some(bytes.to_vec()))
}

/// 列出目录下文件，返回 (文件名, sha) 列表；目录不存在返回空列表
pub(crate) async fn gh_list_dir(
    token: &str,
    repo: &str,
    branch: &str,
    dir: &str,
) -> Result<Vec<(String, String)>, String> {
    let url = format!(
        "{GH_API}/repos/{repo}/contents/{}?ref={}",
        encode_path(dir),
        url_encode(branch)
    );
    let resp = authed(http().get(&url), token, "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("连接 GitHub 失败：{e}"))?;
    if resp.status().as_u16() == 404 {
        return Ok(Vec::new());
    }
    if !resp.status().is_success() {
        return Err(gh_error_text(resp).await);
    }
    let arr: Vec<serde_json::Value> = resp
        .json()
        .await
        .map_err(|e| format!("解析 GitHub 目录失败：{e}"))?;
    Ok(arr
        .into_iter()
        .filter(|e| e["type"].as_str() == Some("file"))
        .filter_map(|e| {
            let name = e["name"].as_str()?.to_string();
            let sha = e["sha"].as_str().unwrap_or("").to_string();
            Some((name, sha))
        })
        .collect())
}

/// 创建或更新仓库文件。sha 冲突时返回以 "CONFLICT: " 开头的错误，便于调用方重试。
pub(crate) async fn gh_put_file(
    token: &str,
    repo: &str,
    branch: &str,
    path: &str,
    bytes: &[u8],
    sha: Option<&str>,
    message: &str,
) -> Result<(), String> {
    let url = format!("{GH_API}/repos/{repo}/contents/{}", encode_path(path));
    let mut body = json!({
        "message": message,
        "content": B64.encode(bytes),
        "branch": branch,
    });
    if let Some(sha) = sha {
        body["sha"] = json!(sha);
    }
    let resp = authed(http().put(&url), token, "application/vnd.github+json")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("连接 GitHub 失败：{e}"))?;
    let status = resp.status();
    if status.is_success() {
        return Ok(());
    }
    let text = gh_error_text(resp).await;
    if status.as_u16() == 409 || status.as_u16() == 422 {
        return Err(format!("CONFLICT: {text}"));
    }
    if status.as_u16() == 401 {
        return Err("GitHub 登录已失效，请重新登录 GitHub".into());
    }
    if status.as_u16() == 404 {
        return Err("GitHub 仓库或分支不存在，请检查仓库名、分支名称及 Token 权限（需 Contents 读写权限）".into());
    }
    Err(text)
}

/// 删除仓库文件（用于旧结构迁移后清理根目录下的遗留文件）
pub(crate) async fn gh_delete_file(
    token: &str,
    repo: &str,
    branch: &str,
    path: &str,
    sha: &str,
    message: &str,
) -> Result<(), String> {
    let url = format!("{GH_API}/repos/{repo}/contents/{}", encode_path(path));
    let body = json!({ "message": message, "sha": sha, "branch": branch });
    let resp = authed(http().delete(&url), token, "application/vnd.github+json")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("连接 GitHub 失败：{e}"))?;
    let status = resp.status();
    if status.is_success() || status.as_u16() == 404 {
        return Ok(());
    }
    Err(gh_error_text(resp).await)
}

fn strip_conflict(err: String) -> String {
    err.strip_prefix("CONFLICT: ")
        .map(|s| s.to_string())
        .unwrap_or(err)
}

// ---------- 三类数据同步 ----------

fn load_base() -> crate::account::profile_sync::Profiles {
    match get_setting(K_BASE) {
        Some(v) => local_decrypt(&v)
            .ok()
            .and_then(|plain| serde_json::from_str(&plain).ok())
            .unwrap_or_default(),
        None => Default::default(),
    }
}

async fn sync_notes(token: &str, cfg: &SyncConfigView, key: &[u8; 32]) -> Result<usize, String> {
    let owner = crate::account::profiles::current_owner();
    let local = crate::notes_storage::read_notes(&owner).unwrap_or_default();
    let root = cfg.path.trim_matches('/');
    let path = format!("{root}/notes/notes.json");
    let legacy_path = format!("{root}/notes.json");
    let mut attempts = 0u8;
    loop {
        attempts += 1;
        // 读取新位置 notes/notes.json；不存在时回退读取旧位置 notes.json，作为待迁移内容
        let (remote_raw, sha, legacy_sha): (Option<String>, Option<String>, Option<String>) =
            match gh_get_text(token, &cfg.repo, &cfg.branch, &path).await? {
                Some((text, sha)) => (Some(text), Some(sha), None),
                None => match gh_get_text(token, &cfg.repo, &cfg.branch, &legacy_path).await? {
                    Some((text, old_sha)) => (Some(text), None, Some(old_sha)),
                    None => (None, None, None),
                },
            };
        let remote_notes: Vec<CloudNote> = match remote_raw {
            Some(text) => {
                let plain = unseal(key, text.trim())?;
                serde_json::from_str(&plain).map_err(|e| format!("远端笔记解析失败：{e}"))?
            }
            None => Vec::new(),
        };
        // 按笔记 ID 合并：保留 updated_ms 更新的版本
        let mut map: BTreeMap<String, CloudNote> = BTreeMap::new();
        for item in local.iter().chain(remote_notes.iter()) {
            match map.get(&item.id) {
                Some(cur) if cur.updated_ms >= item.updated_ms => {}
                _ => {
                    map.insert(item.id.clone(), item.clone());
                }
            }
        }
        let merged: Vec<CloudNote> = map.into_values().collect();
        let need_push = sha.is_none() || merged != remote_notes;
        if need_push {
            let payload = serde_json::to_string(&merged).map_err(|e| e.to_string())?;
            let sealed = seal(key, &payload)?;
            match gh_put_file(
                token,
                &cfg.repo,
                &cfg.branch,
                &path,
                sealed.as_bytes(),
                sha.as_deref(),
                "xboard: sync notes",
            )
            .await
            {
                Ok(()) => {}
                Err(e) if e.starts_with("CONFLICT") && attempts < 2 => continue,
                Err(e) => return Err(strip_conflict(e)),
            }
            // 迁移收尾：新位置写入成功后删除旧位置 {root}/notes.json（失败不影响本次同步）
            if let Some(old_sha) = legacy_sha.as_deref() {
                let _ = gh_delete_file(
                    token,
                    &cfg.repo,
                    &cfg.branch,
                    &legacy_path,
                    old_sha,
                    "xboard: migrate notes to notes/",
                )
                .await;
            }
        }
        if merged != local {
            crate::notes_storage::write_notes(&owner, &merged)?;
        }
        return Ok(merged.len());
    }
}

async fn sync_images(token: &str, cfg: &SyncConfigView, key: &[u8; 32]) -> Result<(usize, usize), String> {
    let local_dir = crate::local_upload::uploads_dir();
    std::fs::create_dir_all(&local_dir).map_err(|e| format!("创建图床目录失败：{e}"))?;
    let mut local_names: HashSet<String> = HashSet::new();
    if let Ok(rd) = std::fs::read_dir(&local_dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.path().is_file() && crate::local_upload::is_image_file(&name) {
                local_names.insert(name);
            }
        }
    }
    let images_dir = format!("{}/images", cfg.path.trim_matches('/'));
    let entries = gh_list_dir(token, &cfg.repo, &cfg.branch, &images_dir).await?;
    let mut remote: Vec<String> = Vec::new();
    let mut remote_names: HashSet<String> = HashSet::new();
    for (name, _sha) in entries {
        if let Some(stripped) = name.strip_suffix(".enc") {
            if crate::local_upload::is_safe_name(stripped) {
                remote_names.insert(stripped.to_string());
                remote.push(stripped.to_string());
            }
        }
    }

    let mut uploaded = 0usize;
    let mut downloaded = 0usize;

    // 本地上传：只传远端没有的图片（文件名按内容哈希，天然幂等）
    for name in &local_names {
        if remote_names.contains(name) {
            continue;
        }
        let bytes = match std::fs::read(local_dir.join(name)) {
            Ok(b) => b,
            Err(_) => continue,
        };
        if bytes.is_empty() || bytes.len() > 90 * 1024 * 1024 {
            continue;
        }
        let enc = seal_bytes(key, &bytes)?;
        let path = format!("{images_dir}/{name}.enc");
        let msg = format!("xboard: upload image {name}");
        match gh_put_file(token, &cfg.repo, &cfg.branch, &path, &enc, None, &msg).await {
            Ok(()) => uploaded += 1,
            Err(e) if e.starts_with("CONFLICT") => continue,
            Err(e) => return Err(strip_conflict(e)),
        }
    }

    // 远端下载：补齐本地缺失的图片，并解密写回本地目录（本地保持明文，供本地图床服务直接使用）
    for name in &remote {
        if local_names.contains(name) {
            continue;
        }
        let path = format!("{images_dir}/{name}.enc");
        if let Some(raw) = gh_get_raw(token, &cfg.repo, &cfg.branch, &path).await? {
            let dec = unseal_bytes(key, &raw)?;
            if dec.len() > 64 * 1024 * 1024 {
                continue;
            }
            if std::fs::write(local_dir.join(name), &dec).is_ok() {
                downloaded += 1;
            }
        }
    }

    Ok((uploaded, downloaded))
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncSummary {
    pub profiles: usize,
    pub notes: usize,
    pub images_uploaded: usize,
    pub images_downloaded: usize,
    pub last_sync: String,
    pub message: String,
}

/// 立即同步：连接配置 + 云笔记 + 图床图片（全部端到端加密上传到私有 GitHub 仓库）
#[tauri::command]
pub async fn github_sync_run(passphrase: Option<String>) -> Result<SyncSummary, String> {
    let token = stored_token().ok_or_else(|| "请先使用 GitHub 登录".to_string())?;
    let cfg = current_config();
    if cfg.repo.trim().is_empty() {
        return Err("请先在设置中填写同步仓库（格式 owner/repo）".into());
    }
    let secret = passphrase.unwrap_or_default().trim().to_string();
    let key: [u8; 32] = if !secret.is_empty() {
        if secret.chars().count() < 12 {
            return Err("同步口令至少 12 位".into());
        }
        let k = tokio::task::spawn_blocking(move || sync_key("github", &secret))
            .await
            .map_err(|e| e.to_string())?;
        let wrapped = local_encrypt(&serde_json::to_string(&k).map_err(|e| e.to_string())?)?;
        set_setting(K_KEY, &wrapped)?;
        k
    } else {
        let wrapped = get_setting(K_KEY)
            .ok_or_else(|| "请先设置同步口令（至少 12 位），其他设备需要输入相同口令才能解密".to_string())?;
        let plain = local_decrypt(&wrapped)?;
        serde_json::from_str::<[u8; 32]>(&plain)
            .map_err(|_| "本机同步密钥已损坏，请重新设置同步口令".to_string())?
    };

    let base = load_base();
    let (profiles, merged) =
        crate::account::profile_sync::sync_profiles_github(&token, &cfg.repo, &cfg.branch, &cfg.path, &key, &base)
            .await?;
    let base_wrapped = local_encrypt(&serde_json::to_string(&merged).map_err(|e| e.to_string())?)?;
    let _ = set_setting(K_BASE, &base_wrapped);

    let notes = sync_notes(&token, &cfg, &key).await?;
    let (images_uploaded, images_downloaded) = sync_images(&token, &cfg, &key).await?;

    let last_sync = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let _ = set_setting(K_LAST, &last_sync);
    Ok(SyncSummary {
        profiles,
        notes,
        images_uploaded,
        images_downloaded,
        last_sync: last_sync.clone(),
        message: format!(
            "连接 {profiles} 条 · 笔记 {notes} 篇 · 图床上传 {images_uploaded} 张 / 下载 {images_downloaded} 张"
        ),
    })
}
