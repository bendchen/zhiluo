//! 病例字典库 `~/.zhiluo/case_dict.db` —— **应用级配置库**
//!
//! ## 为什么在应用数据目录
//! 字典是**术语主数据**（字段组 / 下拉选项 / 经脉），与「哪个笔记库」无关：
//! 放进笔记目录会被同步引擎扫进规范树、随库删除、并被清单一致性自检报为未跟踪文件。
//! 故落点固定为 [`crate::config::wiz_home()`]（唯一权威实现，吃 `ZHILUO_HOME`
//! ⇒ 验收床可整目录重定向到 `/tmp`）。
//!
//! ## 它不是真相源
//! 病例 `case.json` 里存的是 `dict_item.code`（稳定键），**label 只在显示层**。
//! 字典缺失 / 版本落后时，调用方必须把未知 code **降级显示为 code 本身**，不得报错
//! —— 医案正文（`note.md`）里有中文穴名兜底，可读性不依赖字典。
//!
//! ## 版本两件套
//! - `meta.schema_version`：表结构版本。**高于**本程序支持值时一律拒绝（宁可让 UI 报
//!   「字典库版本过新」，也不要用旧代码去搬新结构的行）；
//! - `meta.seed_version`：种子内容版本。落后时**只补缺**（`INSERT OR IGNORE`），
//!   绝不覆盖 `origin='user'` 的行 —— 用户改过的种子项（PK 撞上）同样被跳过。
//!
//! 种子 SQL 是 `acupuncture-notes/case_dict.schema.sql` 的**内嵌副本**
//! （`casedict_seed.sql`，由 `Qwen_html.html` 内联常量生成）；改种子要改源文件后重抄。

use std::path::{Path, PathBuf};

use rusqlite::Connection;

/// 字典库文件名（位于 `wiz_home()` 之下）
pub const CASE_DICT_DB: &str = "case_dict.db";
/// 本程序能读写的最高 `schema_version`
pub const SUPPORTED_SCHEMA_VERSION: i64 = 1;

/// 建表 + 视图 + 种子行（只在**首次建库**与**补种子**时执行）
const SEED_SQL: &str = include_str!("casedict_seed.sql");

/// 字典库落点（**不保证存在**，取路径不建目录）
pub fn db_path(home: &Path) -> PathBuf {
    home.join(CASE_DICT_DB)
}

/// 打开字典库；不存在则建库并灌种子，存在则过版本门 + 按需补种子。
///
/// `home` 传 [`crate::config::wiz_home()`]；测试传临时目录。
pub fn ensure(home: &Path) -> Result<Connection, String> {
    std::fs::create_dir_all(home).map_err(|e| format!("建目录失败 {}: {e}", home.display()))?;
    let path = db_path(home);
    let conn = Connection::open(&path).map_err(|e| format!("打开字典库失败: {e}"))?;
    // 多进程（GUI + CLI）同时打开时不要立刻报 SQLITE_BUSY
    let _ = conn.busy_timeout(std::time::Duration::from_secs(5));

    // ① 首次建库：整份种子 SQL（含 CREATE TABLE / VIEW / INSERT）
    if !crate::manifest::table_exists(&conn, "meta") {
        conn.execute_batch(SEED_SQL)
            .map_err(|e| format!("初始化字典库失败（{}）: {e}", path.display()))?;
        return Ok(conn);
    }

    // ② 版本门：结构版本高于本程序 ⇒ 拒绝（不降级、不猜测）
    let ver = meta_value(&conn, "schema_version")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(0);
    if ver > SUPPORTED_SCHEMA_VERSION {
        return Err(format!(
            "DICT_VERSION_TOO_NEW: 字典库 schema_version={ver} 高于本程序支持的 \
             {SUPPORTED_SCHEMA_VERSION}（{}）。请升级知络，或把该文件移走后重开（会重建为内置字典）",
            path.display()
        ));
    }
    // ver < 支持值：目前只有 v1，没有迁移步骤；将来在此按版本逐级升

    // ③ 种子门：只补缺，不动用户行
    let want = seed_value("seed_version");
    let have = meta_value(&conn, "seed_version").unwrap_or_default();
    if let Some(want) = want {
        if have != want {
            reseed(&conn, &want)?;
        }
    }
    Ok(conn)
}

