//! **M0 · 前缀校验与云端键布局**（定稿 §3 / 硬约束 H1 / INV9 / INV10）
//!
//! 三层身份：**账号 `{user}` / 库 `{lib}` / 设备 `{dev}`**（§3.0）。
//!
//! ## H1（硬约束）：`{user}` 必须是英文 ID
//!
//! 形式 `^[a-z0-9][a-z0-9_-]{1,31}$` —— 只允许小写字母、数字、`-`、`_`，长度 2–32，
//! 首字符为字母或数字。**禁止中文、大写、空格，以及 `.` `:` `@` `%` `/`。**
//!
//! 理由不是审美，是会真的坏：非 ASCII 与上述特殊字符在不同 S3 实现
//! （Ceph RGW / 阿里云 OSS / 各语言 SDK）里**百分号转义的规则不一致**，
//! 同一个逻辑键会被两个客户端写成**两个不同的对象键**——表现就是「明明传上去了却读不到」。
//!
//! 三条落地（§3.0 H1）：
//! 1. **建库时校验**，不合法直接拒绝创建；
//! 2. **每次加载设置时再校验一遍**（防止有人手工改配置文件绕过 UI）；
//! 3. 发现非法前缀时**拒绝同步并给出明确报错**，**绝不静默转义**。
//!
//! ## §3.0 命名原则
//!
//! 1. **身份用 uuid，展示用 name** —— `name` 只存在 `state.json` 里，**不进任何 key**。
//! 2. **key 里不出现机器名、平台、机型**（隐私 + 防身份漂移）。
//! 3. **`{user}` 是账号标识，不是昵称**；中文昵称放 `profile.json`。
//! 4. **前缀只在一处拼接** —— 内部一律用「相对前缀的键」，读侧统一归一化一次。
//!    本模块的 [`CloudPrefix`] 就是那**唯一**的拼接点。

use std::path::Path;

use sha2::{Digest, Sha256};

/// `{user}` 允许的字符集（§3.0 H1）
pub const USER_ALLOWED: &str = "abcdefghijklmnopqrstuvwxyz0123456789-_";
/// `{user}` 长度下限（含）
pub const USER_MIN_LEN: usize = 2;
/// `{user}` 长度上限（含）
pub const USER_MAX_LEN: usize = 32;

/// 错误码前缀：前缀非法 ⇒ 拒绝同步（**绝不静默转义**，H1 落地第 3 条）
pub const ERR_PREFIX_INVALID: &str = "OBJ_PREFIX_INVALID";

/// 校验 `{user}`（账号 ID）。**不合法即 Err**，绝不自动修正。
pub fn validate_user(user: &str) -> Result<(), String> {
    let bytes = user.as_bytes();
    if bytes.len() < USER_MIN_LEN || bytes.len() > USER_MAX_LEN {
        return Err(format!(
            "{ERR_PREFIX_INVALID}: 账号 ID 长度须为 {USER_MIN_LEN}–{USER_MAX_LEN}，实际 {}（{user}）",
            bytes.len()
        ));
    }
    let first = bytes[0] as char;
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(format!(
            "{ERR_PREFIX_INVALID}: 账号 ID 首字符须为小写字母或数字（{user}）"
        ));
    }
    for (i, b) in bytes.iter().enumerate() {
        let c = *b as char;
        if !USER_ALLOWED.contains(c) {
            return Err(format!(
                "{ERR_PREFIX_INVALID}: 账号 ID 第 {} 个字符 '{c}' 非法（只允许小写字母、数字、-、_）",
                i + 1
            ));
        }
    }
    Ok(())
}

/// 校验 uuid v4 的**标准小写带连字符**形式（§3.0：「`{lib}` 与 `{dev}` 统一用标准小写带连字符形式，
/// 不接受大写变体或去掉连字符的写法」）。
pub fn validate_uuid_v4(id: &str, what: &str) -> Result<(), String> {
    const GROUPS: [usize; 5] = [8, 4, 4, 4, 12];
    let parts: Vec<&str> = id.split('-').collect();
    if parts.len() != GROUPS.len() {
        return Err(format!(
            "{ERR_PREFIX_INVALID}: {what} 须为 uuid v4 标准小写带连字符形式（8-4-4-4-12），实际 {id}"
        ));
    }
    for (p, &len) in parts.iter().zip(GROUPS.iter()) {
        if p.len() != len || !p.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return Err(format!(
                "{ERR_PREFIX_INVALID}: {what} 段 '{p}' 非法（长度或字符集不对）：{id}"
            ));
        }
    }
    Ok(())
}

