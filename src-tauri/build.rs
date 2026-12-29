fn main() {
    // @tauri-apps/cli 构建时仍会导出已弃用的 STATIC_VCRUNTIME，tauri-build 2.8+ 为此打
    // "STATIC_VCRUNTIME is deprecated" 警告；该变量只影响 Windows MSVC 的 vcruntime 静态链接，
    // 不导出时 tauri-build 回落读 tauri.conf.json 的 build.windows.staticVCRuntime（默认就是 true），
    // 语义不变，只是消掉噪音警告。（macOS 上本来也与该变量无关）
    std::env::remove_var("STATIC_VCRUNTIME");
    tauri_build::build()
}
