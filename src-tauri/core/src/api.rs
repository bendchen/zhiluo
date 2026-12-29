//! wiz-core::api —— 平台无关的门面（定稿 §4.1 / S3 待办）
//!
//! 桌面 `commands.rs` 的命令体逻辑在这里以 **JSON in / JSON out** 的形式重新暴露，
//! 供鸿蒙 NAPI 桥转发。判据（闩 / 水位 / MD5 / 冲突）**一律不在此重写**，
//! 全部调用 `sync` / `manifest` / `search` / `zipserve` 等既有模块。
//!
//! 边界：
//! - **写路径（2026-12-02 A2 翻案）**：`save_note_source` / `create_note` / `delete_note` /
//!   `rename_and_move_note` / `save_case_data` / `add_note_image_data` 已开放 —— 判断全部
//!   落在 `library`（写三律/锁/清单事务/索引增量），本模块仍只做 JSON in / JSON out。
//!   旧引擎上行 `sync_up` 依旧不进表（手机只走对象存储引擎）。
//! - 角色自 V3.11 起为 `writer`：上行走 `obj_sync`（A→fold→B→相位 C），与桌面同一引擎。
//! - 进度用进程内 `Mutex` 快照 + 轮询（`sync_progress`），不做 NAPI 回调。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use serde_json::{json, Value};

use crate::{
    config, credential, library, manifest,
    objstore::service as objsvc,
    search,
    store::{ObjectStore, S3Store},
    sync,
    zipserve::{self, NotePathResolver},
};

// ---------------------------------------------------------------- 运行时与进度

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

fn runtime() -> &'static tokio::runtime::Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime 创建失败")
    })
}

#[derive(Debug, Clone, Serialize)]
struct ProgressState {
    phase: String,
    done: usize,
    total: usize,
    running: bool,
    last_error: String,
}

impl Default for ProgressState {
    fn default() -> Self {
        Self {
            phase: "idle".into(),
            done: 0,
            total: 0,
            running: false,
            last_error: String::new(),
        }
    }
}

static PROGRESS: OnceLock<Mutex<ProgressState>> = OnceLock::new();

fn progress_state() -> &'static Mutex<ProgressState> {
    PROGRESS.get_or_init(|| Mutex::new(ProgressState::default()))
}

fn progress_begin() {
    let mut p = progress_state().lock().unwrap_or_else(|e| e.into_inner());
    *p = ProgressState {
        running: true,
        phase: "manifest".into(),
        ..ProgressState::default()
    };
}

fn progress_fn() -> sync::ProgressFn {
    Arc::new(|phase, done, total| {
        let mut p = progress_state().lock().unwrap_or_else(|e| e.into_inner());
        p.phase = phase.to_string();
        p.done = done;
        p.total = total;
        p.running = true;
    })
}

fn progress_finish(err: Option<&str>) {
    let mut p = progress_state().lock().unwrap_or_else(|e| e.into_inner());
    p.running = false;
    p.phase = if err.is_some() { "error" } else { "done" }.into();
    p.last_error = err.unwrap_or("").to_string();
}

/// 单篇补齐的后台任务状态。NAPI 调用发生在 UI 线程，网络请求一律不在那里等：
/// `note_fetch` 只负责点火，结果由 `note_fetch_status` 轮询。
#[derive(Debug, Clone, Serialize)]
struct FetchState {
    running: bool,
    guid: String,
    done: bool,
    ok: bool,
    message: String,
}

impl Default for FetchState {
    fn default() -> Self {
        Self {
            running: false,
            guid: String::new(),
            done: false,
            ok: false,
            message: String::new(),
        }
    }
}

static FETCH: OnceLock<Mutex<FetchState>> = OnceLock::new();

fn fetch_state() -> &'static Mutex<FetchState> {
    FETCH.get_or_init(|| Mutex::new(FetchState::default()))
}

/// 新引擎按需补齐的进度快照（只点火 + 轮询，绝不在 UI 线程等网络）。
#[derive(Debug, Clone, Serialize)]
struct ObjFetchState {
    running: bool,
    total: usize,
    done: usize,
    current_guid: String,
    bytes: u64,
    ok: bool,
    message: String,
}

impl Default for ObjFetchState {
    fn default() -> Self {
        Self {
            running: false,
            total: 0,
            done: 0,
            current_guid: String::new(),
            bytes: 0,
            ok: false,
            message: String::new(),
        }
    }
}

static OBJ_FETCH: OnceLock<Mutex<ObjFetchState>> = OnceLock::new();

fn obj_fetch_state() -> &'static Mutex<ObjFetchState> {
    OBJ_FETCH.get_or_init(|| Mutex::new(ObjFetchState::default()))
}

// ---------------------------------------------------------------- 参数与路径助手

fn arg_str<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for k in keys {
        if let Some(v) = args.get(*k).and_then(|x| x.as_str()) {
            return Some(v);
        }
    }
    None
}

fn arg_bool(args: &Value, keys: &[&str]) -> Option<bool> {
    for k in keys {
        if let Some(v) = args.get(*k).and_then(|x| x.as_bool()) {
            return Some(v);
        }
    }
    None
}

/// 库根：`settings.library_dir`。`init` 必须已经写过；没写时按 R2 约定回落 filesDir/wizlib。
fn library_root() -> Result<PathBuf, String> {
    let s = config::load_settings();
    if let Some(d) = s.library_dir.filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(d));
    }
    let home = config::wiz_home();
    let parent = home.parent().ok_or("INIT_NO_FILESDIR: 无法确定沙箱根")?;
    Ok(parent.join("wizlib"))
}

fn index_db() -> Result<PathBuf, String> {
    Ok(config::index_file_for_library(&library_root()?))
}

fn open_index() -> Result<Connection, String> {
    let db = index_db()?;
    if !db.exists() {
        return Err("INDEX_NOT_READY: 派生索引尚未构建，请先同步清单".into());
    }
    Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("INDEX_OPEN_FAILED: {e}"))
}

fn zip_service() -> Result<zipserve::ZipService, String> {
    let resolver = library::LibraryResolver::new(library_root()?)?;
    Ok(zipserve::ZipService::with_resolver(Arc::new(resolver)))
}

/// 取云端对象存储：凭据缺失时保留原始错误码，UI 的中文文案表据此指回 AK/SK。
fn cloud_store() -> Result<(config::SyncSettings, S3Store), String> {
    let s = config::load_settings();
    let cfg = s.sync;
    if !cfg.enabled {
        return Err("SYNC_CONFIG_INVALID: 云同步未启用".into());
    }
    let secret = credential::read_secret(&cfg.credential_user)?;
    let store = sync::s3_store_of(&cfg, &secret)?;
    Ok((cfg, store))
}

