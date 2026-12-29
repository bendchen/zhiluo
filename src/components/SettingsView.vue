<script setup lang="ts">
import { ref, computed, onMounted, onUnmounted } from 'vue'
import { api, formatSize, safeFileName, writeErrorText, type Settings, type BuildReport, type ManifestRebuildReport, type VerifyReport, type VerifyCheck, type ViewContext } from '../api'
import type {
  AttachmentItem, TrashItem, TrashStats,
  ObjSyncSettings, ObjSyncConfigView, ObjProbe, ObjSyncReport,
} from '../api'
import AttachmentModal from './AttachmentModal.vue'
import { objActionText, objReportSummary } from '../objstore'
import { alertDialog, confirmDialog } from '../dialog'

const previewAtt = ref<AttachmentItem | null>(null)

const settings = ref<Settings | null>(null)
const viewContext = ref<ViewContext>('none')
const building = ref(false)
const progress = ref('')
const report = ref<BuildReport | null>(null)
const unlinked = ref<AttachmentItem[]>([])
const showUnlinked = ref(false)
const confirmRebuild = ref(false)
// ---------- 清单恢复（manifest-rebuild）----------
const manifestMissing = ref(false)
const manifestBusy = ref(false)
const manifestReport = ref<ManifestRebuildReport | null>(null)
const verifying = ref(false)
const verifyProgress = ref('')
const verifyReport = ref<VerifyReport | null>(null)
const withBench = ref(true)
// M4 验收巡检是自动化验收工具，只面向开发/验收：release 包不展示（模板两处 isDev 门控）
const isDev = import.meta.env.DEV

// 上下文三态文案（none = 未打开任何笔记）
const ctxText = computed(() =>
  viewContext.value === 'library'
    ? '笔记库'
    : viewContext.value === 'source'
      ? '为知源（只读）'
      : '未打开任何笔记'
)
// 当前上下文是否有可重建的索引（none 时无可重建对象）
const canRebuild = computed(() =>
  viewContext.value === 'library'
    ? !!settings.value?.library_dir
    : viewContext.value === 'source'
      ? !!settings.value?.source_dir
      : false
)

onMounted(async () => {
  settings.value = await api.getSettings()
  if (await api.checkIndex()) {
    /* 索引在位 */
  }
  try {
    const st = await api.getLibraryStatus()
    viewContext.value = st.context
  } catch {
    /* 忽略：默认库上下文 */
  }
  await loadObj()
  await loadTrashStats()
  await refreshManifestStatus()
})

/** 清单缺失检测：library_kind=no_manifest（有笔记目录但 export.db 丢失）时恢复按钮才可用 */
async function refreshManifestStatus() {
  try {
    const st = await api.getLibraryStatus()
    manifestMissing.value = st.library_kind === 'no_manifest'
    // 上下文必须同步刷新：清单缺失时启动上下文是 None（「重建检索索引」按钮灰），
    // 重建成功后端已切库上下文，前端不同步的话按钮一直灰到重启（2026-12-03 修复）。
    viewContext.value = st.context
  } catch {
    manifestMissing.value = false
  }
}

/**
 * **重建清单（恢复）**：仅清单缺失时后端放行（与「重建检索索引」严格分工——
 * 检索索引是派生数据随便重建；清单是判据源，恢复即「整表替换 + 全库置脏」）。
 */
async function manifestRebuild() {
  const ok = await confirmDialog(
    '将按磁盘目录重建 export.db（现有清单被整表替换）。\n' +
      '重建后所有笔记标记为未同步，**下次同步将全库重上行**。\n' +
      '元数据（标题/位置）来自源数据目录的索引；源索引里没有的笔记（如应用内新建的病例）\n' +
      '会按磁盘目录收录——能从检索索引快照救回原 guid 的就救回，否则铸新 guid（此类笔记同步时云端会当新笔记）。\n' +
      '标签随丢失的清单一并丢失（无法从磁盘恢复）。\n\n确定继续？',
  )
  if (!ok) return
  manifestBusy.value = true
  manifestReport.value = null
  try {
    manifestReport.value = await api.manifestRebuild()
    await refreshManifestStatus()
  } catch (e) {
    await alertDialog(writeErrorText(e))
  } finally {
    manifestBusy.value = false
  }
}

// ---------- 回收站（笔记库；T7 收口：根 = 库根） ----------
const showTrash = ref(false)
const trashItems = ref<TrashItem[]>([])
const trashStats = ref<TrashStats | null>(null)
const trashBusy = ref(false)
const trashMsg = ref('')

async function loadTrashStats() {
  try {
    trashStats.value = await api.getTrashStats()
  } catch (e) {
    // 未设置库时不报错：回收站区整块隐藏
    trashStats.value = null
    trashMsg.value = writeErrorText(e)
  }
}

async function toggleTrash() {
  showTrash.value = !showTrash.value
  if (!showTrash.value) return
  trashBusy.value = true
  trashMsg.value = ''
  try {
    trashItems.value = await api.listTrash()
    await loadTrashStats()
  } catch (e) {
    trashMsg.value = writeErrorText(e)
  } finally {
    trashBusy.value = false
  }
}

