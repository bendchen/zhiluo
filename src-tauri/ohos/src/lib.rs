//! wiz-ohos —— 鸿蒙 NAPI 桥（定稿 §4.3 / R4 / R7；V3.11 写路径 2026-12-02）
//!
//! **状态：V3.11（A2 翻案）**。这一层只做「翻译」，不做判断：
//! 不允许出现任何 md5 / revision / 闩 / 冲突 / 路径新鲜度比较。
//!
//! 已落地：
//! - 3 个 `#[no_mangle]` C ABI 导出：`wiz_call` / `wiz_blob` / `wiz_free`（§8.3 的白名单面）；
//! - 39 条方法分发表（29 读/下行/配置 + 10 写路径），**正向白名单单测**；
//!   2026-12-26 起 +2 条手机端维护（`obj_compact` / `obj_gc`）= 41 条；
//! - 写方法判断全在 `wiz_core::library`（写三律/锁/清单事务/索引增量），桥只转发；
//! - 上行走 `obj_sync`（A→fold→B→相位 C），与桌面同一判定表；
//! - 依旧不进表：`sync_up`（旧引擎）、`obj_rebuild`/`obj_fetch_up`
//!   （桌面维护）、`import_to_library`、`add_attachment`。
//!
//! **P2 真机已验（2026-11-06）**：ArkTS `import wiz from 'libwiz_ohos.so'` 调通
//! `init` / `settings_get`，真机返回正确 JSON。关键修复是链接 `libace_napi.z.so`
//! （缺了会报 `relocating failed: symbol not found: napi_get_value_string_utf8`），
//! 以及 `nm_modname` 必须是 `wiz_ohos`（与 `libwiz_ohos.so` 对应）。

use std::ffi::{c_char, c_void, CStr};
use std::io::BufRead;
use std::sync::OnceLock;

// ================================================================ 方法分发表

/// 一期全部桥方法 + V3.11 写路径（A2 翻案，2026-12-02）。加新方法必须同时加进
/// `ALLOWED_METHODS`，否则单测红。
pub const METHODS: &[&str] = &[
    "init",
    "settings_get",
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
    "sync_status",
    "sync_progress",
    "sync_log_tail",
    "library_status",
    "library_check",
    "tree",
    "notes",
    "note_detail",
    "note_document",
    "note_source",
    "zip_entry",
    "search",
    "get_search_history",
    "clear_search_history",
    "note_fetch",
    "note_fetch_status",
    // ---- 写路径（V3.11）：判据全在 core::library，桥仍只做转发 ----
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
    // ---- 手机端维护（2026-12-26）：自己的日志段只能自己清 ----
    "obj_compact",
    "obj_gc",
];

