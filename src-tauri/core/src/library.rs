//! 笔记库服务（FR-11，docs/版本1.md·第三篇 §3/§4.1）
//!
//! 库 = 主数据目录：一个目录即一个库，含 `export.db` 清单 + 目录树 + 每篇 zip。
//! 本模块提供三件事：
//! - **准入校验**（§3.4）：外部目录被指为库根前的四项检查（清单可开 / 版本兼容 /
//!   路径安全 / 无损性 D0），产出 [`LibraryStatus`] 四态供 UI 分支；
//! - **[`LibraryResolver`]**：guid → 清单 `exported_path` → 库内绝对路径（§13.1：
//!   读路径唯一入口 = 清单，绝不拼路径）；
//! - **[`import_attachments`]**：导入时把源附件拷入库根（库自包含，删源后仍全功能可用）。
//!
//! 自 P2（§15.4）起**本模块同时是唯一的写路径**（见文末「写路径」一节）：
//! [`save_note_html`] / [`rename_note`] / [`move_note`] / [`delete_note`]，
//! 三律为 **先临时文件后 rename**、**先落盘后更清单**、**写必持锁**（§13.2 / §4.2 / §4.4）。
//!
//! 边界：清单校验一律**只读**打开（mode=ro），绝不触发 migrate 写库；
//! D0 之后库形态唯一（native），不存在"只读挂载历史瘦身库"分支。

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use rusqlite::Connection;

use crate::manifest;
use crate::zipserve::{normalize_guid, NoteArtifact, NotePathResolver};

/// 准入校验结果四态（§3.4 / §6.2：UI 按此分支）
#[derive(Debug, Clone, serde::Serialize)]
pub struct LibraryStatus {
    /// `empty`（空目录，可作新库）/ `ready`（有清单）/ `no_manifest`（有 zip 无清单）/ `rejected`
    pub kind: String,
    /// 拒绝原因（kind=rejected 时非空）
    pub reason: String,
    /// 清单 note 行数（ready 时有意义）
    pub note_count: usize,
    /// 清单行指向但磁盘缺失的 zip 数（>0 时提示重建索引或修复）
    pub missing_files: usize,
    /// 抽样告警（最多 10 条，不拒绝）
    pub warnings: Vec<String>,
    /// 库根路径（回显用）
    pub dir: String,
}

impl LibraryStatus {
    fn new(kind: &str, dir: &Path) -> Self {
        Self {
            kind: kind.into(),
            reason: String::new(),
            note_count: 0,
            missing_files: 0,
            warnings: Vec::new(),
            dir: dir.to_string_lossy().into_owned(),
        }
    }
    fn rejected(dir: &Path, reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            ..Self::new("rejected", dir)
        }
    }
}

/// 只读打开清单（mode=ro URI）：校验/解析路径绝不写库、绝不触发 migrate
///
/// `pub(crate)` 是因为 `caseindex` 要复用它做只读扫描 —— 索引也必须「不迁移、不写库」，
/// 否则打开病例面板就等于做了一次库升级。
pub(crate) fn open_manifest_ro(library_dir: &Path) -> Result<Connection, String> {
    let db = manifest::manifest_path(library_dir);
    let uri = format!("file:{}?mode=ro", crate::indexer::url_encode_path(&db));
    Connection::open_with_flags(
        &uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| e.to_string())
}

/// §3.4 准入校验（设置数据目录 / 启动时调用；只读，不建任何文件）
pub fn validate_library(dir: &Path) -> LibraryStatus {
    if !dir.is_dir() {
        return LibraryStatus::rejected(dir, "目录不存在");
    }
    let manifest_file = manifest::manifest_path(dir);
    if !manifest_file.is_file() {
        // 无清单两种情形，导向完全不同：
        // - 有旧版 zip：v7 不兼容，一律要求重建库（§11.8）；
        // - 有笔记目录（含 `note.md`）但清单丢了：提示重建清单（manifest-rebuild）；
        // - 什么都没有：空目录，可作新库。
        if has_zip_recursive(dir, 4) {
            return LibraryStatus::rejected(
                dir,
                "LIBRARY_REBUILD_REQUIRED: 目录内是旧版 zip 笔记（v7 已改为「一篇 = 一个目录」），\
                 且没有清单。请丢弃该目录并从为知笔记重新导入",
            );
        }
        return if has_note_dir_recursive(dir, 4) {
            LibraryStatus::new("no_manifest", dir)
        } else {
            LibraryStatus::new("empty", dir)
        };
    }
    let conn = match open_manifest_ro(dir) {
        Ok(c) => c,
        Err(e) => return LibraryStatus::rejected(dir, format!("export.db 无法打开：{e}")),
    };
    // 版本兼容：只有 v7（或无版本）可继续；v6 及更早一律拒绝（§11.8）
    let ver = manifest::get_meta(&conn, "schema_version")
        .ok()
        .flatten();
    if let Some(v) = &ver {
        if v != manifest::SCHEMA_VERSION {
            let cur: u32 = manifest::SCHEMA_VERSION.parse().unwrap_or(7);
            return match v.parse::<u32>() {
                Ok(n) if n > cur => LibraryStatus::rejected(
                    dir,
                    format!("SYNC_MANIFEST_VERSION: 清单 schema_version={v} 高于本程序支持的 {cur}"),
                ),
                _ => LibraryStatus::rejected(
                    dir,
                    format!(
                        "LIBRARY_REBUILD_REQUIRED: 清单 schema_version={v}（本版只支持 {cur}）——\
                         v7 把「一篇 = 一个 zip」改成「一篇 = 一个目录」，旧库不兼容。\
                         请备份后删除该库，从为知笔记重新导入（§11.8）"
                    ),
                ),
            };
        }
    }
    // 格式标识（§3.4 / §20.4①）：`export_mode` ∈ {`md`, `native`}（缺失视同 native）；
    // 其它值 = 非本程序产出的目录 → 拒绝（不设"只读挂载历史瘦身库"分支：不存在此类数据）。
    // 注意：M2 起「导入到我的笔记库」产 **md** 包，故 `md` 与 `native` 同为合法库形态。
    let mode = manifest::get_meta(&conn, "export_mode").ok().flatten();
    if let Some(m) = &mode {
        if m != crate::export::EXPORT_MODE && m != crate::export::EXPORT_MODE_MD {
            return LibraryStatus::rejected(
                dir,
                format!(
                    "非本程序产出的导出目录（export_mode={m}，仅支持 {} / {}），请重新导出",
                    crate::export::EXPORT_MODE,
                    crate::export::EXPORT_MODE_MD
                ),
            );
        }
    }
    // 逐行路径安全 + 磁盘一致性（缺失只告警不拒绝，提示重建索引或修复）
    let mut st = LibraryStatus::new("ready", dir);
    let rows: Vec<(String, String)> = {
        let mut q = match conn.prepare("SELECT guid, exported_path FROM note") {
            Ok(q) => q,
            Err(e) => return LibraryStatus::rejected(dir, format!("清单 note 表不可读：{e}")),
        };
        q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default()
    };
    st.note_count = rows.len();
    for (guid, p) in &rows {
        if is_unsafe_rel_path(p) {
            if st.warnings.len() < 10 {
                st.warnings.push(format!("路径不安全，跳过: {p}"));
            }
            st.missing_files += 1;
            continue;
        }
        if !dir.join(p).is_dir() {
            st.missing_files += 1;
            if st.warnings.len() < 10 {
                st.warnings.push(format!("清单行缺目录: {guid} → {p}"));
            }
        }
    }
    if st.missing_files > 0 && st.warnings.len() < 10 {
        st.warnings
            .push(format!("共 {} 项缺失/不安全（建议重建索引或修复）", st.missing_files));
    }
    st
}

/// 路径安全（§3.4）：拒绝绝对路径与含 `..` 段
pub fn is_unsafe_rel_path(p: &str) -> bool {
    let path = Path::new(p);
    path.is_absolute() || p.starts_with('/') || path.components().any(|c| matches!(c, std::path::Component::ParentDir))
}