fn json_of<T: Serialize>(v: &T) -> Result<Value, String> {
    serde_json::to_value(v).map_err(|e| format!("SERIALIZE: {e}"))
}

// ---------------------------------------------------------------- 配置与探测

fn do_sync_config_set(args: &Value) -> Result<Value, String> {
    let mut s = config::load_settings();
    let lib_dir = s.library_dir.clone();
    let src_dir = s.source_dir.clone();
    let c = &mut s.sync;
    if let Some(v) = arg_str(args, &["endpoint"]) { c.endpoint = v.trim_end_matches('/').to_string(); }
    if let Some(v) = arg_str(args, &["bucket"]) { c.bucket = v.to_string(); }
    if let Some(v) = arg_str(args, &["prefix"]) { c.prefix = v.trim_matches('/').to_string(); }
    if let Some(v) = arg_str(args, &["region"]) { c.region = v.to_string(); }
    if let Some(v) = arg_str(args, &["accessKeyId", "access_key_id", "ak"]) { c.access_key_id = v.to_string(); }
    if let Some(v) = arg_bool(args, &["pathStyle", "path_style"]) { c.path_style = v; }
    if let Some(v) = arg_str(args, &["downloadPolicy", "download_policy"]) {
        c.download_policy = config::canonical_policy(v).to_string();
    }
    // A4「使用流量下载」是 UI 侧开关，真正放行由 ArkTS 判断网络；这里只记策略变化。
    c.role = config::ROLE_READER.to_string(); // 强制只读，绝不接受前端传参
    c.enabled = true;
    c.auto_check_on_start = true;

    let user = credential::credential_user(&c.endpoint, &c.bucket, &c.prefix);
    let first_time = c.credential_user.is_empty();
    let name_changed = c.credential_user != user;
    if let Some(sk) = arg_str(args, &["secretKey", "secret_key", "sk"]).filter(|x| !x.is_empty()) {
        credential::store_secret(&user, sk)?;
        c.credential_user = user;
    } else if name_changed {
        c.credential_user = user;
        // 首次配置就缺 SK 是「没填完」，不是「凭据失效」（真机 P2 实测口径修正）。
        return Err(if first_time {
            "SYNC_CONFIG_INVALID: 请先填写密钥 SK（只读密钥即可）"
        } else {
            "SYNC_NO_CREDENTIAL: 配置已变更，请重新填写密钥"
        }
        .into());
    }
    config::validate_sync(c, lib_dir.as_deref(), src_dir.as_deref())?;
    // 先构造返回值让 `c`（&mut s.sync）的借用结束，再整体保存 settings。
    let out = json!({
        "initialized": c.initialized,
        "role": c.role,
        "download_policy": c.download_policy,
        "credential_user": c.credential_user,
    });
    config::save_settings(&s)?;
    Ok(out)
}

// ---------------- 新对象存储引擎（只读端；与桌面端共用云端数据） ----------------

/// 新引擎配置写入：字段与桌面 `save_obj_sync_config` 同口径，凭据条目按 `{user}/{lib}` 隔离。
/// 公有云 path-style / region 归一后落盘，避免 UI 显示与真实连接不一致。
fn do_obj_config_set(args: &Value) -> Result<Value, String> {
    let mut s = config::load_settings();
    {
        let o = &mut s.obj;
        if let Some(v) = arg_str(args, &["endpoint"]) { o.endpoint = v.trim_end_matches('/').to_string(); }
        if let Some(v) = arg_str(args, &["bucket"]) { o.bucket = v.to_string(); }
        if let Some(v) = arg_str(args, &["region"]) { o.region = v.to_string(); }
        if let Some(v) = arg_str(args, &["accessKeyId", "access_key_id", "ak"]) { o.access_key_id = v.to_string(); }
        if let Some(v) = arg_str(args, &["user"]) { o.user = v.trim().to_string(); }
        if let Some(v) = arg_str(args, &["lib"]) { o.lib = v.trim().to_string(); }
        if let Some(v) = arg_str(args, &["device"]) { o.device = v.trim().to_string(); }
        if let Some(v) = arg_str(args, &["deviceName", "device_name"]) { o.device_name = v.to_string(); }
        if let Some(v) = arg_bool(args, &["pathStyle", "path_style"]) { o.path_style = v; }
        o.enabled = true;
    }
    // A4 下载策略仍挂在 settings.sync（新引擎配置里没有该字段），随同一次保存落盘
    if let Some(v) = arg_str(args, &["downloadPolicy", "download_policy"]) {
        s.sync.download_policy = config::canonical_policy(v).to_string();
    }
    let cfg = objsvc::obj_config(&s)?;
    let user = objsvc::obj_credential_user(&cfg);
    {
        let o = &mut s.obj;
        o.path_style = cfg.path_style;
        o.region = cfg.region.clone();
        let first_time = o.credential_user.is_empty();
        let name_changed = o.credential_user != user;
        if let Some(sk) = arg_str(args, &["secretKey", "secret_key", "sk"]).filter(|x| !x.is_empty()) {
            credential::store_secret(&user, sk)?;
            o.credential_user = user.clone();
        } else if name_changed {
            o.credential_user = user.clone();
            return Err(if first_time {
                "OBJ_NO_CREDENTIAL: 首次配置必须提供 Secret Key"
            } else {
                "OBJ_NO_CREDENTIAL: 配置已变更，请重新填写 Secret Key"
            }
            .into());
        }
    }
    config::save_settings(&s)?;
    Ok(json!({
        "credential_user": user,
        "path_style": s.obj.path_style,
        "region": s.obj.region,
    }))
}

/// 新引擎探测：I6 桶级守卫 + 首配对三态，只读端也必须先过这一关。
fn do_obj_probe(_args: &Value) -> Result<Value, String> {
    let s = config::load_settings();
    let ctx = objsvc::build_context_from_settings(&s)?;
    let prefix = ctx.prefix()?;
    let p = runtime().block_on(objsvc::probe_target(
        ctx.store.as_ref(),
        &prefix,
        &ctx.home,
        &ctx.cfg,
    ))?;
    json_of(&p)
}

