//! **对象存储引擎的历史版本**（定稿 §5.8 K1 / §8.3 的 V3 形态）
//!
//! ## 历史从哪来
//!
//! 云端**没有**「版本记录对象」这一层（那是旧引擎 `native/notes/{GUID}/versions/` 的形态）。
//! V3 的历史 = **日志里的 rev 组**：每一篇的每次内容提交都铸一个 `rev`，记录里带
//! `tree`（该版文件树的 hash）。所以「列出历史」= 把各设备日志段全部读出来、
//! 按 `rev` 分组；「某一版的内容」= 该组**规范胜者**（规范序最小的 `put`）的 tree 对象。
//!
//! 为什么不用 `fold` 到该 rev 的**规范树**：定稿 §5.8 写的是「历史版本描述的是**这一篇
//! 当时**的文件树」。规范树带冲突保全（会把败者/基线的文件并进来），那是「现在这一版应该
//! 长什么样」，不是「当时那一版长什么样」。恢复一个历史版本，用户要的是当时的原文。
//!
//! ## 与旧引擎的关系
//!
//! 返回结构**沿用**旧引擎的 DTO（`sync::HistoryEntry` / `history::VersionRecord` /
//! `sync::RestoreReport`），因为前端 `NoteHistoryDialog.vue` 的契约就长这样。
//! 字段映射差异写在每个构造函数上，UI 不需要改。
//!
//! ## 恢复（K1）的五条红线
//!
//! 1. **本地必须干净**（§5.8 前置①，判据 = [`crate::objstore::engine::note_is_dirty`]，
//!    与同步判定同一个函数）；
//! 2. **先与云端对齐**（前置②，由 service 层跑一轮下行后再进来）；
//! 3. **每个 blob 都在且字节自洽**（前置③，`content_id(sha256) == tree.h`，整次放弃式预检）；
//! 4. **不回退 `base_rev` / `base_tree`**：恢复是本地写，上行由下轮同步按判定表第 4 / 5 行完成；
//! 5. 只还原**内容**，标题 / 位置 / 标签保持当前值；不产生 `op:del`、不主动同步。

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::objstore::canonical::{LogRecord, Op};
use crate::objstore::engine::{note_is_dirty, LocalLibrary};
use crate::objstore::local::FsLibrary;
use crate::objstore::model::{Tree, TreeFile};
use crate::objstore::prefix::{content_id_of, CloudPrefix};
use crate::objstore::record::Segment;
use crate::objstore::state::LocalState;
use crate::store::ObjectStore;
use crate::sync::{HistoryEntry, RestoreReport};

/// 历史恢复的错误码：版本不存在
pub const ERR_HISTORY_NOT_FOUND: &str = "OBJ_HISTORY_NOT_FOUND";
/// 历史恢复的错误码：本地有未同步改动
pub const ERR_LOCAL_DIRTY: &str = "RESTORE_LOCAL_DIRTY";
/// 历史恢复的错误码：对象缺失（整次放弃）
pub const ERR_OBJECT_MISSING: &str = "RESTORE_OBJECT_MISSING";

// ---------------------------------------------------------------- 读云端日志

/// **读全部设备日志段**（按 `(dev, seq)` 升序，段内保持原序）。
///
/// 一次 `List devices/` 就能拿到全部段名 —— 不逐设备 List，也不读 `state.json`
/// （`log_floor` 只是压缩留下的下界，List 结果本身就是真话）。
///
/// 缺失段（被别人 compact 掉、或并发删除）⇒ **跳过**，不整次失败：历史是尽力而为的
/// 视图，读不到的那段已经不存在了。
pub async fn load_all_records(
    store: &dyn ObjectStore,
    prefix: &CloudPrefix,
) -> Result<Vec<LogRecord>, String> {
    let entries = store.list_objects(&prefix.devices_prefix()).await?;
    let base = prefix.devices_prefix();
    let mut segs: BTreeSet<(String, u64)> = BTreeSet::new();
    for e in entries {
        let Some(rest) = e.key.strip_prefix(&base) else {
            continue;
        };
        // rest = `{dev}/log/00000001.jsonl`（`{dev}/state.json` 等一律跳过）
        let Some((dev, file)) = rest.split_once("/log/") else {
            continue;
        };
        if dev.is_empty() {
            continue;
        }
        let Some(num) = file.strip_suffix(".jsonl") else {
            continue;
        };
        let Ok(seq) = num.parse::<u64>() else {
            continue;
        };
        segs.insert((dev.to_string(), seq));
    }
    let mut out: Vec<LogRecord> = Vec::new();
    for (dev, seq) in segs {
        let key = prefix.device_log(&dev, seq);
        let bytes = match store.get(&key).await {
            Ok(b) => b,
            Err(e) if e.contains("SYNC_NOT_FOUND") => continue,
            Err(e) => return Err(format!("OBJ_HISTORY_READ: 读取日志段失败（{key}）: {e}")),
        };
        match Segment::parse(seq, &bytes) {
            Ok(rs) => out.extend(rs),
            Err(e) => return Err(format!("OBJ_HISTORY_READ: 段 {dev}/{seq} 不可解析: {e}")),
        }
    }
    Ok(out)
}

