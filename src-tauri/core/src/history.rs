//! 版本记录（`docs/云存储同步设计2.md` §5.4 / §8.3 / §8.5）
//!
//! 不可变快照已经天然保留了历史字节，缺的只是「某个历史时刻，这篇的文件表长什么样」。
//! 版本记录补上这件事：清单 `PUT` **成功之后** best-effort 追加一条
//! `native/notes/{GUID}/versions/{rev:010d}-{digest}.json`。
//!
//! 纪律（I9）：
//! - **不进清单、不进判据**：写入失败/缺失只影响历史展示，绝不影响提交、同步与正确性；
//! - **只有内容提交产生版本**（摘要变化），仅改名/移动/元信息提交不写；
//! - 本地不缓存历史列表；查看/恢复才 `LIST` / `GET`。

use crate::config::SyncSettings;
use crate::manifest::{self, NoteFile};
use crate::store::ObjectStore;

/// 版本记录 JSON 的 schema（记录格式自身的版本，与清单 schema 无关）
pub const HISTORY_SCHEMA: u32 = 1;
/// 单条版本记录的字节上限（超过的篇不写历史，§5.4）
pub const MAX_VERSION_BYTES: usize = 1024 * 1024;

// ---- 云端保留策略的默认值（**方案 C**，2026-11-08）----
//
// 快照对象不可变 ⇒ 每次内容提交新建一个 `s{摘要}/` 目录，只有 `cloud_gc` 会删旧目录。
// 原默认（历史 90 天 / 单篇 200 版 / 孤儿 30 天）在"编辑量不大"的业务下等于**永久堆积**：
// 一篇改 10 次就有 10 个目录，且 `cloud_gc` 过去只有手动入口。
//
// 收紧为 7 天 / 5 版 / 孤儿 7 天（实际窗口 ≈ 14 天）后，每篇常态只剩 1~2 个目录；
// **安全性不变**：当前内容由清单 `live_now` 保护、冲突副本落在 `_conflicts/`、
// 不可变对象本身不参与任何判据 —— 变的只是"旧版本留在云端多久"。
//
// 这些常量只是**默认值**：真正的取值来自 `SyncSettings`（设置页 / settings.json 可改）。

/// 默认历史保留期（天）；0 = 关闭历史（不写版本记录）
pub const DEFAULT_HISTORY_DAYS: u64 = 7;

/// 默认单篇版本数上限（与 [`DEFAULT_HISTORY_DAYS`] 取交集）
pub const DEFAULT_HISTORY_MAX_PER_NOTE: usize = 5;

/// 默认无引用对象保留期（天）：版本记录删除后，旧快照对象再等这么多天才删。
/// 只需覆盖"已上传但清单还没提交"的在途窗口 ⇒ 按天计已非常宽裕。
pub const DEFAULT_ORPHAN_DAYS: u64 = 7;

/// 启动侧自动 GC 的默认最小间隔（小时）
pub const DEFAULT_GC_INTERVAL_HOURS: u64 = 24;

pub const ERR_HISTORY_WRITE_FAILED: &str = "HISTORY_WRITE_FAILED";
pub const ERR_HISTORY_PARSE_ERROR: &str = "HISTORY_PARSE_ERROR";
pub const ERR_HISTORY_NOT_FOUND: &str = "HISTORY_NOT_FOUND";

/// 一条版本记录（§5.4）
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct VersionRecord {
    pub schema: u32,
    pub guid: String,
    /// 提交时清单的 `meta.revision`（全局单调，零填充后字典序 = 时间序）
    pub manifest_revision: u64,
    /// 目录摘要（= 快照 id）
    pub digest: String,
    /// 提交时的笔记目录路径（仅展示；恢复落点仍是**当前** `exported_path`）
    pub exported_path: String,
    /// 仅用于展示，不参与排序或保留判定
    pub committed_at: String,
    /// **提交后回填**的文件表（snapshot 可能横跨多个 `s{...}` 目录）
    pub files: Vec<NoteFile>,
}

/// 版本记录的云端相对键：`native/notes/{GUID}/versions/{rev:010d}-{digest}.json`
pub fn version_rel_key(guid: &str, rev: u64, digest: &str) -> String {
    format!(
        "native/notes/{}/versions/{:010}-{}.json",
        braced(guid),
        rev,
        digest
    )
}

/// 某篇的版本记录前缀（相对键）
pub fn versions_rel_prefix(guid: &str) -> String {
    format!("native/notes/{}/versions/", braced(guid))
}