/// 新引擎同步：**只下行**（A → fold → B），跳过会写云的崩溃恢复与相位 C。
fn do_obj_sync_down(args: &Value) -> Result<Value, String> {
    let s = config::load_settings();
    let ctx = objsvc::build_context_from_settings(&s)?;
    let reset = arg_bool(args, &["resetLocal", "reset_local"]).unwrap_or(false);
    let meta_only = arg_bool(args, &["metaOnly", "meta_only"]).unwrap_or(false);
    let rep = if meta_only {
        runtime().block_on(objsvc::run_sync_meta_down_only(&ctx, reset))?
    } else {
        runtime().block_on(objsvc::run_sync_down_only(&ctx, reset))?
    };
    // 引导完成标记：新引擎本身不读该字段，仅供 ArkTS `continueBoot` 判断是否进书架
    let mut s = config::load_settings();
    if !s.sync.initialized {
        s.sync.initialized = true;
        config::save_settings(&s)?;
    }
    json_of(&rep)
}

/// 按需补齐清单：**完全离线**，按云端 size 降序（大笔记优先）。
/// `downloaded=false` 的篇目才是待补齐项；`package_size`（本地落盘字节）不能用于排序。
fn do_obj_fetch_list(_args: &Value) -> Result<Value, String> {
    let ctx = objsvc::build_context_from_settings(&config::load_settings())?;
    let items = objsvc::obj_fetch_list(&ctx)?;
    let pending = items.iter().filter(|i| !i.downloaded).count();
    Ok(json!({ "items": items, "pending": pending, "total": items.len() }))
}

/// 按需补齐：**只点火，立即返回**。网络请求在后台线程，UI 轮询 `obj_fetch_status`。
/// 传 `guid` 只补一篇（点开笔记时）；不传则按 do_obj_fetch_list 的顺序补齐全部待办
/// —— 也就是**先补大笔记**。可选 `limit` 限制本轮篇数。
fn do_obj_fetch_start(args: &Value) -> Result<Value, String> {
    let guids: Vec<String> = if let Some(g) = arg_str(args, &["guid"]).filter(|s| !s.trim().is_empty()) {
        vec![g.trim().trim_matches(['{', '}']).to_string()]
    } else {
        let ctx = objsvc::build_context_from_settings(&config::load_settings())?;
        let mut v: Vec<String> = objsvc::obj_fetch_list(&ctx)?
            .into_iter()
            .filter(|i| !i.downloaded)
            .map(|i| i.guid)
            .collect();
        if let Some(n) = args.get("limit").and_then(|x| x.as_u64()) {
            v.truncate(n as usize);
        }
        v
    };
    if guids.is_empty() {
        return Ok(json!({ "started": false, "pending": 0, "total": 0 }));
    }
    {
        let mut st = obj_fetch_state().lock().unwrap_or_else(|e| e.into_inner());
        if st.running {
            return Ok(json!({
                "started": false,
                "already_running": true,
                "total": st.total,
                "done": st.done,
            }));
        }
        *st = ObjFetchState {
            running: true,
            total: guids.len(),
            current_guid: guids[0].clone(),
            ..ObjFetchState::default()
        };
    }
    let started_total = guids.len();
    std::thread::spawn(move || {
        let result: Result<objsvc::ObjFetchReport, String> = (|| {
            // 凭据与 store 在线程内构造，避免跨线程搬客户端对象。
            let ctx = objsvc::build_context_from_settings(&config::load_settings())?;
            let fut = objsvc::run_fetch_down(&ctx, &guids, |done, g| {
                let mut st = obj_fetch_state().lock().unwrap_or_else(|e| e.into_inner());
                st.done = done;
                st.current_guid = g.to_string();
            });
            runtime().block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(300), fut)
                    .await
                    .map_err(|_| "OBJ_FETCH_TIMEOUT: 云端 300 s 未响应，可重试".to_string())?
            })
        })();
        let mut st = obj_fetch_state().lock().unwrap_or_else(|e| e.into_inner());
        st.running = false;
        st.done = st.total;
        st.current_guid.clear();
        match result {
            Ok(rep) => {
                st.bytes = rep.bytes;
                st.ok = rep.failed.is_empty();
                st.message = if rep.failed.is_empty() {
                    format!("已补齐 {} 篇 / {} 字节", rep.fetched, rep.bytes)
                } else {
                    format!("补齐 {} 篇，失败 {} 篇：{}", rep.fetched, rep.failed.len(), rep.failed[0].1)
                };
            }
            Err(e) => {
                st.ok = false;
                st.message = e;
            }
        }
    });
    Ok(json!({ "started": true, "total": started_total }))
}

fn do_obj_fetch_status(_args: &Value) -> Result<Value, String> {
    let st = obj_fetch_state().lock().unwrap_or_else(|e| e.into_inner()).clone();
    json_of(&st)
}

/// P0-1：手机端 `sync_test` = HEAD 清单 + LIST 前缀，**不做 PUT/DELETE 写探测**。
fn do_sync_test(_args: &Value) -> Result<Value, String> {
    let t0 = Instant::now();
    let (cfg, store) = cloud_store()?;
    let manifest_key = cfg.cloud_key("manifest.db");
    let head = runtime().block_on(store.head(&manifest_key))?;
    let revision = head
        .as_ref()
        .and_then(|h| h.meta("revision"))
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let keys = runtime().block_on(store.list_keys(&cfg.prefix)).unwrap_or_default();
    Ok(json!({
        "readable": head.is_some(),
        "revision": revision,
        "objects": keys.len(),
        "elapsed_ms": t0.elapsed().as_millis(),
        "role": config::ROLE_READER,
    }))
}

// ---------------------------------------------------------------- 下行

fn do_down(args: &Value, first: bool) -> Result<Value, String> {
    let (cfg, store) = cloud_store()?;
    let root = library_root()?;
    std::fs::create_dir_all(&root).map_err(|e| format!("LIBRARY_CREATE_FAILED: {e}"))?;
    progress_begin();
    let result = runtime().block_on(sync::sync_down(&store, &cfg, &root, progress_fn()));
    match result {
        Ok(rep) => {
            progress_finish(None);
            if first {
                let mut s = config::load_settings();
                s.sync.initialized = true;
                s.sync.enabled = true;
                s.sync.role = config::ROLE_READER.to_string();
                config::save_settings(&s)?;
            }
            let mut v = json_of(&rep)?;
            if let Some(obj) = v.as_object_mut() {
                obj.insert("initialized".into(), json!(true));
                obj.insert("download_policy".into(), json!(cfg.download_policy));
            }
            let _ = args; // from_scratch（C6）尚未实现，先不接受该参数
            Ok(v)
        }
        Err(e) => {
            progress_finish(Some(&e));
            Err(e)
        }
    }
}

