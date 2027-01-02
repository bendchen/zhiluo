// 病例 → 文本：七节结构（患者信息 / 经络诊察 / 辨经 / 选经 / 选穴配穴 / 施术方案 / 验效复察）
// + 三种输出（纯文本 / Markdown / 空白模板）。
//
// ## 三个输出各有各的读者（不要合并）
//
// | 输出 | 读者 | 空字段 | 用途 |
// |---|---|---|---|
// | `caseText()` | 人眼 / Word / 外部病历系统 | **保留 `＿＿＿＿` 占位** | 粘贴出去能直接手写补齐 |
// | `caseMarkdown()` | 知络阅读器 + FTS | **省略**（且整节无内容则整节省略） | 写进 `note.md`；它是**可再生产物**，不是空白表格 |
// | `tplText()` | 打印/粘贴的空白模板 | 全是占位 | 教学与手写记录 |
//
// `note.md` 必须用 `caseMarkdown`：正文要进 FTS5，`＿＿＿＿` 会变成摘要里的噪声，
// 而且「合谷/太冲」这类 2 字词本来就退化到 LIKE 全表扫（`search.rs:123-128`），
// 摘要里露出占位符只会更糟。空字段省略后，`note.md` 里只剩真实记录过的内容。
//
// 零 Vue / 零 Tauri 依赖 ⇒ `node --test` 可直接 import。

import { QUALITIES, mName, mShort } from './data.ts'
import type { TemplateSection } from './data.ts'
import { CASE_SECTIONS, MER_IDS, OPT, pointCodeOf, pointMerOf } from './options.ts'
import { imageSnippet } from '../noteimage.ts'
import { blankCase } from './types.ts'
import type { CaseDoc, CasePhoto } from './types.ts'

/** 一节医案：`k` 是节序（1–7），`no` 是中文序号 */
export interface CaseSection {
  k: number
  no: string
  t: string
  lines: [string, string][]
  /** 这两节的内容是**列表**而不是键值对，正文里以 `◈` 起行 */
  custom?: 'findings' | 'rx'
  /** 禁忌项非空 ⇒ 纯文本/预览里标红 */
  warn?: boolean
}

/** 症状性质补上病性：`胀痛` → `胀痛（气滞）`；不在表里原样返回（旧版导出兼容） */
export function qualityText(q: string): string {
  const f = QUALITIES.find((x) => x[0] === q)
  return f ? `${f[0]}（${f[1]}）` : q
}

/**
 * 按词表顺序归一多选数组：同一组选中项，无论点选先后，输出顺序恒定（词表外的值按原顺序附后）。
 * 正文（caseText / caseMarkdown / 预览）统一走它 —— 否则「舌质」顿号序会随点选顺序漂移，
 * 相同语义的医案正文不一致、diff 噪声大、检索比对也不稳定。
 */
export function canonOrder(arr: string[] | undefined, vocab: readonly string[]): string[] {
  if (!arr || !arr.length) return []
  const rank = new Map(vocab.map((v, i) => [v, i]))
  const known: string[] = []
  const unknown: string[] = []
  for (const v of arr) {
    if (rank.has(v)) known.push(v)
    else unknown.push(v)
  }
  known.sort((a, b) => rank.get(a)! - rank.get(b)!)
  return [...known, ...unknown]
}

const arrText = (a: string[] | undefined, vocab?: readonly string[]) => {
  const list = vocab ? canonOrder(a, vocab) : a
  return list && list.length ? list.join('、') : ''
}
const mersText = (ids: string[] | undefined) =>
  ids && ids.length ? canonOrder(ids, MER_IDS).filter(Boolean).map(mName).join('、') : ''

/** 对接总表 → 一行文本（症候 → 经脉（旁证）；…） */
function mapText(c: CaseDoc): string {
  return c.diff.map
    .filter((r) => r.sym || r.mer || r.proof)
    .map((r) => {
      const left = r.sym || '—'
      const right = r.mer ? mName(r.mer) : '—'
      return `${left} → ${right}${r.proof ? `（${r.proof}）` : ''}`
    })
    .join('；')
}

