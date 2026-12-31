//! 云笔记本地文件存储：默认保存在 `%LOCALAPPDATA%/x-board/notes/notes-<owner>.json`，
//! 支持在云笔记界面自定义存储目录；全部数据留在本机，不依赖账号。

use crate::account::types::CloudNote;
use std::fs;
use std::path::{Path, PathBuf};

pub fn default_notes_dir() -> PathBuf {
    crate::settings::app_data_dir().join("notes")
}

/// 当前笔记目录：优先自定义目录（设置项 notes_dir），否则默认目录
pub fn notes_dir() -> PathBuf {
    if let Some(custom) = crate::settings::get_setting("notes_dir") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    default_notes_dir()
}

fn safe_owner(owner: &str) -> String {
    let cleaned: String = owner
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "local".to_string()
    } else {
        cleaned
    }
}

fn notes_file(owner: &str) -> PathBuf {
    notes_dir().join(format!("notes-{}.json", safe_owner(owner)))
}

fn ensure_writable_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("创建目录失败: {e}"))?;
    let probe = dir.join(".xb_write_test");
    fs::write(&probe, b"ok").map_err(|e| format!("目录不可写: {e}"))?;
    let _ = fs::remove_file(&probe);
    Ok(())
}

#[tauri::command]
pub fn notes_get_dir() -> String {
    notes_dir().to_string_lossy().to_string()
}

/// 设置笔记存储目录；传 None/空字符串恢复默认目录
#[tauri::command]
pub fn notes_set_dir(path: Option<String>) -> Result<String, String> {
    let custom = path.unwrap_or_default().trim().to_string();
    if custom.is_empty() {
        crate::settings::remove_setting("notes_dir")?;
        let dir = default_notes_dir();
        ensure_writable_dir(&dir)?;
        return Ok(dir.to_string_lossy().to_string());
    }
    let dir = PathBuf::from(&custom);
    ensure_writable_dir(&dir)?;
    crate::settings::set_setting("notes_dir", &custom)?;
    Ok(dir.to_string_lossy().to_string())
}

/// 读取指定归属的本地笔记文件；文件不存在返回空列表
pub(crate) fn read_notes(owner: &str) -> Result<Vec<CloudNote>, String> {
    let file = notes_file(owner);
    if !file.is_file() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(&file).map_err(|e| format!("读取笔记文件失败: {e}"))?;
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str::<Vec<CloudNote>>(&raw).map_err(|e| format!("解析笔记文件失败: {e}"))
}

/// 把笔记写入本地文件（先写临时文件再替换，避免写入中途损坏）
pub(crate) fn write_notes(owner: &str, notes: &[CloudNote]) -> Result<(), String> {
    let dir = notes_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("创建笔记目录失败: {e}"))?;
    let file = notes_file(owner);
    let tmp = file.with_extension("json.tmp");
    let body = serde_json::to_string(notes).map_err(|e| format!("序列化笔记失败: {e}"))?;
    fs::write(&tmp, body).map_err(|e| format!("写入笔记失败: {e}"))?;
    if file.exists() {
        let _ = fs::remove_file(&file);
    }
    fs::rename(&tmp, &file).map_err(|e| format!("保存笔记失败: {e}"))?;
    Ok(())
}

#[tauri::command]
pub fn notes_load_local(owner: String) -> Result<Vec<CloudNote>, String> {
    read_notes(&owner)
}

#[tauri::command]
pub fn notes_save_local(owner: String, notes: Vec<CloudNote>) -> Result<(), String> {
    write_notes(&owner, &notes)
}

/// 当前笔记文件路径（供展示）
#[tauri::command]
pub fn notes_get_file(owner: String) -> String {
    notes_file(&owner).to_string_lossy().to_string()
}
