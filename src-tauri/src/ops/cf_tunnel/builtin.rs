use super::cloudflare::{CloudflareClient, CloudflareCredentials};
use crate::account::request_json;
use parking_lot::Mutex;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

const CACHE_TTL: Duration = Duration::from_secs(300);

// 本地 Cloudflare 配置（不需要登录账号）：保存在本机加密 vault 中
const LOCAL_TOKEN_KEY: &str = "cf_api_token";
const LOCAL_ZONE_KEY: &str = "cf_zone_id";
const LOCAL_DOMAIN_KEY: &str = "cf_domain";
const LOCAL_ACCOUNT_KEY: &str = "cf_account_id";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DomainOption {
    pub id: u64,
    pub name: String,
    pub domain: String,
    pub is_default: bool,
}

/// 读取本机保存的 Cloudflare 配置（未配置返回 None）
pub fn local_config() -> Option<CloudflareCredentials> {
    let read = |key: &str| -> String {
        crate::crypto::vault_get(key.to_string())
            .ok()
            .flatten()
            .unwrap_or_default()
    };
    let token = read(LOCAL_TOKEN_KEY);
    let zone = read(LOCAL_ZONE_KEY);
    let domain = read(LOCAL_DOMAIN_KEY);
    if token.trim().is_empty() || zone.trim().is_empty() || domain.trim().is_empty() {
        return None;
    }
    let account = read(LOCAL_ACCOUNT_KEY);
    Some(CloudflareCredentials {
        api_token: token.trim().to_string(),
        zone_id: zone.trim().to_string(),
        domain: domain.trim().trim_end_matches('.').to_string(),
        account_id: if account.trim().is_empty() {
            None
        } else {
            Some(account.trim().to_string())
        },
    })
}

/// 本机 Cloudflare 配置的展示信息（不返回 Token 明文）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalCfConfigView {
    pub configured: bool,
    pub domain: String,
    pub zone_id: String,
}

pub fn local_config_view() -> LocalCfConfigView {
    match local_config() {
        Some(cfg) => LocalCfConfigView {
            configured: true,
            domain: cfg.domain,
            zone_id: cfg.zone_id,
        },
        None => LocalCfConfigView {
            configured: false,
            domain: String::new(),
            zone_id: String::new(),
        },
    }
}

fn valid_domain(domain: &str) -> bool {
    !domain.is_empty()
        && domain.len() <= 253
        && domain
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && !domain.starts_with('.')
        && !domain.starts_with('-')
        && !domain.contains("..")
}

/// 校验并保存本机 Cloudflare 配置（API Token + 域名，Zone ID 留空时自动解析）
pub async fn save_local_config(
    api_token: String,
    domain: String,
    zone_id: Option<String>,
) -> Result<LocalCfConfigView, String> {
    let mut domain = domain.trim().to_ascii_lowercase();
    for prefix in ["https://", "http://"] {
        if let Some(rest) = domain.strip_prefix(prefix) {
            domain = rest.to_string();
        }
    }
    let domain = domain.trim_end_matches('/').trim_end_matches('.').to_string();
    if !valid_domain(&domain) {
        return Err("请填写正确的域名，例如 example.com".into());
    }
    let existing = local_config();
    let token = if api_token.trim().is_empty() {
        existing.as_ref().map(|c| c.api_token.clone()).unwrap_or_default()
    } else {
        api_token.trim().to_string()
    };
    if token.is_empty() {
        return Err("请填写 Cloudflare API Token".into());
    }
    let mut zone = zone_id
        .unwrap_or_default()
        .trim()
        .trim_matches('/')
        .to_string();
    if zone.is_empty() {
        if let Some(cfg) = existing.as_ref() {
            if cfg.domain.eq_ignore_ascii_case(&domain) {
                zone = cfg.zone_id.clone();
            }
        }
    }
    let client = CloudflareClient::new(&token, &zone);
    if zone.is_empty() {
        #[derive(Deserialize)]
        struct ZoneItem {
            id: String,
            name: String,
        }
        let zones: Vec<ZoneItem> = client
            .get(&format!("/zones?name={domain}"))
            .await
            .map_err(|e| format!("查询域名 Zone 失败：{e}"))?;
        let matched = zones
            .into_iter()
            .find(|z| z.name.eq_ignore_ascii_case(&domain))
            .ok_or_else(|| {
                format!("在 Cloudflare 中未找到域名 {domain}，请检查 Token 是否包含 Zone:Read 权限")
            })?;
        zone = matched.id;
    }
    if !zone
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err("Zone ID 格式不正确".into());
    }
    let creds = CloudflareCredentials {
        api_token: token.clone(),
        zone_id: zone.clone(),
        domain: domain.clone(),
        account_id: existing.as_ref().and_then(|c| c.account_id.clone()),
    };
    let status = super::cloudflare::verify_config(&creds).await;
    if !status.zone_ok {
        return Err(format!("Cloudflare 配置校验失败：{}", status.message));
    }
    crate::crypto::vault_set(LOCAL_TOKEN_KEY.to_string(), token)?;
    crate::crypto::vault_set(LOCAL_ZONE_KEY.to_string(), zone.clone())?;
    crate::crypto::vault_set(LOCAL_DOMAIN_KEY.to_string(), domain.clone())?;
    if let Some(acc) = status.account_id.clone() {
        let _ = crate::crypto::vault_set(LOCAL_ACCOUNT_KEY.to_string(), acc);
    }
    *CACHE.lock() = None;
    Ok(LocalCfConfigView {
        configured: true,
        domain,
        zone_id: zone,
    })
}