/** 察经阳性反应的一条文本（无前导空格） */
export function findingText(c: CaseDoc, i: number): string {
  const f = c.exam.findings[i]
  const head = [
    f.act,
    f.mer ? `（${mName(f.mer)}）` : '',
    f.side ? ` · ${f.side}` : '',
    f.linked ? ' · 主症相关' : '',
  ].join('')
  const pts = (f.points || []).map((p) => `${p.name}${p.sign ? `·${p.sign}` : ''}`).join('、')
  const tail = [f.tags.join('、'), pts, f.note].filter(Boolean).join(' · ')
  return `${head}：${tail || '阳性反应'}`
}

/** 察经一节的一行（`  ◈ 循推（手太阴肺经） · 双侧：结节、压痛 · 孔最·结块 · 备注`） */
export function findingLine(c: CaseDoc, i: number): string {
  return `  ◈ ${findingText(c, i)}`
}

/** 处方一行文本（无前导空格） */
export function rxText(c: CaseDoc, i: number): string {
  const p = c.rx.points[i]
  const code = pointCodeOf(p.name)
  const mer = pointMerOf(p.name)
  const codeTxt = code && code !== 'EX' ? ` ${code}` : ''
  const sideTxt = p.side && p.side !== '—' ? `·${p.side}` : ''
  // 逐穴刺法：有方法带方法（有操作说明再跟括号），只有操作说明直接跟 ·说明
  const methodTxt = p.method
    ? `·${p.method}${p.note ? `（${p.note}）` : ''}`
    : p.note
      ? `·${p.note}`
      : ''
  return `${p.name}${codeTxt}（${mShort(mer)}·${p.role}${sideTxt}）${methodTxt}`
}

/** 六 · 施术方案「逐穴刺法」汇总：只列指定了刺法或操作说明的穴（无则空串） */
export function rxMethodText(c: CaseDoc): string {
  return c.rx.points
    .filter((p) => p.method || p.note)
    .map((p) => `${p.name}${p.method ? `·${p.method}` : ''}${p.note ? `（${p.note}）` : ''}`)
    .join('；')
}

/** 处方一节的一行（`  ◈ 率谷 GB8（胆经·主穴·双）`） */
export function rxLine(c: CaseDoc, i: number): string {
  return `  ◈ ${rxText(c, i)}`
}

/**
 * 七节结构（一～七）。**这是唯一的节结构定义**：纯文本、Markdown、预览都从这里出发，
 * 改节序/加字段只改这里。
 */
