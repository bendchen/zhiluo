<script setup lang="ts">
// 病例工作台外壳（按模板 docs/病例页面-复诊对照3.html 七节病例 + 左轨复诊层）：
//   左轨：箴言 · ＋初诊 / ⟲复诊调出(⌘K) · 常驻复诊对照（近两诊 ▲新增 ▼未见 经改）
//   中栏：目录条（一~七）· 顶栏（患者胶囊/状态/保存/生成正文/打印/导出/清空/侧栏/返回）· 只读横幅 · 七节表单
//   右栏：病例库（列表/时间线/筛选）· 医案预览 / 上次病例 / 模板（经络图谱暂隐，代码保留）
//   弹层：患者选择器（⌘K，选中即建下一诊）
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
// ## 复诊沿用：只带「人」，不带「辨」
//
// 从患者选择器 / 预约续诊 / 「以此诊为基础复诊」建下一诊时，只复制：
//   姓名 / 性别 / 年龄 / 职业 / 现病史（起病经过，寒热 / 汗 / 食欲 / 二便 / 睡眠 / 情志 / 已诊治经过 /
//   加重缓解因素）/ 既往史 / 用药过敏 / 月经婚育 / 禁忌筛查（+ 主诉带入可改写）
//   以及「针前 = 上诊针后」（疗效连续性）。
// 中医诊断 / 异常经络 / 处方**不自动沿用**；要沿用只能点显式的
// 「同上诊经络 / 带入上诊处方 / 针前接上诊针后」按钮，填进去后仍要逐项核对。
//
// ## 只读预览
//
// 点对照面板列头 / 或从外侧调用 → `openHistory(brief)` 载入该诊，表单 disabled、只读横幅出现，
// 只能「以此诊为基础复诊」或「返回本诊草稿」（进入前会留一份内存快照，返回时原样还原）。
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue'
import { api, writeErrorText, type CaseBrief, type CaseIssue, type NoteItem, type TreeNode } from '../../api'
import { emptyDict, normalizeDictSnapshot, type DictSnapshot } from '../../case/dict'
import { blankCase, normalizeCase, today, type CaseDoc, type CaseRxPoint } from '../../case/types'
import {
  CASES_ROOT, caseLocation, caseMarkdown, caseNameFromTitle, caseRelocation, caseText, caseTitle,
  findingText, nextDistinctName, tplText,
} from '../../case/text'
import { ALL_M, NATURES, P_INDEX, mColor, mName } from '../../case/data'
import { matchNamePinyin } from '../../case/name-pinyin'
import { CASE_SECTIONS, OPT, type CasePrev } from '../../case/options'
import { downloadText, printCase } from '../../caseexport'
import { confirmDialog } from '../../dialog'
import CaseForm from './CaseForm.vue'
import CasePaper from './CasePaper.vue'
import MeridianMap from './MeridianMap.vue'

const emit = defineEmits<{ (e: 'back'): void }>()

/**
 * 从预约页「开始接诊」进入的入口参数（`App.vue` 透传；`null`/缺省 = 手动打开，
 * **既有默认行为不变** —— 没有预约语境时右栏仍默认图谱、不预填任何东西）。
 */
const props = defineProps<{
  entry?: { apptGuid: string; patientDir: string; name: string; caseGuid: string | null } | null
}>()

/** 未建篇的新病例草稿（换机不同步，接受） */
const DRAFT_KEY = 'zhiluo.case.draft.v1'
/** 草稿伴随信息：本诊来源与上诊参照（恢复草稿后沿用条 / 对照面板仍可用） */
const DRAFT_META_KEY = 'zhiluo.case.draftmeta.v1'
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
/** 右栏页签：病例库（找别的病例）优先，其次医案预览，最后模板；
 *  `last`（上次病例）只在有预约语境 / 复诊调出 / 该患者有更早诊次时出现，见 side-last 部分；
 *  `map`（经络图谱）代码保留但页签暂隐——后期以「五·选穴配穴」内浮层形式回归 */
const tab = ref<'lib' | 'preview' | 'map' | 'template' | 'last'>('preview')
/** 上次病例的只读副本（右栏「上次病例」页签渲染它；null = 没有更早诊次） */
const lastDoc = ref<CaseDoc | null>(null)
/** 上诊完整 case.json（供各字段「带入上诊内容」按钮按项拷贝；null = 无上诊） */
const prevFullDoc = ref<CaseDoc | null>(null)
/** 上次病例的索引摘要（页签头部的一行说明 + 复制按钮的数据源） */
const lastInfo = ref<CaseBrief | null>(null)
/** 接诊保存后预约回填只兑现一次：true 后即使再保存也不重写预约状态 */
let apptConsumed = false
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

/* ---------------------------------------------------------------- 复诊层状态 */

type Kind = 'new' | 'followup' | 'edit' | 'history'
/** 本诊来源：new 初诊 / followup 复诊沿用 / edit 打开已存档诊次 / history 只读历史预览 */
const kind = ref<Kind>('new')
/** 只读预览（历史诊次）：表单 disabled、清空禁用、不能保存 */
const readonly = computed(() => kind.value === 'history')
/** 上诊参照（复诊沿用 / 打开既有诊次 / 只读历史时给出） */
const prev = ref<CasePrev | null>(null)
/** 当前患者目录（`/针灸病例/{姓名}`）：对照面板、复诊沿用按它圈定诊次 */
const patientLoc = ref('')
/** 当前病历对应的索引摘要（只读预览 / 复诊调出时用） */
const curBrief = ref<CaseBrief | null>(null)

interface DocSnap {
  doc: CaseDoc
  guid: string | null
  noteTitle: string
  kind: Kind
  prev: CasePrev | null
  patientLoc: string
  status: string
  lastDoc: CaseDoc | null
  lastInfo: CaseBrief | null
  step: number
  dirty: boolean
}
/** 进入只读预览前的草稿快照：点「返回本诊草稿」原样还原 */
const draftSnap = ref<DocSnap | null>(null)
/** 表单重新挂载键：清空 / 换人 / 换诊时换掉 doc.id，子组件内部待录状态随之清空 */
const formKey = computed(() => doc.value?.id || 'none')

/** 传给 CaseForm 的来源口径：历史只读 / 初诊 / 其余按复诊沿用样式展示 */
const formKind = computed<'new' | 'followup' | 'edit' | 'history'>(() => kind.value)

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
/** 病例库「只看当前患者」：进病例自动开启（复诊翻旧诊 90% 是翻同一个人），点一下看全部 */
const curPatient = ref('')
const libOnlyCur = ref(false)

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

/** 是否有任何结构化条件被启用（用于显示"筛选中"与清空按钮） */
const filterActive = computed(
  () => !!(fName.value.trim() || fMer.value || fNature.value || fFrom.value || fTo.value || fHasRx.value || fBroken.value),
)

/** 一条笔记能不能通过当前筛选。索引缺失（普通笔记）时只按标题兜底 */
function pass(n: NoteItem): boolean {
  const kw = filter.value.trim()
  if (kw && !n.title.includes(kw)) return false
  const b = briefs.value[n.guid]
  if (libOnlyCur.value && (!b || b.name !== curPatient.value)) return false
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

/** 读一诊的完整 case.json（取不到返回 null，不抛错） */
async function loadFullCase(guidIn: string): Promise<CaseDoc | null> {
  try {
    const raw = await api.getCaseData(guidIn)
    if (!raw) return null
    return normalizeCase(JSON.parse(raw))
  } catch {
    return null
  }
}

/** 索引摘要（+ 完整文书若有）→ 上诊参照（对照条 / 上诊阳性 / 处方 / 针后） */
function prevFrom(b: CaseBrief, d: CaseDoc | null): CasePrev {
  const main = (b.points_main || []).slice()
  const aux = (b.points_aux || []).slice()
  // 逐穴刺法随处方走：有全文用全文，无全文只有索引里的穴名（刺法留空）
  const rxPoints: CaseRxPoint[] = d?.rx.points.length
    ? d.rx.points.map((p) => ({ ...p }))
    : [
        ...main.map((n) => ({ name: n, role: '主穴', side: '双', method: '', note: '' })),
        ...aux.map((n) => ({ name: n, role: '配穴', side: '双', method: '', note: '' })),
      ]
  const methodOf = new Map(rxPoints.map((p) => [p.name, p.method]))
  const fmt = (names: string[]) =>
    names.map((n) => (methodOf.get(n) ? `${n}〔${methodOf.get(n)}〕` : n)).join('、')
  // 上诊四诊摘要（v4 复诊预选沿用 /「同上诊四诊」按钮的数据源）
  const fourSeg: string[] = []
  if (d?.exam.tongueColor.length) fourSeg.push('舌 ' + d.exam.tongueColor.join('、'))
  if (d?.exam.tongueCoat.length) fourSeg.push('苔 ' + d.exam.tongueCoat.join('、'))
  if (d?.exam.pulse.length) fourSeg.push('脉 ' + d.exam.pulse.join('、'))
  if (d?.exam.inquiry) fourSeg.push(d.exam.inquiry)
  return {
    visit: b.visit,
    date: b.date,
    chief: d?.chief.text || b.chief || '',
    primary: b.primary || d?.diff.primary || '',
    secondary: (b.secondary || []).slice(),
    main,
    aux,
    vasBefore: b.vas_before || 0,
    vasAfter: b.vas_after || 0,
    findingsText: d ? d.exam.findings.map((_, i) => findingText(d, i)).join('；') : '',
    rxText: main.length || aux.length ? `${fmt(main) || '无主穴'}｜${fmt(aux) || '无配穴'}` : '',
    rxPoints,
    tongue: d?.exam.tongueColor || [],
    coat: d?.exam.tongueCoat || [],
    pulse: d?.exam.pulse || [],
    inquiry: d?.exam.inquiry || '',
    fourText: fourSeg.join(' · '),
  }
}

/** 某患者目录下的全部索引诊次（按诊次、日期升序） */
function visitsOfLocation(loc: string): CaseBrief[] {
  if (!loc) return []
  return Object.values(briefs.value)
    .filter((b) => !b.problem && b.location === loc)
    .sort((a, b) => a.visit - b.visit || (a.date || '').localeCompare(b.date || ''))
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
  window.addEventListener('keydown', onGlobalKey)
  await loadList()
  restoreDraft()
  // 预约入口最后处理：用户显式从预约进来 ⇒ 意图明确，覆盖未建篇草稿
  await applyApptEntry()
})