pub fn clear_local_config() -> Result<(), String> {
    for key in [
        LOCAL_TOKEN_KEY,
        LOCAL_ZONE_KEY,
        LOCAL_DOMAIN_KEY,
        LOCAL_ACCOUNT_KEY,
    ] {
        let _ = crate::crypto::vault_remove(key.to_string());
    }
    *CACHE.lock() = None;
    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
struct RemoteCreds {
    domain: String,
    zone_id: String,
    account_id: Option<String>,
    api_token: String,
}

struct DomainCache {
    loaded_at: Instant,
    items: Vec<DomainOption>,
}

static CACHE: Mutex<Option<DomainCache>> = Mutex::new(None);

pub async fn list_domain_options() -> Result<Vec<DomainOption>, String> {
    // 优先使用本机配置的 Cloudflare 账号（不需要登录）
    if let Some(cfg) = local_config() {
        return Ok(vec![DomainOption {
            id: 0,
            name: format!("本机 Cloudflare · {}", cfg.domain),
            domain: cfg.domain,
            is_default: true,
        }]);
    }
    {
        let guard = CACHE.lock();
        if let Some(cache) = guard.as_ref() {
            if cache.loaded_at.elapsed() < CACHE_TTL && !cache.items.is_empty() {
                return Ok(cache.items.clone());
            }
        }
    }
    let items: Vec<DomainOption> =
        request_json(Method::GET, "/api/cloud/tunnel/domains", None, None)
            .await
            .map_err(|_| "尚未配置内网穿透：请在穿透页面填写 Cloudflare API Token 与域名".to_string())?;
    if items.is_empty() {
        return Err("尚未配置内网穿透：请在穿透页面填写 Cloudflare API Token 与域名".into());
    }
    *CACHE.lock() = Some(DomainCache {
        loaded_at: Instant::now(),
        items: items.clone(),
    });
    Ok(items)
}

pub async fn load_credentials(id: Option<u64>) -> Result<CloudflareCredentials, String> {
    // 优先使用本机配置的 Cloudflare 凭据（不需要登录账号）
    if let Some(cfg) = local_config() {
        return Ok(cfg);
    }
    let _ = id;
    // 回退：已登录时使用云端穿透服务提供的凭据
    let token = crate::account::stored_cloud_token()?;
    let path = match id {
        Some(v) => format!("/api/cloud/tunnel/credentials?id={v}"),
        None => "/api/cloud/tunnel/credentials".to_string(),
    };
    let creds: RemoteCreds = request_json(Method::GET, &path, Some(&token), None)
        .await
        .map_err(|_| "穿透服务暂不可用，请稍后重试".to_string())?;
    Ok(CloudflareCredentials {
        api_token: creds.api_token,
        zone_id: creds.zone_id,
        domain: creds.domain,
        account_id: creds.account_id,
    })
}