/// 某篇的**快照**对象前缀（相对键）
pub fn note_prefix_rel(guid: &str) -> String {
    format!("native/notes/{}/", braced(guid))
}

/// GUID 的花括号形态（云端对象键形态，与 `sync.rs` 同口径）
pub fn braced(guid: &str) -> String {
    let inner = guid.trim().trim_matches(['{', '}']);
    format!("{{{inner}}}")
}

/// 由提交后的文件表构造版本记录（构造即校验，§5.4）
pub fn record_of(
    guid: &str,
    manifest_revision: u64,
    exported_path: &str,
    files: &[NoteFile],
) -> Result<VersionRecord, String> {
    manifest::validate_note_files(files)?;
    let rec = VersionRecord {
        schema: HISTORY_SCHEMA,
        guid: braced(guid),
        manifest_revision,
        digest: manifest::note_digest(files),
        exported_path: manifest::nfc(exported_path),
        committed_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        files: files.to_vec(),
    };
    Ok(rec)
}

/// 序列化（超过 1 MiB → 不写历史并告警，不影响提交）
pub fn encode(rec: &VersionRecord) -> Result<Vec<u8>, String> {
    let bytes = serde_json::to_vec(rec).map_err(|e| e.to_string())?;
    if bytes.len() > MAX_VERSION_BYTES {
        return Err(format!(
            "{ERR_HISTORY_WRITE_FAILED}: 版本记录 {} B 超过上限 {MAX_VERSION_BYTES} B（本篇跳过历史）",
            bytes.len()
        ));
    }
    Ok(bytes)
}

/// 解析并**自校验**（§5.4 / §14 第 12 条）：
/// 大小上限 → schema → guid → 文件表白名单 → 由 `files` 重算摘要 == `digest`。
pub fn parse_and_validate(bytes: &[u8], expect_guid: &str) -> Result<VersionRecord, String> {
    if bytes.len() > MAX_VERSION_BYTES {
        return Err(format!(
            "{ERR_HISTORY_PARSE_ERROR}: 记录超过 {MAX_VERSION_BYTES} B"
        ));
    }
    let rec: VersionRecord = serde_json::from_slice(bytes)
        .map_err(|e| format!("{ERR_HISTORY_PARSE_ERROR}: JSON 解析失败: {e}"))?;
    if rec.schema != HISTORY_SCHEMA {
        return Err(format!(
            "{ERR_HISTORY_PARSE_ERROR}: 未知 schema {}（期望 {HISTORY_SCHEMA}）",
            rec.schema
        ));
    }
    if rec.guid.trim_matches(['{', '}']) != expect_guid.trim_matches(['{', '}']) {
        return Err(format!(
            "{ERR_HISTORY_PARSE_ERROR}: guid 不符（记录 {} / 请求 {}）",
            rec.guid, expect_guid
        ));
    }
    manifest::validate_note_files(&rec.files)
        .map_err(|e| format!("{ERR_HISTORY_PARSE_ERROR}: {e}"))?;
    let digest = manifest::note_digest(&rec.files);
    if digest != rec.digest {
        return Err(format!(
            "{ERR_HISTORY_PARSE_ERROR}: 摘要不符（记录 {} / 重算 {}）",
            rec.digest, digest
        ));
    }
    Ok(rec)
}

/// 写入一条版本记录（**清单 PUT 成功之后**调用；失败只记 `HISTORY_WRITE_FAILED`）
pub async fn write_version(
    store: &dyn ObjectStore,
    cfg: &SyncSettings,
    rec: &VersionRecord,
) -> Result<(), String> {
    let body = encode(rec)?;
    let key = cfg.cloud_key(&version_rel_key(&rec.guid, rec.manifest_revision, &rec.digest));
    let meta = [
        ("revision".to_string(), rec.manifest_revision.to_string()),
        ("digest".to_string(), rec.digest.clone()),
        ("guid".to_string(), braced(&rec.guid)),
    ];
    store
        .put_bytes(&key, &body, &meta)
        .await
        .map_err(|e| format!("{ERR_HISTORY_WRITE_FAILED}: {e}"))?;
    Ok(())
}

/// 一条历史摘要（列表用；不下载记录正文）
#[derive(Debug, Clone, serde::Serialize)]
pub struct VersionSummary {
    pub revision: u64,
    pub digest: String,
    pub key: String,
    /// 服务端 `LastModified`（RFC2822）
    pub last_modified: Option<String>,
    pub bytes: u64,
}

