// 病例（case.json）的**类型定义、默认值与读入清洗**。
//
// 结构以 `docs/病例页面-复诊对照4.html`（七节病例模板 v4 · 患者信息精简）为准：
//   一 患者信息（含中医四诊） → 二 经络诊察（五法） → 三 辨经 → 四 选经 → 五 选穴配穴
//   → 六 施术方案 → 七 验效复察
//
// ## v4 相对 v3 的字段变化（2027-01-02）
//
// - `history` 新增 `nature[]`（主症性质）、`accompany`（伴随症状）、`allergy[]`（过敏史 chips）、
//   `allergyNote`（具体过敏原）、`habits`（嗜好）；`meds`（用药史）保留为**遗留字段**：
//   v4 表单不再渲染（用药风险改由安全筛查「出血性疾病/服用抗凝药」覆盖），但旧数据照常读写不丢。
// - `exam.tongue`（字符串）拆为 `tongueColor[] / tongueCoat[] / tongueNote`；
//   `exam.pulse`（字符串）改为枚举数组 `pulse[]` + `pulseNote`（兼脉）。
// - `exam` 新增 `spirit / face / body / hearing / inquiry`（望闻问诊）。
// - `exam.compare` 降为**遗留字段**：v4 已删「左右对比」格，旧数据照常读写不丢、不渲染。
// - `OPT.contra` 换成 v4 十项（旧值读入时按别名表归并，见 `CONTRA_ALIAS`）。
// - `sel_detail` 的「太阴+太阳」三条简称换成四组全称（读入时按别名归并）。
//
// ## 为什么读入必须清洗
//
// `case.json` 是**用户可达的文件**（在笔记目录里，能被外部编辑器改、能被 zip 导入、
// 能被旧版本程序写过）。所以 `normalizeCase()` 是**唯一入口**：白名单取字段、类型强纠、
// 补默认值、把 `schemaVersion` 归一。丢进去的脏数据不许「带病」进 UI ——
// 否则一个 `null` 就能让表单白屏，而错误现场早已不在。
//
// ## 旧版（六步 / 13 节 / v3）数据的迁移
//
// 旧 `case.json` 里仍有 `trace / tx / plan`、`diff.natures`、`exam.findings` 旧形状等。
// 读入时做**只读迁移**（不丢文本）：
//   - `history.worse/better/triggers` → 合并进 `history.factors` / `history.onset`
//   - `exam.general`（寒热 / 汗 / 食欲 / 二便 / 睡眠 / 情志）→ 并入 `history.onset`（「起病经过」已与「全身简况」合成一格）
//   - `diff.mechanism`（病机一句话）→ 并入 `dx.tcm`（辨经结论只留「中医诊断」）；`dx.west`（西医参考诊断）废弃
//   - `plan.*` → `out.freq/course/advice/adviceNote/nextFocus`
//   - `tx.principle` / `sel.principle` / `sel.goal` 废弃（「治法与目标」已删）
//   - `diff.natures` → `diff.prop`；字符串 `diff.layer` → 数组
//   - 旧 `exam.findings`（point/types/note）→ 五法 finding（按反应类型猜手法）
//   - 旧 `exam.tongue` / `exam.pulse`（字符串）→ 按词表归并进新数组，归并不进的落补充字段
//   - 旧 `exam.contra` 十项旧词 → 按 `CONTRA_ALIAS` 归并为 v4 词表
// 新字段优先；旧字段只做兜底，写回时自然只剩新结构（白名单清洗）。
//
// 零 Vue / 零 Tauri 依赖 ⇒ `node --test` 可直接 import。

/** `case.json` 的结构版本。**加字段不必升**；删/改语义按模板升级口径归一（读入兼容旧值）。 */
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
  /** 主诉（主症 + 部位或脏腑 + 时间） */
  text: string
}

