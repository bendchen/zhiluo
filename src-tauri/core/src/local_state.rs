//! 本机派生状态 `{库根}/_state/local.db`（`docs/云存储同步设计2.md` §3.5、§9.4）
//!
//! 只放**本机有效**的东西，**绝不进清单、绝不同步**：
//! - `file_stat`：`(size, mtime_ns, md5)` 缓存 —— 两级变更检测的预筛层；
//! - `pending_restore`：历史恢复的换入意图标记，崩溃后据此完成或回滚。
//!
//! 可随时删除；丢失只会让下一次扫描多做哈希，不影响判据与正确性（I10）。
//! 索引器、孤儿扫描、同步都不把 `_state/` 当笔记目录。

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::Connection;

/// 保留目录名（顶层下划线前缀，浏览侧不显示、孤儿扫描豁免）
pub const STATE_DIR: &str = "_state";
/// 本机状态库文件名
pub const STATE_DB: &str = "local.db";

/// mtime 与「扫描时刻」相差小于它时强制重算 md5（racy timestamp，§9.4）
pub const RACY_WINDOW_NS: u128 = 2_000_000_000;

const SCHEMA_SQL: &str = r#"PRAGMA journal_mode = DELETE;
CREATE TABLE IF NOT EXISTS file_stat (
  document_guid TEXT NOT NULL,
  rel_path      TEXT NOT NULL,
  size          INTEGER NOT NULL,
  mtime_ns      INTEGER NOT NULL,  -- 本机文件系统时间戳（纳秒），仅本机有效
  md5           TEXT NOT NULL,     -- 上次确认过的内容 md5
  PRIMARY KEY (document_guid, rel_path)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS pending_restore (
  document_guid TEXT PRIMARY KEY,
  revision      INTEGER NOT NULL,
  digest        TEXT NOT NULL,
  tmp_rel       TEXT NOT NULL,     -- 临时目录（相对库根）
  backup_rel    TEXT NOT NULL,     -- 备份目录（相对库根，_trash/restore/...）
  target_rel    TEXT NOT NULL,     -- 恢复落点（= 当时的 exported_path）
  phase         TEXT NOT NULL      -- 'swapping' | 'swapped'
);
"#;

pub fn state_dir(root: &Path) -> PathBuf {
    root.join(STATE_DIR)
}

pub fn db_path(root: &Path) -> PathBuf {
    state_dir(root).join(STATE_DB)
}

/// 打开（或创建）本机状态库。失败不应阻断任何流程 —— 调用方一律按
/// 「缓存不可用 ⇒ 下次重算哈希」降级，绝不把错误当成同步失败。
pub fn open(root: &Path) -> Result<Connection, String> {
    let dir = state_dir(root);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let conn = Connection::open(dir.join(STATE_DB)).map_err(|e| e.to_string())?;
    conn.execute_batch(SCHEMA_SQL).map_err(|e| e.to_string())?;
    Ok(conn)
}

/// 尽力打开（失败返回 `None`）：所有调用点都允许「没有缓存」这一档
pub fn open_opt(root: &Path) -> Option<Connection> {
    open(root).ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatEntry {
    pub size: i64,
    pub mtime_ns: i64,
    pub md5: String,
}

/// 取单文件缓存行
pub fn get_file_stat(conn: &Connection, guid: &str, rel: &str) -> Option<StatEntry> {
    conn.query_row(
        "SELECT size, mtime_ns, md5 FROM file_stat WHERE document_guid = ?1 AND rel_path = ?2",
        [guid, rel],
        |r| {
            Ok(StatEntry {
                size: r.get(0)?,
                mtime_ns: r.get(1)?,
                md5: r.get(2)?,
            })
        },
    )
    .ok()
}

/// 写/更新缓存行（失败只降级为下次重算哈希）
pub fn put_file_stat(conn: &Connection, guid: &str, rel: &str, e: &StatEntry) -> Result<(), String> {
    conn.execute(
        "INSERT INTO file_stat(document_guid, rel_path, size, mtime_ns, md5)
         VALUES (?1,?2,?3,?4,?5)
         ON CONFLICT(document_guid, rel_path) DO UPDATE SET size=?3, mtime_ns=?4, md5=?5",
        rusqlite::params![guid, rel, e.size, e.mtime_ns, e.md5],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// 删单文件缓存（文件被删/改名后清理孤儿行）
pub fn drop_file_stat(conn: &Connection, guid: &str, rel: &str) -> Result<(), String> {
    conn.execute(
        "DELETE FROM file_stat WHERE document_guid = ?1 AND rel_path = ?2",
        [guid, rel],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// 删整篇缓存（下行覆盖/历史恢复前用）
pub fn drop_note_stats(conn: &Connection, guid: &str) -> Result<(), String> {
    conn.execute("DELETE FROM file_stat WHERE document_guid = ?1", [guid])
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// 文件系统时间戳（纳秒）。取不到 → 0（会自然落到「mtime 变了 ⇒ 重算哈希」那一档）
pub fn mtime_ns(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

/// 从磁盘 stat 出一行（不读内容，md5 由调用方给）
pub fn stat_of(path: &Path, md5: &str) -> Option<StatEntry> {
    let meta = std::fs::metadata(path).ok()?;
    Some(StatEntry {
        size: meta.len() as i64,
        mtime_ns: mtime_ns(&meta),
        md5: md5.to_string(),
    })
}

/// 两级变更检测的结论（§9.4）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatCheck {
    /// 缓存可信：md5 就是这个值，**零读取**
    Trusted(String),
    /// 可疑：调用方必须重算 md5
    NeedHash,
}

/// 两级变更检测（**只服务本机扫描**，§9.4 / I10）：
///
/// ```text
/// if 无缓存 or size ≠ c.size or c.md5 ≠ note_file.md5:   NeedHash
/// elif mtime_ns == c.mtime_ns:
///     if 距扫描时刻 < 2s:                                NeedHash   // racy timestamp
///     else:                                              Trusted(c.md5)
/// else:                                                  NeedHash   // 体积同、mtime 变
/// ```
///
/// 判据最终只比 md5；`mtime/size` 从不进摘要、清单、冲突判断。
pub fn check(path: &Path, cached: Option<&StatEntry>, row_md5: &str) -> StatCheck {
    let Some(c) = cached else {
        return StatCheck::NeedHash;
    };
    if c.md5 != row_md5 {
        return StatCheck::NeedHash; // 缓存与清单不一致 ⇒ 缓存不可信
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return StatCheck::NeedHash;
    };
    let size = meta.len() as i64;
    if size != c.size {
        return StatCheck::NeedHash;
    }
    let m = mtime_ns(&meta);
    if m == c.mtime_ns {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as i64)
            .unwrap_or(0);
        let age = now.saturating_sub(m).unsigned_abs() as u128;
        if age < RACY_WINDOW_NS {
            return StatCheck::NeedHash;
        }
        StatCheck::Trusted(c.md5.clone())
    } else {
        StatCheck::NeedHash
    }
}

/// 恢复意图标记（§8.3 第 5 步）：崩溃后据此完成换入或回滚
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRestore {
    pub document_guid: String,
    pub revision: i64,
    pub digest: String,
    pub tmp_rel: String,
    pub backup_rel: String,
    pub target_rel: String,
    /// `swapping` = 尚未换入；`swapped` = 已换入、待清标记
    pub phase: String,
}

pub fn set_pending_restore(conn: &Connection, p: &PendingRestore) -> Result<(), String> {
    conn.execute(
        "INSERT INTO pending_restore(document_guid, revision, digest, tmp_rel, backup_rel, target_rel, phase)
         VALUES (?1,?2,?3,?4,?5,?6,?7)
         ON CONFLICT(document_guid) DO UPDATE SET
           revision=?2, digest=?3, tmp_rel=?4, backup_rel=?5, target_rel=?6, phase=?7",
        rusqlite::params![
            p.document_guid,
            p.revision,
            p.digest,
            p.tmp_rel,
            p.backup_rel,
            p.target_rel,
            p.phase
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn load_pending_restore(conn: &Connection, guid: &str) -> Option<PendingRestore> {
    conn.query_row(
        "SELECT document_guid, revision, digest, tmp_rel, backup_rel, target_rel, phase
         FROM pending_restore WHERE document_guid = ?1",
        [guid],
        |r| {
            Ok(PendingRestore {
                document_guid: r.get(0)?,
                revision: r.get(1)?,
                digest: r.get(2)?,
                tmp_rel: r.get(3)?,
                backup_rel: r.get(4)?,
                target_rel: r.get(5)?,
                phase: r.get(6)?,
            })
        },
    )
    .ok()
}

pub fn list_pending_restore(conn: &Connection) -> Vec<PendingRestore> {
    let Ok(mut st) = conn.prepare(
        "SELECT document_guid, revision, digest, tmp_rel, backup_rel, target_rel, phase
         FROM pending_restore",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = st.query_map([], |r| {
        Ok(PendingRestore {
            document_guid: r.get(0)?,
            revision: r.get(1)?,
            digest: r.get(2)?,
            tmp_rel: r.get(3)?,
            backup_rel: r.get(4)?,
            target_rel: r.get(5)?,
            phase: r.get(6)?,
        })
    }) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

pub fn clear_pending_restore(conn: &Connection, guid: &str) -> Result<(), String> {
    conn.execute("DELETE FROM pending_restore WHERE document_guid = ?1", [guid])
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wiz-statedb-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn test_stat_cache_roundtrip_and_detection() {
        let root = temp_root("stat");
        let conn = open(&root).unwrap();
        let f = root.join("note.md");
        std::fs::write(&f, b"hello").unwrap();
        // 把文件 mtime 拨到 10s 前（模拟"早就写好、不在 racy 窗口内"的稳态）
        let old_time = SystemTime::now() - std::time::Duration::from_secs(10);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&f)
            .unwrap()
            .set_modified(old_time)
            .unwrap();
        let md5 = crate::manifest::md5_file(&f).unwrap();
        let e = stat_of(&f, &md5).unwrap();
        put_file_stat(&conn, "g", "note.md", &e).unwrap();
        let got = get_file_stat(&conn, "g", "note.md").unwrap();
        assert_eq!(got.md5, md5);

        // 稳态（mtime 与缓存一致且距现在 > 2s）⇒ 缓存可信、零读取
        assert_eq!(check(&f, Some(&got), &md5), StatCheck::Trusted(md5.clone()));

        // 刚写过（文件 mtime = 现在，缓存仍是旧值）⇒ racy ⇒ 强制重算
        std::fs::OpenOptions::new()
            .write(true)
            .open(&f)
            .unwrap()
            .set_modified(SystemTime::now())
            .unwrap();
        assert_eq!(check(&f, Some(&got), &md5), StatCheck::NeedHash);

        // 缓存 md5 与清单不符 ⇒ 缓存不可信
        assert_eq!(check(&f, Some(&got), "deadbeef"), StatCheck::NeedHash);

        // 体积变化 ⇒ 重算
        std::fs::write(&f, b"hello world").unwrap();
        assert_eq!(check(&f, Some(&got), &md5), StatCheck::NeedHash);

        // 无缓存 ⇒ 重算
        assert_eq!(check(&f, None, &md5), StatCheck::NeedHash);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_pending_restore_roundtrip() {
        let root = temp_root("pending");
        let conn = open(&root).unwrap();
        let p = PendingRestore {
            document_guid: "g".into(),
            revision: 12,
            digest: "d".into(),
            tmp_rel: ".zhiluo-restore-g-1".into(),
            backup_rel: "_trash/restore/2026-10-31/g-12".into(),
            target_rel: "a/b".into(),
            phase: "swapping".into(),
        };
        set_pending_restore(&conn, &p).unwrap();
        assert_eq!(load_pending_restore(&conn, "g").unwrap(), p);
        assert_eq!(list_pending_restore(&conn).len(), 1);
        clear_pending_restore(&conn, "g").unwrap();
        assert!(load_pending_restore(&conn, "g").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