/// 目录下（限深递归）是否存在 `note.md`（= 至少一篇 v7 笔记目录）
fn has_note_dir_recursive(dir: &Path, depth: u32) -> bool {
    if depth == 0 {
        return false;
    }
    if dir.join(manifest::NOTE_BODY).is_file() {
        return true;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries
        .flatten()
        .any(|e| e.path().is_dir() && has_note_dir_recursive(&e.path(), depth - 1))
}

/// 目录下（限深递归）是否存在 .zip 文件
fn has_zip_recursive(dir: &Path, depth: u32) -> bool {
    if depth == 0 {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_file() {
            if p.extension().map(|x| x == "zip").unwrap_or(false) {
                return true;
            }
        } else if p.is_dir() && has_zip_recursive(&p, depth - 1) {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------- guid → 库内路径解析器

/// 库模式解析器：缓存清单 `guid → exported_path` 映射（写入/同步后经 [`reload`] 失效重载）。
/// 绝不拼路径（§13.1）——库内路径含中文/空格/emoji（R3），只有清单是权威映射。
pub struct LibraryResolver {
    library_dir: PathBuf,
    map: std::sync::Mutex<HashMap<String, String>>,
}

impl LibraryResolver {
    /// 载入清单映射；清单缺失/不可读时报错（调用方决定是否回退源模式）
    pub fn new(library_dir: PathBuf) -> Result<Self, String> {
        let r = Self {
            library_dir,
            map: std::sync::Mutex::new(HashMap::new()),
        };
        r.reload()?;
        Ok(r)
    }

    /// 重读清单（写入/同步后调用；本轮仅留接口，P2 写路径接入）
    pub fn reload(&self) -> Result<(), String> {
        let conn = open_manifest_ro(&self.library_dir)?;
        let mut st = conn
            .prepare("SELECT guid, exported_path FROM note")
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        let mut map = HashMap::new();
        for row in rows.flatten() {
            if !is_unsafe_rel_path(&row.1) {
                map.insert(row.0, row.1);
            }
        }
        *self.map.lock().unwrap() = map;
        Ok(())
    }

    pub fn library_dir(&self) -> &Path {
        &self.library_dir
    }

    /// 清单篇数（索引自检用）
    pub fn note_count(&self) -> usize {
        self.map.lock().unwrap().len()
    }
}

impl NotePathResolver for LibraryResolver {
    /// 库模式**恒返回目录**（v7：一篇 = 一个目录，§4.4）
    fn resolve(&self, guid: &str) -> Option<NoteArtifact> {
        // 花括号形态规范化 + 防注入校验（与源模式同口径）
        let braced = normalize_guid(guid)?;
        let inner = braced.trim_matches(['{', '}']);
        let map = self.map.lock().unwrap();
        let rel = map.get(inner).or_else(|| map.get(braced.as_str()))?;
        Some(NoteArtifact::Dir(self.library_dir.join(rel)))
    }
    fn mode_tag(&self) -> &'static str {
        "lib"
    }
}

// ---------------------------------------------------------------- 导入时附件入库

/// 附件入库结果（「导入到我的笔记库」报告用）
#[derive(Debug, Clone, serde::Serialize)]
pub struct AttachmentImportReport {
    /// 本轮拷入库的附件数
    pub copied: usize,
    /// 库内已在（尺寸一致）跳过数
    pub skipped: usize,
    /// 源目录中缺失数
    pub missing: usize,
    pub warnings: Vec<String>,
}

/// 按清单 `attachment` 表把源附件拷入库内落点（§5 前提：库自包含，删源后仍可用）。
/// - **读侧**按源布局：`source_dir/{file_path}`（`file_path` 是源相对路径，Q15）；
/// - **写侧**按库内保留区：`library_dir/{disk_rel_path(file_path)}`，即 Tier 1–3 落
///   `_attachments/…`、Tier 4 落 `_unlinked_attachments/…`（A1'：不得落库根顶层
///   `attachments/`，否则与笔记目录混淆、且 zip 附件会被自检误报孤儿）；
/// - 落点与 `sync_down` 完全一致（两边同用 [`manifest::disk_rel_path`]），
///   云端键推导口径不变；
/// - 已存在且尺寸一致 → 跳过（幂等重跑零 I/O）；
/// - tier=0（db-missing，无文件）与不安全路径跳过；
/// - **只读源、只写库**（G1 不破）。
pub fn import_attachments(
    library_dir: &Path,
    source_dir: &Path,
    conn: &Connection,
) -> Result<AttachmentImportReport, String> {
    let mut rep = AttachmentImportReport {
        copied: 0,
        skipped: 0,
        missing: 0,
        warnings: Vec::new(),
    };
    for a in manifest::load_attachments(conn)? {
        if a.tier == 0 || a.file_path.starts_with("db-missing:") {
            continue; // 仅元数据行，无文件可拷
        }
        if is_unsafe_rel_path(&a.file_path) {
            if rep.warnings.len() < 10 {
                rep.warnings.push(format!("附件路径不安全，跳过: {}", a.file_path));
            }
            continue;
        }
        let src = source_dir.join(&a.file_path);
        let rel_disk = manifest::disk_rel_path(&a.file_path);
        let dest = library_dir.join(&rel_disk);
        if let Ok(m) = std::fs::metadata(&dest) {
            if m.is_file() && (a.size <= 0 || m.len() == a.size as u64) {
                rep.skipped += 1;
                continue;
            }
        }
        if !src.is_file() {
            rep.missing += 1;
            if rep.warnings.len() < 10 {
                rep.warnings.push(format!("源附件缺失: {}", a.file_path));
            }
            continue;
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        // 临时文件 + rename：库内不留半截文件（与 §4.2 写路径三律同构）
        let tmp = dest.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::copy(&src, &tmp).map_err(|e| format!("拷贝附件失败 {}: {e}", a.file_path))?;
        std::fs::rename(&tmp, &dest).map_err(|e| e.to_string())?;
        rep.copied += 1;
    }
    Ok(rep)
}

// ---------------------------------------------------------------- 写路径（P2：原子 zip 重写 + 清单事务 + 锁）
//
// 设计依据 §4.2（写入原子性）、§4.3（写入能力清单）、§4.4（写必持锁）、
// §4.5（一次写 = 四个动作：写 zip → 清单事务 → 缓存失效 → 单篇索引增量）、
// §13.2 写路径三律、§0.1 D0（库必须无损）。
//
// 调用方（命令层/CLI）**必须**在写完成后让 ZipService/解析器缓存失效：
// 写入用 rename 换了 inode，LRU 里缓存的旧 File 句柄仍指向旧内容（见
// `commands::AppState::invalidate_library_cache`）。

/// 写操作类型标识（报告 / 日志）
pub const OP_SAVE_HTML: &str = "save-html";
/// md 包的正文写（§20.3/M3）：与 `save-html` 同一条原子写路径，只是目标条目为 `note.md`
pub const OP_SAVE_MD: &str = "save-md";
pub const OP_RENAME: &str = "rename";
pub const OP_MOVE: &str = "move";
pub const OP_DELETE: &str = "delete";
/// T7：从回收站恢复（与 delete 互逆，报告 op 分列以便日志/UI 区分）
pub const OP_RESTORE: &str = "restore";
/// 库内新建笔记（origin=local，v5 预留位落地）
pub const OP_CREATE: &str = "create";
/// 改标签（标签双向同步）：只动 `note_tag` + 脏闩，零对象上传
pub const OP_TAGS: &str = "tags";

/// 一次写操作的结果（T5：命令层/CLI 报告体）
#[derive(Debug, Clone, serde::Serialize)]
pub struct NoteWriteReport {
    /// `save-html` / `rename` / `move` / `delete` / `restore`
    pub op: String,
    pub guid: String,
    /// 写后的标题
    pub title: String,
    /// 写后的库内相对路径（delete 时为删除前的路径）
    pub exported_path: String,
    pub exported_size: i64,
    pub exported_md5: String,
    pub data_modified: String,
    /// 行级 revision（写后；delete 为 0 —— 行已移入墓碑）
    pub revision: i64,
    /// 写后的**当前**清单版本 `meta.revision`。
    ///
    /// **v6 起它不是"写后的新版本号"**（`docs/版本2.md·第一篇` §4.1/§8 作废清单第 2 条）：
    /// 版本号只在**云同步上行提交点**铸造，库内写路径**不铸版** ⇒ 本字段等于"写之前的值"，
    /// 只在"库从未同步过"时为 0。保留它是为了报告/UI 能显示库的当前版本，**不是**增量证据。
    pub manifest_revision: u64,
    /// 派生索引是否已同步更新（false = 索引缺失或写入失败，需重建；不视为写失败）
    pub index_updated: bool,
    pub warnings: Vec<String>,
}

// ---- 锁（T3/§4.4） ----

/// 写锁令牌：与云同步**共用同一把锁**（`sync::try_acquire` = 进程内 AtomicBool + `.sync.lock`
/// 文件锁），因此"写到一半被上行"在结构上不可能发生。Drop 即释放。
struct WriteLock(#[allow(dead_code)] crate::sync::SyncGuard);

/// 取写锁。正忙 → `LOCK_BUSY`（明确报错，**不排队静默等待**：UI 才能给出确定反馈，T8）。
fn acquire_write_lock(library_dir: &Path) -> Result<WriteLock, String> {
    match crate::sync::try_acquire(library_dir)? {
        Some(g) => Ok(WriteLock(g)),
        None => Err("LOCK_BUSY: 已有同步或写操作在执行，请稍后重试".into()),
    }
}

// ---- 清单连接与行读取 ----

/// 写路径专用打开：清单**必须已存在**（写操作不负责建库；空目录建库走导入流程 §6.2）
fn open_manifest_rw(library_dir: &Path) -> Result<Connection, String> {
    let p = manifest::manifest_path(library_dir);
    if !p.is_file() {
        return Err(format!("LIB_NO_MANIFEST: 库清单不存在 {}", p.display()));
    }
    manifest::open_and_migrate(library_dir)
}

/// 清单行（写路径需要的字段集）。
///
/// **v4 起是"完整行"**：`delete_note` 要把整行序列化进墓碑（`deleted.note_json`），
/// 回收站「恢复」才能逐字段还原（D0：库必须无损）。少取一个字段，
/// 恢复出来的行就与删除前不等值（`created` / `data_modified` 直接丢）。
#[derive(Debug, Clone)]
struct NoteRow {
    guid: String,
    title: String,
    location: String,
    created: String,
    data_modified: String,
    url: Option<String>,
    doc_type: Option<String>,
    has_attachment: bool,
    package_size: i64,
    exported_path: String,
    exported_size: i64,
    exported_md5: String,
    export_mode: String,
    exported_at: String,
    revision: i64,
    /// v5（§3.3）：来源标注（wiznote / local）
    origin: String,
    /// v5（§3.3）：正文表示（html / markdown）
    content_format: String,
}

fn norm_guid(guid: &str) -> Result<String, String> {
    let braced = normalize_guid(guid).ok_or_else(|| format!("BAD_GUID: {guid}"))?;
    Ok(braced.trim_matches(['{', '}']).to_string())
}

const NOTE_ROW_COLS: &str = "guid, title, location, created, data_modified, url, doc_type, \
     has_attachment, package_size, exported_path, exported_size, exported_md5, export_mode, \
     exported_at, revision, origin, content_format";

fn note_row_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<NoteRow> {
    Ok(NoteRow {
        guid: r.get(0)?,
        title: r.get(1)?,
        location: r.get(2)?,
        created: r.get(3)?,
        data_modified: r.get(4)?,
        url: r.get(5)?,
        doc_type: r.get(6)?,
        has_attachment: r.get::<_, i64>(7)? != 0,
        package_size: r.get(8)?,
        exported_path: r.get(9)?,
        exported_size: r.get(10)?,
        exported_md5: r.get(11)?,
        export_mode: r.get(12)?,
        exported_at: r.get(13)?,
        revision: r.get(14)?,
        origin: r.get(15)?,
        content_format: r.get(16)?,
    })
}

fn load_note_row(conn: &Connection, guid: &str) -> Result<NoteRow, String> {
    conn.query_row(
        &format!("SELECT {NOTE_ROW_COLS} FROM note WHERE guid = ?1"),
        [guid],
        note_row_from,
    )
    .map_err(|e| match e {
        rusqlite::Error::QueryReturnedNoRows => format!("NOTE_NOT_FOUND: 库内无此篇 {guid}"),
        other => other.to_string(),
    })
}

// ---- T2：一次写 = 一次清单事务 ----

/// 清单行的一次性写回载荷（T2/R13：禁止调用方各自零散 UPDATE）
struct NoteRowPatch {
    title: String,
    location: String,
    exported_path: String,
    exported_size: i64,
    exported_md5: String,
    /// 内容落库时间；rename/move 不改内容 → 保持原值（它就是"内容写入时间"）
    exported_at: String,
}

struct CommitResult {
    row_revision: i64,
    /// **当前**清单版本（写路径不铸版 ⇒ 与写前同值，见 [`NoteWriteReport::manifest_revision`]）
    manifest_revision: u64,
    data_modified: String,
}

/// 单事务写回：行内字段 + 行级 `revision+1` + `data_modified` + **脏闩**。
/// 三者必须同生共死（§13.6：写入后 revision 与 exported_md5 必须同步刷新，
/// 否则云同步把旧内容当新内容或反之）。
///
/// **v6 起这里不再铸版**（`docs/版本2.md·第一篇` §8 作废清单第 2 条）：清单 `meta.revision`
/// 只在云同步**上行提交点**推进。库内写路径只置**脏闩** —— 这正是 D 轮两处真 bug 的修复：
/// 当时"本地每写一次就推高计数器"，于是"本地改过一版"会把本地 rev 顶到与远端持平，
/// "远端 rev ≥ 本地 rev"这类判据对它恒为假。
///
/// 闩由**字段实差**推出，而不是让每个调用方自己声明"我改了哪一段"：声明的写法漏标一次
/// 就静默漏传，实差的写法不会。两段分开的收益是**改名/搬家零对象上传**
/// （只动 `dirty_info` ⇒ 只重传清单，不重传 zip）。
fn commit_note_write(
    conn: &Connection,
    guid: &str,
    p: &NoteRowPatch,
    files: Option<&[manifest::NoteFile]>,
) -> Result<CommitResult, String> {
    let data_modified = manifest::now_local_str();
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let (old_md5, old_title, old_loc, old_path): (String, String, String, String) = tx
        .query_row(
            "SELECT exported_md5, title, location, exported_path FROM note WHERE guid = ?1",
            [guid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .map_err(|e| format!("NOTE_NOT_FOUND: {guid}（写清单时行已消失）: {e}"))?;
    let data_changed = old_md5 != p.exported_md5;
    let info_changed =
        old_title != p.title || old_loc != p.location || old_path != p.exported_path;
    let n = tx
        .execute(
            "UPDATE note SET title=?2, location=?3, exported_path=?4, exported_size=?5,
                             exported_md5=?6, data_modified=?7, exported_at=?8,
                             revision = revision + 1
             WHERE guid=?1",
            rusqlite::params![
                guid,
                p.title,
                p.location,
                p.exported_path,
                p.exported_size,
                p.exported_md5,
                data_modified,
                p.exported_at,
            ],
        )
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Err(format!("NOTE_NOT_FOUND: {guid}（写清单时行已消失）"));
    }
    // v7（§3.2 约束 5）：文件表与 note 行同事务。删 note 行时也显式删文件行。
    if let Some(files) = files {
        manifest::replace_note_files(&tx, guid, files)?;
    }
    manifest::mark_note_dirty(&tx, guid, info_changed, data_changed)?;
    let row_revision = manifest::load_note_revision(&tx, guid)?.unwrap_or(0);
    // v6：清单版本**原样返回**（不递增）。留着它是为了让报告/UI 仍能显示"库当前处于哪一版"，
    // 但它不再是"这次写产生的新版本"。
    let manifest_revision = manifest::current_revision(&tx);
    tx.commit().map_err(|e| e.to_string())?;
    Ok(CommitResult {
        row_revision,
        manifest_revision,
        data_modified,
    })
}

/// 单事务删除：写墓碑（同步用，§7.4）+ 删 note 行。
///
/// **v4 起墓碑同时是"恢复载荷"**：`note_json` 存删除前的完整清单行，
/// `trash_rel` 存该篇在 `_trash/` 下的实际相对路径（同日同名会加 `_{guid8}` 后缀，
/// 只靠 `last_path` 的 basename 反查会找不到）。两者都是**只增不减**的信息，
/// 旧墓碑（源时代 / v3）该两列为 NULL，恢复时按"无可恢复载荷"如实报错。
///
/// **v6 起两处口径变化**（`docs/版本2.md·第一篇` §4.5）：
/// ① 不再铸版（本地写路径一律不铸版，见 [`commit_note_write`]）；
/// ② 墓碑的 `synced_revision` **重置为 0** = "这条墓碑还没发布过"，它就是删除维度的脏闩
///    （note 行已删，闩无处可挂，只能挂在墓碑上）。
fn commit_note_delete(
    conn: &Connection,
    row: &NoteRow,
    removed_at: &str,
    trash_rel: &str,
) -> Result<u64, String> {
    // v7（§3.3）：墓碑同时保存**文件表**快照，回收站恢复时两者一起还原。
    // `files_json` 为空只可能来自手工改库，恢复侧会退回扇目录重建。
    let files = manifest::load_note_files_one(conn, &row.guid)?;
    let files_json = serde_json::to_string(&files).unwrap_or_default();
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO deleted(guid, last_path, removed_at, title, size, exported_md5, note_json, trash_rel, files_json, synced_revision)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,0)
         ON CONFLICT(guid) DO UPDATE SET
           last_path=?2, removed_at=?3, title=?4, size=?5, exported_md5=?6,
           note_json=?7, trash_rel=?8, files_json=?9,
           synced_revision=0",
        rusqlite::params![
            row.guid,
            row.exported_path,
            removed_at,
            row.title,
            row.exported_size,
            row.exported_md5,
            snapshot_of(row),
            trash_rel,
            files_json,
        ],
    )
    .map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM note WHERE guid = ?1", [&row.guid])
        .map_err(|e| e.to_string())?;
    manifest::delete_note_files(&tx, &row.guid)?;
    // v6：不铸版（清单版本只在云同步上行提交点推进）
    let rev = manifest::current_revision(&tx);
    tx.commit().map_err(|e| e.to_string())?;
    Ok(rev)
}

/// 墓碑里的「恢复载荷」：删除前清单一行的完整快照（JSON）。
/// 字段名与 `note` 表列名一致，恢复时直接按名回填 —— 不用另一套命名，
/// 免得将来加列时两边对不上。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct NoteSnapshot {
    title: String,
    location: String,
    created: String,
    data_modified: String,
    url: Option<String>,
    doc_type: Option<String>,
    has_attachment: bool,
    package_size: i64,
    exported_path: String,
    exported_size: i64,
    exported_md5: String,
    export_mode: String,
    exported_at: String,
    revision: i64,
    /// v5：老载荷（v4 及更早写的墓碑）没有这两键 → 按 v4 的隐含默认取值，
    /// 而不是让整个载荷反序列化失败（`serde(default)` 的取值必须显式给出，
    /// 空串不是合法的 origin/content_format）
    #[serde(default = "default_origin")]
    origin: String,
    #[serde(default = "default_content_format")]
    content_format: String,
}

fn default_origin() -> String {
    manifest::ORIGIN_WIZNOTE.to_string()
}
fn default_content_format() -> String {
    manifest::FORMAT_HTML.to_string()
}

fn snapshot_of(row: &NoteRow) -> String {
    let s = NoteSnapshot {
        title: row.title.clone(),
        location: row.location.clone(),
        created: row.created.clone(),
        data_modified: row.data_modified.clone(),
        url: row.url.clone(),
        doc_type: row.doc_type.clone(),
        has_attachment: row.has_attachment,
        package_size: row.package_size,
        exported_path: row.exported_path.clone(),
        exported_size: row.exported_size,
        exported_md5: row.exported_md5.clone(),
        export_mode: row.export_mode.clone(),
        exported_at: row.exported_at.clone(),
        revision: row.revision,
        origin: row.origin.clone(),
        content_format: row.content_format.clone(),
    };
    // 序列化不可能失败（无 map 键、无浮点 NaN）；真失败也不该让删除失败 → 退回空串由恢复侧报错
    serde_json::to_string(&s).unwrap_or_default()
}

// ---- T1：原子写磁盘（v7 目录形态） ----

/// 笔记目录绝对路径（写路径）：`{库根}/{exported_path}`，必须已存在。
///
/// 库内一篇 = 一个目录（§4.1）；找不到目录 = 未下载/被外部移走，写路径不得凭清单凭空建。
fn note_dir_of(library_dir: &Path, row: &NoteRow) -> Result<PathBuf, String> {
    if is_unsafe_rel_path(&row.exported_path) {
        return Err(format!("PATH_UNSAFE: {}", row.exported_path));
    }
    let dir = library_dir.join(&row.exported_path);
    if !dir.is_dir() {
        return Err(format!(
            "NOTE_PACKAGE_MISSING: 库内缺笔记目录 {}（未下载或已被移走）",
            row.exported_path
        ));
    }
    Ok(dir)
}

/// 写路径的文件表增量维护（§9.1）：只重算**变化的文件**，其余行（含 `snapshot`）原样保留。
///
/// 改动的文件 `snapshot` 置 NULL（约束 6）——直到本轮上行提交点才回填；
/// 未改动的文件保留旧快照，于是“改正文”只需上传 `note.md`。
/// 返回 `(文件表体积和, 目录摘要, 新文件表)`。
fn apply_file_changes(
    conn: &Connection,
    guid: &str,
    dir: &Path,
    changed: &[&str],
    removed: &[&str],
) -> Result<(i64, String, Vec<manifest::NoteFile>), String> {
    let mut map: std::collections::BTreeMap<String, manifest::NoteFile> = manifest::load_note_files_one(conn, guid)?
        .into_iter()
        .map(|f| (f.rel_path.clone(), f))
        .collect();
    for rel in removed {
        map.remove(&manifest::nfc(rel));
    }
    for rel in changed {
        let rel = manifest::nfc(rel);
        let p = dir.join(&rel);
        let meta = std::fs::symlink_metadata(&p)
            .map_err(|e| format!("文件写入后不可读 {rel}: {e}"))?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Err(format!(
                "{}: {rel} 不是普通文件",
                manifest::ERR_NOTE_FILE_SET_INVALID
            ));
        }
        let md5 = manifest::md5_file(&p)?;
        map.insert(rel.clone(), manifest::NoteFile::new(&rel, meta.len() as i64, &md5));
    }
    let files: Vec<manifest::NoteFile> = map.into_values().collect();
    manifest::validate_note_files(&files)?;
    let digest = manifest::note_digest(&files);
    let size: i64 = files.iter().map(|f| f.size).sum();
    manifest::replace_note_files(conn, guid, &files)?;
    Ok((size, digest, files))
}

/// 把文件表的 stat 写入本机缓存（失败无副作用，§9.2）
fn refresh_stat_cache(library_dir: &Path, guid: &str, dir: &Path, files: &[manifest::NoteFile]) {
    let Some(db) = crate::local_state::open_opt(library_dir) else {
        return;
    };
    for f in files {
        let Ok(meta) = std::fs::symlink_metadata(dir.join(&f.rel_path)) else { continue };
        let _ = crate::local_state::put_file_stat(
            &db,
            guid,
            &f.rel_path,
            &crate::local_state::StatEntry {
                size: meta.len() as i64,
                mtime_ns: crate::local_state::mtime_ns(&meta),
                md5: f.md5.clone(),
            },
        );
    }
}

// ---- `rescan`（§9.3/§9.4：两级变更检测） ----

/// `rescan` 报告（CLI/GUI 共用）
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct RescanReport {
    /// 参与扫描的篇数
    pub notes: usize,
    /// 文件表或摘要发生变化、已置 `dirty_data=1` 的篇数
    pub notes_changed: usize,
    /// 重算 md5 的文件数（预筛命中则**不计**）
    pub files_hashed: usize,
    /// 命中 stat 缓存、**未读盘**的文件数（§12.1）
    pub stat_cache_hits: usize,
    pub files_added: usize,
    pub files_changed: usize,
    pub files_removed: usize,
    /// 体积/mtime 变了但内容没变 ⇒ 只刷缓存、不置脏
    pub files_touched: usize,
    /// 清单有行但目录不在（未下载/被外部移走）
    pub missing_dirs: usize,
    pub warnings: Vec<String>,
}

/// 扫描目录树得到 `(rel_path, size, mtime_ns, 绝对路径)`，**不读内容**。
///
/// 与 [`manifest::scan_note_dir`] 同一过滤口径（忽略项、不跟随符号链接），
/// 区别只在：这里**不哈希** —— 预筛层（§9.4）先看 stat，可疑才读。
fn walk_disk_stats(dir: &Path) -> Result<Vec<(String, i64, i64, PathBuf)>, String> {
    let mut out = Vec::new();
    let mut stack: Vec<(PathBuf, String)> = vec![(dir.to_path_buf(), String::new())];
    while let Some((cur, prefix)) = stack.pop() {
        let entries = std::fs::read_dir(&cur)
            .map_err(|e| format!("读取目录失败 {}: {e}", cur.display()))?;
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if manifest::is_ignored_name(&name) {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let rel = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if ft.is_dir() {
                stack.push((e.path(), rel));
            } else if ft.is_file() {
                let Ok(meta) = e.metadata() else { continue };
                out.push((
                    manifest::nfc(&rel),
                    meta.len() as i64,
                    crate::local_state::mtime_ns(&meta),
                    e.path(),
                ));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// **本机扫描**（`docs/云存储同步设计2.md` §9.3/§9.4）：发现磁盘与文件表的差异。
///
/// 判据（只用于本机扫描，**不进同步判据**，I10）：
/// 1. 先看 `file_stat` 缓存（`size` + `mtime_ns`）——命中且非 racy ⇒ **零读取**信任缓存 md5；
/// 2. 可疑才重算 md5；md5 与文件行相同 ⇒ 只刷缓存，**不置脏**；
/// 3. 内容真变 / 新文件 / 文件消失 ⇒ 重建文件表、算摘要、`dirty_data=1`（之后走正常提交）。
///
/// `deep = true` 忽略缓存逐文件哈希（对应 `verify-library --deep` 的彻底档）。
/// 只改本端清单与缓存，**不碰云端**；也不改 `exported_path / title / created`。
pub fn rescan(
    library_dir: &Path,
    index_db: Option<&Path>,
    guid_filter: Option<&str>,
    deep: bool,
) -> Result<RescanReport, String> {
    let _guard = acquire_write_lock(library_dir)?;
    let conn = open_manifest_rw(library_dir)?;
    let notes = manifest::load_notes(&conn)?;
    let db = crate::local_state::open_opt(library_dir);
    let mut rep = RescanReport::default();
    let mut changed_guids: Vec<String> = Vec::new();

    let mut guids: Vec<String> = notes.keys().cloned().collect();
    guids.sort();
    for guid in guids {
        if let Some(f) = guid_filter {
            if f.trim_matches(['{', '}']) != guid {
                continue;
            }
        }
        let Some(note) = notes.get(&guid) else { continue };
        rep.notes += 1;
        if is_unsafe_rel_path(&note.exported_path) {
            rep.warnings.push(format!(
                "{}: {} 落点不安全，已跳过",
                guid,
                manifest::ERR_PATH_UNSAFE
            ));
            continue;
        }
        let dir = library_dir.join(&note.exported_path);
        if !dir.is_dir() {
            rep.missing_dirs += 1;
            continue;
        }
        let rows = manifest::load_note_files_one(&conn, &guid)?;
        let row_map: HashMap<String, manifest::NoteFile> =
            rows.into_iter().map(|f| (f.rel_path.clone(), f)).collect();
        let disk = walk_disk_stats(&dir)?;
        let mut files: Vec<manifest::NoteFile> = Vec::with_capacity(disk.len());
        let mut seen: HashSet<String> = HashSet::new();
        let mut changed = false;
        for (rel, size, mtime, abs) in &disk {
            seen.insert(rel.clone());
            let row = row_map.get(rel);
            // ① 预筛：缓存可信则零读取；否则重算 md5
            let mut hashed = None;
            let mut trust: Option<String> = None;
            if !deep {
                let cached = db
                    .as_ref()
                    .and_then(|d| crate::local_state::get_file_stat(d, &guid, rel));
                if let crate::local_state::StatCheck::Trusted(m) = crate::local_state::check(
                    abs,
                    cached.as_ref(),
                    row.map(|r| r.md5.as_str()).unwrap_or(""),
                ) {
                    trust = Some(m);
                    rep.stat_cache_hits += 1;
                }
            }
            if trust.is_none() {
                hashed = Some(manifest::md5_file(abs)?);
                rep.files_hashed += 1;
            }
            let md5 = trust.clone().or(hashed).unwrap_or_default();

            match row {
                None => {
                    // 未跟踪文件（外部新增）⇒ 入表并置脏（snapshot=NULL）
                    files.push(manifest::NoteFile::new(rel, *size, &md5));
                    changed = true;
                    rep.files_added += 1;
                }
                Some(r) if r.md5 != md5 => {
                    files.push(manifest::NoteFile {
                        snapshot: None, // 内容变了 ⇒ 旧快照不再代表当前内容
                        rel_path: rel.clone(),
                        size: *size,
                        md5: md5.clone(),
                        is_body: r.is_body,
                    });
                    changed = true;
                    rep.files_changed += 1;
                }
                Some(r) => {
                    if r.size != *size {
                        // 同 md5 不同体积（理论上不可能）⇒ 以磁盘为准入表
                        files.push(manifest::NoteFile {
                            size: *size,
                            ..r.clone()
                        });
                        changed = true;
                        rep.files_changed += 1;
                    } else {
                        // 体积同、mtime 变了但内容没变 ⇒ 只刷缓存（不置脏）
                        if trust.is_none() {
                            rep.files_touched += 1;
                        }
                        files.push(r.clone());
                    }
                }
            }
            // ② 缓存总是回写（内容 md5 已确认）
            if let Some(db) = &db {
                let _ = crate::local_state::put_file_stat(
                    db,
                    &guid,
                    rel,
                    &crate::local_state::StatEntry {
                        size: *size,
                        mtime_ns: *mtime,
                        md5: md5.clone(),
                    },
                );
            }
        }
        // 文件表有、磁盘无 ⇒ 移除行并置脏
        for (rel, _) in row_map.iter().filter(|(rel, _)| !seen.contains(*rel)) {
            changed = true;
            rep.files_removed += 1;
            if let Some(db) = &db {
                let _ = crate::local_state::drop_file_stat(db, &guid, rel);
            }
        }
        if !changed {
            continue;
        }
        // 正文缺失的篇不能入表（不变量：is_body=1 恰好一行）——报错但不破坏清单
        if let Err(e) = manifest::validate_note_files(&files) {
            rep.warnings.push(format!("{}: {e}（未写入清单）", note.exported_path));
            continue;
        }
        let size: i64 = files.iter().map(|f| f.size).sum();
        let digest = manifest::note_digest(&files);
        {
            let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
            manifest::replace_note_files(&tx, &guid, &files)?;
            tx.execute(
                "UPDATE note SET exported_size=?2, exported_md5=?3 WHERE guid=?1",
                rusqlite::params![guid, size, digest],
            )
            .map_err(|e| e.to_string())?;
            // 只置**内容脏**：路径/元信息没变，故 dirty_info 不动（§9.3）
            manifest::mark_note_dirty(&tx, &guid, false, true)?;
            tx.commit().map_err(|e| e.to_string())?;
        }
        rep.notes_changed += 1;
        changed_guids.push(guid);
    }

    if rep.notes > 0 {
        // §12.2：两级检测固定措辞（诊断 mtime 预筛效果）
        crate::util::append_sync_log(&format!(
            "扫描：stat 命中 {}，重算哈希 {}",
            rep.stat_cache_hits, rep.files_hashed
        ));
    }
    // 变过的篇刷派生索引（失败只告警）
    if let Some(idx) = index_db {
        for guid in &changed_guids {
            let (_, w) = refresh_one_index(library_dir, idx, guid);
            rep.warnings.extend(w);
        }
    }
    Ok(rep)
}

/// 同目录临时文件名（确定性，不用 pid：同篇重写时自动清掉上次崩溃的残留）
fn tmp_path_of(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(".tmp");
    PathBuf::from(s)
}

/// **zip 原子重写器**（T1，§4.2 / R11）。
///
/// 语义：只替换 `replacements` 里列出的条目，**其余条目整包搬运**。
/// - 搬运走 [`zip::ZipWriter::raw_copy_file`]：不解压、不重压 → 压缩方式、条目顺序、
///   压缩后的字节原样保留（`index_files/` / `attachments/` 一个都不会少，R11 硬约束）；
/// - 待替换条目必须**原本就存在**（`replacements` 命中数不等即失败），不会静默新建条目；
/// - 目标文件**绝不原地截断写**：先写同目录 `{name}.zip.tmp` → flush → `sync_all`（fsync）
///   → 同目录 `rename` 原子覆盖；失败路径删 tmp，**原 zip 始终完好**。
///
/// 返回重写后的字节数。
pub fn rewrite_note_zip(path: &Path, replacements: &[(String, Vec<u8>)]) -> Result<u64, String> {
    rewrite_note_zip_with(path, replacements, &[], false)
}

/// **zip 原子追加器**：在不动任何既有条目的前提下**新增**条目（M4 图片插入用）。
/// 同名条目已存在 → `ENTRY_EXISTS`（追加永不覆盖 —— 覆盖要走 `rewrite_note_zip`）。
/// 原子性纪律与 [`rewrite_note_zip`] 完全同源（tmp → fsync → rename，失败删 tmp）。
pub fn append_note_zip(path: &Path, additions: &[(String, Vec<u8>)]) -> Result<u64, String> {
    rewrite_note_zip_with(path, &[], additions, false)
}

/// `abort_before_rename` 仅测试用（T9 崩溃注入）：模拟"tmp 已写完、rename 之前进程死掉"，
/// 此时 tmp 留在磁盘上（真实 abort 不会清理）、原 zip 未被触碰。
fn rewrite_note_zip_with(
    path: &Path,
    replacements: &[(String, Vec<u8>)],
    additions: &[(String, Vec<u8>)],
    abort_before_rename: bool,
) -> Result<u64, String> {
    if !path.is_file() {
        return Err(format!("NOTE_PACKAGE_MISSING: {}", path.display()));
    }
    let tmp = tmp_path_of(path);
    let _ = std::fs::remove_file(&tmp);
    let result = (|| -> Result<u64, String> {
        let src = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let mut ar = zip::ZipArchive::new(src).map_err(|e| format!("打开 zip 失败: {e}"))?;
        let out = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut zw = zip::ZipWriter::new(out);
        let mut replaced = 0usize;
        for i in 0..ar.len() {
            let entry = ar.by_index(i).map_err(|e| format!("读 zip 条目 {i} 失败: {e}"))?;
            let name = entry.name().to_string();
            if additions.iter().any(|(n, _)| n == &name) {
                return Err(format!("ENTRY_EXISTS: zip 内已有同名条目 {name}（追加不覆盖）"));
            }
            match replacements.iter().find(|(n, _)| n == &name) {
                Some((_, bytes)) => {
                    let opt = zip::write::SimpleFileOptions::default()
                        .compression_method(entry.compression());
                    zw.start_file(name.clone(), opt).map_err(|e| e.to_string())?;
                    zw.write_all(bytes).map_err(|e| e.to_string())?;
                    replaced += 1;
                }
                None => {
                    zw.raw_copy_file(entry)
                        .map_err(|e| format!("搬运条目 {name} 失败: {e}"))?;
                }
            }
        }
        if replaced != replacements.len() {
            return Err(format!(
                "ENTRY_NOT_FOUND: zip 内缺少待替换条目（命中 {replaced}/{}）",
                replacements.len()
            ));
        }
        for (name, bytes) in additions {
            let opt = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zw.start_file(name.clone(), opt).map_err(|e| e.to_string())?;
            zw.write_all(bytes).map_err(|e| e.to_string())?;
        }
        let mut out = zw.finish().map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
        out.sync_all().map_err(|e| e.to_string())?;
        drop(out);
        // Windows 上必须先释放源句柄才能 rename 覆盖
        drop(ar);
        let new_size = std::fs::metadata(&tmp).map_err(|e| e.to_string())?.len();
        if abort_before_rename {
            return Err("ABORT_BEFORE_RENAME: 崩溃注入（原 zip 未动）".into());
        }
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
        Ok(new_size)
    })();
    if result.is_err() && !abort_before_rename {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// 读 zip 内某条目的原始字节（不存在 → `None`）
///
/// v7 起库内不再有 zip（一篇 = 一个目录），本函数只剩**旧版测试**在用，故允许 dead_code。
#[allow(dead_code)]
fn read_zip_entry(path: &Path, name: &str) -> Result<Option<Vec<u8>>, String> {
    let f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut ar = zip::ZipArchive::new(f).map_err(|e| e.to_string())?;
    // 注意：here 必须先把结果落到局部变量，否则 ZipFile 借用会活过 `ar` 的作用域
    let out = match ar.by_name(name) {
        Ok(mut e) => {
            let mut b = Vec::new();
            e.read_to_end(&mut b).map_err(|e| e.to_string())?;
            Ok(Some(b))
        }
        Err(zip::result::ZipError::FileNotFound) => Ok(None),
        Err(e) => Err(e.to_string()),
    };
    out
}

// ---- 落盘前校验（R12）与路径预排 ----

/// 保存前的正文校验（R12）：**不通过就拒绝保存，绝不写坏库**。
///
/// 与 §15.7 R12 的差别（有意为之）：R12 建议直接复用 `verify::html_purity_check`，
/// 但该检查把 `<script>` 也算违规 —— 那是**导出物**的口径；库内正文里
/// 实测约 1% 的真实笔记含 `<script>`（合法内容），照搬会把合法保存判死。
/// 故此处只把"必然有害"的两条设为硬拒，其余降格为警告：
/// - 硬拒 `EMPTY_HTML`：正文全空白（防手滑清空笔记）；
/// - 硬拒 `HTML_HOST_REF`：含 `wiznote://` 宿主协议引用 —— 那是本软件的注入痕迹，
///   留在库内会让「导出 / 巡检」的纯度检查永远失败；
/// - 警告 `extract_text` 抽不出文本（纯图片/附件笔记合法）、`<script>` 数量。
///
/// v7 起正文只有 Markdown（判据见 [`validate_note_md`]），本函数保留作历史对照。
#[allow(dead_code)]
fn validate_note_html(html: &str) -> Result<Vec<String>, String> {
    if html.trim().is_empty() {
        return Err("EMPTY_HTML: 正文为空，已拒绝保存（避免清空笔记正文）".into());
    }
    if html.contains("wiznote://") {
        return Err(
            "HTML_HOST_REF: 正文含 wiznote:// 宿主引用（本软件注入痕迹），会污染导出与巡检，请删除后再保存"
                .into(),
        );
    }
    let mut w = Vec::new();
    let scripts = regex::Regex::new(r"(?i)<script")
        .map(|re| re.find_iter(html).count())
        .unwrap_or(0);
    if scripts > 0 {
        w.push(format!("正文含 <script> {scripts} 处（合法内容，将随导出/巡检一并保留）"));
    }
    if crate::extract::extract_text(html).trim().is_empty() {
        w.push("正文抽不出文本（可能是纯图片/附件笔记）".into());
    }
    Ok(w)
}

/// 保存 md 正文前的校验（M3/§20.3）：与 [`validate_note_html`] **同口径、换检材** ——
/// 两条硬拒（空正文 / 宿主协议引用）的判据与后果都一致，只是检的是 Markdown 文本。
///
/// 「抽不出文本」这一档改成先 [`crate::md::md_to_html`] 再抽 —— md 的可见文本要经过
/// 渲染才成立（`# 标题` 里没有 HTML 标签，直接对 md 跑 HTML 抽取也会得到文本，
/// 但对 `> 引用` / 表格这类前缀语法会更准；且这正是阅读态看到的文本）。
fn validate_note_md(md: &str) -> Result<Vec<String>, String> {
    if md.trim().is_empty() {
        return Err("EMPTY_MD: 正文为空，已拒绝保存（避免清空笔记正文）".into());
    }
    if md.contains("wiznote://") {
        return Err(
            "MD_HOST_REF: 正文含 wiznote:// 宿主引用（本软件注入痕迹），会污染导出与巡检，请删除后再保存"
                .into(),
        );
    }
    let mut w = Vec::new();
    // md 里的原始 HTML 会**原样穿过** pulldown-cmark 进入阅读态（CSP 仍会挡脚本），
    // 故与 HTML 口径一样只警告、不拒。
    let scripts = regex::Regex::new(r"(?i)<script")
        .map(|re| re.find_iter(md).count())
        .unwrap_or(0);
    if scripts > 0 {
        w.push(format!("正文含 <script> {scripts} 处（合法内容，将随导出/巡检一并保留）"));
    }
    if crate::extract::extract_text(&crate::md::md_to_html(md))
        .trim()
        .is_empty()
    {
        w.push("正文抽不出文本（可能是纯图片/附件笔记）".into());
    }
    Ok(w)
}

fn norm_title(title: &str) -> Result<String, String> {
    let t = title.trim();
    if t.is_empty() {
        return Err("EMPTY_TITLE: 标题不能为空".into());
    }
    Ok(t.to_string())
}

/// location 归一为为知形态 `/{a}/{b}/`（库根为 `/`），并拒绝 `.` / `..` 路径段
fn norm_location(location: &str) -> Result<String, String> {
    let t = location.trim().trim_matches('/');
    if t.is_empty() {
        return Ok("/".into());
    }
    for seg in t.split('/') {
        if seg == "." || seg == ".." {
            return Err(format!("PATH_UNSAFE: location 含非法路径段 `{seg}`"));
        }
    }
    Ok(format!("/{t}/"))
}

/// 目标落地路径预排（v7：一篇 = 一个目录，§11.4）：
/// 目录 = location 逐段净化；目录名 = `净化标题`，同目录撞名（含**普通目录**与其它笔记目录）
/// 由 [`crate::extract::export_name`] 追加 guid 前 8 位。
fn plan_note_path(
    conn: &Connection,
    library_dir: &Path,
    guid: &str,
    title: &str,
    location: &str,
) -> Result<String, String> {
    let dir_rel = crate::extract::sanitize_location(location)
        .trim_matches('/')
        .to_string();
    let mut st = conn
        .prepare("SELECT guid, exported_path FROM note")
        .map_err(|e| e.to_string())?;
    let rows: Vec<(String, String)> = st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?
        .flatten()
        .collect();
    drop(st);
    // 同目录其它篇目已占用的名字（同为目录，名字直接互斥）
    let mut used: HashSet<String> = HashSet::new();
    let mut own: Option<String> = None;
    for (g, p) in &rows {
        if g == guid {
            own = Some(p.clone());
            continue;
        }
        let pb = Path::new(p);
        let pdir = pb
            .parent()
            .map(|d| d.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        if pdir != dir_rel {
            continue;
        }
        if let Some(fname) = pb.file_name() {
            used.insert(fname.to_string_lossy().to_string());
        }
    }
    // 普通目录也占名（§4.2 第 6 条）；扫磁盘而非依靠索引，索引可能缺行
    let parent_abs = if dir_rel.is_empty() {
        library_dir.to_path_buf()
    } else {
        library_dir.join(&dir_rel)
    };
    if let Ok(entries) = std::fs::read_dir(&parent_abs) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('_') || name.starts_with('.') {
                continue;
            }
            let rel = if dir_rel.is_empty() {
                name.clone()
            } else {
                format!("{dir_rel}/{name}")
            };
            // 自己的旧目录不算占用（允许原地改名/同名）
            if own.as_deref() == Some(rel.as_str()) {
                continue;
            }
            if e.path().is_dir() {
                used.insert(name);
            }
        }
    }
    let base = crate::extract::export_name(title, guid, &mut used);
    Ok(if dir_rel.is_empty() {
        base
    } else {
        format!("{dir_rel}/{base}")
    })
}

fn file_mtime_utc(path: &Path) -> String {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map(manifest::format_utc)
        .unwrap_or_else(|_| manifest::format_utc(SystemTime::now()))
}

/// 移动/删除后清理空目录（best-effort，失败即停：非空目录不会被动到）
pub(crate) fn prune_empty_dirs(from: Option<&Path>, stop: &Path) {
    let mut cur = from.map(|p| p.to_path_buf());
    while let Some(d) = cur {
        if d == *stop || !d.starts_with(stop) || !d.is_dir() {
            break;
        }
        if std::fs::remove_dir(&d).is_err() {
            break;
        }
        cur = d.parent().map(|p| p.to_path_buf());
    }
}

/// 回收站落点（**唯一定名口径**，v7 目录形态）：`{库根}/_trash/{今天}/{exported_path}`。
///
/// **保留原相对路径**是有意的：两个不同目录下同名的笔记不会在回收站里互相撞名，
/// 恢复时也用墓碑的 `trash_rel` 精确定位。
/// 同日同路径已存在（删→恢复→再删）→ 叶子追加 `_{guid8}`，**绝不覆盖**。
///
/// 为何必须是 `pub`：`delete_note`（库内删除）与 `sync_down`（远端删了这篇）
/// 往**同一个**回收站里放东西，定名各写一套就会互相覆盖。
pub fn trash_dest(
    library_dir: &Path,
    exported_path: &str,
    guid: &str,
) -> Result<(PathBuf, bool), String> {
    let rel = exported_path.trim_matches('/');
    let date_dir = library_dir.join("_trash").join(crate::sync::today_utc());
    let mut dest = date_dir.join(if rel.is_empty() {
        guid.to_string()
    } else {
        rel.to_string()
    });
    let mut renamed = false;
    if dest.exists() {
        let parent = dest.parent().unwrap_or(&date_dir).to_path_buf();
        let name = dest
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
            .unwrap_or_else(|| guid.to_string());
        let g8: String = guid.chars().take(8).collect();
        let mut i = 1;
        loop {
            let cand = if i == 1 {
                format!("{name}_{g8}")
            } else {
                format!("{name}_{g8}_{i}")
            };
            dest = parent.join(&cand);
            if !dest.exists() {
                break;
            }
            i += 1;
        }
        renamed = true;
    }
    std::fs::create_dir_all(dest.parent().unwrap_or(&date_dir)).map_err(|e| e.to_string())?;
    Ok((dest, renamed))
}

/// 写后单篇索引增量（T4/§4.5 第 4 环）。
/// 自建一个只读清单解析器（读的是刚提交的新路径），失败**不改变写结果**，
/// 只回 `index_updated=false` + 警告，由启动自检/「重建索引」兜底。
fn refresh_one_index(library_dir: &Path, index_db: &Path, guid: &str) -> (bool, Vec<String>) {
    if !index_db.is_file() {
        return (false, vec![format!("派生索引不存在（{}），请重建索引", index_db.display())]);
    }
    let resolver = match LibraryResolver::new(library_dir.to_path_buf()) {
        Ok(r) => std::sync::Arc::new(r),
        Err(e) => return (false, vec![format!("索引增量跳过（解析器构建失败）: {e}")]),
    };
    match crate::indexer::update_library_note_index(library_dir, resolver, index_db, guid) {
        Ok(w) => (true, w),
        Err(e) => (false, vec![format!("索引增量失败（需重建索引）: {e}")]),
    }
}

// ---- 四个写操作（§4.3） ----

/// 包内正文形态（**写路径专用**）：v7 库内恒为 [`BodyFormat::Md`]（正文条目恒 `note.md`，§3.2）。
///
/// 保留这个函数是为了给调用方一个「显式失败」而不是静默按错形态写：
/// 旧 `save_note_html` 入口在 v7 库上拿不到 `index.html` 语义，必须报错而不是猜测。
#[allow(dead_code)]
fn package_body_format(dir: &Path) -> Result<crate::zipserve::BodyFormat, String> {
    if dir.join(manifest::NOTE_BODY).is_file() {
        Ok(crate::zipserve::BodyFormat::Md)
    } else {
        Err(format!(
            "NOTE_BODY_MISSING: 笔记目录内无 {}（v7 不猜 index.html）",
            manifest::NOTE_BODY
        ))
    }
}

/// 编辑正文的**公共实现**（T2/§4.3/§9.1）：校验 → 原子写 `note.md` → 文件表 + 清单事务 →
/// 单篇索引增量。v7 库内正文**恒为 `note.md`**，不存在形态分支（§3.2 约束 2）。
///
/// `forced` 只用于把旧入口（`save_note_html`）的错误暴露成明确错误：库内没有 HTML 正文，
/// 传入 `Some(Html)` 一律报 `NOTE_BODY_FORMAT`，不静默改写成 md。
fn write_note_body(
    library_dir: &Path,
    index_db: &Path,
    guid: &str,
    forced: Option<crate::zipserve::BodyFormat>,
    text: &str,
) -> Result<NoteWriteReport, String> {
    use crate::zipserve::BodyFormat;
    // 输入容忍：CLI/编辑器可能把 BOM 当正文首字符带进来（读路径本就剥 BOM）→ 先剔一遍。
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if forced == Some(BodyFormat::Html) {
        return Err(
            "NOTE_BODY_FORMAT: v7 库内正文恒为 note.md（markdown），不再接受 HTML 正文".into(),
        );
    }
    let guid = norm_guid(guid)?;
    let _guard = acquire_write_lock(library_dir)?;
    let conn = open_manifest_rw(library_dir)?;
    let row = load_note_row(&conn, &guid)?;
    let dir = note_dir_of(library_dir, &row)?;
    if !dir.join(manifest::NOTE_BODY).is_file() {
        return Err(format!(
            "NOTE_BODY_MISSING: {} 内无 {}（写路径只改已有正文）",
            row.exported_path,
            manifest::NOTE_BODY
        ));
    }
    let mut warnings = validate_note_md(text)?;

    // ① 落盘（同目录 `*.tmp` → fsync → rename）—— md 恒 UTF-8 无 BOM
    manifest::write_file_atomic(&dir.join(manifest::NOTE_BODY), text.as_bytes())?;
    // ② 文件表：只重算 note.md，其余行（含 snapshot）原样保留
    let (size, md5, files) = apply_file_changes(&conn, &guid, &dir, &[manifest::NOTE_BODY], &[])?;
    let patch = NoteRowPatch {
        title: row.title.clone(),
        location: row.location.clone(),
        exported_path: row.exported_path.clone(),
        exported_size: size,
        exported_md5: md5.clone(),
        exported_at: file_mtime_utc(&dir.join(manifest::NOTE_BODY)),
    };
    let c = commit_note_write(&conn, &guid, &patch, Some(&files))?;
    // 我们自己刚写过这篇 ⇒ 摘掉对象存储的指纹缓存条目（防同秒同长度改写的陈旧窗口）
    crate::objstore::local::invalidate_note(library_dir, &guid);
    refresh_stat_cache(library_dir, &guid, &dir, &files);
    warnings.extend(manifest::check_invariants(&conn, library_dir)?);
    let (index_updated, iw) = refresh_one_index(library_dir, index_db, &guid);
    warnings.extend(iw);

    Ok(NoteWriteReport {
        op: OP_SAVE_MD.into(),
        guid,
        title: patch.title,
        exported_path: patch.exported_path,
        exported_size: size,
        exported_md5: md5,
        data_modified: c.data_modified,
        revision: c.row_revision,
        manifest_revision: c.manifest_revision,
        index_updated,
        warnings,
    })
}

/// 编辑正文（**按包内形态自动分派**，§4.3/§20.8/M3）：
/// md 包写 `note.md`（Markdown），为知原生包写 `index.html`（HTML）。
///
/// UI「编辑正文」与 CLI `save-note` 走这条 —— 编辑器拿到的源码形态与包内形态一致
/// （见 [`crate::zipserve::ZipService::read_note_body`]），故**调用方不必知道库是哪一种**；
/// 形态由**包内条目**决定（不是清单 `export_mode`），与读侧同一判据。
pub fn save_note_body(
    library_dir: &Path,
    index_db: &Path,
    guid: &str,
    text: &str,
) -> Result<NoteWriteReport, String> {
    write_note_body(library_dir, index_db, guid, None, text)
}

/// 编辑正文（§4.3，为知原生包）：只替换 zip 内 `index.html`，其余条目整包搬运（D0 无损）。
/// `html` 为完整 HTML 文本（读取路径 `read_index_html` 剥 BOM 后的形态，写回时按原编码补回 BOM）。
pub fn save_note_html(
    library_dir: &Path,
    index_db: &Path,
    guid: &str,
    html: &str,
) -> Result<NoteWriteReport, String> {
    write_note_body(
        library_dir,
        index_db,
        guid,
        Some(crate::zipserve::BodyFormat::Html),
        html,
    )
}

/// 编辑正文（§20.3/M3，md 包）：只替换 zip 内 `note.md`，其余条目（`index_files/` 等）
/// 整包搬运 —— 附件在包内，故改名/移动/删除都不必额外处理（与 `save_note_html` 同构）。
/// `md` 为 Markdown 文本（读路径 `read_note_body` 剥 BOM 后的形态）。
pub fn save_note_md(
    library_dir: &Path,
    index_db: &Path,
    guid: &str,
    md: &str,
) -> Result<NoteWriteReport, String> {
    write_note_body(
        library_dir,
        index_db,
        guid,
        Some(crate::zipserve::BodyFormat::Md),
        md,
    )
}

// ---- 病例结构化数据（`case.json`，与 `note.md` 同级） ----

/// 病例结构化数据文件名。
///
/// **与 `note.md` 同级、同属该篇**：登记进清单 `note_file`，因此
/// ① 新引擎读侧扫磁盘会把它纳入规范树、② 旧引擎按 `note_file` 枚举也会上行、
/// ③ 单篇 zip 导出会带走它（`list_entries` 枚举整个目录）。
/// **不进 FTS** —— 索引只读 `note.md`（[`crate::indexer`] 的 `note_body_text`）。
pub const CASE_FILE: &str = "case.json";

/// 写操作类型标识：写病例结构化数据
pub const OP_SAVE_CASE: &str = "save-case";

/// `case.json` 体积上限。表单序列化产物正常几 KB，这个上限只为挡住误传的大文件。
pub const CASE_MAX_BYTES: usize = 4 * 1024 * 1024;

/// sidecar JSON（`case.json` / `appointment.json`）的共享写核。
///
/// 与 [`write_note_body`] **同守三律、同一登记口径**，`filename` / `op` 由调用方给出：
/// - 只重算该文件这一行文件表：`apply_file_changes` 会保留其余行的 `snapshot`
///   列（版本历史链）。**不可**用 `scan_note_dir` + `replace_note_files` 整体重写 ——
///   那是 DELETE 全删再插，`scan_note_dir` 的 `snapshot` 恒为 `None`，历史会被清空，
///   且不更新 note 行时 `check_invariants` 立刻报「目录摘要不符／文件表体积和不符」。
/// - **不改 `note.md`**：正文是「可再生的视图」，由前端另行生成后走
///   [`save_note_body`]。表单保存只写结构化数据 ⇒ 两个写入口不会互相覆盖。
///
/// `json` 必须是**合法 JSON 文本**（写前 `serde_json` 解析一次）：库内不留半截/坏行，
/// 读侧才能用"解析成功"当判据。
/// 写前校验（体积上限 + 必须是合法 JSON）。返回**去首尾空白后**的文本。
///
/// 为什么必须先 `serde_json` 解析一次：库内不留半截/坏行，读侧才能用「解析成功」当判据。
/// `case.json` / `appointment.json` 同纪律，错误码用各自前缀区分
/// （`EMPTY_CASE` / `EMPTY_APPT` / `*_TOO_LARGE` / `*_JSON_INVALID`）。
fn check_sidecar_json<'a>(json: &'a str, max_bytes: usize, prefix: &str) -> Result<&'a str, String> {
    let json = json.trim();
    if json.is_empty() {
        return Err(format!("EMPTY_{prefix}: 结构化数据为空，已拒绝保存（避免清空结构化数据）"));
    }
    if json.len() > max_bytes {
        return Err(format!(
            "{prefix}_TOO_LARGE: 结构化数据 {} B 超过上限 {max_bytes} B",
            json.len()
        ));
    }
    serde_json::from_str::<serde_json::Value>(json)
        .map_err(|e| format!("{prefix}_JSON_INVALID: 结构化数据不是合法 JSON（{e}）"))?;
    Ok(json)
}

/// `case.json` 的写前校验（保持既有错误码不变，委托给 [`check_sidecar_json`]）。
fn check_case_json(json: &str) -> Result<&str, String> {
    check_sidecar_json(json, CASE_MAX_BYTES, "CASE")
}

/// sidecar JSON 的共享写核：落盘 + 文件表 + 清单事务 + 统计缓存 + 自检 + 派生索引，
/// 全部只跑一遍。`filename` / `op` / `max_bytes` / 错误码前缀由调用方给出。
fn write_sidecar_json(
    library_dir: &Path,
    index_db: &Path,
    guid: &str,
    filename: &str,
    op: &str,
    json: &str,
    max_bytes: usize,
    prefix: &str,
) -> Result<NoteWriteReport, String> {
    let json = check_sidecar_json(json, max_bytes, prefix)?;

    let guid = norm_guid(guid)?;
    let _guard = acquire_write_lock(library_dir)?;
    let conn = open_manifest_rw(library_dir)?;
    let row = load_note_row(&conn, &guid)?;
    let dir = note_dir_of(library_dir, &row)?;
    if !dir.is_dir() {
        return Err(format!(
            "NOTE_DIR_MISSING: {} 不在本机（按需下载模式下先打开该篇）",
            row.exported_path
        ));
    }
    if !dir.join(manifest::NOTE_BODY).is_file() {
        return Err(format!(
            "NOTE_BODY_MISSING: {} 内无 {}（写路径只改已有笔记）",
            row.exported_path,
            manifest::NOTE_BODY
        ));
    }

    // ① 落盘（同目录 `*.tmp` → fsync → rename）
    manifest::write_file_atomic(&dir.join(filename), json.as_bytes())?;
    // ② 文件表：只重算这一行，其余行（含 snapshot）原样保留
    let (size, md5, files) = apply_file_changes(&conn, &guid, &dir, &[filename], &[])?;
    // ③ 清单行同事务：exported_size/md5 + dirty 闩 + revision+1 都在 commit 里
    let patch = NoteRowPatch {
        title: row.title.clone(),
        location: row.location.clone(),
        exported_path: row.exported_path.clone(),
        exported_size: size,
        exported_md5: md5.clone(),
        // 「导出时刻」跟随正文，与 write_note_body 同口径
        exported_at: file_mtime_utc(&dir.join(manifest::NOTE_BODY)),
    };
    let c = commit_note_write(&conn, &guid, &patch, Some(&files))?;
    // 我们自己刚写过这篇 ⇒ 摘掉对象存储的指纹缓存条目（防同秒同长度改写的陈旧窗口）
    crate::objstore::local::invalidate_note(library_dir, &guid);
    refresh_stat_cache(library_dir, &guid, &dir, &files);
    let mut warnings = manifest::check_invariants(&conn, library_dir)?;

    // ④ 派生索引：正文未变 ⇒ 重抽是幂等的（sidecar JSON 不参与 FTS）
    let (index_updated, iw) = refresh_one_index(library_dir, index_db, &guid);
    warnings.extend(iw);

    Ok(NoteWriteReport {
        op: op.into(),
        guid,
        title: patch.title,
        exported_path: patch.exported_path,
        exported_size: size,
        exported_md5: md5,
        data_modified: c.data_modified,
        revision: c.row_revision,
        manifest_revision: c.manifest_revision,
        index_updated,
        warnings,
    })
}

/// 写病例结构化数据（`case.json`）。语义与登记口径见 [`write_sidecar_json`]。
pub fn write_case_data(
    library_dir: &Path,
    index_db: &Path,
    guid: &str,
    json: &str,
) -> Result<NoteWriteReport, String> {
    write_sidecar_json(library_dir, index_db, guid, CASE_FILE, OP_SAVE_CASE, json, CASE_MAX_BYTES, "CASE")
}

// ---- 预约结构化数据（`appointment.json`，与 `note.md` 同级） ----

/// 预约结构化数据文件名。与 [`CASE_FILE`] 同口径：登记进清单 `note_file`、
/// 随包上行/导出、**不进 FTS**。
pub const APPOINTMENT_FILE: &str = "appointment.json";

/// 写操作类型标识：写预约结构化数据
pub const OP_SAVE_APPOINTMENT: &str = "save-appointment";

/// `appointment.json` 体积上限：预约记录就是几个字段，256 KB 已远超正常形态。
pub const APPT_MAX_BYTES: usize = 256 * 1024;

/// 写预约结构化数据（`appointment.json`）。与 [`write_case_data`] 同一条写链
/// （[`write_sidecar_json`]），只是文件名 / 操作标识 / 上限 / 错误码前缀不同。
pub fn write_appointment_data(
    library_dir: &Path,
    index_db: &Path,
    guid: &str,
    json: &str,
) -> Result<NoteWriteReport, String> {
    write_sidecar_json(
        library_dir,
        index_db,
        guid,
        APPOINTMENT_FILE,
        OP_SAVE_APPOINTMENT,
        json,
        APPT_MAX_BYTES,
        "APPT",
    )
}

/// 写操作类型标识：一次写「结构化数据 + 生成的正文」
pub const OP_SAVE_CASE_BODY: &str = "save-case+body";

/// **一次写 `case.json` 与 `note.md`**（2026-12-05 手机端保存提速）。
///
/// 为什么要有这条：病例保存天然要落两个文件（`case.json` 是真相源、`note.md` 是它的
/// 可再生视图）。原先前端分两次调用 [`write_case_data`] + [`save_note_body`]，
/// 于是**同一条链走两遍** —— 两把写锁、两次 `apply_file_changes`、两次清单事务、
/// 两次 `refresh_stat_cache`、两次 `check_invariants`（全表）、两次 `refresh_one_index`
/// （抽正文刷 FTS）。真机实测这两遍合计 317+298 ms，其中一半纯属重复。
///
/// 语义与原两步**完全等价**（同三律、同登记口径、同自检/索引），只是合并成一次：
/// ① 两文件各自 `write_file_atomic`（临时 → fsync → rename）；
/// ② 文件表**一次**重算这两行（其余行含 `snapshot` 原样保留）；
/// ③ 清单事务、统计缓存、自检、派生索引各一次。
///
/// 失败中间态：`case.json` 已换名而 `note.md` 未换名——与原两次调用相比**不会更差**
/// （原来第二次调用失败也是这个状态），且 `note.md` 本身是可再生视图。
pub fn write_case_and_body(
    library_dir: &Path,
    index_db: &Path,
    guid: &str,
    json: &str,
    md: &str,
) -> Result<NoteWriteReport, String> {
    let json = check_case_json(json)?;
    let md = md.strip_prefix('\u{feff}').unwrap_or(md);
    let guid = norm_guid(guid)?;
    let _guard = acquire_write_lock(library_dir)?;
    let conn = open_manifest_rw(library_dir)?;
    let row = load_note_row(&conn, &guid)?;
    let dir = note_dir_of(library_dir, &row)?;
    if !dir.join(manifest::NOTE_BODY).is_file() {
        return Err(format!(
            "NOTE_BODY_MISSING: {} 内无 {}（写路径只改已有笔记）",
            row.exported_path,
            manifest::NOTE_BODY
        ));
    }
    let mut warnings = validate_note_md(md)?;

    // ① 落盘：两个文件各自原子写（顺序固定，便于日志复现）
    manifest::write_file_atomic(&dir.join(CASE_FILE), json.as_bytes())?;
    manifest::write_file_atomic(&dir.join(manifest::NOTE_BODY), md.as_bytes())?;
    // ② 文件表：一次重算这两行
    let (size, md5, files) = apply_file_changes(
        &conn,
        &guid,
        &dir,
        &[CASE_FILE, manifest::NOTE_BODY],
        &[],
    )?;
    // ③ 清单行同事务 + 统计缓存 + 自检 + 派生索引，各一次
    let patch = NoteRowPatch {
        title: row.title.clone(),
        location: row.location.clone(),
        exported_path: row.exported_path.clone(),
        exported_size: size,
        exported_md5: md5.clone(),
        exported_at: file_mtime_utc(&dir.join(manifest::NOTE_BODY)),
    };
    let c = commit_note_write(&conn, &guid, &patch, Some(&files))?;
    // 我们自己刚写过这篇 ⇒ 摘掉对象存储的指纹缓存条目（防同秒同长度改写的陈旧窗口）
    crate::objstore::local::invalidate_note(library_dir, &guid);
    refresh_stat_cache(library_dir, &guid, &dir, &files);
    warnings.extend(manifest::check_invariants(&conn, library_dir)?);
    let (index_updated, iw) = refresh_one_index(library_dir, index_db, &guid);
    warnings.extend(iw);

    Ok(NoteWriteReport {
        op: OP_SAVE_CASE_BODY.into(),
        guid,
        title: patch.title,
        exported_path: patch.exported_path,
        exported_size: size,
        exported_md5: md5,
        data_modified: c.data_modified,
        revision: c.row_revision,
        manifest_revision: c.manifest_revision,
        index_updated,
        warnings,
    })
}

/// 读 sidecar JSON（`filename` ∈ `case.json` / `appointment.json`）。**不存在返回 `None`**
/// （不是错误：普通笔记本来就没有）。
///
/// 走 `open_readonly`：读路径不持写锁、**不触发清单迁移**（与 `verify-library` 同口径）。
/// 返回原文（已剥 BOM），解析交给调用方 —— 前端要做 `schemaVersion` 清洗。
fn read_sidecar_data(library_dir: &Path, guid: &str, filename: &str) -> Result<Option<String>, String> {
    let guid = norm_guid(guid)?;
    // 路径一律走解析器（清单 `guid → exported_path` 是唯一权威），**绝不拼路径**
    let resolver = LibraryResolver::new(library_dir.to_path_buf())?;
    let Some(art) = resolver.resolve(&guid) else {
        return Ok(None);
    };
    let p = art.path().join(filename);
    if !p.is_file() {
        return Ok(None);
    }
    let raw =
        std::fs::read_to_string(&p).map_err(|e| format!("读取 {} 失败: {e}", p.display()))?;
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    Ok(Some(raw.to_string()))
}

/// 读病例结构化数据（`case.json`）。语义与口径见 [`read_sidecar_data`]。
pub fn read_case_data(library_dir: &Path, guid: &str) -> Result<Option<String>, String> {
    read_sidecar_data(library_dir, guid, CASE_FILE)
}

/// 读预约结构化数据（`appointment.json`）。语义与口径见 [`read_sidecar_data`]。
pub fn read_appointment_data(library_dir: &Path, guid: &str) -> Result<Option<String>, String> {
    read_sidecar_data(library_dir, guid, APPOINTMENT_FILE)
}

// ---- M4 图片插入（把图片写进笔记包 index_files/，正文用相对路径引用） ----

/// 写操作类型标识：往包内追加图片条目
pub const OP_ADD_IMAGE: &str = "add-image";

/// 单张图片上限（截图/照片都够用；再大的素材应该走附件，不该塞进正文包）
pub const IMAGE_MAX_BYTES: usize = 20 * 1024 * 1024;

/// [`add_note_image`] 的结果：`entry` 就是写进正文的那串相对引用
/// （md 写 `![alt](entry)`、html 写 `<img src="entry">`），其余字段与
/// [`NoteWriteReport`] 同口径 —— 命令层直接展开给 UI 用。
#[derive(Debug, Clone, serde::Serialize)]
pub struct NoteImageReport {
    /// 包内新条目（如 `index_files/截图_1a2b3c4d.png`）
    pub entry: String,
    /// true = 包内已有同内容条目，本次**零写入**复用（同一张图粘贴两次不重写包）
    pub reused: bool,
    pub op: String,
    pub guid: String,
    pub exported_path: String,
    pub exported_size: i64,
    pub exported_md5: String,
    pub data_modified: String,
    pub revision: i64,
    pub manifest_revision: u64,
    pub index_updated: bool,
    pub warnings: Vec<String>,
}

/// 按魔数嗅探图片类型 → 扩展名。**不信任前端传的扩展名**（剪贴板里的图常没有名字）。
/// 判不出来 → `NOT_IMAGE`（宁拒勿收：塞进包里渲染不出来的文件没有意义）。
fn sniff_image_ext(bytes: &[u8]) -> Result<&'static str, String> {
    if bytes.len() >= 8 && bytes[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        return Ok("png");
    }
    if bytes.len() >= 3 && bytes[..3] == [0xFF, 0xD8, 0xFF] {
        return Ok("jpg");
    }
    if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        return Ok("gif");
    }
    // RIFF....WEBP
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Ok("webp");
    }
    if bytes.len() >= 2 && &bytes[..2] == b"BM" {
        return Ok("bmp");
    }
    // SVG 是文本：允许 XML 声明/空白在前，必须含 `<svg`
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
    let trimmed = head.trim_start();
    if trimmed.starts_with("<?xml") || trimmed.starts_with("<svg") {
        if head.contains("<svg") {
            return Ok("svg");
        }
    }
    Err(format!(
        "NOT_IMAGE: 无法识别的图片格式（前 {} 字节）——只支持 png/jpg/gif/webp/bmp/svg",
        bytes.len().min(16)
    ))
}

/// 建议文件名 → 安全 stem：剔路径与非法字符、截短、兜底 `fallback`。
/// 内容 hash 由调用方另拼 —— 用户名只影响可读性，唯一性由 hash 保证。
/// 白名单刻意**不含空格与括号**：md 引用 `![](index_files/…)` 里它们要么断语法
/// 要么得转义，与其在两处前端做转义，不如源头就不放行（中文/字母数字不受影响）。
fn entry_stem(suggested: Option<&str>, fallback: &str) -> String {
    let raw = suggested.unwrap_or("");
    let stem = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let stem = stem.rsplit_once('.').map(|(s, _)| s).unwrap_or(stem);
    let mut out = String::new();
    for c in stem.chars() {
        if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') {
            out.push(c);
        } else {
            out.push('_');
        }
        if out.chars().count() >= 40 {
            break;
        }
    }
    let out = out.trim().trim_end_matches('.').to_string();
    // 全是替身 `_`（原名全是非法字符，如纯空格）也算没名字
    if out.is_empty() || out.chars().all(|c| c == '_') {
        fallback.to_string()
    } else {
        out
    }
}

/// 附件扩展名：取自文件名末段，只留 ASCII 字母数字并小写、截短 12、兜底 `bin`。
/// 条目名要进 md 链接 `[](attachments/…)`，与 stem 同一红线：不放空格/括号。
/// 不做格式白名单（最小版类型不限），扩展名只影响可读性与系统打开方式。
fn attachment_ext(suggested: Option<&str>) -> String {
    let raw = suggested.unwrap_or("");
    let ext = raw.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    let mut out = String::new();
    for c in ext.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        }
        if out.chars().count() >= 12 {
            break;
        }
    }
    if out.is_empty() {
        "bin".to_string()
    } else {
        out
    }
}