/// 正向白名单：**只列举允许的方法**。V3.11 起写方法进表（A2 翻案）；
/// 依旧挡在门外：旧引擎上行 `sync_up`、桌面独占入口 `obj_rebuild` /
/// `obj_fetch_up`、`import_to_library`、`add_attachment`（图片走 `add_note_image_data`）。
const ALLOWED_METHODS: &[&str] = &[
    "init",
    "settings_get",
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
    "sync_status",
    "sync_progress",
    "sync_log_tail",
    "library_status",
    "library_check",
    "tree",
    "notes",
    "note_detail",
    "note_document",
    "note_source",
    "zip_entry",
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

/// V3.11：手机端开放写路径，角色改为 writer（与桌面同一判定表，经 `obj_sync` 上行）。
pub const ROLE: &str = "writer";

static BOOTSTRAPPED: OnceLock<()> = OnceLock::new();

fn err_json(code: &str, msg: &str) -> String {
    serde_json::json!({"err": {"code": code, "message": msg}}).to_string()
}

fn ok_json(v: serde_json::Value) -> String {
    serde_json::json!({"ok": v}).to_string()
}

/// 分发表本体。所有方法先过白名单；未接线的方法返回 `NOT_WIRED`（不静默假成功）。
fn dispatch(method: &str, args_json: &str) -> String {
    if !ALLOWED_METHODS.contains(&method) {
        return err_json("METHOD_NOT_FOUND", &format!("方法不存在：{method}"));
    }
    let args: serde_json::Value = serde_json::from_str(args_json).unwrap_or_default();
    match method {
        // ---- 已接线（无副作用，可安全在骨架阶段落地）----
        "init" => do_init(&args),
        "settings_get" => do_settings_get(),
        "sync_status" => do_sync_status(),
        "sync_log_tail" => do_sync_log_tail(&args),
        "library_status" => do_library_status(),

        // ---- 其余 15 条全部转发 core::api（判断在 core，桥只做翻译）----
        _ => match wiz_core::api::call(method, &args) {
            Ok(v) => ok_json(v),
            Err(e) => {
                let (code, msg) = split_err(&e);
                err_json(&code, &msg)
            }
        },
    }
}

/// core 的错误串形如 `CODE: 说明`，拆成结构化字段供 UI 的中文文案表匹配；
/// 无分隔符时整串当 code（绝不丢原始串，P0-4 要求保留便于对日志）。
fn split_err(e: &str) -> (String, String) {
    match e.find(": ") {
        Some(i) => (e[..i].to_string(), e[i + 2..].to_string()),
        None => (e.to_string(), e.to_string()),
    }
}

/// R3/C5：ohos 没有 keyring，先注入文件型 SecretStore。
/// ⚠️ 一期为可运行性采用明文文件（app 沙箱内、user 为 16 位 hex）；
/// **P4 必须换成 Asset Store Kit**（定稿 §4.2 / R3）。
struct FileSecretStore { home: std::path::PathBuf }

impl wiz_core::credential::SecretStore for FileSecretStore {
    fn read(&self, user: &str) -> Result<String, String> {
        std::fs::read_to_string(self.home.join("secrets").join(user))
            .map_err(|_| "SYNC_NO_CREDENTIAL: 本机没有该配置的密钥，请重新输入".into())
    }
    fn store(&self, user: &str, secret: &str) -> Result<(), String> {
        if secret.is_empty() {
            return Err("SYNC_CONFIG_INVALID: secret key 不能为空".into());
        }
        let dir = self.home.join("secrets");
        std::fs::create_dir_all(&dir).map_err(|e| format!("SYNC_CREDENTIAL_IO: {e}"))?;
        std::fs::write(dir.join(user), secret).map_err(|e| format!("SYNC_CREDENTIAL_IO: {e}"))
    }
    fn delete(&self, user: &str) -> Result<(), String> {
        let _ = std::fs::remove_file(self.home.join("secrets").join(user));
        Ok(())
    }
    fn delete_if_exists(&self, user: &str) -> bool {
        std::fs::remove_file(self.home.join("secrets").join(user)).is_ok()
    }
}

fn do_init(args: &serde_json::Value) -> String {
    let files_dir = args.get("filesDir").and_then(|v| v.as_str()).unwrap_or("");
    if files_dir.is_empty() {
        return err_json("INIT_NO_FILESDIR", "init 必须传 filesDir（手机沙箱根）");
    }
    let root = std::path::Path::new(files_dir);
    // R2 / §9 边界 2：库根固定 filesDir/wizlib；派生数据根单独放 filesDir/wizhome。
    // set_wiz_home 只允许一次 ⇒ 重复 init 视作幂等成功（BOOTSTRAPPED 挡住第二次注入）。
    if BOOTSTRAPPED.set(()).is_ok() {
        let home = root.join("wizhome");
        if let Err(e) = wiz_core::config::set_wiz_home(home.clone()) {
            return err_json("INIT_HOME_FAILED", &e);
        }
        if let Err(e) = wiz_core::credential::set_secret_store(Box::new(FileSecretStore { home })) {
            return err_json("INIT_CREDENTIAL_FAILED", &e);
        }
        // R2：库根固定 filesDir/wizlib；A3 默认按需下载（设置里可切全量）。
        let mut cfg = wiz_core::config::load_settings();
        if cfg.library_dir.as_deref().unwrap_or("").is_empty() {
            cfg.library_dir = Some(root.join("wizlib").to_string_lossy().to_string());
            cfg.sync.role = ROLE.to_string();
            cfg.sync.download_policy = "on_demand".to_string();
            if let Err(e) = wiz_core::config::save_settings(&cfg) {
                return err_json("INIT_SETTINGS_FAILED", &e);
            }
        }
    }
    ok_json(serde_json::json!({
        "role": ROLE,
        "library_dir": root.join("wizlib").to_string_lossy(),
        "wiz_home": root.join("wizhome").to_string_lossy(),
    }))
}

fn do_settings_get() -> String {
    let s = wiz_core::config::load_settings();
    let mut v = serde_json::to_value(&s).unwrap_or_default();
    // 强制 reader：即便 settings.json 里写的是 writer，手机端也不改口。
    if let Some(sync) = v.get_mut("sync").and_then(|x| x.as_object_mut()) {
        sync.insert("role".to_string(), serde_json::json!(ROLE));
    }
    ok_json(v)
}

fn do_sync_status() -> String {
    let s = wiz_core::config::load_settings();
    ok_json(serde_json::json!({
        "enabled": s.sync.enabled,
        "role": ROLE,
        "initialized": s.sync.initialized,
        "download_policy": s.sync.download_policy,
    }))
}

fn do_sync_log_tail(args: &serde_json::Value) -> String {
    let n = args.get("n").and_then(|v| v.as_u64()).unwrap_or(50).clamp(1, 200) as usize;
    let path = wiz_core::config::wiz_home().join("sync.log");
    let lines: Vec<String> = match std::fs::File::open(&path) {
        Ok(f) => std::io::BufReader::new(f)
            .lines()
            .map_while(Result::ok)
            .collect(),
        Err(_) => Vec::new(),
    };
    let tail = lines.iter().rev().take(n).rev().cloned().collect::<Vec<_>>();
    ok_json(serde_json::json!({ "lines": tail, "path": path.to_string_lossy() }))
}

fn do_library_status() -> String {
    // 只读探测：清单 export.db 可读才算 ready（沿用桌面三态口径，零写）。
    let s = wiz_core::config::load_settings();
    let dir = s.library_dir.as_deref().unwrap_or("");
    let kind = if dir.is_empty() {
        "unset"
    } else if !std::path::Path::new(dir).join("export.db").is_file() {
        "no_manifest"
    } else {
        "ready"
    };
    ok_json(serde_json::json!({ "library_kind": kind, "library_dir": dir }))
}

// ================================================================ 统一缓冲区

/// `wiz_call`（字符串）与 `wiz_blob`（二进制）共用一种分配，
/// 所以 `wiz_free` 只需要一个实现。内存布局：`[len: usize][data…][\0]`。
#[repr(C)]
struct WizBuf {
    len: usize,
}

fn buf_layout(len: usize) -> std::alloc::Layout {
    std::alloc::Layout::from_size_align(
        std::mem::size_of::<WizBuf>() + len + 1,
        std::mem::align_of::<WizBuf>(),
    )
    .expect("缓冲区长度溢出")
}

fn alloc_buf(bytes: &[u8]) -> *mut c_void {
    let layout = buf_layout(bytes.len());
    unsafe {
        let base = std::alloc::alloc(layout) as *mut WizBuf;
        if base.is_null() {
            return std::ptr::null_mut();
        }
        (*base).len = bytes.len();
        let data = (base as *mut u8).add(std::mem::size_of::<WizBuf>());
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
        *data.add(bytes.len()) = 0; // 让字符串调用方可以当 C 字符串读
        data as *mut c_void
    }
}

fn free_buf(p: *mut c_void) {
    if p.is_null() {
        return;
    }
    unsafe {
        let base = (p as *mut u8).sub(std::mem::size_of::<WizBuf>()) as *mut WizBuf;
        let len = (*base).len;
        std::alloc::dealloc(base as *mut u8, buf_layout(len));
    }
}

// ================================================================ 3 个 C ABI 导出

/// `wiz_call(method, args_json) -> JSON 字符串`，堆分配，调用方用 `wiz_free` 释放。
///
/// # Safety
/// 两个入参必须是以 NUL 结尾的合法 C 字符串指针（或 NULL）。
#[no_mangle]
pub unsafe extern "C" fn wiz_call(method: *const c_char, args_json: *const c_char) -> *mut c_char {
    let run = || -> String {
        if method.is_null() || args_json.is_null() {
            return err_json("BAD_ARGUMENT", "method / args_json 不能为 NULL");
        }
        let m = CStr::from_ptr(method).to_string_lossy();
        let a = CStr::from_ptr(args_json).to_string_lossy();
        dispatch(&m, &a)
    };
    // native 崩溃的一半来自 panic 越过 FFI 边界；一律兜成 JSON 错误。
    let out = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(s) => s,
        Err(_) => err_json("NATIVE_PANIC", "桥内部 panic，已拦截"),
    };
    alloc_buf(out.as_bytes()) as *mut c_char
}