export interface CaseHistory {
  /** 起病情况（时间 / 缓急 / 诱因；旧「寒热汗食欲二便睡眠情志」全身简况并入此格） */
  onset: string
  /** 已诊治经过：本次之前做过的治疗记录 */
  prior: string
  /** 加重 / 缓解因素 */
  factors: string
  /** 主症性质（胀痛 / 刺痛 / 酸痛…，v4 chips） */
  nature: string[]
  /** 伴随症状 */
  accompany: string
  /** 既往史 */
  past: string
  /** 用药史（遗留字段：v4 表单不再渲染，旧数据照常读写） */
  meds: string
  /** 过敏史 chips（否认过敏 / 药物过敏 / 食物过敏 / 胶布·金属过敏） */
  allergy: string[]
  /** 具体过敏原 */
  allergyNote: string
  /** 嗜好（吸烟 / 饮酒 / 熬夜…） */
  habits: string
  /** 月经 / 婚育史 */
  menses: string
}

/** 穴位选中行（五法卡里勾选的穴位及其指下/反应） */
export interface CasePointSel {
  name: string
  sign: string
}

/** 五法卡的待录状态（经脉 + 已选穴位） */
export interface CaseExamPick {
  mer: string
  sel: CasePointSel[]
}

/** 察经阳性反应的一行（五法之一） */
export interface CaseFinding {
  /** 切 / 循推 / 审 / 扪 / 按 */
  act: string
  /** 经脉 id；切（脉动点）不选经脉，为空 */
  mer: string
  /** 左 / 右 / 双侧 */
  side: string
  /** 该法下勾选的特征标签（扁平集合，按手法语义分组） */
  tags: string[]
  note: string
  /** 该法勾选的穴位及指下/反应 */
  points: CasePointSel[]
  /** 是否与本次主症相关（辨经时重点对接） */
  linked: boolean
}

export interface CaseExam {
  findings: CaseFinding[]
  /** 左右对比 / 对称性（遗留字段：v4 已删此格，旧数据照常读写不渲染） */
  compare: string
  /** 望诊 · 神（有神 / 少神 / 呆滞） */
  spirit: string
  /** 望诊 · 面色 */
  face: string
  /** 望诊 · 形体 */
  body: string
  /** 舌质（v4 词表 12 项；旧 `tongue` 字符串读入时归并） */
  tongueColor: string[]
  /** 舌苔（v4 词表 6 项） */
  tongueCoat: string[]
  /** 舌象补充（舌下络脉 / 歪斜 / 芒刺等点选不到的内容） */
  tongueNote: string
  /** 闻诊（语音 / 气味） */
  hearing: string
  /** 问诊（寒热 / 汗 / 食欲 / 二便 / 睡眠 / 情志） */
  inquiry: string
  /** 脉象（v4 词表 10 项；旧 `pulse` 字符串读入时归并） */
  pulse: string[]
  /** 兼脉 / 脉象补充 */
  pulseNote: string
  /** 禁忌与风险筛查（v4 十项；非空即打 ⚠） */
  contra: string[]
  /** 因此作出的调整 */
  contraAdjust: string
  /** 五法卡的待录状态：审 / 循推 / 扪 / 按（切不选经） */
  pick: Record<string, CaseExamPick>
}

/** 对接与旁证的一行：症候 ↔ 异常经脉 ↔ 旁证 */
export interface CaseDiffMapRow {
  sym: string
  mer: string
  proof: string
}

export interface CaseDiff {
  /** 症候结构（一句话） */
  struct: string
  /** 病位 */
  site: string[]
  /** 病性 */
  prop: string[]
  /** 病程 */
  course: string[]
  /** 兼症（与主症同因并列 / 先后因果） */
  other: string
  /** 宿疾 / 并存无关症候 */
  chronic: string
  /** 异常经脉 */
  abn: string[]
  /** 判定 */
  judge: string[]
  /** 对接方向 */
  dir: string[]
  /** 对接结果 */
  result: string
  /** 病变经脉（主病经，单选） */
  primary: string
  /** 受累经脉 */
  secondary: string[]
  /** 经间关系 */
  relation: string
  /** 病变层次 */
  layer: string[]
  /** 其余异常经性质 */
  otherWhy: string[]
  /** 对接总表 */
  map: CaseDiffMapRow[]
}

