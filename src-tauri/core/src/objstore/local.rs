//! **本地库适配器**（把对象存储引擎接到真实的知络库上）
//!
//! 引擎只认 [`crate::objstore::engine::LocalLibrary`] 接口 ⇒ 本文件是**唯一**知道
//! 「知络的库长什么样」的地方（库根 / 清单库 `export.db` / 派生索引 / 笔记目录形态）。
//!
//! ## 库内一篇 = 一个目录（v7 目录形态）
//!
//! ```text
//! {库根}/{exported_path}/note.md          ← 正文
//! {库根}/{exported_path}/index_files/…    ← 正文内嵌图片
//! {库根}/{exported_path}/attachments/…    ← 附件
//! ```
//!
//! ## 指纹缓存（§5.5 3′ / S3 / G3）
//!
//! 每次同步**不**做 O(库) 的全量 hash：只 `stat` 每个文件（mtime + size），
//! 指纹未变 ⇒ 复用上次的 tree 与内容；指纹变了 ⇒ 只重算**这一篇**。
//! ⇒ 稳态成本 = O(篇数) 次 `stat`，**0 个额外请求**（§4.5 预算行）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use sha2::{Digest, Sha256};

use crate::objstore::engine::{LocalLibrary, LocalNote};
use crate::objstore::model::{nfc, Tree, TreeFile};
use crate::objstore::prefix::content_id;
use crate::objstore::snapshot::SnapshotNote;

/// **缓存的一篇**（tree + 内容 + 指纹）
#[derive(Debug, Clone)]
struct CachedNote {
    /// 指纹：`(rel_path, mtime_ns, size)`
    fingerprint: Vec<(String, i128, u64)>,
    tree: Option<Tree>,
    /// 内容字节。**超过 [`CACHE_BYTES_PER_NOTE`] 的篇不驻留**（`None`）：
    /// 命中缓存时重读磁盘，但**不重算哈希**（哈希才是贵的那个）。
    files: Option<HashMap<String, Vec<u8>>>,
    /// 驻留字节数（预算核算用；`files=None` 时为 0）
    bytes: usize,
}

/// 单篇驻留上限：常规笔记只有几 KB，超过这个数的基本是附图/附件包。
const CACHE_BYTES_PER_NOTE: usize = 1024 * 1024;
/// 单库驻留上限：越界时**只丢内容字节、保留 tree**（tree 才是每次都要用的东西）。
const CACHE_BYTES_PER_LIB: usize = 64 * 1024 * 1024;

/// **进程级指纹缓存**：库根 → (guid → 缓存)。
///
/// 为什么必须是**进程级**而不是 `FsLibrary` 实例级（2026-12-05 真机定位）：
/// `notes` / `obj_fetch_list` / `obj_sync` 每次调用都 `FsLibrary::new(...)`，实例级缓存
/// **建完即丢** ⇒ 每开一次书架、每同步一次都要把整个库逐文件重算 sha256。
/// 真机实测：空载 `obj_sync` 1181 ms、书架 `notes` 1020 ms、`obj_fetch_list` 1024 ms，
/// 而到 OSS 的 RTT 只有 14 ms —— 大头全在这个重复的哈希扫描上。
///
/// 正确性：键仍是 `(rel, mtime_ns, size)` 指纹，任一变化即重算该篇；
/// 写路径换名后 mtime 必变 ⇒ 不需要额外的显式失效。
static NOTE_CACHE: OnceLock<Mutex<HashMap<String, HashMap<String, CachedNote>>>> = OnceLock::new();

fn note_cache() -> &'static Mutex<HashMap<String, HashMap<String, CachedNote>>> {
    NOTE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 把缓存里某一篇的内容字节全部丢掉（预算越界时用；tree 保留）
fn drop_bytes(per: &mut HashMap<String, CachedNote>) {
    for c in per.values_mut() {
        c.files = None;
        c.bytes = 0;
    }
}

/// **写路径显式失效**：本篇刚被我们自己写过，别指望指纹一定能分辨。
///
/// 指纹是 `(rel, mtime_ns, size)`，而「同一秒内、长度不变的改写」（例如病例只改了
/// `updated` 时间戳，JSON 长度一模一样）在某些文件系统上可能给出相同的 mtime 粒度
/// ⇒ 缓存陈旧会让相位 C 误判 `NoOp`、界面误报「未下载」。写路径主动摘条目就绕开了这个窗口；
/// 外部编辑（文件管理器/别的程序）仍靠指纹兜底。
pub fn invalidate_note(library_dir: &Path, guid: &str) {
    let key = library_dir.to_string_lossy().into_owned();
    let mut cache = note_cache().lock().unwrap();
    if let Some(per) = cache.get_mut(&key) {
        per.remove(guid);
    }
}

