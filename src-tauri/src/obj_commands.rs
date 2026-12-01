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

/// **保存对象存储配置的结果**
#[derive(Debug, Serialize)]
pub struct ObjSaveReport {
    /// 本次被「弃用」的旧凭据条目（`credential_user`）；换桶/换前缀/换库时非空。
    ///
    /// 旧条目**不会被自动删除**（同一 endpoint|bucket 可能还有别的库在用，删了要重新输
    /// Secret）。UI 拿这个 id 显示一行「可清理」，由用户点按钮调
    /// [`forget_obj_credential`] —— 也就是偏差 F3 的处置。
    pub stale_credential: Option<String>,
}

/// **没给 Secret 又拿不到已有凭据**时的报错文案（偏差 F2）。
///
/// 凭据条目名是 `服务地址|桶|账号/库` 的哈希，所以「改桶/改前缀/改库」后旧条目的
/// Secret 天然用不上。原来的提示只写「请填写 Secret Key（首次配置必须提供）」，
/// 用户容易读成「AK 权限或额度出问题了」—— 这里把真正的原因说在前面。
fn no_credential_message(identity_changed: bool) -> String {
    if identity_changed {
        "OBJ_NO_CREDENTIAL: 服务地址 / 桶 / 账号库 变了，Secret Key 需要重新输入\
         （凭据按「服务地址|桶|账号/库」分开保存，旧条目的 Secret 不会自动沿用）"
            .to_string()
    } else {
        "OBJ_NO_CREDENTIAL: 请填写 Secret Key（首次配置必须提供）".to_string()
    }
}

