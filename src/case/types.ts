// 病例（case.json）的**类型定义、默认值与读入清洗**。
//
// ## 为什么读入必须清洗
//
// `case.json` 是**用户可达的文件**（在笔记目录里，能被外部编辑器改、能被 zip 导入、
// 能被旧版本程序写过）。所以 `normalizeCase()` 是**唯一入口**：白名单取字段、类型强纠、
// 补默认值、把 `schemaVersion` 归一。丢进去的脏数据不许「带病」进 UI ——
// 否则一个 `null` 就能让表单白屏，而错误现场早已不在。
//
// ## 废弃字段
//
// 向导原版 `blankCase()` 仍含 `op.needle / deqi / propMer / propTo` 四个字段：
// **UI 已删、正文不输出、只有 seed 数据在写**（`acupuncture-notes/Qwen_html.html:688-701`
// 填空，而表单 `:1014-1015` 只渲染 retention/rounds）。这里**不再接收**它们 ——
// 白名单清洗会让它们在下一次保存时自然消失，不必写迁移脚本。
//
// 零 Vue / 零 Tauri 依赖 ⇒ `node --test` 可直接 import。

/** `case.json` 的结构版本。**加字段不必升**（读入会给默认值）；**删/改语义必须升**。 */
export const SCHEMA_VERSION = 1

/** 库内文件名（与 Rust `library::CASE_FILE` 一致） */
export const CASE_FILE = 'case.json'

export interface CaseMeta {
  name: string
  /** 女 / 男 */
  gender: string
  /** 存字符串（"52"）；空表示未填 */
  age: string
  occupation: string
  /** YYYY-MM-DD */
  date: string
  /** 第几诊 */
  visit: number
  doctor: string
}

export interface CaseChief {
  text: string
  /** `REGIONS` 里的分区名，是归经提示的索引 */
  region: string
  /** 左 / 右 / 双侧 / 中线 */
  side: string
  duration: string
}

export interface CaseHistory {
  onset: string
  triggers: string[]
  worse: string
  better: string
  prior: string
}

export interface CaseTrace {
  from: string
  along: string
  to: string
  /** `QUALITIES` 第一列（"胀痛"…），显示时补病性 */
  qualities: string[]
  other: string
}

/** 察经阳性反应的一行 */
export interface CaseFinding {
  /** 穴名或部位 */
  point: string
  /** 经脉 id；查不到为 "EX" */
  mer: string
  /** `F_TYPES`（压痛 / 结节 / 条索 …） */
  types: string[]
  note: string
}

export interface CaseExam {
  findings: CaseFinding[]
  compare: string
  general: string
  tongue: string
  pulse: string
  /** `CONTRA`（禁忌项，非空即正文加 ⚠） */
  contra: string[]
  contraAdjust: string
}

export interface CaseDiff {
  /** 主病经 id（单选） */
  primary: string
  secondary: string[]
  relation: string
  /** `LAYERS` */
  layer: string
  /** `NATURES` */
  natures: string[]
  mechanism: string
}

export interface CaseDx {
  tcm: string
  west: string
}

export interface CaseTx {
  principle: string
  /** `RULES` */
  rules: string[]
}

/** 处方一行 */
export interface CasePoint {
  name: string
  /** 穴码（"GB8"）；经外为 "EX" */
  code: string
  mer: string
  /** 主穴 / 配穴 */
  role: string
  rationale: string
}

export interface CaseRx {
  points: CasePoint[]
  /** `COMBOS` */
  combos: string[]
}

export interface CaseOp {
  position: string
  /** `TECHS` */
  techniques: string[]
  retention: number
  rounds: number
  moxa: string
  moxaDose: string
  moxaFeel: string[]
  others: string[]
  otherNote: string
  incident: string
}

export interface CaseOut {
  /** VAS 针前 / 针后 */
  before: number
  after: number
  examChange: string
}

export interface CasePlan {
  freq: string
  course: string
  advice: string[]
  adviceNote: string
  nextFocus: string
}

/**
 * 病例附图（一张 = 包内 `index_files/…` 条目 + 图注）。
 *
 * **字节不在 `case.json` 里**：图片与笔记插图走同一条路 —— 后端 `add_note_image_*`
 * 把字节写进笔记包的 `index_files/`，返回相对条目名；`case.json` 只存这个条目名。
 * 由此得到三条性质：
 * 1. 病例包自包含（导出 zip / 同步都不必额外搬运），图片与 `note.md` 同包；
 * 2. `case.json` 不会被 base64 撑大（一篇病例十几张舌象照也只有几百字节）；
 * 3. 正文里的引用是相对路径 `index_files/…`，**绝不能写 `wiznote://`** —— 那是宿主
 *    协议，写进 `note.md` 会被后端当作污染拒绝（`MD_HOST_REF`）。
 */