/// 单篇补齐：**只点火，立即返回**。云端不可达时旧实现在 NAPI 同步调用里
/// 卡住 UI 线程 → 真机 FreezeDetector THREAD_BLOCK_3S 杀进程（2026-11-07 实测）。
/// 现在网络请求在后台线程跑，UI 先渲染本地正文，再轮询 `note_fetch_status`，
/// 成功后重载正文（这样「清单有图片、磁盘是旧正文」也能自动补齐）。
fn do_note_fetch(args: &Value) -> Result<Value, String> {
    let guid = arg_str(args, &["guid"]).ok_or("NOTE_FETCH_BAD_ARG: 需要 guid")?;
    let g = guid.trim().trim_matches(['{', '}']).to_string();
    {
        let mut st = fetch_state().lock().unwrap_or_else(|e| e.into_inner());
        if st.running {
            return Ok(json!({ "started": false, "already_running": true, "guid": st.guid }));
        }
        *st = FetchState {
            running: true,
            guid: g.clone(),
            ..FetchState::default()
        };
    }
    let resp_guid = g.clone();
    std::thread::spawn(move || {
        let result: Result<Value, String> = (|| {
            // 凭据与 S3Store 在线程内构造，避免跨线程搬动客户端对象。
            let (cfg, store) = cloud_store()?;
            let root = library_root()?;
            let db = index_db()?;
            let fut = sync::fetch_note(Some(&store), &cfg, &root, &db, &g);
            let rep = runtime().block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(20), fut)
                    .await
                    .map_err(|_| {
                        "NOTE_FETCH_TIMEOUT: 云端 20 s 未响应，已停止本次补齐（可重试）"
                            .to_string()
                    })?
            })?;
            json_of(&rep)
        })();
        let mut st = fetch_state().lock().unwrap_or_else(|e| e.into_inner());
        st.running = false;
        st.done = true;
        match result {
            Ok(v) => {
                st.ok = true;
                st.message = v.to_string();
            }
            Err(e) => {
                st.ok = false;
                st.message = e;
            }
        }
    });
    Ok(json!({ "started": true, "guid": resp_guid }))
}

fn do_note_fetch_status(_args: &Value) -> Result<Value, String> {
    let st = fetch_state().lock().unwrap_or_else(|e| e.into_inner()).clone();
    json_of(&st)
}

fn do_sync_progress(_args: &Value) -> Result<Value, String> {
    let p = progress_state().lock().unwrap_or_else(|e| e.into_inner()).clone();
    json_of(&p)
}

fn do_library_check(args: &Value) -> Result<Value, String> {
    let root = library_root()?;
    let conn = manifest::open_readonly(&root)?;
    let deep = arg_bool(args, &["deep"]).unwrap_or(false);
    let warnings = if deep {
        manifest::check_invariants_deep(&conn, &root)?
    } else {
        manifest::check_invariants(&conn, &root)?
    };
    let absent = warnings
        .iter()
        .filter(|w| manifest::is_absent_warning(w))
        .count();
    Ok(json!({
        "warnings": warnings,
        "warning_count": warnings.len(),
        "absent_count": absent,
        // 按需下载第三态：清单有行、磁盘无包是**正常态**，不算自检失败。
        "healthy": warnings.iter().all(|w| manifest::is_absent_warning(w)),
    }))
}

// ---------------------------------------------------------------- 读路径

/// 文件夹树（扁平 + 自带父子路径，ArkTS 自行组织一级/二级，避免深树占屏）。
fn do_tree(_args: &Value) -> Result<Value, String> {
    let conn = open_index()?;
    let mut st = conn
        .prepare("SELECT path, name, pos FROM folder")
        .map_err(|e| format!("TREE: {e}"))?;
    let folders: Vec<(String, String, Option<i64>)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .map_err(|e| format!("TREE: {e}"))?
        .flatten()
        .collect();
    drop(st);

    let mut st = conn
        .prepare("SELECT location, COUNT(*) FROM note GROUP BY location")
        .map_err(|e| format!("TREE: {e}"))?;
    let rows: Vec<(String, i64)> = st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .map_err(|e| format!("TREE: {e}"))?
        .flatten()
        .collect();
    drop(st);
    // **尾斜杠归一**（D-7）：`location` 有 `/a/b` 与 `/a/b/` 两种形态，`folder.path`
    // 恒为 `/a/b/`；不归一则 `direct_count` 恒 0。库根笔记（空 key）不属于任何目录。
    // key 用**树里的形态**（`/a/b/`）—— 与 `folder.path` 同一坐标系，否则
    // `direct_count` 永远取不到（旧代码拿 `a/b` 去查 `/a/b`，D-7）。
    let mut direct: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
    for (loc, cnt) in rows {
        let t = loc.trim_matches('/');
        if t.is_empty() {
            continue; // 库根笔记：没有对应目录行
        }
        *direct.entry(format!("/{t}/")).or_insert(0) += cnt;
    }

    let mut out: Vec<Value> = Vec::new();
    for (path, name, pos) in folders {
        let key = path.trim_matches('/');
        let mut total: i64 = 0;
        for (p, cnt) in &direct {
            let k = p.trim_matches('/');
            if k == key || k.starts_with(&format!("{key}/")) {
                total += *cnt;
            }
        }
        out.push(json!({
            "path": path,
            "name": name,
            "pos": pos,
            "direct_count": direct.get(&path).copied().unwrap_or(0),
            "total_count": total,
            "level": key.split('/').filter(|s| !s.is_empty()).count(),
        }));
    }
    Ok(json!({ "folders": out }))
}

/// 新引擎已配置时返回 `(guid, downloaded)`；按**规范树文件 hash**判定，
/// 因此「空目录 + 空文件表」不会被误当成已下载。旧引擎/未配置时返回 `None` 走老口径。
fn obj_downloaded_map() -> Option<Vec<(String, bool)>> {
    let s = config::load_settings();
    let ctx = objsvc::build_context_from_settings(&s).ok()?;
    let items = objsvc::obj_fetch_list(&ctx).ok()?;
    Some(items.into_iter().map(|i| (i.guid, i.downloaded)).collect())
}