export function composeSections(c: CaseDoc): CaseSection[] {
  const S: CaseSection[] = []

  S.push({
    k: 1,
    no: '一',
    t: '患者信息',
    warn: c.exam.contra.length > 0,
    lines: [
      ['姓名', c.meta.name],
      ['性别', c.meta.gender],
      ['年龄', c.meta.age ? `${c.meta.age}岁` : ''],
      ['职业/生活状态', c.meta.occupation],
      ['诊次', c.meta.name ? `第${c.meta.visit}诊` : ''],
      ['就诊日期', c.meta.date],
      ['主诉', c.chief.text],
      ['起病情况', c.history.onset],
      ['主症性质', arrText(c.history.nature, OPT.nature)],
      ['加重/缓解因素', c.history.factors],
      ['诊疗经过', c.history.prior],
      ['伴随症状', c.history.accompany],
      ['既往史', c.history.past],
      ['用药史', c.history.meds],
      ['过敏史', [...canonOrder(c.history.allergy, OPT.allergy), c.history.allergyNote].filter(Boolean).join('；')],
      ['嗜好', c.history.habits],
      ['月经/婚育史', c.history.menses],
      ['神', c.exam.spirit],
      ['面色', c.exam.face],
      ['形体', c.exam.body],
      ['舌质', arrText(c.exam.tongueColor, OPT.tongue_color)],
      ['舌苔', arrText(c.exam.tongueCoat, OPT.tongue_coat)],
      ['舌象补充', c.exam.tongueNote],
      ['闻诊', c.exam.hearing],
      ['问诊', c.exam.inquiry],
      ['脉象', arrText(c.exam.pulse, OPT.pulse)],
      ['兼脉/脉象补充', c.exam.pulseNote],
      ['禁忌筛查', c.exam.contra.length ? '⚠ ' + canonOrder(c.exam.contra, OPT.contra).join('、') : '已排查，未见特殊禁忌'],
      ['本诊调整', c.exam.contraAdjust],
    ],
  })

  S.push({
    k: 2,
    no: '二',
    t: '经络诊察',
    custom: 'findings',
    lines: [],
  })

  S.push({
    k: 3,
    no: '三',
    t: '辨经',
    lines: [
      ['症候结构', c.diff.struct],
      ['病位', arrText(c.diff.site, OPT.dx_site)],
      ['病性', arrText(c.diff.prop, OPT.dx_prop)],
      ['病程', arrText(c.diff.course, OPT.dx_course)],
      ['兼症', c.diff.other],
      ['宿疾/并存症候', c.diff.chronic],
      ['异常经脉', mersText(c.diff.abn)],
      ['异常判定', arrText(c.diff.judge, OPT.abn_judge)],
      ['对接方向', arrText(c.diff.dir, OPT.map_dir)],
      ['对接与旁证', mapText(c)],
      ['对接结果', c.diff.result],
      ['病变经脉', c.diff.primary ? mName(c.diff.primary) : ''],
      ['受累经脉', mersText(c.diff.secondary)],
      ['经间关系', c.diff.relation],
      ['病变层次', arrText(c.diff.layer, OPT.layers)],
      ['其余异常经性质', arrText(c.diff.otherWhy, OPT.abn_other)],
      ['中医诊断', c.dx.tcm],
    ],
  })

  S.push({
    k: 4,
    no: '四',
    t: '选经',
    lines: [
      ['选经依据', arrText(c.sel.basis, OPT.sel_basis)],
      ['选经方法', c.sel.method],
      ['选经细则', arrText(c.sel.detail, OPT.sel_detail)],
      ['选经条件核对', c.sel.condition],
      ['主经', c.sel.main ? mName(c.sel.main) : ''],
      ['辅经', mersText(c.sel.aux)],
      ['左右', c.sel.side],
      ['选经理由', c.sel.why],
    ],
  })

  S.push({
    k: 5,
    no: '五',
    t: '选穴配穴',
    custom: 'rx',
    lines: [
      ['配穴法', arrText(c.rx.combos, OPT.combos)],
      ['穴类', arrText(c.rx.classes, OPT.acu_class)],
      ['方义', c.rx.rationale],
    ],
  })

  S.push({
    k: 6,
    no: '六',
    t: '施术方案',
    lines: [
      ['体位', c.op.position],
      ['补泻手法', c.op.technique],
      ['手法', arrText(c.op.techniques, OPT.techniques)],
      ['逐穴刺法', rxMethodText(c)],
      ['留针', c.op.retention === '' ? '' : `${c.op.retention}分钟`],
      ['行针', c.op.rounds === '' ? '' : `${c.op.rounds}次`],
      ['灸法', c.op.moxa],
      ['灸量/部位', c.op.moxaDose],
      ['其他疗法', arrText(c.op.others, OPT.others)],
      ['参数/操作说明', c.op.otherNote],
      ['异常情况与处理', c.op.incident],
    ],
  })

  const delta = c.out.before - c.out.after
  const vasText =
    c.out.before || c.out.after
      ? `针前 ${c.out.before} → 针后 ${c.out.after}（${
          delta > 0 ? `↓${delta}` : delta === 0 ? '持平' : `↑${-delta}`
        }）`
      : ''

  S.push({
    k: 7,
    no: '七',
    t: '验效复察',
    lines: [
      ['评分指标', c.out.metric],
      ['VAS评分', vasText],
      ['发作频率/伴随症状变化', c.out.frequency],
      ['综合疗效', c.out.response],
      ['经络复察变化', c.out.examChange],
      ['频次', c.out.freq],
      ['疗程', c.out.course],
      ['医嘱', [...canonOrder(c.out.advice, OPT.advice), c.out.adviceNote].filter(Boolean).join('；')],
      ['下次复诊察经重点', c.out.nextFocus],
    ],
  })

  return S
}