/// 把一张图片写入笔记包（M4）：校验类型与大小 → 追加 `index_files/` 条目 →
/// 清单事务 → 单篇索引增量。命名/去重/写三律见 [`add_note_package_entry`]。
pub fn add_note_image(
    library_dir: &Path,
    index_db: &Path,
    guid: &str,
    bytes: &[u8],
    suggested_name: Option<&str>,
) -> Result<NoteImageReport, String> {
    if bytes.is_empty() {
        return Err("EMPTY_IMAGE: 图片内容为空".into());
    }
    if bytes.len() > IMAGE_MAX_BYTES {
        return Err(format!(
            "IMAGE_TOO_LARGE: 图片 {} MB 超过上限 {} MB",
            bytes.len() / 1024 / 1024,
            IMAGE_MAX_BYTES / 1024 / 1024
        ));
    }
    let ext = sniff_image_ext(bytes)?;
    add_note_package_entry(
        library_dir,
        index_db,
        guid,
        bytes,
        suggested_name,
        "image",
        "index_files",
        ext,
        OP_ADD_IMAGE,
    )
}

/// 附件条目上限（M4 最小版：类型不限、全进包；再大的素材应走分档策略落库根
/// `_attachments/`，与包解耦 —— 避免改一个字就整包重写/重传）。
pub const ATTACHMENT_MAX_BYTES: usize = 50 * 1024 * 1024;

/// 写操作类型标识：往包内追加通用附件条目
pub const OP_ADD_ATTACHMENT: &str = "add-attachment";

/// 把任意文件作为附件写入笔记包（M4 最小版）：不做格式判定（docx/视频/压缩包
/// 都收），扩展名取自文件名（净化、兜底 `bin`），条目落 `attachments/`。
/// 命名/去重/写三律与 [`add_note_image`] 完全同源 —— 见 [`add_note_package_entry`]。
/// 正文引用由前端拼：md `[名](entry)`、html `<a href="entry">`（附件不能内联渲染）。
pub fn add_note_attachment(
    library_dir: &Path,
    index_db: &Path,
    guid: &str,
    bytes: &[u8],
    suggested_name: Option<&str>,
) -> Result<NoteImageReport, String> {
    if bytes.is_empty() {
        return Err("EMPTY_ATTACHMENT: 附件内容为空".into());
    }
    if bytes.len() > ATTACHMENT_MAX_BYTES {
        return Err(format!(
            "ATTACHMENT_TOO_LARGE: 附件 {} MB 超过上限 {} MB",
            bytes.len() / 1024 / 1024,
            ATTACHMENT_MAX_BYTES / 1024 / 1024
        ));
    }
    let ext = attachment_ext(suggested_name);
    add_note_package_entry(
        library_dir,
        index_db,
        guid,
        bytes,
        suggested_name,
        "attachment",
        "attachments",
        &ext,
        OP_ADD_ATTACHMENT,
    )
}

/// 图片与附件共用的入包实现。调用方负责空/超限/格式校验并定 `ext`
/// （图片按魔数嗅探、附件取自文件名）；这里统一负责：
/// 命名 `{dir}/{净化stem}_{内容md5前8位}.{ext}` —— 内容 hash 保证唯一与去重：
/// 同内容再次插入**零写入**复用（`reused=true`），不同内容绝不撞名；
/// 原子追加（tmp+fsync+rename、既有条目整包搬运）→ 清单事务（md5/体积/脏闩，
/// 与 [`write_note_body`] 同一实现）→ 单篇索引增量 —— 与正文写同一套写三律。
fn add_note_package_entry(
    library_dir: &Path,
    index_db: &Path,
    guid: &str,
    bytes: &[u8],
    suggested_name: Option<&str>,
    fallback_stem: &str,
    dir: &str,
    ext: &str,
    op: &str,
) -> Result<NoteImageReport, String> {
    let guid = norm_guid(guid)?;
    let _guard = acquire_write_lock(library_dir)?;
    let conn = open_manifest_rw(library_dir)?;
    let row = load_note_row(&conn, &guid)?;
    let dir_abs = note_dir_of(library_dir, &row)?;

    // 定名：`{dir}/{stem}_{md5-8}.{ext}`。去重按**内容 hash**（不看 stem）：同内容再次插入
    // 零写入复用（`reused=true`），不同内容绝不撞名。
    use md5::{Digest, Md5};
    let hash = format!("{:x}", Md5::digest(bytes));
    let hash8: String = hash.chars().take(8).collect();
    let stem = entry_stem(suggested_name, fallback_stem);
    let existing = manifest::scan_note_dir(&dir_abs)?;
    let names: Vec<String> = existing.iter().map(|f| f.rel_path.clone()).collect();
    let suffix = format!("_{hash8}.{ext}");
    let mut entry = format!("{dir}/{stem}{suffix}");
    let mut reused = false;
    if let Some(hit) = names
        .iter()
        .find(|n| n.starts_with(dir) && n.ends_with(&suffix))
    {
        let p = dir_abs.join(hit);
        let same = std::fs::read(&p).map(|b| b == bytes).unwrap_or(false);
        if same {
            entry = hit.clone();
            reused = true;
        } else {
            let mut i = 2;
            loop {
                entry = format!("{dir}/{stem}_{hash8}_{i}.{ext}");
                if !names.iter().any(|n| n == &entry) {
                    break;
                }
                i += 1;
            }
        }
    }

    if reused {
        // 零写入：目录与清单都不动，只把既有条目名报回去
        return Ok(NoteImageReport {
            entry,
            reused: true,
            op: op.into(),
            guid,
            exported_path: row.exported_path.clone(),
            exported_size: row.exported_size,
            exported_md5: row.exported_md5.clone(),
            data_modified: row.data_modified.clone(),
            revision: row.revision,
            manifest_revision: 0,
            index_updated: true,
            warnings: Vec::new(),
        });
    }

    // ① 落盘（新建子目录 + 原子写）→ ② 文件表 + 清单事务 → ③ stat 缓存 → ④ 单篇索引
    manifest::write_file_atomic(&dir_abs.join(&entry), bytes)?;
    let (size, md5, files) = apply_file_changes(&conn, &guid, &dir_abs, &[entry.as_str()], &[])?;
    let patch = NoteRowPatch {
        title: row.title.clone(),
        location: row.location.clone(),
        exported_path: row.exported_path.clone(),
        exported_size: size,
        exported_md5: md5.clone(),
        exported_at: file_mtime_utc(&dir_abs.join(&entry)),
    };
    let c = commit_note_write(&conn, &guid, &patch, Some(&files))?;
    // 我们自己刚写过这篇 ⇒ 摘掉对象存储的指纹缓存条目（防同秒同长度改写的陈旧窗口）
    crate::objstore::local::invalidate_note(library_dir, &guid);
    refresh_stat_cache(library_dir, &guid, &dir_abs, &files);
    let mut warnings = manifest::check_invariants(&conn, library_dir)?;
    let (index_updated, iw) = refresh_one_index(library_dir, index_db, &guid);
    warnings.extend(iw);
    Ok(NoteImageReport {
        entry,
        reused: false,
        op: op.into(),
        guid,
        exported_path: patch.exported_path,
        exported_size: size,
        exported_md5: md5,
        data_modified: c.data_modified,
        revision: c.row_revision,
        manifest_revision: c.manifest_revision,
        index_updated,
        warnings,
    })
}

/// 重命名标题（§4.3/T6）：落地文件名随标题变，`exported_path` 同步更新；
/// **云端键按 guid 规范化（F6）→ 不引发云端 churn**。
pub fn rename_note(
    library_dir: &Path,
    index_db: &Path,
    guid: &str,
    new_title: &str,
) -> Result<NoteWriteReport, String> {
    relocate_note(library_dir, index_db, guid, OP_RENAME, Some(new_title), None)
}

/// 移动目录（§4.3/T6）：location 变更 → 目录树下的落地路径变更；同样不影响云端键。
pub fn move_note(
    library_dir: &Path,
    index_db: &Path,
    guid: &str,
    new_location: &str,
) -> Result<NoteWriteReport, String> {
    relocate_note(library_dir, index_db, guid, OP_MOVE, None, Some(new_location))
}

