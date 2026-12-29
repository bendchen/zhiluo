//! **本地同步状态**（定稿 §3.1 / §4.1 / §4.4 / §5.5 / INV11 / INV14 / INV18 / INV22）
//!
//! 本模块持有三样东西：
//!
//! 1. **云端 `state.json` 的结构**（§3.1）——「只有 dev 自己写」；
//! 2. **本地同步状态**（水位 / 基点 / 镜像 / 每篇 base / 墓碑 / outbox / 指纹）；
//! 3. **重算**（INV18）：`规范状态 = fold(基点快照状态 + 其后全部已消费记录)`。
//!
//! ## 为什么镜像裁剪必须与基点推进绑定（INV22）
//!
//! 镜像（基点之后已消费的记录）是**重算**与**重裁决**两条补救路径的**同一份原料**。
//! 裁掉它 ⇒ 两条路径同时失效 ⇒ INV18 变成有条件成立。
//! 所以 [`LocalState::trim_mirror_to_base`] **只裁已进入基点的部分**，
//! 且调用方必须**先折叠 → 再推进基点 → 最后才裁剪**（§4.1 第 7 步第 2/3/4 条）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::objstore::canonical::{fold, merge, LogRecord, NoteState};
use crate::objstore::model::{norm_tags, push_json_string, Tree};
use crate::objstore::record::Outbox;
use crate::objstore::snapshot::Snapshot;

/// 本地同步状态文件格式版本
pub const LOCAL_STATE_VERSION: u32 = 1;

/// 本地状态文件名（**放在 `~/.zhiluo/` 下，不在库根**）
///
/// 库根可以被整体清空（重建制，§3.7），而同步状态必须活过「清本地 + 冷启动」；
/// 反过来，本地状态文件被删 ⇒ 退化成冷启动（可自愈）。
pub const LOCAL_STATE_FILE: &str = "objstate.json";

// ---------------------------------------------------------------- 云端 state.json

/// **云端 `devices/{dev}/state.json`**（§3.1）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceState {
    pub v: u32,
    /// 设备 uuid v4（**不可改**；重装 = 新 uuid，绝不复用）
    pub device: String,
    /// 展示名（**不进任何 key**，改名不影响同步判定）
    #[serde(default)]
    pub name: String,
    /// 展示用平台（同样不进 key）
    #[serde(default)]
    pub platform: String,
    /// **本设备已提交到第几段**（**写它是提交的最后一步** ⇒ INV1）
    #[serde(default)]
    pub last_seq: u64,
    /// **本设备仍保留的最老段号**（压缩后自己调高；**所有权不越界**）
    #[serde(default)]
    pub log_floor: u64,
    /// 展示用时间戳（**绝不参与任何 age 判据**，INV24）
    #[serde(default)]
    pub last_ts: String,
    /// 日志记录格式版本（现为 2）
    #[serde(default)]
    pub log_format: u32,
    /// 主动声明退役（§3.6）
    #[serde(default)]
    pub retired: bool,
}

impl DeviceState {
    /// 新建本机 `state.json`
    pub fn new(device: &str, name: &str, platform: &str) -> Self {
        Self {
            v: 1,
            device: device.to_string(),
            name: name.to_string(),
            platform: platform.to_string(),
            last_seq: 0,
            log_floor: 0,
            last_ts: String::new(),
            log_format: crate::objstore::canonical::LOG_FORMAT,
            retired: false,
        }
    }