/* ---------------------------------------------------------------- 纯文本 */

/**
 * 纯文本医案 —— 七节结构，保留 `＿＿＿＿` 占位（医生粘到 Word / 医院病历系统后手写补齐）。
 *
 * **附图不进这里**：纯文本粘不进图，多出一行「附 · 图片」只会让人以为图丢了。
 */
export function caseText(c: CaseDoc): string {
  const S = composeSections(c)
  let out = `针灸医案（经络辨证）\n${'═'.repeat(30)}\n`

  for (const sec of S) {
    out += `\n【${sec.no} · ${sec.t}】\n`
    if (sec.custom === 'findings') {
      out += c.exam.findings.length
        ? c.exam.findings.map((_, i) => findingLine(c, i)).join('\n') + '\n'
        : '  ◈ ＿＿＿＿\n'
    }
    for (const [k, v] of sec.lines) out += `  ${k}：${v || '＿＿＿＿'}\n`
    if (sec.custom === 'rx') {
      out += c.rx.points.length
        ? c.rx.points.map((_, i) => rxLine(c, i)).join('\n') + '\n'
        : '  ◈ ＿＿＿＿\n'
    }
  }

  out += `\n医师签名：${c.meta.doctor || '＿＿＿＿'} · ${c.meta.date}\n`
  return out
}

/* ---------------------------------------------------------------- Markdown */

/** 单行化：正文里的换行会把 Markdown 列表结构打断，一律压成空格 */
const oneLine = (s: string) => s.replace(/\s*\n+\s*/g, ' ').trim()

/** 键值行：`- **姓名**：王秀兰` */
const kv = (k: string, v: string) => `- **${k}**：${oneLine(v)}`

/**
 * 附图 → 正文行（一张图一行 `![图注](index_files/…)`）。
 *
 * 用 `imageSnippet()` 而不是自己拼：图注里可能带 `[` `]`，直接插进 `![]()` 会把
 * Markdown 结构剪断；那套净化与笔记插图同源，不在这里重写一遍。
 * 条目名由后端净化过（无空格/括号），这里只保留相对路径 —— `wiznote://` 是宿主协议，
 * 写进 `note.md` 会被后端按 `MD_HOST_REF` 拒绝。
 */
export function photoLines(photos: CasePhoto[]): string[] {
  return photos.map((p) => imageSnippet(p.entry, p.caption, true))
}

/**
 * Markdown 医案 —— 写进 `note.md` 的规范形态。
 *
 * 与 `caseText()` 的三条差异都是**故意的**：
 * 1. **空字段不输出**（不留 `＿＿＿＿`）：`note.md` 是记录，不是空白表格；
 * 2. **没被填过的节不出现**：「有没有填过」= 与 `blankCase()` 的同一字段逐字比。
 * 3. **唯一的显式例外是「禁忌筛查」**：无禁忌时连默认的「已排查，未见特殊禁忌」也不写 ——
 *    那是一句谁都没做过的断言，检索时还会被当成正文命中。
 */