/// 使用真实应用数据目录打开（Tauri 命令用）
pub fn open_default() -> Result<Connection, String> {
    ensure(&crate::config::wiz_home())
}

/// 读 `meta` 的一项
pub fn meta_value(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .ok()
}

/// 从内嵌种子里读 `meta` 的一项（读不到返回 `None`）
fn seed_value(key: &str) -> Option<String> {
    let seed = Connection::open_in_memory().ok()?;
    seed.execute_batch(SEED_SQL).ok()?;
    meta_value(&seed, key)
}

/// 补种子：把内嵌种子灌进内存库，再 `INSERT OR IGNORE` 搬进真库。
///
/// 用内存库中转而不是重放 SQL 文本，是为了让**所有行**都走 PK 冲突判定：
/// 用户改过的种子项（同 `(group_code, code)`）会被 IGNORE 跳过，不会被覆盖。
fn reseed(conn: &Connection, seed_version: &str) -> Result<usize, String> {
    let seed = Connection::open_in_memory().map_err(|e| e.to_string())?;
    seed.execute_batch(SEED_SQL).map_err(|e| format!("解析种子 SQL 失败: {e}"))?;

    let tx = conn.unchecked_transaction().map_err(|e| e.to_string())?;
    let mut added = 0usize;
    {
        let mut st = seed
            .prepare("SELECT code,label,bind_path,widget,multi,enabled,sort,remark FROM dict_group")
            .map_err(|e| e.to_string())?;
        let mut ins = tx
            .prepare(
                "INSERT OR IGNORE INTO dict_group(code,label,bind_path,widget,multi,enabled,sort,remark)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            )
            .map_err(|e| e.to_string())?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, String>(7)?,
            ))
        });
        let rows = rows.map_err(|e| e.to_string())?;
        for row in rows.flatten() {
            added += ins
                .execute(rusqlite::params![row.0, row.1, row.2, row.3, row.4, row.5, row.6, row.7])
                .map_err(|e| e.to_string())?;
        }
    }
    {
        let mut st = seed
            .prepare(
                "SELECT group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin
                 FROM dict_item",
            )
            .map_err(|e| e.to_string())?;
        let mut ins = tx
            .prepare(
                "INSERT OR IGNORE INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            )
            .map_err(|e| e.to_string())?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, String>(8)?,
            ))
        });
        let rows = rows.map_err(|e| e.to_string())?;
        for row in rows.flatten() {
            added += ins
                .execute(rusqlite::params![
                    row.0, row.1, row.2, row.3, row.4, row.5, row.6, row.7, row.8
                ])
                .map_err(|e| e.to_string())?;
        }
    }
    {
        let mut st = seed
            .prepare("SELECT code,name,short,six,color,sort FROM meridian")
            .map_err(|e| e.to_string())?;
        let mut ins = tx
            .prepare(
                "INSERT OR IGNORE INTO meridian(code,name,short,six,color,sort)
                 VALUES (?1,?2,?3,?4,?5,?6)",
            )
            .map_err(|e| e.to_string())?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
            ))
        });
        let rows = rows.map_err(|e| e.to_string())?;
        for row in rows.flatten() {
            added += ins
                .execute(rusqlite::params![row.0, row.1, row.2, row.3, row.4, row.5])
                .map_err(|e| e.to_string())?;
        }
    }
    tx.execute(
        "INSERT INTO meta(key,value) VALUES('seed_version',?1)
         ON CONFLICT(key) DO UPDATE SET value=?1",
        [seed_version],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(added)
}

// ---------------------------------------------------------------- 读取（给前端）

/// 字段组：一个下拉 / 一组 chip 一行，`bind_path` 指向病例 JSON 里的字段
#[derive(Debug, Clone, serde::Serialize)]
pub struct DictGroup {
    pub code: String,
    pub label: String,
    pub bind_path: String,
    /// `select` | `chips`
    pub widget: String,
    pub multi: bool,
    pub sort: i64,
    pub remark: String,
}

