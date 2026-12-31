#![allow(dead_code)]
use crate::settings::{app_data_dir, get_setting, set_setting};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use parking_lot::Mutex;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::pbkdf2;
use ring::rand::{SecureRandom, SystemRandom};
use std::fs;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::LazyLock;

const LOCAL_PREFIX: &str = "enc:v1:";
static RNG: LazyLock<SystemRandom> = LazyLock::new(SystemRandom::new);
static LOCAL_KEY: LazyLock<Mutex<Option<[u8; 32]>>> = LazyLock::new(|| Mutex::new(None));


fn vault_key_path() -> PathBuf {
    app_data_dir().join("vault.key")
}

const DPAPI_PREFIX: &str = "dpapi:v1:";

/// Windows 上用系统 DPAPI（当前用户上下文）保护本地主密钥文件，避免密钥以明文形式落盘；
/// 其他平台保持 Base64 文件并限制为 0600。
#[cfg(windows)]
mod dpapi {
    use std::ffi::c_void;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

    #[link(name = "crypt32")]
    unsafe extern "system" {
        fn CryptProtectData(
            p_data_in: *const DataBlob,
            sz_data_descr: *const u16,
            p_optional_entropy: *const DataBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *mut c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
        fn CryptUnprotectData(
            p_data_in: *const DataBlob,
            ppsz_data_descr: *mut *mut u16,
            p_optional_entropy: *const DataBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *mut c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(hmem: *mut c_void) -> *mut c_void;
    }

    fn data_blob(bytes: &[u8]) -> DataBlob {
        DataBlob {
            cb_data: bytes.len() as u32,
            pb_data: bytes.as_ptr() as *mut u8,
        }
    }

    fn take_output(out: DataBlob) -> Vec<u8> {
        if out.pb_data.is_null() || out.cb_data == 0 {
            return Vec::new();
        }
        let result = unsafe { std::slice::from_raw_parts(out.pb_data, out.cb_data as usize) }.to_vec();
        unsafe {
            LocalFree(out.pb_data as *mut c_void);
        }
        result
    }

    pub fn protect(plain: &[u8]) -> Result<Vec<u8>, String> {
        let input = data_blob(plain);
        let mut out = DataBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        let ok = unsafe {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return Err("DPAPI 加密本地密钥失败".into());
        }
        Ok(take_output(out))
    }

    pub fn unprotect(cipher: &[u8]) -> Result<Vec<u8>, String> {
        let input = data_blob(cipher);
        let mut out = DataBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return Err("DPAPI 解密本地密钥失败（密钥文件可能不属于当前 Windows 用户或已损坏）".into());
        }
        Ok(take_output(out))
    }
}

fn encode_local_key_bytes(bytes: &[u8]) -> Result<String, String> {
    #[cfg(windows)]
    {
        Ok(format!("{DPAPI_PREFIX}{}", B64.encode(dpapi::protect(bytes)?)))
    }
    #[cfg(not(windows))]
    {
        Ok(B64.encode(bytes))
    }
}

fn read_local_key_file(path: &PathBuf) -> Result<[u8; 32], String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("读取本地密钥失败: {e}"))?;
    let trimmed = raw.trim();
    let decoded = if let Some(encoded) = trimmed.strip_prefix(DPAPI_PREFIX) {
        #[cfg(windows)]
        {
            let cipher = B64
                .decode(encoded)
                .map_err(|e| format!("解析本地密钥失败: {e}"))?;
            dpapi::unprotect(&cipher)?
        }
        #[cfg(not(windows))]
        {
            let _ = encoded;
            return Err("该密钥文件由 Windows DPAPI 保护，无法在当前系统读取".into());
        }
    } else {
        let plain = B64
            .decode(trimmed)
            .map_err(|e| format!("解析本地密钥失败: {e}"))?;
        // 兼容旧版明文 Base64 密钥：读取成功后在 Windows 上自动迁移为 DPAPI 保护格式。
        #[cfg(windows)]
        if plain.len() == 32 {
            if let Ok(wrapped) = encode_local_key_bytes(&plain) {
                let _ = fs::write(path, wrapped.as_bytes());
            }
        }
        plain
    };
    if decoded.len() != 32 {
        return Err("本地密钥长度异常".into());
    }
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&decoded);
    Ok(arr)
}

