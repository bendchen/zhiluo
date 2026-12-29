// Tauri IPC 封装（核心服务接口，与 UI 解耦）
import { invoke } from '@tauri-apps/api/core'

// 对象存储同步的类型在 `objstore.ts`（纯逻辑，可被 node:test 直接测）—— 这里转出去，
// 保持「前端只从 api.ts 取类型」的既有习惯。
export type * from './objstore'

export interface Settings {
  /** 主数据目录（笔记库根，可读可写） */
  library_dir: string | null
  /** 源数据目录（为知原始数据，只读，仅用于导入/导出） */
  source_dir: string | null
  font_size: number
  theme: string
  read_width: number
  allow_remote: boolean
  /**
   * 医师姓名：病例「医师签名」的默认值。空串 = 未设置（病例签名留空，手填）。
   * 只带入**签名为空**的病例，已有签名不覆盖。
   */
  doctor_name: string
}

/**
 * 视图上下文（与 Rust `commands::ViewContext` 对齐）：
 * - `none`：未打开任何笔记（未设置数据目录，或数据目录的清单不可读）—— 不展示任何笔记
 * - `library`：自有笔记库
 * - `source`：为知笔记原始数据（只读）—— 只能由用户显式进入
 */
export type ViewContext = 'none' | 'library' | 'source'

/** 库准入校验四态（与 Rust `library::LibraryStatus` 对齐） */
export interface LibraryStatus {
  /** empty / ready / no_manifest / rejected */
  kind: string
  reason: string
  note_count: number
  missing_files: number
  warnings: string[]
  dir: string
}

/** 库状态（启动自检 / 设置页；与 Rust `commands::LibraryStatusView` 对齐） */
export interface LibraryStatusView {
  library_dir: string | null
  source_dir: string | null
  context: ViewContext
  /** 库清单（export.db）当前是否可读 —— 「是否打开笔记」的唯一判据 */
  library_readable: boolean
  /** 不可读的原因（library_readable=false 时非空），空态页如实展示 */
  library_error: string
  /**
   * 库准入分类：unset / empty（空目录，待导入）/ no_manifest（有 zip 无清单）/
   * rejected（不可用作库）/ ready
   */
  library_kind: string
  manifest_notes: number
  index_present: boolean
  index_notes: number
  consistent: boolean
}

/** 「导入到我的笔记库」结果（与 Rust `commands::ImportToLibraryReport` 对齐） */
export interface ImportToLibraryReport {
  export: FolderZipExportReport
  attachments_copied: number
  attachments_missing: number
  index: BuildReport
}

/** 「重建清单（恢复）」结果（与 Rust `commands::ManifestRebuildReport` 对齐） */
export interface ManifestRebuildReport {
  /** 重建出的清单行数 */
  rows: number
  warnings: string[]
}

export interface BuildReport {
  note_count: number
  source_note_count: number
  package_count: number
  tier1: number
  tier2: number
  tier3: number
  tier4: number
  db_missing: number
  elapsed_ms: number
  warnings: string[]
  ok: boolean
}

export interface TreeNode {
  path: string
  name: string
  pos: number | null
  direct_count: number
  total_count: number
  has_attachment: boolean
  is_system: boolean
  children: TreeNode[]
}

/** 库统计（Rust `commands::LibraryStats`）：角标的唯一数据源 */
export interface LibraryStats {
  /** 全部笔记（含回收站目录） */
  total_notes: number
  /** 可见笔记（不含回收站）—— 「全部笔记」角标用这个 */
  visible_notes: number
  /** 回收站目录里的篇数 */
  trash_notes: number
  total_folders: number
}

export interface NoteItem {
  guid: string
  title: string
  location: string
  data_modified: string
  created: string
  has_attachment: boolean
  is_webclip: boolean
  doc_type: string
  body_text_length: number
  package_size: number
  is_empty: boolean
  /**
   * 该篇的 zip 是否已在本机（**磁盘实况**，不是清单里的列）。
   *
   * `false` = 「本地没有笔记、都在云端」：清单有行、包在云端。列表打 ☁，
   * 用户选中时由 `fetchNote` 拉取。全量下行策略下恒为 `true`。
   */
  downloaded: boolean
  /** 标签（清单 `note_tag`）。空数组 = 没有标签，不是"读不到" */
  tags: string[]
}

export interface AttachmentItem {
  file_path: string
  display_name: string
  size: number
  tier: number
  source: string
  exists: boolean
  origin: string
}

export interface NoteDetail {
  guid: string
  title: string
  location: string
  url: string | null
  created: string
  data_modified: string
  package_size: number
  body_text_length: number
  /**
   * 正文形态（M4）：`'md'` = 包内 `note.md`；`'html'` = 为知原生 `index.html`；
   * `null` = 该篇正文条目读不到（包缺失/损坏）—— 此时**不显示形态徽标**，
   * 不要把 null 当成 `'html'`（那会把"读不到"谎报成一种形态）。
   */
  body_format: 'md' | 'html' | null
  attachments: AttachmentItem[]
  /** 包是否已在本机；`false` ⇒ 阅读区要先 `fetchNote` 再渲染 iframe */
  downloaded: boolean
  /** 标签（清单 `note_tag`，与列表同源） */
  tags: string[]
}

export interface SearchResult {
  guid: string
  title: string
  location: string
  data_modified: string
  fingerprint: string
  snippet: string
  title_hl: string
  dup_count: number
  hit_in: string
}

export interface AttachmentHit {
  file_path: string
  display_name: string
  document_guid: string | null
  tier: number
  source: string
  size: number
}

export interface SearchResponse {
  kw: string
  notes: SearchResult[]
  attachments: AttachmentHit[]
  elapsed_ms: number
}

export interface AttachmentPreview {
  name: string
  size: number
  is_text: boolean
  content: string
}

export interface ExportReport {
  notes_exported: number
  attachments_exported: number
  attachments_missing: number
  folders_exported: number
  code_blocks_materialized: number
  skipped: string[]
  elapsed_ms: number
}

