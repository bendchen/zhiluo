//! **M3 · 快照 v3**（定稿 §3.4 / §4.3 / INV20 / INV21）
//!
//! 快照是「**压缩后的全量元数据 + 覆盖水位向量 + 逐篇 rev**」，是**冷启动的唯一入口**，
//! 也是 §5.4 重裁决在冷启动设备上的**唯一数据来源**（`groups[].winner` + `groups[].cands`）。
//!
//! ## 字节规范（INV21 / §3.4 六条）
//!
//! 快照 key 是**内容 hash** ⇒ **同一覆盖向量的两台设备必须产出逐字节相同的 JSON**，
//! 否则会得到两个不同 key 的快照，而冷启动「同一覆盖向量按 Last-Modified 去重」会**任取一个**
//! ⇒ 可能取到**候选更少**的那份 ⇒ 元数据侧的「不丢任何一版」被削弱。
//!
//! 1. `conflicts[]` 按 `device_id` 升序；同 device 再按 `kind` 升序；
//! 2. 对象内**字段名一律按 ASCII 升序**输出；
//! 3. **空集省略该键**（不写 `"conflicts":[]`）；
//! 4. `groups[]` 按 `rev` 升序；组内 `winner` 字段名同样 ASCII 升序；`cands` 按**规范序**升序；
//! 5. `files[]` 按路径升序；
//! 6. 数值一律用整数；无 BOM、LF 换行、无尾随空白。
//!
//! ## key 与 `state_hash` 的关系（本模块的实现裁定）
//!
//! §8.2：「快照内容寻址：key = **覆盖状态**的内容 hash」⇒
//! `state_hash = sha256(快照体字节)`，**key = `snapshot/{state_hash}.json`**。
//! 快照对象**内部**再带一个 `state_hash` 字段（自证字段，读侧可重算校验），
//! 它与 key 同值但**不参与** key 的计算（否则自指）。
//!
//! ⇒ 同一覆盖向量 ⇒ 同一折叠结果 ⇒ 同一字节 ⇒ 同一 `state_hash` ⇒ 同一 key（INV21 成立）。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::objstore::canonical::{ConflictView, RevGroup};
use crate::objstore::model::{push_json_string, Tree, TreeFile};
use crate::objstore::prefix::{content_hash, device_bytes};

/// 快照格式版本（§3.4：`v: 3`）
pub const SNAPSHOT_FORMAT: u32 = 3;

/// **快照 `groups[]` 窗口 K**（§10：**最近 3 个 rev 组 / 篇**）
///
/// 窗口越宽 ⇒ §5.4 重裁决可用范围越大、快照体积越大。
pub const GROUPS_WINDOW_K: usize = 3;

/// 快照保留个数（§10：**最近 5 个**，按个数不按天数）
pub const SNAPSHOT_KEEP: usize = 5;

// ---------------------------------------------------------------- 单篇快照条目

/// **快照里的单篇条目**（§3.4 `notes[guid]`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotNote {
    /// 该篇在基点的**已知最大 rev**（N3）
    ///
    /// 用途：判断一条后到的记录是「可以重算」（rev > 基点 rev）还是「走重裁决保全」
    /// （rev ≤ 基点 rev，§5.4）。**没有这一项就无法区分两条路径。**
    pub rev: u64,
    /// **规范树 id**（= 胜者树 + 已保全的冲突副本）
    ///
    /// ⚠️ 与 `groups[].winner.tree`（**胜者自己的树**）**不可混用**（INV20）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// 是否是墓碑（云端已删）
    #[serde(default)]
    pub deleted: bool,
    /// **内联完整文件清单**（每文件 `p/h/s`）—— 不是只存 tree hash（§3.4 s3）
    ///
    /// 内联让冷启动**免拉 N 个 tree 对象**（移动端体验关键路径）；代价是快照略大，有意取舍。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<TreeFile>,
    /// 最近 K 个 rev 组（窗口 K，§10）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<RevGroup>,
    /// 折叠派生的冲突摘要（物化进快照，冷启动设备不重放日志也能看到）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<ConflictView>,
}