    /// 解析云端 `state.json`（**容错**：缺字段取默认，不让一台设备的脏数据卡死全库）
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let s: DeviceState = serde_json::from_slice(bytes)
            .map_err(|e| format!("OBJ_STATE_PARSE: 解析 state.json 失败: {e}"))?;
        if s.v != 1 {
            return Err(format!("OBJ_STATE_PARSE: 不支持的 state.json 版本 {}", s.v));
        }
        Ok(s)
    }

    /// **规范字节**（字段名 ASCII 升序，避免同内容不同字节）
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut out = String::with_capacity(256);
        out.push_str("{\"device\":");
        crate::objstore::model::push_json_string(&mut out, &self.device);
        out.push_str(",\"last_seq\":");
        out.push_str(&self.last_seq.to_string());
        out.push_str(",\"last_ts\":");
        push_json_string(&mut out, &self.last_ts);
        out.push_str(",\"log_floor\":");
        out.push_str(&self.log_floor.to_string());
        out.push_str(",\"log_format\":");
        out.push_str(&self.log_format.to_string());
        out.push_str(",\"name\":");
        crate::objstore::model::push_json_string(&mut out, &self.name);
        out.push_str(",\"platform\":");
        crate::objstore::model::push_json_string(&mut out, &self.platform);
        out.push_str(",\"retired\":");
        out.push_str(if self.retired { "true" } else { "false" });
        out.push_str(",\"v\":");
        out.push_str(&self.v.to_string());
        out.push('}');
        out.into_bytes()
    }
}

// ---------------------------------------------------------------- 每篇 base

/// **单篇的本地 base 状态**（§5.5 判定表的本地侧）
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteBase {
    /// **本地规范状态的 rev**（`base_rev`）
    #[serde(default)]
    pub base_rev: u64,
    /// **本地规范状态的基线树 hash**（`base_tree`）
    #[serde(default)]
    pub base_tree: Option<String>,
    /// 本地是否有未提交改动（脏闩）
    #[serde(default)]
    pub dirty: bool,
    /// 本地是否已删（本地墓碑）
    #[serde(default)]
    pub deleted: bool,
    /// **本地已知该篇所有 rev 的最大值**（铸版 `rev = max(已知) + 1` 的来源）
    #[serde(default)]
    pub known_max_rev: u64,
    /// 本地磁盘树 hash（用于 3′ 的「本地磁盘树 vs base_tree」比对）
    #[serde(default)]
    pub local_tree: Option<String>,
    /// **本地元数据基线**（D5）：上次同步确认的 `title`。
    ///
    /// 改名/up 移动不改 tree hash，光靠 `base_tree` 认不出「本地主动改了名」⇒
    /// `is_dirty()` 因这些字段而判脏，让 `make_put_record` 有机会把新元数据上行。
    /// ⚠️ 基线一律对齐**本地现值**（`writeback_commit` / 相位 B 的 `adopt_base`），
    /// 否则「远端改过的值」会被当成「本地改过」⇒ 无限重铸。
    #[serde(default)]
    pub base_title: Option<String>,
    /// **本地元数据基线**：上次同步确认的 `parent`（移动目录）
    #[serde(default)]
    pub base_parent: Option<String>,
    /// **本地元数据基线**：上次同步确认的 `tags`（标签双向同步）。
    ///
    /// 与 title/parent 同源同口径：进 `is_dirty()` 判据，基线对齐本地现值。
    /// 空集合一律归一为 `None`（清单 `note_tag` 无行 ≡ 云端记录无 `tags`）。
    #[serde(default)]
    pub base_tags: Option<Vec<String>>,
}

impl NoteBase {
    /// 铸版目标 rev（PRE(c)：`max(已知 rev) + 1`）
    pub fn next_rev(&self) -> u64 {
        self.known_max_rev.max(self.base_rev) + 1
    }
}

// ---------------------------------------------------------------- 指纹

/// **本地磁盘指纹**（§5.5 3′ 的检测机制 / S3 / F3 / G3）
///
/// 字段一律称 `stat_mtime`（与日志记录里的业务 `mtime` **无关**，G5）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    /// `stat_mtime`（纳秒；平台可得的最高分辨时钟）
    #[serde(default)]
    pub stat_mtime_ns: i128,
    /// 文件字节数
    #[serde(default)]
    pub stat_size: u64,
    /// inode（可得时）
    #[serde(default)]
    pub inode: u64,
}