onUnmounted(() => {
  window.removeEventListener('resize', onResize)
  window.removeEventListener('keydown', onGlobalKey)
})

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
  // 展开侧栏时默认落「病例库」签——点侧栏多半是去找别的病例
  if (sideOpen.value) tab.value = 'lib'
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

function clearDraftStorage() {
  try {
    localStorage.removeItem(DRAFT_KEY)
    localStorage.removeItem(DRAFT_META_KEY)
  } catch {
    /* ignore */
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
    // 伴随信息（草稿来自哪一诊，便于沿用条 / 对照面板继续用）
    let meta: { kind?: string; prev?: CasePrev | null; prevDoc?: CaseDoc | null; patientLoc?: string } = {}
    try {
      const mr = localStorage.getItem(DRAFT_META_KEY)
      if (mr) meta = JSON.parse(mr)
    } catch {
      meta = {}
    }
    const k: Kind = meta.kind === 'followup' ? 'followup' : 'new'
    kind.value = k
    prev.value = k === 'followup' ? (meta.prev ?? null) : null
    prevFullDoc.value = k === 'followup' && meta.prevDoc ? normalizeCase(meta.prevDoc) : null
    patientLoc.value = meta.patientLoc || ''
    curBrief.value = null
    draftSnap.value = null
    status.value = '已恢复未保存的草稿（保存后才会建篇）'
  } catch {
    clearDraftStorage()
  }
}

/* ---------------------------------------------------------------- 打开 / 新建 */

async function open(item: Pick<NoteItem, 'guid' | 'title'>) {
  if (dirty.value && guid.value) await saveNow()
  loading.value = true
  err.value = ''
  draftSnap.value = null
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
    kind.value = 'edit'
    curPatient.value = doc.value.meta.name || caseNameFromTitle(item.title)
    libOnlyCur.value = true
    const cb = briefs.value[item.guid] || null
    curBrief.value = cb
    patientLoc.value = cb?.location || caseLocation(doc.value)
    if (cb) {
      const earlier = visitsOfLocation(cb.location).filter((x) => x.visit < cb.visit && x.guid !== cb.guid)
      const eb = earlier[earlier.length - 1]
      const ebDoc = eb ? await loadFullCase(eb.guid) : null
      prev.value = eb ? prevFrom(eb, ebDoc) : null
      prevFullDoc.value = ebDoc
    } else {
      prev.value = null
      prevFullDoc.value = null
    }
    // 标题（患者·诊次）已经在患者胶囊里了，这里只报"载入了"，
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
    await nextTick()
    formRef.value?.scrollToStep(0)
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
  kind.value = 'new'
  prev.value = null
  prevFullDoc.value = null
  patientLoc.value = ''
  curBrief.value = null
  draftSnap.value = null
  lastDoc.value = null
  lastInfo.value = null
  curPatient.value = ''
  libOnlyCur.value = false
  // 图谱页签暂隐：新建默认落「医案预览」（用户手切过的页签不跨病例保留）
  tab.value = 'preview'
  status.value = '新病例（未建篇）'
  err.value = ''
  closePicker()
}

/**
 * 复诊调出：从某诊建下一诊（只带「人」，不带「辨」）。
 *
 * 复制：姓名 / 性别 / 年龄 / 职业 / 现病史与全身简况（起病经过，寒热 / 汗 / 食欲 / 二便 / 睡眠 / 情志 /
 *       已诊治经过 / 加重缓解因素）/ 既往史 / 用药过敏 / 月经婚育 / 禁忌筛查；
 *       主诉带入但可改写；针前 VAS 接上诊针后。其余（中医诊断、异常经络、处方）留空。
 */
async function startFollowup(b: CaseBrief, opts: { apptName?: string } = {}) {
  if (!readonly.value && dirty.value && guid.value) await saveNow(true)
  const baseDoc = await loadFullCase(b.guid)
  draftSnap.value = null
  prev.value = prevFrom(b, baseDoc)
  const d = blankCase()
  d.meta.name = opts.apptName || b.name || baseDoc?.meta.name || ''
  d.meta.gender = baseDoc?.meta.gender || b.gender || '女'
  d.meta.age = baseDoc?.meta.age || b.age || ''
  d.meta.occupation = baseDoc?.meta.occupation || ''
  // 诊次 = 该患者目录既有最大诊次 + 1：从最新诊建复诊即 b.visit+1；
  // 从历史旧诊（如第1诊）点「以此诊为基础复诊」时也要落到第3诊，不能撞已有的第2诊
  const dirVisits = Object.values(briefs.value)
    .filter((x) => !x.problem && (b.location ? x.location === b.location : x.name.trim() === b.name.trim()))
    .map((x) => x.visit)
  d.meta.visit = Math.min(999, Math.max(b.visit, ...dirVisits) + 1)
  d.meta.date = today()
  d.history.onset = ''                     /* v4：现病史每诊重录（要沿用按项点「带入上诊内容」） */
  d.history.prior = ''
  d.history.factors = ''
  d.history.past = baseDoc?.history.past || ''
  d.history.meds = baseDoc?.history.meds || ''
  d.history.allergy = [...(baseDoc?.history.allergy || [])]
  d.history.allergyNote = baseDoc?.history.allergyNote || ''
  d.history.habits = baseDoc?.history.habits || ''
  d.history.menses = baseDoc?.history.menses || ''
  // v4：安全筛查沿用但动态项（妊娠/备孕）清空——三个月前未孕不代表本次未孕，请医生重新确认
  d.exam.contra = (baseDoc?.exam.contra || []).filter((c) => !OPT.contra_temporal.includes(c))
  // v4：四诊预选上诊值（carry）——病情稳定直接跳过，不符点改即转本诊
  d.exam.tongueColor = [...(baseDoc?.exam.tongueColor || [])]
  d.exam.tongueCoat = [...(baseDoc?.exam.tongueCoat || [])]
  d.exam.pulse = [...(baseDoc?.exam.pulse || [])]
  d.exam.inquiry = baseDoc?.exam.inquiry || ''
  d.chief.text = baseDoc?.chief.text || b.chief || ''
  d.out.before = baseDoc ? baseDoc.out.after : b.vas_after || 0
  applyDoctorDefault(d)
  doc.value = d
  guid.value = null
  noteTitle.value = ''
  dirty.value = false
  bodySynced.value = false
  step.value = 0
  kind.value = 'followup'
  patientLoc.value = b.location
  curBrief.value = b
  lastDoc.value = baseDoc
  prevFullDoc.value = baseDoc
  lastInfo.value = b
  err.value = ''
  status.value = `复诊草稿 · 沿用第${b.visit}诊`
  closePicker()
  await nextTick()
  formRef.value?.scrollToStep(0)
  toast(
    opts.apptName
      ? `预约 · ${d.meta.name} · 第 ${d.meta.visit} 诊（续诊）`
      : `已调出 ${d.meta.name} · 建第${d.meta.visit}诊（患者信息与病史沿用第${b.visit}诊）`,
  )
}

/* ---------------------------------------------------------------- 预约接诊入口
 *
 * 从预约页「开始接诊」进来（App.vue 透传 entry prop）。这里只分派：
 * - entry.caseGuid 有值 ⇒ 预约早已完成过，直接打开那次就诊（读改既有病例）；
 * - patientDir 命中病例目录 ⇒ 续诊：按复诊沿用建下一诊（带人、带主诉、针前接上诊针后），
 *   右栏默认「上次病例」页签（续诊先看上次，初诊才先选穴）；
 * - patientDir 为空（预约时选了新患者）⇒ 初诊：只预填姓名，右栏默认图谱；
 * - patientDir 失效（病例被删/改名）⇒ 按姓名现场重新解析：唯一匹配当续诊，
 *   多个同名退回初诊并提示（同名弹窗在保存时仍会兜底，不在这里抢对话框）。
 */

async function applyApptEntry() {
  const e = props.entry
  if (!e) return
  apptConsumed = false
  // 预约已完成过 → 打开已回填的那诊（guid 在索引里拿 title，拿不到就空标题兜底）
  if (e.caseGuid) {
    const b = briefs.value[e.caseGuid]
    const n = list.value.find((x) => x.guid === e.caseGuid)
    if (n || b) {
      await open(n ?? { guid: e.caseGuid, title: b?.title ?? '' })
      status.value = '预约 · 已就诊，正在查看该诊'
      return
    }
    // caseGuid 失效（病例被删）→ 继续走预填，当没完成过
  }
  // 该患者目录下的既有诊次（索引优先；patient_dir 失效时按姓名兜底找唯一目录）
  const visits = Object.values(briefs.value).filter(
    (b) => !b.problem && (b.location === e.patientDir || (e.patientDir === '' && b.name.trim() === e.name)),
  )
  // patientDir 失效（目录里一篇都没有）且同名目录恰好只有一个 → 仍当续诊
  const exact = visits.filter((b) => b.location === e.patientDir)
  let target = e.patientDir
  if (e.patientDir && !exact.length) {
    const sameNameDirs = new Set(visits.filter((b) => b.name.trim() === e.name).map((b) => b.location))
    if (sameNameDirs.size === 1) target = [...sameNameDirs][0]
    else toast(`病例目录「${e.patientDir}」已不存在，按初诊处理（保存时同名弹窗会再核对）`)
  }
  const dirVisits = visitsOfLocation(target)
  const latest = dirVisits[dirVisits.length - 1] ?? null
  if (latest) {
    await startFollowup(latest, { apptName: e.name || latest.name })
    status.value = `预约 · ${e.name || latest.name} · 第 ${doc.value?.meta.visit ?? ''} 诊（续诊）`
    tab.value = 'last'
    return
  }
  const d = blankCase()
  applyDoctorDefault(d)
  d.meta.name = e.name
  d.meta.visit = 1
  doc.value = d
  guid.value = null
  noteTitle.value = ''
  dirty.value = false
  bodySynced.value = false
  step.value = 0
  kind.value = 'new'
  prev.value = null
  prevFullDoc.value = null
  patientLoc.value = ''
  curBrief.value = null
  draftSnap.value = null
  lastDoc.value = null
  lastInfo.value = null
  tab.value = 'preview'
  status.value = `预约 · ${e.name}（初诊，未建篇）`
}

