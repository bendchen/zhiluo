//! **对象存储同步的服务层**（`docs/对象存储开发定稿V2.md`）
//!
//! 引擎（[`crate::objstore::engine`]）只管「规范序 / 折叠 / 判定表 / 三相位」，
//! **不知道**配置长什么样、凭据从哪来、本地库在哪。本文件就是那层「接线」：
//!
//! ```text
//! Settings.obj ──▶ ObjConfig ──▶ CloudPrefix ──▶ ObjectStore(S3Store)
//!      │                              ▲
//!      │                              │
//!      └──▶ LocalState(objstate.json) ┘
//!                    │
//!                    ▼
//!             ObjSyncEngine + FsLibrary ──▶ ObjSyncReport
//! ```
//!
//! ## 与旧引擎的隔离（定稿 §14）
//!
//! - 独立的配置段（`Settings.obj`）、独立的状态文件（`objstate.json`）、独立的告警码；
//! - **不迁移旧格式**（重建制：两代格式不互通，也不试图互相读）。
//!
//! ## 三条硬纪律
//!
//! 1. **绝不静默转义**（H1）：`{user}` 非法 ⇒ 直接拒绝，不改写。
//! 2. **绝不拿本地时钟当 age 基准**（INV24）：时间只来自服务端 `Last-Modified`。
//! 3. **只有「配对」才清本地**（§5.5 J1）：改配置指向别的库 ⇒ 清本地冷启动；
//!    改配置指向**别的库**才清，已配对设备（`cloud=ours × local=same`）**一律走增量**，
//!    云端非空**不是**清本地的理由。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::config::{self, Settings};
use crate::objstore::engine::{LocalLibrary, ObjSyncEngine, ObjSyncReport, SyncOutcome};
use crate::objstore::local::FsLibrary;
use crate::objstore::maintain::{self, CompactReport, GcCursor, GcReport};
use crate::objstore::prefix::{CloudPrefix, ObjConfig};
use crate::objstore::state::LocalState;
use crate::store::{ObjectStore, S3Store};

/// 错误码：对象存储同步未启用
pub const ERR_DISABLED: &str = "OBJ_DISABLED";
/// 错误码：缺凭据
pub const ERR_NO_CREDENTIAL: &str = "OBJ_NO_CREDENTIAL";
/// 错误码：配置非法
pub const ERR_CONFIG_INVALID: &str = "OBJ_CONFIG_INVALID";
/// 错误码：库里没有可同步的笔记（库未就绪）
pub const ERR_NO_LIBRARY: &str = "OBJ_NO_LIBRARY";

/// **对象存储同步的一次运行上下文**（配置 + 存储 + 本地路径）
#[derive(Clone)]
pub struct ObjContext {
    /// 连接与身份配置
    pub cfg: ObjConfig,
    /// 对象存储
    pub store: Arc<dyn ObjectStore>,
    /// 库根
    pub library_dir: PathBuf,
    /// 派生索引（库根之外）
    pub index_db: PathBuf,
    /// 派生数据根（`~/.zhiluo`）
    pub home: PathBuf,
}

impl ObjContext {
    /// 键前缀（**唯一**拼接点）
    pub fn prefix(&self) -> Result<CloudPrefix, String> {
        self.cfg.prefix()
    }
}

// ---------------------------------------------------------------- 配置

/// 已知只允许、或官方推荐 virtual-hosted 的公有云 S3 兼容域名。
///
/// 自建 MinIO / Ceph RGW **不在此列**：MinIO 默认只接受 path-style，
/// virtual-host 要额外配 `MINIO_DOMAIN` + 通配 DNS/TLS（官方文档），
/// 因此自建域名必须保留 path-style 开关。
pub fn is_virtual_host_only_endpoint(host: &str) -> bool {
    let h = host.trim().trim_end_matches('.').to_lowercase();
    h.ends_with(".aliyuncs.com")
        || h.ends_with(".amazonaws.com")
        || h.ends_with(".amazonaws.com.cn")
        || h.ends_with(".myqcloud.com")
        || h.ends_with(".myhuaweicloud.com")
        || h.ends_with(".r2.cloudflarestorage.com")
        || h.ends_with(".backblazeb2.com")
        || h == "storage.googleapis.com"
        || h == "storage.cloud.google.com"
}

/// 公有云 region 推导：仅在用户没显式指定时兜底。
fn derive_public_cloud_region(host: &str) -> Option<String> {
    let h = host.trim().trim_end_matches('.').to_lowercase();
    if h.ends_with(".aliyuncs.com") {
        let r = h.split('.').next()?.trim_end_matches("-internal");
        return (!r.is_empty()).then(|| r.to_string());
    }
    if h.ends_with(".amazonaws.com") || h.ends_with(".amazonaws.com.cn") {
        // s3.us-west-2.amazonaws.com / bucket.s3.us-west-2.amazonaws.com / *.s3express-*.usw2.amazonaws.com
        let parts: Vec<&str> = h.split('.').collect();
        for (i, p) in parts.iter().enumerate() {
            if *p == "s3" || p.starts_with("s3-") {
                if let Some(region) = parts.get(i + 1) {
                    if !region.is_empty() {
                        return Some((*region).to_string());
                    }
                }
            }
        }
    }
    None
}

fn normalize_public_cloud_endpoint(cfg: &mut ObjConfig, host: &str) {
    if !is_virtual_host_only_endpoint(host) {
        return;
    }
    cfg.path_style = false;
    if cfg.region.is_empty() || cfg.region == "us-east-1" {
        if let Some(r) = derive_public_cloud_region(host) {
            cfg.region = r;
        }
    }
}

/// **由 [`Settings`] 构造 [`ObjConfig`]**（并做**全部**校验）。
///
/// 校验比引擎内部的 `ObjConfig::validate` 更严一档：这里额外检查
/// endpoint 的 scheme（明文 HTTP 只允许本机 / 内网私有 IP，与旧引擎同口径），
/// 避免手改 settings.json 绕过 UI 把公网地址写成明文。
pub fn obj_config(s: &Settings) -> Result<ObjConfig, String> {
    let o = &s.obj;
    // endpoint 归一：**无 scheme 时补 `https://`**（与 `S3Store::new` 同一口径 ——
    // 两处各补一次会导致「配置里写的」与「实际连的」不是同一个地址）。
    let mut endpoint = o.endpoint.trim().trim_end_matches('/').to_string();
    if !endpoint.is_empty()
        && !endpoint.starts_with("http://")
        && !endpoint.starts_with("https://")
    {
        endpoint = format!("https://{endpoint}");
    }
    let mut cfg = ObjConfig {
        endpoint,
        bucket: o.bucket.trim().to_string(),
        region: o.region.trim().to_string(),
        path_style: o.path_style,
        access_key_id: o.access_key_id.trim().to_string(),
        user: o.user.trim().to_string(),
        lib: o.lib.trim().to_string(),
        device: o.device.trim().to_string(),
        device_name: o.device_name.trim().to_string(),
    };
    // 公有云统一 virtual-hosted：OSS 开 path-style 必 403，AWS path-style 已列停用计划。
    // Region 参与 SigV4 签名 scope，默认 `us-east-1` 时按域名推导；显式 region 一律尊重。
    // 自建 MinIO / Ceph 不在归一范围内，仍可显式开 path-style。
    let host = cfg
        .endpoint
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split(['/', ':'])
        .next()
        .unwrap_or("")
        .to_lowercase();
    normalize_public_cloud_endpoint(&mut cfg, &host);
    if cfg.endpoint.is_empty() {
        return Err(format!("{ERR_CONFIG_INVALID}: endpoint 不能为空"));
    }
    if !(cfg.endpoint.starts_with("http://") || cfg.endpoint.starts_with("https://")) {
        return Err(format!(
            "{ERR_CONFIG_INVALID}: endpoint 必须含 http:// 或 https://"
        ));
    }
    if cfg.endpoint.starts_with("http://") {
        let host = cfg
            .endpoint
            .trim_start_matches("http://")
            .split(['/', ':'])
            .next()
            .unwrap_or("");
        if !config::is_local_or_private_host(host) {
            return Err(format!(
                "{ERR_CONFIG_INVALID}: 明文 HTTP 仅允许本机或内网私有 IP，公网地址必须 HTTPS（{host}）"
            ));
        }
    }
    if cfg.bucket.is_empty() {
        return Err(format!("{ERR_CONFIG_INVALID}: bucket 不能为空"));
    }
    // **定时同步周期**（`docs/云存储定时存储逻辑.md` §5.1）：0 = 关闭，或 60–86400 秒。
    // 手工改 settings.json 绕过 UI 时也在这里被拦住；手机端不写该字段（恒为默认 300）。
    let interval = s.obj.auto_sync_interval_secs;
    if interval != 0 && !(60..=86400).contains(&interval) {
        return Err(format!(
            "{ERR_CONFIG_INVALID}: auto_sync_interval_secs 取值 0（关闭）或 60–86400 秒（收到 {interval}）"
        ));
    }
    // H1 / uuid 形态校验（引擎内的 `validate` 再校一次 —— 纵深防御）
    cfg.validate()?;
    Ok(cfg)
}

/// **钥匙串条目名**（`endpoint|bucket|{user}/{lib}` 哈希前 16 位）。
///
/// 与旧引擎的 `credential_user(endpoint, bucket, prefix)` **同一函数**，
/// 只是 `prefix` 段换成新引擎的 `{user}/{lib}` ⇒ 两代引擎的凭据条目天然不撞。
pub fn obj_credential_user(cfg: &ObjConfig) -> String {
    crate::credential::credential_user(&cfg.endpoint, &cfg.bucket, &cfg.cfg_prefix())
}

impl ObjConfig {
    /// 新引擎的「相对前缀」= `{user}/{lib}`
    fn cfg_prefix(&self) -> String {
        format!("{}/{}", self.user, self.lib)
    }
}

/// **构造对象存储**（凭据由调用方从钥匙串读出后传入）
pub fn build_store(cfg: &ObjConfig, secret: &str) -> Result<S3Store, String> {
    let s3 = crate::objstore::engine::s3_config(cfg, secret);
    S3Store::new(&s3)
}

// ---------------------------------------------------------------- 本地状态

/// **本地同步状态文件路径**（`~/.zhiluo/objstate.json`）
pub fn obj_state_file(home: &Path) -> PathBuf {
    LocalState::path_in(home)
}

/// **读本地状态**（不存在 ⇒ `None`）
pub fn load_obj_state(home: &Path) -> Result<Option<LocalState>, String> {
    LocalState::load(home)
}

/// **写本地状态**（原子写）
pub fn save_obj_state(home: &Path, st: &LocalState) -> Result<(), String> {
    st.save(home)
}

/// **身份是否一致**（`{user}` / `{lib}` 相同）
pub fn same_identity(st: &LocalState, cfg: &ObjConfig) -> bool {
    st.user == cfg.user && st.lib == cfg.lib
}

/// **本地身份三态**（§5.5 J1）。
///
/// 为什么不能用布尔 `same_identity` 反推：那个函数在「没有状态文件」时返回 `true`
/// （它回答的是「是不是另一个库」），拿它当 `local` 用会把 `none` 判成 `same`
/// ⇒ 该上行的本地改动永远留在本机（D-4，另一个方向的错）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalIdentity {
    /// 没有状态文件（或从没配对过）
    None,
    /// 状态文件存在且 `(user, lib)` 与当前配置一致 —— **已配对设备**
    Same,
    /// 状态文件存在但指向另一个库（改配置指向了已有数据）
    Other,
}

impl LocalIdentity {
    pub fn as_str(self) -> &'static str {
        match self {
            LocalIdentity::None => "none",
            LocalIdentity::Same => "same",
            LocalIdentity::Other => "other",
        }
    }
}

/// **由已读出的状态派生身份三态**（纯函数，不碰磁盘）。
///
/// 调用方必须**先** `LocalState::load(home)?`（`Err` 原样上抛）再调它 ——
/// §5.5 J1 硬约束「读失败 ≠ 不存在」：把 `Err` 折成 `None` 会在 `cloud == ours`
/// 时派生出 `pair_first`，一次读盘错误就变成一次清库。
pub fn identify(st: Option<&LocalState>, cfg: &ObjConfig) -> LocalIdentity {
    match st {
        None => LocalIdentity::None,
        Some(st) if same_identity(st, cfg) => LocalIdentity::Same,
        Some(_) => LocalIdentity::Other,
    }
}

/// **取本机状态**（必要时按「改配置指向已有数据」清空重来）。
///
/// `reset` = 是否执行清空。调用方（UI）在**用户确认后**才传 `true` ———
/// 产品裁定要求弹「本地会清空，以云存储上内容为准」，**不提供保留本地直接配对**。
pub fn prepare_state(
    home: &Path,
    cfg: &ObjConfig,
    reset: bool,
) -> Result<LocalState, String> {
    let loaded = LocalState::load(home)?;
    let Some(mut st) = loaded else {
        return Ok(LocalState::new(&cfg.user, &cfg.lib, &cfg.device));
    };
    if same_identity(&st, cfg) {
        // `reset` 与「同一身份」相遇 = **只重置同步状态、不动本地笔记**（§5.5 J1 第 5 行，
        // 也是 §3.7 重建云端第 2 步的口径）。两个合法来源：
        // ① 云端被外部清空后重新发布（D-10：旧 base 指向已不存在的对象，不重置就撞第 6 行
        //    的 `HISTORY_REWIND`，把一次正常发布报成「历史被改写」）；
        // ② `rebuild_cloud` 的全量重传。
        // **绝不清笔记** —— 这是它与「改配置指向别的库」那条破坏性路径的本质区别。
        if reset {
            return Ok(LocalState::new(&cfg.user, &cfg.lib, &cfg.device));
        }
        // 设备 id 不一致（重装 / 换机）⇒ 换设备身份，**不复用**旧设备 id（§3.0）
        if st.device != cfg.device {
            st.device = cfg.device.clone();
        }
        return Ok(st);
    }
    if !reset {
        return Err(format!(
            "{ERR_CONFIG_INVALID}: 云配置已指向另一个库（本地 {} / {}，云端 {} / {}）——\
             本地会清空，以云存储上内容为准",
            st.user, st.lib, cfg.user, cfg.lib
        ));
    }
    // 清空重来：保留**设备身份**（设备不是库的一部分），清掉全部库侧记忆
    Ok(LocalState::new(&cfg.user, &cfg.lib, &cfg.device))
}

// ---------------------------------------------------------------- 探测（I6 前置检查）

/// **目标前缀探测结果**
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjProbe {
    /// **派生动作**（§5.5 J1 五态矩阵）—— **唯一权威字段，前端只 switch 它**：
    /// - `publish`      云端空 ⇒ 逐篇走第 4 行铸版（`state_stale` 时先重置同步状态）；
    /// - `pair_first`   云端有数据、本机无状态 ⇒ 首配对（本地有笔记仍须确认清空）；
    /// - `incremental`  **已配对设备的再次同步** ⇒ 跑判定表，零清空、零确认、零状态重置；
    /// - `pair_reset`   云端有数据、本机是别的库 ⇒ 确认清空后重来；
    /// - `reject`       I6：目标位置不是本设计的数据 ⇒ 拒绝，不写任何对象。
    pub action: String,
    /// 云端维度：`empty` / `ours` / `foreign`（`foreign` 是**桶级**判据，沿用 I6）
    pub cloud: String,
    /// 本地维度：`none` / `same` / `other`（判据 `(user, lib)`，设备 id 不参与）
    pub local: String,
    /// 兼容字段（= `action` 的一维投影）：`publish` / `pair` / `incremental` / `reject`。
    /// **新代码一律读 `action`**；保留它只为老 CLI / 老鸿蒙构建不至于解析失败。
    pub kind: String,
    /// 云端该前缀下的对象数
    pub cloud_objects: usize,
    /// 桶内对象总数（I6 判定用）
    pub bucket_objects: usize,
    /// 云端设备列表
    pub cloud_devices: Vec<String>,
    /// 云端是否已有快照
    pub has_snapshot: bool,
    /// 本地状态文件是否存在
    pub local_state_exists: bool,
    /// 本地状态与当前配置是否同一身份
    pub same_identity: bool,
    /// **改配置指向已有数据 ⇒ 需清本地冷启动**
    ///
    /// 只能是 `action == pair_reset` 的派生值 —— **不得**由「云端非空」单独推出
    /// （D-1 的成因：云端一非空就贴 `pair`，已配对设备每次同步都被清库）。
    pub need_reset_local: bool,
    /// 本地清单里的篇数（**只用于配对确认文案**：0 篇时不该吓唬用户「本地会清空」）。
    ///
    /// 由命令层（拿到 `library_dir` 的地方）填充；`probe_target` 本身没有库根，留 0。
    /// **不参与任何判定** —— 判定只看 `cloud × local`。
    pub local_notes: usize,
    /// **云端为空、但本机同步状态还记着内容** ⇒ 状态是陈旧的（D-10）。
    ///
    /// 典型场景：在控制台/另一台设备把云端删空，本机 `objstate.json` 仍指向
    /// 已不存在的对象。直接 `publish` 会按旧 `base_rev` 判成 `HISTORY_REWIND`；
    /// 正确做法是**先重置同步状态（笔记不动）再发布**。
    pub state_stale: bool,
    /// 人类可读结论
    pub message: String,
}

/// **键是否属于本设计的数据**（路径段里出现 `devices` 或 `snapshot`）。
///
/// I6 前置检查用：目标位置**不是**本设计的数据 ⇒ 拒绝配对（清本地的代价太大，
/// 必须在清之前挡住用户把 endpoint / bucket 指错）。
pub fn is_wizreader_key(key: &str) -> bool {
    key.split('/')
        .any(|seg| seg == "devices" || seg == "snapshot")
}

