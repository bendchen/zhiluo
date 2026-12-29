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
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::commands::AppState;
use wiz_core::config::ObjSyncSettings;
use wiz_core::objstore::service as objsvc;
use wiz_core::store::ObjectStore as _;

// ===================== 后台同步（写后 / 定时 / 启动） =====================
//
// 与手机端同一语义（NoteEditor 保存后 uplink）：库写入命令**成功落盘后**后台跑一次
// 全量 `run_sync`（A→fold→B→相位 C），上行与下行同一次完成。设计约束对齐 lib.rs 的
// 启动任务：绝不阻塞保存路径、失败绝不弹框（sync.log + `obj-uplink` 事件）、
// 未启用即静默退出。设计稿见 `docs/云存储定时存储逻辑.md`。
//
// 三个触发源（写后 / 定时 / 启动）跑的是**同一份** [`spawn_background_sync`]，
// 差别只有 `reason` 标签（进日志与事件，用于排查）与触发节奏。
//
// 并发语义（run_sync 是全库操作，任何一轮都覆盖全部本地脏状态）：
// - 同一时刻只允许一份 run_sync（`OBJ_SYNC_LOCK` 同时被手动「立即同步」等云端命令持有）；
// - 写入连发：在跑 ⇒ 只置 pending，跑完的轮次收口后再补一轮；
// - 交付保证是「尽力而为」：极端窗口下某笔写可能要等下一次触发才上行，
//   但数据绝不丢（本地已落盘），与手机端 pending 标记同语义。

/// 手动同步 / 写后自动上行 / 配对 / 重建 / 压缩 / GC 共用的互斥锁：对象存储云端操作不并发。
static OBJ_SYNC_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 写后上行的调度闸（纯状态机，可单测）：running = 已有任务在跑；pending = 有写等收口。
struct UplinkGate {
    running: AtomicBool,
    pending: AtomicBool,
}

impl UplinkGate {
    const fn new() -> Self {
        Self {
            running: AtomicBool::new(false),
            pending: AtomicBool::new(false),
        }
    }

    /// 写命令到达：空闲 ⇒ 占旗返回 true（调用方 spawn）；在跑 ⇒ 置 pending 返回 false。
    fn arrive(&self) -> bool {
        if self
            .running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return true;
        }
        self.pending.store(true, Ordering::Release);
        false
    }

    /// 一轮同步结束。返回 true = 继续下一轮（收口同步期间落进的写）。
    fn after_run(&self) -> bool {
        if self.pending.swap(false, Ordering::AcqRel) {
            return true; // 同步期间有写进来 ⇒ 直接续跑（旗未放，无竞争）
        }
        // 关门：先放旗再重查。若放旗后仍有 pending 剩余（swap 与放旗之间到达的写），
        // 尝试接管续跑；抢不到 ⇒ 已有新任务在跑，由它兜底（run_sync 是全量，照样覆盖）。
        self.running.store(false, Ordering::Release);
        if self.pending.swap(false, Ordering::AcqRel) {
            return self
                .running
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok();
        }
        false
    }
}

static UPLINK_GATE: UplinkGate = UplinkGate::new();

/// **后台同步的前置门**（`docs/云存储定时存储逻辑.md` §5.2）。
///
/// 三道全过才允许跑：
/// 1. 总开关 `obj.enabled`；
/// 2. 身份完整（`user` / `lib` / `device` 非空）——缺一个都无法构造前缀；
/// 3. **已配对**（`objstate.json` 存在）。这一条是 2026-12-05 审核补的：
///    未配对时 `run_sync` 会走 `probe_target`（`service.rs` 的
///    `!obj_state_file(..).exists()` 分支），定时轮会每 5 分钟在云端白跑一次
///    并记一条失败日志——与「自动触发不打扰」的裁定相悖。
fn background_sync_ready(settings: &wiz_core::config::Settings) -> bool {
    let o = &settings.obj;
    if !o.enabled {
        return false;
    }
    if o.user.trim().is_empty() || o.lib.trim().is_empty() || o.device.trim().is_empty() {
        return false;
    }
    objsvc::obj_state_file(&crate::config::wiz_home()).exists()
}

/// **这一轮有没有「实际变化」**（桌面层的 T7 静默判据，2026-12-05 真机校准）。
///
/// 为什么不能直接用 `SyncOutcome::NoChange`：引擎的 NoChange 还要求
/// `phase_a.requests <= 2`，而真实库每轮固定有 4–5 个 LIST/HEAD 开销
/// （2026-12-05 真机实测：A 请求 4 / B 0 / C 0，什么都没变却判成 `MetadataOnly`）
/// ⇒ 每 5 分钟一行日志，正是裁定③要消掉的噪音。
///
/// 改用**实际产出**判：没有上传提交、没落正文/字节、没折叠任何远端日志记录 ⇒ 无变化。
/// 反过来，任何真实变更都会至少命中其中一条（远端改标题/标签/删除 ⇒ `phase_a.records > 0`；
/// 本地写 ⇒ `committed` 非空）。
fn round_changed(rep: &wiz_core::objstore::ObjSyncReport) -> bool {
    !rep.committed.is_empty()
        || rep.phase_a.records > 0
        || rep.phase_b.notes > 0
        || rep.phase_b.bytes > 0
        || rep.phase_c.notes > 0
}

