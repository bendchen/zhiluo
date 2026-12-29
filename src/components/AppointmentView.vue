<script setup lang="ts">
// 病人预约页（整页形态，与设置页 / 病例工作台同级、互斥接管主区）。
//
// ## 一条预约 = 一篇笔记
//
// 目录 `/针灸预约/`，标题 `患者 · YYYY-MM-DD HH:MM`，包内 `appointment.json` 是真相源
// （正文只是人可读的摘要）。索引缺失 / JSON 坏了时按标题兜底解析出日期时间，
// 状态回落为 pending —— **列表里绝不藏数据**（与病例列表对索引缺失的策略一致）。
//
// ## 重名消歧在这里一次做完
//
// 新建/编辑时姓名候选**直接列到目录级**（每个 `/针灸病例/{患者}/` 目录一条，附诊次与
// 上次主诉），选中即定死 `patient_dir` —— 之后「开始接诊」不再按裸姓名解析，
// 老患者续诊 / 新建同名患者两种歧义都进不来。
//
// ## 与病例工作台的接缝
//
// 本页只负责 emit('start', entry)：切页、预填、保存后回填预约状态都在
// `App.vue` + `CaseStudio`（entry prop）那边做。预约在接诊保存后由 CaseStudio
// 回填 `status=done` + `link_guid`，回本页时整组件重挂载、自动读到新状态。
import { computed, onMounted, ref } from 'vue'
import { api, writeErrorText, type AppointmentData, type CaseBrief, type NoteItem } from '../api'
import { confirmDialog } from '../dialog'

const emit = defineEmits<{
  (e: 'start', entry: { apptGuid: string; patientDir: string; name: string; caseGuid: string | null }): void
}>()

/** 预约笔记的落点：与 `/针灸病例/` 平行，互不嵌套 */
const APPTS_ROOT = '/针灸预约/'

/** 列表里的一条预约：笔记行 + 结构化数据（可缺失）+ 上次就诊摘要 */
interface ApptItem {
  guid: string
  title: string
  data: AppointmentData | null
  /** data 缺失时按标题兜底解析出的日期/时间 */
  date: string
  time: string
  status: AppointmentData['status']
  patientDir: string
  patientName: string
  /** 该患者目录下最新一诊的索引摘要（patient_dir 失效/为空时为 null） */
  last: CaseBrief | null
}

const loading = ref(false)
const err = ref('')
const notice = ref('')
const items = ref<ApptItem[]>([])

/** 视图：今天（默认）/ 未来（待诊且未到）/ 历史（其余，按月倒序 + 搜索） */
const view = ref<'today' | 'future' | 'history'>('today')
const kw = ref('')

/* ---------------- 日期工具（全部本机时区，无跨日历） ---------------- */

