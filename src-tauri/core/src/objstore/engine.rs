//! **M4 · 三相位同步引擎 + 本地增量判定表**（定稿 §4 / §5.5 / §5.5.1 / §6 / 附录 C）
//!
//! ## 顺序不可反：A（元数据下行）→ B（内容下行）→ C（上行提交）
//!
//! 因为在拿到远端 rev 之前无法判定「我这篇该不该提交」。
//! 这个顺序同时是 §5.5 的**铸版前置（PRE）**——**PRE 不可协商**（INV17）。
//!
//! ## 判定表九行（§5.5）
//!
//! | # | dirty | 远端 | 判定 | 动作 |
//! | - | - | - | - | - |
//! | 1 | 否 | 规范 rev > base_rev | 快进 | 覆盖本地，`base_rev = 规范 rev` |
//! | 2 | 否 | rev == base_rev 且 tree == base_tree | 无操作 | — |
//! | 3 | 否 | rev == base_rev 且**规范树** != base_tree | 同 rev 组补全 | 采用新规范树，**不铸版**、**不报 LOCAL_DRIFT** |
//! | 3′ | 否 | 规范树 == base_tree 但**本地磁盘树** != base_tree | 真正的 LOCAL_DRIFT | 置脏 → 第 5 行 rebase（或提示用户丢弃）；**必须由用户决定** |
//! | 4 | 是 | rev == base_rev | 正常上行 | 铸 `max(已知 rev)+1` |
//! | 5 | 是 | rev > base_rev | 真冲突 | 三方 rebase，铸 `R+1` |
//! | 6 | 任意 | rev < base_rev | 异常 | `HISTORY_REWIND`，按冲突处理并保留本地版 |
//! | 7 | 任意 | 最新 op=del 且 rev > base_rev，本地不脏 | 远端删除 | 进回收站，标 deleted |
//! | 8 | 任意 | 最新 op=del 且 rev > base_rev，本地脏 | 脏数据不能蒸发 | **复活**：铸 `墓碑 rev + 1` |
//! | 9 | 任意 | rev == 本地已铸 rev 但 tree 不同 | 并行铸版 | 按 §5.3 规范折叠（**不写本地裁决**） |
//!
//! ## 本引擎的三个相位各自可独立失败、独立重入
//!
//! 任一步失败 ⇒ **中止本次同步、保留现场**（outbox / 水位原样不动），
//! 下轮按 A→B→C 顺序从头进入——**不可跳相位**。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::objstore::canonical::{put_record, rebase, LogRecord, NoteState, RevGroup, SwapOutcome};
use crate::objstore::model::{norm_tags, tags_eq, Tree, TreeFile};
use crate::objstore::prefix::{content_hash, content_id, CloudPrefix, ObjConfig};
use crate::objstore::record::{seg_name, Segment};
use crate::objstore::snapshot::{Snapshot, SnapshotNote};
use crate::objstore::state::{DeviceState, LocalState, NoteBase};
use crate::store::{ObjectStore, S3Config};

// ---------------------------------------------------------------- 告警码（附录 C）

/// **告警码**（附录 C：I8 汇总）
///
/// 纪律：新增告警码必须同批登记附录 C + §11 挂一条变异用例，否则码只会越加越乱。
pub mod alarm {
    /// 相位 A 拉增量时中间某段 GET 404（INV1 被违反）——高
    pub const LOG_SEGMENT_MISSING: &str = "LOG_SEGMENT_MISSING";
    /// 本地 watermark 非空而 `devices/` List 突然变空——高
    pub const CLOUD_WORLD_GONE: &str = "CLOUD_WORLD_GONE";
    /// 远端 rev < 本地 `base_rev`（历史被改写）——高
    pub const HISTORY_REWIND: &str = "HISTORY_REWIND";
    /// 3′：规范树 == base_tree 但本地磁盘树 != base_tree——中
    pub const LOCAL_DRIFT: &str = "LOCAL_DRIFT";
    /// 迟到记录落在比当前规范 rev 更早的组（条件①不满足）——低
    pub const LATE_RECORD_OLDER_GROUP: &str = "LATE_RECORD_OLDER_GROUP";
    /// 该组候选集合不齐、无法重折叠（条件②不满足）——低
    pub const LATE_RECORD_GROUP_UNAVAILABLE: &str = "LATE_RECORD_GROUP_UNAVAILABLE";
    /// 快照-only 来源且该组 `cands > 1`——低（**非 bug**）
    pub const LATE_RECORD_CANDIDATE_SET_INCOMPLETE: &str = "LATE_RECORD_CANDIDATE_SET_INCOMPLETE";
    /// 迟到记录 `device_id` 不小于规范胜者（条件③不满足）——低
    pub const LATE_RECORD_PRESERVED: &str = "LATE_RECORD_PRESERVED";
    /// 三条件全满足、换位成功——信息
    pub const LATE_RECORD_SWAP: &str = "LATE_RECORD_SWAP";
    /// `latest.json` 指向的快照对象 404——中（可自愈）
    pub const SNAPSHOT_POINTER_DANGLING: &str = "SNAPSHOT_POINTER_DANGLING";
}

/// 告警严重度（附录 C）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Severity {
    /// 完整性 / 世界级假设被破坏 ⇒ 必须阻断正常路径并冷启动
    High,
    /// 数据分歧 / 可自愈
    Medium,
    /// INV12 已接受窄边界的合法分支（内容永不丢）
    Low,
    /// 信息性记录
    Info,
}

/// **一条告警**
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alarm {
    pub code: String,
    pub severity: Severity,
    pub message: String,
}

impl Alarm {
    pub fn new(code: &str, severity: Severity, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            severity,
            message: message.into(),
        }
    }
}

// ---------------------------------------------------------------- 判定表

/// **判定结果**（§5.5 九行 + 3′）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Decision {
    /// 第 1 行：快进
    FastForward,
    /// 第 2 行：无操作
    NoOp,
    /// 第 3 行：同 rev 组补全（正常路径，不铸版、不报 LOCAL_DRIFT）
    AdoptCanonicalTree,
    /// 第 9 行：并行铸版（**按规范折叠裁决**，不写本地「谁胜」）
    ParallelCommitFold,
    /// 第 3′ 行：真正的 LOCAL_DRIFT（**必须由用户决定**）
    LocalDrift,
    /// 第 4 行：正常上行
    CommitNormal,
    /// 第 5 行：真冲突 → 三方 rebase
    CommitRebase,
    /// 第 6 行：历史被改写
    HistoryRewind,
    /// 第 7 行：远端删除
    RemoteDelete,
    /// 第 8 行：复活（脏数据不能蒸发）
    Resurrect,
}

/// **判定输入**（§5.5）
#[derive(Debug, Clone, Default)]
pub struct JudgeInput {
    /// 本地是否脏
    pub dirty: bool,
    /// 本地 `base_rev`
    pub base_rev: u64,
    /// 本地 `base_tree`
    pub base_tree: Option<String>,
    /// **远端规范 rev**（折叠后的规范状态 rev）
    pub canonical_rev: u64,
    /// **远端规范树 hash**
    pub canonical_tree: Option<String>,
    /// **本地磁盘树 hash**（3′ 的判据对象）
    pub local_disk_tree: Option<String>,
    /// 本地指纹**是否存在**（缺失 ⇒ 不参与 3′，F3）
    pub has_fingerprint: bool,
    /// 远端最新记录是 `op:del`
    pub remote_deleted: bool,
    /// 云端墓碑 rev（复活用）
    pub tombstone_rev: Option<u64>,
    /// **本地已铸的最大 rev**（第 9 行的判据）
    pub local_cast_rev: u64,
    /// 本地设备是否参与了该 rev 组（本地自己铸过）
    pub local_in_group: bool,
    /// **库层已把这篇从回收站恢复回来，而引擎仍记着墓碑**（`nb.deleted && !note.deleted`）。
    ///
    /// 这是**用户的复活意图**：`restore-note` 只动库层清单（`deleted` 表 + 文件），
    /// 不会去改 `objstate.json` 的 `tombstones` / `notes[g].deleted`。若不单独识别，
    /// 判定表会把它当成「远端删除 ⇒ 本地进回收站」（第 7 行），**刚恢复的笔记被下一次
    /// 同步再删回去**（2026-11-18 真机实测：恢复 3 篇 → 同步后 3 篇全回回收站）。
    pub local_resurrected: bool,
}

/// **本地增量判定**（§5.5 九行 + 3′）
///
/// **判定顺序**有讲究：行 6（历史回退）是「任意」行，必须最先判；
/// 行 7/8（远端删除 / 复活）也优先于行 4/5（否则「远端删了但我本地脏」会被当成普通冲突）；
/// 脏分支（4/5）在不脏分支（1/2/3/3′）之前——**dirty 是更强的信号**。
pub fn judge(input: &JudgeInput) -> Decision {
    // 第 8′ 行：**库层已恢复（用户在回收站点了「恢复」）⇒ 复活上行**。
    //
    // 必须排在远端删除之前：此时云端规范状态仍是墓碑（`remote_deleted = true`），
    // 但本地已经有一篇**活着的**笔记 —— 这是用户推翻自己删除的显式意图，
    // 不是「远端删除要落到本地」。判成第 7 行就会把刚恢复的笔记再删回回收站。
    //
    // 也不再让「历史改写」（第 6 行）拦它：本地内容就是用户想要的现状，
    // 铸一个更高的 rev 把它顶上去即可（`Resurrect` 分支取 `max(墓碑, 规范) + 1`）。
    if input.local_resurrected {
        return Decision::Resurrect;
    }
    // 第 6 行：远端 rev < base_rev ⇒ 历史被改写（任意 dirty）
    if input.canonical_rev < input.base_rev {
        return Decision::HistoryRewind;
    }
    // 第 7 / 8 行：远端删除（最新记录 op=del）
    // ⚠️ **不要求 `canonical_rev > base_rev`**：相位 A 折叠已把 `base_rev` 推进到
    // del 记录的 rev（折叠后两者相等），若再判「rev > base_rev」⇒ 第 7/8 行在增量
    // 路径上永远不触发 ⇒ 远端删除被当成冲突**重上行**（复活删除，P0 实测）。
    // 删除意图由 `remote_deleted` 单独表达，rev 比较交给第 6 行（历史改写）。
    if input.remote_deleted {
        return if input.dirty {
            Decision::Resurrect
        } else {
            Decision::RemoteDelete
        };
    }
    if input.dirty {
        // 第 5 行：远端也前进了 ⇒ 真冲突 ⇒ 三方 rebase
        if input.canonical_rev > input.base_rev {
            return Decision::CommitRebase;
        }
        // 第 4 行：远端没动 ⇒ 正常上行
        return Decision::CommitNormal;
    }
    // 不脏分支
    if input.canonical_rev > input.base_rev {
        // 第 1 行：快进
        return Decision::FastForward;
    }
    // canonical_rev == base_rev
    if input.canonical_tree != input.base_tree {
        // 第 9 行：本地自己铸过同一个 rev 且树不同 ⇒ 并行铸版
        if input.local_in_group && input.local_cast_rev == input.canonical_rev {
            return Decision::ParallelCommitFold;
        }
        // 第 3 行：同 rev 组补全
        return Decision::AdoptCanonicalTree;
    }
    // 规范树 == base_tree ⇒ 看本地磁盘树（3′）
    if input.has_fingerprint && input.local_disk_tree != input.base_tree {
        return Decision::LocalDrift;
    }
    // 第 2 行：无操作
    Decision::NoOp
}

// ---------------------------------------------------------------- 本地库接口

/// **本地一篇笔记**（引擎视角）
#[derive(Debug, Clone, Default)]
pub struct LocalNote {
    pub guid: String,
    pub title: Option<String>,
    pub parent: Option<String>,
    /// **本地元数据**：`title` / `parent` / `tags` 都参与 `is_dirty()` 判据
    /// （与改名/移动同级：改标签 = 零对象上传，只多一条日志记录）。
    pub tags: Option<Vec<String>>,
    /// **本地磁盘树**（3′ 的判据对象）
    pub tree: Option<Tree>,
    /// 本地文件内容（路径 → 字节）
    pub files: HashMap<String, Vec<u8>>,
    /// 本地是否已删
    pub deleted: bool,
}

/// **一篇的字节总量**（§3.2 `size` 字段）。
///
/// 用途：让移动端在**不下载内容**的前提下能显示「未下载 / 3.2 MB」。
fn note_size(note: &LocalNote) -> u64 {
    note.files.values().map(|v| v.len() as u64).sum()
}

/// **本地是否脏**（§5.5 3′ / S3 / F3 / G3 的判据本体，纯函数）。
///
/// 抽成自由函数的原因：**历史版本恢复**（定稿 §5.8 前置①）必须与同步判定用
/// **同一个**判据。两处各写一份 ⇒ 「标志为 0 但树已漂移」的篇会被恢复放行，
/// 一次外部改动就会被历史内容静默覆盖。
///
/// - 基线树登记在案 ⇒ 本地磁盘树 != 基线树 = 脏；
/// - 从未登记过基线（`base_rev == 0 && base_tree == None`）⇒ 视为脏（需要首发布）；
/// - 元数据（`title` / `parent` / `tags`）与基线不同也算脏（改名 / 移动 / 改标签
///   不改 tree hash，只看树会漏）。
pub fn note_is_dirty(note: &LocalNote, nb: &NoteBase) -> bool {
    // 已登记在案的 base：本地树与基线树不同 ⇒ 脏
    if let Some(base_tree) = &nb.base_tree {
        if let Some(t) = &note.tree {
            if t.hash() != *base_tree {
                return true;
            }
        } else if nb.base_rev > 0 {
            // 本地没有树但基线有 ⇒ 本地已被删（由墓碑路径处理）
            return false;
        }
    }
    // 首次接入（没有 base）⇒ 视为脏（需要首发布）
    if nb.base_rev == 0 && nb.base_tree.is_none() {
        return true;
    }
    // **元数据脏**（D5）：改名 / 移动目录 / 改标签不改 tree hash，若不比元数据就会被判
    // 「干净」⇒ 判定表 NoOp ⇒ 云端 title/parent/tags 永远停在首版。
    // 基线是「上次同步确认的本地元数据」（`nb.base_title/base_parent/base_tags`，随
    // writeback / 相位 B 的 adopt_base 对齐到**本地值**），所以只有**本地主动改过**
    // 才判脏；远端改名/改标签在相位 B 把新值 apply 到本地的同时更新基线 ⇒ 收敛为
    // 「不脏」，不会把远端改动当本地改动回退。
    // 标签按**集合**比（顺序无关、空 ≡ None），见 `tags_eq`。
    if note.title != nb.base_title || note.parent != nb.base_parent {
        return true;
    }
    !tags_eq(&note.tags, &nb.base_tags)
}

/// **本地库适配接口**
///
/// 引擎只通过这个接口读写本地笔记 ⇒ 引擎逻辑与具体库实现解耦、可单测。
pub trait LocalLibrary: Send + Sync {
    /// 列出全部本地笔记（含墓碑）
    fn list_notes(&self) -> Result<Vec<LocalNote>, String>;
    /// 应用远端规范树（写文件 + 元数据）
    fn apply_note(
        &self,
        guid: &str,
        tree: &Tree,
        blobs: &HashMap<String, Vec<u8>>,
        meta: Option<&SnapshotNote>,
    ) -> Result<(), String>;
    /// 删除本地笔记（进回收站）
    fn delete_note(&self, guid: &str) -> Result<(), String>;
    /// 写入一篇本地笔记（上行用：铸版后把规范树落回本地，保证本地 == 云端）
    fn write_local_note(&self, note: &LocalNote) -> Result<(), String>;
}

// ---------------------------------------------------------------- 相位统计

/// **单个相位的统计**
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhaseStats {
    /// 请求数
    pub requests: usize,
    /// 下载字节
    pub bytes: u64,
    /// 消费的日志段数
    pub segments: usize,
    /// 折叠的记录数
    pub records: usize,
    /// 提交的篇数
    pub notes: usize,
}

/// **单篇按需补齐的结果**（[`ObjSyncEngine::fetch_one_guarded`]）
#[derive(Debug, Clone, Default)]
pub struct FetchOneOutcome {
    /// 本次的请求 / 字节 / 落盘篇数
    pub stats: PhaseStats,
    /// 非空表示**没有落盘**（有未同步的本地改动，或云端已删除）
    pub warnings: Vec<String>,
    /// 本次要下载的非正文文件数（正文 = `note.md`）
    pub attachments: usize,
}

/// 本地包是不是云端规范树的**不完整副本**（逐文件 hash 一致 + 本地无多余文件）。
///
/// 用途见 [`ObjSyncEngine::fetch_one_guarded`]：是副本 ⇒ 只是没下全，可以补齐；
/// 不是 ⇒ 本地被改过，绝不能拿云端版盖。
fn is_partial_copy(cloud: &Tree, local: &Tree) -> bool {
    local
        .files
        .iter()
        .all(|lf| cloud.get(&lf.p).map(|cf| cf.h == lf.h).unwrap_or(false))
}

/// **同步结果**
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncOutcome {
    /// 无变化（短路，零内容下载）
    #[default]
    NoChange,
    /// 只下了元数据（本地无改动）
    MetadataOnly,
    /// 提交了 n 篇
    Committed { notes: usize },
    /// 走了冷启动（首次接入 / 水位低于 floor）
    ColdStart,
}

impl SyncOutcome {
    pub fn label(&self) -> &'static str {
        match self {
            SyncOutcome::NoChange => "无变化",
            SyncOutcome::MetadataOnly => "仅元数据",
            SyncOutcome::Committed { .. } => "已提交",
            SyncOutcome::ColdStart => "冷启动",
        }
    }
}

/// **一次同步的完整报告**
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjSyncReport {
    pub outcome: SyncOutcome,
    pub phase_a: PhaseStats,
    pub phase_b: PhaseStats,
    pub phase_c: PhaseStats,
    /// **崩溃恢复**（§4.4 崩溃点③④）重放冻结段的统计（通常为 0 请求）
    pub recovered: PhaseStats,
    pub alarms: Vec<Alarm>,
    /// 本次提交的篇清单（guid + 铸出的 rev）
    pub committed: Vec<(String, u64)>,
}

// ---------------------------------------------------------------- 迟到判定

/// **一条镜像记录相对本地基点的迟到判定**（§5.4）。
///
/// 「迟到」= 它的 `rev` **不超过**本地基点的规范 rev —— 也就是说它在基点建立
/// **之后**才到达，而它本该参与**更早或同一个** rev 组的竞争。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LateKind {
    /// **同 rev 组的迟到候选** ⇒ 条件①满足 ⇒ 走 [`crate::objstore::canonical::swap`]
    SameGroup,
    /// **更早 rev 组的迟到记录** ⇒ 条件①不满足 ⇒ 残余边界段（保全，不换正文）
    OlderGroup,
    /// 不是迟到（增量记录 / 已被基点吸收 / 判不出来）
    NotLate,
}

// ---------------------------------------------------------------- 引擎

/// **对象存储同步引擎**
pub struct ObjSyncEngine<'a> {
    /// 对象存储
    pub store: &'a dyn ObjectStore,
    /// 键前缀（**唯一**拼接点）
    pub prefix: CloudPrefix,
    /// 配置
    pub cfg: ObjConfig,
    /// 本地同步状态
    pub state: LocalState,
    /// 本地库
    pub lib: &'a dyn LocalLibrary,
    /// 本机 `state.json`
    pub device_state: DeviceState,
    /// tree 对象缓存（`tree id → Tree`；tree 对象不可变，可长期缓存）
    tree_cache: HashMap<String, Tree>,
    /// blob 缓存（本次同步内）
    blob_cache: HashMap<String, Vec<u8>>,
    /// 告警
    alarms: Vec<Alarm>,
    /// **折叠前的基点树**（guid → tree）：三方 rebase 的 `base`。
    ///
    /// `base_notes` 在 `fold_consumed()` 里会被推进到**远端规范状态**，不能拿它当
    /// 双方共同祖先 —— 否则 base == theirs，对方（远端）的改动被当成「base 本来如此」
    /// 静默吸收（2026-11-22 实测：A/B 同改一篇，B rebase 后三台只剩 B 的版本，
    /// A 的正文无冲突副本、直接丢失）。定稿 §5.5.1 要求 `base = 本地 base_tree`，
    /// 所以在折叠前快照一份，供相位 C 用。
    pre_fold_base_trees: HashMap<String, Tree>,
    /// 本轮同步是否已经捕获过 `pre_fold_base_trees`（捕获只能发生一次：
    /// 必须在任何会改写 `base_notes` 的动作 —— `apply_snapshot` / `fold_consumed`
    /// —— 之前）
    pre_fold_base_trees_captured: bool,
    /// **本地状态落盘目录**（`Some` ⇒ 引擎在关键节点自行落盘 ⇒ 崩溃可恢复）
    ///
    /// 为什么必须由引擎自己落盘：§4.4 崩溃点③「段已上传但 state 未推」——
    /// 恢复时必须**重放同一个 seq + 同一份字节**（INV8：段字节冻结后永不可改）。
    /// 要做到这一点，「已冻结的确切字节 + 已分配段号」必须**在 PUT 段之前**就落盘，
    /// 否则进程被杀 ⇒ 段号与字节一起丢失 ⇒ 下轮会铸新段并**覆盖写**已存在的段（历史丢失）。
    home: Option<std::path::PathBuf>,
    /// **只读端「先清单后内容」开关**：true 时相位 B 只建清单行/元数据，
    /// 不下载任何 blob；内容由 `fetch_one` 按需补齐。默认 false（桌面端行为不变）。
    skip_content: bool,
}

