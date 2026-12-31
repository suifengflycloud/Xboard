use super::profiles::{current_owner, load_owned, save_owned, ConnectionProfile as Profile};
use crate::{crypto::{seal, unseal}, settings::open_app_db};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) type Profiles = BTreeMap<String, Profile>;
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Deserialize)]
struct Snapshot {
    #[allow(dead_code)]
    owner: String,
    #[allow(dead_code)]
    #[serde(default)]
    revision: String,
    marker: Option<String>,
    profiles: Vec<Profile>,
}

#[derive(Serialize, Deserialize, Default)]
struct Marker {
    deleted: BTreeSet<String>,
    ids: BTreeSet<String>,
}

fn local(conn: &Connection, owner: &str) -> Result<Profiles, String> {
    let b = load_owned(conn, owner)?;
    let profiles: Profiles = b
        .mysql
        .into_iter()
        .chain(b.redis)
        .chain(b.extra)
        .chain(b.ftp)
        .map(|p| (p.id.clone(), p))
        .collect();
    if profiles.values().any(|p| {
        p.password.starts_with("enc:v1:")
            || p.database
                .as_deref()
                .is_some_and(|d| d.starts_with("enc:v1:"))
    }) {
        return Err("本机凭据未能解密，已暂停连接同步".into());
    }
    Ok(profiles)
}

fn merge(
    base: &Profiles,
    local: &Profiles,
    remote: &Profiles,
    deleted: &mut BTreeSet<String>,
) -> Result<Profiles, String> {
    let mut result = Profiles::new();
    let ids: BTreeSet<_> = base
        .keys()
        .chain(local.keys())
        .chain(remote.keys())
        .collect();
    for id in ids {
        let (b, l, r) = (base.get(id), local.get(id), remote.get(id));
        let chosen = if l == r || l == b {
            r
        } else if r == b && !deleted.contains(id) {
            l
        } else {
            return Err(format!(
                "连接「{}」存在修改或删除冲突，两端均已保留，请核对后重试",
                l.or(r).unwrap().name
            ));
        };
        if let Some(p) = chosen {
            result.insert(id.clone(), p.clone());
        } else {
            deleted.insert(id.clone());
        }
    }
    Ok(result)
}

fn encode(key: &[u8; 32], p: &Profile) -> Result<Profile, String> {
    let mut wire = p.clone();
    wire.database = None;
    wire.password = seal(key, &serde_json::to_string(p).map_err(|e| e.to_string())?)?;
    Ok(wire)
}

fn decode(key: &[u8; 32], wire: Profile) -> Result<Profile, String> {
    let p: Profile =
        serde_json::from_str(&unseal(key, &wire.password)?).map_err(|e| e.to_string())?;
    if p.id != wire.id {
        return Err("密文与连接不匹配".into());
    }
    Ok(p)
}

fn strip_conflict(err: String) -> String {
    err.strip_prefix("CONFLICT: ")
        .map(|s| s.to_string())
        .unwrap_or(err)
}