/** 每份笔记导出为一个 zip 的结果（FR-08.1 批量形态 + 同步清单计数，Rust 侧 serde flatten 展开）。
 *  **D0**：只产 native（源 zip 字节级拷贝），已无 slim 统计字段 */
export interface FolderZipExportReport extends ExportReport {
  /** 同步清单 export.db 路径（版本2.md·第三篇 §5） */
  manifest_path: string | null
  /** 清单四类计数：新增 / 重导 / 复用（零重写）/ 墓碑 */
  notes_added: number
  notes_reexported: number
  notes_reused: number
  notes_removed: number
  /** 清单不变量自检警告（§5.5） */
  manifest_warnings: string[]
}

/** M4 验收巡检的单项结果（与 Rust `verify::Check` 对齐） */
export interface VerifyCheck {
  id: string
  name: string
  passed: boolean
  skipped: boolean
  actual: string
  expected: string
  samples: string[]
}

export interface VerifyReport {
  ok: boolean
  data_dir: string
  inspection: VerifyCheck[]
  export_check: VerifyCheck[]
  security: VerifyCheck[]
  zero_write: VerifyCheck[]
  bench: VerifyCheck[]
  elapsed_ms: number
}

// ---------- 云同步（FR-07 阶段二）----------

/** 与 Rust `config::SyncSettings` 对齐；secret key 永不出现在此结构（存 keyring） */
export interface SyncSettings {
  enabled: boolean
  /** "writer"（写入端）| "reader"（只读端）；旧值 "export" 由后端归一为 "writer" */
  role: string
  /**
   * @deprecated U1 起同步根**恒为笔记库根**（settings.library_dir），本字段不再参与任何路径推导。
   * 仅为与后端结构对齐而保留（后端迁移后会把它清空）；UI 不应再提供输入框。
   */
  local_root: string
  endpoint: string
  bucket: string
  prefix: string
  region: string
  path_style: boolean
  access_key_id: string
  credential_user: string
  concurrency: number
  auto_check_on_start: boolean
  initialized: boolean
  /** 下行策略：`full`（默认，全量拉包）/ `on_demand`（只同步清单，打开哪篇拉哪篇） */
  download_policy: string
  /**
   * 冲突策略（§8.6）：v7 **只实现 `copy`**（远端胜出 + 本地版旁置 `_conflicts/`）；
   * `merge` 仅作为占位保存，同步时显式报 `CONFLICT_STRATEGY_UNSUPPORTED`，不静默回退。
   */
  conflict_strategy: string
  /**
   * 云端历史版本保留期（天）。**0 = 关闭历史**（不写版本记录，已有记录被 GC 清掉）。
   * 这是「一篇笔记在云端堆几个 `s{摘要}/` 目录」的唯一旋钮（方案 C）。
   */
  history_days: number
  /** 单篇最多保留的版本记录条数（与 `history_days` 取交集） */
  history_max_per_note: number
  /** 无引用孤儿对象保留期（天）：版本记录删掉后，旧快照再等这么多天才真删 */
  orphan_days: number
  /** 启动时自动跑云端 GC */
  gc_on_start: boolean
  /** 云端 GC 最小间隔（小时）；0 = 每次启动都跑 */
  gc_interval_hours: number
}

export interface SyncConfigView {
  config: SyncSettings
  credential_set: boolean
}

export interface TestConnectionResult {
  ok: boolean
  latency_ms: number
  can_read: boolean
  can_write: boolean
  objects_under_prefix: number
  message: string
}

export interface SyncFailure {
  key: string
  reason: string
  retryable: boolean
}

/** 与 Rust `sync::SyncReport` 对齐（serde 默认字段名） */
export interface SyncReport {
  /** "up" | "down" | "none" */
  direction: string
  uploaded: number
  uploaded_bytes: number
  downloaded: number
  downloaded_bytes: number
  skipped: number
  /** U5：因远端版本更高而被留存到 `_conflicts/` 的篇数 */
  conflicts: number
  trashed: number
  oversized: number
  /** LWW D4：本轮因「提交未命中」而下行对齐后重试的次数（0 = 一次命中） */
  retried: number
  /** LWW D4：本轮本端**覆盖掉的远端版**篇数；> 0 必须提示用户「副本在 _conflicts/」 */
  overwritten_remote: number
  /** §12.1 可观察性：本轮实际上传的笔记文件对象数（不含清单/附件） */
  files_uploaded: number
  /** §12.1：本轮实际下载的笔记文件对象数 */
  files_downloaded: number
  /** §12.1：内容未变而复用快照的文件数（上行零上传 / 下行零下载） */
  snapshots_reused: number
  /** §12.1：两级检测中重算 md5 的文件数 */
  files_rehashed: number
  /** §12.1：命中 stat 缓存、未读盘的文件数 */
  stat_cache_hits: number
  /** §12.1：本轮追加的版本记录数 */
  history_written: number
  /** §12.1：版本记录写入失败数（只告警，不影响提交） */
  history_write_failed: number
  /** 按需下载：本轮**故意没下**的笔记包数（不是失败，也不是跳过） */
  pending: number
  failures: SyncFailure[]
  manifest_uploaded: boolean
  remote_revision: number | null
  local_revision: number
  elapsed_ms: number
}

export interface GcReport {
  removed: number
  bytes: number
  kept: number
}

/** 按需下载：单篇拉取结果（与 Rust `sync::FetchReport` 对齐） */
export interface FetchReport {
  guid: string
  /** false = 本地本来就有（与清单相符）⇒ 零网络 */
  fetched: boolean
  bytes: number
  /** 随本篇拉下的附件数 */
  attachments: number
  /** 派生索引是否已补齐该篇正文（false ⇒ 见 warnings，**不是**拉取失败） */
  index_updated: boolean
  warnings: string[]
}

/**
 * 历史版本列表项（与 Rust `sync::HistoryEntry` 对齐，§8.3）
 *
 * 两个后端共用一个形状：
 * - 老云同步（`sync` 段）：`revision` = 清单版本号，`digest` = 快照 id；
 * - 对象存储（V3，默认）：`revision` = 该篇的**规范 rev**，`digest` = 那一版的 tree id，
 *   `last_modified` 是记录里的业务时间（仅展示）。
 */
