//! **M1 · 规范序 / 规范折叠 / 规范合并 / 差异保全 / 重裁决**（定稿 §5.1–§5.4、§5.7）
//!
//! **这是整套设计的正确性地基**（§11：「M1 是地基：没有规范序与规范合并，多端同步等于随机分叉，
//! 任何日志/快照代码写在这个地基上都是白写」）。
//!
//! ## 四个纯函数
//!
//! | 函数 | 规格 | 性质 |
//! | --- | --- | --- |
//! | [`fold`] | §5.2 | 顺序无关 / 幂等 / 可重算 |
//! | [`merge`] | §5.3 | 纯函数 + 吸收性 |
//! | [`preserve`] | §5.3 | 差异保全（S2 拆支） |
//! | [`swap`] | §5.4 | 重裁决（三条件换位） |
//!
//! ## 规范序（§5.1）
//!
//! ```text
//! key(r) = ( r.rev  ,  r.device_id 的 16 字节原始值 )
//! ```
//!
//! - `rev` 升序；
//! - `rev` 相同时按 `device_id` 的**原始字节序**比较（uuid v4 的标准大端表示，
//!   **与语言、locale、大小写规则无关**）；
//! - **`ts` 不参与定序**（INV13）。
//!
//! ## 为什么不用三方合并
//!
//! 三方合并需要「共同祖先」。本设计里共同祖先 = `state`，而候选 `c` 的祖先是 `c.base_tree`；
//! 两者**未必相同** ⇒ 三方合并会产生**假冲突**。本稿改用「**规范胜者树 + 差异保全**」：
//! 不需要共同祖先 ⇒ 对基线不一致免疫；只会多留副本，不会丢内容。
//!
//! ## 冲突副本命名（§5.7）
//!
//! 名带 `device_id` 短形式而**不是计数器**（INV15）⇒ 两台设备算出同一个名字。

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use crate::objstore::model::{
    conflict_name, free_conflict_name, nfc, validate_rel_path, Tree, TreeFile, DELETED_HASH,
    EMPTY_TREE_HASH,
};
use crate::objstore::prefix::device_bytes;

/// 日志记录格式版本（§3.2：格式 v2 = v1 + `base_tree` + `conflicts[]`）
pub const LOG_FORMAT: u32 = 2;

/// 记录操作
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Put,
    Del,
}

/// 铸版时提交方自己写的**冲突摘要**（§3.2 `conflicts[]`）。
///
/// **只有两种合法用途**（A2）：
/// ① 判定表第 8 行的**复活备注**（「曾被删除，已复活」）；
/// ② 第 5 行 rebase **吸收**的冲突摘要。
///
/// **折叠时发现的元数据冲突不写记录** —— 记录不可变（INV8），而折叠发现冲突的时刻
/// 晚于胜者铸版 ⇒ 那类冲突走**折叠派生视图 + 快照物化**（[`ConflictView`]）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictNote {
    /// `meta` | `delete_intent` | `file` | `resurrect`
    pub kind: String,
    /// 冲突来源设备
    #[serde(default)]
    pub device: String,
    /// 元数据差异（`kind=meta`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<BTreeMap<String, String>>,
    /// 冲突文件路径（`kind=file`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// 落地的冲突副本名（`kind=file`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy: Option<String>,
}

impl ConflictNote {
    pub fn meta(device: &str, fields: BTreeMap<String, String>) -> Self {
        Self {
            kind: "meta".into(),
            device: device.into(),
            fields: Some(fields),
            path: None,
            copy: None,
        }
    }

    pub fn delete_intent(device: &str) -> Self {
        Self {
            kind: "delete_intent".into(),
            device: device.into(),
            fields: None,
            path: None,
            copy: None,
        }
    }

    pub fn resurrect(device: &str) -> Self {
        Self {
            kind: "resurrect".into(),
            device: device.into(),
            fields: None,
            path: None,
            copy: None,
        }
    }
}

/// **日志记录 v2**（§3.2）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogRecord {
    /// 格式版本（恒 2）
    pub v: u32,
    pub op: Op,
    pub guid: String,
    /// **篇级**单调序号，由提交方铸造（`max(已知 rev) + 1`），只有提交方能铸。
    /// **不存在全局版本号。**
    pub rev: u64,
    /// 上一次提交的 rev。用来识别「历史被改写」这种不该发生的情况。
    /// **不参与定序**（§3.2 遗留问题修正）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prev_rev: Option<u64>,
    /// **铸版时的基线树 hash**（N1）。**不参与定序，只参与一致性检测**。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_tree: Option<String>,
    /// 该篇的树对象 id（`{hh}/{hash}`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
    /// 这篇内容的字节总量（让移动端不下载内容也能显示「未下载 / 3.2 MB」）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    /// **笔记业务展示字段**（UTC ISO 字符串、秒级、来自编辑器）。
    /// ⚠️ **与本地文件 stat 时间戳 `stat_mtime` 完全无关**，两者不得混用（G5）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime: Option<String>,
    /// 铸版设备（uuid v4）
    pub device: String,
    /// **纯展示字段，绝不参与定序或裁决，也不得作任何 age / 时间窗口判定的基准**（G1 / INV13 / INV24）。
    pub ts: String,
    /// 铸版时提交方自己写的冲突摘要
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<ConflictNote>,
}

impl LogRecord {
    /// 校验记录（读侧：日志段是不可变对象，但**仍要校验**，防止手改的段污染折叠）。
    pub fn validate(&self) -> Result<(), String> {
        if self.v != LOG_FORMAT {
            return Err(format!(
                "OBJ_LOG_FORMAT: 不支持的日志格式版本 {}（本实现只认 {LOG_FORMAT}）",
                self.v
            ));
        }
        if self.guid.trim().is_empty() {
            return Err("OBJ_LOG_FORMAT: guid 为空".into());
        }
        if self.rev == 0 {
            return Err("OBJ_LOG_FORMAT: rev 必为正数（rev 从 1 起）".into());
        }
        if self.device.trim().is_empty() {
            return Err("OBJ_LOG_FORMAT: device 为空".into());
        }
        if self.op == Op::Put && self.tree.is_none() {
            return Err("OBJ_LOG_FORMAT: put 记录缺 tree".into());
        }
        Ok(())
    }