/** 接诊病例**首次建篇成功** ⇒ 预约自动标 done + 回填该诊 guid（只兑现一次） */
async function completeAppt(caseGuid: string) {
  if (apptConsumed) return
  const e = props.entry
  if (!e) return
  apptConsumed = true
  try {
    const raw = await api.getAppointmentData(e.apptGuid)
    if (!raw) return
    const data = JSON.parse(raw) as Record<string, unknown>
    await api.saveAppointmentData(
      e.apptGuid,
      JSON.stringify({ ...data, status: 'done', link_guid: caseGuid }, null, 2),
    )
    toast('预约已自动标记完成')
  } catch {
    /* 预约记录坏了不回填也绝不影响病例保存 */
  }
}

/** 「主诉 → 本诊」：只复制主诉文本（拍板 §9.3），部位/侧别/病程医生自己填；
 *  本诊已有主诉时不覆盖（宁可多点一次，不可悄悄冲掉） */
function copyChiefFromLast() {
  if (!doc.value || !lastDoc.value || readonly.value) return
  const text = lastDoc.value.chief.text.trim()
  if (!text) return toast('上次病例没有主诉可复制')
  if (doc.value.chief.text.trim()) return toast('本诊主诉已有内容，未覆盖（要复制请先清空）')
  doc.value.chief.text = text
  markDirty()
  toast('已把上次主诉复制到本诊')
}

/* ---------------------------------------------------------------- 上诊参照一键沿用 */

/** 显式沿用上诊结论（不自动）：填进去后仍要逐项核对 */
function applyPrevAction(act: 'mer' | 'rx' | 'vas' | 'four') {
  const d = doc.value
  if (!d || readonly.value) return
  const b = prev.value
  if (!b) return toast(act === 'vas' ? '上诊未评分' : '没有上诊可带')
  if (act === 'mer') {
    d.diff.primary = b.primary || ''
    d.diff.secondary = (b.secondary || []).slice()
    d.diff.abn = [b.primary, ...(b.secondary || [])].filter(Boolean).filter((x, i, a) => a.indexOf(x) === i)
    d.sel.main = b.primary || ''
    d.sel.aux = (b.secondary || []).slice()
    markDirty()
    toast('已同上诊经络 —— 本诊须重新核对')
    return
  }
  if (act === 'rx') {
    if (!b.rxPoints.length && !b.main.length && !b.aux.length) return toast('上诊没有处方')
    d.rx.points = b.rxPoints.length
      ? b.rxPoints.map((p) => ({ ...p }))
      : [
          ...b.main.map((n) => ({ name: n, role: '主穴', side: '双', method: '', note: '' })),
          ...b.aux.map((n) => ({ name: n, role: '配穴', side: '双', method: '', note: '' })),
        ]
    markDirty()
    toast('已带入上诊处方与逐穴刺法 —— 逐穴核对加减')
    return
  }
  if (act === 'four') {
    const p = prevFullDoc.value
    if (!p) return toast('没有上诊四诊')
    d.exam.tongueColor = [...p.exam.tongueColor]
    d.exam.tongueCoat = [...p.exam.tongueCoat]
    d.exam.pulse = [...p.exam.pulse]
    d.exam.inquiry = p.exam.inquiry
    markDirty()
    toast('已同上诊四诊（金圈 = 沿用待复核，点改即转本诊）')
    return
  }
  if (!b.vasBefore && !b.vasAfter) return toast('上诊未评分')
  d.out.before = b.vasAfter
  markDirty()
  toast(`针前 = 上诊针后 ${b.vasAfter} 分`)
}

/** 清空本诊录入：只留患者基本信息 / 既往用药婚育 / 禁忌筛查 / 医师签名，其余重来 */
async function clearCase() {
  const d0 = doc.value
  if (!d0 || readonly.value) return
  const ok = await confirmDialog({
    title: '清空本诊录入？',
    message: '症候、经络、处方、验效都会被清空；患者基本信息与历史诊次保留。',
    confirmText: '清空',
    cancelText: '取消',
    danger: true,
  })
  if (!ok) return
  const keep = {
    meta: { ...d0.meta },
    past: d0.history.past,
    meds: d0.history.meds,
    allergy: d0.history.allergy.slice(),
    allergyNote: d0.history.allergyNote,
    habits: d0.history.habits,
    menses: d0.history.menses,
    contra: d0.exam.contra.slice(),
  }
  const d = blankCase()
  d.meta = keep.meta
  d.history.past = keep.past
  d.history.meds = keep.meds
  d.history.allergy = keep.allergy
  d.history.allergyNote = keep.allergyNote
  d.history.habits = keep.habits
  d.history.menses = keep.menses
  d.exam.contra = keep.contra
  doc.value = d
  step.value = 0
  status.value = '本诊已清空 · 未保存'
  err.value = ''
  markDirty()
  toast('已清空本诊录入')
  await nextTick()
  formRef.value?.scrollToStep(0)
}

/* ---------------------------------------------------------------- 只读历史预览 */

/** 进入只读预览（先留草稿快照，返回时原样还原） */
async function openHistory(b: CaseBrief) {
  if (!readonly.value) {
    if (dirty.value && guid.value) await saveNow(true)
    draftSnap.value = doc.value
      ? {
          doc: doc.value,
          guid: guid.value,
          noteTitle: noteTitle.value,
          kind: kind.value,
          prev: prev.value,
          patientLoc: patientLoc.value,
          status: status.value,
          lastDoc: lastDoc.value,
          lastInfo: lastInfo.value,
          step: step.value,
          dirty: dirty.value,
        }
      : null
  }
  loading.value = true
  err.value = ''
  try {
    const full = await loadFullCase(b.guid)
    doc.value =
      full ??
      normalizeCase({
        meta: { name: b.name || caseNameFromTitle(b.title), visit: b.visit, date: b.date },
      })
    guid.value = b.guid
    noteTitle.value = b.title
    kind.value = 'history'
    patientLoc.value = b.location
    curBrief.value = b
    curPatient.value = b.name || caseNameFromTitle(b.title)
    libOnlyCur.value = true
    dirty.value = false
    step.value = 0
    const earlier = visitsOfLocation(b.location).filter((x) => x.visit < b.visit && x.guid !== b.guid)
    const eb = earlier[earlier.length - 1]
    prev.value = eb ? prevFrom(eb, await loadFullCase(eb.guid)) : null
    bodySynced.value = false
    status.value = '历史诊次 · 只读'
    await nextTick()
    formRef.value?.scrollToStep(0)
  } catch (e) {
    err.value = writeErrorText(e)
  } finally {
    loading.value = false
  }
}

/** 只读横幅：「以此诊为基础复诊」（从当前查看的这诊生成下一诊） */
function fromHistory() {
  const b = curBrief.value || (doc.value ? Object.values(briefs.value).find((x) => x.guid === guid.value) : null)
  if (!b) return toast('找不到该诊索引，无法复诊')
  void startFollowup(b)
}

/** 只读横幅：「返回本诊草稿」（还原进入只读前的快照） */
async function backDraft() {
  const snap = draftSnap.value
  if (!snap) {
    const b = curBrief.value
    if (b) {
      const visits = visitsOfLocation(b.location)
      const latest = visits[visits.length - 1]
      if (latest) return void startFollowup(latest)
    }
    newCase()
    return
  }
  draftSnap.value = null
  doc.value = snap.doc
  guid.value = snap.guid
  noteTitle.value = snap.noteTitle
  kind.value = snap.kind
  prev.value = snap.prev
  patientLoc.value = snap.patientLoc
  status.value = snap.status
  lastDoc.value = snap.lastDoc
  lastInfo.value = snap.lastInfo
  step.value = snap.step
  dirty.value = snap.dirty
  if (dirty.value) scheduleSave()
  await nextTick()
  formRef.value?.scrollToStep(snap.step)
}

/* ---------------------------------------------------------------- 左轨常驻复诊对照 */

const cmpVisits = computed<CaseBrief[]>(() => {
  const d = doc.value
  if (!d || kind.value === 'new' || !patientLoc.value) return []
  const cur = d.meta.visit
  const arr = Object.values(briefs.value)
    .filter((b) => !b.problem && b.location === patientLoc.value)
    .filter((b) => (kind.value === 'history' ? b.visit <= cur : b.guid !== guid.value && b.visit < cur))
    .sort((a, b) => a.visit - b.visit || (a.date || '').localeCompare(b.date || ''))
  return arr.slice(-2)
})

const railCols = computed(() =>
  cmpVisits.value.map((v, i) => ({
    v,
    anchor: i === cmpVisits.value.length - 1 && kind.value !== 'history',
    here: kind.value === 'history' && v.guid === guid.value,
  })),
)

