//! **M7 · 压缩 + GC**（定稿 §8.2 / §8.3 / §8.4 / INV6 / INV16 / INV24）
//!
//! ## 两项维护的定位（§8.1）
//!
//! | 操作 | 影响正确性 | 可重复执行 | 可无限延后 |
//! | --- | --- | --- | --- |
//! | 快照压缩 | 否，只影响冷启动快慢 | 是 | 是 |
//! | blob GC | 否，只影响存储账单 | 是 | **是，永不执行也正确** |
//!
//! ⇒ **不需要选举、不需要租约、不需要主设备。**
//!
//! ## INV6：压缩与 GC 的失败**不得影响同步结果**
//!
//! ⇒ 维护**永远不进同步的关键路径**：本模块的全部函数都返回 `Result`，
//! 调用方（引擎/命令层）只把错误记成告警，**不中断同步**。
//!
//! ## INV24：任何 age 判据**不得依赖客户端时钟**
//!
//! GC age 下限（§8.3）、快照折叠 age 宽限期（§8.2）、设备退役下限（§3.6）
//! 一律取**对象存储服务端 `Last-Modified`**；服务端当前时刻由
//! [`ObjectStore::server_now`] 的探针读出（拿不到 ⇒ 保守跳过）。
//!
//! ## 增长闭环（2026-12-26 修复）
//!
//! 压缩必须形成闭环，否则云端日志段 / tree / blob 只增不减：
//! 1. **增量基点**：以上一份「覆盖向量最大」的快照为基点折叠新段（`latest` 可能被
//!    慢设备推回低覆盖，不能盲信），已折叠的笔记不会因下一次压缩而消失；
//! 2. **覆盖向量 = 段号**（max seq，不是段数）；折叠必须从基点的连续前缀开始，
//!    遇宽限期 / 缺段即停；
//! 3. **写回自己** `state.json` 的 `log_floor`（所有权不越界）后才删自己的旧段；
//!    别的设备的段由它自己清理（被本快照覆盖后即使不必重写快照也会清理）；
//! 4. **GC 同时回收不可达 tree 与 blob**，可达集包含快照（含 `latest` 指向者与
//!    `groups[].winner_tree`）与所有现存日志段引用的 tree 及其文件；
//! 5. 自动维护按可折叠 tail 的字节量估计（≈1000 条记录）触发压缩，压缩过后
//!    用分片游标续扫 GC，避免每轮同步重复做可达集物化。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::objstore::canonical::{merge, LogRecord, NoteState, RevGroup, SwapOutcome};
use crate::objstore::model::Tree;
use crate::objstore::params::{
    DEVICE_RETIRE_DAYS, GC_MIN_AGE_DAYS, SNAPSHOT_FOLD_GRACE_DAYS, SNAPSHOT_KEEP,
};
use crate::objstore::prefix::CloudPrefix;
use crate::objstore::record::Segment;
use crate::objstore::snapshot::{
    parse_http_date, select_snapshot, Snapshot, SnapshotCandidate, SnapshotNote,
};
use crate::objstore::state::{DeviceState, LocalState};
use crate::store::ObjectStore;

/// GC 默认每轮扫描分片数（blobs 与 trees 共用同号分片）
const GC_SHARDS_PER_ROUND: usize = 4;

/// **压缩报告**
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactReport {
    /// 本轮是否跳过
    pub skipped: bool,
    /// 跳过/完成的原因
    pub reason: String,
    /// 写出的快照 key（hash 部分）
    pub snapshot_hash: Option<String>,
    /// 覆盖向量
    pub coverage: BTreeMap<String, u64>,
    /// 被裁掉的旧快照
    pub pruned: Vec<String>,
    /// 折叠进去的段数
    pub segments: usize,
    /// 折叠进去的记录数
    pub records: usize,
    /// 本轮删除的**自己**的已覆盖旧日志段数
    #[serde(default)]
    pub deleted_segments: usize,
    /// 本机云端 `state.json` 当前的 `log_floor`
    #[serde(default)]
    pub log_floor: u64,
}

/// **GC 报告**
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcReport {
    /// 本轮是否跳过
    pub skipped: bool,
    /// 原因
    pub reason: String,
    /// 扫描到的对象数
    pub scanned: usize,
    /// 删除的键
    pub deleted: Vec<String>,
    /// 可达集大小（可达 blob + 可达 tree）
    pub reachable: usize,
}

/// **GC 游标**（可中断、可续跑）
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcCursor {
    /// 下一个要处理的前缀（`"a3/"` 形式；空 = 从头开始）
    #[serde(default)]
    pub prefix: String,
}

// ---------------------------------------------------------------- 压缩

/// **压缩**（§8.2；手动入口：有多少可折叠段就折叠多少）
///
/// 步骤：
/// 0. **增量基点**：取云端覆盖向量最大的快照（无快照则空基点）；
/// 1. 拉各设备 `state.json` + 各设备的日志段清单（**带服务端 `Last-Modified`**）；
/// 2. **只折叠 age ≥ 7 天的段**（D4 宽限期；age 基准 = 服务端时间，INV24），
///    且必须从基点覆盖的下一段起**连续**折叠；
/// 3. 在基点状态上折叠出规范状态 ⇒ 构造快照（覆盖向量 = 各设备最大已折叠段号）；
/// 4. `PUT snapshot/{hash}.json` + 回读校验；
/// 5. `PUT snapshot/latest.json`（**无条件**，last-writer-wins）；
/// 6. 保留最近 5 个快照（**必须包含 `latest` 指向的那份**，I1）；
/// 7. **只更新自己的** `state.json.log_floor`（所有权不越界）并删除自己的旧段。
pub async fn compact(
    store: &dyn ObjectStore,
    prefix: &CloudPrefix,
    state: &mut LocalState,
) -> Result<CompactReport, String> {
    compact_ex(store, prefix, state, 0).await
}

