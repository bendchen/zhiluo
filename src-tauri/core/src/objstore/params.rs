//! **§10 参数取值（已定）**
//!
//! > 改这里必须同步改正文引用处（§4.2 / §4.5 / §8.2 / §8.3 / §6），否则两份口径会打架。
//!
//! 本模块是这些参数的**唯一**定义处；正文引用一律指向这里。

/// **日志段大小**（§10：**200 条**，单段 64 KB 兜底，取先到者）
pub const SEG_MAX_RECORDS: usize = 200;

/// **日志段字节兜底**（§10：64 KB）
pub const SEG_MAX_BYTES: usize = 64 * 1024;

/// **压缩触发阈值**（§10 / B4：**可折叠 tail > 1000 条**，≈5 段）
///
/// 「可折叠」= age ≥ [`SNAPSHOT_FOLD_GRACE_DAYS`] 的那些段。
pub const COMPACT_TAIL_THRESHOLD: usize = 1000;

/// **自动压缩触发的字节近似**（≈ `COMPACT_TAIL_THRESHOLD` 条记录 × 典型 384 字节/条）。
///
/// 自动维护每轮都跑；若为了精确数「可折叠记录数」而把全部可折叠段 GET 一遍，
/// 在「每次编辑一段、一段一条记录」的活跃库里会变成每轮数百次 GET。
/// 改用**段对象总字节**（List 已给出 size）判断：≥ 该值即认为 tail 已达阈值。
pub const COMPACT_TAIL_BYTES_EST: usize = 384 * 1024;

/// **快照保留**（§10：**最近 5 个**，按个数不按天数）
pub const SNAPSHOT_KEEP: usize = 5;

/// **GC age 下限**（§10：**7 天**）
///
/// ⚠️ 基准 = blob 对象**服务端 `Last-Modified`** 距今（INV24 / G1），
/// **禁止**本地 `now` 与 `record.ts`。
pub const GC_MIN_AGE_DAYS: i64 = 7;

/// **云端墓碑保留**（§10：**永不剪除**；只保留 `guid → rev`）
pub const TOMBSTONE_FOREVER: bool = true;

/// **快照折叠 age 宽限期**（§10：**7 天**，D4 缓解）
///
/// age < 7 天的 rev 组不折叠进快照，留在尾巴里等潜在迟到者（§5.4 / §8.2）。
/// ⚠️ 基准 = 记录所在**日志段对象的服务端 `Last-Modified`**（INV24 / G1）。
pub const SNAPSHOT_FOLD_GRACE_DAYS: i64 = 7;

/// **镜像裁剪检查频率**（§10：每 10 次同步 1 个 GET `latest.json`）
pub const MIRROR_CHECK_EVERY: u64 = 10;

/// **快照 `groups[]` 窗口 K**（§10：**最近 3 个 rev 组 / 篇**）
pub const GROUPS_WINDOW_K: usize = 3;

/// **本地回收站保留**（§10：**30 天**，纯本地行为，不影响云端语义）
pub const TRASH_KEEP_DAYS: i64 = 30;

/// **设备退役阈值**（§10：**60 天** 或 `retired=true`）
///
/// ⚠️ 基准 = 该设备**最后一个日志段对象的服务端 `Last-Modified`**（INV24 / G1），
/// 不用 `state.last_ts`；判不准则**宁可永不退役**。
pub const DEVICE_RETIRE_DAYS: i64 = 60;

/// **写后防抖**（§10：4 秒）
pub const WRITE_DEBOUNCE_SECS: u64 = 4;

/// **下载并发**（§10：桌面 8 / 移动 2）
pub const DOWNLOAD_CONCURRENCY_DESKTOP: usize = 8;
pub const DOWNLOAD_CONCURRENCY_MOBILE: usize = 2;

/// **分片阈值**（§10：8 MB，口径，各家 API 有差异）
pub const MULTIPART_THRESHOLD: usize = 8 * 1024 * 1024;

/// **冲突副本 id 短形式**（§10：**`device_id` 前 8 位十六进制**）
pub const CONFLICT_ID_LEN: usize = 8;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_params_match_spec_section_10() {
        assert_eq!(SEG_MAX_RECORDS, 200);
        assert_eq!(SEG_MAX_BYTES, 64 * 1024);
        assert_eq!(COMPACT_TAIL_THRESHOLD, 1000);
        assert_eq!(SNAPSHOT_KEEP, 5);
        assert_eq!(GC_MIN_AGE_DAYS, 7);
        assert_eq!(SNAPSHOT_FOLD_GRACE_DAYS, 7);
        assert_eq!(MIRROR_CHECK_EVERY, 10);
        assert_eq!(GROUPS_WINDOW_K, 3);
        assert_eq!(TRASH_KEEP_DAYS, 30);
        assert_eq!(DEVICE_RETIRE_DAYS, 60);
        assert_eq!(WRITE_DEBOUNCE_SECS, 4);
        assert_eq!(CONFLICT_ID_LEN, 8);
    }

    #[test]
    fn test_retire_threshold_never_below_garbage_floor() {
        // §3.6 宽限期下限：退役下限 = 回收站 30 天 + 快照 age 宽限期 7 天 = 37 天
        let floor = TRASH_KEEP_DAYS + SNAPSHOT_FOLD_GRACE_DAYS;
        assert!(DEVICE_RETIRE_DAYS >= floor, "退役阈值不得低于 {floor} 天");
    }
}