/// 一次改标题 + 目录（病例向导改患者姓名时用）。
///
/// 与 [`rename_note`] / [`move_note`] 共用 [`relocate_note`]，搬目录、清单元数据、
/// 索引刷新与脏闩都在同一个写锁里完成。不用"先 rename 再 move"两次调用：两次之间
/// 会留下「标题已改、文件还在旧目录」的中间态，对象存储的本地差异检测可能刚好
/// 在那个瞬间取快照。
///
/// `op` 取 `OP_RENAME`，与 `objstore/local.rs` 的判定一致（标题变了记 rename，
/// 只有目录变了才记 move），两端上行口径相同。
pub fn rename_and_move_note(
    library_dir: &Path,
    index_db: &Path,
    guid: &str,
    new_title: &str,
    new_location: &str,
) -> Result<NoteWriteReport, String> {
    relocate_note(
        library_dir,
        index_db,
        guid,
        OP_RENAME,
        Some(new_title),
        Some(new_location),
    )
}

/// 重命名/移动的公共实现：只改落地路径与清单元数据，**目录内容与摘要不变**（零对象上传，§9.1）。
///
/// `pub(crate)`：对象存储的 `apply_note` 也要复用它 —— 远端改名/移动下行时，
/// 清单 `title/location/exported_path` 与磁盘目录必须**一起**变，只改前两项会留下
/// 「标题换了、文件还在旧目录」的不一致（2026-11-22 多端实测）。
pub(crate) fn relocate_note(
    library_dir: &Path,
    index_db: &Path,
    guid: &str,
    op: &str,
    new_title: Option<&str>,
    new_location: Option<&str>,
) -> Result<NoteWriteReport, String> {
    let guid = norm_guid(guid)?;
    let _guard = acquire_write_lock(library_dir)?;
    let conn = open_manifest_rw(library_dir)?;
    let row = load_note_row(&conn, &guid)?;
    let title = match new_title {
        Some(t) => norm_title(t)?,
        None => row.title.clone(),
    };
    let location = match new_location {
        Some(l) => norm_location(l)?,
        None => row.location.clone(),
    };
    let target_rel = plan_note_path(&conn, library_dir, &guid, &title, &location)?;
    if is_unsafe_rel_path(&target_rel) {
        return Err(format!("PATH_UNSAFE: {target_rel}"));
    }
    let old_abs = note_dir_of(library_dir, &row)?;
    let new_abs = library_dir.join(&target_rel);
    let mut warnings = Vec::new();
    if target_rel != row.exported_path {
        if new_abs.exists() {
            return Err(format!("PATH_TAKEN: 目标路径已存在 {target_rel}"));
        }
        if let Some(p) = new_abs.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        // 目录搬家（同盘 rename 原子；跨盘由 OS 拒绝，不静默降级为拷贝+删除）
        std::fs::rename(&old_abs, &new_abs).map_err(|e| format!("移动目录失败: {e}"))?;
        prune_empty_dirs(old_abs.parent(), library_dir);
    } else {
        warnings.push("落地路径未变（标题净化后同名/同目录），仅更新清单元数据".into());
    }
    // 内容未变 ⇒ 体积/摘要原样沿用（改名**不产生**新快照，§6.2）
    let patch = NoteRowPatch {
        title: title.clone(),
        location: location.clone(),
        exported_path: target_rel.clone(),
        exported_size: row.exported_size,
        exported_md5: row.exported_md5.clone(),
        // 内容未变 → exported_at 保持原值（它的语义是"内容落库时间"）
        exported_at: row.exported_at.clone(),
    };
    let c = commit_note_write(&conn, &guid, &patch, None)?;
    warnings.extend(manifest::check_invariants(&conn, library_dir)?);
    let (index_updated, iw) = refresh_one_index(library_dir, index_db, &guid);
    warnings.extend(iw);

    Ok(NoteWriteReport {
        op: op.into(),
        guid,
        title,
        exported_path: target_rel,
        exported_size: row.exported_size,
        exported_md5: row.exported_md5,
        data_modified: c.data_modified,
        revision: c.row_revision,
        manifest_revision: c.manifest_revision,
        index_updated,
        warnings,
    })
}

/// **设置一篇的标签**（标签双向同步的本地写入口；CLI `set-tags` 与 GUI 共用）。
///
/// 口径（与改名/移动同构）：
/// - 标签是**元数据**，不进 `note_file` / 目录摘要 ⇒ 云端只需一条 `op:put` 日志记录，
///   **零对象上传**；
/// - 置 `dirty_info` 闩（旧同步引擎据此判脏）；新对象引擎另有 `is_dirty()` 里
///   对 `tags` 的比较（`objstore/engine.rs`），两者同源同口径；
/// - `data_modified` 跟着更新（与 [`relocate_note`] 一致：它是 UI 排序用的"最后修改时间"）。
///
/// **一次写 = 一个事务**：换标签 + 改时间 + 置脏闩必须同生共死，否则会出现
/// 「标签变了但没有脏标记」⇒ 这次改动永远上不了行（静默丢改动）。
pub fn set_note_tags(
    library_dir: &Path,
    index_db: &Path,
    guid: &str,
    tags: &[String],
) -> Result<NoteWriteReport, String> {
    let guid = norm_guid(guid)?;
    let _guard = acquire_write_lock(library_dir)?;
    let conn = open_manifest_rw(library_dir)?;
    let row = load_note_row(&conn, &guid)?;
    let data_modified = manifest::now_local_str();
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let norm = manifest::normalize_tags(tags);
    manifest::write_note_tags(&tx, &guid, &norm)?;
    tx.execute(
        "UPDATE note SET data_modified = ?2 WHERE guid = ?1",
        rusqlite::params![guid, data_modified],
    )
    .map_err(|e| e.to_string())?;
    manifest::mark_note_dirty(&tx, &guid, true, false)?;
    let row_revision = manifest::load_note_revision(&tx, &guid)?.unwrap_or(0);
    let manifest_revision = manifest::current_revision(&tx);
    tx.commit().map_err(|e| e.to_string())?;
    let mut warnings = manifest::check_invariants(&conn, library_dir)?;
    // 派生索引不含标签（标签只属于清单），但走与改名同一条增量刷新：
    // 索引若缺失/过期，这里顺带修好，报告的 `index_updated` 也就有真实含义。
    let (index_updated, iw) = refresh_one_index(library_dir, index_db, &guid);
    warnings.extend(iw);
    Ok(NoteWriteReport {
        op: OP_TAGS.into(),
        guid,
        title: row.title,
        exported_path: row.exported_path,
        exported_size: row.exported_size,
        exported_md5: row.exported_md5,
        data_modified,
        revision: row_revision,
        manifest_revision,
        index_updated,
        warnings,
    })
}

/// 读一篇的标签（GUI 详情 / CLI 打印；库清单是唯一真相源）。
pub fn note_tags(library_dir: &Path, guid: &str) -> Result<Vec<String>, String> {
    let guid = norm_guid(guid)?;
    let conn = manifest::open_readonly(library_dir)?;
    manifest::load_note_tags(&conn, &guid)
}

/// 删除笔记（T7/§4.3/Q8）：文件移入 `_trash/{YYYY-MM-DD}/` + 写 `deleted` 墓碑 + 删清单行。
/// 不走物理删除（保留 30 天 GC 与恢复能力，复用 `sync::gc_trash` 的目录口径）。
/// **丢弃一篇回收站墓碑的清单行**（`deleted` 表），`_trash/` 里的文件**不删**。
///
/// 用途只有一个：**对象存储「首配对清空本地」**。
///
/// 为什么必须丢：清空后本地必须是**真正的空库**，而不是「N 篇待上行的删除意图」。
/// 留着墓碑行 ⇒ 引擎的相位 C 会把它们当成用户的本地删除，铸 `op:del` **上行**，
/// 反手把云端的笔记删掉（2026-11-19 实测：配对确认后云端 3 篇全被墓碑化，
/// 本来应该「以云存储内容为准」冷启动下来）。丢掉墓碑行之后引擎只看到
/// 「云端有、本地没有」⇒ 走正常的冷启动物化路径。
///
/// `_trash/` 的文件保留作人工兜底，只是不再出现在回收站列表（列表由本表驱动）。
/// 与 [`restore_note`] 的区别：恢复是「把行搬回去」，这里是「只把墓碑行抹掉」。
pub fn forget_tombstone(library_dir: &Path, guid: &str) -> Result<(), String> {
    let guid = norm_guid(guid)?;
    let _guard = acquire_write_lock(library_dir)?;
    let conn = open_manifest_rw(library_dir)?;
    conn.execute("DELETE FROM deleted WHERE guid = ?1", [&guid])
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn delete_note(library_dir: &Path, index_db: &Path, guid: &str) -> Result<NoteWriteReport, String> {
    let guid = norm_guid(guid)?;
    let _guard = acquire_write_lock(library_dir)?;
    let conn = open_manifest_rw(library_dir)?;
    let row = load_note_row(&conn, &guid)?;
    if is_unsafe_rel_path(&row.exported_path) {
        return Err(format!("PATH_UNSAFE: {}", row.exported_path));
    }
    let src = note_dir_of(library_dir, &row)?;
    // 回收站落点与 `sync_down`（远端删除）共用同一定名口径：同名绝不覆盖
    let (dest, renamed) = trash_dest(library_dir, &row.exported_path, &guid)?;
    let mut warnings = Vec::new();
    if renamed {
        warnings.push(format!(
            "回收站已有同名条目，本次存为 {}（恢复需按该路径）",
            dest.file_name().unwrap_or_default().to_string_lossy()
        ));
    }
    std::fs::rename(&src, &dest).map_err(|e| format!("移入回收站失败: {e}"))?;
    prune_empty_dirs(src.parent(), library_dir);

    let removed_at = manifest::format_utc(SystemTime::now());
    // 实际落点（含必要时追加的 `_{guid8}` 后缀）——恢复按此精确回找，不靠 basename 猜
    let trash_rel = dest
        .strip_prefix(library_dir)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| {
            format!(
                "_trash/{}/{}",
                crate::sync::today_utc(),
                dest.file_name().unwrap_or_default().to_string_lossy()
            )
        });
    let manifest_revision = commit_note_delete(&conn, &row, &removed_at, &trash_rel)?;
    warnings.extend(manifest::check_invariants(&conn, library_dir)?);
    let (index_updated, iw) = refresh_one_index(library_dir, index_db, &guid);
    warnings.extend(iw);

    Ok(NoteWriteReport {
        op: OP_DELETE.into(),
        guid,
        title: row.title,
        exported_path: row.exported_path,
        exported_size: row.exported_size,
        exported_md5: row.exported_md5,
        data_modified: manifest::now_local_str(),
        revision: 0,
        manifest_revision,
        index_updated,
        warnings,
    })
}

// ---- T7：回收站（列表 / 逐字段恢复） ----

/// 回收站一项（墓碑 + 磁盘实况）。`restorable` 是 UI 的判据，不由前端自己拼。
#[derive(Debug, Clone, serde::Serialize)]
pub struct TrashEntry {
    pub guid: String,
    pub title: String,
    /// 删除前的库内相对路径
    pub last_path: String,
    /// `_trash/` 下的实际相对路径（旧墓碑为 None）
    pub trash_rel: Option<String>,
    pub removed_at: String,
    pub size: i64,
    /// 磁盘上是否找得到可恢复的文件
    pub restorable: bool,
    /// 不可恢复的原因（`restorable=false` 时非空）
    pub reason: String,
    /// 距保留期结束的天数（可能为负 = 已超期，等 GC）
    pub days_left: i64,
    /// 墓碑是否带 v4 恢复载荷（false = 源时代/v3 墓碑，只能恢复文件不能还原行）
    pub has_snapshot: bool,
}

/// 列出回收站（库根 `_trash/` + 墓碑）。
///
/// 与源时代口径的差别：**库模式下列表来自库自己的清单**（`library_dir/export.db` 的
/// `deleted` 表），而不是"扫 `_trash/` 目录看有什么文件"—— 后者在换机/拷贝后
/// 分不清哪些是"被删的笔记"、哪些是别的东西。
///
/// 只读打开清单（`open_readonly`）：列回收站是**看**，不该触发迁移或写任何字节。
///
/// 代价：**不能假定 v4 的两列已存在** —— 迁移只在写路径发生，而"看一眼回收站"不该是写动作。
/// 故按列存在性降级：列缺失（v1–v3 库）→ 等价 `NULL`，即"该墓碑无恢复载荷"，与
/// `has_snapshot=false` 同义；`deleted` 表本身不存在（v1 老库）→ 空列表而非 SQL 报错。
pub fn list_trash(library_dir: &Path) -> Result<Vec<TrashEntry>, String> {
    let conn = manifest::open_readonly(library_dir)?;
    let cols = table_columns(&conn, "deleted")?;
    if cols.is_empty() {
        return Ok(Vec::new()); // 无 deleted 表 ⇒ 没有墓碑
    }
    let legacy = !(cols.iter().any(|c| c == "note_json") && cols.iter().any(|c| c == "trash_rel"));
    let sql = format!(
        "SELECT guid, ifnull(title,''), last_path, removed_at, ifnull(size,0), {}, {}
         FROM deleted ORDER BY removed_at DESC",
        if legacy { "NULL" } else { "note_json" },
        if legacy { "NULL" } else { "trash_rel" }
    );
    let today = crate::sync::today_days();
    let mut st = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for (guid, title, last_path, removed_at, size, note_json, trash_rel) in rows.flatten() {
        let reason = match locate_trash_file(library_dir, &last_path, trash_rel.as_deref()) {
            Ok(Some(_)) => String::new(),
            Ok(None) => "回收站内已无该文件（可能已超期清理）".to_string(),
            Err(e) => e,
        };
        let days_left = crate::sync::parse_removed_date(&removed_at)
            .map(|d| crate::sync::TRASH_RETENTION_DAYS as i64 - (today - d))
            .unwrap_or(0);
        out.push(TrashEntry {
            guid,
            title,
            last_path,
            trash_rel,
            removed_at,
            size,
            restorable: reason.is_empty(),
            reason,
            days_left,
            has_snapshot: note_json.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false),
        });
    }
    Ok(out)
}

/// 读某张表的列名（表不存在 → 空 Vec，不报错）。
///
/// 专供**只读路径**按列存在性降级：`open_readonly` 不迁移，因此不能假定 v4 新增列
/// （`deleted.note_json` / `deleted.trash_rel`）已在位。表名只由本文件内的字面量传入。
fn table_columns(conn: &Connection, table: &str) -> Result<Vec<String>, String> {
    let mut st = conn
        .prepare(&format!("PRAGMA table_info('{table}')"))
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|e| e.to_string())?;
    Ok(rows.flatten().collect())
}

/// 在 `_trash/` 下定位某一篇的可恢复**目录**（v7：一篇一目录）。
/// 优先级：① 墓碑记的 `trash_rel`（精确）→ ② 按 `last_path` 的目录名递归扫日期目录
/// （兼容 v3 及更早的墓碑，以及同日同名追加 `_{guid8}` 后缀的情形）。
fn locate_trash_file(
    library_dir: &Path,
    last_path: &str,
    trash_rel: Option<&str>,
) -> Result<Option<PathBuf>, String> {
    if let Some(rel) = trash_rel {
        if is_unsafe_rel_path(rel) {
            return Err(format!("PATH_UNSAFE: 墓碑记的回收站路径不安全 {rel}"));
        }
        let p = library_dir.join(rel);
        if p.is_dir() {
            return Ok(Some(p));
        }
    }
    let Some(fname) = Path::new(last_path).file_name() else {
        return Ok(None);
    };
    let fname = fname.to_string_lossy().to_string();
    // v6 及更早的库在回收站里放的是 `{名字}.zip`，两个名字都试（只影响定位，不影响恢复）
    let stem = fname.trim_end_matches(".zip").to_string();
    let trash = library_dir.join("_trash");
    if !trash.is_dir() {
        return Ok(None);
    }
    let mut all: Vec<PathBuf> = Vec::new();
    for date_dir in std::fs::read_dir(&trash).map_err(|e| e.to_string())?.flatten() {
        if !date_dir.path().is_dir() {
            continue;
        }
        collect_note_dirs(&date_dir.path(), &mut all);
    }
    all.retain(|p| {
        let name = p
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
            .unwrap_or_default();
        name == fname || name.starts_with(&format!("{stem}_"))
    });
    // 多个候选（同日多篇同名）→ 取排序最后的一支，不猜内容
    all.sort();
    Ok(all.pop())
}

/// 递归收集 `_trash` 下的**笔记目录**（含 `note.md` 的目录），命中的节点不再下钻。
///
/// 回收站保留了原相对路径（`_trash/{date}/{exported_path}`），所以笔记目录可能是
/// 三层深；不能只看日期目录的第一层。不跟随符号链接（与全库口径一致）。
fn collect_note_dirs(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut subdirs: Vec<PathBuf> = Vec::new();
    let mut is_note = false;
    for e in entries.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            subdirs.push(e.path());
        } else if e.file_name().to_string_lossy() == manifest::NOTE_BODY {
            is_note = true;
        }
    }
    if is_note {
        out.push(root.to_path_buf());
        return;
    }
    for d in subdirs {
        collect_note_dirs(&d, out);
    }
}

/// **恢复**（T7/§4.3）：把 `_trash/` 里的文件移回删除前的路径，并按墓碑快照
/// **逐字段还原** note 行（v4 载荷；无载荷 → `NO_TOMBSTONE_PAYLOAD` 明确报错，
/// 不做"能恢复多少算多少"的静默降级）。
///
/// 顺序（与 §4.2 的三律一致）：**持锁 → 只读校验 → 落文件 → 清单事务**。
/// 事务失败时 best-effort 把文件挪回回收站，避免"文件已就位但清单无行"的半残状态。
pub fn restore_note(
    library_dir: &Path,
    index_db: &Path,
    guid: &str,
) -> Result<NoteWriteReport, String> {
    let guid = norm_guid(guid)?;
    let _guard = acquire_write_lock(library_dir)?;
    let conn = open_manifest_rw(library_dir)?;

    let (last_path, trash_rel, note_json, files_json, tomb_title): (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
    ) = conn
        .query_row(
            "SELECT last_path, trash_rel, note_json, files_json, ifnull(title,'') FROM deleted WHERE guid = ?1",
            [&guid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => {
                format!("TOMBSTONE_NOT_FOUND: 回收站内无此篇 {guid}")
            }
            other => other.to_string(),
        })?;
    if is_unsafe_rel_path(&last_path) {
        return Err(format!("PATH_UNSAFE: {last_path}"));
    }
    let payload = note_json.unwrap_or_default();
    if payload.trim().is_empty() {
        return Err(
            "NO_TOMBSTONE_PAYLOAD: 该墓碑没有恢复载荷（v3 及更早的墓碑）—— \
             只能恢复文件，无法还原清单行；请先「重建清单」（wiz-cli manifest-rebuild）后重试"
                .into(),
        );
    }
    let snap: NoteSnapshot = serde_json::from_str(&payload)
        .map_err(|e| format!("TOMBSTONE_PAYLOAD_BAD: 墓碑载荷无法解析（{e}）"))?;
    // 行已不在 note 表（恢复的前提）；若在，说明清单与墓碑不一致，宁可报错也不覆盖
    if conn
        .query_row("SELECT 1 FROM note WHERE guid = ?1", [&guid], |_| Ok(()))
        .is_ok()
    {
        return Err(format!("NOTE_ALREADY_EXISTS: 清单里已有该篇 {guid}，不覆盖"));
    }
    let src = locate_trash_file(library_dir, &last_path, trash_rel.as_deref())?
        .ok_or_else(|| format!("TRASH_FILE_MISSING: 回收站内找不到该篇的目录（{last_path}）"))?;
    let dest = library_dir.join(&last_path);
    if dest.exists() {
        return Err(format!("PATH_TAKEN: 目标路径已被占用 {last_path}（先移走再恢复）"));
    }
    if let Some(p) = dest.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let mut warnings = Vec::new();
    std::fs::rename(&src, &dest).map_err(|e| format!("从回收站恢复失败: {e}"))?;
    // **实际字节为准**：目录在回收站期间被外部改动过的话，墓碑里的体积/摘要就是错的。
    // 直接扫目录重建文件表，再用 md5 把墓碑里仍有效的快照回填（§3.2 约束 6：
    // 只有「行内快照 = 当前内容」才能保留非 NULL）。
    let mut disk = manifest::scan_note_dir(&dest)?;
    let old_files: Vec<manifest::NoteFile> = files_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    for f in disk.iter_mut() {
        if let Some(old) = old_files.iter().find(|o| o.rel_path == f.rel_path) {
            if old.md5 == f.md5 {
                f.snapshot = old.snapshot.clone();
            }
        }
    }
    let size: i64 = disk.iter().map(|f| f.size).sum();
    let md5 = manifest::note_digest(&disk);
    if size != snap.exported_size || md5 != snap.exported_md5 {
        warnings.push(format!(
            "恢复的目录与删除前不一致（体积 {}→{}，摘要 {}→{}），已按磁盘实况写回清单",
            snap.exported_size, size, snap.exported_md5, md5
        ));
    }

    // 恢复 = **撤销删除**：`data_modified` 还原成删除前的值，而不是恢复时刻。
    // 若写恢复时刻，旧笔记会在"按修改时间排序"的列表里冒到最前面 —— 那是假信息，
    // 与 D0（库必须无损）相悖。`revision` 是例外：恢复本身是一次写，故 +1。
    let data_modified = if snap.data_modified.trim().is_empty() {
        manifest::now_local_str() // 兜底：载荷缺该字段（正常不会发生，载荷是完整行序列化）
    } else {
        snap.data_modified.clone()
    };
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let res = (|| -> Result<(), String> {
        tx.execute(
            // v6：恢复出的行**置脏**（`dirty_data=1`）—— 它是"重新进入活表"的内容，
            // 必须能被下一次上行带走（`docs/版本2.md·第一篇` §5 末条"恢复即置脏"）。
            // `synced_revision` 留默认 0 = "这一版还没进过云端"，提交点会补上铸造号。
            "INSERT INTO note(guid, title, location, created, data_modified, url, doc_type,
                              has_attachment, package_size, exported_path, exported_size,
                              exported_md5, export_mode, exported_at, revision,
                              origin, content_format, dirty_data)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,1)",
            rusqlite::params![
                guid,
                snap.title,
                snap.location,
                snap.created,
                data_modified,
                snap.url,
                snap.doc_type,
                if snap.has_attachment { 1 } else { 0 },
                snap.package_size,
                last_path,
                size,
                md5,
                snap.export_mode,
                snap.exported_at,
                snap.revision + 1,
                snap.origin,
                snap.content_format,
            ],
        )
        .map_err(|e| e.to_string())?;
        // v7（§4.4）：文件表与 note 行一起还原（墓碑的 `files_json` + 磁盘校验后的快照回填）
        manifest::replace_note_files(&tx, &guid, &disk)?;
        tx.execute("DELETE FROM deleted WHERE guid = ?1", [&guid])
            .map_err(|e| e.to_string())?;
        Ok(())
    })();
    if let Err(e) = res {
        // 事务没提交 → 墓碑还在；把目录挪回回收站，避免"库里有文件、清单里没行"的孤儿
        let back = library_dir.join("_trash").join(crate::sync::today_utc());
        if std::fs::create_dir_all(&back).is_ok() {
            if let Some(f) = dest.file_name() {
                let _ = std::fs::rename(&dest, back.join(f));
            }
        }
        return Err(format!("恢复失败（已回滚文件移动）: {e}"));
    }
    // v6：不铸版（清单版本只在云同步上行提交点推进）
    let manifest_revision = manifest::current_revision(&tx);
    tx.commit().map_err(|e| e.to_string())?;
    refresh_stat_cache(library_dir, &guid, &dest, &disk);
    warnings.extend(manifest::check_invariants(&conn, library_dir)?);
    let (index_updated, iw) = refresh_one_index(library_dir, index_db, &guid);
    warnings.extend(iw);

    Ok(NoteWriteReport {
        op: OP_RESTORE.into(),
        guid,
        title: if snap.title.is_empty() { tomb_title } else { snap.title },
        exported_path: last_path,
        exported_size: size,
        exported_md5: md5,
        data_modified,
        revision: snap.revision + 1,
        manifest_revision,
        index_updated,
        warnings,
    })
}

/// 新建笔记（**库内新增**，v5 预留的 `origin=local` 终于落地）：
/// 生成 guid → 组装 md 包（单条目 `note.md`，UTF-8 无 BOM，与 [`crate::export::write_md_package`]
/// 产物同形态）→ 清单插行（经 [`manifest::upsert_note`]：**新行按定义置脏**
/// `dirty_info=1, dirty_data=1`，云同步上行才会带走它）→ 单篇索引增量。
///
/// 与四个编辑写操作同守三律：先临时文件后 rename、先落盘后清单（清单失败则回收 zip）、
/// 写必持锁。**不铸版**（`meta.revision` 不动，v6 铁律）；落地路径/同名净化复用
/// [`plan_note_path`]（与导出侧同一套命名口径，同目录撞名自动追加 guid 前 8 位）。
///
/// `md` 为初始正文（Markdown）。空正文按 [`validate_note_md`] 拒绝 —— 前端应传
/// `# 标题` 起手的模板，保证"新建出来即可打开编辑"。
pub fn create_note(
    library_dir: &Path,
    index_db: &Path,
    title: &str,
    location: &str,
    md: &str,
) -> Result<NoteWriteReport, String> {
    let title = norm_title(title)?;
    let location = norm_location(location)?;
    let mut warnings = validate_note_md(md)?;
    let guid = new_note_guid();
    let _guard = acquire_write_lock(library_dir)?;
    let conn = open_manifest_rw(library_dir)?;

    // 新 guid 与活表/墓碑都不得撞（uuid v4 撞概率可忽略，但校验是零成本的）
    if conn
        .query_row("SELECT 1 FROM note WHERE guid = ?1", [&guid], |_| Ok(()))
        .is_ok()
    {
        return Err(format!("NOTE_ALREADY_EXISTS: guid 撞行（几乎不可能）{guid}"));
    }
    let target_rel = plan_note_path(&conn, library_dir, &guid, &title, &location)?;
    if is_unsafe_rel_path(&target_rel) {
        return Err(format!("PATH_UNSAFE: {target_rel}"));
    }

    // ① 落盘：目录 + `note.md`（v7 §4.1：一篇一目录；原子写，失败即拆掉半成品目录）
    let dest_abs = library_dir.join(&target_rel);
    if let Some(p) = dest_abs.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let files = create_note_dir(&dest_abs, md)?;

    // ② 清单插行 + 文件表。upsert 的 INSERT 支带脏闩；失败（如磁盘/约束问题）则回滚目录，
    //    避免"库里有文件、清单里没行"的孤儿。
    //    `exported_size` / `exported_md5` 用**目录摘要**（§3.2）：一篇 = 目录，不是单文件。
    let size: i64 = files.iter().map(|f| f.size).sum();
    let md5 = manifest::note_digest(&files);
    let exported_at = file_mtime_utc(&dest_abs.join(manifest::NOTE_BODY));
    let now = manifest::now_local_str();
    let row = manifest::ManifestNote {
        guid: guid.clone(),
        title: title.clone(),
        location: location.clone(),
        created: now.clone(),
        data_modified: now,
        url: None,
        doc_type: None,
        has_attachment: false,
        package_size: size,
        exported_path: target_rel.clone(),
        exported_size: size,
        exported_md5: md5.clone(),
        export_mode: crate::export::EXPORT_MODE_MD.into(),
        exported_at,
        origin: manifest::ORIGIN_LOCAL.into(),
        content_format: manifest::FORMAT_MARKDOWN.into(),
    };
    let insert = (|| -> Result<(), String> {
        let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
        manifest::upsert_note(&tx, &row)?;
        manifest::replace_note_files(&tx, &guid, &files)?;
        tx.commit().map_err(|e| e.to_string())
    })();
    if let Err(e) = insert {
        let _ = std::fs::remove_dir_all(&dest_abs);
        prune_empty_dirs(dest_abs.parent(), library_dir);
        return Err(format!("新建失败（已回滚文件落盘）: {e}"));
    }
    refresh_stat_cache(library_dir, &guid, &dest_abs, &files);

    manifest::check_invariants(&conn, library_dir)?;
    // v6：只读当前清单版本，**不铸版**（版本号只在云同步上行提交点推进）
    let manifest_revision = manifest::current_revision(&conn);
    let (index_updated, iw) = refresh_one_index(library_dir, index_db, &guid);
    warnings.extend(iw);
    let revision = manifest::load_note_revision(&conn, &guid)?.unwrap_or(0);

    Ok(NoteWriteReport {
        op: OP_CREATE.into(),
        guid,
        title,
        exported_path: target_rel,
        exported_size: size,
        exported_md5: md5,
        data_modified: row.data_modified,
        revision,
        manifest_revision,
        index_updated,
        warnings,
    })
}

/// 空库初始化：目录判为 `empty`（无清单）时，建一份当前 schema 的空清单
/// （export.db）并**同步重建派生索引**。
///
/// 为什么必须重建索引：派生索引文件在 `~/.zhiluo/`（库根之外），用户清空库根
/// 时它会幸存且仍是旧内容 —— 只建清单不重建索引，树/列表会立刻读出已删笔记的
/// 陈旧行（点开报「笔记包不存在」，重启后启动自检又把行清掉，症状「复活又消失」）。
/// 空库重建为 O(1)；`index_db` 由调用方给出（命令层传 `index_file_for_library`，
/// 测试传临时路径以避免 ZHILUO_HOME 并行污染）。
pub fn init_empty_library_manifest(lib: &Path, index_db: &Path) -> Result<(), String> {
    let status = validate_library(lib);
    if status.kind != "empty" {
        return Err(format!(
            "LIBRARY_NOT_EMPTY: 目录不是空目录（{}），缺清单时应先 manifest-rebuild 重建清单",
            status.kind
        ));
    }
    // 建空清单（返回的连接语句结束即释放，不阻塞后面的 mode=ro 打开）
    manifest::open_and_migrate(lib)?;
    let resolver = std::sync::Arc::new(LibraryResolver::new(lib.to_path_buf())?);
    crate::indexer::build_library_index(lib, resolver, index_db, &|_, _| {})?;
    Ok(())
}

