//! 病例索引：把库内 `针灸病例/` 下的 `case.json` 扫成一张**扁平表**。
//!
//! ## 为什么需要它
//!
//! 前端要做的三件事都不靠"打开某一篇"能解决：
//!
//! - **结构化筛选** —— 按患者 / 主经脉 / 病性 / 有无处方 / 日期范围筛，必须先把所有病例的
//!   关键字段一次性拿到；逐篇 `get_case_data` 会变成 N 次 IPC + N 次 JSON 解析。
//! - **患者时间线** —— 同一患者多诊次要按日期 + 诊次排序，同样需要全量。
//! - **CLI 巡检** —— `wiz-cli case list/check` 要能在没有前端的情况下跑。
//!
//! 三处共用这一个函数，所以它必须**极简、只读、不依赖派生索引**。
//!
//! ## 口径（别改）
//!
//! - 清单 `note` 表是**篇目来源**（`guid` / `title` / `location` / `data_modified`），
//!   `exported_path` 是磁盘落点 —— 与 `library::note_dir_of` 同一口径（`library_dir + exported_path`），
//!   **不拼标题**、**不递归猜目录**。
//! - 只认 `exported_path` 以 `针灸病例/` 开头的行；其余（普通笔记、`_trash` 里的旧版）一律不算病例。
//! - `case.json` 解析**永不失败**：坏了就记 `problem`，字段取默认值，仍出现在列表里
//!   （"这条病例坏了"本身就是要给用户看的信息，静默跳过等于把问题藏起来）。
//! - 不读 `note.md` 内容，只探在不在（`has_body`）—— 索引不需要正文，读全文会让扫描成本失控。
//! - 走 `open_manifest_ro`：**不触发清单迁移**，与 `read_case_data` / `verify-library` 同口径。

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

/// 病例根目录（库内一级目录名，不带斜杠）。与前端 `CaseStudio.CASES_ROOT` 同值。
pub const CASES_ROOT: &str = "针灸病例";

/// 病例结构化数据文件名（与 `library::CASE_FILE` 同值）。
pub const CASE_FILE: &str = "case.json";

/// 正文文件名（与 `manifest::NOTE_BODY` 同值）。
pub const NOTE_BODY: &str = "note.md";

/// 一篇病例在索引里的样子。
///
/// 字段是**给筛选和时间线用的最小集**：`case.json` 里还有 13 节的全文，这里一个都不带 ——
/// 索引一旦开始装正文，80 篇病例就是几百 KB 的 IPC，而筛选用不到。
#[derive(Debug, Clone, Default, Serialize)]
pub struct CaseBrief {
    // —— 清单侧 ——
    pub guid: String,
    pub title: String,
    /// 清单里的 location（`/针灸病例/王秀兰/`），仅用于显示与分组
    pub location: String,
    /// 相对库根的目录（`针灸病例/王秀兰/王秀兰 · 第1诊 · …`）
    pub dir: String,
    /// 清单 `data_modified`（正文修改时间，排序用）
    pub modified: String,

    // —— case.json 侧 ——
    pub schema_version: i64,
    pub name: String,
    pub gender: String,
    pub age: String,
    pub visit: i64,
    /// `YYYY-MM-DD`
    pub date: String,
    pub doctor: String,
    pub chief: String,
    pub region: String,
    pub side: String,
    pub duration: String,
    /// 病机一句话（复诊对照面板 / 患者列表要「不拉全文」显示病机）
    pub mechanism: String,
    /// 主病经 id（`LI` / `GB` …），空 = 未辨经
    pub primary: String,
    pub secondary: Vec<String>,
    pub layer: String,
    pub natures: Vec<String>,
    pub dx_tcm: String,
    /// 穴位名，**保持处方顺序**（筛选与时间线都看重顺序）
    pub points: Vec<String>,
    /// 主穴名（按处方顺序；复诊对照面板「主穴」行）
    pub points_main: Vec<String>,
    /// 配穴 / 反应点名（按处方顺序；复诊对照面板「配穴」行）
    pub points_aux: Vec<String>,
    pub n_points: usize,
    pub combos: Vec<String>,
    pub vas_before: i64,
    pub vas_after: i64,
    /// 察经阳性反应条数
    pub n_findings: usize,
    /// `note.md` 是否存在（不存在 = 只有结构化数据，阅读器里看不到）
    pub has_body: bool,
    /// 体检信息：`case.json` 缺失 / 解析失败 / 版本过新。`Some` 时上面的 case 字段全是默认值。
    pub problem: Option<String>,
}