/// 生成新设备 uuid v4（**永不复用**：重装系统 = 新 uuid；复用会让两台机器的水位互相污染，
/// 也会在规范序里撞车 —— §3.1）。
pub fn new_device_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// uuid v4 的**短形式**：前 8 位十六进制（§10 参数表「冲突副本 id 短形式」）。
/// 冲突副本名用它 ⇒ 名带**事实**（设备 id）而不是**计数**（INV15）。
pub fn short_device_id(device: &str) -> String {
    device
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(8)
        .collect::<String>()
}

/// **冲突副本 id 短形式**（§10 参数表：「冲突副本 id 短形式 = `device_id` 前 8 位十六进制」）。
///
/// **只对 uuid 形态**（剥掉连字符后 32 位十六进制）做截断；
/// 其它字面量（基线漂移用的 `base`、测试里的 `d1`）**原样保留** ——
/// 否则 `short_device_id("base")` 会因「过滤掉非十六进制字符」而变成 `"ba"`。
pub fn conflict_id(device: &str) -> String {
    let stripped: String = device.chars().filter(|c| *c != '-').collect();
    if stripped.len() == 32 && stripped.chars().all(|c| c.is_ascii_hexdigit()) {
        stripped[..8].to_string()
    } else {
        device.to_string()
    }
}

/// uuid v4 的**原始 16 字节**（规范序第二关键字用，§5.1）。
///
/// 规范序按「`device_id` 的 16 字节原始值」比较，**与语言 / locale / 大小写规则无关**。
/// 实现走「剥掉连字符后的 32 位十六进制按字节两两还原」⇒ 与 uuid crate 的
/// `as_bytes()`（标准大端表示）逐字节一致。
pub fn device_bytes(device: &str) -> Vec<u8> {
    let hex: String = device.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    let mut out = Vec::with_capacity(16);
    let hb = hex.as_bytes();
    let mut i = 0;
    while i + 1 < hb.len() && out.len() < 16 {
        let hi = (hb[i] as char).to_digit(16).unwrap_or(0) as u8;
        let lo = (hb[i + 1] as char).to_digit(16).unwrap_or(0) as u8;
        out.push((hi << 4) | lo);
        i += 2;
    }
    out
}

/// 云端对象键的**唯一拼接点**（§3.0 原则 4）。
///
/// 相对键（`devices/...` / `snapshot/...` / `trees/...` / `blobs/...`）→ 完整键。
/// 内部任何地方都**不得**自己拼 `{user}/{lib}/`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudPrefix {
    user: String,
    lib: String,
}

impl CloudPrefix {
    /// 构造并校验（H1：建库时校验 ⇒ 不合法直接拒绝创建）。
    pub fn new(user: &str, lib: &str) -> Result<Self, String> {
        validate_user(user)?;
        validate_uuid_v4(lib, "库 ID")?;
        Ok(Self {
            user: user.to_string(),
            lib: lib.to_string(),
        })
    }

    pub fn user(&self) -> &str {
        &self.user
    }

    pub fn lib(&self) -> &str {
        &self.lib
    }

    /// `{user}/{lib}`（相对 bucket 根）
    pub fn root(&self) -> String {
        format!("{}/{}", self.user, self.lib)
    }

    /// 相对键 → 完整键。
    pub fn key(&self, rest: &str) -> String {
        let rest = rest.trim_start_matches('/');
        if rest.is_empty() {
            self.root()
        } else {
            format!("{}/{}", self.root(), rest)
        }
    }

    /// 设备 `state.json`（§3.1）
    pub fn device_state(&self, dev: &str) -> String {
        self.key(&format!("devices/{dev}/state.json"))
    }

    /// 设备日志段（§3.2，段号 8 位零填充）
    pub fn device_log(&self, dev: &str, seq: u64) -> String {
        self.key(&format!("devices/{dev}/log/{seq:08}.jsonl"))
    }

    /// 设备日志段前缀（List 用）
    pub fn device_log_prefix(&self, dev: &str) -> String {
        self.key(&format!("devices/{dev}/log/"))
    }