function todayStr(): string {
  const d = new Date()
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`
}

/** `2026-12-08` → `12-08 周二`（今天加「今天」前缀） */
function dayLabel(date: string): string {
  const d = new Date(date + 'T00:00:00')
  const wd = ['日', '一', '二', '三', '四', '五', '六'][d.getDay()]
  const base = `${date.slice(5, 10)} 周${wd}`
  return date === todayStr() ? `今天 · ${base}` : base
}

/** `2026-12-08` → `2026年12月`（历史视图分组头） */
function monthLabel(date: string): string {
  const [y, m] = date.split('-')
  return `${y}年${Number(m)}月`
}

/** 从标题兜底解析 `患者 · YYYY-MM-DD HH:MM`（appointment.json 缺失/坏了时的降级） */
function parseTitle(title: string): { date: string; time: string; name: string } | null {
  const m = title.match(/^(.+?)\s*·\s*(\d{4}-\d{2}-\d{2})\s+(\d{2}:\d{2})$/)
  if (!m) return null
  return { name: m[1].trim(), date: m[2], time: m[3] }
}

/* ---------------- 装载 ---------------- */

const briefs = ref<CaseBrief[]>([])

/** 患者目录级候选（重名消歧用）：每个病例目录一条，按最近就诊倒序 */
interface PatientCand {
  dir: string
  name: string
  visits: CaseBrief[]
}
const candidates = computed<PatientCand[]>(() => {
  const byDir = new Map<string, CaseBrief[]>()
  for (const b of briefs.value) {
    if (b.problem) continue // 坏数据不当候选
    const arr = byDir.get(b.location) ?? []
    arr.push(b)
    byDir.set(b.location, arr)
  }
  const out: PatientCand[] = []
  for (const [dir, visits] of byDir) {
    visits.sort((a, b) => b.visit - a.visit)
    out.push({ dir, name: visits[0].name.trim() || dir, visits })
  }
  out.sort((a, b) => (a.visits[0].date < b.visits[0].date ? 1 : -1))
  return out
})

/** 姓名输入框的实时候选（前缀/包含匹配，最多 8 条，避免列表淹没） */
const nameCands = computed<PatientCand[]>(() => {
  const q = form.value.name.trim()
  if (!q) return candidates.value.slice(0, 8)
  return candidates.value.filter((c) => c.name.includes(q)).slice(0, 8)
})

async function load() {
  loading.value = true
  err.value = ''
  today.value = todayStr()
  try {
    // 索引与清单并行取；库未就绪时 listCases 报错不算致命（列表照样按标题兜底显示）
    const [notes, scan] = await Promise.all([
      api.listNotes(APPTS_ROOT, null, null),
      api.listCases().catch(() => null),
    ])
    briefs.value = scan?.cases ?? []
    const byDir = new Map<string, CaseBrief[]>()
    for (const b of briefs.value) {
      const arr = byDir.get(b.location) ?? []
      arr.push(b)
      byDir.set(b.location, arr)
    }
    const loaded: ApptItem[] = []
    for (const n of notes as NoteItem[]) {
      let data: AppointmentData | null = null
      try {
        const raw = await api.getAppointmentData(n.guid)
        if (raw) data = JSON.parse(raw) as AppointmentData
      } catch {
        /* appointment.json 坏了 ⇒ 走标题兜底，列表照常显示 */
      }
      const fallback = parseTitle(n.title)
      const dir = data?.patient_dir ?? ''
      const visits = dir ? byDir.get(dir) : undefined
      const latest = visits ? [...visits].sort((a, b) => b.visit - a.visit)[0] : null
      loaded.push({
        guid: n.guid,
        title: n.title,
        data,
        date: data?.date ?? fallback?.date ?? '',
        time: data?.time ?? fallback?.time ?? '',
        status: data?.status ?? 'pending',
        patientDir: dir,
        patientName: data?.patient_name ?? fallback?.name ?? n.title,
        last: latest && !latest.problem ? latest : null,
      })
    }
    loaded.sort((a, b) => (a.date + a.time > b.date + b.time ? 1 : -1))
    items.value = loaded
  } catch (e) {
    err.value = writeErrorText(e)
  } finally {
    loading.value = false
  }
}

/* ---------------- 列表分组 ---------------- */

/** 「今天」用 ref：跨天不重启应用也能翻正（load() 时刷新） */
const today = ref(todayStr())

/** 按当前视图过滤（历史视图再叠加姓名搜索） */
const filtered = computed(() => {
  let arr = items.value
  if (view.value === 'today') arr = arr.filter((a) => a.date === today.value)
  else if (view.value === 'future')
    arr = arr.filter((a) => a.status === 'pending' && a.date > today.value)
  else {
    arr = arr.filter((a) => a.date !== today.value && !(a.status === 'pending' && a.date > today.value))
    const q = kw.value.trim()
    if (q) arr = arr.filter((a) => a.patientName.includes(q))
  }
  return arr
})

/** 未来视图：按天分组（天序升序） */
const byDay = computed(() => {
  const m = new Map<string, ApptItem[]>()
  for (const a of filtered.value) {
    const arr = m.get(a.date) ?? []
    arr.push(a)
    m.set(a.date, arr)
  }
  return [...m.entries()].sort((x, y) => (x[0] > y[0] ? 1 : -1))
})

/** 历史视图：按月分组（月序倒序） */
const byMonth = computed(() => {
  const m = new Map<string, ApptItem[]>()
  for (const a of filtered.value) {
    const key = a.date.slice(0, 7)
    const arr = m.get(key) ?? []
    arr.push(a)
    m.set(key, arr)
  }
  return [...m.entries()].sort((x, y) => (x[0] < y[0] ? 1 : -1))
})

/** 过期未处理（今天视图里灰显提示的条数） */
const expiredCount = computed(() => items.value.filter((a) => a.status === 'pending' && a.date < today.value).length)

const STATUS_LABEL: Record<ApptItem['status'], string> = {
  pending: '待诊',
  done: '已完成',
  noshow: '未到',
  canceled: '已取消',
}

/* ---------------- 新建 / 编辑弹层 ---------------- */

const editor = ref(false)
const saving = ref(false)
/** 编辑中的预约 guid；null = 新建 */
const editGuid = ref<string | null>(null)
const form = ref({ name: '', patientDir: '', date: '', time: '09:00', note: '' })
/** 记录编辑前的姓名/日期/时间，判断要不要改名 */
const orig = ref({ name: '', date: '', time: '' })
/** 候选下拉是否展开（失焦收起靠 mousedown 抢先，见模板） */
const candOpen = ref(false)

function openNew() {
  editGuid.value = null
  form.value = { name: '', patientDir: '', date: today.value, time: '09:00', note: '' }
  candOpen.value = false
  editor.value = true
}

function openEdit(a: ApptItem) {
  editGuid.value = a.guid
  form.value = { name: a.patientName, patientDir: a.patientDir, date: a.date, time: a.time, note: a.data?.note ?? '' }
  orig.value = { name: a.patientName, date: a.date, time: a.time }
  candOpen.value = false
  editor.value = true
}

/** 选定候选：姓名与 patient_dir 一起定死（重名消歧的关键一步） */
function pickCand(c: PatientCand) {
  form.value.name = c.name
  form.value.patientDir = c.dir
  candOpen.value = false
}

/** 「新患者」：patient_dir 留空，序号留给保存病例时的同名弹窗兑现 */
function pickNewPatient() {
  form.value.patientDir = ''
  candOpen.value = false
}

function apptTitle(name: string, date: string, time: string): string {
  return `${name} · ${date} ${time}`
}

function apptJson(): string {
  const created = items.value.find((a) => a.guid === editGuid.value)?.data?.created ?? new Date().toISOString()
  const d: AppointmentData = {
    schema_version: 1,
    patient_dir: form.value.patientDir,
    patient_name: form.value.name.trim(),
    date: form.value.date,
    time: form.value.time,
    status: items.value.find((a) => a.guid === editGuid.value)?.status ?? 'pending',
    note: form.value.note.trim(),
    link_guid: items.value.find((a) => a.guid === editGuid.value)?.data?.link_guid ?? null,
    created,
  }
  return JSON.stringify(d, null, 2)
}

function apptMarkdown(): string {
  const f = form.value
  return (
    `# 预约\n\n` +
    `- 病人：${f.name.trim()}\n` +
    `- 时间：${f.date} ${f.time}\n` +
    `- 状态：待诊\n` +
    (f.note.trim() ? `- 备注：${f.note.trim()}\n` : '')
  )
}

