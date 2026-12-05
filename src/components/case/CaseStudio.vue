<script setup lang="ts">
// 病例工作台外壳：病例列表 / 六步导航 / 表单 / 预览与图谱 / 保存编排。
//
// ## 一份病例的生命周期
//
// ```
// 新建（内存 blankCase，guid=null，草稿落 localStorage）
//   └─ 首次保存 ─→ createNote(title=患者·第N诊·主诉, location=/针灸病例/{患者}/, md=caseMarkdown)
//                    └─→ saveCaseData(case.json)   ← 此后每次保存写 case.json，正文同步过则随之刷新
// 「生成正文」───→ saveNoteSource(caseMarkdown)     ← 显式改写 note.md（并置 bodySynced）
// ```
//
// **为什么首次保存才建篇**：建篇要写 `note.md` 与清单行，属于不可轻弃的副作用。若在点「新建」时就
// 建好，用户写一半放弃 → 库里留一堆「未命名 · 第1诊」空笔记。延迟到首次保存，标题也才拿得到内容
// （`caseTitle` 含主诉），不会出现「改完名字标题还是旧的」。
//
// ## 两条写路径互不覆盖
//
// 「生成正文」显式写 `note.md`；表单保存（saveNow）在**正文已与 case.json 同步**时也顺手刷新
// `note.md`（`bodySynced`，见下）—— 少一次点击，且正文始终是最新数据的视图。
// 打开病例时用 `getNoteSource` 比对：正文与 `caseMarkdown(doc)` 一致 ⇒ 同步过，保存随之刷新；
// 不一致（用户在阅读器里手改过 / 旧版遗留的陈旧正文）⇒ 不刷新，保护手改内容，
// 想同步就显式点「生成正文」。`case.json` 与正文从此不会互相冲掉手改。
import { computed, onMounted, onUnmounted, ref } from 'vue'
import { api, writeErrorText, type CaseBrief, type CaseIssue, type NoteItem, type TreeNode } from '../../api'
import { emptyDict, normalizeDictSnapshot, type DictSnapshot } from '../../case/dict'
import { blankCase, normalizeCase, stepDone, type CaseDoc } from '../../case/types'
import {
  CASES_ROOT, caseLocation, caseMarkdown, caseNameFromTitle, caseRelocation, caseText, caseTitle, nextDistinctName, tplText,
} from '../../case/text'
import { ALL_M, NATURES, STEPS, P_INDEX } from '../../case/data'
import { downloadText, printCase } from '../../caseexport'
import { confirmDialog } from '../../dialog'
import CaseForm from './CaseForm.vue'
import CasePaper from './CasePaper.vue'
import MeridianMap from './MeridianMap.vue'

const emit = defineEmits<{ (e: 'back'): void }>()

/** 未建篇的新病例草稿（换机不同步，接受） */
const DRAFT_KEY = 'zhiluo.case.draft.v1'
/** 右栏（预览/图谱）展开状态：窄窗口下默认收起，用户手动改过就按用户的来 */
const SIDE_KEY = 'zhiluo.case.side.v1'
/** 低于这个宽度自动收起右栏 —— 236 rail + 376 side 之后中栏已经放不下表单了 */
const SIDE_AUTO_COLLAPSE = 1180

const dict = ref<DictSnapshot>(emptyDict())
const list = ref<NoteItem[]>([])
const doc = ref<CaseDoc | null>(null)
const guid = ref<string | null>(null)
/** 磁盘上的当前标题（判断要不要 rename） */
const noteTitle = ref('')
const dirty = ref(false)
const saving = ref(false)
const loading = ref(false)
const status = ref('')
const err = ref('')
const notice = ref('')
const step = ref(0)
/** 右栏页签：**图谱优先**（建病例时先选穴），其次医案预览，最后模板 */
const tab = ref<'preview' | 'map' | 'template'>('map')
const mapSel = ref('')
const mapView = ref('F')
const filter = ref('')
const formRef = ref<InstanceType<typeof CaseForm> | null>(null)
/**
 * 设置里的「医师姓名」（`settings.doctor_name`）。
 * 只做**签名为空**时的默认值 —— 已有签名（别的医师的记录、或本人手写的不同写法）一律不动，
 * 否则打开旧病例就悄悄换掉落款，责任归属会错。
 */
const doctorName = ref('')

// —— 病例索引（后端扫出来的扁平表）+ 结构化筛选 ——
//
// 为什么两套数据并存：`list` 是**清单**（"库里有哪些篇"），`scan` 是**索引**（"每篇填了什么"）。
// 清单里有、索引里没有的（目录里放了普通笔记、或 case.json 坏了）照样要能在列表里看到并打开，
// 所以筛选时索引缺失就退回"只按标题匹配"，绝不因为索引不全而把病例从列表里藏掉。
const briefs = ref<Record<string, CaseBrief>>({})
const issues = ref<CaseIssue[]>([])
const timeline = ref<{ patient: string; visits: CaseBrief[] }[]>([])
/** 列表 / 时间线 两种找病例的方式 */
const listMode = ref<'list' | 'timeline'>('list')
/** 结构化筛选条件（空串 = 不限） */
const fName = ref('')
const fMer = ref('')
const fNature = ref('')
const fFrom = ref('')
const fTo = ref('')
const fHasRx = ref(false)
const fBroken = ref(false)

/** 右栏是否展开（窄窗口默认收起；用户手动切换过就记在 localStorage） */
const sideOpen = ref(true)
/** 模板页签：默认纯文本（能直接粘进 Word），可切 Markdown */
const tplMd = ref(false)
/** 顶栏「导出」下拉是否展开 */
const exportOpen = ref(false)
/**
 * 正文（note.md）是否与 case.json 同步：同步过 ⇒ 保存时顺手刷新正文。
 * 判定：打开病例时比对 note.md 与 caseMarkdown(doc)（一致 ⇒ 同步过）；
 * 建篇（写入即同步）与显式「生成正文」置 true；newCase 归 false。
 * 不一致 ⇒ 用户手改过或遗留陈旧正文，保存不得覆盖，只能显式「生成正文」。
 */