impl<'a> ObjSyncEngine<'a> {
    /// 构造引擎
    pub fn new(
        store: &'a dyn ObjectStore,
        cfg: ObjConfig,
        state: LocalState,
        lib: &'a dyn LocalLibrary,
        home: Option<PathBuf>,
    ) -> Result<Self, String> {
        let prefix = cfg.prefix()?;
        // `name` = 设备展示名（**只进 `state.json`，不进任何 key**，§3.0 原则 1）
        let mut device_state = DeviceState::new(
            &cfg.device,
            &cfg.device_name,
            platform_name(),
        );
        device_state.log_format = crate::objstore::canonical::LOG_FORMAT;
        Ok(Self {
            store,
            prefix,
            cfg,
            state,
            lib,
            device_state,
            tree_cache: HashMap::new(),
            blob_cache: HashMap::new(),
            alarms: Vec::new(),
            pre_fold_base_trees: HashMap::new(),
            pre_fold_base_trees_captured: false,
            home,
            skip_content: false,
        })
    }

    /// 只读端按需模式：**相位 B 只落清单，不取 blob**；内容留给 `fetch_one`。
    pub fn set_skip_content(&mut self, skip: bool) {
        self.skip_content = skip;
    }

    /// **把本地状态落盘**（原子写）。
    ///
    /// 何时必须落盘：**冻结段之后、PUT 段之前**（§4.4 崩溃点③）。
    /// 那时若进程被杀，`outbox.frozen` 里存着「段号 + 确切字节」⇒ 下轮能
    /// **同 seq 同字节重放**（INV8：段字节冻结后永不可改 ⇒ 覆盖写无害）。
    /// 不落盘 ⇒ 段号与字节一起丢失 ⇒ 下轮铸新段并**覆盖写**已存在的段（历史丢失）。
    pub fn persist_state(&self) -> Result<(), String> {
        if let Some(home) = &self.home {
            self.state.save(home)?;
        }
        Ok(())
    }

    /// 记一条告警
    pub fn alarm(&mut self, code: &str, severity: Severity, msg: impl Into<String>) {
        self.alarms.push(Alarm::new(code, severity, msg));
    }

    /// 取走告警
    pub fn take_alarms(&mut self) -> Vec<Alarm> {
        std::mem::take(&mut self.alarms)
    }

    // ------------------------------------------------------------ 相位 A

    /// **崩溃恢复：重放已冻结未确认的段**（§4.4 崩溃点③④ / INV8）。
    ///
    /// ## 为什么需要这一步
    ///
    /// §4.4 的四条段不可变规则里，第 3 条是「**段号单调递增，不复用**；
    /// 崩溃后重试用**同一个 seq + 同一份字节**」。
    ///
    /// 相位 C 的顺序是「冻结字节 → **落盘** → PUT 段 → PUT state.json → 清 outbox」。
    /// 落盘在 PUT 之前 ⇒ 若进程死在中间，`outbox.frozen` 里存着
    /// 「段号 + 确切字节」⇒ 本步能把那段**按原 seq、原字节**重放一次
    /// （同 key 同内容 ⇒ 覆盖写无害，§4.4 崩溃点③ 的原话）。
    ///
    /// ## 不做这一步会怎样
    ///
    /// 本机 `state.json` 的 `last_seq` 停在旧值 ⇒ 下轮相位 C 会用同一个段号
    /// 铸**新内容** ⇒ **覆盖写**已存在的段 ⇒ 日志历史被抹掉（INV8 被违反）。
    ///
    /// ## 恢复后本地状态
    ///
    /// 重放只把段**放回云端**；本机的 `base_rev` / `base_tree` 由**相位 A 的
    /// 下行折叠**重建（本机水位没有推进 ⇒ 相位 A 会把本机自己的段重新拉下来
    /// ⇒ 折叠 ⇒ `base_rev` 正确恢复）⇒ 不会重复铸版（I3：不得 rev+1）。
    pub async fn recover_frozen(&mut self, st: &mut PhaseStats) -> Result<(), String> {
        if self.state.outbox.frozen.is_empty() {
            return Ok(());
        }
        // 云端本机 `state.json` 的 `last_seq`（**权威**：只有本机能写它）
        let cloud_state = self.get_device_state(&self.cfg.device).await?;
        let cloud_last = cloud_state.as_ref().map(|s| s.last_seq).unwrap_or(0);
        if let Some(cs) = &cloud_state {
            // 必须继承云端已抬高的 `log_floor`：压缩后本机旧段已删，若 recover_frozen
            // 用初始的 0 回写 state.json，会把 floor 重置回 0（与旧段缺失矛盾）。
            self.device_state.log_floor = self.device_state.log_floor.max(cs.log_floor);
        }
        st.requests += 1;

        // 逐段重放：**同 seq + 同份字节**（INV8：覆盖写无害）
        let mut entries: Vec<crate::objstore::record::OutboxEntry> =
            self.state.outbox.frozen.clone();
        entries.sort_by_key(|e| e.seq);
        let mut max_seq = cloud_last;
        let mut expect = cloud_last + 1;
        let mut replayed = 0usize;
        for e in &entries {
            if e.seq <= cloud_last {
                // 已被云端 `state.json` 承认 ⇒ 无需重放（崩溃点④）
                continue;
            }
            if e.seq != expect {
                // 段号不连续 ⇒ 中间有段没封存成功 ⇒ **不能重放**（跳段 = 静默丢记录）
                return Err(format!(
                    "OBJ_LOG_SEGMENT_GAP: 本机冻结段不连续（期望 {expect}，实际 {}）——\
                     段号必须单调且连续，跳段会静默丢记录",
                    e.seq
                ));
            }
            st.requests += 1;
            st.bytes += e.bytes.len() as u64;
            let key = self.prefix.device_log(&self.cfg.device, e.seq);
            self.store.put_bytes(&key, &e.bytes, &[]).await?;
            max_seq = max_seq.max(e.seq);
            expect += 1;
            replayed += 1;
        }
        // **采纳云端水位**：无论是否重放，本机 `last_seq` 至少要不低于云端已承认的值
        // （否则相位 C 会用旧段号铸新内容 ⇒ 覆盖写）。
        self.device_state.last_seq = self.device_state.last_seq.max(max_seq);
        // 推 `state.json`（INV1：它指向的段必须已经存在）
        if replayed > 0 {
            st.requests += 1;
            self.put_device_state().await?;
        }
        self.state.device_last_seq = self.state.device_last_seq.max(max_seq);
        // 段已确认 ⇒ 清冻结条目
        self.state.outbox.frozen.clear();
        Ok(())
    }

    /// **相位 A：元数据下行**（§4.1）
    pub async fn phase_a(&mut self) -> Result<PhaseStats, String> {
        let mut st = PhaseStats::default();

        // ① 设备发现：List devices/ 一级前缀（**不缓存** —— 缓存会让新设备永久不可见）
        let devices = self.list_devices().await?;
        st.requests += 1;

        if devices.is_empty() {
            // 空 bucket 不是错误；但「本地 watermark 非空而 List 突然变空」是**世界级告警**
            if !self.state.watermark.is_empty() {
                self.alarm(
                    alarm::CLOUD_WORLD_GONE,
                    Severity::High,
                    "云端 devices/ 为空而本地已有水位：云端内容已不存在（重建 / 配置指错 / 桶被清空）",
                );
                // 冷启动对齐（本地篇不删，INV11）
                self.cold_start().await?;
            }
            return Ok(st);
        }

        // ② 每台 GET state.json（N 个并行请求的串行替身）
        let mut ds: BTreeMap<String, DeviceState> = BTreeMap::new();
        for dev in &devices {
            st.requests += 1;
            match self.get_device_state(dev).await? {
                Some(s) => {
                    // ★ **采纳本机云端 `state.json` 的 `last_seq`**（段号单调的权威来源）。
                    //
                    // 不采纳 ⇒ `device_state.last_seq` 恒为 0 ⇒ 相位 C 每次都从**段 1** 开始
                    // ⇒ **覆盖写已存在的段**（违反 INV8「段字节冻结后永不可改」⇒ 历史被抹掉）。
                    // 本机自己写的 `state.json` 只有本机能改（§3.1「只有 dev 自己写」）⇒ 采纳是安全的。
                    if dev == &self.cfg.device {
                        self.device_state.last_seq = s.last_seq;
                        // floor 只增不减：压缩端抬高后不能被旧状态回退
                        self.device_state.log_floor = self.device_state.log_floor.max(s.log_floor);
                    }
                    ds.insert(dev.clone(), s);
                }
                None => {
                    // 设备目录存在但 state.json 不在 ⇒ 视为 seq 0 的空设备
                    ds.insert(dev.clone(), DeviceState::new(dev, "", ""));
                }
            }
        }

        // ③ 短路：所有 last_seq ≤ watermark ⇒ 结束（零内容下载）
        let advanced = ds
            .values()
            .any(|d| d.last_seq > self.state.watermark.get(&d.device).copied().unwrap_or(0));
        let mirror_due = self.state.sync_count % crate::objstore::params::MIRROR_CHECK_EVERY == 0;
        if !advanced && !mirror_due {
            return Ok(st);
        }

        // ④ 逐台按段拉增量
        for (dev, d) in &ds {
            let wm = self.state.watermark.get(dev).copied().unwrap_or(0);
            if d.last_seq <= wm {
                continue;
            }
            // 水位低于 floor ⇒ 段已被压缩掉 ⇒ 走冷启动路径
            if wm < d.log_floor {
                self.alarm(
                    alarm::LOG_SEGMENT_MISSING,
                    Severity::High,
                    format!("设备 {dev} 的水位 {wm} 低于 floor {}，走冷启动", d.log_floor),
                );
                self.cold_start().await?;
                return Ok(st);
            }
            let mut recs: Vec<LogRecord> = Vec::new();
            let mut missing = false;
            for seq in (wm + 1)..=d.last_seq {
                st.requests += 1;
                match self.get_segment(dev, seq).await? {
                    Some(bytes) => {
                        st.bytes += bytes.len() as u64;
                        st.segments += 1;
                        match crate::objstore::record::Segment::parse(seq, &bytes) {
                            Ok(rs) => {
                                st.records += rs.len();
                                recs.extend(rs);
                            }
                            Err(e) => {
                                return Err(format!("OBJ_LOG_PARSE: 设备 {dev} 第 {seq} 段解析失败: {e}"));
                            }
                        }
                    }
                    None => {
                        // 中间缺段 ⇒ **中止该设备的增量、转冷启动，绝不跳段继续**
                        missing = true;
                        break;
                    }
                }
            }
            if missing {
                self.alarm(
                    alarm::LOG_SEGMENT_MISSING,
                    Severity::High,
                    format!("设备 {dev} 的日志段不连续（INV1 被违反），已中止增量并转冷启动"),
                );
                self.cold_start().await?;
                return Ok(st);
            }
            // ⑤ 追加镜像（**按段记号**，供后续安全裁剪）
            let last = d.last_seq;
            self.state.push_mirror(dev, last, recs);
            // ⑥ 推进水位（水位是「元数据已消费到哪」，与内容是否下载无关）
            self.state.advance_watermark(dev, last);
        }

        // ⑦ 镜像裁剪检查（每 N 次同步 1 个 GET latest.json）
        if mirror_due {
            self.mirror_trim_check().await?;
            st.requests += 1;
        }

        Ok(st)
    }

    /// **在改写 `base_notes` 之前捕获一次旧基点树**（三方 rebase 的 `base`）。
    ///
    /// 幂等：本轮同步已捕获过则不动。必须先于 `apply_snapshot` / `fold_consumed`
    /// 的 **第一次** 基点推进调用。
    fn capture_pre_fold_base_trees(&mut self) {
        if self.pre_fold_base_trees_captured {
            return;
        }
        self.pre_fold_base_trees = self
            .state
            .base_notes
            .iter()
            .filter_map(|(g, s)| s.tree.clone().map(|t| (g.clone(), t)))
            .collect();
        self.pre_fold_base_trees_captured = true;
    }

    /// **折叠本地已消费的全部记录**（§5.2：增量 / 全量重放 / 冷启动共用同一个 `fold`）
    ///
    /// 折叠需要 tree 内容做差异保全 ⇒ 先把涉及的 tree 对象取回来，再同步折叠。
    pub async fn fold_consumed(&mut self) -> Result<(), String> {
        // **快照折叠前的基点树**（三方 rebase 的 `base`；见字段注释）。
        // 必须在 `rejudge_late` 与逐篇折叠**之前**取 —— 两者都会把 `base_notes`
        // 推进到远端规范状态，之后再取就变成了 `theirs`。
        // 若本轮已经先走过 `cold_start` / `mirror_trim_check` 的 `apply_snapshot`
        // （它们同样会推进 `base_notes`），则沿用那之前捕获的那份旧基点树。
        self.capture_pre_fold_base_trees();
        let all: Vec<LogRecord> = self
            .state
            .mirror
            .values()
            .flat_map(|v| v.iter())
            .map(|e| e.record.clone())
            .collect();
        if all.is_empty() {
            return Ok(());
        }
        // ① **先把要折叠的记录所引用的 tree 对象取回来** ——
        //    折叠的差异保全要比较文件路径 ⇒ 没有 tree 就退化成**空树**，
        //    而空树的 hash ≠ 真实树 hash ⇒ 判定表的 2/3/3′ 行全部分岔。
        //
        //    **只取「本次真正要折叠」的记录的 tree**（`rev > 该篇基点 rev`）：
        //    - 稳态（无新记录）⇒ **零请求**（§4.5「无变化 = 1 List + N GET」）；
        //    - 基点里已物化的树直接复用 ⇒ 不重复下载。
        let mut wanted: BTreeSet<String> = BTreeSet::new();
        for r in &all {
            let base_rev = self.state.base_note(&r.guid).rev;
            if r.rev <= base_rev {
                // **迟到候选也要 tree**（重裁决要重折叠该组 ⇒ 需要各候选的树）
                if matches!(self.late_kind(r), LateKind::SameGroup) {
                    if let Some(id) = &r.tree {
                        wanted.insert(id.clone());
                    }
                }
                continue; // 已进基点 ⇒ 不再折叠 ⇒ 不需要 tree
            }
            if let Some(id) = &r.tree {
                if !self.tree_cache.contains_key(id) {
                    wanted.insert(id.clone());
                }
            }
        }
        for id in wanted {
            if self.fetch_tree(&id).await?.is_none() {
                // 拿不到 tree ⇒ 折叠会退化成空树 ⇒ **判定失准** ⇒ 直接报错，绝不静默
                return Err(format!("OBJ_TREE_MISSING: 取不到 tree 对象 {id}"));
            }
        }

        // ② **迟到记录重裁决**（§5.4）—— 必须在逐篇折叠**之前**。
        //
        // 折叠会把基点 rev 推进 ⇒ 迟到记录会从「同 rev 组」变成「更早的组」
        // ⇒ 条件①不再成立 ⇒ 换不了位。所以顺序不可反。
        self.rejudge_late(&all);

        // ③ 逐篇折叠 + 更新**基点规范状态**（`base_notes` = 重算起点）
        //
        // ⚠️ **不得在这里推进 `notes[g].base_rev` / `base_tree`**（P0：多端互相回滚）。
        //
        // `notes` 是 §5.5 判定表的「本地基线」，必须停留在**上次同步时本地内容真正
        // 对齐的那个 rev**。fold 发生在相位 B 下载正文**之前**；若此刻就把基线推到
        // 远端规范值，相位 B 的 `is_dirty()` 就会拿「本地旧树」去比「远端新树」⇒
        // 把「本地未改、只是落后」误判成「本地脏」⇒ 跳过下载，相位 C 再把旧正文铸成
        // `rev+1` 上行 ⇒ **谁同步谁回滚别人的修改**，多端 rev 无限乒乓
        // （2026-11-22 实测：A 改到 rev=2，B 零编辑同步却铸 rev=3 覆盖 A，A 再铸 rev=4）。
        //
        // 基线推进只发生在「本地内容已对齐规范」之后：相位 B 下载/短路后
        // （`adopt_base`）、相位 C 的 NoOp/快进分支、以及各提交路径的 writeback。
        let guids: BTreeSet<String> = all.iter().map(|r| r.guid.clone()).collect();
        for g in &guids {
            let st = self.state.recompute(g, &mut |id: &str| self.tree_cache.get(id).cloned());
            let mut nb = self.state.note_base(g);
            // `known_max_rev` 是「本地已知的最大 rev」（铸版基数的来源），必须推进；
            // 它不代表内容已对齐，只防「铸出比自己见过的更旧的号」。
            nb.known_max_rev = nb.known_max_rev.max(st.rev);
            self.state.notes.insert(g.clone(), nb);
            // 基点状态（重算起点）更新
            self.state.base_notes.insert(g.clone(), st);
        }
        Ok(())
    }

    /// **一条镜像记录相对本地基点的迟到判定**（§5.4）。
    ///
    /// 基点 `groups[]` 记着最近 K（默认 3）个 rev 组的**候选 device 列表**。
    /// 对一条 `r.rev <= 基点 rev` 的镜像记录：
    /// - 该组在 `groups[]` 里**存在**且 `cands` **含** `r.device`
    ///   ⇒ 它**已被基点吸收** ⇒ 不是迟到 ⇒ 跳过；
    /// - 该组**存在**但 `cands` **不含** `r.device`
    ///   ⇒ 它是**迟到候选** ⇒ 同 rev 组走 `swap`，更早组走保全；
    /// - 该组**不在** `groups[]` 里（窗口外 / 中间没有记录）
    ///   ⇒ **判不出来** ⇒ 保守跳过（宁可不换位，也不用不全的候选集换位）。
    fn late_kind(&self, r: &LogRecord) -> LateKind {
        let base = self.state.base_note(&r.guid);
        if r.rev > base.rev {
            return LateKind::NotLate; // 增量记录 ⇒ 走正常折叠
        }
        match base.groups.iter().find(|g| g.rev == r.rev) {
            Some(g) => {
                if g.cands.contains(&r.device) {
                    LateKind::NotLate // 已被基点吸收
                } else if r.rev == base.rev {
                    LateKind::SameGroup
                } else {
                    LateKind::OlderGroup
                }
            }
            None => LateKind::NotLate, // 窗口外 ⇒ 判不出来 ⇒ 保守跳过
        }
    }

    /// **迟到记录重裁决**（§5.4）—— 把「同 rev 组的迟到候选」交给 `swap`。
    ///
    /// ## 为什么必须单独做（不能并进 `fold`）
    ///
    /// `fold` 只折叠 `rev > 基点 rev` 的记录（INV3：基点单调）。而 §5.4 的场景是：
    /// 某台设备**迟到**地送来一条记录 `r`，`r.rev ==` 当前规范 rev，但它的
    /// `device_id` **比规范胜者更小** ⇒ 按规范序它**本该赢**。
    ///
    /// 不做重裁决 ⇒ `r` 被**静默跳过** ⇒ 两台设备对同一篇的正文**不一致**
    /// （§11 变异用例 5 / 9 / 12 都盯着这一条）。
    ///
    /// ## 顺序不可反
    ///
    /// **必须在逐篇折叠之前**（折叠会把基点 rev 推进 ⇒ 迟到记录从「同 rev 组」
    /// 变成「更早的组」⇒ 条件①不再成立 ⇒ 换不了位）。
    fn rejudge_late(&mut self, all: &[LogRecord]) {
        let mut same_group: Vec<LogRecord> = Vec::new();
        let mut older_group: Vec<LogRecord> = Vec::new();
        for r in all {
            match self.late_kind(r) {
                LateKind::SameGroup => same_group.push(r.clone()),
                LateKind::OlderGroup => older_group.push(r.clone()),
                LateKind::NotLate => {}
            }
        }
        // 更早组：条件①不满足 ⇒ 残余边界段 ⇒ **保全**（不换正文）
        for r in &older_group {
            let base_rev = self.state.base_note(&r.guid).rev;
            self.alarm(
                alarm::LATE_RECORD_OLDER_GROUP,
                Severity::Low,
                format!(
                    "笔记 {} 的迟到记录 rev={} 落在更早的 rev 组（当前规范 rev={}）：已保全，不换位",
                    r.guid, r.rev, base_rev
                ),
            );
        }
        if same_group.is_empty() {
            return;
        }
        for r in &same_group {
            self.swap_one(r, all);
        }
    }