/// `wiz_blob(guid, path, out_len) -> 二进制`，堆分配，调用方用 `wiz_free` 释放。
/// 转发 `wiz_core::api::blob`（包内 `index_files/` 条目）；错误返回 NULL + len=0。
///
/// # Safety
/// guid / path 必须是合法 C 字符串；out_len 必须是可写指针（可为 NULL）。
#[no_mangle]
pub unsafe extern "C" fn wiz_blob(
    guid: *const c_char,
    path: *const c_char,
    out_len: *mut i32,
) -> *mut c_void {
    if !out_len.is_null() {
        *out_len = 0;
    }
    let run = || -> Result<Vec<u8>, String> {
        if guid.is_null() || path.is_null() {
            return Err("BAD_ARGUMENT".into());
        }
        let g = CStr::from_ptr(guid).to_string_lossy();
        let p = CStr::from_ptr(path).to_string_lossy();
        wiz_core::api::blob(&g, &p)
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(Ok(bytes)) => {
            if !out_len.is_null() {
                *out_len = bytes.len() as i32;
            }
            alloc_buf(&bytes)
        }
        _ => std::ptr::null_mut(),
    }
}

/// 释放 `wiz_call` / `wiz_blob` 返回的缓冲区。对 NULL 幂等。
///
/// # Safety
/// p 必须是本模块 `alloc_buf` 返回的指针，且只释放一次。
#[no_mangle]
pub unsafe extern "C" fn wiz_free(p: *mut c_void) {
    free_buf(p);
}