export function caseMarkdown(c: CaseDoc): string {
  const S = composeSections(c)
  // 结构完全同形，逐节逐行对齐取默认值
  const blank = composeSections(blankCase())
  const blocks: string[] = ['# 针灸医案（经络辨证）', '', '> 经脉者，所以能决死生，处百病，调虚实，不可不通——《灵枢·经脉》']

  S.forEach((sec, i) => {
    const blankLines = new Map(blank[i].lines.map(([k, v]) => [k, v]))
    const lines: string[] = []

    if (sec.custom === 'findings') {
      for (let j = 0; j < c.exam.findings.length; j++) {
        lines.push(`- ◈ ${oneLine(findingText(c, j))}`)
      }
    }

    for (const [k, v] of sec.lines) {
      const text = oneLine(v)
      if (!text) continue
      if (k === '禁忌筛查' && !c.exam.contra.length) continue
      lines.push(kv(k, text))
    }

    if (sec.custom === 'rx') {
      for (let j = 0; j < c.rx.points.length; j++) {
        lines.push(`- ◈ ${rxText(c, j)}`)
      }
    }

    // 列表节（察经 / 处方）只要有一行就算有内容；键值节看是否**有别于空白默认**
    const touched =
      (sec.custom === 'findings' && c.exam.findings.length > 0) ||
      (sec.custom === 'rx' && c.rx.points.length > 0) ||
      sec.lines.some(([k, v]) => {
        const text = oneLine(v)
        return !!text && text !== oneLine(blankLines.get(k) ?? '')
      })
    if (!lines.length || !touched) return

    blocks.push('', `## ${sec.no} · ${sec.t}`, '', ...lines)
  })

  // 附图是**附录**，不进七节结构；无图时整块不出现。
  if (c.photos.length) blocks.push('', '## 附 · 图片', '', ...photoLines(c.photos))

  // 落款：有医师才写「医师签名」，否则退成记录日期 —— `note.md` 里不出现 `＿＿＿＿`
  const doctor = oneLine(c.meta.doctor)
  blocks.push('', '---', '', doctor ? `医师签名：${doctor} · ${c.meta.date}` : `记录日期：${c.meta.date}`)
  return blocks.join('\n') + '\n'
}

/* ---------------------------------------------------------------- 空白模板 */

/**
 * 七节空白模板的「书写要点＋占位行」（教学 / 打印手写 / 贴进 Word 改电子版）。
 *
 * 节名直接取 `CASE_SECTIONS`（键为中文序号 `一`…`七`）—— 与电子表单同源；
 * 占位行里的 `□` 选项抄自 `options.ts` 的 `OPT` / `data.ts` 的 `MOXA` / `POSITIONS` / `FREQ`，
 * 改选项表时记得同步这里（测试会钉节数、节名与关键占位）。
 */