/// **真实库适配器**
pub struct FsLibrary {
    /// 库根
    pub library_dir: PathBuf,
    /// 派生索引（库根之外）
    pub index_db: PathBuf,
}

impl FsLibrary {
    /// 构造
    pub fn new(library_dir: &Path, index_db: &Path) -> Self {
        Self {
            library_dir: library_dir.to_path_buf(),
            index_db: index_db.to_path_buf(),
        }
    }

    /// 缓存分区键（库根绝对路径）
    fn cache_key(&self) -> String {
        self.library_dir.to_string_lossy().into_owned()
    }

    /// 笔记目录绝对路径
    fn note_dir(&self, exported_path: &str) -> PathBuf {
        self.library_dir.join(exported_path.trim_start_matches('/'))
    }

    /// **读一篇的本地树与内容**（带指纹缓存）
    fn read_note(&self, guid: &str, exported_path: &str) -> Result<(Option<Tree>, HashMap<String, Vec<u8>>), String> {
        let dir = self.note_dir(exported_path);
        if !dir.is_dir() {
            return Ok((None, HashMap::new()));
        }
        // ① 扫目录 + 指纹
        let mut entries: Vec<(String, PathBuf)> = Vec::new();
        collect_files(&dir, &dir, &mut entries)?;
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let mut fingerprint: Vec<(String, i128, u64)> = Vec::with_capacity(entries.len());
        for (rel, p) in &entries {
            let md = std::fs::metadata(p).map_err(|e| e.to_string())?;
            fingerprint.push((rel.clone(), mtime_ns(&md), md.len()));
        }
        // ② 指纹命中 ⇒ 复用缓存（跨 IPC 调用也命中，见 [`NOTE_CACHE`]）
        let key = self.cache_key();
        {
            let cache = note_cache().lock().unwrap();
            if let Some(per) = cache.get(&key) {
                if let Some(c) = per.get(guid) {
                    if c.fingerprint == fingerprint {
                        // 大包不驻留内容：重读字节（**不重算哈希**，tree 直接用缓存）
                        let files = match &c.files {
                            Some(f) => f.clone(),
                            None => read_files(&entries)?,
                        };
                        return Ok((c.tree.clone(), files));
                    }
                }
            }
        }
        // ③ 重算这一篇
        let mut tree = Tree::empty();
        let mut files: HashMap<String, Vec<u8>> = HashMap::new();
        for (rel, p) in &entries {
            let data = std::fs::read(p).map_err(|e| format!("读取 {} 失败: {e}", p.display()))?;
            let h = content_id(&sha256_hex(&data));
            tree.upsert(TreeFile::new(rel, &h, data.len() as u64));
            files.insert(rel.clone(), data);
        }
        let tree = if tree.is_empty() { None } else { Some(tree) };
        let total: usize = files.values().map(|v| v.len()).sum();
        let keep = total <= CACHE_BYTES_PER_NOTE;
        {
            let mut cache = note_cache().lock().unwrap();
            let per = cache.entry(key).or_default();
            per.insert(
                guid.to_string(),
                CachedNote {
                    fingerprint,
                    tree: tree.clone(),
                    files: if keep { Some(files.clone()) } else { None },
                    bytes: if keep { total } else { 0 },
                },
            );
            // 预算越界 ⇒ 只留 tree（下次命中重读字节，仍不重算哈希）
            let sum: usize = per.values().map(|c| c.bytes).sum();
            if sum > CACHE_BYTES_PER_LIB {
                drop_bytes(per);
            }
        }
        Ok((tree, files))
    }