export interface HistoryEntry {
  /** 版本号（每篇单调递增；越大越新） */
  revision: number
  /** 这一版内容的摘要（V3 = tree id） */
  digest: string
  bytes: number
  /** 展示用时间（V3 = 记录里的业务时间；老引擎 = 服务端 LastModified） */
  last_modified: string | null
  /** 与本端同步基线（`base_rev` / 清单摘要）一致 ⇒ 这就是当前版本 */
  is_current: boolean
}

/** 笔记目录内的一个文件（与 Rust `manifest::NoteFile` 对齐） */
export interface NoteFile {
  /** 笔记目录内逻辑路径，`/` 分隔 */
  rel_path: string
  size: number
  md5: string
  /** 非 null = 该内容已在云端某个不可变快照里 */
  snapshot: string | null
  /** 是否正文（一篇恰好一个正文） */
  is_body: boolean
}

/** 一条历史版本记录（与 Rust `history::VersionRecord` 对齐，§5.4） */
export interface VersionRecord {
  schema: number
  guid: string
  /** 提交时清单的 `meta.revision` */
  manifest_revision: number
  digest: string
  /** 提交时的笔记目录路径（仅展示；恢复落点仍是**当前**路径） */
  exported_path: string
  /** 仅用于展示，不参与排序或保留判定 */
  committed_at: string
  files: NoteFile[]
}

/** 历史恢复报告（与 Rust `sync::RestoreReport` 对齐；`dry_run` 也用它） */
export interface RestoreReport {
  guid: string
  revision: number
  digest: string
  exported_path: string
  dry_run: boolean
  /** 恢复出的内容与当前完全一致 ⇒ 未写盘、未提交 */
  already_current: boolean
  files_total: number
  /** 需要从云端下载 / 从本地拷贝的文件数 */
  files_write: number
  /** 本地已有同内容、直接复用（零 GET） */
  files_reuse: number
  bytes_write: number
  /** `_trash/restore/...` 备份目录（相对库根）；无旧目录时为 null */
  backup_rel: string | null
  /** 清单是否已写入恢复意图（dry-run / already_current 时 false） */
  committed: boolean
  index_updated: boolean
  warnings: string[]
}

/** 云端 GC 报告（与 Rust `sync::CloudGcReport` 对齐） */
export interface CloudGcReport {
  dry_run: boolean
  history_days: number
  orphan_days: number
  /** 当前清单引用（活着）的文件数 */
  live_now: number
  /** 保留期内历史版本引用的文件数 */
  live_hist: number
  versions_deleted: number
  objects_deleted: number
  objects_kept: number
  elapsed_ms: number
  warnings: string[]
}

/** 本机重扫报告（与 Rust `library::RescanReport` 对齐，§9.3/§9.4） */
export interface RescanReport {
  notes: number
  /** 文件表或摘要变化、已置 `dirty_data=1` 的篇数 */
  notes_changed: number
  /** 重算 md5 的文件数（stat 预筛命中则不计） */
  files_hashed: number
  files_added: number
  files_changed: number
  files_removed: number
  /** 体积/mtime 变了但内容没变 ⇒ 只刷缓存、不置脏 */
  files_touched: number
  /** 清单有行但目录不在（未下载/被外部移走） */
  missing_dirs: number
  warnings: string[]
}

export interface SyncStatusView {
  enabled: boolean
  role: string
  initialized: boolean
  last_sync_at: string | null
  last_report: SyncReport | null
  local_revision: number
  trash_items: number
  trash_bytes: number
}

export interface TrashItem {
  guid: string
  title: string
  /** 删除前的库内相对路径 */
  last_path: string
  /** `_trash/` 下的实际相对路径（旧墓碑为 null） */
  trash_rel: string | null
  removed_at: string
  size: number
  /** 磁盘上是否找得到可恢复的文件 */
  restorable: boolean
  /** 不可恢复的原因（restorable=false 时非空） */
  reason: string
  days_left: number
  /** 墓碑是否带恢复载荷（false = v3 及更早墓碑：只能恢复文件，不能还原清单行） */
  has_snapshot: boolean
}

/** 回收站统计（与 Rust `commands::TrashStats` 对齐；根 = 库根） */
export interface TrashStats {
  root: string
  items: number
  bytes: number
  retention_days: number
}

/** 一次库内写操作的结果（与 Rust `library::NoteWriteReport` 对齐，T5/T8） */
export interface NoteWriteReport {
  op: string
  guid: string
  title: string
  exported_path: string
  exported_size: number
  exported_md5: string
  data_modified: string
  /** 行级 revision（写后；delete 为 0 —— 行已移入墓碑） */
  revision: number
  manifest_revision: number
  /** 派生索引是否已同步更新（false = 需重建索引；**不是**写失败） */
  index_updated: boolean
  warnings: string[]
}

/**
 * 正文源码（编辑抽屉初值；与 Rust `commands::NoteSource` 对齐，M3/§20.8）。
 *
 * `format` 是**库内包形态**，不是用户偏好：`md` = 包内正文是 `note.md`（Markdown 源），
 * `html` = 为知原生包（`index.html`）。编辑器据此切换语法与保存口径 ——
 * 保存时形态由包决定（后端按包内实况自动分派），前端不必也不能指定。
 */
export interface NoteSource {
  format: 'md' | 'html'
  /** 正文源文本（BOM 已剥） */
  text: string
}

// ---------- 病例字典（~/.zhiluo/case_dict.db，应用级配置库）----------
//
// 字典**不是真相源**：病例 JSON 里存 `dict_item.code`（稳定键），label 只在显示层。
// 取不到字典时必须降级（未知 code 直接显示 code 本身），不得让整个向导白屏。
// 字段名与 Rust `casedict::*` 的 serde 输出一一对应（无 rename）。

/** 字段组：一个下拉 / 一组 chip 一行；`bind_path` 指向病例 JSON 里的字段路径 */
export interface CaseDictGroup {
  code: string
  label: string
  bind_path: string
  widget: 'select' | 'chips'
  multi: boolean
  sort: number
  remark: string
}