/// **探测云端目标前缀**（连同本地状态一起判断）—— **§5.5 J1 五态矩阵的唯一实现**。
///
/// 判据是**两个正交维度**，不是一个 `kind`：
/// - `cloud`：`empty` / `ours` / `foreign`（`foreign` 是**桶级**判据，沿用 I6 ——
///   只看目标前缀会把「指错到别人的桶」当成空桶）；
/// - `local`：`none` / `same` / `other`（判据 `(user, lib)`，**设备 id 不参与**：
///   重装 / 换机是新设备身份，但仍是同一个库）。
///
/// 派生 `action`（`publish / pair_first / incremental / pair_reset / reject`）。
/// **三端（GUI / CLI / 鸿蒙）都只 switch 它，不得各自重算** —— P1-3 的教训：
/// 判定写在 UI 里，CLI 绕过去就把笔记写进了别人的桶。
///
/// 关键一条（D-1）：`ours × same` = **已配对设备的再次同步**，走 `incremental`，
/// 与「配对」无关 —— 云端非空**不是**清本地的理由。
pub async fn probe_target(
    store: &dyn ObjectStore,
    prefix: &CloudPrefix,
    home: &Path,
    cfg: &ObjConfig,
) -> Result<ObjProbe, String> {
    let keys = store.list_keys(&prefix.root()).await?;
    // I6：**桶级**探测（只看目标前缀会把「指错到别人的桶」当成空桶 ⇒ 误判成发布）
    let bucket_keys = store.list_keys("").await.unwrap_or_default();
    let bucket_empty = bucket_keys.is_empty();
    let is_wiz_location = bucket_keys.iter().any(|k| is_wizreader_key(k));

    let cloud_devices: Vec<String> = {
        let mut v: Vec<String> = Vec::new();
        let pfx = prefix.devices_prefix();
        for k in &keys {
            if let Some(rest) = k.strip_prefix(&pfx) {
                let d = rest.split('/').next().unwrap_or_default();
                if !d.is_empty() && !v.iter().any(|x| x == d) {
                    v.push(d.to_string());
                }
            }
        }
        v.sort();
        v
    };
    let has_snapshot = keys.iter().any(|k| k.starts_with(&prefix.snapshot_prefix()));

    // ★ **只读一次**：`Err`（文件在但解析失败 / 版本不符）必须原样上抛，
    // 不得 `.ok().flatten()` —— 那会把「读不出来」当成「没配对过」⇒ 清库。
    let loaded = LocalState::load(home)?;
    let identity = identify(loaded.as_ref(), cfg);
    let local_state_exists = identity != LocalIdentity::None;
    // 布尔字段保留给老调用方，但**只作为 action 的投影**消费（见下方 need_reset_local）
    let same_identity = identity == LocalIdentity::Same;

    // ---------------------------------------------------------------- 二维判据
    // `foreign` 是**桶级**判据（I6）：桶里有别的内容、却没有任何 devices/ 或 snapshot/
    // ⇒ 指错了地方，清本地就无处可取。
    let cloud = if !bucket_empty && !is_wiz_location {
        "foreign"
    } else if keys.is_empty() {
        "empty"
    } else {
        "ours"
    };
    let local = identity.as_str();

    // **五态矩阵（定稿 §5.5 J1）**：动作由后端派生，GUI / CLI / 移动端一律不得自行重算。
    let action = match (cloud, local) {
        ("foreign", _) => "reject",
        ("empty", _) => "publish",
        // ★ 已配对设备不属于配对流程：云端非空也走增量，**绝不**清本地
        ("ours", "same") => "incremental",
        ("ours", "none") => "pair_first",
        ("ours", "other") => "pair_reset",
        _ => "reject",
    };
    let kind = match action {
        "pair_first" | "pair_reset" => "pair",
        other => other,
    };
    // 注意：这里是唯一的来源，**不要**在别处再由「云端非空」推 need_reset_local
    let need_reset_local = action == "pair_reset";

    // 云端空、但本机还记着内容 ⇒ 同步状态是陈旧的（D-10）
    let state_stale = action == "publish"
        && identity == LocalIdentity::Same
        && loaded
            .as_ref()
            .map(|st| !st.base_notes.is_empty() || !st.notes.is_empty())
            .unwrap_or(false);

    let message = match action {
        "reject" => "目标位置不是 WizReader 的数据（桶里有别的内容，但没有任何 devices/ 或 snapshot/）——\
             已拒绝配对，以免清空本地后无处可取"
            .to_string(),
        "publish" if state_stale => "云端该库为空，但本机同步状态还记着内容（疑似云端被清空）——\
             本机将作为种子重新上行，同步状态会被重置（本地笔记不动）"
            .to_string(),
        "publish" => "云端该库为空（首次接入，将按发布流程逐篇上行）".to_string(),
        "incremental" => format!(
            "已配对设备：按增量同步（不清空本地）·云端 {} 个对象、{} 台设备",
            keys.len(),
            cloud_devices.len()
        ),
        "pair_first" => format!(
            "云端已有 {} 个对象、{} 台设备；本机还没有同步状态（首次配对）",
            keys.len(),
            cloud_devices.len()
        ),
        _ => "本地会清空，以云存储上内容为准".to_string(),
    };

    Ok(ObjProbe {
        action: action.to_string(),
        cloud: cloud.to_string(),
        local: local.to_string(),
        kind: kind.to_string(),
        cloud_objects: keys.len(),
        bucket_objects: bucket_keys.len(),
        cloud_devices,
        has_snapshot,
        local_state_exists,
        same_identity,
        need_reset_local,
        local_notes: 0,
        state_stale,
        message,
    })
}

/// **本地清单篇数**（读不到按 0）。仅用于配对确认文案；**不参与任何判定**。
pub fn local_note_count(library_dir: &Path) -> usize {
    crate::manifest::open_readonly(library_dir)
        .and_then(|c| crate::manifest::load_notes(&c))
        .map(|m| m.len())
        .unwrap_or(0)
}

// ---------------------------------------------------------------- 运行

/// **构造运行上下文**（读凭据 → 建 store → 定库根）
pub fn build_context(s: &Settings, secret: &str) -> Result<ObjContext, String> {
    let cfg = obj_config(s)?;
    if secret.is_empty() {
        return Err(format!("{ERR_NO_CREDENTIAL}: 未提供 secret key"));
    }
    let store = build_store(&cfg, secret)?;
    let Some(lib) = s.library_dir.as_deref().filter(|d| !d.trim().is_empty()) else {
        return Err(format!("{ERR_NO_LIBRARY}: 请先设置笔记库根（对象存储同步的对象是库里的笔记）"));
    };
    let library_dir = PathBuf::from(lib);
    let index_db = config::index_file_for_library(&library_dir);
    Ok(ObjContext {
        cfg,
        store: Arc::new(store),
        library_dir,
        index_db,
        home: config::wiz_home(),
    })
}

/// **跑一次同步**（相位 A → B → C，顺序不可反）。
///
/// `reset` = 是否按「改配置指向已有数据」清空本地重来。
pub async fn run_sync(ctx: &ObjContext, reset: bool) -> Result<ObjSyncReport, String> {
    // **P1-3：首次接触云端必须过桶级检查（`probe_target` 的 I6 前置）。**
    //
    // 判定表里 `kind=reject` 的唯一后果是「拒绝配对」，而这条守卫原本只写在 GUI
    // （`SettingsView.vue` 的 `objParseAndSync`）—— `wiz-cli obj-sync` 绕过 UI 直接同步，
    // 于是会**把笔记写进一个「不是 WizReader 数据」的桶**（2026-11-18 实测：探测给
    // reject，CLI 仍提交 1 篇）。
    //
    // 只在「本地还没有状态文件」时探测：那正是唯一可能把数据写进别人桶的时机；
    // 已有 `objstate.json` 说明早就配对成功过，再探一次纯属白花 2 个请求
    // （§4.5 稳态预算就是 2 请求/次，加了直接翻倍）。
    // `reset` 也要探：它的语义已收窄成「丢弃本地同步状态、不动笔记」（见
    // `prepare_state`），同样属于「可能把数据写进别人桶」的时机，不能绕过 I6。
    if reset || !obj_state_file(&ctx.home).exists() {
        let prefix = ctx.prefix()?;
        let p = probe_target(ctx.store.as_ref(), &prefix, &ctx.home, &ctx.cfg).await?;
        if p.action == "reject" {
            return Err(format!("OBJ_TARGET_REJECTED: {}", p.message));
        }
    }
    let state = prepare_state(&ctx.home, &ctx.cfg, reset)?;
    ensure_library_manifest(&ctx.library_dir)?;
    let lib = FsLibrary::new(&ctx.library_dir, &ctx.index_db);
    let mut engine = ObjSyncEngine::new(
        ctx.store.as_ref(),
        ctx.cfg.clone(),
        state,
        &lib,
        Some(ctx.home.clone()),
    )?;
    let report = engine.sync().await?;
    // 状态落盘在**云端提交之后**（phase C 已把 state.json 写完）
    save_obj_state(&ctx.home, &engine.state)?;
    // 相位 B 只写清单与笔记目录、**不刷派生索引**（`local.rs:227`）。配对清空本地后
    // 的冷启动若不再重建，UI 读 `index.db` ⇒ 目录树有、笔记列表全空，用户会以为
    // 笔记丢了（2026-11-29 桌面端实测：必须手点「重建索引」5 篇才出现）。
    // 只在本轮真有篇目落盘时重建，稳态同步（0 篇）零开销。
    if report.phase_b.notes > 0 && crate::manifest::manifest_path(&ctx.library_dir).is_file() {
        let resolver = Arc::new(crate::library::LibraryResolver::new(ctx.library_dir.clone())?);
        crate::indexer::build_library_index(&ctx.library_dir, resolver, &ctx.index_db, &|_, _| {})?;
    }
    Ok(report)
}

/// **配对执行报告**（`pair_first` / `pair_reset`）
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairReport {
    /// 本次执行的配对动作（`pair_first` / `pair_reset`）
    pub action: String,
    /// 清掉的本地篇数（进回收站，可人工捞回）
    pub cleared: usize,
    /// 是否清掉了本地同步状态（`objstate.json`）
    pub state_reset: bool,
    /// 冷启动同步结果
    pub sync: ObjSyncReport,
}

/// **配对 = 一个后端原子动作**（§5.5 J1 第 4/5 行）：校验现场 → 清笔记 → 清**全部**
/// 本地同步状态 → 冷启动 → 同步。
///
/// 为什么不让前端拼「清空 + 同步」两步（D-2 / D-3）：
/// 1. 两步之间失败会留下「一半清空 + state 完好」的中间态，再点一次从头重来；
///    本函数每次重跑都从探测开始，天然可重入；
/// 2. 只清笔记、保留 `base_rev` ⇒ 首配对会拿旧 base 去比新前缀，命中判定表第 6 行
///    被判成 `HISTORY_REWIND`（定稿变异用例 28 的红线）；
/// 3. 破坏性动作不该只靠 UI 自觉（任何前端都能直接 `invoke`）。
///
/// `expect` = 前端拿到的 `action`，必须与现场复核结果一致，否则拒绝执行
/// （防止「探测后用户改了配置」导致清错库）。
pub async fn pair_and_sync(ctx: &ObjContext, expect: &str) -> Result<PairReport, String> {
    if expect != "pair_first" && expect != "pair_reset" {
        return Err(format!(
            "OBJ_PAIR_BAD_ACTION: 配对只接受 pair_first / pair_reset，收到 {expect}"
        ));
    }
    let prefix = ctx.prefix()?;
    let p = probe_target(ctx.store.as_ref(), &prefix, &ctx.home, &ctx.cfg).await?;
    if p.action != expect {
        return Err(format!(
            "OBJ_PAIR_STALE_PROBE: 现场已变化（当前 {}，你确认的是 {}）——\
             请重新探测后再操作",
            p.action, expect
        ));
    }

    // ① 清本地笔记（进 `_trash/`，并从索引删除；同时抹墓碑 —— 否则相位 C 会把
    //    「本地删除」当成用户意图上行，反而删掉云端）
    ensure_library_manifest(&ctx.library_dir)?;
    let cleared = clear_local_notes(&ctx.library_dir, &ctx.index_db)?;

    // ② 清**全部**本地同步状态：直接删文件 ⇒ 下一次同步走 §4.3 冷启动，
    //    base / 水位 / 镜像 / 指纹一并重建。只清笔记不清它 = D-2。
    let state_path = obj_state_file(&ctx.home);
    let state_reset = if state_path.exists() {
        std::fs::remove_file(&state_path).map_err(|e| {
            format!(
                "OBJ_LOCAL_STATE_IO: 清除 {} 失败: {e}",
                state_path.display()
            )
        })?;
        true
    } else {
        false
    };

    // ③ 冷启动 + 同步（状态已在 ② 清掉 ⇒ prepare_state 给全新状态）
    let sync = run_sync(ctx, false).await?;
    Ok(PairReport {
        action: expect.to_string(),
        cleared,
        state_reset,
        sync,
    })
}

/// **只读端同步**（相位 A → fold → B；**跳过**崩溃恢复与相位 C）。
///
/// 鸿蒙 reader 端专用：只读云、写本地，绝不往云端 PUT/DELETE。
/// - 不跑 `recover_frozen`：它会重放冻结段并写 `state.json`（`engine.rs:494,505`）；
/// - 不跑 `phase_c`：本地脏篇 / 墓碑一律不铸版上行。
///
/// 相位 B 落盘只写 `export.db` 与笔记目录，**不刷派生索引**（`local.rs:227`）；
/// 手机的目录树 / 列表 / 搜索读 `index.db`，所以同步完必须整库重建索引。
pub async fn run_sync_down_only(ctx: &ObjContext, reset: bool) -> Result<ObjSyncReport, String> {
    run_sync_down_impl(ctx, reset, false).await
}

/// **只读端的「先清单后内容」同步**：相位 A → fold → B，但相位 B 不取 blob，
/// 只把每篇的清单行/元数据落下来。正文由 `run_fetch_down` 按需补齐。
///
/// 手机的「按需下载」默认走这里：大笔记不再拖慢首屏，书架/搜索照样可用。
pub async fn run_sync_meta_down_only(ctx: &ObjContext, reset: bool) -> Result<ObjSyncReport, String> {
    run_sync_down_impl(ctx, reset, true).await
}

/// **空设备首同步**：本地库还没有清单时先建一份空清单。
///
/// 相位 B 一开始就要 `list_notes()` 建「本地有哪些篇」的映射，而它走
/// `manifest::open_readonly`（读路径只读、不建库、不迁移）⇒ 从未初始化过的库
/// 直接 `MANIFEST_MISSING`，一篇都落不下来（2026-11-29 华为真机首次下行实测：
/// 探测/连接都成功，`obj_sync_down` 报 `MANIFEST_MISSING: …/wizlib/export.db`）。
///
/// 桌面端一直没暴露这个缺陷，因为它本机库早就由 `build-md-library` 建好清单了。
fn ensure_library_manifest(library_dir: &Path) -> Result<(), String> {
    if crate::manifest::manifest_path(library_dir).is_file() {
        return Ok(());
    }
    std::fs::create_dir_all(library_dir).map_err(|e| format!("LIB_DIR_MISSING: {e}"))?;
    crate::manifest::open_and_migrate(library_dir).map(|_| ())
}

async fn run_sync_down_impl(ctx: &ObjContext, reset: bool, skip_content: bool) -> Result<ObjSyncReport, String> {
    // I6 守卫与可写端同口径：首次接触云端必须过桶级检查
    // `reset` 也要探：它的语义已收窄成「丢弃本地同步状态、不动笔记」（见
    // `prepare_state`），同样属于「可能把数据写进别人桶」的时机，不能绕过 I6。
    if reset || !obj_state_file(&ctx.home).exists() {
        let prefix = ctx.prefix()?;
        let p = probe_target(ctx.store.as_ref(), &prefix, &ctx.home, &ctx.cfg).await?;
        if p.action == "reject" {
            return Err(format!("OBJ_TARGET_REJECTED: {}", p.message));
        }
    }
    let state = prepare_state(&ctx.home, &ctx.cfg, reset)?;
    ensure_library_manifest(&ctx.library_dir)?;
    let lib = FsLibrary::new(&ctx.library_dir, &ctx.index_db);
    let mut engine = ObjSyncEngine::new(
        ctx.store.as_ref(),
        ctx.cfg.clone(),
        state,
        &lib,
        Some(ctx.home.clone()),
    )?;
    engine.set_skip_content(skip_content);

    let mut report = ObjSyncReport::default();
    report.phase_a = engine.phase_a().await?;
    engine.fold_consumed().await?;
    report.phase_b = engine.phase_b().await?;
    report.alarms = engine.take_alarms();
    report.outcome = if report.phase_a.requests <= 2 && report.phase_b.notes == 0 {
        SyncOutcome::NoChange
    } else {
        SyncOutcome::MetadataOnly
    };
    save_obj_state(&ctx.home, &engine.state)?;

    // 派生索引补齐：只读端的阅读树依赖 index.db，新落盘篇目不刷就「有正文但看不见」。
    // 空库（还没有 export.db）无需索引，跳过即可。
    if crate::manifest::manifest_path(&ctx.library_dir).exists() {
        let resolver = Arc::new(crate::library::LibraryResolver::new(ctx.library_dir.clone())?);
        crate::indexer::build_library_index(&ctx.library_dir, resolver, &ctx.index_db, &|_, _| {})?;
    }
    Ok(report)
}

// ---------------------------------------------------------------- 按需补齐（只读端）

/// 待补齐清单的一项。`size` 直接取云端规范记录的字节总量（定稿 §229：
/// 移动端不下载内容也能显示大小），**不是**本地 `export.db.exported_size`
/// （未下载篇那是 0，拿它排序没有意义）。
#[derive(Debug, Clone, Serialize)]
pub struct ObjFetchItem {
    pub guid: String,
    pub title: String,
    /// 云端内容字节数；没有记录时为 0
    pub size: u64,
    /// 规范树的全部文件都已在本地落地
    pub downloaded: bool,
}

/// **离线列出全部云端篇目，按 size 降序**（大笔记优先）。
/// 完全不联网、不写盘；`state.json` 里的 `base_notes` 已含规范树与 size。
pub fn obj_fetch_list(ctx: &ObjContext) -> Result<Vec<ObjFetchItem>, String> {
    let state = prepare_state(&ctx.home, &ctx.cfg, false)?;
    let lib = FsLibrary::new(&ctx.library_dir, &ctx.index_db);
    let locals = lib.list_notes()?;
    let mut out = Vec::new();
    for (guid, sn) in &state.base_notes {
        if sn.deleted {
            continue;
        }
        let size = sn.size.unwrap_or_else(|| {
            sn.tree
                .as_ref()
                .map(|t| t.files.iter().map(|f| f.s).sum())
                .unwrap_or(0)
        });
        let local = locals.iter().find(|n| n.guid == *guid);
        // 「已下载」= 本机有可离线阅读的完整内容。旧口径只认「本地树 == 云端规范树」，
        // 把**本机刚保存、还没上行**的篇（本地树领先云端树）误标成「未下载」
        // （手机书架实测 2026-12-25：保存返回后篇上出现未下载徽标，点开正文却正常）。
        // 本地树与云端不同时再分两种：本地有未上行改动（本地树 != 同步基线）⇒ 本机
        // 包完整可读，算已下载；本地仍是旧基线（云端有新版未拉）⇒ 才算未下载。
        let downloaded = match (sn.tree.as_ref(), local) {
            (Some(cloud), Some(l)) if !l.deleted => match l.tree.as_ref() {
                Some(t) if t.hash() == cloud.hash() => true,
                Some(_) => crate::objstore::engine::note_is_dirty(l, &state.note_base(guid)),
                None => false,
            },
            _ => false,
        };
        out.push(ObjFetchItem {
            guid: guid.clone(),
            title: sn.title.clone().unwrap_or_default(),
            size,
            downloaded,
        });
    }
    // 大笔记优先；同大小按 guid 稳定排序，避免轮询时顺序抖动
    out.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.guid.cmp(&b.guid)));
    Ok(out)
}

/// 一次补齐的汇总（给 UI 显示「已补 X 篇 / Y 字节」）。
#[derive(Debug, Clone, Default, Serialize)]
pub struct ObjFetchReport {
    pub total: usize,
    pub fetched: usize,
    pub requests: usize,
    pub bytes: u64,
    /// 补齐失败的篇目（guid + 原因）；单篇失败不影响其余篇
    pub failed: Vec<(String, String)>,
}

/// **按给定顺序补齐正文（只读、绝不写云）**。
///
/// 调用方传入的 `guids` 顺序即补齐顺序（UI 从 `obj_fetch_list` 取，天然大笔记在前）。
/// 先跑一次相位 A + fold 让规范树最新，然后逐篇 `fetch_one`；单篇失败记入
/// `failed` 继续下一篇，最后统一落 state 并逐篇刷派生索引。
pub async fn run_fetch_down<F>(
    ctx: &ObjContext,
    guids: &[String],
    mut progress: F,
) -> Result<ObjFetchReport, String>
where
    F: FnMut(usize, &str),
{
    if guids.is_empty() {
        return Ok(ObjFetchReport::default());
    }
    let state = prepare_state(&ctx.home, &ctx.cfg, false)?;
    let lib = FsLibrary::new(&ctx.library_dir, &ctx.index_db);
    let mut engine = ObjSyncEngine::new(
        ctx.store.as_ref(),
        ctx.cfg.clone(),
        state,
        &lib,
        Some(ctx.home.clone()),
    )?;
    // 与只读同步一致：元数据要新，但**不跑** recover_frozen / phase_c。
    engine.phase_a().await?;
    engine.fold_consumed().await?;

    let mut report = ObjFetchReport {
        total: guids.len(),
        ..Default::default()
    };
    let resolver = if crate::manifest::manifest_path(&ctx.library_dir).exists() {
        Some(Arc::new(crate::library::LibraryResolver::new(
            ctx.library_dir.clone(),
        )?))
    } else {
        None
    };
    for (i, g) in guids.iter().enumerate() {
        progress(i, g);
        match engine.fetch_one(g).await {
            Ok(st) => {
                report.requests += st.requests;
                report.bytes += st.bytes;
                if st.notes > 0 {
                    report.fetched += 1;
                    // 单篇增量刷索引；索引不存在时降级（不影响正文落地）
                    if let Some(r) = &resolver {
                        let _ = crate::indexer::update_library_note_index(
                            &ctx.library_dir,
                            r.clone(),
                            &ctx.index_db,
                            g,
                        );
                    }
                }
            }
            Err(e) => report.failed.push((g.clone(), e)),
        }
    }
    // 不额外发一次「完成」回调：调用方在返回后自行把 done 置为 total。
    save_obj_state(&ctx.home, &engine.state)?;
    Ok(report)
}

