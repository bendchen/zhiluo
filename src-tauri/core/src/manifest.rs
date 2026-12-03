//! 导出目录同步清单缓存 `export.db`（docs/版本2.md·第三篇 §5）
//!
//! 定位：**派生物**、可随时删除重建（§3 原则 2），任何同步流程不得把它当唯一事实来源。
//! 职责：增量判定（`data_modified`/`package_size`）、GUID↔导出文件映射、换机恢复。
//! 比对键一律用导出时自算的 zip MD5（§5.3 实测 `DOCUMENT_DATA_MD5` 不可信，仅存档备查）。
//! 本库只写在导出目标目录内，绝不触碰源数据（G1）。

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use md5::{Digest, Md5};
use rusqlite::Connection;

/// 导出根目录下的清单文件名（ASCII，利于跨平台与未来云端对象键稳定）
pub const MANIFEST_NAME: &str = "export.db";

/// `note.origin` 取值（§3.3 v5）
pub const ORIGIN_WIZNOTE: &str = "wiznote";
/// `note.origin` 取值：库内新建（本期未做新建，预留给 P3 之后）
pub const ORIGIN_LOCAL: &str = "local";
/// `note.content_format` 取值：正文为 HTML（native 包；也是历史库的默认）
pub const FORMAT_HTML: &str = "html";
/// `note.content_format` 取值：正文为 Markdown（md 包）
pub const FORMAT_MARKDOWN: &str = "markdown";

/// v6（`docs/版本2.md·第一篇` §3.2 / M3）：**类型级水位**的 `meta` 键 ——
/// 该类对象 `synced_revision` 的上界，即"我这一类对象已经对齐到哪儿了"。
///
/// 直接照抄为知 `WIZ_META.SYNC_INFO` 的形态（它按 key 存 `DOCUMENT` / `ATTACHMENT` /
/// `MESSAGES` / `KEY_FOLDERS_VERSION` 各一条水位）。**冗余存储是有意的**：为知也冗余存，
/// 好处是 O(1) 回答"这一类还有没有没上行的"，不必每次全表 max。
pub const DOCUMENT_WATERMARK: &str = "document_watermark";
/// 见 [`DOCUMENT_WATERMARK`]
pub const ATTACHMENT_WATERMARK: &str = "attachment_watermark";
/// 见 [`DOCUMENT_WATERMARK`]（墓碑维度）
pub const DELETED_WATERMARK: &str = "deleted_watermark";

/// 列存在性探测（幂等迁移与**只读路径降级**共用）。
///
/// 只读路径（`open_readonly`，如 `verify-library` / `list_trash`）刻意**不迁移**，
/// 因此它不得假定 v5 的新列存在 —— 老库上直接引用会报 `no such column`（§19.5 缺陷 ①）。
pub fn column_exists(conn: &Connection, table: &str, col: &str) -> bool {
    let Ok(mut st) = conn.prepare(&format!("PRAGMA table_info('{table}')")) else {
        return false;
    };
    let Ok(rows) = st.query_map([], |r| r.get::<_, String>(1)) else {
        return false;
    };
    let found = rows.flatten().any(|c| c == col);
    found
}

/// `note` 表一行（§5.4 DDL）。源库字段直存原文；净化后的文件名只出现在 `exported_path`
#[derive(Debug, Clone)]
pub struct ManifestNote {
    pub guid: String,
    pub title: String,
    pub location: String,
    pub created: String,
    pub data_modified: String,
    pub url: Option<String>,
    pub doc_type: Option<String>,
    pub has_attachment: bool,
    pub package_size: i64,
    /// 导出 zip 相对导出根的路径（'/' 分隔，含 `.zip` 文件名）
    pub exported_path: String,
    pub exported_size: i64,
    pub exported_md5: String,
    /// 清单格式标识，恒为 `export::EXPORT_MODE`（`"native"`）。**只参与导出复用判定**
    /// （值不同即视为需重导），不承载任何「按格式分支」的含义
    pub export_mode: String,
    pub exported_at: String,
    /// v5（§3.3）：来源标注 —— [`ORIGIN_WIZNOTE`]（导入自源）/ [`ORIGIN_LOCAL`]（库内新建）
    pub origin: String,
    /// v5（§3.3）：正文表示 —— [`FORMAT_HTML`] / [`FORMAT_MARKDOWN`]
    pub content_format: String,
}

pub fn manifest_path(dest_root: &Path) -> PathBuf {
    dest_root.join(MANIFEST_NAME)
}

/// 打开（或创建）导出根下的清单库
pub fn open_or_create(dest_root: &Path) -> Result<Connection, String> {
    let conn = Connection::open(manifest_path(dest_root)).map_err(|e| e.to_string())?;
    conn.execute_batch(SCHEMA_SQL).map_err(|e| e.to_string())?;
    Ok(conn)
}

const SCHEMA_SQL: &str = r#"PRAGMA journal_mode = DELETE;
-- DELETE 模式：导出目录可能被整体拷走/上传，避免留下 -wal/-shm 残留
CREATE TABLE IF NOT EXISTS meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS note (
  guid            TEXT PRIMARY KEY,          -- DOCUMENT_GUID（去花括号），未来云端对象键
  title           TEXT NOT NULL,             -- DOCUMENT_TITLE 原文
  location        TEXT NOT NULL,             -- DOCUMENT_LOCATION 原文
  created         TEXT NOT NULL,             -- DT_CREATED
  data_modified   TEXT NOT NULL,             -- DT_DATA_MODIFIED（唯一可信时间，P12）
  url             TEXT,
  doc_type        TEXT,
  has_attachment  INTEGER NOT NULL DEFAULT 0,
  package_size    INTEGER NOT NULL,
  exported_path   TEXT NOT NULL,
  exported_size   INTEGER NOT NULL,
  exported_md5    TEXT NOT NULL,             -- 导出 zip 自算 MD5（唯一可信比对键，§5.3）
  export_mode     TEXT NOT NULL,             -- 格式标识：'md'（库，§20.3）/ 'native'（导出逃生舱）；仅参与复用比对与准入
  exported_at     TEXT NOT NULL,
  revision        INTEGER NOT NULL DEFAULT 0, -- v3：本地内容修订计数器。**v6 起降级为仅 UI 展示/排序**，
                                              --     任何判据不得读它（`docs/版本2.md·第一篇` §4.1 纪律）
  origin          TEXT NOT NULL DEFAULT 'wiznote', -- v5：'wiznote'（导入自源）/ 'local'（库内新建，§3.3）
  content_format  TEXT NOT NULL DEFAULT 'html',    -- v5：正文表示 'html' / 'markdown'（§3.3）
  dirty_info      INTEGER NOT NULL DEFAULT 0, -- v6：脏闩·元信息段（标题/目录/URL 变）——写侧置、同步侧清
  dirty_data      INTEGER NOT NULL DEFAULT 0, -- v6：脏闩·正文段（内容变）——同上
  synced_revision INTEGER NOT NULL DEFAULT 0  -- v6：该篇内容**最后一次进入云端**时拿到的铸造号
);
CREATE INDEX IF NOT EXISTS idx_note_location ON note(location);
CREATE INDEX IF NOT EXISTS idx_note_modified ON note(data_modified);
CREATE TABLE IF NOT EXISTS deleted (         -- 墓碑：源库已消失 / 库内被删的篇目
  guid         TEXT PRIMARY KEY,
  last_path    TEXT NOT NULL,
  removed_at   TEXT NOT NULL,
  title        TEXT,                         -- v2：换机端 _trash 列表展示（Q8）
  size         INTEGER,
  exported_md5 TEXT,
  note_json    TEXT,                         -- v4：删除前 note 行的完整快照（库内删除⇄恢复用）
  trash_rel    TEXT,                         -- v4：该篇在 _trash/ 下的实际相对路径（同日同名会加后缀）
  synced_revision INTEGER NOT NULL DEFAULT 0 -- v6：该墓碑发布时拿到的铸造号（0 = 尚未上行）
);
CREATE TABLE IF NOT EXISTS attachment (      -- v2（§5.4）：换机端附件归属复原（Q15：file_path 相对源数据根）
  file_path     TEXT PRIMARY KEY,
  display_name  TEXT NOT NULL,
  size          INTEGER NOT NULL,
  tier          INTEGER NOT NULL,            -- 1/2/3/4；0 = DB 侧缺失（仅元数据，无文件）
  document_guid TEXT,                        -- 单归属时为目标；多归属/未归属为 NULL（见 attachment_doc）
  source        TEXT NOT NULL,               -- 同派生索引 attachment.source 口径
  cloud_key     TEXT,                        -- 云端对象键（相对 prefix）；跳过项（tier=0）为 NULL
  dirty          INTEGER NOT NULL DEFAULT 0, -- v6：脏闩（附件内容变过、尚未上行）
  synced_revision INTEGER NOT NULL DEFAULT 0 -- v6：最后一次铸造号
);
CREATE INDEX IF NOT EXISTS idx_attachment_guid ON attachment(document_guid);
CREATE TABLE IF NOT EXISTS attachment_doc (  -- v2：多归属展开（Tier3，5 例），保持与派生索引同构
  file_path     TEXT NOT NULL,
  document_guid TEXT NOT NULL,
  PRIMARY KEY (file_path, document_guid)
);
CREATE TABLE IF NOT EXISTS note_file (       -- v7（云存储同步设计 2 §3.2）：一篇 = 一个目录，一行 = 一个文件
  document_guid TEXT NOT NULL,
  rel_path      TEXT NOT NULL,   -- 笔记目录内逻辑路径，'/' 分隔，NFC，如 note.md / index_files/a.png
  size          INTEGER NOT NULL,
  md5           TEXT NOT NULL,   -- 该文件当前内容的 md5（hex）
  snapshot      TEXT,            -- 云端不可变更快照 id（32 位 hex）；NULL = 当前内容尚未上传
  is_body       INTEGER NOT NULL DEFAULT 0, -- 恰好一行为 1；库内正文是 note.md
  PRIMARY KEY (document_guid, rel_path)
);
CREATE INDEX IF NOT EXISTS idx_note_file_guid ON note_file(document_guid);
CREATE TABLE IF NOT EXISTS note_tag (         -- v7 增量（标签双向同步）：一篇 N 个标签
  guid TEXT NOT NULL,                         -- note.guid；该篇被删/在回收站时行保留（恢复即回）
  tag  TEXT NOT NULL,                         -- 已规范化：trim 过、非空、NFC、篇内唯一
  PRIMARY KEY (guid, tag)
);
CREATE INDEX IF NOT EXISTS idx_note_tag_guid ON note_tag(guid);
-- 注：schema_version 字面量须与 SCHEMA_VERSION 同步
INSERT OR IGNORE INTO meta(key, value) VALUES ('schema_version', '7'), ('revision', '0'),
  ('document_watermark', '0'), ('attachment_watermark', '0'), ('deleted_watermark', '0');
"#;

/// 清单 schema 版本（本期：**v7 = 「一篇一目录 + 文件级增量」**，见 `docs/云存储同步设计2.md`）。
/// - **v3** 只加 `note.revision`：行级内容版本。**v6 起降级为「本地内容修订计数器，仅供 UI
///   展示/排序」，任何判据不得读它**（它是唯一"两边各写各的"计数器，拿它当判据就是 D 轮
///   两处真 bug 的原形）。
/// - **v4** 只给 `deleted` 加 `note_json` / `trash_rel`：库内删除要把那一行**逐字段**存进墓碑，
///   否则回收站「恢复」只能凭文件重建行（丢 `created` / `data_modified`），与 D0「库必须无损」不符。
/// - **v5** 加 `note.origin`（`wiznote` / `local`）与 `note.content_format`（`html` / `markdown`）：
///   U6 落地。两者都有 `NOT NULL DEFAULT`，旧行自动取「导入自为知 + html」——这正是历史库的实况，
///   故升级无需逐行回填。`writable`（§3.3 第 4 列）**仍不加**：它唯一的用途是「外部目录直接成为库」
///   的只读场景，该场景（§3.4）本期未做，不预埋无消费方的空字段。
/// - **v6**（云同步逻辑 v1.0 §5）加**判据三件套**，把同步判据从"比计数器"改成"闩 + 水位 + md5"：
///   `note.dirty_info` / `note.dirty_data`（**脏闩**：写侧置、同步侧清）、
///   `note.synced_revision` / `attachment.synced_revision` / `deleted.synced_revision`
///   （该对象**最后一次被铸造**时拿到的版本号）、`attachment.dirty`、
///   以及 `meta` 的三个类型级水位键（`document_watermark` / `attachment_watermark` /
///   `deleted_watermark`）。
///   **铸版只发生在上行提交点**：`meta.revision` 不再由库内写路径推进（§8 作废清单第 2 条）。
///   `reader_base_revision` 一并废止（§4.4：只读端不再阻断下行，无需基线）。
///   **v7**（`docs/云存储同步设计2.md`）把「一篇 = 一个 zip」改成「一篇 = 一个目录」：
///   新增 `note_file`（文件表，逐文件 md5 + 所在快照）、`deleted.files_json`（墓碑的文件表载荷）；
///   `note.exported_path` 改为笔记**目录**路径，`exported_md5` 改为**目录摘要**（§3.4）。
///   **v6 及更早的库一律拒绝打开**（`LIBRARY_REBUILD_REQUIRED`，§11.8）：vi 不设 zip/dir 双格式，
///   没有旧库兼容分支，测试库与云端前缀一次性重建。
/// 未知/更高版本拒绝写入（防降级损坏，§5.4）
pub const SCHEMA_VERSION: &str = "7";