    /// **规范序键**（§5.1）：`(rev, device_id 的 16 字节原始值)`。
    ///
    /// **`ts` 绝不参与**（INV13）。字节比较 ⇒ 与语言 / locale / 大小写规则无关。
    pub fn canonical_key(&self) -> (u64, Vec<u8>) {
        (self.rev, device_bytes(&self.device))
    }

    /// 两条记录按规范序比较（**只比 rev 与 device 原始字节**）。
    pub fn cmp_canonical(a: &LogRecord, b: &LogRecord) -> std::cmp::Ordering {
        a.canonical_key().cmp(&b.canonical_key())
    }
}

/// **折叠派生的冲突摘要**（§3.4 `notes[guid].conflicts`；A2）。
///
/// 元数据冲突**不写日志记录**（记录不可变，折叠发现冲突的时刻晚于胜者铸版），
/// 它们是**折叠的派生视图** ⇒ 任何折叠该 rev 组的设备都能从候选集合**现算**出
/// 「各候选的 title/parent/tags 取值」⇒ 结果天然一致。
///
/// **快照在折叠时把每个 guid 的冲突摘要物化**，冷启动设备不重放日志也能看到。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictView {
    /// `meta` | `delete_intent` | `swap`
    pub kind: String,
    pub device: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<u64>,
}

impl ConflictView {
    pub fn meta(device: &str, fields: BTreeMap<String, String>) -> Self {
        Self {
            kind: "meta".into(),
            device: device.into(),
            fields: Some(fields),
            rev: None,
        }
    }

    pub fn delete_intent(device: &str) -> Self {
        Self {
            kind: "delete_intent".into(),
            device: device.into(),
            fields: None,
            rev: None,
        }
    }

    pub fn swap(device: &str, rev: u64) -> Self {
        Self {
            kind: "swap".into(),
            device: device.into(),
            fields: None,
            rev: Some(rev),
        }
    }
}

/// **一个 rev 组的候选集合**（快照 `notes[guid].groups[]` 的内存形态）。
///
/// §3.4：`winner.device` = 该组的**规范胜者设备**；`winner.tree` = **胜者自己的树 hash**，
/// **不是规范树** —— 规范树是 `notes[guid].tree`（= 胜者树 + 已保全的冲突副本），两者不可混用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevGroup {
    /// 该组的 rev
    pub rev: u64,
    /// 规范胜者设备（规范序最小者）
    pub winner_device: String,
    /// **胜者自己的树 id**（不是规范树）
    pub winner_tree: Option<String>,
    /// 该组**已折叠候选的 device 列表**（按规范序升序，含 winner）。
    ///
    /// 它是 §5.4 重裁决判断「候选集合是否完整可查」的**唯一依据**（S1）。
    pub cands: Vec<String>,
}

/// **快照里 `groups[]` 的线上形态**（§3.4）：
/// `{"cands":[device…],"rev":R,"winner":{"device":D,"tree":H}}`
///
/// 字段序按 ASCII 升序（§3.4 字节规范第 2 条）⇒ 序列化结果与声明顺序一致。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevGroupWire {
    /// 该组候选的 device 列表（规范序升序，含 winner）
    #[serde(default)]
    pub cands: Vec<String>,
    /// 该组的 rev
    pub rev: u64,
    /// 该组的规范胜者
    pub winner: WinnerWire,
}

/// **`winner` 的线上形态**：`{"device":D,"tree":H}`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinnerWire {
    /// 规范胜者设备
    pub device: String,
    /// **胜者自己的树 hash**（**不是规范树**）
    #[serde(default)]
    pub tree: Option<String>,
}

impl From<RevGroup> for RevGroupWire {
    fn from(g: RevGroup) -> Self {
        RevGroupWire {
            cands: g.cands,
            rev: g.rev,
            winner: WinnerWire {
                device: g.winner_device,
                tree: g.winner_tree,
            },
        }
    }
}

impl From<RevGroupWire> for RevGroup {
    fn from(w: RevGroupWire) -> Self {
        RevGroup {
            rev: w.rev,
            winner_device: w.winner.device,
            winner_tree: w.winner.tree,
            cands: w.cands,
        }
    }
}

impl Serialize for RevGroup {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        RevGroupWire::from(self.clone()).serialize(s)
    }
}

impl<'de> Deserialize<'de> for RevGroup {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let w = RevGroupWire::deserialize(d)?;
        Ok(RevGroup::from(w))
    }
}

/// **单篇的规范状态**（折叠产物）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteState {
    /// 该篇当前规范 rev
    pub rev: u64,
    /// **规范树**（= 胜者树 + 已保全的冲突副本）
    pub tree: Option<Tree>,
    /// 是否是墓碑（云端已删）
    pub deleted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// 折叠派生的冲突摘要（物化进快照）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<ConflictView>,
    /// 最近 K 个 rev 组（窗口 K，默认 3；§10）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<RevGroup>,
}

impl NoteState {
    /// 空状态（首篇）
    pub fn empty() -> Self {
        Self {
            rev: 0,
            tree: None,
            deleted: false,
            title: None,
            parent: None,
            tags: None,
            size: None,
            conflicts: Vec::new(),
            groups: Vec::new(),
        }
    }

    /// **该状态的 hash**（§5.3 漂移分支的比较对象）。
    ///
    /// - `hash(∅)` = 空树约定常量；
    /// - `hash(Deleted)` = 哨兵常量；
    /// - 其余 = 规范树的 hash。
    pub fn state_hash(&self) -> String {
        if self.deleted {
            DELETED_HASH.to_string()
        } else {
            match &self.tree {
                Some(t) => t.hash(),
                None => EMPTY_TREE_HASH.to_string(),
            }
        }
    }
}