async function saveAppt() {
  const f = form.value
  if (!f.name.trim()) return toast('先填病人姓名')
  if (!f.date || !f.time) return toast('日期和时间都要填')
  saving.value = true
  err.value = ''
  try {
    const title = apptTitle(f.name.trim(), f.date, f.time)
    if (!editGuid.value) {
      // 同患者同天已有预约 → 提醒但不禁止（医生可能上午下午各一次）
      const dup = items.value.find((a) => a.patientDir === f.patientDir && a.date === f.date && a.patientDir !== '')
      if (dup && !(await confirmDialog({
        title: '同一天已有预约',
        message: `「${f.name.trim()}」在 ${f.date} 已有一条 ${dup.time} 的预约。仍要再建一条吗？`,
        confirmText: '仍要新建',
        cancelText: '算了',
        danger: false,
      }))) {
        return
      }
      const rep = await api.createNote(title, APPTS_ROOT, apptMarkdown())
      await api.saveAppointmentData(rep.guid, apptJson())
      toast('已建预约')
    } else {
      await api.saveAppointmentData(editGuid.value, apptJson())
      // 日期/时间/姓名变了 ⇒ 标题跟着改（标题是兜底解析源，必须与数据一致）
      if (f.name.trim() !== orig.value.name || f.date !== orig.value.date || f.time !== orig.value.time) {
        await api.renameNote(editGuid.value, title)
      }
      toast('已保存')
    }
    editor.value = false
    await load()
  } catch (e) {
    err.value = writeErrorText(e)
  } finally {
    saving.value = false
  }
}