    /// **对一条迟到候选做重裁决**（§5.4 三条件 + 换位）。
    fn swap_one(&mut self, r: &LogRecord, all: &[LogRecord]) {
        let base = self.state.base_note(&r.guid);
        let Some(g) = base.groups.iter().find(|g| g.rev == r.rev).cloned() else {
            return;
        };
        // 该 rev 组的镜像记录
        let group_records: Vec<LogRecord> = all
            .iter()
            .filter(|x| x.guid == r.guid && x.rev == r.rev)
            .cloned()
            .collect();
        // **镜像完整性判定**：device 集合必须与基点 `cands` 完全一致。
        // 镜像被裁剪过（`trim_mirror_to_base`）⇒ 不完整 ⇒ 不能用它重折叠
        // （用不全的候选集换位会与别的设备分叉）⇒ 走快照路径。
        let mirror_devices: BTreeSet<String> =
            group_records.iter().map(|x| x.device.clone()).collect();
        let base_devices: BTreeSet<String> = g.cands.iter().cloned().collect();
        let mirror_complete = !group_records.is_empty() && mirror_devices == base_devices;
        // 重折叠需要各候选的树
        let mut ids: BTreeSet<String> = BTreeSet::new();
        if let Some(t) = &r.tree {
            ids.insert(t.clone());
        }
        if let Some(t) = &g.winner_tree {
            ids.insert(t.clone());
        }
        for x in &group_records {
            if let Some(t) = &x.tree {
                ids.insert(t.clone());
            }
        }
        let mut trees: HashMap<String, Tree> = HashMap::new();
        for id in ids {
            if let Some(t) = self.tree_cache.get(&id) {
                trees.insert(id, t.clone());
            }
        }
        // 闭包只捕获局部 `trees`（不捕获 `self`）⇒ 避免借用冲突
        let mut tree_of = |id: &str| trees.get(id).cloned();
        let outcome = crate::objstore::canonical::swap(
            &base,
            r,
            if mirror_complete { &group_records } else { &[] },
            Some(&g),
            &mut tree_of,
        );
        match outcome {
            SwapOutcome::Swapped { tree, conflicts } => {
                // **换位成功** —— 条件③保证新规范胜者就是迟到者 `r`
                let mut cands = g.cands.clone();
                cands.push(r.device.clone());
                // 规范序 = device_id 的原始 16 字节比较；uuid 的 hex 文本序与字节序一致
                cands.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
                let new_group = RevGroup {
                    rev: r.rev,
                    winner_device: r.device.clone(),
                    winner_tree: r.tree.clone(),
                    cands,
                };
                let mut nb = base.clone();
                nb.tree = Some(tree.clone());
                nb.conflicts = conflicts;
                let mut groups: Vec<RevGroup> = base.groups.clone();
                match groups.iter().position(|x| x.rev == r.rev) {
                    Some(pos) => groups[pos] = new_group,
                    None => groups.push(new_group),
                }
                nb.groups = groups;
                self.state.base_notes.insert(r.guid.clone(), nb);
                // ⚠️ **不在此处改 `notes.base_tree`**（与 `fold_consumed` 的 P0 注释同源）：
                // 换位后规范树变了，但本地正文**还没下载**；此刻把基线推到新树，相位 B
                // 就会把「落后」判成「脏」，旧内容反而被重铸上行。只推进已知最大 rev，
                // 基线由相位 B 下载/短路后统一对齐（`adopt_base`）。
                let mut nbs = self.state.note_base(&r.guid);
                nbs.known_max_rev = nbs.known_max_rev.max(r.rev);
                self.state.notes.insert(r.guid.clone(), nbs);
                self.alarm(
                    alarm::LATE_RECORD_SWAP,
                    Severity::Info,
                    format!(
                        "笔记 {} 的迟到记录 rev={} 触发重裁决换位（规范胜者改为 {}）",
                        r.guid, r.rev, r.device
                    ),
                );
            }
            SwapOutcome::Preserved { reason } => {
                // 保全（条件②/③不满足）⇒ 按 `reason` 报对应的附录 C 告警码
                self.alarm(
                    &reason,
                    Severity::Low,
                    format!(
                        "笔记 {} 的迟到记录 rev={} 未换位（{}）：已保全，不改写规范树",
                        r.guid, r.rev, reason
                    ),
                );
            }
        }
    }

    /// **镜像裁剪五步程序**（§4.1 第 7 步 / D7 / S6 / INV22 / INV23）
    ///
    /// 0. **基点单调**（S6）：快照覆盖向量任一分量 < 本地基点 ⇒ **本轮跳过**；
    /// 1. **判据**：`coverage[d] ≥ watermark[d]`；
    /// 2. **先折叠**：把该快照折叠进本地状态（只增不删，逐篇 rev 不得回退）；
    /// 3. **再推进基点**；
    /// 4. **最后才裁剪**：只裁已进入基点的那部分镜像。
    pub async fn mirror_trim_check(&mut self) -> Result<(), String> {
        let latest = self.get_latest_snapshot().await?;
        let Some((key, snap)) = latest else {
            return Ok(());
        };
        // 第 0 步：基点单调守卫
        if !crate::objstore::snapshot::coverage_ge(&snap.coverage, &self.state.base_coverage) {
            return Ok(()); // 本轮跳过（不折叠、不推进、不裁剪）
        }
        // 第 1 步：判据 —— 覆盖向量必须已覆盖本地水位
        let covers = snap
            .coverage
            .iter()
            .all(|(d, seq)| *seq >= self.state.watermark.get(d).copied().unwrap_or(0));
        if !covers {
            return Ok(());
        }
        // 第 2 步：先折叠（只增不删）
        // 捕获旧基点树必须在 apply_snapshot 改写 base_notes 之前
        self.capture_pre_fold_base_trees();
        self.state.apply_snapshot(&snap);
        // 第 3 步：再推进基点（apply_snapshot 内部只在不低于时推进 ⇒ INV23）
        // 第 4 步：最后才裁剪
        self.state.trim_mirror_to_base();
        let _ = key;
        Ok(())
    }

    // ------------------------------------------------------------ 相位 B

    /// **相位 B：内容下行**（§4.2）
    ///
    /// **相位 B 不产生任何云端写，也不推进任何水位**（INV5）。
    ///
    /// ## 一条铁律：**本地脏 ⇒ 绝不覆盖本地文件**
    ///
    /// 相位 B 在相位 C **之前**跑，而相位 C 才做判定表（§5.5）。若相位 B 不看
    /// 「本地是否脏」就落地规范树，就会把用户刚改的内容**用云端旧版覆盖掉** ——
    /// 这是最不可接受的一类数据丢失（本地的编辑根本没机会上行）。
    ///
    /// 所以：
    /// - **脏篇**（判定表第 4 / 5 / 8 行）⇒ 相位 B **只取规范树**（第 5 行 rebase 需要
    ///   "theirs"），**不落地**；由相位 C 处理（正常上行 / 三方 rebase / 复活）；
    /// - **不脏篇**（第 1 / 3 行）⇒ 规范树与本地不同才下载落地。
    pub async fn phase_b(&mut self) -> Result<PhaseStats, String> {
        let mut st = PhaseStats::default();
        let notes = self.lib.list_notes()?;
        // **云端已知但本地缺失的篇 ⇒ 物化**（P0-B：第二设备配对 / 清空后冷启动的下行）。
        // 修复前这里只遍历 `lib.list_notes()`，空库列表为空 ⇒ 3 篇 0 落盘。
        // 只把**存活**的本地篇排除：本地墓碑篇（deleted=true）若云端已被复活覆盖，
        // 仍要进入物化候选（复活下行）；是否真的物化由 `materialize_cloud_note`
        // 按「canonical.rev > 墓碑 rev」裁决。
        let live_guids: std::collections::BTreeSet<&String> = notes
            .iter()
            .filter(|n| !n.deleted)
            .map(|n| &n.guid)
            .collect();
        let mut cloud_only: Vec<String> = self
            .state
            .notes
            .keys()
            .filter(|g| !live_guids.contains(*g))
            .cloned()
            .collect();
        cloud_only.sort();
        for g in &cloud_only {
            // **本地墓碑候选的第二道门**：list_notes 会把回收站墓碑也交出来
            // （guid 命中 state.notes ⇒ 进了上面的候选）。只有「墓碑已被云端
            // 复活覆盖」才继续；未登记/未覆盖（含未上行的本地删除意图）⇒ 跳过。
            if notes.iter().any(|n| n.guid == *g && n.deleted) {
                let tomb = self.state.tombstones.get(g).copied();
                let canonical = self
                    .state
                    .recompute(g, &mut |id: &str| self.tree_cache.get(id).cloned());
                match tomb {
                    Some(t) if !canonical.deleted && canonical.rev > t => {}
                    _ => continue,
                }
            }
            self.materialize_cloud_note(g, &mut st).await?;
        }
        let guids: Vec<String> = notes.iter().map(|n| n.guid.clone()).collect();
        for g in &guids {
            let Some(local) = notes.iter().find(|n| &n.guid == g) else {
                continue;
            };
            let nb = self.state.note_base(g);
            if nb.base_tree.is_none() {
                continue;
            }
            // **本地墓碑篇不参与内容下行**（D7 回归）：`list_notes()` 把已删篇以
            // `deleted=true, tree=None` 交出来；它们的删除上行由相位 C 的墓碑路径处理，
            // 若在这里继续走到 `apply_note()`，`local.rs` 会因「库里已无此篇」报
            // `OBJ_APPLY_NOTE` 让整次同步 exit=1（且反复失败）。
            if local.deleted {
                continue;
            }
            // **本地是否脏**（§5.5 3′ / 第 4、5、8 行）
            let dirty = self.is_dirty(g, local, &nb)?;

            // **规范树在本地就算出来了**（基点 + 镜像折叠）⇒ **不必下载 tree 对象**。
            //
            // 为什么可以省：规范树是「胜者树 + 已保全的冲突副本」的**派生树**。
            // 重裁决换位（§5.4 `swap`）之后它**在云端没有对应的 tree 对象** ——
            // 只按 tree id 去取会 404 ⇒ 新正文永远落不下来。
            //
            // 落地需要的**字节**全在 blob 里（内容寻址，败者的 blob 也在）；
            // tree 对象只提供**文件清单**，而清单本地已经算出来了
            // ⇒ 直接按清单逐个取 blob（**顺带更省**：稳态下相位 B 零请求）。
            let canonical = self
                .state
                .recompute(g, &mut |id: &str| self.tree_cache.get(id).cloned());
            let Some(canonical_tree) = canonical.tree.clone() else {
                continue;
            };
            // 本地树与**元数据**都已等于规范状态 ⇒ 无需下载（**零请求**，§4.5 预算）。
            //
            // ⚠️ 元数据也要比：远端「只改名 / 只移动」不改 tree hash，若只看树就短路，
            //    远端新标题/新目录永远落不下来（D5 的另一面）。
            if let Some(t) = &local.tree {
                if t.hash() == canonical_tree.hash()
                    && local.title == canonical.title
                    && local.parent == canonical.parent
                    // 标签同理：只改标签不改 tree/title/parent，不比就会被短路掉，
                    // 云端新标签永远落不到本地（标签双向同步的相位 B 侧）
                    && tags_eq(&local.tags, &canonical.tags)
                {
                    // 内容与元数据都已在本地落地 ⇒ 基线才可以推进到规范 rev
                    self.adopt_base(g, &canonical, &canonical_tree);
                    continue;
                }
            }
            // **本地脏 ⇒ 绝不覆盖本地文件**（见本函数文档）
            if dirty {
                continue;
            }
            // 缺哪些 blob 就下哪些（只读端的「先清单后内容」模式整段跳过）
            let mut blobs: HashMap<String, Vec<u8>> = HashMap::new();
            for f in &canonical_tree.files {
                if self.skip_content {
                    break;
                }
                let have = local
                    .tree
                    .as_ref()
                    .and_then(|t| t.get(&f.p))
                    .map(|x| x.h == f.h)
                    .unwrap_or(false);
                if have {
                    continue;
                }
                st.requests += 1;
                match self.fetch_blob(&f.h).await? {
                    Some(b) => {
                        st.bytes += b.len() as u64;
                        blobs.insert(f.p.clone(), b);
                    }
                    None => continue,
                }
            }
            let meta = SnapshotNote::from_state(&canonical);
            self.lib
                .apply_note(g, &canonical_tree, &blobs, Some(&meta))?;
            // 正文与元数据已按规范树落盘 ⇒ 基线才可以推进（INV3 的相位 B 侧）。
            // 此处若仍不推进，相位 C 会拿「旧基线 vs 本地新内容」判脏 ⇒ 立刻重铸。
            self.adopt_base(g, &canonical, &canonical_tree);
            st.notes += 1;
        }
        Ok(st)
    }

    /// **内容已在本地落地 ⇒ 把判定基线对齐到规范状态**（INV3 的相位 B 侧）。
    ///
    /// 只在两种时刻调用：相位 B 发现「本地树 == 规范树」而短路时、`apply_note` 成功之后。
    /// **基线一旦先行推进**（比如在 `fold_consumed` 里就推）⇒ 下一轮 `is_dirty()` 会把
    /// 「本地旧内容」当成漂移/脏数据，进而重铸旧版覆盖远端（见 `fold_consumed` 的 P0 注释）。
    ///
    /// `base_title/base_parent` 取**规范值**：`apply_note` 已把清单的 title/location
    /// 写成规范值，基线必须与之同源，否则下一轮判「元数据脏」又重铸一次。
    fn adopt_base(&mut self, guid: &str, canonical: &NoteState, tree: &Tree) {
        let mut nb = self.state.note_base(guid);
        nb.base_rev = nb.base_rev.max(canonical.rev);
        nb.base_tree = Some(tree.hash());
        nb.base_title = canonical.title.clone();
        nb.base_parent = canonical.parent.clone();
        nb.base_tags = norm_tags(&canonical.tags);
        nb.known_max_rev = nb.known_max_rev.max(canonical.rev);
        nb.dirty = false;
        self.state.notes.insert(guid.to_string(), nb);
    }

    /// **物化一篇云端已知、本地缺失的笔记**（P0-B）。
    ///
    /// 来源：`state.notes`（快照/日志折叠出的云端元数据）里有它，而 `lib.list_notes()`
    /// 里没有 —— 第二台设备配对后、或「本地会清空」后的空库。此时：
    /// - 云端墓碑 ⇒ **不复活**（INV11：本地笔记只在收到显式 `op:del` 时进回收站，
    ///   反向同理：墓碑绝不因冷启动而复活）；
    /// - `base_tree` 为空 ⇒ 引擎从未记录过这篇的内容 ⇒ 无从物化，跳过；
    /// - 其余 ⇒ 按规范树下载缺的 blob 并 `apply_note` 落盘（清单缺行由
    ///   `FsLibrary::apply_note` 建行）。
    ///
    /// **基线必须对齐到刚物化的云端规范值**（D5 同源教训）：`base_tree` 存**hash 形态**、
    /// `base_title` / `base_parent` 对齐规范值。不对齐 ⇒ 物化后的第一轮相位 C 把每一篇
    /// 都判成「脏」⇒ 全量重铸（rev 无限增长 + 对象无限增长）。
    async fn materialize_cloud_note(&mut self, g: &str, st: &mut PhaseStats) -> Result<(), String> {
        let nb = self.state.note_base(g);
        let canonical = self
            .state
            .recompute(g, &mut |id: &str| self.tree_cache.get(id).cloned());
        // 云端墓碑 ⇒ 不复活（INV11 冷启动只增不删）
        if canonical.deleted {
            return Ok(());
        }
        // **本地墓碑 ⇒ 只在「云端复活已覆盖我方墓碑」时下行**（复活下行）：
        // `canonical.rev > tombstones[g]` 意味着远端在我方删除之后又铸了存活版本
        // ⇒ 删除意图已被覆盖，按 INV7「不丢数据 > 不复活」把云端内容物化回来。
        // 墓碑未登记 / 未被覆盖（含**未上行的本地删除意图**）⇒ 绝不物化，
        // 否则会静默撤销用户的删除（D7 保护的前提）。
        if nb.deleted {
            match self.state.tombstones.get(g).copied() {
                Some(t) if canonical.rev > t => {}
                _ => return Ok(()),
            }
        }
        // ⚠️ **不再用 `nb.base_tree.is_none()` 当「没见过这篇」的判据**：
        // `fold_consumed()` 已不再预写判定基线（P0 多端回滚修复），首次配对时
        // `base_tree` 必然为空，而那正是最需要物化的场景（P0-B）。
        // 「有没有内容可下」由规范树是否存在决定，下面这一句就是唯一的判据。
        let Some(canonical_tree) = canonical.tree.clone() else {
            return Ok(());
        };
        // 本地没有这篇 ⇒ 规范树的全部 blob 都要下（按需模式只建清单行）
        let mut blobs: HashMap<String, Vec<u8>> = HashMap::new();
        for f in &canonical_tree.files {
            if self.skip_content {
                break;
            }
            st.requests += 1;
            match self.fetch_blob(&f.h).await? {
                Some(b) => {
                    st.bytes += b.len() as u64;
                    blobs.insert(f.p.clone(), b);
                }
                None => continue,
            }
        }
        // 基线对齐到刚物化的云端规范值（防物化后第一轮全量重铸）
        let mut nb2 = nb.clone();
        nb2.base_tree = Some(canonical_tree.hash());
        nb2.base_title = canonical.title.clone();
        nb2.base_parent = canonical.parent.clone();
        nb2.base_tags = norm_tags(&canonical.tags);
        nb2.base_rev = nb2.base_rev.max(canonical.rev);
        nb2.known_max_rev = nb2.known_max_rev.max(canonical.rev);
        // 复活下行 ⇒ 本地墓碑标志清除（后续判定按存活篇走）
        nb2.deleted = false;
        self.state.notes.insert(g.to_string(), nb2);
        let meta = SnapshotNote::from_state(&canonical);
        self.lib.apply_note(g, &canonical_tree, &blobs, Some(&meta))?;
        st.notes += 1;
        Ok(())
    }

    /// **只读端单篇按需补齐**：只把这篇缺的 blob 取回本地，**绝不写云**。
    ///
    /// 与 `phase_b` 主循环同一套判据（本地树 hash / 元数据 / 本地脏），但只处理
    /// 传入的一篇；本地完全缺失（或只有墓碑）时交给 `materialize_cloud_note`。
    /// 调用前须由调用方跑过 `phase_a` + `fold_consumed`，以保证规范树是最新的。
    pub async fn fetch_one(&mut self, g: &str) -> Result<PhaseStats, String> {
        let mut st = PhaseStats::default();
        let notes = self.lib.list_notes()?;
        let Some(local) = notes.iter().find(|n| n.guid == g).cloned() else {
            self.materialize_cloud_note(g, &mut st).await?;
            return Ok(st);
        };
        if local.deleted {
            self.materialize_cloud_note(g, &mut st).await?;
            return Ok(st);
        }
        let nb = self.state.note_base(g);
        if nb.base_tree.is_none() {
            // 从没落地过内容 ⇒ 走物化路径（它不要求 base_tree，见其注释）
            self.materialize_cloud_note(g, &mut st).await?;
            return Ok(st);
        }
        let canonical = self
            .state
            .recompute(g, &mut |id: &str| self.tree_cache.get(id).cloned());
        if canonical.deleted {
            return Ok(st);
        }
        let Some(tree) = canonical.tree.clone() else {
            return Ok(st);
        };
        // 这里**不能**用 `is_dirty` 守门：只读端首轮是「先清单后内容」，基线
        // `base_tree` 已对齐规范树而本地目录还是空的 ⇒ 必被判脏 ⇒ 永远补不齐。
        // 手机端无任何写云/本地编辑入口（NAPI 白名单硬编码 reader），直接按
        // 「本地文件 hash ≠ 规范 hash 就补」的幂等口径落地。
        let mut blobs: HashMap<String, Vec<u8>> = HashMap::new();
        for f in &tree.files {
            let have = local
                .tree
                .as_ref()
                .and_then(|t| t.get(&f.p))
                .map(|x| x.h == f.h)
                .unwrap_or(false);
            if have {
                continue;
            }
            st.requests += 1;
            match self.fetch_blob(&f.h).await? {
                Some(b) => {
                    st.bytes += b.len() as u64;
                    blobs.insert(f.p.clone(), b);
                }
                None => continue,
            }
        }
        if blobs.is_empty() {
            // 内容已在本地；元数据若不同仍需 apply_note 补齐标题/目录/标签
            let same = local.tree.as_ref().map(|t| t.hash() == tree.hash()).unwrap_or(false)
                && local.title == canonical.title
                && local.parent == canonical.parent
                && tags_eq(&local.tags, &canonical.tags);
            if same {
                return Ok(st);
            }
        }
        let meta = SnapshotNote::from_state(&canonical);
        self.lib.apply_note(g, &tree, &blobs, Some(&meta))?;
        self.adopt_base(g, &canonical, &tree);
        st.notes += 1;
        Ok(st)
    }