fn load_or_create_local_key() -> Result<[u8; 32], String> {
    let mut guard = LOCAL_KEY.lock();
    if let Some(k) = *guard {
        return Ok(k);
    }
    let path = vault_key_path();
    let key = if path.exists() {
        read_local_key_file(&path)?
    } else {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建密钥目录失败: {e}"))?;
        }
        let mut arr = [0u8; 32];
        RNG.fill(&mut arr)
            .map_err(|_| "生成本地随机密钥失败".to_string())?;
        let encoded = encode_local_key_bytes(&arr)?;
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut f) => {
                use std::io::Write;
                f.write_all(encoded.as_bytes())
                    .map_err(|e| format!("保存本地密钥失败: {e}"))?;
                let _ = f.sync_all();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
                }
                arr
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                read_local_key_file(&path)?
            }
            Err(e) => return Err(format!("保存本地密钥失败: {e}")),
        }
    };
    *guard = Some(key);
    Ok(key)
}

fn aes_gcm_encrypt(key_bytes: &[u8; 32], prefix: &str, plaintext: &str) -> Result<String, String> {
    if plaintext.is_empty() {
        return Ok(String::new());
    }
    let mut nonce_bytes = [0u8; NONCE_LEN];
    RNG.fill(&mut nonce_bytes)
        .map_err(|_| "生成随机 Nonce 失败".to_string())?;
    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes)
        .map_err(|_| "初始化加密密钥失败".to_string())?;
    let key = LessSafeKey::new(unbound);
    let mut in_out = plaintext.as_bytes().to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce_bytes),
        Aad::from(prefix.as_bytes()),
        &mut in_out,
    )
    .map_err(|_| "数据加密失败".to_string())?;
    let mut combined = Vec::with_capacity(NONCE_LEN + in_out.len());
    combined.extend_from_slice(&nonce_bytes);
    combined.extend_from_slice(&in_out);
    Ok(format!("{prefix}{}", B64.encode(combined)))
}

fn aes_gcm_decrypt(key_bytes: &[u8; 32], prefix: &str, encoded: &str) -> Result<String, String> {
    let Some(rest) = encoded.strip_prefix(prefix) else {
        return Ok(encoded.to_string());
    };
    let mut combined = B64
        .decode(rest.trim())
        .map_err(|_| "密文格式无效".to_string())?;
    if combined.len() <= NONCE_LEN {
        return Err("密文数据不完整".into());
    }
    let nonce_bytes: [u8; NONCE_LEN] = combined[..NONCE_LEN]
        .try_into()
        .map_err(|_| "Nonce 长度无效".to_string())?;
    let ct = &mut combined[NONCE_LEN..];
    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes)
        .map_err(|_| "初始化解密密钥失败".to_string())?;
    let key = LessSafeKey::new(unbound);
    let plain = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(prefix.as_bytes()),
            ct,
        )
        .map_err(|_| "数据解密失败（密钥不匹配或数据被篡改）".to_string())?;
    String::from_utf8(plain.to_vec()).map_err(|_| "解密结果不是有效 UTF-8".to_string())
}

/// 使用本机主密钥加密敏感字符串（若已加密则不重复加密）
pub fn local_encrypt(plaintext: &str) -> Result<String, String> {
    if plaintext.is_empty() || plaintext.starts_with(LOCAL_PREFIX) {
        return Ok(plaintext.to_string());
    }
    let key = load_or_create_local_key()?;
    aes_gcm_encrypt(&key, LOCAL_PREFIX, plaintext)
}

