//! 从命令层搬来的两个公共设施（定稿 C1/C2，函数体一字不改）。
//! 搬到这里之后，core 不再有任何 `crate::commands::` 反向依赖。

/// 同步日志（§6.3 硬约束：失败不弹框，只追加 sync.log；>1 MB 滚动保留一份）
pub fn append_sync_log(msg: &str) {
    use std::io::Write;
    let dir = crate::config::wiz_home();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("sync.log");
    // 滚动：超过 1 MB → 改名 sync.log.1 重新开始
    if let Ok(m) = std::fs::metadata(&path) {
        if m.len() > 1024 * 1024 {
            let _ = std::fs::rename(&path, dir.join("sync.log.1"));
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let ts = crate::manifest::format_utc(std::time::SystemTime::now());
        let _ = writeln!(f, "[{ts}] {msg}");
    }
}

/// spawn_blocking 的统一包装（D8 混合模型：本地重 I/O 一律离开 async 线程）。
/// 原实现走 `tauri::async_runtime`；core 改用 tokio 原生，行为等价（Tauri 命令本来就跑在 tokio runtime 上）。
pub async fn spawn_blocking<T, F>(task: F) -> Result<T, String>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(task)
        .await
        .map_err(|e| format!("spawn_blocking: {e}"))
}