/// 一次扫描的结果：病例表 + 体检问题表 + 患者时间线。
#[derive(Debug, Clone, Default, Serialize)]
pub struct CaseScan {
    pub cases: Vec<CaseBrief>,
    /// 目录在清单里但文件不对的条目（`problem` 也为 `Some`，这里单列是为了 CLI 好打印）
    pub issues: Vec<CaseIssue>,
    /// 患者时间线（按患者分组）。**由后端算好**，前端与 CLI 都不自己分组 ——
    /// 分组/排序规则只写一遍，省得哪天 GUI 和 CLI 排出两个顺序还查不出原因。
    pub timeline: Vec<PatientTimeline>,
}

/// 一个患者的全部诊次（组内按日期 + 诊次升序）
#[derive(Debug, Clone, Default, Serialize)]
pub struct PatientTimeline {
    pub patient: String,
    pub visits: Vec<CaseBrief>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaseIssue {
    pub guid: String,
    pub dir: String,
    /// `case-json-missing` / `case-json-invalid` / `note-md-missing` / `schema-newer`
    pub kind: String,
    pub detail: String,
}

/* ---------------------------------------------------------------- 取值助手 */
//
// 一律用 JSON Pointer 取值 + 类型兜底。**不做白名单校验**（那是前端 `normalizeCase`
// 的职责，它要产出一个可编辑的 `CaseDoc`）；这里只求"拿到就拿，拿不到给默认"，
// 所以脏数据不会让扫描整体失败 —— 一条坏病例不该拖垮整张表。

/// 取字符串。数字也接受（`age` / `visit` 历史上落盘过 number）。
fn s(v: &Value, ptr: &str) -> String {
    match v.pointer(ptr) {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// 取整数并夹取（`visit` 至少 1，与 `normalizeCase` 同口径）
fn i(v: &Value, ptr: &str) -> i64 {
    let n = match v.pointer(ptr) {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(x)) => x.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    };
    if !n.is_finite() {
        return 0;
    }
    n.trunc() as i64
}

/// 取字符串数组（元素是数字也转字符串，与 `strArr` 同口径）
fn arr(v: &Value, ptr: &str) -> Vec<String> {
    match v.pointer(ptr) {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|x| match x {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// 病变层次归一为字符串：模板 `diff.layer` 是数组（多选），旧版是字符串。
fn layer_text(v: &Value) -> String {
    match v.pointer("/diff/layer") {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|x| match x {
                Value::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("、"),
        _ => String::new(),
    }
}

/* ---------------------------------------------------------------- 扫描 */

/// 扫描库内病例。`root` 可覆盖根目录名（默认 [`CASES_ROOT`]）。
///
/// 返回 `Err` 只在**清单打不开**时发生（库未初始化 / 路径不对）；单篇坏数据只进 `issues`。
pub fn scan(library_dir: &Path, root: Option<&str>) -> Result<CaseScan, String> {
    let root = root.unwrap_or(CASES_ROOT).trim_matches('/');
    if root.is_empty() {
        return Err("CASES_ROOT_EMPTY: 病例根目录名不能为空".into());
    }
    let conn = crate::library::open_manifest_ro(library_dir)?;
    let like = format!("{root}/%");
    let mut st = conn
        .prepare(
            "SELECT guid, title, location, data_modified, exported_path
               FROM note WHERE exported_path LIKE ?1 ORDER BY data_modified DESC",
        )
        .map_err(|e| format!("MANIFEST_QUERY_FAILED: {e}"))?;
    let rows = st
        .query_map(rusqlite::params![like], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })
        .map_err(|e| format!("MANIFEST_QUERY_FAILED: {e}"))?;

    let mut out = CaseScan::default();
    for row in rows {
        let (guid, title, location, modified, exported_path) =
            row.map_err(|e| format!("MANIFEST_ROW_FAILED: {e}"))?;
        // 与 `note_dir_of` 同口径：相对路径必须安全，否则宁可漏一条也不越出库根
        if crate::library::is_unsafe_rel_path(&exported_path) {
            out.issues.push(CaseIssue {
                guid,
                dir: exported_path,
                kind: "unsafe-path".into(),
                detail: "清单里的 exported_path 越出库根或含 .. ，已跳过".into(),
            });
            continue;
        }
        let dir_abs = library_dir.join(&exported_path);
        let mut b = CaseBrief {
            guid,
            title,
            location,
            dir: exported_path,
            modified,
            ..Default::default()
        };
        b.has_body = dir_abs.join(NOTE_BODY).is_file();

        let case_path = dir_abs.join(CASE_FILE);
        match std::fs::read_to_string(&case_path) {
            Ok(raw) => {
                let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
                match serde_json::from_str::<Value>(raw) {
                    Ok(v) => fill(&mut b, &v),
                    Err(e) => {
                        b.problem = Some(format!("case.json 解析失败: {e}"));
                        out.issues.push(CaseIssue {
                            guid: b.guid.clone(),
                            dir: b.dir.clone(),
                            kind: "case-json-invalid".into(),
                            detail: format!("{e}"),
                        });
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // 病例目录里没有 case.json：可能是纯笔记，也可能是软件外删了。
                // 后者要给用户看到，所以进 issues；但**不算病例**，不进 cases。
                out.issues.push(CaseIssue {
                    guid: b.guid.clone(),
                    dir: b.dir.clone(),
                    kind: "case-json-missing".into(),
                    detail: format!("{} 不存在", case_path.display()),
                });
                continue;
            }
            Err(e) => {
                b.problem = Some(format!("case.json 读取失败: {e}"));
                out.issues.push(CaseIssue {
                    guid: b.guid.clone(),
                    dir: b.dir.clone(),
                    kind: "case-json-unreadable".into(),
                    detail: format!("{e}"),
                });
            }
        }
        if !b.has_body {
            out.issues.push(CaseIssue {
                guid: b.guid.clone(),
                dir: b.dir.clone(),
                kind: "note-md-missing".into(),
                detail: "缺 note.md，阅读器里看不到这篇".into(),
            });
        }
        out.cases.push(b);
    }

    // 排序口径：日期新→旧，同日按诊次高→低（时间线直接吃这个顺序）
    out.cases.sort_by(|a, b| {
        b.date
            .cmp(&a.date)
            .then(b.visit.cmp(&a.visit))
            .then(b.modified.cmp(&a.modified))
    });
    out.timeline = timeline(&out.cases)
        .into_iter()
        .map(|(patient, visits)| PatientTimeline { patient, visits })
        .collect();
    Ok(out)
}

/// 把 `case.json` 的内容填进 brief。缺字段一律保持默认值（见模块头「口径」）。
fn fill(b: &mut CaseBrief, v: &Value) {
    b.schema_version = i(v, "/schemaVersion");
    b.name = s(v, "/meta/name");
    b.gender = s(v, "/meta/gender");
    b.age = s(v, "/meta/age");
    b.visit = i(v, "/meta/visit").max(1);
    b.date = s(v, "/meta/date");
    b.doctor = s(v, "/meta/doctor");

    b.chief = s(v, "/chief/text");
    b.region = s(v, "/chief/region");
    b.side = s(v, "/chief/side");
    b.duration = s(v, "/chief/duration");

    b.mechanism = s(v, "/diff/mechanism");
    b.primary = s(v, "/diff/primary");
    b.secondary = arr(v, "/diff/secondary");
    b.layer = layer_text(v);
    // 旧版病性在 diff.natures；模板（七节）移到 diff.prop（病性）
    let mut natures = arr(v, "/diff/natures");
    if natures.is_empty() {
        natures = arr(v, "/diff/prop");
    }
    b.natures = natures;

    b.dx_tcm = s(v, "/dx/tcm");

    let pt_rows = v.pointer("/rx/points").and_then(Value::as_array);
    b.points = pt_rows
        .map(|a| {
            a.iter()
                .map(|p| s(p, "/name"))
                .filter(|n| !n.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    b.points_main = pt_rows
        .map(|a| {
            a.iter()
                .filter_map(|p| {
                    let n = s(p, "/name");
                    if n.is_empty() || s(p, "/role") != "主穴" {
                        None
                    } else {
                        Some(n)
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    b.points_aux = pt_rows
        .map(|a| {
            a.iter()
                .filter_map(|p| {
                    let n = s(p, "/name");
                    if n.is_empty() || s(p, "/role") == "主穴" {
                        None
                    } else {
                        Some(n)
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    b.n_points = b.points.len();
    b.combos = arr(v, "/rx/combos");

    b.vas_before = i(v, "/out/before");
    b.vas_after = i(v, "/out/after");
    b.n_findings = v
        .pointer("/exam/findings")
        .and_then(Value::as_array)
        .map(|a| a.len())
        .unwrap_or(0);
}

/// 按患者名分组，组内按日期 + 诊次升序（时间线形）。
///
/// 只做分组与排序，**不做任何补全**：没有姓名的一律进 `未命名` 组，
/// 日期为空串的排在组首（它们大概率是新建未填的草稿）。
///
/// **组顺序按「最近一次就诊日期」倒序**，而不是按患者姓氏：
/// 临床上找的是"上次看的那个病人"，按拼音/码位排等于让人在几十个名字里翻。
/// 并列时退回姓名码位序，保证结果稳定（同输入必同输出）。
pub fn timeline(cases: &[CaseBrief]) -> Vec<(String, Vec<CaseBrief>)> {
    let mut groups: std::collections::BTreeMap<String, Vec<CaseBrief>> = Default::default();
    for c in cases {
        let key = if c.name.trim().is_empty() {
            "未命名".to_string()
        } else {
            c.name.trim().to_string()
        };
        groups.entry(key).or_default().push(c.clone());
    }
    let mut out: Vec<(String, Vec<CaseBrief>)> = groups.into_iter().collect();
    for (_, v) in out.iter_mut() {
        v.sort_by(|a, b| a.date.cmp(&b.date).then(a.visit.cmp(&b.visit)));
    }
    let last = |v: &Vec<CaseBrief>| v.last().map(|c| c.date.clone()).unwrap_or_default();
    out.sort_by(|a, b| last(&b.1).cmp(&last(&a.1)).then(a.0.cmp(&b.0)));
    out
}

/// 单篇目录直接解析（CLI `case show <dir>` 用，不需要清单）。
pub fn read_brief(dir: &Path) -> Result<CaseBrief, String> {
    let case_path = dir.join(CASE_FILE);
    let raw = std::fs::read_to_string(&case_path)
        .map_err(|e| format!("读取 {} 失败: {e}", case_path.display()))?;
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let v: Value =
        serde_json::from_str(raw).map_err(|e| format!("{} 不是合法 JSON: {e}", case_path.display()))?;
    let mut b = CaseBrief {
        dir: dir.display().to_string(),
        has_body: dir.join(NOTE_BODY).is_file(),
        ..Default::default()
    };
    fill(&mut b, &v);
    b.title = dir
        .file_name()
        .map(|x| x.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(b)
}

/* ---------------------------------------------------------------- 单篇详情 */

/// 处方一行（比 `CaseBrief.points` 多带码/经/角色/方义）
#[derive(Debug, Clone, Default, Serialize)]
pub struct PointRow {
    pub name: String,
    pub code: String,
    pub mer: String,
    pub role: String,
    pub rationale: String,
}

/// 察经阳性反应一行
#[derive(Debug, Clone, Default, Serialize)]
pub struct FindingRow {
    pub point: String,
    pub mer: String,
    pub types: Vec<String>,
    pub note: String,
}

/// 单篇详情：brief + 处方逐条 + 察经逐条 + 几段长文本。
///
/// 存在理由：`CaseBrief` 是**索引**（筛选要的十几个字段），`case show` 要的是**一张完整病历**。
/// 两者共用同一套 pointer 取值口径，但不要互相塞字段 —— 索引里装方义，筛一篇就得多传一篇的正文。
#[derive(Debug, Clone, Default, Serialize)]
pub struct CaseDetail {
    pub brief: CaseBrief,
    pub principle: String,
    pub mechanism: String,
    pub dx_west: String,
    pub layer: String,
    pub points: Vec<PointRow>,
    pub findings: Vec<FindingRow>,
    pub combos: Vec<String>,
}

/// 读单篇详情。语义同 [`read_brief`]：`case.json` 缺失/坏掉都返回 `Err`（CLI 要显式报错）。
pub fn read_detail(dir: &Path) -> Result<CaseDetail, String> {
    let case_path = dir.join(CASE_FILE);
    let raw = std::fs::read_to_string(&case_path)
        .map_err(|e| format!("读取 {} 失败: {e}", case_path.display()))?;
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let v: Value =
        serde_json::from_str(raw).map_err(|e| format!("{} 不是合法 JSON: {e}", case_path.display()))?;

    let mut brief = CaseBrief {
        dir: dir.display().to_string(),
        has_body: dir.join(NOTE_BODY).is_file(),
        ..Default::default()
    };
    fill(&mut brief, &v);
    brief.title = dir
        .file_name()
        .map(|x| x.to_string_lossy().into_owned())
        .unwrap_or_default();

    let points = v
        .pointer("/rx/points")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|p| p.is_object())
                .map(|p| PointRow {
                    name: s(p, "/name"),
                    code: s(p, "/code"),
                    mer: s(p, "/mer"),
                    role: s(p, "/role"),
                    // 模板里处方行没有逐穴方义：把左右（双/左/右…）放进 rationale 位便于 CLI 显示
                    rationale: {
                        let r = s(p, "/rationale");
                        if r.is_empty() {
                            s(p, "/side")
                        } else {
                            r
                        }
                    },
                })
                .filter(|p| !p.name.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let findings = v
        .pointer("/exam/findings")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|f| f.is_object())
                .map(|f| {
                    // 模板 finding：{act, mer, side, tags, note, points:[{name,sign}], linked}
                    // 旧 finding：{point, mer, types, note}
                    let mut point = s(f, "/point");
                    if point.is_empty() {
                        let pts = f
                            .pointer("/points")
                            .and_then(Value::as_array)
                            .map(|ps| {
                                ps.iter()
                                    .map(|p| s(p, "/name"))
                                    .filter(|n| !n.is_empty())
                                    .collect::<Vec<_>>()
                                    .join("、")
                            })
                            .unwrap_or_default();
                        point = if pts.is_empty() { s(f, "/act") } else { pts };
                    }
                    let mut types = arr(f, "/types");
                    if types.is_empty() {
                        types = arr(f, "/tags");
                    }
                    FindingRow {
                        point,
                        mer: s(f, "/mer"),
                        types,
                        note: s(f, "/note"),
                    }
                })
                .filter(|f| !f.point.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let principle = {
        let x = s(&v, "/sel/principle");
        if x.is_empty() {
            s(&v, "/tx/principle")
        } else {
            x
        }
    };

    Ok(CaseDetail {
        principle,
        mechanism: s(&v, "/diff/mechanism"),
        dx_west: s(&v, "/dx/west"),
        layer: layer_text(&v),
        combos: arr(&v, "/rx/combos"),
        points,
        findings,
        brief,
    })
}

/// 按 guid 找目录（CLI `case show <guid>`）。清单里没有就 `None`。
pub fn dir_of_guid(library_dir: &Path, guid: &str) -> Option<PathBuf> {
    let inner = guid.trim().trim_matches(['{', '}']);
    let conn = crate::library::open_manifest_ro(library_dir).ok()?;
    let rel: String = conn
        .query_row(
            "SELECT exported_path FROM note WHERE guid = ?1",
            rusqlite::params![inner],
            |r| r.get(0),
        )
        .ok()?;
    if crate::library::is_unsafe_rel_path(&rel) {
        return None;
    }
    Some(library_dir.join(rel))
}

/* ---------------------------------------------------------------- 路径 */

/// 病例根目录的绝对路径（CLI 打印用）
pub fn root_dir(library_dir: &Path, root: Option<&str>) -> PathBuf {
    library_dir.join(root.unwrap_or(CASES_ROOT).trim_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wiz-caseindex-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn add_note(conn: &rusqlite::Connection, guid: &str, title: &str, exported: &str) {
        manifest::upsert_note(
            conn,
            &manifest::ManifestNote {
                guid: guid.into(),
                title: title.into(),
                location: format!("/{}/", exported.rsplit_once('/').map(|x| x.0).unwrap_or("")),
                created: "c".into(),
                data_modified: "2026-11-13 10:00:00".into(),
                url: None,
                doc_type: None,
                has_attachment: false,
                package_size: 1,
                exported_path: exported.into(),
                exported_size: 2,
                exported_md5: "x".into(),
                export_mode: "md".into(),
                exported_at: "t".into(),
                origin: manifest::ORIGIN_WIZNOTE.into(),
                content_format: manifest::FORMAT_MARKDOWN.into(),
            },
        )
        .unwrap();
    }

    /// 落一篇病例：目录 + note.md + case.json
    fn write_case(
        lib: &Path,
        rel: &str,
        case: &str,
        body: Option<&str>,
    ) -> PathBuf {
        let dir = lib.join(rel);
        std::fs::create_dir_all(&dir).unwrap();
        if let Some(b) = body {
            std::fs::write(dir.join(NOTE_BODY), b).unwrap();
        }
        std::fs::write(dir.join(CASE_FILE), case).unwrap();
        dir
    }

    const OK_CASE: &str = r#"{
      "schemaVersion": 1,
      "meta": {"name":"王秀兰","gender":"女","age":"52","date":"2026-11-13","visit":1,"doctor":"张"},
      "chief": {"text":"右侧颞部搏动性头痛2年","region":"颞部","side":"右","duration":"2年"},
      "exam": {"findings":[{"point":"风池","mer":"GB","types":["压痛"],"note":""},
                            {"point":"阳陵泉","mer":"GB","types":["结节"],"note":""}]},
      "diff": {"primary":"GB","secondary":["LR"],"layer":"经脉","natures":["气滞"]},
      "dx": {"tcm":"少阳头痛","west":""},
      "rx": {"points":[{"name":"风池","code":"GB20","mer":"GB","role":"主穴","rationale":""},
                        {"name":"阳陵泉","code":"GB34","mer":"GB","role":"配穴","rationale":""}],
             "combos":["上下·八脉交会"]},
      "out": {"before":6,"after":2}
    }"#;

    #[test]
    fn test_scan_fills_brief_and_skips_non_cases() {
        let d = temp_dir("scan");
        let conn = manifest::open_and_migrate(&d).unwrap();
        add_note(&conn, "g1", "王秀兰 · 第1诊", "针灸病例/王秀兰/王秀兰 · 第1诊");
        add_note(&conn, "g2", "普通笔记", "其他/普通笔记");
        add_note(&conn, "g3", "只有笔记没有 case", "针灸病例/李四/第1诊");
        drop(conn);

        write_case(&d, "针灸病例/王秀兰/王秀兰 · 第1诊", OK_CASE, Some("# 正文\n"));
        write_case(&d, "其他/普通笔记", "{}", Some("# x\n"));
        // g3：目录 + note.md，但没有 case.json
        std::fs::create_dir_all(d.join("针灸病例/李四/第1诊")).unwrap();
        std::fs::write(d.join("针灸病例/李四/第1诊/note.md"), b"# y\n").unwrap();

        let r = scan(&d, None).unwrap();
        assert_eq!(r.cases.len(), 1, "只有带 case.json 的才算病例");
        let c = &r.cases[0];
        assert_eq!(c.guid, "g1");
        assert_eq!(c.name, "王秀兰");
        assert_eq!(c.visit, 1);
        assert_eq!(c.date, "2026-11-13");
        assert_eq!(c.primary, "GB");
        assert_eq!(c.secondary, vec!["LR".to_string()]);
        assert_eq!(c.points, vec!["风池".to_string(), "阳陵泉".to_string()], "处方保序");
        assert_eq!(c.n_points, 2);
        assert_eq!(c.vas_before, 6);
        assert_eq!(c.vas_after, 2);
        assert_eq!(c.n_findings, 2);
        assert!(c.has_body);
        assert!(c.problem.is_none());
        assert!(r.issues.iter().any(|i| i.kind == "case-json-missing" && i.guid == "g3"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn test_scan_bad_json_keeps_row_and_reports_issue() {
        let d = temp_dir("badjson");
        let conn = manifest::open_and_migrate(&d).unwrap();
        add_note(&conn, "g1", "坏病例", "针灸病例/甲/坏病例");
        drop(conn);
        write_case(&d, "针灸病例/甲/坏病例", "{ 这不是 JSON", Some("# x\n"));

        let r = scan(&d, None).unwrap();
        assert_eq!(r.cases.len(), 1, "坏数据也要出现在列表里（要让人看见）");
        assert!(r.cases[0].problem.is_some());
        assert_eq!(r.cases[0].name, "", "解析失败 ⇒ 字段全默认");
        assert!(r.issues.iter().any(|i| i.kind == "case-json-invalid"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn test_scan_tolerates_dirty_types() {
        let d = temp_dir("dirty");
        let conn = manifest::open_and_migrate(&d).unwrap();
        add_note(&conn, "g1", "脏数据", "针灸病例/甲/脏");
        drop(conn);
        // age 是数字、visit 是字符串、points 里有 null 与非对象
        write_case(
            &d,
            "针灸病例/甲/脏",
            r#"{"meta":{"name":"甲","age":52,"visit":"3"},"rx":{"points":[{"name":"合谷"},null,{"code":"x"},{"name":"内关"}]}}"#,
            Some("# x\n"),
        );
        let r = scan(&d, None).unwrap();
        let c = &r.cases[0];
        assert_eq!(c.age, "52", "数字型 age 归一为字符串");
        assert_eq!(c.visit, 3, "字符串型 visit 归一为整数");
        assert_eq!(c.points, vec!["合谷".to_string(), "内关".to_string()], "脏元素跳过，不整体失败");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn test_scan_missing_note_md_reports_issue() {
        let d = temp_dir("nobody");
        let conn = manifest::open_and_migrate(&d).unwrap();
        add_note(&conn, "g1", "只有 case", "针灸病例/甲/只有case");
        drop(conn);
        write_case(&d, "针灸病例/甲/只有case", OK_CASE, None);
        let r = scan(&d, None).unwrap();
        assert_eq!(r.cases.len(), 1);
        assert!(!r.cases[0].has_body);
        assert!(r.issues.iter().any(|i| i.kind == "note-md-missing"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// 排序：日期新→旧，同日诊次高→低
    #[test]
    fn test_scan_sort_order() {
        let d = temp_dir("sort");
        let conn = manifest::open_and_migrate(&d).unwrap();
        add_note(&conn, "g1", "a", "针灸病例/甲/a");
        add_note(&conn, "g2", "b", "针灸病例/甲/b");
        add_note(&conn, "g3", "c", "针灸病例/甲/c");
        drop(conn);
        write_case(&d, "针灸病例/甲/a", r#"{"meta":{"name":"甲","date":"2026-11-01","visit":2}}"#, Some("# a\n"));
        write_case(&d, "针灸病例/甲/b", r#"{"meta":{"name":"甲","date":"2026-11-13","visit":1}}"#, Some("# b\n"));
        write_case(&d, "针灸病例/甲/c", r#"{"meta":{"name":"甲","date":"2026-11-01","visit":5}}"#, Some("# c\n"));
        let r = scan(&d, None).unwrap();
        let order: Vec<&str> = r.cases.iter().map(|c| c.guid.as_str()).collect();
        assert_eq!(order, vec!["g2", "g3", "g1"], "11-13 在前；同日 5 诊在 2 诊前");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn test_timeline_groups_and_orders_ascending() {
        let d = temp_dir("timeline");
        let conn = manifest::open_and_migrate(&d).unwrap();
        add_note(&conn, "g1", "a", "针灸病例/甲/a");
        add_note(&conn, "g2", "b", "针灸病例/甲/b");
        add_note(&conn, "g3", "c", "针灸病例/乙/c");
        drop(conn);
        write_case(&d, "针灸病例/甲/a", r#"{"meta":{"name":"甲","date":"2026-11-10","visit":2}}"#, Some("# a\n"));
        write_case(&d, "针灸病例/甲/b", r#"{"meta":{"name":"甲","date":"2026-11-01","visit":1}}"#, Some("# b\n"));
        write_case(&d, "针灸病例/乙/c", r#"{"meta":{"name":"乙","date":"2026-11-05","visit":1}}"#, Some("# c\n"));
        let r = scan(&d, None).unwrap();
        let tl = timeline(&r.cases);
        assert_eq!(tl.len(), 2);
        let (who, list) = &tl[0];
        assert_eq!(who, "甲");
        assert_eq!(list.iter().map(|c| c.date.as_str()).collect::<Vec<_>>(), vec!["2026-11-01", "2026-11-10"], "组内升序");
        // scan 自带的 timeline 必须与独立调用一致（前端/CLI 都吃 scan 那份，不许两套规则）
        assert_eq!(r.timeline.len(), tl.len());
        assert_eq!(r.timeline[0].patient, "甲");
        assert_eq!(
            r.timeline[0].visits.iter().map(|c| c.guid.as_str()).collect::<Vec<_>>(),
            list.iter().map(|c| c.guid.as_str()).collect::<Vec<_>>()
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// `read_detail`：处方/察经逐条取出，且与 brief 同源（不重复解析出两套结果）
    #[test]
    fn test_read_detail_points_and_findings() {
        let d = temp_dir("detail");
        let dir = write_case(&d, "针灸病例/甲/一诊", OK_CASE, Some("# x\n"));
        let det = read_detail(&dir).unwrap();
        assert_eq!(det.brief.name, "王秀兰");
        assert_eq!(det.points.len(), 2);
        assert_eq!(det.points[0].name, "风池");
        assert_eq!(det.points[0].code, "GB20");
        assert_eq!(det.points[0].role, "主穴");
        assert_eq!(det.points[1].name, "阳陵泉");
        assert_eq!(det.findings.len(), 2);
        assert_eq!(det.findings[0].types, vec!["压痛".to_string()]);
        assert_eq!(det.combos, vec!["上下·八脉交会".to_string()]);
        assert_eq!(det.brief.points, vec!["风池".to_string(), "阳陵泉".to_string()], "brief 与 detail 的处方必须一致");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// `case.json` 不存在时 `read_detail` / `read_brief` 都必须报错（CLI 要显式失败，不能静默空）
    #[test]
    fn test_read_detail_missing_is_error() {
        let d = temp_dir("detail-missing");
        let dir = d.join("空目录");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(read_brief(&dir).is_err());
        assert!(read_detail(&dir).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// guid → 目录：命中返回、不存在返回 None、非法 guid 不panic
    #[test]
    fn test_dir_of_guid() {
        let d = temp_dir("guid");
        let conn = manifest::open_and_migrate(&d).unwrap();
        add_note(&conn, "g1", "a", "针灸病例/甲/a");
        drop(conn);
        std::fs::create_dir_all(d.join("针灸病例/甲/a")).unwrap();
        assert_eq!(
            dir_of_guid(&d, "g1").unwrap(),
            d.join("针灸病例/甲/a"),
            "花括号形态也要能命中"
        );
        assert_eq!(dir_of_guid(&d, "{g1}").unwrap(), d.join("针灸病例/甲/a"));
        assert!(dir_of_guid(&d, "不存在").is_none());
        assert!(dir_of_guid(&d, "../..").is_none());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// 清单里的路径越出库根 ⇒ 跳过，绝不跟着走出去
    #[test]
    fn test_scan_rejects_unsafe_path() {
        let d = temp_dir("unsafe");
        let conn = manifest::open_and_migrate(&d).unwrap();
        add_note(&conn, "g1", "越界", "针灸病例/../../etc");
        drop(conn);
        let r = scan(&d, None).unwrap();
        assert!(r.cases.is_empty());
        assert!(r.issues.iter().any(|i| i.kind == "unsafe-path"));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