/* ---------------- 状态操作 ---------------- */

async function setStatus(a: ApptItem, status: AppointmentData['status'], what: string) {
  if (!a.data) return toast('这条预约缺结构化数据，先编辑一次补齐后再改状态')
  saving.value = true
  try {
    await api.saveAppointmentData(a.guid, JSON.stringify({ ...a.data, status }, null, 2))
    toast(`已标记${what}`)
    await load()
  } catch (e) {
    err.value = writeErrorText(e)
  } finally {
    saving.value = false
  }
}

async function removeAppt(a: ApptItem) {
  if (!(await confirmDialog({
    title: '删除预约',
    message: `删除「${a.patientName} ${a.date} ${a.time}」的预约？（进回收站，可恢复）`,
    confirmText: '删除',
    danger: true,
  }))) return
  saving.value = true
  try {
    await api.deleteNote(a.guid)
    toast('已删除（进回收站）')
    await load()
  } catch (e) {
    err.value = writeErrorText(e)
  } finally {
    saving.value = false
  }
}

/** 开始接诊：交给 App.vue 切页，CaseStudio 按 entry 分流初诊/续诊 */
function startVisit(a: ApptItem) {
  emit('start', {
    apptGuid: a.guid,
    patientDir: a.patientDir,
    name: a.patientName,
    caseGuid: a.data?.link_guid ?? null,
  })
}

let noticeTimer: number | undefined
function toast(msg: string) {
  notice.value = msg
  if (noticeTimer) clearTimeout(noticeTimer)
  noticeTimer = window.setTimeout(() => (notice.value = ''), 2600)
}

onMounted(load)
</script>