const bodySynced = ref(false)

let noticeTimer: number | undefined
let saveTimer: number | undefined

const done = computed(() => (doc.value ? stepDone(doc.value) : []))
const doneCount = computed(() => done.value.filter(Boolean).length)

/** 是否有任何结构化条件被启用（用于显示"筛选中"与清空按钮） */
const filterActive = computed(
  () => !!(fName.value.trim() || fMer.value || fNature.value || fFrom.value || fTo.value || fHasRx.value || fBroken.value),
)

/** 一条笔记能不能通过当前筛选。索引缺失（普通笔记）时只按标题兜底 */
function pass(n: NoteItem): boolean {
  const kw = filter.value.trim()
  if (kw && !n.title.includes(kw)) return false
  const b = briefs.value[n.guid]
  if (fBroken.value) return !!b && !!b.problem
  if (!b) return !filterActive.value
  if (fName.value.trim() && !b.name.includes(fName.value.trim())) return false
  if (fMer.value && b.primary !== fMer.value && !b.secondary.includes(fMer.value)) return false
  if (fNature.value && !b.natures.includes(fNature.value)) return false
  if (fHasRx.value && b.n_points === 0) return false
  if (fFrom.value && b.date && b.date < fFrom.value) return false
  if (fTo.value && b.date && b.date > fTo.value) return false
  return true
}

const shownList = computed(() => list.value.filter(pass))

/** 时间线也吃同一套筛选：按 guid 圈出允许显示的那些篇，再按后端的顺序过滤 */
const shownTimeline = computed(() => {
  const ok = new Set(shownList.value.map((n) => n.guid))
  return timeline.value
    .map((g) => ({ patient: g.patient, visits: g.visits.filter((v) => ok.has(v.guid)) }))
    .filter((g) => g.visits.length > 0)
})

function clearFilters() {
  filter.value = ''
  fName.value = ''
  fMer.value = ''
  fNature.value = ''
  fFrom.value = ''
  fTo.value = ''
  fHasRx.value = false
  fBroken.value = false
}

const heading = computed(() => (doc.value ? `${doc.value.meta.name || '未命名患者'} · 第${doc.value.meta.visit}诊` : ''))

function toast(msg: string) {
  notice.value = msg
  if (noticeTimer) clearTimeout(noticeTimer)
  noticeTimer = window.setTimeout(() => (notice.value = ''), 2600)
}

async function loadDoctorName() {
  try {
    // 读不到设置（库未打开 / 老配置无此字段）就当没设：病例签名照常手填，不报错
    doctorName.value = ((await api.getSettings()).doctor_name || '').trim()
  } catch {
    doctorName.value = ''
  }
}

/** 签名为空则补上设置里的医师姓名；已有签名不覆盖 */
function applyDoctorDefault(d: CaseDoc | null) {
  if (d && !d.meta.doctor.trim() && doctorName.value) d.meta.doctor = doctorName.value
}

/* ---------------------------------------------------------------- 载入 */

onMounted(async () => {
  // 字典失败不挡路：`normalizeDictSnapshot` 会把任何形状收成空表，界面照常能用
  try {
    dict.value = normalizeDictSnapshot(await api.getCaseDict())
  } catch {
    dict.value = emptyDict()
  }
  // 必须在 restoreDraft 之前：草稿里的签名可能也是空的，要能一起补上
  await loadDoctorName()
  restoreSide()
  window.addEventListener('resize', onResize)
  await loadList()
  restoreDraft()
})

onUnmounted(() => window.removeEventListener('resize', onResize))

/* ---------------------------------------------------------------- 右栏折叠 */

/**
 * 恢复右栏展开状态。
 *
 * 三栏是固定宽 `236 + 1fr + 376`：窗口窄到 1100 以下时中栏（表单）会被挤成一条缝。
 * 所以**窄窗口默认收起右栏**，但只在"用户没表过态"时按这个默认值；
 * 一旦用户手动点过折叠按钮，就永远按他最后的选择（不要每次 resize 都覆盖人家的决定）。
 */
function restoreSide() {
  const saved = localStorage.getItem(SIDE_KEY)
  if (saved === '0' || saved === '1') {
    sideOpen.value = saved === '1'
    return
  }
  sideOpen.value = window.innerWidth >= SIDE_AUTO_COLLAPSE
}

function toggleSide() {
  sideOpen.value = !sideOpen.value
  try {
    localStorage.setItem(SIDE_KEY, sideOpen.value ? '1' : '0')
  } catch {
    /* 隐私模式写不了就只在本次会话生效 */
  }
}

/** 只在"用户没表过态"时跟随窗口宽度 */
function onResize() {
  if (localStorage.getItem(SIDE_KEY)) return
  sideOpen.value = window.innerWidth >= SIDE_AUTO_COLLAPSE
}

/** 收集 `/针灸病例/` 子树下所有目录（list_notes 只按 location 精确匹配，故需逐目录查） */
function collectPaths(nodes: TreeNode[], target: string, out: string[] = []): string[] {
  for (const n of nodes) {
    if (n.path === target || n.path.startsWith(target)) out.push(n.path)
    if (n.children?.length) collectPaths(n.children, target, out)
  }
  return out
}

/**
 * 错误文案归一：`NO_CONTEXT`（还没打开笔记库）是**初始化前的正常状态**，不是故障 ——
 * 弹一条红字会把「你还没建库」说成「程序错了」。这种情况只给一行中性提示。
 */
function friendlyErr(e: unknown): string {
  const s = writeErrorText(e)
  if (s.includes('NO_CONTEXT')) {
    status.value = '笔记库未就绪：先在「浏览」页新建笔记或初始化库，病例列表才会出现'
    return ''
  }
  return s
}

async function loadList() {
  try {
    const tree = await api.getTree()
    const rootPath = `/${CASES_ROOT}/`
    const paths = collectPaths(tree, rootPath)
    if (!paths.length) {
      list.value = []
      await refreshIndex()
      return
    }
    const groups = await Promise.all(paths.map((p) => api.listNotes(p, null, null)))
    list.value = groups.flat().sort((a, b) => (a.data_modified < b.data_modified ? 1 : -1))
  } catch (e) {
    err.value = friendlyErr(e)
  }
  await refreshIndex()
}