impl SnapshotNote {
    /// 由折叠产物 [`crate::objstore::canonical::NoteState`] 物化。
    ///
    /// `files[]` = **规范树**的文件清单（含冲突副本），
    /// `tree` = 规范树 id；`groups[]` / `conflicts[]` 直接取折叠派生视图。
    pub fn from_state(st: &crate::objstore::canonical::NoteState) -> Self {
        Self {
            rev: st.rev,
            tree: st.tree.as_ref().map(|t| t.id()),
            title: st.title.clone(),
            parent: st.parent.clone(),
            tags: st.tags.clone(),
            size: st.size,
            deleted: st.deleted,
            files: st.tree.as_ref().map(|t| t.files.clone()).unwrap_or_default(),
            groups: st.groups.clone(),
            conflicts: st.conflicts.clone(),
        }
    }

    /// **规范树**（由内联 `files[]` 重建）
    ///
    /// 冷启动设备**不需要**为了知道文件清单而拉 N 个 tree 对象（§3.4 s3）。
    pub fn canonical_tree(&self) -> Option<Tree> {
        if self.files.is_empty() {
            return None;
        }
        Some(Tree::new(self.files.clone()))
    }
}

// ---------------------------------------------------------------- 快照对象

/// **快照对象**（§3.4）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// 格式版本（恒为 3）
    pub v: u32,
    /// **覆盖向量**：每个设备的**已消费水位**（消费到第几段）
    pub coverage: BTreeMap<String, u64>,
    /// 逐篇元数据
    pub notes: BTreeMap<String, SnapshotNote>,
    /// **墓碑**：`guid → 墓碑 rev`，**永不剪除**（INV14 / H2）
    pub deleted: BTreeMap<String, u64>,
    /// **覆盖状态的内容 hash**（= 快照 key 的 hash 部分；自证字段）
    pub state_hash: String,
}

impl Snapshot {
    /// 新建快照并计算 `state_hash`。
    pub fn new(
        coverage: BTreeMap<String, u64>,
        notes: BTreeMap<String, SnapshotNote>,
        deleted: BTreeMap<String, u64>,
    ) -> Self {
        let mut s = Snapshot {
            v: SNAPSHOT_FORMAT,
            coverage,
            notes,
            deleted,
            state_hash: String::new(),
        };
        s.state_hash = content_hash(&s.body_bytes());
        s
    }

    /// **快照体字节**（`state_hash` 的计算对象，**不含** `state_hash` 字段）
    ///
    /// 字段名 ASCII 升序：`coverage` < `deleted` < `notes` < `v`。
    pub fn body_bytes(&self) -> Vec<u8> {
        let mut out = String::with_capacity(256 + self.notes.len() * 128);
        out.push_str("{\"coverage\":");
        push_u64_map(&mut out, &self.coverage);
        out.push_str(",\"deleted\":");
        push_u64_map(&mut out, &self.deleted);
        out.push_str(",\"notes\":");
        push_notes_map(&mut out, &self.notes);
        out.push_str(",\"v\":");
        out.push_str(&self.v.to_string());
        out.push('}');
        out.into_bytes()
    }

    /// **快照对象的完整规范字节**（含 `state_hash` 自证字段）
    ///
    /// 字段名 ASCII 升序：`coverage` < `deleted` < `notes` < `state_hash` < `v`。
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let body = String::from_utf8_lossy(&self.body_bytes()).to_string();
        // 在 `,"v":` 前插入 `state_hash` 字段，保持 ASCII 升序
        let marker = ",\"v\":";
        let idx = body
            .rfind(marker)
            .expect("快照体字节必然以 ,\"v\": 结尾");
        let mut out = String::with_capacity(body.len() + 80);
        out.push_str(&body[..idx]);
        out.push_str(",\"state_hash\":");
        push_json_string(&mut out, &self.state_hash);
        out.push_str(&body[idx..]);
        out.into_bytes()
    }

    /// **快照 key 的 hash 部分**（= `state_hash`；重算并校验自证字段）
    pub fn computed_state_hash(&self) -> String {
        content_hash(&self.body_bytes())
    }

    /// 解析快照字节，并**校验 `state_hash` 自证字段**。
    ///
    /// 读侧不信任对象内容：重算 body hash 与自带字段比对，不一致即拒收
    /// （防「快照本身带病」——§3.4 的 `groups[]` 写入断言同源思路）。
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let mut s: Snapshot = serde_json::from_slice(bytes)
            .map_err(|e| format!("OBJ_SNAPSHOT_PARSE: 解析快照失败: {e}"))?;
        if s.v != SNAPSHOT_FORMAT {
            return Err(format!(
                "OBJ_SNAPSHOT_PARSE: 不支持的快照版本 {}（期望 {SNAPSHOT_FORMAT}）",
                s.v
            ));
        }
        let expect = content_hash(&s.body_bytes());
        if s.state_hash != expect {
            return Err(format!(
                "OBJ_SNAPSHOT_PARSE: 快照自证字段不符（自带 {}、重算 {expect}）",
                s.state_hash
            ));
        }
        s.state_hash = expect;
        Ok(s)
    }

    /// 该快照的**墓碑集合**（guid → rev）
    pub fn tombstones(&self) -> &BTreeMap<String, u64> {
        &self.deleted
    }

    /// 某篇的墓碑 rev（若有）
    pub fn tombstone_of(&self, guid: &str) -> Option<u64> {
        self.deleted.get(guid).copied()
    }
}