fn do_notes(args: &Value) -> Result<Value, String> {
    let conn = open_index()?;
    // 树里的目录 path 带尾斜杠（`/针灸病例/`），清单的 `location` 不带；
    // 两端不归一会让「卡片 2 篇、点进去 0 篇」变成必然。
    let folder = arg_str(args, &["folder"])
        .unwrap_or("")
        .trim_end_matches('/')
        .to_string();
    let sort = arg_str(args, &["sort"]).unwrap_or("modified");
    let filter = arg_str(args, &["filter"]).unwrap_or("").to_string();
    let order = match sort {
        "created" => "created DESC",
        "title" => "title COLLATE NOCASE ASC",
        "size" => "package_size DESC",
        _ => "data_modified DESC",
    };
    let mut sql = String::from(
        "SELECT guid, title, location, data_modified, created, has_attachment, url, type, body_text_length, package_size FROM note WHERE 1=1",
    );
    let mut params: Vec<String> = Vec::new();
    if !folder.is_empty() {
        // 目录 path 与 note.location 的尾斜杠并不统一（树里恒带 `/`，清单里有的
        // 带有的不带）⇒ 两侧都按 rtrim 比较，否则「卡片 2 篇、点进去 0 篇」。
        sql.push_str(" AND rtrim(location, '/') = ?");
        params.push(folder.trim_end_matches('/').to_string());
    } else {
        // 「全部笔记」不含回收站（D-8）：与桌面端 `TRASH_EXCLUDED` 同一口径。
        sql.push_str(" AND rtrim(location, '/') <> '/Deleted Items' AND location NOT LIKE '/Deleted Items/%'");
    }
    if !filter.trim().is_empty() {
        sql.push_str(" AND title LIKE ?");
        params.push(format!("%{}%", filter.trim()));
    }
    sql.push_str(&format!(" ORDER BY {order} LIMIT 5000"));
    let mut st = conn.prepare(&sql).map_err(|e| format!("NOTES: {e}"))?;
    let rows = st
        .query_map(rusqlite::params_from_iter(params.iter()), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)? > 0,
                r.get::<_, i64>(8)?,
                r.get::<_, i64>(9)?,
            ))
        })
        .map_err(|e| format!("NOTES: {e}"))?;
    let mut raw: Vec<(String, String, String, String, String, bool, i64, i64)> =
        rows.flatten().collect();
    drop(st);

    // 第三态「未下载」：清单有行、正文未落地。按需模式下这是常态，不是错误。
    // 新引擎首轮会建空目录 + 空文件表，旧「目录在/文件表空 ⇒ 已下载」会误报，
    // 导致点开笔记不触发补齐 ⇒ 一律以新引擎规范树比对为准（离线、零请求）。
    let resolver = library::LibraryResolver::new(library_root()?).ok();
    let obj_dl = obj_downloaded_map();
    let mut items: Vec<Value> = Vec::new();
    for (guid, title, location, modified, created, att, body_len, size) in raw.drain(..) {
        let downloaded = obj_dl
            .as_ref()
            .and_then(|v| v.iter().find(|(g, _)| *g == guid).map(|(_, d)| *d))
            .unwrap_or_else(|| match &resolver {
                Some(r) => r.resolve(&guid).map(|a| a.exists()).unwrap_or(false),
                None => false,
            });
        items.push(json!({
            "guid": guid,
            "title": title,
            "location": location,
            "data_modified": modified,
            "created": created,
            "has_attachment": att,
            "body_text_length": body_len,
            "package_size": size,
            "downloaded": downloaded,
            "is_empty": downloaded && body_len < 10,
        }));
    }
    Ok(json!({ "notes": items, "count": items.len() }))
}

/// 「已下载」的完备判据：包在 + 清单 `note_file` 表每个条目都落盘且体积相符。
///
/// 只看「目录/包在不在」会把「正文在、随篇图片缺」误判成已下载 ⇒
/// `openNote` 永远不触发 `note_fetch`，缺的附件补不回来、自检一直报「缺文件」。
/// 文件表读不出来（旧库/无表）时退回旧口径「包在即算已下载」，避免把整个库判成未下载。
fn note_files_complete(root: &Path, guid: &str, art: &zipserve::NoteArtifact) -> bool {
    let Ok(conn) = manifest::open_readonly(root) else {
        return true;
    };
    let Ok(files) = manifest::load_note_files_one(&conn, guid) else {
        return true;
    };
    if files.is_empty() {
        return true;
    }
    files.iter().all(|f| {
        art.path()
            .join(&f.rel_path)
            .metadata()
            .map(|m| m.len() as i64 == f.size)
            .unwrap_or(false)
    })
}

fn do_note_detail(args: &Value) -> Result<Value, String> {
    let guid = arg_str(args, &["guid"]).ok_or("NOTE_DETAIL_BAD_ARG: 需要 guid")?;
    let conn = open_index()?;
    let mut st = conn
        .prepare(
            "SELECT guid, title, location, url, created, data_modified, package_size, body_text_length FROM note WHERE guid = ?1",
        )
        .map_err(|e| format!("NOTE_DETAIL: {e}"))?;
    let row = st
        .query_row([guid], |r| {
            Ok(json!({
                "guid": r.get::<_, String>(0)?,
                "title": r.get::<_, String>(1)?,
                "location": r.get::<_, String>(2)?,
                "url": r.get::<_, Option<String>>(3)?,
                "created": r.get::<_, String>(4)?,
                "data_modified": r.get::<_, String>(5)?,
                "package_size": r.get::<_, i64>(6)?,
                "body_text_length": r.get::<_, i64>(7)?,
            }))
        })
        .map_err(|e| format!("NOTE_DETAIL: {e}"))?;
    drop(st);

    let zip = zip_service()?;
    let root = library_root()?;
    let resolver = library::LibraryResolver::new(root.clone()).ok();
    let downloaded = match obj_downloaded_map()
        .and_then(|v| v.into_iter().find(|(g, _)| g == guid).map(|(_, d)| d))
    {
        Some(d) => d,
        None => match &resolver {
            Some(r) => match r.resolve(guid) {
                Some(art) if art.exists() => note_files_complete(&root, guid, &art),
                _ => false,
            },
            None => false,
        },
    };
    let mut v = row;
    if let Some(obj) = v.as_object_mut() {
        obj.insert("body_format".into(), json!(zip.body_format_tag(guid)));
        obj.insert("downloaded".into(), json!(downloaded));
    }
    Ok(v)
}