    /// 快照对象（§3.4，key = 内容 hash）
    pub fn snapshot(&self, state_hash: &str) -> String {
        self.key(&format!("snapshot/{state_hash}.json"))
    }

    /// 快照缓存指针（§3.4，纯缓存、last-writer-wins）
    pub fn snapshot_latest(&self) -> String {
        self.key("snapshot/latest.json")
    }

    /// 快照前缀（List 用）
    pub fn snapshot_prefix(&self) -> String {
        self.key("snapshot/")
    }

    /// 设备前缀（List 用）
    pub fn devices_prefix(&self) -> String {
        self.key("devices/")
    }

    /// tree 对象（§3.3，`{hh}` = hash 前两位）
    pub fn tree(&self, tree_id: &str) -> String {
        self.key(&format!("trees/{tree_id}"))
    }

    /// blob 对象（§3.3）
    pub fn blob(&self, blob_id: &str) -> String {
        self.key(&format!("blobs/{blob_id}"))
    }

    /// 展示用信息（§3.1，随时可改）
    pub fn profile(&self) -> String {
        self.key("profile.json")
    }
}

/// 对象存储连接与身份配置（**不含 secret** —— secret 走系统钥匙串，见 `credential.rs`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjConfig {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub path_style: bool,
    pub access_key_id: String,
    /// 账号 ID（`{user}`，H1）
    pub user: String,
    /// 库 uuid v4（`{lib}`）
    pub lib: String,
    /// 设备 uuid v4（`{dev}`）
    pub device: String,
    /// 设备展示名（**只进 `state.json` 的 `name` 字段，绝不进任何 key**，§3.0 原则 1）
    pub device_name: String,
}

impl ObjConfig {
    /// 校验配置（**加载设置时再校验一遍** —— H1 落地第 2 条，防止手工改配置绕过 UI）。
    pub fn validate(&self) -> Result<(), String> {
        if self.endpoint.trim().is_empty() {
            return Err(format!("{ERR_PREFIX_INVALID}: endpoint 不能为空"));
        }
        if self.bucket.trim().is_empty() {
            return Err(format!("{ERR_PREFIX_INVALID}: bucket 不能为空"));
        }
        validate_user(&self.user)?;
        validate_uuid_v4(&self.lib, "库 ID")?;
        validate_uuid_v4(&self.device, "设备 ID")?;
        Ok(())
    }

    pub fn prefix(&self) -> Result<CloudPrefix, String> {
        CloudPrefix::new(&self.user, &self.lib)
    }
}