// ---------------------------------------------------------------- 覆盖向量比较

/// **覆盖向量偏序结果**（§4.3 第 1/2 条）
///
/// `std::cmp::Ordering` 只有三个值，装不下「不可比」⇒ 单列一型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverageOrder {
    /// A 优于 B
    Greater,
    /// B 优于 A
    Less,
    /// 完全相等
    Equal,
    /// 不可比（存在 `d1,d2` 使 A 在 `d1` 更大、B 在 `d2` 更大）
    Incomparable,
}

/// **覆盖向量偏序比较**（§4.3 第 1/2 条）
///
/// - `Greater`：A 优于 B ⇒ 对每个设备 `d`，`A.coverage[d] ≥ B.coverage[d]`，且至少一个严格大于；
/// - `Less`：B 优于 A；
/// - `Equal`：完全相等；
/// - `Incomparable`：不可比（存在 `d₁,d₂` 使 A 在 `d₁` 更大、B 在 `d₂` 更大）。
///
/// **缺键 = 0**（新设备 / 旧快照）。
pub fn cmp_coverage(a: &BTreeMap<String, u64>, b: &BTreeMap<String, u64>) -> CoverageOrder {
    let mut a_ge = true;
    let mut b_ge = true;
    let mut keys: Vec<&String> = a.keys().chain(b.keys()).collect();
    keys.sort();
    keys.dedup();
    for k in keys {
        let av = a.get(k).copied().unwrap_or(0);
        let bv = b.get(k).copied().unwrap_or(0);
        if av < bv {
            a_ge = false;
        }
        if bv < av {
            b_ge = false;
        }
    }
    match (a_ge, b_ge) {
        (true, true) => CoverageOrder::Equal,
        (true, false) => CoverageOrder::Greater,
        (false, true) => CoverageOrder::Less,
        (false, false) => CoverageOrder::Incomparable,
    }
}

/// **覆盖向量「不低于」判定**（INV23 基点单调守卫用）
///
/// `a` 对每个设备分量都不低于 `b`（缺键 = 0）。
pub fn coverage_ge(a: &BTreeMap<String, u64>, b: &BTreeMap<String, u64>) -> bool {
    cmp_coverage(a, b) != CoverageOrder::Less
}

// ---------------------------------------------------------------- 冷启动快照重选

/// **快照候选**（List `snapshot/` 的结果）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotCandidate {
    /// 快照 key（`snapshot/{hash}.json` 的 hash 部分或完整 key）
    pub key: String,
    /// 覆盖向量
    pub coverage: BTreeMap<String, u64>,
    /// **服务端 `Last-Modified`**（INV24：时间判据只认服务端时间）
    ///
    /// `None` = 拿不到 ⇒ 视为最旧（保守）。
    pub last_modified: Option<String>,
}