/// **压缩（带自动触发阈值）**：`min_foldable_bytes > 0` 时，可折叠段对象总字节
/// 不足阈值就**在 GET 段内容之前跳过**（避免为了数字节而每轮拉全部段内容）。
///
/// 阈值口径见 `params::COMPACT_TAIL_BYTES_EST`（≈ `COMPACT_TAIL_THRESHOLD` 条记录）。
pub async fn compact_ex(
    store: &dyn ObjectStore,
    prefix: &CloudPrefix,
    state: &mut LocalState,
    min_foldable_bytes: usize,
) -> Result<CompactReport, String> {
    let mut rep = CompactReport::default();

    // ① 设备发现 + state.json
    let devs = list_devices(store, prefix).await?;
    if devs.is_empty() {
        rep.skipped = true;
        rep.reason = "云端没有任何设备，无可压缩内容".into();
        return Ok(rep);
    }
    let mut ds: BTreeMap<String, DeviceState> = BTreeMap::new();
    for d in &devs {
        if let Some(s) = get_device_state(store, prefix, d).await? {
            ds.insert(d.clone(), s);
        }
    }

    // ② 增量基点：**覆盖最大的快照**（不盲信 latest：慢设备可能把指针推回低覆盖）
    let base = load_best_snapshot(store, prefix).await?;
    let base_cov = base
        .as_ref()
        .map(|(_, s)| s.coverage.clone())
        .unwrap_or_default();

    // ③ 服务端当前时刻（INV24；拿不到 ⇒ 保守：不折叠任何段）
    let probe = prefix.key(&format!("maintenance/probe-{}.json", state.device));
    let Some(server_now) = store.server_now(&probe).await? else {
        rep.skipped = true;
        rep.reason = "拿不到服务端时间（INV24）⇒ 本轮不压缩".into();
        return Ok(rep);
    };

    // ④ 逐设备找「可折叠」的连续段前缀（age ≥ 7 天，且 seq > 基点覆盖）
    let mut coverage = base_cov.clone();
    let mut foldable_seqs: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    let mut foldable_bytes = 0usize;
    for (dev, d) in &ds {
        let base_cov_dev = base_cov.get(dev).copied().unwrap_or(0);
        if base_cov_dev >= d.last_seq {
            continue;
        }
        let entries = store
            .list_objects(&prefix.device_log_prefix(dev))
            .await
            .unwrap_or_default();
        let mut meta: BTreeMap<u64, (i64, usize)> = BTreeMap::new();
        for e in &entries {
            let Some(name) = e.key.rsplit('/').next() else {
                continue;
            };
            let Some(seq) = name.strip_suffix(".jsonl").and_then(|s| s.parse::<u64>().ok()) else {
                continue;
            };
            if seq <= base_cov_dev || seq > d.last_seq {
                continue;
            }
            let Some(lm) = e.last_modified.as_deref().and_then(parse_http_date) else {
                continue; // 拿不到服务端时间 ⇒ 保守不折叠（也不能越过它）
            };
            meta.insert(seq, (lm, e.size as usize));
        }
        let mut seqs: Vec<u64> = Vec::new();
        let mut bytes = 0usize;
        let mut next = base_cov_dev + 1;
        while next <= d.last_seq {
            let Some((lm, size)) = meta.get(&next).copied() else {
                break; // 缺段（或时间未知）⇒ 不越过：coverage 必须表示连续前缀
            };
            let age_days = (server_now - lm) / 86_400;
            if age_days < SNAPSHOT_FOLD_GRACE_DAYS {
                break; // 宽限期内 ⇒ 留在尾巴里等潜在迟到者（D4）
            }
            seqs.push(next);
            bytes += size;
            next += 1;
        }
        if !seqs.is_empty() {
            coverage.insert(dev.clone(), *seqs.last().unwrap());
            foldable_bytes += bytes;
            foldable_seqs.insert(dev.clone(), seqs);
        }
    }

    // 自动触发阈值（B4 的字节近似）：不够就不 GET 内容、不写 O(库规模) 的快照
    let skip_reason = if foldable_seqs.is_empty() {
        Some("没有 age 达标的可折叠段（D4 宽限期）".to_string())
    } else if min_foldable_bytes > 0 && foldable_bytes < min_foldable_bytes {
        Some(format!(
            "可折叠 tail 约 {} KB，未达自动压缩阈值 {} KB",
            foldable_bytes / 1024,
            min_foldable_bytes / 1024
        ))
    } else {
        None
    };

    let mut wrote_snapshot = false;
    if let Some(reason) = skip_reason {
        rep.skipped = true;
        rep.reason = reason;
        rep.coverage = base_cov.clone();
    } else {
        // ⑤ 拉取可折叠段记录（读失败 / 解析失败即 Err，绝不静默按缺记录折叠）
        let mut all_records: Vec<LogRecord> = Vec::new();
        for (dev, seqs) in &foldable_seqs {
            let mut recs = Vec::new();
            for seq in seqs {
                let key = prefix.device_log(dev, *seq);
                let bytes = store
                    .get(&key)
                    .await
                    .map_err(|e| format!("OBJ_LOG_SEGMENT_MISSING: 压缩读取段 {key} 失败: {e}"))?;
                let rs = Segment::parse(*seq, &bytes)?;
                recs.extend(rs);
            }
            rep.segments += seqs.len();
            rep.records += recs.len();
            all_records.extend(recs);
        }
        rep.coverage = coverage.clone();

        // ⑥ 基点状态（上一份快照）—— 只增不丢：新快照必须包含基点已有的全部笔记
        let mut notes: BTreeMap<String, NoteState> = BTreeMap::new();
        let mut deleted: BTreeMap<String, u64> = BTreeMap::new();
        if let Some((_, base_snap)) = &base {
            for (guid, sn) in &base_snap.notes {
                notes.insert(guid.clone(), note_state_from_snapshot(sn));
            }
            deleted = base_snap.deleted.clone(); // 云端墓碑永不剪除（INV14）
        }

        // 预取折叠要用的 tree（缺失即 Err，绝不退化成空树折叠）
        let mut tree_ids: BTreeSet<String> = BTreeSet::new();
        for st in notes.values() {
            collect_state_tree_ids(st, &mut tree_ids);
        }
        for r in &all_records {
            if let Some(id) = &r.tree {
                tree_ids.insert(id.clone());
            }
        }
        let mut trees: HashMap<String, Tree> = HashMap::new();
        for id in tree_ids {
            let key = prefix.tree(&id);
            let bytes = store
                .get(&key)
                .await
                .map_err(|e| format!("OBJ_TREE_MISSING: 压缩折叠需要 tree {id}，读取失败: {e}"))?;
            trees.insert(id, Tree::parse(&bytes)?);
        }

        // ⑦ 折叠新记录到基点状态
        let mut by_guid: BTreeMap<String, Vec<LogRecord>> = BTreeMap::new();
        for r in &all_records {
            by_guid.entry(r.guid.clone()).or_default().push(r.clone());
        }
        for (guid, recs) in by_guid {
            let mut st = notes
                .get(&guid)
                .cloned()
                .unwrap_or_else(NoteState::empty);
            let mut future: BTreeMap<u64, Vec<LogRecord>> = BTreeMap::new();
            let mut late: Vec<LogRecord> = Vec::new();
            for r in recs {
                if r.rev > st.rev {
                    future.entry(r.rev).or_default().push(r);
                } else {
                    late.push(r);
                }
            }
            for (_rev, mut g) in future {
                g.sort_by(LogRecord::cmp_canonical);
                let refs: Vec<&LogRecord> = g.iter().collect();
                let mut tree_of = |id: &str| trees.get(id).cloned();
                st = merge(&st, &refs, &mut tree_of);
            }
            // 迟到记录（§5.4）：仅处理「同 rev 组且候选更小」的换位；
            // 更早组 / 窗口外保持基点状态（与引擎的残余边界一致，宁可不换位）
            late.sort_by(LogRecord::cmp_canonical);
            for r in late {
                let Some(g) = st.groups.iter().find(|g| g.rev == r.rev).cloned() else {
                    continue;
                };
                if g.cands.contains(&r.device) {
                    continue; // 已被基点吸收（幂等）
                }
                if r.rev != st.rev {
                    continue; // 更早组 ⇒ 保守不改写规范树
                }
                let group_recs: Vec<LogRecord> = all_records
                    .iter()
                    .filter(|x| x.guid == guid && x.rev == r.rev)
                    .cloned()
                    .collect();
                let mut tree_of = |id: &str| trees.get(id).cloned();
                if let SwapOutcome::Swapped { tree, conflicts } =
                    crate::objstore::canonical::swap(&st, &r, &group_recs, Some(&g), &mut tree_of)
                {
                    let mut cands = g.cands.clone();
                    cands.push(r.device.clone());
                    cands.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
                    let newg = RevGroup {
                        rev: r.rev,
                        winner_device: r.device.clone(),
                        winner_tree: r.tree.clone(),
                        cands,
                    };
                    st.tree = Some(tree);
                    st.conflicts = conflicts;
                    match st.groups.iter().position(|x| x.rev == r.rev) {
                        Some(pos) => st.groups[pos] = newg,
                        None => st.groups.push(newg),
                    }
                }
            }
            notes.insert(guid, st);
        }

        let mut snap_notes: BTreeMap<String, SnapshotNote> = BTreeMap::new();
        for (guid, st) in &notes {
            snap_notes.insert(guid.clone(), SnapshotNote::from_state(st));
            if st.deleted {
                let e = deleted.entry(guid.clone()).or_insert(st.rev);
                if st.rev > *e {
                    *e = st.rev;
                }
            }
        }
        let snap = Snapshot::new(coverage.clone(), snap_notes, deleted);
        let hash = snap.state_hash.clone();

        // ⑧ 写快照 + 写后回读校验（校验成功之前不删任何旧对象）
        store
            .put_bytes(&prefix.snapshot(&hash), &snap.canonical_bytes(), &[])
            .await?;
        let verify = store.get(&prefix.snapshot(&hash)).await?;
        let parsed = Snapshot::parse(&verify)?;
        if parsed.state_hash != hash {
            return Err("OBJ_SNAPSHOT_VERIFY: 快照写后回读校验 hash 不一致".into());
        }
        rep.snapshot_hash = Some(hash.clone());
        rep.coverage = coverage.clone();

        // ⑨ 推指针（**无条件**，last-writer-wins；纯缓存）
        let latest_body = format!("{{\"hash\":\"{hash}\"}}");
        store
            .put_bytes(&prefix.snapshot_latest(), latest_body.as_bytes(), &[])
            .await?;

        // ⑩ 保留最近 5 个快照（必须含 latest 指向的那份，I1）
        rep.pruned = prune_snapshots(store, prefix, &hash).await?;
        rep.reason = "压缩完成".into();
        wrote_snapshot = true;
    }

    // ⑪ 只提升**自己**的 `log_floor` 并删除自己被快照覆盖的旧段。
    //     跳过（阈值/无新段）时只能用**实际存在的快照覆盖**（不能拿未写入的候选覆盖删段）。
    let target_floor = if wrote_snapshot {
        coverage.get(&state.device).copied().unwrap_or(0)
    } else {
        base_cov.get(&state.device).copied().unwrap_or(0)
    };
    let (new_floor, deleted_n) =
        cleanup_own_segments(store, prefix, &state.device, target_floor).await?;
    rep.deleted_segments = deleted_n;
    rep.log_floor = new_floor;
    if new_floor > state.device_log_floor {
        state.device_log_floor = new_floor;
    }
    if !wrote_snapshot && deleted_n > 0 {
        rep.reason = format!(
            "{}；已清理本机已被快照覆盖的旧段 {deleted_n} 个（log_floor={new_floor}）",
            rep.reason
        );
    }
    Ok(rep)
}

