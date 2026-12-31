use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CloudRelease {
    pub id: i64,
    pub version: String,
    pub platform: String,
    pub channel: String,
    pub filename: String,
    pub notes: String,
    pub force_update: bool,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub signature: String,
    pub download_url: String,
    pub local_download_url: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloudNote {
    pub id: String,
    pub title: String,
    pub content: String,
    pub pinned: bool,
    pub deleted: bool,
    pub updated_ms: i64,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub parent_id: String,
}