// ================================================================ NAPI 注册（只在 ohos target）

#[cfg(target_env = "ohos")]
mod napi {
    use super::*;

    type NapiEnv = *mut c_void;
    type NapiValue = *mut c_void;
    type NapiCallbackInfo = *mut c_void;
    type NapiStatus = i32;
    type NapiCallback = unsafe extern "C" fn(NapiEnv, NapiCallbackInfo) -> NapiValue;

    /// 照 SDK `native/sysroot/usr/include/node_api.h:40-48` 抄写，字段顺序不可改。
    #[repr(C)]
    struct NapiModule {
        nm_version: i32,
        nm_flags: u32,
        nm_filename: *const c_char,
        nm_register_func: NapiCallbackInit,
        nm_modname: *const c_char,
        nm_priv: *mut c_void,
        reserved: [*mut c_void; 4],
    }
    type NapiCallbackInit = unsafe extern "C" fn(NapiEnv, NapiValue) -> NapiValue;
    unsafe impl Sync for NapiModule {}

    extern "C" {
        fn napi_module_register(module: *const NapiModule);
        fn napi_create_function(
            env: NapiEnv,
            name: *const c_char,
            length: usize,
            cb: NapiCallback,
            data: *mut c_void,
            result: *mut NapiValue,
        ) -> NapiStatus;
        fn napi_set_named_property(
            env: NapiEnv,
            object: NapiValue,
            name: *const c_char,
            value: NapiValue,
        ) -> NapiStatus;
        fn napi_get_cb_info(
            env: NapiEnv,
            info: NapiCallbackInfo,
            argc: *mut usize,
            argv: *mut NapiValue,
            this_arg: *mut NapiValue,
            data: *mut *mut c_void,
        ) -> NapiStatus;
        fn napi_get_value_string_utf8(
            env: NapiEnv,
            value: NapiValue,
            buf: *mut c_char,
            bufsize: usize,
            result: *mut usize,
        ) -> NapiStatus;
        fn napi_create_string_utf8(
            env: NapiEnv,
            s: *const c_char,
            length: usize,
            result: *mut NapiValue,
        ) -> NapiStatus;
        fn napi_create_arraybuffer(
            env: NapiEnv,
            length: usize,
            data: *mut *mut c_void,
            result: *mut NapiValue,
        ) -> NapiStatus;
    }