    /// **桌面端按需下载**（`note_fetch` 的对象存储实现）：`fetch_one` + **脏保护**。
    ///
    /// `fetch_one` 最初是为**只读端**写的（手机端没有任何本地写入口），所以它只按
    /// 「本地文件 hash ≠ 规范 hash 就补」落地。桌面端直接用它会在两种情况下**静默丢改动**：
    ///
    /// 1. 本机改过正文还没上行 —— 本地树不是云端规范树的副本，补取会把正文换成云端版；
    /// 2. 本机改过标题/位置/标签还没上行 —— `apply_note` 会顺手把云端元数据写回本地。
    ///
    /// 所以这里先判「本地包是不是云端规范树的**不完整副本**」：逐文件比 hash、且本地没有
    /// 云端不存在的文件。是 ⇒ 只是没下全，照常补齐；不是 ⇒ 有本地改动，**一个字节都不写**，
    /// 只回一条告警（与老引擎 `sync::fetch_note` 的 `dirty_info` 保护同口径）。
    ///
    /// 返回 `attachments` = 本次要下的非正文文件数（UI 用来显示「含 N 个附件」）。
    pub async fn fetch_one_guarded(&mut self, g: &str) -> Result<FetchOneOutcome, String> {
        let notes = self.lib.list_notes()?;
        let local = notes.into_iter().find(|n| n.guid == g && !n.deleted);
        let canonical = self
            .state
            .recompute(g, &mut |id: &str| self.tree_cache.get(id).cloned());
        let cloud = canonical.tree.clone();
        let nb = self.state.note_base(g);

        let mut out = FetchOneOutcome::default();
        // 只有「本机与这篇已有同步基线」才需要保护本地改动：没有基线时本机本来就没有
        // 可上行的版本（首次接入 / 冷启动），判脏只会把正常的补取挡死。
        if nb.base_tree.is_some() {
            if let (Some(l), Some(ct)) = (local.as_ref(), cloud.as_ref()) {
                if let Some(lt) = l.tree.as_ref() {
                    if lt.hash() != ct.hash() && !is_partial_copy(ct, lt) {
                        out.warnings.push(
                            "本机这一篇有未同步的改动，未用云端版覆盖（先同步上行；\
                             要看云端旧版请到「历史版本」）"
                                .to_string(),
                        );
                        return Ok(out);
                    }
                }
                if l.title != nb.base_title
                    || l.parent != nb.base_parent
                    || !tags_eq(&l.tags, &nb.base_tags)
                {
                    out.warnings.push(
                        "本机这一篇改过标题/位置/标签还没同步，本次不覆盖（先同步上行）"
                            .to_string(),
                    );
                    return Ok(out);
                }
            }
        }
        if let Some(ct) = cloud.as_ref() {
            let body = crate::manifest::NOTE_BODY;
            out.attachments = ct
                .files
                .iter()
                .filter(|f| f.p != body)
                .filter(|f| {
                    !local
                        .as_ref()
                        .map(|l| l.files.contains_key(&f.p))
                        .unwrap_or(false)
                })
                .count();
        }
        out.stats = self.fetch_one(g).await?;
        Ok(out)
    }

    // ------------------------------------------------------------ 相位 C

    /// **相位 C：上行提交**（§4.4）
    ///
    /// 顺序：**blob → tree → 冻结段 → PUT 段 → PUT state.json → 清 outbox**。
    /// `state.json` 必须最后写（INV1）。
    pub async fn phase_c(&mut self) -> Result<(PhaseStats, Vec<(String, u64)>), String> {
        let mut st = PhaseStats::default();
        let mut committed: Vec<(String, u64)> = Vec::new();

        let local_notes = self.lib.list_notes()?;
        // 逐篇判定（§5.5 判定表）
        let mut to_commit: Vec<(String, LogRecord, Option<Tree>, HashMap<String, Vec<u8>>)> =
            Vec::new();

        // **库层的存活集合**（判定前一次性取，别在循环里读被改写的 `state.notes`）。
        //
        // 用途一：同一 guid 若同时出现「存活行 + 墓碑行」（库层 `deleted` 表与磁盘不一致
        // 的中间态），**以存活行为准** —— 否则墓碑行会铸 `op:del`，把用户刚恢复的笔记
        // 再删掉一遍。
        // 用途二：`restored` = 引擎记着「已删」而库层活着 ⇒ 用户点过「恢复」（P1-2）。
        // 放在循环外算，是因为 `plan_tombstone_commit` 的 ⓪/① 分支会顺手把
        // `state.notes[g].deleted` 改成 true（对齐用途），循环内再读就失真。
        let alive: std::collections::BTreeSet<String> = local_notes
            .iter()
            .filter(|n| !n.deleted)
            .map(|n| n.guid.clone())
            .collect();
        let restored: std::collections::BTreeSet<String> = alive
            .iter()
            .filter(|g| self.state.note_base(g).deleted)
            .cloned()
            .collect();

        for note in &local_notes {
            if note.deleted {
                if alive.contains(&note.guid) {
                    continue; // 同 guid 有存活行 ⇒ 以存活为准（见上面的注释）
                }
                // **本地墓碑上行**（P0-A / H5）：`op:del` 与 `op:put` 走同一通道。
                // 修复前这里直接 `continue` ⇒ `make_del` 无生产调用者 ⇒ 云端笔记永远删不掉。
                self.plan_tombstone_commit(note, &mut to_commit)?;
                continue;
            }
            let nb = self.state.note_base(&note.guid);
            let dirty = self.is_dirty(&note.guid, note, &nb)?;
            let canonical = self
                .state
                .recompute(&note.guid, &mut |id: &str| self.tree_cache.get(id).cloned());
            let canonical_tree_hash = canonical.state_hash();
            // **远端删除 = 规范状态是墓碑**（rev 比较不参与：折叠已把 base_rev 推进到
            // del 的 rev，见 `judge` 第 7/8 行的注释）
            let remote_deleted = canonical.deleted;

            let input = JudgeInput {
                dirty,
                base_rev: nb.base_rev,
                base_tree: nb.base_tree.clone(),
                canonical_rev: canonical.rev,
                canonical_tree: Some(canonical_tree_hash.clone()),
                local_disk_tree: note.tree.as_ref().map(|t| t.hash()),
                has_fingerprint: self.state.fingerprints.contains_key(&note.guid),
                remote_deleted,
                tombstone_rev: self.state.tombstones.get(&note.guid).copied(),
                local_cast_rev: nb.known_max_rev,
                local_in_group: canonical
                    .groups
                    .last()
                    .map(|g| g.cands.iter().any(|c| c == &self.cfg.device))
                    .unwrap_or(false),
                // 引擎记着「已删」而库里已经活着 ⇒ 用户在回收站恢复过（P1-2）
                local_resurrected: restored.contains(&note.guid),
            };
            let decision = judge(&input);

            match decision {
                Decision::NoOp | Decision::FastForward | Decision::AdoptCanonicalTree => {
                    // 快进 / 采用规范树：把 base 对齐到规范状态（INV3）
                    let mut nb2 = nb.clone();
                    nb2.base_rev = canonical.rev;
                    nb2.base_tree = Some(canonical_tree_hash.clone());
                    nb2.known_max_rev = nb2.known_max_rev.max(canonical.rev);
                    // D5：元数据基线对齐到**本地现值**，与 is_dirty 的判据同源。
                    nb2.base_title = note.title.clone();
                    nb2.base_parent = note.parent.clone();
                    nb2.base_tags = norm_tags(&note.tags);
                    self.state.notes.insert(note.guid.clone(), nb2);
                }
                Decision::ParallelCommitFold => {
                    // 第 9 行：**按规范折叠裁决**，不写本地「谁胜」
                    let mut nb2 = nb.clone();
                    nb2.base_rev = canonical.rev;
                    nb2.base_tree = Some(canonical_tree_hash.clone());
                    nb2.known_max_rev = nb2.known_max_rev.max(canonical.rev);
                    nb2.base_title = note.title.clone();
                    nb2.base_parent = note.parent.clone();
                    nb2.base_tags = norm_tags(&note.tags);
                    self.state.notes.insert(note.guid.clone(), nb2);
                }
                Decision::LocalDrift => {
                    // 第 3′ 行：**必须由用户决定，不得静默覆盖**
                    // 引擎的处置：置脏 + 走第 5 行 rebase（等价于「保留本地改动」一侧），
                    // 同时**必须**报出 LOCAL_DRIFT 让 UI 提示用户。
                    self.alarm(
                        alarm::LOCAL_DRIFT,
                        Severity::Medium,
                        format!(
                            "笔记 {} 的本地磁盘内容与基线不一致（外部改写未置脏）：已保留本地版并按冲突处理，请确认",
                            note.guid
                        ),
                    );
                    let mut nb2 = nb.clone();
                    nb2.dirty = true;
                    self.state.notes.insert(note.guid.clone(), nb2);
                    // 落到第 5 行的 rebase 逻辑
                    self.plan_rebase_commit(
                        note, &canonical, &canonical_tree_hash, &mut to_commit, &mut st,
                    )?;
                }
                Decision::RemoteDelete => {
                    // 第 7 行：本地进回收站
                    self.lib.delete_note(&note.guid)?;
                    let mut nb2 = nb.clone();
                    nb2.deleted = true;
                    nb2.base_rev = canonical.rev;
                    self.state.notes.insert(note.guid.clone(), nb2);
                    self.state
                        .tombstones
                        .insert(note.guid.clone(), canonical.rev);
                }
                Decision::HistoryRewind => {
                    // 第 6 行：按冲突处理并保留本地版
                    self.alarm(
                        alarm::HISTORY_REWIND,
                        Severity::High,
                        format!(
                            "笔记 {} 的远端 rev {} 小于本地 base_rev {}：历史被改写，已保留本地版",
                            note.guid, canonical.rev, nb.base_rev
                        ),
                    );
                    let mut nb2 = nb.clone();
                    nb2.dirty = true;
                    self.state.notes.insert(note.guid.clone(), nb2);
                    self.plan_rebase_commit(
                        note, &canonical, &canonical_tree_hash, &mut to_commit, &mut st,
                    )?;
                }
                Decision::CommitNormal => {
                    // 第 4 行：正常上行，铸 `max(已知 rev) + 1`
                    let rev = nb.next_rev();
                    let tree_id = note.tree.as_ref().map(|t| t.id()).unwrap_or_else(|| Tree::empty().id());
                    let rec = self.make_put_record(
                        &note.guid,
                        rev,
                        nb.known_max_rev.max(nb.base_rev),
                        &tree_id,
                        &canonical_tree_hash,
                        note,
                        note_size(note),
                    );
                    to_commit.push((
                        note.guid.clone(),
                        rec,
                        note.tree.clone(),
                        note.files.clone(),
                    ));
                    let mut nb2 = nb.clone();
                    nb2.known_max_rev = rev;
                    nb2.dirty = false;
                    self.state.notes.insert(note.guid.clone(), nb2);
                }
                Decision::CommitRebase => {
                    // 第 5 行：真冲突 ⇒ 三方 rebase，铸 `R + 1`
                    self.plan_rebase_commit(
                        note, &canonical, &canonical_tree_hash, &mut to_commit, &mut st,
                    )?;
                }
                Decision::Resurrect => {
                    // 第 8 行：复活，铸 `墓碑 rev + 1`（INV14）。
                    // 库层恢复的场景里云端可能已经比我们的墓碑更新（另一台设备铸过），
                    // 取 `max(墓碑, 规范) + 1` 才不会铸出一个「更旧组」被折叠丢掉。
                    let tomb = input.tombstone_rev.unwrap_or(canonical.rev);
                    let rev = tomb.max(canonical.rev) + 1;
                    let mut nb2 = nb.clone();
                    nb2.known_max_rev = rev;
                    nb2.dirty = false;
                    // 库层恢复 ⇒ 引擎的墓碑标志必须清零，否则下一轮又判成第 8′ 行，
                    // 每轮 rev+1 无限复活（P1-2 的幂等前提）。
                    nb2.deleted = false;
                    self.state.notes.insert(note.guid.clone(), nb2);
                    if input.local_resurrected {
                        self.state.tombstones.remove(&note.guid);
                    }
                    let tree_id = note.tree.as_ref().map(|t| t.id()).unwrap_or_else(|| Tree::empty().id());
                    let mut rec = self.make_put_record(
                        &note.guid,
                        rev,
                        rev.saturating_sub(1),
                        &tree_id,
                        &canonical_tree_hash,
                        note,
                        note_size(note),
                    );
                    // 复活备注（§3.2 `conflicts[]` 的合法用途①：判定表第 8 行的复活备注）
                    rec.conflicts
                        .push(crate::objstore::canonical::ConflictNote::resurrect(&self.cfg.device));
                    to_commit.push((
                        note.guid.clone(),
                        rec,
                        note.tree.clone(),
                        note.files.clone(),
                    ));
                }
            }
        }

        if to_commit.is_empty() {
            return Ok((st, committed));
        }

        // ---- 上传内容：blob → tree（§4.4）
        for (_guid, _rec, tree, files) in to_commit.iter_mut() {
            if let Some(t) = tree {
                // **先补齐本地缺的字节**：rebase 的 `merged` 会引用「对方先上传、
                // 本地没有」的内容（对方正文 + 冲突副本）。内容寻址 ⇒ 按 hash 直接取，
                // 取不到才跳过（下面 put 前会再判一次）。
                for f in &t.files {
                    if files.contains_key(&f.p) {
                        continue;
                    }
                    st.requests += 1;
                    if let Some(b) = self.fetch_blob(&f.h).await? {
                        st.bytes += b.len() as u64;
                        files.insert(f.p.clone(), b);
                    }
                }
                for f in &t.files {
                    let Some(data) = files.get(&f.p) else { continue };
                    let key = self.prefix.blob(&f.h);
                    if self.store.head(&key).await?.is_some() {
                        continue; // 内容寻址：同 hash 覆盖无害（INV2）
                    }
                    st.requests += 1;
                    self.store.put_bytes(&key, data, &[]).await?;
                    st.bytes += data.len() as u64;
                }
                st.requests += 1;
                self.store
                    .put_bytes(&self.prefix.tree(&t.id()), &t.canonical_bytes(), &[])
                    .await?;
            }
        }

        // ---- 铸版记录进 outbox（**不铸版号以外的任何东西**）
        // `last_ts` = 本批记录里最新的 `ts`（**展示用**；绝不参与任何 age 判据）
        let last_ts = to_commit
            .iter()
            .map(|(_, r, _, _)| r.ts.clone())
            .max()
            .unwrap_or_default();
        for (guid, rec, _t, _f) in &to_commit {
            self.state.outbox.push(rec.clone());
            committed.push((guid.clone(), rec.rev));
            st.notes += 1;
        }

        // ---- 段滚动：冻结 → PUT → 清 outbox（§4.4 首同步三条规则）
        //
        // **段号单调、不复用**（INV8）：起点 = max(云端本机 `state.json`.last_seq,
        // 本地已封存的最高段号) + 1。
        //   - `device_state.last_seq`：相位 A 从**云端本机 `state.json`** 采纳（权威）；
        //   - `state.device_last_seq`：**本地落盘**的已封存最高段号（崩溃后仍在）。
        // 两者取大 ⇒ 无论云端状态还是本地状态缺失，都**不会覆盖写**已存在的段。
        let start_seq = self
            .device_state
            .last_seq
            .max(self.state.device_last_seq)
            + 1;
        let segs = self.state.outbox.seal_with_seq(start_seq)?;
        // **冻结后、PUT 前落盘**（§4.4 崩溃点③）：把「段号 + 确切字节」写进本地状态
        // ⇒ 进程被杀时 `recover_frozen` 能**同 seq 同字节重放**（覆盖写无害）。
        // 不落盘 ⇒ 段号与字节一起丢失 ⇒ 下轮铸新段并**覆盖写**已存在的段（历史丢失）。
        if !segs.is_empty() {
            self.persist_state()?;
        }
        for seg in &segs {
            st.requests += 1;
            st.bytes += seg.bytes.len() as u64;
            self.put_segment(&seg).await?;
        }
        // ---- 最后写 state.json（INV1：它指向的段必须已经存在）
        if !segs.is_empty() {
            self.device_state.last_seq = segs.last().map(|s| s.seq).unwrap_or(self.device_state.last_seq);
            // `last_ts` = 本机最后提交的记录时间（**展示用**，绝不参与任何 age 判据）
            if !last_ts.is_empty() {
                self.device_state.last_ts = last_ts;
            }
            st.requests += 1;
            self.put_device_state().await?;
            // **回写本地已封存的最高段号**（本地落盘）⇒ 下轮段号继续往上走，
            // 即使云端 `state.json` 暂时读不到也不会复用段号（INV8）。
            self.state.device_last_seq = self.state.device_last_seq.max(self.device_state.last_seq);
            // 段已确认 ⇒ 清 outbox 的已冻结条目
            self.state.outbox.frozen.clear();
        }

        // ---- **回写 base**（§4.4：相位 C 铸版成功后的回写）
        //
        // 回写两样，缺一不可：
        // 1. `base_rev` / `base_tree`（§5.5 的本地侧）—— 铸版成功后本地规范状态就是
        //    「刚铸出去的那一版」；不写 ⇒ 下一次同步仍然「本地脏」⇒ **每次同步都重铸一版**
        //    （rev 无限增长 + 对象无限增长）。
        // 2. **基点状态**（`base_notes`）—— 重算的起点（§5.4）。不写 ⇒ 下一次重算要
        //    重新折叠同一条记录，而折叠需要重新解析 tree 对象（多一次 GET；解析不到时
        //    退化成空树 ⇒ 判定失准）。
        for (guid, rec, tree, files) in &to_commit {
            if let Some(t) = tree {
                // **把刚铸出去的那一版落回本地**（INV3 的另一半）。
                // rebase 的 `merged` 含冲突副本（新路径）与对方正文；不落盘 ⇒ 本地仍是
                // 旧内容而基线已是新树 ⇒ 下一轮 `is_dirty()` 判脏 ⇒ 无限重铸。
                // 用 `apply_note`（而非 `write_local_note`）：它还会删掉不在规范树里的
                // 旧文件，保证「本地 == 刚铸出去的这一版」。
                self.lib.apply_note(guid, t, files, None)?;
                self.writeback_commit(guid, rec.rev, t, &rec.title, &rec.parent, &rec.tags);
            } else {
                // **del 记录的回写**（P0-A）：没有 tree ⇒ 走墓碑回写，不得静默跳过
                self.writeback_del_commit(guid, rec.rev);
            }
        }
        // ③ 本机水位推进到已提交段号 —— **本机自己写的记录不必再从云端拉一遍**
        //    （否则每次同步都要重下自己的段 ⇒ 稳态请求数从 1+N 涨到 1+N+1）。
        if !segs.is_empty() {
            let last = self.device_state.last_seq;
            self.state.advance_watermark(&self.cfg.device, last);
        }

        Ok((st, committed))
    }

    /// **铸版成功后的 base 回写**（§4.4 / §5.5）。
    ///
    /// `base_rev` = 铸出的 rev；`base_tree` = 提交的那棵树的 hash；
    /// **基点状态**同步推进（重算起点 ⇒ 下次不必重解析 tree）。
    fn writeback_commit(
        &mut self,
        guid: &str,
        rev: u64,
        tree: &Tree,
        title: &Option<String>,
        parent: &Option<String>,
        tags: &Option<Vec<String>>,
    ) {
        let mut nb = self.state.note_base(guid);
        nb.base_rev = rev;
        nb.base_tree = Some(tree.hash());
        nb.known_max_rev = nb.known_max_rev.max(rev);
        nb.dirty = false;
        // D5：把元数据基线对齐到**刚铸出去的本地值**。不写 ⇒ 下一轮 is_dirty 仍
        // 认为「本地 title != 基线」⇒ 改名/移动会每轮重铸（rev 无限增长）。
        nb.base_title = title.clone();
        nb.base_parent = parent.clone();
        // 标签同源（已实现本地存储 ⇒ 基线就是刚铸出去的那一组，不再"只在缺失时补"）
        nb.base_tags = norm_tags(tags);
        self.state.notes.insert(guid.to_string(), nb);
        // 基点状态：只在 rev 前进时推进（**不得回退**）
        let mut st = self.state.base_note(guid);
        if rev > st.rev {
            st.rev = rev;
            st.tree = Some(tree.clone());
            st.deleted = false;
            // **元数据必须跟着这一版走**（D5 下行修复的连带项）：`base_notes` 是
            // `recompute()` 的**起点**，旧实现只在 `is_none()` 时才写 ⇒ 首版发布时
            // title 已落定，之后改名/移动永远写不进去 ⇒ 下一轮 `recompute` 在没有
            // 新记录时返回**旧标题**，相位 B 把「自己刚铸的新标题」当成要覆盖的旧值，
            // 反过来把本地改名搬回去（2026-11-22 三客户端实测：A 改名后自己又退回旧目录）。
            if title.is_some() {
                st.title = title.clone();
            }
            if parent.is_some() {
                st.parent = parent.clone();
            }
            // 标签也必须跟着这一版走（标签双向同步）：基点里的 tags 是 `recompute()`
            // 的起点，只在 `is_none()` 时补 ⇒ 用户清空标签后基点仍留着旧标签，
            // 下一轮相位 B 把「自己刚铸的空标签」当旧值，反手把标签写回本地。
            st.tags = norm_tags(tags);
            self.state.base_notes.insert(guid.to_string(), st);
        }
    }