export interface CasePhoto {
  /** 包内相对条目，必须是 `index_files/…`（读入时按此前缀白名单校验） */
  entry: string
  /** 图注（舌象 / 局部 / 操作…）；写进正文的 alt，可为空 */
  caption: string
}

export interface CaseDoc {
  schemaVersion: number
  id: string
  created: number
  updated: number
  meta: CaseMeta
  chief: CaseChief
  history: CaseHistory
  trace: CaseTrace
  exam: CaseExam
  diff: CaseDiff
  dx: CaseDx
  tx: CaseTx
  rx: CaseRx
  op: CaseOp
  out: CaseOut
  plan: CasePlan
  /** 附图（附录，不属于 13 节结构，见 `CasePhoto`） */
  photos: CasePhoto[]
}

/* ---------------------------------------------------------------- 工具 */

/** 当前时间戳（毫秒）。测试可覆盖 `Date.now` 之外无需注入 —— 这里不冻结。 */
export const now = () => Date.now()

let seq = 0
/** 短 id：时间基 36 进 + 进程内计数器（并发建篇不撞车，比纯随机好排查） */
export function uid(): string {
  seq = (seq + 1) % 1296
  return Date.now().toString(36) + seq.toString(36).padStart(2, '0')
}

/** 本地日期 `YYYY-MM-DD`（**不用 `toISOString`**：那是 UTC，东八区晚 8 点后会差一天） */
export function today(d: Date = new Date()): string {
  const p = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`
}

/** 空病例（等价于向导原版 `blankCase()`，去掉四个废弃字段） */
export function blankCase(): CaseDoc {
  const t = now()
  return {
    schemaVersion: SCHEMA_VERSION,
    id: uid(),
    created: t,
    updated: t,
    meta: { name: '', gender: '女', age: '', occupation: '', date: today(), visit: 1, doctor: '' },
    chief: { text: '', region: '', side: '', duration: '' },
    history: { onset: '', triggers: [], worse: '', better: '', prior: '' },
    trace: { from: '', along: '', to: '', qualities: [], other: '' },
    exam: { findings: [], compare: '', general: '', tongue: '', pulse: '', contra: [], contraAdjust: '' },
    diff: { primary: '', secondary: [], relation: '', layer: '经脉', natures: [], mechanism: '' },
    dx: { tcm: '', west: '' },
    tx: { principle: '', rules: [] },
    rx: { points: [], combos: [] },
    op: {
      position: '仰卧位',
      techniques: [],
      retention: 20,
      rounds: 2,
      moxa: '无',
      moxaDose: '',
      moxaFeel: [],
      others: [],
      otherNote: '',
      incident: '无',
    },
    out: { before: 0, after: 0, examChange: '' },
    plan: { freq: '隔日1次', course: '10次/疗程', advice: [], adviceNote: '', nextFocus: '' },
    photos: [],
  }
}

/* ---------------------------------------------------------------- 清洗 */

type Obj = Record<string, unknown>
const isObj = (v: unknown): v is Obj => !!v && typeof v === 'object' && !Array.isArray(v)
const obj = (v: unknown): Obj => (isObj(v) ? v : {})

const str = (v: unknown): string => {
  if (typeof v === 'string') return v
  // 数字型文本字段（age / visit 曾以 number 落盘）归一为字符串
  if (typeof v === 'number' && Number.isFinite(v)) return String(v)
  return ''
}
const strArr = (v: unknown): string[] =>
  Array.isArray(v) ? v.filter((x) => typeof x === 'string' || typeof x === 'number').map(String) : []

/**
 * 附图条目白名单：只收笔记包内的 `index_files/…`，且不许出现 `..`。
 *
 * `case.json` 是用户可达文件（外部编辑器 / zip 导入 / 旧版本程序都能写），
 * 若把 `../../x.png` 或 `wiznote://…` 原样放过，前者会让渲染层读到库外文件、
 * 后者会把宿主协议写进正文（`note.md` 侧一律拒绝）。读入即丢，不做修补。
 */
const photoEntry = (v: unknown): string => {
  const e = str(v).trim()
  return e.startsWith('index_files/') && !e.includes('..') ? e : ''
}

const num = (v: unknown, dflt: number): number => {
  const n = typeof v === 'number' ? v : Number(v)
  return Number.isFinite(n) ? n : dflt
}

const int = (v: unknown, dflt: number, min: number, max: number): number =>
  Math.min(max, Math.max(min, Math.trunc(num(v, dflt))))
/**
 * 读入清洗：任意 JSON → 合法 `CaseDoc`。
 *
 * - 白名单取字段（未知/废弃字段直接丢弃，见文件头「废弃字段」）
 * - 缺失字段补 `blankCase()` 默认值；类型错误按默认值走，**不抛**
 * - `retention` 夹在 0–180，`rounds` 夹在 0–20，`visit` 至少 1
 * - `schemaVersion` 一律重写为 `SCHEMA_VERSION`（结构只有一个版本，读到更大的值说明
 *   是别的程序写的 —— 字段对不上时白名单会兜住，不丢用户可见文本）
 * - `id / created` 缺失则新生成（外部手工建的文件没有这两项）
 */
export function normalizeCase(raw: unknown): CaseDoc {
  const base = blankCase()
  const r = obj(raw)

  const meta = obj(r.meta)
  const chief = obj(r.chief)
  const history = obj(r.history)
  const trace = obj(r.trace)
  const exam = obj(r.exam)
  const diff = obj(r.diff)
  const dx = obj(r.dx)
  const tx = obj(r.tx)
  const rx = obj(r.rx)
  const op = obj(r.op)
  const out = obj(r.out)
  const plan = obj(r.plan)

  const findings = Array.isArray(exam.findings) ? exam.findings : []
  const points = Array.isArray(rx.points) ? rx.points : []
  const photos = Array.isArray(r.photos) ? r.photos : []

  return {
    schemaVersion: SCHEMA_VERSION,
    id: str(r.id) || base.id,
    created: num(r.created, base.created),
    updated: num(r.updated, base.updated),
    meta: {
      name: str(meta.name),
      gender: str(meta.gender) || base.meta.gender,
      age: str(meta.age),
      occupation: str(meta.occupation),
      date: str(meta.date) || base.meta.date,
      visit: int(meta.visit, 1, 1, 999),
      doctor: str(meta.doctor),
    },
    chief: {
      text: str(chief.text),
      region: str(chief.region),
      side: str(chief.side),
      duration: str(chief.duration),
    },
    history: {
      onset: str(history.onset),
      triggers: strArr(history.triggers),
      worse: str(history.worse),
      better: str(history.better),
      prior: str(history.prior),
    },
    trace: {
      from: str(trace.from),
      along: str(trace.along),
      to: str(trace.to),
      qualities: strArr(trace.qualities),
      other: str(trace.other),
    },
    exam: {
      findings: findings.filter(isObj).map((f) => ({
        point: str(f.point),
        mer: str(f.mer) || 'EX',
        types: strArr(f.types),
        note: str(f.note),
      })),
      compare: str(exam.compare),
      general: str(exam.general),
      tongue: str(exam.tongue),
      pulse: str(exam.pulse),
      contra: strArr(exam.contra),
      contraAdjust: str(exam.contraAdjust),
    },
    diff: {
      primary: str(diff.primary),
      secondary: strArr(diff.secondary),
      relation: str(diff.relation),
      layer: str(diff.layer) || base.diff.layer,
      natures: strArr(diff.natures),
      mechanism: str(diff.mechanism),
    },
    dx: { tcm: str(dx.tcm), west: str(dx.west) },
    tx: { principle: str(tx.principle), rules: strArr(tx.rules) },
    rx: {
      points: points.filter(isObj).map((p) => ({
        name: str(p.name),
        code: str(p.code),
        mer: str(p.mer) || 'EX',
        role: str(p.role) || '配穴',
        rationale: str(p.rationale),
      })),
      combos: strArr(rx.combos),
    },
    op: {
      position: str(op.position) || base.op.position,
      techniques: strArr(op.techniques),
      retention: int(op.retention, base.op.retention, 0, 180),
      rounds: int(op.rounds, base.op.rounds, 0, 20),
      moxa: str(op.moxa) || base.op.moxa,
      moxaDose: str(op.moxaDose),
      moxaFeel: strArr(op.moxaFeel),
      others: strArr(op.others),
      otherNote: str(op.otherNote),
      incident: str(op.incident),
    },
    out: {
      before: int(out.before, 0, 0, 10),
      after: int(out.after, 0, 0, 10),
      examChange: str(out.examChange),
    },
    plan: {
      freq: str(plan.freq) || base.plan.freq,
      course: str(plan.course) || base.plan.course,
      advice: strArr(plan.advice),
      adviceNote: str(plan.adviceNote),
      nextFocus: str(plan.nextFocus),
    },
    photos: photos
      .filter(isObj)
      .map((p) => ({ entry: photoEntry(p.entry), caption: str(p.caption).slice(0, 80) }))
      .filter((p) => !!p.entry),
  }
}

/** 六步进度（与向导 `stepDone()` 同口径：只判"这步有内容"，不判质量） */
export function stepDone(c: CaseDoc): boolean[] {
  return [
    !!(c.meta.name && c.chief.text && (c.chief.region || c.trace.along)),
    !!(c.exam.findings.length || c.trace.qualities.length),
    !!(c.diff.primary && c.diff.natures.length),
    !!(c.tx.principle && c.rx.points.length),
    !!(c.op.techniques.length && c.op.retention > 0),
    !!(c.out.examChange || c.out.after > 0 || c.out.before > 0),
  ]
}