/// 列出某篇的版本（按提交号倒序；`limit` 截断）
pub async fn list_versions(
    store: &dyn ObjectStore,
    cfg: &SyncSettings,
    guid: &str,
    limit: Option<usize>,
) -> Result<Vec<VersionSummary>, String> {
    let prefix = cfg.cloud_key(&versions_rel_prefix(guid));
    let entries = store.list_objects(&prefix).await?;
    let mut out = Vec::new();
    for e in entries {
        let name = e.key.rsplit('/').next().unwrap_or("");
        let Some(stem) = name.strip_suffix(".json") else {
            continue;
        };
        let Some((rev_s, digest)) = stem.split_once('-') else {
            continue;
        };
        let Ok(revision) = rev_s.parse::<u64>() else {
            continue;
        };
        out.push(VersionSummary {
            revision,
            digest: digest.to_string(),
            key: e.key,
            last_modified: e.last_modified,
            bytes: e.size,
        });
    }
    out.sort_by(|a, b| b.revision.cmp(&a.revision));
    if let Some(n) = limit {
        out.truncate(n);
    }
    Ok(out)
}

/// 读取并校验一条版本记录（`HISTORY_NOT_FOUND` / `HISTORY_PARSE_ERROR`）
pub async fn read_version(
    store: &dyn ObjectStore,
    cfg: &SyncSettings,
    guid: &str,
    revision: u64,
    digest: &str,
) -> Result<VersionRecord, String> {
    let key = cfg.cloud_key(&version_rel_key(guid, revision, digest));
    let bytes = match store.head(&key).await? {
        Some(_) => store.get(&key).await?,
        None => {
            return Err(format!(
                "{ERR_HISTORY_NOT_FOUND}: 提交 {revision}（{digest}）不存在或已过保留期"
            ))
        }
    };
    parse_and_validate(&bytes, guid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> Vec<NoteFile> {
        vec![
            NoteFile::new("note.md", 5, "aa11"),
            NoteFile::new("index_files/a.png", 2, "bb22"),
        ]
    }

    #[test]
    fn test_record_key_and_digest_deterministic() {
        let f = files();
        let r1 = record_of("11111111-2222-3333-4444-555555555555", 12345, "a/b", &f).unwrap();
        let r2 = record_of("11111111-2222-3333-4444-555555555555", 12345, "a/b", &f).unwrap();
        assert_eq!(r1.digest, r2.digest);
        assert_eq!(r1.digest, manifest::note_digest(&f));
        assert_eq!(
            version_rel_key(&r1.guid, 12345, &r1.digest),
            format!("native/notes/{{11111111-2222-3333-4444-555555555555}}/versions/0000012345-{}.json", r1.digest)
        );
    }

    #[test]
    fn test_parse_rejects_tampered_digest_and_bad_paths() {
        let f = files();
        let rec = record_of("g-1", 1, "x", &f).unwrap();
        let bytes = encode(&rec).unwrap();
        assert!(parse_and_validate(&bytes, "g-1").is_ok());

        // 摘要不符
        let mut bad = rec.clone();
        bad.digest = "deadbeef".into();
        let bytes = encode(&bad).unwrap();
        assert!(parse_and_validate(&bytes, "g-1").unwrap_err().contains(ERR_HISTORY_PARSE_ERROR));

        // 路径穿越
        let mut bad = rec.clone();
        bad.files[0].rel_path = "../note.md".into();
        let bytes = serde_json::to_vec(&bad).unwrap();
        assert!(parse_and_validate(&bytes, "g-1").unwrap_err().contains(ERR_HISTORY_PARSE_ERROR));

        // guid 不符
        assert!(parse_and_validate(&encode(&rec).unwrap(), "other").is_err());
    }

    #[tokio::test]
    async fn test_write_and_list_versions() {
        use crate::store::MemStore;
        let store = MemStore::new();
        let cfg = SyncSettings::default();
        let guid = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let f = files();
        for rev in [1u64, 2] {
            let rec = record_of(guid, rev, "a/b", &f).unwrap();
            write_version(&store, &cfg, &rec).await.unwrap();
        }
        let list = list_versions(&store, &cfg, guid, None).await.unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].revision, 2, "按提交号倒序");
        let rec = read_version(&store, &cfg, guid, 1, &list[1].digest)
            .await
            .unwrap();
        assert_eq!(rec.files, f);
        assert!(read_version(&store, &cfg, guid, 99, &list[0].digest)
            .await
            .unwrap_err()
            .contains(ERR_HISTORY_NOT_FOUND));
    }
}