/// 把某篇的记录按 `rev` 分组（**升序**，组内按规范序排好）。
fn groups_of(records: &[LogRecord], guid: &str) -> BTreeMap<u64, Vec<LogRecord>> {
    let mut groups: BTreeMap<u64, Vec<LogRecord>> = BTreeMap::new();
    for r in records.iter().filter(|r| r.guid == guid) {
        groups.entry(r.rev).or_default().push(r.clone());
    }
    for v in groups.values_mut() {
        v.sort_by(LogRecord::cmp_canonical);
    }
    groups
}

/// 该 rev 组的**规范胜者**：规范序最小的 `put` 记录（没有 put ⇒ 这一版是删除）。
fn winner_of(group: &[LogRecord]) -> Option<&LogRecord> {
    group.iter().find(|r| r.op == Op::Put)
}

/// 该 rev 组的**展示时间**：优先 `mtime`（编辑器写的业务时间），否则记录 `ts`。
///
/// 仅用于展示（G1：`ts` 绝不参与裁决，也不作 age 基准）。
fn shown_time(r: &LogRecord) -> Option<String> {
    r.mtime.clone().or_else(|| Some(r.ts.clone()))
}

/// 组装前端契约里的 [`crate::manifest::NoteFile`]。
///
/// ⚠️ 字段名沿用旧契约：`md5` / `snapshot` 在这里装的是**内容寻址 id**（`{hh}/{sha256}`），
/// 不是 md5。前端只用 `rel_path` / `size` / `is_body` 做展示，`digest` 用的是 tree id。
fn note_files_of(tree: &Tree) -> Vec<crate::manifest::NoteFile> {
    tree.files
        .iter()
        .map(|f| crate::manifest::NoteFile {
            rel_path: f.p.clone(),
            size: f.s as i64,
            md5: f.h.clone(),
            snapshot: Some(f.h.clone()),
            is_body: f.p == crate::manifest::NOTE_BODY,
        })
        .collect()
}

// ---------------------------------------------------------------- 列表

/// **列出某篇的历史版本**（`rev` 倒序；`limit` 可截断）。
///
/// `base_rev` = 本地基线 rev（`LocalState::note_base(guid).base_rev`）⇒ 用来标「当前」。
/// **按 rev 排序、不按 digest 去重**（定稿 §5.8 多端可见性：恢复出的新提交 digest 与旧版
/// 相同、rev 是新的，去重会让用户以为恢复没生效）。
pub async fn list_history(
    store: &dyn ObjectStore,
    prefix: &CloudPrefix,
    base_rev: u64,
    guid: &str,
    limit: Option<usize>,
) -> Result<Vec<HistoryEntry>, String> {
    let g = guid.trim().trim_matches(['{', '}']).to_string();
    let recs = load_all_records(store, prefix).await?;
    let groups = groups_of(&recs, &g);
    let mut out: Vec<HistoryEntry> = Vec::new();
    for (rev, group) in groups.iter().rev() {
        // 删除版本不是「可恢复的内容版本」，列表里不出现（墓碑另有语义，§6）
        let Some(w) = winner_of(group) else {
            continue;
        };
        let Some(tree_id) = w.tree.clone() else {
            continue;
        };
        out.push(HistoryEntry {
            revision: *rev,
            digest: tree_id,
            bytes: w.size.unwrap_or(0),
            last_modified: shown_time(w),
            is_current: *rev == base_rev,
        });
        if let Some(n) = limit {
            if out.len() >= n {
                break;
            }
        }
    }
    Ok(out)
}

