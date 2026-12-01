//! 云凭据生命周期（设计稿 §4.2 / D2 / D3，FR-07.2 硬约束）
//!
//! - secret key **只进系统钥匙串**（macOS Keychain / Windows Credential Manager），
//!   `settings.json` 只存 `credential_user`（endpoint|bucket|prefix 哈希）；
//! - 缺失时**明确报错**（`SYNC_NO_CREDENTIAL`），绝不静默降级为明文（D3）；
//! - 日志脱敏：secret 永不入日志，AK 只打前 4 位（NFR-3.2）。
//!
//! **定稿 R3 / C5**：core 只认 [`SecretStore`] trait。桌面实现（keyring）在
//! `cfg(not(target_env = "ohos"))` 下作为默认后端编译进 core；鸿蒙 target 上没有
//! keyring，必须由 ohos 壳在启动时注入 Asset Store Kit 实现。
//! 实测 cfg：`target_os="linux"` / `target_env="ohos"`（不是 target_os="ohos"）。

use sha2::{Digest, Sha256};
use std::sync::OnceLock;

pub const KEYRING_SERVICE: &str = "zhiluo";

/// 凭据后端：读 / 写 / 删 / 幂等删。实现由各平台壳提供。
pub trait SecretStore: Send + Sync {
    fn read(&self, user: &str) -> Result<String, String>;
    fn store(&self, user: &str, secret: &str) -> Result<(), String>;
    fn delete(&self, user: &str) -> Result<(), String>;
    fn delete_if_exists(&self, user: &str) -> bool;
}

static INJECTED: OnceLock<Box<dyn SecretStore>> = OnceLock::new();

/// 注入平台实现（ohos 壳启动时调用）。只允许一次，重复注入返回错误。
pub fn set_secret_store(store: Box<dyn SecretStore>) -> Result<(), String> {
    INJECTED
        .set(store)
        .map_err(|_| "SYNC_CONFIG_INVALID: SecretStore 已注入，不能重复设置".to_string())
}

fn resolve_store() -> Result<&'static dyn SecretStore, String> {
    if let Some(s) = INJECTED.get() {
        return Ok(s.as_ref());
    }
    #[cfg(not(target_env = "ohos"))]
    {
        static DEFAULT: KeyringStore = KeyringStore;
        return Ok(&DEFAULT);
    }
    #[cfg(target_env = "ohos")]
    Err("SYNC_NO_CREDENTIAL: 未注入 SecretStore（Asset Store Kit）".into())
}

// ---------------------------------------------------------------- 桌面默认后端（keyring）

#[cfg(not(target_env = "ohos"))]
struct KeyringStore;

#[cfg(not(target_env = "ohos"))]
fn entry(user: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEYRING_SERVICE, user).map_err(|e| format!("SYNC_KEYRING: {e}"))
}

#[cfg(not(target_env = "ohos"))]
impl SecretStore for KeyringStore {
    fn read(&self, user: &str) -> Result<String, String> {
        match entry(user)?.get_password() {
            Ok(s) => Ok(s),
            Err(keyring::Error::NoEntry) => {
                Err("SYNC_NO_CREDENTIAL: 钥匙串中无该配置的 secret，请重新输入".into())
            }
            Err(e) => Err(format!("SYNC_KEYRING: {e}")),
        }
    }
    fn store(&self, user: &str, secret: &str) -> Result<(), String> {
        if secret.is_empty() {
            return Err("SYNC_CONFIG_INVALID: secret key 不能为空".into());
        }
        entry(user)?.set_password(secret).map_err(|e| format!("SYNC_KEYRING: {e}"))
    }
    fn delete(&self, user: &str) -> Result<(), String> {
        match entry(user)?.delete_credential() {
            Ok(()) => Ok(()),
            Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(format!("SYNC_KEYRING: {e}")),
        }
    }
    fn delete_if_exists(&self, user: &str) -> bool {
        matches!(entry(user).ok().and_then(|e| e.delete_credential().ok()), Some(()))
    }
}

/// 写入/覆盖 secret（保存配置时调用；UI 只展示 ••••••••）
pub fn store_secret(user: &str, secret: &str) -> Result<(), String> {
    // 真机实测：密码型输入框在键盘遮挡、页面重排时会把「前导空格 + 乱序字符」
    // 写进来（长度看着对得上，肉眼与长度校验都发现不了），随后 OSS 只回
    // `SignatureDoesNotMatch`，极难定位。密钥不可能含空白字符，落库前统一裁掉。
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return Err("SYNC_CONFIG_INVALID: secret key 不能为空".into());
    }
    resolve_store()?.store(user, trimmed)
}

/// 读取 secret。条目不存在 → `SYNC_NO_CREDENTIAL`（UI 引导重新输入，不降级）。
pub fn read_secret(user: &str) -> Result<String, String> {
    resolve_store()?.read(user)
}

/// 删除条目（「清除云凭据」按钮）。不存在视为已清除（幂等）。
pub fn delete_secret(user: &str) -> Result<(), String> {
    resolve_store()?.delete(user)
}

/// 旧条目清理（改配置后 UI 提示「旧凭据位于 …，可一键清理」）
pub fn delete_secret_if_exists(user: &str) -> bool {
    resolve_store().map(|s| s.delete_if_exists(user)).unwrap_or(false)
}

// ---------------------------------------------------------------- 纯函数（不碰平台）

/// keyring 条目的 user 名：`{endpoint}|{bucket}|{prefix}` 哈希前 16 位 hex。
/// （设计稿 D2 写 SHA-1；实现用已有的 sha2 依赖取 SHA-256 前 16 位，抗碰撞更强，语义不变）
pub fn credential_user(endpoint: &str, bucket: &str, prefix: &str) -> String {
    let mut h = Sha256::new();
    h.update(endpoint.trim().trim_end_matches('/').as_bytes());
    h.update(b"|");
    h.update(bucket.as_bytes());
    h.update(b"|");
    h.update(prefix.trim_matches('/').as_bytes());
    let out = h.finalize();
    out[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Access Key 只打前 4 位（固定掩码，不泄露长度）
pub fn redact_ak(ak: &str) -> String {
    let head: String = ak.chars().take(4).collect();
    if ak.chars().count() <= 4 {
        return head;
    }
    format!("{head}******")
}

/// secret 永不入日志：固定输出掩码
pub fn redact_secret() -> &'static str {
    "••••••••"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_credential_user_shape_and_stability() {
        let u1 = credential_user("https://minio.example.com:9000", "wiznotes", "wiznotes");
        assert_eq!(u1.len(), 16);
        assert!(u1.bytes().all(|b| b.is_ascii_hexdigit()));
        let u2 = credential_user("https://minio.example.com:9000/", "wiznotes", "/wiznotes/");
        assert_eq!(u1, u2, "endpoint 尾斜杠 / prefix 首尾斜杠不影响哈希");
        let u3 = credential_user("https://minio.example.com:9000", "wiznotes", "backup");
        assert_ne!(u1, u3);
    }

    #[test]
    fn test_redact() {
        assert_eq!(redact_ak("WIZACCESSKEY"), "WIZA******");
        assert_eq!(redact_ak("ab"), "ab");
        assert_eq!(redact_secret(), "••••••••");
    }
}