/// 通过 GitHub 私有仓库同步连接配置（端到端加密：每一条连接的完整信息都加密后上传）。
/// 返回 (连接数量, 合并后的快照)；调用方负责保存新的本地基线。
pub(crate) async fn sync_profiles_github(
    token: &str,
    repo: &str,
    branch: &str,
    dir: &str,
    key: &[u8; 32],
    base: &Profiles,
) -> Result<(usize, Profiles), String> {
    let _guard = SERIAL.lock().await;
    let owner = current_owner();
    let before = local(&open_app_db()?, &owner)?;
    let root = dir.trim_matches('/');
    let path = format!("{root}/profiles/profiles.json");
    let legacy_path = format!("{root}/profiles.json");
    let mut attempts = 0u8;
    loop {
        attempts += 1;
        // 优先读取新位置 profiles/profiles.json；不存在时回退读取旧位置 profiles.json，作为待迁移内容
        let (remote_file, sha, legacy_sha): (Option<String>, Option<String>, Option<String>) =
            match crate::github_sync::gh_get_text(token, repo, branch, &path).await? {
                Some((text, sha)) => (Some(text), Some(sha), None),
                None => match crate::github_sync::gh_get_text(token, repo, branch, &legacy_path).await? {
                    Some((text, old_sha)) => (Some(text), None, Some(old_sha)),
                    None => (None, None, None),
                },
            };
        let snapshot: Option<Snapshot> = match remote_file {
            Some(text) => Some(
                serde_json::from_str::<Snapshot>(&text)
                    .map_err(|e| format!("远端连接快照解析失败: {e}"))?,
            ),
            None => None,
        };
        let has_marker = snapshot.as_ref().is_some_and(|s| s.marker.is_some());
        let mut marker: Marker = match snapshot.as_ref().and_then(|s| s.marker.clone()) {
            Some(m) => serde_json::from_str(&unseal(key, &m)?).map_err(|e| e.to_string())?,
            None if !base.is_empty() => return Err("远端同步版本缺失，已停止同步".into()),
            None => Marker::default(),
        };
        let mut remote = Profiles::new();
        if let Some(ref snap) = snapshot {
            for wire in &snap.profiles {
                let p = if has_marker {
                    decode(key, wire.clone())?
                } else {
                    wire.clone()
                };
                if remote.insert(p.id.clone(), p).is_some() {
                    return Err("远端连接 ID 重复".into());
                }
            }
            if has_marker && marker.ids != remote.keys().cloned().collect() {
                return Err("远端连接列表不完整，同步已停止".into());
            }
        }
        let merged = merge(base, &before, &remote, &mut marker.deleted)?;
        // sha 为 None 表示新位置还没有文件（首次同步或从旧位置迁移），必须写入新位置
        let need_push = sha.is_none() || !has_marker || merged != remote;
        if need_push {
            marker.ids = merged.keys().cloned().collect();
            let encrypted = seal(
                key,
                &serde_json::to_string(&marker).map_err(|e| e.to_string())?,
            )?;
            let profiles = merged
                .values()
                .map(|p| encode(key, p))
                .collect::<Result<Vec<_>, _>>()?;
            let payload = serde_json::json!({
                "owner": "github",
                "revision": "",
                "marker": encrypted,
                "profiles": profiles,
            });
            let body = serde_json::to_vec_pretty(&payload).map_err(|e| e.to_string())?;
            match crate::github_sync::gh_put_file(
                token,
                repo,
                branch,
                &path,
                &body,
                sha.as_deref(),
                "xboard: sync profiles",
            )
            .await
            {
                Ok(()) => {}
                Err(e) if e.starts_with("CONFLICT") && attempts < 2 => continue,
                Err(e) => return Err(strip_conflict(e)),
            }
            // 迁移收尾：新位置写入成功后删除旧位置 {root}/profiles.json（失败不影响本次同步）
            if let Some(old_sha) = legacy_sha.as_deref() {
                let _ = crate::github_sync::gh_delete_file(
                    token,
                    repo,
                    branch,
                    &legacy_path,
                    old_sha,
                    "xboard: migrate profiles to profiles/",
                )
                .await;
            }
        }

        let mut conn = open_app_db()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        if local(&tx, &owner)? != before {
            return Err("本地连接已变动，请重试".into());
        }
        for id in before.keys().filter(|id| !merged.contains_key(*id)) {
            tx.execute(
                "DELETE FROM connection_profiles WHERE owner_id=? AND id=?",
                params![owner, id],
            )
            .map_err(|e| e.to_string())?;
        }
        for p in merged.values() {
            if before.get(&p.id) != Some(p) {
                save_owned(&tx, p, &owner)?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        crate::settings::invalidate_settings_cache();
        return Ok((merged.len(), merged));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(id: &str) -> Profile {
        Profile {
            id: id.into(),
            profile_type: "mysql".into(),
            name: id.into(),
            host: "localhost".into(),
            port: 3306,
            username: "".into(),
            password: "test-secret".into(),
            database: Some("private".into()),
            redis_db: None,
        }
    }
    #[test]
    fn encrypted_profile_roundtrip() {
        let p = sample("a");
        let wire = encode(&[8; 32], &p).unwrap();
        assert!(wire.database.is_none() && wire.password.starts_with("e2ee:v2:"));
        assert!(decode(&[7; 32], wire.clone()).is_err());
        assert_eq!(decode(&[8; 32], wire).unwrap(), p);
    }
    #[test]
    fn sync_preserves_deletes_and_detects_conflicts() {
        let mut deleted = BTreeSet::new();
        let base = Profiles::from([("a".into(), sample("a"))]);
        let empty = Profiles::new();
        assert!(merge(&base, &base, &empty, &mut deleted)
            .unwrap()
            .is_empty());
        assert!(merge(&empty, &base, &empty, &mut deleted).is_err());
        let mut modified = base.clone();
        modified.get_mut("a").unwrap().name = "edited".into();
        assert!(merge(&base, &modified, &empty, &mut deleted).is_err());
        let other = Profiles::from([("b".into(), sample("b"))]);
        assert_eq!(
            merge(&empty, &base, &other, &mut BTreeSet::new())
                .unwrap()
                .len(),
            2
        );
    }
}