export interface CaseSel {
  /** 选经依据 */
  basis: string[]
  /** 选经方法（路数，单选） */
  method: string
  /** 选经细则 */
  detail: string[]
  /** 选经条件核对 */
  condition: string
  /** 主经（单选） */
  main: string
  /** 辅经 */
  aux: string[]
  /** 左右 */
  side: string
  /** 选经理由 */
  why: string
}

export interface CaseDx {
  /** 中医诊断（辨经结论；原「病机一句话」已并入此格，西医参考诊断已删） */
  tcm: string
}

/** 处方一行 */
export interface CaseRxPoint {
  name: string
  /** 主穴 / 配穴 / 反应点 */
  role: string
  /** 双 / 左 / 右 / 患侧 / 健侧 */
  side: string
  /** 逐穴刺法（六 · 施术方案）：空串 = 同上方通用手法（毫针） */
  method: string
  /** 逐穴操作 / 剂量（如：点刺 3～5 点；针后温针灸 2 壮） */
  note: string
}

export interface CaseRx {
  points: CaseRxPoint[]
  /** 方义（整方） */
  rationale: string
  /** 配穴法 */
  combos: string[]
  /** 穴类 */
  classes: string[]
}

export interface CaseOp {
  position: string
  /** 补泻手法（一句话） */
  technique: string
  /** 手法（多选） */
  techniques: string[]
  /** 留针（分钟）；空串 = 未填 */
  retention: number | ''
  /** 行针（次）；空串 = 未填 */
  rounds: number | ''
  moxa: string
  /** 灸量 / 部位 */
  moxaDose: string
  /** 其他疗法 */
  others: string[]
  /** 参数 / 操作说明 */
  otherNote: string
  /** 异常情况与处理 */
  incident: string
}