const TPL_BODY: Record<string, { point: string; lines: string[] }> = {
  一: {
    point:
      '基本信息一行；先筛禁忌再下针（阳性项必须记处理意见）；主诉写明主症、部位与时间；现病史按起病 / 性质 / 加重缓解 / 诊疗经过 / 伴随分格短录；既往过敏嗜好婚育归个人史；四诊按望（神色形体）舌（质·苔·补充）闻问脉（十项 + 兼脉）点选为主、补充为辅。',
    lines: [
      '姓名：＿＿＿＿　性别：□女 □男　年龄：＿＿岁　诊次：第＿＿诊　就诊日期：＿＿＿＿',
      '禁忌与风险筛查（先筛后针）：□妊娠/备孕 □出血性疾病/服用抗凝药 □心脏起搏器/金属植入 □严重心血管疾病 □晕针/晕血史 □局部皮肤感染/破溃 □糖尿病（愈合差，慎灸） □癫痫/精神紧张 □精神疾病（不能配合） □以上均无',
      '因此作出的调整 / 处理意见：＿＿＿＿',
      '主诉（主症 + 部位 + 时间）：＿＿＿＿',
      '起病情况（时间 / 缓急 / 诱因）：＿＿＿＿',
      '主症性质：□胀痛 □刺痛 □酸痛 □隐痛 □灼痛 □绞痛 □麻木 □放射 □瘙痒 □灼热 □蚁行感',
      '加重 / 缓解因素：＿＿＿＿　诊疗经过（外院检查 / 用药及效果）：＿＿＿＿',
      '伴随症状：＿＿＿＿',
      '既往史：＿＿＿＿',
      '过敏史：□否认过敏 □药物过敏 □食物过敏 □胶布/金属过敏　具体过敏原：＿＿＿＿',
      '职业 / 生活状态：＿＿＿＿　嗜好：＿＿＿＿　月经 / 婚育（女）：＿＿＿＿',
      '望诊：神 □有神 □少神 □呆滞　面色：＿＿＿＿　形体：＿＿＿＿',
      '舌质：□淡红 □淡白 □淡 □红 □暗 □绛 □舌尖红 □紫暗 □胖大 □齿痕 □点刺 □舌体裂痕　补充：＿＿＿＿',
      '舌苔：□薄白 □白腻 □黄腻 □灰黑苔 □少苔 □剥苔　闻诊：＿＿＿＿',
      '问诊（寒热 / 汗 / 食欲 / 二便 / 睡眠 / 情志）：＿＿＿＿',
      '脉象：□浮 □沉 □迟 □数 □弦 □滑 □细 □涩 □濡 □弱　兼脉：＿＿＿＿',
    ],
  },
  二: {
    point:
      '五法按 切 → 循推 → 审 → 扪 → 按；逐条记「手法（所属经脉）· 侧别 · 指下特征 · 穴位 · 备注」，与主症相关者注明；上诊阳性只作参照，变化本身才是本诊依据。',
    lines: [
      '阳性反应记录（每条一行；阴性「无 / 无异常」不记）：',
      '◈ 切（＿＿经）·＿侧：＿＿＿＿',
      '◈ 循推（＿＿经）·＿侧：指下特征 ＿＿＿＿ · 穴位 ＿＿＿＿ · 备注 ＿＿＿＿',
      '（审 / 扪 / 按 同式续记）',
    ],
  },
  三: {
    point:
      '症候结构 → 病位、病性、病程、兼症；异常经脉先列，再经对接与旁证（是动病 / 络脉病 / 经筋病 / 循行部位…）定病经病性：病变经脉、受累经脉、经间关系、病变层次、其余异常经性质，末以中医诊断收束。',
    lines: [
      '症候结构：＿＿＿＿',
      '病位：＿＿＿＿　病性：＿＿＿＿　病程：＿＿＿＿',
      '兼症：＿＿＿＿　宿疾 / 并存症候：＿＿＿＿',
      '异常经脉：＿＿＿＿　异常判定：□多处异常 □变动突出 □单处轻微 □与主症关系密切 □与主症无关',
      '对接与旁证（症候 → 经脉（旁证）；…）：＿＿＿＿',
      '对接方向：□经脉→症候 □症候→经脉 □双向互证　对接结果：□吻合·可定病变经脉 □部分吻合·需再察 □不能对接·查宿疾或经络疲劳 □舍症从脉 □舍脉从症',
      '病变经脉：＿＿＿＿　受累经脉：＿＿＿＿　经间关系：□本经自病 □表里经同病 □同名经同病 □太阴阳明循环 □手足同病 □多经同病 □上下同病 □左右同病',
      '病变层次：□皮部 □络脉 □经脉 □经筋 □分肉缝隙 □奇经　其余异常经性质：□既往病痕迹 □症未显现·超前 □经络疲劳/紊乱 □并存宿疾 □待再察',
      '中医诊断：＿＿＿＿',
    ],
  },
  四: {
    point:
      '依据经脉间联系 / 脏腑所主 / 是主病候 / 阳性反应等定主经与辅经；写明选经方法、左右与理由。',
    lines: [
      '选经依据：□经脉间联系（本经·表里·邻近） □器官组织所属 □脏腑所主 □是主病候 □经络气化特点 □经络诊察阳性反应 □症候结构与经脉循行',
      '选经方法：□本经 □表里经 □同名经 □五行生克 □开阖枢相配 □奇经八脉 □六经辨证　选经细则：＿＿＿＿',
      '选经条件核对：＿＿＿＿',
      '主经：＿＿＿＿　辅经：＿＿＿＿　左右：□左 □右 □双侧',
      '选经理由：＿＿＿＿',
    ],
  },
  五: {
    point:
      '穴从经出：先定主穴再配穴（或取对穴快捷组）；每穴写「穴名（经·角色·侧别）」；配穴法、穴类与方义收束全方。',
    lines: [
      '对穴快捷组（常用）：□太渊＋太白 □尺泽＋太渊 □合谷＋太冲 □足三里＋丰隆 □神门＋三阴交 …',
      '处方（每穴一行，角色：主穴 / 配穴 / 反应点）：',
      '◈ ＿＿＿＿（＿＿经·主穴·＿侧）',
      '◈ ＿＿＿＿（＿＿经·配穴·＿侧）',
      '配穴法：□本经：原合 □本经：郄合 □本经：合络 □本经：原郄 □本经：合井 □五输子母 □表里：原合 □表里：原络 □表里：合井 □同名：原原 □同名：络络 □同名：合合 □奇经：八脉交会 □对穴 □单穴',
      '穴类：□五输·井 □五输·荥 □五输·输 □五输·经 □五输·合 □原穴 □络穴 □郄穴 □背俞 □募穴 □八脉交会 □下合穴 □交会穴 □阳性反应点',
      '方义：＿＿＿＿',
    ],
  },
  六: {
    point:
      '体位与补泻手法先定；留针、行针、灸法灸量、其他疗法参数写全；异常情况如实记录。',
    lines: [
      '体位：□仰卧位 □俯卧位 □侧卧位 □坐位 □仰靠坐位',
      '补泻手法：＿＿＿＿　手法（多选）：□平补平泻 □提插补泻 □捻转补泻 □徐疾补泻 □迎随补泻 □呼吸补泻 □开阖补泻',
      '逐穴刺法：＿＿＿＿（个别穴点刺 / 艾灸 / 火针等，逐穴注明刺法与操作剂量；未选＝同上方通用手法）',
      '留针＿＿分钟　行针＿＿次',
      '灸法：□无 □温针灸 □艾条温和灸 □雀啄灸 □回旋灸 □隔姜灸 □隔附子饼灸 □麦粒灸　灸量 / 部位：＿＿＿＿',
      '其他疗法：□电针 □刺络放血 □拔罐 □皮肤针 □穴位注射 □皮内针',
      '参数 / 操作说明：＿＿＿＿',
      '异常情况与处理：＿＿＿＿（无则填「无」）',
    ],
  },
  七: {
    point:
      '以经统效：评分指标前后对比（VAS 针前→针后＋变化幅度与综合疗效）并复察经络阳性反应变化；频次、疗程、医嘱与下次察经重点写清。',
    lines: [
      '评分指标：＿＿＿＿（如：疼痛 VAS / 头痛 VAS / 发作频率）',
      'VAS 评分：针前＿＿ → 针后＿＿（↓＿＿分 · □显效 □有效 □持平 □加重）',
      '发作频率 / 伴随症状变化：＿＿＿＿',
      '综合疗效：□痊愈 □显效 □好转 □有效 □无效 □加重',
      '经络复察变化：＿＿＿＿',
      '频次：□每日1次 □隔日1次 □每周2次 □每周1次　疗程：＿＿＿＿',
      '医嘱：□避风寒·保暖 □调饮食·忌生冷肥甘 □畅情志·戒躁怒 □起居有常·勿过劳 □导引锻炼(八段锦/太极) □按时服药 □记录症状日记 □忌烟酒 □定期复诊　补充：＿＿＿＿',
      '下次复诊察经重点：＿＿＿＿',
      '医师签名：＿＿＿＿　日期：＿＿＿＿',
    ],
  },
}