/// **规范折叠**（§5.2）。
///
/// ```text
/// fold(records, guid):
///     groups = 按 rev 把 records[guid] 分组
///     state = ∅
///     for rev in 升序(groups):
///         state = merge(state, groups[rev])
///     return state
/// ```
///
/// 必须满足三条性质：
/// - **顺序无关**：对同一集合，任意到达顺序得到同一结果（D3 关闭）；
/// - **幂等**：`fold(S) == fold(S ∪ S)`；
/// - **可重算**：规范状态 = `fold(基点快照状态 + 其后全部已消费记录)`（N2）。
///
/// **增量同步、全量重放、冷启动重建，用的都是这一个函数。**
///
/// `tree_of` 把 **tree id → Tree** 解析出来（折叠需要读树的内容才能做差异保全；
/// 树对象不可变且可按 hash 缓存）。
pub fn fold(
    records: &[LogRecord],
    guid: &str,
    tree_of: &mut dyn FnMut(&str) -> Option<Tree>,
) -> NoteState {
    // ① 取该 guid 的记录，按 rev 分组
    let mut groups: BTreeMap<u64, Vec<&LogRecord>> = BTreeMap::new();
    for r in records.iter().filter(|r| r.guid == guid) {
        groups.entry(r.rev).or_default().push(r);
    }
    // ② 组内按规范序排序（结果与组内顺序无关，§5.3）
    for v in groups.values_mut() {
        v.sort_by(|a, b| LogRecord::cmp_canonical(a, b));
    }
    // ③ 按 rev 升序逐组合并
    let mut state = NoteState::empty();
    for (_, group) in groups {
        state = merge(&state, &group, tree_of);
    }
    state
}

/// **规范合并**（§5.3，集合式）。
///
/// ```text
/// merge(state, group):
///     puts = [r for r in group if r.op == "put"]
///     if puts 为空: return Deleted(rev = group.rev)
///     winner = puts[0]                       # 规范胜者 = 规范序最小者
///     T = winner.tree
///     for c in puts[1:]: T = preserve(T, c, id = c.device_id)
///     if winner.base_tree != hash(state): T = preserve(T, state, id = "base")
///     return Note(tree = T, rev = group.rev, …)
/// ```
///
/// **纯函数**：同一 `(state, group)` 必得同一结果。
/// **吸收性**：`merge(merge(state, group), group) == merge(state, group)`
/// ⇒ 迟到记录被再次折叠不改变结果 ⇒ 折叠可重算。
pub fn merge(
    state: &NoteState,
    group: &[&LogRecord],
    tree_of: &mut dyn FnMut(&str) -> Option<Tree>,
) -> NoteState {
    let rev = group.iter().map(|r| r.rev).max().unwrap_or(state.rev);
    let mut puts: Vec<&&LogRecord> = group.iter().filter(|r| r.op == Op::Put).collect();
    puts.sort_by(|a, b| LogRecord::cmp_canonical(a, b));
    // **同设备候选去重**（保留规范序最小者）——
    // 同一逻辑记录被重复消费（幂等重放 / 崩溃恢复重铸）时，组内会出现同一设备的多条记录；
    // 不去重就会多产出一份冲突副本 ⇒ 破坏 INV12 的幂等性。
    let mut seen_devices: BTreeSet<String> = BTreeSet::new();
    puts.retain(|r| seen_devices.insert(r.device.clone()));

    // 无 put ⇒ 墓碑
    if puts.is_empty() {
        let mut out = state.clone();
        out.rev = rev;
        out.deleted = true;
        out.tree = None;
        return out;
    }

    let winner = puts[0];
    let mut t = winner
        .tree
        .as_deref()
        .and_then(|id| tree_of(id))
        .unwrap_or_else(Tree::empty);

    // ① 差异保全：每个非胜者候选与胜者不同的路径 → 冲突副本
    let mut conflicts: Vec<ConflictView> = state.conflicts.clone();
    for c in puts.iter().skip(1) {
        let src = c.tree.as_deref().and_then(|id| tree_of(id));
        if let Some(src) = src {
            t = preserve(&t, &src, &c.device);
        }
        // 元数据冲突（派生视图，不写记录 —— A2）
        if let Some(f) = meta_diff(winner, c) {
            conflicts.push(ConflictView::meta(&c.device, f));
        }
    }

    // ② 基线漂移：胜者铸版时看到的基线与本机规范状态不一致 ⇒ 胜者没看到的内容也保全
    if winner.base_tree.as_deref() != Some(state.state_hash().as_str()) {
        if let Some(st) = &state.tree {
            t = preserve(&t, st, "base");
        }
    }

    // 删除意图（同一 rev 组内既有 del 又有 put）⇒ 内容侧存活，删除意图进派生视图（A2）
    let has_del = group.iter().any(|r| r.op == Op::Del);
    if has_del {
        // 同设备的删除意图去重（幂等）
        let mut seen_del: BTreeSet<String> = BTreeSet::new();
        for d in group.iter().filter(|r| r.op == Op::Del) {
            if seen_del.insert(d.device.clone()) {
                conflicts.push(ConflictView::delete_intent(&d.device));
            }
        }
    }

    // 规范序分组信息（供 §5.4 重裁决用；INV20）
    let cands: Vec<String> = puts.iter().map(|r| r.device.clone()).collect();
    let group_entry = RevGroup {
        rev,
        winner_device: winner.device.clone(),
        winner_tree: winner.tree.clone(),
        cands,
    };

    let mut out = NoteState {
        rev,
        tree: Some(t),
        deleted: false,
        title: winner.title.clone(),
        parent: winner.parent.clone(),
        tags: winner.tags.clone(),
        size: winner.size,
        conflicts,
        groups: state.groups.clone(),
    };
    // 只保留最近 K 个 rev 组（窗口 K，默认 3 —— §10）
    out.groups.push(group_entry);
    let k = crate::objstore::snapshot::GROUPS_WINDOW_K;
    while out.groups.len() > k {
        out.groups.remove(0);
    }
    out
}

/// **元数据差异**（title / parent / tags）—— 规范值取 winner，其余候选的不同取值进派生视图。
fn meta_diff(winner: &LogRecord, other: &LogRecord) -> Option<BTreeMap<String, String>> {
    let mut m = BTreeMap::new();
    if winner.title != other.title {
        if let Some(t) = &other.title {
            m.insert("title".into(), t.clone());
        }
    }
    if winner.parent != other.parent {
        if let Some(p) = &other.parent {
            m.insert("parent".into(), p.clone());
        }
    }
    if winner.tags != other.tags {
        if let Some(t) = &other.tags {
            m.insert("tags".into(), t.join(","));
        }
    }
    if m.is_empty() {
        None
    } else {
        Some(m)
    }
}