/// **桌面端按需下载单篇**（`note_fetch` 的对象存储实现，修偏差 F5）。
///
/// 语义与老引擎 `sync::fetch_note` 对齐（前端只认这四条）：
/// - **包已在本机 ⇒ 零请求**（`fetched=false`，断网也成立）；
/// - **本机有未上行的改动 ⇒ 绝不覆盖**，`fetched=false` + `warnings`；
/// - 补齐缺的 blob 并刷派生索引；**不写云、不铸版、不动 `base_rev`**（`adopt_base` 只把
///   内容基线对齐到刚落地的这一版，与相位 B 下行同口径）；
/// - 云端墓碑 ⇒ 什么都不做，只给一条 warning（冷启动只增不删）。
pub async fn fetch_note(
    ctx: &ObjContext,
    guid: &str,
) -> Result<crate::sync::FetchReport, String> {
    // **零网络快路径**：包已经在本机 ⇒ 直接成功。
    //
    // `note_fetch` 的语义是「确保这一篇的包在本地」（写操作前也会调它），包在就没必要联网：
    // 否则每次编辑都要多打一次相位 A，**断网时还会把本地编辑整个挡死**（老引擎的
    // 「体积+MD5 与清单相符 ⇒ 零网络」就是干这个的）。内容是否最新由同步负责，不归它管。
    if let Some(rep) = local_package_report(ctx, guid)? {
        return Ok(rep);
    }
    let state = prepare_state(&ctx.home, &ctx.cfg, false)?;
    let lib = FsLibrary::new(&ctx.library_dir, &ctx.index_db);
    let mut engine = ObjSyncEngine::new(
        ctx.store.as_ref(),
        ctx.cfg.clone(),
        state,
        &lib,
        Some(ctx.home.clone()),
    )?;
    // 与 `run_fetch_down` 同口径：元数据要新，但**不跑** recover_frozen / phase_c。
    engine.phase_a().await?;
    engine.fold_consumed().await?;
    let out = engine.fetch_one_guarded(guid).await?;
    save_obj_state(&ctx.home, &engine.state)?;

    let fetched = out.stats.notes > 0;
    let mut index_updated = false;
    if fetched && crate::manifest::manifest_path(&ctx.library_dir).is_file() {
        if let Ok(resolver) = crate::library::LibraryResolver::new(ctx.library_dir.clone()) {
            index_updated = crate::indexer::update_library_note_index(
                &ctx.library_dir,
                std::sync::Arc::new(resolver),
                &ctx.index_db,
                guid,
            )
            .is_ok();
        }
    }
    Ok(crate::sync::FetchReport {
        guid: guid.to_string(),
        fetched,
        bytes: out.stats.bytes,
        attachments: out.attachments,
        index_updated,
        warnings: out.warnings,
    })
}

/// 包已在本机 ⇒ 返回一个「无需拉取」的报告；否则 `None`（要走网络分支）。
///
/// 判据只看清单行 + `note.md` 是否在：与 `NoteItem::downloaded` 同口径。**不解析内容、
/// 不读云端**，所以断网也成立。
fn local_package_report(
    ctx: &ObjContext,
    guid: &str,
) -> Result<Option<crate::sync::FetchReport>, String> {
    if !crate::manifest::manifest_path(&ctx.library_dir).is_file() {
        return Ok(None);
    }
    let conn = crate::manifest::open_readonly(&ctx.library_dir)?;
    let Some(row) = crate::manifest::load_one_note(&conn, guid)? else {
        return Ok(None);
    };
    let body = ctx
        .library_dir
        .join(&row.exported_path)
        .join(crate::manifest::NOTE_BODY);
    if !body.is_file() {
        return Ok(None);
    }
    Ok(Some(crate::sync::FetchReport {
        guid: guid.to_string(),
        fetched: false,
        bytes: 0,
        attachments: 0,
        index_updated: false,
        warnings: Vec::new(),
    }))
}

/// **压缩**（M7：折叠老段 → 写快照）
pub async fn run_compact(ctx: &ObjContext) -> Result<CompactReport, String> {
    let prefix = ctx.prefix()?;
    let mut state = prepare_state(&ctx.home, &ctx.cfg, false)?;
    let rep = maintain::compact(ctx.store.as_ref(), &prefix, &mut state).await?;
    save_obj_state(&ctx.home, &state)?;
    // 压缩真的动了（写快照 / 删旧段 / 剪快照）⇒ 排上自动续扫的 GC 轮次：
    // 否则手动压缩后，自动维护因「可折叠 tail 未达阈值」不再压缩 ⇒ GC 永远不会被触发，
    // 被折叠掉的旧 tree/blob 变成孤儿永久留桶里。
    if rep.snapshot_hash.is_some() || rep.deleted_segments > 0 || !rep.pruned.is_empty() {
        let identity = format!("{}/{}", ctx.cfg.user, ctx.cfg.lib);
        schedule_auto_gc_rounds(&ctx.home, &identity, AUTO_MAINT_GC_SWEEP_ROUNDS)?;
    }
    Ok(rep)
}

/// 把「待自动扫的 GC 分片轮次」抬到至少 `rounds`（只增不减；不碰节拍时间）。
fn schedule_auto_gc_rounds(home: &Path, identity: &str, rounds: u32) -> Result<(), String> {
    let path = obj_maint_file(home);
    let mut sch = load_maint_schedule(&path, identity);
    sch.identity = identity.to_string();
    sch.gc_rounds_left = sch.gc_rounds_left.max(rounds);
    save_maint_schedule(&path, &sch)
}

/// **云端 GC**（M7：三前置 + 可达集物化）
pub async fn run_gc(ctx: &ObjContext, cursor: &mut GcCursor) -> Result<GcReport, String> {
    let prefix = ctx.prefix()?;
    // **P1-4：分片游标必须跨轮续跑。**
    //
    // blob 按 hash 首字节分 256 片、每轮只扫 4 片（限流用）。游标不落盘的话每轮都从
    // `00` 起 ⇒ 只覆盖 `00–03`（1.6%），其余 252 片的孤儿 blob **这辈子都回收不掉**
    // （2026-11-18 实测：4 个 blob 里只有 `02/…` 落在这 4 片内，连跑 3 次「扫描 1 个」）。
    // 落盘位置与其它引擎状态同目录（`~/.zhiluo`），换库/换前缀不影响——
    // 游标只是「扫到哪了」，扫错片最多多绕一圈，不会误删（可达集是每轮重算的）。
    let path = gc_cursor_file(&ctx.home);
    let identity = format!("{}/{}", ctx.cfg.user, ctx.cfg.lib);
    if cursor.prefix.is_empty() {
        if let Some(saved) = load_gc_cursor(&path, &identity) {
            *cursor = saved;
        }
    }
    let rep = maintain::gc(ctx.store.as_ref(), &prefix, cursor).await?;
    // 跳过（前置不满足）时游标没前进，写回同一值，幂等
    save_gc_cursor(&path, &identity, cursor)?;
    Ok(rep)
}

/// GC 游标文件（`~/.zhiluo/gc_cursor.json`）
pub fn gc_cursor_file(home: &Path) -> PathBuf {
    home.join("gc_cursor.json")
}

/// 落盘的游标（**带身份**：换库/换前缀后旧游标不得沿用，否则新库要先白扫 64 轮才回到 00）
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct GcCursorFile {
    #[serde(default)]
    identity: String,
    #[serde(default)]
    prefix: String,
}

fn load_gc_cursor(path: &Path, identity: &str) -> Option<GcCursor> {
    let bytes = std::fs::read(path).ok()?;
    let f: GcCursorFile = serde_json::from_slice(&bytes).ok()?;
    if f.identity != identity {
        return None; // 身份变了 ⇒ 从头扫
    }
    Some(GcCursor { prefix: f.prefix })
}

fn save_gc_cursor(path: &Path, identity: &str, cursor: &GcCursor) -> Result<(), String> {
    let f = GcCursorFile {
        identity: identity.to_string(),
        prefix: cursor.prefix.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&f).map_err(|e| e.to_string())?;
    crate::manifest::write_file_atomic(path, &bytes).map(|_| ())
}

// ---------------------------------------------------------------- 自动维护（桌面后台）

/// 自动维护检查间隔（秒）：**本地调度节拍**，不参与任何 age 判据（INV24）
const AUTO_MAINT_INTERVAL_SECS: i64 = 1800;
/// 自动维护每轮 GC 扫描分片数（256 片 ÷ 16 = 16 轮扫完全桶）
const AUTO_MAINT_GC_SHARDS: usize = 16;
/// 压缩产生垃圾后需要续扫 GC 的轮数（上面 16 片 × 16 轮 = 全桶一次）
const AUTO_MAINT_GC_SWEEP_ROUNDS: u32 = 16;

/// **自动维护报告**（桌面后台同步之后机会性执行；失败只记日志，不影响同步 INV6）
#[derive(Debug, Clone, Default, Serialize)]
pub struct AutoMaintReport {
    /// 本轮真的写了快照 / 删了旧段（跳过与无变化不返回）
    pub compact: Option<CompactReport>,
    /// 本轮 GC 结果（仅在有待扫轮次时）
    pub gc: Option<GcReport>,
}