/// 打开清单后**无条件调用一次**：幂等迁移（重复执行无副作用）。
///
/// **v7 起不再有历史形状的 `ALTER TABLE` 阶梯**：v6 及更早的库直接拒绝（
/// [`ERR_LIBRARY_REBUILD_REQUIRED`]），因此这里只做「建表 + 补列 + 写版本」。
pub fn migrate(conn: &Connection) -> Result<(), String> {
    // 0) 版本闸：只有 v7/无版本可以继续；v1..v6 一律要求重建（§11.8），更高版本防降级拒绝
    match get_meta(conn, "schema_version")?.as_deref() {
        None | Some(SCHEMA_VERSION) => {}
        Some(other) => {
            let cur: u32 = SCHEMA_VERSION.parse().unwrap_or(7);
            if other.parse::<u32>().map(|n| n > cur).unwrap_or(false) {
                return Err(format!(
                    "SYNC_MANIFEST_VERSION: 清单 schema_version={other} 高于本程序支持的 {cur}\n                 （防降级损坏：请升级程序）"
                ));
            }
            return Err(format!(
                "{ERR_LIBRARY_REBUILD_REQUIRED}: 清单 schema_version={other}，本版本只支持 {SCHEMA_VERSION}\
                 （一篇 = 一个目录；旧 zip 库不兼容、不迁移）。请备份后删除旧库，\
                 从为知笔记重新导入（§11.8）。"
            ));
        }
    }

    // 1) v2 结构（IF NOT EXISTS：新库已在 SCHEMA_SQL 建立）
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS attachment (
          file_path     TEXT PRIMARY KEY,
          display_name  TEXT NOT NULL,
          size          INTEGER NOT NULL,
          tier          INTEGER NOT NULL,
          document_guid TEXT,
          source        TEXT NOT NULL,
          cloud_key     TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_attachment_guid ON attachment(document_guid);
        CREATE TABLE IF NOT EXISTS attachment_doc (
          file_path     TEXT NOT NULL,
          document_guid TEXT NOT NULL,
          PRIMARY KEY (file_path, document_guid)
        );
        CREATE TABLE IF NOT EXISTS note_file (
          document_guid TEXT NOT NULL,
          rel_path      TEXT NOT NULL,
          size          INTEGER NOT NULL,
          md5           TEXT NOT NULL,
          snapshot      TEXT,
          is_body       INTEGER NOT NULL DEFAULT 0,
          PRIMARY KEY (document_guid, rel_path)
        );
        CREATE INDEX IF NOT EXISTS idx_note_file_guid ON note_file(document_guid);
        -- v7 增量表（标签双向同步）。**刻意不抬 `schema_version`**：这是纯新增表，
        -- 既有表结构与远端清单契约一字未改 —— 抬版本会让所有 v7 库撞上
        -- 「LIBRARY_REBUILD_REQUIRED」强制重建，且 `sync.rs` 的远端清单版本闸
        -- （只认 7）会与旧端互拒。旧二进制打开本库只会忽略这张表，不会损坏。
        CREATE TABLE IF NOT EXISTS note_tag (
          guid TEXT NOT NULL,
          tag  TEXT NOT NULL,
          PRIMARY KEY (guid, tag)
        );
        CREATE INDEX IF NOT EXISTS idx_note_tag_guid ON note_tag(guid);
        "#,
    )
    .map_err(|e| e.to_string())?;

    // 2) deleted 补列（SQLite 无 IF NOT EXISTS，先查列存在性；重复执行无副作用）
    let cols = table_columns(conn, "deleted")?;
    for (col, ddl) in [
        ("title", "ALTER TABLE deleted ADD COLUMN title TEXT"),
        ("size", "ALTER TABLE deleted ADD COLUMN size INTEGER"),
        ("exported_md5", "ALTER TABLE deleted ADD COLUMN exported_md5 TEXT"),
        ("note_json", "ALTER TABLE deleted ADD COLUMN note_json TEXT"),
        ("trash_rel", "ALTER TABLE deleted ADD COLUMN trash_rel TEXT"),
        (
            "synced_revision",
            "ALTER TABLE deleted ADD COLUMN synced_revision INTEGER NOT NULL DEFAULT 0",
        ),
        // v7（§3.3）：删除前的文件表 JSON 快照，与 note_json 同生共死
        ("files_json", "ALTER TABLE deleted ADD COLUMN files_json TEXT"),
    ] {
        if !cols.iter().any(|c| c == col) {
            conn.execute_batch(ddl).map_err(|e| e.to_string())?;
        }
    }

    // 3) note/attachment 的 v5/v6 列（新库已在 SCHEMA_SQL 建立，这里只补缺）
    let note_cols = table_columns(conn, "note")?;
    for (col, ddl) in [
        ("revision", "ALTER TABLE note ADD COLUMN revision INTEGER NOT NULL DEFAULT 0"),
        ("origin", "ALTER TABLE note ADD COLUMN origin TEXT NOT NULL DEFAULT 'wiznote'"),
        (
            "content_format",
            "ALTER TABLE note ADD COLUMN content_format TEXT NOT NULL DEFAULT 'html'",
        ),
        ("dirty_info", "ALTER TABLE note ADD COLUMN dirty_info INTEGER NOT NULL DEFAULT 0"),
        ("dirty_data", "ALTER TABLE note ADD COLUMN dirty_data INTEGER NOT NULL DEFAULT 0"),
        (
            "synced_revision",
            "ALTER TABLE note ADD COLUMN synced_revision INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        if !note_cols.iter().any(|c| c == col) {
            conn.execute_batch(ddl).map_err(|e| e.to_string())?;
        }
    }
    let att_cols = table_columns(conn, "attachment")?;
    for (col, ddl) in [
        ("dirty", "ALTER TABLE attachment ADD COLUMN dirty INTEGER NOT NULL DEFAULT 0"),
        (
            "synced_revision",
            "ALTER TABLE attachment ADD COLUMN synced_revision INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        if !att_cols.iter().any(|c| c == col) {
            conn.execute_batch(ddl).map_err(|e| e.to_string())?;
        }
    }

    // 4) 类型级水位键（照为知 `WIZ_META.SYNC_INFO` 冗余存水位）：缺则建 0
    for k in [DOCUMENT_WATERMARK, ATTACHMENT_WATERMARK, DELETED_WATERMARK] {
        if get_meta(conn, k)?.is_none() {
            set_meta(conn, k, "0")?;
        }
    }

    // 5) 版本写回
    set_meta(conn, "schema_version", SCHEMA_VERSION)?;
    Ok(())
}

/// `migrate` 的列清单小工具（v7 起只有这一处需要，避免每段各抄一遍 PRAGMA）
fn table_columns(conn: &Connection, table: &str) -> Result<Vec<String>, String> {
    let mut st = conn
        .prepare(&format!("PRAGMA table_info('{table}')"))
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|e| e.to_string())?;
    Ok(rows.flatten().collect())
}

/// `open_or_create` + `migrate` 的标准入口（阶段二起所有同步路径使用）
pub fn open_and_migrate(dest_root: &Path) -> Result<Connection, String> {
    let conn = open_or_create(dest_root)?;
    migrate(&conn)?;
    Ok(conn)
}