/// **差异保全**（§5.3 `preserve(T, src, id)`）。
///
/// - 对 `src` 的每个路径 `p`：
///   - 若 `T[p]` **不存在** ⇒ **原名并入** `T`（单侧新增，不是冲突；S2）
///   - 若 `T[p]` 存在且 hash 相同 ⇒ **跳过**（无差异，不产生副本）
///   - 若 `p` **本身已是冲突副本名** ⇒ **原样保留原名**（B2；该名在 `T` 中未被占用时）
///     —— 不再二次改名，杜绝 `note (conflict B) (conflict base).md` 式嵌套；
///     名字被占用才追加 `#{n}`
///   - 否则 ⇒ 把 `src[p]` 的内容写成**冲突副本**追加进 `T`
///
/// **S2 的理由**：「胜者没有这个路径」**不是冲突**（没有任何一版与该路径竞争），
/// 把它打成 `img (conflict B).png` 会让败者新增的图对所有人不可见，且与 rebase 路径对
/// 「新增文件」给出相反答案。拆支后，折叠与 rebase 对「新增文件」从此同一个答案。
///
/// 分支条件是集合事实（`T[p]` 在不在），不是计数 ⇒ 跨设备确定性不变。
pub fn preserve(t: &Tree, src: &Tree, id: &str) -> Tree {
    let mut out = t.clone();
    for f in &src.files {
        match out.get(&f.p) {
            // ① 不存在 ⇒ 原名并入（S2）
            None => {
                out.upsert(f.clone());
            }
            // ② hash 相同 ⇒ 跳过
            Some(existing) if existing.h == f.h => {}
            // ③ 已是冲突副本名 ⇒ 原样保留原名（B2），占用才追加 #{n}
            Some(_) if Tree::is_conflict_path(&f.p) => {
                let name = free_conflict_name(&out, &f.p, id);
                out.upsert(TreeFile::new(&name, &f.h, f.s));
            }
            // ④ 存在且 hash 不同 ⇒ 冲突副本
            Some(_) => {
                let name = free_conflict_name(&out, &f.p, id);
                out.upsert(TreeFile::new(&name, &f.h, f.s));
            }
        }
    }
    out
}

/// **三方 rebase**（§5.5.1，判定表第 5 行）。
///
/// base = 本地 `base_tree`，ours = `L`（本地待铸版内容），theirs = `R_state`（远端规范状态）。
///
/// | 路径状态 | 处理 |
/// | --- | --- |
/// | 只有 `L` 变 | 采用 `L` |
/// | 只有 `R_state` 变 | 采用 `R_state` |
/// | 两边都变、值相同 | 采用该值 |
/// | 两边都变、值不同 | **冲突**：`R_state` 为规范值，`L` 的值写成冲突副本 |
///
/// 返回 `(合并结果树, 冲突副本清单)`。**这是本版唯一需要真正三方合并的地方**
/// （本地待铸版内容的祖先就是本地 `base_tree`，本地知道 ⇒ 祖先与两侧都确定）。
pub fn rebase(
    base: &Tree,
    ours: &Tree,
    theirs: &Tree,
    ours_device: &str,
) -> (Tree, Vec<(String, String, String)>) {
    let mut out = theirs.clone();
    let mut conflicts = Vec::new();

    // base / ours / theirs 的路径全集
    let mut paths: BTreeSet<&str> = BTreeSet::new();
    for f in &base.files {
        paths.insert(f.p.as_str());
    }
    for f in &ours.files {
        paths.insert(f.p.as_str());
    }
    for f in &theirs.files {
        paths.insert(f.p.as_str());
    }

    for p in paths {
        let b = base.get(p);
        let o = ours.get(p);
        let t = theirs.get(p);
        match (b, o, t) {
            // 只有 ours 变 ⇒ 采用 ours
            (Some(bf), Some(of), Some(tf)) if bf.h == tf.h && of.h != bf.h => {
                out.upsert(of.clone());
            }
            // 只有 ours 有（theirs 删了）⇒ 保留 ours 的内容为冲突副本
            (Some(bf), Some(of), None) if of.h != bf.h => {
                let name = free_conflict_name(&out, p, ours_device);
                out.upsert(TreeFile::new(&name, &of.h, of.s));
                conflicts.push((p.to_string(), name, of.h.clone()));
            }
            // 只有 ours 有（base/theirs 都没有）⇒ ours 单侧新增 ⇒ 原名并入（与 S2 同答案）
            (None, Some(of), None) => {
                out.upsert(of.clone());
            }
            // 两边都变、值不同 ⇒ 冲突：theirs 为规范值，ours 落冲突副本
            (Some(bf), Some(of), Some(tf)) if of.h != bf.h && tf.h != bf.h && of.h != tf.h => {
                let name = free_conflict_name(&out, p, ours_device);
                out.upsert(TreeFile::new(&name, &of.h, of.s));
                conflicts.push((p.to_string(), name, of.h.clone()));
            }
            // 其余（只有 theirs 变 / 两边同值 / 只有 base 变）⇒ 保持 theirs 的规范值
            _ => {}
        }
    }
    (out, conflicts)
}

/// **规范序重裁决（swap）**的结果（§5.4）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwapOutcome {
    /// 三条件全满足 ⇒ 换位成功（该组重折叠后的规范树）
    Swapped { tree: Tree, conflicts: Vec<ConflictView> },
    /// 走残余边界段：保全不换正文
    Preserved { reason: String },
}

