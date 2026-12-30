use super::client::{request_json, url_encode};
use super::types::{CloudNote, CloudRelease};
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;

#[tauri::command]
pub async fn cloud_notes_pull(token: String) -> Result<Vec<CloudNote>, String> {
    request_json(Method::GET, "/api/cloud/notes/pull", Some(&token), None).await
}

#[tauri::command]
pub async fn cloud_notes_push(token: String, notes: Vec<CloudNote>) -> Result<usize, String> {
    #[derive(Deserialize)]
    struct Resp {
        count: usize,
    }
    let resp: Resp = request_json(
        Method::POST,
        "/api/cloud/notes/push",
        Some(&token),
        Some(json!({ "notes": notes })),
    )
    .await?;
    Ok(resp.count)
}

#[tauri::command]
pub async fn cloud_latest_release(
    platform: String,
    channel: String,
) -> Result<Option<CloudRelease>, String> {
    #[derive(Deserialize)]
    struct Resp {
        release: Option<CloudRelease>,
    }
    let path = format!(
        "/api/cloud/releases/latest?platform={}&channel={}",
        url_encode(&platform),
        url_encode(&channel)
    );
    let resp: Resp = request_json(Method::GET, &path, None, None).await?;
    Ok(resp.release)
}

#[tauri::command]
pub async fn cloud_upload_image(
    filename: String,
    mime: String,
    data: String,
) -> Result<String, String> {
    // 安全：上传接口需要登录令牌；未登录时直接拒绝，避免服务端图床被匿名滥用。
    let token = crate::account::stored_cloud_token()?;
    #[derive(Deserialize)]
    struct Resp {
        url: String,
    }
    let resp: Resp = request_json(
        Method::POST,
        "/api/cloud/upload",
        Some(&token),
        Some(json!({
            "filename": filename,
            "mime": mime,
            "data": data,
        })),
    )
    .await?;
    Ok(resp.url)
}