/// 使用本机主密钥解密敏感字符串（兼容历史明文）
pub fn local_decrypt(value: &str) -> Result<String, String> {
    if !value.starts_with(LOCAL_PREFIX) {
        return Ok(value.to_string());
    }
    let key = load_or_create_local_key()?;
    aes_gcm_decrypt(&key, LOCAL_PREFIX, value)
}

pub(crate) fn sync_key(owner: &str, passphrase: &str) -> [u8; 32] {
    let mut key = [0; 32];
    pbkdf2::derive(pbkdf2::PBKDF2_HMAC_SHA256, NonZeroU32::new(600_000).unwrap(),
        format!("xboard:sync:v2:{owner}").as_bytes(), passphrase.as_bytes(), &mut key);
    key
}

pub(crate) fn seal(key: &[u8; 32], value: &str) -> Result<String, String> {
    aes_gcm_encrypt(key, "e2ee:v2:", value)
}

pub(crate) fn unseal(key: &[u8; 32], value: &str) -> Result<String, String> {
    if !value.starts_with("e2ee:v2:") { return Err("连接密文格式有误".into()); }
    aes_gcm_decrypt(key, "e2ee:v2:", value)
}

/// 二进制数据的端到端加密（用于图床图片同步）：格式为 [12 字节 nonce][密文 + 16 字节 tag]
pub(crate) fn seal_bytes(key: &[u8; 32], data: &[u8]) -> Result<Vec<u8>, String> {
    let mut nonce_bytes = [0u8; NONCE_LEN];
    RNG.fill(&mut nonce_bytes)
        .map_err(|_| "生成随机 Nonce 失败".to_string())?;
    let unbound = UnboundKey::new(&AES_256_GCM, key)
        .map_err(|_| "初始化加密密钥失败".to_string())?;
    let aead = LessSafeKey::new(unbound);
    let mut in_out = data.to_vec();
    aead.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce_bytes),
        Aad::empty(),
        &mut in_out,
    )
    .map_err(|_| "数据加密失败".to_string())?;
    let mut out = Vec::with_capacity(NONCE_LEN + in_out.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&in_out);
    Ok(out)
}

/// 解密 seal_bytes 生成的二进制密文
pub(crate) fn unseal_bytes(key: &[u8; 32], data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() <= NONCE_LEN {
        return Err("密文数据不完整".into());
    }
    let nonce_bytes: [u8; NONCE_LEN] = data[..NONCE_LEN]
        .try_into()
        .map_err(|_| "Nonce 长度无效".to_string())?;
    let mut ct = data[NONCE_LEN..].to_vec();
    let unbound = UnboundKey::new(&AES_256_GCM, key)
        .map_err(|_| "初始化解密密钥失败".to_string())?;
    let aead = LessSafeKey::new(unbound);
    let plain = aead
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::empty(),
            &mut ct,
        )
        .map_err(|_| "数据解密失败（密钥不匹配或数据被篡改）".to_string())?;
    Ok(plain.to_vec())
}

fn vault_db_key(key: &str) -> Result<String, String> {
    let trimmed = key.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.'))
    {
        return Err("保险库键名无效".into());
    }
    Ok(format!("vault:kv:{trimmed}"))
}

#[tauri::command]
pub fn vault_get(key: String) -> Result<Option<String>, String> {
    let db_key = vault_db_key(&key)?;
    match get_setting(&db_key) {
        Some(raw) => Ok(Some(local_decrypt(&raw)?)),
        None => Ok(None),
    }
}

#[tauri::command]
pub fn vault_set(key: String, value: String) -> Result<(), String> {
    let db_key = vault_db_key(&key)?;
    let encrypted = local_encrypt(&value)?;
    set_setting(&db_key, &encrypted)
}

#[tauri::command]
pub fn vault_remove(key: String) -> Result<(), String> {
    let db_key = vault_db_key(&key)?;
    crate::settings::remove_setting(&db_key).map_err(|e| format!("删除安全项失败: {e}"))
}