    /// ELF 构造函数：.so 被 dlopen 时由加载器调用，向 NAPI 运行时注册模块。
    /// ⚠️ OHOS 是否确实扫描 `.init_array` 属 **P2 待真机验证**，静态可编过不代表已验。
    #[used]
    #[link_section = ".init_array"]
    static NAPI_CTOR: unsafe extern "C" fn() = register_module;

    static NAPI_MODULE: NapiModule = NapiModule {
        nm_version: 1, // node_api.h:50 NAPI_MODULE_VERSION
        nm_flags: 0,
        nm_filename: c"libwiz_ohos.so".as_ptr(),
        nm_register_func: init_exports,
        // OHOS 加载器用「去掉 lib 前缀与 .so 后缀」的名字匹配 nm_modname：
        // `import wiz from 'libwiz_ohos.so'` ⇒ 必须是 "wiz_ohos"，不能是 "wiz"。P2 真机核对。
        nm_modname: c"wiz_ohos".as_ptr(),
        nm_priv: std::ptr::null_mut(),
        reserved: [std::ptr::null_mut(); 4],
    };

    unsafe extern "C" fn register_module() {
        napi_module_register(&NAPI_MODULE);
    }

    unsafe fn make_string(env: NapiEnv, s: &str) -> NapiValue {
        let mut out: NapiValue = std::ptr::null_mut();
        napi_create_string_utf8(env, s.as_ptr() as *const c_char, s.len(), &mut out);
        out
    }

    unsafe fn arg_string(env: NapiEnv, v: NapiValue) -> String {
        let mut len = 0usize;
        napi_get_value_string_utf8(env, v, std::ptr::null_mut(), 0, &mut len);
        let mut buf = vec![0u8; len + 1];
        let mut written = 0usize;
        napi_get_value_string_utf8(
            env,
            v,
            buf.as_mut_ptr() as *mut c_char,
            buf.len(),
            &mut written,
        );
        String::from_utf8_lossy(&buf[..written]).into_owned()
    }

    unsafe fn two_args(env: NapiEnv, info: NapiCallbackInfo) -> Option<(String, String)> {
        let mut argc = 2usize;
        let mut argv = [std::ptr::null_mut(); 2];
        napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        if argc < 2 {
            return None;
        }
        Some((arg_string(env, argv[0]), arg_string(env, argv[1])))
    }

    unsafe extern "C" fn js_wiz_call(env: NapiEnv, info: NapiCallbackInfo) -> NapiValue {
        let Some((m, a)) = two_args(env, info) else {
            return make_string(env, &err_json("BAD_ARGUMENT", "wizCall 需要 (method, argsJson)"));
        };
        let cm = std::ffi::CString::new(m).unwrap_or_default();
        let ca = std::ffi::CString::new(a).unwrap_or_default();
        let p = wiz_call(cm.as_ptr(), ca.as_ptr());
        let s = if p.is_null() {
            err_json("OUT_OF_MEMORY", "返回值分配失败")
        } else {
            let s = CStr::from_ptr(p).to_string_lossy().into_owned();
            wiz_free(p as *mut c_void);
            s
        };
        make_string(env, &s)
    }

    unsafe extern "C" fn js_wiz_blob(env: NapiEnv, info: NapiCallbackInfo) -> NapiValue {
        let Some((g, pth)) = two_args(env, info) else {
            return make_string(env, &err_json("BAD_ARGUMENT", "wizBlob 需要 (guid, path)"));
        };
        let cg = std::ffi::CString::new(g).unwrap_or_default();
        let cp = std::ffi::CString::new(pth).unwrap_or_default();
        let mut len = 0i32;
        let blob = wiz_blob(cg.as_ptr(), cp.as_ptr(), &mut len);
        let mut data: *mut c_void = std::ptr::null_mut();
        let mut out: NapiValue = std::ptr::null_mut();
        if len > 0 && !blob.is_null() {
            napi_create_arraybuffer(env, len as usize, &mut data, &mut out);
            if !data.is_null() {
                std::ptr::copy_nonoverlapping(blob as *const u8, data as *mut u8, len as usize);
            }
            wiz_free(blob);
        } else {
            napi_create_arraybuffer(env, 0, &mut data, &mut out);
        }
        out
    }