<template>
  <div class="appts">
    <div class="head">
      <strong class="ttl">病人预约</strong>
      <span class="sub">只记录，不提醒 —— 一条预约 = 一篇笔记（{{ APPTS_ROOT }}）</span>
      <span class="spacer" />
      <button class="btn" :disabled="loading" title="重新读取预约列表" @click="load">⟳</button>
      <button class="btn primary" @click="openNew">＋ 新建预约</button>
    </div>
    <p v-if="err" class="err">{{ err }}</p>

    <div class="toolbar">
      <div class="seg3">
        <button :class="{ on: view === 'today' }" @click="view = 'today'">今天</button>
        <button :class="{ on: view === 'future' }" @click="view = 'future'">未来</button>
        <button :class="{ on: view === 'history' }" @click="view = 'history'">历史</button>
      </div>
      <input v-if="view === 'history'" v-model="kw" class="filter" placeholder="按姓名搜索…" />
      <span v-if="view === 'today' && expiredCount" class="expired-tip">
        另有 {{ expiredCount }} 条过期未处理，在「历史」里
      </span>
      <span class="spacer" />
      <small class="cnt">{{ filtered.length }} 条</small>
    </div>

    <div class="list">
      <p v-if="loading" class="empty">读取中…</p>
      <p v-else-if="!filtered.length" class="empty">
        <template v-if="view === 'today'">今天没有预约。点「＋ 新建预约」安排一位病人。</template>
        <template v-else-if="view === 'future'">没有即将到来的预约。</template>
        <template v-else>历史里没有符合条件的预约。</template>
      </p>

      <!-- 今天：平铺一条列表（含过期灰显） -->
      <template v-else-if="view === 'today'">
        <div v-for="a in filtered" :key="a.guid" class="appt" :class="{ expired: a.status === 'pending' && a.date < today }">
          <span class="time">{{ a.time }}</span>
          <button class="who" :title="a.patientDir || '新患者（尚无病例目录）'" @click="startVisit(a)">{{ a.patientName }}</button>
          <span class="badge" :class="a.status">{{ STATUS_LABEL[a.status] }}</span>
          <span class="last">
            <template v-if="a.last">上次：{{ a.last.date.slice(5) }} 第{{ a.last.visit }}诊 {{ a.last.chief || '（无主诉）' }}</template>
            <template v-else>▸新患者（暂无病例）</template>
            <a v-if="a.data?.link_guid" class="link" title="跳回那次就诊" @click="startVisit(a)">已就诊 ▸</a>
          </span>
          <span v-if="a.data?.note" class="note" :title="a.data.note">📝 {{ a.data.note }}</span>
          <span class="spacer" />
          <button v-if="a.status === 'pending'" class="mini primary" @click="startVisit(a)">开始接诊</button>
          <button v-if="a.status === 'pending'" class="mini" @click="setStatus(a, 'done', '已完成')">完成</button>
          <button v-if="a.status === 'pending'" class="mini" @click="setStatus(a, 'noshow', '未到')">未到</button>
          <button v-if="a.status === 'pending'" class="mini" @click="setStatus(a, 'canceled', '已取消')">取消</button>
          <button class="mini" @click="openEdit(a)">改期/编辑</button>
          <button class="mini danger" @click="removeAppt(a)">删除</button>
        </div>
      </template>

      <!-- 未来：按天分组 -->
      <template v-else-if="view === 'future'">
        <div v-for="[d, arr] in byDay" :key="d" class="day-group">
          <div class="day-head">{{ dayLabel(d) }}</div>
          <div v-for="a in arr" :key="a.guid" class="appt">
            <span class="time">{{ a.time }}</span>
            <button class="who" :title="a.patientDir || '新患者（尚无病例目录）'" @click="startVisit(a)">{{ a.patientName }}</button>
            <span class="badge" :class="a.status">{{ STATUS_LABEL[a.status] }}</span>
            <span class="last">
              <template v-if="a.last">上次：{{ a.last.date.slice(5) }} 第{{ a.last.visit }}诊 {{ a.last.chief || '（无主诉）' }}</template>
              <template v-else>▸新患者（暂无病例）</template>
            </span>
            <span v-if="a.data?.note" class="note" :title="a.data.note">📝 {{ a.data.note }}</span>
            <span class="spacer" />
            <button class="mini primary" @click="startVisit(a)">开始接诊</button>
            <button class="mini" @click="openEdit(a)">改期/编辑</button>
            <button class="mini danger" @click="removeAppt(a)">删除</button>
          </div>
        </div>
      </template>

      <!-- 历史：按月倒序平铺 -->
      <template v-else>
        <div v-for="[m, arr] in byMonth" :key="m" class="day-group">
          <div class="day-head">{{ monthLabel(arr[0].date) }}</div>
          <div v-for="a in arr" :key="a.guid" class="appt">
            <span class="time dim">{{ a.date.slice(5) }} {{ a.time }}</span>
            <button class="who" @click="startVisit(a)">{{ a.patientName }}</button>
            <span class="badge" :class="a.status">{{ STATUS_LABEL[a.status] }}</span>
            <span class="last">
              <template v-if="a.last">{{ a.last.chief || '（无主诉）' }}</template>
              <template v-else-if="a.status === 'pending'">过期未处理</template>
            </span>
            <span class="spacer" />
            <button v-if="a.status === 'pending'" class="mini" @click="setStatus(a, 'noshow', '未到')">未到</button>
            <button v-if="a.status === 'pending'" class="mini" @click="setStatus(a, 'canceled', '已取消')">取消</button>
            <button class="mini" @click="openEdit(a)">编辑</button>
            <button class="mini danger" @click="removeAppt(a)">删除</button>
          </div>
        </div>
      </template>
    </div>

    <!-- 新建 / 编辑弹层 -->
    <template v-if="editor">
      <div class="mask" @click="editor = false" />
      <div class="dialog">
        <div class="dlg-head">{{ editGuid ? '编辑预约' : '新建预约' }}</div>

        <label class="frow">
          <span>病人</span>
          <div class="namewrap">
            <input
              v-model="form.name"
              placeholder="姓名…（从候选里选，同名会列到目录级）"
              @focus="candOpen = true"
              @input="candOpen = true; form.patientDir = ''"
            />
            <template v-if="candOpen">
              <div class="cand-mask" @mousedown="candOpen = false" />
              <div class="cands">
                <button v-for="c in nameCands" :key="c.dir" type="button" class="cand" @mousedown="pickCand(c)">
                  <b>{{ c.name }}</b>
                  <small>{{ c.visits.length }} 诊 · 上次 {{ c.visits[0].date.slice(5) }} {{ c.visits[0].chief || '（无主诉）' }}</small>
                </button>
                <button v-if="form.name.trim()" type="button" class="cand new" @mousedown="pickNewPatient">
                  <b>＋ 新患者（{{ form.name.trim() }}）</b>
                  <small>还没有病例；同名判定留给保存病例时</small>
                </button>
                <p v-if="!nameCands.length && !form.name.trim()" class="cand-empty">输入姓名过滤，或直接填新患者</p>
              </div>
            </template>
          </div>
        </label>

        <label class="frow">
          <span>日期</span>
          <input v-model="form.date" type="date" />
        </label>
        <label class="frow">
          <span>时间</span>
          <input v-model="form.time" type="time" />
        </label>
        <label class="frow">
          <span>备注</span>
          <input v-model="form.note" placeholder="主诉提示 / 带片子…（可不填）" />
        </label>

        <p class="dlg-hint">预约不做提醒，只作记录；接诊后由病例保存自动标「已完成」。</p>
        <div class="dlg-foot">
          <span v-if="saving" class="dim">保存中…</span>
          <span class="spacer" />
          <button class="btn" @click="editor = false">取消</button>
          <button class="btn primary" :disabled="saving" @click="saveAppt">{{ editGuid ? '保存' : '建预约' }}</button>
        </div>
      </div>
    </template>

    <div v-if="notice" class="toast">{{ notice }}</div>
  </div>