/// **冷启动快照重选**（§4.3 第 1–4 条 / G2）
///
/// 1. **分量序**：A 优于 B ⇔ 对每个设备 `d`，`A.coverage[d] ≥ B.coverage[d]`，且至少一个严格大于；
/// 2. **缺键 = 0**；
/// 3. **不可比时**取 `Last-Modified` 新者；
/// 4. **并列时按 `snapshot key`（内容 hash）字典序取小者**。
///
/// **兜底禁止项（G2）**：`Last-Modified` 并列**不得**用本地时钟、List 返回顺序或「任取一个」收尾
/// —— List 无顺序语义（§2 C2），本地时钟不可信（§5.1）。
pub fn select_snapshot(cands: &[SnapshotCandidate]) -> Option<SnapshotCandidate> {
    if cands.is_empty() {
        return None;
    }
    // ① 取偏序极大集（互相不可比的那些）
    let mut maximal: Vec<&SnapshotCandidate> = Vec::new();
    for c in cands {
        let dominated = cands.iter().any(|o| {
            o.key != c.key && cmp_coverage(&o.coverage, &c.coverage) == CoverageOrder::Greater
        });
        if !dominated {
            maximal.push(c);
        }
    }
    if maximal.len() == 1 {
        return Some(maximal[0].clone());
    }
    // ② 极大集里元素两两不可比 ⇒ 按服务端 Last-Modified 取新者
    let newest = maximal
        .iter()
        .filter_map(|c| c.last_modified.as_deref().and_then(parse_http_date))
        .max();
    let top: Vec<&SnapshotCandidate> = match newest {
        Some(t) => maximal
            .iter()
            .copied()
            .filter(|c| {
                c.last_modified
                    .as_deref()
                    .and_then(parse_http_date)
                    .map(|x| x == t)
                    .unwrap_or(false)
            })
            .collect(),
        None => maximal.clone(),
    };
    // ③ 并列 ⇒ 按 key 字典序取小者（G2 兜底）
    top.into_iter()
        .min_by(|a, b| a.key.cmp(&b.key))
        .cloned()
}

/// **解析 HTTP Date / ISO8601 时间串** → unix 秒
///
/// 服务端 `Last-Modified` 是 HTTP Date（RFC 2822，秒级）；阿里云 OSS 也可能给 ISO8601。
/// 解析失败 ⇒ `None`（**不退回本地时钟**，INV24）。
pub fn parse_http_date(s: &str) -> Option<i64> {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(s.trim()) {
        return Some(dt.timestamp());
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s.trim()) {
        return Some(dt.timestamp());
    }
    // 容错：服务端若把「星期几」写错，严格的 RFC2822 解析会失败 ⇒ 忽略星期几再试一次
    if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(s.trim(), "%a, %d %b %Y %H:%M:%S GMT") {
        return Some(dt.and_utc().timestamp());
    }
    if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(s.trim(), "%Y-%m-%dT%H:%M:%S") {
        return Some(dt.and_utc().timestamp());
    }
    None
}

// ---------------------------------------------------------------- 规范序列化辅助

/// `{"k":N,...}`（key 升序；**空集省略该键**由调用方处理）
fn push_u64_map(out: &mut String, m: &BTreeMap<String, u64>) {
    out.push('{');
    let mut first = true;
    for (k, v) in m {
        if !first {
            out.push(',');
        }
        first = false;
        push_json_string(out, k);
        out.push(':');
        out.push_str(&v.to_string());
    }
    out.push('}');
}

/// `notes` 映射（每篇按 §3.4 六条规范序列化）
fn push_notes_map(out: &mut String, notes: &BTreeMap<String, SnapshotNote>) {
    out.push('{');
    let mut first = true;
    for (guid, n) in notes {
        if !first {
            out.push(',');
        }
        first = false;
        push_json_string(out, guid);
        out.push(':');
        push_note(out, n);
    }
    out.push('}');
}