/** 七节空白模板（节名取自 `CASE_SECTIONS`，与电子表单 / 预览 / note.md 同源） */
export const TPL7: TemplateSection[] = CASE_SECTIONS.map((s) => {
  const b = TPL_BODY[s.no]
  return [s.no, s.title, b?.point ?? '', b?.lines ?? []]
})

const TPL_TAGLINE = '经脉者，所以能决死生，处百病，调虚实，不可不通——《灵枢·经脉》'

/**
 * 七节空白模板文本。`md=true` 给 Markdown（下载 / 粘贴进笔记），否则给纯文本（粘贴到 Word 用）。
 */
export function tplText(md = false): string {
  let out = md
    ? `# 针灸病例记录模板（经络辨证 · 七节）\n\n> ${TPL_TAGLINE}\n`
    : '针灸病例记录模板（经络辨证 · 七节）\n' + '═'.repeat(30) + '\n'

  for (const s of TPL7) {
    out += md ? `\n## ${s[0]} · ${s[1]}\n\n> 书写要点：${s[2]}\n\n` : `\n【${s[0]} · ${s[1]}】\n书写要点：${s[2]}\n`
    for (const l of s[3]) out += (md ? '- ' : '  ') + l + '\n'
  }
  return out
}

/* ---------------------------------------------------------------- 笔记标题 */