/// **镜像条目**（一条记录 + 它来自哪个段）
///
/// **段号是必需的**：裁剪只能按段进行（§4.1 第 7 步第 4 条「只裁掉已进入基点的那部分镜像」），
/// 而「已进入基点」的判据是**段号 ≤ 基点覆盖向量分量**。记录本身不带段号 ⇒ 必须随记录一起存。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorEntry {
    /// 所属日志段号（`devices/{dev}/log/{seq}.jsonl` 的 seq）
    pub seq: u64,
    /// 该段里的记录
    pub record: LogRecord,
}

// ---------------------------------------------------------------- 本地同步状态

/// **本地同步状态**（一次同步的全部本地侧记忆）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalState {
    pub v: u32,
    /// 账号 `{user}`（H1：不可改）
    #[serde(default)]
    pub user: String,
    /// 库 `{lib}`（uuid v4；不可改）
    #[serde(default)]
    pub lib: String,
    /// 本机设备 `{dev}`（uuid v4；不可改）
    #[serde(default)]
    pub device: String,
    /// **水位向量**：每设备**已消费到第几段**（§4.1 第 1 步）
    ///
    /// 水位是「元数据已消费到哪」，**与内容是否下载无关**（§4.1 第 6 步）。
    #[serde(default)]
    pub watermark: BTreeMap<String, u64>,
    /// **本地基点覆盖向量**（§4.1 第 7 步第 3 条：推进基点）
    ///
    /// 基点**单调不回退**（INV23）：推进前必须检查快照覆盖向量不低于本基点。
    #[serde(default)]
    pub base_coverage: BTreeMap<String, u64>,
    /// **基点规范状态**（逐篇）—— 重算的起点（INV18）
    #[serde(default)]
    pub base_notes: BTreeMap<String, NoteState>,
    /// **镜像**：设备 → 基点之后已消费的记录（按段记号）
    ///
    /// 重算与重裁决的**同一份原料** ⇒ 裁剪必须与基点推进绑定（INV22）。
    #[serde(default)]
    pub mirror: BTreeMap<String, Vec<MirrorEntry>>,
    /// 每篇 base（§5.5）
    #[serde(default)]
    pub notes: BTreeMap<String, NoteBase>,
    /// **云端墓碑**（guid → rev），**永不剪除**（INV14 / H2）
    #[serde(default)]
    pub tombstones: BTreeMap<String, u64>,
    /// 待铸队列 + 已冻结未确认段（§4.4）
    #[serde(default)]
    pub outbox: Outbox,
    /// 同步计数（镜像裁剪检查频率：每 10 次，§10）
    #[serde(default)]
    pub sync_count: u64,
    /// **本机 `state.json` 的 `log_floor`**（压缩后自己调高；**所有权不越界**）
    #[serde(default)]
    pub device_log_floor: u64,
    /// **本机已封存的最高日志段号**（`devices/{dev}/log/{seq}.jsonl` 的 seq）
    ///
    /// ⚠️ **段号必须单调递增**：段对象**不可变**（INV8），同一段号覆盖写 = 抹掉历史。
    /// 云端 `state.json` 的 `last_seq` 是权威，但**本机自己也必须记住** ——
    /// 「PUT 段成功、PUT state.json 前进程被杀」时云端 `last_seq` 还停在旧值，
    /// 只信云端就会**覆盖写刚封存的那一段**（历史丢失）。
    #[serde(default)]
    pub device_last_seq: u64,
    /// 本地磁盘指纹（3′ 判定；**指纹缺失的篇不参与 3′**，F3）
    #[serde(default)]
    pub fingerprints: BTreeMap<String, Fingerprint>,
}

impl LocalState {
    /// 新建本地状态
    pub fn new(user: &str, lib: &str, device: &str) -> Self {
        Self {
            v: LOCAL_STATE_VERSION,
            user: user.to_string(),
            lib: lib.to_string(),
            device: device.to_string(),
            watermark: BTreeMap::new(),
            base_coverage: BTreeMap::new(),
            base_notes: BTreeMap::new(),
            mirror: BTreeMap::new(),
            notes: BTreeMap::new(),
            tombstones: BTreeMap::new(),
            outbox: Outbox::new(),
            sync_count: 0,
            device_log_floor: 0,
            device_last_seq: 0,
            fingerprints: BTreeMap::new(),
        }
    }