    /// **为物化笔记新建清单行**（P0-B）。
    ///
    /// `exported_path` = `{净化 location}/{净化 标题}`，与清单已有行、磁盘已有目录
    /// 双重去重（`export_name` 撞名时追加 guid 前 8 位）。`created` / `data_modified`
    /// 取当前 UTC 时间（引擎没有源库时间，P12 的「可信时间」在下行场景就是落盘时刻）。
    fn create_note_row(
        &self,
        conn: &rusqlite::Connection,
        guid: &str,
        meta: &SnapshotNote,
        tree: &Tree,
    ) -> Result<(), String> {
        use std::collections::HashSet;
        let title = crate::extract::sanitize_title(
            meta.title.as_deref().unwrap_or("无标题"),
        );
        let location = meta.parent.clone().unwrap_or_default();
        let dir_rel = crate::extract::sanitize_location(&location)
            .trim_matches('/')
            .to_string();
        // 去重集合：① 清单里同目录下已占用的目录名；② 磁盘上同目录已有的子目录名
        let mut used: HashSet<String> = HashSet::new();
        {
            let mut stmt = conn
                .prepare("SELECT exported_path FROM note")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            for p in rows.flatten() {
                let name = p.rsplit('/').next().unwrap_or("").to_string();
                let parent_dir = p.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
                if parent_dir == dir_rel {
                    used.insert(name);
                }
            }
        }
        let abs_dir = self.note_dir(&dir_rel);
        if abs_dir.is_dir() {
            for e in std::fs::read_dir(&abs_dir).map_err(|e| e.to_string())?.flatten() {
                if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    used.insert(e.file_name().to_string_lossy().to_string());
                }
            }
        }
        let name = crate::extract::export_name(&title, guid, &mut used);
        let exported_path = if dir_rel.is_empty() {
            name
        } else {
            format!("{dir_rel}/{name}")
        };
        let size: i64 = tree.files.iter().map(|f| f.s as i64).sum();
        let has_att = tree.files.iter().any(|f| f.p.starts_with("attachments/"));
        let now = crate::manifest::format_utc(std::time::SystemTime::now());
        let nrow = crate::manifest::ManifestNote {
            guid: guid.to_string(),
            title,
            location,
            created: now.clone(),
            data_modified: now.clone(),
            url: None,
            doc_type: None,
            has_attachment: has_att,
            package_size: size,
            exported_path,
            exported_size: size,
            exported_md5: String::new(),
            export_mode: crate::export::EXPORT_MODE.to_string(),
            exported_at: now,
            origin: crate::manifest::ORIGIN_LOCAL.to_string(),
            content_format: crate::manifest::FORMAT_MARKDOWN.to_string(),
        };
        crate::manifest::upsert_note(conn, &nrow)?;
        Ok(())
    }
}


