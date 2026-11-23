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
//! 3. **改配置指向已有数据 ⇒ 清本地冷启动**（产品裁定）：**不提供**「保留本地直接配对」。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::config::{self, Settings};
use crate::objstore::engine::{ObjSyncEngine, ObjSyncReport};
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
    let cfg = ObjConfig {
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
    /// 场景分类：
    /// - `publish` —— **发布**（目标前缀为空）：远端无记录 ⇒ 逐篇走第 4 行铸版；
    /// - `pair` —— **首配对**（目标前缀已有数据）：必须先弹「本地会清空」；
    /// - `reject` —— **拒绝配对**（I6：目标位置不是本设计的数据）。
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
    pub need_reset_local: bool,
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

/// **探测云端目标前缀**（连同本地状态一起判断）。
///
/// 三个判定（§5.5 开头「base 初始化与配对流程」）：
/// 1. **I6 前置检查**：桶非空、但桶里没有任何 `devices/` / `snapshot/` ⇒ **拒绝配对**；
/// 2. **首配对**：目标前缀 `{user}/{lib}/` 已有对象 ⇒ 必须弹「本地会清空」；
/// 3. **发布**：目标前缀为空 ⇒ 走首同步逐篇铸版。
///
/// `need_reset_local = 本地已有别的身份的同步状态 && 云端该前缀已有数据`。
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

    let loaded = LocalState::load(home)?;
    let (local_state_exists, same_identity) = match &loaded {
        None => (false, true),
        Some(st) => (true, same_identity(st, cfg)),
    };

    // 云端有数据 **且** 本地是别的身份 ⇒ 改配置指向已有数据
    let need_reset_local = local_state_exists && !same_identity && !keys.is_empty();

    let (kind, message) = if !bucket_empty && !is_wiz_location {
        (
            "reject".to_string(),
            "目标位置不是 WizReader 的数据（桶里有别的内容，但没有任何 devices/ 或 snapshot/）——\
             已拒绝配对，以免清空本地后无处可取"
                .to_string(),
        )
    } else if keys.is_empty() {
        (
            "publish".to_string(),
            "云端该库为空（首次接入，将按发布流程逐篇上行）".to_string(),
        )
    } else if need_reset_local {
        (
            "pair".to_string(),
            "本地会清空，以云存储上内容为准".to_string(),
        )
    } else {
        (
            "pair".to_string(),
            format!(
                "云端已有 {} 个对象、{} 台设备",
                keys.len(),
                cloud_devices.len()
            ),
        )
    };

    Ok(ObjProbe {
        kind,
        cloud_objects: keys.len(),
        bucket_objects: bucket_keys.len(),
        cloud_devices,
        has_snapshot,
        local_state_exists,
        same_identity,
        need_reset_local,
        message,
    })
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
    if !reset && !obj_state_file(&ctx.home).exists() {
        let prefix = ctx.prefix()?;
        let p = probe_target(ctx.store.as_ref(), &prefix, &ctx.home, &ctx.cfg).await?;
        if p.kind == "reject" {
            return Err(format!("OBJ_TARGET_REJECTED: {}", p.message));
        }
    }
    let state = prepare_state(&ctx.home, &ctx.cfg, reset)?;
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
    Ok(report)
}

/// **压缩**（M7：折叠老段 → 写快照）
pub async fn run_compact(ctx: &ObjContext) -> Result<CompactReport, String> {
    let prefix = ctx.prefix()?;
    let mut state = prepare_state(&ctx.home, &ctx.cfg, false)?;
    let rep = maintain::compact(ctx.store.as_ref(), &prefix, &mut state).await?;
    save_obj_state(&ctx.home, &state)?;
    Ok(rep)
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

    /// **凭据条目名与旧引擎不撞**：两代引擎的「prefix 段」不同 ⇒ 哈希不同。
    #[test]
    fn test_credential_user_is_distinct_from_old_engine() {
        let c = cfg();
        let new = obj_credential_user(&c);
        let old = crate::credential::credential_user(&c.endpoint, &c.bucket, "wiznotes");
        assert_ne!(new, old, "两代引擎不得共用同一条钥匙串条目");
        assert_eq!(new.len(), 16);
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
}
