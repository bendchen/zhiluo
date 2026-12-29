// 对象存储同步的前端类型与纯逻辑（**零 Vue / 零 Tauri 依赖** ⇒ 可被 node:test 直接测）。
//
// ## 为什么单独成文件
//
// 这里放「读 Rust 报告」的**结构**与**文案**。结构必须与 Rust 的 serde 输出**逐字段对齐** ——
// 后端改了字段名而前端没跟上 ⇒ 界面显示 `undefined` 且**不报任何错**（最坏的一类静默失败）。
//
// ⇒ 后端有单测钉住 JSON 形状（`test_obj_sync_report_json_shape_is_stable`），
//    前端有单测钉住解析（`tests/objstore.test.mjs`）—— **两边必须同时改**。

// ============================================================ 对象存储同步（下一代引擎）
//
// 与旧引擎（`Settings.sync` + `run_sync`）**完全独立**：独立配置段、独立状态文件、
// 独立告警码、两套命令互不调用。规格见 `docs/对象存储开发定稿V2.md`。

/** 对象存储配置（与 Rust `config::ObjSyncSettings` 对齐） */
export interface ObjSyncSettings {
  /** 总开关；false 时一切对象存储动作都不发生 */
  enabled: boolean
  /** 服务地址（阿里云 OSS / Ceph RGW / MinIO）；无 scheme 时按 https 处理 */
  endpoint: string
  /** bucket 名 */
  bucket: string
  region: string
  /** 路径风格（Ceph RGW / MinIO 建议 true；阿里云 OSS 用 false） */
  path_style: boolean
  /** Access Key ID（非敏感，可落盘） */
  access_key_id: string
  /** 钥匙串条目名（= `endpoint|bucket|user|lib` 哈希前 16 位；由后端算） */
  credential_user: string
  /** **账号 ID `{user}`**（H1 硬约束：英文 ID，不是昵称） */
  user: string
  /** **库 ID `{lib}`**（uuid v4） */
  lib: string
  /** **设备 ID `{dev}`**（uuid v4；重装 = 新 uuid，绝不复用） */
  device: string
  /** 设备展示名（**不进任何 key**） */
  device_name: string
  /** 启动时自动同步一次（默认 true；**手机端不消费**，见定时同步设计稿裁定④/⑤） */
  auto_check_on_start: boolean
  /** 写后防抖（秒） */
  debounce_secs: number
  /** 定时同步周期（秒）；0 = 关闭，合法区间 60–86400（默认 60 = 1 分钟） */
  auto_sync_interval_secs: number
}

/** 配置视图（与 Rust `obj_commands::ObjSyncConfigView` 对齐） */
export interface ObjSyncConfigView {
  config: ObjSyncSettings
  /** 钥匙串里是否已有本配置的凭据 */
  credential_set: boolean
  /** 身份（user/lib/device）是否齐备 */
  identity_ready: boolean
  /** 本地同步状态文件是否存在 */
  state_exists: boolean
}

/**
 * 保存配置的结果（与 Rust `obj_commands::ObjSaveReport` 对齐）。
 *
 * `stale_credential` = 换桶 / 换前缀 / 换库后被弃用的旧凭据条目名。旧条目**不会自动删**
 * （同一 endpoint|bucket 可能还有别的库在用），由用户在设置页点「清理旧凭据」显式删除。
 */
export interface ObjSaveReport {
  stale_credential: string | null
}

/** 连接测试（与 Rust `obj_commands::ObjConnTest` 对齐） */
export interface ObjConnTest {
  ok: boolean
  latency_ms: number
  can_read: boolean
  can_write: boolean
  /** 服务端时钟（INV24 的时间基准；null = 不可用） */
  server_now: number | null
  message: string
}

/**
 * 探测结果（与 Rust `objstore::service::ObjProbe` 对齐，定稿 §5.5 J1）。
 *
 * **只读 `action`**：五态矩阵由后端派生，前端 / CLI / 移动端一律不得自行重算
 * （P1-3 的教训：判定写在 UI 里，CLI 绕过去就把笔记写进别人的桶）。
 */
export interface ObjProbe {
  /** 派生动作，唯一权威字段 */
  action: 'publish' | 'pair_first' | 'incremental' | 'pair_reset' | 'reject' | string
  /** 云端维度：`empty` / `ours` / `foreign` */
  cloud: string
  /** 本地维度：`none` / `same` / `other` */
  local: string
  /** 兼容字段（`action` 的一维投影）：`publish` / `pair` / `incremental` / `reject` */
  kind: string
  cloud_objects: number
  bucket_objects: number
  cloud_devices: string[]
  has_snapshot: boolean
  local_state_exists: boolean
  same_identity: boolean
  /** 改配置指向已有数据 ⇒ 需清本地冷启动（= `action === 'pair_reset'`） */
  need_reset_local: boolean
  /** 本地清单篇数（只用于配对确认文案） */
  local_notes: number
  /** 云端为空但本机同步状态还记着内容 ⇒ 发布前必须先重置同步状态（D-10） */
  state_stale: boolean
  message: string
}