/** 从回收站恢复：文件回原路径 + 清单行逐字段还原（写操作，错误码照实展示） */
async function restoreNote(t: TrashItem) {
  trashBusy.value = true
  trashMsg.value = ''
  try {
    const rep = await api.restoreNote(t.guid)
    trashItems.value = await api.listTrash()
    await loadTrashStats()
    trashMsg.value =
      `已恢复「${rep.title}」→ ${rep.exported_path}` +
      (rep.index_updated ? '' : '（索引未同步，建议重建索引）') +
      (rep.warnings.length ? `\n${rep.warnings.join('\n')}` : '')
  } catch (e) {
    trashMsg.value = writeErrorText(e)
  } finally {
    trashBusy.value = false
  }
}

async function purgeNow() {
  if (!(await confirmDialog('立即清理保留期已过的回收站项？此操作不可撤销。'))) return
  trashBusy.value = true
  try {
    const rep = await api.purgeTrash(0)
    trashMsg.value = `清理完成：删除 ${rep.removed} 项（${formatSize(rep.bytes)}），保留 ${rep.kept} 项`
    trashItems.value = await api.listTrash()
    await loadTrashStats()
  } catch (e) {
    trashMsg.value = writeErrorText(e)
  } finally {
    trashBusy.value = false
  }
}

async function openTrashDir() {
  try { await api.openTrashDir() } catch (e) { await alertDialog(writeErrorText(e)) }
}

// 索引 / 巡检进度事件。
// ⚠️ 不能用「顶层 await」（曾把本组件变成异步 setup，而 App.vue 没有 <Suspense>，
// Vue 会永远挂起不渲染 ⇒ 设置页整块白屏且无任何报错）。统一挪进 onMounted。
const unlistenFns: Array<() => void> = []
onMounted(async () => {
  try {
    const { listen } = await import('@tauri-apps/api/event')
    unlistenFns.push(
      await listen<{ done: number; total: number }>('index-progress', (e) => {
        progress.value = `索引进度: ${e.payload.done}/${e.payload.total} 篇`
      }),
      await listen<{ stage: string; done: number; total: number }>('verify-progress', (e) => {
        verifyProgress.value = `${e.payload.stage}: ${e.payload.done}/${e.payload.total}`
      }),
    )
  } catch {
    /* 事件监听失败不影响设置页主体 */
  }
})
onUnmounted(() => {
  unlistenFns.forEach((u) => {
    try { u() } catch { /* 幂等 */ }
  })
})

async function chooseSourceDir() {
  const { open } = await import('@tauri-apps/plugin-dialog')
  const dir = await open({ directory: true, title: '选择源数据目录（只读）' })
  if (typeof dir !== 'string') return
  try {
    await api.pickDefaultDataDir(dir)
    settings.value = await api.getSettings()
    // 源目录变更后，若当前为源上下文则重建源索引
    if (viewContext.value === 'source') await rebuild(true)
  } catch (e) {
    await alertDialog(String(e))
  }
}

async function chooseLibraryDir() {
  const { open } = await import('@tauri-apps/plugin-dialog')
  const dir = await open({ directory: true, title: '选择主数据目录（笔记库根）' })
  if (typeof dir !== 'string') return
  try {
    const st = await api.pickLibraryDir(dir)
    settings.value = await api.getSettings()
    if (st.kind === 'rejected') {
      await alertDialog(`无法用作笔记库：${st.reason}`)
      return
    }
    // 上下文由后端按「清单能否打开」定：empty / no_manifest → none（不打开任何笔记）
    viewContext.value = (await api.getLibraryStatus()).context
    await loadTrashStats() // 回收站根随库根变 → 统计要跟着刷新
    if (st.kind === 'ready') {
      await rebuild(true)
    } else if (st.kind === 'no_manifest') {
      await alertDialog(
        `目录含 zip 但缺少清单（export.db）：请先用 wiz-cli manifest-rebuild 重建清单（在此之前不会打开任何笔记）。`
      )
    } else {
      await alertDialog(
        `已设置空目录为笔记库（尚无内容，暂不打开任何笔记）：可通过「读取为知笔记 ▸ 导出 ▸ 导入到我的笔记库」导入内容。`
      )
    }
  } catch (e) {
    await alertDialog(String(e))
  }
}

async function rebuild(skipConfirm = false) {
  if (!skipConfirm && !confirmRebuild.value) {
    confirmRebuild.value = true
    return
  }
  confirmRebuild.value = false
  building.value = true
  report.value = null
  progress.value = ''
  try {
    // 源上下文→源索引；库上下文→库索引（未打开任何笔记时按钮已禁用）
    report.value =
      viewContext.value === 'source' ? await api.buildIndex() : await api.buildLibraryIndex()
  } catch (e) {
    await alertDialog(String(e))
  } finally {
    building.value = false
    progress.value = ''
  }
}

async function toggleUnlinked() {
  showUnlinked.value = !showUnlinked.value
  if (showUnlinked.value) {
    unlinked.value = await api.getUnlinked()
  }
}

/** T4.1–T4.4：在应用内跑全库巡检（源数据仍为只读） */
async function runVerify() {
  verifying.value = true
  verifyReport.value = null
  verifyProgress.value = ''
  try {
    verifyReport.value = await api.runVerify(withBench.value, false)
  } catch (e) {
    await alertDialog(String(e))
  } finally {
    verifying.value = false
    verifyProgress.value = ''
  }
}

async function saveVerifyReport() {
  if (!verifyReport.value) return
  const { open } = await import('@tauri-apps/plugin-dialog')
  const dir = await open({ directory: true })
  if (typeof dir !== 'string') return
  try {
    const paths = await api.saveVerifyReport(`${dir}/${safeFileName('M4 验收报告')}.md`, verifyReport.value)
    await alertDialog('报告已写入：\n' + paths.join('\n'))
  } catch (e) {
    await alertDialog(String(e))
  }
}