/// 快照条目 → 基点 `NoteState`（与 `LocalState::apply_snapshot` 同口径）
fn note_state_from_snapshot(sn: &SnapshotNote) -> NoteState {
    NoteState {
        rev: sn.rev,
        tree: sn.canonical_tree(),
        deleted: sn.deleted,
        title: sn.title.clone(),
        parent: sn.parent.clone(),
        tags: sn.tags.clone(),
        size: sn.size,
        conflicts: sn.conflicts.clone(),
        groups: sn.groups.clone(),
    }
}

/// 收集基点状态折叠时需要的 tree id（规范树 + 各组胜者树）
fn collect_state_tree_ids(st: &NoteState, out: &mut BTreeSet<String>) {
    if let Some(t) = &st.tree {
        out.insert(t.id());
    }
    for g in &st.groups {
        if let Some(id) = &g.winner_tree {
            out.insert(id.clone());
        }
    }
}

/// 取云端覆盖向量最大的快照（`latest` 只作兜底，不被其低覆盖指针带偏）
async fn load_best_snapshot(
    store: &dyn ObjectStore,
    prefix: &CloudPrefix,
) -> Result<Option<(String, Snapshot)>, String> {
    let entries = store
        .list_objects(&prefix.snapshot_prefix())
        .await
        .unwrap_or_default();
    let mut loaded: Vec<(SnapshotCandidate, Snapshot)> = Vec::new();
    for e in &entries {
        let Some(name) = e.key.rsplit('/').next() else {
            continue;
        };
        if name == "latest.json" {
            continue;
        }
        let hash = name.trim_end_matches(".json").to_string();
        if let Some(s) = get_snapshot(store, prefix, &hash).await? {
            loaded.push((
                SnapshotCandidate {
                    key: hash,
                    coverage: s.coverage.clone(),
                    last_modified: e.last_modified.clone(),
                },
                s,
            ));
        }
    }
    if let Some((h, s)) = get_latest(store, prefix).await? {
        if !loaded.iter().any(|(c, _)| c.key == h) {
            loaded.push((
                SnapshotCandidate {
                    key: h,
                    coverage: s.coverage.clone(),
                    last_modified: None,
                },
                s,
            ));
        }
    }
    if loaded.is_empty() {
        return Ok(None);
    }
    let cands: Vec<SnapshotCandidate> = loaded.iter().map(|(c, _)| c.clone()).collect();
    let Some(sel) = select_snapshot(&cands) else {
        return Ok(None);
    };
    let Some((_, snap)) = loaded.into_iter().find(|(c, _)| c.key == sel.key) else {
        return Ok(None);
    };
    Ok(Some((sel.key, snap)))
}

/// **提升自己的云端 `log_floor` 并删除自己已被覆盖的旧日志段**（§3.1 / §8.2）。
///
/// 顺序不可反：先写 `state.json.log_floor`（解释「更老的段为什么不在」），再删段。
/// 只动 `device` 自己的对象（所有权不越界）；其它设备被覆盖的段由它们自己清理。
async fn cleanup_own_segments(
    store: &dyn ObjectStore,
    prefix: &CloudPrefix,
    device: &str,
    target_floor: u64,
) -> Result<(u64, usize), String> {
    let Some(mut own) = get_device_state(store, prefix, device).await? else {
        return Ok((0, 0));
    };
    // 覆盖向量不能超过本机已提交的 last_seq
    let desired = target_floor.min(own.last_seq);
    let mut floor = own.log_floor;
    if desired > floor {
        floor = desired;
        own.log_floor = floor;
        store
            .put_bytes(&prefix.device_state(device), &own.canonical_bytes(), &[])
            .await?;
    }
    if floor == 0 {
        return Ok((floor, 0));
    }
    let entries = store
        .list_objects(&prefix.device_log_prefix(device))
        .await
        .unwrap_or_default();
    let mut deleted = 0usize;
    for e in entries {
        let Some(name) = e.key.rsplit('/').next() else {
            continue;
        };
        let Some(seq) = name.strip_suffix(".jsonl").and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        if seq <= floor {
            store.delete(&e.key).await?;
            deleted += 1;
        }
    }
    Ok((floor, deleted))
}