/** 配对执行结果（与 Rust `objstore::PairReport` 对齐） */
export interface PairReport {
  action: string
  /** 清掉的本地篇数（进回收站） */
  cleared: number
  /** 是否清掉了本地同步状态 */
  state_reset: boolean
  sync: ObjSyncReport
}

/** 动作的人话（UI 只用于展示，判定仍只看 `action`） */
export function objActionText(action: string): string {
  switch (action) {
    case 'publish':
      return '发布（云端为空，本机上行）'
    case 'incremental':
      return '增量同步（已配对，不会清空本地）'
    case 'pair_first':
      return '首配对（云端已有数据）'
    case 'pair_reset':
      return '改指向已有数据（需确认清空本地）'
    case 'reject':
      return '拒绝（目标位置不是本软件的数据）'
    default:
      return action
  }
}

/** 单相位统计（与 Rust `objstore::engine::PhaseStats` 对齐） */
export interface ObjPhaseStats {
  requests: number
  bytes: number
  segments: number
  records: number
  notes: number
}

/** 告警（附录 C 的 10 个码） */
export interface ObjAlarm {
  code: string
  severity: 'High' | 'Medium' | 'Low' | 'Info' | string
  message: string
}

/**
 * 同步结果（与 Rust `objstore::ObjSyncReport` 对齐）。
 *
 * `outcome` 是 serde 的**外标记**枚举：单元变体是字符串（`"NoChange"`），
 * 带字段变体是对象（`{ Committed: { notes: 3 } }`）。
 */
export type ObjOutcome =
  | 'NoChange'
  | 'MetadataOnly'
  | 'ColdStart'
  | { Committed: { notes: number } }

export interface ObjSyncReport {
  outcome: ObjOutcome
  phase_a: ObjPhaseStats
  phase_b: ObjPhaseStats
  phase_c: ObjPhaseStats
  /** 崩溃恢复重放冻结段的统计（通常 0 请求） */
  recovered: ObjPhaseStats
  alarms: ObjAlarm[]
  /** 本次提交的篇清单（guid + 铸出的 rev） */
  committed: [string, number][]
}

/** 压缩报告（与 Rust `objstore::maintain::CompactReport` 对齐） */
export interface ObjCompactReport {
  skipped: boolean
  reason: string
  snapshot_hash: string | null
  coverage: Record<string, number>
  pruned: string[]
  segments: number
  records: number
  /** 本轮删除的自己的已覆盖旧日志段数 */
  deleted_segments: number
  /** 本机云端 state.json 当前的 log_floor */
  log_floor: number
}

/** GC 报告（与 Rust `objstore::maintain::GcReport` 对齐） */
export interface ObjGcReport {
  skipped: boolean
  reason: string
  scanned: number
  deleted: string[]
  reachable: number
}

/** 重建云端报告（与 Rust `objstore::service::RebuildReport` 对齐） */
export interface ObjRebuildReport {
  deleted: number
  state_reset: boolean
  published: number
  message: string
}


/** 规范结果文案（`outcome` 是 serde 的**外标记**枚举：单元变体是字符串，带字段变体是对象） */
export function objOutcomeText(o: ObjOutcome | unknown): string {
  if (typeof o === 'string') {
    if (o === 'NoChange') return '无变化'
    if (o === 'MetadataOnly') return '仅元数据'
    if (o === 'ColdStart') return '冷启动'
    return o
  }
  if (o && typeof o === 'object' && 'Committed' in (o as Record<string, unknown>)) {
    const c = (o as { Committed: { notes: number } }).Committed
    return `已提交 ${c.notes} 篇`
  }
  return '未知结果'
}

/** 一次同步结果的一句话摘要（设置页展示用） */
export function objReportSummary(r: ObjSyncReport): string {
  const parts: string[] = [objOutcomeText(r.outcome)]
  parts.push(`相位A ${r.phase_a?.requests ?? 0} 请求`)
  parts.push(`相位B 落盘 ${r.phase_b?.notes ?? 0} 篇`)
  parts.push(`相位C 提交 ${r.phase_c?.notes ?? 0} 篇`)
  if (r.recovered && r.recovered.requests > 0) {
    parts.push(`崩溃恢复重放 ${r.recovered.requests} 请求`)
  }
  if (r.alarms && r.alarms.length) parts.push(`告警 ${r.alarms.length} 条`)
  return parts.join('，')
}