</template>

<style scoped>
.appts { display: flex; flex-direction: column; height: 100%; min-height: 0; }
.head { display: flex; align-items: center; gap: 10px; padding: 10px 14px; border-bottom: 1px solid var(--bg-3); }
.ttl { font-size: 15px; }
.sub { color: var(--text-2); font-size: 12px; }
.spacer { flex: 1; }
.err { color: var(--danger); font-size: 12px; margin: 6px 14px; }

.toolbar { display: flex; align-items: center; gap: 10px; padding: 8px 14px; }
.seg3 { display: flex; border: 1px solid var(--bg-3); border-radius: 6px; overflow: hidden; }
.seg3 button { border: 0; background: var(--bg); padding: 4px 14px; cursor: pointer; color: var(--text); }
.seg3 button.on { background: var(--accent); color: #fff; }
.filter { border: 1px solid var(--bg-3); border-radius: 6px; padding: 4px 8px; background: var(--bg); color: var(--text); }
.expired-tip { color: var(--danger); font-size: 12px; }
.cnt { color: var(--text-2); }

.list { flex: 1; overflow-y: auto; padding: 4px 14px 20px; }
.empty { color: var(--text-2); text-align: center; margin-top: 60px; font-size: 13px; }
.day-group { margin-top: 10px; }
.day-head { font-size: 12px; color: var(--text-2); padding: 6px 2px; border-bottom: 1px dashed var(--bg-3); }

.appt { display: flex; align-items: center; gap: 8px; padding: 8px 4px; border-bottom: 1px solid var(--bg-3); }
.appt.expired { opacity: 0.55; }
.time { font-variant-numeric: tabular-nums; font-weight: 600; min-width: 44px; }
.time.dim { font-weight: 400; color: var(--text-2); }
.who { border: 0; background: none; color: var(--accent); cursor: pointer; font-size: 13px; padding: 0; }
.who:hover { text-decoration: underline; }
.badge { font-size: 11px; border-radius: 8px; padding: 1px 8px; background: var(--bg-3); color: var(--text-2); flex: none; }
.badge.pending { background: color-mix(in srgb, var(--accent) 14%, transparent); color: var(--accent); }
.badge.done { background: var(--bg-3); color: var(--text-2); }
.badge.noshow, .badge.canceled { background: color-mix(in srgb, var(--danger) 12%, transparent); color: var(--danger); }
.last { color: var(--text-2); font-size: 12px; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.last .link { color: var(--accent); margin-left: 6px; cursor: pointer; }
.note { color: var(--text-2); font-size: 12px; max-width: 180px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }

.btn { border: 1px solid var(--bg-3); background: var(--bg); color: var(--text); border-radius: 6px; padding: 4px 12px; cursor: pointer; }
.btn.primary { background: var(--accent); border-color: var(--accent); color: #fff; }
.mini { border: 1px solid var(--bg-3); background: var(--bg); color: var(--text); border-radius: 5px; font-size: 12px; padding: 2px 9px; cursor: pointer; flex: none; }
.mini.primary { color: var(--accent); border-color: var(--accent); }
.mini.danger { color: var(--danger); border-color: var(--danger); }
.mini:hover { background: var(--bg-2); }

.mask { position: fixed; inset: 0; background: rgba(0, 0, 0, 0.35); z-index: 150; }
.dialog {
  position: fixed; z-index: 180; top: 16%; left: 50%; transform: translateX(-50%);
  width: 460px; max-width: 92vw; background: var(--bg); border: 1px solid var(--bg-3);
  border-radius: 10px; padding: 16px 18px; box-shadow: 0 12px 40px rgba(0, 0, 0, 0.25);
}
.dlg-head { font-weight: 700; margin-bottom: 12px; }
.frow { display: flex; align-items: center; gap: 10px; margin-bottom: 10px; }
.frow > span { width: 42px; flex: none; color: var(--text-2); font-size: 13px; }
.frow input { flex: 1; border: 1px solid var(--bg-3); border-radius: 6px; padding: 5px 8px; background: var(--bg); color: var(--text); min-width: 0; }

.namewrap { position: relative; flex: 1; display: flex; }
.namewrap > input { flex: 1; }
.cand-mask { position: fixed; inset: 0; z-index: 181; }
.cands {
  position: absolute; top: 100%; left: 0; right: 0; z-index: 182; margin-top: 4px;
  background: var(--bg); border: 1px solid var(--bg-3); border-radius: 8px;
  box-shadow: 0 8px 24px rgba(0, 0, 0, 0.18); max-height: 240px; overflow-y: auto; padding: 4px;
}
.cand { display: block; width: 100%; text-align: left; border: 0; background: none; padding: 6px 8px; border-radius: 6px; cursor: pointer; color: var(--text); }
.cand:hover { background: var(--bg-2); }
.cand b { font-size: 13px; }
.cand small { display: block; color: var(--text-2); font-size: 11px; margin-top: 1px; }
.cand.new { border-top: 1px dashed var(--bg-3); margin-top: 4px; border-radius: 0; color: var(--accent); }
.cand-empty { color: var(--text-2); font-size: 12px; padding: 8px; }

.dlg-hint { color: var(--text-2); font-size: 12px; margin: 4px 0 10px; }
.dlg-foot { display: flex; align-items: center; gap: 8px; }
.dim { color: var(--text-2); font-size: 12px; }

.toast {
  position: fixed; bottom: 24px; left: 50%; transform: translateX(-50%);
  background: var(--text); color: var(--bg); padding: 6px 16px; border-radius: 16px;
  font-size: 13px; z-index: 300; box-shadow: 0 4px 16px rgba(0, 0, 0, 0.3);
}
</style>