/// **裁剪旧快照**（§8.2：保留最近 5 个，按个数不按天数；**必须含 `latest` 指向的那份**）
///
/// 「最近」按**生成序**：这里用**服务端 `Last-Modified`** 排序（INV24：不用本地时钟）。
async fn prune_snapshots(
    store: &dyn ObjectStore,
    prefix: &CloudPrefix,
    keep_hash: &str,
) -> Result<Vec<String>, String> {
    let entries = store.list_objects(&prefix.snapshot_prefix()).await?;
    let mut snaps: Vec<(String, i64)> = Vec::new();
    for e in &entries {
        let Some(name) = e.key.rsplit('/').next() else {
            continue;
        };
        if name == "latest.json" {
            continue;
        }
        let hash = name.trim_end_matches(".json");
        let lm = e
            .last_modified
            .as_deref()
            .and_then(parse_http_date)
            .unwrap_or(0);
        snaps.push((hash.to_string(), lm));
    }
    // 保留集：最新的 N 个 + latest 指向的那份
    let mut by_time = snaps.clone();
    by_time.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut keep: HashSet<String> = by_time
        .iter()
        .take(SNAPSHOT_KEEP)
        .map(|(h, _)| h.clone())
        .collect();
    keep.insert(keep_hash.to_string());
    // 旧快照也可能是 latest 当前指针（last-writer-wins 可能指回旧快照，I1）⇒ 一并保留
    if let Some((pinned, _)) = get_latest(store, prefix).await? {
        keep.insert(pinned);
    }
    let mut pruned = Vec::new();
    for (h, _) in &snaps {
        if keep.contains(h) {
            continue;
        }
        store.delete(&prefix.snapshot(h)).await?;
        pruned.push(h.clone());
    }
    Ok(pruned)
}

// ---------------------------------------------------------------- GC

/// **GC**（§8.3）
///
/// **三条前置，缺一不可**（INV16 / D2）：
/// ① **新鲜视图**：可达集必须用**当次新取的**视图计算，**禁止**用本地缓存的旧快照；
/// ② **水位-冷启动**：任一设备 `log_floor` 没有现存快照覆盖 ⇒ 本轮跳过（先冷启动重建）；
/// ③ **可达集物化**：可达集必须**物化成集合**后才能开始删。
///
/// 只删同时满足三条的 **blob 与 tree**：
/// 1. 不在可达集里；
/// 2. 对象年龄 > 7 天（**基准 = 服务端 `Last-Modified`**，INV24）；
/// 3. 不被任何设备 `log_floor` 之前、尚未压缩的日志段引用（可达集已含全部现存段 ⇒ 天然满足）。
pub async fn gc(
    store: &dyn ObjectStore,
    prefix: &CloudPrefix,
    cursor: &mut GcCursor,
) -> Result<GcReport, String> {
    gc_with_shards(store, prefix, cursor, GC_SHARDS_PER_ROUND).await
}

/// **GC（指定每轮扫描分片数）**：自动维护一次扫更多片以尽早回收压缩产生的垃圾。
pub async fn gc_with_shards(
    store: &dyn ObjectStore,
    prefix: &CloudPrefix,
    cursor: &mut GcCursor,
    shards_per_round: usize,
) -> Result<GcReport, String> {
    let mut rep = GcReport::default();

    // ① 前置①：**新鲜视图** —— 本轮全部 List 都是当次新取的（不使用任何缓存）
    // ② 服务端当前时刻（拿不到 ⇒ 保守跳过）
    let probe = prefix.key("maintenance/probe-gc.json");
    let Some(server_now) = store.server_now(&probe).await? else {
        rep.skipped = true;
        rep.reason = "拿不到服务端时间（INV24）⇒ 本轮不删任何对象".into();
        return Ok(rep);
    };

    // 设备与 state.json
    let devs = list_devices(store, prefix).await?;
    let mut ds: BTreeMap<String, DeviceState> = BTreeMap::new();
    for d in &devs {
        if let Some(s) = get_device_state(store, prefix, d).await? {
            ds.insert(d.clone(), s);
        }
    }

    // 快照列表 + 内容（**当次新取** ⇒ 前置①）；`latest` 指向的那份即使出窗也算（I1）
    let snap_entries = store.list_objects(&prefix.snapshot_prefix()).await?;
    let mut snap_hashes: Vec<String> = Vec::new();
    for e in &snap_entries {
        if let Some(name) = e.key.rsplit('/').next() {
            if name != "latest.json" {
                snap_hashes.push(name.trim_end_matches(".json").to_string());
            }
        }
    }
    if let Some((h, _)) = get_latest(store, prefix).await? {
        if !snap_hashes.contains(&h) {
            snap_hashes.push(h);
        }
    }
    let mut snaps: Vec<Snapshot> = Vec::new();
    for h in &snap_hashes {
        if let Some(s) = get_snapshot(store, prefix, h).await? {
            snaps.push(s);
        }
    }

    // ② 前置②：任一设备 `log_floor > 0` ⇒ 必须有现存快照覆盖到该 floor，
    //    否则它的旧段已删而快照缺失 ⇒ 可达集不完整，本轮**不删任何对象**
    for (dev, d) in &ds {
        if d.log_floor > 0 {
            let covered = snaps
                .iter()
                .any(|s| s.coverage.get(dev).copied().unwrap_or(0) >= d.log_floor);
            if !covered {
                rep.skipped = true;
                rep.reason = format!(
                    "设备 {dev} 的 log_floor {} 没有现存快照覆盖 ⇒ 本轮跳过（前置②）",
                    d.log_floor
                );
                return Ok(rep);
            }
        }
    }

    // ③ 前置③：**物化可达集**（blob 与 tree 都物化）
    //
    // 逐对象串行 GET 在真实库（500+ 日志段 + 500+ tree）上要约 20 次/秒的 RTT 累积；
    // 手机端桥调用阻塞 UI 线程会被系统判 APP_FREEZE（THREAD_BLOCK_6S，2026-12-27 实测）。
    // 这里先把候选 tree id 收齐，再对日志段 / tree 做有界并发 GET，最后展开 blob。
    let mut candidate_trees: HashSet<String> = HashSet::new();
    let mut reachable_blobs: HashSet<String> = HashSet::new();
    for s in &snaps {
        for n in s.notes.values() {
            if let Some(tid) = &n.tree {
                candidate_trees.insert(tid.clone());
            }
            for f in &n.files {
                reachable_blobs.insert(f.h.clone());
            }
            for g in &n.groups {
                if let Some(tid) = &g.winner_tree {
                    candidate_trees.insert(tid.clone());
                }
            }
        }
    }
    // 所有仍存在的日志段所引用的 tree（再由 tree 展开到 blob）
    for dev in &devs {
        let entries = store
            .list_objects(&prefix.device_log_prefix(dev))
            .await
            .unwrap_or_default();
        let mut segs: Vec<(u64, String)> = Vec::new();
        for e in &entries {
            let Some(name) = e.key.rsplit('/').next() else {
                continue;
            };
            if let Some(seq) = name.strip_suffix(".jsonl").and_then(|s| s.parse::<u64>().ok()) {
                segs.push((seq, e.key.clone()));
            }
        }
        segs.sort_by_key(|(seq, _)| *seq);
        let seq_by_key: HashMap<String, u64> =
            segs.iter().map(|(seq, k)| (k.clone(), *seq)).collect();
        let keys: Vec<String> = segs.iter().map(|(_, k)| k.clone()).collect();
        for (key, res) in get_many(store, &keys).await {
            let bytes = res.map_err(|er| format!("GC 读取日志段 {key} 失败: {er}"))?;
            let seq = seq_by_key.get(&key).copied().unwrap_or(0);
            let rs = Segment::parse(seq, &bytes)?;
            for r in rs {
                if let Some(tree_id) = r.tree {
                    candidate_trees.insert(tree_id);
                }
            }
        }
    }
    // 快照 / 日志引用的 tree 都算可达；空树是约定常量，不读对象
    let empty_tree = crate::objstore::prefix::content_id(crate::objstore::model::EMPTY_TREE_HASH);
    let mut reachable_trees: HashSet<String> = HashSet::new();
    let mut tree_ids: Vec<String> = Vec::new();
    for tid in candidate_trees {
        if tid != empty_tree {
            tree_ids.push(tid.clone());
        }
        reachable_trees.insert(tid);
    }
    tree_ids.sort();
    let tree_keys: Vec<String> = tree_ids.iter().map(|tid| prefix.tree(tid)).collect();
    for (key, res) in get_many(store, &tree_keys).await {
        match res {
            Ok(bytes) => {
                let t = Tree::parse(&bytes)?;
                for f in &t.files {
                    reachable_blobs.insert(f.h.clone());
                }
            }
            Err(e) => {
                rep.skipped = true;
                rep.reason = format!("可达集缺树 ⇒ 本轮跳过 GC：OBJ_TREE_MISSING {key}: {e}");
                return Ok(rep);
            }
        }
    }
    rep.reachable = reachable_blobs.len() + reachable_trees.len();

    // ④ 按前缀分片扫 blob + tree（游标可中断、可续跑）
    let shards = shards_per_round.clamp(1, 256);
    let start = if cursor.prefix.is_empty() {
        0usize
    } else {
        u8::from_str_radix(cursor.prefix.trim_matches('/'), 16).unwrap_or(0) as usize % 256
    };
    for i in 0..shards {
        let shard = (start + i) % 256;
        let sh = format!("{:02x}", shard);
        // ---- blobs
        let entries = store
            .list_objects(&prefix.key(&format!("blobs/{sh}/")))
            .await
            .unwrap_or_default();
        for e in &entries {
            rep.scanned += 1;
            let Some(hash) = e.key.rsplit('/').next() else {
                continue;
            };
            let blob_id = format!("{sh}/{hash}");
            if reachable_blobs.contains(&blob_id) {
                continue; // 条件①
            }
            let Some(lm) = e.last_modified.as_deref().and_then(parse_http_date) else {
                continue; // 拿不到服务端时间 ⇒ 保守不删
            };
            let age_days = (server_now - lm) / 86_400;
            if age_days < GC_MIN_AGE_DAYS {
                continue; // 条件②
            }
            store.delete(&e.key).await?;
            rep.deleted.push(e.key.clone());
        }
        // ---- trees
        let entries = store
            .list_objects(&prefix.key(&format!("trees/{sh}/")))
            .await
            .unwrap_or_default();
        for e in &entries {
            rep.scanned += 1;
            let Some(hash) = e.key.rsplit('/').next() else {
                continue;
            };
            let tree_id = format!("{sh}/{hash}");
            if reachable_trees.contains(&tree_id) {
                continue; // 条件①
            }
            let Some(lm) = e.last_modified.as_deref().and_then(parse_http_date) else {
                continue;
            };
            let age_days = (server_now - lm) / 86_400;
            if age_days < GC_MIN_AGE_DAYS {
                continue; // 条件②
            }
            store.delete(&e.key).await?;
            rep.deleted.push(e.key.clone());
        }
    }
    let next = (start + shards) % 256;
    cursor.prefix = format!("{next:02x}/");
    // 报告里**必须写出分片窗口**：只说「扫描 1 个对象」会让人以为桶里只有 1 个对象
    rep.reason = format!(
        "扫描 {} 个对象（blob+tree，分片 {:02x}–{:02x}，全桶共 256 片），删除 {} 个；下一轮从 {:02x} 起",
        rep.scanned,
        start % 256,
        (start + shards - 1) % 256,
        rep.deleted.len(),
        next
    );
    Ok(rep)
}