    /// 注册 2 个 JS 方法。`wiz_free` 只作为 C ABI 导出供桥内部使用，
    /// **不暴露给 ArkTS**（把裸指针交给 JS 是 native 崩溃高发区，P2 探针纪律）。
    unsafe extern "C" fn init_exports(env: NapiEnv, exports: NapiValue) -> NapiValue {
        let mut f: NapiValue = std::ptr::null_mut();
        napi_create_function(env, c"wizCall".as_ptr(), 7, js_wiz_call, std::ptr::null_mut(), &mut f);
        napi_set_named_property(env, exports, c"wizCall".as_ptr(), f);
        let mut b: NapiValue = std::ptr::null_mut();
        napi_create_function(env, c"wizBlob".as_ptr(), 7, js_wiz_blob, std::ptr::null_mut(), &mut b);
        napi_set_named_property(env, exports, c"wizBlob".as_ptr(), b);
        exports
    }
}

// ================================================================ 宿主机单测

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    /// §8.3：正向白名单断言。加方法必须同时改 METHODS 与 ALLOWED_METHODS。
    #[test]
    fn method_table_is_positive_whitelist() {
        // 2026-12-02：V3.11 写路径 9 方法进表（29 读 + 9 写）；
        // 2026-12-26：手机端维护 obj_compact / obj_gc 进表（+2 = 41）。
        assert_eq!(METHODS.len(), 41, "方法表面积变化必须同步改白名单与文档");
        assert_eq!(ALLOWED_METHODS.len(), 41);
        for m in METHODS {
            assert!(
                ALLOWED_METHODS.contains(m),
                "方法 `{m}` 不在正向白名单里，禁止上线"
            );
        }
        for m in ["obj_compact", "obj_gc"] {
            assert!(METHODS.contains(&m), "{m} 必须在手机端方法表里（自己的日志段自己清）");
        }
        assert_eq!(ROLE, "writer", "V3.11 起手机端开放写路径（A2 翻案）");
    }

    /// §8.4 第 4 项：仍禁止的方法不是「被 UI 藏起来」，是根本不在分发表。
    #[test]
    fn write_methods_are_not_dispatched() {
        for forbidden in [
            // 旧引擎上行：手机只走对象存储引擎
            "sync_up",
            "bootstrap_export",
            "import_to_library",
            "add_attachment",
            // 桌面独占维护（手机端只开放 compact / gc）
            "obj_rebuild",
            "obj_fetch_up",
        ] {
            let m = CString::new(forbidden).unwrap();
            let a = CString::new("{}").unwrap();
            let p = unsafe { wiz_call(m.as_ptr(), a.as_ptr()) };
            assert!(!p.is_null());
            let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
            unsafe { wiz_free(p as *mut c_void) };
            assert!(s.contains("METHOD_NOT_FOUND"), "{forbidden} 竟被分发：{s}");
        }
    }

    /// V3.11：写方法必须真的能穿过桥转发到 core（防白名单与 core 分发脱节）。
    /// 判据同 core 侧：错误码不是 METHOD_NOT_FOUND 即视为命中。
    /// ⚠️ `obj_sync` 有真实副作用（测试机配置可能指向真实桶），**不在实际分发之列**，
    /// 只核对白名单（method_table_is_positive_whitelist 已覆盖）。
    #[test]
    fn write_methods_reach_core() {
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
            let mm = CString::new(m).unwrap();
            let a = CString::new("{}").unwrap();
            let p = unsafe { wiz_call(mm.as_ptr(), a.as_ptr()) };
            assert!(!p.is_null());
            let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
            unsafe { wiz_free(p as *mut c_void) };
            assert!(
                !s.contains("METHOD_NOT_FOUND"),
                "{m} 在桥白名单里但 core 不认：{s}"
            );
        }
    }

    #[test]
    fn null_args_do_not_cross_ffi_as_panic() {
        let a = CString::new("{}").unwrap();
        let p = unsafe { wiz_call(std::ptr::null(), a.as_ptr()) };
        let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
        unsafe { wiz_free(p as *mut c_void) };
        assert!(s.contains("BAD_ARGUMENT"));
    }

    #[test]
    fn free_is_idempotent_on_null() {
        unsafe { wiz_free(std::ptr::null_mut()) };
    }
}