/// 生成新笔记 guid：uuid v4 小写连字符形（清单内 guid 统一无花括号，见 [`norm_guid`]）。
fn new_note_guid() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// 新建目录（库内）：路径校验 → 磁盘 `create_dir_all` → 索引 folder 表补行（含父链）。
///
/// 目录**不进清单**（清单只记笔记与附件；目录 = 笔记 location 推导 + 磁盘实况补充），
/// 故不持写锁、不置脏 —— 空目录在索引重建时由磁盘扫描保留（见
/// `indexer::collect_disk_dirs`）。索引不存在/写失败不算致命：目录已在磁盘上，
/// 下次「重建索引」会把它扫回树里。返回规范化后的 location（`/a/b/` 形态）。
pub fn create_folder(library_dir: &Path, index_db: &Path, path: &str) -> Result<String, String> {
    let loc = norm_location(path)?;
    if loc == "/" {
        return Err("PATH_UNSAFE: 目录名不能为空".into());
    }
    // 保留区/隐藏名拒绝：`_` 前缀是系统保留目录（_trash/_attachments 等），
    // `.` 前缀是隐藏目录；空段（来自 `//`）同样是坏路径
    for seg in loc.trim_matches('/').split('/') {
        if seg.is_empty() || seg.starts_with('_') || seg.starts_with('.') {
            return Err(format!("PATH_UNSAFE: 保留/隐藏名不可用作目录：`{seg}`"));
        }
    }
    let abs = library_dir.join(loc.trim_matches('/'));
    // 与笔记目录互斥（§4.2 第 6 条）：既不能把普通目录建在某篇的目录上，
    // 也不能建到某篇目录**里**（那会把普通目录污染进那篇的文件集）。
    // 清单不存在时跳过（空库无笔记，无需检查）。
    let rel = loc.trim_matches('/');
    if manifest::manifest_path(library_dir).is_file() {
        let conn = manifest::open_readonly(library_dir)?;
        let mut st = conn
            .prepare("SELECT exported_path FROM note")
            .map_err(|e| e.to_string())?;
        let paths: Vec<String> = st
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();
        drop(st);
        for p in paths {
            let p = p.trim_matches('/');
            if rel == p {
                return Err(format!(
                    "PATH_TAKEN: `{rel}` 已经是一篇笔记的目录，不能再当普通目录"
                ));
            }
            if rel.starts_with(&format!("{p}/")) {
                return Err(format!(
                    "PATH_TAKEN: `{rel}` 位于笔记目录 `{p}` 内部，不能建普通目录"
                ));
            }
        }
    }
    std::fs::create_dir_all(&abs).map_err(|e| format!("CREATE_DIR_FAILED: 无法创建目录（{e}）"))?;
    // 索引补行让目录立即可见（无索引时跳过 —— 重建索引会从磁盘扫出）
    if index_db.is_file() {
        match Connection::open(index_db) {
            Ok(conn) => {
                if let Err(e) = crate::indexer::ensure_folders(&conn, &loc) {
                    return Err(format!("目录已建，但写入索引失败（可重建索引修复）: {e}"));
                }
            }
            Err(e) => return Err(format!("目录已建，但打开索引失败（可重建索引修复）: {e}")),
        }
    }
    Ok(loc)
}

/// 删除**空目录**（库内）：路径校验 → 确认无笔记占用且磁盘目录为空 → 删磁盘目录 + 索引 folder 行。
///
/// 只删空目录，绝不递归删任何东西：
/// - 保留区/隐藏名/库根拒绝（与 [`create_folder`] 同一口径）；
/// - 清单 `note` 里有任何 `location` 等于或位于该目录之下 ⇒ `FOLDER_NOT_EMPTY`；
/// - 磁盘目录存在但含任何条目（文件 / 子目录 / 笔记目录）⇒ `FOLDER_NOT_EMPTY`；
///   仅含 macOS 的 `.DS_Store` 时视为空（顺手清掉它再删目录）；
/// - 磁盘目录不存在（索引残留的「幽灵空目录」，如删光笔记后已被 prune）⇒ 只删索引行，幂等成功。
///
/// 目录不进清单（同 [`create_folder`]），故无清单写、无置脏、无上行；索引缺行时也返回成功。
/// 删除后返回规范化 location（`/a/b/`）。
pub fn delete_folder(library_dir: &Path, index_db: &Path, path: &str) -> Result<String, String> {
    let loc = norm_location(path)?;
    if loc == "/" {
        return Err("PATH_UNSAFE: 不能删除库根".into());
    }
    for seg in loc.trim_matches('/').split('/') {
        if seg.is_empty() || seg.starts_with('_') || seg.starts_with('.') {
            return Err(format!("PATH_UNSAFE: 保留/隐藏目录不可删除：`{seg}`"));
        }
    }
    let _guard = acquire_write_lock(library_dir)?;
    // ① 清单占用检查：location 归一为 `/a/b/` 后与 loc 做前缀比较（含子目录）
    if manifest::manifest_path(library_dir).is_file() {
        let conn = manifest::open_readonly(library_dir)?;
        let mut st = conn
            .prepare("SELECT location FROM note")
            .map_err(|e| e.to_string())?;
        let locs: Vec<String> = st
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?
            .flatten()
            .collect();
        drop(st);
        for raw in locs {
            let t = raw.trim().trim_matches('/');
            let l = if t.is_empty() {
                "/".to_string()
            } else {
                format!("/{t}/")
            };
            if l == loc || l.starts_with(&loc) {
                return Err(format!(
                    "FOLDER_NOT_EMPTY: 目录内仍有笔记（{raw}），不能作为空目录删除"
                ));
            }
        }
    }
    // ② 磁盘目录：必须存在且为空（忽略 .DS_Store）；不存在则只清索引行
    let abs = library_dir.join(loc.trim_matches('/'));
    if abs.exists() {
        if !abs.is_dir() {
            return Err(format!("PATH_TAKEN: `{loc}` 不是目录，无法删除"));
        }
        let entries: Vec<std::fs::DirEntry> = std::fs::read_dir(&abs)
            .map_err(|e| format!("READ_DIR_FAILED: 无法读取目录（{e}）"))?
            .flatten()
            .collect();
        let mut others = 0usize;
        for e in &entries {
            if e.file_name() == ".DS_Store" && e.path().is_file() {
                let _ = std::fs::remove_file(e.path());
            } else {
                others += 1;
            }
        }
        if others > 0 {
            return Err(format!(
                "FOLDER_NOT_EMPTY: 目录不是空的（含 {others} 项），只能删除空目录"
            ));
        }
        std::fs::remove_dir(&abs).map_err(|e| format!("DELETE_DIR_FAILED: 无法删除目录（{e}）"))?;
    }
    // ③ 派生索引：删该行及以它为前缀的残留子行（磁盘已无此目录，子行只能是幽灵）
    if index_db.is_file() {
        let conn = Connection::open(index_db)
            .map_err(|e| format!("目录已删除，但打开索引失败（可重建索引修复）: {e}"))?;
        let has_folder: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='folder')",
                [],
                |r| r.get::<_, i64>(0),
            )
            .map(|v| v != 0)
            .unwrap_or(false);
        if has_folder {
            let like = format!("{loc}%");
            conn.execute(
                "DELETE FROM folder WHERE path = ?1 OR path LIKE ?2",
                rusqlite::params![&loc, &like],
            )
            .map_err(|e| format!("目录已删除，但清理索引失败（可重建索引修复）: {e}"))?;
        }
    }
    Ok(loc)
}

/// 建一个全新的笔记目录：`{dest}/note.md`（UTF-8 无 BOM）+ 扫目录得到文件表（§4.1）。
///
/// 目标目录**必须不存在**：已存在即 `PATH_TAKEN`，绝不复用别人的目录覆盖内容
/// （[`plan_note_path`] 已按磁盘占名避让，这里是最后一道闸）。
/// 失败路径 `remove_dir_all` 拆掉半成品，不留空目录污染后续命名。
fn create_note_dir(dest: &Path, md: &str) -> Result<Vec<manifest::NoteFile>, String> {
    if dest.exists() {
        return Err(format!("PATH_TAKEN: 目标目录已存在 {}", dest.display()));
    }
    std::fs::create_dir_all(dest).map_err(|e| format!("CREATE_DIR_FAILED: {e}"))?;
    let body = dest.join(manifest::NOTE_BODY);
    let result = manifest::write_file_atomic(&body, md.as_bytes())
        .and_then(|_| manifest::scan_note_dir(dest));
    if result.is_err() {
        let _ = std::fs::remove_dir_all(dest);
    }
    result
}

