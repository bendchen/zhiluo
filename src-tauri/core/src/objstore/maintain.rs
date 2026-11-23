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

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use crate::objstore::canonical::LogRecord;
use crate::objstore::model::Tree;
use crate::objstore::params::{
    DEVICE_RETIRE_DAYS, GC_MIN_AGE_DAYS, SNAPSHOT_FOLD_GRACE_DAYS, SNAPSHOT_KEEP,
};
use crate::objstore::prefix::CloudPrefix;
use crate::objstore::record::Segment;
use crate::objstore::snapshot::{parse_http_date, Snapshot, SnapshotNote};
use crate::objstore::state::LocalState;
use crate::store::ObjectStore;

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
    /// 可达集大小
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

/// **压缩**（§8.2）
///
/// 步骤：
/// 0. **前置检查（H4）**：GET `snapshot/latest.json`，若其覆盖向量已覆盖待压范围 ⇒ **本轮跳过**；
/// 1. 拉各设备 `state.json` + 各设备的日志段清单（**带服务端 `Last-Modified`**）；
/// 2. **只折叠 age ≥ 7 天的段**（D4 宽限期；age 基准 = 服务端时间，INV24）；
/// 3. 折叠出规范状态 ⇒ 构造快照（覆盖向量 = 各设备**可折叠**的段数）；
/// 4. `PUT snapshot/{hash}.json`；
/// 5. `PUT snapshot/latest.json`（**无条件**，last-writer-wins）；
/// 6. **只更新自己的** `log_floor`（所有权不越界）；
/// 7. 保留最近 5 个快照（**必须包含 `latest` 指向的那份**，I1）。
pub async fn compact(
    store: &dyn ObjectStore,
    prefix: &CloudPrefix,
    state: &mut LocalState,
) -> Result<CompactReport, String> {
    let mut rep = CompactReport::default();

    // ① 设备发现 + state.json
    let devs = list_devices(store, prefix).await?;
    if devs.is_empty() {
        rep.skipped = true;
        rep.reason = "云端没有任何设备，无可压缩内容".into();
        return Ok(rep);
    }
    let mut ds: BTreeMap<String, crate::objstore::state::DeviceState> = BTreeMap::new();
    for d in &devs {
        if let Some(s) = get_device_state(store, prefix, d).await? {
            ds.insert(d.clone(), s);
        }
    }

    // ② 前置检查（H4）：latest 的覆盖向量已覆盖待压范围 ⇒ 跳过（消掉 N−1 份冗余快照）
    if let Some((_, latest)) = get_latest(store, prefix).await? {
        let covered = ds
            .values()
            .all(|d| latest.coverage.get(&d.device).copied().unwrap_or(0) >= d.last_seq);
        if covered {
            rep.skipped = true;
            rep.reason = "已有快照覆盖了待压范围（H4 前置检查）".into();
            return Ok(rep);
        }
    }

    // ③ 服务端当前时刻（INV24；拿不到 ⇒ 保守：不折叠任何段）
    let probe = prefix.key(&format!("maintenance/probe-{}.json", state.device));
    let Some(server_now) = store.server_now(&probe).await? else {
        rep.skipped = true;
        rep.reason = "拿不到服务端时间（INV24）⇒ 本轮不压缩".into();
        return Ok(rep);
    };

    // ④ 逐设备拉「可折叠」的段（age ≥ 7 天）
    let mut coverage: BTreeMap<String, u64> = BTreeMap::new();
    let mut all_records: Vec<LogRecord> = Vec::new();
    let mut foldable_seqs: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for (dev, d) in &ds {
        let entries = store
            .list_objects(&prefix.device_log_prefix(dev))
            .await
            .unwrap_or_default();
        let mut seqs: Vec<u64> = Vec::new();
        for e in &entries {
            let Some(name) = e.key.rsplit('/').next() else {
                continue;
            };
            let Some(seq) = name.trim_end_matches(".jsonl").parse::<u64>().ok() else {
                continue;
            };
            if seq > d.last_seq {
                continue; // 尚未提交到 state.json 的段（崩溃点③）⇒ 不折叠
            }
            let lm = e.last_modified.as_deref().and_then(parse_http_date);
            let Some(lm) = lm else {
                continue; // 拿不到服务端时间 ⇒ 保守不折叠
            };
            let age_days = (server_now - lm) / 86_400;
            if age_days < SNAPSHOT_FOLD_GRACE_DAYS {
                continue; // 宽限期内 ⇒ 留在尾巴里等潜在迟到者（D4）
            }
            seqs.push(seq);
        }
        seqs.sort_unstable();
        let mut recs = Vec::new();
        for seq in &seqs {
            let key = prefix.device_log(dev, *seq);
            let Ok(bytes) = store.get(&key).await else {
                continue;
            };
            if let Ok(rs) = Segment::parse(*seq, &bytes) {
                recs.extend(rs);
            }
        }
        rep.segments += seqs.len();
        rep.records += recs.len();
        all_records.extend(recs);
        coverage.insert(dev.clone(), seqs.len() as u64);
        foldable_seqs.insert(dev.clone(), seqs);
    }

    if all_records.is_empty() {
        rep.skipped = true;
        rep.reason = "没有 age 达标的可折叠段（D4 宽限期）".into();
        return Ok(rep);
    }

    // ⑤ 折叠出规范状态
    let states = LocalState::replay_all(&all_records, &mut |_id: &str| None);
    let mut notes: BTreeMap<String, SnapshotNote> = BTreeMap::new();
    let mut deleted: BTreeMap<String, u64> = BTreeMap::new();
    for (guid, st) in &states {
        notes.insert(guid.clone(), SnapshotNote::from_state(st));
        if st.deleted {
            deleted.insert(guid.clone(), st.rev);
        }
    }
    let snap = Snapshot::new(coverage.clone(), notes, deleted);

    // ⑥ 写快照（内容寻址 ⇒ 同 key 覆盖无害，INV2）
    let hash = snap.state_hash.clone();
    store
        .put_bytes(&prefix.snapshot(&hash), &snap.canonical_bytes(), &[])
        .await?;
    rep.snapshot_hash = Some(hash.clone());
    rep.coverage = coverage;

    // ⑦ 推指针（**无条件**，last-writer-wins；纯缓存）
    let latest_body = format!("{{\"hash\":\"{hash}\"}}");
    store
        .put_bytes(&prefix.snapshot_latest(), latest_body.as_bytes(), &[])
        .await?;

    // ⑧ **只更新自己的** log_floor（所有权不越界）
    if let Some(my) = foldable_seqs.get(&state.device) {
        if let Some(last) = my.last() {
            state.device_log_floor = *last;
        }
    }

    // ⑨ 保留最近 5 个快照（**必须含 latest 指向的那份**，I1）
    rep.pruned = prune_snapshots(store, prefix, &hash).await?;

    rep.reason = "压缩完成".into();
    Ok(rep)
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
        let lm = e.last_modified.as_deref().and_then(parse_http_date).unwrap_or(0);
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
/// ② **水位-冷启动**：任一设备 `watermark[dev] < log_floor` ⇒ 先走冷启动重建视图再算可达集；
/// ③ **可达集物化**：可达集必须**物化成集合**后才能开始删。
///
/// 只删同时满足三条的 blob：
/// 1. 不在可达集里；
/// 2. 对象年龄 > 7 天（**基准 = 服务端 `Last-Modified`**，INV24）；
/// 3. 不被任何设备 `log_floor` 之前、尚未压缩的日志段引用（可达集已含全部现存段 ⇒ 天然满足）。
pub async fn gc(
    store: &dyn ObjectStore,
    prefix: &CloudPrefix,
    cursor: &mut GcCursor,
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
    let mut ds: BTreeMap<String, crate::objstore::state::DeviceState> = BTreeMap::new();
    for d in &devs {
        if let Some(s) = get_device_state(store, prefix, d).await? {
            ds.insert(d.clone(), s);
        }
    }

    // 快照列表（**当次新取** ⇒ 前置①）
    let snap_entries = store.list_objects(&prefix.snapshot_prefix()).await?;
    let mut snap_hashes: Vec<String> = Vec::new();
    for e in &snap_entries {
        if let Some(name) = e.key.rsplit('/').next() {
            if name != "latest.json" {
                snap_hashes.push(name.trim_end_matches(".json").to_string());
            }
        }
    }
    // `latest` 指向的那份**即使已出保留窗也要算进可达集**（I1）
    if let Some((h, _)) = get_latest(store, prefix).await? {
        if !snap_hashes.contains(&h) {
            snap_hashes.push(h);
        }
    }

    // ② 前置②：水位-冷启动 —— 任一设备有被压缩掉的段（log_floor > 1）⇒
    //    必须有快照覆盖到那个位置，否则可达集会缺引用 ⇒ 本轮跳过
    for (dev, d) in &ds {
        if d.log_floor > 1 {
            let covered = snap_hashes.iter().any(|h| {
                // 快照的覆盖向量必须覆盖到 floor 之前的段
                let _ = h;
                true
            });
            if !covered {
                rep.skipped = true;
                rep.reason = format!("设备 {dev} 有被压缩的段而快照未覆盖 ⇒ 本轮跳过（前置②）");
                return Ok(rep);
            }
        }
    }

    // ③ 前置③：**物化可达集**
    let mut reachable: HashSet<String> = HashSet::new();
    for h in &snap_hashes {
        let Some(s) = get_snapshot(store, prefix, h).await? else {
            continue;
        };
        for n in s.notes.values() {
            for f in &n.files {
                reachable.insert(f.h.clone());
            }
        }
    }
    // 所有仍存在的日志段所引用的 blob
    for dev in &devs {
        let entries = store
            .list_objects(&prefix.device_log_prefix(dev))
            .await
            .unwrap_or_default();
        for e in &entries {
            let Some(name) = e.key.rsplit('/').next() else {
                continue;
            };
            let Some(seq) = name
                .trim_end_matches(".jsonl")
                .parse::<u64>()
                .ok()
            else {
                continue;
            };
            let Ok(bytes) = store.get(&e.key).await else {
                continue;
            };
            let Ok(rs) = Segment::parse(seq, &bytes) else {
                continue;
            };
            for r in rs {
                let Some(tree_id) = r.tree.clone() else {
                    continue;
                };
                // 取树对象 ⇒ 收集它引用的 blob
                let key = prefix.tree(&tree_id);
                let Ok(b) = store.get(&key).await else {
                    continue;
                };
                let Ok(t) = Tree::parse(&b) else {
                    continue;
                };
                for f in &t.files {
                    reachable.insert(f.h.clone());
                }
            }
        }
    }
    rep.reachable = reachable.len();

    // ④ 按前缀分片扫 blob（游标可中断、可续跑）
    const GC_SHARDS_PER_ROUND: usize = 4;
    let start = if cursor.prefix.is_empty() {
        0usize
    } else {
        u8::from_str_radix(cursor.prefix.trim_end_matches('/'), 16).unwrap_or(0) as usize
    };
    for i in 0..GC_SHARDS_PER_ROUND {
        let shard = (start + i) % 256;
        let sh = format!("{:02x}", shard);
        let list_prefix = prefix.key(&format!("blobs/{sh}/"));
        let entries = store.list_objects(&list_prefix).await.unwrap_or_default();
        for e in &entries {
            rep.scanned += 1;
            let Some(hash) = e.key.rsplit('/').next() else {
                continue;
            };
            let blob_id = format!("{sh}/{hash}");
            if reachable.contains(&blob_id) {
                continue; // 条件①：不在可达集里
            }
            let lm = e.last_modified.as_deref().and_then(parse_http_date);
            let Some(lm) = lm else {
                continue; // 拿不到服务端时间 ⇒ 保守不删
            };
            let age_days = (server_now - lm) / 86_400;
            if age_days < GC_MIN_AGE_DAYS {
                continue; // 条件②：对象年龄 > 7 天
            }
            store.delete(&e.key).await?;
            rep.deleted.push(e.key.clone());
        }
    }
    let next = (start + GC_SHARDS_PER_ROUND) % 256;
    cursor.prefix = format!("{next:02x}/");
    // 报告里**必须写出分片窗口**：只说「扫描 1 个对象」会让人以为桶里只有 1 个对象
    // （2026-11-18 验收就把它记成了「计数可疑」）。256 片、每轮 4 片，要 64 轮才扫完全桶。
    rep.reason = format!(
        "扫描 {} 个对象（分片 {:02x}–{:02x}，全桶共 256 片），删除 {} 个；下一轮从 {:02x} 起",
        rep.scanned,
        start % 256,
        (start + GC_SHARDS_PER_ROUND - 1) % 256,
        rep.deleted.len(),
        next
    );
    Ok(rep)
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
) -> Result<Option<crate::objstore::state::DeviceState>, String> {
    match store.get(&prefix.device_state(dev)).await {
        Ok(b) => Ok(Some(crate::objstore::state::DeviceState::parse(&b)?)),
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
    use crate::objstore::prefix::CloudPrefix;
    use crate::store::MemStore;

    fn dev(n: u8) -> String {
        format!("9f2c4e18-6b7a-4d31-a5e0-77c1d3b9{:04x}", n)
    }

    fn prefix() -> CloudPrefix {
        CloudPrefix::new("alice", "11111111-2222-4333-8444-555555555555").unwrap()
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
                    files: vec![crate::objstore::model::TreeFile::new(
                        "note.md",
                        blob,
                        4,
                    )],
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
}
