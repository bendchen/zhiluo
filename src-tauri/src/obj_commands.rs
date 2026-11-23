//! **对象存储同步的 Tauri 命令层**（`docs/对象存储开发定稿V2.md`）
//!
//! 与旧引擎的命令（`commands.rs` 里的 `run_sync` / `save_sync_config` 等）**完全独立**：
//! 独立配置段（`Settings.obj`）、独立状态文件（`objstate.json`）、独立告警码。
//! 两代命令**不共用任何入口**，避免"点错按钮走了另一代引擎"这类最难查的问题。
//!
//! ## 配对流程（§5.5 开头「base 初始化与配对流程」）
//!
//! ```text
//! obj_probe ──▶ kind=publish ⇒ 直接 obj_sync
//!            └▶ kind=pair   ⇒ UI 弹「本地会清空，以云存储上内容为准」
//!                              ⇒ 用户确认 ⇒ obj_clear_local + obj_sync
//!            └▶ kind=reject ⇒ 拒绝（「目标位置不是 WizReader 的数据」）
//! ```

use serde::Serialize;
use tauri::State;

use crate::commands::AppState;
use wiz_core::config::ObjSyncSettings;
use wiz_core::objstore::service as objsvc;
use wiz_core::store::ObjectStore as _;

/// **对象存储配置视图**
#[derive(Debug, Serialize)]
pub struct ObjSyncConfigView {
    /// 当前配置
    pub config: ObjSyncSettings,
    /// 钥匙串里是否已有本配置的凭据
    pub credential_set: bool,
    /// 身份（`user` / `lib` / `device`）是否齐备
    pub identity_ready: bool,
    /// 本地同步状态文件是否存在
    pub state_exists: bool,
}

/// 读当前对象存储配置
#[tauri::command]
pub fn get_obj_sync_config(state: State<AppState>) -> ObjSyncConfigView {
    let s = state.settings.lock().unwrap().obj.clone();
    let cfg = objsvc::obj_config(&state.settings.lock().unwrap());
    let credential_set = match &cfg {
        Ok(c) => !objsvc::obj_credential_user(c).is_empty()
            && wiz_core::credential::read_secret(&objsvc::obj_credential_user(c)).is_ok(),
        Err(_) => false,
    };
    let identity_ready = !s.user.trim().is_empty()
        && !s.lib.trim().is_empty()
        && !s.device.trim().is_empty()
        && cfg.is_ok();
    let state_exists = objsvc::obj_state_file(&wiz_core::config::wiz_home()).exists();
    ObjSyncConfigView {
        config: s,
        credential_set,
        identity_ready,
        state_exists,
    }
}

/// **保存对象存储配置**（先写钥匙串，再落盘 settings）。
///
/// 凭据条目名 = `endpoint|bucket|{user}/{lib}` 的哈希 ⇒ 换库 / 换桶 = 换条目，
/// 旧条目保留（可在钥匙串里清理），**绝不**因为配置变更就删掉用户其它凭据。
#[tauri::command]
pub async fn save_obj_sync_config(
    state: State<'_, AppState>,
    config: ObjSyncSettings,
    secret_key: Option<String>,
) -> Result<(), String> {
    // 先按「待保存的值」建一份配置做校验（H1 / uuid / endpoint 口径）
    let mut probe = state.settings.lock().unwrap().clone();
    probe.obj = config.clone();
    let cfg = objsvc::obj_config(&probe)?;

    let user = objsvc::obj_credential_user(&cfg);
    let mut cfg = config.clone();
    cfg.credential_user = user.clone();

    let old_user = state.settings.lock().unwrap().obj.credential_user.clone();
    match &secret_key {
        Some(sk) if !sk.is_empty() => {
            wiz_core::credential::store_secret(&user, sk)?;
        }
        _ => {
            // 没给新 secret ⇒ 必须已有可用凭据（否则用户会以为配好了却连不上）
            if wiz_core::credential::read_secret(&user).is_err() {
                return Err(
                    "OBJ_NO_CREDENTIAL: 请填写 Secret Key（首次配置必须提供）".into(),
                );
            }
        }
    }

    let mut settings = state.settings.lock().unwrap().clone();
    settings.obj = cfg.clone();
    if let Err(e) = wiz_core::config::save_settings(&settings) {
        // settings 落盘失败 ⇒ 回滚刚写进钥匙串的新条目
        if secret_key.as_deref().map(|s| !s.is_empty()).unwrap_or(false) {
            let _ = wiz_core::credential::delete_secret(&user);
        }
        return Err(e);
    }
    *state.settings.lock().unwrap() = settings;

    if !old_user.is_empty() && old_user != user {
        crate::commands::append_sync_log(&format!(
            "对象存储配置变更，旧凭据条目保留: {old_user}（可在钥匙串中清理）"
        ));
    }
    Ok(())
}