/// GC 可达集并发度：日志段 / tree 都是小对象，串行 GET 在真实库上会拖到十几秒
const GC_FETCH_CONCURRENCY: usize = 24;

/// 有界并发 GET（返回按 key 排序，保证结果确定性）；单个失败以 `Err` 原样带回
async fn get_many(
    store: &dyn ObjectStore,
    keys: &[String],
) -> Vec<(String, Result<Vec<u8>, String>)> {
    use futures::stream::{self, StreamExt};
    let mut out: Vec<(String, Result<Vec<u8>, String>)> =
        stream::iter(keys.iter().cloned().map(|k| async move {
            let r = store.get(&k).await;
            (k, r)
        }))
        .buffer_unordered(GC_FETCH_CONCURRENCY)
        .collect()
        .await;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// **设备退役判定**（§3.6）
///
/// - 退役条件：设备 `retired = true` **或** 其**最后一个日志段对象的服务端 `Last-Modified`**
///   距今 ≥ 60 天；
/// - **且**它所有日志段都已被当前快照的覆盖向量包含；
/// - **宽限期下限**：该服务端时间距今还必须 ≥ 回收站 30 天 + 快照 age 宽限期 7 天 = 37 天。
/// - **判不准则宁可永不退役**（G1）。
pub fn retire_decision(
    _device: &str,
    retired_flag: bool,
    last_segment_modified: Option<i64>,
    server_now: Option<i64>,
    snapshot_coverage: Option<u64>,
    device_last_seq: u64,
) -> bool {
    if retired_flag {
        // 主动声明退役：仍需「所有段已被覆盖」
        return snapshot_coverage.map(|c| c >= device_last_seq).unwrap_or(false);
    }
    let (Some(lm), Some(now)) = (last_segment_modified, server_now) else {
        return false; // 判不准 ⇒ 永不退役
    };
    let age_days = (now - lm) / 86_400;
    if age_days < DEVICE_RETIRE_DAYS {
        return false;
    }
    let floor = crate::objstore::params::TRASH_KEEP_DAYS + SNAPSHOT_FOLD_GRACE_DAYS;
    if age_days < floor {
        return false; // 不得低于宽限期下限
    }
    snapshot_coverage
        .map(|c| c >= device_last_seq)
        .unwrap_or(false)
}

// ---------------------------------------------------------------- 云端访问辅助

/// **List `devices/` 一级前缀**
pub async fn list_devices(store: &dyn ObjectStore, prefix: &CloudPrefix) -> Result<Vec<String>, String> {
    let keys = store.list_keys(&prefix.devices_prefix()).await?;
    let mut out: BTreeSet<String> = BTreeSet::new();
    for k in keys {
        let rest = k.strip_prefix(&prefix.devices_prefix()).unwrap_or_default();
        let dev = rest.split('/').next().unwrap_or_default();
        if !dev.is_empty() {
            out.insert(dev.to_string());
        }
    }
    Ok(out.into_iter().collect())
}

/// **GET `devices/{dev}/state.json`**
pub async fn get_device_state(
    store: &dyn ObjectStore,
    prefix: &CloudPrefix,
    dev: &str,
) -> Result<Option<DeviceState>, String> {
    match store.get(&prefix.device_state(dev)).await {
        Ok(b) => Ok(Some(DeviceState::parse(&b)?)),
        Err(e) if e.contains("SYNC_NOT_FOUND") => Ok(None),
        Err(e) => Err(e),
    }
}

/// **GET `snapshot/latest.json`** ⇒ `(hash, snapshot)`
pub async fn get_latest(
    store: &dyn ObjectStore,
    prefix: &CloudPrefix,
) -> Result<Option<(String, Snapshot)>, String> {
    #[derive(Deserialize)]
    struct Latest {
        hash: String,
    }
    let raw = match store.get(&prefix.snapshot_latest()).await {
        Ok(b) => b,
        Err(e) if e.contains("SYNC_NOT_FOUND") => return Ok(None),
        Err(e) => return Err(e),
    };
    let l: Latest = serde_json::from_slice(&raw)
        .map_err(|e| format!("OBJ_SNAPSHOT_PARSE: 解析 latest.json 失败: {e}"))?;
    match get_snapshot(store, prefix, &l.hash).await? {
        Some(s) => Ok(Some((l.hash, s))),
        None => Ok(None),
    }
}

/// **GET `snapshot/{hash}.json`**
pub async fn get_snapshot(
    store: &dyn ObjectStore,
    prefix: &CloudPrefix,
    hash: &str,
) -> Result<Option<Snapshot>, String> {
    match store.get(&prefix.snapshot(hash)).await {
        Ok(b) => Ok(Some(Snapshot::parse(&b)?)),
        Err(e) if e.contains("SYNC_NOT_FOUND") => Ok(None),
        Err(e) => Err(e),
    }
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;
    use crate::objstore::canonical::put_record;
    use crate::objstore::model::TreeFile;
    use crate::objstore::prefix::CloudPrefix;
    use crate::store::MemStore;

    fn dev(n: u8) -> String {
        format!("9f2c4e18-6b7a-4d31-a5e0-77c1d3b9{:04x}", n)
    }

    fn prefix() -> CloudPrefix {
        CloudPrefix::new("alice", "11111111-2222-4333-8444-555555555555").unwrap()
    }

    async fn put_tree_with_blob(
        store: &MemStore,
        p: &CloudPrefix,
        content: &[u8],
    ) -> (String, String, Tree) {
        let blob_id = crate::objstore::prefix::content_id_of(content);
        store
            .put_bytes(&p.blob(&blob_id), content, &[])
            .await
            .unwrap();
        let tree = Tree::new(vec![TreeFile::new(
            "note.md",
            &blob_id,
            content.len() as u64,
        )]);
        let tid = tree.id();
        store
            .put_bytes(&p.tree(&tid), &tree.canonical_bytes(), &[])
            .await
            .unwrap();
        (tid, blob_id, tree)
    }

    async fn put_log(
        store: &MemStore,
        p: &CloudPrefix,
        dev: &str,
        seq: u64,
        recs: &[LogRecord],
    ) {
        let seg = Segment::freeze(seq, recs).unwrap();
        store
            .put_bytes(&p.device_log(dev, seq), &seg.bytes, &[])
            .await
            .unwrap();
    }

    async fn put_dev_state(
        store: &MemStore,
        p: &CloudPrefix,
        dev: &str,
        last_seq: u64,
        floor: u64,
    ) {
        let mut ds = DeviceState::new(dev, "", "");
        ds.last_seq = last_seq;
        ds.log_floor = floor;
        store
            .put_bytes(&p.device_state(dev), &ds.canonical_bytes(), &[])
            .await
            .unwrap();
    }

    #[test]
    fn test_retire_never_below_garbage_floor() {
        let now = 1_000_000_000i64;
        // age = 40 天（> 60 天阈值？不，低于 ⇒ 不退役）
        let lm = now - 40 * 86_400;
        assert!(!retire_decision("d1", false, Some(lm), Some(now), Some(100), 10));
        // age = 70 天 且 已被覆盖 ⇒ 退役
        let lm = now - 70 * 86_400;
        assert!(retire_decision("d1", false, Some(lm), Some(now), Some(100), 10));
        // 拿不到服务端时间 ⇒ 永不退役（G1）
        assert!(!retire_decision("d1", false, Some(lm), None, Some(100), 10));
        // 主动声明退役但未被覆盖 ⇒ 不退役
        assert!(!retire_decision("d1", true, None, Some(now), Some(1), 10));
    }

    #[tokio::test]
    async fn test_gc_skips_when_server_time_unavailable() {
        // 默认实现的 server_now 返回 None ⇒ 保守跳过
        struct NoClock(MemStore);
        #[async_trait::async_trait]
        impl ObjectStore for NoClock {
            async fn head(&self, k: &str) -> Result<Option<crate::store::ObjectHead>, String> {
                self.0.head(k).await
            }
            async fn get(&self, k: &str) -> Result<Vec<u8>, String> {
                self.0.get(k).await
            }
            async fn put_bytes(
                &self,
                k: &str,
                d: &[u8],
                m: &[(String, String)],
            ) -> Result<crate::store::PutReport, String> {
                self.0.put_bytes(k, d, m).await
            }
            async fn put_bytes_if(
                &self,
                k: &str,
                d: &[u8],
                p: crate::store::Precondition<'_>,
                m: &[(String, String)],
            ) -> Result<crate::store::ConditionalPut, String> {
                self.0.put_bytes_if(k, d, p, m).await
            }
            async fn put_file(
                &self,
                k: &str,
                p: &std::path::Path,
                md5: &str,
                ct: Option<&str>,
                m: &[(String, String)],
            ) -> Result<crate::store::PutReport, String> {
                self.0.put_file(k, p, md5, ct, m).await
            }
            async fn put_file_if(
                &self,
                k: &str,
                p: &std::path::Path,
                md5: &str,
                ct: Option<&str>,
                pre: crate::store::Precondition<'_>,
                m: &[(String, String)],
            ) -> Result<crate::store::ConditionalPut, String> {
                self.0.put_file_if(k, p, md5, ct, pre, m).await
            }
            async fn list_keys(&self, p: &str) -> Result<Vec<String>, String> {
                self.0.list_keys(p).await
            }
            async fn list_objects(
                &self,
                p: &str,
            ) -> Result<Vec<crate::store::ObjectEntry>, String> {
                self.0.list_objects(p).await
            }
            async fn delete(&self, k: &str) -> Result<(), String> {
                self.0.delete(k).await
            }
        }
        let store = NoClock(MemStore::new());
        let mut cur = GcCursor::default();
        let rep = gc(&store, &prefix(), &mut cur).await.unwrap();
        assert!(rep.skipped);
        assert_eq!(rep.deleted.len(), 0);
    }

    #[tokio::test]
    async fn test_gc_deletes_only_unreachable_old_blobs() {
        let store = MemStore::new();
        let p = prefix();
        // 两个 blob：一个可达、一个不可达
        let reach = "aa/1111111111111111111111111111111111111111111111111111111111111111";
        let orphan = "aa/2222222222222222222222222222222222222222222222222222222222222222";
        store.put_bytes(&p.blob(reach), b"live", &[]).await.unwrap();
        store.put_bytes(&p.blob(orphan), b"garbage", &[]).await.unwrap();
        // 把两个对象的服务端时间往前调 40 天
        store.backdate(&p.blob(reach), 40);
        store.backdate(&p.blob(orphan), 40);

        let mut cur = GcCursor {
            prefix: "aa/".into(),
            ..Default::default()
        };
        let rep = gc(&store, &p, &mut cur).await.unwrap();
        assert!(!rep.skipped, "{}", rep.reason);
        // 两者都不可达（没有快照引用）⇒ 都会被删
        assert_eq!(rep.deleted.len(), 2, "{:?}", rep.deleted);
    }

    #[tokio::test]
    async fn test_gc_keeps_reachable_blobs() {
        let store = MemStore::new();
        let p = prefix();
        let blob = "aa/1111111111111111111111111111111111111111111111111111111111111111";
        store.put_bytes(&p.blob(blob), b"live", &[]).await.unwrap();
        store.backdate(&p.blob(blob), 40);
        // 造一份快照引用它
        let snap = Snapshot::new(
            BTreeMap::from([(dev(1), 3u64)]),
            BTreeMap::from([(
                "g-1".to_string(),
                SnapshotNote {
                    rev: 1,
                    tree: None,
                    title: None,
                    parent: None,
                    tags: None,
                    size: None,
                    deleted: false,
                    files: vec![TreeFile::new("note.md", blob, 4)],
                    groups: vec![],
                    conflicts: vec![],
                },
            )]),
            BTreeMap::new(),
        );
        store
            .put_bytes(&p.snapshot(&snap.state_hash), &snap.canonical_bytes(), &[])
            .await
            .unwrap();
        store
            .put_bytes(
                &p.snapshot_latest(),
                format!("{{\"hash\":\"{}\"}}", snap.state_hash).as_bytes(),
                &[],
            )
            .await
            .unwrap();
        store.backdate(&p.snapshot(&snap.state_hash), 40);

        let mut cur = GcCursor {
            prefix: "aa/".into(),
            ..Default::default()
        };
        let rep = gc(&store, &p, &mut cur).await.unwrap();
        assert!(!rep.skipped, "{}", rep.reason);
        assert!(
            !rep.deleted.contains(&p.blob(blob)),
            "可达 blob 不得被删：{:?}",
            rep.deleted
        );
    }

    /// **压缩闭环**：写快照 + 写回自己的 floor + 删自己的旧段（不碰别的设备的段）；
    /// 第二次压缩必须以上一份快照为基点，旧笔记不丢。
    #[tokio::test]
    async fn test_compact_incremental_floor_delete_and_preserve_notes() {
        let store = MemStore::new();
        let p = prefix();
        let d1 = dev(1);
        let d2 = dev(2);

        // g1: v1 -> v2（本机 d1）
        let (t1, _b1, tree1) = put_tree_with_blob(&store, &p, b"v1").await;
        let r1 = put_record("g1", 1, &d1, Some(&t1), None);
        let (t2, _b2, _tree2) = put_tree_with_blob(&store, &p, b"v2").await;
        let r2 = put_record("g1", 2, &d1, Some(&t2), Some(&tree1.hash()));
        put_log(&store, &p, &d1, 1, &[r1]).await;
        put_log(&store, &p, &d1, 2, &[r2]).await;
        // g2（另一台 d2）
        let (t3, _b3, _tree3) = put_tree_with_blob(&store, &p, b"peer").await;
        put_log(&store, &p, &d2, 1, &[put_record("g2", 1, &d2, Some(&t3), None)]).await;
        put_dev_state(&store, &p, &d1, 2, 0).await;
        put_dev_state(&store, &p, &d2, 1, 0).await;
        for seq in 1..=2 {
            store.backdate(&p.device_log(&d1, seq), 10);
        }
        store.backdate(&p.device_log(&d2, 1), 10);

        let mut state = LocalState::new("alice", p.lib(), &d1);
        let rep = compact(&store, &p, &mut state).await.unwrap();
        assert!(!rep.skipped, "{}", rep.reason);
        assert_eq!(rep.segments, 3, "三段全部折叠");
        assert_eq!(rep.records, 3);
        assert_eq!(rep.coverage.get(&d1), Some(&2));
        assert_eq!(rep.coverage.get(&d2), Some(&1));
        assert_eq!(rep.deleted_segments, 2, "只删本机两段");
        assert_eq!(rep.log_floor, 2);
        let hash1 = rep.snapshot_hash.clone().expect("必须写快照");

        // 快照内容：两篇都在，规范树进到 v2
        let snap = get_snapshot(&store, &p, &hash1).await.unwrap().unwrap();
        assert!(snap.notes.contains_key("g1") && snap.notes.contains_key("g2"));
        assert_eq!(snap.notes["g1"].rev, 2);
        assert_eq!(snap.notes["g1"].tree.as_deref(), Some(t2.as_str()));

        // 本机 floor 写回云端 + 只删自己的旧段
        let own = get_device_state(&store, &p, &d1).await.unwrap().unwrap();
        assert_eq!(own.log_floor, 2);
        assert_eq!(own.last_seq, 2);
        assert_eq!(state.device_log_floor, 2);
        assert!(store.head(&p.device_log(&d1, 1)).await.unwrap().is_none());
        assert!(store.head(&p.device_log(&d1, 2)).await.unwrap().is_none());
        // 别的设备的段与 floor 不动（所有权不越界）
        assert!(store.head(&p.device_log(&d2, 1)).await.unwrap().is_some());
        let peer = get_device_state(&store, &p, &d2).await.unwrap().unwrap();
        assert_eq!(peer.log_floor, 0);

        // 第二轮：d1 新段 g3 ⇒ 新快照必须保留 g1/g2（增量基点），coverage=段号 3
        let (t4, _b4, _tree4) = put_tree_with_blob(&store, &p, b"g3").await;
        put_log(
            &store,
            &p,
            &d1,
            3,
            &[put_record("g3", 1, &d1, Some(&t4), None)],
        )
        .await;
        put_dev_state(&store, &p, &d1, 3, 2).await;
        store.backdate(&p.device_log(&d1, 3), 10);

        let rep2 = compact(&store, &p, &mut state).await.unwrap();
        assert!(!rep2.skipped, "{}", rep2.reason);
        assert!(rep2.snapshot_hash.is_some());
        assert_eq!(rep2.coverage.get(&d1), Some(&3), "覆盖向量是段号不是段数");
        assert_eq!(rep2.deleted_segments, 1);
        let hash2 = rep2.snapshot_hash.unwrap();
        let snap2 = get_snapshot(&store, &p, &hash2).await.unwrap().unwrap();
        assert_eq!(
            snap2.notes.keys().cloned().collect::<Vec<_>>(),
            vec!["g1", "g2", "g3"],
            "增量压缩不得丢掉上一份快照里的笔记"
        );
        assert_eq!(snap2.notes["g1"].rev, 2);
        assert!(store.head(&p.device_log(&d1, 3)).await.unwrap().is_none());
        let own2 = get_device_state(&store, &p, &d1).await.unwrap().unwrap();
        assert_eq!(own2.log_floor, 3);
        assert_eq!(state.device_log_floor, 3);
    }

    /// **已被快照覆盖**（别的设备压过）⇒ 不重写快照也要清理自己的旧段并抬 floor。
    #[tokio::test]
    async fn test_compact_cleans_own_segments_already_covered_by_snapshot() {
        let store = MemStore::new();
        let p = prefix();
        let d1 = dev(1);
        let (t1, _b1, tree1) = put_tree_with_blob(&store, &p, b"covered").await;
        put_log(&store, &p, &d1, 1, &[put_record("g1", 1, &d1, Some(&t1), None)]).await;
        put_log(&store, &p, &d1, 2, &[put_record("g1", 2, &d1, Some(&t1), None)]).await;
        put_dev_state(&store, &p, &d1, 2, 0).await;
        // 别的设备已压出覆盖 d1 到 2 的快照
        let snap = Snapshot::new(
            BTreeMap::from([(d1.clone(), 2u64)]),
            BTreeMap::from([(
                "g1".to_string(),
                SnapshotNote {
                    rev: 2,
                    tree: Some(t1.clone()),
                    title: None,
                    parent: None,
                    tags: None,
                    size: None,
                    deleted: false,
                    files: tree1.files.clone(),
                    groups: vec![],
                    conflicts: vec![],
                },
            )]),
            BTreeMap::new(),
        );
        store
            .put_bytes(&p.snapshot(&snap.state_hash), &snap.canonical_bytes(), &[])
            .await
            .unwrap();
        store
            .put_bytes(
                &p.snapshot_latest(),
                format!("{{\"hash\":\"{}\"}}", snap.state_hash).as_bytes(),
                &[],
            )
            .await
            .unwrap();

        let mut state = LocalState::new("alice", p.lib(), &d1);
        let rep = compact(&store, &p, &mut state).await.unwrap();
        assert!(rep.skipped);
        assert!(rep.snapshot_hash.is_none(), "无需重写快照");
        assert_eq!(rep.deleted_segments, 2);
        assert_eq!(rep.log_floor, 2);
        assert!(store.head(&p.device_log(&d1, 1)).await.unwrap().is_none());
        assert!(store.head(&p.device_log(&d1, 2)).await.unwrap().is_none());
        let own = get_device_state(&store, &p, &d1).await.unwrap().unwrap();
        assert_eq!(own.log_floor, 2);
        // latest 指针保持不变
        let (latest_hash, _) = get_latest(&store, &p).await.unwrap().unwrap();
        assert_eq!(latest_hash, snap.state_hash);
    }

    /// 宽限期内的段不得折叠、不得删除。
    #[tokio::test]
    async fn test_compact_keeps_young_segments_in_grace_window() {
        let store = MemStore::new();
        let p = prefix();
        let d1 = dev(1);
        let (t1, _b1, _tree1) = put_tree_with_blob(&store, &p, b"fresh").await;
        put_log(&store, &p, &d1, 1, &[put_record("g1", 1, &d1, Some(&t1), None)]).await;
        put_dev_state(&store, &p, &d1, 1, 0).await;
        store.backdate(&p.device_log(&d1, 1), 2); // 2 天 < 7 天宽限期

        let mut state = LocalState::new("alice", p.lib(), &d1);
        let rep = compact(&store, &p, &mut state).await.unwrap();
        assert!(rep.skipped, "宽限期内应跳过");
        assert!(rep.snapshot_hash.is_none());
        assert_eq!(rep.deleted_segments, 0);
        assert!(store.head(&p.device_log(&d1, 1)).await.unwrap().is_some());
        let own = get_device_state(&store, &p, &d1).await.unwrap().unwrap();
        assert_eq!(own.log_floor, 0);
    }

    /// 自动触发阈值：未达阈值直接跳过且不删段；阈值满足才写快照。
    #[tokio::test]
    async fn test_compact_threshold_skips_before_consuming() {
        let store = MemStore::new();
        let p = prefix();
        let d1 = dev(1);
        let (t1, _b1, _tree1) = put_tree_with_blob(&store, &p, b"small").await;
        put_log(&store, &p, &d1, 1, &[put_record("g1", 1, &d1, Some(&t1), None)]).await;
        put_dev_state(&store, &p, &d1, 1, 0).await;
        store.backdate(&p.device_log(&d1, 1), 10);

        let mut state = LocalState::new("alice", p.lib(), &d1);
        let rep = compact_ex(&store, &p, &mut state, 1024 * 1024)
            .await
            .unwrap();
        assert!(rep.skipped);
        assert!(rep.reason.contains("未达自动压缩阈值"), "{}", rep.reason);
        assert!(rep.snapshot_hash.is_none());
        assert_eq!(rep.deleted_segments, 0);
        assert!(store.head(&p.device_log(&d1, 1)).await.unwrap().is_some());
        let own = get_device_state(&store, &p, &d1).await.unwrap().unwrap();
        assert_eq!(own.log_floor, 0);

        // 阈值满足（1 字节）⇒ 正常压缩
        let rep2 = compact_ex(&store, &p, &mut state, 1).await.unwrap();
        assert!(!rep2.skipped, "{}", rep2.reason);
        assert!(rep2.snapshot_hash.is_some());
        assert_eq!(rep2.deleted_segments, 1);
    }

    /// GC 同时回收不可达 tree 与 blob，保留快照与现存日志段引用的 tree/blob。
    #[tokio::test]
    async fn test_gc_reclaims_unreachable_trees_and_blobs() {
        let store = MemStore::new();
        let p = prefix();
        let d1 = dev(1);

        // 快照可达：tree_live + blob_live
        let (tid_live, blob_live, tree_live) = put_tree_with_blob(&store, &p, b"live").await;
        let snap = Snapshot::new(
            BTreeMap::from([(d1.clone(), 1u64)]),
            BTreeMap::from([(
                "g1".to_string(),
                SnapshotNote {
                    rev: 1,
                    tree: Some(tid_live.clone()),
                    title: None,
                    parent: None,
                    tags: None,
                    size: None,
                    deleted: false,
                    files: tree_live.files.clone(),
                    groups: vec![],
                    conflicts: vec![],
                },
            )]),
            BTreeMap::new(),
        );
        store
            .put_bytes(&p.snapshot(&snap.state_hash), &snap.canonical_bytes(), &[])
            .await
            .unwrap();
        store
            .put_bytes(
                &p.snapshot_latest(),
                format!("{{\"hash\":\"{}\"}}", snap.state_hash).as_bytes(),
                &[],
            )
            .await
            .unwrap();

        // 日志段可达：tree_log + blob_log
        let (tid_log, blob_log, _tree_log) = put_tree_with_blob(&store, &p, b"log").await;
        put_log(
            &store,
            &p,
            &d1,
            1,
            &[put_record("g2", 1, &d1, Some(&tid_log), None)],
        )
        .await;
        put_dev_state(&store, &p, &d1, 1, 0).await;

        // 不可达垃圾：tree_old + blob_old
        let (tid_old, blob_old, _tree_old) = put_tree_with_blob(&store, &p, b"orphan").await;

        for k in [
            p.blob(&blob_live),
            p.tree(&tid_live),
            p.blob(&blob_log),
            p.tree(&tid_log),
            p.blob(&blob_old),
            p.tree(&tid_old),
        ] {
            store.backdate(&k, 40);
        }

        let mut cur = GcCursor::default();
        let mut deleted: Vec<String> = Vec::new();
        for _ in 0..64 {
            let rep = gc(&store, &p, &mut cur).await.unwrap();
            assert!(!rep.skipped, "{}", rep.reason);
            deleted.extend(rep.deleted);
        }
        assert!(store.head(&p.blob(&blob_live)).await.unwrap().is_some());
        assert!(store.head(&p.tree(&tid_live)).await.unwrap().is_some());
        assert!(store.head(&p.blob(&blob_log)).await.unwrap().is_some());
        assert!(store.head(&p.tree(&tid_log)).await.unwrap().is_some());
        assert!(
            store.head(&p.blob(&blob_old)).await.unwrap().is_none(),
            "不可达旧 blob 应被回收；deleted={deleted:?}"
        );
        assert!(
            store.head(&p.tree(&tid_old)).await.unwrap().is_none(),
            "不可达旧 tree 应被回收；deleted={deleted:?}"
        );
    }

    /// 前置②：设备有 log_floor 而现存快照未覆盖 ⇒ 跳过 GC，不删任何对象。
    #[tokio::test]
    async fn test_gc_skips_when_floor_not_covered_by_snapshot() {
        let store = MemStore::new();
        let p = prefix();
        let d1 = dev(1);
        put_dev_state(&store, &p, &d1, 5, 5).await;
        let orphan = "aa/3333333333333333333333333333333333333333333333333333333333333333";
        store
            .put_bytes(&p.blob(orphan), b"garbage", &[])
            .await
            .unwrap();
        store.backdate(&p.blob(orphan), 40);

        let mut cur = GcCursor::default();
        let rep = gc(&store, &p, &mut cur).await.unwrap();
        assert!(rep.skipped);
        assert!(rep.reason.contains("log_floor"), "{}", rep.reason);
        assert!(rep.deleted.is_empty());
        assert!(store.head(&p.blob(orphan)).await.unwrap().is_some());
    }
}