/// 内容寻址的 hash：**sha256 十六进制**（§10 允许 base64url(32 字节) 作为可选实现选择，
/// 本实现取 hex —— 键里 `{hh}` 是「hash 前两位十六进制」，hex 与该布局直接对齐）。
pub fn content_hash(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// 内容寻址的**对象 id**：`{hh}/{hash}`（§3：`{hh}` = hash 前两位十六进制，
/// 把对象摊到 256 个前缀下，避免单前缀对象过多）。
pub fn content_id(hash_hex: &str) -> String {
    if hash_hex.len() < 2 {
        return hash_hex.to_string();
    }
    format!("{}/{}", &hash_hex[..2], hash_hex)
}

/// 内容寻址 id 的短形式（树/日志记录里用的就是它：`"ab/ab12…"`）。
pub fn content_id_of(bytes: &[u8]) -> String {
    content_id(&content_hash(bytes))
}

/// 从对象 id 反推 hash（`{hh}/{hash}` → `{hash}`）。
pub fn hash_of_id(id: &str) -> Option<&str> {
    id.split_once('/').map(|(_, h)| h)
}

/// 库根是否位于源目录之内（Q18 红线的**只读探测**）。
///
/// **库根/同步根不得等于或位于源之内**；**库包含源（祖先方向）放行**。
pub fn library_inside_source(library: &Path, source: &Path) -> bool {
    let lib = crate::config::canon_best_effort(library);
    let src = crate::config::canon_best_effort(source);
    lib.starts_with(&src)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_user_accepts_legal_ids() {
        for ok in ["ab", "a1", "user", "u-1", "u_1", "0123456789", "a".repeat(32).as_str()] {
            assert!(validate_user(ok).is_ok(), "应通过：{ok}");
        }
    }

    /// **H1 的红线用例**：中文 / 大写 / 空格 / `.` `:` `@` `%` `/` 全部必须被拒，
    /// 且**不得**被静默转义（错误码必须是 `OBJ_PREFIX_INVALID`）。
    #[test]
    fn test_validate_user_rejects_illegal_ids() {
        for bad in [
            "a",           // 太短
            "",            // 空
            "用户",         // 中文
            "User",        // 大写
            "us er",       // 空格
            "u.s",         // 点
            "u:s",         // 冒号
            "u@s",         // at
            "u%s",         // 百分号
            "u/s",         // 斜杠
            "-u",          // 首字符非字母数字
            "_u",          // 首字符非字母数字
            &"a".repeat(33), // 太长
        ] {
            let e = validate_user(bad).unwrap_err();
            assert!(
                e.starts_with(ERR_PREFIX_INVALID),
                "应拒绝并给明确错误码：{bad} → {e}"
            );
        }
    }

    /// **变异检查**：把校验删掉（恒 Ok）⇒ 本用例必须红。
    #[test]
    fn test_validate_user_is_actually_enforcing() {
        assert!(validate_user("用户").is_err(), "中文必须被拒");
        assert!(validate_user("AB").is_err(), "大写必须被拒");
    }

    #[test]
    fn test_validate_uuid_v4_shape() {
        assert!(validate_uuid_v4("9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a204", "库 ID").is_ok());
        for bad in [
            "9f2c4e186b7a4d31a5e077c1d3b9a204",         // 无连字符
            "9F2C4E18-6B7A-4D31-A5E0-77C1D3B9A204",      // 大写
            "9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a20",       // 长度不对
            "9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a204x",     // 多一字符
        ] {
            assert!(
                validate_uuid_v4(bad, "库 ID").is_err(),
                "应拒绝：{bad}"
            );
        }
    }

    /// **INV10**：非法前缀必须**拒绝同步**，不是「换个编码继续跑」。
    #[test]
    fn test_cloud_prefix_rejects_illegal_user() {
        assert!(CloudPrefix::new("用户", "9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a204").is_err());
        assert!(CloudPrefix::new("ok", "not-a-uuid").is_err());
    }

    /// **§3.0 原则 4**：前缀只在一处拼接 ⇒ 全部相对键都经同一个 `key()`。
    #[test]
    fn test_key_layout_is_single_source() {
        let p = CloudPrefix::new("acme", "9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a204").unwrap();
        assert_eq!(p.key("devices/d1/state.json"), "acme/9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a204/devices/d1/state.json");
        assert_eq!(p.device_log("d1", 42), "acme/9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a204/devices/d1/log/00000042.jsonl");
        assert_eq!(p.snapshot_latest(), "acme/9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a204/snapshot/latest.json");
        // 所有键都带 `{user}/{lib}` 两段
        for k in [p.device_state("d1"), p.snapshot("ab/x"), p.tree("ab/x"), p.blob("ab/x")] {
            assert!(k.starts_with("acme/9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a204/"), "{k}");
        }
    }

    /// 设备短形式（§10：前 8 位十六进制）与原始字节（§5.1 规范序第二关键字）。
    #[test]
    fn test_device_short_and_bytes() {
        let d = "9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a204";
        assert_eq!(short_device_id(d), "9f2c4e18");
        assert_eq!(device_bytes(d).len(), 16);
        assert_eq!(device_bytes(d)[0], 0x9f);
        assert_eq!(device_bytes(d)[15], 0x04);
        // 两个设备按原始字节比较 ⇒ 与 uuid crate 的 as_bytes 一致
        let a = "00000000-0000-0000-0000-000000000001";
        let b = "00000000-0000-0000-0000-000000000002";
        assert!(device_bytes(a) < device_bytes(b));
    }

    #[test]
    fn test_content_id_layout() {
        let id = content_id_of(b"hello");
        assert!(id.contains('/'), "对象 id 形如 {{hh}}/{{hash}}：{id}");
        let (hh, h) = id.split_once('/').unwrap();
        assert_eq!(hh.len(), 2);
        assert_eq!(h.len(), 64);
        assert_eq!(hash_of_id(&id), Some(h));
        // 同内容同 id（内容寻址自证）
        assert_eq!(content_id_of(b"hello"), id);
        assert_ne!(content_id_of(b"hello2"), id);
    }
}