/**
 * 刷新病例索引（后端一次扫完，返回扁平表 + 问题表 + 患者时间线）。
 *
 * 索引失败**不挡路**：筛选面板退化成"只按标题找"，列表照常可用 ——
 * 一个辅助功能不该让主面板白屏。
 */
async function refreshIndex() {
  try {
    const scan = await api.listCases()
    briefs.value = Object.fromEntries(scan.cases.map((c) => [c.guid, c]))
    issues.value = scan.issues
    timeline.value = scan.timeline
  } catch (e) {
    // 库未初始化时 list_cases 会报 WRONG_CONTEXT，与 loadList 一样降级为中性提示
    const s = friendlyErr(e)
    if (s) err.value = s
  }
}

function restoreDraft() {
  try {
    const raw = localStorage.getItem(DRAFT_KEY)
    if (!raw) return
    const d = normalizeCase(JSON.parse(raw))
    applyDoctorDefault(d)
    doc.value = d
    guid.value = null
    noteTitle.value = ''
    step.value = 0
    status.value = '已恢复未保存的草稿（保存后才会建篇）'
  } catch {
    localStorage.removeItem(DRAFT_KEY)
  }
}

/* ---------------------------------------------------------------- 打开 / 新建 */

async function open(item: Pick<NoteItem, 'guid' | 'title'>) {
  if (dirty.value && guid.value) await saveNow()
  loading.value = true
  err.value = ''
  try {
    const raw = await api.getCaseData(item.guid)
    let parsed: unknown = null
    if (raw) {
      try {
        parsed = JSON.parse(raw)
      } catch {
        parsed = null // case.json 坏了 ⇒ 当空病例，至少能打开并覆盖修复
        toast('case.json 解析失败，已按空病例载入（保存将覆盖）')
      }
    }
    doc.value = parsed ? normalizeCase(parsed) : normalizeCase({ meta: { name: caseNameFromTitle(item.title) } })
    guid.value = item.guid
    noteTitle.value = item.title
    dirty.value = false
    step.value = 0
    // 标题（患者·诊次）已经在左侧 heading 里了，这里只报"载入了"，
    // 否则顶栏出现「王秀兰 · 第1诊　已载入 · 王秀兰 · 第1诊 · 右侧…」两遍同样的话
    status.value = '已载入'
    if (doc.value.diff.primary) mapSel.value = doc.value.diff.primary
    // 判定正文是否与 case.json 同步（决定保存时要不要顺手刷新 note.md）
    try {
      const src = await api.getNoteSource(item.guid)
      bodySynced.value = !!src && src.format === 'md' && src.text.trim() === caseMarkdown(doc.value).trim()
    } catch {
      bodySynced.value = false // 读不到就按不同步处理：宁可少刷，不可覆盖手改
    }
    // **补签名放在正文比对之后**：比对的是「打开时的 case.json」与 note.md，
    // 补签名是程序性赋值（不标脏）。若正文此前同步过，下一次保存会把签名顺手写进 note.md；
    // 若正文是手改的，这里一补也绝不会触发改写（bodySynced=false 已定）。
    applyDoctorDefault(doc.value)
  } catch (e) {
    err.value = writeErrorText(e)
  } finally {
    loading.value = false
  }
}

/**
 * 从索引（时间线）里点开一篇。
 *
 * 优先拿清单里的那条（有 location、data_modified 等），拿不到就用索引里的 guid+title 直接开：
 * 清单可能还没刷新，而"点开了却打不开"比"少两个元数据"糟糕得多。
 */
function openById(v: CaseBrief) {
  const n = list.value.find((x) => x.guid === v.guid)
  void open(n ?? { guid: v.guid, title: v.title })
}

function newCase() {
  if (dirty.value && guid.value) void saveNow()
  const d = blankCase()
  applyDoctorDefault(d)
  doc.value = d
  guid.value = null
  noteTitle.value = ''
  dirty.value = false
  bodySynced.value = false
  step.value = 0
  // 建病例时先看图谱选穴，所以新建一律回到「经络图谱」页签（用户手切过的页签不跨病例保留）
  tab.value = 'map'
  status.value = '新病例（未建篇）'
  err.value = ''
}

/* ---------------------------------------------------------------- 同名患者
 *
 * 姓名就是目录名，所以「同名不同人」不能靠 guid 悄悄区分 —— 在这里当面问清：
 * 新建同名患者 ⇒ 姓名自动加序号（张三1/张三2），另起一个目录；
 * 老患者续诊   ⇒ 保留姓名，诊次跳到已有最大值 +1，落在同一个目录。
 *
 * 失焦只做检测 + 提示；弹窗放在点保存那一刻，避免和保存动作抢对话框。
 */

/** 库里已有的患者姓名：索引优先，清单标题兜底（索引坏了 / 普通笔记也占名） */
function existingPatientNames(): Set<string> {
  const names = new Set<string>()
  for (const b of Object.values(briefs.value)) {
    const n = b.name.trim()
    if (n) names.add(n)
  }
  for (const n of list.value) {
    const t = caseNameFromTitle(n.title)
    if (t) names.add(t)
  }
  return names
}

/** 姓名框失焦：只提示，不弹窗 */
function onNameBlur() {
  if (!doc.value || guid.value) return
  const name = doc.value.meta.name.trim()
  if (name && existingPatientNames().has(name)) {
    status.value = `已有「${name}」的病例，保存时会问你：新建同名患者还是老患者续诊`
  }
}