/// 阅读正文 HTML。UI 侧需自行注入阅读样式（MD_CSS 写死在 md.rs，见定稿 P1-1 头号风险）。
fn do_note_document(args: &Value) -> Result<Value, String> {
    let guid = arg_str(args, &["guid"]).ok_or("NOTE_DOCUMENT_BAD_ARG: 需要 guid")?;
    let title = arg_str(args, &["title"]).unwrap_or("");
    let zip = zip_service()?;
    let html = zip
        .read_note_document(guid, title)
        .map_err(|e| format!("NOTE_DOCUMENT: {}", e.message()))?;
    Ok(json!({ "html": html, "guid": guid, "format": zip.body_format_tag(guid) }))
}

fn do_search(args: &Value) -> Result<Value, String> {
    let kw = arg_str(args, &["kw", "query"]).unwrap_or("").to_string();
    let folder = arg_str(args, &["folder"]).map(|s| s.to_string());
    let rep = search::search(&index_db()?, &kw, folder.as_deref())?;
    json_of(&rep)
}

fn do_get_search_history(_args: &Value) -> Result<Value, String> {
    let h = search::get_history(&index_db()?)?;
    // core 的口径是 (keyword, ts)，但手机端 S6「最近搜索」只需要关键词，
    // 且其 `history` 声明为 string[]。这里在门面层降维，桌面端 search::get_history 不动。
    let words: Vec<String> = h.into_iter().map(|(kw, _ts)| kw).collect();
    Ok(json!({ "history": words }))
}

fn do_clear_search_history(_args: &Value) -> Result<Value, String> {
    search::clear_history(&index_db()?)?;
    Ok(json!({ "cleared": true }))
}

// ---------------------------------------------------------------- 二进制

/// `wiz_blob` 的实现：包内条目（index_files/ 图片等）。
pub fn blob(guid: &str, path: &str) -> Result<Vec<u8>, String> {
    let zip = zip_service()?;
    zip.read_entry(guid, path)
        .map_err(|e| format!("ZIP_ENTRY: {}", e.message()))
}

// ---------------------------------------------------------------- 写路径（V3.11）

/// 读正文**源码**（编辑器初始值）。v7 库内恒 `note.md`；BOM 已剥（与写路径同一容忍）。
fn do_note_source(args: &Value) -> Result<Value, String> {
    let guid = arg_str(args, &["guid"]).ok_or("NOTE_SOURCE_BAD_ARG: 需要 guid")?;
    let zip = zip_service()?;
    let (fmt, text) = zip
        .read_note_body(guid)
        .map_err(|e| format!("NOTE_SOURCE: {}", e.message()))?;
    Ok(json!({
        "guid": guid,
        "text": text,
        "format": match fmt {
            crate::zipserve::BodyFormat::Md => "md",
            crate::zipserve::BodyFormat::Html => "html",
        },
    }))
}

/// 保存正文（Markdown）。判据全在 `library::save_note_body`（写三律/清单事务/索引增量）。
fn do_save_note_source(args: &Value) -> Result<Value, String> {
    let guid = arg_str(args, &["guid"]).ok_or("SAVE_BAD_ARG: 需要 guid")?;
    let text = arg_str(args, &["text"]).ok_or("SAVE_BAD_ARG: 需要 text")?;
    let rep = library::save_note_body(&library_root()?, &index_db()?, guid, text)?;
    json_of(&rep)
}

/// 新建笔记：标题 + 目录 + 初始正文。guid 由后端生成（uuid v4）。
fn do_create_note(args: &Value) -> Result<Value, String> {
    let title = arg_str(args, &["title"]).ok_or("CREATE_BAD_ARG: 需要 title")?;
    let location = arg_str(args, &["location"]).unwrap_or("");
    let md = arg_str(args, &["md", "text"]).unwrap_or("");
    let rep = library::create_note(&library_root()?, &index_db()?, title, location, md)?;
    json_of(&rep)
}

/// 删除（进 `_trash/{日期}/`，可恢复）。
fn do_delete_note(args: &Value) -> Result<Value, String> {
    let guid = arg_str(args, &["guid"]).ok_or("DELETE_BAD_ARG: 需要 guid")?;
    let rep = library::delete_note(&library_root()?, &index_db()?, guid)?;
    json_of(&rep)
}

/// 一次改标题 + 目录（病例改姓名必须同一调用，禁止拆成 rename+move 两次）。
/// 只改标题传 `newLocation` 为空串；只搬目录传 `newTitle` 为空串——空项保持原值。
fn do_rename_and_move_note(args: &Value) -> Result<Value, String> {
    let guid = arg_str(args, &["guid"]).ok_or("RENAME_BAD_ARG: 需要 guid")?;
    let new_title = arg_str(args, &["newTitle", "new_title"]).unwrap_or("");
    let new_location = arg_str(args, &["newLocation", "new_location"]).unwrap_or("");
    if new_title.is_empty() && new_location.is_empty() {
        return Err("RENAME_BAD_ARG: newTitle 与 newLocation 不可同时为空".into());
    }
    let lib = library_root()?;
    let idx = index_db()?;
    // 空项语义：rename_and_move_note 只接受 Some 的项；先从清单读旧值填空位。
    // 注意：manifest 的 note 表没有 deleted 列（墓碑在独立的 deleted 表），
    // note 表里只有现存篇目——查不到行才是 NOTE_NOT_FOUND。
    let conn = manifest::open_readonly(&lib)?;
    let (cur_title, cur_location): (String, String) = conn
        .query_row(
            "SELECT title, location FROM note WHERE guid = ?1",
            [guid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => format!("NOTE_NOT_FOUND: {guid} 不在清单里"),
            other => format!("RENAME_READ_FAILED: 清单读取失败（{other}）"),
        })?;
    drop(conn);
    let rep = library::rename_and_move_note(
        &lib,
        &idx,
        guid,
        if new_title.is_empty() { &cur_title } else { new_title },
        if new_location.is_empty() { &cur_location } else { new_location },
    )?;
    json_of(&rep)
}

/// 读病例结构化数据。没有 `case.json` ⇒ `{"json": null}`（普通笔记不是错误）。
fn do_get_case_data(args: &Value) -> Result<Value, String> {
    let guid = arg_str(args, &["guid"]).ok_or("CASE_BAD_ARG: 需要 guid")?;
    let j = library::read_case_data(&library_root()?, guid)?;
    Ok(json!({ "guid": guid, "json": j }))
}

/// 写病例结构化数据（只写 `case.json`，不动 `note.md`；正文由调用方另走 `save_note_source`）。
fn do_save_case_data(args: &Value) -> Result<Value, String> {
    let guid = arg_str(args, &["guid"]).ok_or("CASE_BAD_ARG: 需要 guid")?;
    let j = arg_str(args, &["json"]).ok_or("CASE_BAD_ARG: 需要 json")?;
    let rep = library::write_case_data(&library_root()?, &index_db()?, guid, j)?;
    json_of(&rep)
}