/// 是不是本 App 派生出来的凭据条目名（16 位小写十六进制，见 `credential_user`）。
fn is_credential_id(u: &str) -> bool {
    u.len() == 16 && u.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// 拒绝删「当前配置正在用」的那条凭据。
///
/// 删了它 = 下一次同步必报 `OBJ_NO_CREDENTIAL`，而用户点的是「清理旧凭据」，
/// 会以为只是清了个垃圾 —— 这类「操作名与后果不符」的破坏必须由后端兜住。
fn ensure_not_in_use(u: &str, current: &str) -> Result<(), String> {
    if !current.is_empty() && current == u {
        return Err(
            "OBJ_CREDENTIAL_IN_USE: 这是当前配置正在用的凭据条目，删了下次同步就得重新输入 Secret"
                .into(),
        );
    }
    Ok(())
}

/// **保存对象存储配置**（先写钥匙串，再落盘 settings）。
///
/// 凭据条目名 = `endpoint|bucket|{user}/{lib}` 的哈希 ⇒ 换库 / 换桶 = 换条目，
/// 旧条目保留（可调 [`forget_obj_credential`] 清理），**绝不**因为配置变更就删掉
/// 用户其它凭据。
#[tauri::command]
pub async fn save_obj_sync_config(
    state: State<'_, AppState>,
    config: ObjSyncSettings,
    secret_key: Option<String>,
) -> Result<ObjSaveReport, String> {
    // 先按「待保存的值」建一份配置做校验（H1 / uuid / endpoint 口径）
    let mut probe = state.settings.lock().unwrap().clone();
    probe.obj = config.clone();
    let normalized = objsvc::obj_config(&probe)?;

    let user = objsvc::obj_credential_user(&normalized);
    let mut cfg = config.clone();
    cfg.credential_user = user.clone();
    // 公有云的 path-style / region 由服务端域名决定 ⇒ 落盘值与真实连接保持一致，
    // 避免 CLI 回显 `path_style=true` 却实际走 virtual-hosted。
    cfg.path_style = normalized.path_style;
    cfg.region = normalized.region.clone();

    // 旧条目名要在写钥匙串**之前**取（`state.settings` 此刻还是旧配置）
    let old_user = state.settings.lock().unwrap().obj.credential_user.clone();
    let identity_changed = !old_user.is_empty() && old_user != user;
    match &secret_key {
        Some(sk) if !sk.is_empty() => {
            wiz_core::credential::store_secret(&user, sk)?;
        }
        _ => {
            // 没给新 secret ⇒ 必须已有可用凭据（否则用户会以为配好了却连不上）
            if wiz_core::credential::read_secret(&user).is_err() {
                // F2：凭据按 `服务地址|桶|账号/库` 分别保存 ⇒ 换桶后旧 Secret 用不上。
                // 直说「变了要重填」，别让用户以为是 AK 权限/额度问题。
                return Err(no_credential_message(identity_changed));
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

    if identity_changed {
        crate::commands::append_sync_log(&format!(
            "对象存储配置变更，旧凭据条目保留: {old_user}（可在设置页点「清理旧凭据」删除）"
        ));
    }
    Ok(ObjSaveReport {
        stale_credential: identity_changed.then_some(old_user),
    })
}

/// **删除一条已弃用的凭据条目**（偏差 F3）。
///
/// 只允许删「本 App 派生出来的条目名」（16 位小写十六进制），且**拒绝删当前配置正在用的
/// 那一条** —— 删了它 = 下一次同步必报 `OBJ_NO_CREDENTIAL`，而用户会以为只是"清个垃圾"。
#[tauri::command]
pub fn forget_obj_credential(state: State<'_, AppState>, user: String) -> Result<(), String> {
    let u = user.trim();
    if !is_credential_id(u) {
        return Err(format!(
            "OBJ_CREDENTIAL_INVALID: 「{u}」不是本软件的凭据条目名（应为 16 位十六进制）"
        ));
    }
    let current = state.settings.lock().unwrap().obj.credential_user.clone();
    ensure_not_in_use(u, &current)?;
    wiz_core::credential::delete_secret(u)?;
    crate::commands::append_sync_log(&format!("已清理旧凭据条目: {u}"));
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
    let mut p = objsvc::probe_target(&store, &prefix, &wiz_core::config::wiz_home(), &cfg).await?;
    // 本地篇数只服务配对确认文案（0 篇时不该说「本地会清空」）
    if let Some(lib) = settings.library_dir.as_deref().filter(|d| !d.trim().is_empty()) {
        p.local_notes = objsvc::local_note_count(std::path::Path::new(lib));
    }
    Ok(p)
}

/// **跑一次同步**（相位 A → B → C）
///
/// `reset_local = true` 的语义已收窄为「**丢弃本地同步状态、本地笔记不动**」：
/// 用于「云端被清空后重新发布」（`probe.state_stale`）。配对（清笔记）不再走这里，
/// 走 `obj_pair_reset` —— 两步拼在前端会留下「一半清空 + state 完好」的中间态。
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

/// **配对 = 原子动作**（`pair_first` / `pair_reset`，§5.5 J1 第 4/5 行）
///
/// 一次做完：复核现场 → 清本地笔记（进回收站）→ 清**全部**本地同步状态 →
/// 冷启动 → 同步。前端不再拼「清空 → 同步」两步（D-2 / D-3）。
///
/// `action` 必须是前端从 `obj_probe` 拿到的值；后端**再探一次**核对，
/// 现场变了（用户中途改了配置 / 另一台设备刚写了云端）就拒绝执行。
/// 原先无参数、无校验的 `obj_clear_local` 已删除 —— 破坏性动作不该只靠 UI 自觉。
#[tauri::command]
pub async fn obj_pair_reset(
    state: State<'_, AppState>,
    action: Option<String>,
) -> Result<wiz_core::objstore::PairReport, String> {
    let settings = state.settings.lock().unwrap().clone();
    if !settings.obj.enabled {
        return Err("OBJ_DISABLED: 对象存储同步未启用".into());
    }
    let action = action.unwrap_or_default();
    let ctx = objsvc::build_context_from_settings(&settings)?;
    let rep = objsvc::pair_and_sync(&ctx, &action).await?;
    crate::commands::append_sync_log(&format!(
        "对象存储配对（{}）：清空本地 {} 篇、重置同步状态 {}、下行 {} 篇",
        rep.action, rep.cleared, rep.state_reset, rep.sync.phase_b.notes
    ));
    Ok(rep)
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

#[cfg(test)]
mod tests {
    use super::*;

    /// **F2**：换桶/换前缀后没给 Secret，提示必须点明「变了要重填」，
    /// 不能复用「首次配置」那句 —— 那句会让用户去查 AK 权限/额度。
    #[test]
    fn test_no_credential_message_says_why_when_identity_changed() {
        let changed = no_credential_message(true);
        assert!(changed.starts_with("OBJ_NO_CREDENTIAL"), "{changed}");
        assert!(changed.contains("重新输入"), "{changed}");
        assert!(
            !changed.contains("首次配置"),
            "换桶不是首次配置，别误导: {changed}"
        );
        assert!(changed.contains("服务地址|桶"), "要说清凭据按三元组保存: {changed}");

        let first = no_credential_message(false);
        assert!(first.contains("首次配置"), "{first}");
        assert!(!first.contains("变了"), "{first}");
    }

    /// **F3**：只允许删本 App 派生出来的条目名（16 位小写十六进制）。
    /// 放宽这个判据 = 让 `forget_obj_credential` 变成「删任意钥匙串条目」的后门。
    #[test]
    fn test_is_credential_id_accepts_only_derived_names() {
        assert!(is_credential_id("03f6ba5fbc321c07"));
        assert!(is_credential_id("0000000000000000"));
        assert!(!is_credential_id("03F6BA5FBC321C07"), "大写不是本 App 的形态");
        assert!(!is_credential_id("03f6ba5fbc321c0"), "15 位");
        assert!(!is_credential_id("03f6ba5fbc321c070"), "17 位");
        assert!(!is_credential_id("用户A"));
        assert!(!is_credential_id(""));
    }

    /// **F3 的第二道闸**：清理旧凭据绝不能把当前在用的那条删掉
    /// （删了下次同步必报 OBJ_NO_CREDENTIAL，而用户以为在清垃圾）。
    #[test]
    fn test_forget_refuses_current_credential() {
        let e = ensure_not_in_use("03f6ba5fbc321c07", "03f6ba5fbc321c07").unwrap_err();
        assert!(e.starts_with("OBJ_CREDENTIAL_IN_USE"), "{e}");
        assert!(ensure_not_in_use("e9c2b41d8a071242", "03f6ba5fbc321c07").is_ok());
        // 还没配过凭据（空）时不该拦住清理残留条目
        assert!(ensure_not_in_use("e9c2b41d8a071242", "").is_ok());
    }
}