/// **测试连接**（用**待保存**的值，不必先落盘）
#[derive(Debug, Serialize)]
pub struct ObjConnTest {
    pub ok: bool,
    pub latency_ms: u128,
    pub can_read: bool,
    pub can_write: bool,
    pub server_now: Option<i64>,
    pub message: String,
}

#[tauri::command]
pub async fn test_obj_connection(
    config: ObjSyncSettings,
    secret_key: Option<String>,
) -> Result<ObjConnTest, String> {
    let mut probe = wiz_core::config::Settings::default();
    probe.obj = config.clone();
    let cfg = objsvc::obj_config(&probe)?;

    let secret = match secret_key {
        Some(s) if !s.is_empty() => s,
        _ => objsvc::secret_for(&cfg)?,
    };
    let store = objsvc::build_store(&cfg, &secret)?;
    let prefix = cfg.prefix()?;

    let t0 = std::time::Instant::now();
    let mut res = ObjConnTest {
        ok: false,
        latency_ms: 0,
        can_read: false,
        can_write: false,
        server_now: None,
        message: String::new(),
    };

    // 可读：List 目标前缀（404 / 空都算通）
    match store.list_keys(&prefix.root()).await {
        Ok(v) => {
            res.can_read = true;
            res.message = format!("目标前缀下 {} 个对象", v.len());
        }
        Err(e) => {
            res.message = format!("读取失败（凭据或网络问题）: {e}");
            res.latency_ms = t0.elapsed().as_millis();
            return Ok(res);
        }
    }
    // 可写：PUT + DELETE 探针（失败只告警，不阻止 —— 可能是只读策略）
    let probe_key = prefix.key(&format!("_probe/{}", uuid_v4()));
    match store.put_bytes(&probe_key, b"probe", &[]).await {
        Ok(_) => match store.delete(&probe_key).await {
            Ok(()) => res.can_write = true,
            Err(e) => res.message.push_str(&format!("探针清理失败: {e}; ")),
        },
        Err(e) => res.message.push_str(&format!("写入探测失败（可能为只读策略）: {e}; ")),
    }
    // 服务端时钟（INV24 的时间基准；拿不到要如实说）
    match store.server_now(&prefix.key("maintenance/probe.json")).await {
        Ok(Some(t)) => {
            res.server_now = Some(t);
            res.message.push_str("服务端时钟可用");
        }
        Ok(None) => res.message.push_str("服务端时钟不可用（age 判据将保守处理）"),
        Err(e) => res.message.push_str(&format!("服务端时钟探测失败: {e}")),
    }
    res.latency_ms = t0.elapsed().as_millis();
    res.ok = res.can_read;
    Ok(res)
}

/// **探测目标位置**（I6 前置检查 + 首配对判断）
#[tauri::command]
pub async fn obj_probe(state: State<'_, AppState>) -> Result<objsvc::ObjProbe, String> {
    let settings = state.settings.lock().unwrap().clone();
    let cfg = objsvc::obj_config(&settings)?;
    let secret = objsvc::secret_for(&cfg)?;
    let store = objsvc::build_store(&cfg, &secret)?;
    let prefix = cfg.prefix()?;
    objsvc::probe_target(&store, &prefix, &wiz_core::config::wiz_home(), &cfg).await
}