/// 一次写病例：`case.json`（真相源）+ `note.md`（它的可再生视图）。
///
/// 为什么不是两次 `save_case_data` + `save_note_source`：那会把同一条写链
/// （写锁 / 文件表 / 清单事务 / 统计缓存 / 全库自检 / 派生索引）走两遍，
/// 真机实测两遍合计 317+298 ms。语义与两步完全等价，见
/// [`library::write_case_and_body`]。
fn do_save_case_and_body(args: &Value) -> Result<Value, String> {
    let guid = arg_str(args, &["guid"]).ok_or("CASE_BAD_ARG: 需要 guid")?;
    let j = arg_str(args, &["json"]).ok_or("CASE_BAD_ARG: 需要 json")?;
    let md = arg_str(args, &["md", "text"]).ok_or("CASE_BAD_ARG: 需要 md")?;
    let rep = library::write_case_and_body(&library_root()?, &index_db()?, guid, j, md)?;
    json_of(&rep)
}

/// 写入图片（base64 字节，魔数嗅探；非图片拒收）。`name` 可选。
/// 返回的 `entry` 就是写进正文的那串相对引用（`![alt](entry)`）。
fn do_add_note_image_data(args: &Value) -> Result<Value, String> {
    use base64::Engine as _;
    let guid = arg_str(args, &["guid"]).ok_or("IMAGE_BAD_ARG: 需要 guid")?;
    let b64 = arg_str(args, &["dataB64", "data_b64"]).ok_or("IMAGE_BAD_ARG: 需要 dataB64")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| format!("IMAGE_BAD_ARG: base64 解码失败 {e}"))?;
    let name = arg_str(args, &["name"]);
    let rep = library::add_note_image(&library_root()?, &index_db()?, guid, &bytes, name)?;
    json_of(&rep)
}

/// 病例字典快照（应用级配置库，手机端在 `wizhome/` 自建自种子）。
/// 字典不是真相源：未知 code 直接显示 code 本身，不得让向导白屏。
fn do_get_case_dict() -> Result<Value, String> {
    let conn = crate::casedict::open_default().map_err(|e| format!("DICT_UNAVAILABLE: {e}"))?;
    let snap = crate::casedict::snapshot(&conn).map_err(|e| format!("DICT_READ_FAILED: {e}"))?;
    json_of(&snap)
}

/// 病例扁平索引（结构化筛选/患者时间线）。单篇坏数据不失败（带 `problem` 返回）。
fn do_list_cases(args: &Value) -> Result<Value, String> {
    let root = arg_str(args, &["root"]).filter(|s| !s.is_empty());
    let rep = crate::caseindex::scan(&library_root()?, root)?;
    json_of(&rep)
}

/// 对象存储**全量**同步（A→fold→B→相位 C 上行）。手机端写后上行/手动同步都走这里。
/// `resetLocal` 只允许在 probe 判定 `pair_reset` 后由 UI 显式传入（首配对清空）。
fn do_obj_sync(args: &Value) -> Result<Value, String> {
    let s = config::load_settings();
    let ctx = objsvc::build_context_from_settings(&s)?;
    let reset = arg_bool(args, &["resetLocal", "reset_local"]).unwrap_or(false);
    let rep = runtime().block_on(objsvc::run_sync(&ctx, reset))?;
    // 同步成功后机会性自动维护（与桌面后台同步同一条路径）：30 分钟节拍落在
    // `obj_maint.json`；失败只写 sync.log、不影响本次同步结论（INV6）。
    // 手机端此前没有压缩/GC ⇒ 手机自己的日志段只增不减；补上后由本机自己折叠并删旧段。
    match runtime().block_on(objsvc::run_auto_maintenance(&ctx)) {
        Ok(m) => {
            if let Some(line) = m.summary_line() {
                crate::util::append_sync_log(&line);
            }
        }
        Err(e) => crate::util::append_sync_log(&format!("自动维护失败（不影响同步）：{e}")),
    }
    let mut s = config::load_settings();
    if !s.sync.initialized {
        s.sync.initialized = true;
        config::save_settings(&s)?;
    }
    json_of(&rep)
}

/// **压缩**（手机端手动维护）：折叠 age≥7 天的旧日志段写快照、抬高本机 `log_floor`、
/// 删除本机已折叠的旧段（`objstore::maintain::compact_ex` 的完整语义，与桌面同一实现）。
fn do_obj_compact(_args: &Value) -> Result<Value, String> {
    let s = config::load_settings();
    let ctx = objsvc::build_context_from_settings(&s)?;
    let rep = runtime().block_on(objsvc::run_compact(&ctx))?;
    json_of(&rep)
}

/// **云端 GC**（手机端手动维护）：一轮分片扫描，游标落盘续跑（与桌面 `obj_gc` 同口径）。
fn do_obj_gc(_args: &Value) -> Result<Value, String> {
    let s = config::load_settings();
    let ctx = objsvc::build_context_from_settings(&s)?;
    let mut cursor = crate::objstore::maintain::GcCursor::default();
    let rep = runtime().block_on(objsvc::run_gc(&ctx, &mut cursor))?;
    json_of(&rep)
}

// ---------------------------------------------------------------- 分发表

/// 已接线方法的**静态清单**（与下方 `match` 一一对应）。列出它有两个用途：
/// ① 桥层/测试不用真的调用就能核对某方法是否接线；② 有副作用的命令（`obj_sync`）
/// **禁止**在测试里以可成功参数实际分发（本机配置指向真实桶），只允许出现在这里。
pub const WIRED_METHODS: &[&str] = &[
    "sync_config_set",
    "obj_config_set",
    "obj_probe",
    "obj_sync_down",
    "obj_sync",
    "obj_fetch_list",
    "obj_fetch_start",
    "obj_fetch_status",
    "sync_test",
    "sync_init_reader",
    "sync_down",
    "sync_progress",
    "library_check",
    "tree",
    "notes",
    "note_detail",
    "note_document",
    "note_source",
    "search",
    "get_search_history",
    "clear_search_history",
    "note_fetch",
    "note_fetch_status",
    "save_note_source",
    "create_note",
    "delete_note",
    "rename_and_move_note",
    "get_case_data",
    "save_case_data",
    "save_case_and_body",
    "add_note_image_data",
    "get_case_dict",
    "list_cases",
    "obj_compact",
    "obj_gc",
];