/// 写路径测试的**进程级串行闸门**（`#[cfg(test)]`，**跨模块共用**）。
///
/// 写路径共用 `sync::try_acquire` 的**进程级** AtomicBool：并行跑任意两个"会取写锁"的
/// 测试（库写路径、只读端护栏里的 `delete_note` 等）都会互相判 `LOCK_BUSY`。
/// 凡是调用 `delete_note` / 其他写函数、或 `sync::try_acquire` 的测试，**先持有它**。
///
/// 定义在 `mod tests` **之外**：`sync::tests` 的护栏测试也要取 `delete_note`，
/// 放在测试模块里就跨不过去了（那正是它一开始只保护库里写测试的原因）。
#[cfg(test)]
pub(crate) fn test_write_lock() -> std::sync::MutexGuard<'static, ()> {
    static L: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    L.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wiz-library-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// 四态：空目录 / 有清单 ready / 有 zip 无清单（旧库，拒绝）/ 非 native|md 拒绝
    #[test]
    fn test_validate_library_states() {
        // ① 空目录
        let d = temp_dir("empty");
        assert_eq!(validate_library(&d).kind, "empty");

        // ② 有 zip 无清单 = 旧库 ⇒ 拒绝（v7 不再走"重建清单"那条路，§11.8）
        std::fs::write(d.join("某笔记.zip"), b"PK").unwrap();
        let st = validate_library(&d);
        assert_eq!(st.kind, "rejected");
        assert!(st.reason.contains("LIBRARY_REBUILD_REQUIRED"), "{}", st.reason);
        std::fs::remove_file(d.join("某笔记.zip")).unwrap();

        // ③ 有清单 → ready（含缺失目录告警）
        let conn = manifest::open_and_migrate(&d).unwrap();
        manifest::set_meta(&conn, "export_mode", crate::export::EXPORT_MODE_MD).unwrap();
        manifest::upsert_note(
            &conn,
            &manifest::ManifestNote {
                guid: "11111111-2222-3333-4444-555555555555".into(),
                title: "笔记一".into(),
                location: "/a/".into(),
                created: "c".into(),
                data_modified: "m".into(),
                url: None,
                doc_type: None,
                has_attachment: false,
                package_size: 1,
                exported_path: "a/笔记一".into(),
                exported_size: 2,
                exported_md5: "x".into(),
                export_mode: "md".into(),
                exported_at: "t".into(),
                origin: crate::manifest::ORIGIN_WIZNOTE.into(),
                content_format: crate::manifest::FORMAT_MARKDOWN.into(),
            },
        )
        .unwrap();
        drop(conn);
        let st = validate_library(&d);
        assert_eq!(st.kind, "ready");
        assert_eq!(st.note_count, 1);
        assert_eq!(st.missing_files, 1, "磁盘无该目录 → 缺失计数");

        // 补上目录 → 缺失清零
        std::fs::create_dir_all(d.join("a/笔记一")).unwrap();
        std::fs::write(d.join("a/笔记一/note.md"), b"# x\n").unwrap();
        let st = validate_library(&d);
        assert_eq!(st.kind, "ready");
        assert_eq!(st.missing_files, 0);

        // ③b md 库同样准入（§20.4①：M2 起「导入到我的笔记库」产的就是 md 包）
        let conn = manifest::open_and_migrate(&d).unwrap();
        manifest::set_meta(&conn, "export_mode", crate::export::EXPORT_MODE_MD).unwrap();
        drop(conn);
        let st = validate_library(&d);
        assert_eq!(st.kind, "ready", "md 形态的库必须被接受");
        // 行级 export_mode 仍是 native 也不影响准入（准入判据是 meta，与"格式标识参与复用比对"两回事）
        // ④ 非 {native, md} → 拒绝（D0：无只读挂载分支）
        let conn = manifest::open_and_migrate(&d).unwrap();
        manifest::set_meta(&conn, "export_mode", "slim").unwrap();
        drop(conn);
        let st = validate_library(&d);
        assert_eq!(st.kind, "rejected");
        assert!(st.reason.contains("native"), "{}", st.reason);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// 解析器：命中 exported_path、缺失返回 None、非法 guid 拒绝、reload 生效
    #[test]
    fn test_library_resolver() {
        let d = temp_dir("resolver");
        let conn = manifest::open_and_migrate(&d).unwrap();
        let guid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        manifest::upsert_note(
            &conn,
            &manifest::ManifestNote {
                guid: guid.into(),
                title: "t".into(),
                location: "/x/".into(),
                created: "c".into(),
                data_modified: "m".into(),
                url: None,
                doc_type: None,
                has_attachment: false,
                package_size: 0,
                exported_path: "x/我的 笔记".into(),
                exported_size: 0,
                exported_md5: String::new(),
                export_mode: "native".into(),
                exported_at: "t".into(),
                origin: crate::manifest::ORIGIN_WIZNOTE.into(),
                content_format: crate::manifest::FORMAT_HTML.into(),
            },
        )
        .unwrap();
        drop(conn);
        let r = LibraryResolver::new(d.clone()).unwrap();
        assert_eq!(r.note_count(), 1);
        // 两种 guid 形态都命中清单路径（含中文/空格）
        assert_eq!(
            r.resolve(guid),
            Some(NoteArtifact::Dir(d.join("x/我的 笔记")))
        );
        assert_eq!(
            r.resolve(&format!("{{{guid}}}")),
            Some(NoteArtifact::Dir(d.join("x/我的 笔记")))
        );
        // 未知 guid / 非法 guid → None
        assert_eq!(r.resolve("00000000-0000-0000-0000-000000000000"), None);
        assert_eq!(r.resolve("../../etc/passwd"), None);
        assert_eq!(r.mode_tag(), "lib");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// 路径安全口径
    #[test]
    fn test_unsafe_rel_path() {
        assert!(is_unsafe_rel_path("/abs/a.zip"));
        assert!(is_unsafe_rel_path("../a.zip"));
        assert!(is_unsafe_rel_path("a/../../b.zip"));
        assert!(!is_unsafe_rel_path("a/我的 笔记.zip"));
        assert!(!is_unsafe_rel_path("笔记.zip"));
    }

    /// 库内新建目录（GUI「＋目录」的真实链路：create_folder_cmd → 这里）：
    /// 磁盘建目录 + 索引 folder 表补父链 + 不写清单；保留名/笔记目录冲突必须拒绝。
    /// 2026-11-21 之前只有前后端命令名契约测试，没有这个功能测试，补上。
    #[test]
    fn test_create_folder() {
        let lib = temp_dir("folder");
        let idx = lib.join("test-index.db");
        // create_folder 只写 folder 表；用最小真实列定义建索引，避免依赖 indexer 的全量构建
        {
            let conn = rusqlite::Connection::open(&idx).unwrap();
            conn.execute_batch(
                "CREATE TABLE folder(path TEXT PRIMARY KEY, name TEXT NOT NULL, \
                 parent TEXT NOT NULL DEFAULT '', pos INTEGER);",
            )
            .unwrap();
        }
        // ① 成功：尾部斜杠规范化 + 磁盘目录 + 索引父链（含祖先行）
        assert_eq!(create_folder(&lib, &idx, "甲/乙").unwrap(), "/甲/乙/");
        assert!(lib.join("甲/乙").is_dir());
        {
            let conn = rusqlite::Connection::open(&idx).unwrap();
            let rows: Vec<(String, String, String)> = conn
                .prepare("SELECT path, name, parent FROM folder ORDER BY path")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(
                rows,
                vec![
                    ("/甲/".into(), "甲".into(), String::new()),
                    ("/甲/乙/".into(), "乙".into(), "/甲/".into()),
                ]
            );
        }
        // ② 重名幂等（GUI 连点两次不该报错）
        assert_eq!(create_folder(&lib, &idx, "/甲/乙/").unwrap(), "/甲/乙/");

        // ③ 保留/隐藏/空段/越界：拒绝，且磁盘不留目录
        for bad in ["/", "//", "/_trash/x", "/.hidden", "/甲//乙", "/../x"] {
            let e = create_folder(&lib, &idx, bad).unwrap_err();
            assert!(e.contains("PATH_UNSAFE"), "{bad} -> {e}");
        }
        assert!(!lib.join("_trash").exists());
        assert!(!lib.join(".hidden").exists());

        // ④ 与笔记目录互斥：清单里已有 `丙/病例`，建同名或建在其内部都拒绝
        let conn = manifest::open_and_migrate(&lib).unwrap();
        manifest::upsert_note(
            &conn,
            &manifest::ManifestNote {
                guid: "11111111-2222-3333-4444-555555555555".into(),
                title: "病例".into(),
                location: "/丙/".into(),
                created: "c".into(),
                data_modified: "m".into(),
                url: None,
                doc_type: None,
                has_attachment: false,
                package_size: 0,
                exported_path: "丙/病例".into(),
                exported_size: 0,
                exported_md5: String::new(),
                export_mode: crate::export::EXPORT_MODE_MD.into(),
                exported_at: "t".into(),
                origin: crate::manifest::ORIGIN_WIZNOTE.into(),
                content_format: crate::manifest::FORMAT_MARKDOWN.into(),
            },
        )
        .unwrap();
        drop(conn);
        std::fs::create_dir_all(lib.join("丙/病例")).unwrap();
        for bad in ["/丙/病例", "/丙/病例/子"] {
            let e = create_folder(&lib, &idx, bad).unwrap_err();
            assert!(e.contains("PATH_TAKEN"), "{bad} -> {e}");
        }
        // 目录不进清单：note 表仍只有那 1 篇
        let conn = manifest::open_readonly(&lib).unwrap();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM note", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
        drop(conn);
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// 库内删除空目录（GUI 目录树删除入口：delete_folder_cmd → 这里）：
    /// 只删空目录（磁盘 + 索引 folder 行），有笔记 / 非空 / 保留名 / 库根必须拒绝。
    #[test]
    fn test_delete_folder() {
        let lib = temp_dir("del-folder");
        let idx = lib.join("test-index.db");
        {
            let conn = rusqlite::Connection::open(&idx).unwrap();
            conn.execute_batch(
                "CREATE TABLE folder(path TEXT PRIMARY KEY, name TEXT NOT NULL, \
                 parent TEXT NOT NULL DEFAULT '', pos INTEGER);",
            )
            .unwrap();
        }
        create_folder(&lib, &idx, "甲/乙").unwrap();
        create_folder(&lib, &idx, "甲/丙").unwrap();

        // ① 成功：删磁盘空目录 + 删索引行（含父链保留、无子行残留）
        assert_eq!(delete_folder(&lib, &idx, "/甲/乙/").unwrap(), "/甲/乙/");
        assert!(!lib.join("甲/乙").exists());
        {
            let conn = rusqlite::Connection::open(&idx).unwrap();
            let paths: Vec<String> = conn
                .prepare("SELECT path FROM folder ORDER BY path")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(paths, vec!["/甲/".to_string(), "/甲/丙/".to_string()]);
        }
        // 幂等：再删一次（磁盘已无、索引已无）仍成功
        assert_eq!(delete_folder(&lib, &idx, "甲/乙").unwrap(), "/甲/乙/");

        // ② 非空：有文件 / 有空子目录 都拒绝，且磁盘与索引原样保留
        std::fs::write(lib.join("甲/丙/留.txt"), b"x").unwrap();
        let e = delete_folder(&lib, &idx, "甲/丙").unwrap_err();
        assert!(e.contains("FOLDER_NOT_EMPTY"), "{e}");
        assert!(lib.join("甲/丙/留.txt").is_file());
        std::fs::remove_file(lib.join("甲/丙/留.txt")).unwrap();
        std::fs::create_dir(lib.join("甲/丙/子")).unwrap();
        let e = delete_folder(&lib, &idx, "甲/丙").unwrap_err();
        assert!(e.contains("FOLDER_NOT_EMPTY"), "{e}");
        std::fs::remove_dir(lib.join("甲/丙/子")).unwrap();

        // ③ 仅含 .DS_Store：视为空，清掉后删除
        std::fs::write(lib.join("甲/丙/.DS_Store"), b"x").unwrap();
        assert_eq!(delete_folder(&lib, &idx, "甲/丙").unwrap(), "/甲/丙/");
        assert!(!lib.join("甲/丙").exists());

        // ④ 清单里有笔记（含子目录）⇒ 拒绝
        let conn = manifest::open_and_migrate(&lib).unwrap();
        manifest::upsert_note(
            &conn,
            &manifest::ManifestNote {
                guid: "22222222-3333-4444-5555-666666666666".into(),
                title: "病例".into(),
                location: "/丁/".into(),
                created: "c".into(),
                data_modified: "m".into(),
                url: None,
                doc_type: None,
                has_attachment: false,
                package_size: 0,
                exported_path: "丁/病例".into(),
                exported_size: 0,
                exported_md5: String::new(),
                export_mode: crate::export::EXPORT_MODE_MD.into(),
                exported_at: "t".into(),
                origin: crate::manifest::ORIGIN_WIZNOTE.into(),
                content_format: crate::manifest::FORMAT_MARKDOWN.into(),
            },
        )
        .unwrap();
        drop(conn);
        std::fs::create_dir_all(lib.join("丁")).unwrap();
        let e = delete_folder(&lib, &idx, "丁").unwrap_err();
        assert!(e.contains("FOLDER_NOT_EMPTY"), "{e}");
        assert!(lib.join("丁").is_dir());

        // ⑤ 保留/隐藏/库根/越界：拒绝
        for bad in ["/", "/_trash/x", "/.hidden", "/../x"] {
            let e = delete_folder(&lib, &idx, bad).unwrap_err();
            assert!(e.contains("PATH_UNSAFE"), "{bad} -> {e}");
        }

        // ⑥ 幽灵空目录（索引有行、磁盘已无）⇒ 只清索引行
        {
            let conn = rusqlite::Connection::open(&idx).unwrap();
            conn.execute(
                "INSERT INTO folder(path, name, parent) VALUES ('/幽灵/', '幽灵', '')",
                [],
            )
            .unwrap();
        }
        assert_eq!(delete_folder(&lib, &idx, "幽灵").unwrap(), "/幽灵/");
        let conn = rusqlite::Connection::open(&idx).unwrap();
        let n: i64 = conn
            .query_row(
                "SELECT count(*) FROM folder WHERE path = '/幽灵/'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0);
        drop(conn);
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// 附件入库：拷贝、幂等跳过、缺失计数、tier0 跳过、**落点进库内保留区**（A1'）
    #[test]
    fn test_import_attachments() {
        let lib = temp_dir("imp-lib");
        let src = temp_dir("imp-src");
        std::fs::create_dir_all(src.join("attachments")).unwrap();
        std::fs::write(src.join("attachments/{g}a.log"), b"hello").unwrap();
        // Tier4：源布局里本就在 `_unlinked_attachments/`，落库后应原样保留
        std::fs::create_dir_all(src.join("_unlinked_attachments")).unwrap();
        std::fs::write(src.join("_unlinked_attachments/{g}u.log"), b"unlinked").unwrap();

        let conn = manifest::open_and_migrate(&lib).unwrap();
        for (fp, size, tier) in [
            ("attachments/{g}a.log", 5i64, 1i64),
            ("attachments/{g}missing.log", 5, 1),
            ("_unlinked_attachments/{g}u.log", 8, 4),
            ("db-missing:gg", 0, 0),
        ] {
            conn.execute(
                "INSERT OR REPLACE INTO attachment(file_path, display_name, size, tier, document_guid, source)
                 VALUES (?1, ?1, ?2, ?3, NULL, 'db-record')",
                rusqlite::params![fp, size, tier],
            )
            .unwrap();
        }
        let rep = import_attachments(&lib, &src, &conn).unwrap();
        assert_eq!((rep.copied, rep.missing), (2, 1), "Tier1 + Tier4 各拷一份，1 个源缺失");
        // A1'：Tier1–3 落库内保留区 `_attachments/`，**不得**落库根顶层 `attachments/`
        assert!(lib.join("_attachments/{g}a.log").is_file(), "Tier1 附件应落 _attachments/");
        assert_eq!(std::fs::read(lib.join("_attachments/{g}a.log")).unwrap(), b"hello");
        assert!(
            !lib.join("attachments").exists(),
            "库根不得出现顶层 attachments/（与笔记目录树/同步根同级）"
        );
        // Tier4 的 file_path 本就在保留区 → 原样落
        assert!(lib.join("_unlinked_attachments/{g}u.log").is_file(), "Tier4 附件应原样落 _unlinked_attachments/");
        // 幂等重跑：尺寸一致 → 跳过
        let rep2 = import_attachments(&lib, &src, &conn).unwrap();
        assert_eq!((rep2.copied, rep2.skipped), (0, 2));
        std::fs::remove_dir_all(&lib).unwrap();
        std::fs::remove_dir_all(&src).unwrap();
    }

    // ---------------------------------------------------------------- P2 写路径测试

    /// 写测试串行化：写路径共用**进程级**全局锁（`sync::try_acquire` 的 AtomicBool），
    /// 并行跑多个写测试会互相判 LOCK_BUSY。这里显式串行（不依赖 RUST_TEST_THREADS）。
    /// 闸门本身是**跨模块共用**的（`super::test_write_lock`）：只读端护栏测试同样要取写锁。
    fn write_test_lock() -> std::sync::MutexGuard<'static, ()> {
        super::test_write_lock()
    }

    /// 落一篇 **v7 目录形态**的库内笔记：`{dir}/note.md`（+ 可选 `index_files/`、`attachments/`）。
    /// 返回**文件表**（`rel_path` 相对于 `dir`）。
    fn write_note_dir(dir: &Path, md: &str, with_assets: bool) -> Vec<manifest::NoteFile> {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(manifest::NOTE_BODY), md.as_bytes()).unwrap();
        let mut rels = vec![manifest::NOTE_BODY.to_string()];
        if with_assets {
            for (n, c) in [
                ("index_files/a.css", "body{color:red}"),
                ("index_files/b.js", "console.log(1)"),
                ("index_files/img/c.png", "PNGDATA"),
                ("attachments/innernote.txt", "inner-attachment"),
            ] {
                let p = dir.join(n);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(&p, c.as_bytes()).unwrap();
                rels.push(n.to_string());
            }
        }
        file_rows(dir, &rels)
    }

    /// 从磁盘 stat 出文件表（不写清单）；按传入顺序返回
    fn file_rows(dir: &Path, rels: &[String]) -> Vec<manifest::NoteFile> {
        rels.iter()
            .map(|r| {
                let p = dir.join(r);
                manifest::NoteFile::new(
                    r,
                    std::fs::metadata(&p).unwrap().len() as i64,
                    &manifest::md5_file(&p).unwrap(),
                )
            })
            .collect()
    }

    /// 目录内全部文件（库内相对路径，排序）—— 测试里的"条目清单"就是它
    fn dir_files(dir: &Path) -> Vec<String> {
        fn walk(base: &Path, cur: &Path, out: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(cur) else { return };
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(base, &p, out);
                } else if let Ok(rel) = p.strip_prefix(base) {
                    out.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    /// 清单里的**目录摘要**（= 文件表摘要）——v7 里替代旧口径的 `md5_file(zip)`
    fn digest_of(lib: &Path, guid: &str) -> String {
        let conn = manifest::open_and_migrate(lib).unwrap();
        manifest::note_digest(&manifest::load_note_files_one(&conn, guid).unwrap())
    }

    /// 清单里的**目录体积和**（= 文件表 sum(size)）
    fn size_of_note(lib: &Path, guid: &str) -> i64 {
        let conn = manifest::open_and_migrate(lib).unwrap();
        manifest::load_note_files_one(&conn, guid)
            .unwrap()
            .iter()
            .map(|f| f.size)
            .sum()
    }

    /// 写清单行 + 文件表（v7：`exported_path` = 目录，`exported_md5` = 目录摘要）
    fn seed_note(
        conn: &Connection,
        guid: &str,
        title: &str,
        location: &str,
        rel_dir: &str,
        files: &[manifest::NoteFile],
        mode: &str,
    ) {
        let size: i64 = files.iter().map(|f| f.size).sum();
        manifest::upsert_note(
            conn,
            &manifest::ManifestNote {
                guid: guid.into(),
                title: title.into(),
                location: location.into(),
                created: "2024-01-01 00:00:00".into(),
                data_modified: "2024-01-02 00:00:00".into(),
                url: None,
                doc_type: None,
                has_attachment: false,
                package_size: size,
                exported_path: rel_dir.into(),
                exported_size: size,
                exported_md5: manifest::note_digest(files),
                export_mode: mode.into(),
                exported_at: "2024-01-02 00:00:00Z".into(),
                origin: crate::manifest::ORIGIN_WIZNOTE.into(),
                content_format: crate::manifest::FORMAT_MARKDOWN.into(),
            },
        )
        .unwrap();
        manifest::replace_note_files(conn, guid, files).unwrap();
    }

    /// 最小可写 **md 库**：2 篇目录形态笔记（一篇带 index_files/）+ 清单 + 派生索引。
    /// v7 起库内正文恒为 `note.md`，故 native 与 md 两个 helper 合流。
    fn mk_writable_md_lib(tag: &str) -> (PathBuf, PathBuf, String, String) {
        mk_writable_lib(tag)
    }

    /// 最小可写库：2 篇目录笔记（一篇带 index_files/ 与附件条目）+ 清单 + 派生索引
    fn mk_writable_lib(tag: &str) -> (PathBuf, PathBuf, String, String) {
        let d = temp_dir(tag);
        let g1 = "11111111-1111-1111-1111-111111111111".to_string();
        let g2 = "22222222-2222-2222-2222-222222222222".to_string();
        let f1 = write_note_dir(&d.join("工作/笔记一"), "# 笔记一\n\n苹果 banana\n", true);
        let f2 = write_note_dir(&d.join("工作/笔记二"), "# 笔记二\n\n橙子 orange\n", false);
        let conn = manifest::open_and_migrate(&d).unwrap();
        manifest::set_meta(&conn, "export_mode", crate::export::EXPORT_MODE_MD).unwrap();
        seed_note(&conn, &g1, "笔记一", "/工作/", "工作/笔记一", &f1, "md");
        seed_note(&conn, &g2, "笔记二", "/工作/", "工作/笔记二", &f2, "md");
        drop(conn);
        let index_db = d.join("derived.db");
        let resolver = std::sync::Arc::new(LibraryResolver::new(d.clone()).unwrap());
        crate::indexer::build_library_index(&d, resolver, &index_db, &|_, _| {}).unwrap();
        (d, index_db, g1, g2)
    }

    #[test]
    fn init_empty_library_manifest_rebuilds_stale_index() {
        // 回归「复活又消失」bug：库有 2 篇笔记 + 派生索引；用户清空库根（清单+zip 全删）
        // → 索引幸存于库根之外仍是旧内容 → 空库初始化必须把索引一并清成 0 行，
        //   否则树/列表立刻读出已删笔记，点开报「笔记包不存在」
        let (d, _idx_in_lib, _g1, _g2) = mk_writable_lib("init_empty_regress");
        // 把派生索引建到「库根之外」的路径（模拟 ~/.zhiluo/index-{hash8}.db）
        let out_idx = temp_dir("init_empty_regress_out").join("index-out.db");
        let resolver = std::sync::Arc::new(LibraryResolver::new(d.clone()).unwrap());
        crate::indexer::build_library_index(&d, resolver, &out_idx, &|_, _| {}).unwrap();
        // 清空库根：清单 + 笔记 zip（derived.db 是 helper 建在库内的，一并删）
        std::fs::remove_file(manifest::manifest_path(&d)).unwrap();
        std::fs::remove_dir_all(d.join("工作")).unwrap();
        std::fs::remove_file(d.join("derived.db")).unwrap();
        // bug 现场：索引仍是旧的 2 行，而库根已空
        {
            let c = Connection::open(&out_idx).unwrap();
            assert_eq!(
                c.query_row("SELECT count(*) FROM note", [], |r| r.get::<_, i64>(0))
                    .unwrap(),
                2
            );
        }
        // 空库初始化：清单重建为空 + 索引同步清零
        init_empty_library_manifest(&d, &out_idx).unwrap();
        assert!(manifest::manifest_path(&d).is_file());
        let m = Connection::open(manifest::manifest_path(&d)).unwrap();
        assert_eq!(
            m.query_row("SELECT count(*) FROM note", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        let c = Connection::open(&out_idx).unwrap();
        assert_eq!(
            c.query_row("SELECT count(*) FROM note", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn init_empty_library_manifest_refuses_no_manifest_dir() {
        // 有 zip 无清单 = no_manifest：绝不凭空造清单（zip 会变孤儿），必须 manifest-rebuild
        let d = temp_dir("init_empty_refuse");
        std::fs::create_dir_all(d.join("工作")).unwrap();
        std::fs::create_dir_all(d.join("工作/笔记")).unwrap();
        std::fs::write(d.join("工作/笔记/note.md"), "# 笔记\n\n").unwrap();
        let out_idx = temp_dir("init_empty_refuse_out").join("index-out.db");
        let err = init_empty_library_manifest(&d, &out_idx).unwrap_err();
        assert!(err.contains("LIBRARY_NOT_EMPTY"), "实际: {err}");
        assert!(!manifest::manifest_path(&d).is_file());
    }

    fn fts_hits(index_db: &Path, kw: &str) -> i64 {        let conn = Connection::open(index_db).unwrap();
        conn.query_row(
            "SELECT count(*) FROM note_fts WHERE note_fts MATCH ?1",
            [format!("\"{kw}\"")],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// §9.5 / T9：同体积换内容（外部篡改 / 半写状态）必须被发现。
    ///
    /// v7 的轻量档也不再只看体积：体积相符时先走 `_state/local.db` 的 stat 预筛，
    /// 缓存缺失或 mtime 变 ⇒ 重算 md5 —— 所以“同体积换内容”同样报 `MD5 不符`；
    /// 只有“连 mtime 都没变且缓存可信”的极端篡改才需要深度档兜底。
    #[test]
    fn test_invariants_detect_same_size_content_swap() {
        let _s = write_test_lock();
        let (lib, _idx, g1, _g2) = mk_writable_lib("inv");
        let body = lib.join("工作/笔记一/note.md");
        let orig_bytes = std::fs::read(&body).unwrap();
        let row = {
            let conn = manifest::open_and_migrate(&lib).unwrap();
            load_note_row(&conn, &g1).unwrap()
        };
        assert_eq!(row.exported_md5.len(), 32, "清单里的 exported_md5 是目录摘要");

        // 同体积换内容：末字节取反
        let mut tampered = orig_bytes.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        std::fs::write(&body, &tampered).unwrap();
        assert_eq!(tampered.len(), orig_bytes.len(), "前提：体积必须相同");

        let conn = manifest::open_and_migrate(&lib).unwrap();
        let light = manifest::check_invariants(&conn, &lib).unwrap();
        assert!(
            light.iter().any(|w| w.contains("MD5 不符") && w.contains("笔记一")),
            "轻量档必须（通过 stat 预筛）发现该文件与清单不符: {light:?}"
        );
        let deep = manifest::check_invariants_deep(&conn, &lib).unwrap();
        assert!(
            deep.iter().any(|w| w.contains("MD5 不符") && w.contains("笔记一")),
            "深度档必须发现该篇与清单不符: {deep:?}"
        );

        // 复原 → 重新与清单相符（文件表逐文件 md5 才是 v7 的比对口径）
        std::fs::write(&body, &orig_bytes).unwrap();
        let body_md5 = {
            let conn = manifest::open_and_migrate(&lib).unwrap();
            manifest::load_note_files_one(&conn, &g1)
                .unwrap()
                .into_iter()
                .find(|f| f.rel_path == manifest::NOTE_BODY)
                .unwrap()
                .md5
        };
        assert_eq!(
            manifest::md5_file(&body).unwrap(),
            body_md5,
            "复原后正文应重新与文件表相符"
        );
        // 但文件表存的是逐文件 md5，目录摘要要对整张表重算
        let conn = manifest::open_and_migrate(&lib).unwrap();
        let files = manifest::load_note_files_one(&conn, &g1).unwrap();
        assert_eq!(manifest::note_digest(&files), row.exported_md5);
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// T2/T4：编辑正文 → 原子落盘 `note.md` + 清单事务（行 rev / 目录摘要 / 文件表）
    /// + 单篇索引增量。v7 库内正文恒为 `note.md`，目录内其它文件一个不动。
    #[test]
    fn test_save_note_body_transaction_and_index() {
        let _s = write_test_lock();
        let (lib, index_db, g1, _g2) = mk_writable_lib("save");
        let dir = lib.join("工作/笔记一");
        let names_before = dir_files(&dir);
        assert_eq!(names_before.len(), 5, "note.md + 3 个 index_files/ + 1 个 attachments/");
        let others_before: Vec<(String, Vec<u8>)> = names_before
            .iter()
            .filter(|n| n.as_str() != manifest::NOTE_BODY)
            .map(|n| (n.clone(), std::fs::read(dir.join(n)).unwrap()))
            .collect();
        // 注：note_fts 是 FTS5 **trigram** 分词 → 检索词至少 3 个字符（中文同）
        assert_eq!(fts_hits(&index_db, "banana"), 1, "写前可检索原文");

        let md = "# 笔记一\n\n苹果 grape 葡萄\n\n```sh\nls\n```\n";
        let rep = save_note_body(&lib, &index_db, &g1, md).unwrap();
        assert_eq!(rep.op, OP_SAVE_MD, "v7 写路径只有 md 一种形态");
        assert!(rep.index_updated, "索引应随写更新: {:?}", rep.warnings);
        assert_eq!(rep.revision, 1, "行级 revision 写入即 +1");
        // v6：库内写**不铸版** —— `meta.revision` 只在云同步上行提交点推进（§6.3 ②）
        assert_eq!(rep.manifest_revision, 0, "库内写不得推进清单版本");

        // 落盘字节：note.md 逐字节等于传入 md（无 BOM）；目录内其它文件一个不少、一个不变
        let raw = std::fs::read(dir.join(manifest::NOTE_BODY)).unwrap();
        assert!(!raw.starts_with(&[0xEF, 0xBB, 0xBF]), "md 正文不得带 BOM");
        assert_eq!(String::from_utf8(raw).unwrap(), md, "正文应逐字节等于传入 md");
        assert_eq!(dir_files(&dir), names_before, "只改正文，不得增删目录内文件");
        for (n, b) in &others_before {
            assert_eq!(&std::fs::read(dir.join(n)).unwrap(), b, "文件 {n} 必须逐字节不变");
        }
        assert!(
            !dir.join(format!(".zhiluo-{}.tmp", manifest::NOTE_BODY)).exists(),
            "原子写应清掉同目录 tmp"
        );

        // 清单事务：目录摘要/体积与文件表一致、逐文件 md5 来自磁盘、data_modified 刷新
        let conn = manifest::open_and_migrate(&lib).unwrap();
        let row = load_note_row(&conn, &g1).unwrap();
        let files = manifest::load_note_files_one(&conn, &g1).unwrap();
        assert_eq!(files.len(), 5, "文件表与目录内文件一一对应");
        assert_eq!(row.exported_md5, manifest::note_digest(&files), "清单存的是目录摘要");
        assert_eq!(row.exported_size, files.iter().map(|f| f.size).sum::<i64>());
        for f in &files {
            assert_eq!(
                f.md5,
                manifest::md5_file(&dir.join(&f.rel_path)).unwrap(),
                "文件表 md5 必须来自磁盘: {}",
                f.rel_path
            );
        }
        assert_eq!(files.iter().filter(|f| f.is_body).count(), 1, "is_body 恰好一行");
        assert_eq!(
            files.iter().find(|f| f.is_body).unwrap().rel_path,
            manifest::NOTE_BODY,
            "is_body 必须是 note.md"
        );
        assert_ne!(row.data_modified, "2024-01-02 00:00:00", "data_modified 应刷新");
        let db_mod: String = conn
            .query_row("SELECT data_modified FROM note WHERE guid=?1", [&g1], |r| r.get(0))
            .unwrap();
        assert_eq!(db_mod, rep.data_modified, "报告与清单行的 data_modified 须一致");
        assert_eq!(manifest::load_note_revision(&conn, &g1).unwrap(), Some(1));
        // §6.3 ②（**回归闩，最重要的一条**）：库内写**不得**改动这两样"云端铸造物"
        assert_eq!(
            manifest::get_meta(&conn, "revision").unwrap().as_deref(),
            Some("0"),
            "库内写不得改动 meta.revision（DDL 把它播种为 0；加回 bump_revision 即变 1 ⇒ FAILED）"
        );
        assert_eq!(
            manifest::load_note_synced_revisions(&conn).unwrap().get(&g1).copied().unwrap_or(0),
            0,
            "库内写不得改动 note.synced_revision"
        );
        // §6.3 ①：但**必须**置脏闩 —— 否则这一版永远上不了云
        assert!(
            manifest::load_unsynced_note_guids(&conn).unwrap().contains(&g1),
            "库内写必须置脏闩"
        );
        assert!(
            manifest::check_invariants(&conn, &lib).unwrap().is_empty(),
            "写后清单自检必须零告警"
        );

        // T4：写完**立刻**用新解析器读 → 新内容；索引 FTS 命中新词、旧词消失
        assert_eq!(fts_hits(&index_db, "grape"), 1, "新词可检索");
        assert_eq!(fts_hits(&index_db, "banana"), 0, "旧正文已换掉");
        let idx = Connection::open(&index_db).unwrap();
        let (title, folder): (String, String) = idx
            .query_row(
                "SELECT title, folder FROM note_fts WHERE guid=?1",
                [&g1],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((title.as_str(), folder.as_str()), ("笔记一", "/工作/"));
        let n: i64 = idx
            .query_row("SELECT count(*) FROM note WHERE guid=?1", [&g1], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "索引不得出现重复行");

        // 第二次写：行 rev 继续递增（单调）
        let rep2 = save_note_body(&lib, &index_db, &g1, "# 笔记一\n\n苹果 grape 葡萄2\n").unwrap();
        assert_eq!(rep2.revision, 2);
        assert_eq!(rep2.manifest_revision, 0, "第二次写同样不铸版（行计数器与版本号是两码事）");

        // 空正文 / 宿主引用 → 拒绝，且库不变（R12）
        let before = std::fs::read(dir.join(manifest::NOTE_BODY)).unwrap();
        assert!(save_note_body(&lib, &index_db, &g1, "   \n ").unwrap_err().contains("EMPTY_MD"));
        assert!(save_note_body(&lib, &index_db, &g1, "见 wiznote://g/x")
            .unwrap_err()
            .contains("MD_HOST_REF"));
        // v7：HTML 正文一律拒绝（库内没有 index.html 语义，绝不猜测改写）
        let err = save_note_html(&lib, &index_db, &g1, "<html><body>x</body></html>").unwrap_err();
        assert!(err.starts_with("NOTE_BODY_FORMAT"), "{err}");
        assert_eq!(
            std::fs::read(dir.join(manifest::NOTE_BODY)).unwrap(),
            before,
            "拒绝路径不得改动文件"
        );
        // 未知 guid → NOTE_NOT_FOUND
        assert!(save_note_body(&lib, &index_db, "00000000-0000-0000-0000-000000000000", "# x\n")
            .unwrap_err()
            .contains("NOTE_NOT_FOUND"));
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// 断言"刚刚那次库内写 ① 置了闩、② 没动 `meta.revision`"。
    ///
    /// `keeps_synced_revision` = 该写是否**保留**原有的 `note.synced_revision`。
    /// 只有 `restore_note` 传 `false`：它写的是**新建行**（行刚从墓碑还原回来），云端铸造号
    /// 无从得知（墓碑快照里**不含**该列，它刻意不在 `NoteRow` 里），故按 DDL 默认落 0 ——
    /// 语义是"这一版还没进过云端"，提交点会补上。这是 §6.3 ② 的**唯一**例外，且方向安全：
    /// 它把铸造号**归零**（判据侧只会更保守：可能多留一份远端版副本），**不会**像
    /// `bump_revision` 那样把它推高（那才会把判据顶成恒假）。
    /// 其余写路径改的都是**已存在的行**，一律不得碰这一列。
    fn assert_latch_set_and_no_mint(
        lib: &Path,
        guid: &str,
        before: &(u64, std::collections::HashMap<String, i64>),
        keeps_synced_revision: bool,
        what: &str,
    ) {
        let c = manifest::open_and_migrate(lib).unwrap();
        assert_eq!(
            manifest::current_revision(&c),
            before.0,
            "{what}：不得改动 meta.revision（§6.3 ②）"
        );
        let now = manifest::load_note_synced_revisions(&c).unwrap().get(guid).copied().unwrap_or(0);
        if keeps_synced_revision {
            assert_eq!(
                now,
                before.1.get(guid).copied().unwrap_or(0),
                "{what}：不得改动 note.synced_revision（§6.3 ②）"
            );
        } else {
            assert_eq!(now, 0, "{what}：新建行 ⇒ 铸造号归 0（未知，提交点补）");
        }
        assert!(
            manifest::load_unsynced_note_guids(&c).unwrap().contains(guid),
            "{what}：必须置脏闩（§6.3 ①）"
        );
    }

    /// **§6.3 ①②（承重表里最重要的一条）**：库内**任何**写 —— 改正文 / 改名 / 搬家 / 删除 /
    /// 恢复 —— 都必须 ① 置脏闩、② **不动** `meta.revision` 与 `note.synced_revision`
    /// （`restore_note` 的 `synced_revision` 归 0 是唯一例外，理由见下方助手文档）。
    ///
    /// 为什么它是回归闩：v6 之前每条写路径都调 `bump_revision()`，"本地改过一版"会被自己的
    /// 计数器顶成"与远端持平"，同步判据于是恒假 —— D 轮那两处真 bug 的共同原形。
    /// **变异检查**：把 `bump_revision()` 加回**任何一条**写路径 → 本测试必 FAILED。
    #[test]
    fn test_write_path_sets_latch_and_never_mints() {
        let _s = write_test_lock();
        let (lib, index_db, g1, g2) = mk_writable_lib("latch");

        // 起点：fixture 从未铸过版
        {
            let c = manifest::open_and_migrate(&lib).unwrap();
            assert_eq!(
                manifest::get_meta(&c, "revision").unwrap().as_deref(),
                Some("0"),
                "fixture 从未铸过版（DDL 把 revision 播种为 0）"
            );
        }
        // 先"提交一次"把闩清干净（用提交点的 API，不模拟：`bump_revision` 本来就是它的动作），
        // 这样后面每个操作各自证明"是**它**置的闩"，而不是继承 fixture 的初值。
        {
            let c = manifest::open_and_migrate(&lib).unwrap();
            let rev = manifest::bump_revision(&c, "t").unwrap();
            manifest::mark_notes_synced(&c, &[g1.clone(), g2.clone()], rev).unwrap();
            manifest::recompute_watermarks(&c).unwrap();
        }
        let baseline = {
            let c = manifest::open_and_migrate(&lib).unwrap();
            (manifest::current_revision(&c), manifest::load_note_synced_revisions(&c).unwrap())
        };
        {
            let c = manifest::open_readonly(&lib).unwrap();
            assert!(manifest::load_unsynced_note_guids(&c).unwrap().is_empty(), "清闩后应无待上行项");
        }

        // ---- ① 改正文 ----
        save_note_body(&lib, &index_db, &g1, "# 笔记一\n\n改过正文\n").unwrap();
        assert_latch_set_and_no_mint(&lib, &g1, &baseline, true, "改正文");

        // ---- ② 改名（只动元信息 ⇒ 对应为知 `INFO_CHANGED` 那一支）----
        rename_note(&lib, &index_db, &g2, "新的标题").unwrap();
        assert_latch_set_and_no_mint(&lib, &g2, &baseline, true, "改名");

        // ---- ③ 搬家 ----
        move_note(&lib, &index_db, &g2, "/别处/").unwrap();
        assert_latch_set_and_no_mint(&lib, &g2, &baseline, true, "搬家");

        // ---- ④ 删除：行进墓碑 ⇒ 闩落在"墓碑未发布"这一维 ----
        delete_note(&lib, &index_db, &g1).unwrap();
        {
            let c = manifest::open_and_migrate(&lib).unwrap();
            assert!(
                manifest::load_unpublished_tombstone_guids(&c).unwrap().contains(&g1),
                "删除必须在墓碑上留下未发布的印记（删除维度的闩）"
            );
            assert_eq!(
                manifest::current_revision(&c),
                baseline.0,
                "删除不得改动 meta.revision（§6.3 ②）"
            );
        }

        // ---- ⑤ 恢复：行回 note 表 ⇒ 必须带闩回来（铸造号归 0：新建行，见助手文档）----
        restore_note(&lib, &index_db, &g1).unwrap();
        assert_latch_set_and_no_mint(&lib, &g1, &baseline, false, "恢复");
    }

    /// T3/§4.4：写锁与同步共用 → 正忙时明确报 LOCK_BUSY（不排队静默）
    #[test]
    fn test_write_lock_busy() {
        let _s = write_test_lock();
        let (lib, index_db, g1, _g2) = mk_writable_lib("lock");
        let guard = crate::sync::try_acquire(&lib).unwrap();
        assert!(guard.is_some(), "首次取锁应成功");
        let err = save_note_body(&lib, &index_db, &g1, "# x\n").unwrap_err();
        assert!(err.contains("LOCK_BUSY"), "{err}");
        assert!(delete_note(&lib, &index_db, &g1).unwrap_err().contains("LOCK_BUSY"));
        drop(guard);
        // 锁释放后可正常写
        assert!(save_note_body(&lib, &index_db, &g1, "# ok\n").is_ok());
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// T6：重命名 / 移动 —— 路径与清单一致、解析器 reload 生效、索引目录树补齐、撞名加 guid8
    #[test]
    fn test_rename_and_move() {
        let _s = write_test_lock();
        let (lib, index_db, g1, g2) = mk_writable_lib("mv");

        // 重命名（同名净化后仍唯一 → 直接换名）
        let rep = rename_note(&lib, &index_db, &g1, "笔记一改名").unwrap();
        assert_eq!(rep.op, OP_RENAME);
        assert_eq!(rep.exported_path, "工作/笔记一改名");
        assert!(lib.join(&rep.exported_path).is_dir());
        assert!(!lib.join("工作/笔记一").exists(), "旧路径目录必须已搬走");
        // 内容不变 → 目录摘要不变（只有元数据变，零对象上传，§9.1）
        assert_eq!(rep.exported_md5, digest_of(&lib, &g1), "改名不得改动目录摘要");
        // 解析器 reload 后命中新路径（T4）
        let r = LibraryResolver::new(lib.clone()).unwrap();
        assert_eq!(r.resolve(&g1), Some(NoteArtifact::Dir(lib.join("工作/笔记一改名"))));
        // 索引同步：标题新、无重复行
        assert_eq!(fts_hits(&index_db, "笔记一改名"), 1);

        // 撞名：把第二篇改成同一标题 → 追加 guid 前 8 位
        let rep2 = rename_note(&lib, &index_db, &g2, "笔记一改名").unwrap();
        assert_eq!(rep2.exported_path, format!("工作/笔记一改名_{}", &g2[..8]));

        // 移动到新目录
        let rep3 = move_note(&lib, &index_db, &g1, "生活/子目录").unwrap();
        assert_eq!(rep3.op, OP_MOVE);
        assert_eq!(rep3.exported_path, "生活/子目录/笔记一改名");
        assert!(lib.join(&rep3.exported_path).is_dir());
        assert_eq!(rep3.revision, 2, "rename/move 也算一次写入（该篇修订号单调递增）");
        // 空目录被清理（原 /工作/ 仍留有另一篇 → 不应被删）
        assert!(lib.join("工作").is_dir());
        // 索引：folder 祖先补齐 + location 更新
        let idx = Connection::open(&index_db).unwrap();
        let loc: String = idx
            .query_row("SELECT location FROM note WHERE guid=?1", [&g1], |r| r.get(0))
            .unwrap();
        assert_eq!(loc, "/生活/子目录/");
        let folders: i64 = idx
            .query_row("SELECT count(*) FROM folder WHERE path IN ('/生活/','/生活/子目录/')", [], |r| r.get(0))
            .unwrap();
        assert_eq!(folders, 2, "新 location 的目录祖先应补进 folder");
        // 清单自检零告警（旧路径无孤儿、新路径有行）
        let conn = manifest::open_and_migrate(&lib).unwrap();
        assert!(manifest::check_invariants(&conn, &lib).unwrap().is_empty(), "移动后不得留孤儿");

        // 非法的 location 段被拒
        assert!(move_note(&lib, &index_db, &g1, "../etc").unwrap_err().contains("PATH_UNSAFE"));
        assert!(rename_note(&lib, &index_db, &g1, "  ").unwrap_err().contains("EMPTY_TITLE"));
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// 病例改患者姓名：标题与目录必须一次换掉（GUI 保存路径的后端契约）
    #[test]
    fn test_rename_case_moves_directory_atomically() {
        let _s = write_test_lock();
        let (lib, index_db, g1, _g2) = mk_writable_lib("case-mv");

        let rep = rename_and_move_note(
            &lib,
            &index_db,
            &g1,
            "王秀兰 · 第1诊 · 腰痛",
            "针灸病例/王秀兰",
        )
        .unwrap();

        // 标题变了 ⇒ 记 rename（与 objstore/local.rs 的判定同口径）
        assert_eq!(rep.op, OP_RENAME);
        assert_eq!(rep.exported_path, "针灸病例/王秀兰/王秀兰 · 第1诊 · 腰痛");
        assert!(lib.join(&rep.exported_path).is_dir(), "目录必须真的搬到新姓名下");
        assert!(!lib.join("工作/笔记一").exists(), "旧姓名目录不得残留");

        // 清单的 title 与 location 同时更新；只改一个就会留下「标题新、目录旧」
        let conn = manifest::open_and_migrate(&lib).unwrap();
        let row = manifest::load_one_note(&conn, &g1).unwrap().unwrap();
        assert_eq!(row.title, "王秀兰 · 第1诊 · 腰痛");
        assert_eq!(row.location, "/针灸病例/王秀兰/");
        assert!(manifest::check_invariants(&conn, &lib).unwrap().is_empty());
        // 只动元数据 ⇒ 目录摘要不变，零对象上传
        assert_eq!(rep.exported_md5, digest_of(&lib, &g1));
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// T7：删除 → 文件入 `_trash/{日期}/`、墓碑三件套、索引删行、自检零告警
    #[test]
    fn test_delete_note_to_trash() {
        let _s = write_test_lock();
        let (lib, index_db, g1, _g2) = mk_writable_lib("del");
        let today = crate::sync::today_utc();
        let rep = delete_note(&lib, &index_db, &g1).unwrap();
        assert_eq!(rep.op, OP_DELETE);
        assert_eq!(rep.exported_path, "工作/笔记一");
        let trashed = lib.join("_trash").join(&today).join("工作").join("笔记一");
        assert!(trashed.is_dir(), "笔记目录应移入 {}", trashed.display());
        assert!(trashed.join(manifest::NOTE_BODY).is_file(), "回收站内仍是一篇完整目录");
        assert!(!lib.join("工作/笔记一").exists());
        assert!(lib.join("工作/笔记二").is_dir(), "同目录另一篇不得受影响");

        let conn = manifest::open_and_migrate(&lib).unwrap();
        assert!(load_note_row(&conn, &g1).unwrap_err().contains("NOTE_NOT_FOUND"));
        let (title, size, md5, files_json): (String, i64, String, Option<String>) = conn
            .query_row(
                "SELECT title, size, exported_md5, files_json FROM deleted WHERE guid=?1",
                [&g1],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(title, "笔记一");
        assert!(size > 0 && md5.len() == 32, "墓碑须带 size/md5（回收站展示与恢复核对用）");
        // v7：墓碑同时存文件表快照 —— 恢复时连逐文件 md5/快照一起还原
        let files: Vec<manifest::NoteFile> =
            serde_json::from_str(files_json.as_deref().unwrap_or("[]")).unwrap();
        assert_eq!(files.len(), 5, "墓碑必须带完整文件表: {files_json:?}");
        assert_eq!(manifest::note_digest(&files), md5, "墓碑摘要 = 文件表目录摘要");
        // §6.3 ②：库内**删除**同样不铸版 —— fixture 从未铸过版，故仍是"未设置"
        // （把 `bump_revision` 加回删除路径 → 这里会变成 Some("1")，必 FAILED）
        assert_eq!(
            manifest::get_meta(&conn, "revision").unwrap().as_deref(),
            Some("0"),
            "库内删除不得改动 meta.revision（播种 0；加回 bump_revision 即 FAILED）"
        );
        // `_trash/` 是系统保留区 → 其下的笔记目录/文件夹不算孤儿（否则每次删除都会误报）
        assert!(
            manifest::check_invariants(&conn, &lib).unwrap().is_empty(),
            "删除后清单自检必须零告警（_trash 不入孤儿统计）"
        );
        // 索引：该篇已移除（用 ≥3 字符的词，「苹果」是 2 汉字 → trigram 恒 0，测不出东西）
        assert_eq!(fts_hits(&index_db, "banana"), 0);
        let idx = Connection::open(&index_db).unwrap();
        let n: i64 = idx
            .query_row("SELECT count(*) FROM note WHERE guid=?1", [&g1], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        // 重复删除 → NOTE_NOT_FOUND
        assert!(delete_note(&lib, &index_db, &g1).unwrap_err().contains("NOTE_NOT_FOUND"));
        // 删掉同目录最后一篇 → 空目录被清理（best-effort 剪枝）
        delete_note(&lib, &index_db, &_g2).unwrap();
        assert!(!lib.join("工作").exists(), "目录已空 → 应被清理");
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// T7 恢复：**删除 ⇄ 恢复** 后清单行逐字段回到删除前（v4 载荷的意义所在）、
    /// 文件回原路径、墓碑消失、索引重新命中、库自检零告警
    #[test]
    fn test_restore_note_roundtrip() {
        let _s = write_test_lock();
        let (lib, index_db, g1, _g2) = mk_writable_lib("restore");
        let orig_path = lib.join("工作/笔记一");
        let orig_md5 = manifest::md5_file(&orig_path.join(manifest::NOTE_BODY)).unwrap();
        let orig_size = dir_files(&orig_path)
            .iter()
            .map(|n| std::fs::metadata(orig_path.join(n)).unwrap().len() as i64)
            .sum::<i64>();

        // 删除前记下整行（含 created / data_modified / exported_at —— 这三项正是
        // "没有快照就只能丢"的字段）
        let before = {
            let conn = manifest::open_and_migrate(&lib).unwrap();
            load_note_row(&conn, &g1).unwrap()
        };
        assert_eq!(before.created, "2024-01-01 00:00:00");

        let del = delete_note(&lib, &index_db, &g1).unwrap();
        assert_eq!(del.op, OP_DELETE);
        // 墓碑带上了恢复载荷与实际回收站路径
        {
            let conn = manifest::open_and_migrate(&lib).unwrap();
            let (nj, tr): (Option<String>, Option<String>) = conn
                .query_row("SELECT note_json, trash_rel FROM deleted WHERE guid=?1", [&g1], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
            assert!(nj.as_deref().unwrap_or("").contains("笔记一"), "墓碑须存下整行快照: {nj:?}");
            assert_eq!(
                tr.as_deref(),
                Some(format!("_trash/{}/工作/笔记一", crate::sync::today_utc()).as_str())
            );
        }
        // 列表可列出且标为可恢复
        let listed = list_trash(&lib).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].restorable && listed[0].has_snapshot, "{:?}", listed[0]);
        assert_eq!(listed[0].guid, g1);

        let rep = restore_note(&lib, &index_db, &g1).unwrap();
        assert_eq!(rep.op, OP_RESTORE);
        assert_eq!(rep.exported_path, "工作/笔记一");
        assert!(orig_path.is_dir(), "目录必须回到删除前的路径");
        assert_eq!(
            manifest::md5_file(&orig_path.join(manifest::NOTE_BODY)).unwrap(),
            orig_md5,
            "内容逐字节不变"
        );
        assert_eq!(rep.exported_size, orig_size);
        assert!(rep.revision > 0, "恢复是一次写入 → 行 revision 必须回到 >0（同步要能看见）");
        assert_eq!(rep.warnings, Vec::<String>::new(), "恢复不该产生告警");

        // 逐字段还原：**除 revision（恢复本身是一次写，故 +1）外全等** —— 含 data_modified
        let after = {
            let conn = manifest::open_and_migrate(&lib).unwrap();
            let row = load_note_row(&conn, &g1).unwrap();
            let tomb: i64 = conn
                .query_row("SELECT count(*) FROM deleted WHERE guid=?1", [&g1], |r| r.get(0))
                .unwrap();
            assert_eq!(tomb, 0, "恢复后墓碑必须消失");
            assert!(manifest::check_invariants(&conn, &lib).unwrap().is_empty(), "恢复后库自洽");
            row
        };
        assert_eq!(after.title, before.title);
        assert_eq!(after.location, before.location);
        assert_eq!(after.created, before.created, "created 必须来自快照，不得被兜底值顶掉");
        assert_eq!(after.exported_at, before.exported_at, "exported_at 必须来自快照");
        assert_eq!(after.export_mode, before.export_mode);
        assert_eq!(after.exported_md5, before.exported_md5);
        assert_eq!(after.revision, before.revision + 1);
        assert_eq!(
            after.data_modified, before.data_modified,
            "恢复=撤销删除：data_modified 必须来自快照。写恢复时刻会让旧笔记在\
             「按修改时间排序」的列表里冒到最前面 —— 那是假信息（D0 无损）"
        );

        // 索引重新命中该篇（T7 验收要点：还原后解析器路径与索引一致）
        // 注：验收词必须 ≥3 字符 —— `note_fts` 用 trigram 分词，2 个汉字建不进索引
        // （「苹果」恒 0 命中，拿它断言等于什么都没测）
        assert_eq!(fts_hits(&index_db, "banana"), 1);
        let r = LibraryResolver::new(lib.clone()).unwrap();
        assert_eq!(r.resolve(&g1), Some(NoteArtifact::Dir(orig_path.clone())));

        // 幂等边界：再恢复一次 → 墓碑已不在
        assert!(restore_note(&lib, &index_db, &g1).unwrap_err().contains("TOMBSTONE_NOT_FOUND"));
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// T7 恢复的失败路径：无载荷 / 文件已丢 / 目标被占 / 无墓碑 ——
    /// 一律明确报错，**不静默降级**（宁可让用户看见"恢复不了"，也不给半残的笔记）
    #[test]
    fn test_restore_note_failure_paths() {
        let _s = write_test_lock();

        // ① 无载荷（模拟 v3 及更早墓碑）→ NO_TOMBSTONE_PAYLOAD，文件留在回收站
        {
            let (lib, index_db, g1, _g2) = mk_writable_lib("rf-nopayload");
            delete_note(&lib, &index_db, &g1).unwrap();
            {
                let conn = Connection::open(manifest::manifest_path(&lib)).unwrap();
                conn.execute("UPDATE deleted SET note_json = NULL WHERE guid = ?1", [&g1]).unwrap();
            }
            let err = restore_note(&lib, &index_db, &g1).unwrap_err();
            assert!(err.contains("NO_TOMBSTONE_PAYLOAD"), "{err}");
            let e = list_trash(&lib).unwrap().into_iter().find(|e| e.guid == g1).unwrap();
            assert!(!e.has_snapshot, "无载荷的墓碑必须如实标出: {e:?}");
            assert!(e.restorable, "文件在 → 仍标可恢复（只是不能还原清单行）");
            std::fs::remove_dir_all(&lib).unwrap();
        }

        // ② 回收站文件已丢 → TRASH_FILE_MISSING + 列表转「不可恢复」
        {
            let (lib, index_db, g1, _g2) = mk_writable_lib("rf-missing");
            delete_note(&lib, &index_db, &g1).unwrap();
            let e = list_trash(&lib).unwrap().into_iter().find(|e| e.guid == g1).unwrap();
            assert!(e.restorable && e.has_snapshot, "{e:?}");
            std::fs::remove_dir_all(lib.join(e.trash_rel.expect("墓碑须记实际回收站路径"))).unwrap();
            assert!(restore_note(&lib, &index_db, &g1).unwrap_err().contains("TRASH_FILE_MISSING"));
            let e2 = list_trash(&lib).unwrap().into_iter().find(|e| e.guid == g1).unwrap();
            assert!(!e2.restorable && e2.reason.contains("已无该文件"), "{e2:?}");
            std::fs::remove_dir_all(&lib).unwrap();
        }

        // ③ 目标路径被占 → PATH_TAKEN（绝不覆盖别人）
        {
            let (lib, index_db, g1, _g2) = mk_writable_lib("rf-taken");
            delete_note(&lib, &index_db, &g1).unwrap();
            write_note_dir(&lib.join("工作/笔记一"), "# 别的笔记\n", false);
            assert!(restore_note(&lib, &index_db, &g1).unwrap_err().contains("PATH_TAKEN"));
            std::fs::remove_dir_all(&lib).unwrap();
        }

        // ④ 墓碑不存在（含"已恢复过"）
        {
            let (lib, index_db, _g1, _g2) = mk_writable_lib("rf-notomb");
            let err = restore_note(&lib, &index_db, "33333333-3333-3333-3333-333333333333")
                .unwrap_err();
            assert!(err.contains("TOMBSTONE_NOT_FOUND"), "{err}");
            assert!(list_trash(&lib).unwrap().is_empty());
            std::fs::remove_dir_all(&lib).unwrap();
        }
    }

    /// **v7 版本闸**：v6 及更早的清单（这里用 v3 形状）一律拒绝打开，且**不写一个字节**。
    /// v7 把「一篇 = 一个 zip」改成「一篇 = 一个目录」，旧库没有迁移路径（§11.8）。
    #[test]
    fn test_manifest_rejects_pre_v7_library() {
        let d = temp_dir("mig-legacy");
        let db = manifest::manifest_path(&d);
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE note (
                   guid TEXT PRIMARY KEY, title TEXT NOT NULL, location TEXT NOT NULL,
                   created TEXT NOT NULL, data_modified TEXT NOT NULL, url TEXT, doc_type TEXT,
                   has_attachment INTEGER NOT NULL DEFAULT 0, package_size INTEGER NOT NULL,
                   exported_path TEXT NOT NULL, exported_size INTEGER NOT NULL,
                   exported_md5 TEXT NOT NULL, export_mode TEXT NOT NULL, exported_at TEXT NOT NULL,
                   revision INTEGER NOT NULL DEFAULT 0);
                 INSERT INTO meta VALUES ('schema_version','3'), ('revision','9');
                 INSERT INTO note VALUES ('aaaaaaaa-1111-2222-3333-444444444444','t','/a/','c','m',
                   NULL,NULL,0,1,'a/t.zip',2,'m','native','e',0);",
            )
            .unwrap();
        }
        // 准入校验与写路径同一结论
        let st = validate_library(&d);
        assert_eq!(st.kind, "rejected", "{st:?}");
        assert!(st.reason.contains("LIBRARY_REBUILD_REQUIRED"), "{st:?}");
        // 写入入口（`open_and_migrate`）必须直接拒，不得"边迁边改"
        let err = match manifest::open_and_migrate(&d) {
            Ok(_) => panic!("v3 库必须被拒绝"),
            Err(e) => e,
        };
        assert!(err.contains("LIBRARY_REBUILD_REQUIRED"), "{err}");
        // 拒绝 = 只读：版本号、行数都没被改，且只读读路径照旧可用
        {
            let conn = manifest::open_readonly(&d).unwrap();
            assert_eq!(manifest::get_meta(&conn, "schema_version").unwrap().as_deref(), Some("3"));
            let notes = manifest::load_notes(&conn).unwrap();
            assert_eq!(notes.len(), 1);
            assert_eq!(notes["aaaaaaaa-1111-2222-3333-444444444444"].title, "t");
        }
        // 更高版本：SYNC_MANIFEST_VERSION（防降级）
        {
            let conn = Connection::open(&db).unwrap();
            manifest::set_meta(&conn, "schema_version", "99").unwrap();
        }
        let err = match manifest::open_and_migrate(&d) {
            Ok(_) => panic!("高版本库必须被拒绝"),
            Err(e) => e,
        };
        assert!(err.contains("SYNC_MANIFEST_VERSION"), "{err}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// 兼容回归（S2 真机验收撞到的缺陷）：**未迁移的 v3 库**上「看回收站」不得报 SQL 错。
    ///
    /// `list_trash` 走 `open_readonly`（读不写、不迁移），却引用 v4 的两列 ——
    /// 若不做列存在性降级，v3 库会直接 `no such column: note_json`，而这是用户
    /// **首次打开回收站就会撞上**的路径（只有写操作才会触发迁移）。
    #[test]
    fn test_list_trash_on_v3_library_degrades() {
        let d = temp_dir("trash-v3-degrade");
        let db = manifest::manifest_path(&d);
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE deleted (
                   guid TEXT PRIMARY KEY, last_path TEXT NOT NULL, removed_at TEXT NOT NULL,
                   title TEXT, size INTEGER, exported_md5 TEXT);
                 INSERT INTO meta VALUES ('schema_version','3');
                 INSERT INTO deleted VALUES ('cccccccc-1111-2222-3333-444444444444','a/b.zip',
                   '2026-09-01 00:00:00Z','旧墓碑',10,'md5x');",
            )
            .unwrap();
        }
        let items = list_trash(&d).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "旧墓碑");
        assert!(!items[0].has_snapshot, "v3 墓碑没有恢复载荷");
        assert!(items[0].trash_rel.is_none());
        // 关键：只读打开**没**改库（schema 仍 v3、列仍缺）—— 看回收站不该是写动作
        {
            let conn = Connection::open(&db).unwrap();
            assert_eq!(
                manifest::get_meta(&conn, "schema_version").unwrap().as_deref(),
                Some("3")
            );
            let cols: Vec<String> = {
                let mut st = conn.prepare("PRAGMA table_info('deleted')").unwrap();
                st.query_map([], |r| r.get::<_, String>(1))
                    .unwrap()
                    .flatten()
                    .collect()
            };
            assert!(!cols.iter().any(|c| c == "note_json"));
        }
        // v7：这种库不能被迁移（版本闸）→ 看回收站是它仍可用的只读能力
        let err = match manifest::open_and_migrate(&d) {
            Ok(_) => panic!("v3 库必须被拒绝"),
            Err(e) => e,
        };
        assert!(err.contains("LIBRARY_REBUILD_REQUIRED"), "{err}");
        let items = list_trash(&d).unwrap();
        assert_eq!(items.len(), 1);
        assert!(!items[0].has_snapshot);
        // 极端退化：连 deleted 表都没有（v1 老库）→ 空列表而非报表不存在
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch("DROP TABLE deleted;").unwrap();
        }
        assert!(list_trash(&d).unwrap().is_empty());
        std::fs::remove_dir_all(&d).unwrap();
    }

    // ---------------------------------------------------------------- M3：md 包正文写（§20.3）

    /// M3 核心：`save_note_md` = 只换 `note.md`，其余文件字节不变、不新建 `index.html`、
    /// 写回**无 BOM**；且 §9.1 的「只传变更文件」成立：其余文件的清单元数据（含 `snapshot`）原样保留。
    #[test]
    fn test_save_note_md_touches_only_body_row() {
        let _s = write_test_lock();
        let (lib, index_db, g1, _g2) = mk_writable_md_lib("md-save");
        let dir = lib.join("工作/笔记一");
        let names_before = dir_files(&dir);
        assert_eq!(names_before.len(), 5, "note.md + 3 个 index_files/ + 1 个 attachments/");
        assert!(!names_before.contains(&"index.html".to_string()), "v7 库不该有 index.html");
        let others_before: Vec<(String, Vec<u8>)> = names_before
            .iter()
            .filter(|n| n.as_str() != manifest::NOTE_BODY)
            .map(|n| (n.clone(), std::fs::read(dir.join(n)).unwrap()))
            .collect();
        // 模拟「上一轮上行已成功」：所有文件行都有快照
        {
            let conn = manifest::open_and_migrate(&lib).unwrap();
            let mut files = manifest::load_note_files_one(&conn, &g1).unwrap();
            for f in files.iter_mut() {
                f.snapshot = Some("s1".into());
            }
            manifest::replace_note_files(&conn, &g1, &files).unwrap();
        }
        assert_eq!(fts_hits(&index_db, "banana"), 1, "写前可检索原文");

        let md = "# 笔记一\n\n苹果 grape 葡萄\n\n```sh\nls\n```\n";
        let rep = save_note_md(&lib, &index_db, &g1, md).unwrap();
        assert_eq!(rep.op, OP_SAVE_MD, "op 必须能区分 md 写");
        assert!(rep.index_updated, "索引应随写更新: {:?}", rep.warnings);
        assert_eq!(rep.revision, 1, "行级 revision 写入即 +1");

        // 落盘：note.md 逐字节等于传入 md（无 BOM）；其余文件逐字节不变
        let raw = std::fs::read(dir.join(manifest::NOTE_BODY)).unwrap();
        assert!(!raw.starts_with(&[0xEF, 0xBB, 0xBF]), "md 正文不得带 BOM");
        assert_eq!(String::from_utf8(raw).unwrap(), md, "正文应逐字节等于传入 md");
        for (n, b) in &others_before {
            assert_eq!(&std::fs::read(dir.join(n)).unwrap(), b, "文件 {n} 必须逐字节不变");
        }
        assert_eq!(dir_files(&dir), names_before, "文件集合不得变（也不得凭空多出 index.html）");

        // §9.1：只重算 note.md 那一行，其余行（含 snapshot）原样保留
        let conn = manifest::open_and_migrate(&lib).unwrap();
        let files = manifest::load_note_files_one(&conn, &g1).unwrap();
        assert_eq!(files.len(), names_before.len());
        for f in &files {
            if f.rel_path == manifest::NOTE_BODY {
                assert_eq!(f.md5, manifest::md5_file(&dir.join(manifest::NOTE_BODY)).unwrap());
                assert!(f.snapshot.is_none(), "改动文件快照置 NULL（§3.2 约束 6）");
                assert!(f.is_body);
            } else {
                assert_eq!(f.snapshot.as_deref(), Some("s1"), "未改文件的快照必须保留: {}", f.rel_path);
            }
        }
        let row = load_note_row(&conn, &g1).unwrap();
        assert_eq!(row.exported_md5, manifest::note_digest(&files), "清单存的是目录摘要");
        assert_eq!(row.exported_size, files.iter().map(|f| f.size).sum::<i64>());
        assert_eq!(row.export_mode, "md", "格式标识仍为 md");
        assert_ne!(row.data_modified, "2024-01-02 00:00:00", "data_modified 应刷新");
        assert_eq!(manifest::load_note_revision(&conn, &g1).unwrap(), Some(1));
        assert!(
            manifest::check_invariants(&conn, &lib).unwrap().is_empty(),
            "写后清单自检必须零告警"
        );

        // 索引：新词进、旧词出，且正文口径就是 md 原文（围栏语法原样进索引，不做 HTML 抽取）
        assert_eq!(fts_hits(&index_db, "grape"), 1, "新词可检索");
        assert_eq!(fts_hits(&index_db, "banana"), 0, "旧正文已换掉");
        let idx = Connection::open(&index_db).unwrap();
        let body: String = idx
            .query_row("SELECT body FROM note_fts WHERE guid=?1", [&g1], |r| r.get(0))
            .unwrap();
        assert_eq!(body, md, "索引正文应逐字节等于 md 原文");
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// v7：库里没有「原生 zip 包」，HTML 正文入口必须明确拒绝且零写入；
    /// 正文文件缺失时同样明确报错（写路径只改已有正文，不凭空造）。
    #[test]
    fn test_save_note_html_rejected_and_missing_body() {
        let _s = write_test_lock();
        let (lib, index_db, g1, _g2) = mk_writable_lib("html-rejected");
        let body = lib.join("工作/笔记一/note.md");
        let before = std::fs::read(&body).unwrap();

        let err = save_note_html(&lib, &index_db, &g1, "<html><body>x</body></html>").unwrap_err();
        assert!(err.starts_with("NOTE_BODY_FORMAT"), "{err}");
        assert!(err.contains("note.md"), "错误必须点名 v7 只接受 note.md: {err}");
        assert_eq!(std::fs::read(&body).unwrap(), before, "失败路径不得改动正文");
        assert!(!tmp_path_of(&body).exists(), "失败路径应清掉 tmp");

        // 正文文件被外部删掉 → NOTE_BODY_MISSING
        std::fs::remove_file(&body).unwrap();
        let err = save_note_body(&lib, &index_db, &g1, "# x\n").unwrap_err();
        assert!(err.contains("NOTE_BODY_MISSING"), "{err}");
        std::fs::remove_dir_all(&lib).unwrap();
    }

    // ---------------------------------------------------------------- M4：图片插入（index_files/ 追加）

    fn png_bytes(tag: u8) -> Vec<u8> {
        let mut v = vec![0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        v.extend_from_slice(format!("image-payload-{tag}").as_bytes());
        v
    }

    fn content_hash8(bytes: &[u8]) -> String {
        use md5::{Digest, Md5};
        format!("{:x}", Md5::digest(bytes)).chars().take(8).collect()
    }

    /// 图片 stem 的测试助手（生产代码已直接用 `entry_stem`，图片版只活在测试里）
    fn image_entry_stem(suggested: Option<&str>) -> String {
        entry_stem(suggested, "image")
    }

    /// M4 核心路径：入包 → `index_files/` 新条目 + 清单事务（md5/体积/行 rev）+ 脏闩 + 索引增量
    #[test]
    fn test_add_note_image_md_package_and_manifest() {
        let _s = write_test_lock();
        let (lib, index_db, g1, _g2) = mk_writable_md_lib("addimg");
        let dir = lib.join("工作/笔记一");
        let names_before = dir_files(&dir);
        let bytes = png_bytes(1);

        let rep = add_note_image(&lib, &index_db, &g1, &bytes, Some("我的 截图.png")).unwrap();
        assert_eq!(
            rep.entry,
            format!("index_files/我的_截图_{}.png", content_hash8(&bytes)),
            "stem 净化（空格→_）、扩展名按魔数、唯一性靠内容 hash"
        );
        assert!(!rep.reused);
        // 条目真的在目录里、字节一致；既有文件一个不少
        assert_eq!(std::fs::read(dir.join(&rep.entry)).unwrap(), bytes);
        let names_after = dir_files(&dir);
        for n in &names_before {
            assert!(names_after.contains(n), "既有文件不得丢失: {n}");
        }
        assert_eq!(names_after.len(), names_before.len() + 1);
        // 清单事务：目录摘要/体积与文件表一致；行 rev 0 → 1；**不铸版**（v6）
        assert_eq!(rep.exported_md5, digest_of(&lib, &g1));
        assert_eq!(rep.exported_size, size_of_note(&lib, &g1));
        assert_eq!(rep.revision, 1);
        assert_eq!(rep.manifest_revision, 0, "库内写不铸版");
        assert!(rep.index_updated, "{:?}", rep.warnings);
        // 脏闩置位（写入必须进入下一次上行）；新条目已入文件表
        {
            let conn = manifest::open_and_migrate(&lib).unwrap();
            assert!(
                manifest::load_unsynced_note_guids(&conn).unwrap().contains(&g1),
                "插入图片后该篇必须置脏"
            );
            let files = manifest::load_note_files_one(&conn, &g1).unwrap();
            assert!(
                files.iter().any(|f| f.rel_path == rep.entry
                    && f.md5 == manifest::md5_file(&dir.join(&rep.entry)).unwrap()),
                "新条目必须入文件表（带 md5）: {}",
                rep.entry
            );
        }
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// 同一张图重复插入 → 零写入复用（包与清单都不动，只回既有条目名）
    #[test]
    fn test_add_note_image_dedup_reuses_existing_entry() {
        let _s = write_test_lock();
        let (lib, index_db, g1, _g2) = mk_writable_md_lib("addimg-dup");
        let bytes = png_bytes(7);
        let rep1 = add_note_image(&lib, &index_db, &g1, &bytes, Some("a.png")).unwrap();
        let digest_after_first = digest_of(&lib, &g1);

        let rep2 = add_note_image(&lib, &index_db, &g1, &bytes, Some("换一个名字.png")).unwrap();
        assert!(rep2.reused, "同内容必须去重复用");
        assert_eq!(rep2.entry, rep1.entry, "去重复用返回同一条目名");
        assert_eq!(digest_of(&lib, &g1), digest_after_first, "复用不得重写目录/文件表");
        assert_eq!(rep2.revision, rep1.revision, "复用不得 +revision");
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// 非图片 / 超限 → 明确报错且**零写入**（包与清单都原封不动）
    #[test]
    fn test_add_note_image_rejects_non_image_and_oversize() {
        let _s = write_test_lock();
        let (lib, index_db, g1, _g2) = mk_writable_md_lib("addimg-reject");
        let dir = lib.join("工作/笔记一");
        let before = dir_files(&dir);
        let conn = manifest::open_readonly(&lib).unwrap();
        let md5_before: String = conn
            .query_row("SELECT exported_md5 FROM note WHERE guid=?1", [g1.clone()], |r| r.get(0))
            .unwrap();
        drop(conn);

        let err = add_note_image(&lib, &index_db, &g1, b"plain text, not an image", None).unwrap_err();
        assert!(err.starts_with("NOT_IMAGE"), "{err}");
        let oversize = vec![0u8; IMAGE_MAX_BYTES + 1];
        let err = add_note_image(&lib, &index_db, &g1, &oversize, None).unwrap_err();
        assert!(err.starts_with("IMAGE_TOO_LARGE"), "{err}");
        let empty: Vec<u8> = Vec::new();
        assert!(add_note_image(&lib, &index_db, &g1, &empty, None)
            .unwrap_err()
            .starts_with("EMPTY_IMAGE"));

        assert_eq!(dir_files(&dir), before, "被拒的写不得在目录里留文件");
        let conn = manifest::open_readonly(&lib).unwrap();
        let md5_after: String = conn
            .query_row("SELECT exported_md5 FROM note WHERE guid=?1", [&g1], |r| r.get(0))
            .unwrap();
        drop(conn);
        assert_eq!(md5_after, md5_before, "被拒的写不得改清单");
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// `index_files/` 与正文形态无关（v7 只有 note.md）；无名字时 stem 兜底 `image`
    #[test]
    fn test_add_note_image_without_name_uses_fallback() {
        let _s = write_test_lock();
        let (lib, index_db, g1, _g2) = mk_writable_lib("addimg-native");
        let dir = lib.join("工作/笔记一");
        let bytes = png_bytes(2);
        let rep = add_note_image(&lib, &index_db, &g1, &bytes, None).unwrap();
        assert!(rep.entry.starts_with("index_files/image_"), "无名字兜底 image: {}", rep.entry);
        assert_eq!(std::fs::read(dir.join(&rep.entry)).unwrap(), bytes);
        assert_eq!(rep.exported_md5, digest_of(&lib, &g1));
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// 写锁被同步占用 → LOCK_BUSY 且零写入（与正文写同一把锁）
    #[test]
    fn test_add_note_image_lock_busy() {
        let _s = write_test_lock();
        let (lib, index_db, g1, _g2) = mk_writable_md_lib("addimg-lock");
        let dir = lib.join("工作/笔记一");
        let guard = crate::sync::try_acquire(&lib).unwrap();
        assert!(guard.is_some());
        let err = add_note_image(&lib, &index_db, &g1, &png_bytes(3), None).unwrap_err();
        assert!(err.contains("LOCK_BUSY"), "{err}");
        drop(guard);
        let names_before = dir_files(&dir);
        assert!(add_note_image(&lib, &index_db, &g1, &png_bytes(3), None).is_ok(), "锁释放后可写");
        assert_eq!(dir_files(&dir).len(), names_before.len() + 1);
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// stem 净化：剔路径、剔非法字符、截短、兜底（唯一性由内容 hash 保证，名字只管可读）
    #[test]
    fn test_image_entry_stem_sanitize() {
        assert_eq!(image_entry_stem(Some("我的 截图.png")), "我的_截图");
        assert_eq!(image_entry_stem(Some("/etc/passwd.jpg")), "passwd");
        assert_eq!(image_entry_stem(Some("a b(1).png")), "a_b_1_");
        assert_eq!(image_entry_stem(None), "image");
        assert_eq!(image_entry_stem(Some("   ")), "image");
        assert_eq!(image_entry_stem(Some(&"长".repeat(60))).chars().count(), 40);
    }

    // ---------------------------------------------------------------- M4：附件插入（attachments/ 追加）

    fn fake_docx(tag: u8) -> Vec<u8> {
        let mut v = b"PK\x03\x04".to_vec();
        v.extend_from_slice(format!("attachment-payload-{tag}").as_bytes());
        v
    }

    /// 附件入包核心路径：`attachments/` 新条目 + 清单事务 + 脏闩 + 索引增量；
    /// 扩展名取自文件名（净化小写）、stem 兜底 `attachment`
    #[test]
    fn test_add_note_attachment_md_package() {
        let _s = write_test_lock();
        let (lib, index_db, g1, _g2) = mk_writable_md_lib("addatt");
        let dir = lib.join("工作/笔记一");
        let names_before = dir_files(&dir);
        let bytes = fake_docx(1);

        let rep = add_note_attachment(&lib, &index_db, &g1, &bytes, Some("季度报告 v2.DOCX")).unwrap();
        assert_eq!(
            rep.entry,
            format!("attachments/季度报告_v2_{}.docx", content_hash8(&bytes)),
            "stem 净化（空格→_）、扩展名取自文件名并小写、唯一性靠内容 hash"
        );
        assert!(!rep.reused);
        assert_eq!(std::fs::read(dir.join(&rep.entry)).unwrap(), bytes, "条目字节一致");
        let names_after = dir_files(&dir);
        for n in &names_before {
            assert!(names_after.contains(n), "既有文件不得丢失: {n}");
        }
        assert_eq!(names_after.len(), names_before.len() + 1);
        assert_eq!(rep.exported_md5, digest_of(&lib, &g1));
        assert_eq!(rep.exported_size, size_of_note(&lib, &g1));
        assert_eq!(rep.revision, 1);
        assert_eq!(rep.manifest_revision, 0, "库内写不铸版");
        assert!(rep.index_updated, "{:?}", rep.warnings);
        assert_eq!(rep.op, OP_ADD_ATTACHMENT);
        let conn = manifest::open_readonly(&lib).unwrap();
        assert!(
            manifest::load_unsynced_note_guids(&conn).unwrap().contains(&g1),
            "插入附件后该篇必须置脏"
        );
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// 同内容不同文件名 → 去重复用零写入；超限/空 → 明确报错且零写入
    #[test]
    fn test_add_note_attachment_dedup_and_reject() {
        let _s = write_test_lock();
        let (lib, index_db, g1, _g2) = mk_writable_md_lib("addatt-dup");
        let dir = lib.join("工作/笔记一");
        let bytes = fake_docx(7);
        let rep1 = add_note_attachment(&lib, &index_db, &g1, &bytes, Some("a.docx")).unwrap();
        let digest_after_first = digest_of(&lib, &g1);

        let rep2 =
            add_note_attachment(&lib, &index_db, &g1, &bytes, Some("换一个名字.docx")).unwrap();
        assert!(rep2.reused, "同内容必须去重复用（不看文件名）");
        assert_eq!(rep2.entry, rep1.entry);
        assert_eq!(digest_of(&lib, &g1), digest_after_first, "复用不得重写目录/文件表");
        assert_eq!(rep2.revision, rep1.revision, "复用不得 +revision");

        // 无扩展名 → bin 兜底；无名字 → stem 兜底 attachment
        let raw: &[u8] = b"just some bytes";
        let rep3 = add_note_attachment(&lib, &index_db, &g1, raw, None).unwrap();
        assert_eq!(
            rep3.entry,
            format!("attachments/attachment_{}.bin", content_hash8(raw)),
            "stem/ext 双兜底"
        );

        let before = dir_files(&dir);
        let conn = manifest::open_readonly(&lib).unwrap();
        let md5_before: String = conn
            .query_row("SELECT exported_md5 FROM note WHERE guid=?1", [g1.clone()], |r| r.get(0))
            .unwrap();
        drop(conn);
        let oversize = vec![0u8; ATTACHMENT_MAX_BYTES + 1];
        let err = add_note_attachment(&lib, &index_db, &g1, &oversize, None).unwrap_err();
        assert!(err.starts_with("ATTACHMENT_TOO_LARGE"), "{err}");
        let empty: Vec<u8> = Vec::new();
        assert!(add_note_attachment(&lib, &index_db, &g1, &empty, None)
            .unwrap_err()
            .starts_with("EMPTY_ATTACHMENT"));
        assert_eq!(dir_files(&dir), before, "被拒的写不得在目录里留文件");
        let conn = manifest::open_readonly(&lib).unwrap();
        let md5_after: String = conn
            .query_row("SELECT exported_md5 FROM note WHERE guid=?1", [&g1], |r| r.get(0))
            .unwrap();
        drop(conn);
        assert_eq!(md5_after, md5_before, "被拒的写不得改清单");
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// 附件扩展名净化：小写、只留字母数字、截短、兜底 bin
    #[test]
    fn test_attachment_ext_sanitize() {
        assert_eq!(attachment_ext(Some("报告 v2.DOCX")), "docx");
        assert_eq!(attachment_ext(Some("movie.MP4")), "mp4");
        assert_eq!(attachment_ext(Some("noext")), "bin");
        assert_eq!(attachment_ext(Some("a.b..")), "bin", "末段全非字母数字 → 兜底 bin");
        assert_eq!(attachment_ext(Some("x.mp 4!")), "mp4");
        assert_eq!(attachment_ext(None), "bin");
        assert_eq!(attachment_ext(Some("f.abcdefghijklmnopqrstuvwxyz")).len(), 12);
    }

    /// 校验两档（与 HTML 口径对齐）：空正文 / 宿主引用硬拒；`<script>` 与"无文本"只警告
    #[test]
    fn test_validate_note_md_rules() {
        assert!(validate_note_md("   \n\t ").unwrap_err().starts_with("EMPTY_MD"));
        assert!(validate_note_md("[x](wiznote://a/b)").unwrap_err().starts_with("MD_HOST_REF"));
        // 空正文 / 宿主引用都不得落盘
        let _s = write_test_lock();
        let (lib, index_db, g1, _g2) = mk_writable_md_lib("md-validate");
        let dir = lib.join("工作/笔记一");
        let before = dir_files(&dir);
        assert!(save_note_md(&lib, &index_db, &g1, "  \n ").is_err());
        assert!(save_note_md(&lib, &index_db, &g1, "见 wiznote://g/x").is_err());
        assert_eq!(dir_files(&dir), before, "被拒的写不得在目录里留文件");
        // 只警告的两种情况
        let w = validate_note_md("正文 <script>x=1</script>\n").unwrap();
        assert!(w.iter().any(|s| s.contains("<script>")), "{w:?}");
        let w = validate_note_md("![](index_files/a.png)\n").unwrap();
        assert!(w.iter().any(|s| s.contains("抽不出文本")), "{w:?}");
        std::fs::remove_dir_all(&lib).unwrap();
    }

    // ---- 新建笔记（origin=local）----

    /// 新建主链路：md 包落盘（无 BOM、无 index.html）→ 清单行（local/markdown/md、
    /// 新行置脏）→ meta.revision 不动 → 单篇索引可检索。
    #[test]
    fn test_create_note_happy_path() {
        let _s = write_test_lock();
        let (lib, index_db, _g1, _g2) = mk_writable_md_lib("create-happy");
        let rev_before = {
            let c = manifest::open_and_migrate(&lib).unwrap();
            manifest::current_revision(&c)
        };

        let md = "# 我的新笔记\n\n关键词 createword\n";
        let rep = create_note(&lib, &index_db, "我的新笔记", "/工作/", md).unwrap();
        assert_eq!(rep.op, OP_CREATE);
        assert!(rep.index_updated, "索引应随建更新: {:?}", rep.warnings);
        assert_eq!(rep.revision, 0, "新行 revision 从 0 起（行级 revision 记本地写次数）");
        assert_eq!(rep.title, "我的新笔记");
        // guid：无花括号、uuid v4 形态
        assert_eq!(rep.guid.len(), 36, "guid 应为 36 位连字符形：{}", rep.guid);
        assert!(!rep.guid.contains('{'));
        // 落盘：一篇 = 一个目录，目录里只有 note.md（无 BOM、无 index.html）
        let dir = lib.join(&rep.exported_path);
        assert!(dir.is_dir(), "落地目录应在 {}", rep.exported_path);
        let raw = std::fs::read(dir.join(manifest::NOTE_BODY)).unwrap();
        assert!(!raw.starts_with(&[0xEF, 0xBB, 0xBF]), "md 正文不得带 BOM");
        assert_eq!(String::from_utf8(raw).unwrap(), md, "正文应逐字节等于传入 md");
        assert_eq!(dir_files(&dir), vec![manifest::NOTE_BODY.to_string()]);
        assert_eq!(rep.exported_md5, digest_of(&lib, &rep.guid), "新建行的摘要 = 目录摘要");

        // 清单行：origin/content_format/export_mode + 脏闩 + 时间口径
        let conn = manifest::open_and_migrate(&lib).unwrap();
        let row = load_note_row(&conn, &rep.guid).unwrap();
        assert_eq!(row.origin, manifest::ORIGIN_LOCAL, "新建行必须标 local");
        assert_eq!(row.content_format, manifest::FORMAT_MARKDOWN);
        assert_eq!(row.export_mode, "md");
        assert_eq!(row.location, "/工作/");
        assert_eq!(row.created, row.data_modified, "新建行两者同为创建时刻");
        let (info, data): (i64, i64) = conn
            .query_row(
                "SELECT dirty_info, dirty_data FROM note WHERE guid = ?1",
                [&rep.guid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((info, data), (1, 1), "新行按定义置脏（上行才会带走）");
        assert_eq!(
            manifest::current_revision(&conn),
            rev_before,
            "库内写路径不得铸版（meta.revision 不动）"
        );
        assert!(
            manifest::check_invariants(&conn, &lib).unwrap().is_empty(),
            "建后清单自检必须零告警"
        );

        // 索引：新词立即可检索
        assert_eq!(fts_hits(&index_db, "createword"), 1, "新笔记应立即可检索");
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// 新建 → 编辑 → 删除 → 恢复 全链路：行字段与目录正文全程等值（新建行也要能走完整生命周期）。
    #[test]
    fn test_create_note_lifecycle_roundtrip() {
        let _s = write_test_lock();
        let (lib, index_db, _g1, _g2) = mk_writable_md_lib("create-cycle");
        let rep = create_note(&lib, &index_db, "生命周期", "/临时/", "# 生命周期\n\n初稿\n").unwrap();
        let g = rep.guid.clone();

        // 编辑：行级 revision +1
        let rep2 = save_note_md(&lib, &index_db, &g, "# 生命周期\n\n改稿 editword\n").unwrap();
        assert_eq!(rep2.revision, 1);
        assert_eq!(fts_hits(&index_db, "editword"), 1);

        // 删除 → 墓碑；恢复 → 行还原（origin 仍是 local，正文不变）
        let _rep3 = delete_note(&lib, &index_db, &g).unwrap();
        assert!(load_note_row(&manifest::open_and_migrate(&lib).unwrap(), &g).is_err());
        let rep4 = restore_note(&lib, &index_db, &g).unwrap();
        assert_eq!(rep4.op, OP_RESTORE);
        let dir = lib.join(&rep4.exported_path);
        assert_eq!(
            String::from_utf8(std::fs::read(dir.join(manifest::NOTE_BODY)).unwrap()).unwrap(),
            "# 生命周期\n\n改稿 editword\n",
            "恢复出的正文必须是删除前的版本"
        );
        let conn = manifest::open_and_migrate(&lib).unwrap();
        assert_eq!(load_note_row(&conn, &g).unwrap().origin, manifest::ORIGIN_LOCAL);
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// 输入校验与撞名：空标题/危险 location/空正文/宿主引用全拒且零写入；同名净化不覆盖。
    #[test]
    fn test_create_note_validation_and_collision() {
        let _s = write_test_lock();
        let (lib, index_db, _g1, _g2) = mk_writable_md_lib("create-validate");
        let count_files = || -> usize {
            let n = std::fs::read_dir(&lib).unwrap().count();
            n
        };
        let before = count_files();

        assert!(create_note(&lib, &index_db, "  \n ", "/", "# x\n").unwrap_err().starts_with("EMPTY_TITLE"));
        assert!(create_note(&lib, &index_db, "t", "/../etc/", "# x\n").unwrap_err().starts_with("PATH_UNSAFE"));
        assert!(create_note(&lib, &index_db, "t", "/", "  \n").unwrap_err().starts_with("EMPTY_MD"));
        assert!(create_note(&lib, &index_db, "t", "/", "见 wiznote://g/x").unwrap_err().starts_with("MD_HOST_REF"));
        assert_eq!(count_files(), before, "被拒的新建不得在库里留下任何文件");

        // 与已有篇目同目录同名：净化后自动追加 guid 前 8 位，绝不覆盖
        let r1 = create_note(&lib, &index_db, "笔记一", "/工作/", "# 同名其一 dupword\n").unwrap();
        let r2 = create_note(&lib, &index_db, "笔记一", "/工作/", "# 同名其二\n").unwrap();
        assert_ne!(r1.exported_path, r2.exported_path, "同名两篇必须各得其所");
        assert!(
            r2.exported_path.contains(&r2.guid[..8]),
            "后建者应带 guid 后缀: {}",
            r2.exported_path
        );
        assert!(lib.join(&r2.exported_path).is_dir(), "落地必须是一个目录");
        let c = manifest::open_and_migrate(&lib).unwrap();
        assert!(manifest::check_invariants(&c, &lib).unwrap().is_empty());
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// v7：写路径没有形态分支 —— 库内只有 `note.md`；目录里缺它就没有可写正文。
    /// 清单 `export_mode` 不能左右这个判定（避免“标识与实际内容打架”）。
    #[test]
    fn test_package_body_format_requires_note_md() {
        let _s = write_test_lock();
        let (lib, _idx, g1, _g2) = mk_writable_md_lib("fmt-truth");
        let dir = lib.join("工作/笔记一");
        assert_eq!(package_body_format(&dir).unwrap(), crate::zipserve::BodyFormat::Md);
        // 把清单标识改成 native（模拟“重导前”的状态）→ 判定仍须是 md（目录内容才是事实）
        let conn = manifest::open_and_migrate(&lib).unwrap();
        manifest::set_meta(&conn, "export_mode", "native").unwrap();
        conn.execute("UPDATE note SET export_mode='native' WHERE guid=?1", [&g1])
            .unwrap();
        drop(conn);
        assert_eq!(package_body_format(&dir).unwrap(), crate::zipserve::BodyFormat::Md);
        // 读侧同一判据（经 ZipService，库模式解析器）
        let zs = crate::zipserve::ZipService::with_resolver(std::sync::Arc::new(
            LibraryResolver::new(lib.clone()).unwrap(),
        ));
        assert_eq!(zs.body_format(&g1), crate::zipserve::BodyFormat::Md);
        // 缺 note.md → 明确报错（不猜 index.html）
        std::fs::remove_file(dir.join(manifest::NOTE_BODY)).unwrap();
        assert!(package_body_format(&dir).unwrap_err().contains("NOTE_BODY_MISSING"));
        std::fs::remove_dir_all(&lib).unwrap();
    }

    // ---- 病例结构化数据 `case.json`（P1） ----

    /// 写 `case.json`：落盘 + 登记文件表 + 更新 note 行，**且不动 `note.md`**。
    ///
    /// 这就是「表单保存 ≠ 正文重写」那条设计的验收点：正文是**可再生产物**，
    /// 两个写入口分开，用户手工润色的正文不会被表单保存冲掉。
    #[test]
    fn test_write_case_data_registers_file_and_keeps_body_untouched() {
        let _wlock = test_write_lock();
        let (lib, index_db, g1, _g2) = mk_writable_lib("case-write");
        let note_md = lib.join("工作/笔记一").join(manifest::NOTE_BODY);
        let md_before = std::fs::read(&note_md).unwrap();
        let warnings_before = {
            let conn = manifest::open_readonly(&lib).unwrap();
            manifest::check_invariants(&conn, &lib).unwrap()
        };

        let json = r#"{"schemaVersion":1,"meta":{"name":"张三"},"rx":{"points":[]}}"#;
        let rep = write_case_data(&lib, &index_db, &g1, json).unwrap();
        assert_eq!(rep.op, OP_SAVE_CASE);
        assert!(rep.index_updated, "派生索引应已更新");

        // ① 文件落盘、字节一致
        let p = lib.join("工作/笔记一").join(CASE_FILE);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), json);

        // ② 正文一字未动
        assert_eq!(std::fs::read(&note_md).unwrap(), md_before, "表单保存不得重写 note.md");

        // ③ 文件表：case.json 已登记，正文行仍恰好一行
        let conn = manifest::open_readonly(&lib).unwrap();
        let files = manifest::load_note_files_one(&conn, &g1).unwrap();
        let names: Vec<&str> = files.iter().map(|f| f.rel_path.as_str()).collect();
        assert!(names.contains(&CASE_FILE), "case.json 必须登记：{names:?}");
        assert!(names.contains(&manifest::NOTE_BODY));
        assert_eq!(files.iter().filter(|f| f.is_body).count(), 1);

        // ④ note 行的体积/摘要跟着更新 —— 否则 check_invariants 报「目录摘要不符」
        let (size, digest): (i64, String) = conn
            .query_row(
                "SELECT exported_size, exported_md5 FROM note WHERE guid = ?1",
                [&g1],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(size, files.iter().map(|f| f.size).sum::<i64>());
        assert_eq!(digest, manifest::note_digest(&files));

        // ⑤ 自检不新增任何告警（尤其没有「未跟踪文件」）
        let warnings_after = manifest::check_invariants(&conn, &lib).unwrap();
        let new: Vec<&String> = warnings_after
            .iter()
            .filter(|w| !warnings_before.contains(w))
            .collect();
        assert!(new.is_empty(), "写 case.json 引入了新告警: {new:?}");
        drop(conn);
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// **快照列不许被清空** —— 版本历史链的登记位。
    ///
    /// 变异检查：若把 `apply_file_changes` 换成 `scan_note_dir + replace_note_files`
    /// （DELETE 全删再插、`snapshot` 恒 `None`），本断言立刻变红。
    #[test]
    fn test_write_case_data_preserves_snapshot_column() {
        let _wlock = test_write_lock();
        let (lib, index_db, g1, _g2) = mk_writable_lib("case-snapshot");
        {
            let conn = manifest::open_and_migrate(&lib).unwrap();
            conn.execute(
                "UPDATE note_file SET snapshot = 'snap-1' WHERE document_guid = ?1",
                [&g1],
            )
            .unwrap();
        }
        write_case_data(&lib, &index_db, &g1, r#"{"v":1}"#).unwrap();
        {
            let conn = manifest::open_readonly(&lib).unwrap();
            let files = manifest::load_note_files_one(&conn, &g1).unwrap();
            let body = files
                .iter()
                .find(|f| f.rel_path == manifest::NOTE_BODY)
                .unwrap();
            assert_eq!(
                body.snapshot.as_deref(),
                Some("snap-1"),
                "未改文件的快照必须原样保留（旧引擎据此复用快照、历史链据此成立）"
            );
            // 新写入的文件本来就没有快照
            let case = files.iter().find(|f| f.rel_path == CASE_FILE).unwrap();
            assert!(case.snapshot.is_none());
        }
        // 二次写（内容变化）仍保留快照 —— 幂等，不累积副作用
        write_case_data(&lib, &index_db, &g1, r#"{"v":2}"#).unwrap();
        {
            let conn = manifest::open_readonly(&lib).unwrap();
            let files = manifest::load_note_files_one(&conn, &g1).unwrap();
            let body = files
                .iter()
                .find(|f| f.rel_path == manifest::NOTE_BODY)
                .unwrap();
            assert_eq!(body.snapshot.as_deref(), Some("snap-1"));
        }
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// 坏输入一律在**落盘之前**拒掉：库内不留半截/非法 JSON。
    #[test]
    fn test_write_case_data_rejects_bad_input_before_touching_disk() {
        let _wlock = test_write_lock();
        let (lib, index_db, g1, _g2) = mk_writable_lib("case-bad");
        let p = lib.join("工作/笔记一").join(CASE_FILE);
        assert!(write_case_data(&lib, &index_db, &g1, "   ")
            .unwrap_err()
            .contains("EMPTY_CASE"));
        assert!(write_case_data(&lib, &index_db, &g1, "{不是 json")
            .unwrap_err()
            .contains("CASE_JSON_INVALID"));
        assert!(!p.exists(), "被拒绝的写不得留下文件");
        // 不存在的 guid → 明确报错（不静默成功）
        let err = write_case_data(
            &lib,
            &index_db,
            "33333333-3333-3333-3333-333333333333",
            r#"{"v":1}"#,
        )
        .unwrap_err();
        assert!(err.contains("NOTE_NOT_FOUND") || err.contains("不存在"), "{err}");
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// **一次写两个文件**（2026-12-05 手机端保存提速）：与「先 `write_case_data`
    /// 再 `save_note_body`」等价 —— 两个文件都落盘、都登记、自检不新增告警。
    ///
    /// 变异检查：若把本函数改回「只写 `case.json`」（漏掉 `note.md`），第 ② 条必红。
    #[test]
    fn test_write_case_and_body_writes_both_files_at_once() {
        let _wlock = test_write_lock();
        let (lib, index_db, g1, _g2) = mk_writable_lib("case-body");
        let dir = lib.join("工作/笔记一");
        let md_before = std::fs::read(&dir.join(manifest::NOTE_BODY)).unwrap();
        let warnings_before = {
            let conn = manifest::open_readonly(&lib).unwrap();
            manifest::check_invariants(&conn, &lib).unwrap()
        };

        let json = r#"{"schemaVersion":1,"meta":{"name":"李四"},"rx":{"points":[]}}"#;
        // 正文取原正文（保证 `validate_note_md` 通过），再追加一行做「确实被重写」的凭据
        let md = format!("{}\n\n- 追加行", String::from_utf8_lossy(&md_before).trim_end());
        let rep = write_case_and_body(&lib, &index_db, &g1, json, &md).unwrap();
        assert_eq!(rep.op, OP_SAVE_CASE_BODY);
        assert!(rep.index_updated, "派生索引应已更新");

        // ① case.json 落盘、字节一致（含首尾空白已被 trim）
        assert_eq!(
            std::fs::read_to_string(dir.join(CASE_FILE)).unwrap(),
            json
        );
        // ② 正文**同一次调用内**已刷新（与 `write_case_data` 的差别就在这条）
        assert_eq!(std::fs::read_to_string(dir.join(manifest::NOTE_BODY)).unwrap(), md);

        // ③ 文件表：两行都在，正文行恰好一行（`is_body` 唯一）
        let conn = manifest::open_readonly(&lib).unwrap();
        let files = manifest::load_note_files_one(&conn, &g1).unwrap();
        let names: Vec<&str> = files.iter().map(|f| f.rel_path.as_str()).collect();
        assert!(names.contains(&CASE_FILE), "case.json 必须登记：{names:?}");
        assert!(names.contains(&manifest::NOTE_BODY));
        assert_eq!(files.iter().filter(|f| f.is_body).count(), 1);

        // ④ note 行体积/摘要与文件表同源
        let (size, digest): (i64, String) = conn
            .query_row(
                "SELECT exported_size, exported_md5 FROM note WHERE guid = ?1",
                [&g1],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(size, files.iter().map(|f| f.size).sum::<i64>());
        assert_eq!(digest, manifest::note_digest(&files));

        // ⑤ 自检不新增告警
        let warnings_after = manifest::check_invariants(&conn, &lib).unwrap();
        let new: Vec<&String> = warnings_after
            .iter()
            .filter(|w| !warnings_before.contains(w))
            .collect();
        assert!(new.is_empty(), "合并写引入了新告警: {new:?}");
        drop(conn);

        // ⑥ 坏输入同样在落盘前拒掉
        assert!(write_case_and_body(&lib, &index_db, &g1, "  ", &md)
            .unwrap_err()
            .contains("EMPTY_CASE"));
        assert!(write_case_and_body(&lib, &index_db, &g1, "{不是 json", &md)
            .unwrap_err()
            .contains("CASE_JSON_INVALID"));
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// 读：普通笔记返回 `None`，写过之后按 guid 取回原文。
    #[test]
    fn test_read_case_data_roundtrip() {
        let _wlock = test_write_lock();
        let (lib, index_db, g1, g2) = mk_writable_lib("case-read");
        assert!(read_case_data(&lib, &g1).unwrap().is_none(), "没有 case.json 必须是 None");
        let json = r#"{"schemaVersion":1,"chief":{"text":"腰痛"}}"#;
        write_case_data(&lib, &index_db, &g2, json).unwrap();
        assert_eq!(read_case_data(&lib, &g2).unwrap().as_deref(), Some(json));
        // 只影响写的那一篇
        assert!(read_case_data(&lib, &g1).unwrap().is_none());
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// 预约结构化数据：与 `case.json` 同一条 sidecar 写链，但**文件名与错误码前缀不同**。
    ///
    /// 变异检查：若 `write_appointment_data` 误传 `CASE_FILE`（复制粘贴漏改），第 ② 条
    /// 「case.json 不存在」必红；若错误码前缀误用 "CASE"，第 ④ 条必红。
    #[test]
    fn test_write_appointment_data_roundtrip() {
        let _wlock = test_write_lock();
        let (lib, index_db, g1, _g2) = mk_writable_lib("appt-write");
        let dir = lib.join("工作/笔记一");
        let md_before = std::fs::read(&dir.join(manifest::NOTE_BODY)).unwrap();

        let json = r#"{"schemaVersion":1,"patient_dir":"/针灸病例/张三1/","date":"2026-12-08","time":"14:30","status":"pending"}"#;
        let rep = write_appointment_data(&lib, &index_db, &g1, json).unwrap();
        assert_eq!(rep.op, OP_SAVE_APPOINTMENT);

        // ① 落盘到 appointment.json（不是 case.json），字节一致
        assert_eq!(std::fs::read_to_string(dir.join(APPOINTMENT_FILE)).unwrap(), json);
        assert!(!dir.join(CASE_FILE).exists(), "预约写不得误落 case.json");
        // ② 正文一字未动
        assert_eq!(std::fs::read(&dir.join(manifest::NOTE_BODY)).unwrap(), md_before);

        // ③ 读回原文；普通笔记（没写过）仍是 None
        assert_eq!(read_appointment_data(&lib, &g1).unwrap().as_deref(), Some(json));
        assert!(read_appointment_data(&lib, "33333333-3333-3333-3333-333333333333").unwrap().is_none());
        // case.json 的读侧不受预约写影响
        assert!(read_case_data(&lib, &g1).unwrap().is_none());

        // ④ 错误码用 APPT 前缀
        assert!(write_appointment_data(&lib, &index_db, &g1, "   ")
            .unwrap_err()
            .contains("EMPTY_APPT"));
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// 反向钉住「为什么必须登记」：只写磁盘不入文件表 ⇒ 自检报「未跟踪文件」。
    ///
    /// 变异检查：把 `write_case_data` 里的 `apply_file_changes` 删掉，上一个用例的
    /// ⑤ 就会红成这条的形状。
    #[test]
    fn test_unregistered_case_file_is_flagged_as_untracked() {
        let _wlock = test_write_lock();
        let (lib, _index_db, g1, _g2) = mk_writable_lib("case-untracked");
        std::fs::write(lib.join("工作/笔记一").join(CASE_FILE), b"{}").unwrap();
        let conn = manifest::open_readonly(&lib).unwrap();
        let warns = manifest::check_invariants(&conn, &lib).unwrap();
        assert!(
            warns
                .iter()
                .any(|w| w.starts_with("未跟踪文件") && w.contains(CASE_FILE)),
            "未登记的 case.json 必须被自检抓出来: {warns:?}"
        );
        // 登记之后告警消失
        drop(conn);
        write_case_data(&lib, &_index_db, &g1, r#"{"v":1}"#).unwrap();
        let conn = manifest::open_readonly(&lib).unwrap();
        let warns = manifest::check_invariants(&conn, &lib).unwrap();
        assert!(!warns.iter().any(|w| w.contains(CASE_FILE)), "{warns:?}");
        std::fs::remove_dir_all(&lib).unwrap();
    }

    /// **`set_note_tags` 写入口**：整组替换 + 只置 info 闩 + 删除/恢复不掉标签。
    ///
    /// 「删除后还能恢复标签」是这条路径最容易漏的一环：`note_tag` 按 guid 存、
    /// 不随 `note` 行删除而消失，`restore_note` 把行搬回来时标签自然跟着回来
    /// （不需要往墓碑里再存一份 —— 标签不是"删除那一刻的快照"）。
    #[test]
    fn test_set_note_tags_roundtrip_dirty_and_survives_restore() {
        let _wlock = test_write_lock();
        let (d, idx, g1, _g2) = mk_writable_lib("tags-write");
        // 建库 helper 插的行自带 `dirty_data=1`（"新行即待上行"）⇒ 先清零，才能看出
        // 「改标签只置 info 闩」这件事本身的效果
        {
            let conn = manifest::open_and_migrate(&d).unwrap();
            conn.execute("UPDATE note SET dirty_info=0, dirty_data=0", []).unwrap();
        }
        let rep = set_note_tags(
            &d,
            &idx,
            &g1,
            &[" 重点 ".into(), "".into(), "复诊".into(), "重点".into()],
        )
        .unwrap();
        assert_eq!(rep.op, OP_TAGS);
        assert_eq!(
            note_tags(&d, &g1).unwrap(),
            vec!["重点".to_string(), "复诊".to_string()],
            "写入必须规范化（trim / 去空 / 去重）"
        );
        // 脏闩：改标签是**元数据**变更 ⇒ 只置 info，不置 data
        {
            let conn = manifest::open_readonly(&d).unwrap();
            let (di, dd): (i64, i64) = conn
                .query_row(
                    "SELECT dirty_info, dirty_data FROM note WHERE guid=?1",
                    [&g1],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!((di, dd), (1, 0), "改标签只该置 info 闩");
            let dmod: String = conn
                .query_row("SELECT data_modified FROM note WHERE guid=?1", [&g1], |r| r.get(0))
                .unwrap();
            assert_eq!(dmod, rep.data_modified, "返回的 data_modified 必须与清单一致");
        }
        // 清空
        set_note_tags(&d, &idx, &g1, &[]).unwrap();
        assert!(note_tags(&d, &g1).unwrap().is_empty(), "空数组 = 清空");

        // 删除 → 恢复：标签不丢（不依赖墓碑载荷）
        set_note_tags(&d, &idx, &g1, &["重要".into()]).unwrap();
        delete_note(&d, &idx, &g1).unwrap();
        assert_eq!(
            note_tags(&d, &g1).unwrap(),
            vec!["重要".to_string()],
            "回收站里的篇仍保留标签（恢复时要带回来）"
        );
        restore_note(&d, &idx, &g1).unwrap();
        assert_eq!(
            note_tags(&d, &g1).unwrap(),
            vec!["重要".to_string()],
            "从回收站恢复后标签必须还在"
        );
        std::fs::remove_dir_all(&d).unwrap();
    }
}