/** 建篇前兑现二选一；返回时 doc.meta.name / visit 已是最终值 */
async function resolveDuplicateName(): Promise<void> {
  if (!doc.value) return
  // 现场读当前姓名，不缓存失焦时的结果：用户可能改了又没再离开输入框
  const name = doc.value.meta.name.trim()
  if (!name) return
  const names = existingPatientNames()
  if (!names.has(name)) return // 期间库变了（别的端增删）就不再打扰

  const sameVisits = Object.values(briefs.value)
    .filter((b) => b.name.trim() === name)
    .map((b) => b.visit)
  const asNew = await confirmDialog({
    title: '发现同名患者',
    message: `库中已有「${name}」的病例。本次是新建一位同名患者，还是给老患者续诊？`,
    confirmText: '新建同名患者',
    cancelText: '老患者续诊',
    danger: false,
  })
  if (asNew) {
    const next = nextDistinctName(name, names)
    doc.value.meta.name = next
    toast(`已作为新患者建档，姓名自动改为「${next}」`)
  } else {
    const next = Math.min(999, Math.max(1, ...sameVisits.map((v) => v + 1)))
    doc.value.meta.visit = next
    toast(`将作为「${name}」的第 ${next} 诊保存`)
  }
}

/* ---------------------------------------------------------------- 保存 */
//
// ⚠️ **不要用深度 watch 标脏**。踩过：`saveNow()` 里写 `doc.updated = Date.now()`，
// 深度 watch 立刻把 dirty 又置 true ⇒ 1.2 秒后再保存 ⇒ 无限保存循环（每次还 +revision）。
// 改成「表单区的用户事件标脏」：input / change / click 都是真实录入动作，
// 且 `open()` / `newCase()` 这类程序性赋值不会冒泡事件，天然不标脏。
// 图谱「点穴入方」在表单区之外，所以 `addPointFromMap()` 里显式标脏。

function markDirty() {
  if (!doc.value) return
  dirty.value = true
  scheduleSave()
}

function scheduleSave() {
  if (saveTimer) clearTimeout(saveTimer)
  saveTimer = window.setTimeout(() => void autoSave(), 1200)
}

async function autoSave() {
  if (!doc.value || !dirty.value || saving.value) return
  if (!guid.value) {
    // 未建篇：只留本地草稿，别在用户写一半时往库里塞笔记
    try {
      localStorage.setItem(DRAFT_KEY, JSON.stringify(doc.value))
      status.value = '草稿已存本机（尚未建篇）'
    } catch {
      /* 配额满就放弃，不打扰 */
    }
    return
  }
  await saveNow(true)
}

/** 保存：无 guid 则建篇；有则只写 case.json（顺带同步标题） */
async function saveNow(quiet = false): Promise<boolean> {
  const d = doc.value
  if (!d) return false
  saving.value = true
  err.value = ''
  try {
    d.updated = Date.now()
    const json = JSON.stringify(d)

    if (!guid.value) {
      await resolveDuplicateName()
      const title = caseTitle(d)
      const location = caseLocation(d)
      // 建篇同时写正文（`note.md` 一开始就有内容，不是空壳）—— 写入即同步
      const rep = await api.createNote(title, location, caseMarkdown(d))
      guid.value = rep.guid
      noteTitle.value = title
      bodySynced.value = true
      localStorage.removeItem(DRAFT_KEY)
      await api.saveCaseData(rep.guid, json)
      await loadList()
      if (!quiet) toast('已建篇并保存')
    } else {
      await api.saveCaseData(guid.value, json)
      const title = caseTitle(d)
      if (title !== noteTitle.value) {
        // 姓名变了 ⇒ 目录也要跟着变（caseRelocation 只在姓名变化时给新目录）
        await api.renameNote(guid.value, title, caseRelocation(noteTitle.value, d))
        noteTitle.value = title
        await loadList()
      }
      // 正文与 case.json 同步过 ⇒ 随存刷新（视图始终反映最新数据）；
      // 不同步（手改过/遗留陈旧）⇒ 不动 note.md，要同步请显式「生成正文」
      if (bodySynced.value) await api.saveNoteSource(guid.value, caseMarkdown(d))
    }
    dirty.value = false
    status.value = `已保存 · ${timeText()}`
    // 索引要跟着刷新：主经脉/病性/处方这些**改完不会改标题**，不刷新的话筛选面板
    // 会一直拿着保存前的旧值（表现在"按主经脉筛"永远筛不到刚填的那篇）。
    await refreshIndex()
    if (!quiet) toast(bodySynced.value ? '已保存，正文已随存刷新' : '已保存到 case.json')
    return true
  } catch (e) {
    err.value = writeErrorText(e)
    return false
  } finally {
    saving.value = false
  }
}

/** 生成正文：把表单内容按 13 节写成 `note.md`（唯一改写正文的入口） */
async function generateBody() {
  const d = doc.value
  if (!d) return
  if (!guid.value) {
    // 还没建篇：建篇本身就会写正文
    const ok = await saveNow()
    if (ok) toast('已建篇，正文为当前表单内容')
    return
  }
  if (dirty.value) await saveNow(true)
  saving.value = true
  err.value = ''
  try {
    await api.saveNoteSource(guid.value, caseMarkdown(d))
    bodySynced.value = true
    status.value = `正文已生成 · ${timeText()}`
    toast('已生成正文（note.md）')
  } catch (e) {
    err.value = writeErrorText(e)
  } finally {
    saving.value = false
  }
}