/// **跑一次同步**（相位 A → B → C）
///
/// `reset_local = true` 时按「改配置指向已有数据」清空本地状态并冷启动
/// （**必须**先由用户在 UI 上确认过「本地会清空」）。
#[tauri::command]
pub async fn obj_sync(
    state: State<'_, AppState>,
    reset_local: Option<bool>,
) -> Result<wiz_core::objstore::ObjSyncReport, String> {
    let settings = state.settings.lock().unwrap().clone();
    if !settings.obj.enabled {
        return Err("OBJ_DISABLED: 对象存储同步未启用".into());
    }
    let ctx = objsvc::build_context_from_settings(&settings)?;
    let report = objsvc::run_sync(&ctx, reset_local.unwrap_or(false)).await?;
    crate::commands::append_sync_log(&format!(
        "对象存储同步：{}（A 请求 {} / B 落 {} 篇 / C 提交 {} 篇）",
        report.outcome.label(),
        report.phase_a.requests,
        report.phase_b.notes,
        report.phase_c.notes
    ));
    Ok(report)
}

/// **清空本地笔记**（首配对确认后；**不可恢复路径之外的东西一律不动**）
#[tauri::command]
pub async fn obj_clear_local(state: State<'_, AppState>) -> Result<usize, String> {
    let settings = state.settings.lock().unwrap().clone();
    let Some(lib) = settings.library_dir.as_deref().filter(|d| !d.trim().is_empty()) else {
        return Err("OBJ_NO_LIBRARY: 请先设置笔记库根".into());
    };
    let lib_dir = std::path::PathBuf::from(lib);
    let index_db = wiz_core::config::index_file_for_library(&lib_dir);
    let n = objsvc::clear_local_notes(&lib_dir, &index_db)?;
    crate::commands::append_sync_log(&format!("对象存储首配对：清空本地 {n} 篇（已进回收站）"));
    Ok(n)
}

/// **压缩**（M7：折叠老段 → 写快照）
#[tauri::command]
pub async fn obj_compact(
    state: State<'_, AppState>,
) -> Result<wiz_core::objstore::maintain::CompactReport, String> {
    let settings = state.settings.lock().unwrap().clone();
    let ctx = objsvc::build_context_from_settings(&settings)?;
    objsvc::run_compact(&ctx).await
}

/// **云端 GC**（M7：三前置 + 可达集物化）
#[tauri::command]
pub async fn obj_gc(
    state: State<'_, AppState>,
) -> Result<wiz_core::objstore::maintain::GcReport, String> {
    let settings = state.settings.lock().unwrap().clone();
    let ctx = objsvc::build_context_from_settings(&settings)?;
    let mut cursor = wiz_core::objstore::maintain::GcCursor::default();
    objsvc::run_gc(&ctx, &mut cursor).await
}

/// **重建云端**（§3.7：清 `{user}/{lib}/` + 本机全量重上行）
///
/// ⚠️ UI 必须先弹确认：「将清空云存储上的全部内容，并以本机笔记重新上传。
/// **其他设备上未同步到云端的改动将无法保留。**」—— 这句警示不得省略。
#[tauri::command]
pub async fn obj_rebuild_cloud(
    state: State<'_, AppState>,
) -> Result<objsvc::RebuildReport, String> {
    let settings = state.settings.lock().unwrap().clone();
    let ctx = objsvc::build_context_from_settings(&settings)?;
    let rep = objsvc::rebuild_cloud(&ctx).await?;
    crate::commands::append_sync_log(&format!(
        "对象存储重建云端：删 {} 个对象，重传 {} 篇",
        rep.deleted, rep.published
    ));
    Ok(rep)
}

/// 轻量 uuid（探针用）
fn uuid_v4() -> String {
    use md5::Digest;
    let mut h = md5::Md5::new();
    h.update(
        std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
            .to_le_bytes(),
    );
    h.update(std::process::id().to_le_bytes());
    let d = h.finalize();
    let s = format!("{:x}", d);
    format!("{}-{}-{}-{}", &s[0..8], &s[8..12], &s[12..16], &s[16..28])
}