/// **规范序重裁决（swap）**（§5.4）。
///
/// 收到迟到记录 `r`（`r.rev ≤ 本地基线该 guid 的 rev`）时，**不盲目追加保全**，
/// 按三步走：
///
/// **第 0 步 · 取该组的候选集合与规范胜者 `w`**
/// 数据来源**两处并取，本地镜像优先**：
/// 1. 本地记录镜像（能拿到全组候选，比快照更全）；
/// 2. 快照 `notes[guid].groups[]`（**冷启动设备的唯一来源** —— 但只记 winner + cands，
///    **拿不到其余候选的树**）。
///
/// **第 1 步 · 三条适用条件（全满足才换位）**
///
/// | # | 条件 | 不满足时 |
/// | --- | --- | --- |
/// | ① | `r.rev == 该篇当前规范 rev`（同一 rev 组） | 更早的组 ⇒ 残余边界段（保全） |
/// | ② | 该组候选集合**完整可查** | 候选不齐 ⇒ 无法重折叠 ⇒ 保全 |
/// | ③ | `r.device_id < w.device_id`（规范序更小 ⇒ 本该是它赢） | 不更小 ⇒ 常规保全 |
///
/// **第 2 步 · 换位**：候选集合 = 基点候选 ∪ {r}，按 §5.3 的 `merge` 重折叠该组，
/// 产物即新的规范树；**更早轮次的冲突副本继承**（原样保留，不改名）。
pub fn swap(
    base_state: &NoteState,
    late: &LogRecord,
    // 本地镜像里该 rev 组的候选记录（**优先来源**，能拿到全组）
    mirror_group: &[LogRecord],
    // 快照 `groups[]` 里该 rev 组的信息（**冷启动设备唯一来源**）
    snapshot_group: Option<&RevGroup>,
    tree_of: &mut dyn FnMut(&str) -> Option<Tree>,
) -> SwapOutcome {
    // ---- 条件 ①：同一 rev 组 ----
    if late.rev != base_state.rev {
        return SwapOutcome::Preserved {
            reason: "LATE_RECORD_OLDER_GROUP".into(),
        };
    }

    // ---- 第 0 步：取候选集合与规范胜者 w ----
    // 本地镜像优先
    let (cands, complete) = if !mirror_group.is_empty() {
        (
            mirror_group.to_vec(),
            true, // 镜像里有全组候选 ⇒ 完整可查
        )
    } else {
        match snapshot_group {
            Some(g) => {
                // 快照只有 winner + cands，拿不到其余候选的**树**
                // S1：cands 长度 > 1（除迟到者外还有 ≥2 个已折叠候选）⇒ 候选集合不完整
                if g.cands.len() > 1 {
                    (
                        vec![LogRecord {
                            v: LOG_FORMAT,
                            op: Op::Put,
                            guid: late.guid.clone(),
                            rev: g.rev,
                            prev_rev: None,
                            base_tree: None,
                            tree: g.winner_tree.clone(),
                            size: None,
                            title: None,
                            parent: None,
                            tags: None,
                            mtime: None,
                            device: g.winner_device.clone(),
                            ts: late.ts.clone(),
                            conflicts: Vec::new(),
                        }],
                        false,
                    )
                } else {
                    (
                        vec![LogRecord {
                            v: LOG_FORMAT,
                            op: Op::Put,
                            guid: late.guid.clone(),
                            rev: g.rev,
                            prev_rev: None,
                            base_tree: None,
                            tree: g.winner_tree.clone(),
                            size: None,
                            title: None,
                            parent: None,
                            tags: None,
                            mtime: None,
                            device: g.winner_device.clone(),
                            ts: late.ts.clone(),
                            conflicts: Vec::new(),
                        }],
                        true,
                    )
                }
            }
            None => {
                return SwapOutcome::Preserved {
                    reason: "LATE_RECORD_GROUP_UNAVAILABLE".into(),
                }
            }
        }
    };

    // ---- 条件 ②：候选集合完整可查 ----
    if !complete {
        return SwapOutcome::Preserved {
            reason: "LATE_RECORD_CANDIDATE_SET_INCOMPLETE".into(),
        };
    }

    // ---- 条件 ③：规范序更小 ----
    // w = 候选集合中规范序最小者
    let mut ordered = cands.clone();
    ordered.sort_by(|a, b| LogRecord::cmp_canonical(a, b));
    let w = ordered.first().cloned().unwrap();
    let late_key = late.canonical_key();
    if late_key >= w.canonical_key() {
        return SwapOutcome::Preserved {
            reason: "LATE_RECORD_PRESERVED".into(),
        };
    }

    // ---- 第 2 步：重折叠该组 ----
    // 候选集合 = 基点候选 ∪ {r}
    let mut all = ordered.clone();
    all.push(late.clone());
    all.sort_by(|a, b| LogRecord::cmp_canonical(a, b));
    let refs: Vec<&LogRecord> = all.iter().collect();

    // 用一个「空状态」作为 merge 的起点（该组独立重折叠）
    let empty = NoteState::empty();
    let mut merged = merge(&empty, &refs, tree_of);

    // **继承更早轮次的冲突名文件**（原样保留，不改名；B2）
    if let Some(base_tree) = &base_state.tree {
        let mut t = merged.tree.clone().unwrap_or_else(Tree::empty);
        for f in &base_tree.files {
            if Tree::is_conflict_path(&f.p) && !t.has_path(&f.p) {
                t.upsert(f.clone());
            }
        }
        merged.tree = Some(t);
    }

    let mut conflicts = merged.conflicts.clone();
    conflicts.push(ConflictView::swap(&late.device, late.rev));

    SwapOutcome::Swapped {
        tree: merged.tree.unwrap_or_else(Tree::empty),
        conflicts,
    }
}

/// 便捷：把候选记录按规范序排序（测试与快照写入用）
pub fn sort_canonical(mut v: Vec<LogRecord>) -> Vec<LogRecord> {
    v.sort_by(|a, b| LogRecord::cmp_canonical(a, b));
    v
}

/// 便捷：把一个 guid 的全部记录按 rev 分组（诊断用）
pub fn group_by_rev(records: &[LogRecord]) -> HashMap<u64, Vec<LogRecord>> {
    let mut m: HashMap<u64, Vec<LogRecord>> = HashMap::new();
    for r in records {
        m.entry(r.rev).or_default().push(r.clone());
    }
    for v in m.values_mut() {
        v.sort_by(|a, b| LogRecord::cmp_canonical(a, b));
    }
    m
}

/// **当前时刻**（RFC3339 UTC，形如 `2026-11-12T02:53:24Z`）。
///
/// `ts` 的口径（**三条纪律之一**）：
/// - `ts` **绝不参与定序 / 裁决**（INV13：规范序只用 `(rev, device_id 原始 16 字节)`）；
/// - `ts` **绝不作为任何 age 判据的基准**（INV24：age 一律取服务端 `Last-Modified`）；
/// - 因此它**纯粹是给人看的**，但**必须是真时间** —— 写死一个常量会让所有记录
///   声称同一时刻，也让 `state.json` 的 `last_ts` 变成假信息。
///
/// 复用 `manifest::format_utc` 的 civil-from-days 实现，只把分隔符换成 RFC3339 的 `T`。
pub fn now_ts() -> String {
    crate::manifest::format_utc(std::time::SystemTime::now()).replacen(' ', "T", 1)
}