function timeText() {
  const d = new Date()
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`
}

/* ---------------------------------------------------------------- 模板页 / 复制 */

/** 空白模板（`tplMd` 决定给 Markdown 还是纯文本）；纯函数，无状态 */
const tpl = computed(() => tplText(tplMd.value))

/**
 * 复制到剪贴板。
 *
 * 走 `navigator.clipboard` 优先，失败退回 `execCommand('copy')`（项目里已有同款回退）——
 * WKWebView 在非安全上下文/焦点异常时会直接拒绝 Clipboard API，只做第一种就是"点了没反应"。
 */
async function copyText(text: string, what: string) {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text)
      toast(`已复制${what}`)
      return
    }
  } catch {
    /* 落到下面的回退 */
  }
  try {
    const ta = document.createElement('textarea')
    ta.value = text
    ta.setAttribute('readonly', '')
    ta.style.position = 'fixed'
    ta.style.opacity = '0'
    document.body.appendChild(ta)
    ta.select()
    const ok = document.execCommand('copy')
    document.body.removeChild(ta)
    toast(ok ? `已复制${what}` : '复制失败：请手动全选复制')
  } catch {
    toast('复制失败：请手动全选复制')
  }
}

/** 保存成文件：`.md` / `.txt`。`<a download>` 起不来就退回剪贴板，不假装保存成功 */
function saveTextFile(text: string, name: string, mime = 'text/plain') {
  if (downloadText(text, name, mime)) toast(`已导出 ${name}（若没看到文件，请检查浏览器下载设置）`)
  else void copyText(text, `（${name}）`)
}

/**
 * 打印当前病例：走 `#print-root` + `@media print`，不用 iframe。
 *
 * 这里必须把 `api.printWindow` 传下去 —— `window.print()` 在 WKWebView 里静默无效，
 * `printCase()` 自己的兜底只是为了"在普通浏览器里也能跑"。
 */
async function printDoc() {
  const d = doc.value
  if (!d) return
  const r = await printCase(d, () => api.printWindow(), guid.value)
  if (r === 'no-print') toast('当前窗口不支持打印，请改用「导出」或复制到剪贴板')
  // 'fallback' = 后端打印命令失败、已退回 window.print（而在 WKWebView 里那是空操作）
  // ⇒ 不能报"已打印"，只能让用户知道这次没走通
  else if (r === 'fallback') toast('打印没能交给系统，请改用「导出」')
}

/** 导出医案：Markdown（进库/二次编辑）或纯文本（粘进 Word） */
function exportCase(kind: 'md' | 'txt') {
  const d = doc.value
  if (!d) return
  const base = caseTitle(d).replace(/[/\\:*?"<>|]/g, '／')
  if (kind === 'md') saveTextFile(caseMarkdown(d), `${base}.md`, 'text/markdown')
  else saveTextFile(caseText(d), `${base}.txt`, 'text/plain')
}

/** 顶栏「导出」下拉：选完即收起 */
function doExport(kind: 'md' | 'txt') {
  exportOpen.value = false
  exportCase(kind)
}

/* ---------------------------------------------------------------- 预览与图谱联动 */

function goStep(i: number) {
  step.value = i
  formRef.value?.scrollToStep(i)
}

/** 图谱点穴 → 入方（直接改 rx，与表单同一个 doc）。
 *
 *  同时把该穴所属经脉设为当前选中 —— 否则点完图上毫无变化，用户无法确认「点到没有」；
 *  选中后该经高亮 + 穴位带外圈（`.mpt.rx`），一次点击给三重反馈。
 *  重复入方必须**分开报**：`addRxPoint` 只在真加进去时才 push，若照样报「已入方」
 *  就成了假话（旧实现踩过：重复点同一穴，提示语仍然是「已入方：合谷」）。 */
function addPointFromMap(name: string) {
  const before = doc.value?.rx.points.length ?? 0
  formRef.value?.addRxPoint(name)
  const after = doc.value?.rx.points.length ?? 0
  const p = P_INDEX[name]
  if (p?.mer) mapSel.value = p.mer
  if (after > before) {
    markDirty()
    toast(`已入方：${name}${p ? '（' + p.code + '）' : ''}`)
  } else {
    toast(`「${name}」已在处方中`)
  }
}
</script>

<template>
  <div class="studio">
    <!-- 左：新建 / 六步 / 病例列表 -->
    <aside class="rail">
      <div class="rail-top">
        <button class="btn primary" @click="newCase">＋ 新建病例</button>
        <button class="btn" :disabled="loading" title="重新读取病例列表" @click="loadList">⟳</button>
      </div>

      <div class="block">
        <div class="block-head">
          <span>六步</span>
          <small>{{ doneCount }}/6</small>
        </div>
        <button
          v-for="(s, i) in STEPS"
          :key="s[0]"
          class="step"
          :class="{ on: step === i, done: done[i] }"
          @click="goStep(i)"
        >
          <span class="no">{{ done[i] ? '✓' : i + 1 }}</span>
          <span class="txt">
            <b>{{ s[0] }}</b>
            <small>{{ s[1] }}</small>
          </span>
        </button>
      </div>

      <div class="block list">
        <div class="block-head">
          <span>病例</span>
          <small>{{ shownList.length }}/{{ list.length }}</small>
        </div>

        <!-- 列表 / 时间线：同一批病例的两种看法（找"最新一篇" vs 找"这个人的全过程"） -->
        <div class="seg2">
          <button type="button" :class="{ on: listMode === 'list' }" @click="listMode = 'list'">列表</button>
          <button type="button" :class="{ on: listMode === 'timeline' }" @click="listMode = 'timeline'">
            时间线
          </button>
        </div>

        <input v-model="filter" class="filter" placeholder="按标题过滤…" />

        <!-- 结构化筛选：条件全部来自后端索引（caseindex），不是前端再解析一遍 case.json -->
        <details class="flt" :open="filterActive">
          <summary>
            结构化筛选
            <span v-if="filterActive" class="flt-on">已启用</span>
            <button v-if="filterActive" type="button" class="flt-clear" @click.prevent="clearFilters">清空</button>
          </summary>
          <label class="frow">
            <span>患者</span>
            <input v-model="fName" placeholder="姓名包含…" />
          </label>
          <label class="frow">
            <span>主经脉</span>
            <select v-model="fMer">
              <option value="">不限</option>
              <option v-for="m in ALL_M" :key="m.id" :value="m.id">{{ m.name }}</option>
            </select>
          </label>
          <label class="frow">
            <span>病性</span>
            <select v-model="fNature">
              <option value="">不限</option>
              <option v-for="n in NATURES" :key="n" :value="n">{{ n }}</option>
            </select>
          </label>
          <label class="frow">
            <span>就诊日期</span>
            <input v-model="fFrom" type="date" title="起" />
          </label>
          <label class="frow">
            <span>至</span>
            <input v-model="fTo" type="date" title="止" />
          </label>
          <label class="fcheck">
            <input v-model="fHasRx" type="checkbox" />
            <span>只看已开处方</span>
          </label>
          <label class="fcheck">
            <input v-model="fBroken" type="checkbox" />
            <span>只看有问题的</span>
            <em v-if="issues.length">{{ issues.length }}</em>
          </label>
        </details>

        <div class="items">
          <p v-if="!list.length" class="empty">
            还没有病例。点「＋ 新建病例」开始——保存时会建在
            <code>/{{ CASES_ROOT }}/患者/</code> 下。
          </p>
          <p v-else-if="!shownList.length" class="empty">没有符合筛选条件的病例。</p>

          <!-- 列表形态 -->
          <template v-if="listMode === 'list'">
            <button
              v-for="n in shownList"
              :key="n.guid"
              class="item"
              :class="{ on: n.guid === guid, bad: !!briefs[n.guid]?.problem }"
              :title="briefs[n.guid]?.problem || n.location"
              @click="open(n)"
            >
              <span class="t">{{ n.title }}</span>
              <small>
                <template v-if="briefs[n.guid]">
                  {{ briefs[n.guid].date }} · {{ briefs[n.guid].n_points }} 穴
                </template>
                <template v-else>{{ n.data_modified?.slice(5, 16) }}</template>
                <b v-if="briefs[n.guid]?.problem" class="badge-bad">坏</b>
              </small>
            </button>
          </template>

          <!-- 时间线形态：一组 = 一个患者，组内按日期 + 诊次升序（顺序由后端定） -->
          <template v-else>
            <div v-for="g in shownTimeline" :key="g.patient" class="tl-group">
              <div class="tl-who">
                {{ g.patient }}
                <small>{{ g.visits.length }} 诊</small>
              </div>
              <button
                v-for="v in g.visits"
                :key="v.guid"
                class="item tl-item"
                :class="{ on: v.guid === guid }"
                :title="v.dir"
                @click="openById(v)"
              >
                <span class="tl-dot" />
                <span class="t">
                  <b>{{ v.date }}</b> 第{{ v.visit }}诊
                  <em>{{ v.chief || '（无主诉）' }}</em>
                </span>
                <small>
                  {{ v.primary || '未辨经' }} · {{ v.n_points }} 穴
                  <template v-if="v.vas_before || v.vas_after"> · VAS {{ v.vas_before }}→{{ v.vas_after }}</template>
                </small>
              </button>
            </div>
          </template>
        </div>
      </div>
    </aside>

    <!-- 中：表单 -->
    <main class="main">
      <div class="head">
        <strong class="who">{{ heading || '未开始' }}</strong>
        <span class="status" :class="{ dirty }">{{ dirty ? '● 未保存' : status }}</span>
        <span v-if="saving" class="status">保存中…</span>
        <span class="spacer" />
        <button class="btn" :disabled="!doc || saving" @click="saveNow()">
          {{ guid ? '保存' : '建篇并保存' }}
        </button>
        <button class="btn" :disabled="!doc || saving" title="把当前表单写成 note.md" @click="generateBody">
          生成正文
        </button>
        <button class="btn" :disabled="!doc" title="打印医案（可另存为 PDF）" @click="printDoc">打印</button>
        <div class="exportwrap">
          <button class="btn" :disabled="!doc" title="导出为文件" @click="exportOpen = !exportOpen">
            导出 ▾
          </button>
          <template v-if="exportOpen">
            <div class="menu-mask" @click="exportOpen = false" />
            <div class="menu">
              <button type="button" class="mi" @click="doExport('md')">
                <b>导出 Markdown</b><small>.md — 进库 / 二次编辑</small>
              </button>
              <button type="button" class="mi" @click="doExport('txt')">
                <b>导出纯文本</b><small>.txt — 可粘进 Word</small>
              </button>
            </div>
          </template>
        </div>
        <button
          class="btn"
          :title="sideOpen ? '收起右侧栏（给表单腾地方）' : '展开右侧栏'"
          @click="toggleSide"
        >
          {{ sideOpen ? '侧栏 ▸' : '◂ 侧栏' }}
        </button>
        <button class="btn" @click="emit('back')">← 返回</button>
      </div>
      <p v-if="err" class="err">{{ err }}</p>
      <div class="formwrap" @input="markDirty" @change="markDirty" @click="markDirty">
        <CaseForm
          v-if="doc"
          ref="formRef"
          :doc="doc"
          :step="step"
          :guid="guid"
          @step-change="(i) => (step = i)"
          @notice="toast"
          @name-blur="onNameBlur"
          @dirty="markDirty"
        />
        <div v-else class="welcome">
          <div class="big">鍼</div>
          <p>左侧选择一份病例，或新建一份。</p>
          <p class="dim">
            一份病例 = 一篇笔记：结构化数据存 <code>case.json</code>，正文 <code>note.md</code>
            由「生成正文」按 13 节模板生成。
          </p>
          <p class="dim">保存位置：<code>/{{ CASES_ROOT }}/患者名/</code></p>
        </div>
      </div>
    </main>

    <!-- 右：图谱 / 预览 / 模板。可折叠：窄窗口下固定宽三栏会把中栏表单挤没 -->
    <aside v-show="sideOpen" class="side">
      <div class="tabs">
        <button :class="{ on: tab === 'map' }" @click="tab = 'map'">经络图谱</button>
        <button :class="{ on: tab === 'preview' }" @click="tab = 'preview'">医案预览</button>
        <button :class="{ on: tab === 'template' }" @click="tab = 'template'">模板</button>
      </div>
      <div class="side-body">
        <MeridianMap
          v-if="doc && tab === 'map'"
          v-model:selected="mapSel"
          v-model:view="mapView"
          :rx-points="doc.rx.points.map((p) => p.name)"
          @add-point="addPointFromMap"
        />
        <CasePaper v-else-if="doc && tab === 'preview'" :doc="doc" :guid="guid" />
        <!-- 模板页：与"当前病例"无关，所以不要求先打开一篇 -->
        <div v-else-if="tab === 'template'" class="tplwrap">
          <div class="tplbar">
            <div class="seg2">
              <button type="button" :class="{ on: !tplMd }" @click="tplMd = false">纯文本</button>
              <button type="button" :class="{ on: tplMd }" @click="tplMd = true">Markdown</button>
            </div>
            <span class="spacer" />
            <button type="button" class="btn" @click="copyText(tpl, '模板')">复制</button>
            <button
              type="button"
              class="btn"
              @click="saveTextFile(tpl, tplMd ? '针灸病例记录模板.md' : '针灸病例记录模板.txt', tplMd ? 'text/markdown' : 'text/plain')"
            >
              导出
            </button>
          </div>
          <p class="tplhint">
            空白模板：13 节结构与格式固定，打印后手写，或复制进 Word 改成电子版。
            <template v-if="doc">要导出<b>已有病例</b>请用顶部的「导出」。</template>
          </p>
          <pre class="tpl">{{ tpl }}</pre>
        </div>
        <p v-else class="empty side-empty">打开或新建病例后，这里显示预览与图谱。</p>
      </div>
    </aside>

    <div v-if="notice" class="toast">{{ notice }}</div>
  </div>
</template>

<style scoped>
.studio {
  display: flex;
  flex: 1;
  height: 100%;
  min-height: 0;
  background: var(--bg);
  position: relative;
}
.rail {
  width: 236px;
  flex: none;
  border-right: 1px solid var(--border);
  display: flex;
  flex-direction: column;
  min-height: 0;
  background: var(--bg-2);
}
.rail-top {
  display: flex;
  gap: 6px;
  padding: 10px;
  border-bottom: 1px solid var(--border);
}
.rail-top .btn.primary {
  flex: 1;
}
.block {
  padding: 8px 10px;
  border-bottom: 1px solid var(--border);
  min-height: 0;
}
.block.list {
  flex: 1;
  display: flex;
  flex-direction: column;
  border-bottom: 0;
}
.block-head {
  display: flex;
  justify-content: space-between;
  align-items: baseline;
  font-size: 11px;
  color: var(--text-2);
  margin-bottom: 6px;
}
.step {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  text-align: left;
  border: 0;
  background: transparent;
  padding: 5px 6px;
  border-radius: 6px;
  cursor: pointer;
  color: var(--text-2);
  font-family: inherit;
}
.step:hover {
  background: var(--bg-3);
}
.step.on {
  background: var(--bg-3);
  color: var(--text);
}
.step .no {
  width: 18px;
  height: 18px;
  flex: none;
  border-radius: 50%;
  border: 1px solid var(--border);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 10.5px;
}
.step.done .no {
  background: #2f855a;
  border-color: #2f855a;
  color: #fff;
}
.step.on .no {
  border-color: var(--accent);
  color: var(--accent);
}
.step.done.on .no {
  color: #fff;
}
.step .txt {
  display: flex;
  flex-direction: column;
  min-width: 0;
}
.step .txt b {
  font-size: 12px;
  font-weight: 600;
}
.step .txt small {
  font-size: 10px;
  opacity: 0.75;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.filter {
  width: 100%;
  border: 1px solid var(--border);
  border-radius: 5px;
  background: var(--bg);
  color: var(--text);
  font-size: 11.5px;
  padding: 3px 7px;
  margin-bottom: 6px;
  outline: none;
  font-family: inherit;
}
.items {
  overflow-y: auto;
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.item {
  display: flex;
  flex-direction: column;
  gap: 1px;
  text-align: left;
  border: 1px solid transparent;
  background: transparent;
  border-radius: 5px;
  padding: 4px 6px;
  cursor: pointer;
  color: var(--text);
  font-family: inherit;
}
.item:hover {
  background: var(--bg-3);
}
.item.on {
  background: var(--bg);
  border-color: var(--accent);
}
.item .t {
  font-size: 12px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.item small {
  font-size: 10px;
  color: var(--text-2);
}
.item.bad {
  border-color: #d9534f55;
}

/* ---- 列表 / 时间线 分段切换（与图谱的 .seg 同形，但更小：住在 236px 的栏里）---- */
.seg2 {
  display: flex;
  border: 1px solid var(--border);
  border-radius: 5px;
  overflow: hidden;
  margin-bottom: 6px;
  flex: none;
}
.seg2 button {
  flex: 1;
  border: 0;
  background: var(--bg);
  color: var(--text-2);
  font-size: 11px;
  padding: 3px 0;
  cursor: pointer;
  font-family: inherit;
}
.seg2 button.on {
  background: var(--accent);
  color: #fff;
}

/* ---- 结构化筛选 ---- */
.flt {
  border: 1px solid var(--border);
  border-radius: 5px;
  padding: 2px 7px 5px;
  background: var(--bg-2);
  margin-bottom: 6px;
  flex: none;
}
.flt summary {
  font-size: 11px;
  color: var(--text-2);
  cursor: pointer;
  display: flex;
  align-items: center;
  gap: 5px;
  padding: 2px 0;
}
.flt-on {
  font-size: 9.5px;
  color: var(--accent);
  border: 1px solid var(--accent);
  border-radius: 999px;
  padding: 0 5px;
}
.flt-clear {
  margin-left: auto;
  border: 0;
  background: transparent;
  color: var(--accent);
  font-size: 10.5px;
  cursor: pointer;
  padding: 0;
  font-family: inherit;
}
.frow {
  display: flex;
  align-items: center;
  gap: 5px;
  margin-top: 4px;
}
.frow > span {
  width: 46px;
  flex: none;
  font-size: 10.5px;
  color: var(--text-2);
}
.frow input,
.frow select {
  flex: 1;
  min-width: 0;
  border: 1px solid var(--border);
  border-radius: 4px;
  background: var(--bg);
  color: var(--text);
  font-size: 11px;
  padding: 2px 5px;
  font-family: inherit;
  outline: none;
}
.fcheck {
  display: flex;
  align-items: center;
  gap: 5px;
  margin-top: 5px;
  font-size: 11px;
  color: var(--text);
  cursor: pointer;
}
.fcheck em {
  font-style: normal;
  font-size: 9.5px;
  color: #d9534f;
  border: 1px solid #d9534f66;
  border-radius: 999px;
  padding: 0 5px;
}

/* ---- 患者时间线 ---- */
.tl-group {
  margin-bottom: 7px;
}
.tl-who {
  font-size: 11px;
  font-weight: 600;
  color: var(--text);
  padding: 2px 6px;
  display: flex;
  align-items: baseline;
  gap: 5px;
}
.tl-who small {
  font-weight: 400;
  font-size: 9.5px;
  color: var(--text-2);
}
.tl-item {
  flex-direction: column;
  padding-left: 14px;
  position: relative;
}
/* 竖向时间轴：靠左侧一条线 + 每诊一个点 */
.tl-item::before {
  content: '';
  position: absolute;
  left: 6px;
  top: 0;
  bottom: 0;
  width: 1px;
  background: var(--border);
}
.tl-dot {
  position: absolute;
  left: 3.5px;
  top: 9px;
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: var(--accent);
}
.tl-item .t {
  font-size: 11px;
  white-space: normal;
}
.tl-item .t b {
  font-weight: 600;
}
.tl-item .t em {
  font-style: normal;
  color: var(--text-2);
  display: block;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.badge-bad {
  font-size: 9px;
  color: #fff;
  background: #d9534f;
  border-radius: 3px;
  padding: 0 3px;
  margin-left: 4px;
}
.empty {
  font-size: 11.5px;
  color: var(--text-2);
  line-height: 1.6;
  margin: 4px 0;
}
.main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  min-height: 0;
}
.head {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 7px 14px;
  border-bottom: 1px solid var(--border);
  /* 不换行：窗口一窄就把按钮甩到第二行（实测 1400 宽、标题长一点就会），
   * 用户以为是按钮消失了。宁可截断标题 */
  flex-wrap: nowrap;
}
/* 顶栏「导出」下拉：点按钮开菜单，点蒙层关闭 */
.exportwrap {
  position: relative;
  flex: 0 0 auto;
}
/* 蒙层铺满窗口接住菜单外的点击；z-index 低于 DialogHost(200)，高于内容层 */
.menu-mask {
  position: fixed;
  inset: 0;
  z-index: 120;
}
.menu {
  position: absolute;
  top: calc(100% + 5px);
  right: 0;
  z-index: 130;
  min-width: 190px;
  padding: 4px;
  background: var(--bg-1, #fff);
  border: 1px solid var(--border);
  border-radius: 8px;
  box-shadow: 0 6px 20px rgb(0 0 0 / 14%);
}
.menu .mi {
  display: block;
  width: 100%;
  padding: 7px 10px;
  border: 0;
  border-radius: 6px;
  background: none;
  text-align: left;
  cursor: pointer;
}
.menu .mi:hover {
  background: var(--hover, rgb(0 0 0 / 6%));
}
.menu .mi b {
  display: block;
  font-size: 12.5px;
}
.menu .mi small {
  display: block;
  font-size: 10.5px;
  color: var(--text-2);
}
.head .who {
  font-size: 13.5px;
  flex: 0 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.status {
  font-size: 11px;
  color: var(--text-2);
  /* 状态文字是可牺牲的：挤不下就截断，别推着按钮跑 */
  flex: 0 0 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.head .btn {
  flex: none;
}
.status.dirty {
  color: #b7791f;
}
.spacer {
  flex: 1;
}
.err {
  margin: 0;
  padding: 7px 14px;
  font-size: 11.5px;
  color: var(--danger);
  background: color-mix(in srgb, var(--danger) 8%, transparent);
  border-bottom: 1px solid color-mix(in srgb, var(--danger) 30%, transparent);
  white-space: pre-wrap;
  max-height: 96px;
  overflow: auto;
}
.formwrap {
  flex: 1;
  min-height: 0;
}
.welcome {
  padding: 60px 24px;
  text-align: center;
  color: var(--text-2);
  font-size: 12.5px;
  line-height: 1.7;
}
.welcome .big {
  font-size: 46px;
  color: var(--border);
  margin-bottom: 10px;
}
.welcome .dim {
  font-size: 11.5px;
  opacity: 0.85;
}
.side {
  width: 376px;
  flex: none;
  border-left: 1px solid var(--border);
  display: flex;
  flex-direction: column;
  min-height: 0;
}
.tabs {
  display: flex;
  border-bottom: 1px solid var(--border);
  flex: none;
}
.tabs button {
  flex: 1;
  border: 0;
  background: transparent;
  color: var(--text-2);
  font-size: 12px;
  padding: 8px 0;
  cursor: pointer;
  border-bottom: 2px solid transparent;
  font-family: inherit;
}
.tabs button.on {
  color: var(--accent);
  border-bottom-color: var(--accent);
  font-weight: 600;
}
.side-body {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  padding: 10px 12px 18px;
}
.side-empty {
  padding: 30px 4px;
}
.btn {
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--text);
  border-radius: 6px;
  padding: 4px 10px;
  font-size: 12px;
  cursor: pointer;
  font-family: inherit;
  white-space: nowrap;
}
.btn:hover:not(:disabled) {
  border-color: var(--accent);
}
.btn:disabled {
  opacity: 0.5;
  cursor: default;
}
.btn.primary {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
}
.toast {
  position: absolute;
  left: 50%;
  bottom: 22px;
  transform: translateX(-50%);
  background: var(--text);
  color: var(--bg);
  font-size: 12px;
  padding: 6px 14px;
  border-radius: 999px;
  box-shadow: 0 6px 18px rgba(0, 0, 0, 0.18);
  pointer-events: none;
}
/* ---- 模板页 ---- */
.tplwrap {
  display: flex;
  flex-direction: column;
  gap: 8px;
  min-height: 0;
}
.tplbar {
  display: flex;
  align-items: center;
  gap: 6px;
  flex: none;
}
.tplbar .seg2 {
  margin-bottom: 0;
  width: 132px;
}
.tplhint {
  margin: 0;
  font-size: 11px;
  color: var(--text-2);
  line-height: 1.6;
  flex: none;
}
.tpl {
  margin: 0;
  padding: 10px 12px;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--bg-2);
  color: var(--text);
  font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  font-size: 11px;
  line-height: 1.65;
  white-space: pre-wrap;
  word-break: break-word;
  overflow: auto;
  flex: 1;
  min-height: 0;
  user-select: text;
}
@media (max-width: 1180px) {
  .side {
    width: 300px;
  }
  .rail {
    width: 200px;
  }
}
</style>