impl LocalLibrary for FsLibrary {
    fn list_notes(&self) -> Result<Vec<LocalNote>, String> {
        let conn = crate::manifest::open_readonly(&self.library_dir)?;
        let notes = crate::manifest::load_notes(&conn)?;
        let tombs = crate::manifest::load_tombstone_guids(&conn)?;
        // 标签：一次查询换掉 N 次单篇查询。空集合 ⇒ `None`（与云端记录 `tags: None` 同义）
        let tag_map = crate::manifest::load_all_note_tags(&conn)?;
        let mut out = Vec::with_capacity(notes.len() + tombs.len());
        for (guid, n) in &notes {
            let (tree, files) = self.read_note(guid, &n.exported_path)?;
            let tags = tag_map.get(guid).filter(|t| !t.is_empty()).cloned();
            out.push(LocalNote {
                guid: guid.clone(),
                title: Some(n.title.clone()),
                parent: Some(n.location.clone()),
                tags,
                tree,
                files,
                deleted: false,
            });
        }
        // 墓碑：本地已删的篇（**冷启动只增不删** ⇒ 墓碑不在这里被复活）
        for guid in &tombs {
            if notes.contains_key(guid) {
                continue;
            }
            out.push(LocalNote {
                guid: guid.clone(),
                title: None,
                parent: None,
                tags: None,
                tree: None,
                files: HashMap::new(),
                deleted: true,
            });
        }
        // 缓存分区只留现存篇：删掉的笔记不驻留（长跑进程里防无限增长）
        {
            let key = self.cache_key();
            let mut cache = note_cache().lock().unwrap();
            if let Some(per) = cache.get_mut(&key) {
                per.retain(|g, _| notes.contains_key(g) || tombs.contains(g));
            }
        }
        Ok(out)
    }
    fn apply_note(
        &self,
        guid: &str,
        tree: &Tree,
        blobs: &HashMap<String, Vec<u8>>,
        meta: Option<&SnapshotNote>,
    ) -> Result<(), String> {
        let mut conn = crate::manifest::open_and_migrate(&self.library_dir)?;
        // **清单缺行 ⇒ 建行**（P0-B）：空库物化云端笔记时清单里还没有这篇；
        // 没有元数据可建行才报错（调用方会带上 `meta`）。
        let (mut row, created) = match crate::manifest::load_one_note(&conn, guid)? {
            Some(r) => (r, false),
            None => {
                let Some(m) = meta else {
                    return Err(format!("OBJ_APPLY_NOTE: 库里没有这篇 {guid}，也没有可建行的元数据"));
                };
                self.create_note_row(&conn, guid, m, tree)?;
                let r = crate::manifest::load_one_note(&conn, guid)?
                    .ok_or_else(|| format!("OBJ_APPLY_NOTE: 建行失败 {guid}"))?;
                (r, true)
            }
        };
        // **远端改名/移动 ⇒ 先搬磁盘目录，再写内容**（判定表第 1/3/5 行的下行侧）
        //
        // 只把 `title/location` 写进清单是**不够**的：`exported_path` 与磁盘目录名
        // 都不动 ⇒ 用户看到新标题，文件却还在旧目录（2026-11-22 三客户端实测）。
        // 复用库层 `relocate_note`（重命名/移动的**唯一**实现：搬目录 + 清单事务 +
        // 索引增量），不在这里另写一套。它自己开局写锁，所以必须先放掉本函数的读连接。
        if !created {
            if let Some(m) = meta {
                let new_title = m.title.clone().unwrap_or_else(|| row.title.clone());
                let new_parent = m.parent.clone().unwrap_or_else(|| row.location.clone());
                if new_title != row.title || new_parent != row.location {
                    drop(conn);
                    // 标题变了记 `rename`，只是目录变了记 `move`（与 CLI/GUI 同口径）
                    let op = if new_title != row.title {
                        crate::library::OP_RENAME
                    } else {
                        crate::library::OP_MOVE
                    };
                    crate::library::relocate_note(
                        &self.library_dir,
                        &self.index_db,
                        guid,
                        op,
                        Some(new_title.as_str()),
                        Some(new_parent.as_str()),
                    )?;
                    conn = crate::manifest::open_and_migrate(&self.library_dir)?;
                    row = crate::manifest::load_one_note(&conn, guid)?.ok_or_else(|| {
                        format!("OBJ_APPLY_NOTE: 远端改名后清单行消失 {guid}")
                    })?;
                }
            }
        }
        let dir = self.note_dir(&row.exported_path);
        std::fs::create_dir_all(&dir).map_err(|e| format!("OBJ_APPLY_NOTE: 建目录失败: {e}"))?;
        // ① 写文件（远端规范树是这一篇的权威内容）
        for f in &tree.files {
            let rel = nfc(&f.p);
            if crate::manifest::is_ignored_rel(&rel) {
                continue;
            }
            let target = dir.join(&rel);
            if let Some(data) = blobs.get(&f.p) {
                crate::manifest::write_file_atomic(&target, data)?;
            } else if !target.exists() {
                // 内容缺失（未下载）⇒ 留空，由后续按需下载补齐
                continue;
            }
        }
        // ② 删掉不在规范树里的本地文件（远端删了这个文件）
        let mut existing: Vec<(String, PathBuf)> = Vec::new();
        collect_files(&dir, &dir, &mut existing)?;
        for (rel, p) in existing {
            if !tree.files.iter().any(|f| nfc(&f.p) == rel) {
                let _ = std::fs::remove_file(&p);
            }
        }
        // ③ 回写清单（文件表 + 元数据）
        let scanned = crate::manifest::scan_note_dir(&dir)?;
        crate::manifest::replace_note_files(&conn, guid, &scanned)?;
        if let Some(m) = meta {
            let mut nrow = row.clone();
            if let Some(t) = &m.title {
                nrow.title = t.clone();
            }
            if let Some(p) = &m.parent {
                nrow.location = p.clone();
            }
            crate::manifest::upsert_note(&conn, &nrow)?;
            // **标签以云端规范值为准**（含"清空"）：`tags: None` 而本地有标签时必须清掉，
            // 否则本地与规范永远不相等 ⇒ 每轮同步都重走一次 `apply_note`（相位 B 空转）。
            // 云端记录没有标签 = 这一版的语义就是"没有标签"，不是"不知道"。
            crate::manifest::replace_note_tags(&conn, guid, m.tags.as_deref().unwrap_or(&[]))?;
        }
        // 目录摘要 / 大小**始终**按实际落盘扫描结果回写（深度自检拿 `exported_md5`
        // 与磁盘重算值比对）。不能只在 `created` 时写：
        // 「先清单后内容」首轮建行时正文还没下 ⇒ `scanned` 为空 ⇒ 摘要落成 md5("")
        // （`d41d8cd9…`）、大小 0；之后 `fetch_one` 补齐内容时 `created=false`，
        // 若不再刷新就永远停在空摘要上（2026-11-29 华为真机：完整性自检 10 条
        // 「目录摘要不符」、书架大小恒为 0 B）。
        // 脏闩只在**建行**时清（新建行=云端下行，不算待上行）；已有行保持原状，
        // 免得把用户的本地编辑判成干净。
        let digest = crate::manifest::note_digest(&scanned);
        let size: i64 = scanned.iter().map(|f| f.size).sum();
        if created {
            conn.execute(
                "UPDATE note SET exported_md5=?2, exported_size=?3,
                                  dirty_info=0, dirty_data=0 WHERE guid=?1",
                rusqlite::params![guid, digest, size],
            )
            .map_err(|e| e.to_string())?;
        } else {
            conn.execute(
                "UPDATE note SET exported_md5=?2, exported_size=?3 WHERE guid=?1",
                rusqlite::params![guid, digest, size],
            )
            .map_err(|e| e.to_string())?;
        }
        // **复活下行 ⇒ 清墓碑行**（P0-B 连带）：物化的是云端存活内容，本地回收站
        // 墓碑（`deleted` 表）若留着，`list_notes` 会同时交出存活篇与墓碑篇，
        // 且回收站列表出现「已在库里的篇」。云端内容为准 ⇒ 墓碑行移除
        // （`_trash/` 下的目录副本留给 30 天 GC 清理，不在此处动文件）。
        conn.execute("DELETE FROM deleted WHERE guid = ?1", [guid])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn delete_note(&self, guid: &str) -> Result<(), String> {
        // 走库自己的删除路径（清单 + 回收站 + 索引三处一致）
        crate::library::delete_note(&self.library_dir, &self.index_db, guid).map(|_| ())
    }

    fn write_local_note(&self, note: &LocalNote) -> Result<(), String> {
        let Some(tree) = &note.tree else {
            return Ok(());
        };
        let conn = crate::manifest::open_and_migrate(&self.library_dir)?;
        let Some(row) = crate::manifest::load_one_note(&conn, &note.guid)? else {
            return Ok(());
        };
        let dir = self.note_dir(&row.exported_path);
        std::fs::create_dir_all(&dir).map_err(|e| format!("OBJ_WRITE_NOTE: 建目录失败: {e}"))?;
        for f in &tree.files {
            let Some(data) = note.files.get(&f.p) else {
                continue;
            };
            let target = dir.join(nfc(&f.p));
            crate::manifest::write_file_atomic(&target, data)?;
        }
        let scanned = crate::manifest::scan_note_dir(&dir)?;
        crate::manifest::replace_note_files(&conn, &note.guid, &scanned)?;
        Ok(())
    }
}

// ---------------------------------------------------------------- 工具

/// 递归收集目录下的文件（相对路径 NFC 化）
fn collect_files(root: &Path, cur: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<(), String> {
    let entries = std::fs::read_dir(cur).map_err(|e| format!("读取目录失败 {}: {e}", cur.display()))?;
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if crate::manifest::is_ignored_name(&name) {
            continue;
        }
        let ft = match e.file_type() {
            Ok(t) => t,
            Err(_) => continue,
        };
        if ft.is_symlink() {
            continue;
        }
        let p = e.path();
        if ft.is_dir() {
            collect_files(root, &p, out)?;
        } else if ft.is_file() {
            let rel = p
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .to_string();
            out.push((nfc(&rel), p));
        }
    }
    Ok(())
}

/// 读一篇的全部文件字节（缓存未驻留内容时用；**不重算哈希**）
fn read_files(entries: &[(String, PathBuf)]) -> Result<HashMap<String, Vec<u8>>, String> {
    let mut out: HashMap<String, Vec<u8>> = HashMap::with_capacity(entries.len());
    for (rel, p) in entries {
        let data = std::fs::read(p).map_err(|e| format!("读取 {} 失败: {e}", p.display()))?;
        out.insert(rel.clone(), data);
    }
    Ok(out)
}

/// 文件的 `stat_mtime`（纳秒；平台可得的最高分辨时钟，G3）
fn mtime_ns(md: &std::fs::Metadata) -> i128 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i128)
        .unwrap_or(0)
}