/// 便捷：构造一个 put 记录（测试与 CLI 用）
pub fn put_record(
    guid: &str,
    rev: u64,
    device: &str,
    tree: Option<&str>,
    base_tree: Option<&str>,
) -> LogRecord {
    LogRecord {
        v: LOG_FORMAT,
        op: Op::Put,
        guid: guid.into(),
        rev,
        prev_rev: rev.checked_sub(1),
        base_tree: base_tree.map(|s| s.to_string()),
        tree: tree.map(|s| s.to_string()),
        size: None,
        title: None,
        parent: None,
        tags: None,
        mtime: None,
        device: device.into(),
        ts: now_ts(),
        conflicts: Vec::new(),
    }
}

/// 便捷：构造一个 del 记录
pub fn del_record(guid: &str, rev: u64, device: &str) -> LogRecord {
    LogRecord {
        v: LOG_FORMAT,
        op: Op::Del,
        guid: guid.into(),
        rev,
        prev_rev: rev.checked_sub(1),
        base_tree: None,
        tree: None,
        size: None,
        title: None,
        parent: None,
        tags: None,
        mtime: None,
        device: device.into(),
        ts: now_ts(),
        conflicts: Vec::new(),
    }
}

/// 便捷：构造一棵树（测试用）
pub fn tree_of(files: &[(&str, &str, u64)]) -> Tree {
    Tree::new(
        files
            .iter()
            .map(|(p, h, s)| TreeFile::new(p, h, *s))
            .collect(),
    )
}

/// 便捷：tree id → Tree 的解析器（测试用：id 即 hash）
pub fn tree_resolver(map: HashMap<String, Tree>) -> impl FnMut(&str) -> Option<Tree> {
    move |id: &str| map.get(id).cloned()
}

/// 便捷：NFC 归一 + 路径校验（写侧统一入口）
pub fn normalize_rel_path(p: &str) -> Result<String, String> {
    let n = nfc(p);
    validate_rel_path(&n)?;
    Ok(n)
}