/**
 * 笔记标题：`患者 · 第N诊 · 主诉`（截断到 20 字）。
 *
 * 它同时是**库内目录名**，所以不能含 `/`、不能为空、也不该太长（文件树里要能一眼读完）。
 */
export function caseTitle(c: CaseDoc): string {
  const who = oneLine(c.meta.name) || '未命名'
  const chief = oneLine(c.chief.text).replace(/[/\\]/g, '／')
  const brief = chief.length > 20 ? chief.slice(0, 20) + '…' : chief
  return [who, `第${c.meta.visit}诊`, brief].filter(Boolean).join(' · ')
}

/** 病例库根目录；建篇与改名共用，避免两处常量漂移 */
export const CASES_ROOT = '针灸病例'

/**
 * 病例所在目录：`针灸病例/{姓名}/`，未填姓名落根目录。
 *
 * 姓名同时是目录名，所以改了 `meta.name` 必须把笔记搬到新目录 —— 只调 rename
 * 会留下「标题是新名字、文件还在旧名字目录」的不一致。
 */
export function caseLocation(c: CaseDoc): string {
  const who = oneLine(c.meta.name)
  return who ? `${CASES_ROOT}/${who}` : CASES_ROOT
}

/** 从磁盘标题还原患者名（`王秀兰 · 第3诊 · 腰痛` ⇒ `王秀兰`），据此判断要不要搬家 */
export function caseNameFromTitle(title: string): string {
  return title.split('·')[0]?.trim() || ''
}

/**
 * 改名时是否要搬目录：只有**患者姓名**变了才返回新目录。
 *
 * 主诉/诊次变化返回 `undefined`，避免把用户手动整理到别处的笔记拽回病例根目录。
 * 后端收到 `undefined` ⇒ `new_location = None`，退回普通 rename。
 */
export function caseRelocation(oldTitle: string, c: CaseDoc): string | undefined {
  return caseNameFromTitle(oldTitle) === caseNameFromTitle(caseTitle(c))
    ? undefined
    : caseLocation(c)
}

/**
 * 同名患者建档时自动取下一个可用姓名：`张三` 已存在 ⇒ `张三1`，再有 ⇒ `张三2`。
 *
 * 取**最小可用**序号（已有 1、3 没有 2 ⇒ 给 2），不加前导零，不覆盖任何已有名字。
 * 姓名本身就是目录名（`caseLocation`），所以这一步同时也决定了新病例落在哪个目录。
 */
export function nextDistinctName(base: string, usedNames: Iterable<string>): string {
  const used = new Set<string>()
  for (const n of usedNames) {
    const t = n.trim()
    if (t) used.add(t)
  }
  const name = base.trim()
  if (!name || !used.has(name)) return name
  let i = 1
  while (used.has(`${name}${i}`)) i += 1
  return `${name}${i}`
}