const VERIFY_GROUPS: [string, keyof VerifyReport][] = [
  ['T4.1 全库巡检（10 项）', 'inspection'],
  ['T4.0 导出产物自检', 'export_check'],
  ['T4.2 源数据零写入', 'zero_write'],
  ['T4.3 安全项', 'security'],
  ['T4.4 性能基准', 'bench'],
]

function groupOf(r: VerifyReport, k: keyof VerifyReport): VerifyCheck[] {
  return (r[k] as VerifyCheck[]) ?? []
}

// ---------- 对象存储同步（定稿 §3.7 / §5.5；GUI 中唯一的同步引擎） ----------
const objCfg = ref<ObjSyncConfigView | null>(null)
const objForm = ref<ObjSyncSettings>(emptyObjForm())
const objSecret = ref('')
const objBusy = ref('') // '' | 'save' | 'probe' | 'sync' | 'compact' | 'gc' | 'rebuild'
const objMsg = ref('')
/** 换桶/换前缀后被弃用的旧凭据条目（F3：给用户一个显式清理入口，不自动删） */
const objStaleCred = ref<string | null>(null)
const objProbeResult = ref<ObjProbe | null>(null)
const objReport = ref<ObjSyncReport | null>(null)

function emptyObjForm(): ObjSyncSettings {
  return {
    enabled: true, // 只有一种对象存储同步引擎 ⇒ 无需用户在 UI 上勾选启用
    endpoint: '',
    bucket: '',
    region: 'us-east-1', // 与后端 default_sync_region() 一致；公有云按 endpoint 自动推导
    path_style: false,
    access_key_id: '',
    credential_user: '',
    user: '',
    lib: '',
    device: '',
    device_name: '', // 已移除 UI 参数（可为空，只进 state.json 展示名）；保留字段兼容旧配置
    auto_check_on_start: true, // 与后端 default 对齐（2026-12-05 裁定④）
    debounce_secs: 4,
    auto_sync_interval_secs: 60, // 1 分钟（2026-12-27 用户裁定）；0 = 关闭
  }
}

/**
 * **定时同步周期（分钟）**：后端存秒、UI 按分钟填（`docs/云存储定时存储逻辑.md` §5.1）。
 * 分钟 × 60 落盘；0 表示关闭。后端只接受 0 或 60–86400 秒 ⇒ 1–1440 分钟。
 */
const objIntervalMin = computed({
  get: () => {
    const secs = objForm.value.auto_sync_interval_secs ?? 60
    return secs === 0 ? 0 : Math.max(1, Math.round(secs / 60))
  },
  set: (v: number) => {
    const m = Number.isFinite(Number(v)) ? Math.max(0, Math.round(Number(v))) : 0
    objForm.value.auto_sync_interval_secs = m === 0 ? 0 : m * 60
  },
})

const VIRTUAL_HOST_ONLY_SUFFIXES = [
  '.aliyuncs.com', '.amazonaws.com', '.amazonaws.com.cn', '.myqcloud.com',
  '.myhuaweicloud.com', '.r2.cloudflarestorage.com', '.backblazeb2.com',
]
const VIRTUAL_HOST_ONLY_HOSTS = ['storage.googleapis.com', 'storage.cloud.google.com']