/// 桥层唯一入口。返回的 `Err` 保留原始错误码前缀，供 UI 的中文文案表匹配。
pub fn call(method: &str, args: &Value) -> Result<Value, String> {
    match method {
        "sync_config_set" => do_sync_config_set(args),
        "obj_config_set" => do_obj_config_set(args),
        "obj_probe" => do_obj_probe(args),
        "obj_sync_down" => do_obj_sync_down(args),
        "obj_fetch_list" => do_obj_fetch_list(args),
        "obj_fetch_start" => do_obj_fetch_start(args),
        "obj_fetch_status" => do_obj_fetch_status(args),
        "sync_test" => do_sync_test(args),
        "sync_init_reader" => do_down(args, true),
        "sync_down" => do_down(args, false),
        "sync_progress" => do_sync_progress(args),
        "library_check" => do_library_check(args),
        "tree" => do_tree(args),
        "notes" => do_notes(args),
        "note_detail" => do_note_detail(args),
        "note_document" => do_note_document(args),
        "zip_entry" => Err("ZIP_ENTRY_USE_BLOB: 二进制请走 wizBlob 通道".into()),
        "search" => do_search(args),
        "get_search_history" => do_get_search_history(args),
        "clear_search_history" => do_clear_search_history(args),
        "note_fetch" => do_note_fetch(args),
        "note_fetch_status" => do_note_fetch_status(args),
        // ---- 写路径（2026-12-02 A2 翻案，V3.11）----
        "note_source" => do_note_source(args),
        "save_note_source" => do_save_note_source(args),
        "create_note" => do_create_note(args),
        "delete_note" => do_delete_note(args),
        "rename_and_move_note" => do_rename_and_move_note(args),
        "get_case_data" => do_get_case_data(args),
        "save_case_data" => do_save_case_data(args),
        "save_case_and_body" => do_save_case_and_body(args),
        "add_note_image_data" => do_add_note_image_data(args),
        "get_case_dict" => do_get_case_dict(),
        "list_cases" => do_list_cases(args),
        "obj_sync" => do_obj_sync(args),
        "obj_compact" => do_obj_compact(args),
        "obj_gc" => do_obj_gc(args),
        _ => Err(format!("NOT_WIRED: {method}")),
    }
}

/// 库根是否已有可读清单（供桥层 `library_status` 复用）。
pub fn library_kind() -> String {
    let Ok(root) = library_root() else { return "unset".into() };
    if !root.join(manifest::MANIFEST_NAME).is_file() {
        return "no_manifest".into();
    }
    "ready".into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// V3.11 起写方法已接线（A2 翻案）；仍不进表的是**旧引擎上行**与桌面独占入口。
    /// 手机端维护（压缩/GC）已接线：手机自己的日志段只能由手机自己清。
    #[test]
    fn api_rejects_writer_only_methods() {
        for m in [
            "sync_up",
            "sync_init_writer",
            "import_to_library",
            "obj_rebuild",
            "obj_fetch_up",
        ] {
            let e = call(m, &json!({})).unwrap_err();
            assert!(e.starts_with("NOT_WIRED"), "{m} 不该被接线: {e}");
        }
    }

    /// V3.11：写方法必须真的进了分发表（防白名单改名后静默失联）。
    /// 判据是「错误码**不是** NOT_WIRED」或干脆成功 —— 不看具体错误。
    /// ⚠️ `obj_sync` 有真实副作用（本机配置指向真实桶），**不在实际分发之列**，
    /// 只做静态清单断言。
    #[test]
    fn write_methods_are_wired() {
        for m in [
            "note_source",
            "save_note_source",
            "create_note",
            "delete_note",
            "rename_and_move_note",
            "get_case_data",
            "save_case_data",
            "save_case_and_body",
            "add_note_image_data",
            "get_case_dict",
            "list_cases",
        ] {
            match call(m, &json!({})) {
                Ok(_) => {}
                Err(e) => assert!(
                    !e.starts_with("NOT_WIRED"),
                    "{m} 没进分发表（NOT_WIRED）: {e}"
                ),
            }
        }
        assert!(
            WIRED_METHODS.contains(&"obj_sync"),
            "obj_sync 必须在静态清单里（不允许测试实际分发，只核对清单）"
        );
        // 手机端维护入口同样只核对静态清单（实际分发会连真实桶，禁止在测试里调）
        for m in ["obj_compact", "obj_gc"] {
            assert!(
                WIRED_METHODS.contains(&m),
                "{m} 必须在静态清单里（手机端也要能清理自己的旧段/孤儿对象）"
            );
        }
    }

    #[test]
    fn zip_entry_must_use_blob_channel() {
        let e = call("zip_entry", &json!({"guid":"x","path":"y"})).unwrap_err();
        assert!(e.contains("wizBlob"));
    }

    /// 变异点：若改回「只看包在不在」，缺图场景会返回 true，这条必须红。
    #[test]
    fn downloaded_requires_every_manifest_file() {
        let base = std::env::temp_dir().join(format!("wiz-api-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let conn = Connection::open(base.join(manifest::MANIFEST_NAME)).unwrap();
        conn.execute_batch(
            "CREATE TABLE note_file(document_guid TEXT, rel_path TEXT, size INTEGER,
              md5 TEXT, snapshot TEXT, is_body INTEGER);
             INSERT INTO note_file VALUES('g','note.md',3,'','s1',1);
             INSERT INTO note_file VALUES('g','index_files/a.png',5,'','s1',0);",
        )
        .unwrap();
        drop(conn);

        let art = zipserve::NoteArtifact::Dir(base.join("notes/g"));
        std::fs::create_dir_all(art.path()).unwrap();
        std::fs::write(art.path().join("note.md"), b"abc").unwrap();
        assert!(!note_files_complete(&base, "g", &art), "缺随篇图片必须判未下载完整");

        std::fs::create_dir_all(art.path().join("index_files")).unwrap();
        std::fs::write(art.path().join("index_files/a.png"), b"12345").unwrap();
        assert!(note_files_complete(&base, "g", &art), "文件齐了必须判已下载");

        std::fs::write(art.path().join("index_files/a.png"), b"12").unwrap();
        assert!(!note_files_complete(&base, "g", &art), "体积不符必须判未下载完整");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn progress_snapshot_has_required_fields() {
        let v = call("sync_progress", &json!({})).unwrap();
        for k in ["phase", "done", "total", "running"] {
            assert!(v.get(k).is_some(), "缺字段 {k}");
        }
    }
}