    /// **本地墓碑上行**（P0-A：本地删除的 `op:del` 必须与 `op:put` 走同一 outbox/段/state
    /// 通道 —— 定稿 §4.4 H5；本地删除先进回收站，云端立刻出墓碑）。
    ///
    /// 三条分支：
    /// 1. **云端已是墓碑** ⇒ 本地回收站只是跟随者（别的设备删的 / 自己上一轮已铸），
    ///    只把本地基线对齐到云端 rev，不重复铸版（幂等）；
    /// 2. **云端从没见过这篇**（base 与规范 rev 全为 0）⇒ 无处可删，跳过；
    /// 3. 其余 ⇒ 铸 `op:del`，rev = `max(规范 rev, base_rev, known_max_rev, 墓碑 rev) + 1`
    ///    （铸版前置 PRE：必须严格大于云端已知的任何 rev）。
    ///
    /// base 回写（`base_rev` / 墓碑 / 基点状态）在**段封存成功之后**统一做
    /// （见 `phase_c` 末尾的 del 分支）⇒ 上传失败时本方法不留下任何半成品状态。
    fn plan_tombstone_commit(
        &mut self,
        note: &LocalNote,
        to_commit: &mut Vec<(String, LogRecord, Option<Tree>, HashMap<String, Vec<u8>>)>,
    ) -> Result<(), String> {
        let nb = self.state.note_base(&note.guid);
        let canonical = self
            .state
            .recompute(&note.guid, &mut |id: &str| self.tree_cache.get(id).cloned());
        // ⓪ **远端在墓碑之后又前进了**（别的设备复活/改动了这篇）⇒ 本机的删除意图
        // 已经铸过并被覆盖，**不得再次铸 del**（否则删除-复活在两台设备间无限乒乓，
        // 每轮 rev+1）。本地回收站墓碑保持原样，用户仍可手动恢复。
        let tomb = self.state.tombstones.get(&note.guid).copied();
        if let Some(t) = tomb {
            if canonical.rev > t {
                let mut nb2 = nb.clone();
                nb2.deleted = true;
                nb2.base_rev = nb2.base_rev.max(canonical.rev);
                nb2.known_max_rev = nb2.known_max_rev.max(canonical.rev);
                self.state.notes.insert(note.guid.clone(), nb2);
                return Ok(());
            }
        }
        // ① 云端已是墓碑 ⇒ 对齐即可（含「自己上一轮已铸、折叠回来的情形」）
        if canonical.deleted {
            let mut nb2 = nb.clone();
            nb2.deleted = true;
            nb2.base_rev = nb2.base_rev.max(canonical.rev);
            nb2.known_max_rev = nb2.known_max_rev.max(canonical.rev);
            self.state.notes.insert(note.guid.clone(), nb2);
            return Ok(());
        }
        // ② 云端从没见过这篇 ⇒ 无处可删
        if nb.base_rev == 0 && canonical.rev == 0 && nb.known_max_rev == 0 {
            return Ok(());
        }
        // ③ 铸 op:del：rev 必须严格大于云端任何已知 rev（PRE(c)）
        let rev = canonical
            .rev
            .max(nb.base_rev)
            .max(nb.known_max_rev)
            .max(tomb.unwrap_or(0))
            + 1;
        let rec = make_del(&note.guid, rev, &self.cfg.device);
        to_commit.push((note.guid.clone(), rec, None, HashMap::new()));
        Ok(())
    }

    /// **本地删除铸版成功后的 base 回写**（与 [`Self::writeback_commit`] 配对）。
    ///
    /// `base_rev` 推进到墓碑 rev、`deleted` 置真、**云端墓碑登记**（INV14：永不剪除）、
    /// 基点状态同步推进（重算起点 = 墓碑状态）。
    fn writeback_del_commit(&mut self, guid: &str, rev: u64) {
        let mut nb = self.state.note_base(guid);
        nb.base_rev = rev;
        // **保留 `base_tree`（删除前的存活树）**：用户若从回收站恢复这篇，判定表
        // 第 8 行要靠「本地树 vs 存活基线」判脏 ⇒ 复活铸版。清掉 ⇒ 恢复后的篇
        // 判不出脏 ⇒ 永远不再上行。
        nb.deleted = true;
        nb.dirty = false;
        nb.known_max_rev = nb.known_max_rev.max(rev);
        self.state.notes.insert(guid.to_string(), nb);
        let e = self.state.tombstones.entry(guid.to_string()).or_insert(rev);
        if rev > *e {
            *e = rev;
        }
        let mut st = self.state.base_note(guid);
        if rev > st.rev {
            st.rev = rev;
            st.deleted = true;
            st.tree = None;
            self.state.base_notes.insert(guid.to_string(), st);
        }
    }

    /// **第 5 行：三方 rebase**（§5.5.1）
    ///
    /// base = 本地 `base_tree`，ours = 本地待铸版内容 `L`，theirs = 远端规范状态 `R_state`。
    fn plan_rebase_commit(
        &mut self,
        note: &LocalNote,
        canonical: &NoteState,
        canonical_tree_hash: &str,
        to_commit: &mut Vec<(String, LogRecord, Option<Tree>, HashMap<String, Vec<u8>>)>,
        _st: &mut PhaseStats,
    ) -> Result<(), String> {
        let nb = self.state.note_base(&note.guid);
        // **base = 双方共同祖先 = 折叠前的本地基点树**（定稿 §5.5.1）。
        // 不能取 `base_notes`（fold 后已是远端规范）⇒ base == theirs ⇒ 远端改动会被
        // 当成「base 本来如此」**静默吸收**（2026-11-22 实测：A/B 同改一篇，B rebase 后
        // 三台只剩 B 的版本，A 的正文既没合并也没留冲突副本，直接丢失）。
        let base_tree = self
            .pre_fold_base_trees
            .get(&note.guid)
            .cloned()
            .unwrap_or_else(Tree::empty);
        let theirs = canonical.tree.clone().unwrap_or_else(Tree::empty);
        let ours = note.tree.clone().unwrap_or_else(Tree::empty);
        // 三方合并：冲突处远端为规范值，本地取值落冲突副本
        let (merged, conflicts) = rebase(&base_tree, &ours, &theirs, &self.cfg.device);
        // 若合并结果与远端完全相同 ⇒ 本地改动全被远端覆盖 ⇒ **不铸版**，直接快进对齐
        if merged.hash() == theirs.hash() {
            let mut nb2 = nb.clone();
            nb2.base_rev = canonical.rev;
            nb2.base_tree = Some(canonical_tree_hash.to_string());
            nb2.dirty = false;
            // D5：此路径不铸版 ⇒ 不会走 writeback_commit，基线须在此对齐本地值
            nb2.base_title = note.title.clone();
            nb2.base_parent = note.parent.clone();
            self.state.notes.insert(note.guid.clone(), nb2);
            return Ok(());
        }
        let rev = canonical.rev + 1;
        let mut nb2 = nb.clone();
        nb2.known_max_rev = rev;
        nb2.dirty = false;
        self.state.notes.insert(note.guid.clone(), nb2);
        let rec = self.make_put_record(
            &note.guid,
            rev,
            canonical.rev,
            &merged.id(),
            canonical_tree_hash,
            note,
            note_size(note),
        );
        // rebase **吸收**的冲突摘要写进新记录的 `conflicts[]`（§5.5.1 第 4 步）
        let mut rec = rec;
        if !conflicts.is_empty() {
            rec.conflicts = conflicts
                .into_iter()
                .map(|(kind, path, copy)| crate::objstore::canonical::ConflictNote {
                    kind,
                    device: self.cfg.device.clone(),
                    fields: None,
                    path: Some(path),
                    copy: Some(copy),
                })
                .collect();
        }
        // **上传 / 落盘字节表必须按内容 hash 匹配**，绝不按路径硬塞：
        // `merged` 里冲突副本换了路径（`note.md (冲突 …)`），对方正文的路径也可能
        // 与本地同名但内容不同。盲按路径取 ⇒ 副本取不到字节（传不上去，换台设备就丢），
        // 或把本地内容写到对方的 blob key 下（内容寻址被污染）。
        // 本地没有的字节（对方正文）由相位 C 按 hash 从云端补。
        let mut by_hash: HashMap<String, Vec<u8>> = HashMap::new();
        for data in note.files.values() {
            by_hash.insert(blob_id(data), data.clone());
        }
        let mut files: HashMap<String, Vec<u8>> = HashMap::new();
        for f in &merged.files {
            if let Some(data) = by_hash.get(&f.h) {
                files.insert(f.p.clone(), data.clone());
            }
        }
        to_commit.push((note.guid.clone(), rec, Some(merged), files));
        Ok(())
    }

    /// 构造一条 put 记录（**只有提交方能铸 rev**，§3.2）
    ///
    /// ⚠️ **两种 hash 形态不可混用**：
    /// - `tree_id` = **tree 对象 id**（`{hh}/{hash}`）—— 记录里 `tree` 字段存的是它，
    ///   折叠方靠它 `GET trees/{hh}/{hash}` 取树；
    /// - `base_tree_hash` = **裸 hash**（无 `{hh}/` 前缀）—— 记录里 `base_tree` 字段存的是它，
    ///   §5.3 的基线漂移分支拿它与 `state.state_hash()` 比较。
    fn make_put_record(
        &self,
        guid: &str,
        rev: u64,
        prev_rev: u64,
        tree_id: &str,
        base_tree_hash: &str,
        note: &LocalNote,
        size: u64,
    ) -> LogRecord {
        let mut r = put_record(
            guid,
            rev,
            &self.cfg.device,
            Some(tree_id),
            Some(base_tree_hash),
        );
        r.prev_rev = Some(prev_rev);
        // **元数据进日志**（§3.2）：`size` / `title` / `parent` / `tags` 一并写进记录 ⇒
        // 「改名 / 移动目录 / 改标签 = **零对象上传**」（只多一条日志记录，blob/tree 都不动）。
        r.size = Some(size);
        r.title = note.title.clone();
        r.parent = note.parent.clone();
        // 本地标签是**权威值**（清单 `note_tag`）⇒ 直接进记录；空集合写 `None`
        // （= 这一版没有标签），与云端 `tags: None` 同义，不写空数组。
        r.tags = norm_tags(&note.tags);
        r
    }

    /// **本地是否脏**（§5.5 3′ 的指纹机制 / S3 / F3 / G3）
    ///
    /// 判据实体在自由函数 [`note_is_dirty`]（历史版本恢复也要用**同一个**判据，
    /// 见定稿 §5.8 前置①的实现注：不得改读 `note.dirty_*` 标志）。
    fn is_dirty(&self, _guid: &str, note: &LocalNote, nb: &NoteBase) -> Result<bool, String> {
        Ok(note_is_dirty(note, nb))
    }

    // ------------------------------------------------------------ 整体流程

    /// **一次完整同步**（A → B → C，顺序不可反）
    pub async fn sync(&mut self) -> Result<ObjSyncReport, String> {
        let mut report = ObjSyncReport::default();
        // 本轮同步重新捕获旧基点树（必须在任何 apply_snapshot / fold 之前）
        self.pre_fold_base_trees.clear();
        self.pre_fold_base_trees_captured = false;

        // **崩溃恢复**（§4.4 崩溃点③④）：先把「已冻结未确认」的段按**原 seq、原字节**
        // 重放，再进相位 A。否则相位 C 会用同一个段号铸**新内容** ⇒ **覆盖写**
        // 已存在的段 ⇒ 日志历史被抹掉（INV8 被违反）。
        self.recover_frozen(&mut report.recovered).await?;

        // 相位 A：元数据下行
        report.phase_a = self.phase_a().await?;
        // 折叠（消费到的记录 ⇒ 规范状态）
        self.fold_consumed().await?;

        // 相位 B：内容下行
        report.phase_b = self.phase_b().await?;

        // 相位 C：上行提交
        let (c, committed) = self.phase_c().await?;
        report.phase_c = c;
        report.committed = committed;

        report.outcome = if !report.committed.is_empty() {
            SyncOutcome::Committed {
                notes: report.committed.len(),
            }
        } else if report.phase_a.requests <= 2 && report.phase_b.notes == 0 {
            SyncOutcome::NoChange
        } else {
            SyncOutcome::MetadataOnly
        };
        report.alarms = self.take_alarms();
        self.state.sync_count += 1;
        Ok(report)
    }

    // ------------------------------------------------------------ 云端访问

    /// **List `devices/` 一级前缀**（§4.1 第 2 步）
    pub async fn list_devices(&self) -> Result<Vec<String>, String> {
        let keys = self.store.list_keys(&self.prefix.devices_prefix()).await?;
        let mut out: BTreeSet<String> = BTreeSet::new();
        for k in keys {
            let rest = k
                .strip_prefix(&self.prefix.devices_prefix())
                .unwrap_or_default();
            let dev = rest.split('/').next().unwrap_or_default();
            if !dev.is_empty() {
                out.insert(dev.to_string());
            }
        }
        Ok(out.into_iter().collect())
    }