interface RailCell {
  guid: string
  visit: number
  here: boolean
  anchor: boolean
  text?: string
  empty?: boolean
  strong?: boolean
  eq?: boolean
  mers?: { id: string; name: string; color: string; pri: boolean; add: boolean }[]
  lostMers?: string[]
  priChanged?: boolean
  pts?: { name: string; add: boolean }[]
  lostPts?: string[]
  vas?: { kind: 'empty' | 'partial' | 'full'; b?: number; a?: number; sign?: string; abs?: number; cls?: string }
}
interface RailRow {
  key: string
  label: string
  kind: 'text' | 'mer' | 'pts' | 'vas'
  cells: RailCell[]
}

function vasCell(b: CaseBrief): NonNullable<RailCell['vas']> {
  const b0 = b.vas_before || 0
  const a0 = b.vas_after || 0
  if (!b0 && !a0) return { kind: 'empty' }
  if (b0 && !a0) return { kind: 'partial', b: b0 }
  const d = b0 - a0
  return {
    kind: 'full',
    b: b0,
    a: a0,
    sign: d > 0 ? '↓' : d === 0 ? '＝' : '↑',
    abs: Math.abs(d),
    cls: d > 0 ? 'good' : d === 0 ? 'flat' : 'bad',
  }
}

const railRows = computed<RailRow[]>(() => {
  const cols = railCols.value
  if (!cols.length) return []
  const mk = (v: CaseBrief, i: number): RailCell => ({
    guid: v.guid,
    visit: v.visit,
    here: cols[i].here,
    anchor: cols[i].anchor,
  })

  const textRow = (key: 'chief' | 'dx', label: string, strong = false): RailRow => ({
    key,
    label,
    kind: 'text',
    cells: cols.map((c, i) => {
      const d = c.v
      const p = i > 0 ? cols[i - 1].v : null
      const val = key === 'chief' ? d.chief : d.dx_tcm
      const eq = !!val && !!p && (key === 'chief' ? p.chief === val : p.dx_tcm === val)
      return { ...mk(d, i), text: val || '未记录', empty: !val, strong: strong && !!val, eq }
    }),
  })

  const ptsRow = (key: 'main' | 'aux', label: string): RailRow => ({
    key,
    label,
    kind: 'pts',
    cells: cols.map((c, i) => {
      const d = c.v
      const p = i > 0 ? cols[i - 1].v : null
      const arr = (key === 'main' ? d.points_main : d.points_aux) || []
      const parr = p ? (key === 'main' ? p.points_main : p.points_aux) || [] : []
      const added = arr.filter((x) => !parr.includes(x))
      const lost = parr.filter((x) => !arr.includes(x))
      if (!arr.length) return { ...mk(d, i), empty: true }
      return {
        ...mk(d, i),
        pts: arr.map((name) => ({ name, add: added.includes(name) })),
        lostPts: lost,
      }
    }),
  })

  const rows: RailRow[] = []
  rows.push(textRow('chief', '主诉'))
  rows.push(textRow('dx', '诊断', true))
  rows.push({
    key: 'mer',
    label: '异常经络',
    kind: 'mer',
    cells: cols.map((c, i) => {
      const d = c.v
      const p = i > 0 ? cols[i - 1].v : null
      const setD = new Set([d.primary, ...(d.secondary || [])].filter(Boolean))
      const setP = p ? new Set([p.primary, ...(p.secondary || [])].filter(Boolean)) : new Set<string>()
      const added = [...setD].filter((x) => !setP.has(x))
      const lost = [...setP].filter((x) => !setD.has(x))
      const priChanged = !!(p && d.primary && p.primary && d.primary !== p.primary)
      if (!d.primary && !(d.secondary || []).length) return { ...mk(d, i), empty: true }
      const mers: NonNullable<RailCell['mers']> = []
      if (d.primary) {
        mers.push({ id: d.primary, name: mName(d.primary), color: mColor(d.primary), pri: true, add: added.includes(d.primary) })
      }
      ;(d.secondary || []).forEach((m) => {
        if (m) mers.push({ id: m, name: mName(m), color: mColor(m), pri: false, add: added.includes(m) })
      })
      return { ...mk(d, i), mers, lostMers: lost.map(mName), priChanged }
    }),
  })
  rows.push(ptsRow('main', '主穴'))
  rows.push(ptsRow('aux', '配穴'))
  rows.push({
    key: 'vas',
    label: 'VAS',
    kind: 'vas',
    cells: cols.map((c, i) => ({ ...mk(c.v, i), vas: vasCell(c.v) })),
  })
  return rows
})

const railSub = computed(() => {
  if (kind.value === 'new') return '无历史'
  const n = railCols.value.length
  return n ? `近 ${n} 诊` : '无历史'
})

const railHint = computed(() => {
  if (kind.value === 'new') return '初诊无需对照'
  if (readonly.value) return '点列头切换该诊（只读）'
  if (!railCols.value.length) return ''
  return '点列头看该诊 · 本诊保存后自动并入'
})

const prevActionsDisabled = computed(() => readonly.value || !prev.value)

/* ---------------------------------------------------------------- 患者选择器（⌘K） */

const pickerOpen = ref(false)
const pickQuery = ref('')
const pickIdx = ref(0)
const pickInput = ref<HTMLInputElement | null>(null)

interface PickItem {
  patient: string
  visits: CaseBrief[]
  last: CaseBrief
  /** 拼音命中度（拉丁查询才有意义）：0 精确 / 1 前缀 / 2 中段 / 9 靠普通子串命中 */
  rank: number
}

/**
 * 选择器列表：按患者分组（后端 timeline 已排序），搜索跨姓名 / 主诉 / 诊断 / 经脉 / 穴位。
 * 纯拉丁查询额外走姓名拼音：zjm→张建民（全拼/简拼/混拼 zhangjm 均可），
 * 按命中度排序，同 rank 保持时间线序 —— 重名/重拼患者各自成条目，不会被去重吞掉。
 */
const pickList = computed<PickItem[]>(() => {
  const q = pickQuery.value.trim().toLowerCase()
  const latin = /^[a-z0-9]+$/.test(q)
  const items: PickItem[] = []
  for (const g of timeline.value) {
    if (!g.visits?.length) continue
    const last = g.visits[g.visits.length - 1]
    let rank = 9
    if (q) {
      if (latin) rank = matchNamePinyin(g.patient, q)
      const hay = [
        g.patient,
        last.gender,
        last.age,
        last.title,
        ...g.visits.flatMap((v) => [
          v.chief,
          v.dx_tcm,
          v.date,
          v.primary ? mName(v.primary) : '',
          ...(v.secondary || []).map(mName),
          ...(v.points_main || []),
          ...(v.points_aux || []),
          ...(v.points || []),
        ]),
      ]
        .join(' ')
        .toLowerCase()
      if (rank < 0 && !hay.includes(q)) continue
    }
    items.push({ patient: g.patient, visits: g.visits, last, rank })
  }
  if (q && latin) items.sort((a, b) => a.rank - b.rank) // Array#sort 稳定，同 rank 不乱序
  return items
})

watch(pickQuery, () => (pickIdx.value = 0))

function openPicker() {
  pickerOpen.value = true
  pickQuery.value = ''
  pickIdx.value = 0
  // 打开时刷一次索引：别人刚存进去的病例也能被搜到
  if (list.value.length) void refreshIndex()
  void nextTick(() => pickInput.value?.focus())
}

function closePicker() {
  pickerOpen.value = false
}

function pickPatient(p: PickItem) {
  closePicker()
  void startFollowup(p.last)
}

function onGlobalKey(e: KeyboardEvent) {
  const mod = e.metaKey || e.ctrlKey
  if (mod && e.key.toLowerCase() === 'k') {
    e.preventDefault()
    if (pickerOpen.value) closePicker()
    else openPicker()
    return
  }
  // 全局录入快捷键（选择器打开时不抢按键）：Ctrl/⌘+S 保存；Ctrl/⌘+Enter 保存并开下一诊；Alt+1..7 跳节
  if (!pickerOpen.value) {
    if (mod && e.key.toLowerCase() === 's') {
      e.preventDefault()
      if (doc.value && !readonly.value && !saving.value) void saveNow()
      return
    }
    if (mod && e.key === 'Enter') {
      e.preventDefault()
      if (doc.value && !readonly.value && !saving.value) void saveAndNext()
      return
    }
    if (e.altKey && !mod && /^[1-7]$/.test(e.key)) {
      if (doc.value) {
        e.preventDefault()
        goStep(Number(e.key) - 1)
      }
      return
    }
  }
  if (!pickerOpen.value) return
  if (e.key === 'Escape') {
    e.preventDefault()
    closePicker()
    return
  }
  if (e.key === 'ArrowDown') {
    e.preventDefault()
    pickIdx.value = Math.min(pickIdx.value + 1, pickList.value.length - 1)
    return
  }
  if (e.key === 'ArrowUp') {
    e.preventDefault()
    pickIdx.value = Math.max(pickIdx.value - 1, 0)
    return
  }
  if (e.key === 'Enter') {
    e.preventDefault()
    const p = pickList.value[pickIdx.value]
    if (p) pickPatient(p)
  }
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
  if (!doc.value || guid.value || readonly.value) return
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
  if (!doc.value || readonly.value) return
  dirty.value = true
  scheduleSave()
}

function scheduleSave() {
  if (saveTimer) clearTimeout(saveTimer)
  saveTimer = window.setTimeout(() => void autoSave(), 1200)
}