/// **读某一版的文件表**（不写盘）。
///
/// 只 GET 一个 tree 对象（外加列日志），不下载任何 blob —— 正文预览由阅读区自己的懒加载负责。
pub async fn read_version(
    store: &dyn ObjectStore,
    prefix: &CloudPrefix,
    guid: &str,
    revision: u64,
) -> Result<crate::history::VersionRecord, String> {
    let g = guid.trim().trim_matches(['{', '}']).to_string();
    let recs = load_all_records(store, prefix).await?;
    let groups = groups_of(&recs, &g);
    let Some(group) = groups.get(&revision) else {
        return Err(format!(
            "{ERR_HISTORY_NOT_FOUND}: {g} 没有 rev={revision} 这一版（可能已被压缩/GC 清理）"
        ));
    };
    let w = winner_of(group).ok_or_else(|| {
        format!("{ERR_HISTORY_NOT_FOUND}: rev={revision} 是删除记录，没有可恢复的内容")
    })?;
    let tree_id = w
        .tree
        .clone()
        .ok_or_else(|| format!("{ERR_HISTORY_NOT_FOUND}: rev={revision} 的记录缺 tree"))?;
    let tree = fetch_tree(store, prefix, &tree_id).await?;
    Ok(crate::history::VersionRecord {
        schema: 1,
        guid: g,
        manifest_revision: revision,
        digest: tree_id,
        // 历史版本里没有「当时的落点」——倒推它只能靠记录里的 title/parent，
        // 而恢复落点**恒为当前路径**（§5.8）。这里留空，由 service 层用清单补上。
        exported_path: String::new(),
        committed_at: shown_time(w).unwrap_or_default(),
        files: note_files_of(&tree),
    })
}

/// 取 tree 对象（404 ⇒ 明确报错，历史列表里的 tree 被 GC 掉是可能的）
pub async fn fetch_tree(
    store: &dyn ObjectStore,
    prefix: &CloudPrefix,
    tree_id: &str,
) -> Result<Tree, String> {
    let key = prefix.tree(tree_id);
    let bytes = store
        .get(&key)
        .await
        .map_err(|e| format!("{ERR_OBJECT_MISSING}: 树对象取不到（{key}）: {e}"))?;
    Tree::parse(&bytes)
}

// ---------------------------------------------------------------- 恢复

