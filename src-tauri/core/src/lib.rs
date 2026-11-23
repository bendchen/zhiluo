//! wiz-core —— 知络 平台无关核心（定稿 §4.1）
//!
//! 依赖方向单向：`app(Tauri) -> core`、`ohos(NAPI) -> core`、`cli -> app -> core`。
//! **core 不得反向依赖任何壳**；云同步判据（闩 / 水位 / synced_revision / 冲突三条件）
//! 全部只在这份代码里，抽取过程零判据改动。

/// 定义一个「编译一次、进程内复用」的 Regex 访问器。
/// 正则编译开销很大（Unicode 大小写折叠尤其），绝不能放在逐篇循环里。
macro_rules! regex_of {
    ($name:ident, $pat:expr) => {
        fn $name() -> &'static ::regex::Regex {
            static RE: ::std::sync::OnceLock<::regex::Regex> = ::std::sync::OnceLock::new();
            RE.get_or_init(|| ::regex::Regex::new($pat).expect("非法正则"))
        }
    };
}

pub mod util;

pub mod api;
pub mod casedict;
pub mod caseindex;
pub mod config;
pub mod credential;
pub mod export;
pub mod extract;
pub mod history;
pub mod indexer;
pub mod library;
pub mod local_state;
pub mod manifest;
pub mod md;
pub mod objstore;
pub mod sandbox;
pub mod search;
pub mod store;
pub mod sync;
pub mod verify;
pub mod zipserve;