/** 选项：`code` 写进病例，`label` 只管显示（改 label 不会打断历史病例） */
export interface CaseDictItem {
  group_code: string
  code: string
  label: string
  hint: string
  /** `meridians_json` 解析后的形态（解析失败为空数组） */
  meridians: string[]
  /** `extra_json` 解析后的形态（解析失败为 `{}`） */
  extra: Record<string, unknown>
  sort: number
  origin: 'seed' | 'user'
}

/** 经脉主数据：归经提示里的 TE / GB 等 code 在这里查得到 */
export interface CaseDictMeridian {
  code: string
  name: string
  short: string
  six: string
  color: string
  sort: number
}

export interface CaseDictSnapshot {
  schema_version: number
  seed_version: string
  groups: CaseDictGroup[]
  items: CaseDictItem[]
  meridians: CaseDictMeridian[]
}

/**
 * 病例索引里的一条（与 Rust `caseindex::CaseBrief` 字段一一对应）。
 *
 * **不是** `CaseDoc`：这里只有筛选/时间线要用的十几项，没有 13 节全文。
 * 要编辑某篇仍要走 `getCaseData(guid)`。字段全默认值 + `problem` 非空表示
 * 那篇 `case.json` 坏了 —— 它照样出现在列表里，但不该被当成有效病例编辑。
 */
export interface CaseBrief {
  guid: string
  title: string
  location: string
  dir: string
  modified: string
  schema_version: number
  name: string
  gender: string
  age: string
  visit: number
  date: string
  doctor: string
  chief: string
  region: string
  side: string
  duration: string
  /** 病机一句话（复诊对照面板与患者列表展示用） */
  mechanism: string
  primary: string
  secondary: string[]
  layer: string
  natures: string[]
  dx_tcm: string
  points: string[]
  /** 主穴名（按处方顺序） */
  points_main: string[]
  /** 配穴 / 反应点名（按处方顺序） */
  points_aux: string[]
  n_points: number
  combos: string[]
  vas_before: number
  vas_after: number
  n_findings: number
  has_body: boolean
  problem: string | null
}

export interface CaseIssue {
  guid: string
  dir: string
  kind: string
  detail: string
}

/** 一个患者的全部诊次（组内按日期 + 诊次升序；分组顺序由后端按最近就诊倒序） */
export interface PatientTimeline {
  patient: string
  visits: CaseBrief[]
}

export interface CaseScan {
  cases: CaseBrief[]
  issues: CaseIssue[]
  /** 由后端算好，前端只渲染 —— 分组/排序规则不在这儿重复一遍 */
  timeline: PatientTimeline[]
}

/**
 * 病人预约结构化数据（包内 `appointment.json`，与 `case.json` 同级同纪律）。
 *
 * **patient_dir 是重名消歧的锚**：建预约时就定死到 `/针灸病例/{患者}/` 目录级，
 * 接诊时不再按裸姓名解析。`patient_dir` 为空 = 新患者（还没有病例目录）。
 * 状态机：pending → done（接诊保存后自动）/ noshow / canceled。
 */
export interface AppointmentData {
  schema_version: number
  patient_dir: string
  patient_name: string
  date: string
  time: string
  status: 'pending' | 'done' | 'noshow' | 'canceled'
  note: string
  /** 接诊保存病例后回填该诊 guid，预约卡片可跳回那次就诊 */
  link_guid: string | null
  created: string
}

/**
 * M4 图片插入结果（与 Rust `library::NoteImageReport` 对齐）。
 * `entry` 就是写进正文的相对引用（`index_files/…`）；`reused=true` 表示
 * 包内已有同内容条目、本次零写入复用（同一张图重复插入不重写包）。
 */
export interface NoteImageReport {
  entry: string
  reused: boolean
  op: string
  guid: string
  exported_path: string
  exported_size: number
  exported_md5: string
  data_modified: string
  revision: number
  manifest_revision: number
  index_updated: boolean
  warnings: string[]
}

import type {
  ObjSyncConfigView,
  ObjSyncSettings,
  ObjSaveReport,
  ObjConnTest,
  ObjProbe,
  ObjSyncReport,
  ObjCompactReport,
  ObjGcReport,
  ObjRebuildReport,
  PairReport,
} from './objstore'