/// **恢复到某个内容版本**（定稿 §5.8 K1）。
///
/// 调用方前置（service 层负责）：已配对、已跑过一轮对齐下行、持有库锁。
/// `state` 必须是**对齐之后**的本地状态（`base_rev` / `base_tree` 是判脏与「当前版本」的依据）。
pub async fn restore_version(
    store: &dyn ObjectStore,
    prefix: &CloudPrefix,
    root: &Path,
    index_db: &Path,
    state: &LocalState,
    guid: &str,
    revision: u64,
    dry_run: bool,
) -> Result<RestoreReport, String> {
    let g = guid.trim().trim_matches(['{', '}']).to_string();
    let lib = FsLibrary::new(root, index_db);

    // ——— 0. 清单行（落点 + 当前摘要）———
    let (exported_path, dest) = {
        let conn = crate::manifest::open_readonly(root)?;
        let note = crate::manifest::load_one_note(&conn, &g)?.ok_or_else(|| {
            format!("RESTORE_NOTE_NOT_FOUND: 清单里没有 {g}（已删除的篇请先从回收站恢复）")
        })?;
        if crate::library::is_unsafe_rel_path(&note.exported_path) {
            return Err(format!(
                "SYNC_PATH_UNSAFE: 清单落点不安全 {}",
                note.exported_path
            ));
        }
        let rel = note.exported_path.trim_start_matches('/').to_string();
        let abs = root.join(&rel);
        (rel, abs)
    };

    // ——— 1. 前置①：本地必须干净 ———
    let nb = state.note_base(&g);
    if nb.base_rev == 0 && nb.base_tree.is_none() {
        return Err(
            "OBJ_NOT_PAIRED: 这一篇还没和云端建立基线 —— 先同步一次，再恢复历史版本".into(),
        );
    }
    let local = lib
        .list_notes()?
        .into_iter()
        .find(|n| n.guid == g)
        .ok_or_else(|| format!("RESTORE_NOTE_NOT_FOUND: 本地库里没有 {g}"))?;
    if local.deleted {
        return Err(format!(
            "RESTORE_NOTE_NOT_FOUND: {g} 已在回收站（先恢复笔记本体，再恢复历史版本）"
        ));
    }
    if note_is_dirty(&local, &nb) {
        return Err(format!(
            "{ERR_LOCAL_DIRTY}: 本篇有未同步的改动 —— 先同步上行（或撤销改动）再恢复历史版本；\
             不会用历史内容覆盖你的改动"
        ));
    }

    // ——— 2. 目标版本 = 该 rev 组的规范胜者树 ———
    let recs = load_all_records(store, prefix).await?;
    let groups = groups_of(&recs, &g);
    let Some(group) = groups.get(&revision) else {
        return Err(format!(
            "{ERR_HISTORY_NOT_FOUND}: {g} 没有 rev={revision} 这一版（可能已被压缩/GC 清理）"
        ));
    };
    let w = winner_of(group).ok_or_else(|| {
        format!("{ERR_HISTORY_NOT_FOUND}: rev={revision} 是删除记录，没有可恢复的内容")
    })?;
    let tree_id = w
        .tree
        .clone()
        .ok_or_else(|| format!("{ERR_HISTORY_NOT_FOUND}: rev={revision} 的记录缺 tree"))?;
    let tree = fetch_tree(store, prefix, &tree_id).await?;
    if tree.is_empty() {
        return Err(format!(
            "{ERR_HISTORY_NOT_FOUND}: rev={revision} 的树是空的（没有正文，不能恢复）"
        ));
    }
    let target_digest = tree.id();

    let mut rep = RestoreReport {
        guid: g.clone(),
        revision,
        digest: target_digest.clone(),
        exported_path: exported_path.clone(),
        dry_run,
        already_current: false,
        files_total: tree.files.len(),
        files_write: 0,
        files_reuse: 0,
        bytes_write: 0,
        backup_rel: None,
        committed: false,
        index_updated: false,
        warnings: Vec::new(),
    };

    // **幂等**：要恢复的版本与当前内容一致 ⇒ 不写盘、不上行（§5.8）
    let local_hash = local.tree.as_ref().map(|t| t.hash());
    if local_hash.as_deref() == Some(tree.hash().as_str()) {
        rep.already_current = true;
        rep.index_updated = refresh_index(root, index_db, &g, &mut rep.warnings);
        return Ok(rep);
    }

    // ——— 3. 前置③：整篇预检（缺一个对象就整次放弃，不碰磁盘）———
    // 资源先、正文最后（§4.2 写路径三律：正文落盘即「这篇已写好」）
    let mut ordered: Vec<&TreeFile> = tree.files.iter().collect();
    ordered.sort_by_key(|f| if f.p == crate::manifest::NOTE_BODY { 1 } else { 0 });
    let mut reuse: BTreeSet<String> = BTreeSet::new();
    for f in &ordered {
        if local_file_matches(&dest.join(&f.p), &f.h, f.s) {
            reuse.insert(f.p.clone());
            rep.files_reuse += 1;
            continue;
        }
        let key = prefix.blob(&f.h);
        match store.head(&key).await? {
            Some(_) => {
                rep.files_write += 1;
                rep.bytes_write += f.s;
            }
            None => {
                return Err(format!(
                    "{ERR_OBJECT_MISSING}: 缺 blob 对象（{key}）—— 可能已被 GC 清理；\
                     整次放弃，未碰磁盘"
                ))
            }
        }
    }
    if dry_run {
        return Ok(rep);
    }

    // ——— 4. 临时目录物化 ———
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let tmp_rel = format!(".zhiluo-restore-{g}-{}", &tag[..8]);
    let tmp_abs = root.join(&tmp_rel);
    let built: Result<(), String> = async {
        if tmp_abs.exists() {
            std::fs::remove_dir_all(&tmp_abs).map_err(|e| e.to_string())?;
        }
        std::fs::create_dir_all(&tmp_abs).map_err(|e| e.to_string())?;
        for f in &ordered {
            let target = tmp_abs.join(&f.p);
            if reuse.contains(&f.p) {
                if let Some(p) = target.parent() {
                    std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
                }
                std::fs::copy(dest.join(&f.p), &target)
                    .map_err(|e| format!("RESTORE_LOCAL_COPY: {}: {e}", f.p))?;
                continue;
            }
            let key = prefix.blob(&f.h);
            let bytes = store
                .get(&key)
                .await
                .map_err(|e| format!("RESTORE_FETCH_FAILED: {key}: {e}"))?;
            let actual = content_id_of(&bytes);
            if actual != f.h {
                return Err(format!(
                    "SYNC_CONTENT_MISMATCH: 云端对象 {actual} ≠ 记录 {}（{key}）—— 拒写",
                    f.h
                ));
            }
            crate::manifest::write_file_atomic(&target, &bytes)?;
        }
        Ok(())
    }
    .await;
    if let Err(e) = built {
        let _ = std::fs::remove_dir_all(&tmp_abs);
        return Err(e);
    }

    // ——— 5. 原子换入（旧目录旁置到 `_trash/restore/{date}/{guid}-{rev}`）———
    // `Connection` 不是 `Send` ⇒ 整段同步代码收进块内，**不跨越任何 await**。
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
                        digest: target_digest.clone(),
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
            // 回滚：把备份搬回原位，绝不把这篇留在「目录不存在」状态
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

    // ——— 6. 清单事务：文件表 + 摘要/体积（**不碰 base_rev / base_tree**）———
    //
    // 只还原内容：`title` / `location` / `note_tag` 一律保持当前值（§5.8）。
    // `synced_revision` 同理不回退 ⇒ 下轮同步按判定表第 4 / 5 行铸新 rev。
    let scanned = crate::manifest::scan_note_dir(&dest)?;
    let size: i64 = scanned.iter().map(|f| f.size).sum();
    let digest = crate::manifest::note_digest(&scanned);
    let now_utc = crate::manifest::format_utc(std::time::SystemTime::now());
    {
        let conn = crate::manifest::open_and_migrate(root)?;
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        crate::manifest::replace_note_files(&tx, &g, &scanned)?;
        tx.execute(
            "UPDATE note SET exported_size=?2, exported_md5=?3, exported_at=?4 WHERE guid=?1",
            rusqlite::params![g, size, digest, now_utc],
        )
        .map_err(|e| e.to_string())?;
        // 脏标志只给 UI 看的（新引擎的脏是算出来的）；置上让「待上传」提示与实际一致
        crate::manifest::mark_note_dirty(&tx, &g, true, true)?;
        tx.commit().map_err(|e| e.to_string())?;
    }
    rep.committed = true;

    // ——— 7. 刷 stat 缓存 + 清单索引 ———
    {
        if let Some(db) = crate::local_state::open_opt(root) {
            let _ = crate::local_state::drop_note_stats(&db, &g);
            for f in &scanned {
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
    rep.index_updated = refresh_index(root, index_db, &g, &mut rep.warnings);
    crate::util::append_sync_log(&format!(
        "历史恢复 {g} ← rev {revision}（{} B；写 {} / 复用 {} 个文件{}）",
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

// ---------------------------------------------------------------- 工具

/// 本地文件是否**已等于**该 blob（先比体积，再比内容寻址 id）。
///
/// 只比体积不够（同名不同内容），只比 hash 会白读大文件 —— 所以体积当快筛。
fn local_file_matches(path: &Path, id: &str, size: u64) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() != size {
        return false;
    }
    match std::fs::read(path) {
        Ok(bytes) => content_id_of(&bytes) == id,
        Err(_) => false,
    }
}

/// 单篇索引增量（失败只降级为 warning，不影响「内容已恢复」这个事实）
fn refresh_index(root: &Path, index_db: &Path, guid: &str, warnings: &mut Vec<String>) -> bool {
    if !index_db.is_file() {
        warnings.push("派生索引尚未构建，本篇正文暂未进检索（可在设置里重建索引）".to_string());
        return false;
    }
    match crate::library::LibraryResolver::new(root.to_path_buf()) {
        Ok(r) => match crate::indexer::update_library_note_index(
            root,
            std::sync::Arc::new(r),
            index_db,
            guid,
        ) {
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
            warnings.push(format!("库解析器初始化失败（单篇索引未更新）: {e}"));
            false
        }
    }
}

/// 备份目录的日期段（`YYYY-MM-DD`，UTC）
fn today_utc() -> String {
    let s = crate::manifest::format_utc(std::time::SystemTime::now());
    s.chars().take(10).collect()
}