/// sha256 十六进制
fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    format!("{:x}", h.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **P0-B 回归：清单缺行时 `apply_note` 必须建行落盘，而非报 `OBJ_APPLY_NOTE`。**
    ///
    /// 第二轮全功能测试实测：第二设备配对后 3 篇 0 落盘 —— 引擎修好物化路径后，
    /// `FsLibrary` 还必须能把「清单里没有的 guid」变成一篇真实笔记。
    #[test]
    fn test_apply_note_creates_missing_row_and_is_idempotent() {
        let root = std::env::temp_dir().join(format!("wiz-fslib-mat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let index = root.parent().unwrap().join(format!(
            "wiz-fslib-mat-idx-{}.db",
            std::process::id()
        ));
        let lib = FsLibrary::new(&root, &index);

        let body = "# 物化正文";
        let body_bytes = body.as_bytes();
        let blob_id = crate::objstore::prefix::content_id(&crate::objstore::prefix::content_hash(
            body_bytes,
        ));
        let tree = Tree::new(vec![TreeFile::new(
            "note.md",
            &blob_id,
            body_bytes.len() as u64,
        )]);
        let mut blobs = HashMap::new();
        blobs.insert("note.md".to_string(), body_bytes.to_vec());
        let meta = SnapshotNote {
            rev: 3,
            tree: Some(tree.id()),
            title: Some("云端标题".into()),
            parent: Some("/中医/经络".into()),
            tags: None,
            size: Some(body_bytes.len() as u64),
            deleted: false,
            files: vec![],
            groups: vec![],
            conflicts: vec![],
        };

        // 第一次：清单缺行 ⇒ 建行 + 落盘
        lib.apply_note("g-mat", &tree, &blobs, Some(&meta)).unwrap();
        let conn = crate::manifest::open_readonly(&root).unwrap();
        let row = crate::manifest::load_one_note(&conn, "g-mat")
            .unwrap()
            .expect("建行后清单里必须有这篇");
        assert_eq!(row.title, "云端标题");
        assert_eq!(row.location, "/中医/经络");
        assert!(
            root.join(&row.exported_path).join("note.md").is_file(),
            "正文必须落盘：{}",
            row.exported_path
        );
        // 云端下行不算「待上行」⇒ 脏闩必须为 0
        let dirty: i64 = conn
            .query_row(
                "SELECT dirty_info + dirty_data FROM note WHERE guid = 'g-mat'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dirty, 0, "云端下行的笔记不得置脏闩");
        // 目录摘要必须与磁盘一致（深度自检的比对键）
        let files = crate::manifest::scan_note_dir(&root.join(&row.exported_path)).unwrap();
        assert_eq!(row.exported_md5, crate::manifest::note_digest(&files));
        drop(conn);

        // 第二次：幂等（不产生第二个目录/第二行）
        lib.apply_note("g-mat", &tree, &blobs, Some(&meta)).unwrap();
        let conn2 = crate::manifest::open_readonly(&root).unwrap();
        let row2 = crate::manifest::load_one_note(&conn2, "g-mat")
            .unwrap()
            .expect("第二次 apply 后行仍在");
        assert_eq!(row2.exported_path, row.exported_path, "不得换目录");

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_file(&index);
    }

    /// **复活下行 ⇒ 墓碑行清理**：库里同 guid 的回收站墓碑（`deleted` 表）在
    /// `apply_note` 物化存活内容后必须移除，否则 `list_notes` 会同时交出
    /// 存活篇与墓碑篇、回收站出现幽灵条目。
    #[test]
    fn test_apply_note_clears_local_tombstone_row() {
        let root = std::env::temp_dir().join(format!("wiz-fslib-res-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let index = root.parent().unwrap().join(format!(
            "wiz-fslib-res-idx-{}.db",
            std::process::id()
        ));
        let lib = FsLibrary::new(&root, &index);

        // 预置墓碑行（模拟：该篇曾被远端删除，进过本地回收站）
        {
            let conn = crate::manifest::open_and_migrate(&root).unwrap();
            conn.execute(
                "INSERT INTO deleted(guid, last_path, removed_at, title) VALUES ('g-res','旧路径','2026-01-01T00:00:00Z','旧标题')",
                [],
            )
            .unwrap();
        }
        // 墓碑篇在 list_notes 里以 deleted=true 出现（D7 的输入形态）
        let before = lib.list_notes().unwrap();
        assert!(
            before.iter().any(|n| n.guid == "g-res" && n.deleted),
            "物化前墓碑篇必须在列"
        );

        let body = "复活正文";
        let body_bytes = body.as_bytes();
        let blob_id = crate::objstore::prefix::content_id(&crate::objstore::prefix::content_hash(
            body_bytes,
        ));
        let tree = Tree::new(vec![TreeFile::new(
            "note.md",
            &blob_id,
            body_bytes.len() as u64,
        )]);
        let mut blobs = HashMap::new();
        blobs.insert("note.md".to_string(), body_bytes.to_vec());
        let meta = SnapshotNote {
            rev: 3,
            tree: Some(tree.id()),
            title: Some("复活标题".into()),
            parent: Some("/复活目录".into()),
            tags: None,
            size: Some(body_bytes.len() as u64),
            deleted: false,
            files: vec![],
            groups: vec![],
            conflicts: vec![],
        };
        lib.apply_note("g-res", &tree, &blobs, Some(&meta)).unwrap();

        // 物化后：存活篇在列、墓碑行已清、list_notes 不再有 deleted=true 的同 guid
        let after = lib.list_notes().unwrap();
        let live = after.iter().find(|n| n.guid == "g-res").expect("复活篇必须在列");
        assert!(!live.deleted);
        assert_eq!(live.title.as_deref(), Some("复活标题"));
        assert!(
            !after.iter().any(|n| n.guid == "g-res" && n.deleted),
            "墓碑行必须被清除"
        );
        let conn = crate::manifest::open_readonly(&root).unwrap();
        let cnt: i64 = conn
            .query_row("SELECT count(*) FROM deleted WHERE guid = 'g-res'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cnt, 0, "deleted 表不得残留该 guid");

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_file(&index);
    }

    #[test]
    fn test_sha256_hex_is_stable() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn test_content_id_shape() {
        let id = content_id(&sha256_hex(b"abc"));
        assert_eq!(id.len(), 2 + 1 + 64);
        assert_eq!(&id[..2], "ba");
    }

    /// **缓存跨实例一致 + 写后显式失效**（2026-12-05）。
    ///
    /// 注意：macOS/Linux 的 mtime 是纳秒级，即使不做失效也能靠指纹发现改写 —— 所以这条
    /// **不是**严格的变异守卫，只锁住「失效后必须立刻看到新内容」这个写路径顺序；
    /// 真机上的陈旧窗口来自 mtime 粒度不足（鸿蒙），靠 `invalidate_note` 兜底。
    #[test]
    fn test_cache_survives_new_instance_and_write_invalidates() {
        let base = std::env::temp_dir().join(format!("wiz-local-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("a/b");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("note.md"), b"one").unwrap();

        let lib1 = FsLibrary::new(&base, &base.join("idx.db"));
        let (t1, f1) = lib1.read_note("g1", "a/b").unwrap();
        assert_eq!(f1.get("note.md").map(|v| v.as_slice()), Some(&b"one"[..]));
        assert!(t1.is_some());

        // 新实例仍命中同一份缓存（tree 一致）
        let lib2 = FsLibrary::new(&base, &base.join("idx.db"));
        let (t2, _) = lib2.read_note("g1", "a/b").unwrap();
        assert_eq!(
            t1.as_ref().unwrap().hash(),
            t2.as_ref().unwrap().hash(),
            "跨实例必须复用同一份缓存"
        );

        // 同长度改写 + 显式失效 ⇒ 立刻看到新内容（不留陈旧窗口）
        std::fs::write(dir.join("note.md"), b"two").unwrap();
        invalidate_note(&base, "g1");
        let (t3, f3) = lib2.read_note("g1", "a/b").unwrap();
        assert_eq!(f3.get("note.md").map(|v| v.as_slice()), Some(&b"two"[..]));
        assert_ne!(t1.unwrap().hash(), t3.unwrap().hash());

        let _ = std::fs::remove_dir_all(&base);
    }
}