function endpointHost(endpoint: string): string {
  return endpoint.trim().replace(/\/+$/, '').replace(/^https?:\/\//i, '').split(/[:/]/)[0].toLowerCase().replace(/\.$/, '')
}

/** 公有云只允许（或推荐）virtual-hosted；自建 MinIO / Ceph 仍需 path-style 开关。 */
function isVirtualHostOnlyEndpoint(endpoint: string): boolean {
  const host = endpointHost(endpoint)
  if (!host) return false
  return VIRTUAL_HOST_ONLY_HOSTS.includes(host) || VIRTUAL_HOST_ONLY_SUFFIXES.some((s) => host.endsWith(s))
}

function derivePublicCloudRegion(host: string): string {
  if (host.endsWith('.aliyuncs.com')) return host.split('.')[0].replace(/-internal$/, '')
  if (host.endsWith('.amazonaws.com') || host.endsWith('.amazonaws.com.cn')) {
    const parts = host.split('.')
    for (let i = 0; i < parts.length; i++) {
      if (parts[i] === 's3' || parts[i].startsWith('s3-')) return parts[i + 1] ?? ''
    }
  }
  return ''
}

/**
 * 对象存储只有一种引擎，默认启用；公有云强制 virtual-hosted（OSS 开 path-style 会 403，
 * AWS path-style 已列停用计划），Region 在默认 `us-east-1` 时按域名推导。
 * 与后端 `obj_config()` 同一口径，避免界面显示与真实连接不一致。
 */
function normalizeObjForm(cfg: ObjSyncSettings): ObjSyncSettings {
  const normalized = { ...cfg, enabled: true }
  if (!isVirtualHostOnlyEndpoint(cfg.endpoint)) return normalized
  const derived = derivePublicCloudRegion(endpointHost(cfg.endpoint))
  return {
    ...normalized,
    path_style: false,
    region: !cfg.region || (cfg.region === 'us-east-1' && derived) ? derived : cfg.region,
  }
}

/** 账号/库/设备的默认值：减少首次配置要手填的参数（形态由后端 H1 / uuid 校验）。 */
function withObjIdentityDefaults(cfg: ObjSyncSettings): ObjSyncSettings {
  const next = normalizeObjForm(cfg)
  if (!next.user.trim()) next.user = 'default'
  if (!next.lib.trim()) next.lib = newUuidV4()
  if (!next.device.trim()) next.device = newUuidV4()
  return next
}

/** uuid v4（浏览器原生；无 `crypto.randomUUID` 时用 getRandomValues 拼） */
function newUuidV4(): string {
  const c = globalThis.crypto
  if (c && typeof c.randomUUID === 'function') return c.randomUUID()
  const b = new Uint8Array(16)
  c.getRandomValues(b)
  b[6] = (b[6] & 0x0f) | 0x40
  b[8] = (b[8] & 0x3f) | 0x80
  const h = Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('')
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`
}

async function loadObj() {
  try {
    objCfg.value = await api.getObjSyncConfig()
    objForm.value = withObjIdentityDefaults({ ...emptyObjForm(), ...objCfg.value.config })
  } catch (e) {
    objMsg.value = writeErrorText(e)
  }
}

/**
 * 保存并同步 —— 原「测试连接 / 保存配置 / 探测并同步」三个按钮合并成一个。
 *
 * 先把表单落盘（Secret 进系统钥匙串后立刻清空），再走探测 + 五态同步：
 * 老配置 `enabled=false` 也随这次保存被置为启用，不必再单独保存一次。
 */
async function objSaveAndSync() {
  if (objBusy.value !== '') return
  objBusy.value = 'save'
  objMsg.value = ''
  try {
    objForm.value = withObjIdentityDefaults(objForm.value)
    const rep = await api.saveObjSyncConfig({ ...objForm.value }, objSecret.value || null)
    objStaleCred.value = rep.stale_credential
    objSecret.value = '' // 保存后立即清空，不再回显
    await loadObj()
  } catch (e) {
    objMsg.value = writeErrorText(e)
    objBusy.value = ''
    return
  }
  await objProbeAndSync()
}

/**
 * 清理被换下来的旧凭据条目（F3）。
 *
 * 为什么不让后端在保存时自动删：同一个 `服务地址|桶` 下可能还有别的库（账号/库 ID 不同），
 * 条目名是把 `服务地址|桶|账号/库` 一起哈希出来的，但用户换回原桶是常见操作 —— 自动删等于
 * 让他重新输一次 Secret。所以这里只提供**显式**入口，删完给一句回执。
 */
async function objForgetStale() {
  const u = objStaleCred.value
  if (!u) return
  objBusy.value = 'forget'
  try {
    await api.forgetObjCredential(u)
    objStaleCred.value = null
    objMsg.value = `已清理旧凭据条目 ${u}`
  } catch (e) {
    objMsg.value = writeErrorText(e)
  } finally {
    objBusy.value = ''
  }
}

/**
 * 探测并同步 —— 由 [`objSaveAndSync`] 在落盘后调用，**只 switch 后端给的 `action`**
 * （定稿 §5.5 J1 五态矩阵）。
 *
 * 修复前这里只有三态，且 `pair` 的唯一处置是「清空本地」，于是已配对设备
 * （云端非空 + 本机同身份）每次点同步都被清库（D-1）。现在：
 * - `incremental` ⇒ 直接增量同步，**零清空、零确认**；
 * - `publish`     ⇒ 上行；`state_stale` 时先重置同步状态（笔记不动，D-10）；
 * - `pair_*`      ⇒ 确认后交给后端**原子**配对（清笔记 + 清状态 + 冷启动，D-2/D-3）；
 * - `reject`      ⇒ 只提示。
 */
async function objProbeAndSync() {
  objBusy.value = 'probe'
  objMsg.value = ''
  try {
    const p = await api.objProbe()
    objProbeResult.value = p

    if (p.action === 'reject') {
      objMsg.value = `拒绝配对：${p.message}`
      return
    }

    if (p.action === 'incremental') {
      objBusy.value = 'sync'
      const rep = await api.objSync(false)
      objReport.value = rep
      objMsg.value = `增量同步（本地未清空）：${objReportSummary(rep)}`
      return
    }

    if (p.action === 'publish') {
      if (p.state_stale) {
        const ok = await confirmDialog(
          '云端该库为空，但本机还记着上次同步的内容（疑似云端被清空）。\n\n' +
            '继续将：**重置本机同步状态**（base / 水位 / 镜像 / 指纹），' +
            '再把本机笔记作为种子重新上行。\n' +
            '**本机笔记不会被删除，也不会进回收站。**\n\n确定继续？',
        )
        if (!ok) {
          objMsg.value = '已取消（本地未变）'
          return
        }
      }
      objBusy.value = 'sync'
      const rep = await api.objSync(Boolean(p.state_stale))
      objReport.value = rep
      objMsg.value = (p.state_stale ? '已重置同步状态并重新发布：' : '已发布：') + objReportSummary(rep)
      return
    }

    if (p.action === 'pair_first' || p.action === 'pair_reset') {
      const ok = await confirmDialog(pairConfirmText(p.action, p.local_notes))
      if (!ok) {
        objMsg.value = '已取消（本地未清空）'
        return
      }
      objBusy.value = 'sync'
      const rep = await api.objPairReset(p.action)
      objReport.value = rep.sync
      objMsg.value =
        `已清空本地 ${rep.cleared} 篇（已进回收站）、重置同步状态，` +
        `以云端内容冷启动：${objReportSummary(rep.sync)}`
      return
    }

    objMsg.value = `未知动作「${p.action}」——请升级客户端后再试`
  } catch (e) {
    objMsg.value = writeErrorText(e)
  } finally {
    objBusy.value = ''
  }
}

/**
 * 配对确认文案。
 *
 * `pair_reset` 那段是**产品裁定的原文**，不得改写、不得省略；
 * `pair_first` 在本地 0 篇时不吓唬用户（本来就是空库，谈不上「清空」）。
 */
function pairConfirmText(action: string, localNotes: number): string {
  if (action === 'pair_first' && localNotes === 0) {
    return (
      '本机还没有笔记与同步状态，云端已有数据。\n\n' +
      '继续将以云端内容建立本机库。\n\n确定继续？'
    )
  }
  if (action === 'pair_first') {
    return (
      '本机还没有同步状态，但本地已有 ' +
      localNotes +
      ' 篇笔记；云端也有数据。\n\n' +
      '继续将：清空本机笔记 → 以云端内容冷启动。\n' +
      '**未上传到云端的本机改动将无法保留。**\n\n确定继续？'
    )
  }
  return (
    '本地会清空，以云存储上内容为准。\n\n' +
    '继续将：清空本机笔记 → 以云端内容冷启动。\n' +
    '**未上传到云端的本机改动将无法保留。**\n\n确定继续？'
  )
}

async function objCompact() {
  objBusy.value = 'compact'
  objMsg.value = ''
  try {
    const r = await api.objCompact()
    objMsg.value =
      (r.skipped ? `已跳过：${r.reason}` : '云端历史合并完成') +
      `（折叠 ${r.segments} 段 / ${r.records} 条记录；删本机旧段 ${r.deleted_segments} 个` +
      `，log_floor=${r.log_floor}；剪掉旧快照 ${r.pruned.length} 个` +
      (r.snapshot_hash ? `；新快照 ${r.snapshot_hash.slice(0, 12)}…` : '') +
      '）'
  } catch (e) {
    objMsg.value = writeErrorText(e)
  } finally {
    objBusy.value = ''
  }
}

async function objGc() {
  objBusy.value = 'gc'
  objMsg.value = ''
  try {
    const r = await api.objGc()
    objMsg.value =
      (r.skipped ? `已跳过：${r.reason}` : '云端冗余清理完成') +
      `（扫描 ${r.scanned} 个对象，可达集 ${r.reachable} 个，删除 ${r.deleted.length} 个）`
  } catch (e) {
    objMsg.value = writeErrorText(e)
  } finally {
    objBusy.value = ''
  }
}

/** **重建云端**（§3.7）：清 `{user}/{lib}/` + 本机全量重上行 —— 警示原文不得省略。 */
async function objRebuild() {
  const ok = await confirmDialog(
    '将清空云存储上的全部内容，并以本机笔记重新上传。\n' +
      '**其他设备上未同步到云端的改动将无法保留。**\n\n确定继续？',
  )
  if (!ok) return
  objBusy.value = 'rebuild'
  objMsg.value = ''
  try {
    const r = await api.objRebuildCloud()
    objMsg.value = `重建完成：删除云端 ${r.deleted} 个对象，重传 ${r.published} 篇。${r.message}`
  } catch (e) {
    objMsg.value = writeErrorText(e)
  } finally {
    objBusy.value = ''
  }
}


async function update(patch: Partial<Settings>) {
  if (!settings.value) return
  settings.value = { ...settings.value, ...patch }
  await api.updateSettings(settings.value)
}
</script>

<template>
  <div class="settings-page">
    <h2>设置</h2>

    <div class="settings-row">
      <label>主数据目录（笔记库）</label>
      <span>{{ settings?.library_dir || '（未设置）' }}</span>
      <button @click="chooseLibraryDir">选择…</button>
      <span style="color: var(--text-2); font-size: 12px">当前上下文：{{ ctxText }}</span>
    </div>

    <div class="settings-row">
      <label>源数据目录（只读，仅用于导入/导出）</label>
      <span>{{ settings?.source_dir || '（未设置）' }}</span>
      <button @click="chooseSourceDir">选择…</button>
    </div>

    <div class="settings-row">
      <label>索引目录</label>
      <span>~/.zhiluo/</span>
    </div>

    <!-- ========== 回收站（笔记库；T7：根 = 库根，不依赖云同步） ========== -->
    <template v-if="settings?.library_dir">
      <div class="settings-row" style="margin-top: 20px">
        <label>回收站（笔记库）</label>
        <button :disabled="trashBusy" @click="toggleTrash">
          {{
            showTrash
              ? '收起'
              : `查看（${trashStats?.items ?? 0} 项 / ${formatSize(trashStats?.bytes ?? 0)}）`
          }}
        </button>
        <button :disabled="trashBusy" @click="openTrashDir">打开目录</button>
        <span style="color: var(--text-2); font-size: 12px">
          保留 {{ trashStats?.retention_days ?? 30 }} 天；位置：{{ trashStats?.root }}/_trash
        </span>
      </div>
      <div v-if="showTrash" class="report-box trash-box">
        <div v-for="t in trashItems" :key="t.guid" class="settings-row">
          <span style="flex: 1">
            {{ t.title }}
            <span style="color: var(--text-2)">
              （{{ formatSize(t.size) }}，移除于 {{ t.removed_at }}，剩 {{ t.days_left }} 天）
            </span>
            <span v-if="!t.restorable" class="trash-bad">· 不可恢复：{{ t.reason }}</span>
            <span v-else-if="!t.has_snapshot" class="trash-warn">
              · 旧墓碑（无恢复载荷）：只能恢复文件，不能还原清单行
            </span>
          </span>
          <button :disabled="trashBusy || !t.restorable" @click="restoreNote(t)">
            恢复
          </button>
        </div>
        <div v-if="!trashItems.length" style="color: var(--text-2)">回收站为空</div>
        <div class="settings-row" style="margin-top: 6px">
          <button :disabled="trashBusy" @click="purgeNow">立即清理超期项</button>
        </div>
        <div v-if="trashMsg" class="trash-msg">{{ trashMsg }}</div>
      </div>
    </template>

    <!-- 病例：医师签名默认值（病例表单「六 · 验效复察」末尾的「医师签名」） -->
    <div class="settings-row">
      <label>医师姓名</label>
      <input
        type="text"
        :value="settings?.doctor_name"
        placeholder="如：李某某"
        maxlength="20"
        style="width: 140px"
        @change="update({ doctor_name: ($event.target as HTMLInputElement).value.trim() })"
      />
      <span style="color: var(--text-2); font-size: 12px">
        病例「医师签名」的默认值：新建病例自动带入；已有签名不覆盖
      </span>
    </div>

    <div class="settings-row">
      <label>字号</label>
      <select :value="settings?.font_size" @change="update({ font_size: Number(($event.target as HTMLSelectElement).value) })">
        <option :value="14">14px</option>
        <option :value="16">16px</option>
        <option :value="18">18px</option>
        <option :value="20">20px</option>
      </select>
    </div>

    <div class="settings-row">
      <label>主题</label>
      <select :value="settings?.theme" @change="update({ theme: ($event.target as HTMLSelectElement).value })">
        <option value="system">跟随系统</option>
        <option value="light">浅色</option>
        <option value="dark">深色</option>
      </select>
    </div>

    <div class="settings-row">
      <label>阅读区最大宽度</label>
      <input
        type="number"
        :value="settings?.read_width"
        min="600"
        max="1400"
        step="20"
        @change="update({ read_width: Number(($event.target as HTMLInputElement).value) })"
      />
      <span>px</span>
    </div>

    <div class="settings-row">
      <label>允许加载远程图片</label>
      <input
        type="checkbox"
        :checked="settings?.allow_remote"
        @change="update({ allow_remote: ($event.target as HTMLInputElement).checked })"
      />
      <span style="color: var(--text-2); font-size: 12px">默认关：加载远程图片会向第三方泄漏阅读行为</span>
    </div>

    <!-- ========== 对象存储同步（唯一引擎；定稿 §3.7 / §5.5） ========== -->
    <div class="settings-row" style="margin-top: 20px">
      <label>对象存储同步</label>
      <span style="color: var(--text-2); font-size: 12px">
        阿里云 OSS / Ceph RGW / MinIO。规范序 + 规范折叠、**无角色模型**；Secret Key 只存系统钥匙串
      </span>
    </div>

    <div v-if="objCfg" class="report-box obj-form">
      <div class="obj-legend">
        <span class="obj-tag tag-shared">多设备一致</span> 各设备填同一份，才会同步同一份笔记
        <span class="obj-tag tag-local">本机唯一</span> 每台设备自动生成，勿复制
      </div>
      <div class="settings-row">
        <label>Endpoint <span class="obj-tag tag-shared">多设备一致</span></label>
        <input class="text-input" v-model="objForm.endpoint" placeholder="oss-cn-beijing.aliyuncs.com" />
      </div>
      <div class="settings-row">
        <label>Bucket <span class="obj-tag tag-shared">多设备一致</span></label>
        <input class="text-input" v-model="objForm.bucket" placeholder="zhiluo" style="width: 200px" />
      </div>
      <div class="settings-row">
        <label>Access Key</label>
        <input class="text-input" v-model="objForm.access_key_id" placeholder="AK…" />
        <input
          class="text-input"
          v-model="objSecret"
          type="password"
          :placeholder="objCfg.credential_set ? '已存钥匙串（留空沿用）' : 'Secret Key…'"
        />
      </div>
      <div class="settings-row">
        <label title="多设备必须一致；H1 硬约束：必须是英文 ID（^[a-z0-9][a-z0-9_-]{1,31}$），不是昵称">账号 ID <span class="obj-tag tag-shared">多设备一致</span></label>
        <input class="text-input" v-model="objForm.user" placeholder="default" style="width: 150px" />
        <span class="obj-hint">留空用 default；纯英文小写 ID</span>
      </div>
      <div class="settings-row">
        <label title="多设备必须一致：两台设备填同一个库 ID 才会同步同一份笔记">库 ID <span class="obj-tag tag-shared">多设备一致</span></label>
        <input class="text-input obj-uuid" v-model="objForm.lib" placeholder="自动生成" />
        <button
          title="换一个新的库 ID = 新建一份云端库（需重新探测并同步）"
          @click="objForm.lib = newUuidV4()"
        >
          随机
        </button>
        <span class="obj-hint">多设备填同一个</span>
      </div>
      <details class="obj-adv">
        <summary>自建 MinIO / 兼容存储才需要（设备 ID / 区域 / path-style）</summary>
        <div class="settings-row">
          <label>path-style 寻址</label>
          <label class="inline-check">
            <input
              v-model="objForm.path_style"
              type="checkbox"
              :disabled="isVirtualHostOnlyEndpoint(objForm.endpoint)"
            />
          </label>
          <span class="obj-hint" v-if="isVirtualHostOnlyEndpoint(objForm.endpoint)">
            公有云固定三级域名（path-style 不适用）
          </span>
          <span class="obj-hint" v-else>自建 MinIO / Ceph 通常需要开启</span>
        </div>
        <div class="settings-row">
          <label title="每台设备独立：重装 = 新 uuid，绝不复用、绝不复制到另一台设备">设备 ID <span class="obj-tag tag-local">本机唯一</span></label>
          <input class="text-input obj-uuid" v-model="objForm.device" />
          <button @click="objForm.device = newUuidV4()">重新生成</button>
        </div>
        <div class="settings-row">
          <label>区域 Region</label>
          <input class="text-input" v-model="objForm.region" placeholder="us-east-1" style="width: 170px" />
          <span class="obj-hint">公有云按 Endpoint 自动推导，自建留空即可</span>
        </div>
      </details>
      <div class="settings-row">
        <label title="保存后最多 1 分钟内重排计时器，无需重启">定时同步</label>
        <input
          class="text-input"
          v-model.number="objIntervalMin"
          type="number"
          min="0"
          max="1440"
          style="width: 80px"
        />
        <span class="progress-text" style="margin: 0">分钟/次（0 = 关闭，最小 1 分钟）</span>
        <label class="inline-check" title="启动后立刻同步一次（默认开）">
          <input v-model="objForm.auto_check_on_start" type="checkbox" /> 启动时同步一次
        </label>
      </div>
      <div class="settings-row">
        <label>操作</label>
        <button :disabled="objBusy !== ''" @click="objSaveAndSync">
          {{
            objBusy === 'save' || objBusy === 'probe' || objBusy === 'sync'
              ? '保存并同步中…'
              : '保存并同步'
          }}
        </button>
        <button
          :disabled="objBusy !== ''"
          title="把超过 7 天的云端日志段折叠成一个快照（只整理历史，内容文件不动；新设备冷启动因此变快）"
          @click="objCompact"
        >
          {{ objBusy === 'compact' ? '合并中…' : '合并云端历史' }}
        </button>
        <button
          :disabled="objBusy !== ''"
          title="删除不再被任何设备引用的冗余对象；对象超过 7 天无引用才回收，回收站保留 30 天"
          @click="objGc"
        >
          {{ objBusy === 'gc' ? '清理中…' : '清理云端冗余' }}
        </button>
        <button :disabled="objBusy !== ''" style="color: var(--danger)" @click="objRebuild">
          重建云端
        </button>
        <span class="obj-hint" style="margin-left: 8px">
          后台每 30 分钟自检，会自动做这两件事：云端历史超 7 天自动合并、冗余对象超 7 天自动清理（回收站保留 30 天）；手动按钮只是立即触发一次。
        </span>
      </div>
      <div v-if="objProbeResult" class="progress-text">
        探测：{{ objActionText(objProbeResult.action) }}（云端 {{ objProbeResult.cloud }} / 本地
        {{ objProbeResult.local }}）・云端对象 {{ objProbeResult.cloud_objects }} ・云端设备
        {{ objProbeResult.cloud_devices.length }} 台 ・{{ objProbeResult.message }}
      </div>
      <div class="progress-text" style="white-space: pre-wrap">{{ objMsg }}</div>
      <div v-if="objStaleCred" class="progress-text">
        旧凭据条目 <code>{{ objStaleCred }}</code> 仍留在系统钥匙串（换回原桶时可直接复用）。
        <button :disabled="objBusy !== ''" @click="objForgetStale">清理旧凭据</button>
      </div>
      <div v-if="objReport && objReport.alarms && objReport.alarms.length" class="report-box">
        <div v-for="(a, i) in objReport.alarms" :key="i" class="trash-warn">
          [{{ a.code }}] {{ a.message }}
        </div>
      </div>
    </div>

    <div class="settings-row">
      <label>检索索引</label>
      <button :disabled="building || !canRebuild" @click="rebuild()">
        {{ building ? '构建中…' : confirmRebuild ? '确认重建？（再次点击）' : (viewContext === 'source' ? '重建源索引' : '重建检索索引') }}
      </button>
      <span class="progress-text">{{ progress }}</span>
    </div>
    <div class="settings-row">
      <label>清单恢复</label>
      <button
        :disabled="manifestBusy || !manifestMissing"
        :title="manifestMissing ? '' : '清单正常，无需恢复'"
        @click="manifestRebuild"
      >
        {{ manifestBusy ? '恢复中…' : '重建清单（恢复）' }}
      </button>
      <span class="progress-text">
        {{ manifestMissing ? '⚠️ 检测到清单缺失（库内有笔记目录但 export.db 丢失）' : '清单正常' }}
      </span>
    </div>
    <div v-if="manifestReport" class="report-box">
      清单重建完成：{{ manifestReport.rows }} 行
      <template v-if="manifestReport.warnings.length">
        {{ '\n' }}警告：
        <div v-for="w in manifestReport.warnings" :key="w" style="color: var(--danger)">- {{ w }}</div>
      </template>
      {{ '\n' }}请再点一次「重建检索索引」刷新检索；是否「重建云端」由你自行决定（重建后所有笔记将全量重上行）。
    </div>
    <div v-if="report" class="report-box">
      校验：{{ report.ok ? '✅ 全部通过' : '⚠️ 存在偏离项' }}
      笔记数：{{ report.note_count }}（源库 {{ report.source_note_count }} / 包 {{ report.package_count }}）
      附件 Tier：T1={{ report.tier1 }} T2={{ report.tier2 }} T3={{ report.tier3 }} T4={{ report.tier4 }} DB缺失={{ report.db_missing }}
      耗时：{{ report.elapsed_ms }} ms
      <template v-if="report.warnings.length">
        {{ '\n' }}警告：
        <div v-for="w in report.warnings" :key="w" style="color: var(--danger)">- {{ w }}</div>
      </template>
    </div>

    <div class="settings-row" style="margin-top: 20px">
      <label>未关联附件</label>
      <button @click="toggleUnlinked">{{ showUnlinked ? '收起' : '查看' }}</button>
    </div>
    <div v-if="showUnlinked" class="report-box">
      <div v-for="a in unlinked" :key="a.file_path" class="attach-chip" style="margin: 2px" @click="previewAtt = a">
        📎 {{ a.display_name }}（{{ formatSize(a.size) }}）
      </div>
      <div style="color: var(--text-2); margin-top: 6px">
        点击可预览；程序不做自动归属（严禁自动绑定）。
      </div>
    </div>
    <AttachmentModal v-if="previewAtt" :attachment="previewAtt" @close="previewAtt = null" />

    <div v-if="isDev" class="settings-row" style="margin-top: 20px">
      <label>验收巡检</label>
      <button :disabled="verifying || !settings?.source_dir" @click="runVerify">
        {{ verifying ? '巡检中…' : '运行全库巡检' }}
      </button>
      <label class="inline-check">
        <input v-model="withBench" type="checkbox" /> 含性能基准
      </label>
      <button v-if="verifyReport" @click="saveVerifyReport">保存报告…</button>
      <span class="progress-text">{{ verifyProgress }}</span>
    </div>
    <div v-if="isDev && verifyReport" class="report-box">
      <div :class="verifyReport.ok ? 'verify-ok' : 'verify-bad'">
        {{ verifyReport.ok ? '✅ 全部通过' : '⚠️ 存在未通过项' }}・{{ verifyReport.elapsed_ms }} ms・{{ verifyReport.data_dir }}
      </div>
      <div v-for="[title, key] in VERIFY_GROUPS" :key="key" class="verify-group">
        <div class="verify-title">{{ title }}</div>
        <div v-for="c in groupOf(verifyReport, key)" :key="c.id" class="verify-item">
          <span class="verify-mark">{{ c.skipped ? '－' : c.passed ? '✅' : '❌' }}</span>
          <span><b>[{{ c.id }}]</b> {{ c.name }}</span>
          <div class="verify-actual">实测：{{ c.actual }}</div>
          <div class="verify-actual">期望：{{ c.expected }}</div>
          <div v-for="s in c.samples" :key="s" class="verify-sample">· {{ s }}</div>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.text-input {
  width: 220px;
  font-size: 12px;
  padding: 3px 6px;
}
.inline-check {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 12px;
  color: var(--text-2);
  width: auto;
}
/* 对象存储基础配置：标签列收窄、高级项折叠，减少一眼要填的参数 */
.obj-form > .settings-row > label:first-child,
.obj-adv .settings-row > label:first-child {
  width: 132px;
  display: inline-flex;
  align-items: center;
  gap: 5px;
}
/* 多设备维度标记：多设备一致（必须填同一份）/ 本机唯一（每台独立） */
.obj-tag {
  font-size: 10px;
  line-height: 16px;
  padding: 0 5px;
  border-radius: 4px;
  white-space: nowrap;
  flex: none;
  font-weight: 400;
}
.tag-shared {
  color: #8a3d25;
  background: #f6e3dc;
}
.tag-local {
  color: var(--text-2);
  background: #efeae0;
}
.obj-legend {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 4px 6px;
  color: var(--text-2);
  font-size: 11.5px;
  line-height: 18px;
  margin-bottom: 12px;
  padding-bottom: 10px;
  border-bottom: 1px dashed var(--border);
}
.obj-form .obj-uuid {
  width: 230px;
  font-family: ui-monospace, Menlo, Consolas, monospace;
  font-size: 11px;
}
.obj-hint {
  color: var(--text-2);
  font-size: 12px;
}
.obj-adv {
  margin: 2px 0 10px;
}
.obj-adv > summary {
  cursor: pointer;
  color: var(--text-2);
  font-size: 12px;
  user-select: none;
  margin-bottom: 12px;
}
.verify-ok {
  color: #2e7d32;
  font-weight: 600;
}
.verify-bad {
  color: var(--danger);
  font-weight: 600;
}
.verify-group {
  margin-top: 10px;
}
.verify-title {
  font-weight: 600;
  margin-bottom: 4px;
}
.verify-item {
  display: grid;
  grid-template-columns: 20px 1fr;
  column-gap: 6px;
  font-size: 12px;
  margin-bottom: 6px;
}
.verify-mark {
  grid-row: span 2;
}
.verify-actual,
.verify-sample {
  grid-column: 2;
  color: var(--text-2);
}
.verify-sample {
  color: var(--danger);
}
/* 回收站（库根）：不可恢复 / 旧墓碑 / 操作结果 */
.trash-box {
  max-height: 320px;
  overflow: auto;
}
.trash-bad {
  color: var(--danger);
}
.trash-warn {
  color: #a85c00;
}
.trash-msg {
  margin-top: 8px;
  padding-top: 8px;
  border-top: 1px solid var(--border);
  color: var(--text-2);
  white-space: pre-wrap;
}
</style>
