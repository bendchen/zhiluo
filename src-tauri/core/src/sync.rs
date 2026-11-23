//! 云同步编排层（**判据口径 = `docs/版本2.md·第一篇` v1.0 定稿**；实现文档 §26）
//!
//! **v6 的口径（蓝本 = 为知笔记实测同步模型）**：
//! **版本号只在"上行提交"时由唯一铸版者铸造；本地改动只置"脏闩"，绝不铸版。**
//! 上不上行看闩、下不下行看水位。三种量，再无第四种：
//! - **闩** `note.dirty_info` / `dirty_data`、`attachment.dirty`、墓碑 `synced_revision=0`
//!   → 决定**上行传谁**；写侧置、提交点/下行清。
//! - **水位** `meta.revision`（清单版本，只在提交点推进）+ `meta.{document,attachment,deleted}_watermark`
//!   + 每对象的 `synced_revision` → 决定**下行拉谁**。
//! - **内容指纹** `exported_md5` → 冲突判定与"内容是否已相同"。
//!
//! **判据禁读 `note.revision`**（v3 的行级计数器，v6 起降级为仅 UI）：它是唯一"两边各写各的"
//! 计数器，拿它当判据就是 D 轮两处真 bug（U5 清单级 rev、U4 按篇 rev）的原形 ——
//! 当时本地每写一次就把计数器顶高一格 ⇒ "本地改过一版"会被顶成"与远端持平" ⇒ 判据恒假。
//!
//! **两处有意偏离为知**（§4.7；为知有服务器仲裁者，我方没有）：
//! - **留档而不丢弃**：冲突中被淘汰的那一版旁置 `_conflicts/`，30 天后由启动任务 GC。
//! - **reader 冲突时远端胜出**：为知的客户端是对称的（谁提交谁赢），我方定义了只读端，
//!   它那一版**永远上不去** ⇒ 下载覆盖本地（2026-09-19 用户裁定），本地版旁置留档。
//!
//! 其它职责：
//! - 首次初始化按角色分流（§8.3）：写入端 = 全量上行（清单最后传）；只读端 = 拉清单 →
//!   原子替换 → 差量下行 → 建库索引；
//! - `_trash/` 与 `_conflicts/` GC、启动任务（§6.3/§6.4/§7 第 5 条）。
//!
//! **D0 口径**（导出只产 native，2026-09-17 全局约束）：
//! 导出格式只有 `native` 一种（源 zip 逐字节拷贝，无损），因此本模块**没有模式分支，
//! 也没有历史格式的兼容分支**：对象键里的 `native/` 段只是冻结的协议字面量（[`KEY_NATIVE`]），
//! 与「格式可选」无关；清单的 `export_mode` 是格式标识，仅用于导出复用判定。
//!
//! 硬约束（写死，见设计稿 §6.3）：
//! - 上传**流式**（N11a，禁止整块缓冲；下载对象 ≤ 41.6 MB 暂用整读，见 [`SYNC_DOWNLOAD_NOTE`]）；
//! - `manifest.db` **必须是本轮最后一个 PUT**（§5.3：提交点/事务边界）；
//! - 进程内 `AtomicBool` + 跨进程 `.sync.lock` 文件锁防重入（N4）；
//! - 同步状态写 `~/.zhiluo/sync-state.json` 侧车文件（**不写进 manifest**——
//!   设计稿原写 meta.last_sync_at 会让本地清单与远端清单产生无意义漂移，实现时改为侧车）。
//! - **提交点失败必须回滚本地铸版**（见 `sync_up` 步骤 4）：本地"以为已发布"而云端没有，
//!   闩又已清零 ⇒ 这些改动会**永远不再上传**。回滚手段是"预存铸版前的清单字节并写回"。

use std::collections::HashMap;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;
use std::time::SystemTime;

use futures::stream;
use futures::StreamExt;
use md5::{Digest, Md5};
use rusqlite::Connection;
use serde::Serialize;

use crate::config::{SyncSettings, ROLE_READER};
use crate::manifest;
use crate::store::{
    ConditionalPut, ObjectStore, Precondition, S3Config, S3Store, ERR_PRECONDITION_UNSUPPORTED,
};

/// `_trash/` 保留期（§6.4，做成常量便于测试注入）
pub const TRASH_RETENTION_DAYS: u64 = 30;

/// `_conflicts/` 保留期（v6，`docs/版本2.md·第一篇` §7 第 5 条）：与 `_trash/` 同为 30 天。
/// 挂启动任务，每次启动扫一遍删超期留档。**窗口的意义**：留档是"被淘汰那一版"的唯一副本，
/// 在云端 LWW 裁决（§11）建成前，它是唯一的安全网。
pub const CONFLICT_RETENTION_DAYS: u64 = 30;

/// 单附件上限（Q13 约束：100 MB，N11d）。超限**照常上传**（单段 PUT 可到 5 GiB），
/// 仅计数进 `SyncReport.oversized` 并写日志——同步正确性不依赖该上限成立
pub const MAX_ATTACHMENT_BYTES: i64 = 100 * 1024 * 1024;

/// 下载侧内存说明（v1 取舍）：`ObjectStore::get` 整读对象。最大对象 41,627,325 B
/// （设计稿 D9），4 并发下瞬时可到 ~170 MB，可接受；后续如需压内存给 trait 加
/// `get_to_file`（rust-s3 有 `response_data_to_writer` 流式落盘接口）。
pub const SYNC_DOWNLOAD_NOTE: &str = "download-v1-uses-buffered-get";

/// 云端对象键的格式段：`{prefix}/native/notes/{GUID}`、`{prefix}/native/attachments/...`。
///
/// 这是**冻结的协议字面量**——键即协议，改动它会改变全部对象路径；它的存在**不代表**
/// 「格式可选」（D0 后只产 native，代码里没有任何按格式分支的逻辑）。
pub const KEY_NATIVE: &str = "native";

/// 冲突留存的库内保留目录（§3.1）：顶层 `_` 前缀 = 系统保留区，浏览侧不显示、
/// 自检孤儿扫描豁免、**不进清单也不进索引**（只读端不会读到它）。
pub const CONFLICT_DIR: &str = "_conflicts";

/// **D2**：风险篇的**对象级**条件覆盖未命中（`If-Match` 412）。
///
/// 与「清单级 412」是两回事，必须分开：清单级未命中 ⇒ 回滚铸版、整轮中止/重试；
/// 对象级未命中 ⇒ **只这一篇**本轮不上行（闩保持），其余篇照常提交。
/// 单独用前缀是为了让结果收口处能把它与「真的传失败」区分开并给固定措辞。
pub const ERR_OBJECT_PRECONDITION_FAILED: &str = "SYNC_OBJECT_PRECONDITION_FAILED";

/// **v6 废止**：只读端护栏的基线（`meta.reader_base_revision`）。
///
/// 旧口径下只读端"本地脏则拒绝下行"，需要一个**不会被本地写动作碰到**的基线来回答
/// "自上次下行后库被写过吗"。v6 改了两件事，这个键就失去存在理由：
/// ① "本地改过没"改读**脏闩**（布尔量，写侧置 —— 天生不会被写动作推高，不需要基线）；
/// ② 只读端**不再阻断**下行（2026-09-19 用户裁定：本地只读、云端改了就直接下载更新）。
///
/// 保留常量只为**文档可比对**（升级前写下的老库键会残留，代码不再读它）；
/// `docs/版本2.md·第一篇` §8 作废清单第 1 条。
#[deprecated(note = "v6 废止：改用脏闩，且只读端不再阻断下行（见 docs/版本2.md·第一篇 §4.4/§8）")]
pub const READER_BASE_REV: &str = "reader_base_revision";

/// 被淘汰对象在库内的留存相对路径（**目录形态**，v7 §6.5）：`_conflicts/{guid}_{revision}/`。
///
/// 带 revision 而非时间戳：revision 是**铸造号**（内容版本），同一篇被覆盖两次会得到两个
/// 不同目录（多次冲突都留得下），而时间戳在同一毫秒内会互相覆盖。
///
/// `rev` 的**归属随角色走**（§4.7）：
/// - `writer` 冲突 → 本地胜出，留档的是**远端那一版** ⇒ `rev` = 远端 `synced_revision`；
/// - `reader` 冲突 → 远端胜出，留档的是**本地那一版** ⇒ 用 [`conflict_rel_path_local`]，
///   加 `_local` 后缀区分（两者同篇同号时会撞名）。
pub fn conflict_rel_path(guid: &str, remote_revision: i64) -> String {
    let g = guid.trim_matches(['{', '}']);
    format!("{CONFLICT_DIR}/{g}_{remote_revision}")
}

/// reader 冲突留档：被覆盖的**本地版**（加 `_local` 后缀，与远端版留档区分）。
pub fn conflict_rel_path_local(guid: &str, local_revision: i64) -> String {
    let g = guid.trim_matches(['{', '}']);
    format!("{CONFLICT_DIR}/{g}_{local_revision}_local")
}

// ---------------------------------------------------------------- 报告与进度

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SyncFailure {
    pub key: String,
    pub reason: String,
    pub retryable: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SyncReport {
    pub direction: String, // "up" | "down" | "none"
    pub uploaded: usize,
    pub uploaded_bytes: u64,
    pub downloaded: usize,
    pub downloaded_bytes: u64,
    /// 元数据一致 → 跳过（对象级续传命中）
    #[serde(default)]
    pub skipped: usize,
    /// U5 / v6：冲突中被淘汰那一版**旁置到 `_conflicts/`** 的篇数。
    /// `writer` 上行时 = 被本地顶掉的远端版；`reader` 下行时 = 被远端顶掉的本地版。
    #[serde(default)]
    pub conflicts: usize,
    /// v6：只读端下行**覆盖掉的本地脏**篇数（不阻断，只留痕；本地版已旁置 `_conflicts/*_local.zip`）。
    /// 与 `conflicts` 的关系：`conflicts` 是"总共旁置了几份"，这个是"其中因**只读端被改过**而产生的"。
    #[serde(default)]
    pub overwrote_dirty: usize,
    /// 移入 _trash 的篇数
    #[serde(default)]
    pub trashed: usize,
    /// tier=0（db-missing）等无文件可传的附件计数（N11d）
    #[serde(default)]
    pub oversized: usize,
    /// **LWW D4**：本轮因「提交未命中」而**下行对齐后重试**的次数（0 = 一次命中）。
    /// 只用于可观察性，不参与任何判据。
    #[serde(default)]
    pub retried: usize,
    /// **v7**：本轮**提交成功并顶掉远端清单行**的篇数（§12.1）。
    /// `> 0` ⇒ 前端必须顶栏提示「副本在 `_conflicts/`」（2026-10-17 裁定）。
    /// 附件下行**不计入**（附件不旁置，见 `sync_down` 的 D5）。
    #[serde(default)]
    pub overwritten_remote: usize,
    // ——— §12.1 可观察性（只用于诊断，不参与任何判据）———
    /// 本轮实际上传的**笔记文件**对象数（不含清单/附件）
    #[serde(default)]
    pub files_uploaded: usize,
    /// 本轮实际下载的**笔记文件**对象数（不含清单/附件）
    #[serde(default)]
    pub files_downloaded: usize,
    /// 内容未变而复用快照的文件数：上行 = 零上传复用；下行 = 本地已同内容、零下载
    #[serde(default)]
    pub snapshots_reused: usize,
    /// 两级检测中**重算 md5** 的文件数（诊断 mtime 预筛效果）
    #[serde(default)]
    pub files_rehashed: usize,
    /// 命中 stat 缓存、**未读盘**的文件数
    #[serde(default)]
    pub stat_cache_hits: usize,
    /// 本轮追加的版本记录数（内容提交的篇数）
    #[serde(default)]
    pub history_written: usize,
    /// 版本记录写入失败数（只告警，不影响提交）
    #[serde(default)]
    pub history_write_failed: usize,
    #[serde(default)]
    pub failures: Vec<SyncFailure>,
    /// **按需下载**：本轮**故意没下**的笔记包数（清单有行、策略要求"只同步数据库"）。
    /// 它**不是失败**，也不是"跳过"（`skipped` 的语义是对象级续传命中）。
    /// 全量模式下恒为 0。
    #[serde(default)]
    pub pending: usize,
    pub manifest_uploaded: bool,
    pub remote_revision: Option<u64>,
    pub local_revision: u64,
    pub elapsed_ms: u128,
}

impl SyncReport {
    fn new(direction: &str) -> Self {
        Self {
            direction: direction.into(),
            uploaded: 0,
            uploaded_bytes: 0,
            downloaded: 0,
            downloaded_bytes: 0,
            skipped: 0,
            conflicts: 0,
            overwrote_dirty: 0,
            trashed: 0,
            oversized: 0,
            retried: 0,
            overwritten_remote: 0,
            files_uploaded: 0,
            files_downloaded: 0,
            snapshots_reused: 0,
            files_rehashed: 0,
            stat_cache_hits: 0,
            history_written: 0,
            history_write_failed: 0,
            failures: Vec::new(),
            pending: 0,
            manifest_uploaded: false,
            remote_revision: None,
            local_revision: 0,
            elapsed_ms: 0,
        }
    }
}

/// 进度回调：`(phase, done, total)`，phase ∈ export/upload/manifest/download/index/trash
pub type ProgressFn = Arc<dyn Fn(&str, usize, usize) + Send + Sync>;

/// 丢弃进度的回调（恢复历史等“调用方不关心进度”的内部下行用）
pub(crate) fn noop_progress() -> ProgressFn {
    Arc::new(|_, _, _| {})
}

// ---------------------------------------------------------------- 重入防护（N4）

static SYNC_RUNNING: AtomicBool = AtomicBool::new(false);

/// 进程内 + 跨进程双重防重入。`None` = 已有同步在跑（调用方直接跳过）。
pub struct SyncGuard {
    lock_file: Option<std::fs::File>,
    lock_path: PathBuf,
}

impl Drop for SyncGuard {
    fn drop(&mut self) {
        SYNC_RUNNING.store(false, Ordering::SeqCst);
        if let Some(f) = &self.lock_file {
            let _ = f.unlock(); // std 1.89+ File::unlock
        }
        let _ = std::fs::remove_file(&self.lock_path);
    }
}

/// `Ok(None)` = 正忙；`Err` = 锁文件操作失败（不视为致命，仅降级为无跨进程锁）
pub fn try_acquire(local_root: &Path) -> Result<Option<SyncGuard>, String> {
    if SYNC_RUNNING.swap(true, Ordering::SeqCst) {
        return Ok(None);
    }
    std::fs::create_dir_all(local_root).map_err(|e| e.to_string())?;
    let path = local_root.join(".sync.lock");
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| e.to_string())?;
    let lock_file = match f.try_lock() {
        Ok(()) => Some(f),
        Err(std::fs::TryLockError::WouldBlock) => {
            // 真·有人持锁：回滚进程内标记，跳过本轮（原行为不变）
            SYNC_RUNNING.store(false, Ordering::SeqCst);
            return Ok(None);
        }
        Err(std::fs::TryLockError::Error(e)) => {
            // OHOS 等平台可能返回 Unsupported：拿不到文件锁 ≠ 有人在同步。
            // 降级为「无跨进程锁」继续，进程内 SYNC_RUNNING 仍是防重入闸；
            // 留一行日志，避免「一按同步就没反应且无痕」（定稿 R6 / C4）。
            crate::util::append_sync_log(&format!(
                "SYNC_LOCK_UNSUPPORTED: 文件锁不可用（{e}），本轮不持跨进程锁继续"
            ));
            None
        }
    };
    Ok(Some(SyncGuard {
        lock_file,
        lock_path: path,
    }))
}

// ---------------------------------------------------------------- 存储工厂

pub fn s3_store_of(cfg: &SyncSettings, secret: &str) -> Result<S3Store, String> {
    let s3cfg = S3Config {
        endpoint: cfg.endpoint.clone(),
        bucket: cfg.bucket.clone(),
        region: cfg.region.clone(),
        path_style: cfg.path_style,
        access_key: cfg.access_key_id.clone(),
        secret_key: secret.to_string(),
    };
    S3Store::new(&s3cfg)
}

/// 上行端标识（审计用；机器名哈希，不落原文）
fn machine_tag() -> String {
    let host = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_default();
    let mut h = Md5::new();
    h.update(host.as_bytes());
    let s = format!("{:x}", h.finalize());
    s[..12].to_string()
}

/// 云端 notes/{GUID} 的 GUID 形态：与源 zip 同名（**含花括号**，设计稿 §5.1）
fn braced(guid: &str) -> String {
    if guid.starts_with('{') {
        guid.to_string()
    } else {
        format!("{{{guid}}}")
    }
}

// ---------------------------------------------------------------- 上行（写入端）

/// 远端清单必须是 v7（一篇 = 一个目录；§11.8）。
///
/// v6 及更早的清单里没有 `note_file`，`note.exported_path` 指的是 zip —— 本版**不做兼容读取**，
/// 否则会当成“没有文件表”而静默走错分支。判定兼容的两种形态：
/// ① `schema_version == 7`；② 老清单没写 `schema_version` 但已有 `note_file` 表（同一结构）。
fn ensure_remote_schema(conn: &Connection) -> Result<(), String> {
    let ver = manifest::get_meta(conn, "schema_version")?.unwrap_or_default();
    if ver == manifest::SCHEMA_VERSION {
        return Ok(());
    }
    if ver.is_empty() && manifest::table_exists(conn, "note_file") {
        return Ok(());
    }
    Err(format!(
        "SYNC_REMOTE_SCHEMA_UNSUPPORTED: 远端清单 schema_version={}（本版只支持 {}）——\
         v7 把「一篇 = 一个 zip」改成「一篇 = 一个目录」，云端不兼容。\
         请在写入端重建云端基线（cloud-init writer）后，其他端重新初始化。",
        if ver.is_empty() { "缺失" } else { ver.as_str() },
        manifest::SCHEMA_VERSION
    ))
}

/// 远端清单快照：只装判据真正需要的两样 —— 清单整体 `revision`（水位）与每篇的
/// `(synced_revision, exported_md5)`。
///
/// **v6 起装的是 `synced_revision` 而不是行级 `revision`**：前者是"这篇最后一次进云端的
/// 铸造号"，只用于**冲突副本定名**与**水位重算**，不作判据；后者已降级为本地计数器，
/// 远端值毫无意义（两边各写各的）。
struct RemoteManifest {
    revision: u64,
    notes: HashMap<String, (i64, String)>,
    /// v7（§6.2）：远端每篇的**文件表** —— 文件级 diff 的唯一依据（权威视图是清单，
    /// 不是云端 `s{...}` 目录本身；一个逻辑快照可能横跨多个物理目录）
    files: HashMap<String, Vec<manifest::NoteFile>>,
    /// 远端清单对象的 **ETag**（`head` 拿到）—— 条件 PUT `If-Match` 的基准（§7.1）
    etag: Option<String>,
}

/// 取远端清单快照（远端尚无清单 → `None`）。
///
/// 下载物落**机器自管区**（`wiz_home()` 下的暂存目录）而**不是库内**：R8 要求 `~/.zhiluo`
/// 与库根严格分离（派生物不入库、不随库上云），而"远端清单长什么样"正是典型派生物。
///
/// 暂存目录按**库根 + 进程**唯一（[`crate::config::sync_stash_dir`]，与 `sync_down` 的护栏同一
/// 口径），用完即删。**不得写死一个共用路径**：同进程里两个库并发上行会互相读到对方的远端
/// 清单，症状是冲突检测静默失效（读到的清单里没有本篇）——并行跑的测试立刻就会踩到。
async fn fetch_remote_manifest(
    store: &dyn ObjectStore,
    cfg: &SyncSettings,
    root: &Path,
) -> Result<Option<RemoteManifest>, String> {
    let key = cfg.cloud_key("manifest.db");
    let Some(head) = store.head(&key).await? else {
        return Ok(None);
    };
    let revision = head
        .meta("revision")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let bytes = store.get(&key).await?;
    let dir = crate::config::sync_stash_dir(root);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::write(dir.join(manifest::MANIFEST_NAME), &bytes).map_err(|e| e.to_string())?;
    let conn = manifest::open_readonly(&dir)?;
    ensure_remote_schema(&conn)?;
    let revs = manifest::load_note_synced_revisions(&conn)?;
    let notes = manifest::load_notes(&conn)?
        .into_iter()
        .map(|(g, n)| {
            let r = revs.get(&g).copied().unwrap_or(0);
            (g, (r, n.exported_md5))
        })
        .collect();
    let files = manifest::load_note_files(&conn)?;
    drop(conn);
    let _ = std::fs::remove_dir_all(&dir); // 暂存只为本段服务，读完即清
    Ok(Some(RemoteManifest {
        revision,
        notes,
        files,
        etag: head.e_tag,
    }))
}

/// 写临时文件 + `rename`（库内不留半截文件，与 §4.2 写路径三律同构）。
fn write_atomic(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(p) = dest.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let tmp = dest.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, dest).map_err(|e| e.to_string())
}

/// 远端文件表 → 目录摘要（与 [`manifest::note_digest`] 同口径）。
///
/// 用途只有一个：判断"这一篇的**内容**是否真的变了"，决定要不要写版本记录（§5.4：
/// 仅改名/移动、摘要不变的提交**不产生**版本记录）。远端没这篇（首次上行）⇒ 空表摘要，
/// 与任何真实摘要都不同，且 `dirty_data=1` 必然成立。
fn remote_files_digest(files: &HashMap<String, manifest::NoteFile>) -> String {
    let v: Vec<manifest::NoteFile> = files.values().cloned().collect();
    manifest::note_digest(&v)
}

/// 笔记文件的 `Content-Type`（§5.1：正文 `text/markdown`，资源沿用 `zipserve::content_type`）。
fn note_file_ct(rel: &str) -> Option<&'static str> {
    if rel == manifest::NOTE_BODY {
        Some("text/markdown; charset=utf-8")
    } else {
        Some(crate::zipserve::content_type(rel))
    }
}

/// 笔记目录改名的**唯一口径**（§7.4）：建父目录 → 同盘 `rename`（零 GET、零复制）。
///
/// 目标已存在 ⇒ `SYNC_PATH_CONFLICT`（**绝不覆盖**，等人工处理）；
/// 跨设备等 `rename` 失败原样报错（不静默降级为复制 —— 复制会多出一份且不原子）。
fn rename_note_dir(from: &Path, to: &Path) -> Result<(), String> {
    if to.exists() {
        return Err(format!(
            "SYNC_PATH_CONFLICT: 目标落点已存在 {}（本轮不搬移）",
            to.display()
        ));
    }
    if let Some(p) = to.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("CREATE_DIR_FAILED: {e}"))?;
    }
    std::fs::rename(from, to).map_err(|e| format!("SYNC_RENAME_FAILED: {e}"))
}

/// 递归复制目录树 —— 只用于冲突留档（`_conflicts/`），不跟随符号链接。
fn copy_dir_tree(from: &Path, to: &Path) -> Result<usize, String> {
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    let mut n = 0usize;
    for e in std::fs::read_dir(from).map_err(|e| e.to_string())?.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        let dest = to.join(e.file_name());
        if ft.is_dir() {
            n += copy_dir_tree(&e.path(), &dest)?;
        } else if ft.is_file() {
            std::fs::copy(e.path(), &dest).map_err(|e| e.to_string())?;
            n += 1;
        }
    }
    Ok(n)
}