export interface CaseOut {
  /** VAS 针前 / 针后 */
  before: number
  after: number
  /** 评分指标 */
  metric: string
  /** 发作频率 / 伴随症状变化 */
  frequency: string
  /** 综合疗效（单选） */
  response: string
  /** 经络复察变化 */
  examChange: string
  /** 频次 */
  freq: string
  /** 疗程 */
  course: string
  /** 医嘱 */
  advice: string[]
  /** 医嘱补充 */
  adviceNote: string
  /** 下次复诊察经重点 */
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
  exam: CaseExam
  diff: CaseDiff
  sel: CaseSel
  dx: CaseDx
  rx: CaseRx
  op: CaseOp
  out: CaseOut
  /** 附图（附录，不属于七节结构，见 `CasePhoto`） */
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

/** 空病例（等价于模板 `blank()`，另加 id / 时间戳 / photos） */
export function blankCase(): CaseDoc {
  const t = now()
  const blankPick = (): CaseExamPick => ({ mer: '', sel: [] })
  return {
    schemaVersion: SCHEMA_VERSION,
    id: uid(),
    created: t,
    updated: t,
    meta: { name: '', gender: '女', age: '', occupation: '', date: today(), visit: 1, doctor: '' },
    chief: { text: '' },
    history: {
      onset: '',
      prior: '',
      factors: '',
      nature: [],
      accompany: '',
      past: '',
      meds: '',
      allergy: [],
      allergyNote: '',
      habits: '',
      menses: '',
    },
    exam: {
      findings: [],
      compare: '',
      spirit: '',
      face: '',
      body: '',
      tongueColor: [],
      tongueCoat: [],
      tongueNote: '',
      hearing: '',
      inquiry: '',
      pulse: [],
      pulseNote: '',
      contra: [],
      contraAdjust: '',
      pick: { 审: blankPick(), 循推: blankPick(), 扪: blankPick(), 按: blankPick() },
    },
    diff: {
      struct: '',
      site: [],
      prop: [],
      course: [],
      other: '',
      chronic: '',
      abn: [],
      judge: [],
      dir: [],
      result: '',
      primary: '',
      secondary: [],
      relation: '',
      layer: [],
      otherWhy: [],
      map: [],
    },
    sel: {
      basis: [],
      method: '',
      detail: [],
      condition: '',
      main: '',
      aux: [],
      side: '',
      why: '',
    },
    dx: { tcm: '' },
    rx: { points: [], rationale: '', combos: [], classes: [] },
    op: {
      position: '',
      technique: '',
      techniques: [],
      retention: 20,
      rounds: 1,
      moxa: '',
      moxaDose: '',
      others: [],
      otherNote: '',
      incident: '',
    },
    out: {
      before: 0,
      after: 0,
      metric: '',
      frequency: '',
      response: '',
      examChange: '',
      freq: '',
      course: '',
      advice: [],
      adviceNote: '',
      nextFocus: '',
    },
    photos: [],
  }
}

/* ---------------------------------------------------------------- 清洗 */

// v4 词表（options.ts 的 OPT）用于旧字符串归并。options 对 types 只有 `import type`
// （运行时擦除），这里反向引值不构成运行时循环。
import { OPT } from './options.ts'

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
/** 新模型里有些字段从「字符串」改成「数组」（diff.layer）：两种都收 */
const strList = (v: unknown): string[] => {
  if (Array.isArray(v)) return strArr(v)
  const s = str(v)
  return s ? [s] : []
}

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

/** 可留空的数字（留针 / 行针）：空串 / null → ''，数字按范围夹取 */
const blankableInt = (v: unknown, min: number, max: number): number | '' => {
  if (v === '' || v == null) return ''
  const n = typeof v === 'number' ? v : Number(v)
  if (!Number.isFinite(n)) return ''
  return Math.min(max, Math.max(min, Math.trunc(n)))
}

/* ---- v3 → v4 迁移：舌象 / 脉象字符串归并、禁忌与选经细则别名 ---- */

/**
 * 旧 `exam.tongue`（自由字符串，如「舌边尖红，苔薄黄」）→ 按词表归并：
 * 命中舌质/舌苔词表的进对应数组（剥掉「舌/苔」后缀再试一次，接住旧快录组的
 * 「淡红舌 / 薄白苔」写法），归并不进的落 `tongueNote`，**一字不丢**。
 */
function migrateTongue(raw: string): { color: string[]; coat: string[]; note: string } {
  const color: string[] = []
  const coat: string[] = []
  const rest: string[] = []
  for (const term of splitTermsLegacy(raw)) {
    const bare = term.replace(/[舌苔]$/u, '')
    if (OPT.tongue_color.includes(term) || OPT.tongue_color.includes(bare)) {
      const v = OPT.tongue_color.includes(term) ? term : bare
      if (!color.includes(v)) color.push(v)
    } else if (OPT.tongue_coat.includes(term) || OPT.tongue_coat.includes(bare)) {
      const v = OPT.tongue_coat.includes(term) ? term : bare
      if (!coat.includes(v)) coat.push(v)
    } else {
      rest.push(term)
    }
  }
  return { color, coat, note: rest.join('，') }
}

/** 旧 `exam.pulse`（自由字符串）→ 枚举数组 + 兼脉补充：剥「脉」前缀命中十项的进数组，其余进 `pulseNote` */
function migratePulse(raw: string): { pulse: string[]; note: string } {
  const pulse: string[] = []
  const rest: string[] = []
  for (const term of splitTermsLegacy(raw)) {
    const bare = term.replace(/^脉/u, '')
    if (OPT.pulse.includes(bare)) {
      if (!pulse.includes(bare)) pulse.push(bare)
    } else {
      rest.push(term)
    }
  }
  return { pulse, note: rest.join('，') }
}

/** 迁移专用拆词：与模板 splitTerms 同口径（中英文标点与空白都算分隔） */
function splitTermsLegacy(v: string): string[] {
  return String(v == null ? '' : v)
    .split(/[,，、;；/\s]+/)
    .filter(Boolean)
}

/** 旧禁忌十项 → v4 十项的别名归并；归并不进的由调用方并入处理意见（不丢提示） */
const CONTRA_ALIAS: Record<string, string> = {
  妊娠: '妊娠/备孕',
  出血倾向: '出血性疾病/服用抗凝药',
  抗凝用药: '出血性疾病/服用抗凝药',
  晕针史: '晕针/晕血史',
  '心脏起搏器(禁电针)': '心脏起搏器/金属植入',
  金属植入: '心脏起搏器/金属植入',
  皮肤破损感染: '局部皮肤感染/破溃',
}

/** 旧「开阖枢相配」三条简称 → v4 四组全称 */
const SEL_DETAIL_ALIAS: Record<string, string> = {
  '太阴+太阳': '手太阴+足太阳（开·宣散透达）',
  '少阴+少阳': '手少阴+足少阳（枢·君相安位）',
  '厥阴+阳明': '手厥阴+足阳明（阖·理气降逆）',
}

/** 旧版察经阳性反应 → 五法 finding（按反应类型猜手法，保住原文） */
function legacyFinding(f: Obj): CaseFinding {  const types = strArr(f.types)
  const act = types.some((t) => /温度|凉|热/.test(t))
    ? '扪'
    : types.some((t) => /色泽|血络/.test(t))
      ? '审'
      : types.some((t) => /结节|条索|凹陷|结块|松软/.test(t))
        ? '循推'
        : '按'
  const point = str(f.point).trim()
  return {
    act,
    mer: str(f.mer) || 'EX',
    side: '',
    tags: types,
    note: str(f.note),
    points: point ? [{ name: point, sign: '' }] : [],
    linked: false,
  }
}

function normalizeFinding(raw: unknown): CaseFinding | null {
  if (!isObj(raw)) return null
  // 新形状：有 act 字段
  if (typeof raw.act === 'string' && raw.act) {
    const pts = Array.isArray(raw.points)
      ? raw.points.filter(isObj).map((p) => ({ name: str(p.name), sign: str(p.sign) })).filter((p) => p.name)
      : []
    return {
      act: raw.act,
      mer: str(raw.mer),
      side: str(raw.side),
      tags: strArr(raw.tags),
      note: str(raw.note),
      points: pts,
      linked: raw.linked === true,
    }
  }
  // 旧形状：point / types / note
  return legacyFinding(raw)
}

function normalizePick(raw: unknown): CaseExamPick {
  const o = obj(raw)
  const sel = Array.isArray(o.sel)
    ? o.sel.filter(isObj).map((p) => ({ name: str(p.name), sign: str(p.sign) })).filter((p) => p.name)
    : []
  return { mer: str(o.mer), sel }
}

/**
 * 读入清洗：任意 JSON → 合法 `CaseDoc`。
 *
 * - 白名单取字段（未知/废弃字段直接丢弃）
 * - 缺失字段补 `blankCase()` 默认值；类型错误按默认值走，**不抛**
 * - 旧版六步结构的文本字段按文件头说明迁移进新字段
 * - `retention / rounds` 夹在 0–180 / 0–20（可留空）；`visit` 至少 1；VAS 夹 0–10
 * - `schemaVersion` 一律重写为 `SCHEMA_VERSION`
 */
export function normalizeCase(raw: unknown): CaseDoc {
  const base = blankCase()
  const r = obj(raw)

  const meta = obj(r.meta)
  const chief = obj(r.chief)
  const history = obj(r.history)
  const exam = obj(r.exam)
  const diff = obj(r.diff)
  const sel = obj(r.sel)
  const dx = obj(r.dx)
  const rx = obj(r.rx)
  const op = obj(r.op)
  const out = obj(r.out)
  const oldPlan = obj(r.plan)

  const findings = Array.isArray(exam.findings)
    ? exam.findings.map(normalizeFinding).filter((f): f is CaseFinding => !!f)
    : []
  const rawPoints = Array.isArray(rx.points) ? rx.points : []
  const photos = Array.isArray(r.photos) ? r.photos : []

  /* ---- 旧字段迁移（仅在新字段为空时兜底，绝不覆盖新值） ---- */
  // 旧 history：triggers → 追加进 onset；worse/better → factors
  // 旧 exam.general（寒热 / 汗 / 食欲 / 二便 / 睡眠 / 情志）→ 并入 onset（两格合一后旧数据不丢）
  const oldGeneral = str(exam.general)
  let onset = str(history.onset)
  if (oldGeneral && !onset.includes(oldGeneral)) {
    onset = [onset, oldGeneral].filter(Boolean).join('\n')
  }
  const oldTriggers = strArr(history.triggers)
  if (oldTriggers.length && !onset.includes(oldTriggers[0])) {
    onset = [onset, `诱因：${oldTriggers.join('、')}`].filter(Boolean).join('；')
  }
  let factors = str(history.factors)
  if (!factors) {
    const worse = str(history.worse)
    const better = str(history.better)
    factors = [worse ? `加重：${worse}` : '', better ? `缓解：${better}` : ''].filter(Boolean).join('；')
  }
  // 旧 diff：natures → prop；layer 字符串 → 数组
  let prop = strArr(diff.prop)
  if (!prop.length) prop = strArr(diff.natures)
  const layer = strList(diff.layer)
  // 旧 plan → out
  const plan = obj(oldPlan)
  // 旧 diff.mechanism（病机一句话）→ 并入 dx.tcm（辨经结论只留中医诊断，两格合一后旧数据不丢）
  const oldMechanism = str(diff.mechanism)
  let tcm = str(dx.tcm)
  if (oldMechanism && !tcm.includes(oldMechanism)) {
    tcm = [tcm, oldMechanism].filter(Boolean).join('；')
  }

  const oldPers = rawPoints.filter(isObj).map((p) => ({
    name: str(p.name),
    role: str(p.role) || '配穴',
    side: str(p.side) || '双',
    method: str(p.method),
    note: str(p.note),
    rationale: str(p.rationale),
  }))
  const points: CaseRxPoint[] = oldPers
    .filter((p) => p.name)
    .map(({ name, role, side, method, note }) => ({ name, role, side, method, note }))
  const oldRationale = oldPers.map((p) => p.rationale).filter(Boolean).join('；')

  const layerPick = (key: string): CaseExamPick =>
    key === '切' ? { mer: '', sel: [] } : normalizePick(obj(exam.pick)[key])

  /* ---- v3 → v4：舌象 / 脉象字符串归并、禁忌与选经细则别名（新字段优先，旧值只兜底） ---- */
  const legacyTongue = migrateTongue(str(exam.tongue))
  const tongueColor = strArr(exam.tongueColor).length ? strArr(exam.tongueColor) : legacyTongue.color
  const tongueCoat = strArr(exam.tongueCoat).length ? strArr(exam.tongueCoat) : legacyTongue.coat
  const tongueNote = str(exam.tongueNote) || legacyTongue.note
  const legacyPulse = migratePulse(str(exam.pulse))
  const pulse = strArr(exam.pulse).length ? strArr(exam.pulse) : legacyPulse.pulse
  const pulseNote = str(exam.pulseNote) || legacyPulse.note
  const contraRaw = strArr(exam.contra)
  const contra: string[] = []
  const contraLost: string[] = []
  for (const c of contraRaw) {
    const mapped = CONTRA_ALIAS[c] ?? (OPT.contra.includes(c) ? c : '')
    if (mapped) {
      if (!contra.includes(mapped)) contra.push(mapped)
    } else {
      contraLost.push(c)
    }
  }
  let contraAdjust = str(exam.contraAdjust)
  if (contraLost.length) {
    // 归并不进的旧筛查项（过饥过劳醉酒 / 末梢感觉减退 / 重要脏器/大血管部位）→ 并入处理意见，提示不丢
    const tag = `既往筛查：${contraLost.join('、')}`
    if (!contraAdjust.includes(tag)) contraAdjust = [contraAdjust, tag].filter(Boolean).join('；')
  }
  const detail = strArr(sel.detail).map((d) => SEL_DETAIL_ALIAS[d] ?? d)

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
    chief: { text: str(chief.text) },
    history: {
      onset,
      prior: str(history.prior),
      factors,
      nature: strArr(history.nature),
      accompany: str(history.accompany),
      past: str(history.past),
      meds: str(history.meds),
      allergy: strArr(history.allergy),
      allergyNote: str(history.allergyNote),
      habits: str(history.habits),
      menses: str(history.menses),
    },
    exam: {
      findings,
      compare: str(exam.compare),
      spirit: str(exam.spirit),
      face: str(exam.face),
      body: str(exam.body),
      tongueColor,
      tongueCoat,
      tongueNote,
      hearing: str(exam.hearing),
      inquiry: str(exam.inquiry),
      pulse,
      pulseNote,
      contra,
      contraAdjust,
      pick: {
        审: layerPick('审'),
        循推: layerPick('循推'),
        扪: layerPick('扪'),
        按: layerPick('按'),
      },
    },
    diff: {
      struct: str(diff.struct),
      site: strArr(diff.site),
      prop,
      course: strArr(diff.course),
      other: str(diff.other),
      chronic: str(diff.chronic),
      abn: strArr(diff.abn),
      judge: strArr(diff.judge),
      dir: strArr(diff.dir),
      result: str(diff.result),
      primary: str(diff.primary),
      secondary: strArr(diff.secondary),
      relation: str(diff.relation),
      layer,
      otherWhy: strArr(diff.otherWhy),
      map: Array.isArray(diff.map)
        ? diff.map.filter(isObj).map((m) => ({ sym: str(m.sym), mer: str(m.mer), proof: str(m.proof) }))
        : [],
    },
    sel: {
      basis: strArr(sel.basis),
      method: str(sel.method),
      detail,
      condition: str(sel.condition),
      main: str(sel.main),
      aux: strArr(sel.aux),
      side: str(sel.side),
      why: str(sel.why),
    },
    dx: { tcm },
    rx: {
      points,
      rationale: str(rx.rationale) || oldRationale,
      combos: strArr(rx.combos),
      classes: strArr(rx.classes),
    },
    op: {
      position: str(op.position),
      technique: str(op.technique),
      techniques: strArr(op.techniques),
      retention: blankableInt(op.retention, 0, 180),
      rounds: blankableInt(op.rounds, 0, 20),
      moxa: str(op.moxa),
      moxaDose: str(op.moxaDose),
      others: strArr(op.others),
      otherNote: str(op.otherNote),
      incident: str(op.incident),
    },
    out: {
      before: int(out.before, 0, 0, 10),
      after: int(out.after, 0, 0, 10),
      metric: str(out.metric),
      frequency: str(out.frequency),
      response: str(out.response),
      examChange: str(out.examChange),
      freq: str(out.freq) || str(plan.freq),
      course: str(out.course) || str(plan.course),
      advice: strArr(out.advice).length ? strArr(out.advice) : strArr(plan.advice),
      adviceNote: str(out.adviceNote) || str(plan.adviceNote),
      nextFocus: str(out.nextFocus) || str(plan.nextFocus),
    },
    photos: photos
      .filter(isObj)
      .map((p) => ({ entry: photoEntry(p.entry), caption: str(p.caption).slice(0, 80) }))
      .filter((p) => !!p.entry),
  }
}