/// 写后上行的防抖代次：每次写 +1；到点的任务只有仍持最新代次才真正触发
/// ⇒ 连发保存（向导分步写 `case.json` + `note.md`）只跑最后一轮。
static WRITE_GEN: AtomicU64 = AtomicU64::new(0);

/// **写后防抖调度**（§5.3）：库写入命令成功后调用，**不直接同步**。
///
/// 每次写只重置计时器（`WRITE_GEN` 自增 + 一个睡眠任务），`debounce_secs` 内无新写
/// 才真正触发一轮。计时器只在内存：进程在窗口内退出即丢，但本地已落盘，
/// `auto_check_on_start` / 首个定时轮会兜底（不需要 pending 落盘）。
pub fn schedule_write_uplink(app: AppHandle) {
    let gen = WRITE_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    let secs = {
        // 上限 60s：手工把 debounce_secs 改成天文数字时不能让同步永远不来
        let s = app.state::<AppState>().settings.lock().unwrap().clone();
        s.obj.debounce_secs.min(60)
    };
    tauri::async_runtime::spawn(async move {
        if secs > 0 {
            tokio::time::sleep(Duration::from_secs(secs)).await;
        }
        if WRITE_GEN.load(Ordering::Acquire) == gen {
            spawn_background_sync(app, "写后");
        }
    });
}

/// **后台同步的唯一入口**：写后 / 定时 / 启动都走这里。
///
/// 每次都跑同一份全量 `run_sync`（T1），`reason` 只进日志与 `obj-uplink` 事件。
///
/// **静默（T7 / 裁定③）**：`SyncOutcome::NoChange` 时**不写 sync.log、不发事件**——
/// 每 5 分钟一行「无变化」既没用又掩盖真正的失败。有变更照常记录，失败仍必记。
pub fn spawn_background_sync(app: AppHandle, reason: &'static str) {
    {
        let settings = app.state::<AppState>().settings.lock().unwrap().clone();
        if !background_sync_ready(&settings) {
            return; // 未启用 / 未配对：静默退出，不空跑、不记失败
        }
    }
    if !UPLINK_GATE.arrive() {
        return; // 已有同步在跑，本轮写由跑完的轮次收口
    }
    tauri::async_runtime::spawn(async move {
        loop {
            let _g = OBJ_SYNC_LOCK.lock().await;
            let settings = app.state::<AppState>().settings.lock().unwrap().clone();
            let (outcome, maint_log): (
                Result<wiz_core::objstore::ObjSyncReport, String>,
                Option<String>,
            ) = async {
                let ctx = match objsvc::build_context_from_settings(&settings) {
                    Ok(c) => c,
                    Err(e) => return (Err(e), None),
                };
                let rep = match objsvc::run_sync(&ctx, false).await {
                    Ok(r) => r,
                    Err(e) => return (Err(e), None),
                };
                // 机会性维护（压缩 + 回收）：失败绝不影响同步结果（INV6）
                let note = match objsvc::run_auto_maintenance(&ctx).await {
                    Ok(m) => m.summary_line(),
                    Err(e) => Some(format!("自动维护失败：{e}")),
                };
                (Ok(rep), note)
            }
            .await;
            drop(_g);
            if let Some(line) = maint_log {
                crate::commands::append_sync_log(&line);
            }
            match outcome {
                Ok(rep) => {
                    // T7：无实际变化 ⇒ 完全静默（不写日志、不发事件、不提示）。
                    // 判据见 `round_changed`：**不信** `outcome`（真实库每轮都有
                    // 4–5 个 LIST 开销，会把它压成 MetadataOnly）。
                    if round_changed(&rep) {
                        crate::commands::append_sync_log(&format!(
                            "自动同步（{reason}）：{}（A 请求 {} / B 落 {} 篇 / C 提交 {} 篇）",
                            rep.outcome.label(),
                            rep.phase_a.requests,
                            rep.phase_b.notes,
                            rep.phase_c.notes
                        ));
                        let _ = app.emit(
                            "obj-uplink",
                            json!({
                                "ok": true,
                                "reason": reason,
                                "outcome": rep.outcome.label(),
                                "notes": rep.phase_b.notes,
                            }),
                        );
                    }
                }
                Err(e) => {
                    // 失败不是噪音，是排查线索：必记（T3 只禁止弹框）
                    crate::commands::append_sync_log(&format!("自动同步失败（{reason}）: {e}"));
                    let _ = app.emit(
                        "obj-uplink",
                        json!({ "ok": false, "reason": reason, "message": e }),
                    );
                }
            }
            if !UPLINK_GATE.after_run() {
                break;
            }
        }
    });
}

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
    let _g = OBJ_SYNC_LOCK.lock().await; // 与写后自动上行互斥：同一引擎不并发跑 run_sync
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
    let _g = OBJ_SYNC_LOCK.lock().await; // 配对内含 run_sync，与自动上行互斥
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
    let _g = OBJ_SYNC_LOCK.lock().await; // 压缩改写日志段，与自动上行互斥
    let settings = state.settings.lock().unwrap().clone();
    let ctx = objsvc::build_context_from_settings(&settings)?;
    objsvc::run_compact(&ctx).await
}