/// **只读**打开现有清单（mode=ro URI）：不建库、不迁移、不写任何字节。
/// 供一致性自检 / 巡检使用 —— 自检是诊断动作，不该有副作用（尤其对真实库）。
/// 前提：清单已存在（不存在 → `MANIFEST_MISSING`，调用方先跑 `validate_library`）。
pub fn open_readonly(dest_root: &Path) -> Result<Connection, String> {
    let db = manifest_path(dest_root);
    if !db.is_file() {
        return Err(format!("MANIFEST_MISSING: {}", db.display()));
    }
    let uri = format!("file:{}?mode=ro", crate::indexer::url_encode_path(&db));
    Connection::open_with_flags(
        &uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- attachment（v2）

/// 库内附件的**系统保留目录**（下划线前缀，浏览侧不显示）。
///
/// 约定来源：`版本1.md·第一篇` §FR-11 第 1 条 —— 库根只有「目录树 + 每篇 zip + `export.db`」，
/// `_trash/`、`_conflicts/`、`_attachments/` 是保留区。
///
/// 为什么不能落库根顶层 `attachments/`（A1'）：库根本身就是笔记目录树与同步根，
/// 顶层 `attachments/` 会与同名笔记目录混淆；且 `check_invariants` 的孤儿扫描只豁免
/// 顶层 `_` 前缀目录 ⇒ 附件里若含 `.zip` 会被误报「孤儿文件（无清单行）」。
pub const ATTACH_DIR: &str = "_attachments";

/// Tier 4（未与任何笔记关联）附件的保留目录。清单里 `file_path` 本就是
/// `_unlinked_attachments/…`，故 [`disk_rel_path`] 对它原样返回。
pub const UNLINKED_ATTACH_DIR: &str = "_unlinked_attachments";

/// 清单 `attachment.file_path`（**源相对路径**，Q15）→ **库内磁盘相对路径**。
///
/// - `attachments/x.log`（Tier 1–3）→ `_attachments/x.log`
/// - `_unlinked_attachments/x`（Tier 4）与其它形态 **原样返回**（它们本就在保留区）
///
/// **只影响磁盘落点**：清单 `file_path` 与云端对象键推导仍保持源相对口径
/// （`{prefix}/native/attachments/…`）—— 键即协议，不随本地布局改动。
pub fn disk_rel_path(file_path: &str) -> String {
    match file_path.strip_prefix("attachments/") {
        Some(rest) => format!("{ATTACH_DIR}/{rest}"),
        None => file_path.to_string(),
    }
}

/// `attachment` 表一行（§5.4）
#[derive(Debug, Clone)]
pub struct ManifestAttachment {
    /// 相对源数据根的路径（Q15），如 `attachments/{0f15…}band-rdma-server58-1v1.log`
    pub file_path: String,
    pub display_name: String,
    pub size: i64,
    pub tier: i64,
    /// 单归属时为目标 guid；多归属（Tier3）/未归属（Tier4）为 NULL，明细在 attachment_doc
    pub document_guid: Option<String>,
    pub source: String,
    /// 云端对象键（相对 prefix）；tier=0（db-missing，无文件）为 NULL
    pub cloud_key: Option<String>,
}

pub fn load_attachments(conn: &Connection) -> Result<Vec<ManifestAttachment>, String> {
    let mut st = conn
        .prepare(
            "SELECT file_path, display_name, size, tier, document_guid, source, cloud_key
             FROM attachment ORDER BY file_path",
        )
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| {
            Ok(ManifestAttachment {
                file_path: r.get(0)?,
                display_name: r.get(1)?,
                size: r.get(2)?,
                tier: r.get(3)?,
                document_guid: r.get(4)?,
                source: r.get(5)?,
                cloud_key: r.get(6)?,
            })
        })
        .map_err(|e| e.to_string())?;
    Ok(rows.flatten().collect())
}

fn upsert_attachment(conn: &Connection, a: &ManifestAttachment) -> Result<(), String> {
    // §11.5：**新插入的附件行一律置脏**（`dirty=1`）—— 与 [`upsert_note`] 的 INSERT 支同构：
    // 刚入库的附件按定义就是「有内容待上行」，不依赖调用方记得去置脏。
    // **UPDATE 支刻意不碰闩**：`populate_attachments_from_index` 在导入/重建时会被反复调用，
    // 碰它就会把已同步的附件重新置脏 ⇒ 附件上行差集永远非空。
    // tier=0（db-missing）行没有文件也没有云端对象 ⇒ 不置脏，否则每轮上行都会挂一条永远清不掉的闩。
    conn.execute(
        "INSERT INTO attachment(file_path, display_name, size, tier, document_guid, source, cloud_key, dirty)
         VALUES (?1,?2,?3,?4,?5,?6,?7, CASE WHEN ?4 <> 0 THEN 1 ELSE 0 END)
         ON CONFLICT(file_path) DO UPDATE SET
           display_name=?2, size=?3, tier=?4, document_guid=?5, source=?6, cloud_key=?7",
        rusqlite::params![
            a.file_path,
            a.display_name,
            a.size,
            a.tier,
            a.document_guid,
            a.source,
            a.cloud_key,
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn set_attachment_cloud_key(conn: &Connection, file_path: &str, cloud_key: Option<&str>) -> Result<(), String> {
    conn.execute(
        "UPDATE attachment SET cloud_key = ?2 WHERE file_path = ?1",
        rusqlite::params![file_path, cloud_key],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// 把派生索引（~/.zhiluo/index.db）的 `attachment` + `attachment_doc` 装入清单（§5.4）。
/// - `file_path` 落盘为**相对 data_dir** 的路径（Q15）：已是相对路径的原样保留（幂等），
///   绝对路径则剥去 data_dir 前缀；在 data_dir 之外的行记 warning 并跳过；
/// - 多归属（Tier3）行 document_guid 置 NULL、明细入 attachment_doc；
/// - 幂等：重复执行结果一致（INSERT OR REPLACE）。
pub fn populate_attachments_from_index(
    conn: &Connection,
    derived_index_db: &Path,
    data_dir: &Path,
) -> Result<Vec<String>, String> {
    let src = Connection::open_with_flags(
        derived_index_db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|e| format!("打开派生索引失败: {e}"))?;

    #[derive(Debug)]
    struct Row {
        file_path: String,
        display_name: String,
        size: i64,
        tier: i64,
        document_guid: Option<String>,
        source: String,
    }
    let mut st = src
        .prepare(
            "SELECT file_path, display_name, ifnull(size,0), ifnull(tier,0),
                    document_guid, ifnull(source,'')
             FROM attachment ORDER BY file_path",
        )
        .map_err(|e| e.to_string())?;
    let rows: Vec<Row> = st
        .query_map([], |r| {
            Ok(Row {
                file_path: r.get(0)?,
                display_name: r.get(1)?,
                size: r.get(2)?,
                tier: r.get(3)?,
                document_guid: r.get(4)?,
                source: r.get(5)?,
            })
        })
        .map_err(|e| e.to_string())?
        .flatten()
        .collect();
    drop(st);

    // 多归属展开（Tier3）
    let mut docs: HashMap<String, Vec<String>> = HashMap::new();
    {
        let mut st = src
            .prepare("SELECT file_path, document_guid FROM attachment_doc")
            .map_err(|e| e.to_string())?;
        let pairs = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?
            .flatten();
        for (fp, dg) in pairs {
            docs.entry(fp).or_default().push(dg);
        }
    }

    let data_root = data_dir.canonicalize().unwrap_or_else(|_| data_dir.to_path_buf());
    let mut warnings = Vec::new();
    let mut count = 0usize;
    for r in rows {
        // Q15：绝对路径 → 相对（保留全部层级，不取 basename）
        let rel = {
            let p = Path::new(&r.file_path);
            match p.strip_prefix(&data_root).or_else(|_| p.strip_prefix(data_dir)) {
                Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
                Err(_) => {
                    if Path::new(&r.file_path).is_absolute() {
                        warnings.push(format!("附件在源数据目录之外，跳过: {}", r.file_path));
                        continue;
                    }
                    r.file_path.clone() // 已是相对路径（幂等重跑）
                }
            }
        };
        let multi = docs.get(&r.file_path);
        let document_guid = match multi {
            Some(v) if v.len() == 1 => Some(v[0].clone()),
            _ => r.document_guid.clone(), // 多归属/未归属 → NULL，明细在 attachment_doc
        };
        let att = ManifestAttachment {
            file_path: rel.clone(),
            display_name: r.display_name.clone(),
            size: r.size,
            tier: r.tier,
            document_guid,
            source: r.source.clone(),
            cloud_key: None, // 上行时回填
        };
        upsert_attachment(conn, &att)?;
        if let Some(v) = multi {
            if v.len() > 1 {
                for dg in v {
                    conn.execute(
                        "INSERT OR REPLACE INTO attachment_doc(file_path, document_guid) VALUES (?1, ?2)",
                        rusqlite::params![rel, dg],
                    )
                    .map_err(|e| e.to_string())?;
                }
            }
        }
        count += 1;
    }
    if count > 0 {
        warnings.insert(0, format!("清单装入附件 {count} 条"));
    }
    Ok(warnings)
}

/// 不变量自检第 4 条（§5.4/§9）：attachment 行数与磁盘上的附件实体一致。
///
/// **口径（A1' 后）**：清单 `file_path` 是**源相对路径**（`attachments/…` / `_unlinked_attachments/…`），
/// 库内实体落**系统保留区**（`_attachments/…` / `_unlinked_attachments/…`）⇒ 两侧都用
/// [`disk_rel_path`] 映射到库内磁盘相对路径后再比对，告警文本也以磁盘口径列出。
///
/// 注意：本函数目前**没有调用者**（`check_invariants_impl` 只实现了第 1–3 条），
/// 属待接线项；此处先把口径改对并配单测，避免接线时按错目录比对。
pub fn check_attachment_invariants(conn: &Connection, data_dir: &Path) -> Result<Vec<String>, String> {
    let mut warns = Vec::new();
    let rows = load_attachments(conn)?;

    // 磁盘侧：两个保留区内的实体文件，落库内磁盘相对路径
    let mut disk: HashSet<String> = HashSet::new();
    for dir in [ATTACH_DIR, UNLINKED_ATTACH_DIR] {
        let d = data_dir.join(dir);
        if !d.is_dir() {
            continue;
        }
        for e in std::fs::read_dir(&d).map_err(|e| e.to_string())?.flatten() {
            if e.path().is_file() && e.file_name() != ".DS_Store" {
                disk.insert(format!("{dir}/{}", e.file_name().to_string_lossy()));
            }
        }
    }
    // 清单侧：同口径映射；tier=0（db-missing）行无实体文件，排除
    let listed: HashSet<String> = rows
        .iter()
        .filter(|a| a.tier != 0)
        .map(|a| disk_rel_path(&a.file_path))
        .collect();

    let n_rows_with_file = rows.iter().filter(|a| a.tier != 0).count();
    if rows.len() != n_rows_with_file {
        warns.push(format!("attachment 含 tier=0 行 {} 条（仅元数据，不计文件数）", rows.len() - n_rows_with_file));
    }
    for f in disk.difference(&listed) {
        warns.push(format!("磁盘附件无清单行: {f}"));
    }
    for f in listed.difference(&disk) {
        warns.push(format!("清单行缺文件: {f}"));
    }
    Ok(warns)
}

// ------------------------------------------- v7 文件表（`docs/云存储同步设计2.md` §3.2）
//
// 一篇笔记 = 一个目录；`note` 行表示「一篇」，`note_file` 行表示「这篇有哪些文件」。
// `note.exported_path` 是**目录**路径，`note.exported_md5` 是**目录摘要**（[`note_digest`]）。

/// 库内正文文件名（恒为它；库内不再接受 `index.html` 作为正文）
pub const NOTE_BODY: &str = "note.md";

/// 打开到 v6 及更早的库（zip 形态）—— 不做兼容，要求重建（§11.8）
pub const ERR_LIBRARY_REBUILD_REQUIRED: &str = "LIBRARY_REBUILD_REQUIRED";
/// 文件表不合法：缺正文 / 多正文 / 路径重复
pub const ERR_NOTE_FILE_SET_INVALID: &str = "SYNC_NOTE_FILE_SET_INVALID";
/// `rel_path` / 笔记目录不安全
pub const ERR_PATH_UNSAFE: &str = "SYNC_PATH_UNSAFE";

/// NFC 归一化（§4.2 第 2 条）：macOS 返回 NFD，Windows/Linux 常见 NFC，
/// 不归一化会让同一文件在三端生成不同的 `rel_path` / 对象键。
pub fn nfc(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    s.nfc().collect()
}

/// 不进入文件表的文件名（§4.2 第 3 条）：系统隐藏文件与写路径临时文件。
///
/// 前缀口径（2026-11-13）：新写入的临时文件统一用 `.zhiluo-*`；
/// **旧前缀 `.wizreader-*` 仍必须忽略** —— 升级前崩溃残留的 tmp / restore / import
/// 目录还在真实库磁盘上，若不再忽略会被扫进规范树当成笔记文件同步。
/// 双前缀是兼容判据，不是残留的旧命名。
pub fn is_ignored_name(name: &str) -> bool {
    matches!(name, ".DS_Store" | "Thumbs.db" | "desktop.ini")
        || name.ends_with(".tmp")
        || name.starts_with(".zhiluo-")
        || name.starts_with(".wizreader-")
}

/// `rel_path` 是否需要被忽略（任一层命中即忽略）
pub fn is_ignored_rel(rel: &str) -> bool {
    rel.split('/').any(is_ignored_name)
}

/// `rel_path` 安全校验（与 `ZipService::sanitize_entry_path` 同口径，§3.2 约束 3）：
/// 相对、无 `..`、无反斜杠、无盘符、无 NUL、无空段。
pub fn is_safe_rel_path(rel: &str) -> bool {
    if rel.is_empty() || rel.contains('\\') || rel.contains('\0') || rel.starts_with('/') {
        return false;
    }
    // 盘符（`C:...`）而非普通冒号：文件名里的冒号是合法的
    let b = rel.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return false;
    }
    rel.split('/').all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

/// `note_file` 一行（§3.2）。
///
/// `snapshot` 语义：
/// - `Some(hex)` = 该对象就是这个文件的当前内容（已在云端某个不可变快照里）；
/// - `None` = 当前内容还没上传（本地新建 / 刚导入 / 内容刚改 / 待首次提交）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NoteFile {
    /// 笔记目录内逻辑路径，'/' 分隔，NFC（如 `note.md` / `index_files/a.png`）
    pub rel_path: String,
    pub size: i64,
    /// 该文件当前内容的 md5（hex）
    pub md5: String,
    #[serde(default)]
    pub snapshot: Option<String>,
    #[serde(default)]
    pub is_body: bool,
}

impl NoteFile {
    pub fn new(rel_path: &str, size: i64, md5: &str) -> Self {
        let rel = nfc(rel_path);
        Self {
            is_body: rel == NOTE_BODY,
            rel_path: rel,
            size,
            md5: md5.to_string(),
            snapshot: None,
        }
    }
}

/// 目录摘要（§3.4）：**只由「路径集合 + 各文件内容」决定**，与时间、写入顺序无关。
///
/// `digest = md5(按 rel_path 的 UTF-8 字节序排序后，逐行拼接 rel_path + 0x00 + md5 + 0x0A)`
pub fn note_digest(files: &[NoteFile]) -> String {
    let mut v: Vec<&NoteFile> = files.iter().collect();
    v.sort_by(|a, b| a.rel_path.as_bytes().cmp(b.rel_path.as_bytes()));
    let mut h = Md5::new();
    for f in v {
        h.update(f.rel_path.as_bytes());
        h.update([0u8]);
        h.update(f.md5.as_bytes());
        h.update([b'\n']);
    }
    format!("{:x}", h.finalize())
}

/// 文件表自检（写路径 / 导入 / 下行 / 历史恢复 / verify 五处共用，§3.2）：
/// ① 至少 1 行，`is_body=1` 恰好 1 行；② 正文恒为 `note.md`；
/// ③ 路径安全且不重复；④ 文件行与 `is_body` 标志自洽。
pub fn validate_note_files(files: &[NoteFile]) -> Result<(), String> {
    if files.is_empty() {
        return Err(format!("{ERR_NOTE_FILE_SET_INVALID}: 文件表为空（每篇至少一个文件）"));
    }
    let mut seen = HashSet::new();
    let mut bodies = 0;
    for f in files {
        if !is_safe_rel_path(&f.rel_path) {
            return Err(format!("{ERR_PATH_UNSAFE}: 非法 rel_path {}", f.rel_path));
        }
        if is_ignored_rel(&f.rel_path) {
            return Err(format!("{ERR_NOTE_FILE_SET_INVALID}: 忽略文件不得入表 {}", f.rel_path));
        }
        if !seen.insert(f.rel_path.as_str()) {
            return Err(format!("{ERR_NOTE_FILE_SET_INVALID}: rel_path 重复 {}", f.rel_path));
        }
        if f.is_body {
            bodies += 1;
            if f.rel_path != NOTE_BODY {
                return Err(format!(
                    "{ERR_NOTE_FILE_SET_INVALID}: 正文行必须是 {NOTE_BODY}，实际 {}",
                    f.rel_path
                ));
            }
        }
    }
    if bodies != 1 {
        return Err(format!(
            "{ERR_NOTE_FILE_SET_INVALID}: is_body=1 必须恰好一行，实际 {bodies} 行"
        ));
    }
    if !files.iter().any(|f| f.rel_path == NOTE_BODY && f.is_body) {
        return Err(format!("{ERR_NOTE_FILE_SET_INVALID}: 缺少正文行 {NOTE_BODY}"));
    }
    Ok(())
}

/// 读**全库**文件表：`guid → Vec<NoteFile>`（按 rel_path 排序）。
/// 表缺失（只读打开 v6 库）→ 空表，不报错（读侧宽容，§19.5 缺陷 ① 同源）。
pub fn load_note_files(conn: &Connection) -> Result<HashMap<String, Vec<NoteFile>>, String> {
    if !table_exists(conn, "note_file") {
        return Ok(HashMap::new());
    }
    let mut st = conn
        .prepare(
            "SELECT document_guid, rel_path, size, md5, snapshot, is_body
             FROM note_file ORDER BY document_guid, rel_path",
        )
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                NoteFile {
                    rel_path: r.get(1)?,
                    size: r.get(2)?,
                    md5: r.get(3)?,
                    snapshot: r.get(4)?,
                    is_body: r.get::<_, i64>(5)? != 0,
                },
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut out: HashMap<String, Vec<NoteFile>> = HashMap::new();
    for row in rows.flatten() {
        out.entry(row.0).or_default().push(row.1);
    }
    Ok(out)
}

/// 读**单篇**文件表（按 rel_path 排序）
pub fn load_note_files_one(conn: &Connection, guid: &str) -> Result<Vec<NoteFile>, String> {
    if !table_exists(conn, "note_file") {
        return Ok(Vec::new());
    }
    let g = guid.trim().trim_matches(['{', '}']);
    let mut st = conn
        .prepare(
            "SELECT rel_path, size, md5, snapshot, is_body FROM note_file
             WHERE document_guid = ?1 ORDER BY rel_path",
        )
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([g], |r| {
            Ok(NoteFile {
                rel_path: r.get(0)?,
                size: r.get(1)?,
                md5: r.get(2)?,
                snapshot: r.get(3)?,
                is_body: r.get::<_, i64>(4)? != 0,
            })
        })
        .map_err(|e| e.to_string())?;
    Ok(rows.flatten().collect())
}

/// 整篇替换文件表（导入 / 下行 / 恢复 / 写入后维护的唯一写入口）。
/// 调用方负责在同一事务里同步 `note.exported_*`（[`commit_note_files`] 一步做完）。
pub fn replace_note_files(conn: &Connection, guid: &str, files: &[NoteFile]) -> Result<(), String> {
    let g = guid.trim().trim_matches(['{', '}']);
    conn.execute("DELETE FROM note_file WHERE document_guid = ?1", [g])
        .map_err(|e| e.to_string())?;
    for f in files {
        conn.execute(
            "INSERT INTO note_file(document_guid, rel_path, size, md5, snapshot, is_body)
             VALUES (?1,?2,?3,?4,?5,?6)",
            rusqlite::params![g, f.rel_path, f.size, f.md5, f.snapshot, f.is_body as i64],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 单文件行 upsert（写路径只改一个文件时用；不动其它行）
pub fn upsert_note_file(conn: &Connection, guid: &str, f: &NoteFile) -> Result<(), String> {
    let g = guid.trim().trim_matches(['{', '}']);
    conn.execute(
        "INSERT INTO note_file(document_guid, rel_path, size, md5, snapshot, is_body)
         VALUES (?1,?2,?3,?4,?5,?6)
         ON CONFLICT(document_guid, rel_path) DO UPDATE SET
           size=?3, md5=?4, snapshot=?5, is_body=?6",
        rusqlite::params![g, f.rel_path, f.size, f.md5, f.snapshot, f.is_body as i64],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// 删单个文件行（删除篇内文件时用）
pub fn delete_note_file(conn: &Connection, guid: &str, rel_path: &str) -> Result<(), String> {
    let g = guid.trim().trim_matches(['{', '}']);
    conn.execute(
        "DELETE FROM note_file WHERE document_guid = ?1 AND rel_path = ?2",
        rusqlite::params![g, nfc(rel_path)],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// 删整篇文件行（删 note 行时必须显式调用，§3.2 约束 5）
pub fn delete_note_files(conn: &Connection, guid: &str) -> Result<(), String> {
    let g = guid.trim().trim_matches(['{', '}']);
    conn.execute("DELETE FROM note_file WHERE document_guid = ?1", [g])
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// 回填单文件行的快照（提交点用）
pub fn set_note_file_snapshot(
    conn: &Connection,
    guid: &str,
    rel_path: &str,
    snapshot: Option<&str>,
) -> Result<(), String> {
    let g = guid.trim().trim_matches(['{', '}']);
    conn.execute(
        "UPDATE note_file SET snapshot = ?3 WHERE document_guid = ?1 AND rel_path = ?2",
        rusqlite::params![g, nfc(rel_path), snapshot],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// 把某篇所有文件行的快照清空（内容改了之后必须置 NULL，§3.2 约束 6）
pub fn clear_note_file_snapshots(conn: &Connection, guid: &str) -> Result<(), String> {
    let g = guid.trim().trim_matches(['{', '}']);
    conn.execute(
        "UPDATE note_file SET snapshot = NULL WHERE document_guid = ?1",
        [g],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// 库内文件表快照是否为「已全部上传」形态（`verify` 用；未下载的篇例外）
pub fn note_files_all_synced(files: &[NoteFile]) -> bool {
    !files.is_empty() && files.iter().all(|f| f.snapshot.is_some())
}

/// 扫描一个笔记**目录**，产出文件表（导入 / rescan / rebuild / verify 共用）。
///
/// - 不跟随符号链接、特殊文件跳过；
/// - 忽略项（[`is_ignored_name`]）不入表；
/// - 不写盘、不碰清单：纯读取 + 哈希。
pub fn scan_note_dir(dir: &Path) -> Result<Vec<NoteFile>, String> {
    let mut out = Vec::new();
    let mut stack: Vec<(PathBuf, String)> = vec![(dir.to_path_buf(), String::new())];
    while let Some((cur, prefix)) = stack.pop() {
        let entries = match std::fs::read_dir(&cur) {
            Ok(e) => e,
            Err(e) => return Err(format!("读取目录失败 {}: {e}", cur.display())),
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if is_ignored_name(&name) {
                continue;
            }
            let ft = match e.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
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
                let rel = nfc(&rel);
                let meta = e.metadata().map_err(|e| e.to_string())?;
                let md5 = md5_file(&e.path())?;
                out.push(NoteFile {
                    is_body: rel == NOTE_BODY,
                    rel_path: rel,
                    size: meta.len() as i64,
                    md5,
                    snapshot: None,
                });
            }
        }
    }
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(out)
}

/// 原子写单文件（§9.2）：同目录 `*.tmp` → fsync → rename。返回 `(size, md5)`。
pub fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(i64, String), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_file_name(format!(
        ".zhiluo-{}.tmp",
        path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
    ));
    {
        let mut f = File::create(&tmp).map_err(|e| e.to_string())?;
        f.write_all(bytes).map_err(|e| e.to_string())?;
        f.flush().map_err(|e| e.to_string())?;
        // fsync 失败不该阻断写入（部分文件系统/网盘不支持），只降级为「可能丢 ren 前的缓存」
        let _ = f.sync_all();
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })?;
    let mut h = Md5::new();
    h.update(bytes);
    Ok((bytes.len() as i64, format!("{:x}", h.finalize())))
}

pub fn load_notes(conn: &Connection) -> Result<HashMap<String, ManifestNote>, String> {
    // v5 列探测：`open_readonly` 刻意不迁移，故读侧不得假定 `origin` / `content_format` 存在
    // （老库上直接引用会报 `no such column`，§3.3 / §19.5 缺陷 ①）。缺失时按 v4 的隐含默认取值。
    let origin_expr = if column_exists(conn, "note", "origin") {
        "origin".to_string()
    } else {
        format!("'{ORIGIN_WIZNOTE}' AS origin")
    };
    let cf_expr = if column_exists(conn, "note", "content_format") {
        "content_format".to_string()
    } else {
        format!("'{FORMAT_HTML}' AS content_format")
    };
    let sql = format!(
        // `ifnull(has_attachment,0)`：老清单上该列可为 NULL（v1 的 DDL 没写 NOT NULL DEFAULT），
        // 而 `r.get::<_,i64>` 遇 NULL 会报错 → 整行被 `flatten()` 丢掉，表现为"库里有清单却读不到任何篇"。
        // 读侧必须比写侧宽容（§19.5 缺陷 ① 的同类问题）。
        // 注：v6 的**脏闩与 synced_revision 刻意不在这里读** —— 它们是判据专用量，只经
        // [`load_unsynced_note_guids`] / [`load_note_synced_revisions`] 访问。这样 `ManifestNote`
        // 就永远不会携带"可用于判据的计数器"，从类型上就挡住了"顺手拿 revision 比大小"。
        "SELECT guid, title, location, created, data_modified, url, doc_type,
                ifnull(has_attachment, 0), package_size, exported_path, exported_size,
                exported_md5, export_mode, exported_at, {origin_expr}, {cf_expr}
         FROM note"
    );
    let mut st = conn.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| {
            Ok(ManifestNote {
                guid: r.get(0)?,
                title: r.get(1)?,
                location: r.get(2)?,
                created: r.get(3)?,
                data_modified: r.get(4)?,
                url: r.get(5)?,
                doc_type: r.get(6)?,
                has_attachment: r.get::<_, i64>(7)? > 0,
                package_size: r.get(8)?,
                exported_path: r.get(9)?,
                exported_size: r.get(10)?,
                exported_md5: r.get(11)?,
                export_mode: r.get(12)?,
                exported_at: r.get(13)?,
                origin: r.get(14)?,
                content_format: r.get(15)?,
            })
        })
        .map_err(|e| e.to_string())?;
    Ok(rows.flatten().map(|n| (n.guid.clone(), n)).collect())
}

/// 取**单篇**清单行（按需下载的入口：拉取前先问清单"这篇应该是什么样"）。
///
/// 实现直接复用 [`load_notes`] 再取一个键：单篇拉取是"用户点一下"级别的事件（不是批量循环），
/// 全表 1780 行的解析开销远小于一次网络往返；而**另写一条 SELECT 就等于第二份列清单**，
/// 以后加列必然漏改一处（v5 的 `origin`/`content_format` 就踩过）。
/// `guid` 允许带花括号（云端对象键形态），这里先归一。
pub fn load_one_note(conn: &Connection, guid: &str) -> Result<Option<ManifestNote>, String> {
    let g = guid.trim().trim_matches(['{', '}']);
    Ok(load_notes(conn)?.remove(g))
}

/// 全表**行级 revision**（v3 列）→ `guid → revision`。U5 冲突检测用（与远端清单逐篇比对）。
/// 列缺失（v2 老库）→ 返回空表（调用方按 0 处理），不报错。
pub fn load_note_revisions(conn: &Connection) -> Result<HashMap<String, i64>, String> {
    if !column_exists(conn, "note", "revision") {
        return Ok(HashMap::new());
    }
    let mut st = conn
        .prepare("SELECT guid, ifnull(revision, 0) FROM note")
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .map_err(|e| e.to_string())?;
    Ok(rows.flatten().collect())
}

/// 表是否存在（迁移与只读路径降级共用；用法同 [`column_exists`]）
pub fn table_exists(conn: &Connection, table: &str) -> bool {
    let found = conn
        .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name=?1")
        .ok()
        .and_then(|mut st| {
            let rows = st.query_map([table], |r| r.get::<_, String>(0)).ok()?;
            Some(rows.flatten().any(|n| n == table))
        })
        .unwrap_or(false);
    found
}

/// 墓碑（`deleted` 表）里的 guid 集合。
///
/// 用途：**区分"远端删过这篇"与"远端从没见过这篇"** —— 两者在 `note` 表里都表现为"没有"，
/// 但同步语义完全相反：前者是正常删除传播（下行把本地文件移进 `_trash`），
/// 后者是本地新增（下行会把这份"清单里没有的文件"当成垃圾处理）。只读端护栏（R7）靠它避免
/// 把前一种误判成"本地改过"而拒绝下行。
pub fn load_tombstone_guids(conn: &Connection) -> Result<HashSet<String>, String> {
    if !table_exists(conn, "deleted") {
        return Ok(HashSet::new());
    }
    let mut st = conn
        .prepare("SELECT guid FROM deleted")
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    Ok(rows.flatten().collect())
}

pub fn upsert_note(conn: &Connection, n: &ManifestNote) -> Result<(), String> {
    // v6：**新插入的行一律置脏**（`dirty_info=1, dirty_data=1`）—— 新行按定义就是
    // "有内容待上行"，这就是 `docs/版本2.md·第一篇` §5 末条的"导入即置脏"。
    // **UPDATE 支刻意不碰闩**：复用支（内容未变的重写，如导出增量复用）必须保住原有闩值，
    // 否则每跑一次导出就会把全库置脏 ⇒ 增量上行彻底失效。
    // 由"INSERT 置脏 / UPDATE 不动"这一对行为覆盖所有建库路径（导入、重建、CLI 造库），
    // 不依赖任何调用方记得去置脏。
    conn.execute(
        "INSERT INTO note(guid, title, location, created, data_modified, url, doc_type,
                          has_attachment, package_size, exported_path, exported_size,
                          exported_md5, export_mode, exported_at, origin, content_format,
                          dirty_info, dirty_data)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,1,1)
         ON CONFLICT(guid) DO UPDATE SET
           title=?2, location=?3, created=?4, data_modified=?5, url=?6, doc_type=?7,
           has_attachment=?8, package_size=?9, exported_path=?10, exported_size=?11,
           exported_md5=?12, export_mode=?13, exported_at=?14, origin=?15, content_format=?16",
        rusqlite::params![
            n.guid,
            n.title,
            n.location,
            n.created,
            n.data_modified,
            n.url,
            n.doc_type,
            n.has_attachment as i64,
            n.package_size,
            n.exported_path,
            n.exported_size,
            n.exported_md5,
            n.export_mode,
            n.exported_at,
            n.origin,
            n.content_format,
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

// ---------------------------------------------------------------- 标签（note_tag）
//
// **为什么是独立表而不是 `note.tags` 列**：`ManifestNote` 的每个字段都是「一篇一个值」，
// 而标签是「一篇 N 个值」；拆表后既不必给 ~20 处 `ManifestNote { .. }` 构造点补字段，
// 也不会让 `upsert_note` 的 UPDATE 支意外清掉标签。
//
// **判据口径**：标签是**元数据**，与标题/目录同级 —— 它不参与 tree hash（改标签 = 零对象
// 上传，只多一条日志记录），但必须进 `is_dirty()`（否则本地改标签永远上不了行）。

/// **标签规范化**（唯一实现：库层写路径 / 云端下行 / 引擎判据三处共用）。
///
/// `trim` → 丢空 → 去重（保序，大小写敏感）→ NFC。三处必须同口径，否则
/// 「本地 `["重点"]` vs 云端 `[" 重点 "]`」会被判成脏 ⇒ 每轮重铸一版。
pub fn normalize_tags<S: AsRef<str>>(tags: &[S]) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(tags.len());
    for t in tags {
        let t = nfc(t.as_ref().trim());
        if t.is_empty() || out.iter().any(|x| x == &t) {
            continue;
        }
        out.push(t);
    }
    out
}

/// 读一篇的标签（按写入顺序）。表不存在（v5 老库只读打开）⇒ 空。
pub fn load_note_tags(conn: &Connection, guid: &str) -> Result<Vec<String>, String> {
    if !table_exists(conn, "note_tag") {
        return Ok(Vec::new());
    }
    let mut st = conn
        .prepare("SELECT tag FROM note_tag WHERE guid = ?1 ORDER BY rowid")
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([guid], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    Ok(rows.flatten().collect())
}

/// 读全库标签（`list_notes` 用：一次查询换掉 N 次单篇查询）。
pub fn load_all_note_tags(conn: &Connection) -> Result<HashMap<String, Vec<String>>, String> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    if !table_exists(conn, "note_tag") {
        return Ok(out);
    }
    let mut st = conn
        .prepare("SELECT guid, tag FROM note_tag ORDER BY rowid")
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(|e| e.to_string())?;
    for (guid, tag) in rows.flatten() {
        out.entry(guid).or_default().push(tag);
    }
    Ok(out)
}

/// **整组替换一篇的标签**（语义是"这一篇现在的标签就是这些"）。
///
/// 用替换而不是增量：增量要传"加哪些/删哪些"，三端各自维护差异只会多一类不一致。
/// 返回**规范化后**的值 —— 调用方（日志记录 / UI）必须用它，否则会把未规范化的
/// 字符串铸进云端记录，下次下行又被规范化 ⇒ 双方永远差一个空格。
pub fn replace_note_tags(conn: &Connection, guid: &str, tags: &[String]) -> Result<Vec<String>, String> {
    let norm = normalize_tags(tags);
    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    write_note_tags(&tx, guid, &norm)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(norm)
}

/// [`replace_note_tags`] 的**无事务内核**：调用方已有事务时用它（一次写必须是一件事，
/// 例如「换标签 + 置脏闩」不能拆成两个事务，否则中途失败会留下"标签变了但没人知道"）。
pub(crate) fn write_note_tags(conn: &Connection, guid: &str, tags: &[String]) -> Result<(), String> {
    conn.execute("DELETE FROM note_tag WHERE guid = ?1", [guid])
        .map_err(|e| e.to_string())?;
    let mut st = conn
        .prepare("INSERT OR IGNORE INTO note_tag(guid, tag) VALUES (?1, ?2)")
        .map_err(|e| e.to_string())?;
    for t in tags {
        st.execute(rusqlite::params![guid, t])
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

// ---------------------------------------------------------------- meta / 墓碑

pub fn get_meta(conn: &Connection, key: &str) -> Result<Option<String>, String> {
    let mut st = conn
        .prepare("SELECT value FROM meta WHERE key = ?1")
        .map_err(|e| e.to_string())?;
    let mut rows = st.query_map([key], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?;
    match rows.next() {
        Some(v) => Ok(Some(v.map_err(|e| e.to_string())?)),
        None => Ok(None),
    }
}

/// 写入/更新 meta 键（pub(crate)：导出流程也要维护 exported_at/export_mode 等）
pub fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = ?2",
        [key, value],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// 清单版本号自增（§8：单调递增、不依赖跨机时钟）；返回新值。
///
/// **v6 起这是"铸版"动作本身**（`docs/版本2.md·第一篇` §4.2 第 3 步）：只有 `sync_up` 的
/// **提交点**能调用它，且必须与"清闩 + 写 `synced_revision` + 推水位"同处一个事务。
/// **库内写路径不得调用**（§8 作废清单第 2 条）—— 本地改动只置闩，不铸版。
pub fn bump_revision(conn: &Connection, updated_at: &str) -> Result<u64, String> {
    let old = get_meta(conn, "revision")?
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let rev = old + 1;
    set_meta(conn, "revision", &rev.to_string())?;
    set_meta(conn, "updated_at", updated_at)?;
    Ok(rev)
}

// ------------------------------------------------- v6 判据三件套：闩 / 铸造号 / 水位
//
// 全部经**专用函数**访问，刻意不挂进 `ManifestNote`：判据只允许读这三样量，
// 而 `ManifestNote` 里带着 `data_modified` / `package_size` 等"看起来像版本"的字段，
// 让闩与它们混在一个结构体里，早晚会有人顺手拿去做判断。类型上分开，纪律才守得住。

/// 置**脏闩**（M2：写侧置、同步侧清）。`info` = 标题/目录/URL 变了；`data` = 内容变了。
///
/// 用 `OR` 语义累加：一次写路径只置自己那一段，不把另一段已有的脏擦掉。
/// 调用方必须与内容写入**同处一个事务**（置了闩却没写成内容 = 下次上传一份旧内容）。
pub fn mark_note_dirty(conn: &Connection, guid: &str, info: bool, data: bool) -> Result<(), String> {
    conn.execute(
        "UPDATE note SET dirty_info = dirty_info | ?2, dirty_data = dirty_data | ?3 WHERE guid = ?1",
        rusqlite::params![guid, info as i64, data as i64],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// 全表置脏（`dirty_data=1`）。用途：整库重建/批量导入后，让第一篇不落地就被漏传 ——
/// 新行按定义就是"有内容待上行"（`docs/版本2.md·第一篇` §5 末条的"导入即置脏"）。
/// 列不存在（v5 老库）→ 返回 0，不报错（`rebuild` 走 `open_or_create`，不保证已迁移）。
pub fn mark_all_notes_dirty(conn: &Connection) -> Result<usize, String> {
    if !column_exists(conn, "note", "dirty_data") {
        return Ok(0);
    }
    conn.execute("UPDATE note SET dirty_data = 1", []).map_err(|e| e.to_string())
}

/// 全表附件置脏（同上，附件维度）。
pub fn mark_all_attachments_dirty(conn: &Connection) -> Result<usize, String> {
    if !column_exists(conn, "attachment", "dirty") {
        return Ok(0);
    }
    conn.execute("UPDATE attachment SET dirty = 1", []).map_err(|e| e.to_string())
}

/// **本地有未上行改动**的篇目集合 —— 上行差量的**唯一判据**（§4.2 第 1 步）。
///
/// 注意与 [`load_dirty_guids`] 的区别：那个的语义是"**曾经**被本地写过"（`revision > 0`），
/// 服务于导出覆盖守卫（"别用源版本盖掉用户改过的篇"），是**历史**问题；
/// 这个是"**现在**有没有还没上行的改动"，是**同步**问题。二者的生命周期不同：
/// 同步成功后本集合清空，而 `revision` 永远 > 0。**不得互换使用。**
pub fn load_unsynced_note_guids(conn: &Connection) -> Result<HashSet<String>, String> {
    if !column_exists(conn, "note", "dirty_data") {
        return Ok(HashSet::new()); // v5 老库（只读打开）：无闩 ⇒ 视为无待上行项
    }
    let mut st = conn
        .prepare("SELECT guid FROM note WHERE dirty_info <> 0 OR dirty_data <> 0")
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    Ok(rows.flatten().collect())
}

/// 有未上行改动的篇目（`guid, dirty_info, dirty_data`）—— 供**报告/日志归因**用，
/// 不是判据（判据是 [`load_unsynced_note_guids`] 的集合是否为空）。
pub fn load_unsynced_note_detail(conn: &Connection) -> Result<Vec<(String, bool, bool)>, String> {
    if !column_exists(conn, "note", "dirty_data") {
        return Ok(Vec::new());
    }
    let mut st = conn
        .prepare("SELECT guid, dirty_info, dirty_data FROM note WHERE dirty_info <> 0 OR dirty_data <> 0")
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0, r.get::<_, i64>(2)? != 0))
        })
        .map_err(|e| e.to_string())?;
    let mut v: Vec<_> = rows.flatten().collect();
    v.sort();
    Ok(v)
}

/// 附件维度有未上行改动的 `file_path` 集合（同上，判据专用）。
pub fn load_unsynced_attachment_paths(conn: &Connection) -> Result<HashSet<String>, String> {
    if !column_exists(conn, "attachment", "dirty") {
        return Ok(HashSet::new());
    }
    let mut st = conn
        .prepare("SELECT file_path FROM attachment WHERE dirty <> 0")
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    Ok(rows.flatten().collect())
}

/// 尚未发布过的墓碑（`synced_revision = 0`）—— 上行差量的墓碑维度。
pub fn load_unpublished_tombstone_guids(conn: &Connection) -> Result<Vec<String>, String> {
    if !column_exists(conn, "deleted", "synced_revision") {
        return Ok(Vec::new());
    }
    let mut st = conn
        .prepare("SELECT guid FROM deleted WHERE synced_revision = 0")
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    let mut v: Vec<String> = rows.flatten().collect();
    v.sort();
    Ok(v)
}

/// `guid → synced_revision`（该篇最后一次进入云端的铸造号）。
/// **v6 里它是判据量，不只是命名用**：`sync_up` 的冲突判据第三条 = 「远端该篇 `synced_revision`
/// > 本端该篇 `synced_revision`」（= 条件 PUT 的本地代理），`sync_down` 的留档定名也用它。
pub fn load_note_synced_revisions(conn: &Connection) -> Result<HashMap<String, i64>, String> {
    if !column_exists(conn, "note", "synced_revision") {
        return Ok(HashMap::new());
    }
    let mut st = conn
        .prepare("SELECT guid, ifnull(synced_revision, 0) FROM note")
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .map_err(|e| e.to_string())?;
    Ok(rows.flatten().collect())
}

/// 单独改某篇的 `synced_revision`（**下行回写"本地版胜出"行时专用**）。
///
/// 用途很窄但不可省：`sync_down` 会把清单整体换成远端那一份，而"本地脏且内容分歧"的篇目
/// 末尾又要把**本地行**盖回去。此时 `synced_revision` 必须回写成本端**原来的**号，而不是照抄
/// 远端那个 —— 这个号回答的是"我这一版基于云端哪一号"。照抄远端会让 `sync_up` 的第三条判据
/// （远端 srev > 本端 srev）恒假 ⇒ 下一次上行**判不出真冲突**，把别人那一版静默覆盖。
pub fn set_note_synced_revision(conn: &Connection, guid: &str, rev: i64) -> Result<(), String> {
    if !column_exists(conn, "note", "synced_revision") {
        return Ok(());
    }
    conn.execute(
        "UPDATE note SET synced_revision = ?2 WHERE guid = ?1",
        rusqlite::params![guid, rev],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// 清闩 + 记铸造号（**提交点专用**）：上行成功的篇目，闩清零、`synced_revision` = 本轮铸造号。
/// 必须在**铸版同一个事务**里调用（`docs/版本2.md·第一篇` §4.2 第 3 步）。
pub fn mark_notes_synced(conn: &Connection, guids: &[String], rev: u64) -> Result<usize, String> {
    let mut n = 0;
    for g in guids {
        n += conn
            .execute(
                "UPDATE note SET dirty_info = 0, dirty_data = 0, synced_revision = ?2 WHERE guid = ?1",
                rusqlite::params![g, rev as i64],
            )
            .map_err(|e| e.to_string())?;
    }
    Ok(n)
}

/// 清附件闩 + 记铸造号（同上，附件维度）。
pub fn mark_attachments_synced(
    conn: &Connection,
    file_paths: &[String],
    rev: u64,
) -> Result<usize, String> {
    let mut n = 0;
    for f in file_paths {
        n += conn
            .execute(
                "UPDATE attachment SET dirty = 0, synced_revision = ?2 WHERE file_path = ?1",
                rusqlite::params![f, rev as i64],
            )
            .map_err(|e| e.to_string())?;
    }
    Ok(n)
}

/// 记墓碑的铸造号（同上，墓碑维度）。
pub fn mark_tombstones_published(conn: &Connection, guids: &[String], rev: u64) -> Result<usize, String> {
    let mut n = 0;
    for g in guids {
        n += conn
            .execute(
                "UPDATE deleted SET synced_revision = ?2 WHERE guid = ?1",
                rusqlite::params![g, rev as i64],
            )
            .map_err(|e| e.to_string())?;
    }
    Ok(n)
}

/// 读类型级水位（M3）。
pub fn watermark(conn: &Connection, key: &str) -> u64 {
    get_meta(conn, key)
        .ok()
        .flatten()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
}

/// 读当前**清单版本** `meta.revision`（= 本端最后一次铸造的号；下行后等于远端清单版本）。
/// **只读**：写入只能经 [`bump_revision`]，且只许提交点调用。
pub fn current_revision(conn: &Connection) -> u64 {
    get_meta(conn, "revision")
        .ok()
        .flatten()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
}

/// **重算**并写三类水位 = 各类对象 `synced_revision` 的上界。
///
/// 照为知 `WIZ_META.SYNC_INFO` 的形态（`DOCUMENT` 恰等于 `max(WIZ_VERSION)`）：
/// 水位不是"另记一个数"，而是**该类对象铸造号的最大值**，所以它永远不可能与对象脱节。
/// 下行对齐远端清单后也要重算（远端清单里的 `synced_revision` 才是权威值）。
pub fn recompute_watermarks(conn: &Connection) -> Result<(u64, u64, u64), String> {
    let max_of = |tbl: &str, col: &str| -> i64 {
        if !column_exists(conn, tbl, col) {
            return 0;
        }
        conn.query_row(&format!("SELECT ifnull(max({col}), 0) FROM {tbl}"), [], |r| r.get(0))
            .unwrap_or(0)
    };
    let d = max_of("note", "synced_revision").max(0) as u64;
    let a = max_of("attachment", "synced_revision").max(0) as u64;
    let t = max_of("deleted", "synced_revision").max(0) as u64;
    set_meta(conn, DOCUMENT_WATERMARK, &d.to_string())?;
    set_meta(conn, ATTACHMENT_WATERMARK, &a.to_string())?;
    set_meta(conn, DELETED_WATERMARK, &t.to_string())?;
    Ok((d, a, t))
}

// ---------------------------------------------------------------- 行级 revision（v3，本地计数器）

/// 单篇内容版本 +1。返回新值；行不存在返回 `None`。
/// 只由 [`crate::library`] 的写路径调用，且**必须与导出字段更新同处一个事务**（T2/R13）。
///
/// **v6 起语义降级**（`docs/版本2.md·第一篇` §4.1）：它只是"本地内容修订计数器"，**仅供 UI 展示/排序**。
/// 它是唯一"两边各写各的"计数器，**任何判据不得读它** —— 同步的"本地改过没"一律读脏闩
/// （[`load_unsynced_note_guids`]）。
pub fn bump_note_revision(conn: &Connection, guid: &str) -> Result<Option<i64>, String> {
    let n = conn
        .execute("UPDATE note SET revision = revision + 1 WHERE guid = ?1", [guid])
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Ok(None);
    }
    load_note_revision(conn, guid)
}

/// 读单篇行级 revision（写报告展示 / P3 同步 diff 用）
pub fn load_note_revision(conn: &Connection, guid: &str) -> Result<Option<i64>, String> {
    let mut st = conn
        .prepare("SELECT revision FROM note WHERE guid = ?1")
        .map_err(|e| e.to_string())?;
    let mut rows = st
        .query_map([guid], |r| r.get::<_, i64>(0))
        .map_err(|e| e.to_string())?;
    match rows.next() {
        Some(v) => Ok(Some(v.map_err(|e| e.to_string())?)),
        None => Ok(None),
    }
}

/// **库内被本地写过**的篇目 guid 集合（行级 `revision > 0`）。
///
/// 用途：`export_folder_zips` 的覆盖守卫 —— 从源重导（「导入到我的笔记库」）时，
/// 不得用源库版本静默覆盖库内已被用户编辑过的篇目。
/// 注：`manifest::rebuild`（以磁盘为准的恢复工具）会 `DELETE FROM note` 重插，
/// 因此会把这些计数清零 —— 属恢复路径的已知代价。
///
/// **与 [`load_unsynced_note_guids`] 的区别（v6 起必须分清，不得互换）**：
/// 这个回答"**曾经**被本地写过吗"（历史性质，一旦真值永为真，服务导出守卫）；
/// 那个回答"**现在**还有没有没上行的改动"（同步性质，同步成功后清空，服务上行差量）。
pub fn load_dirty_guids(conn: &Connection) -> Result<HashSet<String>, String> {
    let mut st = conn
        .prepare("SELECT guid FROM note WHERE revision > 0")
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    Ok(rows.flatten().collect())
}

/// 把清单中「源库已不存在」的行转入墓碑并删除（§6.3：只记录，不删文件、不上传删除指令）。
/// `source_guids` 必须是**全库**口径（不含目录过滤），否则目录范围外的行会被误判。
/// 返回本轮新产生的墓碑 guid。
pub fn reconcile_tombstones(
    conn: &Connection,
    source_guids: &HashSet<String>,
    removed_at: &str,
) -> Result<Vec<String>, String> {
    let existing: Vec<String> = {
        let mut st = conn.prepare("SELECT guid FROM note").map_err(|e| e.to_string())?;
        let rows = st.query_map([], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?;
        rows.flatten().collect()
    };
    let mut out = Vec::new();
    for guid in existing {
        if source_guids.contains(&guid) {
            continue;
        }
        let last_path: String = conn
            .query_row("SELECT exported_path FROM note WHERE guid = ?1", [&guid], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO deleted(guid, last_path, removed_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(guid) DO UPDATE SET removed_at = ?3",
            rusqlite::params![guid, last_path, removed_at],
        )
        .map_err(|e| e.to_string())?;
        conn.execute("DELETE FROM note WHERE guid = ?1", [&guid]).map_err(|e| e.to_string())?;
        // v7：文件行必须显式随行删除（不依赖 SQLite 外键开关，§3.2 约束 5）
        delete_note_files(conn, &guid)?;
        out.push(guid);
    }
    Ok(out)
}

// ---------------------------------------------------------------- 不变量自检（§5.5）
//
// 两档口径（调和两份设计文档的张力）：
// - **轻量档**（默认，`check_invariants`）：§5.5 条 1 原文只要求「存在且 size 相符」，
//   且导出结束 / 启动 / 每次写后都要跑 —— 全库 1780 篇须为秒级，故只 stat 不比内容。
// - **深度档**（`check_invariants_deep`）：§15.3.1 T9 的验收要求「清单行 MD5 与磁盘不符时
//   启动自检能发现并提示重建」。该检查无法廉价完成，故做成**显式调用**（CLI verify-library --deep）。
// 两档共用同一遍历骨架，只有是否读文件内容不同。

/// 导出结束后自检（**轻量档**：只 stat 体积，不读文件内容）。
/// 返回警告列表（不抛错，警告进导出报告，供抽查）。
///
/// 启动路径与写后自检走这一档 —— 全库 1780 篇 / 1.5 GB，逐篇算 MD5 需数十秒，
/// 不能挂在启动上。要查"内容被换但体积没变"用 [`check_invariants_deep`]。
pub fn check_invariants(conn: &Connection, dest_root: &Path) -> Result<Vec<String>, String> {
    check_invariants_impl(conn, dest_root, false)
}

/// 自检**深度档**（T9 验收口径）：在轻量档之上，逐篇重算 MD5 与清单行比对。
/// 「体积相符但内容不符」只有这一档能发现（崩溃注入 / 外部篡改 / 同体积覆盖）。
/// 调用方须自行承担全库遍历代价（CLI `verify-library --deep`）。
pub fn check_invariants_deep(conn: &Connection, dest_root: &Path) -> Result<Vec<String>, String> {
    check_invariants_impl(conn, dest_root, true)
}

/// 这条告警是不是「清单有行、磁盘无包」那一条（按需下载模式下的**常态**）。
///
/// 为什么要一个判据函数而不是让调用方各自 `starts_with`：这条告警在**按需下载**下
/// 不代表任何问题（包在云端，打开即拉取），但 `check_invariants` 有三十多个调用点
/// （写路径 / 导出 / 各个库操作），逐个加策略参数不现实。口径统一放在这里：
/// 调用方知道自己是"用户可见的结论"（CLI `verify-library`、UI 自检）时，用本函数
/// 把它从「问题」里摘出来，其余写路径照旧把它当信息透传（`App.vue` 侧也过滤同一前缀）。
///
/// ⚠️ **全量模式**下这条告警是真问题（清单与磁盘脱节）⇒ 调用方只在按需模式下才摘。
pub fn is_absent_warning(w: &str) -> bool {
    w.starts_with("清单行缺文件")
}

/// `deep=true` 时逐篇重算 MD5；`false` 时只比体积（§10.4）
fn check_invariants_impl(
    conn: &Connection,
    dest_root: &Path,
    deep: bool,
) -> Result<Vec<String>, String> {
    let rows = load_notes(conn)?;
    let files_map = load_note_files(conn)?;
    let mut warns = Vec::new();
    // 非 deep 档用 `_state/local.db` 的 stat 缓存预筛（§9.4）：命中则**零读取**信任 cached.md5，
    // 可疑才重算。缓存不可用 ⇒ 退化为“逐文件重算”（正确性不变，只慢）。
    let statdb = crate::local_state::open_opt(dest_root);

    // 1. 每行 `exported_path` 必须是一个**目录**；目录不存在 = 未下载（聚合为一条）
    //
    // **缺目录聚合为一行**（按需下载）："清单有行、磁盘无目录"是**常态**，逐篇 push 会产出
    // 上千条告警 —— 写到 UI 上就是每次改名/移动都弹一个装不下的窗口。聚合后仍是同一事实，
    // 只是不再刷屏；保留前 3 个样本便于定位。
    let mut absent: Vec<String> = Vec::new();
    let mut covered_dirs: HashSet<String> = HashSet::new();
    for n in rows.values() {
        if !is_safe_rel_path(&n.exported_path) {
            warns.push(format!("{ERR_PATH_UNSAFE}: 清单路径不安全 {}", n.exported_path));
            continue;
        }
        covered_dirs.insert(n.exported_path.clone());
        let dir = dest_root.join(&n.exported_path);
        match std::fs::metadata(&dir) {
            Ok(m) if m.is_dir() => {}
            _ => {
                absent.push(n.exported_path.clone());
                continue;
            }
        }
        // 2. 文件表自检（不需要读盘的部分）
        let files = files_map.get(&n.guid).cloned().unwrap_or_default();
        if let Err(e) = validate_note_files(&files) {
            warns.push(format!("文件表不合法 {}: {e}", n.exported_path));
            continue;
        }
        let digest = note_digest(&files);
        if !n.exported_md5.is_empty() && digest != n.exported_md5 {
            warns.push(format!(
                "目录摘要不符 {}: 清单 {} / 文件表 {}",
                n.exported_path, n.exported_md5, digest
            ));
        }
        let size_sum: i64 = files.iter().map(|f| f.size).sum();
        if size_sum != n.exported_size {
            warns.push(format!(
                "文件表体积和不符 {}: 清单 {} B / 文件表 {} B",
                n.exported_path, n.exported_size, size_sum
            ));
        }
        // 3. 逐文件核对存在性 / 体积；deep 时另比 md5
        for f in &files {
            let p = dir.join(&f.rel_path);
            match std::fs::metadata(&p) {
                Ok(m) if m.is_file() => {
                    if m.len() != f.size as u64 {
                        warns.push(format!(
                            "体积不符 {} / {}: 清单 {} B / 磁盘 {} B",
                            n.exported_path,
                            f.rel_path,
                            f.size,
                            m.len()
                        ));
                    } else if deep {
                        match md5_file(&p) {
                            Ok(disk) if disk != f.md5 => warns.push(format!(
                                "MD5 不符 {} / {}: 清单 {} / 磁盘 {}（内容被改，用 `rescan` 重新入表）",
                                n.exported_path, f.rel_path, f.md5, disk
                            )),
                            Ok(_) => {}
                            Err(e) => warns.push(format!(
                                "MD5 计算失败 {} / {}: {e}",
                                n.exported_path, f.rel_path
                            )),
                        }
                    } else {
                        // 体积相符：先用 stat 预筛（体积 + mtime），可疑才真去读字节
                        let cached = statdb.as_ref().and_then(|db| {
                            crate::local_state::get_file_stat(db, &n.guid, &f.rel_path)
                        });
                        let need = matches!(
                            crate::local_state::check(&p, cached.as_ref(), &f.md5),
                            crate::local_state::StatCheck::NeedHash
                        );
                        if need {
                            match md5_file(&p) {
                                Ok(disk) if disk != f.md5 => warns.push(format!(
                                    "MD5 不符 {} / {}: 清单 {} / 磁盘 {}（内容被改，用 `rescan` 重新入表）",
                                    n.exported_path, f.rel_path, f.md5, disk
                                )),
                                Ok(_) => {}
                                Err(e) => warns.push(format!(
                                    "MD5 计算失败 {} / {}: {e}",
                                    n.exported_path, f.rel_path
                                )),
                            }
                        }
                    }
                }
                _ => warns.push(format!("缺文件 {} / {}", n.exported_path, f.rel_path)),
            }
        }
        // 4. 目录内未跟踪文件（排除忽略项）—— 外部改动/写路径残留的发现入口
        let tracked: HashSet<&str> = files.iter().map(|f| f.rel_path.as_str()).collect();
        for rel in walk_files_rel(&dir) {
            if !tracked.contains(rel.as_str()) {
                warns.push(format!("未跟踪文件 {} / {rel}", n.exported_path));
            }
        }
    }
    if !absent.is_empty() {
        let sample: Vec<&str> = absent.iter().take(3).map(|s| s.as_str()).collect();
        warns.push(format!(
            "清单行缺文件: {} 篇（磁盘上没有该笔记目录；按需下载模式下 = 尚未下载，打开即拉取）——{}",
            absent.len(),
            sample.join(", ")
        ));
    }

    // 5. 孤儿扫描（§10.4）：
    //    - 直接含 `note.md` 但清单无行的目录 = ORPHAN_NOTE_DIR；
    //    - 笔记目录内部不再向下扫（它的 index_files/ 不是普通目录）；
    //    - 库根/任意目录出现 `.zip` = LEGACY_ZIP_IN_LIBRARY（不读取、只报告）；
    //    - 顶层 `_` 前缀目录是系统保留区，豁免。
    let mut stack = vec![(dest_root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let rel_dir = dir
            .strip_prefix(dest_root)
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for e in entries.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if p.is_dir() {
                let is_reserved = depth == 0 && name.starts_with('_');
                if is_reserved {
                    continue;
                }
                let child_rel = if rel_dir.is_empty() {
                    name.clone()
                } else {
                    format!("{rel_dir}/{name}")
                };
                if covered_dirs.contains(&child_rel) {
                    continue; // 笔记目录：整棵子树归它自己管
                }
                if p.join(NOTE_BODY).is_file() {
                    warns.push(format!("ORPHAN_NOTE_DIR: 目录含 {NOTE_BODY} 但清单无行: {child_rel}"));
                    continue;
                }
                stack.push((p, depth + 1));
            } else if p.extension().map(|x| x == "zip").unwrap_or(false) {
                let rel = if rel_dir.is_empty() {
                    name
                } else {
                    format!("{rel_dir}/{name}")
                };
                warns.push(format!("LEGACY_ZIP_IN_LIBRARY: 库内不得出现 zip 笔记: {rel}"));
            }
        }
    }

    // 6. 墓碑与 note 不得同时出现
    let dup: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM note n JOIN deleted d ON n.guid = d.guid",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if dup > 0 {
        warns.push(format!("{dup} 个 guid 同时存在于 note 与 deleted"));
    }

    // 7. 历史恢复未完成（§8.3 第 5 步 / §10.4 第 8 条）：有 `pending_restore` 就报
    //    `RESTORE_INCOMPLETE`，等用户重跑恢复或手动回滚。它是本机派生态，不影响清单判据。
    if let Some(db) = &statdb {
        for p in crate::local_state::list_pending_restore(db) {
            warns.push(format!(
                "RESTORE_INCOMPLETE: {} 的历史恢复未完成（提交 {}，phase={}，临时目录 {}）——\
                 请重跑恢复或从 {} 回滚",
                p.document_guid, p.revision, p.phase, p.tmp_rel, p.backup_rel
            ));
        }
    }
    Ok(warns)
}

/// 递归列出目录下所有普通文件（相对路径，'/' 分隔，忽略项已剔除；不跟随符号链接）
fn walk_files_rel(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), String::new())];
    while let Some((cur, prefix)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&cur) else {
            continue;
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if is_ignored_name(&name) {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if ft.is_dir() {
                stack.push((e.path(), rel));
            } else if ft.is_file() {
                out.push(nfc(&rel));
            }
        }
    }
    out.sort();
    out
}

// ---------------------------------------------------------------- 重建入口（§5.1 原则 2）

#[derive(Debug, Default)]
pub struct RebuildReport {
    pub rows: usize,
    pub warnings: Vec<String>,
}

/// 清单丢失后的重建（§9.1「重建清单」）：重放源库命名计划（与导入同序同规则）→
/// 匹配磁盘**目录** → 逐文件哈希建 `note_file` → 算目录摘要。
/// **D0**：库内只有目录一种形态（v7 §1.3），没有格式参数。
///
/// **孤儿收录（R2「以磁盘为准」的补全，2026-12-03）**：源索引重放只覆盖「源库里有的
/// 笔记」；应用内新建的笔记（病例等）不在源索引里，目录仍留在磁盘上 —— 不收录的话
/// 重建恒 0 行，清单恢复对这类库完全失效。收录的元数据兜底链见
/// [`adopt_orphan_note_dirs`]（派生索引快照优先救回真实 guid，否则新铸）。
/// `adopt_index` = 库派生索引路径（命令层传 `index_file_for_library`；测试传 `None`
/// 保证封闭，绝不读 `~/.zhiluo` 真实索引）。
///
/// 重建出的行是从未同步过的（`synced_revision=0`），且 `DELETE FROM note` 把闩抹平了
/// ⇒ 必须整表置脏，否则重建后第一次上行会**一篇都不传**。
///
/// 顺序约束：`reconcile_tombstones` 必须在**孤儿收录之前**跑 —— 它会把 note 表里
/// 不在 `source_guids` 的行全部转墓碑，收录行（guid 不来自源索引）会被误杀。
pub fn rebuild(
    dest_root: &Path,
    ctx: &crate::export::ExportContext,
    adopt_index: Option<&Path>,
) -> Result<RebuildReport, String> {
    let conn = open_or_create(dest_root)?;
    migrate(&conn)?;
    // note 表全量重算；deleted 墓碑保留（删除事实不丢）。文件行随 note 行一起重建。
    conn.execute("DELETE FROM note_file", []).map_err(|e| e.to_string())?;
    conn.execute("DELETE FROM note", []).map_err(|e| e.to_string())?;

    let src = crate::export::open_index_ro(ctx)?;
    let notes = crate::export::load_notes(&src, "")?;
    let plan = crate::export::plan_note_dirs(&notes);
    let source_guids: HashSet<String> = notes.iter().map(|n| n.guid.clone()).collect();

    let mut rep = RebuildReport::default();
    // 源索引有、磁盘无目录的篇目（历史源库遗留）：聚合为一条，逐篇列举会刷屏
    // （老为知源库动辄上千篇，全部「缺失」时 UI 弹窗根本装不下）。
    let mut missing_src: Vec<String> = Vec::new();
    // 源重放已覆盖的磁盘目录：孤儿收录必须跳过，否则同一目录被收两行
    let mut covered: HashSet<String> = HashSet::new();
    for (n, p) in notes.iter().zip(&plan) {
        let dir = dest_root.join(&p.rel_path);
        if !dir.is_dir() || !dir.join(NOTE_BODY).is_file() {
            missing_src.push(p.rel_path.clone());
            continue;
        }
        covered.insert(p.rel_path.clone());
        let files = match scan_note_dir(&dir) {
            Ok(f) => f,
            Err(e) => {
                rep.warnings.push(format!("扫描目录失败 {}: {e}", p.rel_path));
                continue;
            }
        };
        if let Err(e) = validate_note_files(&files) {
            rep.warnings.push(format!("文件表不合法 {}: {e}", p.rel_path));
            continue;
        }
        let exported_md5 = note_digest(&files);
        let exported_size: i64 = files.iter().map(|f| f.size).sum();
        let exported_at = std::fs::metadata(&dir)
            .ok()
            .and_then(|m| m.modified().ok())
            .map(format_utc)
            .unwrap_or_else(|| format_utc(SystemTime::now()));
        upsert_note(
            &conn,
            &ManifestNote {
                guid: n.guid.clone(),
                title: n.title.clone(),
                location: n.location.clone(),
                created: n.created.clone(),
                data_modified: n.data_modified.clone(),
                url: n.url.clone(),
                doc_type: n.doc_type.clone(),
                has_attachment: n.has_attachment,
                package_size: n.package_size,
                exported_path: p.rel_path.clone(),
                exported_size,
                exported_md5,
                export_mode: crate::export::EXPORT_MODE_MD.to_string(),
                exported_at,
                origin: crate::manifest::ORIGIN_WIZNOTE.into(),
                content_format: crate::manifest::FORMAT_MARKDOWN.into(),
            },
        )?;
        replace_note_files(&conn, &n.guid, &files)?;
        rep.rows += 1;
    }
    // 墓碑收敛：只对源重放行跑（见函数级顺序约束），孤儿收录必须在其之后。
    let tombstoned = reconcile_tombstones(&conn, &source_guids, &format_utc(SystemTime::now()))?;

    // 孤儿收录（应用内新建笔记的清单恢复，R2「以磁盘为准」）
    rep.rows += adopt_orphan_note_dirs(&conn, dest_root, &covered, adopt_index, &mut rep.warnings)?;

    if !missing_src.is_empty() {
        let sample: Vec<&str> = missing_src.iter().take(3).map(|s| s.as_str()).collect();
        rep.warnings.push(format!(
            "源索引笔记在磁盘无目录: {} 篇（历史源库遗留，未入清单）——{}",
            missing_src.len(),
            sample.join(", ")
        ));
    }
    set_meta(&conn, "export_mode", crate::export::EXPORT_MODE_MD)?;
    mark_all_notes_dirty(&conn)?;
    mark_all_attachments_dirty(&conn)?;
    recompute_watermarks(&conn)?;
    rep.warnings.extend(check_invariants(&conn, dest_root)?);
    if !tombstoned.is_empty() {
        rep.warnings.push(format!("转入墓碑 {} 篇", tombstoned.len()));
    }
    Ok(rep)
}

/// 重建时的**孤儿收录**：磁盘上含 `note.md` 但源索引没有的笔记目录，收入清单。
///
/// 元数据兜底链（每级失败降下一级）：
/// ① `adopt_index`（库派生索引 `~/.zhiluo/index-{hash8}.db`）按 (location, title) 匹配
///    —— 它是清单丢失前最后一次「建/重建检索索引」的快照，guid/created/标签外的主字段
///    可**原样救回**（云端 guid 连续性保住，上行不打架）；
/// ② 无索引 / 无匹配 / guid 已被占用 → 新铸 guid（uuid v4），title/location 取目录形态，
///    created/data_modified 取目录 mtime（新 guid ⇒ 云端当新笔记，配「重建云端」收口）。
///
/// 收录行 origin=local / format=markdown（与 `library::create_note` 同口径）；
/// 派生索引救回的 guid 若命中墓碑则**不复用**（墓碑是删除事实，铸新 guid 让目录当新
/// 笔记走正常判定表）。孤儿扫描与 `check_invariants` 同口径：
/// depth0 `_` 前缀保留区豁免、含 `note.md` 即笔记目录、其子树不再下钻。
/// 返回收录篇数；逐篇写警告（收录结果必须可见，不允许静默改库）。
fn adopt_orphan_note_dirs(
    conn: &Connection,
    dest_root: &Path,
    covered: &HashSet<String>,
    adopt_index: Option<&Path>,
    warns: &mut Vec<String>,
) -> Result<usize, String> {
    // ① 找孤儿目录
    let mut orphans: Vec<(String, PathBuf)> = Vec::new();
    let mut stack = vec![(dest_root.to_path_buf(), 0usize, String::new())];
    while let Some((dir, depth, rel_dir)) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for e in entries.flatten() {
            let p = e.path();
            if !p.is_dir() {
                continue;
            }
            let name = e.file_name().to_string_lossy().to_string();
            if depth == 0 && name.starts_with('_') {
                continue; // 系统保留区（_trash/_attachments/...）
            }
            let child_rel = if rel_dir.is_empty() {
                name.clone()
            } else {
                format!("{rel_dir}/{name}")
            };
            if covered.contains(&child_rel) {
                continue; // 源重放已建行，收录不得重复
            }
            if p.join(NOTE_BODY).is_file() {
                orphans.push((child_rel, p));
            } else {
                stack.push((p, depth + 1, child_rel));
            }
        }
    }
    if orphans.is_empty() {
        return Ok(0);
    }
    orphans.sort_by(|a, b| a.0.cmp(&b.0));

    // ② 兜底链①：派生索引快照。文件缺失/表缺失/损坏 ⇒ 视为无快照，不阻断重建。
    struct IdxMeta {
        guid: String,
        created: String,
        data_modified: String,
        url: Option<String>,
        doc_type: Option<String>,
        has_attachment: bool,
    }
    let mut idx: HashMap<(String, String), IdxMeta> = HashMap::new();
    if let Some(p) = adopt_index.filter(|p| p.is_file()) {
        if let Ok(c) = Connection::open_with_flags(
            p,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        ) {
            if table_exists(&c, "note") {
                if let Ok(mut st) =
                    c.prepare("SELECT guid, title, location, ifnull(url,''), ifnull(type,''), created, data_modified, has_attachment FROM note")
                {
                    if let Ok(rows) = st.query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, String>(6)?,
                            r.get::<_, i64>(7)?,
                        ))
                    }) {
                        for (guid, title, location, url, doc_type, created, modified, att) in
                            rows.flatten()
                        {
                            // 同 (location,title) 多行时首行胜出（稳定）
                            idx.entry((nfc(&location), nfc(&title))).or_insert(IdxMeta {
                                guid,
                                created,
                                data_modified: modified,
                                url: if url.is_empty() { None } else { Some(url) },
                                doc_type: if doc_type.is_empty() { None } else { Some(doc_type) },
                                has_attachment: att != 0,
                            });
                        }
                    }
                }
            }
        }
    }

    let tombstones = load_tombstone_guids(conn)?;
    let mut used: HashSet<String> = load_notes(conn)?.into_keys().collect();
    let dir_mtime = |p: &Path| {
        std::fs::metadata(p)
            .ok()
            .and_then(|m| m.modified().ok())
            .map(format_utc)
            .unwrap_or_else(|| format_utc(SystemTime::now()))
    };
    let mut count = 0usize;
    for (rel, dir) in orphans {
        if !is_safe_rel_path(&rel) {
            warns.push(format!("跳过收录（路径不安全）: {rel}"));
            continue;
        }
        // 标题 = 末段；location = 父链（"/a/b/"；根级 = "/"）—— 与清单口径一致
        let (title, parent) = match rel.rsplit_once('/') {
            Some((p, t)) => (t.to_string(), p.to_string()),
            None => (rel.clone(), String::new()),
        };
        let location = if parent.is_empty() {
            "/".to_string()
        } else {
            format!("/{parent}/")
        };
        let mtime = dir_mtime(&dir);
        // 派生索引命中且 guid 未被占用、未在墓碑里 → 原样救回；否则一律新铸 guid
        // （墓碑 guid 不复用：墓碑是删除事实，磁盘上有目录属异常残留，铸新 guid 让它当
        // 新笔记走正常判定表，而不是拿墓碑 guid 复活触发「墓碑与 note 同现」不变量）。
        let hit = idx
            .get(&(nfc(&location), nfc(&title)))
            .filter(|m| !used.contains(&m.guid) && !tombstones.contains(&m.guid));
        let (guid, created, data_modified, url, doc_type, has_attachment, src_tag) = match hit {
            Some(m) => (
                m.guid.clone(),
                m.created.clone(),
                m.data_modified.clone(),
                m.url.clone(),
                m.doc_type.clone(),
                m.has_attachment,
                "guid 来自派生索引",
            ),
            None => {
                let g = uuid::Uuid::new_v4().to_string();
                (
                    g,
                    mtime.clone(),
                    mtime.clone(),
                    None,
                    None,
                    false,
                    "新铸 guid",
                )
            }
        };
        let files = match scan_note_dir(&dir) {
            Ok(f) => f,
            Err(e) => {
                warns.push(format!("收录失败 {}: {e}", rel));
                continue;
            }
        };
        if let Err(e) = validate_note_files(&files) {
            warns.push(format!("收录失败 {}（文件表不合法）: {e}", rel));
            continue;
        }
        let size: i64 = files.iter().map(|f| f.size).sum();
        upsert_note(
            conn,
            &ManifestNote {
                guid: guid.clone(),
                title,
                location,
                created,
                data_modified,
                url,
                doc_type,
                has_attachment,
                package_size: size,
                exported_path: rel.clone(),
                exported_size: size,
                exported_md5: note_digest(&files),
                export_mode: crate::export::EXPORT_MODE_MD.to_string(),
                exported_at: mtime,
                origin: ORIGIN_LOCAL.into(),
                content_format: FORMAT_MARKDOWN.into(),
            },
        )?;
        replace_note_files(conn, &guid, &files)?;
        used.insert(guid);
        warns.push(format!("收录孤儿目录: {rel}（{src_tag}）"));
        count += 1;
    }
    Ok(count)
}

// ---------------------------------------------------------------- 基础设施

/// 流式 MD5（边拷边算的原语，供导出路径复用，不做二次读盘）
pub fn copy_with_md5(src: &Path, dest: &Path) -> Result<(u64, String), String> {
    let mut rd = File::open(src).map_err(|e| e.to_string())?;
    let mut wr = File::create(dest).map_err(|e| e.to_string())?;
    let mut h = Md5::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0u64;
    loop {
        let n = rd.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        wr.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        total += n as u64;
    }
    wr.flush().map_err(|e| e.to_string())?;
    Ok((total, format!("{:x}", h.finalize())))
}

/// 流式计算文件 MD5
pub fn md5_file(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let mut h = Md5::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}

/// `data_modified` 的写入形态：**本地时间** `YYYY-MM-DD HH:MM:SS`（无时区后缀）。
/// 理由：该字段的既有语义就是"本机看到的时间"——源库（WIZ_DOCUMENT.DT_DATA_MODIFIED）写的是
/// 本地时间且无后缀，消费方（`list_notes`/`search` 的 `ORDER BY data_modified DESC` 与
/// NoteList/Reader/SearchResults 的原样展示）都按字符串直接比较/显示。若改用 UTC，
/// 用户会看到"修改时间比实际早 8 小时"的错乱。
pub fn now_local_str() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// SystemTime → UTC 时间串（不引入 chrono，跨机只用于存档展示）。
/// 注意：导出与重建都取**目标文件 mtime**，因此重建结果与原库逐字段一致
pub fn format_utc(t: SystemTime) -> String {
    let secs = t
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    // civil-from-days（Howard Hinnant 算法）
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}Z",
        y,
        m,
        d,
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wiz-manifest-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn test_format_utc_known_values() {
        assert_eq!(
            format_utc(SystemTime::UNIX_EPOCH),
            "1970-01-01 00:00:00Z"
        );
        // 1_000_000_000 = 2001-09-09 01:46:40 UTC
        assert_eq!(
            format_utc(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000)),
            "2001-09-09 01:46:40Z"
        );
    }

    #[test]
    fn test_md5_copy_and_file() {
        let d = temp_dir("md5");
        let src = d.join("src.bin");
        std::fs::write(&src, b"foo").unwrap();
        let dest = d.join("dest.bin");
        let (len, md5) = copy_with_md5(&src, &dest).unwrap();
        assert_eq!(len, 3);
        // md5("foo") 公认值
        assert_eq!(md5, "acbd18db4cc2f85cedef654fccc4a4d8");
        assert_eq!(md5_file(&dest).unwrap(), md5);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// 清单行 upsert/load 往返（含中文标题与路径；二次 upsert 不覆盖为重复行）
    #[test]
    fn test_upsert_load_roundtrip() {
        let d = temp_dir("upsert");
        let conn = open_or_create(&d).unwrap();
        let n = ManifestNote {
            guid: "11111111-2222-3333-4444-555555555555".into(),
            title: "标题<一>".into(),
            location: "/a/b/".into(),
            created: "2020-01-01 00:00:00".into(),
            data_modified: "2024-05-12 08:00:00".into(),
            url: Some("https://example.com".into()),
            doc_type: None,
            has_attachment: true,
            package_size: 12345,
            exported_path: "a/b/标题_一.zip".into(),
            exported_size: 999,
            exported_md5: "abc".into(),
            export_mode: crate::export::EXPORT_MODE.into(),
            exported_at: "2026-09-16 00:00:00Z".into(),
            origin: crate::manifest::ORIGIN_WIZNOTE.into(),
            content_format: crate::manifest::FORMAT_HTML.into(),
        };
        upsert_note(&conn, &n).unwrap();
        // 二次 upsert（复用路径更新元数据）不产生重复行
        upsert_note(&conn, &n).unwrap();
        let loaded = load_notes(&conn).unwrap();
        assert_eq!(loaded.len(), 1);
        let m = loaded.get(&n.guid).unwrap();
        assert_eq!(m.title, "标题<一>");
        assert_eq!(m.export_mode, crate::export::EXPORT_MODE);
        assert!(m.has_attachment);
        assert_eq!(
            get_meta(&conn, "schema_version").unwrap().as_deref(),
            Some(SCHEMA_VERSION)
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn test_reconcile_tombstones_and_revision() {
        let d = temp_dir("tomb");
        let conn = open_or_create(&d).unwrap();
        let n = ManifestNote {
            guid: "aaaaaaaa-0000-0000-0000-000000000001".into(),
            title: "x".into(),
            location: "/a/".into(),
            created: String::new(),
            data_modified: "2024-01-01 00:00:00".into(),
            url: None,
            doc_type: None,
            has_attachment: false,
            package_size: 1,
            exported_path: "a/x.zip".into(),
            exported_size: 1,
            exported_md5: "m".into(),
            export_mode: "native".into(),
            exported_at: "2026-09-16 00:00:00Z".into(),
            origin: crate::manifest::ORIGIN_WIZNOTE.into(),
            content_format: crate::manifest::FORMAT_HTML.into(),
        };
        upsert_note(&conn, &n).unwrap();
        // 全库口径不含该 guid → 转墓碑
        let gone = reconcile_tombstones(&conn, &HashSet::new(), "2026-09-16 12:00:00Z").unwrap();
        assert_eq!(gone, vec![n.guid.clone()]);
        assert!(load_notes(&conn).unwrap().is_empty());
        let (del_path, del_at): (String, String) = conn
            .query_row(
                "SELECT last_path, removed_at FROM deleted WHERE guid = ?1",
                [&n.guid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(del_path, "a/x.zip");
        assert_eq!(del_at, "2026-09-16 12:00:00Z");
        // 重复收敛幂等；revision 自增
        assert!(reconcile_tombstones(&conn, &HashSet::new(), "2026-09-16 13:00:00Z")
            .unwrap()
            .is_empty());
        assert_eq!(bump_revision(&conn, "t").unwrap(), 1);
        assert_eq!(bump_revision(&conn, "t").unwrap(), 2);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// v7 不变量自检：目录摘要 / 文件表 / 未跟踪文件 / 孤儿目录 / 旧 zip 残留，全部按**目录形态**核对。
    #[test]
    fn test_check_invariants() {
        let d = temp_dir("inv");
        let conn = open_or_create(&d).unwrap();
        // 正常一篇：`a/ok/note.md` + `a/ok/index_files/x.css`（另有一个 stray.txt 故意不入表）
        let dir = d.join("a/ok");
        std::fs::create_dir_all(dir.join("index_files")).unwrap();
        std::fs::write(dir.join(NOTE_BODY), b"# ok\n").unwrap();
        std::fs::write(dir.join("index_files/x.css"), b".x{}").unwrap();
        std::fs::write(dir.join("index_files/stray.txt"), b"stray").unwrap();
        let mut files = scan_note_dir(&dir).unwrap();
        let stray = nfc("index_files/stray.txt");
        files.retain(|f| f.rel_path != stray);
        let size: i64 = files.iter().map(|f| f.size).sum();
        let n = ManifestNote {
            guid: "bbbbbbbb-0000-0000-0000-000000000002".into(),
            title: "ok".into(),
            location: "/a/".into(),
            created: String::new(),
            data_modified: "2024-01-01 00:00:00".into(),
            url: None,
            doc_type: None,
            has_attachment: false,
            package_size: size,
            exported_path: "a/ok".into(),
            exported_size: size,
            exported_md5: note_digest(&files),
            export_mode: crate::export::EXPORT_MODE_MD.into(),
            exported_at: "2026-09-16 00:00:00Z".into(),
            origin: crate::manifest::ORIGIN_WIZNOTE.into(),
            content_format: crate::manifest::FORMAT_MARKDOWN.into(),
        };
        upsert_note(&conn, &n).unwrap();
        replace_note_files(&conn, &n.guid, &files).unwrap();

        // 磁盘上另有一个孤儿笔记目录、一个旧 zip 残留
        std::fs::create_dir_all(d.join("b/orphan")).unwrap();
        std::fs::write(d.join("b/orphan").join(NOTE_BODY), b"x").unwrap();
        std::fs::write(d.join("legacy.zip"), b"x").unwrap();

        let warns = check_invariants(&conn, &d).unwrap();
        assert!(
            warns.iter().any(|w| w.contains("未跟踪文件") && w.contains("stray.txt")),
            "{warns:?}"
        );
        assert!(
            warns.iter().any(|w| w.contains("ORPHAN_NOTE_DIR") && w.contains("b/orphan")),
            "{warns:?}"
        );
        assert!(
            warns.iter().any(|w| w.contains("LEGACY_ZIP_IN_LIBRARY") && w.contains("legacy.zip")),
            "{warns:?}"
        );
        assert!(!warns.iter().any(|w| w.contains("目录摘要不符")), "{warns:?}");

        // 文件被删 → 缺文件警告；体积改 → 体积不符警告
        std::fs::remove_file(dir.join("index_files/x.css")).unwrap();
        let warns = check_invariants(&conn, &d).unwrap();
        assert!(warns.iter().any(|w| w.contains("缺文件") && w.contains("x.css")), "{warns:?}");
        std::fs::write(dir.join("index_files/x.css"), b"12345678").unwrap();
        let warns = check_invariants(&conn, &d).unwrap();
        assert!(warns.iter().any(|w| w.contains("体积不符") && w.contains("x.css")), "{warns:?}");

        // ---- 深度档（T9 验收口径）：体积相符但内容不符，只有 deep 能确认 ----
        std::fs::write(dir.join("index_files/x.css"), b"ABCD").unwrap(); // 与清单同体积
        let deep = check_invariants_deep(&conn, &d).unwrap();
        assert!(
            deep.iter().any(|w| w.contains("MD5 不符") && w.contains("x.css")),
            "深度档必须发现 MD5 不符: {deep:?}"
        );
        // 复原 → 深档也不得误报
        std::fs::write(dir.join("index_files/x.css"), b".x{}").unwrap();
        let deep = check_invariants_deep(&conn, &d).unwrap();
        assert!(
            !deep.iter().any(|w| w.contains("MD5 不符")),
            "内容与清单相符时 deep 不得误报: {deep:?}"
        );

        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn test_rebuild_matches_forward_export() {
        // 源库（知络 index.db 口径）+ 源 zip → 正向导入目录库 → 删清单 → 重建 → 逐字段一致
        let d = temp_dir("rebuild");
        let data_dir = d.join("data");
        std::fs::create_dir_all(data_dir.join("notes")).unwrap();
        let guid = "11111111-2222-3333-4444-555555555555";
        {
            let f = std::fs::File::create(data_dir.join(format!("notes/{{{guid}}}"))).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opt = zip::write::SimpleFileOptions::default();
            zw.start_file("index.html", opt).unwrap();
            // 真实语料带 BOM
            std::io::Write::write_all(
                &mut zw,
                "\u{feff}<html><body><h1>标题 A</h1><div>正文 body</div></body></html>".as_bytes(),
            )
            .unwrap();
            zw.start_file("index_files/a.css", opt).unwrap();
            std::io::Write::write_all(&mut zw, b".x{}").unwrap();
            zw.finish().unwrap();
        }
        let src_db = data_dir.join("index.db");
        {
            let conn = Connection::open(&src_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE note (guid TEXT PRIMARY KEY, title TEXT, location TEXT, url TEXT,
                 type TEXT, created TEXT, data_modified TEXT, has_attachment INTEGER, package_size INTEGER);
                 INSERT INTO note VALUES ('11111111-2222-3333-4444-555555555555', '标题 A', '/d/', NULL,
                 NULL, '2020-01-01 00:00:00', '2024-05-01 00:00:00', 0, 6);",
            )
            .unwrap();
        }
        let ctx = crate::export::ExportContext::new(data_dir.join("notes"), src_db);
        let dest_root = d.join("lib");
        let rep = crate::export::export_folder_zips_md(&ctx, "", &dest_root, &|_, _| {}).unwrap();
        assert_eq!(rep.report.notes_exported, 1);
        assert!(rep.report.skipped.is_empty(), "{:?}", rep.report.skipped);

        let before = load_notes(&open_or_create(&dest_root).unwrap()).unwrap();
        let a = before.get(guid).unwrap().clone();
        assert_eq!(a.export_mode, crate::export::EXPORT_MODE_MD);
        assert!(
            dest_root.join(&a.exported_path).join(NOTE_BODY).is_file(),
            "正向导入应产出目录笔记: {}",
            a.exported_path
        );

        // 删清单 → 从磁盘目录重建（§9.1），要求逐字段一致（验收 ③）
        std::fs::remove_file(manifest_path(&dest_root)).unwrap();
        let r2 = rebuild(&dest_root, &ctx, None).unwrap();
        assert_eq!(r2.rows, 1);
        let conn = open_or_create(&dest_root).unwrap();
        let after = load_notes(&conn).unwrap();
        let b = after.get(guid).unwrap();
        assert_eq!(a.exported_path, b.exported_path);
        assert_eq!(a.exported_md5, b.exported_md5);
        assert_eq!(a.exported_size, b.exported_size);
        assert_eq!(a.exported_at, b.exported_at); // 同取目录 mtime → 一致
        assert_eq!(a.export_mode, b.export_mode);
        // 文件表一并重建，且与目录摘要同口径
        let files = load_note_files_one(&conn, guid).unwrap();
        assert_eq!(b.exported_md5, note_digest(&files));
        assert_eq!(files.iter().filter(|f| f.is_body).count(), 1);
        // D0：重建恒 md（v7 库唯一形态），并显式写回 meta.export_mode
        assert_eq!(
            get_meta(&conn, "export_mode").unwrap().as_deref(),
            Some(crate::export::EXPORT_MODE_MD)
        );

        // 旧 zip 残留照样报出来
        std::fs::write(dest_root.join("junk.zip"), b"x").unwrap();
        let warns = check_invariants(&conn, &dest_root).unwrap();
        assert!(
            warns.iter().any(|w| w.contains("junk.zip") && w.contains("LEGACY_ZIP")),
            "{warns:?}"
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// 孤儿收录（2026-12-03）：源索引没有的应用内笔记，重建时按磁盘目录收入清单。
    /// ① 派生索引快照命中 → 原样救回 guid/created；② 无快照 → 新铸 guid；
    /// ③ 收录行必须过 check_invariants（不再 ORPHAN）；④ 源索引缺目录告警聚合为一条。
    #[test]
    fn test_rebuild_adopts_orphan_dirs() {
        let d = temp_dir("adopt");
        // ---- 源索引：一篇老笔记（磁盘上不存在 → 触发聚合告警）----
        let data_dir = d.join("data");
        std::fs::create_dir_all(data_dir.join("notes")).unwrap();
        let src_guid = "11111111-2222-3333-4444-555555555555";
        let src_db = data_dir.join("index.db");
        {
            let conn = Connection::open(&src_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE note (guid TEXT PRIMARY KEY, title TEXT, location TEXT, url TEXT,
                 type TEXT, created TEXT, data_modified TEXT, has_attachment INTEGER, package_size INTEGER);
                 INSERT INTO note VALUES ('11111111-2222-3333-4444-555555555555', '老笔记', '/d/', NULL,
                 NULL, '2020-01-01 00:00:00', '2024-05-01 00:00:00', 0, 6);",
            )
            .unwrap();
        }
        let ctx = crate::export::ExportContext::new(data_dir.join("notes"), src_db);

        // ---- 库里：一篇应用内孤儿笔记（嵌套两级目录）----
        let dest_root = d.join("lib");
        let orphan_dir = dest_root.join("针灸病例/张三/张三 · 第1诊");
        std::fs::create_dir_all(&orphan_dir).unwrap();
        std::fs::write(orphan_dir.join(NOTE_BODY), "# 病例\n").unwrap();

        // ---- 兜底链①：派生索引快照，含该篇的真实 guid/时间 ----
        let idx_db = d.join("index-snapshot.db");
        {
            let conn = Connection::open(&idx_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE note (guid TEXT PRIMARY KEY, title TEXT, location TEXT, url TEXT,
                 type TEXT, created TEXT, data_modified TEXT, has_attachment INTEGER,
                 body_text_length INTEGER, body_fingerprint TEXT, package_size INTEGER);
                 INSERT INTO note VALUES ('aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee',
                 '张三 · 第1诊', '/针灸病例/张三/', '', '', '2026-11-30 09:00:00',
                 '2026-12-01 10:00:00', 0, 10, '', 100);",
            )
            .unwrap();
        }

        let rep = rebuild(&dest_root, &ctx, Some(&idx_db)).unwrap();
        assert_eq!(rep.rows, 1, "孤儿应被收录（源索引篇磁盘无目录不计行）: {rep:?}");
        let conn = open_or_create(&dest_root).unwrap();
        let notes = load_notes(&conn).unwrap();
        assert_eq!(notes.len(), 1);
        let n = notes
            .get("aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
            .expect("guid 必须从派生索引原样救回");
        assert_eq!(n.title, "张三 · 第1诊");
        assert_eq!(n.location, "/针灸病例/张三/");
        assert_eq!(n.exported_path, "针灸病例/张三/张三 · 第1诊");
        assert_eq!(n.created, "2026-11-30 09:00:00");
        assert_eq!(n.data_modified, "2026-12-01 10:00:00");
        assert_eq!(n.origin, ORIGIN_LOCAL);
        assert_eq!(n.content_format, FORMAT_MARKDOWN);
        // 文件表随收录重建
        let files = load_note_files_one(&conn, n.guid.as_str()).unwrap();
        assert_eq!(note_digest(&files), n.exported_md5);
        assert!(files.iter().any(|f| f.is_body));
        // 收录结果可见 + 源缺目录告警聚合
        assert!(
            rep.warnings.iter().any(|w| w.contains("收录孤儿目录") && w.contains("guid 来自派生索引")),
            "{rep:?}"
        );
        assert!(
            rep.warnings.iter().any(|w| w.contains("源索引笔记在磁盘无目录: 1 篇")),
            "源索引缺目录必须聚合: {rep:?}"
        );
        assert!(
            !rep.warnings.iter().any(|w| w.contains("ORPHAN_NOTE_DIR")),
            "收录后不得再报孤儿: {rep:?}"
        );
        assert!(check_invariants(&conn, &dest_root).unwrap().iter().all(|w| !w.contains("ORPHAN_NOTE_DIR")));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// 孤儿收录兜底链②：无派生索引 → 新铸 guid（uuid 形态），created/data_modified 取目录 mtime。
    #[test]
    fn test_rebuild_adopt_without_index_mints_guid() {
        let d = temp_dir("adopt2");
        let data_dir = d.join("data");
        std::fs::create_dir_all(data_dir.join("notes")).unwrap();
        // 空源索引（0 篇）：不会产生任何源计划行
        let src_db = data_dir.join("index.db");
        {
            let conn = Connection::open(&src_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE note (guid TEXT PRIMARY KEY, title TEXT, location TEXT, url TEXT,
                 type TEXT, created TEXT, data_modified TEXT, has_attachment INTEGER, package_size INTEGER);",
            )
            .unwrap();
        }
        let ctx = crate::export::ExportContext::new(data_dir.join("notes"), src_db);

        let dest_root = d.join("lib");
        let dir = dest_root.join("新建笔记1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(NOTE_BODY), "# hello\n").unwrap();

        let rep = rebuild(&dest_root, &ctx, None).unwrap();
        assert_eq!(rep.rows, 1, "{rep:?}");
        let conn = open_or_create(&dest_root).unwrap();
        let notes = load_notes(&conn).unwrap();
        assert_eq!(notes.len(), 1);
        let n = notes.values().next().unwrap();
        assert_eq!(n.title, "新建笔记1");
        assert_eq!(n.location, "/");
        assert_eq!(n.origin, ORIGIN_LOCAL);
        // uuid v4 连字符形态（8-4-4-4-12）
        let g = &n.guid;
        assert_eq!(g.len(), 36, "新铸 guid 应为 uuid 形态: {g}");
        assert_eq!(g.matches('-').count(), 4);
        assert!(
            rep.warnings.iter().any(|w| w.contains("收录孤儿目录") && w.contains("新铸 guid")),
            "{rep:?}"
        );
        // 重建幂等：清单已建 → 第二次重建仍 1 行、guid 不变（重放同链路）
        std::fs::remove_file(manifest_path(&dest_root)).unwrap();
        let rep2 = rebuild(&dest_root, &ctx, None).unwrap();
        assert_eq!(rep2.rows, 1);
        let notes2 = load_notes(&open_or_create(&dest_root).unwrap()).unwrap();
        assert_eq!(notes2.len(), 1);
        assert_ne!(notes2.values().next().unwrap().guid, n.guid, "无快照时每次重建 guid 是新铸的（不做伪装连续）");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// A1'：清单 `file_path`（源相对）→ 库内磁盘相对路径的映射
    #[test]
    fn test_disk_rel_path() {
        // Tier 1–3：源布局 `attachments/` → 库内保留区 `_attachments/`
        assert_eq!(disk_rel_path("attachments/a.log"), "_attachments/a.log");
        assert_eq!(disk_rel_path("attachments/{g}band.log"), "_attachments/{g}band.log");
        // 子路径层级不丢
        assert_eq!(disk_rel_path("attachments/sub/a.log"), "_attachments/sub/a.log");
        // Tier4：`file_path` 本就在保留区 → 原样（不得再套一层）
        assert_eq!(disk_rel_path("_unlinked_attachments/u.log"), "_unlinked_attachments/u.log");
        // 其它形态原样（不误伤）
        assert_eq!(disk_rel_path("db-missing:x"), "db-missing:x");
        assert_eq!(disk_rel_path(""), "");
        // 关键反例：`attachments`（无斜杠）与 `attachmentsX/` 都不是附件目录前缀
        assert_eq!(disk_rel_path("attachments"), "attachments");
        assert_eq!(disk_rel_path("attachmentsX/a.log"), "attachmentsX/a.log");
        // 前缀只剥一次（不得退化成同名目录自套）
        assert_eq!(
            disk_rel_path("attachments/attachments/a.log"),
            "_attachments/attachments/a.log"
        );
    }

    /// A1'：附件自检按「保留区实体 ↔ 清单行（同口径映射）」比对。
    /// 旧实现钉死扫 `data_dir/attachments/` ⇒ 落点改到 `_attachments/` 后会把
    /// 每一条 Tier1–3 都误报为「清单行缺文件」。
    #[test]
    fn test_check_attachment_invariants_uses_reserved_dir() {
        let d = temp_dir("att-inv");
        let conn = open_and_migrate(&d).unwrap();

        // tier1 实体在 `_attachments/`，tier4 实体在 `_unlinked_attachments/`
        std::fs::create_dir_all(d.join(ATTACH_DIR)).unwrap();
        std::fs::write(d.join(ATTACH_DIR).join("a.log"), b"hello").unwrap();
        std::fs::create_dir_all(d.join(UNLINKED_ATTACH_DIR)).unwrap();
        std::fs::write(d.join(UNLINKED_ATTACH_DIR).join("u.log"), b"x").unwrap();
        for (fp, tier) in [("attachments/a.log", 1i64), ("_unlinked_attachments/u.log", 4)] {
            conn.execute(
                "INSERT OR REPLACE INTO attachment(file_path, display_name, size, tier, document_guid, source)
                 VALUES (?1, ?1, 5, ?2, NULL, 'db-record')",
                rusqlite::params![fp, tier],
            )
            .unwrap();
        }
        // 行与实体齐 → 零告警
        let w = check_attachment_invariants(&conn, &d).unwrap();
        assert!(w.is_empty(), "落点与清单齐时不得有告警: {w:?}");

        // 清单有行、实体缺失（告警文本用磁盘口径）
        std::fs::remove_file(d.join(ATTACH_DIR).join("a.log")).unwrap();
        let w = check_attachment_invariants(&conn, &d).unwrap();
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(
            w[0].contains("清单行缺文件") && w[0].contains("_attachments/a.log"),
            "{w:?}"
        );

        // 磁盘有实体、清单无行（含 .zip：证明保留区内不会被孤儿扫描误报）
        std::fs::write(d.join(ATTACH_DIR).join("stray.zip"), b"z").unwrap();
        let w = check_attachment_invariants(&conn, &d).unwrap();
        assert!(
            w.iter().any(|x| x.contains("磁盘附件无清单行") && x.contains("stray.zip")),
            "{w:?}"
        );

        // 顶层 `_attachments/` 里的 zip **不**算孤儿（`check_invariants` 只豁免顶层 `_` 前缀目录）
        let stray = check_invariants(&conn, &d).unwrap();
        assert!(
            !stray.iter().any(|x| x.contains("stray.zip")),
            "保留区内的附件不应进孤儿扫描: {stray:?}"
        );

        std::fs::remove_dir_all(&d).unwrap();
    }

    // ---------------------------------------------------------------- v5（U6）

    /// 造一个"v4 老库"：note 表**没有** origin / content_format，meta.schema_version='4'
    fn make_v4_lib(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wiz-v5-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let conn = Connection::open(d.join(MANIFEST_NAME)).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE note (
              guid TEXT PRIMARY KEY, title TEXT NOT NULL, location TEXT NOT NULL,
              created TEXT NOT NULL, data_modified TEXT NOT NULL, url TEXT, doc_type TEXT,
              has_attachment INTEGER NOT NULL DEFAULT 0, package_size INTEGER NOT NULL,
              exported_path TEXT NOT NULL, exported_size INTEGER NOT NULL,
              exported_md5 TEXT NOT NULL, export_mode TEXT NOT NULL, exported_at TEXT NOT NULL,
              revision INTEGER NOT NULL DEFAULT 0
            );
            INSERT INTO meta(key,value) VALUES ('schema_version','4'),('revision','2');
            INSERT INTO note(guid,title,location,created,data_modified,package_size,
                             exported_path,exported_size,exported_md5,export_mode,exported_at,revision)
            VALUES ('g-old','旧篇','/d/','c','m',1,'d/旧篇.zip',1,'h','md','e',7);
            "#,
        )
        .unwrap();
        d
    }

    /// **v7 版本闸**：v4 老库（zip 时代）不再迁移 —— 写入入口直接要求重建；
    /// 而只读读路径照旧可用（诊断/看列表不被版本闸打死）。
    #[test]
    fn test_migrate_rejects_v4_library() {
        let d = make_v4_lib("mig");
        let err = match open_and_migrate(&d) {
            Ok(_) => panic!("v4 库必须被拒绝"),
            Err(e) => e,
        };
        assert!(err.contains("LIBRARY_REBUILD_REQUIRED"), "{err}");
        // 拒绝 = 不写：版本号仍是 4，列也没被补（闸必须在建表/补列之前）
        {
            let conn = open_readonly(&d).unwrap();
            assert_eq!(get_meta(&conn, "schema_version").unwrap().as_deref(), Some("4"));
            assert!(!column_exists(&conn, "note", "origin"), "被拒时不得补列");
            assert_eq!(load_notes(&conn).unwrap().get("g-old").unwrap().title, "旧篇");
        }
        // 高版本（比程序新）→ 防降级拒绝
        {
            let conn = Connection::open(d.join(MANIFEST_NAME)).unwrap();
            set_meta(&conn, "schema_version", "99").unwrap();
        }
        let err = match open_and_migrate(&d) {
            Ok(_) => panic!("高版本库必须被拒绝"),
            Err(e) => e,
        };
        assert!(err.contains("SYNC_MANIFEST_VERSION"), "{err}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 只读路径降级（§3.3 / §19.5 ①）：`open_readonly` 不迁移，故 `load_notes` 不得假定
    /// v5 两列存在 —— 直接引用会 `no such column`，老库上读列表就全废。
    #[test]
    fn test_load_notes_on_v4_readonly_falls_back() {
        let d = make_v4_lib("ro");
        let conn = open_readonly(&d).unwrap();
        assert!(!column_exists(&conn, "note", "origin"), "只读打开不得迁移");
        let notes = load_notes(&conn).unwrap();
        let n = notes.get("g-old").unwrap();
        assert_eq!((n.origin.as_str(), n.content_format.as_str()), (ORIGIN_WIZNOTE, FORMAT_HTML));
        // revision 列在 v4 是存在的，正常读出
        assert_eq!(load_note_revisions(&conn).unwrap().get("g-old"), Some(&7));
        drop(conn);

        // 反向对照：真的没有 revision 列时（v2）→ 空表而非报错
        let d2 = std::env::temp_dir().join(format!("wiz-v5-ro2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d2);
        std::fs::create_dir_all(&d2).unwrap();
        let c = Connection::open(d2.join(MANIFEST_NAME)).unwrap();
        c.execute_batch(
            "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE note(guid TEXT PRIMARY KEY, title TEXT, location TEXT, created TEXT,
               data_modified TEXT, url TEXT, doc_type TEXT, has_attachment INTEGER,
               package_size INTEGER, exported_path TEXT, exported_size INTEGER,
               exported_md5 TEXT, export_mode TEXT, exported_at TEXT);
             INSERT INTO note(guid,title,location,created,data_modified,package_size,exported_path,
               exported_size,exported_md5,export_mode,exported_at)
             VALUES('g2','t','/d/','c','m',1,'a.zip',1,'h','native','e');",
        )
        .unwrap();
        drop(c);
        let ro = open_readonly(&d2).unwrap();
        assert!(load_note_revisions(&ro).unwrap().is_empty(), "无 revision 列 → 空表");
        assert_eq!(load_notes(&ro).unwrap().get("g2").unwrap().origin, ORIGIN_WIZNOTE);
        drop(ro);
        let _ = std::fs::remove_dir_all(&d2);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// v5 两列往返：写 local/markdown → 读回原值（不是默认值）
    #[test]
    fn test_origin_and_content_format_roundtrip() {
        let d = std::env::temp_dir().join(format!("wiz-v5-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let conn = open_and_migrate(&d).unwrap();
        let mut n = ManifestNote {
            guid: "g-rt".into(),
            title: "t".into(),
            location: "/d/".into(),
            created: "c".into(),
            data_modified: "m".into(),
            url: None,
            doc_type: None,
            has_attachment: false,
            package_size: 1,
            exported_path: "a.zip".into(),
            exported_size: 1,
            exported_md5: "h".into(),
            export_mode: "md".into(),
            exported_at: "e".into(),
            origin: ORIGIN_LOCAL.into(),
            content_format: FORMAT_MARKDOWN.into(),
        };
        upsert_note(&conn, &n).unwrap();
        let got = load_notes(&conn).unwrap();
        assert_eq!(got.get("g-rt").unwrap().origin, ORIGIN_LOCAL);
        assert_eq!(got.get("g-rt").unwrap().content_format, FORMAT_MARKDOWN);
        // upsert 冲突分支同样刷新这两列（否则改回 wiznote 会被旧值粘住）
        n.origin = ORIGIN_WIZNOTE.into();
        n.content_format = FORMAT_HTML.into();
        upsert_note(&conn, &n).unwrap();
        let got = load_notes(&conn).unwrap();
        assert_eq!(got.get("g-rt").unwrap().origin, ORIGIN_WIZNOTE);
        assert_eq!(got.get("g-rt").unwrap().content_format, FORMAT_HTML);
        drop(conn);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 双前缀忽略：新写入 .zhiluo-*；升级前的 .wizreader-* 崩溃残留仍不得入表。
    /// 变异检查：删掉任一 starts_with 分支 ⇒ 对应前缀的两条断言立刻红。
    #[test]
    fn test_ignored_name_accepts_both_temp_prefixes() {
        for n in [
            ".zhiluo-probe",
            ".zhiluo-import-g1-123",
            ".zhiluo-restore-g1-aabbccdd",
            ".zhiluo-tmp-42-note.md",
            ".wizreader-probe",
            ".wizreader-import-g1-123",
            ".wizreader-restore-g1-aabbccdd",
            ".wizreader-tmp-42-note.md",
        ] {
            assert!(is_ignored_name(n), "{n} 必须被忽略");
        }
        assert!(is_ignored_name("note.md.tmp"), "*.tmp 仍忽略");
        assert!(is_ignored_rel("a/.wizreader-restore-g1/b/note.md"), "任一层命中即忽略");
        assert!(!is_ignored_name("note.md"));
        assert!(!is_ignored_name("index_files"));
    }

    /// **标签表（`note_tag`）**：规范化、整组替换、清空、旧库自动补表。
    ///
    /// 为什么不把标签放进 `note` 表：一篇 N 个值，拆表后既不必给所有
    /// `ManifestNote { .. }` 构造点补字段，`upsert_note` 的 UPDATE 支也不会误清标签。
    #[test]
    fn test_note_tags_normalize_replace_and_auto_migrate() {
        let tag_norm = normalize_tags(&[" 重点 ", "", "重点", "复诊", "  "]);
        assert_eq!(tag_norm, vec!["重点".to_string(), "复诊".to_string()]);

        let d = temp_dir("tags-unit");
        std::fs::create_dir_all(&d).unwrap();
        let conn = open_or_create(&d).unwrap();
        // 旧库模拟：v7 建库时没有这张表（`migrate` 必须能补出来）
        conn.execute_batch("DROP TABLE note_tag").unwrap();
        assert!(!table_exists(&conn, "note_tag"));
        drop(conn);
        let conn = open_and_migrate(&d).unwrap();
        assert!(table_exists(&conn, "note_tag"), "migrate 必须补建 note_tag");

        // 整组替换 + 规范化（重复项/空白被吃掉，返回规范化后的值）
        let got = replace_note_tags(&conn, "g-1", &[" 甲 ".into(), "乙".into(), "甲".into()]).unwrap();
        assert_eq!(got, vec!["甲".to_string(), "乙".to_string()]);
        assert_eq!(load_note_tags(&conn, "g-1").unwrap(), got);
        // 再替换是"这一篇现在就是这些"，旧值不残留
        replace_note_tags(&conn, "g-1", &["丙".into()]).unwrap();
        assert_eq!(load_note_tags(&conn, "g-1").unwrap(), vec!["丙".to_string()]);
        // 空集合 = 清空
        replace_note_tags(&conn, "g-1", &[]).unwrap();
        assert!(load_note_tags(&conn, "g-1").unwrap().is_empty());
        // 批量读（list_notes 路径）
        replace_note_tags(&conn, "g-1", &["甲".into(), "乙".into()]).unwrap();
        replace_note_tags(&conn, "g-2", &["丙".into()]).unwrap();
        let all = load_all_note_tags(&conn).unwrap();
        assert_eq!(all.get("g-1").unwrap().len(), 2);
        assert_eq!(all.get("g-2").unwrap(), &vec!["丙".to_string()]);
        drop(conn);
        let _ = std::fs::remove_dir_all(&d);
    }
}