    /// 某篇的 base（不存在则给默认）
    pub fn note_base(&self, guid: &str) -> NoteBase {
        self.notes.get(guid).cloned().unwrap_or_default()
    }

    /// 某篇的**基点规范状态**（不存在则空）
    pub fn base_note(&self, guid: &str) -> NoteState {
        self.base_notes.get(guid).cloned().unwrap_or_else(NoteState::empty)
    }

    /// 镜像里某篇的全部记录（跨设备，按规范序升序）
    pub fn mirror_records_for(&self, guid: &str) -> Vec<LogRecord> {
        let mut out: Vec<LogRecord> = self
            .mirror
            .values()
            .flat_map(|v| v.iter())
            .filter(|e| e.record.guid == guid)
            .map(|e| e.record.clone())
            .collect();
        out.sort_by(|a, b| LogRecord::cmp_canonical(a, b));
        out
    }

    /// **重算**（INV18）：`规范状态 = fold(基点状态 + 其后全部已消费记录)`
    ///
    /// 只合并 `rev > base_rev` 的记录 —— `rev ≤ base_rev` 的**迟到记录**走
    /// §5.4 重裁决（`swap`）路径，不在这里混入。
    pub fn recompute(
        &self,
        guid: &str,
        tree_of: &mut dyn FnMut(&str) -> Option<Tree>,
    ) -> NoteState {
        let mut state = self.base_note(guid);
        let mut recs = self.mirror_records_for(guid);
        recs.sort_by(|a, b| LogRecord::cmp_canonical(a, b));
        let mut groups: BTreeMap<u64, Vec<LogRecord>> = BTreeMap::new();
        for r in recs {
            if r.rev > state.rev {
                groups.entry(r.rev).or_default().push(r);
            }
        }
        for (_rev, g) in groups {
            let refs: Vec<&LogRecord> = g.iter().collect();
            state = merge(&state, &refs, &mut *tree_of);
        }
        state
    }

    /// **全量重放**（冷启动兜底：§8.5「从各设备最老段全量重放」）
    pub fn replay_all(
        records: &[LogRecord],
        tree_of: &mut dyn FnMut(&str) -> Option<Tree>,
    ) -> BTreeMap<String, NoteState> {
        let mut guids: Vec<String> = records.iter().map(|r| r.guid.clone()).collect();
        guids.sort();
        guids.dedup();
        let mut out = BTreeMap::new();
        for g in guids {
            let st = fold(records, &g, &mut *tree_of);
            out.insert(g, st);
        }
        out
    }

    /// **推进水位**（§4.1 第 6 步）
    pub fn advance_watermark(&mut self, device: &str, seq: u64) {
        let e = self.watermark.entry(device.to_string()).or_insert(0);
        if seq > *e {
            *e = seq;
        }
    }