export const api = {
  getSettings: () => invoke<Settings>('get_settings'),
  updateSettings: (s: Settings) => invoke<void>('update_settings', { settings: s }),
  checkIndex: () => invoke<boolean>('check_index'),
  buildIndex: () => invoke<BuildReport>('build_index_cmd'),
  getTree: () => invoke<TreeNode[]>('get_tree'),
  /** 库统计（角标唯一数据源；`visible_notes` 不含回收站） */
  libraryStats: () => invoke<LibraryStats>('library_stats'),
  listNotes: (folder: string | null, sort: string | null, filter: string | null) =>
    invoke<NoteItem[]>('list_notes', { folder, sort, filter }),
  getNoteDetail: (guid: string) => invoke<NoteDetail>('get_note_detail', { guid }),
  previewAttachment: (filePath: string) =>
    invoke<AttachmentPreview>('preview_attachment', { filePath }),
  openAttachmentExternal: (filePath: string) =>
    invoke<void>('open_attachment_external', { filePath }),
  revealInFinder: (filePath: string) => invoke<void>('reveal_in_finder', { filePath }),
  saveAttachmentAs: (filePath: string, dest: string) =>
    invoke<void>('save_attachment_as', { filePath, dest }),
  openExternalUrl: (url: string) => invoke<void>('open_external_url', { url }),
  search: (kw: string, folder: string | null) =>
    invoke<SearchResponse>('search_cmd', { kw, folder }),
  getSearchHistory: () => invoke<[string, number][]>('get_search_history'),
  clearSearchHistory: () => invoke<void>('clear_search_history'),
  getUnlinked: () => invoke<AttachmentItem[]>('get_unlinked'),
  exportNoteZip: (guid: string, dest: string) =>
    invoke<ExportReport>('export_note_zip_cmd', { guid, dest }),
  exportNoteHtml: (guid: string, dest: string) =>
    invoke<ExportReport>('export_note_html_cmd', { guid, dest }),
  exportFolder: (location: string, dest: string) =>
    invoke<ExportReport>('export_folder_cmd', { location, dest }),
  /** 每份笔记导出为一个 zip（**D0**：恒 native 无损，无模式参数） */
  exportFolderZips: (location: string, dest: string) =>
    invoke<FolderZipExportReport>('export_folder_zips_cmd', { location, dest }),
  /** T4.1–T4.4 全库巡检；exportFull 会跑全库导出（产物约 2.5 GB，慎用） */
  runVerify: (withBench: boolean, exportFull: boolean) =>
    invoke<VerifyReport>('run_verify_cmd', { withBench, exportFull }),
  /** 落盘验收报告（返回 [md 路径, json 路径]） */
  saveVerifyReport: (dest: string, report: VerifyReport) =>
    invoke<string[]>('save_verify_report', { dest, report }),
  pickDefaultDataDir: (dir: string) => invoke<void>('pick_default_data_dir', { dir }),
  detectWiznoteDir: () => invoke<string | null>('detect_wiznote_dir'),

  // ---------- 笔记库（FR-11 P0/P1）----------
  /** 选择主数据目录（笔记库）：红线校验 + 准入校验，返回 LibraryStatus 供分支 */
  pickLibraryDir: (dir: string) => invoke<LibraryStatus>('pick_library_dir', { dir }),
  /** 构建库派生索引（后台全量，进度走 index-progress 事件） */
  buildLibraryIndex: () => invoke<BuildReport>('build_library_index_cmd'),
  /** 导入源目录到我的笔记库（目标固定=库根；进度走 export-progress/index-progress） */
  importToLibrary: (location: string) =>
    invoke<ImportToLibraryReport>('import_to_library', { location }),
  /** 库状态（库根、上下文、清单/索引篇数一致性） */
  getLibraryStatus: () => invoke<LibraryStatusView>('get_library_status'),
  /** 重建清单（恢复）：仅清单缺失（library_kind=no_manifest）时后端放行；下次同步将全库重上行 */
  manifestRebuild: () => invoke<ManifestRebuildReport>('manifest_rebuild_cmd'),
  /** 切换视图上下文：'library' | 'source' | 'none' */
  setViewContext: (context: ViewContext) => invoke<ViewContext>('set_view_context', { context }),
  /** 空库初始化：目录无清单（kind=empty）时建立空 export.db 并切库上下文（幂等） */
  initLibraryManifest: () => invoke<void>('init_library_manifest'),
  /** 库内新建目录（磁盘 + 索引 folder 表；返回规范化 location `/a/b/`） */
  createLibraryFolder: (path: string) => invoke<string>('create_folder_cmd', { path }),
  /** 删除空目录（磁盘空目录 + 索引 folder 行；有笔记/非空/保留名由后端拒绝） */
  deleteLibraryFolder: (path: string) => invoke<string>('delete_folder_cmd', { path }),

  // ---------- 笔记库编辑（FR-11 P2 / S2；M3 起形态自适应）----------
  /** 新建笔记（origin=local）：生成 guid + md 包 + 清单插行（置脏）+ 单篇索引 */
  createNote: (title: string, location: string, md: string) =>
    invoke<NoteWriteReport>('create_note_cmd', { title, location, md }),
  /**
   * 读正文源码（编辑抽屉初值；不含宿主注入与 CSP，可直接写回）。
   * 形态不写死在命令名里：md 包返回 `note.md` 的 Markdown、native 包返回 `index.html` 的 HTML。
   */
  getNoteSource: (guid: string) => invoke<NoteSource>('get_note_source', { guid }),
  /** 该篇在磁盘上的绝对路径（在访达中显示用；库模式按清单解析，前端不拼路径） */
  getNoteFilePath: (guid: string) => invoke<string>('get_note_file_path', { guid }),
  /**
   * 登记预览草稿：返回 token，预览用 `wiznote://{guid}/index.html?draft=<token>`。
   * 这样预览与阅读走同一条协议（相对 index_files/ 能解析、CSP 与兼容层一致），
   * 而草稿**只在带 token 的请求上生效**，不会污染普通阅读。
   *
   * `text` 的形态由**包内实况**决定（后端自行判定并渲染：md 草稿渲染成 HTML 再喂 iframe），
   * 故这里只传文本、不传格式 —— 前端也就没有传错格式的可能。
   */
  setNoteDraft: (guid: string, text: string) =>
    invoke<string>('set_note_draft', { guid, text }),
  clearNoteDraft: () => invoke<void>('clear_note_draft'),
  /**
   * 保存正文：**按包内形态自动分派** —— md 包原子重写 `note.md`，native 包原子重写
   * `index.html`；两者共用同一条路径（整包搬运 + 清单事务 + 单篇索引增量）。
   */
  saveNoteSource: (guid: string, text: string) =>
    invoke<NoteWriteReport>('save_note_source_cmd', { guid, text }),
  /**
   * 读病例结构化数据（笔记目录内 `case.json`）。**普通笔记返回 null**（不是错误）。
   * 返回原文，解析与 `schemaVersion` 清洗在前端 `src/case/` 里做。
   */
  getCaseData: (guid: string) => invoke<string | null>('get_case_data_cmd', { guid }),
  /**
   * 写病例结构化数据。**只写 `case.json`，不动 `note.md`** —— 正文由前端按表单重新生成后
   * 另走 `saveNoteSource`。表单保存与正文编辑因此互不覆盖（详见 Rust `write_case_data`）。
   */
  saveCaseData: (guid: string, json: string) =>
    invoke<NoteWriteReport>('save_case_data_cmd', { guid, json }),
  /** 读预约结构化数据（包内 `appointment.json`）。普通笔记返回 null（不是错误）。 */
  getAppointmentData: (guid: string) =>
    invoke<string | null>('get_appointment_data_cmd', { guid }),
  /** 写预约结构化数据。只写 `appointment.json`，不动 `note.md`（与 case.json 同一条写链）。 */
  saveAppointmentData: (guid: string, json: string) =>
    invoke<NoteWriteReport>('save_appointment_data_cmd', { guid, json }),
  /** 读病例字典（`~/.zhiluo/case_dict.db`）；失败时前端必须降级，不得白屏 */
  getCaseDict: () => invoke<CaseDictSnapshot>('get_case_dict_cmd'),
  /**
   * 扫一遍库内所有病例，返回扁平索引（筛选 / 时间线用）。
   *
   * 只读、不迁移清单、不碰派生索引；单篇坏数据进 `issues` 而不会让整次调用失败。
   * 结构化筛选**必须**走它 —— 逐篇 `getCaseData` 是 N 次 IPC + N 次全文解析。
   */
  listCases: () => invoke<CaseScan>('list_cases_cmd'),
  /**
   * 打印当前窗口（系统打印面板，可另存为 PDF）。
   *
   * 走 IPC 而**不是** `window.print()`：后者在 WKWebView 里存在但是静默 no-op
   * （2026-11-13 真机实测，点了什么都不发生），所以前端无法用 `typeof` 判断能力。
   * 排版仍由前端 `#print-root` + `@media print` 负责，这里只把当前渲染交给系统。
   */
  printWindow: () => invoke<void>('print_window_cmd'),
  /**
   * M4：把一张图片写入笔记包 `index_files/`（文件选择器路径 —— 后端读用户刚选的文件，
   * 不给 WebView 发"按路径读文件"的万能钥匙）。返回的 `entry` 直接填进正文引用。
   */
  addNoteImageFile: (guid: string, filePath: string) =>
    invoke<NoteImageReport>('add_note_image_file_cmd', { guid, filePath }),
  /** M4：粘贴路径 —— 图片字节以 base64 过 IPC，写入同一个包内位置 */
  addNoteImageData: (guid: string, dataB64: string, name: string | null) =>
    invoke<NoteImageReport>('add_note_image_data_cmd', { guid, dataB64, name }),
  /** M4 最小版：把任意文件作为附件写入笔记包 `attachments/`，正文插链接引用 */
  addNoteAttachment: (guid: string, filePath: string) =>
    invoke<NoteImageReport>('add_note_attachment_cmd', { guid, filePath }),
  /**
   * 重命名标题（落地文件名随标题变，云端键不变）。
   * 第三个参数只在病例改患者姓名时传：标题与 `针灸病例/{姓名}/` 目录一次 IPC 原子更新。
   * 普通笔记改名不传 ⇒ 后端 `new_location = None`，行为与以前完全一致。
   */
  renameNote: (guid: string, newTitle: string, newLocation?: string) =>
    invoke<NoteWriteReport>('rename_note_cmd', {
      guid,
      newTitle,
      newLocation: newLocation ?? null,
    }),
  /** 移动到目录（newLocation 为知形态，如 `/工作/子目录/`） */
  moveNote: (guid: string, newLocation: string) =>
    invoke<NoteWriteReport>('move_note_cmd', { guid, newLocation }),
  /**
   * **设置标签**（整组替换；空数组 = 清空）。
   *
   * 语义是"这一篇现在的标签就是这些"，不是增量 —— 与库层 `set_note_tags` 一致。
   * 规范化（trim / 去空 / 去重）由后端做，前端不必预处理。
   */
  setNoteTags: (guid: string, tags: string[]) =>
    invoke<NoteWriteReport>('set_note_tags_cmd', { guid, tags }),
  /** 删除 → 移入库根 `_trash/` + 写墓碑 */
  deleteNote: (guid: string) => invoke<NoteWriteReport>('delete_note_cmd', { guid }),
  /** 从回收站恢复（文件回原路径 + 清单行逐字段还原） */
  restoreNote: (guid: string) => invoke<NoteWriteReport>('restore_trash', { guid }),
  /** 回收站统计（库根 `_trash/` 实况） */
  getTrashStats: () => invoke<TrashStats>('trash_stats'),

  // ---------- 云同步（FR-07 阶段二）----------
  getSyncConfig: () => invoke<SyncConfigView>('get_sync_config'),
  /** 用待保存的值测试连接（不必先落盘）；secretKey 为空时使用钥匙串旧值 */
  testCloudConnection: (config: SyncSettings, secretKey: string) =>
    invoke<TestConnectionResult>('test_cloud_connection', { config, secretKey }),
  /** 保存配置；secretKey 非空时写入 keyring（此后不再下发） */
  saveSyncConfig: (config: SyncSettings, secretKey: string | null) =>
    invoke<void>('save_sync_config', { config, secretKey }),
  clearCloudCredentials: () => invoke<void>('clear_cloud_credentials'),
  // U1：`pick_sync_root` 已删 —— 同步根恒为笔记库根，唯一可选的根是 `pickLibraryDir`。
  /** 首次初始化（按角色分流，后台执行，进度走 sync-progress 事件）；role: "writer" | "reader"
   *  【真云 GUI 实测发现（2026-09-20）】后端返回 `InitReport { report: SyncReport }`（嵌套一层），
   *  不是扁平 SyncReport —— 之前声明成 SyncReport 导致 `syncReportSummary(rep)` 读
   *  `rep.failures.length` 抛 TypeError（初始化报告永远渲染失败）。 */
  initCloudSync: (role: string) => invoke<{ report: SyncReport }>('init_cloud_sync', { role }),
  /** direction: "up" | "down" */
  runSync: (direction: string) => invoke<SyncReport>('run_sync', { direction }),
  /**
   * **按需下载**：把这一篇（含它的附件）从云端拉到本地，并补齐正文索引。
   *
   * 幂等且便宜：本地已有（体积 + MD5 与清单相符）⇒ 立即返回 `fetched=false`，一次网络都不打。
   * 故阅读区可以**每次打开都调用**，不必先自己判断"这篇在不在本机"。
   */
  fetchNote: (guid: string) => invoke<FetchReport>('note_fetch', { guid }),
  getSyncStatus: () => invoke<SyncStatusView>('get_sync_status'),

  // ---------- 版本历史 / 恢复 / 云端 GC / 本机重扫（v7 §8.3 §8.5 §9.3）----------
  /** 历史版本列表（新→旧）。只 `LIST` 版本目录，不下载正文 */
  listHistory: (guid: string, limit?: number) =>
    invoke<HistoryEntry[]>('list_history_cmd', { guid, limit }),
  /** 读取一条版本记录（文件表；供预览/确认用，不写盘） */
  readHistory: (guid: string, revision: number) =>
    invoke<VersionRecord>('read_history_cmd', { guid, revision }),
  /**
   * 恢复到某个内容版本。
   *
   * `dryRun=true` 只预检（能否恢复、要下多少字节）—— **不碰磁盘、不写清单**，
   * 适合“点恢复前先问一句”。真正恢复会先把当前目录备份到 `_trash/restore/...`，
   * 再换入历史内容并把该篇置脏（下次同步上行）。
   */
  restoreVersion: (guid: string, revision: number, dryRun = false) =>
    invoke<RestoreReport>('restore_version_cmd', { guid, revision, dryRun }),
  /**
   * 云端 GC：删过期版本记录与无引用快照对象。
   *
   * **默认 `dryRun=true`**（列个账先看），确认后才传 `dryRun:false`。
   * 活着的东西不动：当前清单引用 ∪ 保留期内版本记录引用。
   */
  cloudGc: (opts?: { dryRun?: boolean; historyDays?: number; orphanDays?: number; maxPerNote?: number }) =>
    invoke<CloudGcReport>('cloud_gc_cmd', {
      dryRun: opts?.dryRun ?? true,
      historyDays: opts?.historyDays,
      orphanDays: opts?.orphanDays,
      maxPerNote: opts?.maxPerNote,
    }),
  /** 本机重扫：发现外部改动（只改本端清单与 stat 缓存，**不碰云端**） */
  rescan: (opts?: { guid?: string; deep?: boolean }) =>
    invoke<RescanReport>('rescan_cmd', { guid: opts?.guid, deep: opts?.deep ?? false }),

  listTrash: () => invoke<TrashItem[]>('list_trash'),

  // ---- 对象存储同步（下一代引擎；与上面的旧引擎互不调用） ----
  getObjSyncConfig: () => invoke<ObjSyncConfigView>('get_obj_sync_config'),
  saveObjSyncConfig: (config: ObjSyncSettings, secretKey: string | null) =>
    invoke<ObjSaveReport>('save_obj_sync_config', { config, secretKey }),
  /** 删掉一条已弃用的旧凭据条目（后端拒绝删当前正在用的那条） */
  forgetObjCredential: (user: string) => invoke<void>('forget_obj_credential', { user }),
  testObjConnection: (config: ObjSyncSettings, secretKey: string | null) =>
    invoke<ObjConnTest>('test_obj_connection', { config, secretKey }),
  objProbe: () => invoke<ObjProbe>('obj_probe'),
  objSync: (resetLocal?: boolean) =>
    invoke<ObjSyncReport>('obj_sync', { resetLocal: resetLocal ?? false }),
  /**
   * 配对 = **原子动作**（`pair_first` / `pair_reset`）：复核现场 → 清笔记 →
   * 清全部同步状态 → 冷启动 → 同步。`action` 必须是 `objProbe()` 返回的值，
   * 后端会再探一次核对（现场变了就拒绝执行）。
   *
   * 原先的 `obj_clear_local()`（无参数、无校验）已删除 —— 破坏性动作不该只靠 UI 自觉。
   */
  objPairReset: (action: string) => invoke<PairReport>('obj_pair_reset', { action }),
  objCompact: () => invoke<ObjCompactReport>('obj_compact'),
  objGc: () => invoke<ObjGcReport>('obj_gc'),
  objRebuildCloud: () => invoke<ObjRebuildReport>('obj_rebuild_cloud'),
  /** beforeDays > 0 时只清理早于该天数的目录；否则用默认保留期 30 天 */
  purgeTrash: (beforeDays: number) => invoke<GcReport>('purge_trash', { beforeDays }),
  openTrashDir: () => invoke<void>('open_trash_dir'),
}