/// 单篇快照条目的规范字节（字段名 ASCII 升序 + 三条集合排序）
fn push_note(out: &mut String, n: &SnapshotNote) {
    out.push('{');
    let mut first = true;
    // 字段分隔：第一个字段前不加逗号（**规范字节必须是合法 JSON**）
    fn sep(out: &mut String, first: &mut bool) {
        if !*first {
            out.push(',');
        }
        *first = false;
    }

    // conflicts（按 device 升序，再按 kind 升序）
    if !n.conflicts.is_empty() {
        let mut cs = n.conflicts.clone();
        cs.sort_by(|a, b| {
            device_bytes(&a.device)
                .cmp(&device_bytes(&b.device))
                .then_with(|| a.kind.cmp(&b.kind))
        });
        sep(out, &mut first);
        out.push_str("\"conflicts\":[");
        for (i, c) in cs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"device\":");
            push_json_string(out, &c.device);
            if let Some(f) = &c.fields {
                out.push_str(",\"fields\":{");
                let mut ff = true;
                for (k, v) in f {
                    if !ff {
                        out.push(',');
                    }
                    ff = false;
                    push_json_string(out, k);
                    out.push(':');
                    push_json_string(out, v);
                }
                out.push('}');
            }
            out.push_str(",\"kind\":");
            push_json_string(out, &c.kind);
            if let Some(r) = c.rev {
                out.push_str(",\"rev\":");
                out.push_str(&r.to_string());
            }
            out.push('}');
        }
        out.push(']');
    }

    sep(out, &mut first);
    out.push_str("\"deleted\":");
    out.push_str(if n.deleted { "true" } else { "false" });

    // files（按路径升序；字段 h < p < s）
    if !n.files.is_empty() {
        let mut fs = n.files.clone();
        fs.sort_by(|a, b| a.p.as_bytes().cmp(b.p.as_bytes()));
        sep(out, &mut first);
        out.push_str("\"files\":[");
        for (i, f) in fs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"h\":");
            push_json_string(out, &f.h);
            out.push_str(",\"p\":");
            push_json_string(out, &f.p);
            out.push_str(",\"s\":");
            out.push_str(&f.s.to_string());
            out.push('}');
        }
        out.push(']');
    }

    // groups（按 rev 升序；组内 cands < rev < winner；winner 内 device < tree）
    if !n.groups.is_empty() {
        let mut gs = n.groups.clone();
        gs.sort_by_key(|g| g.rev);
        sep(out, &mut first);
        out.push_str("\"groups\":[");
        for (i, g) in gs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"cands\":[");
            let mut cands = g.cands.clone();
            cands.sort_by(|a, b| device_bytes(a).cmp(&device_bytes(b)));
            for (j, d) in cands.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                push_json_string(out, d);
            }
            out.push_str("],\"rev\":");
            out.push_str(&g.rev.to_string());
            out.push_str(",\"winner\":{\"device\":");
            push_json_string(out, &g.winner_device);
            if let Some(t) = &g.winner_tree {
                out.push_str(",\"tree\":");
                push_json_string(out, t);
            }
            out.push_str("}}");
        }
        out.push(']');
    }

    if let Some(p) = &n.parent {
        sep(out, &mut first);
        out.push_str("\"parent\":");
        push_json_string(out, p);
    }
    sep(out, &mut first);
    out.push_str("\"rev\":");
    out.push_str(&n.rev.to_string());
    if let Some(sz) = n.size {
        sep(out, &mut first);
        out.push_str("\"size\":");
        out.push_str(&sz.to_string());
    }
    if let Some(t) = &n.tags {
        if !t.is_empty() {
            sep(out, &mut first);
            out.push_str("\"tags\":[");
            for (i, x) in t.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                push_json_string(out, x);
            }
            out.push(']');
        }
    }
    if let Some(t) = &n.title {
        sep(out, &mut first);
        out.push_str("\"title\":");
        push_json_string(out, t);
    }
    if let Some(t) = &n.tree {
        sep(out, &mut first);
        out.push_str("\"tree\":");
        push_json_string(out, t);
    }
    out.push('}');
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;
    use crate::objstore::canonical::ConflictView;
    use crate::objstore::model::TreeFile;

    fn dev(n: u8) -> String {
        format!("9f2c4e18-6b7a-4d31-a5e0-77c1d3b9{:04x}", n)
    }

    fn note(rev: u64, tree: Option<&str>) -> SnapshotNote {
        SnapshotNote {
            rev,
            tree: tree.map(|s| s.to_string()),
            title: Some("足三里按压".into()),
            parent: Some("/中医/经络".into()),
            tags: Some(vec!["推拿".into()]),
            size: Some(4812),
            deleted: false,
            files: vec![
                TreeFile::new("note.md", "ab/ab12000000000000000000000000000000000000000000000000000000000000", 4812),
            ],
            groups: vec![RevGroup {
                rev,
                winner_device: dev(1),
                winner_tree: tree.map(|s| s.to_string()),
                cands: vec![dev(1)],
            }],
            conflicts: vec![ConflictView::meta(
                &dev(2),
                BTreeMap::from([("title".to_string(), "足三里按压（新）".to_string())]),
            )],
        }
    }

    #[test]
    fn test_snapshot_bytes_are_field_order_stable() {
        let cov = BTreeMap::from([(dev(1), 42u64), (dev(2), 17u64)]);
        let notes = BTreeMap::from([("g-8821".to_string(), note(9, Some("ab/ab12")))]);
        let del = BTreeMap::from([("g-7001".to_string(), 12u64)]);
        let s = Snapshot::new(cov, notes, del);
        let b = String::from_utf8(s.canonical_bytes().to_vec()).unwrap();
        // 顶层字段 ASCII 升序
        let i_cov = b.find("\"coverage\"").unwrap();
        let i_del = b.find("\"deleted\"").unwrap();
        let i_notes = b.find("\"notes\"").unwrap();
        let i_sh = b.find("\"state_hash\"").unwrap();
        let i_v = b.find("\"v\":").unwrap();
        assert!(i_cov < i_del && i_del < i_notes && i_notes < i_sh && i_sh < i_v, "{b}");
        // 无空白
        assert!(!b.contains(": "), "规范字节不得含空白：{b}");
        assert!(!b.contains('\n'));
    }

    #[test]
    fn test_same_coverage_yields_byte_identical_snapshot() {
        // INV21：同一覆盖向量 ⇒ 逐字节相同（否则冷启动去重会取到候选更少的那份）
        // 构造两份**逻辑内容相同、但集合顺序不同**的 notes ⇒ 规范字节必须一致
        // （§3.4 字节规范：conflicts / groups / files / cands 全部必须排序）
        let grp = |rev: u64, d: &str| RevGroup {
            rev,
            winner_device: d.to_string(),
            winner_tree: Some("ab/ab12".to_string()),
            cands: vec![d.to_string()],
        };
        let cf = |d: &str| {
            ConflictView::meta(
                d,
                BTreeMap::from([("title".to_string(), "标题".to_string())]),
            )
        };
        let mut n1 = note(9, Some("ab/ab12"));
        n1.groups = vec![grp(9, &dev(1)), grp(8, &dev(2))];
        n1.conflicts = vec![cf(&dev(2)), cf(&dev(1))];
        let mut n2 = note(9, Some("ab/ab12"));
        n2.groups = vec![grp(8, &dev(2)), grp(9, &dev(1))];
        n2.conflicts = vec![cf(&dev(1)), cf(&dev(2))];
        let cov = BTreeMap::from([(dev(1), 42u64), (dev(2), 17u64)]);
        let a = Snapshot::new(
            cov.clone(),
            BTreeMap::from([("g-8821".to_string(), n1)]),
            BTreeMap::new(),
        );
        let b = Snapshot::new(
            cov,
            BTreeMap::from([("g-8821".to_string(), n2)]),
            BTreeMap::new(),
        );
        assert_eq!(a.canonical_bytes(), b.canonical_bytes());
        assert_eq!(a.state_hash, b.state_hash);
    }

    #[test]
    fn test_snapshot_roundtrip_and_self_check() {
        let s = Snapshot::new(
            BTreeMap::from([(dev(1), 42u64)]),
            BTreeMap::from([("g-8821".to_string(), note(9, Some("ab/ab12")))]),
            BTreeMap::from([("g-7001".to_string(), 12u64)]),
        );
        let parsed = Snapshot::parse(&s.canonical_bytes()).unwrap();
        assert_eq!(parsed, s);
        // 自证字段被篡改 ⇒ 拒收
        let mut bad = String::from_utf8(s.canonical_bytes().to_vec()).unwrap();
        bad = bad.replacen(&s.state_hash, "0000000000000000000000000000000000000000000000000000000000000000", 1);
        let err = Snapshot::parse(bad.as_bytes()).unwrap_err();
        assert!(err.contains("OBJ_SNAPSHOT_PARSE"), "{err}");
    }

    #[test]
    fn test_empty_sets_are_omitted() {
        let mut n = note(9, None);
        n.conflicts.clear();
        n.groups.clear();
        n.files.clear();
        n.tags = None;
        let s = Snapshot::new(
            BTreeMap::new(),
            BTreeMap::from([("g-1".to_string(), n)]),
            BTreeMap::new(),
        );
        let b = String::from_utf8(s.canonical_bytes().to_vec()).unwrap();
        assert!(!b.contains("\"conflicts\""), "{b}");
        assert!(!b.contains("\"groups\""), "{b}");
        assert!(!b.contains("\"files\""), "{b}");
        assert!(!b.contains("\"tags\""), "{b}");
    }

    #[test]
    fn test_coverage_order_uses_missing_key_as_zero() {
        let a = BTreeMap::from([(dev(1), 5u64)]);
        let b = BTreeMap::from([(dev(1), 5u64), (dev(2), 1u64)]);
        assert_eq!(cmp_coverage(&b, &a), CoverageOrder::Greater);
        assert_eq!(cmp_coverage(&a, &b), CoverageOrder::Less);
        let c = BTreeMap::from([(dev(2), 5u64)]);
        assert_eq!(cmp_coverage(&a, &c), CoverageOrder::Incomparable);
        assert!(coverage_ge(&b, &a));
        assert!(!coverage_ge(&a, &b));
    }

    #[test]
    fn test_select_snapshot_prefers_dominant_coverage() {
        let weak = SnapshotCandidate {
            key: "aaa".into(),
            coverage: BTreeMap::from([(dev(1), 5u64)]),
            last_modified: Some("2026-10-08T13:20:11Z".into()),
        };
        let strong = SnapshotCandidate {
            key: "bbb".into(),
            coverage: BTreeMap::from([(dev(1), 9u64)]),
            last_modified: Some("2026-10-07T13:20:11Z".into()),
        };
        let sel = select_snapshot(&[weak.clone(), strong.clone()]).unwrap();
        // 分量序优先于时间 ⇒ 选覆盖更大的，哪怕它更旧
        assert_eq!(sel.key, "bbb");
    }

    #[test]
    fn test_select_snapshot_incomparable_uses_server_time_then_key() {
        let a = SnapshotCandidate {
            key: "zzz".into(),
            coverage: BTreeMap::from([(dev(1), 5u64)]),
            last_modified: Some("2026-10-08T13:20:11Z".into()),
        };
        let b = SnapshotCandidate {
            key: "aaa".into(),
            coverage: BTreeMap::from([(dev(2), 5u64)]),
            last_modified: Some("2026-10-07T13:20:11Z".into()),
        };
        // 不可比 ⇒ Last-Modified 新者
        let sel = select_snapshot(&[a.clone(), b.clone()]).unwrap();
        assert_eq!(sel.key, "zzz");
        // 时间并列 ⇒ key 字典序取小者（G2 兜底）
        let b2 = SnapshotCandidate {
            last_modified: a.last_modified.clone(),
            ..b.clone()
        };
        let sel = select_snapshot(&[a.clone(), b2]).unwrap();
        assert_eq!(sel.key, "aaa");
    }

    #[test]
    fn test_select_snapshot_never_uses_list_order() {
        // G2：List 无顺序语义 ⇒ 换输入顺序结果必须相同
        let a = SnapshotCandidate {
            key: "aaa".into(),
            coverage: BTreeMap::from([(dev(1), 5u64)]),
            last_modified: None,
        };
        let b = SnapshotCandidate {
            key: "bbb".into(),
            coverage: BTreeMap::from([(dev(2), 5u64)]),
            last_modified: None,
        };
        let s1 = select_snapshot(&[a.clone(), b.clone()]).unwrap();
        let s2 = select_snapshot(&[b, a.clone()]).unwrap();
        assert_eq!(s1.key, s2.key);
        assert_eq!(s1.key, "aaa");
    }

    #[test]
    fn test_groups_window_k_is_three() {
        assert_eq!(GROUPS_WINDOW_K, 3);
        assert_eq!(SNAPSHOT_KEEP, 5);
    }

    #[test]
    fn test_conflicts_sorted_by_device_then_kind() {
        let mut n = note(9, None);
        n.conflicts = vec![
            ConflictView::meta(&dev(3), BTreeMap::new()),
            ConflictView::meta(&dev(1), BTreeMap::new()),
            ConflictView::delete_intent(&dev(1)),
        ];
        let s = Snapshot::new(
            BTreeMap::new(),
            BTreeMap::from([("g-1".to_string(), n)]),
            BTreeMap::new(),
        );
        let b = String::from_utf8(s.canonical_bytes().to_vec()).unwrap();
        let i_d1 = b.find(&dev(1)).unwrap();
        let i_d3 = b.find(&dev(3)).unwrap();
        assert!(i_d1 < i_d3, "{b}");
        // 同 device ⇒ kind 升序：delete_intent < meta
        let i_meta = b.find("\"kind\":\"meta\"").unwrap();
        let i_del = b.find("\"kind\":\"delete_intent\"").unwrap();
        assert!(i_del < i_meta, "{b}");
    }
}
