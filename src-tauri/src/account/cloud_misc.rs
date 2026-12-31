use super::client::{request_json, url_encode};
use super::types::CloudRelease;
use reqwest::Method;
use serde::Deserialize;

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
    // 本地图床：图片只保存在本机，不需要登录账号，也不上传到任何服务器。
    crate::local_upload::save_image(&filename, &mime, &data)
}
