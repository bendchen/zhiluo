//! wiz_core::objstore —— **对象存储同步引擎**（`docs/对象存储开发定稿V2.md`，2026-11-10）
//!
//! 这是**下一代引擎**，与 `sync.rs`（旧的角色模型 + manifest 单一真相）是**两套独立系统**：
//! 定稿 §14 明确「不迁移旧格式」「元数据承载层 45% 重写」「角色模型消失」。
//! 本模块按定稿的 **M0–M4 + M7** 落地清单实现，公共 API 见 [`engine`]。
//!
//! ## 模块地图
//!
//! | 模块 | 落地清单 | 规格位置 |
//! | --- | --- | --- |
//! | [`prefix`] | **M0** 前缀校验 + 键布局 | §3 / H1 / INV10 |
//! | [`model`] | 文件树、tree id、路径安全、NFC | §3.3 / S4 |
//! | [`record`] | **M2** 日志记录 v2（`base_tree` / `conflicts[]`） | §3.2 |
//! | [`canonical`] | **M1** 规范序 / 折叠 / 合并 / 差异保全 / 重裁决 | §5.1–§5.4 / §5.7 |
//! | [`snapshot`] | **M3** 快照 v3（逐篇 rev + `groups[].winner/cands`） | §3.4 / INV20 / INV21 |
//! | [`state`] | 本地同步状态（base / 水位 / 镜像 / outbox） | §3.1 §4.1 §4.4 |
//! | [`engine`] | **M4** 三相位 A/B/C + 判定表 + 墓碑 + 复活 | §4 §5.5 |
//! | [`maintain`] | **M7** 压缩 + GC（三前置） | §8.2 §8.3 |
//!
//! ## 五条纪律（来自定稿的教训，代码里必须守）
//!
//! 1. **正确性不依赖任何条件写**（INV19）⇒ `blobs/` `trees/` 内容寻址覆盖写无害；
//!    `devices/{dev}/*` 本设备独占 ⇒ 上行永不 412；`snapshot/latest.json` 是纯缓存。
//! 2. **规范序只用 `(rev, device_id 原始 16 字节)`**（INV13）：`ts` 绝不参与裁决，
//!    也**不得**作任何 age 判据的基准（INV24 ⇒ age 一律取服务端 `Last-Modified`）。
//! 3. **折叠是纯函数**（INV12）：增量、全量重放、冷启动重建共用同一个 `fold`，
//!    结果只依赖**记录集合**，与到达顺序无关。
//! 4. **规范状态 = 折叠结果**，不由任何一台设备裁决（决策 6）⇒ 不存在「远端」这个概念。
//! 5. **铸版不得早于相位 A 完成**（PRE / INV17）：这是整套设计承重最大的一条。

pub mod canonical;
pub mod engine;
pub mod history;
pub mod local;
pub mod maintain;
pub mod model;
pub mod params;
pub mod prefix;
pub mod record;
pub mod service;
pub mod snapshot;
pub mod state;

pub use engine::{ObjSyncEngine, ObjSyncReport, SyncOutcome};
pub use service::{ObjProbe, PairReport};
pub use prefix::{CloudPrefix, ObjConfig};