    /// 某设备的镜像记录（已消费、基点之后）
    pub fn mirror_of(&self, device: &str) -> &[MirrorEntry] {
        self.mirror
            .get(device)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// **追加镜像记录**（相位 A 消费日志段后调用）
    ///
    /// `seq` = 该记录所属段号（裁剪要用）。
    pub fn push_mirror(&mut self, device: &str, seq: u64, records: Vec<LogRecord>) {
        let v = self.mirror.entry(device.to_string()).or_default();
        v.extend(
            records
                .into_iter()
                .map(|record| MirrorEntry { seq, record }),
        );
    }

    /// **裁剪镜像**（§4.1 第 7 步第 4 条 / INV22）
    ///
    /// **只裁已进入基点的部分**：某设备 `d` 的记录若 `seq ≤ base_coverage[d]` ⇒ 已进基点 ⇒ 可裁；
    /// `seq > base_coverage[d]` 的记录**必须留着**（基点之后的记录是重算与重裁决的原料）。
    ///
    /// ⚠️ 调用方必须**先折叠快照 → 再推进基点 → 最后才裁剪**（§4.1 第 7 步第 2/3/4 条）。
    /// 顺序颠倒 ⇒ 裁掉未进基点的记录 ⇒ INV18 破。
    pub fn trim_mirror_to_base(&mut self) {
        let base = self.base_coverage.clone();
        for (dev, entries) in self.mirror.iter_mut() {
            let floor = base.get(dev).copied().unwrap_or(0);
            entries.retain(|e| e.seq > floor);
        }
        self.mirror.retain(|_, v| !v.is_empty());
    }

    /// **应用快照**（§4.1 第 7 步第 2 条 / §4.3 冷启动）
    ///
    /// 两条硬规则：
    /// 1. **只增不删**（INV11）：快照只**补充与更新**元数据，**绝不删除**本地已有的笔记；
    /// 2. **逐篇 rev 不得回退**：`快照.notes[g].rev < 本地已折叠 rev` ⇒ 该篇**不得**用快照覆盖。
    pub fn apply_snapshot(&mut self, snap: &Snapshot) {
        for (guid, sn) in &snap.notes {
            let cur = self.notes.get(guid).cloned();
            let cur_rev = cur.as_ref().map(|c| c.base_rev).unwrap_or(0);
            if sn.rev < cur_rev {
                // 快照更旧 ⇒ 不用它覆盖（否则逐篇 rev 回退）
                continue;
            }
            // **已有本地判定基线 ⇒ 只推进 `known_max_rev`，绝不改写 base_*
            // （`base_rev` / `base_tree` / `base_title` / `base_parent` / `base_tags`）**。
            //
            // `notes[guid]` 是 §5.5 判定表的「上次同步时本地内容真正对齐的状态」：
            // 若在这里把基线抬到快照值（= 远端最新），本地内容还停在旧版就会在
            // `is_dirty()` 里被误判成「本地脏」⇒ 相位 B 拒绝下行新正文 ⇒ 相位 C
            // 再以「远端最新 tree」为 base 走 rebase，把本地旧版当本地改动铸成
            // `rev+1` 上行，**静默覆盖远端改动**（2026-12-27 实测：强制压缩后过期
            // 设备冷启动，桌面 3 天内的编辑被回退成旧正文；过期脏设备则 2026-11-22
            // 那种「远端改动既没合并也没冲突副本」再现）。
            //
            // 正确路径：基线保持旧值 ⇒ 相位 B 判「不脏的只是落后」并下行落地
            // (`adopt_base`)，或判「真的脏」并走相位 C 的真冲突 rebase（base 取
            // 冷启动前捕获的旧基点树）。
            let has_local_base = cur
                .as_ref()
                .map(|c| c.base_rev > 0 || c.base_tree.is_some())
                .unwrap_or(false);
            if has_local_base {
                let mut nb = cur.unwrap_or_default();
                nb.known_max_rev = nb.known_max_rev.max(sn.rev);
                self.notes.insert(guid.clone(), nb);
            } else {
                // 从未有过本地基线（新设备 / 从未物化过的篇）⇒ 采用快照作为基线。
                let mut nb = cur.unwrap_or_default();
                if sn.rev >= nb.base_rev {
                    nb.base_rev = sn.rev;
                }
                // **base_tree 必须存 hash 形态**（P0-B 连带修复）：快照里存的是 tree **id**
                // （`{hh}/{hash}`），而 `is_dirty()` / 判定表比的都是 **hash**（64 hex）。
                // 直接存 id ⇒ 冷启动设备上恒不匹配 ⇒ 物化/对齐后第一轮相位 C 全量重铸。
                // 优先用内联 `files[]` 重建的规范树取 hash；空树回退到约定常量（§5.3 S5）。
                if let Some(t) = sn.canonical_tree() {
                    nb.base_tree = Some(t.hash());
                } else if sn.tree.is_some() {
                    nb.base_tree = Some(crate::objstore::model::EMPTY_TREE_HASH.to_string());
                }
                // **元数据基线对齐到快照值**（D5 同源）：快照是该篇的权威元数据点，
                // 不对齐 ⇒ 冷启动后第一轮相位 C 把「本地 title != None 基线」判成
                // 元数据脏 ⇒ 全量重铸（rev 无限增长）。
                if sn.title.is_some() {
                    nb.base_title = sn.title.clone();
                }
                if sn.parent.is_some() {
                    nb.base_parent = sn.parent.clone();
                }
                // 标签同源（元数据基线 = 快照值），空集合归一为 None
                nb.base_tags = norm_tags(&sn.tags);
                if sn.deleted {
                    nb.deleted = true;
                }
                nb.known_max_rev = nb.known_max_rev.max(sn.rev);
                self.notes.insert(guid.clone(), nb);
            }
            // 基点状态（重算起点）
            let mut st = NoteState {
                rev: sn.rev,
                tree: sn.canonical_tree(),
                deleted: sn.deleted,
                title: sn.title.clone(),
                parent: sn.parent.clone(),
                tags: sn.tags.clone(),
                size: sn.size,
                conflicts: sn.conflicts.clone(),
                groups: sn.groups.clone(),
            };
            if st.tree.is_none() && sn.files.is_empty() && sn.tree.is_none() {
                st.tree = None;
            }
            self.base_notes.insert(guid.clone(), st);
        }
        // 墓碑：云端墓碑**永不剪除**（INV14）⇒ 只增不覆盖
        for (guid, rev) in &snap.deleted {
            let e = self.tombstones.entry(guid.clone()).or_insert(*rev);
            if *rev > *e {
                *e = *rev;
            }
        }
        // 覆盖向量：基点**单调不回退**（INV23）⇒ 只在不低于本基点时推进
        if crate::objstore::snapshot::coverage_ge(&snap.coverage, &self.base_coverage) {
            self.base_coverage = snap.coverage.clone();
        }
        // 水位：快照覆盖即已消费（§4.3：冷启动后 `watermark = v`）
        for (dev, seq) in &snap.coverage {
            self.advance_watermark(dev, *seq);
        }
    }

    /// **清空本地同步状态**（改配置指向已有数据 ⇒ 「本地会清空，以云存储上内容为准」）
    pub fn reset_for_rebind(&mut self, user: &str, lib: &str) {
        let device = self.device.clone();
        *self = LocalState::new(user, lib, &device);
    }

    /// 序列化（落盘）
    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec_pretty(self).unwrap_or_default()
    }