impl AutoMaintReport {
    /// 有实际动作时返回一行可写进 `sync.log` 的摘要；什么都没做返回 `None`
    pub fn summary_line(&self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if let Some(c) = &self.compact {
            let mut s = format!(
                "压缩：折叠 {} 段 / {} 条，删本机旧段 {} 个（log_floor={}）",
                c.segments, c.records, c.deleted_segments, c.log_floor
            );
            if !c.pruned.is_empty() {
                s.push_str(&format!("，剪旧快照 {} 个", c.pruned.len()));
            }
            parts.push(s);
        }
        if let Some(g) = &self.gc {
            if !g.skipped && !g.deleted.is_empty() {
                parts.push(format!(
                    "GC：扫描 {} 个对象，回收 {} 个",
                    g.scanned,
                    g.deleted.len()
                ));
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(format!("自动维护：{}", parts.join("；")))
        }
    }
}

/// 自动维护调度文件（`~/.zhiluo/obj_maint.json`）
pub fn obj_maint_file(home: &Path) -> PathBuf {
    home.join("obj_maint.json")
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct MaintSchedule {
    #[serde(default)]
    identity: String,
    #[serde(default)]
    last_check_at: i64,
    #[serde(default)]
    gc_rounds_left: u32,
}

fn load_maint_schedule(path: &Path, identity: &str) -> MaintSchedule {
    let Some(bytes) = std::fs::read(path).ok() else {
        return MaintSchedule::default();
    };
    let f: MaintSchedule = serde_json::from_slice(&bytes).unwrap_or_default();
    if f.identity != identity {
        return MaintSchedule::default(); // 换库/换前缀 ⇒ 不沿用旧节拍与待扫轮次
    }
    f
}

fn save_maint_schedule(path: &Path, sch: &MaintSchedule) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(sch).map_err(|e| e.to_string())?;
    crate::manifest::write_file_atomic(path, &bytes).map(|_| ())
}

fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// **自动维护**（桌面后台同步成功之后调用；机会性、可重复、可无限延后）：
///
/// 1. 每 [`AUTO_MAINT_INTERVAL_SECS`] 才真正检查一次（节拍落盘，重启不丢）；
/// 2. 压缩：按可折叠 tail 的字节量估计触发（`COMPACT_TAIL_BYTES_EST`），
///    写快照 + 抬高自己的 `log_floor` + 删自己的旧段（`maintain::compact_ex`）；
/// 3. GC：**只有压缩真的产生垃圾后**才排 16 轮分片续扫（每轮 16 片），
///    扫完即停 —— 避免每 5 分钟同步都做一次可达集物化。
pub async fn run_auto_maintenance(ctx: &ObjContext) -> Result<AutoMaintReport, String> {
    let prefix = ctx.prefix()?;
    let identity = format!("{}/{}", ctx.cfg.user, ctx.cfg.lib);
    let sched_path = obj_maint_file(&ctx.home);
    let mut sch = load_maint_schedule(&sched_path, &identity);
    let now = now_unix_secs();
    if now - sch.last_check_at < AUTO_MAINT_INTERVAL_SECS {
        return Ok(AutoMaintReport::default());
    }
    // 本机状态若属于**别的库**（云配置刚改、还没走配对确认）：同步本身都不会跑，
    // 维护也绝不碰（不写节拍、不动状态），等配对完成后再开始。
    let Ok(mut state) = prepare_state(&ctx.home, &ctx.cfg, false) else {
        return Ok(AutoMaintReport::default());
    };

    sch.identity = identity.clone();
    sch.last_check_at = now;
    // 先落盘节拍：压缩/GC 失败也不会每轮重试刷请求
    save_maint_schedule(&sched_path, &sch)?;

    let mut out = AutoMaintReport::default();
    let crep = maintain::compact_ex(
        ctx.store.as_ref(),
        &prefix,
        &mut state,
        crate::objstore::params::COMPACT_TAIL_BYTES_EST,
    )
    .await?;
    let compact_changed =
        crep.snapshot_hash.is_some() || crep.deleted_segments > 0 || !crep.pruned.is_empty();
    save_obj_state(&ctx.home, &state)?;
    if compact_changed {
        sch.gc_rounds_left = AUTO_MAINT_GC_SWEEP_ROUNDS;
        out.compact = Some(crep);
    }

    if sch.gc_rounds_left > 0 {
        let cursor_path = gc_cursor_file(&ctx.home);
        let mut cursor = GcCursor::default();
        if let Some(saved) = load_gc_cursor(&cursor_path, &identity) {
            cursor = saved;
        }
        let grep = maintain::gc_with_shards(
            ctx.store.as_ref(),
            &prefix,
            &mut cursor,
            AUTO_MAINT_GC_SHARDS,
        )
        .await?;
        save_gc_cursor(&cursor_path, &identity, &cursor)?;
        sch.gc_rounds_left = sch.gc_rounds_left.saturating_sub(1);
        out.gc = Some(grep);
    }
    save_maint_schedule(&sched_path, &sch)?;
    Ok(out)
}

/// **删除云端该库的全部对象**（重建用；定稿「重建 = 清 `{user}/{lib}/`」）。
///
/// ⚠️ 这是**破坏性**操作：只删 `{user}/{lib}/` 前缀下的键，**不碰**同一 bucket 里
/// 其它用户/其它库的对象。返回删掉的键数。
pub async fn purge_cloud(store: &dyn ObjectStore, prefix: &CloudPrefix) -> Result<usize, String> {
    let keys = store.list_keys(&prefix.root()).await?;
    let mut n = 0usize;
    for k in &keys {
        store.delete(k).await?;
        n += 1;
    }
    Ok(n)
}

/// **读本机 secret**（钥匙串）。
///
/// **测试/CI 逃生通道**：`ZHILUO_SYNC_SECRET` 优先于钥匙串 —— 仅存在于进程环境
/// （不落盘），正式使用仍走钥匙串。旧名 `WIZREADER_SYNC_SECRET` 仅作过渡期回退。
/// 与旧引擎 CLI 的同名通道口径一致。
pub fn secret_for(cfg: &ObjConfig) -> Result<String, String> {
    if let Some(s) = crate::config::pick_env(
        std::env::var("ZHILUO_SYNC_SECRET").ok().as_deref(),
        std::env::var("WIZREADER_SYNC_SECRET").ok().as_deref(),
    ) {
        return Ok(s);
    }
    let cu = obj_credential_user(cfg);
    crate::credential::read_secret(&cu)
}

/// **由设置直接构造上下文**（secret 从钥匙串读）
pub fn build_context_from_settings(s: &Settings) -> Result<ObjContext, String> {
    let cfg = obj_config(s)?;
    let secret = secret_for(&cfg)?;
    build_context(s, &secret)
}

/// **清空本地笔记**（首配对确认后执行；§5.5 开头「清本地笔记」）。
///
/// 走库自己的删除路径（清单 + 回收站 + 索引三处一致）⇒ **不进物理删除**，
/// 用户仍可从回收站捞回。返回清掉的篇数。
pub fn clear_local_notes(library_dir: &Path, index_db: &Path) -> Result<usize, String> {
    let conn = crate::manifest::open_readonly(library_dir)?;
    let notes = crate::manifest::load_notes(&conn)?;
    drop(conn);
    let guids: Vec<String> = notes.keys().cloned().collect();
    let mut n = 0usize;
    for g in guids {
        crate::library::delete_note(library_dir, index_db, &g)?;
        // ★ **必须同时抹掉墓碑行**：清空后的本地要是「真正的空库」。
        //
        // 只 `delete_note`（进回收站 + 写墓碑）的话，相位 C 会把这 N 篇当成
        // 用户删除意图，铸 `op:del` **上行**——本来是「以云存储内容为准」往下拉，
        // 结果把云端的笔记删掉了（2026-11-19 真机实测：配对确认后云端 3 篇全被
        // 墓碑化，本地 0 篇落盘）。抹掉墓碑行后引擎只看到「云端有、本地没有」⇒
        // 正常冷启动物化。文件仍留在 `_trash/` 作人工兜底。
        crate::library::forget_tombstone(library_dir, &g)?;
        n += 1;
    }
    Ok(n)
}

/// **重建云端**（§3.7，H2 定案）的报告
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebuildReport {
    /// 删掉的云端对象数
    pub deleted: usize,
    /// 重置后的本地状态（已清 base / 水位 / 镜像 / 指纹）
    pub state_reset: bool,
    /// 全量发布提交的篇数
    pub published: usize,
    /// 说明
    pub message: String,
}

/// **重建云端**（§3.7）：清 `{user}/{lib}/` 全部内容 + 本机全量重上行。
///
/// 步骤（与定稿逐条对应）：
/// 1. **幂等循环**：删除 `{user}/{lib}/` 下全部对象，**直到 List 返回空**才继续
///    （「删不到的不存在」天然幂等；删到一半断网可随时重试）；
/// 2. **本机状态重置**：水位 / 基点 / 镜像 / 指纹全清，**本地笔记内容不动**
///    （本地是种子，不是被重建对象）；
/// 3. **全量发布**：跑一次同步 —— 因为所有篇的 base 都空了 ⇒ 逐篇走第 4 行铸版。
pub async fn rebuild_cloud(ctx: &ObjContext) -> Result<RebuildReport, String> {
    let prefix = ctx.prefix()?;
    let mut rep = RebuildReport::default();

    // ① 幂等清空循环
    let mut deleted = 0usize;
    loop {
        let keys = store_keys(ctx.store.as_ref(), &prefix.root()).await?;
        if keys.is_empty() {
            break;
        }
        for k in &keys {
            ctx.store.delete(k).await?;
            deleted += 1;
        }
        // 防「删了又冒出来」的无限循环：单轮最多 100 轮
        if deleted > 200_000 {
            return Err("OBJ_REBUILD: 删除轮次异常，疑似云端持续写入，已中止".into());
        }
    }
    rep.deleted = deleted;

    // ② 本机状态重置（本地笔记不动）
    let fresh = LocalState::new(&ctx.cfg.user, &ctx.cfg.lib, &ctx.cfg.device);
    save_obj_state(&ctx.home, &fresh)?;
    rep.state_reset = true;

    // ③ 全量发布
    let report = run_sync(ctx, false).await?;
    rep.published = report.committed.len();
    rep.message = format!(
        "已清空云端 {} 个对象，本机全量重传 {} 篇",
        rep.deleted, rep.published
    );
    Ok(rep)
}

/// **List 某个前缀下的键**（小工具，避免直接依赖 `ObjectStore` 的方法名）
async fn store_keys(store: &dyn ObjectStore, prefix: &str) -> Result<Vec<String>, String> {
    store.list_keys(prefix).await
}

// ---------------------------------------------------------------- 历史版本（§5.8 K1）

/// **列出某篇的历史版本**（对象存储引擎；`rev` 倒序）。
///
/// 历史来自**日志里的 rev 组**（V3 没有 `versions/` 对象）。`is_current` 用本地基线
/// `base_rev` 判定 —— 恢复出来的旧内容 rev 仍是旧的，所以它**不是**「当前版本」，
/// 用户可以再次点恢复（真恢复时按内容比对 ⇒ `already_current`）。
pub async fn list_history(
    ctx: &ObjContext,
    guid: &str,
    limit: Option<usize>,
) -> Result<Vec<crate::sync::HistoryEntry>, String> {
    let prefix = ctx.prefix()?;
    let state = load_obj_state(&ctx.home)?;
    // 状态文件属于**另一个库/账号**时不得拿来标「当前版本」（改了配置还没重配对的那段窗口）
    let base_rev = state
        .as_ref()
        .filter(|s| same_identity(s, &ctx.cfg))
        .map(|s| s.note_base(guid).base_rev)
        .unwrap_or(0);
    crate::objstore::history::list_history(
        ctx.store.as_ref(),
        &prefix,
        base_rev,
        guid,
        limit,
    )
    .await
}

/// **读一版的文件表**（不写盘；预览用）
pub async fn read_history(
    ctx: &ObjContext,
    guid: &str,
    revision: u64,
) -> Result<crate::history::VersionRecord, String> {
    let prefix = ctx.prefix()?;
    let mut rec =
        crate::objstore::history::read_version(ctx.store.as_ref(), &prefix, guid, revision).await?;
    // 落点只用于展示，且 V3 的落点恒为**当前**路径（不还原位置，§5.8）
    if let Ok(conn) = crate::manifest::open_readonly(&ctx.library_dir) {
        if let Ok(Some(n)) = crate::manifest::load_one_note(&conn, guid) {
            rec.exported_path = n.exported_path;
        }
    }
    Ok(rec)
}

/// **恢复到某个内容版本**（K1：本地写 + 下轮上行；不回退 base、不主动同步）。
///
/// 两步不可合并：
/// 1. **先对齐**（相位 A → fold → 相位 B）：前置②要求「已与云端对齐」。本地干净但
///    落后于云端时，相位 B 会先快进到最新，之后恢复才产生「本地树 ≠ base_tree」这个
///    正确的脏（若跳过对齐，恢复会以旧 base 触发第 5 行 rebase，语义完全不同）；
/// 2. **再换内容**：`history::restore_version`。
pub async fn restore_version(
    ctx: &ObjContext,
    guid: &str,
    revision: u64,
    dry_run: bool,
) -> Result<crate::sync::RestoreReport, String> {
    // 未配对 ⇒ 没有基线 ⇒ 无从判脏，也谈不上「恢复历史」（明确拒绝，别让它落到 sync 段）
    if !obj_state_file(&ctx.home).exists() {
        return Err(
            "OBJ_NOT_PAIRED: 本机还没和对象存储建立同步基线 —— 先在设置里「探测并同步」一次，\
             再来恢复历史版本"
                .into(),
        );
    }
    let state = align_for_history(ctx).await?;
    let prefix = ctx.prefix()?;
    crate::objstore::history::restore_version(
        ctx.store.as_ref(),
        &prefix,
        &ctx.library_dir,
        &ctx.index_db,
        &state,
        guid,
        revision,
        dry_run,
    )
    .await
}

/// **历史/恢复前的对齐下行**（相位 A → fold → 相位 B），返回对齐后的本地状态。
///
/// 与 [`run_sync_down_only`] 的区别：**不跑相位 C**（历史操作绝不写云），并且只在
/// 真有篇目落盘时才重建整库索引 —— 恢复是交互操作，每个点击都整库重建索引太贵。
async fn align_for_history(ctx: &ObjContext) -> Result<LocalState, String> {
    let state = prepare_state(&ctx.home, &ctx.cfg, false)?;
    ensure_library_manifest(&ctx.library_dir)?;
    let lib = FsLibrary::new(&ctx.library_dir, &ctx.index_db);
    let mut engine = ObjSyncEngine::new(
        ctx.store.as_ref(),
        ctx.cfg.clone(),
        state,
        &lib,
        Some(ctx.home.clone()),
    )?;
    engine.phase_a().await?;
    engine.fold_consumed().await?;
    let b = engine.phase_b().await?;
    save_obj_state(&ctx.home, &engine.state)?;
    if b.notes > 0 && crate::manifest::manifest_path(&ctx.library_dir).is_file() {
        let resolver = Arc::new(crate::library::LibraryResolver::new(ctx.library_dir.clone())?);
        crate::indexer::build_library_index(&ctx.library_dir, resolver, &ctx.index_db, &|_, _| {})?;
    }
    Ok(engine.state)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> ObjConfig {
        ObjConfig {
            endpoint: "https://oss-cn-hangzhou.aliyuncs.com".into(),
            bucket: "test-bucket".into(),
            region: "oss-cn-hangzhou".into(),
            path_style: false,
            access_key_id: "ak".into(),
            user: "acme".into(),
            lib: "9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a204".into(),
            device: "11111111-2222-4333-8444-555555555555".into(),
            device_name: "测试机".into(),
        }
    }

    /// 定时同步周期校验（裁定①）：0（关闭）或 60–86400 合法，其余拒绝。
    /// 手工改 settings.json 也要被拦（纵深防御，不依赖 UI 校验）。
    #[test]
    fn test_obj_config_validates_sync_interval() {
        let mut s = Settings::default();
        s.obj.endpoint = "https://oss-cn-hangzhou.aliyuncs.com".into();
        s.obj.bucket = "test-bucket".into();
        s.obj.user = "acme".into();
        s.obj.lib = "9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a204".into();
        s.obj.device = "11111111-2222-4333-8444-555555555555".into();

        for ok in [0u64, 60, 300, 86400] {
            s.obj.auto_sync_interval_secs = ok;
            assert!(obj_config(&s).is_ok(), "{ok} 秒应合法");
        }
        for bad in [1u64, 59, 86401] {
            s.obj.auto_sync_interval_secs = bad;
            let e = obj_config(&s).unwrap_err();
            assert!(e.starts_with("OBJ_CONFIG_INVALID"), "{bad} 秒应拒绝：{e}");
            assert!(e.contains("auto_sync_interval_secs"), "{e}");
        }
        assert_eq!(Settings::default().obj.auto_sync_interval_secs, 60);
    }

    #[test]
    fn test_obj_config_rejects_illegal_user() {
        let mut s = Settings::default();
        s.obj.endpoint = "https://oss-cn-hangzhou.aliyuncs.com".into();
        s.obj.bucket = "test-bucket".into();
        s.obj.user = "中文账号".into();
        s.obj.lib = "9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a204".into();
        s.obj.device = "11111111-2222-4333-8444-555555555555".into();
        let e = obj_config(&s).unwrap_err();
        assert!(e.starts_with("OBJ_PREFIX_INVALID"), "{e}");
    }

    #[test]
    fn test_obj_config_rejects_plaintext_public_http() {
        let mut s = Settings::default();
        s.obj.endpoint = "http://8.8.8.8:9000".into();
        s.obj.bucket = "test-bucket".into();
        s.obj.user = "acme".into();
        s.obj.lib = "9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a204".into();
        s.obj.device = "11111111-2222-4333-8444-555555555555".into();
        let e = obj_config(&s).unwrap_err();
        assert!(e.contains("明文 HTTP"), "{e}");
    }

    /// 阿里云 OSS 必须关 path-style、Region 按域名推导；否则签名 403 被 XML 错误吃掉。
    #[test]
    fn test_obj_config_aliyun_endpoint_forces_virtual_host_and_region() {
        let mut s = Settings::default();
        s.obj.endpoint = "oss-cn-beijing.aliyuncs.com".into(); // 故意不写 scheme
        s.obj.bucket = "zhiluo".into();
        s.obj.path_style = true; // 老配置里默认勾着
        s.obj.region = "us-east-1".into();
        s.obj.user = "acme".into();
        s.obj.lib = "9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a204".into();
        s.obj.device = "11111111-2222-4333-8444-555555555555".into();
        let c = obj_config(&s).unwrap();
        assert!(!c.path_style, "阿里云 OSS 开 path-style 必 403");
        assert_eq!(c.region, "oss-cn-beijing");
        assert!(c.endpoint.starts_with("https://"), "{}", c.endpoint);

        // 显式 region 不能被覆盖
        s.obj.region = "oss-cn-shanghai".into();
        assert_eq!(obj_config(&s).unwrap().region, "oss-cn-shanghai");
    }

    /// AWS S3 也走 virtual-hosted；Region 从 endpoint 推导，显式值不覆盖。
    #[test]
    fn test_obj_config_aws_endpoint_forces_virtual_host_and_region() {
        let mut s = Settings::default();
        s.obj.endpoint = "https://bucket.s3.us-west-2.amazonaws.com".into();
        s.obj.bucket = "bucket".into();
        s.obj.path_style = true;
        s.obj.region = "us-east-1".into();
        s.obj.user = "acme".into();
        s.obj.lib = "9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a204".into();
        s.obj.device = "11111111-2222-4333-8444-555555555555".into();
        let c = obj_config(&s).unwrap();
        assert!(!c.path_style, "AWS path-style 已列停用计划");
        assert_eq!(c.region, "us-west-2");
        s.obj.region = "eu-central-1".into();
        assert_eq!(obj_config(&s).unwrap().region, "eu-central-1");
    }

    /// 公有云域名清单边界：自建域名不能被误判成「只支持 virtual-hosted」。
    #[test]
    fn test_virtual_host_only_endpoint_domain_boundary() {
        for h in [
            "oss-cn-beijing.aliyuncs.com",
            "s3.us-east-1.amazonaws.com",
            "s3.cn-north-1.amazonaws.com.cn",
            "bucket.cos.ap-guangzhou.myqcloud.com",
            "storage.googleapis.com",
        ] {
            assert!(is_virtual_host_only_endpoint(h), "{h}");
        }
        for h in ["127.0.0.1:9000", "minio.example.net", "localhost", "ceph.internal"] {
            assert!(!is_virtual_host_only_endpoint(h), "{h}");
        }
    }

    #[test]
    fn test_obj_config_keeps_path_style_for_minio() {
        let mut s = Settings::default();
        s.obj.endpoint = "http://127.0.0.1:9000".into();
        s.obj.bucket = "zhiluo".into();
        s.obj.path_style = true;
        s.obj.region = "us-east-1".into();
        s.obj.user = "acme".into();
        s.obj.lib = "9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a204".into();
        s.obj.device = "11111111-2222-4333-8444-555555555555".into();
        let c = obj_config(&s).unwrap();
        assert!(c.path_style, "MinIO / Ceph RGW 仍允许 path-style");
        assert_eq!(c.region, "us-east-1");
    }

    /// **凭据条目名与旧引擎不撞**：两代引擎的「prefix 段」不同 ⇒ 哈希不同。
    #[test]
    fn test_credential_user_is_distinct_from_old_engine() {
        let c = cfg();
        let new = obj_credential_user(&c);
        let old = crate::credential::credential_user(&c.endpoint, &c.bucket, "wiznotes");
        assert_ne!(new, old, "两代引擎不得共用同一条钥匙串条目");
        assert_eq!(new.len(), 16);
    }

    /// 只读端硬约束：`run_sync_down_only` 只下行，云端对象集合不得有任何变化。
    #[tokio::test]
    async fn test_run_sync_down_only_never_writes_cloud() {
        let _serial = crate::library::test_write_lock();
        let dir = std::env::temp_dir().join(format!("wiz-obj-downonly-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib_dir = dir.join("lib");
        let index_db = dir.join("index.db");
        std::fs::create_dir_all(&lib_dir).unwrap();
        crate::library::init_empty_library_manifest(&lib_dir, &index_db).unwrap();

        // 预置一条**库层墓碑**（phase_c 会铸 op:del 上行）：只读端必须原样不动
        let g = crate::library::create_note(&lib_dir, &index_db, "墓碑", "/", "正文").unwrap();
        crate::library::delete_note(&lib_dir, &index_db, &g.guid).unwrap();
        // 让引擎相信云端见过这篇（否则 plan_tombstone_commit 判「无处可删」直接跳过）
        let mut st = prepare_state(&dir, &cfg(), true).unwrap();
        st.notes.insert(
            g.guid.clone(),
            crate::objstore::state::NoteBase {
                base_rev: 1,
                known_max_rev: 1,
                ..Default::default()
            },
        );
        save_obj_state(&dir, &st).unwrap();

        let mem = Arc::new(crate::store::MemStore::new());
        let before = mem.list_keys("").await.unwrap();
        let store: Arc<dyn crate::store::ObjectStore> = mem.clone();
        let ctx = ObjContext {
            cfg: cfg(),
            store,
            library_dir: lib_dir,
            index_db,
            home: dir,
        };
        let rep = run_sync_down_only(&ctx, false).await.unwrap();
        assert!(rep.phase_a.requests > 0, "相位 A 必须真的访问云端");
        assert_eq!(mem.list_keys("").await.unwrap(), before, "reader 端绝不写云");
    }

    /// **P1-3 回归：首次接触云端时 `kind=reject` 必须中止同步，绝不往别人的桶里写。**
    ///
    /// 修复前这条守卫只写在 GUI（`SettingsView.vue` 的 `objParseAndSync`）——
    /// `wiz-cli obj-sync` 绕过 UI 直接同步，会**把笔记写进一个「不是 WizReader 数据」的桶**
    /// （2026-11-18 实测：探测给 reject，CLI 仍提交 1 篇）。
    #[tokio::test]
    async fn test_run_sync_aborts_on_reject_bucket() {
        let dir = std::env::temp_dir().join(format!("wiz-obj-reject-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("lib")).unwrap();

        let store = Arc::new(crate::store::MemStore::new());
        // 桶里有别的内容，且没有任何 `devices/` / `snapshot/` 段 ⇒ I6 的 reject 条件
        store.put_bytes("other/data.bin", b"x", &[]).await.unwrap();

        let ctx = ObjContext {
            cfg: cfg(),
            store,
            library_dir: dir.join("lib"),
            index_db: dir.join("index.db"),
            home: dir.clone(),
        };
        let err = run_sync(&ctx, false).await.unwrap_err();
        assert!(
            err.starts_with("OBJ_TARGET_REJECTED"),
            "必须拒绝而不是照写: {err}"
        );
        assert!(
            !obj_state_file(&dir).exists(),
            "被拒绝时不得留下本地状态文件（否则下一轮就跳过这层守卫了）"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **P1-4：GC 分片游标必须跨轮续跑；换库/换前缀后必须从头扫。**
    ///
    /// blob 按首字节分 256 片、每轮只扫 4 片。游标不落盘 ⇒ 永远只覆盖 `00–03`
    /// （1.6%），其余 252 片的孤儿 blob 回收不掉。
    #[test]
    fn test_gc_cursor_persists_and_resets_on_identity_change() {
        let dir = std::env::temp_dir().join(format!("wiz-gc-cursor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = gc_cursor_file(&dir);
        assert!(
            load_gc_cursor(&path, "acme/lib1").is_none(),
            "没落盘时读不到"
        );

        save_gc_cursor(
            &path,
            "acme/lib1",
            &GcCursor {
                prefix: "04/".into(),
            },
        )
        .unwrap();
        assert_eq!(
            load_gc_cursor(&path, "acme/lib1").expect("必须能续跑").prefix,
            "04/",
            "下一轮必须从 04 片起（否则永远只扫 00–03）"
        );
        assert!(
            load_gc_cursor(&path, "acme/lib2").is_none(),
            "身份（user/lib）变了 ⇒ 旧游标作废，从头扫"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 自动维护：节拍落盘（重启不丢）、未到节拍不消耗任何工作、换库后旧节拍与待扫轮次作废。
    #[tokio::test]
    async fn test_auto_maintenance_schedule_throttle_and_reset() {
        let _serial = crate::library::test_write_lock();
        let dir = std::env::temp_dir().join(format!("wiz-auto-maint-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(crate::store::MemStore::new());
        let ctx = ObjContext {
            cfg: cfg(),
            store,
            library_dir: dir.join("lib"),
            index_db: dir.join("index.db"),
            home: dir.clone(),
        };
        let path = obj_maint_file(&dir);
        let identity = format!("{}/{}", ctx.cfg.user, ctx.cfg.lib);

        // ① 节拍未到：直接返回空报告，连待扫 GC 轮次都不动（也不碰云端）
        save_maint_schedule(
            &path,
            &MaintSchedule {
                identity: identity.clone(),
                last_check_at: now_unix_secs(),
                gc_rounds_left: 2,
            },
        )
        .unwrap();
        let r = run_auto_maintenance(&ctx).await.unwrap();
        assert!(r.compact.is_none() && r.gc.is_none());
        assert!(r.summary_line().is_none());
        assert_eq!(
            load_maint_schedule(&path, &identity).gc_rounds_left,
            2,
            "节拍未到不得消耗待扫轮次"
        );

        // ② 节拍已到：压缩（空桶跳过）+ 跑一轮分片 GC 并递减轮次；新节拍时间落盘
        save_maint_schedule(
            &path,
            &MaintSchedule {
                identity: identity.clone(),
                last_check_at: 0,
                gc_rounds_left: 2,
            },
        )
        .unwrap();
        let r = run_auto_maintenance(&ctx).await.unwrap();
        assert!(r.gc.is_some(), "有待扫轮次时必须真的跑一轮分片 GC");
        let sch = load_maint_schedule(&path, &identity);
        assert_eq!(sch.gc_rounds_left, 1, "每轮只消耗 1 次待扫轮次");
        assert!(
            (now_unix_secs() - sch.last_check_at).abs() < 60,
            "节拍时间必须落盘（重启不丢）"
        );

        // ③ 换库（身份变了）：旧节拍与待扫轮次作废，不拿旧库的轮次去扫新库
        let mut other = ctx.clone();
        other.cfg.lib = "0a1b2c3d-4e5f-4678-9abc-def012345678".into();
        let r = run_auto_maintenance(&other).await.unwrap();
        assert!(r.gc.is_none(), "换库后不得沿用旧库的待扫轮次");
        let sch2 = load_maint_schedule(&path, &format!("{}/{}", other.cfg.user, other.cfg.lib));
        assert_eq!(sch2.gc_rounds_left, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **P0-2 回归：首配对「清空本地 → 冷启动」必须把云端内容拉下来，绝不反过来删云端。**
    ///
    /// 复刻 2026-11-19 真机现场：库里有 3 篇 → 云端已发布 → 用户确认「本地会清空」→
    /// 清本地 → 同步。修复前 `clear_local_notes` 只把笔记挪进回收站 + 写墓碑，
    /// 引擎把它们当成「本地删除意图」铸 `op:del` 上行 ⇒ **云端 3 篇全被删掉、
    /// 本地 0 篇落盘**（用户点了「以云存储上内容为准」，实际却是「以本地清空为准」）。
    ///
    /// 修复后：清空时抹掉墓碑行 ⇒ 本地是真空库 ⇒ 相位 B 物化、相位 C 零提交。
    #[tokio::test]
    async fn test_clear_local_then_sync_materializes_instead_of_deleting_cloud() {
        let _serial = crate::library::test_write_lock();
        let dir = std::env::temp_dir().join(format!("wiz-obj-clear-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        // 派生索引按库路径算（与真实运行同口径：库根之外）
        let index_db = crate::config::index_file_for_library(&lib);
        let _ = std::fs::remove_file(&index_db);
        crate::library::init_empty_library_manifest(&lib, &index_db).unwrap();
        crate::library::create_note(&lib, &index_db, "配对验证", "/验收/", "# 配对验证\n\n正文。\n")
            .unwrap();

        let ctx = ObjContext {
            cfg: cfg(),
            store: Arc::new(crate::store::MemStore::new()),
            library_dir: lib.clone(),
            index_db: index_db.clone(),
            home: dir.clone(),
        };

        // ① 首次发布
        let r1 = run_sync(&ctx, false).await.unwrap();
        assert_eq!(r1.phase_c.notes, 1, "首次发布应提交 1 篇");
        assert_eq!(count_bodies(&lib), 1);

        // ② 首配对清空本地
        let n = clear_local_notes(&lib, &index_db).unwrap();
        assert_eq!(n, 1, "应清掉 1 篇");
        assert_eq!(count_bodies(&lib), 0, "清空后活库应为空");
        assert_eq!(
            count_tombstones(&lib),
            0,
            "清空必须**不留下**墓碑行（否则相位 C 会铸 op:del 删云端）"
        );

        // ③ 冷启动同步：必须物化回来，且零提交
        let r2 = run_sync(&ctx, false).await.unwrap();
        assert_eq!(
            r2.phase_c.notes, 0,
            "冷启动绝不能铸 op:del（那会把云端笔记删掉）"
        );
        assert_eq!(r2.phase_b.notes, 1, "必须从云端物化 1 篇");
        assert_eq!(count_bodies(&lib), 1, "库里必须重新出现这篇");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 读库里第一篇 `note.md`（测试用；与 `FsLibrary` 的库布局同口径）
    fn read_first_note_md(lib: &Path) -> String {
        fn walk(dir: &Path, out: &mut Option<PathBuf>) {
            let Ok(rd) = std::fs::read_dir(dir) else { return };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if out.is_none()
                    && p.file_name().and_then(|n| n.to_str()) == Some("note.md")
                {
                    *out = Some(p);
                }
            }
        }
        let mut found = None;
        walk(lib, &mut found);
        std::fs::read_to_string(found.expect("库里必须有一篇 note.md")).unwrap()
    }

    /// **P0 回归（2026-11-22 多客户端实测）：跟随者必须「快进下载」，不得把旧正文重铸上行。**
    ///
    /// 现场：A 改一篇并同步（rev=2），B **全程未编辑**。修复前 `fold_consumed()` 在
    /// 相位 B 之前就把 `notes.base_*` 推到 rev=2，相位 B 的 `is_dirty()` 拿「本地旧树」
    /// 比「远端新树」⇒ 误判为脏 ⇒ 跳过下载；相位 C 再把旧正文铸成 rev=3 ⇒ **A 的修改
    /// 被回滚**；A 再同步又铸 rev=4，多端 rev 无限乒乓（谁同步谁回滚别人）。
    ///
    /// 修复后：折叠只推进重算基点（`base_notes`），判定基线由相位 B 在「内容已落地」后
    /// 推进（`adopt_base`）⇒ B 下载 1 篇、0 提交，双方收敛。
    #[tokio::test]
    async fn test_follower_fast_forward_downloads_instead_of_recommitting_stale_body() {
        let _serial = crate::library::test_write_lock();
        let root = std::env::temp_dir().join(format!("wiz-obj-fastfwd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        let store: Arc<dyn ObjectStore> = Arc::new(crate::store::MemStore::new());
        let cfg_b = ObjConfig {
            device: "22222222-3333-4444-8555-666666666666".into(),
            device_name: "B 机".into(),
            ..cfg()
        };

        // 两套**互相独立**的本地环境（库 + 索引 + home），共享同一个云端前缀
        let mut ctxs: Vec<ObjContext> = Vec::new();
        for (name, c) in [("a", cfg()), ("b", cfg_b)] {
            let base = root.join(name);
            let lib = base.join("lib");
            std::fs::create_dir_all(&lib).unwrap();
            let index_db = crate::config::index_file_for_library(&lib);
            let _ = std::fs::remove_file(&index_db);
            crate::library::init_empty_library_manifest(&lib, &index_db).unwrap();
            ctxs.push(ObjContext {
                cfg: c,
                store: store.clone(),
                library_dir: lib,
                index_db,
                home: base,
            });
        }

        // ① A 建一篇并发布（rev=1）
        let guid = crate::library::create_note(
            &ctxs[0].library_dir,
            &ctxs[0].index_db,
            "快进验证",
            "/验收/",
            "# 快进验证\n\nORIGINAL\n",
        )
        .unwrap()
        .guid;
        let r1 = run_sync(&ctxs[0], false).await.unwrap();
        assert_eq!(r1.phase_c.notes, 1, "首次发布应提交 1 篇");

        // ② B 首配对物化到 rev=1
        let r2 = run_sync(&ctxs[1], false).await.unwrap();
        assert_eq!(r2.phase_b.notes, 1, "B 应先物化到 rev=1");
        assert_eq!(r2.phase_c.notes, 0, "物化不得回写云端");
        assert!(read_first_note_md(&ctxs[1].library_dir).contains("ORIGINAL"));

        // ③ A 改正文并同步（rev=2）
        crate::library::save_note_md(
            &ctxs[0].library_dir,
            &ctxs[0].index_db,
            &guid,
            "# 快进验证\n\nAEDIT\n",
        )
        .unwrap();
        let r3 = run_sync(&ctxs[0], false).await.unwrap();
        assert_eq!(r3.committed.len(), 1);
        assert_eq!(r3.committed[0].1, 2, "A 的编辑应为 rev=2");

        // ④ **B 零编辑同步**：必须快进下载，绝不能重铸
        let r4 = run_sync(&ctxs[1], false).await.unwrap();
        assert_eq!(
            r4.phase_b.notes, 1,
            "快进必须真的下载正文（修复前恒为 0：把「落后」判成「脏」）"
        );
        assert_eq!(
            r4.phase_c.notes, 0,
            "B 未编辑 ⇒ 必须 0 提交（修复前铸 rev=3 把 A 的修改回滚）"
        );
        let body = read_first_note_md(&ctxs[1].library_dir);
        assert!(body.contains("AEDIT"), "B 的正文必须更新为 A 的版本: {body}");
        assert!(!body.contains("ORIGINAL"), "旧正文不得留在库里: {body}");
        let st_b = load_obj_state(&ctxs[1].home).unwrap().unwrap();
        assert_eq!(
            st_b.notes[&guid].base_rev, 2,
            "B 的判定基线必须推进到 rev=2（内容已落地）"
        );

        // ⑤ 收敛：A 再同步必须 0 提交（修复前会铸 rev=4，反复乒乓）
        let r5 = run_sync(&ctxs[0], false).await.unwrap();
        assert_eq!(r5.phase_c.notes, 0, "A 已是最新 ⇒ 不得再重铸");
        let body_a = read_first_note_md(&ctxs[0].library_dir);
        assert!(
            body_a.contains("AEDIT"),
            "A 的正文不得被 B 的旧版覆盖: {body_a}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 建两台**真实库**设备（A 桌面 / B 手机），共用同一个 `MemStore`。
    /// 返回 `(MemStore 句柄, 临时根目录, [A, B] 上下文)`。
    fn two_device_ctxs(tag: &str) -> (Arc<crate::store::MemStore>, std::path::PathBuf, Vec<ObjContext>) {
        let root = std::env::temp_dir().join(format!("wiz-obj-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mem = Arc::new(crate::store::MemStore::new());
        let store: Arc<dyn ObjectStore> = mem.clone();
        let cfg_b = ObjConfig {
            device: "22222222-3333-4444-8555-666666666666".into(),
            device_name: "B 机".into(),
            ..cfg()
        };
        let mut ctxs: Vec<ObjContext> = Vec::new();
        for (name, c) in [("a", cfg()), ("b", cfg_b)] {
            let base = root.join(name);
            let lib = base.join("lib");
            std::fs::create_dir_all(&lib).unwrap();
            let index_db = crate::config::index_file_for_library(&lib);
            let _ = std::fs::remove_file(&index_db);
            crate::library::init_empty_library_manifest(&lib, &index_db).unwrap();
            ctxs.push(ObjContext {
                cfg: c,
                store: store.clone(),
                library_dir: lib,
                index_db,
                home: base,
            });
        }
        (mem, root, ctxs)
    }

    /// 把 `ctx` 设备已写出的日志段服务端时间调旧 8 天 ⇒ 绕过 §8.2 的 7 天折叠宽限期
    /// ⇒ 紧接着的 `run_compact` 等价于「强制压缩」（宽限期内的段也立刻可折）。
    fn make_segments_force_foldable(mem: &crate::store::MemStore, ctx: &ObjContext) {
        let pre = ctx.cfg.prefix().unwrap();
        // 每个测试里 A 只同步两次（建篇 + 改一次）⇒ 最多 2 段；多扫几个不存在的 key 是 no-op，
        // 但**每个 key 只调一次**（backdate 是累减）。
        for seq in 1..=8u64 {
            mem.backdate(&pre.device_log(&ctx.cfg.device, seq), 8);
        }
    }

    /// **回归（2026-12-27 实测）**：强制压缩后，「过期但本地干净」的过期设备走冷启动
    /// **不得**把远端改动冲掉。
    ///
    /// 修复前：`cold_start → apply_snapshot` 把 `notes.base_rev/base_tree` 直接抬到快照值
    /// ⇒ 相位 B 把「只是落后」误判成「本地脏」拒绝下行 ⇒ 相位 C 却以远端树为 base
    /// 走 rebase，把本地旧正文铸成 rev+1 上行覆盖桌面编辑（实测桌面 `AEDIT` 被回退成
    /// `ORIGINAL`）。修复后冷启动保留旧判定基线，相位 B 正常下行、0 提交。
    #[tokio::test]
    async fn test_forced_compact_stale_clean_device_keeps_remote_edit() {
        let _serial = crate::library::test_write_lock();
        let (mem, root, ctxs) = two_device_ctxs("force-clean");
        let guid = crate::library::create_note(
            &ctxs[0].library_dir,
            &ctxs[0].index_db,
            "强制压缩干净",
            "/",
            "# 强制压缩干净\n\nORIGINAL\n",
        )
        .unwrap()
        .guid;
        run_sync(&ctxs[0], false).await.unwrap();
        run_sync(&ctxs[1], false).await.unwrap(); // 手机同步（此后手机过期，本地干净）

        // 桌面改正文并上行 rev=2
        crate::library::save_note_md(
            &ctxs[0].library_dir,
            &ctxs[0].index_db,
            &guid,
            "# 强制压缩干净\n\nAEDIT\n",
        )
        .unwrap();
        let ra = run_sync(&ctxs[0], false).await.unwrap();
        assert_eq!(ra.committed.last().map(|c| c.1), Some(2));

        // 强制压缩：绕过 7 天宽限期折叠桌面段并删段（log_floor=2）
        make_segments_force_foldable(&mem, &ctxs[0]);
        let rep = run_compact(&ctxs[0]).await.unwrap();
        assert!(!rep.skipped, "强制压缩应实际折叠: {rep:?}");
        assert_eq!(rep.log_floor, 2);

        // 手机同步：水位 1 < floor 2 ⇒ 冷启动；本地干净 ⇒ 必须下行新正文、0 提交
        let rb = run_sync(&ctxs[1], false).await.unwrap();
        assert!(
            rb.committed.is_empty(),
            "手机本地干净，不得铸任何版本: {:?}",
            rb.committed
        );
        let text_b = read_all_text(&ctxs[1].library_dir);
        assert!(text_b.contains("AEDIT"), "手机必须拿到桌面新正文: {text_b}");
        assert!(!text_b.contains("ORIGINAL"), "旧正文不得留在手机库内: {text_b}");

        // 桌面再同步仍是 AEDIT，不被回退
        run_sync(&ctxs[0], false).await.unwrap();
        let text_a = read_all_text(&ctxs[0].library_dir);
        assert!(
            text_a.contains("AEDIT") && !text_a.contains("ORIGINAL"),
            "桌面正文不得被回退: {text_a}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// **回归（2026-12-27 实测）**：强制压缩后，「过期且本地有未同步改动」的设备走
    /// 冷启动时，`rebase` 的共同祖先必须是**冷启动前的旧基点树**，双方内容都要保住。
    ///
    /// 修复前：`apply_snapshot` 先把 `base_notes` 改成快照树，`pre_fold_base_trees`
    /// 只能取到新的（= `theirs`）⇒ 远端改动被当「base 本来如此」静默吸收，手机版本直接
    /// 覆盖桌面改动且不留冲突副本（2026-11-22 那类丢失的冷启动版）。
    #[tokio::test]
    async fn test_forced_compact_stale_dirty_device_keeps_both_sides() {
        let _serial = crate::library::test_write_lock();
        let (mem, root, ctxs) = two_device_ctxs("force-dirty");
        let guid = crate::library::create_note(
            &ctxs[0].library_dir,
            &ctxs[0].index_db,
            "强制压缩脏设备",
            "/",
            "# 强制压缩脏设备\n\nORIGINAL\n",
        )
        .unwrap()
        .guid;
        run_sync(&ctxs[0], false).await.unwrap();
        run_sync(&ctxs[1], false).await.unwrap();

        // 手机（B）本地改，尚未上行；桌面（A）也改并上行 rev=2
        crate::library::save_note_md(
            &ctxs[1].library_dir,
            &ctxs[1].index_db,
            &guid,
            "# 强制压缩脏设备\n\nBEDIT\n",
        )
        .unwrap();
        crate::library::save_note_md(
            &ctxs[0].library_dir,
            &ctxs[0].index_db,
            &guid,
            "# 强制压缩脏设备\n\nAEDIT\n",
        )
        .unwrap();
        let ra = run_sync(&ctxs[0], false).await.unwrap();
        assert_eq!(ra.committed.last().map(|c| c.1), Some(2));

        // 强制压缩（桌面段直接折进快照并删段，log_floor=2）
        make_segments_force_foldable(&mem, &ctxs[0]);
        let rep = run_compact(&ctxs[0]).await.unwrap();
        assert!(!rep.skipped, "强制压缩应实际折叠: {rep:?}");
        assert_eq!(rep.log_floor, 2);

        // 手机同步：冷启动 + 本地脏 ⇒ 真冲突 rebase，双方内容必须都在
        let rb = run_sync(&ctxs[1], false).await.unwrap();
        assert_eq!(rb.committed.len(), 1, "手机脏改动必须铸一次 rebase 版: {:?}", rb);
        assert_eq!(rb.committed[0].1, 3);
        let text_b = read_all_text(&ctxs[1].library_dir);
        assert!(
            text_b.contains("AEDIT"),
            "桌面改动不得丢（应合入正文或落冲突副本）: {text_b}"
        );
        assert!(text_b.contains("BEDIT"), "手机本地改动必须保留: {text_b}");

        // 桌面拉取后双方内容都在，且不再重铸
        let ra2 = run_sync(&ctxs[0], false).await.unwrap();
        assert!(ra2.committed.is_empty(), "桌面拉取后不得再铸: {:?}", ra2.committed);
        let text_a = read_all_text(&ctxs[0].library_dir);
        assert!(
            text_a.contains("AEDIT") && text_a.contains("BEDIT"),
            "桌面也必须拿到双方内容: {text_a}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 读库里全部文本文件（正文 + 冲突副本），供「双方内容都必须保住」类断言用
    fn read_all_text(lib: &Path) -> String {
        fn walk(dir: &Path, out: &mut String) {
            let Ok(rd) = std::fs::read_dir(dir) else { return };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if let Ok(s) = std::fs::read_to_string(&p) {
                    out.push_str(&s);
                    out.push('\n');
                }
            }
        }
        let mut out = String::new();
        walk(lib, &mut out);
        out
    }

    /// **P0 回归之二（2026-11-22 多客户端实测）：同篇并发必须保住双方内容。**
    ///
    /// A、B 基于同一 rev 各改同一篇：A 先同步（rev=2），B 后同步走第 5 行三方 rebase。
    /// 修复前 `base` 取的是**折叠后的规范树**（== theirs）⇒ 远端（A）的改动被当成
    /// 「base 本来如此」静默吸收 ⇒ 三台只剩 B 的版本，A 的正文既没合并也没留冲突副本。
    /// 定稿 §5.5.1 要求 `base = 本地 base_tree` ⇒ 冲突处远端留正文、本地落副本。
    #[tokio::test]
    async fn test_concurrent_edit_keeps_both_sides_and_converges() {
        let _serial = crate::library::test_write_lock();
        let root = std::env::temp_dir().join(format!("wiz-obj-conc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        let store: Arc<dyn ObjectStore> = Arc::new(crate::store::MemStore::new());
        let cfg_b = ObjConfig {
            device: "22222222-3333-4444-8555-666666666666".into(),
            device_name: "B 机".into(),
            ..cfg()
        };
        let mut ctxs: Vec<ObjContext> = Vec::new();
        for (name, c) in [("a", cfg()), ("b", cfg_b)] {
            let base = root.join(name);
            let lib = base.join("lib");
            std::fs::create_dir_all(&lib).unwrap();
            let index_db = crate::config::index_file_for_library(&lib);
            let _ = std::fs::remove_file(&index_db);
            crate::library::init_empty_library_manifest(&lib, &index_db).unwrap();
            ctxs.push(ObjContext {
                cfg: c,
                store: store.clone(),
                library_dir: lib,
                index_db,
                home: base,
            });
        }

        // 基线：A 发布 ORIGINAL，B 物化
        let guid = crate::library::create_note(
            &ctxs[0].library_dir,
            &ctxs[0].index_db,
            "并发验证",
            "/验收/",
            "# 并发验证\n\nORIGINAL\n",
        )
        .unwrap()
        .guid;
        run_sync(&ctxs[0], false).await.unwrap();
        run_sync(&ctxs[1], false).await.unwrap();

        // 双方各自改同一篇（B 的基线仍是 rev=1）
        crate::library::save_note_md(
            &ctxs[0].library_dir,
            &ctxs[0].index_db,
            &guid,
            "# 并发验证\n\nAEDIT\n",
        )
        .unwrap();
        crate::library::save_note_md(
            &ctxs[1].library_dir,
            &ctxs[1].index_db,
            &guid,
            "# 并发验证\n\nBEDIT\n",
        )
        .unwrap();

        // A 先上行（rev=2），B 后上行（三方 rebase，rev=3）
        let ra = run_sync(&ctxs[0], false).await.unwrap();
        assert_eq!(ra.committed[0].1, 2);
        let rb = run_sync(&ctxs[1], false).await.unwrap();
        assert_eq!(rb.committed.len(), 1, "B 必须铸一次 rebase 版");
        assert_eq!(rb.committed[0].1, 3);

        // **双方内容都必须在库里**（一方在正文，另一方在冲突副本）
        let text_b = read_all_text(&ctxs[1].library_dir);
        assert!(text_b.contains("AEDIT"), "A 的改动不得丢失（应有冲突副本）: {text_b}");
        assert!(text_b.contains("BEDIT"), "B 的改动必须保留: {text_b}");

        // 收敛：A 拉取后 0 提交，B 再同步也 0 提交
        let ra2 = run_sync(&ctxs[0], false).await.unwrap();
        assert_eq!(ra2.phase_c.notes, 0, "A 拉取 rebase 结果后不得再重铸");
        let text_a = read_all_text(&ctxs[0].library_dir);
        assert!(text_a.contains("AEDIT"), "A 的改动仍须在库内: {text_a}");
        assert!(text_a.contains("BEDIT"), "A 也必须拿到 B 的冲突副本: {text_a}");
        let rb2 = run_sync(&ctxs[1], false).await.unwrap();
        assert_eq!(rb2.phase_c.notes, 0, "B 不得再重铸（收敛）");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 活库里的 `note.md` 个数
    fn count_bodies(lib: &Path) -> usize {
        fn walk(d: &Path, n: &mut usize) {
            let Ok(rd) = std::fs::read_dir(d) else { return };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    if p.file_name().map(|x| x.to_string_lossy().starts_with('_')).unwrap_or(false) {
                        continue; // 跳过 _trash / _attachments 等保留区
                    }
                    walk(&p, n);
                } else if p.file_name().map(|x| x == "note.md").unwrap_or(false) {
                    *n += 1;
                }
            }
        }
        let mut n = 0;
        walk(lib, &mut n);
        n
    }

    /// 回收站墓碑行数（`deleted` 表）
    fn count_tombstones(lib: &Path) -> usize {
        let conn = crate::manifest::open_readonly(lib).unwrap();
        conn.query_row("SELECT count(*) FROM deleted", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0) as usize
    }

    /// **改配置指向已有数据 ⇒ 未确认时必须拒绝**（产品裁定：不提供保留本地直接配对）。
    #[test]
    fn test_prepare_state_requires_explicit_reset() {
        let home = std::env::temp_dir().join(format!("wiz-obj-st-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();

        let c = cfg();
        // 首次：没有状态文件 ⇒ 直接建
        let st = prepare_state(&home, &c, false).unwrap();
        assert_eq!(st.user, "acme");
        st.save(&home).unwrap();

        // 同一身份 ⇒ 复用
        let st2 = prepare_state(&home, &c, false).unwrap();
        assert_eq!(st2.user, "acme");

        // 换库：未确认 ⇒ 报错
        let mut c2 = c.clone();
        c2.lib = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".into();
        let e = prepare_state(&home, &c2, false).unwrap_err();
        assert!(e.contains("本地会清空"), "{e}");

        // 确认 ⇒ 清空重来（设备身份保留）
        let st3 = prepare_state(&home, &c2, true).unwrap();
        assert_eq!(st3.lib, c2.lib);
        assert_eq!(st3.device, c.device, "设备身份不是库的一部分");
        assert!(st3.notes.is_empty());

        let _ = std::fs::remove_dir_all(&home);
    }

    /// **补充多端测试（2026-11-22）：附件随篇上下行 + 同篇双方各加不同附件不丢。**
    ///
    /// 定稿 §5.3 S2：`T[p]` 不存在的新增文件不是冲突，原名进树。
    /// A 发布附件 A1 → B 物化 → 双方各加 A2/B1 后各自同步 ⇒ 三份附件都必须
    /// 出现在两台机器上，且收敛后 0 提交。
    #[tokio::test]
    async fn test_attachment_up_down_and_concurrent_add() {
        let _serial = crate::library::test_write_lock();
        let root = std::env::temp_dir().join(format!("wiz-obj-att-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        let store: Arc<dyn ObjectStore> = Arc::new(crate::store::MemStore::new());
        let cfg_b = ObjConfig {
            device: "22222222-3333-4444-8555-666666666666".into(),
            device_name: "B 机".into(),
            ..cfg()
        };
        let mut ctxs: Vec<ObjContext> = Vec::new();
        for (name, c) in [("a", cfg()), ("b", cfg_b)] {
            let base = root.join(name);
            let lib = base.join("lib");
            std::fs::create_dir_all(&lib).unwrap();
            let index_db = crate::config::index_file_for_library(&lib);
            let _ = std::fs::remove_file(&index_db);
            crate::library::init_empty_library_manifest(&lib, &index_db).unwrap();
            ctxs.push(ObjContext {
                cfg: c,
                store: store.clone(),
                library_dir: lib,
                index_db,
                home: base,
            });
        }

        // ① A 建篇 + 加附件 A1 + 发布
        let guid = crate::library::create_note(
            &ctxs[0].library_dir,
            &ctxs[0].index_db,
            "附件验证",
            "/验收/",
            "# 附件验证\n\n正文。\n",
        )
        .unwrap()
        .guid;
        let r1 = crate::library::add_note_attachment(
            &ctxs[0].library_dir,
            &ctxs[0].index_db,
            &guid,
            b"ATTACHMENT-A1",
            Some("a1.txt"),
        )
        .unwrap();
        assert!(r1.entry.starts_with("attachments/"), "{:?}", r1);
        let ra = run_sync(&ctxs[0], false).await.unwrap();
        assert_eq!(ra.phase_c.notes, 1, "首次发布应提交 1 篇");
        assert!(ra.phase_c.bytes > 0, "附件字节必须随篇上行");

        // ② B 物化：附件必须落盘
        let rb = run_sync(&ctxs[1], false).await.unwrap();
        assert_eq!(rb.phase_b.notes, 1, "B 必须物化含附件的笔记");
        assert_eq!(rb.phase_c.notes, 0, "物化不得回写云端");
        let text_b = read_all_text(&ctxs[1].library_dir);
        assert!(
            text_b.contains("ATTACHMENT-A1"),
            "B 必须拿到 A 的附件: {text_b}"
        );

        // ③ 双方基于同一 rev 各加一份不同附件
        let r2 = crate::library::add_note_attachment(
            &ctxs[0].library_dir,
            &ctxs[0].index_db,
            &guid,
            b"ATTACHMENT-A2",
            Some("a2.txt"),
        )
        .unwrap();
        let r3 = crate::library::add_note_attachment(
            &ctxs[1].library_dir,
            &ctxs[1].index_db,
            &guid,
            b"ATTACHMENT-B1",
            Some("b1.txt"),
        )
        .unwrap();
        assert_ne!(r2.entry, r3.entry, "不同内容必须落到不同条目");

        let ra2 = run_sync(&ctxs[0], false).await.unwrap();
        assert_eq!(ra2.committed.len(), 1);
        assert_eq!(ra2.committed[0].1, 2, "A 的附件新增应为 rev=2");
        let rb2 = run_sync(&ctxs[1], false).await.unwrap();
        assert_eq!(rb2.committed.len(), 1, "B 必须铸一次 rebase 版");
        assert_eq!(rb2.committed[0].1, 3);

        // ④ A 拉取 B 的 rebase 版 ⇒ 附件 B1 必须下行
        let ra_pull = run_sync(&ctxs[0], false).await.unwrap();
        assert_eq!(ra_pull.phase_c.notes, 0, "A 拉 rebase 版不得重铸");
        assert_eq!(ra_pull.phase_b.notes, 1, "A 必须下载含 B1 的新版");

        // ⑤ 双方都必须有三份附件（新增文件按原名进树，不是冲突副本）
        for (name, ctx) in [("A", &ctxs[0]), ("B", &ctxs[1])] {
            let text = read_all_text(&ctx.library_dir);
            for frag in ["ATTACHMENT-A1", "ATTACHMENT-A2", "ATTACHMENT-B1"] {
                assert!(text.contains(frag), "{name} 缺少附件 {frag}: {text}");
            }
        }

        // ⑥ 收敛
        assert_eq!(
            run_sync(&ctxs[0], false).await.unwrap().phase_c.notes,
            0,
            "A 已是最新 ⇒ 不得再重铸"
        );
        assert_eq!(
            run_sync(&ctxs[1], false).await.unwrap().phase_c.notes,
            0,
            "B 不得再重铸（收敛）"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 活库里全部 `note.md` 的相对目录（用于断言改名/移动后的落地路径）
    fn note_paths(lib: &Path) -> Vec<String> {
        fn walk(root: &Path, cur: &Path, out: &mut Vec<String>) {
            let Ok(rd) = std::fs::read_dir(cur) else { return };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    let name = p.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
                    if name.starts_with('_') || name.starts_with('.') {
                        continue;
                    }
                    walk(root, &p, out);
                } else if p.file_name().map(|x| x == "note.md").unwrap_or(false) {
                    if let Ok(rel) = p.strip_prefix(root) {
                        out.push(rel.to_string_lossy().replace('\\', "/"));
                    }
                }
            }
        }
        let mut v = Vec::new();
        walk(lib, lib, &mut v);
        v.sort();
        v
    }

    /// **D5 下行回归（2026-11-22 三客户端实测）：远端改名/移动必须同时改磁盘目录与 `exported_path`。**
    ///
    /// 修复前 `apply_note` 只把 `title/location` 写进清单元数据，`exported_path` 与磁盘
    /// 目录仍是旧值 ⇒ 用户看到新标题、文件却留在旧目录（三台的 `base_title/base_parent`
    /// 都已一致，说明元数据通道是通的，缺的只是「落地」这一步）。
    #[tokio::test]
    async fn test_remote_rename_and_move_land_on_disk() {
        let _serial = crate::library::test_write_lock();
        let root = std::env::temp_dir().join(format!("wiz-obj-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        let store: Arc<dyn ObjectStore> = Arc::new(crate::store::MemStore::new());
        let cfg_b = ObjConfig {
            device: "22222222-3333-4444-8555-666666666666".into(),
            device_name: "B 机".into(),
            ..cfg()
        };
        let mut ctxs: Vec<ObjContext> = Vec::new();
        for (name, c) in [("a", cfg()), ("b", cfg_b)] {
            let base = root.join(name);
            let lib = base.join("lib");
            std::fs::create_dir_all(&lib).unwrap();
            let index_db = crate::config::index_file_for_library(&lib);
            let _ = std::fs::remove_file(&index_db);
            crate::library::init_empty_library_manifest(&lib, &index_db).unwrap();
            ctxs.push(ObjContext {
                cfg: c,
                store: store.clone(),
                library_dir: lib,
                index_db,
                home: base,
            });
        }

        // ① A 建篇并发布，B 物化
        let guid = crate::library::create_note(
            &ctxs[0].library_dir,
            &ctxs[0].index_db,
            "旧标题",
            "/旧目录/",
            "# 旧标题\n\n正文。\n",
        )
        .unwrap()
        .guid;
        run_sync(&ctxs[0], false).await.unwrap();
        run_sync(&ctxs[1], false).await.unwrap();
        assert_eq!(note_paths(&ctxs[1].library_dir), vec!["旧目录/旧标题/note.md"]);

        // ② A 改名 + 移动，上行
        crate::library::rename_note(
            &ctxs[0].library_dir,
            &ctxs[0].index_db,
            &guid,
            "新标题",
        )
        .unwrap();
        crate::library::move_note(
            &ctxs[0].library_dir,
            &ctxs[0].index_db,
            &guid,
            "/新目录/",
        )
        .unwrap();
        assert_eq!(
            note_paths(&ctxs[0].library_dir),
            vec!["新目录/新标题/note.md"],
            "A 本地改名/移动后应直接落在新路径"
        );
        let ra = run_sync(&ctxs[0], false).await.unwrap();
        assert_eq!(ra.committed.len(), 1);
        assert_eq!(ra.committed[0].1, 2, "改名/移动应铸 rev=2");

        // ③ B 同步：**磁盘目录与清单都必须落到新路径**
        let rb = run_sync(&ctxs[1], false).await.unwrap();
        assert_eq!(rb.phase_b.notes, 1, "B 必须拉取这一版");
        assert_eq!(rb.phase_c.notes, 0, "拉取不得回写云端");
        assert_eq!(
            note_paths(&ctxs[1].library_dir),
            vec!["新目录/新标题/note.md"],
            "远端改名/移动后，磁盘目录必须跟着变（修复前仍是 旧目录/旧标题）"
        );
        let conn = crate::manifest::open_readonly(&ctxs[1].library_dir).unwrap();
        let (title, loc, path): (String, String, String) = conn
            .query_row(
                "SELECT title, location, exported_path FROM note WHERE guid=?1",
                [&guid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(title, "新标题");
        assert_eq!(loc, "/新目录/", "location 沿用库层规范形式（带前导斜杠）");
        assert_eq!(path, "新目录/新标题", "清单 exported_path 必须与磁盘一致");
        drop(conn);

        // ④ A 自己再同步一轮：**基点元数据必须跟上这一版**（真机暴露的那个点）
        //
        // 旧实现 `writeback_commit` 只在 `st.title.is_none()` 时写基点 ⇒ 改名后
        // `base_notes` 仍停在首版标题 ⇒ 下一轮 `recompute` 返回旧标题 ⇒ 相位 B 把
        // 自己刚铸的新标题当成「要覆盖的旧值」，反而把本地目录搬回旧路径。
        let ra2 = run_sync(&ctxs[0], false).await.unwrap();
        assert_eq!(ra2.phase_b.notes, 0, "A 已是最新 ⇒ 不该再物化");
        assert_eq!(ra2.phase_c.notes, 0, "A 已是最新 ⇒ 0 提交");
        assert_eq!(
            note_paths(&ctxs[0].library_dir),
            vec!["新目录/新标题/note.md"],
            "A 再同步不得把自己的改名退回旧目录（基点 title/parent 必须随 writeback 更新）"
        );

        // ⑤ 双方一致 + 收敛
        assert_eq!(
            note_paths(&ctxs[0].library_dir),
            note_paths(&ctxs[1].library_dir),
            "两台落地路径必须一致"
        );
        assert_eq!(run_sync(&ctxs[0], false).await.unwrap().phase_c.notes, 0);
        assert_eq!(run_sync(&ctxs[1], false).await.unwrap().phase_c.notes, 0);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// **tags 双向同步（已实现 —— 原"结构性缺口"钉桩测试在此翻转）**
    ///
    /// 三端模型：A（桌面）/ B（另一台桌面）/ 手机（只写一条带 `tags` 的记录，之后不再参与）。
    /// 钉住五件事：
    ///
    /// ① 对端只改 `tags`（tree 不变）⇒ 本机**零对象下载**、相位 C 零提交，但标签必须
    ///    落到本地清单（`note_tag`）并出现在 `list_notes()` 里（列表/详情都吃这一路）；
    /// ② ⚠️ 旧缺陷翻转点：本机再改正文提交，新记录的 `tags` 必须**保留**（旧行为是
    ///    `make_put_record` 取 `note.tags = None` ⇒ 把别的设备打的标签抹掉）；
    /// ③ 本地改标签（`set_note_tags`）⇒ 铸一条 `op:put`（零对象上传），对端同步后清单跟着变；
    /// ④ 清空标签 ⇒ 云端记录无 `tags`，对端**清空**（不是"不知道"）；
    /// ⑤ 末轮双方 `phase_c = 0`（不得进入标签重铸循环）。
    #[tokio::test]
    async fn test_tags_bidirectional_roundtrip_and_convergence() {
        let _serial = crate::library::test_write_lock();
        let root = std::env::temp_dir().join(format!("wiz-obj-tags-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        let store: Arc<dyn ObjectStore> = Arc::new(crate::store::MemStore::new());
        // **两台设备必须各有自己的 device**：段/state.json 都按 device 分目录，
        // 共用同一个 id 会让两台的段号撞在同一个对象上（读到的"本机记录"是别人的）。
        let cfg_b = ObjConfig {
            device: "22222222-3333-4444-8555-666666666666".into(),
            device_name: "B 机".into(),
            ..cfg()
        };
        let mut ctxs: Vec<ObjContext> = Vec::new();
        for (name, c) in [("a", cfg()), ("b", cfg_b)] {
            let base = root.join(name);
            let lib = base.join("lib");
            std::fs::create_dir_all(&lib).unwrap();
            let index_db = crate::config::index_file_for_library(&lib);
            let _ = std::fs::remove_file(&index_db);
            crate::library::init_empty_library_manifest(&lib, &index_db).unwrap();
            ctxs.push(ObjContext {
                cfg: c,
                store: store.clone(),
                library_dir: lib,
                index_db,
                home: base,
            });
        }
        let prefix = ctxs[0].cfg.prefix().unwrap();

        // ① A 发布 rev=1
        let guid = crate::library::create_note(
            &ctxs[0].library_dir,
            &ctxs[0].index_db,
            "标签验证",
            "/验收/",
            "# 标签验证\n\nTAGBODY\n",
        )
        .unwrap()
        .guid;
        assert_eq!(run_sync(&ctxs[0], false).await.unwrap().phase_c.notes, 1);
        let seg1 = store
            .get(&prefix.device_log(&ctxs[0].cfg.device, 1))
            .await
            .unwrap();
        let recs1 = crate::objstore::record::Segment::parse(1, &seg1).unwrap();
        let tree_id = recs1[0].tree.clone().expect("首版必须有 tree");
        let base_hash = recs1[0].base_tree.clone().unwrap_or_default();

        // ② 手机端只打标签：同一棵树、rev=2、带 tags
        let dev_peer = "33333333-4444-4555-8666-777777777777";
        let mut rec = crate::objstore::canonical::put_record(
            &guid,
            2,
            dev_peer,
            Some(&tree_id),
            Some(&base_hash),
        );
        rec.title = recs1[0].title.clone();
        rec.parent = recs1[0].parent.clone();
        rec.tags = Some(vec!["重点".to_string(), "复诊".to_string()]);
        let seg = crate::objstore::record::Segment::freeze(1, &[rec]).unwrap();
        store
            .put_bytes(&prefix.device_log(dev_peer, 1), &seg.bytes, &[])
            .await
            .unwrap();
        let mut ds = crate::objstore::state::DeviceState::new(dev_peer, "手机", "ios");
        ds.last_seq = 1;
        store
            .put_bytes(&prefix.device_state(dev_peer), &ds.canonical_bytes(), &[])
            .await
            .unwrap();

        // ③ A 同步：不下载内容、不重铸，但标签必须落到本地清单
        let r = run_sync(&ctxs[0], false).await.unwrap();
        assert_eq!(r.phase_b.bytes, 0, "tree 没变 ⇒ 不该下载任何字节");
        assert_eq!(r.phase_b.requests, 0, "tree 没变 ⇒ 相位 B 零请求");
        assert_eq!(r.phase_c.notes, 0, "纯标签变更不得触发重铸");
        assert_eq!(
            crate::library::note_tags(&ctxs[0].library_dir, &guid).unwrap(),
            vec!["重点".to_string(), "复诊".to_string()],
            "对端标签必须落到本地清单（note_tag）"
        );
        {
            use crate::objstore::engine::LocalLibrary as _;
            let listed = crate::objstore::local::FsLibrary::new(
                &ctxs[0].library_dir,
                &ctxs[0].index_db,
            )
            .list_notes()
            .unwrap()
            .into_iter()
            .find(|n| n.guid == guid)
            .and_then(|n| n.tags);
            assert_eq!(
                listed,
                Some(vec!["重点".to_string(), "复诊".to_string()]),
                "list_notes 必须把标签交出来（列表/详情的数据源）"
            );
        }

        // ④ A 改正文提交：新记录必须**保留**标签（旧缺陷翻转点）
        crate::library::save_note_md(
            &ctxs[0].library_dir,
            &ctxs[0].index_db,
            &guid,
            "# 标签验证\n\nAEDIT-TAGS\n",
        )
        .unwrap();
        let r2 = run_sync(&ctxs[0], false).await.unwrap();
        assert_eq!(r2.committed[0].1, 3, "本机提交应为 rev=3");
        let seg2 = store
            .get(&prefix.device_log(&ctxs[0].cfg.device, 2))
            .await
            .unwrap();
        let recs2 = crate::objstore::record::Segment::parse(2, &seg2).unwrap();
        assert_eq!(
            recs2[0].tags,
            Some(vec!["重点".to_string(), "复诊".to_string()]),
            "本机提交不得抹掉对端打的标签（旧缺陷已修）"
        );
        assert_eq!(
            crate::library::note_tags(&ctxs[0].library_dir, &guid)
                .unwrap()
                .len(),
            2,
            "提交后本地仍是这一组标签（基线必须随这一版走）"
        );
        assert_eq!(
            run_sync(&ctxs[0], false).await.unwrap().phase_c.notes,
            0,
            "提交后必须收敛，不得重铸"
        );

        // ⑤ B 冷启动：内容与标签一起拿到
        run_sync(&ctxs[1], false).await.unwrap();
        assert_eq!(
            crate::library::note_tags(&ctxs[1].library_dir, &guid).unwrap(),
            vec!["重点".to_string(), "复诊".to_string()],
            "第二台设备冷启动必须拿到标签"
        );

        // ⑥ B 改标签（整组替换成 ["复诊"]）⇒ 铸 op:put，只动标签
        crate::library::set_note_tags(
            &ctxs[1].library_dir,
            &ctxs[1].index_db,
            &guid,
            &["复诊".to_string()],
        )
        .unwrap();
        let r3 = run_sync(&ctxs[1], false).await.unwrap();
        assert_eq!(r3.phase_c.notes, 1, "改标签必须上行一条记录");
        assert_eq!(r3.committed[0].1, 4, "B 已知 rev=3 ⇒ 改标签铸 rev=4");
        // 零对象上传的判据是**树没变**（不是字节数为 0：段与 state.json 本身要写）
        let seg_b = store
            .get(&prefix.device_log(&ctxs[1].cfg.device, 1))
            .await
            .unwrap();
        let recs_b = crate::objstore::record::Segment::parse(1, &seg_b).unwrap();
        assert_eq!(
            recs_b[0].tree, recs2[0].tree,
            "改标签不得产生新树（零对象上传）"
        );
        assert_eq!(recs_b[0].tags, Some(vec!["复诊".to_string()]));

        // A 同步：本地标签跟着变成 ["复诊"]，且不重铸
        let r4 = run_sync(&ctxs[0], false).await.unwrap();
        assert_eq!(r4.phase_c.notes, 0, "对端标签变更不得让本机重铸");
        assert_eq!(
            crate::library::note_tags(&ctxs[0].library_dir, &guid).unwrap(),
            vec!["复诊".to_string()],
            "对端改标签必须落到本机清单"
        );

        // ⑦ 清空标签：A 传空数组 ⇒ 记录无 tags ⇒ B 被清空（"没有标签"是明确语义）
        crate::library::set_note_tags(
            &ctxs[0].library_dir,
            &ctxs[0].index_db,
            &guid,
            &[],
        )
        .unwrap();
        let r5 = run_sync(&ctxs[0], false).await.unwrap();
        assert_eq!(r5.phase_c.notes, 1, "清空标签也是一次元数据变更");
        let seg_a = store
            .get(&prefix.device_log(&ctxs[0].cfg.device, 3))
            .await
            .unwrap();
        let recs_a = crate::objstore::record::Segment::parse(3, &seg_a).unwrap();
        assert!(
            recs_a[0].tags.is_none(),
            "清空必须写成无 tags 的记录: {:?}",
            recs_a[0].tags
        );
        run_sync(&ctxs[1], false).await.unwrap();
        assert!(
            crate::library::note_tags(&ctxs[1].library_dir, &guid)
                .unwrap()
                .is_empty(),
            "对端必须跟着清空"
        );

        // ⑧ 收敛：两侧末轮都 0 提交
        assert_eq!(run_sync(&ctxs[0], false).await.unwrap().phase_c.notes, 0);
        assert_eq!(run_sync(&ctxs[1], false).await.unwrap().phase_c.notes, 0);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// **改名 × 删除交叉裁决（核心测试床版；真机三客户端见
    /// `docs/验收记录/2026-11-22-多客户端同步.md` §8.2）**
    ///
    /// 三个场景，判据都是「谁 rev 更大谁生效」（rev 严格递增 ⇒ 后发生者胜）：
    ///
    /// - **X1 先改名后删除（跨端）**：A 改名、B 删除 ⇒ 删除胜出，两台活库都不再有这篇，
    ///   且之后**不得**有人把它复活（末轮 `phase_c = 0`）；
    /// - **X2 先删除后改名（跨端）**：A 删除、B 改名（B 仍持旧基线）⇒ 判定表第 8 行
    ///   复活，`rev = 墓碑 + 1`，**用 B 改名后的标题** —— 删掉一篇不能顺带吞掉
    ///   别人还没来得及同步的改名；
    /// - **X3 同端改名后立刻删除**：改名**不单独上行**，云端只多一条 `op:del`；
    ///   本地也不得留下「改名后」的空目录。
    #[tokio::test]
    async fn test_rename_delete_cross_arbitration() {
        let _serial = crate::library::test_write_lock();
        let root = std::env::temp_dir().join(format!("wiz-obj-cross-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        let store: Arc<dyn ObjectStore> = Arc::new(crate::store::MemStore::new());
        let cfg_b = ObjConfig {
            device: "22222222-3333-4444-8555-666666666666".into(),
            device_name: "B 机".into(),
            ..cfg()
        };
        let mut ctxs: Vec<ObjContext> = Vec::new();
        for (name, c) in [("a", cfg()), ("b", cfg_b)] {
            let base = root.join(name);
            let lib = base.join("lib");
            std::fs::create_dir_all(&lib).unwrap();
            let index_db = crate::config::index_file_for_library(&lib);
            let _ = std::fs::remove_file(&index_db);
            crate::library::init_empty_library_manifest(&lib, &index_db).unwrap();
            ctxs.push(ObjContext {
                cfg: c,
                store: store.clone(),
                library_dir: lib,
                index_db,
                home: base,
            });
        }

        // 活库是否有这篇（回收站里的墓碑行不算"活着"）
        let live = |lib: &std::path::Path, guid: &str| -> bool {
            use crate::objstore::engine::LocalLibrary as _;
            let idx = crate::config::index_file_for_library(lib);
            crate::objstore::local::FsLibrary::new(lib, &idx)
                .list_notes()
                .unwrap()
                .iter()
                .any(|n| n.guid == guid && !n.deleted)
        };
        let title_of = |lib: &std::path::Path, guid: &str| -> Option<String> {
            let conn = crate::manifest::open_readonly(lib).unwrap();
            crate::manifest::load_one_note(&conn, guid)
                .unwrap()
                .map(|r| r.title)
        };
        let a = &ctxs[0];
        let b = &ctxs[1];

        // ---------- X1：A 改名 → B 删除 ⇒ 删除胜出
        let g1 = crate::library::create_note(
            &a.library_dir, &a.index_db, "甲-原始标题", "/交叉/", "# 甲\n\nX1\n",
        )
        .unwrap()
        .guid;
        run_sync(a, false).await.unwrap();
        run_sync(b, false).await.unwrap();
        crate::library::rename_note(&a.library_dir, &a.index_db, &g1, "甲-已改名").unwrap();
        assert_eq!(run_sync(a, false).await.unwrap().phase_c.notes, 1, "A 改名上行");
        crate::library::delete_note(&b.library_dir, &b.index_db, &g1).unwrap();
        assert_eq!(run_sync(b, false).await.unwrap().phase_c.notes, 1, "B 删除上行");

        let ra = run_sync(a, false).await.unwrap();
        assert_eq!(ra.phase_c.notes, 0, "删除胜出后 A 不得把这篇复活");
        assert!(!live(&a.library_dir, &g1), "A 活库必须没有这篇（删除胜出）");
        assert!(!live(&b.library_dir, &g1), "B 活库必须没有这篇");
        assert!(
            title_of(&a.library_dir, &g1).is_none(),
            "清单行必须已移入墓碑"
        );
        assert_eq!(
            run_sync(a, false).await.unwrap().phase_c.notes, 0, "X1 末轮 A 必须收敛"
        );
        assert_eq!(
            run_sync(b, false).await.unwrap().phase_c.notes, 0, "X1 末轮 B 必须收敛"
        );

        // ---------- X2：A 删除 → B 改名 ⇒ 复活（第 8 行），用改名后的标题
        let g2 = crate::library::create_note(
            &a.library_dir, &a.index_db, "乙-原始标题", "/交叉/", "# 乙\n\nX2\n",
        )
        .unwrap()
        .guid;
        run_sync(a, false).await.unwrap();
        run_sync(b, false).await.unwrap();
        crate::library::delete_note(&a.library_dir, &a.index_db, &g2).unwrap();
        let rd = run_sync(a, false).await.unwrap();
        let del_rev = rd.committed[0].1;
        // B 仍持旧基线 ⇒ 改名是「脏」，远端删除是「墓碑」⇒ 第 8 行复活
        crate::library::rename_note(&b.library_dir, &b.index_db, &g2, "乙-B端改名").unwrap();
        let rb = run_sync(b, false).await.unwrap();
        assert_eq!(rb.phase_c.notes, 1, "改名方必须复活这篇（内容不得蒸发）");
        assert_eq!(
            rb.committed[0].1,
            del_rev + 1,
            "复活 rev = 墓碑 rev + 1（严格大于才顶得上去）"
        );
        assert!(live(&b.library_dir, &g2), "B 本地必须活着");
        assert_eq!(
            title_of(&b.library_dir, &g2).as_deref(),
            Some("乙-B端改名"),
            "复活必须用改名后的标题"
        );

        // A 同步：跟着复活，落在改名后的路径
        let ra2 = run_sync(a, false).await.unwrap();
        assert_eq!(ra2.phase_c.notes, 0, "A 只是跟随复活，不得再铸一版");
        assert!(live(&a.library_dir, &g2), "A 必须把复活的内容物化回来");
        assert_eq!(title_of(&a.library_dir, &g2).as_deref(), Some("乙-B端改名"));
        assert!(
            note_paths(&a.library_dir)
                .iter()
                .any(|p| p == "交叉/乙-B端改名/note.md"),
            "复活必须落在改名后的目录: {:?}",
            note_paths(&a.library_dir)
        );
        assert_eq!(
            run_sync(a, false).await.unwrap().phase_c.notes, 0, "X2 末轮 A 必须收敛"
        );
        assert_eq!(
            run_sync(b, false).await.unwrap().phase_c.notes, 0, "X2 末轮 B 必须收敛"
        );

        // ---------- X3：同端「改名后立刻删除」⇒ 只有 op:del，没有半成品改名
        let g3 = crate::library::create_note(
            &a.library_dir, &a.index_db, "丙-原名", "/交叉/", "# 丙\n\nX3\n",
        )
        .unwrap()
        .guid;
        run_sync(a, false).await.unwrap();
        crate::library::rename_note(&a.library_dir, &a.index_db, &g3, "丙-先改名").unwrap();
        crate::library::delete_note(&a.library_dir, &a.index_db, &g3).unwrap();
        let r3 = run_sync(a, false).await.unwrap();
        assert_eq!(
            r3.committed.len(),
            1,
            "未同步的改名不得单独上行（只该有一条 del）: {:?}",
            r3.committed
        );
        assert!(
            !a.library_dir.join("交叉/丙-先改名").exists(),
            "删除后不得留下改名产生的空目录"
        );
        // 对端同步：这篇从未见过 ⇒ 不该被物化（INV11 冷启动只增不删）
        run_sync(b, false).await.unwrap();
        assert!(!live(&b.library_dir, &g3), "对端不得把已删篇物化出来");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// **手机端按需补齐闭环**：先只下清单（不落正文），清单按云端 size 降序，
    /// 再按该顺序补齐正文；全程只读云，云端对象集合不变。
    #[tokio::test]
    async fn test_meta_only_then_fetch_down_fills_large_first() {
        let _serial = crate::library::test_write_lock();
        let root = std::env::temp_dir().join(format!("wiz-obj-fetch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let pub_lib = root.join("pub-lib");
        let pub_home = root.join("pub-home");
        std::fs::create_dir_all(&pub_lib).unwrap();
        std::fs::create_dir_all(&pub_home).unwrap();
        let pub_index = crate::config::index_file_for_library(&pub_lib);
        let _ = std::fs::remove_file(&pub_index);
        crate::library::init_empty_library_manifest(&pub_lib, &pub_index).unwrap();
        crate::library::create_note(&pub_lib, &pub_index, "小篇", "/", "# 小篇\n\n短。\n").unwrap();
        let big_body = format!("# 大篇\n\n{}\n", "长".repeat(20_000));
        crate::library::create_note(&pub_lib, &pub_index, "大篇", "/", &big_body).unwrap();

        let store: Arc<dyn ObjectStore> = Arc::new(crate::store::MemStore::new());
        let publisher = ObjContext {
            cfg: cfg(),
            store: store.clone(),
            library_dir: pub_lib.clone(),
            index_db: pub_index,
            home: pub_home,
        };
        run_sync(&publisher, false).await.unwrap();

        // 只读端：空库 + 独立 home，只下元数据
        let read_lib = root.join("read-lib");
        let read_home = root.join("read-home");
        std::fs::create_dir_all(&read_lib).unwrap();
        std::fs::create_dir_all(&read_home).unwrap();
        let read_index = crate::config::index_file_for_library(&read_lib);
        let _ = std::fs::remove_file(&read_index);
        crate::library::init_empty_library_manifest(&read_lib, &read_index).unwrap();
        let reader = ObjContext {
            cfg: cfg(),
            store: store.clone(),
            library_dir: read_lib.clone(),
            index_db: read_index,
            home: read_home,
        };
        let meta = run_sync_meta_down_only(&reader, true).await.unwrap();
        assert_eq!(meta.phase_b.requests, 0, "只下清单时不得取任何 blob");
        assert_eq!(count_bodies(&read_lib), 0, "首轮不得落正文");

        let items = obj_fetch_list(&reader).unwrap();
        assert_eq!(items.len(), 2, "清单应来自云端规范状态: {items:?}");
        assert!(items.iter().all(|i| !i.downloaded), "首轮全部待补齐");
        assert!(items[0].size >= items[1].size, "大笔记必须排在前面: {items:?}");
        assert_eq!(items[0].title, "大篇", "排序要按云端 size，不是 guid: {items:?}");

        let before = store.list_keys("").await.unwrap();
        let guids: Vec<String> = items.iter().map(|i| i.guid.clone()).collect();
        let mut seen = Vec::new();
        let rep = run_fetch_down(&reader, &guids, |_i, g| seen.push(g.to_string()))
            .await
            .unwrap();
        assert_eq!(seen, guids, "进度回调顺序必须与大笔记优先的入参一致");
        assert_eq!(rep.fetched, 2, "两篇都应补齐: {rep:?}");
        assert_eq!(
            store.list_keys("").await.unwrap(),
            before,
            "按需补齐绝不写云"
        );
        assert_eq!(count_bodies(&read_lib), 2, "正文必须真正落地");
        assert!(
            obj_fetch_list(&reader).unwrap().iter().all(|i| i.downloaded),
            "补齐后清单应全部标记已下载"
        );

        // 幂等：再补一次不产生任何请求
        let rep2 = run_fetch_down(&reader, &guids, |_, _| {}).await.unwrap();
        assert_eq!(rep2.requests, 0, "已补齐的不得重复下载");

        // 本机保存后**未上行**（本地树领先云端规范树）⇒ 仍算「已下载」。
        // 旧口径只认「本地树 == 云端树」，会把本机刚保存的篇标成「未下载」
        // （手机书架实测 2026-12-25：保存返回后篇上出现未下载徽标，点开正文正常）。
        let g_big = guids[0].clone();
        crate::library::save_note_body(
            &read_lib,
            &reader.index_db,
            &g_big,
            "# 大篇\n\n本机改了还没上行。\n",
        )
        .unwrap();
        let it = obj_fetch_list(&reader)
            .unwrap()
            .into_iter()
            .find(|i| i.guid == g_big)
            .unwrap();
        assert!(
            it.downloaded,
            "本机保存未上行，本地包完整 ⇒ 仍应算已下载: {it:?}"
        );
        // 上行后基线推进到新树 ⇒ 仍算已下载
        run_sync(&reader, false).await.unwrap();
        let it2 = obj_fetch_list(&reader)
            .unwrap()
            .into_iter()
            .find(|i| i.guid == g_big)
            .unwrap();
        assert!(it2.downloaded, "上行后应仍算已下载: {it2:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---------------------------------------------------------------- 探测五态矩阵
    //
    // 定稿 §5.5 J1 / 变异用例 27、28；回归清单见 `docs/对象存储-5.5实现偏差记录.md` §4。
    // 修复前 `probe_target` 一个测试都没有 —— 所以 `ours × same` 被贴成 `pair`
    // （已配对设备每次同步都清本地）长期无人发现。

    fn probe_home(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("wiz-probe-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 在云端放一个「本设计的数据」标记：`{user}/{lib}/devices/{dev}/state.json`
    /// （内容必须是**合法** `DeviceState` —— 引擎会解析它）
    async fn seed_ours(store: &crate::store::MemStore, c: &ObjConfig) {
        let key = format!("{}/devices/{}/state.json", c.cfg_prefix(), c.device);
        let ds = crate::objstore::state::DeviceState::new(&c.device, "测试机", "macos");
        let body = serde_json::to_vec(&ds).unwrap();
        store.put_bytes(&key, &body, &[]).await.unwrap();
    }

    async fn probe_with(
        store: &crate::store::MemStore,
        c: &ObjConfig,
        home: &Path,
    ) -> Result<ObjProbe, String> {
        let prefix = c.prefix().unwrap();
        probe_target(store, &prefix, home, c).await
    }

    /// 用例 1：空前缀 + 无 state ⇒ publish
    #[tokio::test]
    async fn test_probe_empty_prefix_publishes() {
        let home = probe_home("empty");
        let c = cfg();
        let store = crate::store::MemStore::new();
        let p = probe_with(&store, &c, &home).await.unwrap();
        assert_eq!(p.action, "publish");
        assert_eq!(p.cloud, "empty");
        assert_eq!(p.local, "none");
        assert!(!p.need_reset_local);
        assert!(!p.state_stale);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// 用例 2：ours + 无 state ⇒ pair_first（不是 incremental，也不是 pair_reset）
    #[tokio::test]
    async fn test_probe_ours_without_state_is_pair_first() {
        let home = probe_home("first");
        let c = cfg();
        let store = crate::store::MemStore::new();
        seed_ours(&store, &c).await;
        let p = probe_with(&store, &c, &home).await.unwrap();
        assert_eq!(p.action, "pair_first");
        assert_eq!(p.cloud, "ours");
        assert_eq!(p.local, "none");
        assert!(!p.need_reset_local, "首配对不叫「需重置本地」");
        assert_eq!(p.kind, "pair", "兼容字段保持一维投影");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// **用例 3（D-1 本体）**：ours + 同身份 state ⇒ **incremental**，零清空。
    ///
    /// 变异检查：把矩阵里 `("ours","same")` 改回 `pair` ⇒ 本用例必须红。
    #[tokio::test]
    async fn test_probe_paired_device_is_incremental() {
        let home = probe_home("same");
        let c = cfg();
        let store = crate::store::MemStore::new();
        seed_ours(&store, &c).await;
        save_obj_state(&home, &LocalState::new(&c.user, &c.lib, &c.device)).unwrap();

        let p = probe_with(&store, &c, &home).await.unwrap();
        assert_eq!(p.action, "incremental", "已配对设备不属于配对流程");
        assert_eq!(p.cloud, "ours");
        assert_eq!(p.local, "same");
        assert!(!p.need_reset_local, "增量同步绝不能被当成「需清本地」");
        assert!(!p.state_stale);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// 用例 4：ours + 异身份 state ⇒ pair_reset，need_reset_local=true
    #[tokio::test]
    async fn test_probe_other_identity_is_pair_reset() {
        let home = probe_home("other");
        let c = cfg();
        let store = crate::store::MemStore::new();
        seed_ours(&store, &c).await;
        let mut old = LocalState::new("someoneelse", &c.lib, &c.device);
        old.notes.insert(
            "{GUID}".into(),
            crate::objstore::state::NoteBase {
                base_rev: 3,
                ..Default::default()
            },
        );
        save_obj_state(&home, &old).unwrap();

        let p = probe_with(&store, &c, &home).await.unwrap();
        assert_eq!(p.action, "pair_reset");
        assert_eq!(p.local, "other");
        assert!(p.need_reset_local, "改配置指向已有数据 ⇒ 必须确认清空");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// 用例 5：桶非空但没有 devices/ 或 snapshot/ ⇒ reject（I6）
    #[tokio::test]
    async fn test_probe_foreign_bucket_rejects() {
        let home = probe_home("foreign");
        let c = cfg();
        let store = crate::store::MemStore::new();
        store.put_bytes("other/data.bin", b"x", &[]).await.unwrap();
        let p = probe_with(&store, &c, &home).await.unwrap();
        assert_eq!(p.action, "reject");
        assert_eq!(p.cloud, "foreign");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// **用例 10（J1 第二条硬约束）**：`state.json` 损坏必须**中止**，不得判成
    /// `pair_first` —— 否则一次读盘错误就变成一次清库。
    ///
    /// 变异检查：把 `local_identity` 里的 `?` 改成 `.ok().flatten()` ⇒ 本用例必须红。
    #[tokio::test]
    async fn test_probe_corrupt_state_aborts_instead_of_pairing() {
        let home = probe_home("corrupt");
        let c = cfg();
        let store = crate::store::MemStore::new();
        seed_ours(&store, &c).await;
        std::fs::write(obj_state_file(&home), b"{ not json").unwrap();

        let err = probe_with(&store, &c, &home).await.unwrap_err();
        assert!(
            err.contains("OBJ_LOCAL_STATE_PARSE"),
            "读失败必须上抛，不得折叠成 none: {err}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// 用例 D-10：云端被清空、本机 state 还记着内容 ⇒ publish + `state_stale`
    #[tokio::test]
    async fn test_probe_flags_stale_state_after_cloud_wipe() {
        let home = probe_home("stale");
        let c = cfg();
        let store = crate::store::MemStore::new();
        let mut st = LocalState::new(&c.user, &c.lib, &c.device);
        st.notes.insert(
            "{GUID}".into(),
            crate::objstore::state::NoteBase {
                base_rev: 5,
                ..Default::default()
            },
        );
        save_obj_state(&home, &st).unwrap();

        let p = probe_with(&store, &c, &home).await.unwrap();
        assert_eq!(p.action, "publish");
        assert!(p.state_stale, "旧 base 指向已不存在的对象 ⇒ 必须先重置同步状态");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// **用例 9（定稿变异用例 28）**：`pair_reset` 必须清掉**同步状态**，不能只清笔记。
    ///
    /// 红线：旧 state 的 `base_rev=7` + 目标前缀最新 rev=0 ⇒ 清不干净就会在首配对时
    /// 命中判定表第 6 行，被误报成 `HISTORY_REWIND`。
    #[tokio::test]
    async fn test_pair_reset_clears_state_not_just_notes() {
        // 库写路径共用一个**进程级**写锁（`sync::try_acquire`）⇒ 与其它写测试串行
        let _gate = crate::library::test_write_lock();
        let root = std::env::temp_dir().join(format!("wiz-pair-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let lib = root.join("lib");
        let index_db = root.join("index.db");
        std::fs::create_dir_all(&lib).unwrap();
        crate::library::init_empty_library_manifest(&lib, &index_db).unwrap();
        let n = crate::library::create_note(&lib, &index_db, "本地草稿", "/", "正文").unwrap();

        let c = cfg();
        let store = Arc::new(crate::store::MemStore::new());
        seed_ours(store.as_ref(), &c).await;

        // 旧状态：同库但**别的账号**（= 改配置指向已有数据），且记着这篇的 base_rev=7
        let mut old = LocalState::new("someoneelse", &c.lib, &c.device);
        old.notes.insert(
            n.guid.clone(),
            crate::objstore::state::NoteBase {
                base_rev: 7,
                known_max_rev: 7,
                ..Default::default()
            },
        );
        save_obj_state(&root, &old).unwrap();

        let ctx = ObjContext {
            cfg: c.clone(),
            store: store.clone(),
            library_dir: lib.clone(),
            index_db: index_db.clone(),
            home: root.clone(),
        };
        let rep = pair_and_sync(&ctx, "pair_reset").await.unwrap();
        assert_eq!(rep.cleared, 1, "本地笔记必须进回收站");
        assert!(rep.state_reset, "同步状态必须被清掉（D-2）");

        let after = load_obj_state(&root).unwrap().expect("冷启动后必须有新 state");
        assert!(after.user == c.user && after.lib == c.lib, "身份必须是新的");
        assert!(
            !after.notes.contains_key(&n.guid) || after.notes[&n.guid].base_rev != 7,
            "旧 base_rev 不得残留（否则首配对会被误判成 HISTORY_REWIND）: {:?}",
            after.notes.get(&n.guid)
        );
        assert!(
            !rep.sync.alarms.iter().any(|a| a.code.contains("REWIND")),
            "首配对不得报历史回退: {:?}",
            rep.sync.alarms
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `pair_and_sync` 的现场复核：action 与现场不符必须拒绝执行（不清任何东西）
    #[tokio::test]
    async fn test_pair_and_sync_rejects_stale_action() {
        let home = probe_home("staleaction");
        let store = crate::store::MemStore::new();
        let c = cfg();
        let ctx = ObjContext {
            cfg: c.clone(),
            store: Arc::new(store),
            library_dir: home.join("lib"),
            index_db: home.join("index.db"),
            home: home.clone(),
        };
        let err = pair_and_sync(&ctx, "pair_reset").await.unwrap_err();
        assert!(err.starts_with("OBJ_PAIR_STALE_PROBE"), "{err}");
        let err = pair_and_sync(&ctx, "incremental").await.unwrap_err();
        assert!(err.starts_with("OBJ_PAIR_BAD_ACTION"), "{err}");
        let _ = std::fs::remove_dir_all(&home);
    }

    // ------------------------------------------------ 历史版本（F1 回归）

    /// 按清单落点读某一篇的 `note.md`（不走目录遍历：恢复会在 `_trash/` 留备份，
    /// 遍历会先撞上备份里的 note.md）
    fn read_note_md(lib: &Path, guid: &str) -> String {
        let conn = crate::manifest::open_readonly(lib).unwrap();
        let n = crate::manifest::load_one_note(&conn, guid).unwrap().unwrap();
        std::fs::read_to_string(lib.join(&n.exported_path).join("note.md")).unwrap()
    }

    /// 历史版本测试床：一个真库（清单 + 索引）+ 一个 MemStore 云端
    fn history_bed(tag: &str) -> (ObjContext, PathBuf) {
        let base = std::env::temp_dir().join(format!(
            "wiz-obj-hist-{}-{}",
            tag,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let lib = base.join("lib");
        std::fs::create_dir_all(&lib).unwrap();
        let index_db = crate::config::index_file_for_library(&lib);
        let _ = std::fs::remove_file(&index_db);
        crate::library::init_empty_library_manifest(&lib, &index_db).unwrap();
        let ctx = ObjContext {
            cfg: cfg(),
            store: Arc::new(crate::store::MemStore::new()),
            library_dir: lib.clone(),
            index_db,
            home: base,
        };
        (ctx, lib)
    }

    /// **F1 + 定稿变异用例 29**：历史列表来自日志 rev 组；恢复是**本地写**，
    /// 不得回退 `base_rev`，上行必须铸**新** rev（第 4 行）。
    ///
    /// 修复前的现场（2026-12-01 GUI 验收）：阅读页「历史」走老 `sync` 段，
    /// 对象存储已配对、笔记就在本机，却报 `SYNC_DISABLED … 这一篇还没下载到本机`。
    #[tokio::test]
    async fn test_history_restore_keeps_base_rev_and_republishes_as_new_rev() {
        let _serial = crate::library::test_write_lock();
        let (ctx, lib) = history_bed("k1");
        let guid = crate::library::create_note(
            &lib,
            &ctx.index_db,
            "历史验证",
            "/验收/",
            "# 历史验证\n\nV1\n",
        )
        .unwrap()
        .guid;

        // rev=1
        let r1 = run_sync(&ctx, false).await.unwrap();
        assert_eq!(r1.phase_c.notes, 1, "首次发布应提交 1 篇");
        // rev=2（改正文）
        crate::library::save_note_body(&lib, &ctx.index_db, &guid, "# 历史验证\n\nV2\n").unwrap();
        let r2 = run_sync(&ctx, false).await.unwrap();
        assert_eq!(r2.phase_c.notes, 1, "改正文应铸 rev=2");
        assert!(read_note_md(&lib, &guid).contains("V2"));

        // ① 列表：两条、rev 倒序、当前 = rev 2，且两版 digest 不同
        let list = list_history(&ctx, &guid, None).await.unwrap();
        assert_eq!(list.len(), 2, "两个内容版本: {list:?}");
        assert_eq!(list[0].revision, 2, "{list:?}");
        assert!(list[0].is_current, "rev 2 是当前版本: {list:?}");
        assert!(!list[1].is_current, "rev 1 不是当前版本: {list:?}");
        assert_ne!(list[0].digest, list[1].digest, "两版内容摘要必须不同");
        assert!(list[1].bytes > 0, "大小来自日志记录的 size 字段");

        // ② 读一版：文件表非空、正文标出来
        let rec = read_history(&ctx, &guid, 1).await.unwrap();
        assert!(rec.files.iter().any(|f| f.is_body), "{:?}", rec.files);
        assert_eq!(rec.manifest_revision, 1);

        // ③ 恢复 rev=1：写盘 + 备份旧内容
        let rep = restore_version(&ctx, &guid, 1, false).await.unwrap();
        assert!(rep.committed, "应真的写了盘: {rep:?}");
        assert!(!rep.already_current);
        assert!(read_note_md(&lib, &guid).contains("V1"), "内容必须回到 V1");
        assert!(rep.backup_rel.is_some(), "旧内容必须先旁置: {rep:?}");

        // ④ **base 不得回退**（K1 红线）：仍是 rev=2
        let st = load_obj_state(&ctx.home).unwrap().unwrap();
        assert_eq!(
            st.note_base(&guid).base_rev,
            2,
            "恢复不得回退 base_rev（回退会被判成 HISTORY_REWIND 或「无需上行」）"
        );

        // ⑤ 再同步 ⇒ 以 rev=3 上行新内容（不是把 rev 改回 1）
        let r3 = run_sync(&ctx, false).await.unwrap();
        assert_eq!(r3.phase_c.notes, 1, "恢复后的内容必须作为新版本上行");
        let list2 = list_history(&ctx, &guid, None).await.unwrap();
        assert_eq!(list2[0].revision, 3, "上行必须铸新 rev: {list2:?}");
        assert!(read_note_md(&lib, &guid).contains("V1"), "本地仍是恢复出来的 V1");
        let _ = std::fs::remove_dir_all(&ctx.home);
    }

    /// **K1 前置①**：本地有未同步改动时恢复必须拒绝，且**不碰磁盘**。
    #[tokio::test]
    async fn test_history_restore_refuses_dirty_local_and_leaves_files_alone() {
        let _serial = crate::library::test_write_lock();
        let (ctx, lib) = history_bed("dirty");
        let guid = crate::library::create_note(
            &lib,
            &ctx.index_db,
            "脏篇验证",
            "/验收/",
            "# 脏篇验证\n\nBASE\n",
        )
        .unwrap()
        .guid;
        run_sync(&ctx, false).await.unwrap();

        // 本地改正文但不同步 ⇒ 脏
        crate::library::save_note_body(&lib, &ctx.index_db, &guid, "# 脏篇验证\n\nEDITED\n")
            .unwrap();
        let err = restore_version(&ctx, &guid, 1, false).await.unwrap_err();
        assert!(err.starts_with("RESTORE_LOCAL_DIRTY"), "{err}");
        assert!(
            read_note_md(&lib, &guid).contains("EDITED"),
            "拒绝后本地改动必须原样保留"
        );
        let _ = std::fs::remove_dir_all(&ctx.home);
    }

    /// **K1 幂等**：恢复当前版本 ⇒ 不写盘、不上行，只报 `already_current`。
    #[tokio::test]
    async fn test_history_restore_current_version_is_noop() {
        let _serial = crate::library::test_write_lock();
        let (ctx, lib) = history_bed("idem");
        let guid = crate::library::create_note(
            &lib,
            &ctx.index_db,
            "幂等验证",
            "/验收/",
            "# 幂等验证\n\nONLY\n",
        )
        .unwrap()
        .guid;
        run_sync(&ctx, false).await.unwrap();
        let rep = restore_version(&ctx, &guid, 1, false).await.unwrap();
        assert!(rep.already_current, "{rep:?}");
        assert!(!rep.committed, "与当前一致时不得写盘");
        assert!(rep.backup_rel.is_none(), "没有换目录就不该有备份");
        let _ = std::fs::remove_dir_all(&ctx.home);
    }

    /// **K1 前置③**：blob 缺失时整次放弃（不允许「能取几个算几个」）。
    #[tokio::test]
    async fn test_history_restore_aborts_when_blob_missing() {
        let _serial = crate::library::test_write_lock();
        let (ctx, lib) = history_bed("missing");
        let guid = crate::library::create_note(
            &lib,
            &ctx.index_db,
            "缺对象验证",
            "/验收/",
            "# 缺对象验证\n\nV1\n",
        )
        .unwrap()
        .guid;
        run_sync(&ctx, false).await.unwrap();
        crate::library::save_note_body(&lib, &ctx.index_db, &guid, "# 缺对象验证\n\nV2\n").unwrap();
        run_sync(&ctx, false).await.unwrap();

        // 把 rev=1 的正文 blob 从云端删掉（模拟被 GC 清理）
        let prefix = ctx.prefix().unwrap();
        let recs = crate::objstore::history::load_all_records(ctx.store.as_ref(), &prefix)
            .await
            .unwrap();
        let v1 = recs
            .iter()
            .find(|r| r.guid == guid && r.rev == 1)
            .expect("rev=1 必须在日志里");
        let tree_id = v1.tree.clone().unwrap();
        let tree = crate::objstore::history::fetch_tree(ctx.store.as_ref(), &prefix, &tree_id)
            .await
            .unwrap();
        let body = tree.get(crate::manifest::NOTE_BODY).unwrap();
        crate::store::ObjectStore::delete(ctx.store.as_ref(), &prefix.blob(&body.h))
            .await
            .unwrap();

        let err = restore_version(&ctx, &guid, 1, false).await.unwrap_err();
        assert!(err.starts_with("RESTORE_OBJECT_MISSING"), "{err}");
        assert!(
            read_note_md(&lib, &guid).contains("V2"),
            "整次放弃 ⇒ 本地必须还是 V2"
        );
        let _ = std::fs::remove_dir_all(&ctx.home);
    }

    /// 按清单落点算 `note.md` 的绝对路径（不读内容，只判断在不在）
    fn note_md_path(lib: &Path, guid: &str) -> PathBuf {
        let conn = crate::manifest::open_readonly(lib).unwrap();
        let n = crate::manifest::load_one_note(&conn, guid).unwrap().unwrap();
        lib.join(&n.exported_path).join(crate::manifest::NOTE_BODY)
    }

    /// **F5**：桌面端「按需下载」必须走对象存储引擎。
    ///
    /// 修复前的现场（2026-12-01 GUI 验收）：`note_fetch` 只认老 `sync` 段，V3 云端根本没有
    /// `native/notes/{GUID}` 这层包对象 ⇒ 「元数据有、内容没下」的篇一律报
    /// `SYNC_DISABLED … 这一篇还没下载到本机`，且指向已被删除的「云同步」开关。
    ///
    /// 这里复现的就是那个状态：另一台设备只下行**元数据**（`run_sync_meta_down_only`），
    /// 清单有行、磁盘没有包 ⇒ `fetch_note` 要能把正文补齐，且第二次是零网络。
    #[tokio::test]
    async fn test_fetch_note_fills_metadata_only_note_then_is_idempotent() {
        let _serial = crate::library::test_write_lock();
        let (ctx_a, lib_a) = history_bed("fetch-a");
        let guid = crate::library::create_note(
            &lib_a,
            &ctx_a.index_db,
            "按需下载验证",
            "/验收/",
            "# 按需下载验证\n\nBODY-V1\n",
        )
        .unwrap()
        .guid;
        run_sync(&ctx_a, false).await.unwrap();

        // 第二台设备：空库 + 同一云端，只下行元数据（= 手机/「先清单后内容」）
        let (mut ctx_b, lib_b) = history_bed("fetch-b");
        ctx_b.store = ctx_a.store.clone(); // 共享同一个 MemStore 云端
        ctx_b.cfg.device = "22222222-3333-4444-8555-666666666666".into();
        run_sync_meta_down_only(&ctx_b, false).await.unwrap();
        assert!(
            !note_md_path(&lib_b, &guid).is_file(),
            "元数据下行不应把正文写下来（否则这个用例没意义）"
        );

        // ① 补取：正文落地、字节数 > 0
        let rep = fetch_note(&ctx_b, &guid).await.unwrap();
        assert!(rep.fetched, "应真的下载了正文: {rep:?}");
        assert!(rep.bytes > 0, "{rep:?}");
        assert!(rep.warnings.is_empty(), "{rep:?}");
        assert!(read_note_md(&lib_b, &guid).contains("BODY-V1"));

        // ② 幂等：再取一次零网络、零落盘
        let rep2 = fetch_note(&ctx_b, &guid).await.unwrap();
        assert!(!rep2.fetched, "已在本机 ⇒ 不该再落盘: {rep2:?}");
        assert_eq!(rep2.bytes, 0, "{rep2:?}");
        assert!(rep2.warnings.is_empty(), "{rep2:?}");

        // ③ 基线只能被「内容已落地」推进（K1 同款约束）：fetch 不得改 base_rev
        let st = load_obj_state(&ctx_b.home).unwrap().unwrap();
        assert_eq!(st.note_base(&guid).base_rev, 1, "补取不得推进 base_rev");

        for d in [&ctx_a.home, &ctx_b.home] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// **F5 的脏保护 + 零网络快路径**。
    ///
    /// 两条都要钉住：
    /// - 本地有正文（含未上行的改动）⇒ **零请求**直接返回（写操作前的 `ensureNoteLocal`
    ///   靠这条保持「断网也能编辑」，也避免每次编辑多打一轮相位 A）；
    /// - 包在本机但正文缺失、剩下的文件又不是云端树的副本 ⇒ 走网络分支，`fetch_one_guarded`
    ///   必须拒绝覆盖（老引擎用清单 `dirty_*` 挡，新引擎用「不完整副本」判据挡）。
    #[tokio::test]
    async fn test_fetch_note_never_overwrites_local_edit() {
        let _serial = crate::library::test_write_lock();
        let (ctx, lib) = history_bed("fetch-dirty");
        let guid = crate::library::create_note(
            &lib,
            &ctx.index_db,
            "脏保护验证",
            "/验收/",
            "# 脏保护验证\n\nCLEAN\n",
        )
        .unwrap()
        .guid;
        run_sync(&ctx, false).await.unwrap();

        // 本机未上行的改动（绕过 `save_note_body`：清单不动，只有磁盘树变）
        std::fs::write(note_md_path(&lib, &guid), "# 脏保护验证\n\nLOCAL-EDIT\n").unwrap();

        // ① 有正文 ⇒ 快路径：零请求、零告警、内容原样
        let rep = fetch_note(&ctx, &guid).await.unwrap();
        assert!(!rep.fetched, "包已在本机 ⇒ 不该再落盘: {rep:?}");
        assert!(rep.warnings.is_empty(), "快路径不该有告警: {rep:?}");
        assert!(
            read_note_md(&lib, &guid).contains("LOCAL-EDIT"),
            "本地改动被云端版盖掉了"
        );

        // ② 正文缺失 + 只留一个被改过的附件 ⇒ 走网络分支，guard 必须拦住
        let dir = note_md_path(&lib, &guid).parent().unwrap().to_path_buf();
        std::fs::remove_file(note_md_path(&lib, &guid)).unwrap();
        std::fs::create_dir_all(dir.join("attachments")).unwrap();
        std::fs::write(dir.join("attachments/本地.txt"), b"LOCAL-ONLY").unwrap();

        let rep2 = fetch_note(&ctx, &guid).await.unwrap();
        assert!(!rep2.fetched, "有本地改动就不该落盘: {rep2:?}");
        assert!(
            !rep2.warnings.is_empty(),
            "必须给出「未覆盖」的告警: {rep2:?}"
        );
        assert!(
            dir.join("attachments/本地.txt").is_file(),
            "本地新增的附件被删掉了"
        );
        assert!(
            !note_md_path(&lib, &guid).is_file(),
            "guard 拦下时不该写正文"
        );
        let _ = std::fs::remove_dir_all(&ctx.home);
    }
}