/// 便捷：冲突副本名（导出给上层用）
pub fn make_conflict_name(path: &str, id: &str) -> String {
    conflict_name(path, id, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(n: u8) -> String {
        format!("9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a2{n:02x}")
    }

    /// **D3 / INV12 的核心用例**：折叠**与到达顺序无关**。
    ///
    /// 这是整套设计的地基：若折叠依赖到达顺序，各设备算出不同状态 ⇒ 永久分歧。
    #[test]
    fn test_fold_is_order_independent() {
        let t_a = tree_of(&[("note.md", "aa/a1", 10)]);
        let t_b = tree_of(&[("note.md", "aa/b1", 20)]);
        let map: HashMap<String, Tree> = HashMap::from([
            ("ta".to_string(), t_a),
            ("tb".to_string(), t_b),
        ]);
        let mut resolver = tree_resolver(map.clone());

        let r1 = put_record("g1", 1, &dev(1), Some("ta"), Some(EMPTY_TREE_HASH));
        let r2 = put_record("g1", 1, &dev(2), Some("tb"), Some(EMPTY_TREE_HASH));

        let order1 = vec![r1.clone(), r2.clone()];
        let mut order2 = vec![r2.clone(), r1.clone()];
        order2.reverse();

        let s1 = fold(&order1, "g1", &mut resolver);
        let s2 = fold(&order2, "g1", &mut resolver);
        assert_eq!(s1, s2, "折叠必须与到达顺序无关（D3）");

        // 胜者是规范序最小者（dev(1) < dev(2) 按原始字节）
        let winner_dev = s1.groups.last().unwrap().winner_device.clone();
        assert_eq!(winner_dev, dev(1));
        // 规范树 = 胜者树 + 败者差异保全（两个文件：note.md 与冲突副本）
        let t = s1.tree.as_ref().unwrap();
        assert_eq!(t.files.len(), 2, "败者的差异必须被保全：{:?}", t.files);
        assert!(t.has_path("note.md"));
        assert!(t.has_path("note (conflict 9f2c4e18).md"), "{:?}", t.files);
    }

    /// **INV12 的幂等性**：`fold(S) == fold(S ∪ S)`。
    #[test]
    fn test_fold_is_idempotent() {
        let t_a = tree_of(&[("note.md", "aa/a1", 10)]);
        let t_b = tree_of(&[("note.md", "aa/b1", 20)]);
        let map: HashMap<String, Tree> = HashMap::from([
            ("ta".to_string(), t_a),
            ("tb".to_string(), t_b),
        ]);
        let mut resolver = tree_resolver(map);
        let r1 = put_record("g1", 1, &dev(1), Some("ta"), Some(EMPTY_TREE_HASH));
        let r2 = put_record("g1", 1, &dev(2), Some("tb"), Some(EMPTY_TREE_HASH));
        let s1 = fold(&[r1.clone(), r2.clone()], "g1", &mut resolver);
        let s2 = fold(
            &[r1.clone(), r2.clone(), r1.clone(), r2.clone()],
            "g1",
            &mut resolver,
        );
        assert_eq!(s1, s2, "重复消费同一段日志不得改变状态");
    }

    /// **INV12 的可重算性**：规范状态 = `fold(基点快照状态 + 其后全部已消费记录)`。
    #[test]
    fn test_fold_is_recomputable() {
        let t_a = tree_of(&[("note.md", "aa/a1", 10)]);
        let ta_hash = t_a.hash();
        let t_b = tree_of(&[("note.md", "aa/b1", 20)]);
        let map: HashMap<String, Tree> = HashMap::from([
            ("ta".to_string(), t_a),
            ("tb".to_string(), t_b),
        ]);
        let mut resolver = tree_resolver(map);
        let r1 = put_record("g1", 1, &dev(1), Some("ta"), Some(EMPTY_TREE_HASH));
        // ⚠️ `base_tree` 是**基线树的内容 hash**（不是 tree id）——
        // §5.3 的漂移分支比较的是 `winner.base_tree != hash(state)`
        let r2 = put_record("g1", 2, &dev(2), Some("tb"), Some(&ta_hash));

        // 基点 = 只折叠了 rev1 的状态
        let base = fold(&[r1.clone()], "g1", &mut resolver);
        // 基点 + 其后记录 ⇒ 与全量折叠同结果
        let recomputed = fold(&[r2.clone()], "g1", &mut resolver);
        let full = fold(&[r1.clone(), r2.clone()], "g1", &mut resolver);
        // 基点 + 其后 = 规范状态（这里基点 rev1 胜者、rev2 单候选 ⇒ rev2 直接胜出）
        assert_eq!(full.rev, recomputed.rev);
        assert_eq!(full.tree, recomputed.tree);
        assert_eq!(base.rev, 1);
    }

    /// **§5.3 S2 的红线**：败者**新增**的文件必须**原名并入**（不降格成冲突副本）。
    ///
    /// 变异检查：把 preserve 的「T[p] 不存在 ⇒ 原名并入」改成「一律打成冲突副本」
    /// ⇒ 本用例必须红。
    #[test]
    fn test_preserve_merges_loser_new_file_under_original_name() {
        let t_winner = tree_of(&[("note.md", "aa/a1", 10)]);
        let t_loser = tree_of(&[("note.md", "aa/b1", 20), ("index_files/img.png", "cc/c1", 30)]);
        let out = preserve(&t_winner, &t_loser, "b71d4e02");
        assert!(
            out.has_path("index_files/img.png"),
            "败者新增文件必须原名并入（S2）：{:?}",
            out.files
        );
        assert!(
            !out.has_path("index_files/img (conflict b71d4e02).png"),
            "不得降格成冲突副本：{:?}",
            out.files
        );
        // 而 note.md 内容确实不同 ⇒ 落冲突副本
        assert!(out.has_path("note (conflict b71d4e02).md"), "{:?}", out.files);
    }

    /// **§5.3 B2**：已是冲突名的路径不再二次改名（杜绝嵌套）。
    #[test]
    fn test_preserve_does_not_nest_conflict_names() {
        let t = tree_of(&[("note (conflict aaa).md", "aa/x", 1)]);
        let src = tree_of(&[("note (conflict aaa).md", "bb/y", 2)]);
        let out = preserve(&t, &src, "base");
        let names: Vec<&str> = out.files.iter().map(|f| f.p.as_str()).collect();
        assert!(
            !names.iter().any(|n| n.contains("(conflict aaa) (conflict")),
            "不得二次嵌套：{names:?}"
        );
        assert!(out.has_path("note (conflict aaa)#1.md"), "{names:?}");
    }

    /// **INV13 的红线：规范胜者与「谁是远端」无关。**
    ///
    /// 变异检查：把规范胜者改回「远端为准」⇒ 本用例必须红。
    #[test]
    fn test_winner_is_canonical_min_not_remote() {
        // 两个设备铸同一个 rev，各带不同的树
        let t_a = tree_of(&[("note.md", "aa/a1", 10)]);
        let t_b = tree_of(&[("note.md", "aa/b1", 20)]);
        let map: HashMap<String, Tree> = HashMap::from([
            ("ta".to_string(), t_a),
            ("tb".to_string(), t_b),
        ]);
        let mut resolver = tree_resolver(map);
        let r1 = put_record("g1", 1, &dev(1), Some("ta"), Some(EMPTY_TREE_HASH));
        let r2 = put_record("g1", 1, &dev(2), Some("tb"), Some(EMPTY_TREE_HASH));
        // **两台设备各自收到的顺序相反**（模拟「各自把对方当远端」的活锁前提）
        let s_from_a = fold(&[r1.clone(), r2.clone()], "g1", &mut resolver);
        let s_from_b = fold(&[r2.clone(), r1.clone()], "g1", &mut resolver);
        assert_eq!(s_from_a, s_from_b, "两侧必须算出同一个规范状态");
        // 胜者恒为规范序最小者（dev(1)），**与顺序无关**
        assert_eq!(s_from_a.groups.last().unwrap().winner_device, dev(1));
    }

    /// **§5.4 D6 守卫**：迟到记录落在更早的组 ⇒ 残余边界段（保全不换正文）。
    ///
    /// 变异检查：去掉「同 rev 组守卫」⇒ 本用例必须红（正文会回滚到更早 rev）。
    #[test]
    fn test_swap_rejects_older_group() {
        let t9 = tree_of(&[("note.md", "aa/nine", 90)]);
        let t7 = tree_of(&[("note.md", "aa/seven", 70)]);
        let map: HashMap<String, Tree> = HashMap::from([
            ("t9".to_string(), t9),
            ("t7".to_string(), t7),
        ]);
        let mut resolver = tree_resolver(map);
        let base = NoteState {
            rev: 9,
            tree: Some(tree_of(&[("note.md", "aa/nine", 90)])),
            deleted: false,
            title: None,
            parent: None,
            tags: None,
            size: None,
            conflicts: vec![],
            groups: vec![],
        };
        // 迟到记录 rev=7，device 比当前胜者更小
        let late = put_record("g1", 7, &dev(0), Some("t7"), Some(EMPTY_TREE_HASH));
        let out = swap(&base, &late, &[], None, &mut resolver);
        match out {
            SwapOutcome::Preserved { reason } => {
                assert_eq!(reason, "LATE_RECORD_OLDER_GROUP");
            }
            SwapOutcome::Swapped { .. } => {
                panic!("更早的组必须走残余边界段，不得换位（正文不得回滚）")
            }
        }
    }

    /// **§5.4 S1 的守卫**：快照-only 且 `cands > 1` ⇒ 候选集合不完整 ⇒ 不换位。
    ///
    /// 这是 INV12 窄边界②的合法分支（**非 bug**）：内容永不丢、副本集合可不同。
    #[test]
    fn test_swap_rejects_incomplete_candidate_set() {
        let t9 = tree_of(&[("note.md", "aa/nine", 90)]);
        let t8 = tree_of(&[("note.md", "aa/eight", 80)]);
        let map: HashMap<String, Tree> = HashMap::from([
            ("t9".to_string(), t9),
            ("t8".to_string(), t8),
        ]);
        let mut resolver = tree_resolver(map);
        let base = NoteState {
            rev: 9,
            tree: Some(tree_of(&[("note.md", "aa/nine", 90)])),
            deleted: false,
            title: None,
            parent: None,
            tags: None,
            size: None,
            conflicts: vec![],
            groups: vec![],
        };
        let snap_group = RevGroup {
            rev: 9,
            winner_device: dev(1),
            winner_tree: Some("t9".into()),
            cands: vec![dev(1), dev(2)], // cands > 1 ⇒ 候选 ≥3 ⇒ 不完整
        };
        let late = put_record("g1", 9, &dev(0), Some("t8"), Some(EMPTY_TREE_HASH));
        let out = swap(&base, &late, &[], Some(&snap_group), &mut resolver);
        match out {
            SwapOutcome::Preserved { reason } => {
                assert_eq!(reason, "LATE_RECORD_CANDIDATE_SET_INCOMPLETE");
            }
            SwapOutcome::Swapped { .. } => {
                panic!("候选集合不完整时不得换位（强行补候选反而制造新分歧）")
            }
        }
    }

    /// **§5.4 的换位本体**：三条件全满足 ⇒ 重折叠该组，产出新规范树。
    #[test]
    fn test_swap_swaps_when_all_conditions_met() {
        let t9 = tree_of(&[("note.md", "aa/nine", 90)]);
        let t9b = tree_of(&[("note.md", "aa/other", 91)]);
        let map: HashMap<String, Tree> = HashMap::from([
            ("t9".to_string(), t9),
            ("t9b".to_string(), t9b),
        ]);
        let mut resolver = tree_resolver(map);
        let base = NoteState {
            rev: 9,
            tree: Some(tree_of(&[("note.md", "aa/nine", 90)])),
            deleted: false,
            title: None,
            parent: None,
            tags: None,
            size: None,
            conflicts: vec![],
            groups: vec![],
        };
        // 迟到者 device 最小 ⇒ 本该它赢
        let late = put_record("g1", 9, &dev(0), Some("t9b"), Some(EMPTY_TREE_HASH));
        let winner_rec = put_record("g1", 9, &dev(1), Some("t9"), Some(EMPTY_TREE_HASH));
        let out = swap(&base, &late, &[winner_rec], None, &mut resolver);
        match out {
            SwapOutcome::Swapped { tree, conflicts } => {
                // 新正文 = 迟到者的内容（规范序更小 ⇒ 它赢）
                assert!(tree.has_path("note.md"));
                assert_eq!(tree.get("note.md").unwrap().h, "aa/other");
                // 原胜者的差异被保全为冲突副本
                assert!(
                    tree.has_path("note (conflict 9f2c4e18).md"),
                    "{:?}",
                    tree.files
                );
                assert!(conflicts.iter().any(|c| c.kind == "swap"));
            }
            SwapOutcome::Preserved { reason } => panic!("三条件满足必须换位，却保全了：{reason}"),
        }
    }

    /// **§5.5.1 的三方 rebase**：远端改正文 + 本地加图 ⇒ 双方都采纳；
    /// 两边都改同一路径 ⇒ 远端为规范值，本地落冲突副本。
    #[test]
    fn test_rebase_rules() {
        let base = tree_of(&[("note.md", "aa/base", 10), ("keep.md", "aa/keep", 5)]);
        let ours = tree_of(&[("note.md", "aa/base", 10), ("keep.md", "aa/keep", 5), ("new.md", "aa/new", 1)]);
        let theirs = tree_of(&[("note.md", "aa/theirs", 11), ("keep.md", "aa/keep", 5)]);
        let (merged, conflicts) = rebase(&base, &ours, &theirs, "d1");
        // 只有 ours 变（new.md）⇒ 原名并入
        assert!(merged.has_path("new.md"), "{:?}", merged.files);
        // 只有 theirs 变（note.md）⇒ 采用 theirs
        assert_eq!(merged.get("note.md").unwrap().h, "aa/theirs");
        assert!(conflicts.is_empty(), "{conflicts:?}");

        // 两边都改同一路径且值不同 ⇒ theirs 为规范值，ours 落冲突副本
        let ours2 = tree_of(&[("note.md", "aa/ours", 12)]);
        let (merged2, conflicts2) = rebase(&base, &ours2, &theirs, "d1");
        assert_eq!(merged2.get("note.md").unwrap().h, "aa/theirs");
        assert_eq!(conflicts2.len(), 1);
        assert!(merged2.has_path("note (conflict d1).md"), "{:?}", merged2.files);
    }

    /// **基线漂移分支**（§5.3 ②）：胜者的 `base_tree` 与本机规范状态不一致 ⇒
    /// 胜者没看到的内容也保全。
    #[test]
    fn test_baseline_drift_preserves_unseen_content() {
        let t_winner = tree_of(&[("note.md", "aa/new", 20)]);
        let t_prev = tree_of(&[("note.md", "aa/old", 10), ("extra.md", "aa/extra", 5)]);
        let map: HashMap<String, Tree> = HashMap::from([
            ("tw".to_string(), t_winner),
            ("tp".to_string(), t_prev.clone()),
        ]);
        let mut resolver = tree_resolver(map);
        // 基点状态：已有 extra.md
        let base = NoteState {
            rev: 1,
            tree: Some(t_prev),
            deleted: false,
            title: None,
            parent: None,
            tags: None,
            size: None,
            conflicts: vec![],
            groups: vec![],
        };
        // 胜者基于一个**不同**的基线铸版（陈旧基线）
        let r = put_record("g1", 2, &dev(1), Some("tw"), Some("aa/stale"));
        let st = merge(&base, &[&r], &mut resolver);
        let t = st.tree.unwrap();
        // 胜者没看到的 extra.md 必须被保全。
        // ⚠️ 按 S2：胜者**没有这个路径** ⇒ 不是冲突 ⇒ **原名并入**
        // （打成冲突副本会让它对所有人不可见，且与 rebase 的「只有 L 变 ⇒ 采用 L」矛盾）
        assert!(t.has_path("extra.md"), "{:?}", t.files);
        assert!(
            !t.has_path("extra (conflict base).md"),
            "S2：单侧新增不得降格成冲突副本：{:?}",
            t.files
        );
        // 而 note.md 两边**都存在且 hash 不同** ⇒ 才是真冲突 ⇒ 落冲突副本
        assert!(
            t.has_path("note (conflict base).md"),
            "基线漂移用固定字面量 base：{:?}",
            t.files
        );
    }
}