    /// 反序列化（读盘）
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let s: LocalState = serde_json::from_slice(bytes)
            .map_err(|e| format!("OBJ_LOCAL_STATE_PARSE: 解析本地同步状态失败: {e}"))?;
        if s.v != LOCAL_STATE_VERSION {
            return Err(format!(
                "OBJ_LOCAL_STATE_PARSE: 不支持的本地状态版本 {}",
                s.v
            ));
        }
        Ok(s)
    }

    /// **本地状态文件路径**（`~/.zhiluo/objstate.json`）
    pub fn path_in(home: &Path) -> PathBuf {
        home.join(LOCAL_STATE_FILE)
    }

    /// 从磁盘读（不存在 ⇒ `None`）
    pub fn load(home: &Path) -> Result<Option<Self>, String> {
        let p = Self::path_in(home);
        if !p.exists() {
            return Ok(None);
        }
        let bytes = std::fs::read(&p)
            .map_err(|e| format!("OBJ_LOCAL_STATE_IO: 读取 {} 失败: {e}", p.display()))?;
        Ok(Some(Self::from_bytes(&bytes)?))
    }

    /// 落盘（**原子写**：先写临时文件再 rename ⇒ 崩在中间不留半个状态文件）
    pub fn save(&self, home: &Path) -> Result<(), String> {
        let p = Self::path_in(home);
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("OBJ_LOCAL_STATE_IO: 创建 {} 失败: {e}", dir.display()))?;
        }
        let tmp = p.with_extension("json.tmp");
        std::fs::write(&tmp, self.to_bytes())
            .map_err(|e| format!("OBJ_LOCAL_STATE_IO: 写 {} 失败: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &p)
            .map_err(|e| format!("OBJ_LOCAL_STATE_IO: 重命名到 {} 失败: {e}", p.display()))?;
        Ok(())
    }
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;
    use crate::objstore::canonical::put_record;
    use crate::objstore::model::Tree;

    fn dev(n: u8) -> String {
        format!("9f2c4e18-6b7a-4d31-a5e0-77c1d3b9{:04x}", n)
    }

    fn tree_of(_id: &str) -> Option<Tree> {
        None
    }

    #[test]
    fn test_state_json_roundtrip_and_field_order() {
        let mut s = DeviceState::new(&dev(1), "客厅的 MacBook", "macos");
        s.last_seq = 42;
        s.log_floor = 30;
        s.last_ts = "2026-11-08T13:20:11Z".into();
        let b = String::from_utf8(s.canonical_bytes().to_vec()).unwrap();
        let i_dev = b.find("\"device\"").unwrap();
        let i_seq = b.find("\"last_seq\"").unwrap();
        let i_floor = b.find("\"log_floor\"").unwrap();
        assert!(i_dev < i_seq && i_seq < i_floor, "{b}");
        let p = DeviceState::parse(&s.canonical_bytes()).unwrap();
        assert_eq!(p, s);
    }

    #[test]
    fn test_watermark_never_goes_backwards() {
        let mut st = LocalState::new("alice", "lib-1", &dev(1));
        st.advance_watermark("d1", 10);
        st.advance_watermark("d1", 5);
        assert_eq!(st.watermark.get("d1"), Some(&10));
    }

    #[test]
    fn test_recompute_is_base_plus_mirror() {
        let mut st = LocalState::new("alice", "lib-1", &dev(1));
        let r = put_record("g-1", 1, &dev(1), None, None);
        st.push_mirror(&dev(1), 1, vec![r.clone()]);
        let s = st.recompute("g-1", &mut tree_of);
        assert_eq!(s.rev, 1);
        assert!(st.base_note("g-1").rev == 0);
    }

    #[test]
    fn test_recompute_is_order_independent() {
        let a = put_record("g-1", 1, &dev(1), None, None);
        let b = put_record("g-1", 2, &dev(2), None, None);
        let mut s1 = LocalState::new("alice", "lib-1", &dev(1));
        s1.push_mirror(&dev(1), 1, vec![a.clone(), b.clone()]);
        let mut s2 = LocalState::new("alice", "lib-1", &dev(1));
        s2.push_mirror(&dev(2), 1, vec![b, a.clone()]);
        let r1 = s1.recompute("g-1", &mut tree_of);
        let r2 = s2.recompute("g-1", &mut tree_of);
        assert_eq!(r1.rev, r2.rev);
        assert_eq!(r1.state_hash(), r2.state_hash());
    }

    #[test]
    fn test_trim_mirror_only_removes_records_inside_base() {
        // INV22：只裁「已进入基点」的部分；基点之后的记录必须留着
        let mut st = LocalState::new("alice", "lib-1", &dev(1));
        st.push_mirror(&dev(1), 1, vec![put_record("g-1", 1, &dev(1), None, None)]);
        st.push_mirror(&dev(1), 5, vec![put_record("g-1", 5, &dev(1), None, None)]);
        st.push_mirror(&dev(1), 9, vec![put_record("g-1", 9, &dev(1), None, None)]);
        st.base_coverage.insert(dev(1), 5);
        st.trim_mirror_to_base();
        let seqs: Vec<u64> = st.mirror_of(&dev(1)).iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![9], "只该裁掉 seq ≤ 5 的部分");
    }

    #[test]
    fn test_apply_snapshot_never_deletes_local_notes() {
        // INV11：快照只补充/更新，绝不删除本地笔记
        let mut st = LocalState::new("alice", "lib-1", &dev(1));
        st.notes.insert("local-only".into(), NoteBase::default());
        let snap = Snapshot::new(
            BTreeMap::from([(dev(1), 5u64)]),
            BTreeMap::from([(
                "g-remote".to_string(),
                crate::objstore::snapshot::SnapshotNote {
                    rev: 3,
                    tree: Some("ab/ab12".into()),
                    title: Some("t".into()),
                    parent: None,
                    tags: None,
                    size: Some(1),
                    deleted: false,
                    files: vec![],
                    groups: vec![],
                    conflicts: vec![],
                },
            )]),
            BTreeMap::new(),
        );
        st.apply_snapshot(&snap);
        assert!(st.notes.contains_key("local-only"), "本地笔记不得被快照删除");
        assert!(st.notes.contains_key("g-remote"));
    }

    #[test]
    fn test_apply_snapshot_does_not_rewind_per_note_rev() {
        let mut st = LocalState::new("alice", "lib-1", &dev(1));
        st.notes.insert(
            "g-1".into(),
            NoteBase {
                base_rev: 9,
                base_tree: Some("ab/newer".into()),
                ..Default::default()
            },
        );
        let snap = Snapshot::new(
            BTreeMap::new(),
            BTreeMap::from([(
                "g-1".to_string(),
                crate::objstore::snapshot::SnapshotNote {
                    rev: 4,
                    tree: Some("ab/older".into()),
                    title: None,
                    parent: None,
                    tags: None,
                    size: None,
                    deleted: false,
                    files: vec![],
                    groups: vec![],
                    conflicts: vec![],
                },
            )]),
            BTreeMap::new(),
        );
        st.apply_snapshot(&snap);
        let nb = st.note_base("g-1");
        assert_eq!(nb.base_rev, 9, "逐篇 rev 不得回退");
        assert_eq!(nb.base_tree.as_deref(), Some("ab/newer"));
    }

    #[test]
    fn test_base_coverage_never_regresses() {
        // INV23：基点单调不回退
        let mut st = LocalState::new("alice", "lib-1", &dev(1));
        st.base_coverage.insert(dev(1), 10);
        let snap = Snapshot::new(
            BTreeMap::from([(dev(1), 3u64)]),
            BTreeMap::new(),
            BTreeMap::new(),
        );
        st.apply_snapshot(&snap);
        assert_eq!(st.base_coverage.get(&dev(1)), Some(&10));
    }

    #[test]
    fn test_tombstones_are_never_pruned() {
        let mut st = LocalState::new("alice", "lib-1", &dev(1));
        let snap = Snapshot::new(
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::from([("g-7001".to_string(), 12u64)]),
        );
        st.apply_snapshot(&snap);
        assert_eq!(st.tombstones.get("g-7001"), Some(&12));
        // 另一份更旧的快照不得把墓碑 rev 改小
        let snap2 = Snapshot::new(
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::from([("g-7001".to_string(), 3u64)]),
        );
        st.apply_snapshot(&snap2);
        assert_eq!(st.tombstones.get("g-7001"), Some(&12));
    }

    #[test]
    fn test_next_rev_is_max_known_plus_one() {
        let nb = NoteBase {
            base_rev: 3,
            known_max_rev: 9,
            ..Default::default()
        };
        assert_eq!(nb.next_rev(), 10);
    }

    #[test]
    fn test_save_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!("objstate-test-{}", std::process::id()));
        let mut st = LocalState::new("alice", "lib-1", &dev(1));
        st.advance_watermark("d1", 7);
        st.save(&dir).unwrap();
        let back = LocalState::load(&dir).unwrap().unwrap();
        assert_eq!(back.watermark.get("d1"), Some(&7));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