/// 选项：`code` 写进病例，`label` 只管显示
#[derive(Debug, Clone, serde::Serialize)]
pub struct DictItem {
    pub group_code: String,
    pub code: String,
    pub label: String,
    pub hint: String,
    /// `meridians_json` 解析后的形态（解析失败 ⇒ 空数组，绝不 panic）
    pub meridians: Vec<String>,
    /// `extra_json` 解析后的形态（解析失败 ⇒ `{}`）
    pub extra: serde_json::Value,
    pub sort: i64,
    /// `seed` | `user`
    pub origin: String,
}

/// 经脉主数据（归经提示里的 TE / GB 等 code 在这里查得到）
#[derive(Debug, Clone, serde::Serialize)]
pub struct Meridian {
    pub code: String,
    pub name: String,
    pub short: String,
    pub six: String,
    pub color: String,
    pub sort: i64,
}

/// 前端一次性取全量字典（`get_case_dict_cmd` 的载荷）
#[derive(Debug, Clone, serde::Serialize)]
pub struct DictSnapshot {
    pub schema_version: i64,
    pub seed_version: String,
    pub groups: Vec<DictGroup>,
    pub items: Vec<DictItem>,
    pub meridians: Vec<Meridian>,
}

/// 读全量（只取 `enabled=1`，与 `v_option` 视图口径一致）
pub fn snapshot(conn: &Connection) -> Result<DictSnapshot, String> {
    let schema_version = meta_value(conn, "schema_version")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(0);
    let seed_version = meta_value(conn, "seed_version").unwrap_or_default();

    let mut groups = Vec::new();
    {
        let mut st = conn
            .prepare(
                "SELECT code,label,bind_path,widget,multi,sort,remark FROM dict_group
                 WHERE enabled=1 ORDER BY sort, code",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                Ok(DictGroup {
                    code: r.get(0)?,
                    label: r.get(1)?,
                    bind_path: r.get(2)?,
                    widget: r.get(3)?,
                    multi: r.get::<_, i64>(4)? != 0,
                    sort: r.get(5)?,
                    remark: r.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for row in rows.flatten() {
            groups.push(row);
        }
    }

    let mut items = Vec::new();
    {
        let mut st = conn
            .prepare(
                "SELECT i.group_code,i.code,i.label,i.hint,i.meridians_json,i.extra_json,i.sort,i.origin
                 FROM dict_item i JOIN dict_group g ON g.code = i.group_code
                 WHERE i.enabled=1 AND g.enabled=1
                 ORDER BY i.group_code, i.sort, i.code",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                let mer_json: String = r.get(4)?;
                let extra_json: String = r.get(5)?;
                Ok(DictItem {
                    group_code: r.get(0)?,
                    code: r.get(1)?,
                    label: r.get(2)?,
                    hint: r.get(3)?,
                    meridians: serde_json::from_str(&mer_json).unwrap_or_default(),
                    extra: serde_json::from_str(&extra_json)
                        .unwrap_or_else(|_| serde_json::Value::Object(Default::default())),
                    sort: r.get(6)?,
                    origin: r.get(7)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for row in rows.flatten() {
            items.push(row);
        }
    }

    let mut meridians = Vec::new();
    {
        let mut st = conn
            .prepare("SELECT code,name,short,six,color,sort FROM meridian ORDER BY sort, code")
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                Ok(Meridian {
                    code: r.get(0)?,
                    name: r.get(1)?,
                    short: r.get(2)?,
                    six: r.get(3)?,
                    color: r.get(4)?,
                    sort: r.get(5)?,
                })
            })
            .map_err(|e| e.to_string())?;
        for row in rows.flatten() {
            meridians.push(row);
        }
    }

    Ok(DictSnapshot {
        schema_version,
        seed_version,
        groups,
        items,
        meridians,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "wiz-casedict-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn test_fresh_db_seeds_everything() {
        let home = temp_home("fresh");
        let conn = ensure(&home).unwrap();
        let s = snapshot(&conn).unwrap();
        assert_eq!(s.schema_version, SUPPORTED_SCHEMA_VERSION);
        assert!(s.seed_version.starts_with("qwen-html-"), "种子版本: {}", s.seed_version);
        assert_eq!(s.groups.len(), 20, "字段组数");
        assert_eq!(s.meridians.len(), 20, "经脉数");
        assert!(s.items.len() >= 140, "选项数 {}", s.items.len());
        // 关键组必须在（bind_path 是病例 JSON 的锚）
        let region = s.groups.iter().find(|g| g.code == "region").unwrap();
        assert_eq!(region.bind_path, "chief.region");
        assert!(region.widget == "select");
        // 经脉 code 与 name 都要有，归经提示才查得到
        let te = s.meridians.iter().find(|m| m.code == "TE").unwrap();
        assert!(!te.name.is_empty() && !te.short.is_empty());
        assert!(std::path::Path::new(&db_path(&home)).is_file());

        // 二次打开（已存在）不得重灌、不得报错
        drop(conn);
        let conn2 = ensure(&home).unwrap();
        assert_eq!(snapshot(&conn2).unwrap().items.len(), s.items.len());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn test_reseed_only_adds_and_never_touches_user_rows() {
        let home = temp_home("reseed");
        let conn = ensure(&home).unwrap();
        // 用户改动：把 region 的第一个选项改名并标为 user；再自建一条 user 选项
        conn.execute(
            "UPDATE dict_item SET label='（我改过的分区）', origin='user'
             WHERE group_code='region' AND code=(SELECT code FROM dict_item WHERE group_code='region' ORDER BY sort LIMIT 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO dict_item(group_code,code,label,hint,meridians_json,extra_json,sort,enabled,origin)
             VALUES('region','my_zone','自建分区','','[]','{}',999,1,'user')",
            [],
        )
        .unwrap();
        // 伪造种子版本落后 ⇒ 触发补种子
        conn.execute("UPDATE meta SET value='qwen-html-0' WHERE key='seed_version'", [])
            .unwrap();
        let before_items = snapshot(&conn).unwrap().items.len();
        drop(conn);

        let conn = ensure(&home).unwrap();
        let s = snapshot(&conn).unwrap();
        // ① 用户改过的 label 不被覆盖
        let edited = s
            .items
            .iter()
            .find(|i| i.group_code == "region" && i.code == "my_zone")
            .expect("自建项必须幸存");
        assert_eq!(edited.label, "自建分区");
        assert!(s
            .items
            .iter()
            .any(|i| i.group_code == "region" && i.label == "（我改过的分区）" && i.origin == "user"));
        // ② 种子版本已补到内嵌值
        assert_eq!(s.seed_version, seed_value("seed_version").unwrap());
        // ③ 没有重复行（补种子是幂等的）
        assert_eq!(s.items.len(), before_items, "补种子不得新增重复项");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn test_reseed_fills_missing_seed_rows() {
        let home = temp_home("fill");
        let conn = ensure(&home).unwrap();
        // 删掉一条种子项，模拟"旧种子缺行"
        conn.execute(
            "DELETE FROM dict_item WHERE group_code='region' AND code=(SELECT code FROM dict_item WHERE group_code='region' LIMIT 1)",
            [],
        )
        .unwrap();
        conn.execute("UPDATE meta SET value='qwen-html-0' WHERE key='seed_version'", [])
            .unwrap();
        let before = snapshot(&conn).unwrap().items.len();
        drop(conn);
        let conn = ensure(&home).unwrap();
        let after = snapshot(&conn).unwrap().items.len();
        assert_eq!(after, before + 1, "缺的种子行必须补回来");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn test_version_too_new_is_rejected() {
        let home = temp_home("newer");
        {
            let conn = ensure(&home).unwrap();
            conn.execute(
                "UPDATE meta SET value=?1 WHERE key='schema_version'",
                [(SUPPORTED_SCHEMA_VERSION + 1).to_string()],
            )
            .unwrap();
        }
        let err = ensure(&home).unwrap_err();
        assert!(err.starts_with("DICT_VERSION_TOO_NEW"), "实际: {err}");
        let _ = std::fs::remove_dir_all(&home);
    }
}