/**
 * 写操作错误码 → 人话（T8 硬要求：**保存失败必须显示具体错误码，不静默吞错**）。
 *
 * 后端一律以 `CODE: 说明` 的形态返回（见 `library.rs` / `commands.rs`），
 * 这里保留原码并补一句"该怎么办"：只说"保存失败"等于让用户无从下手；
 * 而把码藏起来，用户报问题时我们也没法定位。
 */
const WRITE_HINTS: Record<string, string> = {
  LOCK_BUSY: '当前有同步或另一个写操作在进行，请稍后重试',
  WRONG_CONTEXT: '该操作只能在「我的笔记库」视图下进行（为知笔记视图是只读的）',
  READER_READONLY:
    '本机角色是「只读端」（reader）：它以云端为准、不接受本地写入。请到写入端修改后再同步过来',
  NO_CONTEXT: '尚未打开任何笔记库',
  LIB_NO_MANIFEST: '数据目录里没有清单（export.db）',
  NOTE_NOT_FOUND: '库内已无此篇（可能已被删除或在别处改动）',
  NOTE_PACKAGE_MISSING: '清单里有该篇，但磁盘上找不到它的 zip',
  NOTE_ALREADY_EXISTS: '清单里已有该篇，未覆盖',
  PATH_TAKEN: '目标路径已被占用，请先移走或改名',
  PATH_UNSAFE: '目标路径不安全（含绝对路径或 ..），已拒绝',
  EMPTY_TITLE: '标题不能为空',
  EMPTY_HTML: '正文为空，已拒绝保存（避免清空笔记）',
  EMPTY_MD: '正文为空，已拒绝保存（避免清空笔记）',
  HTML_HOST_REF: '正文含 wiznote:// 宿主引用，会污染导出与巡检，请删除后再保存',
  MD_HOST_REF: '正文含 wiznote:// 宿主引用，会污染导出与巡检，请删除后再保存',
  ENTRY_NOT_FOUND: '该篇 zip 内没有 index.html（本期只改已有正文，不新建）',
  ENTRY_EXISTS: '包内已有同名条目（追加不覆盖）',
  NOT_IMAGE: '不是可识别的图片（只支持 png/jpg/gif/webp/bmp/svg）',
  IMAGE_TOO_LARGE: '图片超过 20 MB 上限（大素材请走附件，不要塞进正文包）',
  EMPTY_IMAGE: '图片内容为空',
  IMAGE_READ_FAILED: '读取所选图片文件失败',
  IMAGE_B64_DECODE: '剪贴板图片数据解码失败',
  ATTACHMENT_TOO_LARGE: '附件超过 50 MB 上限（更大素材请等分档策略，不要塞进正文包）',
  EMPTY_ATTACHMENT: '附件内容为空',
  ATTACHMENT_READ_FAILED: '读取所选附件文件失败',
  TOMBSTONE_NOT_FOUND: '回收站里没有这一篇（可能已经恢复过）',
  NO_TOMBSTONE_PAYLOAD: '该墓碑来自旧版本，没有恢复载荷 —— 无法还原清单行',
  TRASH_FILE_MISSING: '回收站里已找不到该篇的文件（可能已被超期清理）',
  MANIFEST_BUSY: '清单正被占用，请稍后重试',
  // 按需下载（本地没有笔记、都在云端）
  SYNC_BUSY: '正在同步或写入，稍等几秒再打开这一篇',
  SYNC_DISABLED: '这一篇还没下载到本机，而云同步未启用/未初始化 —— 到设置里配置云同步后即可拉取',
  SYNC_NOTE_FETCH_FAILED: '从云端读取该篇失败（网络或凭据问题）',
  SYNC_NOTE_MD5_MISMATCH:
    '云端对象与清单记录不一致（数据可能已损坏或被替换），已拒写。建议先重建/核对云端，不要强行读取',
  // 版本历史 / 恢复（§8.3）
  HISTORY_NOT_FOUND: '云端找不到这条历史版本（可能已被 GC 清理）。刷新列表后再看',
  HISTORY_PARSE_ERROR: '历史版本记录损坏（JSON 解析失败），这一条无法恢复',
  RESTORE_REQUIRES_SYNC: '恢复前需要先把本机与云端对齐，但对齐失败了（网络或凭据问题），请先手动同步一次',
  RESTORE_LOCAL_DIRTY: '这一篇本地有未同步的改动 —— 直接回退会把它覆盖掉。请先同步上行，或先导出备份',
  RESTORE_OBJECT_MISSING: '历史版本引用的云端对象已缺失，无法完整恢复（已放弃，未改动本地任何文件）',
  RESTORE_INCOMPLETE: '上一次历史恢复没走完（见 pending_restore）：请重跑恢复，或从 `_trash/restore/...` 手动回滚',
  RESTORE_BUSY: '正在同步或写入，稍后再恢复',
  // v7 兼容性 / 策略
  SYNC_REMOTE_SCHEMA_UNSUPPORTED:
    '云端清单是旧版本（v6 的 zip 形态），本版无法读写。请在写入端重建云端基线后，其他端重新初始化',
  LIBRARY_REBUILD_REQUIRED:
    '本地库是旧版本（一篇一个 zip），v7 已改为「一篇一个目录」，需重建数据目录后重新导入',
  CONFLICT_STRATEGY_UNSUPPORTED:
    '本版只实现「保留副本（copy）」冲突策略；merge 尚未实现，请改回 copy',
  LEGACY_ZIP_IN_LIBRARY: '库内发现旧版 zip 包（v7 应为目录形态），请重建数据目录',
  SYNC_NOTE_FILE_SET_INVALID: '该篇的文件集合不合规（比如没有正文或正文重复），已拒绝同步',
  SYNC_PATH_UNSAFE: '路径不安全（绝对路径、..、或非法字符），已拒绝',
  SYNC_PATH_CONFLICT: '路径冲突（同一层级出现重名文件/目录），已拒绝',
  SYNC_FILE_MD5_MISMATCH: '文件内容与清单记录不符，已拒写（避免污染本地）',
  SYNC_SNAPSHOT_MISSING: '云端缺这篇的快照对象，无法下载（可尝试重新上行该篇）',
  SYNC_UPLOAD_INCOMPLETE: '上行未完成（部分对象没传成功），清单未提交 —— 本轮改动下次再传',
  GC_LIST_UNSUPPORTED: '当前对象存储不支持列举（LIST），云端 GC 无法执行',
}