/// **LWW D1：提交循环（唯一对外入口）** —— `STALE` / `412` 不再直接失败，而是
/// 「下行对齐 → 重判 → 重提交（≤3 次）」；其余错误一律不重试。
///
/// 为什么「对齐」就够：`sync_down` 会把 `meta.revision` 对齐到远端号（且**不铸版**），
/// 本地未提交的改动由「writer 本地脏且分歧 ⇒ 不下载、旁置远端」保住。真云 e2e 里
/// 「C 下行对齐 → C 上行 rev3」就是这条路径，本函数只是把两步合成一步。
///
/// 三次都不中 ⇒ `SYNC_MANIFEST_CONFLICT_RETRY_EXHAUSTED`，**所有闩保持、云端零改动**。
/// 不引入后台无限重试：重试是「提交点抢不到」的局部补救，不是网络故障的自愈机制。
pub async fn sync_up(
    store: &dyn ObjectStore,
    cfg: &SyncSettings,
    root: &Path,
    progress: ProgressFn,
) -> Result<SyncReport, String> {
    const MAX_ATTEMPTS: usize = 3;
    ensure_conflict_strategy(cfg)?;
    let mut last_err = String::new();
    let mut retried = 0usize;
    for attempt in 1..=MAX_ATTEMPTS {
        match sync_up_once(store, cfg, root, progress.clone()).await {
            Ok(mut rep) => {
                rep.retried = retried;
                return Ok(rep);
            }
            Err(e) if is_retriable_submit_error(&e) => {
                last_err = e;
                if attempt == MAX_ATTEMPTS {
                    break;
                }
                retried += 1;
                crate::util::append_sync_log(&format!(
                    "提交未命中，下行对齐后重试（第 {attempt}/{MAX_ATTEMPTS} 次）：{last_err}"
                ));
                if let Err(de) = sync_down(store, cfg, root, progress.clone()).await {
                    // 对齐都做不到就别空转：下一轮 up 只会撞同一堵墙，还会把真因埋掉
                    return Err(format!(
                        "SYNC_MANIFEST_CONFLICT_RETRY_EXHAUSTED: 提交未命中且下行对齐失败（{de}）——\
                         上一轮错误：{last_err}；本轮**云端未改动**，闩保持，可稍后重试"
                    ));
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(format!(
        "SYNC_MANIFEST_CONFLICT_RETRY_EXHAUSTED: 连续 {MAX_ATTEMPTS} 次提交未命中（{last_err}）——\
         本轮**云端未改动**，所有闩保持置位，下次同步会重试"
    ))
}

/// §8.6：v7 只实现 `copy`（篇级 LWW + 冲突副本）。
///
/// `merge`（Markdown 三方合并）是 v8 能力；读到该值时**显式拒绝，不静默回退** ——
/// 用户选了合并就意味着不能接受“整篇被覆盖”，悄悄按 `copy` 跑会把预期变成另一件事。
fn ensure_conflict_strategy(cfg: &SyncSettings) -> Result<(), String> {
    if crate::config::canonical_conflict_strategy(&cfg.conflict_strategy)
        == crate::config::CONFLICT_MERGE
    {
        return Err(
            "CONFLICT_STRATEGY_UNSUPPORTED: 冲突策略 `merge`（Markdown 三方合并）在 v7 尚未实现——\
             请在设置里改回 `copy`（篇级 LWW + 冲突副本）"
                .into(),
        );
    }
    Ok(())
}

/// D1 的可重试错误：**只有「提交点没抢到」这两类**。
/// 凭据 / 网络 / IO / 清单损坏一律不重试 —— 重试只会把同一个故障放大三倍、并延迟报错。
fn is_retriable_submit_error(e: &str) -> bool {
    e.contains("SYNC_MANIFEST_STALE") || e.contains("SYNC_MANIFEST_CONFLICT")
}

/// 上行（**U2 后：没有"先重新导出"这一级**）。
///
/// 这是 D1 的**内层**：一次提交尝试。对外请用 [`sync_up`]（带对齐重试）。
/// 拆成内层是刻意的 —— 「412 回滚铸版」「STALE 拦下」这两个承重单测断言的是**内层**行为，
/// 拆开才能让它们继续有效（否则只能整组重写成"外层最终成功"，回滚分支会失去唯一承重点）。
///
/// `root` = 库根（调用方传 `crate::config::Settings::sync_root()`）。
/// 库本身就是导出结果，故这里**直接扫库**组上传任务：这既是净简化，也是正确性要求 ——
/// 旧的 `reexport_if_needed` 走的是 native `export_folder_zips`，在 md 库上会把 native 包
/// 从源倒进库根，形态混杂且覆盖 md 包。
///
/// **v6 判据（第一篇 §4.2）**：
/// 1. 待上行集合 **只看闩**（`dirty_*` + 未发布墓碑），不比 md5、不比 revision；
/// 2. 集合为空 ⇒ **不铸版、不提交**（空跑不得推进版本号，否则单调性会掺进空转噪声）；
/// 3. 铸版 `new_rev = meta.revision + 1`，与"清闩 + 记 `synced_revision` + 推水位"同处一个事务；
/// 4. **清单最后传**（提交点）；**PUT 失败必须回滚本地铸版** —— 否则"本地以为已发布"而云端
///    并没有，闩又已清零 ⇒ 这些改动会**永远不再上传**（静默丢数据）。回滚 = 把铸版前的清单
///    字节写回，一步到位（比逐行反演闩状态更可靠，也顺带覆盖"半途出错"的情况）。
/// 5. **提交前两道闸**（§7.1）：① 本地判据 `SYNC_MANIFEST_STALE`（本端基线是否已落后于远端）；
///    ② 条件 PUT `If-Match` / `If-None-Match: *`（读—写窗口内是否有人插队；未命中 → 回滚铸版）。
/// 6. **D2：风险篇的对象级条件覆盖** —— 对象上传发生在清单 PUT 之前，清单级条件 PUT 挡不住
///    「对象已被我覆盖、清单才 412」这个窗口，故风险篇要先旁置远端版、再带 `If-Match` 上传。
async fn sync_up_once(
    store: &dyn ObjectStore,
    cfg: &SyncSettings,
    root: &Path,
    progress: ProgressFn,
) -> Result<SyncReport, String> {
    let t0 = Instant::now();
    let manifest_file = manifest::manifest_path(root);
    if !manifest_file.exists() {
        return Err(
            "SYNC_NO_MANIFEST: 库清单 export.db 缺失 —— 同步根即库根，请先建立笔记库\
             （从为知笔记导入，或把已有导出根设为数据目录）"
                .into(),
        );
    }
    let mut report = SyncReport::new("up");

    let conn = manifest::open_and_migrate(root)?;
    let notes = manifest::load_notes(&conn)?;
    // 本端手上每篇的**铸造号**（`synced_revision`）= "这一版是从云端的哪一号来的"。
    // 冲突判定要拿它当"我基于的是哪一版"（见下方 `diverged` 的第三个条件）——
    // 它与"闩"是两样量（闩 = 改没改过，铸造号 = 基于哪一版），故单独取。
    let local_srevs = manifest::load_note_synced_revisions(&conn)?;
    report.local_revision = manifest::current_revision(&conn);

    // ——— 步骤 1：待上行集合 —— 只看闩（§4.2 第 1 步）———
    let unsynced: HashSet<String> = manifest::load_unsynced_note_guids(&conn)?;
    let unpublished_tombs: Vec<String> = manifest::load_unpublished_tombstone_guids(&conn)?;
    if !unsynced.is_empty() || !unpublished_tombs.is_empty() {
        let detail = manifest::load_unsynced_note_detail(&conn)?;
        let info_only = detail.iter().filter(|(_, i, d)| *i && !*d).count();
        crate::util::append_sync_log(&format!(
            "上行差量（闩驱动）：待上行 {} 篇（其中仅元信息脏 {} 篇 ⇒ 零对象上传、只重传清单）、\
             未发布墓碑 {} 条",
            unsynced.len(),
            info_only,
            unpublished_tombs.len()
        ));
    }

    // ——— 冲突留档（writer 侧：**本地胜出**，把将被顶掉的"远端那一版"先取回旁置）———
    //
    // 判据 = 「**本地脏** ∧ 远端 md5 与本地上次发布的那一版分歧
    //        ∧ **远端 `synced_revision` > 本端 `synced_revision`**」。
    //
    // 为什么不再用"清单级/行级 revision 谁大"（D 轮旧口径）：`note.revision` 是两边各写各的
    // 计数器，"谁大"只反映"谁多改了一版"，与"谁改过"无关 —— U5 就栽在这里（两端都从 meta=4
    // 改到 5，远端也是 5 ⇒ 清单级判据对"双写"恒为假）。
    //
    // 第三个条件的来由（= §4.2 第 4 步「条件 PUT `If-Match`」在**提交前**的本地等价物）：
    // 单写者连续改同一篇时，"远端 md5" 就是**本端自己上次发上去的那一版** —— 只看
    // 「本地脏 ∧ md5 分歧」会把每一次后继编辑都判成冲突、把自己的旧版一份份塞进 `_conflicts/`，
    // 真冲突被噪声淹没。`远端 synced_revision > 本端 synced_revision` 恰好回答
    // "远端这一版**不是本端发上去的**吗"：是 ⇒ 别人写过 ⇒ 真冲突；否 ⇒ 只是本端改动的后继。
    // （`local_srevs` 只在提交点被 `mark_notes_synced` 推进，故本端发出去的号必然 ≈ 本端手上的号。）
    // 附件行（步骤 2 组任务要用；这里提前读一份，只为判"本轮到底有没有东西要提交"）
    let atts = manifest::load_attachments(&conn)?;
    // **按需下载**：本机可能根本没拉过附件 ⇒ "附件行在、本地文件不在"是常态，
    // 既不能算失败（下面跳过），也不能当作"本轮有附件要提交"（否则每轮都白跑一次远端清单）。
    let on_demand = cfg.notes_on_demand();
    let has_att_rows = !on_demand && atts.iter().any(|a| a.tier != 0);
    let remote = if unsynced.is_empty() && unpublished_tombs.is_empty() && !has_att_rows {
        // 笔记无闩、墓碑无未发布、附件无实体行 ⇒ 本轮**不铸版不提交** ⇒ 一次网络都不打
        None
    } else {
        fetch_remote_manifest(store, cfg, root).await?
    };
    report.remote_revision = remote.as_ref().map(|r| r.revision);

    // ——— 提交前置判据（§7.1 的**本地半边**）：本端清单是否仍然基于远端那一版？———
    //
    // 为什么不可省：清单 PUT 是**整份**写。若本端清单已落后于远端（第二写入端，或本端从旧备份
    // 恢复），PUT 上去不只覆盖自己该改的那几篇，还会把**远端其他行一并写回旧值**；而对象字节
    // 不会跟着回退 ⇒ 远端「清单行 ≠ 对象字节」的**永久脱节**（E 两轮闭环 §9b/§9c 实测：新机器
    // 一下行就 `verify-library --deep` 报「体积不符」，再同步也不自愈）。
    // 条件 PUT 挡的是"读—写窗口内的并发"，挡不住"本端基线本身就旧"，故这条判据必须单独存在。
    //
    // 只在 `meta.revision > 0`（已有基线）时判：`== 0` 是 `cloud-init writer` 的建库语义
    // （本端尚未与云端建立基线，本就以本端为准全量上行），不在射程内。
    // 远端 revision **小于**本端是允许的 —— 上一轮有人把远端写回退过，本端上行正好纠正回来。
    if let Some(rm) = &remote {
        let local_rev = manifest::current_revision(&conn);
        if local_rev > 0 && rm.revision > local_rev {
            return Err(format!(
                "SYNC_MANIFEST_STALE: 远端清单 revision（{}）> 本端基线（{}）——\
                 本端清单已落后，整份上行会把远端其他行写回旧值（**已在提交前拦下，云端未改动**）。\
                 请先下行对齐（`cloud-sync down`）再上行；若确认本端才是对的，\
                 请显式以本端重建云端基线（`cloud-init writer`）。",
                rm.revision, local_rev
            ));
        }
    }

    // ——— D2 消解（§5.3）：v7 远端对象**不可变**，我方上传永远写新 key（`s{摘要}/…`），
    // 对方写的快照对象不会被我方覆盖 ⇒ **不需要**对象级 `If-Match`、不需要对象级 412 处理。
    // 但「不静默丢数据」仍要靠冲突留档：writer 本地胜出时，把**远端那一版**按**远端文件表**
    // 拼进 `_conflicts/{guid}_{rrev}/`（相同 md5 的文件直接从本地拷贝，不重复 GET）。
    // **v7 `overwritten_remote` 口径**（§12.1）：提交成功后，被本端顶掉的**远端清单行**篇数。
    // 不再是「对象级条件覆盖成功数」—— 对象已不可变，顶掉的只有清单行。
    let mut overwritten_remote = 0usize;
    if let Some(rm) = &remote {
        let mut diverged: Vec<(String, i64)> = Vec::new();
        for (g, n) in &notes {
            if !unsynced.contains(g) {
                continue; // 本地没改过 ⇒ 上行不会顶掉任何东西
            }
            let Some((rrev, rmd5)) = rm.notes.get(g) else {
                continue; // 远端没有这一篇 ⇒ 我们是新增，不存在"覆盖远端"
            };
            let lrev = local_srevs.get(g).copied().unwrap_or(0);
            if *rrev > lrev && rmd5 != &n.exported_md5 {
                diverged.push((g.clone(), *rrev));
            }
        }
        overwritten_remote = diverged.len();
        if !diverged.is_empty() {
            crate::util::append_sync_log(&format!(
                "冲突篇 {} 篇（本地脏 ∧ 摘要分歧 ∧ 远端 srev > 本端）：先旁置远端版，再提交本端修订",
                diverged.len()
            ));
        }
        for (guid, rrev) in &diverged {
            let dest_dir = root.join(conflict_rel_path(guid, *rrev));
            let rfiles = rm.files.get(guid).cloned().unwrap_or_default();
            if rfiles.is_empty() {
                // 远端清单没文件表（v6 遗留清单）⇒ 无法拼装，记一笔不阻断
                report.failures.push(SyncFailure {
                    key: conflict_rel_path(guid, *rrev),
                    reason: "远端文件表缺失，冲突副本无法拼装（不影响本次提交）".into(),
                    retryable: false,
                });
                continue;
            }
            let local_dir = notes.get(guid).map(|n| root.join(&n.exported_path));
            let mut copied = 0usize;
            let mut failed = false;
            for f in &rfiles {
                let Some(snap) = f.snapshot.as_deref() else {
                    failed = true;
                    break;
                };
                let dest = dest_dir.join(&f.rel_path);
                // 本地已有同内容 → 直接拷贝（不重复 GET）
                let mut done = false;
                if let Some(ld) = &local_dir {
                    let lp = ld.join(&f.rel_path);
                    if manifest::md5_file(&lp).ok().as_deref() == Some(f.md5.as_str()) {
                        if let Ok(b) = std::fs::read(&lp) {
                            done = write_atomic(&dest, &b).is_ok();
                        }
                    }
                }
                if done {
                    copied += 1;
                    continue;
                }
                let key = cfg.cloud_key(&format!(
                    "{KEY_NATIVE}/notes/{}/s{}/{}",
                    braced(guid),
                    snap,
                    f.rel_path
                ));
                match store.get(&key).await {
                    Ok(b) => match write_atomic(&dest, &b) {
                        Ok(()) => copied += 1,
                        Err(e) => {
                            report.failures.push(SyncFailure {
                                key,
                                reason: format!("冲突副本落盘失败: {e}"),
                                retryable: true,
                            });
                            failed = true;
                            break;
                        }
                    },
                    Err(e) => {
                        report.failures.push(SyncFailure {
                            key,
                            reason: format!("冲突副本下载失败: {e}"),
                            retryable: true,
                        });
                        failed = true;
                        break;
                    }
                }
            }
            if copied > 0 {
                report.conflicts += 1;
            }
            if failed {
                crate::util::append_sync_log(&format!(
                    "冲突篇 {guid} 的远端版旁置不完整（{copied}/{} 个文件）—— v7 对象不可变，\
                     字节仍在云端旧快照里，保留期内可恢复，不阻断本次提交",
                    rfiles.len()
                ));
            }
        }
        if report.conflicts > 0 {
            crate::util::append_sync_log(&format!(
                "冲突留档 {} 篇 → {CONFLICT_DIR}/（writer：本地胜出，远端版旁置；\
                 判据：**本地脏 ∧ 摘要分歧 ∧ 远端 srev > 本端**；远端清单 revision {} / 本地 {}）",
                report.conflicts, rm.revision, report.local_revision
            ));
        }
    }

    // ——— 步骤 2：组装上传任务 ———
    // 笔记 = **文件级**（§6.2）；附件 = FR-07.5 整目录差集（行为不变，仍走可变对象 D2）
    #[derive(Clone)]
    enum UpKind {
        /// 笔记文件：`(guid, rel_path)`；成败按**篇**汇总（任一篇失败 ⇒ 整轮不提交）
        NoteFile(String, String),
        /// 附件：`(file_path, 云端相对键)`
        Attachment(String, String),
    }
    struct UpTask {
        key: String,
        path: PathBuf,
        hex_md5: String,
        ct: Option<&'static str>,
        kind: UpKind,
        /// 仅附件：D2 `Some(etag)` ⇒ 以 `If-Match: etag` 覆盖（附件仍是可变对象）
        risk_etag: Option<String>,
        /// 仅笔记文件：上传成功后该行要写的 `snapshot`
        snapshot: Option<String>,
        /// 仅笔记文件：可复用快照 —— 先 `HEAD` 这个 key，命中则**零上传**并沿用该快照
        reuse: Option<(String, String)>,
    }
    /// 一篇的上行计划（提交时把 `files` 写回清单）
    struct NotePlan {
        guid: String,
        exported_path: String,
        files: Vec<manifest::NoteFile>,
        /// 内容是否真的变了（决定是否写版本记录，§5.4）
        data_changed: bool,
    }
    let mut tasks: Vec<UpTask> = Vec::new();
    let mut plans: Vec<NotePlan> = Vec::new();
    // §12.1：组任务阶段就命中的快照复用（远端已有同 md5 文件）
    let mut kept_reused = 0usize;

    // 哪些篇是**内容脏**（只有元信息脏的篇零对象上传，§6.1 步骤 6a）
    let data_dirty: HashSet<String> = manifest::load_unsynced_note_detail(&conn)?
        .into_iter()
        .filter(|(_, _, d)| *d)
        .map(|(g, _, _)| g)
        .collect();

    for g in &unsynced {
        let Some(n) = notes.get(g) else {
            continue; // 闩在而行不在（并发删除）—— 下一轮墓碑会带走它
        };
        let dir = root.join(&n.exported_path);
        let local_files = match manifest::load_note_files_one(&conn, g) {
            Ok(f) if !f.is_empty() => f,
            _ => {
                // 文件表缺失（手工改库 / v6 遗留）：扫目录重建，不入库（提交前统一回写）
                match manifest::scan_note_dir(&dir) {
                    Ok(f) if !f.is_empty() => {
                        // §12.1：这是两级检测的“降级档”——无表可依，逐文件哈希
                        report.files_rehashed += f.len();
                        f
                    }
                    _ => {
                        report.failures.push(SyncFailure {
                            key: format!("{KEY_NATIVE}/notes/{}", braced(g)),
                            reason: format!(
                                "本地文件表为空且目录扫不出文件（{}）—— 本篇本轮不上行",
                                n.exported_path
                            ),
                            retryable: true,
                        });
                        continue;
                    }
                }
            }
        };
        // 快照 id = 目录摘要（§6.3）：同一状态总能得到同一 id，D1 重试天然幂等
        let new_snapshot = manifest::note_digest(&local_files);
        let remote_files: HashMap<String, manifest::NoteFile> = remote
            .as_ref()
            .and_then(|rm| rm.files.get(g).cloned())
            .unwrap_or_default()
            .into_iter()
            .map(|f| (f.rel_path.clone(), f))
            .collect();
        let mut final_files: Vec<manifest::NoteFile> = Vec::with_capacity(local_files.len());
        for f in local_files {
            let kept = remote_files
                .get(&f.rel_path)
                .filter(|rf| rf.md5 == f.md5)
                .and_then(|rf| rf.snapshot.clone());
            if let Some(snap) = kept {
                // `kept`：远端已有同内容对象 ⇒ 沿用远端快照，零上传
                kept_reused += 1;
                final_files.push(manifest::NoteFile {
                    snapshot: Some(snap),
                    ..f
                });
                continue;
            }
            let abs = dir.join(&f.rel_path);
            let total = f.size;
            if total > MAX_ATTACHMENT_BYTES as i64 {
                report.oversized += 1;
            }
            match f.snapshot.clone() {
                // `reusable`（§6.2）：行内快照已是当前内容（历史恢复/回放）—— 先 HEAD，命中零上传
                Some(old_snap) => {
                    let reuse_key = cfg.cloud_key(&format!(
                        "{KEY_NATIVE}/notes/{}/s{}/{}",
                        braced(g),
                        old_snap,
                        f.rel_path
                    ));
                    tasks.push(UpTask {
                        key: cfg.cloud_key(&format!(
                            "{KEY_NATIVE}/notes/{}/s{}/{}",
                            braced(g),
                            new_snapshot,
                            f.rel_path
                        )),
                        path: abs,
                        hex_md5: f.md5.clone(),
                        ct: note_file_ct(&f.rel_path),
                        kind: UpKind::NoteFile(g.clone(), f.rel_path.clone()),
                        risk_etag: None,
                        snapshot: Some(new_snapshot.clone()),
                        reuse: Some((reuse_key, old_snap)),
                    });
                    final_files.push(manifest::NoteFile {
                        snapshot: Some(new_snapshot.clone()),
                        ..f
                    });
                }
                // `changed`：写新快照目录（PUT-If-Absent，永不覆盖）
                None => {
                    tasks.push(UpTask {
                        key: cfg.cloud_key(&format!(
                            "{KEY_NATIVE}/notes/{}/s{}/{}",
                            braced(g),
                            new_snapshot,
                            f.rel_path
                        )),
                        path: abs,
                        hex_md5: f.md5.clone(),
                        ct: note_file_ct(&f.rel_path),
                        kind: UpKind::NoteFile(g.clone(), f.rel_path.clone()),
                        risk_etag: None,
                        snapshot: Some(new_snapshot.clone()),
                        reuse: None,
                    });
                    final_files.push(manifest::NoteFile {
                        snapshot: Some(new_snapshot.clone()),
                        ..f
                    });
                }
            }
        }
        let old_digest = remote_files_digest(&remote_files);
        plans.push(NotePlan {
            guid: g.clone(),
            exported_path: n.exported_path.clone(),
            files: final_files,
            data_changed: data_dirty.contains(g) && old_digest != new_snapshot,
        });
    }

    // 附件（**云端键**分段：Tier1–3 → attachments/；Tier4 → _unlinked_attachments/；
    // 本地落盘见 attach_local_path；tier0 仅元数据跳过）—— `atts` 已在上面读过（判"有无可提交项"用）
    let att_paths: Vec<PathBuf> = atts
        .iter()
        .filter(|a| a.tier != 0)
        .map(|a| attach_local_path(root, &a.file_path))
        .collect();
    // 附件不在清单里带 MD5 → 现算（总量 ~14 MB，spawn_blocking 一次性完成）
    let md5s: HashMap<String, String> = crate::util::spawn_blocking(move || {
        let mut m = HashMap::new();
        for p in att_paths {
            if let Ok(h) = manifest::md5_file(&p) {
                m.insert(p.to_string_lossy().to_string(), h);
            }
        }
        m
    })
    .await
    .map_err(|e| e.to_string())?;
    for a in &atts {
        if a.tier == 0 {
            report.oversized += 1; // N11(d)：无文件可传的元数据行（db-missing），仅计数
            continue;
        }
        if a.size > MAX_ATTACHMENT_BYTES {
            report.oversized += 1;
        }
        let seg = match a.file_path.strip_prefix("attachments/") {
            Some(s) => s.to_string(),
            None => a.file_path.clone(),
        };
        let cloud_rel = if a.tier == 4 {
            format!("{KEY_NATIVE}/_unlinked_attachments/{seg}")
        } else {
            format!("{KEY_NATIVE}/attachments/{seg}")
        };
        let local = attach_local_path(root, &a.file_path);
        let Some(hex) = md5s.get(local.to_string_lossy().as_ref()) else {
            if on_demand {
                // 按需模式：这个附件还没随某篇笔记拉下来 ⇒ 本端"没有它"，不是"丢了它"
                continue;
            }
            report.failures.push(SyncFailure {
                key: cloud_rel,
                reason: format!("本地附件缺失: {}", local.display()),
                retryable: false,
            });
            continue;
        };
        tasks.push(UpTask {
            key: cfg.cloud_key(&cloud_rel),
            path: local,
            hex_md5: hex.clone(),
            ct: None,
            kind: UpKind::Attachment(a.file_path.clone(), cloud_rel),
            risk_etag: None,
            snapshot: None,
            reuse: None,
        });
    }

    // ——— 第二级：注意（并行 D6）———
    let total = tasks.len();
    progress("upload", 0, total);
    let done = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let results = stream::iter(tasks.into_iter().map(|t| {
        let done = done.clone();
        let progress = progress.clone();
        async move {
            // `reusable`（§6.2）：先 HEAD 行内快照的那个 key，命中则**零上传**并沿用旧快照
            if let Some((reuse_key, old_snap)) = &t.reuse {
                match store.head(reuse_key).await {
                    Ok(Some(h)) if h.meta("content-md5") == Some(&t.hex_md5) => {
                        let n = done.fetch_add(1, Ordering::SeqCst) + 1;
                        progress("upload", n, total);
                        return Ok((0u64, t.kind.clone(), Some(old_snap.clone())));
                    }
                    _ => {} // 不在或内容不同 ⇒ 落到新快照重传
                }
            }
            // 对象级续传：同一个 key 已有同内容（D1 重试：上轮已传、本轮清单回滚）
            let skip = match store.head(&t.key).await {
                Ok(Some(h)) => h.meta("content-md5") == Some(&t.hex_md5),
                Ok(None) => false,
                Err(e) => return Err((t.key.clone(), format!("HEAD 失败: {e}"), t.kind.clone())),
            };
            let n = done.fetch_add(1, Ordering::SeqCst) + 1;
            progress("upload", n, total);
            if skip {
                return Ok((0u64, t.kind.clone(), t.snapshot.clone()));
            }
            // 附件仍是**可变对象**：D2 风险附件走对象级条件覆盖
            let rep = match &t.risk_etag {
                Some(etag) => {
                    match store
                        .put_file_if(
                            &t.key,
                            &t.path,
                            &t.hex_md5,
                            t.ct,
                            Precondition::Match(etag),
                            &[],
                        )
                        .await
                    {
                        Ok(ConditionalPut::Written(r)) => r,
                        Ok(ConditionalPut::PreconditionFailed) => {
                            return Err((
                                t.key.clone(),
                                format!(
                                    "{ERR_OBJECT_PRECONDITION_FAILED}: 风险附件在旁置后被他人改写\
                                     （If-Match 未命中），本篇本轮跳过"
                                ),
                                t.kind.clone(),
                            ))
                        }
                        Err(e) if e.starts_with(ERR_PRECONDITION_UNSUPPORTED) => {
                            crate::util::append_sync_log(&format!(
                                "⚠️ 对象级条件写不可用，风险附件退回无条件覆盖（D2 纵深防御失效）: {e}"
                            ));
                            store
                                .put_file(&t.key, &t.path, &t.hex_md5, t.ct, &[])
                                .await
                                .map_err(|e| (t.key.clone(), e, t.kind.clone()))?
                        }
                        Err(e) => return Err((t.key.clone(), e, t.kind.clone())),
                    }
                }
                None => match t.snapshot {
                    // 笔记文件：**PUT-If-Absent**（同一 key 永不覆盖，§5.1）
                    Some(_) => {
                        match store
                            .put_file_if(
                                &t.key,
                                &t.path,
                                &t.hex_md5,
                                t.ct,
                                Precondition::Absent,
                                &[],
                            )
                            .await
                        {
                            Ok(ConditionalPut::Written(r)) => r,
                            Ok(ConditionalPut::PreconditionFailed) => {
                                // 412：已存在。核对内容：同内容 ⇒ 视为成功（幂等）；不同 ⇒ 报错
                                match store.head(&t.key).await {
                                    Ok(Some(h))
                                        if h.meta("content-md5") == Some(&t.hex_md5) =>
                                    {
                                        return Ok((0u64, t.kind.clone(), t.snapshot.clone()))
                                    }
                                    _ => {
                                        return Err((
                                            t.key.clone(),
                                            format!(
                                                "{ERR_OBJECT_PRECONDITION_FAILED}: 快照对象已存在\
                                                 但内容不一致（同快照同路径不同字节）"
                                            ),
                                            t.kind.clone(),
                                        ))
                                    }
                                }
                            }
                            Err(e) if e.starts_with(ERR_PRECONDITION_UNSUPPORTED) => {
                                store
                                    .put_file(&t.key, &t.path, &t.hex_md5, t.ct, &[])
                                    .await
                                    .map_err(|e| (t.key.clone(), e, t.kind.clone()))?
                            }
                            Err(e) => return Err((t.key.clone(), e, t.kind.clone())),
                        }
                    }
                    None => store
                        .put_file(&t.key, &t.path, &t.hex_md5, t.ct, &[])
                        .await
                        .map_err(|e| (t.key.clone(), e, t.kind.clone()))?,
                },
            };
            Ok((rep.bytes, t.kind.clone(), t.snapshot.clone()))
        }
    }))
    .buffer_unordered(cfg.concurrency.max(1) as usize)
    .collect::<Vec<_>>()
    .await;

    let mut uploaded_bytes = 0u64;
    // 本轮**予以登记为已发布**的集合：只去掉上传失败的篇。
    let mut synced_notes: HashSet<String> = unsynced.clone();
    let mut synced_atts: Vec<(String, String)> = Vec::new();
    // 真正发生内容变化的附件（用来判断"这一轮到底有没有东西要提交"）
    let mut uploaded_atts = 0usize;
    // 笔记文件的**实际快照**回填（reusable 命中时可能与计划不同）
    let mut snap_override: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut uploaded_note_files = 0usize;
    let mut reused_note_files = 0usize;
    for r in results {
        match r {
            Ok((bytes, kind, snap)) => {
                if bytes > 0 {
                    report.uploaded += 1;
                    uploaded_bytes += bytes;
                } else {
                    report.skipped += 1;
                }
                match kind {
                    UpKind::Attachment(fp, key_rel) => {
                        if bytes > 0 {
                            uploaded_atts += 1;
                        }
                        synced_atts.push((fp, key_rel));
                    }
                    UpKind::NoteFile(g, rel) => {
                        if bytes > 0 {
                            uploaded_note_files += 1;
                        } else {
                            reused_note_files += 1;
                        }
                        if let Some(s) = snap {
                            snap_override.entry(g).or_default().insert(rel, s);
                        }
                    }
                }
            }
            Err((key, reason, kind)) => {
                report.failures.push(SyncFailure {
                    key,
                    reason,
                    retryable: true,
                });
                // §6.4：**任一笔记文件上传失败 ⇒ 整篇不上行**（不提交这篇的文件表）
                match kind {
                    UpKind::NoteFile(g, _) => {
                        synced_notes.remove(&g);
                    }
                    UpKind::Attachment(_, _) => {}
                }
            }
        }
    }
    report.uploaded_bytes = uploaded_bytes;
    // §12.1：笔记文件级计数（不含附件与清单）
    report.files_uploaded = uploaded_note_files;
    report.snapshots_reused = kept_reused + reused_note_files;
    let note_file_total: usize = plans.iter().map(|p| p.files.len()).sum();
    if note_file_total > 0 {
        crate::util::append_sync_log(&format!(
            "笔记 {} 篇 / 文件 {} 个：上传 {}、复用 {}、删除 {}",
            plans.len(),
            note_file_total,
            uploaded_note_files,
            report.snapshots_reused,
            unpublished_tombs.len()
        ));
        if report.snapshots_reused > 0 {
            crate::util::append_sync_log(&format!(
                "快照复用：{} 个文件内容未变，零对象上传",
                report.snapshots_reused
            ));
        }
    }
    // 失败篇没上传成功 ⇒ 本轮**不提交清单**（§6.4：比 v6 更严）。
    // 。理由（I1）：清单一提，文件行就指向错父或指向不存在的对象——比「本轮没上成」危险得多。
    let note_failed = unsynced.iter().any(|g| !synced_notes.contains(g));
    if note_failed {
        report.direction = "none".into();
        report.elapsed_ms = t0.elapsed().as_millis();
        persist_state(&report)?;
        return Err(format!(
            "SYNC_UPLOAD_INCOMPLETE: {} 篇笔记存在文件上传失败，本轮**不提交清单**\
             （所有闩保持，下次同步会重试；已成功上传的对象不会重复上传）—— 失败项：{}",
            unsynced.len() - synced_notes.len(),
            report
                .failures
                .iter()
                .take(3)
                .map(|f| f.key.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    // 附件 cloud_key 回填（键在组任务时已推出，直接写）
    for (file_path, key_rel) in &synced_atts {
        let _ = manifest::set_attachment_cloud_key(
            &conn,
            file_path,
            Some(key_rel), // 存「相对 prefix」的键（schema 口径）；下行经 `att_object_key` 归一化
        );
    }

    // ——— 步骤 3/4：铸版 + 回填文件表 + 清闩 + 提交点 ———
    let changed = !plans.is_empty() || !unpublished_tombs.is_empty() || uploaded_atts > 0;
    if !changed {
        // 空跑：**不铸版、不提交**（§4.2 第 3 步的"集合为空不铸版"）
        report.direction = "none".into();
        report.elapsed_ms = t0.elapsed().as_millis();
        persist_state(&report)?;
        return Ok(report);
    }

    // 预存铸版前的清单字节：PUT 失败时写回 = 把本轮铸版整体撤销
    let pre_mint = std::fs::read(&manifest_file).map_err(|e| e.to_string())?;
    let now_utc = manifest::format_utc(SystemTime::now());
    let mut note_guids: Vec<String> = synced_notes.iter().cloned().collect();
    note_guids.sort();
    let att_files: Vec<String> = synced_atts.iter().map(|(f, _)| f.clone()).collect();
    // 版本记录要用的"提交后的文件表"快照（tx 内回填后的值）
    let mut version_jobs: Vec<(String, String, Vec<manifest::NoteFile>)> = Vec::new();
    {
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        let rev = manifest::bump_revision(&tx, &now_utc)?;
        for plan in &plans {
            // 1) 用**实际**上传取得的快照修正文件行（reusable 命中时沿用旧快照）
            let mut files = plan.files.clone();
            if let Some(ov) = snap_override.get(&plan.guid) {
                for f in files.iter_mut() {
                    if let Some(s) = ov.get(&f.rel_path) {
                        f.snapshot = Some(s.clone());
                    }
                }
            }
            manifest::validate_note_files(&files)?;
            // 2) 文件表与 note 行同事务（§3.2 约束 5）
            manifest::replace_note_files(&tx, &plan.guid, &files)?;
            let size: i64 = files.iter().map(|f| f.size).sum();
            let digest = manifest::note_digest(&files);
            tx.execute(
                "UPDATE note SET exported_size=?2, exported_md5=?3 WHERE guid=?1",
                rusqlite::params![plan.guid, size, digest],
            )
            .map_err(|e| e.to_string())?;
            // **方案 C**：`history_days == 0` = 关闭历史 ⇒ 一条版本记录都不写
            // （目录数就只剩"当前那个"；GC 会把已有的版本记录一并清掉）。
            // 注意这里只影响**旁路记录**（不进清单、不进判据），关掉不影响同步正确性。
            if plan.data_changed && cfg.history_enabled() {
                version_jobs.push((plan.guid.clone(), plan.exported_path.clone(), files));
            }
        }
        manifest::mark_notes_synced(&tx, &note_guids, rev)?;
        manifest::mark_attachments_synced(&tx, &att_files, rev)?;
        manifest::mark_tombstones_published(&tx, &unpublished_tombs, rev)?;
        manifest::recompute_watermarks(&tx)?;
        tx.commit().map_err(|e| e.to_string())?;
        report.local_revision = rev;
    }
    crate::util::append_sync_log(&format!(
        "铸版 revision={}（笔记 {} 篇 / 附件 {} 个 / 墓碑 {} 条）",
        report.local_revision,
        note_guids.len(),
        att_files.len(),
        unpublished_tombs.len()
    ));

    // ——— 提交点：manifest.db 最后传（§5.3），带**条件 PUT**（§7.1 纵深防御）———
    progress("manifest", 0, 1);
    let bytes = std::fs::read(&manifest_file).map_err(|e| e.to_string())?;
    let manifest_key = cfg.cloud_key("manifest.db");
    let put_meta = [
        ("revision".to_string(), report.local_revision.to_string()),
        ("updated-by".to_string(), machine_tag()),
    ];
    // 基准 ETag = 本轮**读到**远端清单时它的 ETag（读—改—写里"读"的那一版）。条件是服务端在
    // **同一笔请求里**判的，客户端没有窗口可言；用"读"时的 ETag 而非提交前现取，射程覆盖
    // 从读远端行到 PUT 的**整个组装与上传窗口**。本轮没读过（远端无清单，或只是落墓碑/附件）
    // ⇒ 现 HEAD 一次；对象不存在 ⇒ `If-None-Match: *`（首次提交）；拿不到 ETag ⇒ 退回无条件。
    let head_now = if remote.is_some() {
        None
    } else {
        store.head(&manifest_key).await?
    };
    let base_etag: Option<String> = match &remote {
        Some(rm) => rm.etag.clone(),
        None => head_now.as_ref().and_then(|h| h.e_tag.clone()),
    };
    let precond = if remote.is_none() && head_now.is_none() {
        Some(Precondition::Absent) // 远端还没有清单 ⇒ 首次提交，别和别人撞车
    } else {
        base_etag.as_deref().map(Precondition::Match)
    };
    let put = match precond {
        Some(p) => match store.put_bytes_if(&manifest_key, &bytes, p, &put_meta).await {
            Ok(ConditionalPut::Written(rep)) => Ok(rep),
            Ok(ConditionalPut::PreconditionFailed) => Err(
                "SYNC_MANIFEST_CONFLICT: 远端清单在本轮提交期间被其他写入端改写\
                 （条件 PUT 未命中）"
                    .to_string(),
            ),
            Err(e) if e.starts_with(ERR_PRECONDITION_UNSUPPORTED) => {
                // 纵深防御不可用**不该阻断正常同步**：降级为无条件 PUT，并在同步日志留痕
                crate::util::append_sync_log(&format!(
                    "⚠️ 条件 PUT 不可用，已降级为无条件清单上传（§7.1 纵深防御失效）: {e}"
                ));
                store.put_bytes(&manifest_key, &bytes, &put_meta).await
            }
            Err(e) => Err(e),
        },
        None => store.put_bytes(&manifest_key, &bytes, &put_meta).await,
    };
    if let Err(e) = put {
        drop(conn); // 写回文件前先放手，免得连接里留着旧页缓存
        let _ = write_atomic(&manifest_file, &pre_mint);
        return Err(format!(
            "上传清单失败（**已回滚本轮铸版**：闩恢复为待上行，下次同步会重试）: {e}"
        ));
    }
    report.manifest_uploaded = true;
    // 提交成功才记「顶掉远端清单行」—— 清单 PUT 失败时远端一行都没变。
    report.overwritten_remote = overwritten_remote;
    progress("manifest", 1, 1);

    // ——— 步骤 10：版本记录（旁路，best-effort，§5.4）———
    // 只在清单 **PUT 成功后**写：避免"清单没提交、历史却多出一版"的幻影记录。
    // 失败只记日志，不回滚提交、不保持闩。
    let mut hist_ok = 0usize;
    let mut hist_failed = 0usize;
    for (guid, exported_path, files) in &version_jobs {
        let rec = match crate::history::record_of(
            guid,
            report.local_revision,
            exported_path,
            files,
        ) {
            Ok(r) => r,
            Err(e) => {
                hist_failed += 1;
                crate::util::append_sync_log(&format!("版本记录构造失败 {guid}: {e}"));
                continue;
            }
        };
        let bytes = match crate::history::encode(&rec) {
            Ok(b) => b,
            Err(e) => {
                hist_failed += 1;
                crate::util::append_sync_log(&format!("版本记录跳过 {guid}: {e}"));
                continue;
            }
        };
        let rel = crate::history::version_rel_key(guid, report.local_revision, &rec.digest);
        let key = cfg.cloud_key(&rel);
        match store
            .put_bytes_if(
                &key,
                &bytes,
                Precondition::Absent,
                &[("content-md5".to_string(), format!("{:x}", Md5::digest(&bytes)))],
            )
            .await
        {
            // 同一提交号不可能重复，但 D1 重试可能撞同一个 key ⇒ 已存在也算成功
            Ok(_) => hist_ok += 1,
            Err(e) if e.starts_with(ERR_PRECONDITION_UNSUPPORTED) => {
                match store.put_bytes(&key, &bytes, &[]).await {
                    Ok(_) => hist_ok += 1,
                    Err(e2) => {
                        hist_failed += 1;
                        crate::util::append_sync_log(&format!(
                            "{}: 版本记录写入失败 {guid}（不影响本次提交）: {e2}",
                            crate::history::ERR_HISTORY_WRITE_FAILED
                        ));
                    }
                }
            }
            Err(e) => {
                hist_failed += 1;
                crate::util::append_sync_log(&format!(
                    "{}: 版本记录写入失败 {guid}（不影响本次提交）: {e}",
                    crate::history::ERR_HISTORY_WRITE_FAILED
                ));
            }
        }
    }
    if hist_ok + hist_failed > 0 {
        crate::util::append_sync_log(&format!(
            "版本记录：写入 {hist_ok} 条，失败 {hist_failed} 条（不影响提交）"
        ));
    }
    report.history_written = hist_ok;
    report.history_write_failed = hist_failed;

    drop(conn);
    report.elapsed_ms = t0.elapsed().as_millis();
    persist_state(&report)?;
    Ok(report)
}

/// 附件云端对象键的**归一化**（D5 顺带修掉的旧缺陷）。
///
/// 清单 `attachment.cloud_key` 的口径是「**相对 prefix** 的键」（见 schema 注释），但历史写入口径
/// 是 `cfg.cloud_key(key_rel)`（**带 prefix 的完整键**）—— 两者混在同一列里。下行若一律
/// `cfg.cloud_key(stored)`，历史值会被再加一次 prefix（`wiz/wiz/native/...`）⇒ 404。
/// 这里两种都接受：已经带 prefix 的原样用，否则补 prefix。**绝不二次加前缀**。
fn att_object_key(cfg: &SyncSettings, stored_or_rel: &str) -> String {
    let p = cfg.normalized_prefix();
    if p.is_empty() || stored_or_rel.starts_with(&format!("{p}/")) {
        stored_or_rel.to_string()
    } else {
        cfg.cloud_key(stored_or_rel)
    }
}

/// 附件在**本机**的物理路径（上行读、下行写两个方向共用同一判据）。
///
/// A1' 后库内附件一律落**系统保留区**（`_attachments/…`；Tier4 源布局本就在
/// `_unlinked_attachments/…`，原样保留），两侧靠 [`manifest::disk_rel_path`] 互转。
///
/// **U1 起不再有第二套判据**：同步根 = 库根，"按源布局读附件"的分支随"源不再是同步根"
/// 一并消失（旧 `attach_local_path(root, data_dir, …)` 的 `data_dir` 参数已删）——
/// 留着它只会让"在源布局与库布局之间选一个"重新变成可能，而那正是 A1' 要消灭的歧义。
///
/// 别把本地布局与**云端对象键**混起来：后者始终按源相对口径推导
/// （`{prefix}/native/attachments/…`，见 [`KEY_NATIVE`]），本地布局变化不影响键。
fn attach_local_path(root: &Path, file_path: &str) -> PathBuf {
    root.join(manifest::disk_rel_path(file_path))
}

// ---------------------------------------------------------------- 下行（只读端 / 换机）

// ---------------------------------------------------------------- 下行（只读端 / 换机）

/// 与远端**内容或落点**不一致的本地篇目（含本地已删）—— **只用于报告归因**。
///
/// **不是判据**（v6 的判据只有三种量：闩 / 水位 / md5，见 `docs/版本2.md·第一篇` §6.1）。
/// 它只回答"哪些篇目的本地版与远端版不一样"，供覆盖时把"具体动了哪几篇"写进日志 ——
/// 免得用户只看到"覆盖了 3 篇"却说不出是哪三篇。
///
/// 旧口径里这里还有一个 `detect_local_modifications`（拿"行级 rev 也不落后"当护栏判据）。
/// v6 一并删除：① 只读端**不再阻断**下行，判据本身没了用处；② "本地改过没"改由**脏闩**
/// 回答，比"md5 不同 ∧ 行级 rev 不落后"这种复合推断可靠得多（后者要求两个计数器可比，
/// 而它们两边各写各的 —— 正是 D 轮 U4 栽的地方）。
fn diverged_note_guids(
    local_notes: &HashMap<String, manifest::ManifestNote>,
    local_tombstones: &HashSet<String>,
    remote_conn: &Connection,
) -> Result<Vec<String>, String> {
    let remote_notes = manifest::load_notes(remote_conn)?;
    let remote_tombstones = manifest::load_tombstone_guids(remote_conn)?;
    let mut out = Vec::new();
    for (g, n) in local_notes {
        match remote_notes.get(g) {
            Some(r) => {
                if r.exported_md5 != n.exported_md5 || r.exported_path != n.exported_path {
                    out.push(g.clone());
                }
            }
            None => {
                if !remote_tombstones.contains(g) {
                    out.push(g.clone()); // 本地有、远端没有且无墓碑
                }
            }
        }
    }
    for g in local_tombstones {
        if remote_notes.contains_key(g) && !remote_tombstones.contains(g) {
            out.push(g.clone()); // 本地删了、远端还带着
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// 下行（只读端 / 换机）。
///
/// **v6 判据（`docs/版本2.md·第一篇` §4.3）**：
/// 1. 有没有更新看**水位**（`remote.revision > meta.revision`，1 次 HEAD）；
/// 2. 逐篇差分：**"内容同不同"用 md5**、**"本地改过没"用闩**；
/// 3. **下行不铸版** —— 照为知，客户端下行只是接受权威水位，不产生新版本
///    （`meta.revision` 对齐远端；`meta.*_watermark` 从远端清单里的 `synced_revision` 重算）；
/// 4. **冲突按角色定向**（§4.7）：`writer` → 本地胜出（远端版旁置、本地行回写并置脏）；
///    `reader` → **远端胜出**（下载覆盖、本地版旁置）。两边都**不丢弃**被淘汰的那一版。
pub async fn sync_down(
    store: &dyn ObjectStore,
    cfg: &SyncSettings,
    root: &Path,
    progress: ProgressFn,
) -> Result<SyncReport, String> {
    let t0 = Instant::now();
    ensure_conflict_strategy(cfg)?;
    std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    let mut report = SyncReport::new("down");
    let manifest_key = cfg.cloud_key("manifest.db");

    // 1. HEAD 清单比对**水位**（开销 = 1 次 HEAD）
    let head = store
        .head(&manifest_key)
        .await?
        .ok_or("SYNC_NO_MANIFEST: 远端清单不存在（远端可能尚未初始化）")?;
    let remote_rev = head
        .meta("revision")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    report.remote_revision = Some(remote_rev);
    report.local_revision = local_revision(root).await;

    if root.join(manifest::MANIFEST_NAME).exists() && remote_rev <= report.local_revision {
        report.direction = "none".into();
        report.elapsed_ms = t0.elapsed().as_millis();
        persist_state(&report)?;
        return Ok(report); // 无更新（§4.3 步骤 1）
    }

    // 2. 拉清单 → 校验 MD5
    //
    // v6 起**没有"替换前的只读端护栏"**了。旧口径要在替换前拦下"本地被改过"的只读端
    // （`SYNC_READER_DIRTY` 阻断）；v6 裁定（2026-09-19 用户）：**本地只读、云端改了就直接
    // 下载更新** —— "脏则拒"会把一次误改变成该端**永久无法同步**，护栏变成枷锁。
    // 代价由"旁置留档"承担：被覆盖掉的本地版照样存进 `_conflicts/*_local.zip`，不静默丢。
    let bytes = store.get(&manifest_key).await?;
    let expect = head.meta("content-md5").cloned().unwrap_or_default();
    let actual = format!("{:x}", Md5::digest(&bytes));
    if !expect.is_empty() && expect != actual {
        return Err(format!(
            "SYNC_MD5_MISMATCH: 清单远端 {expect} / 下载 {actual}"
        ));
    }

    // 2b. **替换前**先把"本地这一版是什么"记下来 —— 清单被远端内容整体覆盖之后就读不到了。
    //     三样都要：md5/落点（差分）、**脏闩**（冲突判定）、`synced_revision`（留档定名/水位）。
    //     还有本地墓碑：区分"远端删过这篇"与"远端从没见过这篇"（两者在 note 表里都表现为"没有"，
    //     但同步语义相反 —— 前者是正常删除传播，后者是本地新增）。
    struct LocalPrev {
        notes: HashMap<String, manifest::ManifestNote>,
        unsynced: HashSet<String>,
        synced_revs: HashMap<String, i64>,
        tombstones: HashSet<String>,
        /// v7（§7.2）：本地旧**文件表** —— 清单已被远端整体替换，本地旧状态只能从
        /// LocalPrev 拿（或直接扫目录）。文件级差集的输入。
        files: HashMap<String, Vec<manifest::NoteFile>>,
    }
    let local_prev: Option<LocalPrev> = manifest::open_readonly(root).ok().map(|c| LocalPrev {
        notes: manifest::load_notes(&c).unwrap_or_default(),
        unsynced: manifest::load_unsynced_note_guids(&c).unwrap_or_default(),
        synced_revs: manifest::load_note_synced_revisions(&c).unwrap_or_default(),
        tombstones: manifest::load_tombstone_guids(&c).unwrap_or_default(),
        files: manifest::load_note_files(&c).unwrap_or_default(),
    });
    let empty_prev = LocalPrev {
        notes: HashMap::new(),
        unsynced: HashSet::new(),
        synced_revs: HashMap::new(),
        tombstones: HashSet::new(),
        files: HashMap::new(),
    };
    let lp = local_prev.as_ref().unwrap_or(&empty_prev);

    // 2c. 远端清单落**暂存**目录（`load_notes` 只认文件），读成内存后即清。
    //     暂存路径必须按「库根 + 进程」唯一（`sync_stash_dir`）：写死一个共用路径会让同进程里
    //     两个库并发下行互相读到对方的清单 —— 症状是"本地新增"被误判（另一库清单里当然没有这篇）。
    let stash = crate::config::sync_stash_dir(root);
    std::fs::create_dir_all(&stash).map_err(|e| e.to_string())?;
    std::fs::write(stash.join(manifest::MANIFEST_NAME), &bytes).map_err(|e| e.to_string())?;
    let rconn = manifest::open_readonly(&stash)?;
    ensure_remote_schema(&rconn)?;
    let remote_notes = manifest::load_notes(&rconn)?;
    let remote_srevs = manifest::load_note_synced_revisions(&rconn)?;
    // v7（§7.2）：远端文件表 —— 文件级物化的输入
    let remote_files_map = manifest::load_note_files(&rconn)?;
    let diverged = diverged_note_guids(&lp.notes, &lp.tombstones, &rconn)?;
    drop(rconn);
    let _ = std::fs::remove_dir_all(&stash);

    // 2d. **冲突判定：按角色定向**（§4.7）。判据：`本地脏 ∧ md5 分歧`；
    //     writer 侧**再加一条** `远端 synced_revision > 本端 synced_revision`。
    //     ① `md5 一致` ⇒ 内容本来相同，只是元数据/落点落后 ⇒ 不算冲突；
    //     ② `¬本地脏` ⇒ 本地只是**落后**（没人改过它）⇒ 正常覆盖，也不算冲突；
    //     ③ writer 的额外条件是「远端那一版**不是本端发上去的**」—— 即 §4.2 第 4 步
    //        条件 PUT（`If-Match`）在本地侧的等价物。`rrev <= lrev` ⇒ 远端内容就是本端
    //        上次发布的那一版，本次只是它的**后继** ⇒ 不是冲突（少了这条，单写者每改一遍
    //        就把自己的旧版塞一份进 `_conflicts/`）。
    //     reader 侧**不加**第③条：它那一版永远上不去 ⇒ 任何本地改动都必须旁置留档（§4.4），
    //        覆盖之前先保副本，与"远端前进没前进"无关。
    let is_reader = cfg.role == ROLE_READER;
    // (guid, 远端 synced_revision)：真冲突 ⇒ 除"保本地"外还要**旁置远端版**
    let mut writer_conflicts: Vec<(String, i64)> = Vec::new();
    // writer 侧"本地脏且分歧"的篇目：**一律保本地、本轮不下载**（本次未上行的改动不能被盖掉）。
    // 它是 `writer_conflicts` 的超集 —— 后继式改动也要挡住下载，否则"清单回写 + 重置闩"
    // 两步都会缺位，磁盘与清单当场脱节。
    let mut writer_local_wins: Vec<String> = Vec::new();
    // (guid, 本地 synced_revision)：reader 覆盖前留档**本地版**
    let mut reader_overwrites: Vec<(String, i64)> = Vec::new();
    for (g, n) in &lp.notes {
        let Some(rmd5) = remote_notes.get(g).map(|r| r.exported_md5.as_str()) else {
            continue; // 远端没有：删除传播 / 只在远端看不到，不构成覆盖冲突
        };
        if rmd5 == n.exported_md5 {
            continue;
        }
        if !lp.unsynced.contains(g) {
            continue;
        }
        let rrev = remote_srevs.get(g).copied().unwrap_or(0);
        let lrev = lp.synced_revs.get(g).copied().unwrap_or(0);
        if is_reader {
            reader_overwrites.push((g.clone(), lrev));
        } else {
            writer_local_wins.push(g.clone());
            if rrev > lrev {
                writer_conflicts.push((g.clone(), rrev));
            }
        }
    }

    // 2e. 原子替换清单（临时文件 + 校验 + rename，避免读到半截库）
    let manifest_file = manifest::manifest_path(root);
    write_atomic(&manifest_file, &bytes)?;
    report.downloaded_bytes += bytes.len() as u64;

    let conn = manifest::open_and_migrate(root)?;
    // 4'. 对齐水位（§4.3 第 4 步）：下行**不铸版**，只接受远端水位。
    //     为什么清单版本可以直接对齐：它是"本端清单的版本"，下行后本端清单**就是**远端那一份。
    //     而 `synced_revision` / 闩都随清单内容一起照抄 —— 这正是"把权威水位搬过来"的含义。
    manifest::set_meta(&conn, "revision", &remote_rev.to_string())?;
    manifest::recompute_watermarks(&conn)?;
    let notes = manifest::load_notes(&conn)?;

    // 3. 冲突留档的**文件操作**（都必须在下载覆盖之前完成，否则本地版已经没了）
    //
    // `local_keep` = writer 侧「本地版胜出、本轮不下载」的篇目（见上文 `writer_local_wins`）。
    // 下载/回收/清单回写三处**都**以它为准：真冲突还要额外旁置远端版，而"后继式本地改动"
    // 只需"别动本地"——两者都**不能**被远端内容盖掉。
    let local_keep: HashSet<String> = writer_local_wins.iter().cloned().collect();
    for (guid, rrev) in &writer_conflicts {
        // writer 侧：本地胜出 ⇒ 把**远端那一版**按远端文件表拼进 `_conflicts/{guid}_{rev}/`
        let dest_dir = root.join(conflict_rel_path(guid, *rrev));
        let rfiles = remote_files_map.get(guid).cloned().unwrap_or_default();
        let local_dir = lp.notes.get(guid).map(|n| root.join(&n.exported_path));
        let mut ok = !rfiles.is_empty();
        for f in &rfiles {
            let Some(snap) = f.snapshot.as_deref() else {
                ok = false;
                break;
            };
            let dest = dest_dir.join(&f.rel_path);
            let mut done = false;
            if let Some(ld) = &local_dir {
                let lp_abs = ld.join(&f.rel_path);
                if manifest::md5_file(&lp_abs).ok().as_deref() == Some(f.md5.as_str()) {
                    if let Ok(b) = std::fs::read(&lp_abs) {
                        done = write_atomic(&dest, &b).is_ok();
                    }
                }
            }
            if done {
                continue;
            }
            let key = cfg.cloud_key(&format!(
                "{KEY_NATIVE}/notes/{}/s{}/{}",
                braced(guid),
                snap,
                f.rel_path
            ));
            match store.get(&key).await {
                Ok(b) => {
                    if let Err(e) = write_atomic(&dest, &b) {
                        ok = false;
                        report.failures.push(SyncFailure {
                            key,
                            reason: format!("冲突副本落盘失败: {e}"),
                            retryable: true,
                        });
                        break;
                    }
                }
                Err(e) => {
                    ok = false;
                    report.failures.push(SyncFailure {
                        key,
                        reason: format!("冲突副本下载失败: {e}"),
                        retryable: true,
                    });
                    break;
                }
            }
        }
        if ok {
            report.conflicts += 1;
        }
    }
    for (guid, lrev) in &reader_overwrites {
        // reader 侧：远端胜出 ⇒ 把**本地那一版（整个目录）**先拷出来旁置，随后它会被覆盖
        report.overwrote_dirty += 1;
        let Some(p) = lp.notes.get(guid) else { continue };
        let src = root.join(&p.exported_path);
        if !src.is_dir() {
            continue; // 目录不在（清单与磁盘脱节 / 未下载），没有可留的
        }
        let dest = root.join(conflict_rel_path_local(guid, *lrev));
        match copy_dir_tree(&src, &dest) {
            Ok(_) => report.conflicts += 1,
            Err(e) => report.failures.push(SyncFailure {
                key: conflict_rel_path_local(guid, *lrev),
                reason: format!("本地版留档失败（该篇仍会被远端版覆盖）: {e}"),
                retryable: true,
            }),
        }
    }
    if report.conflicts > 0 || report.overwrote_dirty > 0 {
        crate::util::append_sync_log(&format!(
            "冲突处置：{} 篇留档 → {CONFLICT_DIR}/（{} {} 胜出；只读端覆盖本地脏 {} 篇；\
             归因篇目（如 {}））",
            report.conflicts,
            if is_reader { "reader：远端" } else { "writer：本地" },
            if is_reader { "覆盖本地" } else { "旁置远端" },
            report.overwrote_dirty,
            diverged
                .iter()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    // 3'. **文件级差集物化**（§7.2）：远端恒为目录 ⇒ 只拉"本地没有或 md5 不同"的文件；
    //
    // **落点 = 清单的 `exported_path`**。库内布局由导入/导出决定，云端的
    // `native/notes/{GUID}/s{摘要}/{rel}` 只是**对象键**。键与落点是两回事，绝不能互相推导。
    let mut downloads: Vec<(String, PathBuf)> = Vec::new();
    // 下载 key → 目标 md5（仅笔记文件；附件不走这里）
    let mut expect_md5: HashMap<String, String> = HashMap::new();
    let mut trash_candidates: Vec<(String, PathBuf)> = Vec::new(); // (guid, 本地旧目录)
    // 物化后要处理的「多余文件」：(笔记目录绝对路径, rel_path, guid)
    let mut extras: Vec<(PathBuf, String, String)> = Vec::new();
    // 本输实际落盘的篇（用于刷新 stat 缓存 + 增量索引）
    let mut materialized: Vec<(String, PathBuf, Vec<manifest::NoteFile>)> = Vec::new();
    let mut changed_guids: Vec<String> = Vec::new();
    // **按需下载（cloud-only 库）**：清单照常同步，笔记文件不下载，只计 `pending`。
    let on_demand = cfg.notes_on_demand();
    for n in notes.values() {
        let dest = root.join(&n.exported_path);
        let same = lp
            .notes
            .get(&n.guid)
            .map(|p| p.exported_md5 == n.exported_md5)
            .unwrap_or(false);
        // writer 侧「本地胜出」的篇：本地版就能胜出版，一律不动（含改名）。
        if local_keep.contains(&n.guid) {
            continue;
        }
        let rfiles = remote_files_map.get(&n.guid).cloned().unwrap_or_default();

        // §7.4 改名/移动传播：远端 `exported_path` 变了 ⇒ 本地目录 `rename`，零 GET。
        if let Some(p) = lp.notes.get(&n.guid) {
            if p.exported_path != n.exported_path {
                let old = root.join(&p.exported_path);
                if old.is_dir() && !dest.exists() {
                    match rename_note_dir(&old, &dest) {
                        Ok(()) => {
                            changed_guids.push(n.guid.clone());
                            crate::util::append_sync_log(&format!(
                                "改名/搬家：{} → {}（目录 rename，零下载）",
                                p.exported_path, n.exported_path
                            ));
                        }
                        Err(e) => report.failures.push(SyncFailure {
                            key: n.exported_path.clone(),
                            reason: e,
                            retryable: false,
                        }),
                    }
                } else if old.exists() && dest.exists() {
                    // 目标落点已被占用 ⇒ 本轮不搬移，保留两边（绝不覆盖）
                    report.failures.push(SyncFailure {
                        key: n.exported_path.clone(),
                        reason: format!(
                            "SYNC_PATH_CONFLICT: 改名目标已存在（{}），本轮不搬移，保留两边",
                            n.exported_path
                        ),
                        retryable: false,
                    });
                } else if old.is_file() {
                    // 旧库遗留的 `{title}.zip`：库模式不读取、不解包
                    crate::util::append_sync_log(&format!(
                        "LEGACY_ZIP_IN_LIBRARY: {} 是旧版 zip 笔记，已移入回收站（请重建清单）",
                        p.exported_path
                    ));
                    trash_candidates.push((n.guid.clone(), old));
                }
            }
        }

        // 本地旧文件表：优先 LocalPrev（清单已被远端整体替换），没有则扫目录（降级档：逐文件哈希）
        let mut local_files: Vec<manifest::NoteFile> = lp.files.get(&n.guid).cloned().unwrap_or_default();
        if local_files.is_empty() && dest.is_dir() {
            if let Ok(f) = manifest::scan_note_dir(&dest) {
                report.files_rehashed += f.len();
                local_files = f;
            }
        }
        let local_by: HashMap<&str, &manifest::NoteFile> = local_files
            .iter()
            .map(|f| (f.rel_path.as_str(), f))
            .collect();
        let mut need: Vec<manifest::NoteFile> = Vec::new();
        for rf in &rfiles {
            let on_disk = dest
                .join(&rf.rel_path)
                .metadata()
                .map(|m| m.len() as i64 == rf.size)
                .unwrap_or(false);
            let tracked_same = local_by
                .get(rf.rel_path.as_str())
                .map(|lf| lf.md5 == rf.md5)
                .unwrap_or(false);
            if !(on_disk && tracked_same) {
                need.push(rf.clone());
            } else if !on_demand {
                // §12.1：本地已有同内容 ⇒ 本轮零下载，计一笔“快照复用”
                report.snapshots_reused += 1;
            }
        }

        if on_demand {
            if !(same && dest.is_dir()) {
                report.pending += 1;
            }
            continue;
        }

        if !need.is_empty() {
            changed_guids.push(n.guid.clone());
        }
        // **资源先、正文最后**（§7.2）：读者最多看到「旧正文 + 新资源」
        need.sort_by_key(|f| if f.is_body { 1 } else { 0 });
        for rf in &need {
            let Some(snap) = rf.snapshot.as_deref() else {
                report.failures.push(SyncFailure {
                    key: format!("{}/{}", n.exported_path, rf.rel_path),
                    reason: format!(
                        "SYNC_SNAPSHOT_MISSING: {} 在清单里没有快照号，无法下载",
                        rf.rel_path
                    ),
                    retryable: false,
                });
                continue;
            };
            let key = cfg.cloud_key(&format!(
                "{KEY_NATIVE}/notes/{}/s{}/{}",
                braced(&n.guid),
                snap,
                rf.rel_path
            ));
            expect_md5.insert(key.clone(), rf.md5.clone());
            downloads.push((key, dest.join(&rf.rel_path)));
        }
        // 多余文件（本地有、远端无）→ `_trash/{date}/{note}/_removed/{rel}`，不静默删除（§7.3）
        for lf in &local_files {
            if !rfiles.iter().any(|r| r.rel_path == lf.rel_path) {
                extras.push((dest.clone(), lf.rel_path.clone(), n.guid.clone()));
            }
        }
        if !rfiles.is_empty() {
            materialized.push((n.guid.clone(), dest.clone(), rfiles.clone()));
        }
    }
    // 本地清单里有、远端清单里没有 → 远端（写入端）删了它 → 本地目录移入 `_trash`（Q8）
    // 无论磁盘目录在不在，索引行都必须删（增量索引的「消失」集合）
    let mut vanished_guids: Vec<String> = Vec::new();
    for (guid, p) in &lp.notes {
        if notes.contains_key(guid) || local_keep.contains(guid) {
            continue;
        }
        vanished_guids.push(guid.clone());
        let old = root.join(&p.exported_path);
        if old.exists() {
            trash_candidates.push((guid.clone(), old));
        }
    }

    // 3''. writer 侧"本地版胜出"篇的**清单回写**：步骤 2e 刚照抄来的远端行必须被本地行盖回去，
    //      否则清单描述的是远端内容、磁盘上是本地内容（两者脱节，`exported_md5` 对不上，
    //      `check_invariants` 当场报错）。范围 = `writer_local_wins`（真冲突 + 后继式改动）。
    //      同时**置脏**：本地这一版还没上行，下一次 `sync_up` 会铸新号把它顶上去
    //      （这正是为知"本地版带新号顶上去"的形态）。
    //      ★ `synced_revision` 必须回写成本端**原来的号**（v6 修正）：它回答的是"我这一版基于
    //      云端哪一号"。照抄远端值 ⇒ `sync_up` 的第三条判据（远端 srev > 本端 srev）恒假 ⇒
    //      下一次上行判不出真冲突、把对方那一版**静默覆盖**（承重⑤ 对称双写用例栽在此处）。
    for guid in &writer_local_wins {
        if let Some(row) = lp.notes.get(guid) {
            manifest::upsert_note(&conn, row)?;
            // v7（§7.5）：**文件表也要盖回去** —— 漏了这一步，清单说远端文件集、磁盘是
            // 本地文件集，`verify` 立即报文件缺失/多余，下一次上行会把本地文件当新增、
            // 远端文件当删除。
            if let Some(files) = lp.files.get(guid) {
                if !files.is_empty() {
                    manifest::replace_note_files(&conn, guid, files)?;
                }
            }
            manifest::mark_note_dirty(&conn, guid, true, true)?;
            let lrev = lp.synced_revs.get(guid).copied().unwrap_or(0);
            manifest::set_note_synced_revision(&conn, guid, lrev)?;
        }
    }
    manifest::recompute_watermarks(&conn)?;

    // 3b. 附件差集（Tier1–4 落盘；tier0 无文件）
    //
    // **按需下载**：附件也是"笔记内容"，同样懒加载 —— 不在这里全库拉，
    // 改由 `fetch_note` 在打开某篇时只拉**该篇的**附件。故本步整体跳过。
    let (att_downloads, att_overwritten, att_head_failures) = if on_demand {
        (Vec::new(), 0usize, Vec::new())
    } else {
        let cands = attachment_download_candidates(cfg, root, &conn)?;
        plan_attachment_downloads(store, cfg, cands).await?
    };
    report.failures.extend(att_head_failures);
    if !att_downloads.is_empty() {
        crate::util::append_sync_log(&format!(
            "附件差集：{} 个待下载（判据 = 本地 md5 ≠ 云端 content-md5；其中 {} 个是**云端胜**、\
             覆盖本地版，不旁置）",
            att_downloads.len(),
            att_overwritten
        ));
    }

    if on_demand {
        crate::util::append_sync_log(&format!(
            "按需下载：本轮只同步清单（revision {} → {}），未下载任何笔记包（{} 篇待按需拉取；\
             本地已在的 {} 篇不动）",
            report.local_revision,
            remote_rev,
            report.pending,
            notes.len().saturating_sub(report.pending)
        ));
    }

    let total = downloads.len() + att_downloads.len();
    // §12.1：只有笔记文件计入 `files_downloaded`（附件与清单不算）
    let note_dl_keys: HashSet<String> = downloads.iter().map(|(k, _)| k.clone()).collect();
    progress("download", 0, total);
    let done = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    // 笔记文件的目标 md5（§7.2："校验 md5（不符 ⇒ 写 *.tmp 失败，不覆盖）"）
    let mut dl: Vec<(String, PathBuf)> = downloads;
    dl.extend(att_downloads);
    let results = stream::iter(dl.into_iter().map(|(key, dest)| {
        let done = done.clone();
        let progress = progress.clone();
        let expect = expect_md5.get(&key).cloned();
        async move {
            let bytes = store.get(&key).await.map_err(|e| (key.clone(), e))?;
            // md5 先校验、再落盘：绝不把坏字节写进正文
            if let Some(exp) = expect {
                let actual = format!("{:x}", Md5::digest(&bytes));
                if actual != exp {
                    return Err((
                        key,
                        format!(
                            "SYNC_FILE_MD5_MISMATCH: 下载字节 md5 {actual} ≠ 清单 {exp}（未写入磁盘）"
                        ),
                    ));
                }
            }
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| (key.clone(), e.to_string()))?;
            }
            // 临时文件名带 `.zhiluo-` 前缀：它是扫描/同步的忽略项，崩溃残留不会误入文件表
            // （旧前缀 `.wizreader-` 残留同样被 is_ignored_name 忽略，见 manifest.rs）
            let fname = dest
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_default();
            let t = dest.with_file_name(format!(
                ".zhiluo-tmp-{}-{fname}",
                std::process::id()
            ));
            std::fs::write(&t, &bytes).map_err(|e| (key.clone(), e.to_string()))?;
            std::fs::rename(&t, &dest).map_err(|e| (key.clone(), e.to_string()))?;
            let n = done.fetch_add(1, Ordering::SeqCst) + 1;
            progress("download", n, total);
            Ok::<_, (String, String)>((key, bytes.len()))
        }
    }))
    .buffer_unordered(cfg.concurrency.max(1) as usize)
    .collect::<Vec<_>>()
    .await;
    for r in results {
        match r {
            Ok((key, n)) => {
                report.downloaded += 1;
                report.downloaded_bytes += n as u64;
                if note_dl_keys.contains(&key) {
                    report.files_downloaded += 1;
                }
            }
            Err((key, reason)) => report.failures.push(SyncFailure {
                key,
                reason,
                retryable: true,
            }),
        }
    }
    // §12.2：下行侧固定措辞（复用 = 本地已有同内容，零下载）
    if report.files_downloaded + report.snapshots_reused > 0 {
        crate::util::append_sync_log(&format!(
            "笔记文件下行：下载 {} 个 / 本地已同内容复用 {} 个",
            report.files_downloaded, report.snapshots_reused
        ));
    }

    // 多余文件 → `_trash/{date}/{note}/_removed/{rel}`（§7.3：不静默删除）
    for (note_dir, rel, guid) in extras {
        let src = note_dir.join(&rel);
        if !src.is_file() {
            continue;
        }
        let rel_note = note_dir
            .strip_prefix(root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let dest = root
            .join("_trash")
            .join(crate::sync::today_utc())
            .join(&rel_note)
            .join("_removed")
            .join(&rel);
        if let Some(p) = dest.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        match std::fs::rename(&src, &dest) {
            Ok(()) => {
                report.trashed += 1;
                crate::util::append_sync_log(&format!(
                    "远端已删文件：{rel_note}/{rel} 已移入回收站（_removed），不直接删（{guid}）"
                ));
            }
            Err(e) => report.failures.push(SyncFailure {
                key: format!("{rel_note}/{rel}"),
                reason: format!("多余文件移入回收站失败（未删）: {e}"),
                retryable: true,
            }),
        }
    }
    // 落盘后刷新 stat 缓存（§7.2 末段；失败只降级为下次重算哈希）
    if let Some(db) = crate::local_state::open_opt(root) {
        for (guid, dir, files) in &materialized {
            for f in files {
                if let Ok(meta) = std::fs::symlink_metadata(dir.join(&f.rel_path)) {
                    let _ = crate::local_state::put_file_stat(
                        &db,
                        guid,
                        &f.rel_path,
                        &crate::local_state::StatEntry {
                            size: meta.len() as i64,
                            mtime_ns: crate::local_state::mtime_ns(&meta),
                            md5: f.md5.clone(),
                        },
                    );
                }
            }
        }
    }

    // 本地有 / 远端无（或被远端改名）→ `_trash/{YYYY-MM-DD}/`（Q8）。定名与 `library::delete_note`
    // 共用 `trash_dest`：同一天内两条路径都往同一个回收站放东西，重名保护必须互认。
    for (guid, p) in trash_candidates {
        let Ok((dest, _)) = crate::library::trash_dest(root, &p.to_string_lossy(), &guid) else {
            continue;
        };
        if std::fs::rename(&p, &dest).is_ok() {
            report.trashed += 1;
            // 移走文件后旧目录可能空了 —— 库里不该留空目录（浏览侧会显示空文件夹）
            crate::library::prune_empty_dirs(p.parent(), root);
        }
    }

    // 4. **建库索引：增量优先，全量兜底**（U3：不再合成 WIZ_* 兼容源索引）
    //
    // 索引落到**库索引**位置（`index-{hash8}.db`，§5.3）。旧做法每次下行都**全量重建**
    // （O(全库)，每篇开 zip 抽正文喂 FTS），大库上「下行完等半天」。现改为只对**本次下行
    // 实际变更的篇**做单篇增量（`update_library_note_index`：清单有行→重写、无行→删行，
    // 与库内写路径共用同一条行写入），随后清掉「无笔记 ∧ 磁盘无目录」的残留 folder 行
    // （删除/改名路径遗留）。三种情形直接全量：本地无旧清单（首次/引导，无从差分）、
    // 索引文件缺失、本轮变更集为空。增量跑完自校验「索引篇数 == 清单篇数」，
    // 不一致或中途失败一律**回退全量重建**（与旧行为一致，绝不留半套索引）。
    progress("index", 0, 1);
    let index_db = crate::config::index_file_for_library(root);
    let lib = root.to_path_buf();
    let mut incr: Vec<String> = changed_guids;
    incr.extend(vanished_guids);
    incr.sort();
    incr.dedup();
    let use_incremental = local_prev.is_some() && index_db.is_file() && !incr.is_empty();
    if !use_incremental {
        let p = progress.clone();
        crate::util::spawn_blocking(move || -> Result<(), String> {
            let resolver = Arc::new(crate::library::LibraryResolver::new(lib.clone())?);
            crate::indexer::build_library_index(&lib, resolver, &index_db, &|d, t| p("index", d, t))
                .map(|_| ())
        })
        .await
        .map_err(|e| e.to_string())??;
    } else {
        let lib_incr = lib.clone();
        let index_incr = index_db.clone();
        let p = progress.clone();
        let res = crate::util::spawn_blocking(move || -> Result<(), String> {
            let resolver = Arc::new(crate::library::LibraryResolver::new(lib_incr.clone())?);
            let total = incr.len();
            for (i, g) in incr.iter().enumerate() {
                crate::indexer::update_library_note_index(&lib_incr, resolver.clone(), &index_incr, g)
                    .map_err(|e| format!("增量更新 {g}: {e}"))?;
                p("index", i + 1, total);
            }
            crate::indexer::prune_stale_index_folders(&index_incr, &lib_incr)?;
            // 自校验：增量漏一篇（无论多删还是漏更）都会在这里被拦下 → 回退全量
            let idx_n: i64 = rusqlite::Connection::open_with_flags(
                &index_incr,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .and_then(|c| c.query_row("SELECT count(*) FROM note", [], |r| r.get::<_, i64>(0)))
            .map_err(|e| e.to_string())?;
            let man_n = resolver.note_count() as i64;
            if idx_n != man_n {
                return Err(format!("增量后索引篇数 {idx_n} ≠ 清单篇数 {man_n}"));
            }
            crate::util::append_sync_log(&format!("下行索引增量更新完成：{total} 篇变更"));
            Ok(())
        })
        .await;
        if let Err(e) = res {
            crate::util::append_sync_log(&format!("下行增量索引更新失败，回退全量重建: {e}"));
            let p2 = progress.clone();
            crate::util::spawn_blocking(move || -> Result<(), String> {
                let resolver =
                    Arc::new(crate::library::LibraryResolver::new(lib.clone())?);
                crate::indexer::build_library_index(&lib, resolver, &index_db, &|d, t| {
                    p2("index", d, t)
                })
                .map(|_| ())
            })
            .await
            .map_err(|e| e.to_string())??;
        }
    }
    progress("index", 1, 1);

    drop(conn);
    report.elapsed_ms = t0.elapsed().as_millis();
    persist_state(&report)?;
    Ok(report)
}

/// 本地清单的**版本水位**（`meta.revision`）。库不存在清单 → 0。
async fn local_revision(root: &Path) -> u64 {
    if !root.join(manifest::MANIFEST_NAME).exists() {
        return 0;
    }
    match manifest::open_and_migrate(root) {
        Ok(c) => manifest::current_revision(&c),
        Err(_) => 0,
    }
}

/// 附件差集的**候选清单**：`(云端对象键, 本地落点)`。
///
/// 同步函数、**不碰网络**：`rusqlite::Connection` 不是 `Sync`，把它借进 async 函数会让
/// `#[tauri::command]` 那层要求 `Future: Send` 直接编译失败（实测报
/// `RefCell<LruCache>` 未实现 `Sync`）。故"读清单"这一步留在同步侧做完，只把纯数据交给 async。
fn attachment_download_candidates(
    cfg: &SyncSettings,
    root: &Path,
    conn: &rusqlite::Connection,
) -> Result<Vec<(String, PathBuf)>, String> {
    let atts = manifest::load_attachments(conn)?;
    // 先算「应有落点 + 云端键」（含旧清单 cloud_key 未回填的兜底）
    let mut att_cands: Vec<(String, PathBuf)> = Vec::new();
    for a in &atts {
        if a.tier == 0 {
            continue; // db-missing：只有元数据行，没有文件可传/可下
        }
        let key_rel = att_cloud_rel(&a.file_path, a.tier, a.cloud_key.as_deref());
        // cloud_key 为完整对象键（相对 prefix）；本地按**库内保留区**落盘（A1'：`_attachments/…`）
        att_cands.push((
            att_object_key(cfg, &key_rel),
            root.join(manifest::disk_rel_path(&a.file_path)),
        ));
    }
    Ok(att_cands)
}

/// 附件差集（Tier1–4）：算出"要下哪些对象 + 各自落点"，顺带给出 HEAD 失败项。
///
/// 从 `sync_down` 里抽出来只为**让按需下载能整段跳过**（原来它和数据/索引逻辑缠在同一个
/// 函数体里，加个 `if` 会把它包成 90 行的条件块，读的人分不清哪段是"下行"哪段是"附件"）。
///
/// **D5（LWW §3.6，2026-10-17 用户拍板）**：判据从「本地文件在不在」改成
/// 「**本地 md5 ≠ 云端对象 md5 ⇒ 云端胜**」。旧判据下「B 本地已有同名附件 ⇒ 永远拉不到」
/// （`if !local.exists()`），多写者下静默分叉且两侧都无副本。
/// 新规则：不一致就**覆盖本地版**、**不旁置、不进 `_conflicts/`**。
/// 代价（已登记 §6 第 4 条）：判据只有"一样/不一样"、没有"谁更新"⇒ 本端手改的附件会被覆盖，
/// 且同步顺序是 down→up，本地改动连抢跑机会都没有。开放附件编辑前必须改判（附件行记 md5 ⇒ v7）。
async fn plan_attachment_downloads(
    store: &dyn ObjectStore,
    cfg: &SyncSettings,
    att_cands: Vec<(String, PathBuf)>,
) -> Result<(Vec<(String, PathBuf)>, usize, Vec<SyncFailure>), String> {
    // 本地已有文件的 md5 一次性批量算（与上行同一路子，`spawn_blocking`；总量 ~14 MB）
    let local_paths: Vec<PathBuf> = att_cands
        .iter()
        .filter(|(_, p)| p.is_file())
        .map(|(_, p)| p.clone())
        .collect();
    let local_md5s: HashMap<String, String> = crate::util::spawn_blocking(move || {
        let mut m = HashMap::new();
        for p in local_paths {
            if let Ok(h) = manifest::md5_file(&p) {
                m.insert(p.to_string_lossy().to_string(), h);
            }
        }
        m
    })
    .await
    .map_err(|e| e.to_string())?;

    // 每个附件一次 HEAD 取云端 `content-md5`（与上行 `sync.rs` 的 HEAD 判跳过同一取法）。
    // 之所以逐个小对象 HEAD：附件在清单里**不带 md5**，云端指纹只能现场问；带并发，代价可接受。
    let md5_lookup = &local_md5s;
    let heads = stream::iter(att_cands.into_iter().map(|(key, local)| {
        let md5_lookup = md5_lookup;
        async move {
            let local_md5 = md5_lookup
                .get(local.to_string_lossy().as_ref())
                .cloned();
            let cloud_md5 = match store.head(&key).await {
                Ok(Some(h)) => h.meta("content-md5").cloned(),
                Ok(None) => None, // 清单有行、对象不在：不主动删本地（宁可留着也不凭空毁数据）
                Err(e) => return Err((key, format!("HEAD 失败: {e}"))),
            };
            Ok::<_, (String, String)>((key, local, local_md5, cloud_md5))
        }
    }))
    .buffer_unordered(cfg.concurrency.max(1) as usize)
    .collect::<Vec<_>>()
    .await;

    let mut att_downloads: Vec<(String, PathBuf)> = Vec::new();
    let mut att_overwritten = 0usize;
    let mut failures: Vec<SyncFailure> = Vec::new();
    for h in heads {
        match h {
            Ok((key, local, local_md5, cloud_md5)) => {
                let need = match (&local_md5, &cloud_md5) {
                    (None, _) => true,             // 本地没有 ⇒ 下载
                    (Some(_), None) => false,      // 云端没有对象 ⇒ 保住本地
                    (Some(l), Some(c)) => l != c,  // D5：不一致 ⇒ 云端胜
                };
                if need {
                    if local_md5.is_some() {
                        att_overwritten += 1;
                    }
                    att_downloads.push((key, local));
                }
            }
            Err((key, reason)) => failures.push(SyncFailure {
                key,
                reason,
                retryable: true,
            }),
        }
    }
    Ok((att_downloads, att_overwritten, failures))
}

/// 附件云端对象键（**相对 prefix**）：清单 `cloud_key` 优先；未回填时按 tier + `file_path` 推。
///
/// 抽成函数是因为"按需拉取"与"全库下行"必须用**同一个键**：两处各写一遍，
/// 一旦推法分叉，症状是"全量下行能拿到附件、按需拉取 404"。
fn att_cloud_rel(file_path: &str, tier: i64, stored: Option<&str>) -> String {
    if let Some(k) = stored {
        return k.to_string();
    }
    let seg = match file_path.strip_prefix("attachments/") {
        Some(s) => s.to_string(),
        None => file_path.to_string(),
    };
    if tier == 4 {
        format!("{KEY_NATIVE}/_unlinked_attachments/{seg}")
    } else {
        format!("{KEY_NATIVE}/attachments/{seg}")
    }
}

/// 单篇拉取结果（`note_fetch` 的返回体）
#[derive(Debug, Clone, serde::Serialize)]
pub struct FetchReport {
    pub guid: String,
    /// false = 本地本来就有（且与清单一致）⇒ **零网络**
    pub fetched: bool,
    pub bytes: u64,
    /// 本篇随之拉下的附件数
    pub attachments: usize,
    /// 派生索引是否已补齐该篇正文（false = 见 `warnings`；**不是**拉取失败）
    pub index_updated: bool,
    pub warnings: Vec<String>,
}

/// **按需下载**：把清单里的一篇从云端拉到本地（含它的附件），并补齐派生索引。
///
/// 调用时机 = 用户选中一篇笔记（`Reader.vue` 在渲染 iframe **之前**）。它是"打开一篇"的
/// 预热，不是"同步"：**不改清单一个字**（不置脏、不铸版、不碰 `synced_revision`），
/// 因而绝不会把本机误标成"有待上行内容"，也不会推高任何水位。
///
/// 判据（按顺序）：
/// 1. 清单无此行 ⇒ `NOTE_NOT_FOUND`（本地库根本没见过这一篇）；
/// 2. 本地已有该包且**体积 + MD5 都与清单相符** ⇒ `fetched=false` 直接返回（**零网络**）；
/// 3. 本地该行**脏**（`dirty_info`/`dirty_data`）⇒ 绝不覆盖，带 warning 返回 ——
///    那是本机还没上行的改动，用云端版盖掉就是静默丢数据；
/// 4. 否则 `GET native/notes/{GUID}` → **校验 MD5** → 原子落盘。
///
/// `store == None`（云同步未启用/未初始化）**只在第 4 步才致命**：读一篇本机已有的笔记
/// 不该被"没配云"挡住 —— 那样按需模式会让整个库在断网/未配置时全黑。
///
/// 为什么第 4 步必须校验 MD5：清单描述的是"这一篇应该是什么"，云端对象是"实际给了什么"。
/// 两者不一致时若照写，读路径会拿到一篇**内容与清单不符**的笔记，`verify-library --deep`
/// 事后才报——那时已经不知道是哪一步写坏的。
pub async fn fetch_note(
    store: Option<&dyn ObjectStore>,
    cfg: &SyncSettings,
    root: &Path,
    index_db: &Path,
    guid: &str,
) -> Result<FetchReport, String> {
    let g = guid.trim().trim_matches(['{', '}']).to_string();
    let conn = manifest::open_readonly(root)?;
    let note = manifest::load_one_note(&conn, &g)?
        .ok_or_else(|| format!("NOTE_NOT_FOUND: 清单里没有 {g}（可能已被删除或本机尚未下行）"))?;
    if crate::library::is_unsafe_rel_path(&note.exported_path) {
        return Err(format!("PATH_UNSAFE: 清单落点不安全 {}", note.exported_path));
    }
    let dest = root.join(&note.exported_path);
    let mut rep = FetchReport {
        guid: g.clone(),
        fetched: false,
        bytes: 0,
        attachments: 0,
        index_updated: false,
        warnings: Vec::new(),
    };

    // —— 本地文件已齐全（存在 + 体积相符）⇒ **零网络**（§7.6 第 1 条）
    let files = manifest::load_note_files_one(&conn, &g)?;
    let file_ok = |f: &manifest::NoteFile| -> bool {
        dest.join(&f.rel_path)
            .metadata()
            .map(|m| m.len() as i64 == f.size)
            .unwrap_or(false)
    };
    let already = !files.is_empty() && files.iter().all(&file_ok);
    if already {
        rep.index_updated = refresh_one_note_index_async(root, index_db, &g, &mut rep.warnings).await;
        return Ok(rep);
    }
    
    // —— 本机脏 ⇒ 不覆盖。本地文件在就说"已在本机（有未上行改动）"，不在则明 确报缺。
    let dirty = manifest::load_unsynced_note_guids(&conn)?.contains(&g);
    if dirty {
        if dest.is_dir()
            && dest
                .join(manifest::NOTE_BODY)
                .is_file()
        {
            rep.warnings.push(
                "本机这一篇有未同步的改动，未用云端版覆盖（先上行，或到写入端处理）".to_string(),
            );
            rep.index_updated = refresh_one_note_index_async(root, index_db, &g, &mut rep.warnings).await;
            return Ok(rep);
        }
        return Err(format!(
            "NOTE_PACKAGE_MISSING: {g} 有未上行的改动但磁盘上没有笔记目录（清单 {}）——请在写入端恢复后再同步",
            note.exported_path
        ));
    }
    
    // —— 文件级补齐：资源先、正文最后（§7.6 第 3 条）
    let store = store.ok_or_else(|| {
        format!(
            "SYNC_DISABLED: {g} 还没下载到本机，而云同步未启用/未初始化 —— 无法从云端拉取\
             （本地已下载的篇不受影响）"
        )
    })?;
    if files.is_empty() {
        return Err(format!(
            "{}: {g} 在清单里没有文件表（{} 可能是旧库或手工改库）——请重建清单",
            manifest::ERR_NOTE_FILE_SET_INVALID,
            note.exported_path
        ));
    }
    let mut need: Vec<&manifest::NoteFile> = files.iter().filter(|f| !file_ok(f)).collect();
    need.sort_by_key(|f| if f.is_body { 1 } else { 0 });
    for f in need {
        let Some(snap) = f.snapshot.as_deref() else {
            return Err(format!(
                "SYNC_SNAPSHOT_MISSING: {} 在清单里没有快照号（{g}），无法从云端取",
                f.rel_path
            ));
        };
        let key = cfg.cloud_key(&format!(
            "{KEY_NATIVE}/notes/{}/s{}/{}",
            braced(&g),
            snap,
            f.rel_path
        ));
        let bytes = store
            .get(&key)
            .await
            .map_err(|e| format!("SYNC_NOTE_FETCH_FAILED: 云端对象读取失败（{key}）: {e}"))?;
        let actual = format!("{:x}", Md5::digest(&bytes));
        if actual != f.md5 {
            return Err(format!(
                "SYNC_FILE_MD5_MISMATCH: 云端对象 {actual} ≠ 清单 {}（{key}）——\
                 拒写，避免把与清单不符的文件落到本地",
                f.md5
            ));
        }
        let target = dest.join(&f.rel_path);
        let n = bytes.len() as u64;
        crate::util::spawn_blocking(move || write_atomic(&target, &bytes))
            .await
            .map_err(|e| e.to_string())??;
        rep.fetched = true;
        rep.bytes += n;
    }
    // 刷新 stat 缓存（新落盘的文件）
    if let Some(db) = crate::local_state::open_opt(root) {
        for f in &files {
            if let Ok(meta) = std::fs::symlink_metadata(dest.join(&f.rel_path)) {
                let _ = crate::local_state::put_file_stat(
                    &db,
                    &g,
                    &f.rel_path,
                    &crate::local_state::StatEntry {
                        size: meta.len() as i64,
                        mtime_ns: crate::local_state::mtime_ns(&meta),
                        md5: f.md5.clone(),
                    },
                );
            }
        }
    }
    
    // —— 随篇附件（best effort：附件拉失败不该让"读正文"失败）
    //    先同步读出该篇的附件行（同上：`&Connection` 不能进 async），再交给 async 去拉。
    let att_rows = note_attachment_rows(&conn, &g);
    drop(conn);
    let (n_att, att_warns) = fetch_note_attachments(store, cfg, root, att_rows).await;
    rep.attachments = n_att;
    rep.warnings.extend(att_warns);

    rep.index_updated = refresh_one_note_index_async(root, index_db, &g, &mut rep.warnings).await;
    crate::util::append_sync_log(&format!(
        "按需拉取 {g} → {}（{} B，附件 {} 个，索引{}）",
        note.exported_path,
        rep.bytes,
        rep.attachments,
        if rep.index_updated { "已补齐" } else { "未补齐" }
    ));
    Ok(rep)
}

/// [`refresh_one_note_index`] 的异步包装（本地 SQLite + 开 zip ⇒ 离开 async 线程）。
async fn refresh_one_note_index_async(
    root: &Path,
    index_db: &Path,
    guid: &str,
    warnings: &mut Vec<String>,
) -> bool {
    let lib = root.to_path_buf();
    let idx = index_db.to_path_buf();
    let g = guid.to_string();
    let res = crate::util::spawn_blocking(move || {
        let mut w = Vec::new();
        let ok = refresh_one_note_index(&lib, &idx, &g, &mut w);
        (ok, w)
    })
    .await;
    match res {
        Ok((ok, ws)) => {
            warnings.extend(ws);
            ok
        }
        Err(e) => {
            warnings.push(format!("单篇索引更新任务失败: {e}"));
            false
        }
    }
}

/// 单篇索引补齐：正文刚到本地，索引里那一行必须补上（否则"打开即读"而"搜不到"）。
///
/// 失败**不致命**：包已经落盘，读路径正常；索引可随时重建。故返回 bool + 一条 warning。
fn refresh_one_note_index(
    root: &Path,
    index_db: &Path,
    guid: &str,
    warnings: &mut Vec<String>,
) -> bool {
    if !index_db.is_file() {
        warnings.push("派生索引尚未构建，本篇正文暂未进检索（可在设置里重建索引）".to_string());
        return false;
    }
    let lib = root.to_path_buf();
    let idx = index_db.to_path_buf();
    let g = guid.to_string();
    match crate::library::LibraryResolver::new(lib.clone()) {
        Ok(r) => match crate::indexer::update_library_note_index(&lib, Arc::new(r), &idx, &g) {
            Ok(ws) => {
                warnings.extend(ws);
                true
            }
            Err(e) => {
                warnings.push(format!("单篇索引更新失败（重建索引即可修复）: {e}"));
                false
            }
        },
        Err(e) => {
            warnings.push(format!("清单不可读，单篇索引未更新: {e}"));
            false
        }
    }
}

/// 该篇的附件行：`(file_path, tier, cloud_key)`（`attachment` 直挂 + `attachment_doc` 多归属）。
///
/// 同步读、不进 async：`rusqlite::Connection` 不是 `Sync`，把它借进 async 函数会让上层的
/// `Future: Send` 边界直接编译失败。
fn note_attachment_rows(
    conn: &rusqlite::Connection,
    guid: &str,
) -> Result<Vec<(String, i64, Option<String>)>, String> {
    let mut st = conn
        .prepare(
            "SELECT file_path, tier, cloud_key FROM attachment WHERE document_guid = ?1
             UNION
             SELECT a.file_path, a.tier, a.cloud_key
             FROM attachment a JOIN attachment_doc d ON a.file_path = d.file_path
             WHERE d.document_guid = ?1",
        )
        .map_err(|e| format!("附件清单不可读（正文已拉到，附件未拉）: {e}"))?;
    let rows = st
        .query_map([guid], |r| Ok((r.get(0)?, r.get::<_, i64>(1)?, r.get(2)?)))
        .map_err(|e| e.to_string())?
        .flatten()
        .collect();
    Ok(rows)
}

/// 把**某一篇**的附件从云端拉到本地（按需下载的"随篇"部分）。
///
/// 与 [`plan_attachment_downloads`] 的区别：范围只限这一篇，且**不做 D5 的"云端胜"覆盖** ——
/// 本地已有同名文件就跳过（本机上的那份可能是用户在别处改过的，覆盖收益远小于风险）。
/// 返回 `(成功拉取数, warnings)`；**永不失败**（正文已经拉到，附件是加分项）。
async fn fetch_note_attachments(
    store: &dyn ObjectStore,
    cfg: &SyncSettings,
    root: &Path,
    rows: Result<Vec<(String, i64, Option<String>)>, String>,
) -> (usize, Vec<String>) {
    let mut warnings: Vec<String> = Vec::new();
    let rows = match rows {
        Ok(r) => r,
        Err(e) => return (0, vec![e]),
    };
    let mut n = 0usize;
    for (file_path, tier, cloud_key) in rows {
        if tier == 0 {
            continue; // db-missing：只有元数据，云端也没有对象
        }
        let dest = root.join(manifest::disk_rel_path(&file_path));
        if dest.is_file() {
            continue; // 已有就不动（见函数头注释）
        }
        let key = att_object_key(cfg, &att_cloud_rel(&file_path, tier, cloud_key.as_deref()));
        match store.get(&key).await {
            Ok(bytes) => match write_atomic(&dest, &bytes) {
                Ok(()) => n += 1,
                Err(e) => warnings.push(format!("附件落盘失败（{file_path}）: {e}")),
            },
            Err(e) => warnings.push(format!("附件拉取失败（{file_path}）: {e}")),
        }
    }
    (n, warnings)
}

// ---------------------------------------------------------------- 版本历史（§8.3）

/// 历史列表项：在 [`crate::history::VersionSummary`] 上补 `is_current`。
#[derive(Debug, Clone, Serialize)]
pub struct HistoryEntry {
    pub revision: u64,
    pub digest: String,
    pub bytes: u64,
    pub last_modified: Option<String>,
    /// 摘要 == 本端清单 `exported_md5` ⇒ 这就是当前版本
    pub is_current: bool,
}

/// 列出某篇的历史版本（按提交号倒序）。
///
/// **本地不缓存历史列表**（I9）：每次都要联网 `LIST`，正常同步从不下载版本记录。
/// 已删除的篇没有 `note` 行 ⇒ `HISTORY_NOT_FOUND`（找回内容请用回收站，§8.4）。
pub async fn list_history(
    store: &dyn ObjectStore,
    cfg: &SyncSettings,
    root: &Path,
    guid: &str,
    limit: Option<usize>,
) -> Result<Vec<HistoryEntry>, String> {
    let g = guid.trim().trim_matches(['{', '}']).to_string();
    let conn = manifest::open_readonly(root)?;
    let note = manifest::load_one_note(&conn, &g)?.ok_or_else(|| {
        format!(
            "{}: 清单里没有 {g}（已删除的篇请用回收站找回）",
            crate::history::ERR_HISTORY_NOT_FOUND
        )
    })?;
    let current = note.exported_md5.clone();
    drop(conn);
    let list = crate::history::list_versions(store, cfg, &g, limit).await?;
    Ok(list
        .into_iter()
        .map(|v| HistoryEntry {
            is_current: v.digest == current,
            revision: v.revision,
            digest: v.digest,
            bytes: v.bytes,
            last_modified: v.last_modified,
        })
        .collect())
}

/// 读取一条历史版本记录（`digest` 可由 [`list_history`] 取得；缺省取该提交号的唯一一条）
pub async fn read_history(
    store: &dyn ObjectStore,
    cfg: &SyncSettings,
    guid: &str,
    revision: u64,
) -> Result<crate::history::VersionRecord, String> {
    let g = guid.trim().trim_matches(['{', '}']).to_string();
    let list = crate::history::list_versions(store, cfg, &g, None).await?;
    let Some(sum) = list.iter().find(|v| v.revision == revision) else {
        return Err(format!(
            "{}: 提交 {revision} 不存在或已过保留期",
            crate::history::ERR_HISTORY_NOT_FOUND
        ));
    };
    crate::history::read_version(store, cfg, &g, revision, &sum.digest).await
}

/// 历史恢复报告（§8.3；`--dry-run` 也用它）
#[derive(Debug, Clone, Serialize)]
pub struct RestoreReport {
    pub guid: String,
    pub revision: u64,
    pub digest: String,
    pub exported_path: String,
    pub dry_run: bool,
    /// 恢复出的内容与当前完全一致 ⇒ 未写盘、未提交
    pub already_current: bool,
    pub files_total: usize,
    /// 需要从云端下载 / 从本地拷贝的文件数
    pub files_write: usize,
    /// 本地已有同内容、直接复用（零 GET）
    pub files_reuse: usize,
    pub bytes_write: u64,
    /// `_trash/restore/...` 备份目录（相对库根）；无旧目录时为 None
    pub backup_rel: Option<String>,
    /// 清单是否已写入恢复意图（dry-run / already_current 时 false）
    pub committed: bool,
    pub index_updated: bool,
    pub warnings: Vec<String>,
}

/// **恢复某个内容版本**（§8.3）。恢复的是**内容**，落点仍是当前 `exported_path`。
///
/// 流程（与设计稿 §8.3 逐步对应）：
/// 1. 前置：`note` 存在、本端不脏、先 `sync_down` 对齐远端；
/// 2. `GET versions/{rev}-{digest}.json` 并自校验（摘要/路径/快照）；
/// 3. 预检每个文件：本地同 md5 直接复用；否则 `HEAD` 快照对象，缺失 ⇒ `RESTORE_OBJECT_MISSING`
///    （**整次放弃**，不允许半恢复）；
/// 4. 同父卷临时目录 `.zhiluo-restore-*` 内物化（资源先、正文最后）；
/// 5. 旧目录 rename 进 `_trash/restore/{date}/{guid}-{rev}/` 备份，临时目录 rename 就位；
/// 6. 清单事务：回填历史文件表 + `exported_md5/size` + 置脏（`synced_revision` 不变）；
/// 7. 刷新 stat 缓存、重建该篇索引、清 `pending_restore`。
///
/// **通常零对象上传**：历史行带着快照号，下一轮上行走 `reusable`（HEAD 命中即零上传）。
pub async fn restore_version(
    store: &dyn ObjectStore,
    cfg: &SyncSettings,
    root: &Path,
    index_db: &Path,
    guid: &str,
    revision: u64,
    dry_run: bool,
) -> Result<RestoreReport, String> {
    let g = guid.trim().trim_matches(['{', '}']).to_string();

    // ——— 1. 前置判据 ———
    ensure_conflict_strategy(cfg)?;
    let conn = manifest::open_and_migrate(root)?;
    let note0 = manifest::load_one_note(&conn, &g)?.ok_or_else(|| {
        format!("RESTORE_NOTE_NOT_FOUND: 清单里没有 {g}（已删除的篇请用回收站找回）")
    })?;
    if crate::library::is_unsafe_rel_path(&note0.exported_path) {
        return Err(format!(
            "SYNC_PATH_UNSAFE: 清单落点不安全 {}",
            note0.exported_path
        ));
    }
    if manifest::load_unsynced_note_guids(&conn)?.contains(&g) {
        return Err(
            "RESTORE_LOCAL_DIRTY: 本篇有未同步的改动（dirty_info/dirty_data 非 0）——\
             先上行或撤销改动，再恢复历史版本"
                .into(),
        );
    }
    drop(conn);
    // 先对齐远端：不一致时恢复出来的清单行会把别人刚提交的内容顶掉
    sync_down(store, cfg, root, noop_progress())
        .await
        .map_err(|e| format!("RESTORE_REQUIRES_SYNC: 恢复前必须与云端对齐，下行失败: {e}"))?;

    // ——— 2. 取并校验版本记录 ———
    let rec = read_history(store, cfg, &g, revision).await?;
    let conn = manifest::open_and_migrate(root)?;
    let note = manifest::load_one_note(&conn, &g)?.ok_or_else(|| {
        format!("RESTORE_NOTE_NOT_FOUND: 下行后清单里没有 {g}（可能刚被删除）")
    })?;
    let dest = root.join(&note.exported_path);
    let exported_path = note.exported_path.clone();
    let current_digest = note.exported_md5.clone();
    // 预检要 `HEAD`（await）—— `rusqlite::Connection` 不是 `Sync`，不得跨越 await 存活
    drop(conn);
    let mut rep = RestoreReport {
        guid: g.clone(),
        revision,
        digest: rec.digest.clone(),
        exported_path: exported_path.clone(),
        dry_run,
        already_current: false,
        files_total: rec.files.len(),
        files_write: 0,
        files_reuse: 0,
        bytes_write: 0,
        backup_rel: None,
        committed: false,
        index_updated: false,
        warnings: Vec::new(),
    };

    // ——— 3. 预检：可复用的本地文件 / 需下载 / 缺对象 ———
    // 资源先、正文最后（§4.2 写路径三律：正文落盘即等于“这篇已写好”）
    let mut ordered: Vec<&manifest::NoteFile> = rec.files.iter().collect();
    ordered.sort_by_key(|f| if f.is_body { 1 } else { 0 });
    let mut reuse: HashMap<String, ()> = HashMap::new();
    for f in &ordered {
        let lp = dest.join(&f.rel_path);
        if manifest::md5_file(&lp).ok().as_deref() == Some(f.md5.as_str()) {
            reuse.insert(f.rel_path.clone(), ());
            rep.files_reuse += 1;
            continue;
        }
        let Some(snap) = f.snapshot.as_deref() else {
            return Err(format!(
                "RESTORE_OBJECT_MISSING: {} 在版本记录里没有快照号 —— 无法取回（整次放弃）",
                f.rel_path
            ));
        };
        let key = cfg.cloud_key(&format!(
            "{KEY_NATIVE}/notes/{}/s{}/{}",
            braced(&g),
            snap,
            f.rel_path
        ));
        match store.head(&key).await? {
            Some(_) => {
                rep.files_write += 1;
                rep.bytes_write += f.size.max(0) as u64;
            }
            None => {
                return Err(format!(
                    "RESTORE_OBJECT_MISSING: 快照对象已不存在（{key}）——\
                     可能已过保留期，整次放弃，未碰磁盘"
                ))
            }
        }
    }

    // 与当前完全一致 ⇒ 不写盘、不提交
    if rec.digest == current_digest && rep.files_write == 0 {
        rep.already_current = true;
        rep.index_updated =
            refresh_one_note_index_async(root, index_db, &g, &mut rep.warnings).await;
        return Ok(rep);
    }
    if dry_run {
        return Ok(rep);
    }

    // ——— 4. 临时目录物化 ———
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let tmp_rel = format!(".zhiluo-restore-{g}-{}", &tag[..8]);
    let tmp_abs = root.join(&tmp_rel);
    let build = async {
        if tmp_abs.exists() {
            std::fs::remove_dir_all(&tmp_abs).map_err(|e| e.to_string())?;
        }
        std::fs::create_dir_all(&tmp_abs).map_err(|e| e.to_string())?;
        for f in &ordered {
            let target = tmp_abs.join(&f.rel_path);
            if reuse.contains_key(&f.rel_path) {
                if let Some(p) = target.parent() {
                    std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
                }
                std::fs::copy(dest.join(&f.rel_path), &target).map_err(|e| e.to_string())?;
                continue;
            }
            let snap = f.snapshot.as_deref().ok_or_else(|| {
                format!("RESTORE_OBJECT_MISSING: {} 缺快照号", f.rel_path)
            })?;
            let key = cfg.cloud_key(&format!(
                "{KEY_NATIVE}/notes/{}/s{}/{}",
                braced(&g),
                snap,
                f.rel_path
            ));
            let bytes = store
                .get(&key)
                .await
                .map_err(|e| format!("RESTORE_FETCH_FAILED: {key}: {e}"))?;
            let actual = format!("{:x}", Md5::digest(&bytes));
            if actual != f.md5 {
                return Err(format!(
                    "SYNC_FILE_MD5_MISMATCH: 云端对象 {actual} ≠ 记录 {}（{key}）——拒写",
                    f.md5
                ));
            }
            write_atomic(&target, &bytes)?;
        }
        Ok::<(), String>(())
    };
    if let Err(e) = build.await {
        let _ = std::fs::remove_dir_all(&tmp_abs);
        return Err(e);
    }

    // ——— 5. 原子换入（先备份旧目录，再换入；崩溃由 pending_restore 兜底）———
    //
    // `db` 与 `mark` 闭包握着 rusqlite 句柄（非 `Send`）—— 整段收进块内，**不跨越任何 await**。
    let backup_rel = format!("_trash/restore/{}/{}-{}", today_utc(), g, revision);
    let had_old = {
        let backup_abs = root.join(&backup_rel);
        let db = crate::local_state::open_opt(root);
        let mark = |phase: &str| {
            if let Some(db) = &db {
                let _ = crate::local_state::set_pending_restore(
                    db,
                    &crate::local_state::PendingRestore {
                        document_guid: g.clone(),
                        revision: revision as i64,
                        digest: rec.digest.clone(),
                        tmp_rel: tmp_rel.clone(),
                        backup_rel: backup_rel.clone(),
                        target_rel: exported_path.clone(),
                        phase: phase.to_string(),
                    },
                );
            }
        };
        mark("swapping");
        let had_old = dest.exists();
        if had_old {
            if let Some(p) = backup_abs.parent() {
                std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
            }
            if let Err(e) = std::fs::rename(&dest, &backup_abs) {
                let _ = std::fs::remove_dir_all(&tmp_abs);
                if let Some(db) = &db {
                    let _ = crate::local_state::clear_pending_restore(db, &g);
                }
                return Err(format!("RESTORE_SWAP_FAILED: 旧目录无法旁置: {e}"));
            }
        }
        if let Err(e) = std::fs::rename(&tmp_abs, &dest) {
            // 回滚：把备份搬回原位，绝不把这篇留在“目录不存在”状态
            if had_old {
                let _ = std::fs::rename(&backup_abs, &dest);
            }
            let _ = std::fs::remove_dir_all(&tmp_abs);
            if let Some(db) = &db {
                let _ = crate::local_state::clear_pending_restore(db, &g);
            }
            return Err(format!("RESTORE_SWAP_FAILED: 临时目录无法换入: {e}"));
        }
        mark("swapped");
        had_old
    };
    rep.backup_rel = had_old.then(|| backup_rel.clone());

    // ——— 6. 清单事务：历史文件表 + 摘要/体积 + 置脏（synced_revision 不变）———
    let size: i64 = rec.files.iter().map(|f| f.size).sum();
    let now_utc = manifest::format_utc(SystemTime::now());
    {
        let conn = manifest::open_and_migrate(root)?;
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        manifest::replace_note_files(&tx, &g, &rec.files)?;
        tx.execute(
            "UPDATE note SET exported_size=?2, exported_md5=?3, exported_at=?4 WHERE guid=?1",
            rusqlite::params![g, size, rec.digest, now_utc],
        )
        .map_err(|e| e.to_string())?;
        manifest::mark_note_dirty(&tx, &g, true, true)?;
        tx.commit().map_err(|e| e.to_string())?;
    }
    rep.committed = true;

    // ——— 7. 刷 stat 缓存、清标记（同样是句柄块，不跨越 await）———
    {
        if let Some(db) = crate::local_state::open_opt(root) {
            let _ = crate::local_state::drop_note_stats(&db, &g);
            for f in &rec.files {
                if let Ok(meta) = std::fs::symlink_metadata(dest.join(&f.rel_path)) {
                    let _ = crate::local_state::put_file_stat(
                        &db,
                        &g,
                        &f.rel_path,
                        &crate::local_state::StatEntry {
                            size: meta.len() as i64,
                            mtime_ns: crate::local_state::mtime_ns(&meta),
                            md5: f.md5.clone(),
                        },
                    );
                }
            }
            let _ = crate::local_state::clear_pending_restore(&db, &g);
        }
    }
    rep.index_updated =
        refresh_one_note_index_async(root, index_db, &g, &mut rep.warnings).await;
    crate::util::append_sync_log(&format!(
        "历史恢复 {g} → 提交 {}（{} B；写 {} / 复用 {} 个文件{}）",
        revision,
        size,
        rep.files_write,
        rep.files_reuse,
        rep.backup_rel
            .as_deref()
            .map(|b| format!("，旧版备份 {b}"))
            .unwrap_or_default()
    ));
    Ok(rep)
}

// ---------------------------------------------------------------- 首次初始化（§8.3）

/// 写入端初始化（§7.3）：**校验库就绪 → 全量上行**（U2 后不再有"先导出"这一步）。
/// **后台执行**（Q16）。
///
/// 库要由导入 / 设置数据目录那一步先建好（CLI 侧是 `build-md-library` / `export-zips`）。
/// 两件事分开的好处：初始化**不再依赖 `source_dir`**（源可选、可弃，§8.3），
/// 而且"同步"与"造库"的失败原因不再混在一条链路里（用户看到的错误各不相同）。
pub async fn bootstrap_export(
    store: &dyn ObjectStore,
    cfg: &SyncSettings,
    root: &Path,
    progress: ProgressFn,
) -> Result<SyncReport, String> {
    if !manifest::manifest_path(root).is_file() {
        return Err(
            "SYNC_NO_MANIFEST: 库清单 export.db 缺失 —— 同步根即库根，请先建立笔记库（导入为知笔记，\
             或把已有导出根设为数据目录）后再初始化"
                .into(),
        );
    }
    // 【真云 GUI 实测发现（2026-09-20）】初始化 ≠ 普通上行：
    // 闩全清的库（例如曾同步到旧远端、现把桶/前缀指向全新空远端）走 sync_up 会命中
    // 「D==∅ ⇒ 不铸版不提交」早退分支 —— 云端零对象、却照样返回成功，
    // `init_cloud_sync` 随即置 `initialized=true`（状态谎报：此后 down 必报
    // SYNC_NO_MANIFEST、up 永远无动作，客户端卡死在"已初始化的空远端"上）。
    // 初始化的语义是「把本库完整铸版为远端 rev1」⇒ 远端无清单时全库置脏再上行。
    if fetch_remote_manifest(store, cfg, root).await?.is_none() {
        // 按需模式的这台机器**没有**笔记包可当"云端初始来源"：清单是全的、包几乎一个都没有。
        // 此时"全库置脏再上行"只会得到成片的"文件不存在"，还会把云端铸成一份指向空对象的清单。
        if cfg.notes_on_demand() {
            let conn = manifest::open_readonly(root)?;
            let notes = manifest::load_notes(&conn)?;
            let present = notes
                .values()
                .filter(|n| root.join(&n.exported_path).is_file())
                .count();
            if !notes.is_empty() && present == 0 {
                return Err(format!(
                    "SYNC_INIT_NEEDS_LOCAL_NOTES: 本机是「笔记下载=按需」且 {} 篇笔记一个都没下载 —— \
                     不能作为云端的初始来源。请在**全量**模式（或已有完整库的那台机器）上初始化云端，\
                     本机随后同步即可",
                    notes.len()
                ));
            }
        }
        let conn = manifest::open_and_migrate(root)?;
        let n = manifest::mark_all_notes_dirty(&conn)?;
        let a = manifest::mark_all_attachments_dirty(&conn)?;
        crate::util::append_sync_log(&format!(
            "初始化：远端无清单，全库置脏（笔记 {n} 篇、附件 {a} 行）后全量铸版上行"
        ));
    }
    sync_up(store, cfg, root, progress).await
}

/// 只读端初始化（§7.3）：拉清单 → 差量下行 → 建库索引（§8.3）
pub async fn bootstrap_reader(
    store: &dyn ObjectStore,
    cfg: &SyncSettings,
    root: &Path,
    progress: ProgressFn,
) -> Result<SyncReport, String> {
    sync_down(store, cfg, root, progress).await
}

// ---------------------------------------------------------------- _trash GC（§6.4 / Q8）

#[derive(Debug, Clone, Serialize)]
pub struct GcReport {
    pub removed: usize,
    pub bytes: u64,
    pub kept: usize,
}

/// 物理清理 `_trash/` 下超期项。幂等；单条失败记 warning 不中断；
/// 删除前 canonicalize 校验目标在 `_trash/` 之内（防路径穿越）。
pub fn gc_trash(local_root: &Path, days: u64) -> Result<GcReport, String> {
    let trash_dir = local_root.join("_trash");
    let mut rep = GcReport { removed: 0, bytes: 0, kept: 0 };
    if !trash_dir.is_dir() {
        return Ok(rep);
    }
    let trash_canon = trash_dir.canonicalize().unwrap_or_else(|_| trash_dir.clone());
    let today = today_utc();
    let mut warnings = Vec::new();

    let date_dirs: Vec<PathBuf> = std::fs::read_dir(&trash_dir)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    for dir in date_dirs {
        let name = dir.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
        // 目录名即移除日期（比 mtime 可靠——拷贝/解压不丢）；解析失败回退 mtime
        let age_days = match parse_date(&name) {
            Some(d) => {
                let (ty, tm, td) = today_ymd();
                let now_d = days_from_civil(ty, tm, td);
                now_d.saturating_sub(d)
            }
            None => dir_age_days(&dir) as i64,
        };
        if age_days < days as i64 {
            rep.kept += count_files(&dir);
            continue;
        }
        let _ = today; // today 仅用于推导（上面已用）
        let _ = &name;
        remove_tree_if_inside(&dir, &trash_canon, &mut rep, &mut warnings);
    }
    if !warnings.is_empty() {
        crate::util::append_sync_log(&warnings.join("\n"));
    }
    Ok(rep)
}

/// 物理清理 `_conflicts/` 下超期留档（v6，`docs/版本2.md·第一篇` §7 第 5 条）。
///
/// 与 [`gc_trash`] 的两处差别：
/// - `_conflicts/` 是**扁平**的（`{guid}_{rev}.zip` / `{guid}_{rev}_local.zip`，无日期目录）
///   ⇒ 按**文件 mtime** 计龄，而不是解析目录名；
/// - 只删文件、不递归删目录（认不出的子目录一律 `kept`，宁可留着也不误删）。
///
/// 与 `_trash/` GC 一样**只动物理文件、不写清单** —— 因此不影响任何判据
/// （留档本就不入清单、不进索引）。删除前 canonicalize 校验目标在 `_conflicts/` 之内。
pub fn gc_conflicts(local_root: &Path, days: u64) -> Result<GcReport, String> {
    let dir = local_root.join(CONFLICT_DIR);
    let mut rep = GcReport { removed: 0, bytes: 0, kept: 0 };
    if !dir.is_dir() {
        return Ok(rep);
    }
    let dir_canon = dir.canonicalize().unwrap_or_else(|_| dir.clone());
    let mut warnings = Vec::new();
    let entries: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path())
        .collect();
    for p in entries {
        if !p.is_file() {
            rep.kept += 1; // 认不出的子目录：不动
            continue;
        }
        if dir_age_days(&p) < days {
            rep.kept += 1;
            continue;
        }
        let Ok(canon) = p.canonicalize() else {
            warnings.push(format!("GC 跳过（无法解析路径 {}）", p.display()));
            continue;
        };
        if !canon.starts_with(&dir_canon) {
            warnings.push(format!("GC 拒绝删除 _conflicts 之外的路径: {}", p.display()));
            continue;
        }
        let sz = p.metadata().map(|m| m.len()).unwrap_or(0);
        if std::fs::remove_file(&canon).is_ok() {
            rep.removed += 1;
            rep.bytes += sz;
        } else {
            warnings.push(format!("GC 删除失败: {}", p.display()));
        }
    }
    if !warnings.is_empty() {
        crate::util::append_sync_log(&warnings.join("\n"));
    }
    Ok(rep)
}

fn remove_tree_if_inside(dir: &Path, trash_canon: &Path, rep: &mut GcReport, warnings: &mut Vec<String>) {
    // 路径穿越防线：目标 canonicalize 后必须仍在 _trash/ 内
    let canon = match dir.canonicalize() {
        Ok(c) => c,
        Err(e) => {
            warnings.push(format!("GC 跳过（无法解析路径 {}）: {e}", dir.display()));
            return;
        }
    };
    if !canon.starts_with(trash_canon) {
        warnings.push(format!("GC 拒绝删除 _trash 之外的路径: {}", dir.display()));
        return;
    }
    rep.bytes += size_of_tree(&canon);
    rep.removed += count_files(&canon);
    if std::fs::remove_dir_all(&canon).is_err() {
        warnings.push(format!("GC 删除失败: {}", dir.display()));
    }
}

fn parse_date(s: &str) -> Option<i64> {
    let mut it = s.split('-');
    let y: i64 = it.next()?.parse().ok()?;
    let m: i64 = it.next()?.parse().ok()?;
    let d: i64 = it.next()?.parse().ok()?;
    Some(days_from_civil(y, m, d))
}

fn today_ymd() -> (i64, i64, i64) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86400);
    // days → civil（Hinnant 反演）
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

/// 今日 UTC 日期 `YYYY-MM-DD`：`_trash/` 日期目录名（`gc_trash` 按此解析回天数）。
/// pub 供库写路径（`library::delete_note`）复用同一口径。
pub fn today_utc() -> String {
    let (y, m, d) = today_ymd();
    format!("{y:04}-{m:02}-{d:02}")
}

/// 今天距 epoch 的天数（list_trash 计算剩余保留天数用）
pub fn today_days() -> i64 {
    let (y, m, d) = today_ymd();
    days_from_civil(y, m, d)
}

/// 解析墓碑 removed_at（"YYYY-MM-DD HH:MM:SSZ" 或 "YYYY-MM-DD"）→ 距 epoch 天数
pub fn parse_removed_date(s: &str) -> Option<i64> {
    parse_date(s.get(..10)?)
}

/// civil date → days since epoch（Hinnant）
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn dir_age_days(dir: &Path) -> u64 {
    let mt = dir
        .metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    now.saturating_sub(mt) / 86400
}

fn count_files(dir: &Path) -> usize {
    let mut n = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        if let Ok(entries) = std::fs::read_dir(&d) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    n += 1;
                }
            }
        }
    }
    n
}

fn size_of_tree(dir: &Path) -> u64 {
    let mut n = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        if let Ok(entries) = std::fs::read_dir(&d) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Ok(m) = e.metadata() {
                    n += m.len();
                }
            }
        }
    }
    n
}

// ---------------------------------------------------------------- 启动任务（§6.3）

/// 启动任务：`_trash/` + `_conflicts/` GC → HEAD 水位比对 →（开关开且远端有更新）差量下行。
/// **任何失败都返回 Err 由调用方写日志/状态行，绝不阻塞首屏、绝不弹框。**
pub async fn startup_tasks(progress: ProgressFn) -> Result<String, String> {
    let t0 = Instant::now();
    let settings = crate::config::load_settings();
    let cfg = &settings.sync;

    // 1. 本地 GC（必做，与云开关无关）。
    //    T7 收口：GC 的根 = `Settings::trash_root()`（库模式 = library_dir），
    //    与 `library::delete_note` 的落点、回收站三命令**同一个根** —— 否则
    //    "删进库的回收站、GC 却在扫同步根" 会让库内 `_trash/` 永不清空。
    let mut summary = String::new();
    if let Some(root) = settings.trash_root() {
        let rep = gc_trash(&root, TRASH_RETENTION_DAYS)?;
        summary.push_str(&format!(
            "GC 清理 {} 项 / 保留 {} 项（{} 天保留期）",
            rep.removed, rep.kept, TRASH_RETENTION_DAYS
        ));
        // v6：`_conflicts/` 同批 GC（30 天）。留档是"被淘汰那一版"的唯一副本，
        // 在云端 LWW 裁决（`版本2.md·第一篇` §11）建成前，这是唯一的安全网 ⇒ 有保留期，但不无限留。
        let rc = gc_conflicts(&root, CONFLICT_RETENTION_DAYS)?;
        if rc.removed > 0 || rc.kept > 0 {
            summary.push_str(&format!(
                "；冲突留档 GC 清理 {} 项 / 保留 {} 项（{} 天）",
                rc.removed, rc.kept, CONFLICT_RETENTION_DAYS
            ));
        }
    }

    // 2. 云端检查（仅 enabled，且必须已有库根 —— U1 后同步根恒为库根）
    let sync_root = settings.sync_root();
    if cfg.enabled && sync_root.is_some() {
        let root = sync_root.expect("刚判过 is_some");
        let user = cfg.credential_user.clone();
        if user.is_empty() {
            summary.push_str("；云同步已启用但未配置凭据");
        } else {
            let secret = crate::credential::read_secret(&user)?;
            let store = s3_store_of(cfg, &secret)?;
            let manifest_key = cfg.cloud_key("manifest.db");
            if let Some(h) = store.head(&manifest_key).await? {
                let remote_rev = h.meta("revision").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
                let local_rev = local_revision(&root).await;
                if remote_rev > local_rev {
                    if cfg.auto_check_on_start {
                        let rep = sync_down(&store, cfg, &root, progress).await?;
                        summary.push_str(&format!(
                            "；自动下行 {} 篇（{} 失败）",
                            rep.downloaded,
                            rep.failures.len()
                        ));
                    } else {
                        summary.push_str(&format!("；远端有更新（revision {remote_rev} > 本地 {local_rev}），未自动下载"));
                    }
                } else {
                    summary.push_str("；远端无更新");
                }
            } else {
                summary.push_str("；远端清单不存在（可能尚未初始化）");
            }

            // 2b. 云端 GC（**方案 C**）：节流命中才跑，失败只记日志。
            //     清理是旁路 —— 既不能挡住首屏，也不能把"远端有更新"这类结论改写成错误。
            if cfg.gc_on_start {
                match gc_if_due(&store, cfg, &root).await {
                    Ok(Some(rep)) => summary.push_str(&format!(
                        "；云端 GC 删版本记录 {} 条 / 对象 {} 个（保留 {} 个；窗口 {} 天历史 + {} 天孤儿）",
                        rep.versions_deleted,
                        rep.objects_deleted,
                        rep.objects_kept,
                        rep.history_days,
                        rep.orphan_days
                    )),
                    Ok(None) => {}
                    Err(e) => {
                        crate::util::append_sync_log(&format!("启动云端 GC 跳过: {e}"));
                        summary.push_str("；云端 GC 跳过（详见 sync.log）");
                    }
                }
            }
        }
    } else if cfg.enabled {
        summary.push_str("；云同步已启用但未设置笔记库（同步根即库根，U1）");
    }
    let _ = t0;
    Ok(summary)
}

// ---------------------------------------------------------------- 状态侧车（§7.3）

fn state_path() -> PathBuf {
    crate::config::wiz_home().join("sync-state.json")
}

fn persist_state(report: &SyncReport) -> Result<(), String> {
    let dir = crate::config::wiz_home();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // **读改写**而不是整体重写：同一个侧车文件里还存着 `last_cloud_gc_*`，
    // 每次同步都整体覆盖会把 GC 的节流记录冲掉 ⇒ 下次启动又白跑一遍 LIST。
    let mut doc = read_state_json();
    doc["last_sync_at"] =
        serde_json::json!(manifest::format_utc(std::time::SystemTime::now()));
    doc["last_report"] = serde_json::to_value(report).map_err(|e| e.to_string())?;
    std::fs::write(state_path(), serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())
}

/// 原样读侧车 JSON（缺失 / 损坏 / 非对象 ⇒ 空对象）。**绝不因它失败**：
/// 侧车只承载展示与节流，丢了大不了多同步/多清理一轮。
fn read_state_json() -> serde_json::Value {
    std::fs::read_to_string(state_path())
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| serde_json::json!({}))
}

/// 读取上次同步状态（get_sync_status 用）；无记录返回 None
pub fn load_state() -> Option<(String, SyncReport)> {
    let s = std::fs::read_to_string(state_path()).ok()?;
    let v: serde_json::Value = serde_json::from_str(&s).ok()?;
    let at = v.get("last_sync_at")?.as_str()?.to_string();
    let rep: SyncReport = serde_json::from_value(v.get("last_report")?.clone()).ok()?;
    Some((at, rep))
}

// ---------------------------------------------------------------- 云端 GC（§8.5）

/// 服务端不支持 LIST（权限/兼容）—— GC 跳过并记日志，孤儿对象累积（登记为边界）。
pub const ERR_GC_LIST_UNSUPPORTED: &str = "GC_LIST_UNSUPPORTED";

/// 云端 GC 报告
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct CloudGcReport {
    pub dry_run: bool,
    pub history_days: u64,
    pub orphan_days: u64,
    pub live_now: usize,
    pub live_hist: usize,
    pub versions_deleted: usize,
    pub objects_deleted: usize,
    pub objects_kept: usize,
    pub elapsed_ms: u128,
    pub warnings: Vec<String>,
}

// ---- 启动侧自动 GC（**方案 C**：目录越改越多，根因是保留期太长 + 清理没接上）----

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// GC 节流判据（**纯函数**，可直接单测）：距上次成功 GC 是否已满 `interval_hours`。
///
/// - `interval_hours == 0` ⇒ 每次都跑（"我现在就想清一遍"）；
/// - 从未跑过 ⇒ 立即跑；
/// - 时间戳在未来（改过系统时钟）⇒ 也跑：宁可多跑一轮，也别因为一个坏值永久不清理。
pub fn gc_due(last_epoch: Option<u64>, interval_hours: u64, now: u64) -> bool {
    if interval_hours == 0 {
        return true;
    }
    let Some(last) = last_epoch else { return true };
    if last > now {
        return true;
    }
    now.saturating_sub(last) >= interval_hours.saturating_mul(3600)
}

fn last_gc_epoch() -> Option<u64> {
    read_state_json()
        .get("last_cloud_gc_epoch")
        .and_then(|v| v.as_u64())
}

/// 记一次成功的云端 GC（写侧车）。**失败只记日志** —— 节流失效不该升级成 GC 失败。
pub fn mark_cloud_gc_done() {
    let mut doc = read_state_json();
    doc["last_cloud_gc_epoch"] = serde_json::json!(now_epoch());
    doc["last_cloud_gc_at"] = serde_json::json!(manifest::format_utc(SystemTime::now()));
    let write = std::fs::create_dir_all(crate::config::wiz_home()).and_then(|_| {
        std::fs::write(
            state_path(),
            serde_json::to_string_pretty(&doc).unwrap_or_default(),
        )
    });
    if let Err(e) = write {
        crate::util::append_sync_log(&format!("写 GC 节流时间失败（不影响清理结果）: {e}"));
    }
}

/// **启动侧自动 GC**：满足节流就跑一轮并返回报告；节流中 / 有同步在跑 ⇒ `None`。
///
/// 三条纪律：
/// 1. **取不到同步锁就跳过** —— 不跟正在跑的上行/下行抢 LIST 与删除；
/// 2. 参数一律取 [`SyncSettings`]（`history_days == 0` ⇒ 连版本记录一起清）；
/// 3. 错误**上抛给调用方降级成日志** —— 清理是旁路，绝不能挡住首屏、同步或任何判据。
pub async fn gc_if_due(
    store: &dyn ObjectStore,
    cfg: &SyncSettings,
    root: &Path,
) -> Result<Option<CloudGcReport>, String> {
    if !gc_due(last_gc_epoch(), cfg.gc_interval_hours, now_epoch()) {
        return Ok(None);
    }
    let Some(_guard) = try_acquire(root)? else {
        return Ok(None); // 同步在跑：本轮让路，下一轮再说
    };
    if cfg.history_enabled() && cfg.orphan_days < cfg.history_days {
        // 只告警不阻断：孤儿期短于历史期 ⇒ 版本记录还在、对象先没了 ⇒ 历史恢复取不到字节
        crate::util::append_sync_log(&format!(
            "⚠️ 保留策略可疑：orphan_days({}) < history_days({})，历史版本可能取不到快照对象",
            cfg.orphan_days, cfg.history_days
        ));
    }
    let rep = cloud_gc(
        store,
        cfg,
        root,
        cfg.history_days,
        cfg.orphan_days,
        cfg.effective_history_max_per_note(),
        false,
    )
    .await?;
    mark_cloud_gc_done();
    Ok(Some(rep))
}

/// **云端 GC**（§8.5）：只删「不在 live_now ∪ live_hist 且超过 orphan_days」的对象。
///
/// 铁律：
/// 1. `live_now` **必须取自远端清单**（不拿本端可能脏的清单），且含 `manifest.db` 自身；
/// 2. 保留期内版本记录引用的对象**即使不在当前清单也绝不删**（历史可恢复的前提）；
/// 3. 解析失败的版本记录**不删**，并跳过该 GUID 本轮所有对象（保守）；
/// 4. 三个参数由 [`SyncSettings`] 提供（默认历史 7 天 + 孤儿 7 天，实际可恢复窗口 ≈ 两者之和）；
///    `history_days == 0` ⇒ 版本记录**立刻**列入待删（不再等孤儿期）。
pub async fn cloud_gc(
    store: &dyn ObjectStore,
    cfg: &SyncSettings,
    root: &Path,
    history_days: u64,
    orphan_days: u64,
    max_per_note: usize,
    dry_run: bool,
) -> Result<CloudGcReport, String> {
    let t0 = Instant::now();
    let mut rep = CloudGcReport {
        dry_run,
        history_days,
        orphan_days,
        ..Default::default()
    };

    // —— 1. live_now：远端清单 + 每个文件的快照对象 + 附件 ——
    let manifest_key = cfg.cloud_key("manifest.db");
    let bytes = store
        .get(&manifest_key)
        .await
        .map_err(|e| format!("SYNC_NO_MANIFEST: 读远端清单失败（GC 必须用远端清单算 live 集合）: {e}"))?;
    let stash = crate::config::sync_stash_dir(root);
    std::fs::create_dir_all(&stash).map_err(|e| e.to_string())?;
    std::fs::write(stash.join(manifest::MANIFEST_NAME), &bytes).map_err(|e| e.to_string())?;
    let (live_now, notes_guids) = {
        let conn = manifest::open_readonly(&stash)?;
        let notes = manifest::load_notes(&conn)?;
        let files = manifest::load_note_files(&conn)?;
        let atts = manifest::load_attachments(&conn)?;
        drop(conn);
        let mut live: std::collections::HashSet<String> = std::collections::HashSet::new();
        live.insert(manifest_key.clone());
        for (guid, fs) in &files {
            for f in fs {
                if let Some(snap) = f.snapshot.as_deref() {
                    live.insert(cfg.cloud_key(&format!(
                        "{KEY_NATIVE}/notes/{}/s{}/{}",
                        braced(guid),
                        snap,
                        f.rel_path
                    )));
                }
            }
        }
        for a in &atts {
            if let Some(k) = a.cloud_key.as_deref() {
                if !k.is_empty() {
                    live.insert(att_object_key(cfg, k));
                }
            }
        }
        let mut guids: Vec<String> = notes.keys().cloned().collect();
        guids.sort();
        (live, guids)
    };
    let _ = std::fs::remove_dir_all(&stash);
    rep.live_now = live_now.len();

    // —— 2. 版本记录：保留期内 + 最近 max_per_note 个 ⇒ live_hist ——
    let mut live_hist: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut versions_to_delete: Vec<String> = Vec::new();
    // 解析失败 / 读不到的 GUID：本轮其目录下对象一律不删
    let mut skip_guids: std::collections::HashSet<String> = std::collections::HashSet::new();
    // 历史关闭（`history_days == 0`）时**同样要 LIST**：已有版本记录立刻变成垃圾，
    // 不该再等 `orphan_days`（否则"把保留期设成 0"看起来一点没生效）。
    if history_days == 0 {
        for guid in &notes_guids {
            let prefix = cfg.cloud_key(&crate::history::versions_rel_prefix(guid));
            match store.list_objects(&prefix).await {
                Ok(v) => versions_to_delete.extend(v.into_iter().map(|o| o.key)),
                Err(e) if e.starts_with(ERR_GC_LIST_UNSUPPORTED) => {
                    rep.warnings.push(e);
                    return Ok(finish_gc(rep, t0));
                }
                Err(e) => {
                    rep.warnings
                        .push(format!("LIST {prefix} 失败，本篇本轮不清理: {e}"));
                    skip_guids.insert(guid.clone());
                }
            }
        }
    } else {
        for guid in &notes_guids {
            let prefix = cfg.cloud_key(&crate::history::versions_rel_prefix(guid));
            let objs = match store.list_objects(&prefix).await {
                Ok(v) => v,
                Err(e) if e.starts_with(ERR_GC_LIST_UNSUPPORTED) => {
                    rep.warnings.push(e);
                    return Ok(finish_gc(rep, t0));
                }
                Err(e) => {
                    rep.warnings
                        .push(format!("LIST {prefix} 失败，本篇本轮不清理: {e}"));
                    skip_guids.insert(guid.clone());
                    continue;
                }
            };
            // 字典序倒序 = 提交号倒序（零填充保证）
            let mut keys: Vec<_> = objs.into_iter().collect();
            keys.sort_by(|a, b| b.key.cmp(&a.key));
            for (i, o) in keys.iter().enumerate() {
                let in_window = o.age_days().map(|d| d <= history_days).unwrap_or(false);
                let in_recent = i < max_per_note;
                if !(in_window && in_recent) {
                    versions_to_delete.push(o.key.clone());
                    continue;
                }
                match store.get(&o.key).await {
                    Ok(b) => match crate::history::parse_and_validate(&b, guid) {
                        Ok(rec) => {
                            live_hist.insert(o.key.clone());
                            for f in &rec.files {
                                if let Some(snap) = f.snapshot.as_deref() {
                                    live_hist.insert(cfg.cloud_key(&format!(
                                        "{KEY_NATIVE}/notes/{}/s{}/{}",
                                        braced(guid),
                                        snap,
                                        f.rel_path
                                    )));
                                }
                            }
                        }
                        Err(e) => {
                            // 解析失败 ⇒ 不删该记录、不删该 GUID 任何对象（保守）
                            live_hist.insert(o.key.clone());
                            skip_guids.insert(guid.clone());
                            rep.warnings.push(format!(
                                "{}: {}",
                                crate::history::ERR_HISTORY_PARSE_ERROR,
                                e
                            ));
                        }
                    },
                    Err(e) => {
                        live_hist.insert(o.key.clone());
                        skip_guids.insert(guid.clone());
                        rep.warnings.push(format!("读版本记录 {} 失败，本篇本轮不清理: {e}", o.key));
                    }
                }
            }
        }
    }
    rep.live_hist = live_hist.len();

    // —— 3. 删待删版本记录（先删记录，再让对象转孤儿）——
    for k in &versions_to_delete {
        if dry_run {
            rep.versions_deleted += 1;
            continue;
        }
        match store.delete(k).await {
            Ok(()) => rep.versions_deleted += 1,
            Err(e) => rep.warnings.push(format!("删除版本记录 {k} 失败: {e}")),
        }
    }

    // —— 4. 孤儿对象：不在 live 集合且超过 orphan_days ——
    let root_prefix = cfg.cloud_key(&format!("{KEY_NATIVE}/"));
    let all = match store.list_objects(&root_prefix).await {
        Ok(v) => v,
        Err(e) if e.starts_with(ERR_GC_LIST_UNSUPPORTED) => {
            rep.warnings.push(e);
            return Ok(finish_gc(rep, t0));
        }
        Err(e) => {
            rep.warnings.push(format!("LIST {root_prefix} 失败，本轮不清理孤儿: {e}"));
            return Ok(finish_gc(rep, t0));
        }
    };
    for o in all {
        if live_now.contains(&o.key) || live_hist.contains(&o.key) {
            rep.objects_kept += 1;
            continue;
        }
        if versions_to_delete.contains(&o.key) {
            continue; // 已删（或 dry-run 已计）
        }
        // 落在解析失败 / 读失败的 GUID 目录下 ⇒ 不删
        if skip_guids.iter().any(|g| o.key.contains(&braced(g))) {
            rep.objects_kept += 1;
            continue;
        }
        match o.age_days() {
            Some(d) if d >= orphan_days => {
                if dry_run {
                    rep.objects_deleted += 1;
                    continue;
                }
                match store.delete(&o.key).await {
                    Ok(()) => rep.objects_deleted += 1,
                    Err(e) => rep.warnings.push(format!("删除孤儿对象 {} 失败: {e}", o.key)),
                }
            }
            // 时间未知 ⇒ 当成"刚写入"不删（保守，宁可不删）
            _ => rep.objects_kept += 1,
        }
    }

    Ok(finish_gc(rep, t0))
}

fn finish_gc(mut rep: CloudGcReport, t0: Instant) -> CloudGcReport {
    rep.elapsed_ms = t0.elapsed().as_millis();
    crate::util::append_sync_log(&format!(
        "云端 GC{}：live_now {} / live_hist {}，删版本记录 {} 条、孤儿对象 {} 个，保留 {} 个{}",
        if rep.dry_run { "（演练）" } else { "" },
        rep.live_now,
        rep.live_hist,
        rep.versions_deleted,
        rep.objects_deleted,
        rep.objects_kept,
        if rep.warnings.is_empty() {
            String::new()
        } else {
            format!("；告警 {} 条", rep.warnings.len())
        }
    ));
    rep
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemStore;

    fn temp_root(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wiz-sync-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// 测试隔离：把 wiz_home 重定向到临时目录，防止读写真实 ~/.zhiluo。
    /// （sync 流程会 persist_state 到 wiz_home/sync-state.json、build_index 写 wiz_home/index.db）
    fn isolate_wiz_home() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let dir = std::env::temp_dir().join(format!("wiz-sync-test-wizhome-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::env::set_var("ZHILUO_HOME", &dir);
        });
    }

    /// U1：同步根恒为**调用方传入的库根**，代码不再读 `cfg.local_root`。
    /// 故这里**故意把 `local_root` 指向一个不存在的目录**：若还有哪条路径偷看它，
    /// 这些测试会立刻在错误路径上失败（相当于一次常驻的变异检查）。
    fn cfg_of(_root: &Path) -> SyncSettings {
        SyncSettings {
            local_root: "/nonexistent/legacy-sync-root".into(),
            prefix: "wiz".into(),
            ..Default::default()
        }
    }

    /// 落一篇 v7 目录笔记（`{rel}/note.md`）并返回文件表。
    /// 用真实目录而不是假字节，才能把“下行完即可**检索**”这条验收真跑出来
    /// （假字节只会让正文解析失败、FTS 为空）。
    fn write_note_dir(root: &Path, rel: &str, body: &str) -> Vec<manifest::NoteFile> {
        let dir = root.join(rel);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(manifest::NOTE_BODY), body.as_bytes()).unwrap();
        manifest::scan_note_dir(&dir).unwrap()
    }

    /// 读某篇正文（v7 恒为目录内的 `note.md`）
    fn note_body(root: &Path, rel: &str) -> Vec<u8> {
        std::fs::read(root.join(rel).join(manifest::NOTE_BODY)).unwrap()
    }

    fn seed_manifest(root: &Path, guid: &str, body: &str) -> PathBuf {
        seed_manifest_rev(root, guid, body, "1")
    }

    /// 造一个“最小库根”：`docs/n/note.md` + 清单（含一行 note + 文件表）。
    /// 行级 `revision` 也置 1 —— 真实库里“被写过”的篇目就是这个样子，
    /// U4 护栏（`local_rev >= remote_rev`）与 U5 冲突命名都依赖它非 0。
    fn seed_manifest_rev(root: &Path, guid: &str, body: &str, meta_rev: &str) -> PathBuf {
        let rel = "docs/n";
        let files = write_note_dir(root, rel, body);
        let size: i64 = files.iter().map(|f| f.size).sum();
        let conn = manifest::open_and_migrate(root).unwrap();
        manifest::upsert_note(
            &conn,
            &manifest::ManifestNote {
                guid: guid.into(),
                title: "t".into(),
                location: "/d/".into(),
                created: String::new(),
                data_modified: "2024-01-01".into(),
                url: None,
                doc_type: None,
                has_attachment: false,
                package_size: size,
                exported_path: rel.into(),
                exported_size: size,
                exported_md5: manifest::note_digest(&files),
                export_mode: crate::export::EXPORT_MODE_MD.into(),
                exported_at: "2026-09-17".into(),
                origin: crate::manifest::ORIGIN_WIZNOTE.into(),
                content_format: crate::manifest::FORMAT_MARKDOWN.into(),
            },
        )
        .unwrap();
        manifest::replace_note_files(&conn, guid, &files).unwrap();
        manifest::bump_note_revision(&conn, guid).unwrap();
        manifest::set_meta(&conn, "export_mode", crate::export::EXPORT_MODE_MD).unwrap();
        manifest::set_meta(&conn, "revision", meta_rev).unwrap();
        root.join("docs")
    }

    /// 在**已建好的**库根里追加一篇（落点 `docs/{tag}/`）。
    ///
    /// 用途：造"远端前进的是**别的**篇"这一场景 —— 那是"writer 本地脏但**不是**冲突"
    /// （`远端 synced_revision == 本端 synced_revision`）唯一能成立的前提：只有远端**没**重铸
    /// 这一篇，`writer` 侧的第二条件才判得出"远端那一版就是我自己发的"。
    /// 新行按 `upsert_note` 的 INSERT 支自带闩（= 有内容待上行）。
    fn add_note(root: &Path, guid: &str, tag: &str, body: &str) {
        let rel = format!("docs/{tag}");
        let files = write_note_dir(root, &rel, body);
        let size: i64 = files.iter().map(|f| f.size).sum();
        let conn = manifest::open_and_migrate(root).unwrap();
        manifest::upsert_note(
            &conn,
            &manifest::ManifestNote {
                guid: guid.into(),
                title: tag.into(),
                location: "/d/".into(),
                created: String::new(),
                data_modified: "2024-01-01".into(),
                url: None,
                doc_type: None,
                has_attachment: false,
                package_size: size,
                exported_path: rel,
                exported_size: size,
                exported_md5: manifest::note_digest(&files),
                export_mode: crate::export::EXPORT_MODE_MD.into(),
                exported_at: "2026-09-17".into(),
                origin: crate::manifest::ORIGIN_WIZNOTE.into(),
                content_format: crate::manifest::FORMAT_MARKDOWN.into(),
            },
        )
        .unwrap();
        manifest::replace_note_files(&conn, guid, &files).unwrap();
    }

    /// 在本机对某篇做一次**真实库内写**（走 `library::save_note_body`，与 UI / CLI 同一条路径）。
    ///
    /// **为什么不手搓等价物**（`docs/版本2.md·第一篇` §6.3 末段的纪律）：自造的"改 md5 +
    /// `bump_note_revision`"会漏掉 v6 判据的**关键一半 —— 置脏闩**。漏了它，`sync_up` 根本
    /// 看不到待上行项，测试退化成"在我自己规定的世界里自证空跑"。真实写路径一次给出全部：
    /// 落盘字节、`exported_md5`/`exported_size`、`data_modified`、行级计数器、**闩**，
    /// 且**不碰** `meta.revision`（那正是 §6.3 ② 要守的东西）。
    ///
    /// **调用方必须持 [`crate::library::test_write_lock`]**：库写路径要取 `sync::try_acquire`
    /// 的**进程级**锁（库级写锁与同步共用一把），并行跑会与其它写类测试互相判 `LOCK_BUSY`。
    fn local_write(root: &Path, guid: &str, body: &str) {
        let index_db = crate::config::index_file_for_library(root);
        crate::library::save_note_body(root, &index_db, guid, body).unwrap();
    }

    /// 读清单里某篇的 `exported_path`（下行落点的唯一权威）
    fn exported_path_of(root: &Path, guid: &str) -> String {
        let conn = manifest::open_readonly(root).unwrap();
        let notes = manifest::load_notes(&conn).unwrap();
        notes.get(guid).expect("清单里应有该篇").exported_path.clone()
    }

    /// 整库复制（模拟"另一台机器拿到同一份库"）：逐文件复制，含清单与全部包。
    /// U5 的对称双写用例要靠它造出"两侧从同一基线出发"的前提。
    fn copy_lib(from: &Path, to: &Path) {
        fn walk(src: &Path, dst: &Path) {
            std::fs::create_dir_all(dst).unwrap();
            for e in std::fs::read_dir(src).unwrap() {
                let e = e.unwrap();
                let p = e.path();
                let q = dst.join(e.file_name());
                if p.is_dir() {
                    walk(&p, &q);
                } else {
                    std::fs::copy(&p, &q).unwrap();
                }
            }
        }
        walk(from, to);
    }

    #[tokio::test]
    async fn test_up_down_roundtrip_on_memstore() {
        isolate_wiz_home();
        let src = temp_root("src");
        let dst = temp_root("dst");
        let guid = "11111111-2222-3333-4444-555555555555";
        seed_manifest(&src, guid, "<html><body>苹果 bluestore 集群</body></html>");
        let cfg = cfg_of(&src);
        let src_bytes = note_body(&src, "docs/n");

        let store = MemStore::new();
        // U2 后没有"先重新导出"这一级：上行直接扫库，故不再有 data_dir 参数
        let p = noop_progress();
        let rep = sync_up(&store, &cfg, &src, p.clone()).await.unwrap();
        assert!(rep.manifest_uploaded);
        assert_eq!(rep.uploaded, 1, "1 个笔记文件对象（note.md）");
        assert_eq!(rep.files_uploaded, 1, "§12.1：文件级计数只数笔记文件");
        assert_eq!(rep.history_written, 1, "内容提交 ⇒ 追加 1 条版本记录");
        assert_eq!(rep.history_write_failed, 0);
        assert_eq!(rep.files_downloaded, 0, "上行不产生下载");
        assert_eq!(rep.conflicts, 0, "远端尚无清单，无冲突可言");
        assert!(rep.failures.is_empty(), "{:?}", rep.failures);
        // 空跑（闩干净）：**不铸版、不提交**，且一次网络都不打（v6：判据是闩，不是"再比一遍 md5"）
        let rep2 = sync_up(&store, &cfg, &src, p.clone()).await.unwrap();
        assert_eq!(rep2.direction, "none", "无待上行项 ⇒ 空跑");
        assert_eq!(rep2.uploaded, 0);
        assert!(!rep2.manifest_uploaded, "空跑不得提交清单");
        // 对象级续传（**只在闩仍置位时才有意义**）：把闩重新置上、内容一字未改 ——
        // 这正是"上一轮对象传成了、清单没提交成功"的回滚态。重跑应只 HEAD 命中并 skip，
        // 不重复 PUT 对象，但仍要铸版 + 提交清单（否则闩永远清不掉、版本号也不会推进）。
        {
            let c = manifest::open_and_migrate(&src).unwrap();
            manifest::mark_note_dirty(&c, guid, false, true).unwrap();
        }
        let rep3 = sync_up(&store, &cfg, &src, p.clone()).await.unwrap();
        assert_eq!(rep3.uploaded, 0, "内容已在云端且 md5 一致 ⇒ 零对象上传");
        // v7：文件表里已有同内容快照 ⇒ **组任务阶段就复用**（`kept`），不走对象级续传
        assert_eq!(rep3.skipped, 0, "v7 复用发生在组任务阶段，不计入 skipped");
        assert_eq!(
            rep3.snapshots_reused, 1,
            "§12.1：内容未变 ⇒ 计一笔快照复用（零对象上传）"
        );
        assert!(rep3.manifest_uploaded, "但清单仍须提交（闩已清、要铸版）");
        assert_eq!(rep3.conflicts, 0, "单写者重复上行不得留冲突副本（判据不得误伤正常续传）");

        // 只读端：换根拉取
        let cfg_r = cfg_of(&dst);
        let rep_d = sync_down(&store, &cfg_r, &dst, p.clone()).await.unwrap();
        assert_eq!(rep_d.downloaded, 1);
        assert_eq!(rep_d.files_downloaded, 1, "§12.1：文件级下载计数");
        // **落点 = 清单的 exported_path**（D 轮修正）：不是自己拼的 `notes/{GUID}`。
        // 真实库的 exported_path 指向**篇目录**（v7：`{目录}/{标题}/`），拼错了解析器就找不到正文。
        let note = dst.join(&exported_path_of(&src, guid));
        assert!(note.is_dir(), "v7 下行落点 = 清单 exported_path 指向的**目录**: {}", note.display());
        assert_eq!(note_body(&dst, &exported_path_of(&src, guid)), src_bytes, "下行正文与上行逐字节一致");
        assert!(
            !dst.join("notes").is_dir(),
            "不得再自己拼 notes/ 目录（旧布局残留）：落点由清单决定"
        );
        assert!(dst.join(manifest::MANIFEST_NAME).exists(), "清单已原子替换");

        // U3：下行建的是**库索引**（`index-{hash8}.db`），且**不再**产出 WIZ_* 兼容源索引
        let idx = crate::config::index_file_for_library(&dst);
        assert!(idx.is_file(), "库索引应已建立: {}", idx.display());
        assert!(!dst.join("index.db").exists(), "U3 后不得再合成兼容源索引 index.db");
        let ic = rusqlite::Connection::open(&idx).unwrap();
        let n: i64 = ic.query_row("SELECT count(*) FROM note", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "库索引应有 1 篇（export.db 直接作为输入）");
        let folders: i64 = ic.query_row("SELECT count(*) FROM folder", [], |r| r.get(0)).unwrap();
        assert!(folders >= 1, "目录树应已建立（可浏览）");
        let hits: i64 = ic
            .query_row("SELECT count(*) FROM note_fts WHERE note_fts MATCH 'bluestore'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(hits, 1, "只读端下行完**即可检索**（U3 的验收口径）");
        drop(ic);

        // 无更新时第二次 down 直接返回（revision 相同）
        let rep_d2 = sync_down(&store, &cfg_r, &dst, p).await.unwrap();
        assert_eq!(rep_d2.direction, "none");
    }

    /// 下行**增量**索引更新：小变更下行不再全量重建，索引仍逐篇正确。
    /// - 改动的篇：新正文进 FTS、旧正文退出；
    /// - 被远端删除的篇：note/note_fts 行删除、「无笔记 ∧ 磁盘无目录」的 folder 行清理；
    /// - 只下载改动篇（downloaded==1）本身也证明差集逻辑没变。
    /// 首次下行全量建库索引由 roundtrip 用例覆盖；增量的安全网（篇数校验→回退全量）
    /// 难以在不 hack 的情况下从外部触发，由自校验逻辑托底。
    #[tokio::test]
    async fn test_down_incremental_index_update() {
        let _s = crate::library::test_write_lock(); // local_write/delete_note 走真实写路径
        isolate_wiz_home();
        let a = temp_root("incr-a");
        let b = temp_root("incr-b");
        let g1 = "11111111-2222-3333-4444-666666666666";
        let g2 = "22222222-3333-4444-5555-777777777777";
        seed_manifest(&a, g1, "<html><body>甲篇 蓝鲸甲</body></html>");
        // 第二篇：不同落点（seed_manifest 只会写 docs/n，手工铺）
        {
            let rel = "docs/m";
            let files = write_note_dir(&a, rel, "<html><body>乙篇 蓝鲸乙</body></html>");
            let size: i64 = files.iter().map(|f| f.size).sum();
            let conn = manifest::open_and_migrate(&a).unwrap();
            manifest::upsert_note(
                &conn,
                &manifest::ManifestNote {
                    guid: g2.into(),
                    title: "t2".into(),
                    location: "/e/".into(),
                    created: String::new(),
                    data_modified: "2024-01-01".into(),
                    url: None,
                    doc_type: None,
                    has_attachment: false,
                    package_size: size,
                    exported_path: rel.into(),
                    exported_size: size,
                    exported_md5: manifest::note_digest(&files),
                    export_mode: crate::export::EXPORT_MODE_MD.into(),
                    exported_at: "2026-09-17".into(),
                    origin: crate::manifest::ORIGIN_WIZNOTE.into(),
                    content_format: crate::manifest::FORMAT_MARKDOWN.into(),
                },
            )
            .unwrap();
            manifest::replace_note_files(&conn, g2, &files).unwrap();
            manifest::bump_note_revision(&conn, g2).unwrap();
        }
        let store = MemStore::new();
        let p = noop_progress();
        sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();

        // B 首次下行 = 全量：2 篇全进索引
        let cfg_b = cfg_of(&b);
        sync_down(&store, &cfg_b, &b, p.clone()).await.unwrap();
        let idx = crate::config::index_file_for_library(&b);
        let count = |db: &Path| -> i64 {
            rusqlite::Connection::open(db)
                .unwrap()
                .query_row("SELECT count(*) FROM note", [], |r| r.get(0))
                .unwrap()
        };
        let fts = |db: &Path, kw: &str| -> i64 {
            rusqlite::Connection::open(db)
                .unwrap()
                .query_row(
                    "SELECT count(*) FROM note_fts WHERE note_fts MATCH ?1",
                    [kw],
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert_eq!(count(&idx), 2, "首次下行全量建索引");
        assert_eq!(fts(&idx, "蓝鲸乙"), 1);

        // A 走真实写路径：改一篇 + 删一篇 → 上行；B 二次下行 = **增量**路径
        local_write(&a, g1, "<html><body>甲篇 改后蓝鲸丙</body></html>");
        crate::library::delete_note(&a, &crate::config::index_file_for_library(&a), g2).unwrap();
        sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        let d = sync_down(&store, &cfg_b, &b, p.clone()).await.unwrap();
        assert_eq!(d.downloaded, 1, "只有改动的一篇需要重新下载");
        assert!(d.failures.is_empty(), "{:?}", d.failures);

        // 增量后索引与清单一致：g1 行换新正文、g2 行删除、空目录行清理
        assert_eq!(count(&idx), 1, "被远端删除的篇必须出索引");
        assert_eq!(fts(&idx, "蓝鲸丙"), 1, "改动的篇新正文可检索");
        assert_eq!(fts(&idx, "蓝鲸甲"), 0, "旧正文必须退出 FTS");
        assert_eq!(fts(&idx, "蓝鲸乙"), 0, "删除篇的正文必须退出 FTS");
        assert!(
            !b.join("docs").join("m").is_dir(),
            "被远端删除的篇应移入 _trash"
        );
        let e_rows: i64 = rusqlite::Connection::open(&idx)
            .unwrap()
            .query_row("SELECT count(*) FROM folder WHERE path='/e/'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(e_rows, 0, "无笔记且磁盘无目录的 folder 行应被清理");
        // 路径断言（变异检查用）：本轮下行必须**真的走了增量**且未回退。
        // sync.log 由同进程全部测试共享，但「回退全量重建」字样只在增量失败时出现，
        // 出现即真失败；「下行索引增量更新完成」任何走通增量的下行都会留下。
        let log = std::fs::read_to_string(crate::config::wiz_home().join("sync.log"))
            .unwrap_or_default();
        assert!(
            log.contains("下行索引增量更新完成"),
            "二次下行应走增量路径: {log}"
        );
        assert!(!log.contains("回退全量重建"), "增量不得回退全量: {log}");
    }

    /// 【真云 GUI 实测发现（2026-09-20）】初始化 ≠ 普通上行：闩全清的库指向**全新空远端**时
    /// （例如曾同步到旧远端的库，把桶/前缀改指新空远端后点「初始化」——真云 GUI 实测的
    /// libGUI 正是这个状态），bootstrap_export 若直接转 sync_up 会命中「D==∅ ⇒ 不铸版
    /// 不提交」早退 —— 云端零对象却成功返回，`init_cloud_sync` 随即置 `initialized=true`
    /// （状态谎报：此后 down 必报 SYNC_NO_MANIFEST、up 永远无动作，客户端卡死）。
    /// 修复语义：初始化 = 把本库完整铸版为远端 rev1 ⇒ 远端无清单时全库置脏再上行。
    /// **变异检查**：删掉 bootstrap_export 里的置脏分支 → 本测试 uploaded=0 FAILED。
    #[tokio::test]
    async fn test_bootstrap_export_full_mint_on_clean_library_and_empty_remote() {
        isolate_wiz_home();
        let src = temp_root("boot-clean");
        let guid = "11111111-2222-3333-4444-555555555555";
        seed_manifest(&src, guid, "<html><body>迁移库</body></html>");
        // 模拟「曾同步到旧远端」：闩全清、srev=1、本地水位=2（与真云实测的 libGUI 同构）
        {
            let c = manifest::open_and_migrate(&src).unwrap();
            manifest::mark_notes_synced(&c, &[guid.to_string()], 1).unwrap();
            manifest::set_meta(&c, "revision", "2").unwrap();
        }
        let cfg = cfg_of(&src);
        let store = MemStore::new();
        let rep = bootstrap_export(&store, &cfg, &src, noop_progress()).await.unwrap();
        assert_eq!(rep.uploaded, 1, "闩全清的库初始化到空远端必须全量上行（修复前为 0）");
        assert!(rep.manifest_uploaded, "必须铸版并提交清单");
        assert_eq!(rep.remote_revision, None, "首次铸版本轮开始时远端尚无清单 ⇒ None");
        assert!(rep.failures.is_empty(), "{:?}", rep.failures);
        // 云端必须真的有清单对象（修复前 manifest.db 都不存在，initialized 却被置位）
        let head = store
            .head(&cfg.cloud_key("manifest.db"))
            .await
            .unwrap()
            .expect("远端清单必须存在");
        assert_eq!(
            head.meta("revision").and_then(|v| v.parse::<u64>().ok()),
            Some(3),
            "铸版号从**本地水位**续（本地 rev2 ⇒ 首铸 rev3），不从 1 起（迁移库保留版本历史）"
        );
        // 对照：远端已有清单后再初始化 = 幂等空转（不得重复置脏、不得重复铸版）
        let rep2 = bootstrap_export(&store, &cfg, &src, noop_progress()).await.unwrap();
        assert_eq!(rep2.uploaded, 0, "远端已有清单且本地无闩 ⇒ 空转");
        assert!(!rep2.manifest_uploaded, "空转不得提交清单");
    }

    /// 承重⑤（简单面）：远端内容已分叉、本地也改过 ⇒ **writer 冲突**。
    /// 本地胜出（本地版照旧上行）、被淘汰的**远端那一版**旁置
    /// `_conflicts/{guid}_{远端 rev}/`（目录），该篇**不被远端覆盖**；留档**不入清单、不进索引**。
    ///
    /// **变异检查**：把判据退回"比清单级 / 行级 revision 谁大" → 必 FAILED
    /// （D 轮原 bug：两端从同一基线各改一版，两侧计数器撞车 ⇒ 判据恒假 ⇒ 远端版被静默吃掉）。
    #[tokio::test]
    async fn test_writer_conflict_retains_remote_version_and_local_wins() {
        let _s = crate::library::test_write_lock(); // local_write 走真实库写路径（取进程级写锁）
        isolate_wiz_home();
        let a = temp_root("cf-a");
        let b = temp_root("cf-b");
        let guid = "55555555-2222-3333-4444-555555555555";
        seed_manifest(&a, guid, "<html><body>基线</body></html>");
        let store = MemStore::new();
        let p = noop_progress();
        // A 首次上行（闩驱动）→ 远端清单出现第 1 版
        sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();

        // 另一台机器拿到同一份库，改同一篇并推上去 → 远端铸出新号
        copy_lib(&a, &b);
        local_write(&b, guid, "<html><body>远端版 v2</body></html>");
        sync_up(&store, &cfg_of(&b), &b, p.clone()).await.unwrap();
        let remote_srev = {
            let c = manifest::open_readonly(&b).unwrap();
            manifest::load_note_synced_revisions(&c).unwrap().get(guid).copied().unwrap_or(0)
        };
        let remote_body = note_body(&b, "docs/n");
        assert!(remote_srev > 1, "远端应已铸出新号（> 首号）: {remote_srev}");

        // A 也改这一篇（A 手上仍基于旧号）→ 上行时构成**真冲突**
        local_write(&a, guid, "<html><body>本地版 v2</body></html>");
        let local_body = note_body(&a, "docs/n");
        // §7.1 起：第二写入端**必须先下行对齐**再上行（否则整份清单会把 B 那一行写回旧值，
        // 提交前判据会拦下并报 SYNC_MANIFEST_STALE）。对齐这一步正是真实第二台机器会做的，
        // 而且对齐**不会**吃掉 A 的本地版 —— writer 侧真冲突是"本地胜出、一律不下载"。
        let d = sync_down(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        assert_eq!(d.overwrote_dirty, 0, "writer 真冲突不得被远端覆盖");
        assert_eq!(note_body(&a, "docs/n"), local_body);
        let rep = sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        assert_eq!(rep.conflicts, 1, "应留档 1 篇远端版: {:?}", rep.failures);
        let conflict = a.join(conflict_rel_path(guid, remote_srev));
        assert!(conflict.is_dir(), "留档应在 {}", conflict.display());
        assert_eq!(
            note_body(&a, &conflict_rel_path(guid, remote_srev)),
            remote_body,
            "留档的必须是**远端那一版**"
        );
        // 本地胜出：本地文件原地不动，且它已顶到云端
        assert_eq!(note_body(&a, "docs/n"), local_body, "本地版不得被覆盖");
        let snap = manifest::load_notes(&manifest::open_readonly(&a).unwrap())
            .unwrap()
            .get(guid)
            .unwrap()
            .exported_md5
            .clone();
        let key = cfg_of(&a).cloud_key(&format!(
            "{KEY_NATIVE}/notes/{{{guid}}}/s{snap}/{}",
            manifest::NOTE_BODY
        ));
        assert_eq!(
            store.get(&key).await.unwrap(),
            local_body,
            "writer 冲突的胜方是本地版 ⇒ 云端快照对象应已变成本地那一版"
        );
        // 留档不入清单、不进索引
        let conn = manifest::open_readonly(&a).unwrap();
        let notes = manifest::load_notes(&conn).unwrap();
        assert_eq!(notes.len(), 1, "留档不得进清单");
        assert!(!notes.values().any(|n| n.exported_path.contains(CONFLICT_DIR)));
    }

    /// 承重⑤的**对称双写**面（E 两机闭环第一次跑就栽在这里）：两端从**同一基线**各改一版
    /// ⇒ 两侧清单 revision 与行级 revision **同时撞车**，旧口径（比 rev 谁大）恒为平局、
    /// 判不出冲突 ⇒ 远端版被静默覆盖。
    ///
    /// 同一测试顺带守住**第二条件的边界**：单写者连续改同一篇（远端那一版就是他自己发的）
    /// **不得**产生任何留档 —— 否则每改一遍就留一份自己的旧版，真冲突被噪声淹没。
    #[tokio::test]
    async fn test_writer_conflict_symmetric_double_edit_retains_remote() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let a = temp_root("sym-a");
        let b = temp_root("sym-b");
        let guid = "aaaaaaaa-2222-3333-4444-555555555555";
        seed_manifest(&a, guid, "<html><body>基线</body></html>");
        let store = MemStore::new();
        let p = noop_progress();
        sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();

        // 另一台机器拿到**同一份**库（逐字节复制，含清单与包）
        copy_lib(&a, &b);
        {
            let c = manifest::open_readonly(&b).unwrap();
            assert!(
                manifest::load_unsynced_note_guids(&c).unwrap().is_empty(),
                "复制来的库其闩应为干净（闩由写侧置、同步侧清，不随复制变成脏）"
            );
        }

        // 单写者连改两版：**不得**留档（远端那一版就是 A 自己发的 ⇒ 不是冲突）
        local_write(&a, guid, "<html><body>来自 A（第1版）</body></html>");
        let rep1 = sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        assert_eq!(rep1.conflicts, 0, "单写者后继编辑不是冲突，不得留档: {:?}", rep1.failures);
        local_write(&a, guid, "<html><body>来自 A（第2版）</body></html>");
        let rep2 = sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        assert_eq!(rep2.conflicts, 0, "连续第二版同样不是冲突");
        let a_body = note_body(&a, "docs/n");
        let remote_srev = {
            let c = manifest::open_readonly(&a).unwrap();
            manifest::load_note_synced_revisions(&c).unwrap().get(guid).copied().unwrap_or(0)
        };

        // B 从**同一基线**（复制来的那一份）独立改一版 —— 这正是旧口径必然判漏的场景
        local_write(&b, guid, "<html><body>来自 B</body></html>");
        let b_body = note_body(&b, "docs/n");

        // B 上行：**必须**先把远端那一版留档，否则 A 的改动被静默吃掉
        // （§7.1 起：B 的清单基线也旧了，故先下行对齐 —— 对齐同样不会吃掉 B 的本地版）
        let d = sync_down(&store, &cfg_of(&b), &b, p.clone()).await.unwrap();
        assert_eq!(d.overwrote_dirty, 0, "writer 真冲突不得被远端覆盖");
        assert_eq!(note_body(&b, "docs/n"), b_body);
        let rep = sync_up(&store, &cfg_of(&b), &b, p.clone()).await.unwrap();
        assert_eq!(rep.conflicts, 1, "对称双写必须留档 1 篇: {:?}", rep.failures);
        let conflict = b.join(conflict_rel_path(guid, remote_srev));
        assert!(conflict.is_dir(), "留档应在 {}", conflict.display());
        assert_eq!(
            note_body(&b, &conflict_rel_path(guid, remote_srev)),
            a_body,
            "留档的必须是**远端（A）那一版**"
        );
        // 本地版胜出：本地文件没被动过，且它已被推上云（新快照目录）
        assert_eq!(note_body(&b, "docs/n"), b_body, "本地版不得被覆盖");
        let snap = manifest::load_notes(&manifest::open_readonly(&b).unwrap())
            .unwrap()
            .get(guid)
            .unwrap()
            .exported_md5
            .clone();
        let key = cfg_of(&b).cloud_key(&format!(
            "{KEY_NATIVE}/notes/{{{guid}}}/s{snap}/{}",
            manifest::NOTE_BODY
        ));
        assert_eq!(
            store.get(&key).await.unwrap(),
            b_body,
            "writer 冲突的胜方是本地版 ⇒ 云端快照对象应已变成本地那一版"
        );
        // 留档不入清单、不进索引
        let conn = manifest::open_readonly(&b).unwrap();
        let notes = manifest::load_notes(&conn).unwrap();
        assert_eq!(notes.len(), 1, "留档不得进清单");
        assert!(!notes.values().any(|n| n.exported_path.contains(CONFLICT_DIR)));
    }

    /// 承重⑥：**reader 冲突 → 远端胜出**（2026-09-19 用户裁定）：
    /// 本地只读、云端改了，**就直接下载云端数据并更新**，不因本地脏而卡住下行。
    ///
    /// 必须同时满足三件事：① **不抛** `SYNC_READER_DIRTY`（不再阻断）；
    /// ② 该篇**被远端版覆盖**；③ 被覆盖的本地版**旁置留档**，不静默丢。
    ///
    /// **变异检查**：把处置改回"脏则拒"（抛 `SYNC_READER_DIRTY`）→ 本测试必 FAILED。
    #[tokio::test]
    async fn test_reader_conflict_overwrites_local_and_retains_local_version() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let a = temp_root("ro-a");
        let b = temp_root("ro-b");
        let guid = "dddddddd-2222-3333-4444-555555555555";
        seed_manifest(&a, guid, "<html><body>v1</body></html>");
        let store = MemStore::new();
        let p = noop_progress();
        let mut writer = cfg_of(&a);
        writer.role = crate::config::ROLE_WRITER.into();
        sync_up(&store, &writer, &a, p.clone()).await.unwrap();

        let mut reader = cfg_of(&b);
        reader.role = ROLE_READER.into();
        sync_down(&store, &reader, &b, p.clone()).await.unwrap();
        let local_srev = {
            let c = manifest::open_readonly(&b).unwrap();
            manifest::load_note_synced_revisions(&c).unwrap().get(guid).copied().unwrap_or(0)
        };

        // 只读端本地被改过（真实写路径 ⇒ 置闩）；写入端同时前进一版 ⇒ 真分叉
        local_write(&b, guid, "<html><body>本地改过的一版</body></html>");
        let local_body = note_body(&b, "docs/n");
        local_write(&a, guid, "<html><body>v2 来自云端</body></html>");
        sync_up(&store, &writer, &a, p.clone()).await.unwrap();
        let v2_remote = note_body(&a, "docs/n");

        // ① 不阻断：正常返回
        let rep = sync_down(&store, &reader, &b, p).await.expect("reader 不再因本地脏而阻断下行");
        assert_eq!(rep.overwrote_dirty, 1, "应报告覆盖了 1 篇本地脏: {:?}", rep.failures);
        assert_eq!(rep.conflicts, 1, "被覆盖的本地版应旁置留档 1 份");
        // ② 远端胜出
        assert_eq!(
            note_body(&b, "docs/n"),
            v2_remote,
            "reader 冲突时云端版本胜出 ⇒ 本地文件应被覆盖"
        );
        // ③ 本地版留档（不静默丢）
        let keep_rel = conflict_rel_path_local(guid, local_srev);
        let keep = b.join(&keep_rel);
        assert!(keep.is_dir(), "被覆盖的本地版应在 {}", keep.display());
        assert_eq!(note_body(&b, &keep_rel), local_body, "留档的必须是**本地那一版**");
        // 覆盖后闩必须干净，否则只读端每轮都会被判"脏"
        let c = manifest::open_readonly(&b).unwrap();
        assert!(manifest::load_unsynced_note_guids(&c).unwrap().is_empty(), "覆盖后闩必须清干净");
    }

    /// **承重②的同步侧边界**：writer 本地脏、远端也变了，但远端那一版**就是自己发的**
    /// （`远端 srev == 本端 srev`）⇒ 不是冲突，却也**绝不能下载覆盖** —— 否则本地未上行的
    /// 改动被静默吃掉。
    ///
    /// 这一支是加"第二条件"（`远端 srev > 本端 srev`）时**必须同时守住**的边界：
    /// 只加条件而不挡下载，就会开出这条丢数据的口子。场景靠**另一篇**被远端改动来推进
    /// 清单水位（故需要第二篇，见 `add_note`）。
    #[tokio::test]
    async fn test_writer_local_edit_survives_down_when_remote_not_advanced() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let a = temp_root("wd-a");
        let b = temp_root("wd-b");
        let gx = "ffffffff-2222-3333-4444-555555555555";
        let gy = "ffffffff-3333-4444-5555-666666666666";
        seed_manifest(&a, gx, "<html><body>X v1</body></html>");
        add_note(&a, gy, "y", "<html><body>Y v1</body></html>");
        let store = MemStore::new();
        let p = noop_progress();
        let mut writer = cfg_of(&a);
        writer.role = crate::config::ROLE_WRITER.into();
        sync_up(&store, &writer, &a, p.clone()).await.unwrap();

        // B 拿到同一份库，改了 X 但**还没上行**
        copy_lib(&a, &b);
        let mut writer_b = cfg_of(&b);
        writer_b.role = crate::config::ROLE_WRITER.into();
        local_write(&b, gx, "<html><body>B 本地未上行的改动</body></html>");
        let bx_body = note_body(&b, "docs/n");

        // 云端由 A 前进一版：改的是**别的**篇（Y）⇒ X 的铸造号**不动**
        local_write(&a, gy, "<html><body>Y v2</body></html>");
        sync_up(&store, &writer, &a, p.clone()).await.unwrap();

        // B 下行：X 本地脏 ⇒ 保本地、不下载；且**不留档**（远端那一版是它的祖先，不是对手）
        let rep = sync_down(&store, &writer_b, &b, p.clone()).await.unwrap();
        assert_eq!(rep.conflicts, 0, "远端没重铸 X ⇒ 不是冲突，不得留档: {:?}", rep.failures);
        assert_eq!(
            note_body(&b, "docs/n"),
            bx_body,
            "writer 的本地脏篇不得被下载覆盖"
        );
        // 清单行必须回写成**本地行**（否则清单描述远端、磁盘是本地 ⇒ 当场脱节）
        let conn = manifest::open_readonly(&b).unwrap();
        let row = manifest::load_notes(&conn).unwrap();
        let row = row.get(gx).unwrap();
        let local_files = manifest::load_note_files_one(&conn, gx).unwrap();
        assert_eq!(row.exported_md5, manifest::note_digest(&local_files), "清单摘要必须与文件表一致");
        assert!(
            manifest::load_unsynced_note_guids(&conn).unwrap().contains(gx),
            "该篇仍应带闩（还没上行）"
        );
        drop(conn);

        // 下一次上行即把本地版顶上去
        let rep_up = sync_up(&store, &writer_b, &b, p).await.unwrap();
        assert!(rep_up.manifest_uploaded, "本地未上行的改动应能上行");
        let snap = manifest::load_notes(&manifest::open_readonly(&b).unwrap())
            .unwrap()
            .get(gx)
            .unwrap()
            .exported_md5
            .clone();
        let key = cfg_of(&b).cloud_key(&format!(
            "{KEY_NATIVE}/notes/{{{gx}}}/s{snap}/{}",
            manifest::NOTE_BODY
        ));
        assert_eq!(store.get(&key).await.unwrap(), bx_body, "云端应已被本地版顶掉");
    }

    /// 护栏的**删除传播面**（承重检查）：写入端删掉一篇后，只读端本地还留着它 ——
    /// 「本地有 & 远端 note 表没有」**不是**本地改动，而是远端删除的正常传播，必须放行，
    /// 并把本地那份移进 `_trash`。判据靠**墓碑**：远端 `deleted` 表里有它 ≠ 本地新增。
    /// （没有这条区分时，删除永远传不到只读端 —— E 两机闭环第一次跑就栽在这里。）
    #[tokio::test]
    async fn test_down_propagates_remote_deletion() {
        // `delete_note` 取 `sync::try_acquire` 的**进程级**写锁 → 必须与库写测试共用串行闸门
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let a = temp_root("rm-a");
        let b = temp_root("rm-b");
        let guid = "88888888-2222-3333-4444-555555555555";
        seed_manifest(&a, guid, "<html><body>将被远端删除</body></html>");
        let store = MemStore::new();
        let p = noop_progress();
        let mut writer = cfg_of(&a);
        writer.role = crate::config::ROLE_WRITER.into();
        sync_up(&store, &writer, &a, p.clone()).await.unwrap();

        let mut reader = cfg_of(&b);
        reader.role = ROLE_READER.into();
        sync_down(&store, &reader, &b, p.clone()).await.unwrap();
        let note = b.join(exported_path_of(&b, guid));
        assert!(note.is_dir(), "只读端先得有这篇（v7 一篇 = 一个目录）");

        // 写入端删除（文件入回收站 + 清单落墓碑）→ 上行
        crate::library::delete_note(&a, &crate::config::index_file_for_library(&a), guid).unwrap();
        sync_up(&store, &writer, &a, p.clone()).await.unwrap();

        // 只读端下行：放行，且把本地那份移进回收站
        let rep = sync_down(&store, &reader, &b, p).await.unwrap();
        assert_eq!(rep.trashed, 1, "远端删掉的篇目应在只读端移入回收站: {:?}", rep.failures);
        assert!(!note.exists(), "原文件应已不在");
        let trash = b.join("_trash").join(crate::sync::today_utc());
        assert!(trash.is_dir(), "回收站日期目录应在 {}", trash.display());
        assert_eq!(std::fs::read_dir(&trash).unwrap().count(), 1, "回收站里应有 1 项（保留原相对路径）");
    }

    /// 反方向：只读端**自己删了**一篇却没上行 ⇒ 远端仍带着它。
    ///
    /// v6 的处置与旧口径相反：不阻断，而是**远端胜出 —— 把这一篇拉回来**
    /// （只读端本地删除永远上不去，留着"删掉"这个状态没有意义，覆盖是唯一能收敛的动作）。
    #[tokio::test]
    async fn test_down_restores_note_deleted_locally_on_reader() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let a = temp_root("rdel-a");
        let b = temp_root("rdel-b");
        let guid = "99999999-2222-3333-4444-555555555555";
        seed_manifest(&a, guid, "<html><body>只读端本地删除</body></html>");
        let store = MemStore::new();
        let p = noop_progress();
        let mut writer = cfg_of(&a);
        writer.role = crate::config::ROLE_WRITER.into();
        sync_up(&store, &writer, &a, p.clone()).await.unwrap();
        let mut reader = cfg_of(&b);
        reader.role = ROLE_READER.into();
        sync_down(&store, &reader, &b, p.clone()).await.unwrap();

        // 只读端本地删除（库层路径，绕过 UI 的置灰）—— 这正是"误把它当写入端"的动作
        crate::library::delete_note(&b, &crate::config::index_file_for_library(&b), guid).unwrap();
        assert!(!b.join(exported_path_of(&a, guid)).exists(), "本地文件已删");

        // 远端再前进一版，让下行真的走起来
        local_write(&a, guid, "<html><body>远端 v2</body></html>");
        sync_up(&store, &writer, &a, p).await.unwrap();

        // 不阻断：远端胜出 ⇒ 这一篇被拉回来
        let rep = sync_down(&store, &reader, &b, noop_progress()).await.expect("reader 不再阻断");
        assert!(rep.downloaded >= 1, "远端仍带着这篇 ⇒ 应被拉回来: {:?}", rep.failures);
        assert!(b.join(exported_path_of(&a, guid)).is_dir(), "被本地删掉的篇目应已拉回");
    }

    /// 承重④：`sync_down` 走**水位**短路（`remote.revision <= meta.revision` ⇒ 1 次 HEAD 就返回），
    /// 且下行**不铸版** —— 本地清单版本**等于**远端水位，不是"远端 +1"。
    ///
    /// **变异检查**：下行改成 `bump_revision()` → `local == remote` 必 FAILED。
    #[tokio::test]
    async fn test_down_aligns_watermark_and_short_circuits() {
        isolate_wiz_home();
        let a = temp_root("wm-a");
        let b = temp_root("wm-b");
        let guid = "eeeeeeee-2222-3333-4444-555555555555";
        seed_manifest(&a, guid, "<html><body>x</body></html>");
        let store = MemStore::new();
        let p = noop_progress();
        sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();

        let mut reader = cfg_of(&b);
        reader.role = ROLE_READER.into();
        let rep1 = sync_down(&store, &reader, &b, p.clone()).await.unwrap();
        // 下行不铸版：本地清单版本 == 远端水位
        let local_after = {
            let c = manifest::open_readonly(&b).unwrap();
            manifest::current_revision(&c)
        };
        assert_eq!(
            local_after,
            rep1.remote_revision.unwrap(),
            "下行**不铸版**：本地清单版本应等于远端水位"
        );
        // 水位已对齐 ⇒ 第二次直接 none、一个对象都不拉
        let rep2 = sync_down(&store, &reader, &b, p).await.unwrap();
        assert_eq!(rep2.direction, "none");
        assert_eq!(rep2.downloaded, 0);
    }

    /// 承重检查：**下行必须把闩清干净** —— 否则只读端每轮都会被判"本地脏"，
    /// 于是"只是落后"被读成"本地改过"（旧口径下这正是 U4 误判的来源）。
    /// 下下来的篇目带着远端的 `synced_revision`（>0）**不是**问题：那是铸造号，不是闩。
    #[tokio::test]
    async fn test_down_clears_latch_and_uses_synced_revision_not_row_revision() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let a = temp_root("gd-a");
        let b = temp_root("gd-b");
        let guid = "77777777-2222-3333-4444-555555555555";
        seed_manifest(&a, guid, "<html><body>same</body></html>");
        let store = MemStore::new();
        let p = noop_progress();
        sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        let mut reader = cfg_of(&b);
        reader.role = ROLE_READER.into();
        sync_down(&store, &reader, &b, p.clone()).await.unwrap();

        {
            let conn = manifest::open_and_migrate(&b).unwrap();
            assert!(
                manifest::load_unsynced_note_guids(&conn).unwrap().is_empty(),
                "下行来的篇目必须是**干净**的（闩清零）—— '闩' 与 '铸造号' 是两回事"
            );
            let srev = manifest::load_note_synced_revisions(&conn).unwrap();
            assert!(srev.get(guid).copied().unwrap_or(0) > 0, "但它带着远端的铸造号（>0）");
        }

        // 远端前进一版：本地只是**落后**，没人改过本地 → 必须放行（且要真的拉到新内容）
        local_write(&a, guid, "<html><body>same v2</body></html>");
        sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        let rep = sync_down(&store, &reader, &b, p).await.unwrap();
        assert!(rep.downloaded >= 1, "只读端落后时应能更新");
        assert_eq!(rep.overwrote_dirty, 0, "没人改过本地 ⇒ 不得报告覆盖本地脏");
        assert_eq!(rep.conflicts, 0, "落后不是冲突 ⇒ 不得留档");
    }

    /// 承重③：`sync_up` 的**空跑不铸版**与**铸版即清闩**两面。
    ///
    /// **变异检查**：去掉 `changed` 判据（无条件铸版）→ 第二次上行的 `local_revision`
    /// 会前进，断言必 FAILED；去掉 `mark_notes_synced` → 闩不清，同样 FAILED。
    #[tokio::test]
    async fn test_up_mints_only_when_changed_and_clears_latch() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let a = temp_root("up-a");
        let guid = "cccccccc-1111-2222-3333-444444444444";
        seed_manifest(&a, guid, "<html><body>v1</body></html>");
        let store = MemStore::new();
        let p = noop_progress();

        let rep1 = sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        let rev1 = rep1.local_revision;
        assert!(rep1.manifest_uploaded, "首轮应铸版并提交");
        {
            let c = manifest::open_readonly(&a).unwrap();
            assert!(manifest::load_unsynced_note_guids(&c).unwrap().is_empty(), "上行后闩必须清零");
            let srev = manifest::load_note_synced_revisions(&c).unwrap();
            assert_eq!(
                srev.get(guid).copied().unwrap_or(0),
                rev1 as i64,
                "synced_revision = 本轮铸造号"
            );
            assert_eq!(
                manifest::watermark(&c, manifest::DOCUMENT_WATERMARK),
                rev1,
                "文档水位应推进到本轮铸造号"
            );
        }

        // 空跑：闩干净 ⇒ 不铸版、不提交，且**连远端清单都不查**（无待上行项 ⇒ 不可能有冲突）
        let rep2 = sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        assert_eq!(rep2.direction, "none", "无待上行项 ⇒ 空跑");
        assert!(!rep2.manifest_uploaded, "空跑不得提交清单");
        assert_eq!(rep2.local_revision, rev1, "空跑不得推进版本号");
        assert_eq!(rep2.remote_revision, None, "空跑不打网络");

        // 真改一版 → 又铸新号，且只 +1
        local_write(&a, guid, "<html><body>v2</body></html>");
        let rep3 = sync_up(&store, &cfg_of(&a), &a, p).await.unwrap();
        assert_eq!(rep3.local_revision, rev1 + 1, "有改动才铸版，且只 +1");
        assert!(rep3.manifest_uploaded);
    }

    /// **§7.1 ①：本端基线已落后 ⇒ 提交前拦下**（`SYNC_MANIFEST_STALE`）。
    ///
    /// 场景就是 E 两机闭环 §9b 那个：第二台写入端的清单停在旧号，而远端已被先写者推进。
    /// 若放它上行，整份清单会把**别人那些行**一并写回旧值（对象字节却不回退）⇒
    /// 远端「清单行 ≠ 对象字节」的永久脱节。
    ///
    /// **LWW D1 起断言的是内层 `sync_up_once`**：外层 `sync_up` 会把 STALE 变成「下行对齐 →
    /// 重试」（见 `test_up_auto_aligns_and_retries_when_stale`），但**内层那道闸必须留着** ——
    /// 它是最后一道防线（对齐失败、或对齐后别处又推进时全靠它拦）。
    ///
    /// **变异检查**：删掉 `rm.revision > local_rev` 那道判据 → 本用例不再返回错误，
    /// `unwrap_err` 当场 panic；且"远端清单字节未被改动"的断言也会 FAILED。
    #[tokio::test]
    async fn test_up_aborts_when_local_manifest_is_stale() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let a = temp_root("stale-a");
        let b = temp_root("stale-b");
        let guid = "88888888-2222-3333-4444-555555555555";
        let other = "99999999-2222-3333-4444-555555555555";
        seed_manifest(&a, guid, "<html><body>v1</body></html>");
        let store = MemStore::new();
        let p = noop_progress();
        sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();

        // B 从 A 的基线出发（此刻与远端对齐），然后**远端又前进了一版**（A 改了别的篇）
        copy_lib(&a, &b);
        add_note(&a, other, "o", "<html><body>other</body></html>");
        sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        let remote_bytes = store.get(&cfg_of(&a).cloud_key("manifest.db")).await.unwrap();

        // B 也改了自己那一篇（有闩 ⇒ 会走到提交前判据），但它的基线已经旧了
        local_write(&b, guid, "<html><body>v1-from-b</body></html>");
        let err = sync_up_once(&store, &cfg_of(&b), &b, p).await.unwrap_err();
        assert!(err.contains("SYNC_MANIFEST_STALE"), "got: {err}");
        assert!(
            err.contains("云端未改动"),
            "错误信息必须点明云端没动过（否则用户会以为要人工修云端）: {err}"
        );
        assert_eq!(
            store.get(&cfg_of(&a).cloud_key("manifest.db")).await.unwrap(),
            remote_bytes,
            "拦下就必须**真的没写**：远端清单字节一字未动"
        );
        let c = manifest::open_readonly(&b).unwrap();
        assert!(
            !manifest::load_unsynced_note_guids(&c).unwrap().is_empty(),
            "被拦下 ⇒ 闩必须**保持置位**（改动没丢，对齐后还能再上行）"
        );
    }

    /// **§7.1 ②：条件 PUT 未命中（412）⇒ 回滚本轮铸版**。
    ///
    /// 这是"读—改—写窗口里被第二个写入端插队"的那个分支：服务端判条件不过，客户端必须把
    /// 刚铸的版本号与清掉的闩**整体回滚**，否则"本地以为已发布、云端其实没收到、闩又清了"
    /// ⇒ 这些改动永远不再上传。
    ///
    /// **变异检查**：把 `ConditionalPut::PreconditionFailed` 分支当成成功（或忽略回滚）→
    /// `assert_eq!(current_revision, rev1)` 与"闩仍置位"两条同时 FAILED。
    #[tokio::test]
    async fn test_up_conditional_put_412_rolls_back_mint() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let a = temp_root("cond412-a");
        let guid = "aaaaaaaa-3333-4444-5555-666666666666";
        seed_manifest(&a, guid, "<html><body>v1</body></html>");
        let store = MemStore::new();
        let p = noop_progress();
        let rep1 = sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        let rev1 = rep1.local_revision;
        let remote_bytes = store.get(&cfg_of(&a).cloud_key("manifest.db")).await.unwrap();

        local_write(&a, guid, "<html><body>v2</body></html>");
        store.force_precondition_failed(); // 模拟"提交那一刻别人抢先写了"
        // **D1 起断言内层**：外层会把 412 变成「对齐 → 重试」，回滚本身由内层保证
        let err = sync_up_once(&store, &cfg_of(&a), &a, p.clone()).await.unwrap_err();
        assert!(err.contains("SYNC_MANIFEST_CONFLICT"), "got: {err}");
        assert!(err.contains("已回滚本轮铸版"), "got: {err}");
        assert_eq!(
            store.get(&cfg_of(&a).cloud_key("manifest.db")).await.unwrap(),
            remote_bytes,
            "412 ⇒ 远端清单不得被改动"
        );
        let c = manifest::open_readonly(&a).unwrap();
        assert_eq!(
            manifest::current_revision(&c),
            rev1,
            "本地铸版必须被回滚（否则本地编号凭空前进，与云端对不上）"
        );
        assert!(
            !manifest::load_unsynced_note_guids(&c).unwrap().is_empty(),
            "闩必须恢复为待上行（否则这次改动永远不再上传 = 静默丢数据）"
        );
        drop(c);

        // 反面：下一轮（不再注入 412）必须能正常补上 —— 回滚是可恢复的，不是死局
        let rep2 = sync_up(&store, &cfg_of(&a), &a, p).await.unwrap();
        assert_eq!(rep2.local_revision, rev1 + 1, "重试应正常铸版");
        assert!(rep2.manifest_uploaded);
    }

    /// **§7.1 ③：服务端不支持条件写 ⇒ 降级为无条件 PUT**（纵深防御不可用不该阻断同步）。
    ///
    /// **变异检查**：把"不支持"也当错误返回 → 本用例的 `unwrap` 直接 panic。
    #[tokio::test]
    async fn test_up_falls_back_when_conditional_put_unsupported() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let a = temp_root("cond501-a");
        let guid = "bbbbbbbb-3333-4444-5555-666666666666";
        seed_manifest(&a, guid, "<html><body>v1</body></html>");
        let store = MemStore::new();
        let p = noop_progress();
        sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        local_write(&a, guid, "<html><body>v2</body></html>");
        store.force_precondition_unsupported();
        let rep = sync_up(&store, &cfg_of(&a), &a, p).await.unwrap();
        assert!(rep.manifest_uploaded, "降级后仍应完成提交");
        let c = manifest::open_readonly(&a).unwrap();
        assert!(manifest::load_unsynced_note_guids(&c).unwrap().is_empty(), "闩照样得清");
    }

    /// 承重⑦：`_conflicts/` GC —— mtime 超 30 天的留档被物理删除，未超期的保留。
    /// 与 `_trash/` 的 GC 同构：**只动物理文件、不写清单**（故不误伤任何判据）。
    ///
    /// **变异检查**：阈值改回"不删除"（或把 `days` 写死成 `u64::MAX`）→ 必 FAILED。
    #[test]
    fn test_gc_conflicts_retention_and_traversal_guard() {
        let root = temp_root("gcc");
        let dir = root.join(CONFLICT_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("aaaa-bbbb_3.zip");
        let fresh = dir.join("aaaa-bbbb_7.zip");
        std::fs::write(&old, vec![0u8; 64]).unwrap();
        std::fs::write(&fresh, vec![0u8; 8]).unwrap();
        // 把 old 的 mtime 拨到 31 天前（GC 按**文件 mtime**计龄）
        let back = std::time::SystemTime::now() - std::time::Duration::from_secs(31 * 86_400);
        let f = std::fs::File::options().write(true).open(&old).unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(back)).unwrap();
        drop(f);

        let rep = gc_conflicts(&root, CONFLICT_RETENTION_DAYS).unwrap();
        assert_eq!(rep.removed, 1, "超期留档应被删除");
        assert_eq!(rep.bytes, 64);
        assert_eq!(rep.kept, 1, "未超期留档应保留");
        assert!(!old.exists(), "超期留档必须物理删除");
        assert!(fresh.exists(), "未超期留档不得被删");

        // 幂等：再跑一遍无副作用
        let rep2 = gc_conflicts(&root, CONFLICT_RETENTION_DAYS).unwrap();
        assert_eq!(rep2.removed, 0);

        // 路径穿越防线：符号链接指向 _conflicts 之外 → 拒绝删除
        let outside = temp_root("gcc-outside");
        std::fs::write(outside.join("victim.txt"), b"do-not-delete").unwrap();
        #[cfg(unix)]
        {
            let link = dir.join("escape.zip");
            std::os::unix::fs::symlink(outside.join("victim.txt"), &link).unwrap();
            let _ = gc_conflicts(&root, 0); // days=0 ⇒ 全部"超期"，专测穿越防线
            assert!(outside.join("victim.txt").exists(), "穿越目标不得被删");
        }
        let _ = std::fs::remove_dir_all(&outside);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// D0 护栏：对象键的 `native/` 段是**冻结的协议字面量**（键即协议，不得改动）
    #[tokio::test]
    async fn test_object_keys_use_native_segment() {
        isolate_wiz_home();
        let src = temp_root("seg");
        let guid = "44444444-2222-3333-4444-555555555555";
        seed_manifest(&src, guid, "<html><body>payload</body></html>");
        let cfg = cfg_of(&src);
        let store = MemStore::new();
        sync_up(&store, &cfg, &src, noop_progress()).await.unwrap();
        let snap = manifest::load_notes(&manifest::open_readonly(&src).unwrap())
            .unwrap()
            .get(guid)
            .unwrap()
            .exported_md5
            .clone();
        let key = cfg.cloud_key(&format!(
            "{KEY_NATIVE}/notes/{{{guid}}}/s{snap}/{}",
            manifest::NOTE_BODY
        ));
        assert!(store.head(&key).await.unwrap().is_some(), "键必须是 {key}");
        // 反向断言：不得存在没有格式段的键（键即协议，删段会改变全部对象路径）
        assert!(store
            .head(&cfg.cloud_key(&format!("notes/{{{guid}}}/s{snap}/{}", manifest::NOTE_BODY)))
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn test_manifest_uploaded_last_and_revision_meta() {
        isolate_wiz_home();
        let src = temp_root("src2");
        seed_manifest(&src, "22222222-2222-3333-4444-555555555555", "<html><body>x</body></html>");
        let cfg = cfg_of(&src);
        let store = MemStore::new();
        sync_up(&store, &cfg, &src, noop_progress()).await.unwrap();
        let h = store.head(&cfg.cloud_key("manifest.db")).await.unwrap().unwrap();
        // 清单 meta.revision = **提交点铸出的号**：建库时 seed 的 1 被铸成 2
        // （库内写不铸版、只有上行提交点能铸 —— 见 `docs/版本2.md·第一篇` §4.1/§8）
        let expected = {
            let c = manifest::open_readonly(&src).unwrap();
            manifest::current_revision(&c).to_string()
        };
        assert_eq!(h.meta("revision").unwrap(), &expected);
        assert_eq!(expected, "2", "库内写不铸版、提交点才铸：1 → 2");
        assert_eq!(h.meta("content-md5").unwrap(), &manifest::md5_file(&src.join(manifest::MANIFEST_NAME)).unwrap());
        assert!(h.meta("updated-by").is_some());
    }

    #[tokio::test]
    async fn test_sync_down_without_remote_manifest_errors() {
        isolate_wiz_home();
        let dst = temp_root("dst2");
        let store = MemStore::new();
        let err = sync_down(&store, &cfg_of(&dst), &dst, noop_progress()).await.unwrap_err();
        assert!(err.contains("SYNC_NO_MANIFEST"));
    }

    #[test]
    fn test_gc_trash_retention_and_traversal_guard() {
        let root = temp_root("gc");
        let old = root.join("_trash").join("2020-01-01");
        let fresh = root.join("_trash").join(today_utc());
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&fresh).unwrap();
        std::fs::write(old.join("a.zip"), vec![0u8; 100]).unwrap();
        std::fs::write(fresh.join("b.zip"), vec![0u8; 7]).unwrap();

        let rep = gc_trash(&root, TRASH_RETENTION_DAYS).unwrap();
        assert_eq!(rep.removed, 1, "超期目录清理");
        assert_eq!(rep.bytes, 100);
        assert_eq!(rep.kept, 1, "当日目录保留");
        assert!(!old.exists());
        assert!(fresh.exists());

        // 幂等：再跑一遍无副作用
        let rep2 = gc_trash(&root, TRASH_RETENTION_DAYS).unwrap();
        assert_eq!(rep2.removed, 0);

        // 路径穿越防线：符号链接指向 _trash 之外 → 拒绝删除
        let outside = temp_root("outside");
        std::fs::write(outside.join("victim.txt"), b"do-not-delete").unwrap();
        let link = root.join("_trash").join(today_utc()).join("escape");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let rep3 = gc_trash(&root, TRASH_RETENTION_DAYS).unwrap();
        assert!(outside.join("victim.txt").exists(), "穿越目标不得被删");
        let _ = rep3;
        let _ = std::fs::remove_dir_all(&outside);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// U5 冲突留档路径口径（下行/上行两侧共用它）。v7 留档是**目录**（一版 = 一棵文件树）。
    #[test]
    fn test_conflict_rel_path_shape() {
        assert_eq!(
            conflict_rel_path("55555555-2222-3333-4444-555555555555", 7),
            "_conflicts/55555555-2222-3333-4444-555555555555_7"
        );
        // 带花括号的 guid 归一化（与云端键同一口径）
        assert_eq!(
            conflict_rel_path("{55555555-2222-3333-4444-555555555555}", 1),
            "_conflicts/55555555-2222-3333-4444-555555555555_1"
        );
        // revision 不同 → 文件名不同 ⇒ 多次冲突都留得下（不会互相覆盖）
        assert_ne!(
            conflict_rel_path("g", 1),
            conflict_rel_path("g", 2),
            "带 revision 的意义就是多次冲突都能留存"
        );
    }

    #[test]
    fn test_days_from_civil_roundtrip() {
        let (y, m, d) = today_ymd();
        let days = days_from_civil(y, m, d);
        assert_eq!(parse_date(&format!("{y:04}-{m:02}-{d:02}")), Some(days));
        // 已知锚点：2026-09-17（1970-01-01 起算）
        assert_eq!(days_from_civil(2026, 9, 17), 20_713);
    }

    // ==================================================================================
    // LWW 选型定稿 §5.1 的 6 条承重单测（D1 提交循环 / D2 风险篇条件覆盖 / D5 附件下行）
    // ==================================================================================
    //
    // 计数口径提醒：`seed_manifest` 把 `meta.revision` 置为 **1**（= "已有第 1 版"），
    // 故首次 `sync_up` 铸出的是 **rev2**。下面所有 rev 断言都按这个基准。

    /// 造一行附件 + 本地实体文件（`_attachments/{name}` = A1' 库内保留区）。
    /// 返回 `(file_path, 本地绝对路径, 云端相对键)`。
    fn seed_attachment(root: &Path, name: &str, body: &[u8]) -> (String, PathBuf, String) {
        let file_path = format!("attachments/{name}");
        let local = root.join(manifest::disk_rel_path(&file_path));
        std::fs::create_dir_all(local.parent().unwrap()).unwrap();
        std::fs::write(&local, body).unwrap();
        let cloud_rel = format!("{KEY_NATIVE}/attachments/{name}");
        let conn = manifest::open_and_migrate(root).unwrap();
        conn.execute(
            "INSERT INTO attachment(file_path, display_name, size, tier, document_guid, \
             source, cloud_key, dirty, synced_revision) VALUES (?1, ?2, ?3, 1, NULL, 'note', ?4, 0, 0)",
            rusqlite::params![file_path, name, body.len() as i64, cloud_rel],
        )
        .unwrap();
        (file_path, local, cloud_rel)
    }

    /// 某篇正文文件在云端的**快照对象键**（v7：`notes/{GUID}/s{摘要}/note.md`）
    fn note_object_key(cfg: &SyncSettings, guid: &str, snap: &str) -> String {
        cfg.cloud_key(&format!(
            "{KEY_NATIVE}/notes/{}/s{snap}/{}",
            braced(guid),
            manifest::NOTE_BODY
        ))
    }

    /// 读清单里某篇当前的快照号（= 目录摘要）
    fn snapshot_of(root: &Path, guid: &str) -> String {
        manifest::load_notes(&manifest::open_readonly(root).unwrap())
            .unwrap()
            .get(guid)
            .expect("清单里应有该篇")
            .exported_md5
            .clone()
    }

    /// **D1-1：STALE ⇒ 自动下行对齐 → 重判 → 重提交成功**（不再让用户手工"先 down 再 up"）。
    ///
    /// 场景 = 第二台写入端 B 的清单停在旧号，远端已被 A 推进。
    /// 期望：`sync_up` 返回 Ok，`retried == 1`，铸版号 = 远端号 + 1，B 的正文真的进了云端。
    ///
    /// **变异检查**：把 D1 改回「STALE 直接 Err」→ `expect` 当场 panic。
    #[tokio::test]
    async fn test_up_auto_aligns_and_retries_when_stale() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let a = temp_root("lww-d1a");
        let b = temp_root("lww-d1b");
        let guid = "11111111-aaaa-3333-4444-555555555555";
        let other = "22222222-bbbb-3333-4444-555555555555";
        seed_manifest(&a, guid, "<html><body>v1</body></html>");
        let store = MemStore::new();
        let p = noop_progress();
        let r1 = sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        assert_eq!(r1.local_revision, 2, "首铸 = seed 的 1 + 1");

        copy_lib(&a, &b); // B 从 rev2 的基线出发
        add_note(&a, other, "o", "<html><body>other</body></html>");
        let r2 = sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        let rev_before = r2.local_revision; // 3

        local_write(&b, guid, "<html><body>v1-from-b</body></html>");
        let rep = sync_up(&store, &cfg_of(&b), &b, p)
            .await
            .expect("D1：STALE 必须被自动对齐后重试，而不是失败");
        assert_eq!(rep.retried, 1, "应记录一次对齐重试");
        assert_eq!(rep.local_revision, rev_before + 1, "对齐后正常铸版，且只 +1");
        assert!(rep.manifest_uploaded, "重试成功后必须提交清单");
        assert!(rep.failures.is_empty(), "{:?}", rep.failures);

        // 云端对象必须真的是 B 的正文（不是"本地以为成功了"）
        let snap = snapshot_of(&b, guid);
        let expect_md5 = manifest::md5_file(
            &b.join(exported_path_of(&b, guid)).join(manifest::NOTE_BODY),
        )
        .unwrap();
        let head = store
            .head(&note_object_key(&cfg_of(&b), guid, &snap))
            .await
            .unwrap()
            .expect("远端应有该篇正文对象");
        assert_eq!(
            head.meta("content-md5").map(|s| s.as_str()),
            Some(expect_md5.as_str()),
            "对齐重试后云端对象必须是 B 这一版"
        );
        // 远端清单号与本地一致
        let mh = store
            .head(&cfg_of(&b).cloud_key("manifest.db"))
            .await
            .unwrap()
            .unwrap();
        let rev_str = rep.local_revision.to_string();
        assert_eq!(
            mh.meta("revision").map(|s| s.as_str()),
            Some(rev_str.as_str()),
            "远端清单号必须与本地铸版号一致"
        );
    }

    /// **D1-2：三次都未命中 ⇒ 明确错误码 + 闩全保持 + 云端清单字节一字未变**。
    ///
    /// **变异检查**：把重试次数改成 1（或把 412 当成功）→ 错误码/断言 FAILED。
    #[tokio::test]
    async fn test_up_retry_exhausted_keeps_latch_and_cloud_intact() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let a = temp_root("lww-d1-exhaust");
        let guid = "33333333-aaaa-3333-4444-555555555555";
        seed_manifest(&a, guid, "<html><body>v1</body></html>");
        let store = MemStore::new();
        let p = noop_progress();
        let r1 = sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        let rev1 = r1.local_revision;

        local_write(&a, guid, "<html><body>v2</body></html>");
        let manifest_key = cfg_of(&a).cloud_key("manifest.db");
        let remote_bytes = store.get(&manifest_key).await.unwrap();
        store.force_precondition_failed_times(3); // 三次尝试，三次都被抢先

        let err = sync_up(&store, &cfg_of(&a), &a, p).await.unwrap_err();
        assert!(
            err.contains("SYNC_MANIFEST_CONFLICT_RETRY_EXHAUSTED"),
            "必须是「重试耗尽」这个明确错误码，不能报成别的: {err}"
        );
        assert!(err.contains("云端未改动"), "必须点明云端没动过: {err}");
        assert_eq!(
            store.get(&manifest_key).await.unwrap(),
            remote_bytes,
            "连撞三次 ⇒ 远端清单字节必须一字未变"
        );
        let c = manifest::open_readonly(&a).unwrap();
        assert_eq!(
            manifest::current_revision(&c),
            rev1,
            "每次 412 都要回滚铸版（三次都回滚）"
        );
        assert!(
            !manifest::load_unsynced_note_guids(&c).unwrap().is_empty(),
            "闩必须全保持（下次同步还能再试）"
        );
    }

    /// **风险篇（本地胜出）→ 先旁置远端版，再写新快照并顶掉远端清单行**。
    ///
    /// 意义：对象上传发生在清单 PUT 之前。v7 的对象是**不可变快照**（§5.3），本端永远写新 key，
    /// 对方那版字节不会被覆盖 —— 所以“不静默丢数据”靠的是「先把远端版旁置到 `_conflicts/`」。
    ///
    /// **变异检查**：去掉风险篇旁置 → `conflicts == 1` 与“留档内容 == 远端原字节”同时 FAILED；
    /// 把 `PUT-If-Absent` 改回 `If-Match`（旧 D2）→ `if_match_file_puts() == 0` 必 FAILED。
    #[tokio::test]
    async fn test_up_risk_note_places_remote_then_conditional_put() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let a = temp_root("lww-d2a");
        let b = temp_root("lww-d2b");
        let guid = "44444444-aaaa-3333-4444-555555555555";
        seed_manifest(&a, guid, "<html><body>v1</body></html>");
        let store = MemStore::new();
        let p = noop_progress();
        sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();

        copy_lib(&a, &b);
        local_write(&b, guid, "<html><body>远端版 v2</body></html>");
        sync_up(&store, &cfg_of(&b), &b, p.clone()).await.unwrap();
        let remote_srev = {
            let c = manifest::open_readonly(&b).unwrap();
            manifest::load_note_synced_revisions(&c)
                .unwrap()
                .get(guid)
                .copied()
                .unwrap_or(0)
        };
        assert!(remote_srev > 2, "B 应已铸出新号: {remote_srev}");
        let remote_body = note_body(&b, "docs/n");
        let remote_snap = snapshot_of(&b, guid);

        // A 基于旧号改同一篇，**不手工 down**：D1 会自动对齐，对齐后这一篇成为风险篇
        local_write(&a, guid, "<html><body>本地版 v2</body></html>");
        let local_body = note_body(&a, "docs/n");
        let rep = sync_up(&store, &cfg_of(&a), &a, p).await.unwrap();

        assert_eq!(rep.retried, 1, "A 应经历一次对齐重试");
        assert_eq!(rep.conflicts, 1, "必须旁置 1 篇远端版: {:?}", rep.failures);
        assert_eq!(
            rep.overwritten_remote, 1,
            "D4：提交成功顶掉远端清单行必须计入 overwritten_remote"
        );
        assert_eq!(
            store.if_match_file_puts(),
            0,
            "v7 对象不可变（§5.3）⇒ 笔记文件永不带 If-Match，只 PUT-If-Absent"
        );
        assert!(
            store.conditional_file_puts() >= 1,
            "快照对象必须走条件写（PUT-If-Absent）而不是无条件覆盖"
        );
        let conflict = a.join(conflict_rel_path(guid, remote_srev));
        assert!(conflict.is_dir(), "留档应在 {}", conflict.display());
        assert_eq!(
            note_body(&a, &conflict_rel_path(guid, remote_srev)),
            remote_body,
            "留档的必须是**远端那一版**（先旁置、后提交）"
        );
        let snap = snapshot_of(&a, guid);
        assert_eq!(
            store.get(&note_object_key(&cfg_of(&a), guid, &snap)).await.unwrap(),
            local_body,
            "本端胜出：新快照对象应就是本端这一版"
        );
        assert_eq!(
            store
                .get(&note_object_key(&cfg_of(&a), guid, &remote_snap))
                .await
                .unwrap(),
            remote_body,
            "远端旧快照是**不可变**的 ⇒ 字节仍在（保留期内可恢复）"
        );
        assert_eq!(
            rep.local_revision as i64,
            remote_srev + 1,
            "铸版号接在远端之后"
        );
    }

    /// **D2-1b：`sync_up_once` 自己必须旁置，不依赖 `sync_down` 恰好先跑过**。
    ///
    /// 为什么单列一条：一键同步是 down→up，`sync_down` 的 writer 分支**也会**旁置同一份副本，
    /// 于是「up 自己的旁置」在端到端里被掩盖了 —— 去掉它，`test_up_risk_note_places_remote_...`
    /// 依然绿（变异 M3 SURVIVED 的实测原因）。这里直接构造「本端清单已是远端那一版，
    /// 但该篇 `synced_revision` 记录落后」的状态（= 从旧备份恢复库、或历史库口径不一致的形态），
    /// 让 **up 成为唯一的旁置者**：M3 必须在这种状态里被抓住。
    #[tokio::test]
    async fn test_up_places_conflict_copy_without_down() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let a = temp_root("lww-d2-uponly-a");
        let b = temp_root("lww-d2-uponly-b");
        let guid = "99999999-aaaa-3333-4444-555555555555";
        seed_manifest(&a, guid, "<html><body>v1</body></html>");
        let store = MemStore::new();
        let p = noop_progress();
        sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        copy_lib(&a, &b);
        local_write(&b, guid, "<html><body>远端 v2</body></html>");
        sync_up(&store, &cfg_of(&b), &b, p.clone()).await.unwrap();
        let remote_srev = {
            let c = manifest::open_readonly(&b).unwrap();
            manifest::load_note_synced_revisions(&c)
                .unwrap()
                .get(guid)
                .copied()
                .unwrap_or(0)
        };
        let remote_body = note_body(&b, "docs/n");

        // A 拿到 B 的**整份清单**（meta.revision 已对齐 ⇒ 不会触发 STALE/对齐路径），
        // 但把该篇的 srev 压回 1 ⇒ up 自己判出风险篇。
        copy_lib(&b, &a);
        local_write(&a, guid, "<html><body>本地 v2</body></html>");
        {
            let c = manifest::open_and_migrate(&a).unwrap();
            manifest::set_note_synced_revision(&c, guid, 1).unwrap();
        }

        let rep = sync_up(&store, &cfg_of(&a), &a, p).await.unwrap();
        assert_eq!(rep.retried, 0, "本端 meta.revision 已对齐，不该走重试路径");
        assert_eq!(rep.conflicts, 1, "up 自己必须旁置远端版: {:?}", rep.failures);
        let conflict = a.join(conflict_rel_path(guid, remote_srev));
        assert!(
            conflict.is_dir(),
            "up 不得把旁置责任推给 down —— 副本应在 {}",
            conflict.display()
        );
        assert_eq!(
            note_body(&a, &conflict_rel_path(guid, remote_srev)),
            remote_body
        );
    }

    /// **D2-2（v7 版）：对象不可变 ⇒ 本端上传不会撞开别人的快照**。
    ///
    /// 旧语义（对象级 `If-Match` + 412 跳过）已随 §5.3 作废：上传永远写**新快照目录**
    /// （`s{摘要}/`，PUT-If-Absent），别人写的旧快照对象字节不会被本端改写。因此本用例
    /// 验的是两条不变量：① 本端自己的新快照对象内容正确；② 对方旧快照字节一字未变
    /// （保留期内可恢复，就是冲突副本的云端兼底）。
    #[tokio::test]
    async fn test_up_risk_note_keeps_remote_snapshot_immutable() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let a = temp_root("lww-d2-imm-a");
        let b = temp_root("lww-d2-imm-b");
        let guid = "55555555-aaaa-3333-4444-555555555555";
        seed_manifest(&a, guid, "<html><body>v1</body></html>");
        let store = MemStore::new();
        let p = noop_progress();
        sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();

        copy_lib(&a, &b);
        local_write(&b, guid, "<html><body>远端版 v2</body></html>");
        sync_up(&store, &cfg_of(&b), &b, p.clone()).await.unwrap();
        let remote_body = note_body(&b, "docs/n");
        let remote_snap = snapshot_of(&b, guid);

        local_write(&a, guid, "<html><body>本地版 v2</body></html>");
        let local_body = note_body(&a, "docs/n");

        let rep = sync_up(&store, &cfg_of(&a), &a, p).await.unwrap();
        assert!(rep.failures.is_empty(), "{:?}", rep.failures);
        let local_snap = snapshot_of(&a, guid);
        assert_ne!(local_snap, remote_snap, "两版内容不同 ⇒ 快照号必然不同");
        assert_eq!(
            store
                .get(&note_object_key(&cfg_of(&a), guid, &local_snap))
                .await
                .unwrap(),
            local_body,
            "本端新快照对象必须是本地这一版"
        );
        assert_eq!(
            store
                .get(&note_object_key(&cfg_of(&a), guid, &remote_snap))
                .await
                .unwrap(),
            remote_body,
            "对方旧快照对象**不可变**：不得被本端改写"
        );
        assert_eq!(
            rep.direction, "up",
            "本端胜出并提交成功 ⇒ 方向应为 up"
        );
    }

    /// **多写者：后提交者胜出，落败那版可在 `_conflicts/` 寻回**（§5.1 第 5 条）。
    ///
    /// 这是提交序 LWW 的**核心语义**：谁最后提交谁赢，且被顶掉的那一版**必须有副本**
    /// （30 天 GC 是唯一反悔窗口）。
    #[tokio::test]
    async fn test_multi_writer_later_commit_wins_and_loser_is_retained() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let a = temp_root("lww-mw-a");
        let b = temp_root("lww-mw-b");
        let guid = "66666666-aaaa-3333-4444-555555555555";
        seed_manifest(&a, guid, "<html><body>v1</body></html>");
        let store = MemStore::new();
        let p = noop_progress();
        sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        copy_lib(&a, &b);

        // A 先提交 v2（rev3）
        local_write(&a, guid, "<html><body>A-v2</body></html>");
        sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        let a_body = note_body(&a, "docs/n");
        let a_srev = {
            let c = manifest::open_readonly(&a).unwrap();
            manifest::load_note_synced_revisions(&c)
                .unwrap()
                .get(guid)
                .copied()
                .unwrap_or(0)
        };

        // B 后提交 v2（自动对齐后 rev4）⇒ 后提交者胜
        local_write(&b, guid, "<html><body>B-v2</body></html>");
        let b_body = note_body(&b, "docs/n");
        let rep = sync_up(&store, &cfg_of(&b), &b, p).await.unwrap();
        assert_eq!(rep.overwritten_remote, 1, "B 应顶掉 A 的那一行");
        let b_snap = snapshot_of(&b, guid);
        assert_eq!(
            store.get(&note_object_key(&cfg_of(&b), guid, &b_snap)).await.unwrap(),
            b_body,
            "后提交者胜出：云端清单行 + 快照对象必须是 B 那一版"
        );
        // 落败版（A 那一版）必须有副本，且按**远端 srev** 定名
        let kept = b.join(conflict_rel_path(guid, a_srev));
        assert!(kept.is_dir(), "落败版应留档于 {}", kept.display());
        assert_eq!(
            note_body(&b, &conflict_rel_path(guid, a_srev)),
            a_body,
            "留档的必须是 A 那一版的**原始字节**"
        );
    }

    /// **D5：附件下行判据 = md5 比对，不一致则云端胜**。
    ///
    /// 反面（旧行为）：`if !local.exists()` ⇒ 本地有同名文件就永不下载（静默分叉）。
    /// 这里走**真实双机路径**（B 改附件 → 上行铸版 → A 下行），断言三件事：
    /// ① 不一致 ⇒ 本地被云端版覆盖；② 该轮真的发了 GET；③ md5 一致后**不再重下**
    /// （用"下一轮只多了 1 篇笔记 ⇒ downloaded 恰好 1"来证明附件没有掺进来）。
    ///
    /// **变异检查**：M6 改回 `if !local.exists()` → 第 ① 步 `downloaded` 会是 0 ⇒ FAILED。
    #[tokio::test]
    async fn test_down_attachment_cloud_wins_when_md5_differs() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let a = temp_root("lww-att-down-a");
        let b = temp_root("lww-att-down-b");
        let guid = "77777777-aaaa-3333-4444-555555555555";
        let other = "88888888-aaaa-3333-4444-555555555555";
        seed_manifest(&a, guid, "<html><body>note</body></html>");
        let (_fp, local_a, _cloud_rel) = seed_attachment(&a, "pic.bin", b"LOCAL-OLD");
        let store = MemStore::new();
        let p = noop_progress();
        sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        copy_lib(&a, &b);

        // 另一台设备改同一个附件并提交（真实路径：附件变了 ⇒ 一定伴随一次清单铸版）
        let local_b = b.join(manifest::disk_rel_path("attachments/pic.bin"));
        std::fs::write(&local_b, b"CLOUD-NEW").unwrap();
        let rb = sync_up(&store, &cfg_of(&b), &b, p.clone()).await.unwrap();
        assert_eq!(rb.uploaded, 1, "B 应只上传这一个附件对象");

        let d1 = sync_down(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();
        assert_eq!(
            std::fs::read(&local_a).unwrap(),
            b"CLOUD-NEW",
            "md5 不一致 ⇒ 云端胜，本地版被覆盖"
        );
        assert_eq!(d1.downloaded, 1, "应真的发了一次 GET（旧判据下这里是 0）");
        assert!(
            !a.join(CONFLICT_DIR).exists(),
            "D5 明确不旁置（2026-10-17 拍板）⇒ 不得产生 _conflicts/"
        );

        // 让远端再前进一版（B 新增一篇笔记），A 再下行：附件 md5 已一致 ⇒ 不得重下。
        // `downloaded == 1` 恰好是"那一篇笔记"，附件若掺进来就会是 2。
        add_note(&b, other, "o2", "<html><body>另一个改动</body></html>");
        sync_up(&store, &cfg_of(&b), &b, p.clone()).await.unwrap();
        let d2 = sync_down(&store, &cfg_of(&a), &a, p).await.unwrap();
        assert_eq!(d2.downloaded, 1, "只该拉那篇笔记：附件 md5 一致 ⇒ 一个 GET 都不发");
        assert_eq!(std::fs::read(&local_a).unwrap(), b"CLOUD-NEW");
    }

    // ---------------------------------------------------------------- 按需下载（cloud-only 库）

    /// 按需策略的 cfg（其余字段与 [`cfg_of`] 一致，`local_root` 仍指向不存在目录 ⇒ 反向验证
    /// "没有任何一行代码偷看它"）。
    fn cfg_ondemand(root: &Path) -> SyncSettings {
        SyncSettings {
            download_policy: crate::config::POLICY_ON_DEMAND.into(),
            ..cfg_of(root)
        }
    }

    fn index_note_count(db: &Path) -> i64 {
        rusqlite::Connection::open(db)
            .unwrap()
            .query_row("SELECT count(*) FROM note", [], |r| r.get(0))
            .unwrap()
    }

    fn fts_hits(db: &Path, kw: &str) -> i64 {
        rusqlite::Connection::open(db)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM note_fts WHERE note_fts MATCH ?1",
                [kw],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// 造一个"两端都在"的场景：A 已有两篇并全量上行，B 用**按需策略**首次下行。
    /// 返回 `(a, b, store, cfg_b, index_db_b, guid1, guid2)`。
    async fn setup_on_demand(tag: &str) -> (PathBuf, PathBuf, MemStore, SyncSettings, PathBuf, String, String) {
        let a = temp_root(&format!("od-a-{tag}"));
        let b = temp_root(&format!("od-b-{tag}"));
        let g1 = "11111111-2222-3333-4444-777777777777";
        let g2 = "22222222-3333-4444-5555-888888888888";
        seed_manifest(&a, g1, "<html><body>苹果 bluestore 集群</body></html>");
        add_note(&a, g2, "m", "<html><body>乙篇 蓝鲸乙</body></html>");
        let store = MemStore::new();
        let p = noop_progress();
        sync_up(&store, &cfg_of(&a), &a, p).await.unwrap();
        let cfg_b = cfg_ondemand(&b);
        let idx = crate::config::index_file_for_library(&b);
        (a, b, store, cfg_b, idx, g1.into(), g2.into())
    }

    /// **核心口径**：按需模式下 `sync_down` = **只同步数据库（清单）**。
    ///
    /// 断言四件事，少一件都会让"本地没有笔记、都在云端"变成半成品：
    /// ① 一个笔记包都不落盘；② 清单已替换且水位已对齐；③ 索引里**篇数齐全**（树/列表可用）；
    /// ④ 未下载篇的正文**不在** FTS 里（这是按需模式的固有代价，必须显式承认而不是假装能搜）。
    #[tokio::test]
    async fn test_down_on_demand_syncs_manifest_only() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let (a, b, store, cfg_b, idx, g1, g2) = setup_on_demand("down").await;
        let p = noop_progress();

        let rep = sync_down(&store, &cfg_b, &b, p.clone()).await.unwrap();
        assert_eq!(rep.direction, "down");
        assert_eq!(rep.downloaded, 0, "按需模式：一个笔记包都不下");
        assert_eq!(rep.pending, 2, "两篇都记入「待按需拉取」");
        assert!(rep.failures.is_empty(), "{:?}", rep.failures);

        // ② 清单在，且水位与远端一致
        assert!(b.join(manifest::MANIFEST_NAME).is_file(), "清单必须已同步（这就是「数据库」）");
        let local_rev = {
            let c = manifest::open_readonly(&b).unwrap();
            manifest::current_revision(&c)
        };
        assert_eq!(local_rev, rep.remote_revision.unwrap(), "下行对齐水位（不铸版）");

        // ① 磁盘上没有包
        for g in [&g1, &g2] {
            let rel = exported_path_of(&a, g);
            assert!(
                !b.join(&rel).exists(),
                "按需模式下不得落盘: {rel}（否则就不是「本地没有笔记」）"
            );
        }

        // ③ 索引篇数齐全（清单直接作为输入）；④ 正文未进 FTS
        assert_eq!(index_note_count(&idx), 2, "树/列表要能列出全部篇目");
        assert_eq!(
            fts_hits(&idx, "bluestore"),
            0,
            "未下载篇的正文不可检索（按需模式的固有代价，拉取后才补上）"
        );
    }

    /// 打开一篇 ⇒ 只把**这一篇**从云端拉下来，并补上它的正文索引；
    /// **清单一个字节都不改**（不置脏、不铸版）。
    #[tokio::test]
    async fn test_fetch_note_pulls_one_package_and_indexes_body() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let (a, b, store, cfg_b, idx, g1, g2) = setup_on_demand("fetch").await;
        let p = noop_progress();
        sync_down(&store, &cfg_b, &b, p).await.unwrap();

        let rel1 = exported_path_of(&a, &g1);
        let expect_body = note_body(&a, &rel1);
        let manifest_before = std::fs::read(manifest::manifest_path(&b)).unwrap();

        let rep = fetch_note(Some(&store), &cfg_b, &b, &idx, &g1).await.unwrap();
        assert!(rep.fetched, "首次拉取应真的下载");
        assert_eq!(rep.bytes, expect_body.len() as u64, "单文件篇：字节数 = note.md 长度");
        assert!(
            b.join(&rel1).is_dir(),
            "v7 落点是目录（note.md + 资源），不是单个包文件"
        );
        assert_eq!(
            note_body(&b, &rel1),
            expect_body,
            "落盘正文与云端逐字节一致"
        );
        assert!(rep.index_updated, "拉完要补该篇正文索引: {:?}", rep.warnings);
        assert_eq!(fts_hits(&idx, "bluestore"), 1, "正文已可检索");

        // 另一篇**不受影响**（"只拉被选中的那一篇"）
        assert!(!b.join(exported_path_of(&a, &g2)).exists(), "不得顺手把别的篇也拉下来");

        // 清单零改动：既不置脏，也不铸版
        assert_eq!(
            std::fs::read(manifest::manifest_path(&b)).unwrap(),
            manifest_before,
            "拉取是「读」，不是「同步」—— 清单必须一个字节都不变"
        );
    }

    /// 本地已有 ⇒ **零网络**：把 store 抽掉（`None`）也必须成功。
    #[tokio::test]
    async fn test_fetch_note_is_zero_network_when_already_local() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let (_a, b, store, cfg_b, idx, g1, _g2) = setup_on_demand("local").await;
        let p = noop_progress();
        sync_down(&store, &cfg_b, &b, p).await.unwrap();
        let _ = fetch_note(Some(&store), &cfg_b, &b, &idx, &g1).await.unwrap();

        // `None` = 根本没有对象存储可用；能成功就证明这条路一次网络都没打
        let rep = fetch_note(None, &cfg_b, &b, &idx, &g1).await.unwrap();
        assert!(!rep.fetched);
        assert_eq!(rep.bytes, 0);
        assert_eq!(rep.attachments, 0);
    }

    /// 云端对象与清单 MD5 不符 ⇒ **拒写**（否则本地会静默拿到一篇"内容与清单不符"的笔记）。
    #[tokio::test]
    async fn test_fetch_note_rejects_md5_mismatch() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let (a, b, store, cfg_b, idx, g1, _g2) = setup_on_demand("md5").await;
        let p = noop_progress();
        sync_down(&store, &cfg_b, &b, p).await.unwrap();

        // 用**同一把快照对象键**换掉云端字节（模拟"云端被写坏 / 键指向了别的对象"）。
        // v7 的校验粒度是**文件**：清单记着每个文件的 md5，故这里是文件级不符。
        let snap = {
            let c = manifest::open_readonly(&b).unwrap();
            manifest::load_note_files_one(&c, &g1).unwrap()[0]
                .snapshot
                .clone()
                .expect("下行后文件行必须带快照号")
        };
        let key = note_object_key(&cfg_b, &g1, &snap);
        store.put_bytes(&key, b"tampered-bytes", &[]).await.unwrap();

        let err = fetch_note(Some(&store), &cfg_b, &b, &idx, &g1)
            .await
            .unwrap_err();
        assert!(err.contains("SYNC_FILE_MD5_MISMATCH"), "{err}");
        let rel = exported_path_of(&a, &g1);
        assert!(
            !b.join(&rel).join(manifest::NOTE_BODY).exists(),
            "校验失败必须**不落盘**（不留半成品）"
        );
    }

    /// 本机这一篇**脏**（还没上行）且磁盘上的包与清单不符 ⇒ **绝不覆盖**。    /// 这是按需模式最危险的一条：拉取看着像"补下载"，一覆盖就是静默丢数据。
    #[tokio::test]
    async fn test_fetch_note_never_overwrites_dirty_local() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let (a, b, store, cfg_b, idx, g1, _g2) = setup_on_demand("dirty").await;
        let p = noop_progress();
        sync_down(&store, &cfg_b, &b, p).await.unwrap();
        fetch_note(Some(&store), &cfg_b, &b, &idx, &g1).await.unwrap();

        // 走真实写路径置脏（闩由库内写路径置，不手工伪造）
        local_write(&b, &g1, "<html><body>本机未上行的改动</body></html>");
        let rel = exported_path_of(&b, &g1);
        let body = b.join(&rel).join(manifest::NOTE_BODY);
        // 模拟"脏 + 磁盘与清单不符"（崩溃留下的半截文件 / 外部改坏）
        std::fs::write(&body, b"half-written").unwrap();
        let before = std::fs::read(&body).unwrap();

        let rep = fetch_note(Some(&store), &cfg_b, &b, &idx, &g1).await.unwrap();
        assert!(!rep.fetched, "脏篇不得被云端版覆盖");
        assert!(
            rep.warnings.iter().any(|w| w.contains("未同步")),
            "必须如实说明为什么没拉: {:?}",
            rep.warnings
        );
        assert_eq!(std::fs::read(&body).unwrap(), before, "本地文件一个字节都不能动");
        let _ = a;
    }

    /// 按需模式下 `sync_up` **不能**把"附件还没下载"报成失败。
    ///
    /// 这是按需下载最容易漏的一处：附件任务的原判据是"本地文件缺失 ⇒ failure"，全量模式下
    /// 那是真异常，按需模式下那是**常态** —— 漏了它，每次保存后的自动同步都会弹一串失败。
    #[tokio::test]
    async fn test_up_on_demand_does_not_report_missing_attachments() {
        let _s = crate::library::test_write_lock();
        isolate_wiz_home();
        let a = temp_root("od-up-a");
        let b = temp_root("od-up-b");
        let guid = "33333333-4444-5555-6666-999999999999";
        seed_manifest(&a, guid, "<html><body>带附件的一篇</body></html>");
        let (_fp, local_att, _key) = seed_attachment(&a, "pic.bin", b"ATT-BYTES");
        let store = MemStore::new();
        let p = noop_progress();
        sync_up(&store, &cfg_of(&a), &a, p.clone()).await.unwrap();

        let cfg_b = cfg_ondemand(&b);
        sync_down(&store, &cfg_b, &b, p.clone()).await.unwrap();
        let att_b = b.join(manifest::disk_rel_path("attachments/pic.bin"));
        assert!(!att_b.exists(), "按需模式下行不拉附件（随笔记一起才有）");
        let _ = &local_att;

        let up = sync_up(&store, &cfg_b, &b, p).await.unwrap();
        assert_eq!(up.direction, "none", "没有脏笔记 ⇒ 空跑");
        assert!(
            up.failures.is_empty(),
            "附件没下载是常态，不得报失败: {:?}",
            up.failures
        );
    }

    // ---------------- 方案 C：云端保留策略（目标 = 一篇笔记常态只有 1 个目录）----------------

    /// GC 节流判据真值表：0 = 每次跑；从未跑过 = 立即跑；未来时间戳 = 也跑（别永不清）。
    #[test]
    fn test_gc_due_truth_table() {
        let now = 1_700_000_000u64;
        assert!(gc_due(None, 24, now), "从未跑过 ⇒ 立即跑");
        assert!(gc_due(Some(now), 0, now), "0 小时间隔 ⇒ 每次都跑");
        assert!(gc_due(Some(now - 3600), 1, now), "满 1 小时 ⇒ 跑");
        assert!(!gc_due(Some(now - 3599), 1, now), "差 1 秒 ⇒ 不跑");
        assert!(!gc_due(Some(now - 23 * 3600), 24, now), "不满 24 小时 ⇒ 不跑");
        assert!(gc_due(Some(now + 7200), 24, now), "时间戳在未来（改过系统表）⇒ 跑");
    }

    /// `history_days = 0`（关闭历史）⇒ 上行**一条版本记录都不写**（云端只留当前那个目录）。
    ///
    /// **变异检查**：把 `if plan.data_changed && cfg.history_enabled()` 改回只看 `data_changed`
    /// ⇒ 本用例立刻失败（前缀下会多出一条 `versions/*.json`）。
    #[tokio::test]
    async fn test_up_skips_version_record_when_history_disabled() {
        isolate_wiz_home();
        let src = temp_root("hist-off");
        let guid = "55555555-1111-2222-3333-444444444444";
        seed_manifest(&src, guid, "<html><body>关闭历史</body></html>");
        let mut cfg = cfg_of(&src);
        cfg.history_days = 0;
        let store = MemStore::new();
        sync_up(&store, &cfg, &src, noop_progress()).await.unwrap();

        let prefix = cfg.cloud_key(&crate::history::versions_rel_prefix(guid));
        assert!(
            store.list_objects(&prefix).await.unwrap().is_empty(),
            "history_days=0 ⇒ 不得写版本记录（前缀 {prefix}）"
        );
        // 反向断言：正文照常上传 —— 关历史只关旁路记录，不能顺手关掉提交
        let snap = snapshot_of(&src, guid);
        assert!(
            store
                .head(&note_object_key(&cfg, guid, &snap))
                .await
                .unwrap()
                .is_some(),
            "关闭历史不得影响正文上传"
        );
    }

    /// 关闭历史后跑一轮 GC：**已有版本记录立刻清掉**（不等孤儿期），当前快照对象必须留着。
    #[tokio::test]
    async fn test_gc_with_history_disabled_deletes_records_keeps_live() {
        isolate_wiz_home();
        let src = temp_root("gc-hist-off");
        let guid = "66666666-2222-3333-4444-555555555555";
        seed_manifest(&src, guid, "<html><body>先写一版</body></html>");
        let cfg = cfg_of(&src); // 默认 history_days = 7
        let store = MemStore::new();
        sync_up(&store, &cfg, &src, noop_progress()).await.unwrap();

        let prefix = cfg.cloud_key(&crate::history::versions_rel_prefix(guid));
        let recs = store.list_objects(&prefix).await.unwrap();
        assert_eq!(recs.len(), 1, "打开历史时，一次内容提交 = 一条版本记录");
        let rec_key = recs[0].key.clone();
        let snap = snapshot_of(&src, guid);

        let mut off = cfg.clone();
        off.history_days = 0;
        let rep = cloud_gc(&store, &off, &src, 0, 7, 5, false).await.unwrap();
        assert_eq!(rep.versions_deleted, 1, "关闭历史 ⇒ 版本记录立刻列入待删");
        assert!(store.head(&rec_key).await.unwrap().is_none());
        assert!(
            store
                .head(&note_object_key(&cfg, guid, &snap))
                .await
                .unwrap()
                .is_some(),
            "当前清单引用的正文对象**不得**被删（live_now 兜底）"
        );
    }

    /// 保留期内 + 最近 N 版 ⇒ 版本记录与其引用的快照对象都保留（不误删）。
    #[tokio::test]
    async fn test_gc_keeps_record_and_snapshot_within_window() {
        isolate_wiz_home();
        let src = temp_root("gc-hist-on");
        let guid = "77777777-3333-4444-5555-666666666666";
        seed_manifest(&src, guid, "<html><body>留在窗口内</body></html>");
        let cfg = cfg_of(&src);
        let store = MemStore::new();
        sync_up(&store, &cfg, &src, noop_progress()).await.unwrap();

        let prefix = cfg.cloud_key(&crate::history::versions_rel_prefix(guid));
        let recs = store.list_objects(&prefix).await.unwrap();
        assert_eq!(recs.len(), 1);
        let rec_key = recs[0].key.clone();

        let rep = cloud_gc(&store, &cfg, &src, 7, 7, 5, false).await.unwrap();
        assert_eq!(rep.versions_deleted, 0, "0 天龄的记录落在 7 天窗口内 ⇒ 不删");
        assert!(store.head(&rec_key).await.unwrap().is_some());
        assert_eq!(rep.objects_deleted, 0, "窗口内对象一个都不删: {rep:?}");
        assert!(rep.live_now > 0, "远端清单引用的对象应计入 live_now");
    }
}