    /// **GET `devices/{dev}/state.json`**
    pub async fn get_device_state(&self, dev: &str) -> Result<Option<DeviceState>, String> {
        let key = self.prefix.device_state(dev);
        match self.store.get(&key).await {
            Ok(b) => Ok(Some(DeviceState::parse(&b)?)),
            Err(e) if e.contains("SYNC_NOT_FOUND") => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// **PUT `devices/{dev}/state.json`**（**提交的最后一步**）
    pub async fn put_device_state(&mut self) -> Result<(), String> {
        let key = self.prefix.device_state(&self.cfg.device);
        let bytes = self.device_state.canonical_bytes();
        self.store.put_bytes(&key, &bytes, &[]).await?;
        Ok(())
    }

    /// **GET `devices/{dev}/log/{seq}.jsonl`**
    pub async fn get_segment(&self, dev: &str, seq: u64) -> Result<Option<Vec<u8>>, String> {
        let key = self.prefix.device_log(dev, seq);
        match self.store.get(&key).await {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.contains("SYNC_NOT_FOUND") => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// **PUT `devices/{dev}/log/{seq}.jsonl`**（整段一次写完，字节冻结）
    pub async fn put_segment(&self, seg: &Segment) -> Result<(), String> {
        let key = self.prefix.device_log(&self.cfg.device, seg.seq);
        self.store.put_bytes(&key, &seg.bytes, &[]).await?;
        Ok(())
    }

    /// **GET `snapshot/latest.json`** ⇒ `(key, snapshot)`
    pub async fn get_latest_snapshot(&self) -> Result<Option<(String, Snapshot)>, String> {
        let key = self.prefix.snapshot_latest();
        let raw = match self.store.get(&key).await {
            Ok(b) => b,
            Err(e) if e.contains("SYNC_NOT_FOUND") => return Ok(None),
            Err(e) => return Err(e),
        };
        #[derive(Deserialize)]
        struct Latest {
            hash: String,
        }
        let l: Latest = serde_json::from_slice(&raw)
            .map_err(|e| format!("OBJ_SNAPSHOT_PARSE: 解析 latest.json 失败: {e}"))?;
        match self.get_snapshot(&l.hash).await? {
            Some(s) => Ok(Some((l.hash, s))),
            None => {
                // 指针悬空（I1）：回落 List 重选 + 告警
                self.get_snapshot_fallback().await
            }
        }
    }

    /// **List `snapshot/` 重选**（§4.3 分支②③）
    pub async fn get_snapshot_fallback(&self) -> Result<Option<(String, Snapshot)>, String> {
        let entries = self.store.list_objects(&self.prefix.snapshot_prefix()).await?;
        let mut cands = Vec::new();
        for e in entries {
            let Some(hash) = e.key.rsplit('/').next() else {
                continue;
            };
            if hash == "latest.json" {
                continue;
            }
            let Some(s) = self.get_snapshot(hash).await? else {
                continue;
            };
            cands.push(crate::objstore::snapshot::SnapshotCandidate {
                key: hash.to_string(),
                coverage: s.coverage.clone(),
                last_modified: e.last_modified.clone(),
            });
        }
        let Some(sel) = crate::objstore::snapshot::select_snapshot(&cands) else {
            return Ok(None);
        };
        let Some(s) = self.get_snapshot(&sel.key).await? else {
            return Ok(None);
        };
        Ok(Some((sel.key, s)))
    }

    /// **GET `snapshot/{hash}.json`**
    pub async fn get_snapshot(&self, hash: &str) -> Result<Option<Snapshot>, String> {
        let key = self.prefix.snapshot(hash);
        match self.store.get(&key).await {
            Ok(b) => Ok(Some(Snapshot::parse(&b)?)),
            Err(e) if e.contains("SYNC_NOT_FOUND") => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// **冷启动**（§4.3 三个分支）
    ///
    /// ① 快照在 ⇒ 折叠快照 + 拉水位之后的尾巴；
    /// ② 无快照 ⇒ **全量重放兜底**（§8.5「从各设备最老段全量重放」）；
    ///
    /// **断言 32 修复（2026-12-02）**：此前无快照时静默 `Ok(())`，快照尾巴缺段时
    /// `break` 跳过且照推水位 —— 段链断裂的云端会得到「0 篇」的假成功（V3.11 真机
    /// 事故：云端段 1 被外部清理后，冷启动静默返回空）。现在任何缺段 / 解析失败都
    /// **Err**（INV1 被违反，绝不静默跳段）；云端确无设备段 ⇒ 空状态成功（合法冷启动）。
    ///
    /// 冷启动拿的是**元数据**，不是内容；**只增不删**（INV11）。
    pub async fn cold_start(&mut self) -> Result<(), String> {
        match self.get_latest_snapshot().await? {
            Some((_key, snap)) => {
                // 先捕获旧基点树（快照可能覆盖 base_notes；旧树才是 rebase 的共同祖先）
                self.capture_pre_fold_base_trees();
                // 快照折叠进本地状态（只增不删，逐篇 rev 不得回退）
                self.state.apply_snapshot(&snap);
                // 水位 = 快照覆盖向量（§4.3）
                for (dev, seq) in &snap.coverage {
                    self.state.advance_watermark(dev, *seq);
                }
                // 拉各设备水位之后的尾巴
                let devices = self.list_devices().await?;
                for dev in devices {
                    let Some(ds) = self.get_device_state(&dev).await? else {
                        continue;
                    };
                    let wm = self.state.watermark.get(&dev).copied().unwrap_or(0);
                    if ds.last_seq <= wm {
                        continue;
                    }
                    let mut recs = Vec::new();
                    for seq in (wm + 1)..=ds.last_seq {
                        // 中间缺段 ⇒ **Err**：快照只覆盖到 wm，wm 之后的段必须完整在场；
                        // break + 照推水位 = 永久跳过这些记录（旧实现的静默丢数据点）。
                        let bytes = self.get_segment(&dev, seq).await?.ok_or_else(|| {
                            format!(
                                "OBJ_LOG_SEGMENT_MISSING: 冷启动拉取设备 {dev} 的段 {seq} 失败\
                                 （快照覆盖到 {wm}，之后段链断裂，INV1 被违反）——\
                                 拒绝静默返回空，请检查云端 objects 是否被外部清理"
                            )
                        })?;
                        let rs = crate::objstore::record::Segment::parse(seq, &bytes)
                            .map_err(|e| format!("OBJ_LOG_PARSE: 设备 {dev} 第 {seq} 段解析失败: {e}"))?;
                        recs.extend(rs);
                    }
                    if !recs.is_empty() {
                        let last = ds.last_seq;
                        self.state.push_mirror(&dev, last, recs);
                    }
                    self.state.advance_watermark(&dev, ds.last_seq);
                }
                Ok(())
            }
            None => self.cold_start_replay_all().await,
        }
    }

    /// **无快照冷启动兜底：全量重放**（§8.5）
    ///
    /// 从各设备段 1 起整链重放。任何一段缺失 / 解析失败 ⇒ **Err**（INV1）：
    /// 没有快照可依托时，断链意味着历史已不可恢复，必须让用户看到错误而不是空库。
    async fn cold_start_replay_all(&mut self) -> Result<(), String> {
        let devices = self.list_devices().await?;
        for dev in &devices {
            let Some(d) = self.get_device_state(dev).await? else {
                continue; // state.json 不在 ⇒ 段未提交（崩溃点③），与增量口径一致
            };
            if d.last_seq == 0 {
                continue;
            }
            let mut recs = Vec::new();
            for seq in 1..=d.last_seq {
                let bytes = self.get_segment(dev, seq).await?.ok_or_else(|| {
                    format!(
                        "OBJ_LOG_SEGMENT_MISSING: 无快照冷启动全量重放需要设备 {dev} 的段 {seq}，\
                         但云端不存在（段链断裂，INV1 被违反）——\
                         拒绝静默返回空，请检查云端 objects 是否被外部清理"
                    )
                })?;
                let rs = crate::objstore::record::Segment::parse(seq, &bytes)
                    .map_err(|e| format!("OBJ_LOG_PARSE: 设备 {dev} 第 {seq} 段解析失败: {e}"))?;
                recs.extend(rs);
            }
            if !recs.is_empty() {
                let last = d.last_seq;
                self.state.push_mirror(dev, last, recs);
            }
            self.state.advance_watermark(dev, d.last_seq);
        }
        Ok(())
    }

    /// **取 tree 对象**（带缓存）
    pub async fn fetch_tree(&mut self, tree_id: &str) -> Result<Option<Tree>, String> {
        if let Some(t) = self.tree_cache.get(tree_id) {
            return Ok(Some(t.clone()));
        }
        let key = self.prefix.tree(tree_id);
        match self.store.get(&key).await {
            Ok(b) => {
                let t = Tree::parse(&b)?;
                self.tree_cache.insert(tree_id.to_string(), t.clone());
                Ok(Some(t))
            }
            Err(e) if e.contains("SYNC_NOT_FOUND") => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// **取 blob 内容**（带缓存）
    pub async fn fetch_blob(&mut self, blob_id: &str) -> Result<Option<Vec<u8>>, String> {
        if let Some(b) = self.blob_cache.get(blob_id) {
            return Ok(Some(b.clone()));
        }
        let key = self.prefix.blob(blob_id);
        match self.store.get(&key).await {
            Ok(b) => {
                self.blob_cache.insert(blob_id.to_string(), b.clone());
                Ok(Some(b))
            }
            Err(e) if e.contains("SYNC_NOT_FOUND") => Ok(None),
            Err(e) => Err(e),
        }
    }

}

// ---------------------------------------------------------------- 工具

/// 平台标识（**只进 `state.json` 的展示字段，不进任何 key**，§3.0 原则 2）
pub fn platform_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_env = "ohos") {
        "ohos"
    } else {
        "linux"
    }
}

/// **由 [`ObjConfig`] + 密钥构造 [`S3Config`]**
pub fn s3_config(cfg: &ObjConfig, secret: &str) -> S3Config {
    S3Config {
        endpoint: cfg.endpoint.clone(),
        bucket: cfg.bucket.clone(),
        region: cfg.region.clone(),
        path_style: cfg.path_style,
        access_key: cfg.access_key_id.clone(),
        secret_key: secret.to_string(),
    }
}

/// 便捷：构造一条 put 记录（测试与 CLI 用）
pub fn make_put(guid: &str, rev: u64, device: &str, tree: &str) -> LogRecord {
    put_record(guid, rev, device, Some(tree), None)
}

/// 便捷：构造一条 del 记录
pub fn make_del(guid: &str, rev: u64, device: &str) -> LogRecord {
    crate::objstore::canonical::del_record(guid, rev, device)
}

/// 便捷：段名
pub fn segment_name(seq: u64) -> String {
    seg_name(seq)
}

/// 便捷：blob 的对象 id（内容寻址）
pub fn blob_id(bytes: &[u8]) -> String {
    content_id(&content_hash(bytes))
}

/// 便捷：tree 文件条目
pub fn tree_file(p: &str, h: &str, s: u64) -> TreeFile {
    TreeFile::new(p, h, s)
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(n: u8) -> String {
        format!("9f2c4e18-6b7a-4d31-a5e0-77c1d3b9{:04x}", n)
    }

    fn base_input() -> JudgeInput {
        JudgeInput {
            dirty: false,
            base_rev: 5,
            base_tree: Some("t1".into()),
            canonical_rev: 5,
            canonical_tree: Some("t1".into()),
            local_disk_tree: Some("t1".into()),
            has_fingerprint: true,
            remote_deleted: false,
            tombstone_rev: None,
            local_cast_rev: 5,
            local_in_group: false,
            local_resurrected: false,
        }
    }

    #[test]
    fn test_row1_fast_forward() {
        let mut i = base_input();
        i.canonical_rev = 7;
        assert_eq!(judge(&i), Decision::FastForward);
    }

    #[test]
    fn test_row2_noop() {
        assert_eq!(judge(&base_input()), Decision::NoOp);
    }

    #[test]
    fn test_row3_adopt_canonical_tree_and_no_drift_alarm() {
        // 3 与 3′ 是两行：3 是「云端补全了同 rev 组的候选」⇒ 正常路径
        let mut i = base_input();
        i.canonical_tree = Some("t2".into());
        assert_eq!(judge(&i), Decision::AdoptCanonicalTree);
    }

    #[test]
    fn test_row3prime_local_drift() {
        // 3′：规范树没变，但**本地磁盘树**变了 ⇒ 真异常
        let mut i = base_input();
        i.local_disk_tree = Some("t-local".into());
        assert_eq!(judge(&i), Decision::LocalDrift);
    }

    #[test]
    fn test_row3prime_needs_fingerprint() {
        // F3：指纹缺失的篇不参与 3′（视为未受保护）
        let mut i = base_input();
        i.local_disk_tree = Some("t-local".into());
        i.has_fingerprint = false;
        assert_eq!(judge(&i), Decision::NoOp);
    }

    #[test]
    fn test_row4_normal_commit() {
        let mut i = base_input();
        i.dirty = true;
        assert_eq!(judge(&i), Decision::CommitNormal);
    }

    #[test]
    fn test_row5_rebase() {
        let mut i = base_input();
        i.dirty = true;
        i.canonical_rev = 8;
        assert_eq!(judge(&i), Decision::CommitRebase);
    }

    #[test]
    fn test_row6_history_rewind_wins_over_everything() {
        let mut i = base_input();
        i.canonical_rev = 2;
        assert_eq!(judge(&i), Decision::HistoryRewind);
        i.dirty = true;
        assert_eq!(judge(&i), Decision::HistoryRewind);
    }

    #[test]
    fn test_row7_remote_delete() {
        let mut i = base_input();
        i.remote_deleted = true;
        i.canonical_rev = 9;
        assert_eq!(judge(&i), Decision::RemoteDelete);
    }

    #[test]
    fn test_row8_resurrect_when_dirty() {
        let mut i = base_input();
        i.remote_deleted = true;
        i.canonical_rev = 9;
        i.dirty = true;
        assert_eq!(judge(&i), Decision::Resurrect);
    }

    #[test]
    fn test_row9_parallel_commit_is_distinguished_from_row3() {
        let mut i = base_input();
        i.canonical_tree = Some("t2".into());
        i.local_cast_rev = 5;
        i.local_in_group = true;
        assert_eq!(judge(&i), Decision::ParallelCommitFold);
    }

    #[test]
    fn test_alarm_codes_match_appendix_c() {
        // 附录 C 的 10 个码，一个不多一个不少
        let all = [
            alarm::LOG_SEGMENT_MISSING,
            alarm::CLOUD_WORLD_GONE,
            alarm::HISTORY_REWIND,
            alarm::LOCAL_DRIFT,
            alarm::LATE_RECORD_OLDER_GROUP,
            alarm::LATE_RECORD_GROUP_UNAVAILABLE,
            alarm::LATE_RECORD_CANDIDATE_SET_INCOMPLETE,
            alarm::LATE_RECORD_PRESERVED,
            alarm::LATE_RECORD_SWAP,
            alarm::SNAPSHOT_POINTER_DANGLING,
        ];
        assert_eq!(all.len(), 10);
        let mut sorted = all.to_vec();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), 10, "告警码不得重复");
    }

    #[test]
    fn test_canonical_order_ignores_ts() {
        // INV13：ts 绝不参与裁决
        let mut a = make_put("g", 3, &dev(1), "t1");
        let mut b = make_put("g", 3, &dev(2), "t2");
        a.ts = "2020-01-01T00:00:00Z".into();
        b.ts = "2030-01-01T00:00:00Z".into();
        let (ka, kb) = (a.canonical_key(), b.canonical_key());
        assert_eq!(ka.0, kb.0);
        assert!(ka.1 < kb.1, "同 rev 按 device 原始字节序");
    }

    #[test]
    fn test_merge_absorbs_duplicate_record() {
        // INV12 幂等：同一逻辑记录吸收
        let r = make_put("g", 1, &dev(1), "t1");
        let st1 = crate::objstore::canonical::fold(&[r.clone()], "g", &mut |_| None);
        let mut r2 = r.clone();
        r2.ts = "2026-11-09T00:00:00Z".into();
        let st2 = crate::objstore::canonical::fold(&[r, r2], "g", &mut |_| None);
        assert_eq!(st1.state_hash(), st2.state_hash());
    }

    #[test]
    fn test_del_then_put_same_group_keeps_content() {
        // §5.3：同 rev 组内既有 del 又有 put ⇒ 内容存活 + 删除意图进派生视图
        let p = make_put("g", 4, &dev(1), "t1");
        let d = make_del("g", 4, &dev(2));
        let st = crate::objstore::canonical::fold(&[p, d], "g", &mut |_| None);
        assert!(!st.deleted, "内容必须存活");
        assert!(st
            .conflicts
            .iter()
            .any(|c| c.kind == "delete_intent"), "删除意图进派生视图");
    }

    // ================================================== 段号单调（INV8）回归

    /// **替身库**（只提供笔记列表；其余接口是空实现 —— 本组测试只关心日志段）
    struct MockLib {
        notes: std::sync::Mutex<Vec<LocalNote>>,
    }

    impl MockLib {
        fn new(notes: Vec<LocalNote>) -> Self {
            Self {
                notes: std::sync::Mutex::new(notes),
            }
        }
    }

    impl LocalLibrary for MockLib {
        fn list_notes(&self) -> Result<Vec<LocalNote>, String> {
            Ok(self.notes.lock().unwrap().clone())
        }
        fn apply_note(
            &self,
            _guid: &str,
            _tree: &Tree,
            _blobs: &HashMap<String, Vec<u8>>,
            _meta: Option<&SnapshotNote>,
        ) -> Result<(), String> {
            Ok(())
        }
        fn delete_note(&self, _guid: &str) -> Result<(), String> {
            Ok(())
        }
        fn write_local_note(&self, _note: &LocalNote) -> Result<(), String> {
            Ok(())
        }
    }

    fn seg_cfg() -> ObjConfig {
        ObjConfig {
            endpoint: "https://oss-cn-beijing.aliyuncs.com".into(),
            bucket: "b".into(),
            region: "oss-cn-beijing".into(),
            path_style: false,
            access_key_id: "ak".into(),
            user: "acme".into(),
            lib: "9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a204".into(),
            device: "11111111-2222-4333-8444-555555555555".into(),
            device_name: "测试机".into(),
        }
    }

    /// 造一篇只有 `note.md` 的本地笔记
    fn mk_note(guid: &str, body: &str) -> LocalNote {
        let mut files = HashMap::new();
        files.insert("note.md".to_string(), body.as_bytes().to_vec());
        let tree = Tree::new(vec![TreeFile::new(
            "note.md",
            &content_hash(body.as_bytes()),
            body.len() as u64,
        )]);
        LocalNote {
            guid: guid.into(),
            title: Some("标题".into()),
            parent: None,
            tags: None,
            tree: Some(tree),
            files,
            deleted: false,
        }
    }

    /// 造一个「本地已改、基线是另一棵树」的状态 ⇒ 判定表第 4 行（正常上行）
    fn dirty_state(guid: &str, body: &str) -> LocalState {
        let cfg = seg_cfg();
        let mut st = LocalState::new(&cfg.user, &cfg.lib, &cfg.device);
        let note = mk_note(guid, body);
        let new_tree = note.tree.clone().unwrap();
        // 基线树 = 一个**内容不同**的旧树 ⇒ 本地磁盘树 ≠ 基线 ⇒ 脏
        let old_tree = Tree::new(vec![TreeFile::new("note.md", &"0".repeat(64), 1)]);
        let mut bs = NoteState::empty();
        bs.rev = 1;
        bs.tree = Some(old_tree.clone());
        bs.title = Some("标题".into());
        st.base_notes.insert(guid.to_string(), bs);
        st.notes.insert(
            guid.to_string(),
            NoteBase {
                base_rev: 1,
                base_tree: Some(old_tree.hash()),
                dirty: true,
                deleted: false,
                known_max_rev: 1,
                local_tree: Some(new_tree.hash()),
                ..Default::default()
            },
        );
        st
    }

    /// **回归：段号必须单调，绝不覆盖写已存在的段**（INV8）。
    ///
    /// 曾经的缺陷：引擎**从不采纳**云端 `state.json` 的 `last_seq` ⇒ 相位 C 每次
    /// 都从**段 1** 开始 ⇒ **覆盖写** `00000001.jsonl` ⇒ 日志历史（rev=1/2 的记录）
    /// 被抹掉（实测：云端只剩 1 个段、1 条记录）。
    #[tokio::test]
    async fn test_segment_seq_is_monotonic_and_never_overwrites() {
        let store = crate::store::MemStore::new();
        let lib = MockLib::new(vec![mk_note("g1", "第一版")]);
        let guid = "g1";
        let cfg = seg_cfg();
        let prefix = cfg.prefix().unwrap();

        // ---- 第一次提交 ⇒ 段 1
        let st1 = dirty_state(guid, "第一版");
        let mut e1 = ObjSyncEngine::new(&store, cfg.clone(), st1, &lib, None).unwrap();
        let (_s, committed) = e1.phase_c().await.unwrap();
        assert_eq!(committed.len(), 1, "首次提交应铸 1 篇");
        let seg1_key = prefix.device_log(&cfg.device, 1);
        let seg1_bytes = store.get(&seg1_key).await.unwrap();
        assert!(!seg1_bytes.is_empty(), "段 1 必须存在");

        // ---- 第二次提交（**新引擎 = 新进程**）：本地状态里没有云端水位，
        //      只有云端 `state.json` 知道 ⇒ 段号必须是 **2**，绝不是 1。
        let st2 = dirty_state(guid, "第一版");
        let mut e2 = ObjSyncEngine::new(&store, cfg.clone(), st2, &lib, None).unwrap();
        // 相位 A 必须采纳云端 `state.json` 的 `last_seq`（这是修复的关键）
        e2.phase_a().await.unwrap();
        assert_eq!(e2.device_state.last_seq, 1, "相位 A 必须采纳云端 last_seq");
        let (_s2, committed2) = e2.phase_c().await.unwrap();
        assert_eq!(committed2.len(), 1, "第二次提交应铸 1 篇");
        let seg2_key = prefix.device_log(&cfg.device, 2);
        assert!(
            store.get(&seg2_key).await.is_ok(),
            "段 2 必须存在（段号单调）"
        );
        // **段 1 的字节一字未改**（覆盖写必然改字节）
        let seg1_after = store.get(&seg1_key).await.unwrap();
        assert_eq!(seg1_after, seg1_bytes, "段 1 不得被覆盖写");
        // 提交后本地也记住了最高段号 ⇒ 再来一轮也不会退回段 1
        assert_eq!(e2.state.device_last_seq, 2);
    }

    /// **回归（断言 32 / V3.11 真机事故）**：无快照冷启动对段链缺段必须 **Err**。
    ///
    /// 事故复现：云端只剩段 2（段 1 被外部清理），新设备相位 A 拉段 1 得 404 ⇒
    /// 转冷启动 ⇒ 旧实现在无快照时静默 `Ok(())` ⇒「0 篇」假成功。
    /// 变异检查：把 `cold_start_replay_all` 的 `ok_or_else` 改回 `None => continue` ⇒ 本用例必须红。
    #[tokio::test]
    async fn test_cold_start_without_snapshot_errors_on_missing_segment() {
        let store = crate::store::MemStore::new();
        let lib = MockLib::new(vec![]);
        let cfg = seg_cfg();
        let prefix = cfg.prefix().unwrap();

        // 云端：只有段 2 + state.json(last_seq=2)，段 1 缺失（事故现场）
        let r = make_put("g1", 1, &cfg.device, "t1");
        let seg2 = crate::objstore::record::Segment::freeze(2, &[r]).unwrap();
        store
            .put_bytes(&prefix.device_log(&cfg.device, 2), &seg2.bytes, &[])
            .await
            .unwrap();
        let mut ds = crate::objstore::state::DeviceState::new(&cfg.device, "测试机", "macos");
        ds.last_seq = 2;
        store
            .put_bytes(&prefix.device_state(&cfg.device), &serde_json::to_vec(&ds).unwrap(), &[])
            .await
            .unwrap();

        // 新设备（空本地状态）⇒ 相位 A 缺段 ⇒ 冷启动 ⇒ 必须报错，不得静默空成功
        let st = crate::objstore::state::LocalState::new(&cfg.user, &cfg.lib, &cfg.device);
        let mut e = ObjSyncEngine::new(&store, cfg.clone(), st, &lib, None).unwrap();
        let err = e.phase_a().await.unwrap_err();
        assert!(
            err.contains("OBJ_LOG_SEGMENT_MISSING"),
            "缺段必须显式报错，实际: {err}"
        );
        assert_eq!(
            e.state.watermark.get(&cfg.device).copied().unwrap_or(0),
            0,
            "报错路径不得推进水位（推进 = 永久跳过缺失记录）"
        );
    }

    /// **回归（断言 32 正例）**：无快照 + 完整段链 ⇒ 全量重放成功，水位与镜像就位。
    #[tokio::test]
    async fn test_cold_start_without_snapshot_replays_full_chain() {
        let store = crate::store::MemStore::new();
        let lib = MockLib::new(vec![]);
        let cfg = seg_cfg();
        let prefix = cfg.prefix().unwrap();

        // 云端：段 1 + 段 2 完整在场 + state.json(last_seq=2)，无任何快照
        let seg1 = crate::objstore::record::Segment::freeze(
            1,
            &[make_put("g1", 1, &cfg.device, "t1")],
        )
        .unwrap();
        let seg2 = crate::objstore::record::Segment::freeze(
            2,
            &[make_put("g1", 2, &cfg.device, "t2")],
        )
        .unwrap();
        store
            .put_bytes(&prefix.device_log(&cfg.device, 1), &seg1.bytes, &[])
            .await
            .unwrap();
        store
            .put_bytes(&prefix.device_log(&cfg.device, 2), &seg2.bytes, &[])
            .await
            .unwrap();
        let mut ds = crate::objstore::state::DeviceState::new(&cfg.device, "测试机", "macos");
        ds.last_seq = 2;
        store
            .put_bytes(&prefix.device_state(&cfg.device), &serde_json::to_vec(&ds).unwrap(), &[])
            .await
            .unwrap();

        let st = crate::objstore::state::LocalState::new(&cfg.user, &cfg.lib, &cfg.device);
        let mut e = ObjSyncEngine::new(&store, cfg.clone(), st, &lib, None).unwrap();
        e.phase_a().await.unwrap();
        assert_eq!(
            e.state.watermark.get(&cfg.device).copied().unwrap_or(0),
            2,
            "全量重放后水位 = last_seq"
        );
        assert_eq!(
            e.state.mirror_of(&cfg.device).len(),
            2,
            "两条记录都应进镜像（供 fold_consumed 折叠）"
        );
    }

    /// **回归：崩溃恢复必须「同 seq 同字节」重放**（§4.4 崩溃点③）。
    ///
    /// 场景：段 2 已冻结（字节在 `outbox.frozen`）但**还没 PUT** 进程就被杀 ⇒
    /// 云端没有段 2、`state.json` 仍指 last_seq=1 ⇒ 恢复时必须用**同一个 seq、
    /// 同一份字节**补上（覆盖写无害），而不是铸一个**新段 2**（那会覆盖历史）。
    #[tokio::test]
    async fn test_recover_frozen_replays_same_seq_same_bytes() {
        let store = crate::store::MemStore::new();
        let lib = MockLib::new(vec![mk_note("g1", "第一版")]);
        let guid = "g1";
        let cfg = seg_cfg();
        let prefix = cfg.prefix().unwrap();

        // 云端已有段 1 与 `state.json`(last_seq=1)
        let st1 = dirty_state(guid, "第一版");
        let mut e1 = ObjSyncEngine::new(&store, cfg.clone(), st1, &lib, None).unwrap();
        let (_s, committed) = e1.phase_c().await.unwrap();
        assert_eq!(committed.len(), 1);
        let seg1 = store.get(&prefix.device_log(&cfg.device, 1)).await.unwrap();

        // 模拟崩溃：段 2 已冻结但没 PUT
        let mut st2 = dirty_state(guid, "第一版");
        st2.outbox.frozen.push(crate::objstore::record::OutboxEntry {
            seq: 2,
            bytes: b"{\"frozen\":true}\n".to_vec(),
            len: 16,
            sha256: "x".into(),
            count: 1,
            state: "frozen".into(),
        });
        let mut e2 = ObjSyncEngine::new(&store, cfg.clone(), st2, &lib, None).unwrap();
        let mut stats = PhaseStats::default();
        e2.recover_frozen(&mut stats).await.unwrap();

        // 段 2 被重放，字节**逐字节相同**
        let seg2 = store.get(&prefix.device_log(&cfg.device, 2)).await.unwrap();
        assert_eq!(seg2, b"{\"frozen\":true}\n".to_vec(), "必须同字节重放");
        // `state.json` 被推进到 last_seq=2
        let ds = e2.get_device_state(&cfg.device).await.unwrap().unwrap();
        assert_eq!(ds.last_seq, 2, "state.json 必须推进到 2");
        // 冻结队列已清空
        assert!(e2.state.outbox.frozen.is_empty());
        // 段 1 一字未改
        assert_eq!(store.get(&prefix.device_log(&cfg.device, 1)).await.unwrap(), seg1);
    }

    /// **回归：段号跳段必须报错，绝不静默继续**（`OBJ_LOG_SEGMENT_GAP`）。
    ///
    /// 跳段 ⇒ 中间那段没封存成功 ⇒ 重放会**静默丢记录** ⇒ 必须硬失败。
    #[tokio::test]
    async fn test_recover_frozen_rejects_gap() {
        let store = crate::store::MemStore::new();
        let lib = MockLib::new(vec![mk_note("g1", "第一版")]);
        let cfg = seg_cfg();

        let st1 = dirty_state("g1", "第一版");
        let mut e1 = ObjSyncEngine::new(&store, cfg.clone(), st1, &lib, None).unwrap();
        let (_s, _c) = e1.phase_c().await.unwrap();

        // 冻结段 3（**缺 2**）
        let mut st2 = dirty_state("g1", "第一版");
        st2.outbox.frozen.push(crate::objstore::record::OutboxEntry {
            seq: 3,
            bytes: b"{\"gap\":true}\n".to_vec(),
            len: 13,
            sha256: "y".into(),
            count: 1,
            state: "frozen".into(),
        });
        let mut e2 = ObjSyncEngine::new(&store, cfg.clone(), st2, &lib, None).unwrap();
        let mut stats = PhaseStats::default();
        let err = e2
            .recover_frozen(&mut stats)
            .await
            .expect_err("跳段必须硬失败");
        assert!(err.contains("OBJ_LOG_SEGMENT_GAP"), "{err}");
    }

    // ============================================ §5.4 重裁决（swap）接入回归

    /// 造一个**内容固定**的 tree（§5.4 的典型场景：A/B 并行铸同 rev 且内容相同）
    fn same_tree() -> Tree {
        Tree::new(vec![TreeFile::new(
            "note.md",
            &content_hash(b"same body"),
            b"same body".len() as u64,
        )])
    }

    /// **回归：同 rev 组的迟到记录必须触发重裁决换位**（§5.4 三条件全满足）。
    ///
    /// 曾经的缺陷：`swap` 写好了却**从未被调用** ⇒ 迟到记录被**静默跳过**
    /// ⇒ 两台设备对同一篇的正文**不一致**（§11 变异用例 5 / 9 / 12）。
    #[tokio::test]
    async fn test_late_record_triggers_swap() {
        let store = crate::store::MemStore::new();
        let lib = MockLib::new(vec![]);
        let cfg = seg_cfg();
        let prefix = cfg.prefix().unwrap();
        let guid = "g-late";
        let tree = same_tree();
        // 云端放 tree 对象（换位要重折叠 ⇒ 需要各候选的树）
        store
            .put_bytes(&prefix.tree(&tree.id()), &tree.canonical_bytes(), &[])
            .await
            .unwrap();

        // 迟到设备：device 序**比胜者小** ⇒ 按规范序它本该赢（条件③）
        let dev_late = "00000000-0000-4000-8000-000000000001";
        let dev_win = "ffffffff-0000-4000-8000-000000000002";
        let late_rec = crate::objstore::canonical::put_record(
            guid,
            2,
            dev_late,
            Some(&tree.id()),
            None,
        );

        let mut st = LocalState::new(&cfg.user, &cfg.lib, &cfg.device);
        // 基点：rev=2，规范胜者 = dev_win（cands 里**没有**迟到者 ⇒ 它是迟到候选）
        let mut bs = NoteState::empty();
        bs.rev = 2;
        bs.tree = Some(tree.clone());
        bs.groups = vec![RevGroup {
            rev: 2,
            winner_device: dev_win.into(),
            winner_tree: Some(tree.id()),
            cands: vec![dev_win.into()],
        }];
        st.base_notes.insert(guid.into(), bs);
        st.notes.insert(
            guid.into(),
            NoteBase {
                base_rev: 2,
                base_tree: Some(tree.hash()),
                dirty: false,
                deleted: false,
                known_max_rev: 2,
                local_tree: None,
                ..Default::default()
            },
        );
        // 镜像：迟到记录（基点吸收的那条已被裁掉 ⇒ 镜像只有它）
        st.push_mirror(dev_late, 1, vec![late_rec.clone()]);

        let mut e = ObjSyncEngine::new(&store, cfg.clone(), st, &lib, None).unwrap();
        e.fold_consumed().await.unwrap();

        // **换位发生**：该组的规范胜者改成迟到者
        let base = e.state.base_note(guid);
        assert_eq!(
            base.groups.last().unwrap().winner_device,
            dev_late,
            "迟到记录必须换位（§5.4 条件③满足）"
        );
        // 候选集合补上了迟到者
        assert!(base.groups.last().unwrap().cands.contains(&dev_late.to_string()));
        // 告警里有 LATE_RECORD_SWAP
        let alarms = e.take_alarms();
        assert!(
            alarms.iter().any(|a| a.code == alarm::LATE_RECORD_SWAP),
            "必须报换位告警：{alarms:?}"
        );
    }

    /// **回归：迟到者规范序不更小 ⇒ 不换位，只保全**（§5.4 条件③不满足）。
    #[tokio::test]
    async fn test_late_record_not_smaller_is_preserved() {
        let store = crate::store::MemStore::new();
        let lib = MockLib::new(vec![]);
        let cfg = seg_cfg();
        let prefix = cfg.prefix().unwrap();
        let guid = "g-late2";
        let tree = same_tree();
        store
            .put_bytes(&prefix.tree(&tree.id()), &tree.canonical_bytes(), &[])
            .await
            .unwrap();

        // 迟到者 device **更大** ⇒ 规范序不更小 ⇒ 条件③不满足 ⇒ 保全
        let dev_late = "ffffffff-0000-4000-8000-000000000009";
        let dev_win = "00000000-0000-4000-8000-000000000001";
        let late_rec =
            crate::objstore::canonical::put_record(guid, 2, dev_late, Some(&tree.id()), None);

        let mut st = LocalState::new(&cfg.user, &cfg.lib, &cfg.device);
        let mut bs = NoteState::empty();
        bs.rev = 2;
        bs.tree = Some(tree.clone());
        bs.groups = vec![RevGroup {
            rev: 2,
            winner_device: dev_win.into(),
            winner_tree: Some(tree.id()),
            cands: vec![dev_win.into()],
        }];
        st.base_notes.insert(guid.into(), bs);
        st.notes.insert(
            guid.into(),
            NoteBase {
                base_rev: 2,
                base_tree: Some(tree.hash()),
                dirty: false,
                deleted: false,
                known_max_rev: 2,
                local_tree: None,
                ..Default::default()
            },
        );
        st.push_mirror(dev_late, 1, vec![late_rec.clone()]);

        let mut e = ObjSyncEngine::new(&store, cfg.clone(), st, &lib, None).unwrap();
        e.fold_consumed().await.unwrap();

        // **不换位**：规范胜者不变
        let base = e.state.base_note(guid);
        assert_eq!(base.groups.last().unwrap().winner_device, dev_win);
        // 告警是「保全」
        let alarms = e.take_alarms();
        assert!(
            alarms.iter().any(|a| a.code == alarm::LATE_RECORD_PRESERVED),
            "必须报保全告警：{alarms:?}"
        );
        assert!(!alarms.iter().any(|a| a.code == alarm::LATE_RECORD_SWAP));
    }

    /// **回归：迟到记录落在更早的 rev 组 ⇒ 条件①不满足 ⇒ 保全 + 告警**。
    #[tokio::test]
    async fn test_late_record_older_group_is_preserved() {
        let store = crate::store::MemStore::new();
        let lib = MockLib::new(vec![]);
        let cfg = seg_cfg();
        let prefix = cfg.prefix().unwrap();
        let guid = "g-late3";
        let tree = same_tree();
        store
            .put_bytes(&prefix.tree(&tree.id()), &tree.canonical_bytes(), &[])
            .await
            .unwrap();

        let dev_late = "00000000-0000-4000-8000-000000000001";
        let dev_win = "ffffffff-0000-4000-8000-000000000002";
        // 迟到记录 rev=1，而基点 rev=2 ⇒ 落在**更早的组** ⇒ 条件①不满足
        let late_rec = crate::objstore::canonical::put_record(guid, 1, dev_late, Some(&tree.id()), None);

        let mut st = LocalState::new(&cfg.user, &cfg.lib, &cfg.device);
        let mut bs = NoteState::empty();
        bs.rev = 2;
        bs.tree = Some(tree.clone());
        bs.groups = vec![
            RevGroup {
                rev: 1,
                winner_device: dev_win.into(),
                winner_tree: Some(tree.id()),
                cands: vec![dev_win.into()],
            },
            RevGroup {
                rev: 2,
                winner_device: dev_win.into(),
                winner_tree: Some(tree.id()),
                cands: vec![dev_win.into()],
            },
        ];
        st.base_notes.insert(guid.into(), bs);
        st.notes.insert(
            guid.into(),
            NoteBase {
                base_rev: 2,
                base_tree: Some(tree.hash()),
                dirty: false,
                deleted: false,
                known_max_rev: 2,
                local_tree: None,
                ..Default::default()
            },
        );
        st.push_mirror(dev_late, 1, vec![late_rec.clone()]);

        let mut e = ObjSyncEngine::new(&store, cfg.clone(), st, &lib, None).unwrap();
        e.fold_consumed().await.unwrap();

        // **不换位**
        let base = e.state.base_note(guid);
        assert_eq!(base.groups.last().unwrap().winner_device, dev_win);
        // 告警是「更早的组」
        let alarms = e.take_alarms();
        assert!(
            alarms.iter().any(|a| a.code == alarm::LATE_RECORD_OLDER_GROUP),
            "必须报更早组告警：{alarms:?}"
        );
    }

    /// **替身库**：`apply_note` 一被调用就报错（复刻真实 `FsLibrary` 对已删篇的
    /// `OBJ_APPLY_NOTE: 库里没有这篇`）。用于钉住 D7：墓碑篇绝不进内容下行。
    struct RejectApplyLib {
        notes: Vec<LocalNote>,
        applied: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }
    impl LocalLibrary for RejectApplyLib {
        fn list_notes(&self) -> Result<Vec<LocalNote>, String> {
            Ok(self.notes.clone())
        }
        fn apply_note(
            &self,
            _guid: &str,
            _tree: &Tree,
            _blobs: &HashMap<String, Vec<u8>>,
            _meta: Option<&SnapshotNote>,
        ) -> Result<(), String> {
            self.applied.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err("OBJ_APPLY_NOTE: 库里没有这篇".into())
        }
        fn delete_note(&self, _guid: &str) -> Result<(), String> {
            Ok(())
        }
        fn write_local_note(&self, _note: &LocalNote) -> Result<(), String> {
            Ok(())
        }
    }

    /// **D7 回归：本地墓碑篇不进相位 B，同步不再被 `OBJ_APPLY_NOTE` 中断。**
    ///
    /// 复刻验收现场：`delete-note` 后 `list_notes()` 交出 `deleted=true, tree=None`，
    /// 但 `state.notes` 仍有 `base_tree`（这篇同步过）。修复前 `phase_b()` 不跳过
    /// 墓碑篇，一路走到 `apply_note()` ⇒ `lib` 报「库里没有这篇」⇒ 整次同步失败。
    /// 修复后在 D7 判断处 `continue`，`apply_note` 调用数必须为 0。
    #[tokio::test]
    async fn test_phase_b_skips_local_tombstone() {
        let store = crate::store::MemStore::new();
        let cfg = seg_cfg();
        let guid = "tomb-g1";

        // 规范状态里这篇还活着（云端未删）—— 正是「本地已删、远端还有」的现场。
        let remote_body = "云端正文";
        let tree = Tree::new(vec![TreeFile::new(
            "note.md",
            &content_hash(remote_body.as_bytes()),
            remote_body.len() as u64,
        )]);
        let mut base = NoteState::empty();
        base.rev = 1;
        base.tree = Some(tree.clone());
        let mut st = LocalState::new(&cfg.user, &cfg.lib, &cfg.device);
        st.base_notes.insert(guid.to_string(), base);
        st.notes.insert(
            guid.to_string(),
            NoteBase {
                base_rev: 1,
                base_tree: Some(tree.hash()),
                known_max_rev: 1,
                ..Default::default()
            },
        );

        // 本地墓碑篇
        let tomb = LocalNote {
            guid: guid.to_string(),
            title: None,
            parent: None,
            tags: None,
            tree: None,
            files: HashMap::new(),
            deleted: true,
        };
        let applied = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let lib = RejectApplyLib {
            notes: vec![tomb],
            applied: applied.clone(),
        };
        let mut e = ObjSyncEngine::new(&store, cfg, st, &lib, None).unwrap();
        let stats = e.phase_b().await.unwrap();
        assert_eq!(
            applied.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "墓碑篇绝不能触发 apply_note（否则 FsLibrary 报 OBJ_APPLY_NOTE 中断同步）"
        );
        assert_eq!(stats.notes, 0, "墓碑篇不得产生内容下行");
    }

    // ================================================== P0-A / P0-B 回归

    /// **替身库**：`apply_note` 把笔记「物化」进自己的列表（模拟真实落盘后的
    /// `list_notes` 结果），用于钉住 P0-B 的物化路径与幂等收敛。
    struct MaterializeLib {
        notes: std::sync::Mutex<Vec<LocalNote>>,
    }
    impl LocalLibrary for MaterializeLib {
        fn list_notes(&self) -> Result<Vec<LocalNote>, String> {
            Ok(self.notes.lock().unwrap().clone())
        }
        fn apply_note(
            &self,
            guid: &str,
            tree: &Tree,
            _blobs: &HashMap<String, Vec<u8>>,
            meta: Option<&SnapshotNote>,
        ) -> Result<(), String> {
            self.notes.lock().unwrap().push(LocalNote {
                guid: guid.to_string(),
                title: meta.and_then(|m| m.title.clone()),
                parent: meta.and_then(|m| m.parent.clone()),
                tags: None,
                tree: Some(tree.clone()),
                files: HashMap::new(),
                deleted: false,
            });
            Ok(())
        }
        fn delete_note(&self, _guid: &str) -> Result<(), String> {
            Ok(())
        }
        fn write_local_note(&self, _note: &LocalNote) -> Result<(), String> {
            Ok(())
        }
    }

    /// **P0-A 回归：本地墓碑必须铸 `op:del` 上行，且第二轮幂等（0 提交）。**
    ///
    /// 修复前 `phase_c` 对 `deleted=true` 直接 `continue`，`make_del` 无生产调用者
    /// ⇒ 云端笔记永远删不掉（第二轮全功能测试实测）。
    #[tokio::test]
    async fn test_local_tombstone_commits_op_del_then_idempotent() {
        let store = crate::store::MemStore::new();
        let cfg = seg_cfg();
        let guid = "del-g1";
        // 云端已知这篇（rev=1），本地已删（回收站墓碑）
        let body = "本地正文";
        let tree = Tree::new(vec![TreeFile::new(
            "note.md",
            &content_hash(body.as_bytes()),
            body.len() as u64,
        )]);
        let mut base = NoteState::empty();
        base.rev = 1;
        base.tree = Some(tree.clone());
        base.title = Some("标题".into());
        let mut st = LocalState::new(&cfg.user, &cfg.lib, &cfg.device);
        st.base_notes.insert(guid.to_string(), base);
        st.notes.insert(
            guid.to_string(),
            NoteBase {
                base_rev: 1,
                base_tree: Some(tree.hash()),
                known_max_rev: 1,
                base_title: Some("标题".into()),
                ..Default::default()
            },
        );
        let tomb = LocalNote {
            guid: guid.to_string(),
            title: None,
            parent: None,
            tags: None,
            tree: None,
            files: HashMap::new(),
            deleted: true,
        };
        let lib = MockLib::new(vec![tomb.clone()]);
        let mut e = ObjSyncEngine::new(&store, cfg.clone(), st, &lib, None).unwrap();

        let (_s1, committed1) = e.phase_c().await.unwrap();
        assert_eq!(committed1.len(), 1, "本地删除必须铸 1 条 op:del 上行记录");
        assert_eq!(committed1[0].1, 2, "rev 应为 base_rev + 1 = 2");
        let seg = store
            .get(&cfg.prefix().unwrap().device_log(&cfg.device, 1))
            .await
            .unwrap();
        let seg = String::from_utf8(seg).unwrap();
        assert!(seg.contains("\"op\":\"del\""), "日志段必须是 op:del：{seg}");
        // 回写：基线推进 + 云端墓碑登记（INV14）
        assert_eq!(e.state.notes[guid].base_rev, 2, "base_rev 必须推进到墓碑 rev");
        assert!(e.state.notes[guid].deleted);
        assert_eq!(e.state.tombstones.get(guid), Some(&2), "必须登记云端墓碑");
        assert!(e.state.base_notes[guid].deleted, "基点状态必须是墓碑");

        // 第二轮：canonical 已是墓碑 ⇒ 0 提交（幂等，绝不重复铸墓碑）
        let st2 = e.state.clone();
        let lib2 = MockLib::new(vec![tomb]);
        let mut e2 = ObjSyncEngine::new(&store, cfg, st2, &lib2, None).unwrap();
        let (_s2, committed2) = e2.phase_c().await.unwrap();
        assert!(
            committed2.is_empty(),
            "第二轮必须 0 提交（否则每轮重铸墓碑 rev 无限增长）: {committed2:?}"
        );
    }

    /// **P0-A 变体：云端从没见过的本地墓碑 ⇒ 不铸（无处可删）。**
    #[tokio::test]
    async fn test_local_tombstone_never_synced_is_skipped() {
        let store = crate::store::MemStore::new();
        let cfg = seg_cfg();
        let guid = "del-g2";
        let st = LocalState::new(&cfg.user, &cfg.lib, &cfg.device);
        let tomb = LocalNote {
            guid: guid.to_string(),
            title: None,
            parent: None,
            tags: None,
            tree: None,
            files: HashMap::new(),
            deleted: true,
        };
        let lib = MockLib::new(vec![tomb]);
        let mut e = ObjSyncEngine::new(&store, cfg, st, &lib, None).unwrap();
        let (_s, committed) = e.phase_c().await.unwrap();
        assert!(
            committed.is_empty(),
            "云端没见过的篇删除时不铸 op:del: {committed:?}"
        );
    }

    /// **P1-2 回归：库层「回收站恢复」后，同步必须铸 put 复活，不得再删回回收站。**
    ///
    /// 复刻 2026-11-18 真机现场：本地被清空（引擎登记墓碑 + 库层 `deleted` 表）→
    /// 用户 `restore-note` 恢复（**只动库层**，`objstate.json` 的 `tombstones` /
    /// `notes[g].deleted` 仍是「已删」）→ 下一次同步。
    ///
    /// 修复前判定表走第 7 行 `RemoteDelete` ⇒ 刚恢复的笔记被再删回去
    /// （实测：恢复 3 篇 → 同步后 3 篇全回回收站，只有「恢复后再改内容」的那篇活下来）。
    #[tokio::test]
    async fn test_restored_note_is_resurrected_not_remote_deleted() {
        /// 记账替身库：只关心 `delete_note` 有没有被调用。
        struct TrackLib {
            notes: std::sync::Mutex<Vec<LocalNote>>,
            deleted: std::sync::atomic::AtomicUsize,
        }
        impl TrackLib {
            fn new(notes: Vec<LocalNote>) -> Self {
                Self {
                    notes: std::sync::Mutex::new(notes),
                    deleted: std::sync::atomic::AtomicUsize::new(0),
                }
            }
        }
        impl LocalLibrary for TrackLib {
            fn list_notes(&self) -> Result<Vec<LocalNote>, String> {
                Ok(self.notes.lock().unwrap().clone())
            }
            fn apply_note(
                &self,
                _guid: &str,
                _tree: &Tree,
                _blobs: &HashMap<String, Vec<u8>>,
                _meta: Option<&SnapshotNote>,
            ) -> Result<(), String> {
                Ok(())
            }
            fn delete_note(&self, _guid: &str) -> Result<(), String> {
                self.deleted
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }
            fn write_local_note(&self, _note: &LocalNote) -> Result<(), String> {
                Ok(())
            }
        }

        let store = crate::store::MemStore::new();
        let cfg = seg_cfg();
        let guid = "restore-g1";
        let body = "恢复后的正文";
        let tree = Tree::new(vec![TreeFile::new(
            "note.md",
            &content_hash(body.as_bytes()),
            body.len() as u64,
        )]);

        // 云端规范状态 = 墓碑 @rev2（本机此前铸过 op:del）
        let mut base = NoteState::empty();
        base.rev = 2;
        base.deleted = true;
        let mut st = LocalState::new(&cfg.user, &cfg.lib, &cfg.device);
        st.base_notes.insert(guid.to_string(), base);
        st.notes.insert(
            guid.to_string(),
            NoteBase {
                base_rev: 2,
                base_tree: Some(tree.hash()),
                known_max_rev: 2,
                base_title: Some("标题".into()),
                deleted: true, // 引擎仍记「已删」
                ..Default::default()
            },
        );
        st.tombstones.insert(guid.to_string(), 2);

        // 库层：用户已经恢复（note 活着，内容与基线一致 ⇒ **不脏**）
        let mut files = HashMap::new();
        files.insert("note.md".to_string(), body.as_bytes().to_vec());
        let alive = LocalNote {
            guid: guid.to_string(),
            title: Some("标题".into()),
            parent: Some("/验收/".into()),
            tags: None,
            tree: Some(tree),
            files,
            deleted: false,
        };
        let lib = TrackLib::new(vec![alive]);
        let mut e = ObjSyncEngine::new(&store, cfg.clone(), st, &lib, None).unwrap();

        let (_s, committed) = e.phase_c().await.unwrap();
        assert_eq!(
            lib.deleted.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "库层已恢复的笔记绝不能再被 delete_note（这正是 P1-2 的现象）"
        );
        assert_eq!(committed.len(), 1, "必须铸 1 条 put 复活：{committed:?}");
        assert_eq!(committed[0].1, 3, "rev 应为 max(墓碑 2, 规范 2) + 1 = 3");
        // 回写后引擎状态：不再记墓碑（否则下一轮又判第 8′ 行，rev 每轮 +1）
        assert!(!e.state.notes[guid].deleted, "引擎墓碑标志必须清零");
        assert!(
            e.state.tombstones.get(guid).is_none(),
            "tombstones 必须清掉"
        );
    }

    /// **P1-2 判定表：库层恢复（8′ 行）必须压过远端删除（7 行）。**
    #[test]
    fn test_row8prime_local_restore_beats_remote_delete() {
        let mut i = base_input();
        i.remote_deleted = true;
        i.local_resurrected = true;
        assert_eq!(judge(&i), Decision::Resurrect);
        // 本地没恢复时不改变原语义：仍是第 7 行
        let mut j = base_input();
        j.remote_deleted = true;
        j.local_resurrected = false;
        assert_eq!(judge(&j), Decision::RemoteDelete);
    }

    /// **P0-B 回归：空库必须物化云端已知的笔记（blob 下行 + 基线对齐），第二轮零下行。**
    ///
    /// 修复前 `phase_b` 只遍历 `lib.list_notes()`，空库列表为空 ⇒ 第二设备配对后
    /// 3 篇 0 落盘（第二轮全功能测试实测）。基线若不对齐到云端规范值 ⇒ 物化后
    /// 第一轮相位 C 全量重铸（D5 同源教训）。
    #[tokio::test]
    async fn test_phase_b_materializes_cloud_notes_into_empty_library() {
        let store = crate::store::MemStore::new();
        let cfg = seg_cfg();
        let prefix = cfg.prefix().unwrap();
        let guid = "mat-g1";
        let body = "云端正文";
        let blob_id = content_id(&content_hash(body.as_bytes()));
        let tree = Tree::new(vec![TreeFile::new("note.md", &blob_id, body.len() as u64)]);
        // blob 预先放在云端（第一台设备上行过的内容）
        store
            .put_bytes(&prefix.blob(&blob_id), body.as_bytes(), &[])
            .await
            .unwrap();
        let mut base = NoteState::empty();
        base.rev = 3;
        base.tree = Some(tree.clone());
        base.title = Some("云端标题".into());
        base.parent = Some("/中医/经络".into());
        let mut st = LocalState::new(&cfg.user, &cfg.lib, &cfg.device);
        st.base_notes.insert(guid.to_string(), base);
        st.notes.insert(
            guid.to_string(),
            NoteBase {
                base_rev: 3,
                base_tree: Some(tree.hash()),
                known_max_rev: 3,
                ..Default::default()
            },
        );
        let lib = MaterializeLib {
            notes: std::sync::Mutex::new(Vec::new()),
        };
        let mut e = ObjSyncEngine::new(&store, cfg.clone(), st, &lib, None).unwrap();

        let s1 = e.phase_b().await.unwrap();
        assert_eq!(s1.notes, 1, "空库必须物化云端已知的这篇");
        assert!(s1.requests >= 1, "必须下载 blob");
        let lib_notes = lib.list_notes().unwrap();
        assert_eq!(lib_notes.len(), 1, "物化后库里必须有这篇");
        assert_eq!(lib_notes[0].title.as_deref(), Some("云端标题"));
        // 基线对齐：base_tree = hash 形态、元数据基线 = 云端规范值
        assert_eq!(
            e.state.notes[guid].base_tree,
            Some(tree.hash()),
            "base_tree 必须是 hash 形态（判定表/is_dirty 的比较口径）"
        );
        assert_eq!(e.state.notes[guid].base_title.as_deref(), Some("云端标题"));
        assert_eq!(e.state.notes[guid].base_parent.as_deref(), Some("/中医/经络"));

        // 物化后相位 C 必须 0 提交（干净篇不得重铸）
        let (_s, committed) = e.phase_c().await.unwrap();
        assert!(
            committed.is_empty(),
            "物化后第一轮相位 C 不得重铸（基线必须已对齐）: {committed:?}"
        );

        // 第二轮 phase_b：本地已有且树相同 ⇒ 零下行（幂等收敛）
        let st2 = e.state.clone();
        let lib2 = MaterializeLib {
            notes: std::sync::Mutex::new(lib_notes),
        };
        let mut e2 = ObjSyncEngine::new(&store, cfg, st2, &lib2, None).unwrap();
        let s2 = e2.phase_b().await.unwrap();
        assert_eq!(s2.notes, 0, "第二轮必须零内容下行");
    }

    /// **复活下行**（P0-B × P0-A 连带）：本地回收站墓碑（已上行的 `op:del`）被
    /// 云端后续复活（`op:put` rev > 墓碑 rev）覆盖 ⇒ 相位 B 必须把云端内容物化回来、
    /// 清除 `nb.deleted`；未覆盖的墓碑（canonical.rev == 墓碑 rev，即自己铸的 del
    /// 折叠回来）⇒ 绝不物化。
    #[tokio::test]
    async fn test_phase_b_resurrect_down_overrides_synced_tombstone() {
        let store = crate::store::MemStore::new();
        let cfg = seg_cfg();
        let prefix = cfg.prefix().unwrap();
        let guid = "res-g1";
        let body = "复活后的正文";
        let blob_id = content_id(&content_hash(body.as_bytes()));
        let tree = Tree::new(vec![TreeFile::new("note.md", &blob_id, body.len() as u64)]);
        store
            .put_bytes(&prefix.blob(&blob_id), body.as_bytes(), &[])
            .await
            .unwrap();

        // 场景 A：墓碑已铸（tombstones=2），云端复活 rev3 ⇒ 必须物化
        let mut base = NoteState::empty();
        base.rev = 3;
        base.tree = Some(tree.clone());
        base.title = Some("复活标题".into());
        base.parent = Some("/复活目录".into());
        let mut st = LocalState::new(&cfg.user, &cfg.lib, &cfg.device);
        st.base_notes.insert(guid.to_string(), base);
        st.tombstones.insert(guid.to_string(), 2);
        st.notes.insert(
            guid.to_string(),
            NoteBase {
                base_rev: 2,
                base_tree: Some(crate::objstore::model::EMPTY_TREE_HASH.to_string()),
                known_max_rev: 2,
                deleted: true,
                ..Default::default()
            },
        );
        // 本地：只有墓碑篇（回收站）
        let lib = MaterializeLib {
            notes: std::sync::Mutex::new(vec![LocalNote {
                guid: guid.to_string(),
                title: None,
                parent: None,
                tags: None,
                tree: None,
                files: HashMap::new(),
                deleted: true,
            }]),
        };
        let mut e = ObjSyncEngine::new(&store, cfg.clone(), st, &lib, None).unwrap();
        let s = e.phase_b().await.unwrap();
        assert_eq!(s.notes, 1, "云端复活必须下行物化");
        let nb = &e.state.notes[guid];
        assert!(!nb.deleted, "物化后 nb.deleted 必须清除");
        assert_eq!(nb.base_tree, Some(tree.hash()));
        assert_eq!(nb.base_rev, 3);
        let lib_notes = lib.list_notes().unwrap();
        // mock 不会像 FsLibrary 那样清墓碑行 ⇒ 只断言「存活条目恰好 1 条」
        // （真实墓碑清理由 local.rs 的 test_apply_note_clears_local_tombstone_row 钉住）
        let live: Vec<_> = lib_notes.iter().filter(|n| !n.deleted).collect();
        assert_eq!(live.len(), 1, "库里必须有且只有一条存活篇");
        assert_eq!(live[0].title.as_deref(), Some("复活标题"));
        // 物化后相位 C 零提交（干净）
        let (_s2, committed) = e.phase_c().await.unwrap();
        assert!(committed.is_empty(), "复活物化后不得重铸: {committed:?}");

        // 场景 B：墓碑未被覆盖（canonical.rev == 墓碑 rev）⇒ 不物化
        let mut base2 = NoteState::empty();
        base2.rev = 2;
        base2.deleted = true;
        let mut st2 = LocalState::new(&cfg.user, &cfg.lib, &cfg.device);
        st2.base_notes.insert(guid.to_string(), base2);
        st2.tombstones.insert(guid.to_string(), 2);
        st2.notes.insert(
            guid.to_string(),
            NoteBase {
                base_rev: 2,
                base_tree: Some(crate::objstore::model::EMPTY_TREE_HASH.to_string()),
                known_max_rev: 2,
                deleted: true,
                ..Default::default()
            },
        );
        let lib2 = MaterializeLib {
            notes: std::sync::Mutex::new(vec![LocalNote {
                guid: guid.to_string(),
                title: None,
                parent: None,
                tags: None,
                tree: None,
                files: HashMap::new(),
                deleted: true,
            }]),
        };
        let mut e2 = ObjSyncEngine::new(&store, cfg, st2, &lib2, None).unwrap();
        let s2 = e2.phase_b().await.unwrap();
        assert_eq!(s2.notes, 0, "未覆盖的墓碑绝不物化（本地删除意图优先）");
    }

    /// **apply_snapshot 的 base_tree 必须存 hash 形态**（P0-B 连带修复）：
    /// 快照里存的是 tree id（`{hh}/{hash}`），直接存 ⇒ 与 `is_dirty`/判定表的
    /// hash 口径恒不匹配 ⇒ 冷启动后全量重铸。同时元数据基线对齐快照值。
    #[test]
    fn test_apply_snapshot_stores_base_tree_as_hash_form() {
        let cfg = seg_cfg();
        let mut st = LocalState::new(&cfg.user, &cfg.lib, &cfg.device);
        let body = "快照正文";
        let blob_id = content_id(&content_hash(body.as_bytes()));
        let tree = Tree::new(vec![TreeFile::new("note.md", &blob_id, body.len() as u64)]);
        let sn = SnapshotNote {
            rev: 2,
            tree: Some(tree.id()),
            title: Some("快照标题".into()),
            parent: Some("/目录".into()),
            tags: None,
            size: Some(body.len() as u64),
            deleted: false,
            files: vec![TreeFile::new("note.md", &blob_id, body.len() as u64)],
            groups: vec![],
            conflicts: vec![],
        };
        let snap = Snapshot::new(
            BTreeMap::from([(cfg.device.clone(), 1u64)]),
            BTreeMap::from([("snap-g1".to_string(), sn)]),
            BTreeMap::new(),
        );
        st.apply_snapshot(&snap);
        assert_eq!(
            st.notes["snap-g1"].base_tree,
            Some(tree.hash()),
            "base_tree 必须是 hash 形态，不得是 tree id"
        );
        assert_eq!(st.notes["snap-g1"].base_title.as_deref(), Some("快照标题"));
        assert_eq!(st.notes["snap-g1"].base_parent.as_deref(), Some("/目录"));
    }

    /// **第 8 行端到端：本地脏 + 远端删除 ⇒ 复活（保留本地编辑重上行），不是重铸冲突 put。**
    ///
    /// 配套判定（P0 连带修复）：折叠已把 base_rev 推进到 del 的 rev ⇒ 第 7/8 行
    /// 不得再要求 `canonical_rev > base_rev`；`base_tree` 在墓碑折叠时保持在删除前
    /// 的存活树 ⇒ 干净跟随者不脏（第 7 行）、有本地编辑的判脏（第 8 行复活）。
    #[tokio::test]
    async fn test_remote_delete_resurrects_dirty_local_note() {
        let store = crate::store::MemStore::new();
        let cfg = seg_cfg();
        let guid = "rd-g1";
        // 云端：rev1 存活树（设备1 铸）→ rev2 del（设备1 删）
        let body1 = "第一版";
        let tree1 = Tree::new(vec![TreeFile::new(
            "note.md",
            &content_hash(body1.as_bytes()),
            body1.len() as u64,
        )]);
        let mut base = NoteState::empty();
        base.rev = 1;
        base.tree = Some(tree1.clone());
        base.title = Some("标题".into());
        let mut st = LocalState::new(&cfg.user, &cfg.lib, &cfg.device);
        st.base_notes.insert(guid.to_string(), base);
        st.notes.insert(
            guid.to_string(),
            NoteBase {
                base_rev: 1,
                base_tree: Some(tree1.hash()),
                known_max_rev: 1,
                base_title: Some("标题".into()),
                ..Default::default()
            },
        );
        // 相位 A 拉到了 del@rev2（模拟：直接把记录放进镜像并折叠）
        let del = make_del(guid, 2, "ffffffff-0000-4000-8000-000000000009");
        st.push_mirror("ffffffff-0000-4000-8000-000000000009", 1, vec![del]);
        st.advance_watermark("ffffffff-0000-4000-8000-000000000009", 1);
        // 本地：有**未同步的编辑**（树 ≠ 存活基线）⇒ 判脏 ⇒ 第 8 行复活
        let local = mk_note(guid, "本地编辑版");
        let lib = MockLib::new(vec![local]);
        let mut e = ObjSyncEngine::new(&store, cfg.clone(), st, &lib, None).unwrap();
        e.fold_consumed().await.unwrap();

        let (_s, committed) = e.phase_c().await.unwrap();
        assert_eq!(committed.len(), 1, "本地脏 + 远端删除 ⇒ 复活铸版");
        assert_eq!(committed[0].1, 3, "复活 rev = 墓碑 rev + 1 = 3（INV14）");
        let seg = store
            .get(&cfg.prefix().unwrap().device_log(&cfg.device, 1))
            .await
            .unwrap();
        let seg = String::from_utf8(seg).unwrap();
        // 段里只有元数据（正文走 blob/tree 对象）⇒ 断言复活备注与 put 操作
        assert!(seg.contains("\"op\":\"put\""), "复活是 put，不是 del：{seg}");
        assert!(
            seg.contains("\"kind\":\"resurrect\""),
            "复活记录必须带 resurrect 冲突备注：{seg}"
        );
    }

    /// **删除-复活防乒乓：本机铸过 del（墓碑@2）后远端被复活（rev3）⇒ 不得再铸 del。**
    #[tokio::test]
    async fn test_tombstone_never_redeletes_after_remote_resurrect() {
        let store = crate::store::MemStore::new();
        let cfg = seg_cfg();
        let guid = "pp-g1";
        // 本机：del 已铸（tombstones=2，base_rev=2）；云端：被别的设备复活 rev3（put）
        let body = "复活版";
        let tree = Tree::new(vec![TreeFile::new(
            "note.md",
            &content_hash(body.as_bytes()),
            body.len() as u64,
        )]);
        let mut base = NoteState::empty();
        base.rev = 3;
        base.tree = Some(tree.clone());
        base.title = Some("标题".into());
        let mut st = LocalState::new(&cfg.user, &cfg.lib, &cfg.device);
        st.base_notes.insert(guid.to_string(), base);
        st.notes.insert(
            guid.to_string(),
            NoteBase {
                base_rev: 3,
                base_tree: Some(tree.hash()),
                known_max_rev: 3,
                deleted: true,
                ..Default::default()
            },
        );
        st.tombstones.insert(guid.to_string(), 2);
        let tomb = LocalNote {
            guid: guid.to_string(),
            title: None,
            parent: None,
            tags: None,
            tree: None,
            files: HashMap::new(),
            deleted: true,
        };
        let lib = MockLib::new(vec![tomb]);
        let mut e = ObjSyncEngine::new(&store, cfg, st, &lib, None).unwrap();
        let (_s, committed) = e.phase_c().await.unwrap();
        assert!(
            committed.is_empty(),
            "远端复活后不得再次铸 del（删除-复活乒乓）: {committed:?}"
        );
        assert_eq!(e.state.tombstones.get(guid), Some(&2), "墓碑 rev 不得被推进");
    }

    /// 构造「已同步基线 + 本地改名但树不变」的状态：base_rev=1，基线树=本地树，
    /// 基线 title=旧标题，本地 note.title=新标题。树不脏、仅元数据脏。
    fn renamed_state(guid: &str, old_title: &str, new_title: &str) -> (LocalState, LocalNote) {
        let cfg = seg_cfg();
        let mut note = mk_note(guid, "正文不变");
        note.title = Some(new_title.to_string());
        let tree = note.tree.clone().unwrap();
        let mut base = NoteState::empty();
        base.rev = 1;
        base.tree = Some(tree.clone());
        base.title = Some(old_title.to_string());
        let mut st = LocalState::new(&cfg.user, &cfg.lib, &cfg.device);
        st.base_notes.insert(guid.to_string(), base);
        st.notes.insert(
            guid.to_string(),
            NoteBase {
                base_rev: 1,
                base_tree: Some(tree.hash()),
                known_max_rev: 1,
                base_title: Some(old_title.to_string()),
                ..Default::default()
            },
        );
        (st, note)
    }

    /// **D5 回归：本地改名（树不变）必须铸一条元数据上行记录，且第二轮不重铸。**
    ///
    /// 修复前 `is_dirty()` 只比 tree hash ⇒ 树相同就判「干净」⇒ judge 返回 NoOp
    /// ⇒ 0 提交，云端 title 永远停在首版（验收现场）。修复后元数据脏 ⇒ CommitNormal。
    /// 第二轮验证「基线随 writeback 对齐本地值」⇒ 不无限重铸（rev 不无限增长）。
    #[tokio::test]
    async fn test_rename_commit_once_then_idempotent() {
        let store = crate::store::MemStore::new();
        let cfg = seg_cfg();
        let guid = "rename-g1";
        let (st, note) = renamed_state(guid, "旧标题", "新标题");
        let lib = MockLib::new(vec![note]);
        let mut e = ObjSyncEngine::new(&store, cfg.clone(), st, &lib, None).unwrap();

        let (_s1, committed1) = e.phase_c().await.unwrap();
        assert_eq!(committed1.len(), 1, "改名必须铸 1 条上行记录");
        assert_eq!(committed1[0].1, 2, "rev 应为 base_rev+1 = 2");
        // 记录里的 title 必须是新标题（元数据真的进了日志）
        let seg = store.get(&cfg.prefix().unwrap().device_log(&cfg.device, 1)).await.unwrap();
        let seg = String::from_utf8(seg).unwrap();
        assert!(seg.contains("新标题"), "上行日志段必须带新标题：{seg}");

        // writeback 后基线已对齐本地新标题 ⇒ 再跑一轮 phase_c 不应重铸
        let st2 = e.state.clone();
        let mut lib2note = mk_note(guid, "正文不变");
        lib2note.title = Some("新标题".to_string());
        let lib2 = MockLib::new(vec![lib2note]);
        let mut e2 = ObjSyncEngine::new(&store, cfg, st2, &lib2, None).unwrap();
        let (_s2, committed2) = e2.phase_c().await.unwrap();
        assert!(
            committed2.is_empty(),
            "改名上行后基线已对齐，第二轮必须 0 提交（否则无限重铸）: {committed2:?}"
        );
    }

    /// **回归：钉住 `ObjSyncReport` 的 serde JSON 形状**。
    ///
    /// 前端 `src/objstore.ts` 的解析直接依赖这个形状 ⇒ 后端改字段名 / 改枚举表示
    /// 而前端没跟上 ⇒ 界面显示 `undefined` 且**不报任何错**（最坏的一类静默失败）。
    /// ⇒ 前端有对应单测（`tests/objstore.test.mjs`）—— **两边必须同时改**。
    #[test]
    fn test_obj_sync_report_json_shape_is_stable() {
        let mut r = ObjSyncReport::default();
        r.outcome = SyncOutcome::Committed { notes: 3 };
        r.phase_a.requests = 2;
        r.phase_b.notes = 2;
        r.phase_c.requests = 4;
        r.phase_c.notes = 3;
        r.committed.push(("0f254a3b-e40e-446c-a0b4-e32e513e9ee2".into(), 1));
        r.alarms
            .push(Alarm::new(alarm::LATE_RECORD_SWAP, Severity::Info, "换位"));
        let j = serde_json::to_string(&r).unwrap();
        // 带字段变体 = **外标记对象**
        assert!(j.contains("\"outcome\":{\"Committed\":{\"notes\":3}}"), "{j}");
        // 相位字段名固定
        assert!(j.contains("\"phase_a\":{\"requests\":2"), "{j}");
        assert!(j.contains("\"phase_c\":{\"requests\":4"), "{j}");
        assert!(j.contains("\"recovered\":{\"requests\":0"), "{j}");
        // 告警码原样出现在 JSON 里（附录 C 的 10 个码）
        assert!(j.contains("\"code\":\"LATE_RECORD_SWAP\""), "{j}");
        // 单元变体 = **裸字符串**
        let r2 = ObjSyncReport {
            outcome: SyncOutcome::NoChange,
            ..Default::default()
        };
        let j2 = serde_json::to_string(&r2).unwrap();
        assert!(j2.contains("\"outcome\":\"NoChange\""), "{j2}");
    }

    /// **「不完整副本」判据**（`fetch_one_guarded` 的脏保护核心）。
    ///
    /// 只做逐文件 hash 比对：本地是云端树的子集 ⇒ 只是没下全，可以补齐；
    /// 只要有一个本地文件的 hash 在云端对不上，或本地多出云端没有的文件 ⇒ 本地被改过。
    #[test]
    fn test_is_partial_copy_only_allows_same_hash_subset() {
        let cloud = Tree::new(vec![
            TreeFile::new("note.md", "aa", 10),
            TreeFile::new("attachments/图.png", "bb", 20),
        ]);
        // 全量 = 副本
        assert!(is_partial_copy(&cloud, &cloud.clone()));
        // 只下了一部分（正文先落） = 副本，可补齐
        let partial = Tree::new(vec![TreeFile::new("note.md", "aa", 10)]);
        assert!(is_partial_copy(&cloud, &partial));
        // 同路径不同内容 = 本地改过
        let edited = Tree::new(vec![
            TreeFile::new("note.md", "cc", 10),
            TreeFile::new("attachments/图.png", "bb", 20),
        ]);
        assert!(!is_partial_copy(&cloud, &edited));
        // 本地多出云端没有的文件 = 本地新增内容
        let extra = Tree::new(vec![
            TreeFile::new("note.md", "aa", 10),
            TreeFile::new("attachments/图.png", "bb", 20),
            TreeFile::new("attachments/新.png", "dd", 30),
        ]);
        assert!(!is_partial_copy(&cloud, &extra));
    }
}