/** 从任意错误里抽出 `CODE:` 前缀；没有码时返回空串 */
export function errorCode(e: unknown): string {
  const m = /^\s*([A-Z][A-Z0-9_]{2,}):/.exec(String(e))
  return m ? m[1] : ''
}

/** 写操作失败的展示文本：`具体错误码 + 原因 + 建议` */
export function writeErrorText(e: unknown): string {
  const raw = String(e)
  const code = errorCode(e)
  const hint = code ? WRITE_HINTS[code] : ''
  const head = code ? `【${code}】` : ''
  return `${head}${raw}${hint ? `\n\n建议：${hint}` : ''}`
}

export function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`
}

/**
 * 导出/保存用的文件名净化（P3），与 Rust `extract::sanitize_title` 保持一致：
 * 替换文件系统非法字符、剔控制字符、去尾部空格与点、兜底 untitled、截 120 字符
 */
export function safeFileName(title: string): string {
  const t = title
    .replace(/[\\/:*?"<>|]/g, '_')
    .replace(/[\u0000-\u001f]/g, '')
    .trim()
    .replace(/\.+$/, '')
  return (t || 'untitled').slice(0, 120)
}

/**
 * 目录/全库导出的结果摘要（FR-08）：目录面板、设置页、阅读区三处入口共用一份口径，
 * 避免各处文案不一致。skipped 仅列前 3 项，避免弹窗装不下。
 */
export function folderExportSummary(r: ExportReport): string {
  return (
    `导出完成：${r.notes_exported} 篇 / ${r.attachments_exported} 个附件` +
    `（缺 ${r.attachments_missing} 个），还原 ${r.folders_exported} 个目录，` +
    `物化代码块 ${r.code_blocks_materialized} 处，耗时 ${r.elapsed_ms} ms` +
    (r.skipped.length
      ? `\n跳过 ${r.skipped.length} 项：${r.skipped.slice(0, 3).join('；')}${r.skipped.length > 3 ? ' …' : ''}`
      : '')
  )
}