async function autoSave() {
  if (!doc.value || !dirty.value || saving.value || readonly.value) return
  if (!guid.value) {
    // 未建篇：只留本地草稿，别在用户写一半时往库里塞笔记
    try {
      localStorage.setItem(DRAFT_KEY, JSON.stringify(doc.value))
      localStorage.setItem(
        DRAFT_META_KEY,
        JSON.stringify({ kind: kind.value, prev: prev.value, prevDoc: prevFullDoc.value, patientLoc: patientLoc.value }),
      )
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
  if (readonly.value) {
    if (!quiet) toast('历史诊次为只读预览，不能保存')
    return false
  }
  saving.value = true
  err.value = ''
  try {
    d.updated = Date.now()
    const json = JSON.stringify(d)

    if (!guid.value) {
      // 复诊草稿（startFollowup 建）本来就是「同一位老患者的下一诊」，不再弹「同名患者」二选一；
      // 只有姓名被改成别的患者/别的名字时，才按同名规则现场问清
      const sameFollowup =
        kind.value === 'followup' &&
        d.meta.name.trim() === (curBrief.value?.name || '').trim()
      if (!sameFollowup) await resolveDuplicateName()
      const title = caseTitle(d)
      const location = caseLocation(d)
      // 建篇同时写正文（`note.md` 一开始就有内容，不是空壳）—— 写入即同步
      const rep = await api.createNote(title, location, caseMarkdown(d))
      guid.value = rep.guid
      noteTitle.value = title
      bodySynced.value = true
      clearDraftStorage()
      await api.saveCaseData(rep.guid, json)
      await loadList()
      if (!quiet) toast('已建篇并保存')
      // 从预约进来 ⇒ 建篇即就诊，预约自动标完成（失败不影响保存结果）
      await completeAppt(rep.guid)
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

/** 当前病例的索引摘要：刚保存后清单可能尚未刷新到位时，用表单数据兜底构一份（供「下一诊」沿用） */
function briefFromDoc(d: CaseDoc, guid: string): CaseBrief {
  const pts = d.rx.points
  return {
    guid,
    title: caseTitle(d),
    location: caseLocation(d),
    dir: '',
    modified: '',
    schema_version: 4,
    name: d.meta.name,
    gender: d.meta.gender,
    age: d.meta.age,
    visit: d.meta.visit,
    date: d.meta.date,
    doctor: d.meta.doctor,
    chief: d.chief.text,
    region: '',
    side: d.sel.side || '',
    duration: '',
    primary: d.diff.primary,
    secondary: d.diff.secondary.slice(),
    layer: d.diff.layer.join('、'),
    natures: d.diff.prop.slice(),
    dx_tcm: d.dx.tcm,
    points: pts.map((p) => p.name),
    points_main: pts.filter((p) => p.role === '主穴').map((p) => p.name),
    points_aux: pts.filter((p) => p.role !== '主穴').map((p) => p.name),
    n_points: pts.length,
    combos: d.rx.combos.slice(),
    vas_before: d.out.before,
    vas_after: d.out.after,
    n_findings: d.exam.findings.length,
    has_body: true,
    problem: null,
  }
}

/** 保存并开同一患者的下一诊（Ctrl/⌘+Enter，或顶栏「＋ 下一诊」） */
async function saveAndNext(): Promise<void> {
  const d = doc.value
  if (!d || readonly.value || saving.value || !d.meta.name.trim()) return
  if (dirty.value || !guid.value) {
    const ok = await saveNow()
    if (!ok) return
  }
  const g = guid.value
  if (!g) return
  const b = briefs.value[g] ?? briefFromDoc(d, g)
  await startFollowup(b)
}

/** 生成正文：把表单内容按七节写成 `note.md`（唯一改写正文的入口） */
async function generateBody() {
  const d = doc.value
  if (!d || readonly.value) return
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
function exportCase(kindOut: 'md' | 'txt') {
  const d = doc.value
  if (!d) return
  const base = caseTitle(d).replace(/[/\\:*?"<>|]/g, '／')
  if (kindOut === 'md') saveTextFile(caseMarkdown(d), `${base}.md`, 'text/markdown')
  else saveTextFile(caseText(d), `${base}.txt`, 'text/plain')
}

/** 顶栏「导出」下拉：选完即收起 */
function doExport(kindOut: 'md' | 'txt') {
  exportOpen.value = false
  exportCase(kindOut)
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
  if (readonly.value) return toast('历史诊次只读预览，不能修改')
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
    <!-- 左轨：箴言 · 初诊/复诊 · 常驻复诊对照 -->
    <aside class="rail">
      <div class="rail-motto" title="五脏育精而主命 · 经络灌渗而主生">
        <span>五脏育精而<em>主命</em></span>
        <span>经络灌渗而<em>主生</em></span>
      </div>
      <div class="rail-top">
        <button class="btn primary" type="button" title="新建初诊（空白病例）" @click="newCase">＋ 初诊</button>
        <button class="btn accent" type="button" title="切换患者 / 调出复诊（⌘K）" @click="openPicker">
          ⟲ 复诊调出 <kbd>⌘K</kbd>
        </button>
      </div>

      <!-- 常驻复诊对照面板：近两诊、由旧到新、不含本诊列 -->
      <div class="rail-cmp">
        <div class="rc-head">
          <span>复诊对照</span>
          <span class="rc-sub">{{ railSub }}</span>
          <span class="legend"><b class="m up">▲</b>新增<b class="m dn">▼</b>未见</span>
        </div>
        <div class="rc-body">
          <div v-if="!railCols.length" class="rc-empty">
            <template v-if="kind === 'new'">
              首次就诊，无历史对照。<br />本次保存后，下次复诊这里并排列出近两次。
            </template>
            <template v-else>无可用历史诊次。</template>
          </div>
          <template v-else>
            <div class="rcrow">
              <div class="rclab">诊次</div>
              <div class="rcvals" :style="{ '--n': railCols.length }">
                <button
                  v-for="c in railCols"
                  :key="c.v.guid"
                  type="button"
                  class="rch"
                  :class="{ on: c.anchor }"
                  :disabled="c.here"
                  :title="`查看第${c.v.visit}诊（只读）`"
                  @click="openHistory(c.v)"
                >
                  <b>第{{ c.v.visit }}诊</b><i>{{ (c.v.date || '').slice(5) }}</i>
                </button>
              </div>
            </div>
            <div v-for="row in railRows" :key="row.key" class="rcrow">
              <div class="rclab">{{ row.label }}</div>
              <div class="rcvals" :style="{ '--n': railCols.length }">
                <div v-for="cell in row.cells" :key="cell.guid + row.key" class="rcv" :class="{ on: cell.anchor }">
                  <!-- 文本行：主诉 / 诊断 -->
                  <template v-if="row.kind === 'text'">
                    <div class="cell-txt" :class="{ dim: cell.empty, strong: cell.strong }">
                      {{ cell.text
                      }}<span v-if="!cell.empty && cell.eq" class="eqs">＝上一诊</span>
                    </div>
                  </template>

                  <!-- 异常经络 -->
                  <template v-else-if="row.kind === 'mer'">
                    <span v-if="cell.empty" class="cell-empty">未记录</span>
                    <template v-else>
                      <div class="mini">
                        <template v-for="(m, mi) in cell.mers" :key="m.id + mi">
                          <span class="mchip" :class="{ pri: m.pri, add: m.add }">
                            <b v-if="m.add" class="mk">▲</b>
                            <i class="dot" :style="{ background: m.color }"></i>{{ m.name }}
                          </span>
                          <span
                            v-if="m.pri && cell.priChanged"
                            class="rcflag"
                            title="主病经较上一诊改动"
                          >经改</span>
                        </template>
                      </div>
                      <div v-if="cell.lostMers && cell.lostMers.length" class="dminus">
                        <b>▼</b><span v-for="(n, ni) in cell.lostMers" :key="n + ni" class="ln">{{ n }}</span>
                      </div>
                    </template>
                  </template>

                  <!-- 主穴 / 配穴 -->
                  <template v-else-if="row.kind === 'pts'">
                    <span v-if="cell.empty" class="cell-empty">未记录</span>
                    <template v-else>
                      <div class="mini">
                        <span v-for="(p, pi) in cell.pts" :key="p.name + pi" class="pchip" :class="{ add: p.add }">
                          <b v-if="p.add" class="mk">▲</b>{{ p.name }}
                        </span>
                      </div>
                      <div v-if="cell.lostPts && cell.lostPts.length" class="dminus">
                        <b>▼</b><span v-for="(n, ni) in cell.lostPts" :key="n + ni" class="ln">{{ n }}</span>
                      </div>
                    </template>
                  </template>

                  <!-- VAS -->
                  <template v-else>
                    <span v-if="cell.vas?.kind === 'empty'" class="cell-empty">未评分</span>
                    <div v-else-if="cell.vas?.kind === 'partial'" class="vas-cell">
                      <span class="a">{{ cell.vas.b }}</span> → <span class="cell-empty">未评分</span>
                    </div>
                    <div v-else-if="cell.vas" class="vas-cell">
                      <span class="a">{{ cell.vas.b }}</span> → <span class="a">{{ cell.vas.a }}</span>
                      <span class="d" :class="cell.vas.cls">{{ cell.vas.sign }}{{ cell.vas.abs }}</span>
                    </div>
                  </template>
                </div>
              </div>
            </div>
          </template>
        </div>
        <div class="rc-foot">
          <button type="button" class="btn" :disabled="prevActionsDisabled" @click="applyPrevAction('rx')">
            带入上诊处方
          </button>
          <div class="rc-hint">{{ railHint }}</div>
        </div>
      </div>

    </aside>

    <!-- 中栏：目录条 + 顶栏 + 只读横幅 + 七节表单 -->
    <main class="main" :class="{ ro: readonly }">
      <nav class="steps">
        <span class="dir-lab">目录</span>
        <button
          v-for="(s, i) in CASE_SECTIONS"
          :key="s.id"
          type="button"
          class="step-link"
          :class="{ on: step === i }"
          :title="`跳到此节（Alt+${i + 1}）`"
          @click="goStep(i)"
        >
          {{ s.no }} {{ s.title }}
        </button>
      </nav>

      <div class="head">
        <button
          v-if="doc"
          type="button"
          class="who-chip"
          title="切换患者 / 调出复诊（⌘K）"
          @click="openPicker"
        >
          <b>{{ doc.meta.name || '未命名患者' }}</b>
          <span class="chipMeta">
            {{ [doc.meta.gender, doc.meta.age ? doc.meta.age + '岁' : '', `第${doc.meta.visit}诊`].filter(Boolean).join(' · ') }}
          </span>
          <span class="caret">▾</span>
        </button>
        <strong v-else class="who">未开始</strong>
        <span class="status" :class="{ dirty }">{{ dirty ? '● 未保存' : status }}</span>
        <span v-if="saving" class="status">保存中…</span>
        <span class="spacer" />
        <button
          class="btn"
          :disabled="!doc || saving || readonly"
          title="保存（Ctrl/⌘+S）"
          @click="saveNow()"
        >
          {{ guid ? '保存' : '建篇并保存' }}
        </button>
        <button
          v-if="doc && !readonly"
          class="btn nextbtn"
          :disabled="saving"
          title="保存并开同一患者的下一诊（Ctrl/⌘+Enter）"
          @click="saveAndNext"
        >
          ＋ 下一诊
        </button>
        <button
          class="btn"
          :disabled="!doc || saving || readonly"
          title="把当前表单写成 note.md"
          @click="generateBody"
        >
          生成正文
        </button>
        <button class="btn" :disabled="!doc" title="打印医案（可另存为 PDF）" @click="printDoc">打印</button>
        <button
          class="btn danger"
          :disabled="!doc || readonly || saving"
          title="清空本诊录入（保留患者基本信息与历史诊次）"
          @click="clearCase"
        >
          清空
        </button>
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
        <button class="btn" @click="emit('back')">← 返回</button>
        <button
          class="btn accent"
          :title="sideOpen ? '收起右侧栏（给表单腾地方）' : '展开右侧栏'"
          @click="toggleSide"
        >
          {{ sideOpen ? '侧栏 ▸' : '◂ 侧栏' }}
        </button>
      </div>

      <!-- 只读预览横幅（历史诊次）：表单 disabled，只能以此诊复诊或返回草稿 -->
      <div v-if="readonly && doc" class="robar">
        <b>只读预览</b>
        <span>第{{ doc.meta.visit }}诊 · {{ doc.meta.date }} · {{ doc.chief.text || '（无主诉）' }}</span>
        <span class="grow" />
        <button type="button" class="btn sm accent" @click="fromHistory">以此诊为基础复诊 →</button>
        <button type="button" class="btn sm" @click="backDraft">返回本诊草稿</button>
      </div>

      <p v-if="err" class="err">{{ err }}</p>
      <div class="formwrap" @input="markDirty" @change="markDirty" @click="markDirty">
        <CaseForm
          v-if="doc"
          :key="formKey"
          ref="formRef"
          :doc="doc"
          :step="step"
          :guid="guid"
          :readonly="readonly"
          :prev="prev"
          :prev-doc="prevFullDoc"
          :kind="formKind"
          @step-change="(i) => (step = i)"
          @notice="toast"
          @name-blur="onNameBlur"
          @dirty="markDirty"
          @prev-action="applyPrevAction"
        />
        <div v-else class="welcome">
          <div class="big motto">
            经脉者，所以能决死生，处百病，调虚实，不可不通<span class="src">——《灵枢·经脉》</span>
          </div>
          <p>在右栏「病例库」选择一份病例，或点「＋ 初诊」新建一份。</p>
          <p class="dim">
            一份病例 = 一篇笔记：结构化数据存 <code>case.json</code>，正文 <code>note.md</code>
            由「生成正文」按七节模板生成。
          </p>
          <p class="dim">保存位置：<code>/{{ CASES_ROOT }}/患者名/</code></p>
        </div>
      </div>
    </main>

    <!-- 右：病例库 / 预览 / 上次病例 / 模板（经络图谱暂隐）。可折叠：窄窗口下固定宽三栏会把中栏表单挤没 -->
    <aside v-show="sideOpen" class="side">
      <div class="tabs">
        <button :class="{ on: tab === 'lib' }" @click="tab = 'lib'">病例库</button>
        <button :class="{ on: tab === 'preview' }" @click="tab = 'preview'">医案预览</button>
        <!-- 上次病例：预约续诊入口 / 复诊调出 / 该患者有更早诊次时才出现 -->
        <button v-if="lastDoc" :class="{ on: tab === 'last' }" @click="tab = 'last'">上次病例</button>
        <button :class="{ on: tab === 'template' }" @click="tab = 'template'">模板</button>
      </div>
      <div class="side-body">
        <!-- 病例库（自左轨迁入）：列表 / 时间线 / 结构化筛选 · 进病例自动只看当前患者 -->
      <!-- 病例库：列表 / 时间线 / 结构化筛选（保留原功能，折叠起来给对照面板让位） -->
      <div v-if="tab === 'lib'" class="lib-panel">
        <div class="rl-head">
          <span class="rl-title">病例库 <small>{{ shownList.length }}/{{ list.length }}</small></span>
          <button
            v-if="curPatient"
            type="button"
            class="lib-lock"
            :class="{ on: libOnlyCur }"
            :title="libOnlyCur ? '点一下看全部病例' : '只看当前患者的诊次'"
            @click="libOnlyCur = !libOnlyCur"
          >
            {{ libOnlyCur ? '只看：' + curPatient : '全部病例' }}
          </button>
          <button type="button" class="rl-refresh" :disabled="loading" title="重新读取病例列表" @click="loadList">⟳</button>
        </div>
        <div class="rl-body">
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
              还没有病例。点「＋ 初诊」开始——保存时会建在 <code>/{{ CASES_ROOT }}/患者/</code> 下。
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
      </div>
        <MeridianMap
          v-if="doc && tab === 'map'"
          v-model:selected="mapSel"
          v-model:view="mapView"
          :rx-points="doc.rx.points.map((p) => p.name)"
          @add-point="addPointFromMap"
        />
        <CasePaper v-else-if="doc && tab === 'preview'" :doc="doc" :guid="guid" />
        <!-- 上次病例（只读）：右侧栏展示上次就诊，续诊时默认停在这页 -->
        <template v-else-if="tab === 'last' && lastDoc">
          <div class="lastbar">
            <span class="lastwho">
              {{ lastInfo ? `${lastInfo.name} · 第${lastInfo.visit}诊 · ${lastInfo.date}` : '上次病例' }}
            </span>
            <span class="spacer" />
            <button type="button" class="btn" title="把上次主诉复制进本诊（不覆盖已有内容）" @click="copyChiefFromLast">
              主诉 → 本诊
            </button>
          </div>
          <CasePaper :doc="lastDoc" :guid="lastInfo?.guid ?? null" />
        </template>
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
            空白模板：七节结构与格式固定（与电子表单同源），打印后手写，或复制进 Word 改成电子版。
            <template v-if="doc">要导出<b>已有病例</b>请用顶部的「导出」。</template>
          </p>
          <pre class="tpl">{{ tpl }}</pre>
        </div>
        <p v-else class="empty side-empty">打开或新建病例后，这里显示预览与模板。</p>
      </div>
    </aside>

    <!-- 患者选择器（复诊调出 · ⌘K）：选中即建「下一诊」 -->
    <div v-if="pickerOpen" class="mask" @click="closePicker" />
    <div v-if="pickerOpen" class="panel" role="dialog" aria-modal="true" aria-labelledby="pickerTitle">
      <header>
        <h3 id="pickerTitle">⟲ 复诊 · 调出老患者</h3>
        <p>选中即建「下一诊」：姓名、性别、年龄、职业、现病史与全身简况、既往史与禁忌自动带过来，历史诊次原样保留。</p>
      </header>
      <div class="psearch">
        <input
          ref="pickInput"
          v-model="pickQuery"
          placeholder="输入姓名任意字 / 拼音简拼（如 zjm）/ 主症 / 经脉 / 穴位，回车取第一条"
          autocomplete="off"
          aria-label="搜索患者"
        />
      </div>
      <div class="picks">
        <div v-if="!pickList.length" class="none">
          没有匹配的患者。<br />试试姓名其中一个字、拼音简拼（如「zjm」→「张建民」），或主症关键词（如「腿痛」「口眼歪斜」）。
        </div>
        <button
          v-for="(p, i) in pickList"
          :key="p.patient + i"
          type="button"
          class="pick"
          :class="{ on: i === pickIdx }"
          @mouseenter="pickIdx = i"
          @click="pickPatient(p)"
        >
          <span class="av">{{ p.patient.slice(0, 1) }}</span>
          <span class="metaBox">
            <span class="l1">
              <b>{{ p.patient }}</b>
              <span class="dim">{{ [p.last.gender, p.last.age ? p.last.age + '岁' : ''].filter(Boolean).join(' · ') }}</span>
              <span class="n">{{ p.visits.length }} 诊 · 末诊 {{ p.last.date }}</span>
            </span>
            <span class="l2"><i>末诊诊断</i> {{ p.last.dx_tcm || '—' }}</span>
            <span class="l3">
              <span v-if="p.last.primary" class="mchip pri">
                <i class="dot" :style="{ background: mColor(p.last.primary) }"></i>{{ mName(p.last.primary) }}
              </span>
              <span v-for="m in p.last.secondary || []" :key="m" class="mchip">
                <i class="dot" :style="{ background: mColor(m) }"></i>{{ mName(m) }}
              </span>
              <span v-for="n in p.last.points_main || []" :key="n" class="pchip">{{ n }}</span>
            </span>
          </span>
          <span class="go">→ 建第{{ p.last.visit + 1 }}诊</span>
        </button>
      </div>
      <div class="pfoot">
        <span class="keys"><kbd>↑↓</kbd> 选择 <kbd>↵</kbd> 进入 <kbd>Esc</kbd> 关闭</span>
        <span class="grow" />
        <button type="button" class="btn sm" @click="newCase">＋ 新建初诊</button>
      </div>
    </div>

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

/* ======================= 左轨 ======================= */
.rail {
  width: 242px;
  flex: none;
  border-right: 1px solid var(--border);
  display: flex;
  flex-direction: column;
  min-height: 0;
  background: var(--bg-2);
  padding: 8px 8px 0;
  gap: 8px;
  overflow: hidden;
}
.rail-motto {
  flex: none;
  display: flex;
  align-items: baseline;
  justify-content: center;
  padding: 1px 0 7px;
  border-bottom: 1px solid var(--border);
  font-family: 'Songti SC', STSong, 'Noto Serif SC', 'PingFang SC', serif;
  font-size: 11.5px;
  line-height: 1.6;
  letter-spacing: 0.06em;
  color: var(--text);
  white-space: nowrap;
}
.rail-motto span + span::before {
  content: '·';
  margin: 0 4px 0 2px;
  letter-spacing: 0;
  color: var(--text-2);
}
.rail-motto em {
  font-style: normal;
  color: var(--gold, #8f6f1e);
}
.rail-top {
  display: flex;
  gap: 6px;
  flex: none;
}
.rail-top .btn {
  flex: 1;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  height: 30px;
  padding: 0 8px;
  gap: 4px;
}
.rail-top .btn.primary {
  flex: 0 0 78px;
}
.rail-top .btn.accent {
  border-color: var(--accent);
  color: var(--accent);
  background: color-mix(in srgb, var(--accent) 5%, var(--bg));
}
.rail-top .btn.accent:hover {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
}
kbd {
  font-family: inherit;
  font-size: 9.5px;
  color: var(--text-2);
  border: 1px solid var(--border);
  border-bottom-width: 2px;
  border-radius: 4px;
  padding: 0 4px;
  margin-left: 3px;
  background: var(--bg);
}

/* ---- 常驻对照 ---- */
.rail-cmp {
  flex: 1 1 200px;
  min-height: 150px;
  display: flex;
  flex-direction: column;
  border: 1px solid var(--border);
  border-radius: 8px;
  background: var(--bg);
  overflow: hidden;
}
.rc-head {
  display: flex;
  align-items: baseline;
  gap: 6px;
  padding: 6px 8px;
  background: var(--bg-2);
  border-bottom: 1px solid var(--border);
  font-size: 11.5px;
  font-weight: 600;
  color: var(--text-2);
  flex: none;
}
.rc-head .rc-sub {
  font-weight: 400;
  font-size: 10px;
  color: var(--text-2);
}
.rc-head .legend {
  margin-left: auto;
  display: flex;
  align-items: baseline;
  gap: 2px;
  font-size: 9.5px;
  font-weight: 400;
  color: var(--text-2);
}
.rc-head .legend .m {
  font-weight: 700;
}
.rc-head .legend .m.up {
  color: var(--accent);
}
.rc-head .legend .m.dn {
  color: var(--warn, #b7791f);
}
.rc-body {
  flex: 1;
  min-height: 0;
  overflow: auto;
  padding: 8px;
}
.rc-foot {
  border-top: 1px solid var(--border);
  padding: 6px 7px;
  background: var(--bg);
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
  align-items: center;
  flex: none;
}
.rc-foot .btn {
  flex: 1 1 auto;
  justify-content: center;
  padding: 3px 7px;
  font-size: 10.5px;
  height: 24px;
}
.rc-foot .btn:disabled {
  opacity: 0.4;
}
.rc-hint {
  flex: 1 0 100%;
  font-size: 9.5px;
  color: var(--text-2);
  line-height: 1.4;
}
.rcrow {
  margin-bottom: 7px;
}
.rcrow:last-child {
  margin-bottom: 1px;
}
.rclab {
  font-size: 10px;
  color: var(--text-2);
  letter-spacing: 0.02em;
  margin-bottom: 3px;
}
.rcvals {
  display: grid;
  grid-template-columns: repeat(var(--n, 2), minmax(0, 1fr));
  gap: 4px;
}
.rcvals > * {
  min-width: 0;
  border-radius: 4px;
}
.rcvals .rcv.on {
  background: color-mix(in srgb, var(--accent) 4%, transparent);
}
.rch {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 2px 3px;
  width: 100%;
  border: 0;
  background: transparent;
  padding: 1px 2px;
  margin: -1px -2px;
  text-align: left;
  font-size: 10px;
  color: var(--text-2);
  border-radius: 4px;
  cursor: pointer;
  font-family: inherit;
}
.rch:hover:not(:disabled) {
  background: var(--bg-2);
  color: var(--text);
}
.rch:disabled {
  cursor: default;
  opacity: 1;
}
.rch b {
  font-size: 11px;
  font-weight: 600;
}
.rch i {
  font-style: normal;
  font-size: 9.5px;
  color: var(--text-2);
  font-variant-numeric: tabular-nums;
}
.rch.on b {
  color: var(--accent);
}
.rch.on {
  background: color-mix(in srgb, var(--accent) 7%, transparent);
}
.rcflag {
  display: inline-block;
  font-size: 9px;
  line-height: 1.4;
  color: var(--warn, #b7791f);
  border: 1px solid color-mix(in srgb, var(--warn, #b7791f) 45%, var(--border));
  border-radius: 3px;
  padding: 0 3px;
  background: color-mix(in srgb, var(--warn, #b7791f) 8%, var(--bg));
  white-space: nowrap;
}
.rc-empty {
  font-size: 10.5px;
  color: var(--text-2);
  line-height: 1.7;
  border: 1px dashed var(--border);
  border-radius: 6px;
  padding: 9px;
  background: var(--bg-2);
}
.cell-txt {
  font-size: 11px;
  line-height: 1.55;
  color: var(--text);
}
.cell-txt.dim {
  color: var(--text-2);
}
.cell-txt.strong {
  color: var(--gold, #8f6f1e);
  font-weight: 600;
}
.cell-empty {
  font-size: 10.5px;
  color: var(--text-2);
}
.mini {
  display: flex;
  flex-wrap: wrap;
  gap: 3px;
}
.mchip,
.pchip {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  font-size: 10px;
  line-height: 1;
  border: 1px solid var(--border);
  border-radius: 999px;
  padding: 3px 5px;
  background: var(--bg);
  color: var(--text-2);
  white-space: nowrap;
}
.mchip .dot {
  width: 5px;
  height: 5px;
  border-radius: 50%;
  flex: none;
  opacity: 0.85;
}
.mchip.pri {
  color: var(--gold, #8f6f1e);
  border-color: color-mix(in srgb, var(--gold, #8f6f1e) 45%, var(--border));
  background: color-mix(in srgb, var(--gold, #8f6f1e) 8%, var(--bg));
  font-weight: 600;
}
.mchip.add,
.pchip.add {
  color: var(--accent);
  border-color: color-mix(in srgb, var(--accent) 45%, var(--border));
  background: color-mix(in srgb, var(--accent) 7%, var(--bg));
}
.mchip .mk,
.pchip .mk {
  font-size: 9px;
  line-height: 1;
  font-weight: 700;
}
.dminus {
  font-size: 10px;
  color: var(--warn, #b7791f);
  margin-top: 3px;
}
.dminus b {
  font-weight: 700;
  margin-right: 2px;
}
.dminus .ln {
  display: inline-block;
  white-space: nowrap;
}
.eqs {
  font-size: 9px;
  color: var(--text-2);
  border: 1px solid var(--bg-3);
  border-radius: 4px;
  padding: 0 3px;
  margin-left: 3px;
  vertical-align: 1px;
}
.vas-cell {
  font-variant-numeric: tabular-nums;
  font-size: 11px;
}
.vas-cell .a {
  font-weight: 600;
}
.vas-cell .d {
  font-size: 10px;
  margin-left: 3px;
}
.vas-cell .d.good {
  color: var(--ok, #2f855a);
}
.vas-cell .d.flat {
  color: var(--warn, #b7791f);
}
.vas-cell .d.bad {
  color: var(--danger);
}

/* ---- 左轨病例库 ---- */
.lib-panel {
  flex: 1;
  display: flex;
  flex-direction: column;
  min-height: 0;
}
.lib-lock {
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--text-2);
  border-radius: 999px;
  font-size: 10.5px;
  padding: 2px 9px;
  cursor: pointer;
  font-family: inherit;
  flex: none;
}
.lib-lock.on {
  border-color: var(--accent);
  color: var(--accent);
}
.rl-title {
  flex: 1;
  display: flex;
  align-items: baseline;
  gap: 5px;
  color: var(--text);
  font-size: 11.5px;
  font-weight: 600;
}
.rl-title small {
  font-weight: 400;
  font-size: 10px;
  color: var(--text-2);
}
.rl-head {
  display: flex;
  align-items: center;
  gap: 4px;
  flex: none;
  margin-bottom: 5px;
}
.rl-toggle {
  flex: 1;
  display: flex;
  align-items: baseline;
  gap: 5px;
  border: 0;
  background: transparent;
  color: var(--text);
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
  padding: 2px 2px;
  font-family: inherit;
  text-align: left;
}
.rl-toggle small {
  font-weight: 400;
  font-size: 10px;
  color: var(--text-2);
}
.rl-toggle .caret {
  font-size: 10px;
  color: var(--text-2);
}
.rl-refresh {
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--text-2);
  border-radius: 5px;
  width: 24px;
  height: 22px;
  padding: 0;
  cursor: pointer;
  font-size: 11px;
  flex: none;
}
.rl-refresh:hover {
  border-color: var(--accent);
  color: var(--text);
}
.rl-body {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}
.seg2 {
  display: flex;
  border: 1px solid var(--border);
  border-radius: 5px;
  overflow: hidden;
  margin-bottom: 5px;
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
.filter {
  width: 100%;
  border: 1px solid var(--border);
  border-radius: 5px;
  background: var(--bg);
  color: var(--text);
  font-size: 11.5px;
  padding: 3px 7px;
  margin-bottom: 5px;
  outline: none;
  font-family: inherit;
  box-sizing: border-box;
  flex: none;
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

/* ---- 结构化筛选 ---- */
.flt {
  border: 1px solid var(--border);
  border-radius: 5px;
  padding: 2px 6px 5px;
  background: var(--bg-2);
  margin-bottom: 5px;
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

/* ======================= 中栏 ======================= */
.main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  min-height: 0;
}
.steps {
  display: flex;
  align-items: center;
  gap: 2px;
  flex-wrap: nowrap;
  overflow-x: auto;
  padding: 0 12px;
  height: 34px;
  flex: none;
  border-bottom: 1px solid var(--border);
  background: var(--bg);
  scrollbar-width: none;
}
.steps::-webkit-scrollbar {
  display: none;
}
.dir-lab {
  font-size: 10px;
  color: var(--text-2);
  letter-spacing: 0.12em;
  padding-right: 8px;
  margin-right: 4px;
  border-right: 1px solid var(--border);
  flex: none;
}
.step-link {
  flex: none;
  border: 0;
  background: transparent;
  color: var(--text-2);
  font-size: 11.5px;
  padding: 6px 9px;
  border-radius: 6px;
  cursor: pointer;
  white-space: nowrap;
  position: relative;
  font-family: inherit;
}
.step-link:hover {
  color: var(--text);
  background: var(--bg-2);
}
.step-link.on {
  color: var(--accent);
  font-weight: 600;
}
.step-link.on::after {
  content: '';
  position: absolute;
  left: 9px;
  right: 9px;
  bottom: 0;
  height: 2px;
  background: var(--accent);
  border-radius: 1px;
}
.who-chip {
  display: inline-flex;
  align-items: center;
  gap: 7px;
  height: 28px;
  padding: 0 10px;
  border: 1px solid var(--border);
  border-radius: 999px;
  background: var(--bg);
  font-size: 12px;
  white-space: nowrap;
  max-width: 360px;
  overflow: hidden;
  cursor: pointer;
  flex: 0 1 auto;
  min-width: 0;
  font-family: inherit;
  color: var(--text);
}
.who-chip:hover {
  border-color: var(--accent);
}
.who-chip b {
  font-weight: 600;
  overflow: hidden;
  text-overflow: ellipsis;
}
.who-chip .chipMeta {
  color: var(--text-2);
  font-size: 11.5px;
  flex: none;
}
.who-chip .caret {
  color: var(--text-2);
  font-size: 10px;
  flex: none;
}
.robar {
  display: flex;
  align-items: center;
  gap: 9px;
  flex-wrap: wrap;
  padding: 7px 14px;
  border-bottom: 1px solid color-mix(in srgb, var(--warn, #b7791f) 40%, var(--border));
  background: color-mix(in srgb, var(--warn, #b7791f) 7%, var(--bg));
  font-size: 12px;
  flex: none;
}
.robar b {
  color: var(--warn, #b7791f);
}
.robar .grow {
  flex: 1;
  min-width: 8px;
}
.robar .btn.accent {
  border-color: var(--accent);
  color: var(--accent);
  background: var(--bg);
}
.robar .btn.accent:hover {
  background: var(--accent);
  color: #fff;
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
  flex: none;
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
  font-family: inherit;
  color: var(--text);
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
  flex: 0 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.head .btn {
  flex: none;
}
.btn.danger {
  color: var(--danger);
  border-color: color-mix(in srgb, var(--danger) 35%, var(--border));
}
.btn.danger:hover:not(:disabled) {
  border-color: var(--danger);
  background: color-mix(in srgb, var(--danger) 6%, var(--bg));
}
.status.dirty {
  color: var(--warn, #b7791f);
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
  flex: none;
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
/* 空态题引：接替单字「鍼」的水印位 —— 30 字放不下一行，降字号、限宽居中分两行，
 * 出处另起一行小一号；沿用 .big 的水印色（var(--border)）保持空态的淡雅气质 */
.welcome .big.motto {
  font-size: 20px;
  line-height: 1.9;
  letter-spacing: 2px;
  max-width: 24em;
  margin: 0 auto 10px;
}
.welcome .motto .src {
  display: block;
  font-size: 13px;
  letter-spacing: 1px;
  margin-top: 4px;
}
.welcome .dim {
  font-size: 11.5px;
  opacity: 0.85;
}

/* ======================= 右栏 ======================= */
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
/* 上次病例页签的顶条：一行说明 + 「主诉 → 本诊」 */
.lastbar {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 6px 10px;
  border-bottom: 1px solid var(--border);
  flex: none;
}
.lastbar .lastwho {
  font-size: 12px;
  color: var(--text-2);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.lastbar .spacer {
  flex: 1;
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

/* ======================= 通用按钮 / toast ======================= */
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
.btn.sm {
  padding: 3px 8px;
  font-size: 11px;
}
.btn.primary {
  background: var(--accent);
  border-color: var(--accent);
  color: #fff;
}
.btn.accent {
  border-color: var(--accent);
  color: var(--accent);
  background: var(--bg);
}
.btn.accent:hover:not(:disabled) {
  background: var(--accent);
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
  z-index: 170;
  max-width: 80%;
}

/* ======================= 模板页 ======================= */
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

/* ======================= 患者选择器 ======================= */
.mask {
  position: fixed;
  inset: 0;
  z-index: 150;
  background: rgba(15, 18, 24, 0.35);
}
.panel {
  position: fixed;
  left: 50%;
  top: 50%;
  transform: translate(-50%, -50%);
  z-index: 160;
  width: min(94vw, 600px);
  background: var(--bg);
  border: 1px solid var(--border);
  border-radius: 10px;
  box-shadow: 0 12px 40px rgba(0, 0, 0, 0.22);
  display: flex;
  flex-direction: column;
  overflow: hidden;
}
.panel > header {
  padding: 12px 14px 9px;
  border-bottom: 1px solid var(--border);
  background: var(--bg-2);
}
.panel > header h3 {
  margin: 0;
  font-size: 14px;
  display: flex;
  align-items: center;
  gap: 7px;
}
.panel > header p {
  margin: 5px 0 0;
  font-size: 11px;
  color: var(--text-2);
  line-height: 1.6;
}
.psearch {
  padding: 10px 14px;
  border-bottom: 1px solid var(--border);
}
.psearch input {
  width: 100%;
  height: 34px;
  border: 1px solid var(--border);
  border-radius: 7px;
  background: var(--bg);
  color: var(--text);
  padding: 0 11px;
  outline: none;
  font-size: 13px;
  box-sizing: border-box;
  font-family: inherit;
}
.psearch input:focus {
  border-color: var(--accent);
  box-shadow: 0 0 0 3px color-mix(in srgb, var(--accent) 12%, transparent);
}
.picks {
  max-height: min(46vh, 340px);
  overflow: auto;
  padding: 6px;
}
.pick {
  display: flex;
  align-items: flex-start;
  gap: 9px;
  width: 100%;
  text-align: left;
  border: 1px solid transparent;
  border-radius: 7px;
  background: transparent;
  padding: 8px 9px;
  cursor: pointer;
  font-family: inherit;
  color: var(--text);
}
.pick:hover {
  background: var(--bg-2);
}
.pick.on {
  border-color: var(--accent);
  background: color-mix(in srgb, var(--accent) 6%, var(--bg));
}
.pick .av {
  width: 26px;
  height: 26px;
  flex: none;
  border-radius: 50%;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  font-size: 12px;
  font-weight: 600;
  background: var(--bg-3);
  color: var(--text-2);
  margin-top: 1px;
}
.pick .metaBox {
  min-width: 0;
  flex: 1;
  display: flex;
  flex-direction: column;
}
.pick .l1 {
  display: flex;
  align-items: baseline;
  gap: 7px;
  flex-wrap: wrap;
}
.pick .l1 b {
  font-size: 13px;
}
.pick .l1 .dim {
  font-size: 11px;
  color: var(--text-2);
}
.pick .l1 .n {
  font-size: 10.5px;
  color: var(--text-2);
}
.pick .l2 {
  font-size: 11px;
  color: var(--text-2);
  margin-top: 2px;
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
}
.pick .l2 i {
  font-style: normal;
  color: var(--text-2);
}
.pick .l3 {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
  margin-top: 5px;
}
.pick .go {
  flex: none;
  align-self: center;
  font-size: 11px;
  color: var(--accent);
  white-space: nowrap;
}
.picks .none {
  font-size: 12px;
  color: var(--text-2);
  padding: 18px 10px;
  text-align: center;
}
.pfoot {
  display: flex;
  align-items: center;
  gap: 9px;
  flex-wrap: wrap;
  padding: 9px 14px;
  border-top: 1px solid var(--border);
  background: var(--bg-2);
  font-size: 11px;
  color: var(--text-2);
}
.pfoot .keys {
  display: flex;
  align-items: center;
  gap: 4px;
}
.pfoot .grow {
  flex: 1;
  min-width: 6px;
}

@media (max-width: 1180px) {
  .side {
    width: 300px;
  }
  .rail {
    width: 210px;
  }
}
</style>