/// **云端 GC**（M7：三前置 + 可达集物化）
#[tauri::command]
pub async fn obj_gc(
    state: State<'_, AppState>,
) -> Result<wiz_core::objstore::maintain::GcReport, String> {
    let _g = OBJ_SYNC_LOCK.lock().await; // GC 删云端对象，与自动上行互斥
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
    let _g = OBJ_SYNC_LOCK.lock().await; // 重建含全量重上行，与自动上行互斥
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

    /// **后台同步·前置门**（§5.2 审核补的那道）：总开关关 / 身份不全一律不跑。
    ///
    /// 只测两个**短路**分支（不碰磁盘，环境无关）；「已配对才跑」需要真实
    /// `objstate.json`，由真机验收覆盖（文档 §11「未配对时定时轮不跑」）。
    #[test]
    fn test_background_sync_precheck_short_circuits() {
        let mut s = wiz_core::config::Settings::default();
        // 默认配置：身份为空 ⇒ 未配对，不得跑
        assert!(!background_sync_ready(&s), "空身份（未配对）不得跑");
        // 身份齐了但总开关关 ⇒ 同样不得跑（且在碰磁盘之前就返回）
        s.obj.enabled = false;
        s.obj.user = "acme".into();
        s.obj.lib = "9f2c4e18-6b7a-4d31-a5e0-77c1d3b9a204".into();
        s.obj.device = "11111111-2222-4333-8444-555555555555".into();
        assert!(!background_sync_ready(&s), "总开关关不得跑");
    }

    /// **T7 静默判据（2026-12-05 真机校准）**：真实库「什么都没变」的一轮是
    /// A 请求 4–5 / B 0 / C 0 / records 0 —— 必须判成无变化，否则每轮一行日志。
    #[test]
    fn test_round_changed_ignores_request_count() {
        let mut rep = wiz_core::objstore::ObjSyncReport::default();
        rep.phase_a.requests = 5; // 固定 LIST/HEAD 开销，不代表有变化
        assert!(!round_changed(&rep), "只有请求开销 ⇒ 不算变化");

        rep.phase_a.records = 1; // 远端日志记录被折叠 ⇒ 有变更
        assert!(round_changed(&rep), "远端元数据变更必须记日志");
        rep.phase_a.records = 0;

        rep.phase_b.notes = 1;
        assert!(round_changed(&rep), "落了正文 ⇒ 有变更");
        rep.phase_b.notes = 0;

        rep.phase_b.bytes = 12;
        assert!(round_changed(&rep), "落了字节 ⇒ 有变更");
        rep.phase_b.bytes = 0;

        rep.phase_c.notes = 1;
        assert!(round_changed(&rep), "上行提交 ⇒ 有变更");
        rep.phase_c.notes = 0;

        rep.committed.push(("0f254a3b-e40e-446c-a0b4-e32e513e9ee2".into(), 1));
        assert!(round_changed(&rep), "committed 非空 ⇒ 有变更");
    }

    /// **写后自动上行·调度闸**：在跑时不并发（只标 pending），跑完必须收口；
    /// 放旗后可再次 spawn。放宽「在跑也 spawn」= 并发跑两份 run_sync（全库 fold 竞争）。
    #[test]
    fn test_uplink_gate_serializes_and_closes_out_pending() {
        let g = UplinkGate::new();
        assert!(g.arrive(), "空闲：占旗并 spawn");
        assert!(!g.arrive(), "在跑：第二笔只标 pending，不得并发 spawn");
        assert!(g.after_run(), "同步期间有写进来 ⇒ 续跑收口");
        assert!(!g.after_run(), "无 pending ⇒ 放旗结束");
        assert!(g.arrive(), "放旗后可再次 spawn");

        // 放旗后落进的写（关门重查的极端窗口）：残留 pending 必须由下一轮收口
        let g2 = UplinkGate::new();
        assert!(g2.arrive());
        assert!(!g2.after_run(), "无 pending ⇒ 放旗结束");
        g2.pending.store(true, Ordering::SeqCst); // 模拟放旗后到达的一笔写
        assert!(g2.arrive(), "旗已放 ⇒ 新一轮 spawn");
        assert!(g2.after_run(), "新一轮收口残留 pending");
        assert!(!g2.after_run(), "收口完回到空闲");
    }
}
