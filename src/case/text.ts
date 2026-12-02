// 病例 → 文本：13 节结构 + 三种输出（纯文本 / Markdown / 空白模板）。
//
// ## 三个输出各有各的读者（不要合并）
//
// | 输出 | 读者 | 空字段 | 用途 |
// |---|---|---|---|
// | `caseText()` | 人眼 / Word / 外部病历系统 | **保留 `＿＿＿＿` 占位** | 与向导原版**逐字一致**，粘贴出去能直接手写补齐 |
// | `caseMarkdown()` | 知络阅读器 + FTS | **省略**（且整节无内容则整节省略） | 写进 `note.md`；它是**可再生产物**，不是空白表格 |
// | `tplText(true)` | 打印/粘贴的空白模板 | 全是占位 | 教学与手写记录 |
//
// `note.md` 必须用 `caseMarkdown`：正文要进 FTS5，`＿＿＿＿` 会变成摘要里的噪声，
// 而且「合谷/太冲」这类 2 字词本来就退化到 LIKE 全表扫（`search.rs:123-128`），
// 摘要里露出占位符只会更糟。空字段省略后，`note.md` 里只剩真实记录过的内容。
//
// 零 Vue / 零 Tauri 依赖 ⇒ `node --test` 可直接 import。

import { QUALITIES, TPL, mName, mShort } from './data.ts'
import { imageSnippet } from '../noteimage.ts'
import { blankCase } from './types.ts'
import type { CaseDoc, CasePhoto } from './types.ts'

/** 一节医案：`k` 是它归属的向导步（1–6，用于预览高亮），`no` 是中文序号 */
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

/** 症状性质补上病性：`胀痛` → `胀痛（气滞）`；不在表里原样返回 */
export function qualityText(q: string): string {
  const f = QUALITIES.find((x) => x[0] === q)
  return f ? `${f[0]}（${f[1]}）` : q
}

const arrText = (a: string[] | undefined) => (a && a.length ? a.join('、') : '')

/**
 * 13 节结构（一～十三）。**这是唯一的节结构定义**：纯文本、Markdown、预览都从这里出发，
 * 改节序/加字段只改这里。
 *
 * 节序与原版向导一致（一般信息 → 主诉 → 现病史 → 循行 → 察经 → 全身 → 辨证 → 诊断 →
 * 治则 → 处方 → 操作 → 疗效 → 疗程），`k` 决定它落在第几步。
 */
export function composeSections(c: CaseDoc): CaseSection[] {
  const S: CaseSection[] = []

  S.push({
    k: 1,
    no: '一',
    t: '一般信息',
    lines: [
      ['姓名', c.meta.name],
      ['性别年龄', c.meta.name ? `${c.meta.gender} · ${c.meta.age || '＿'}岁` : ''],
      ['职业', c.meta.occupation],
      ['就诊日期', c.meta.date],
      ['诊次', c.meta.name ? `第${c.meta.visit}诊` : ''],
    ],
  })

  S.push({
    k: 1,
    no: '二',
    t: '主诉',
    lines: [
      ['主诉', c.chief.text],
      ['分区侧别', [c.chief.region, c.chief.side].filter(Boolean).join(' · ')],
      ['病程', c.chief.duration],
    ],
  })

  S.push({
    k: 1,
    no: '三',
    t: '现病史与诱因',
    lines: [
      ['起病经过', c.history.onset],
      ['诱因', arrText(c.history.triggers)],
      ['加重因素', c.history.worse],
      ['缓解因素', c.history.better],
      ['诊治经过', c.history.prior],
    ],
  })

  S.push({
    k: 1,
    no: '四',
    t: '症状定位与循行描述',
    lines: [
      [
        '放射路线',
        c.trace.from || c.trace.along || c.trace.to
          ? `自 ${c.trace.from || '＿'} → 沿 ${c.trace.along || '＿'} → 至 ${c.trace.to || '＿'}`
          : '',
      ],
      ['症状性质', c.trace.qualities.map(qualityText).join('、')],
      ['伴随症状', c.trace.other],
    ],
  })

  S.push({
    k: 2,
    no: '五',
    t: '经络诊察',
    custom: 'findings',
    lines: [['左右对比', c.exam.compare]],
  })

  S.push({
    k: 2,
    no: '六',
    t: '全身简况与禁忌',
    warn: c.exam.contra.length > 0,
    lines: [
      ['全身情况', c.exam.general],
      ['舌象', c.exam.tongue],
      ['脉象', c.exam.pulse],
      ['禁忌排查', c.exam.contra.length ? '⚠ ' + c.exam.contra.join('、') : '已排查，未见特殊禁忌'],
      ['本诊调整', c.exam.contraAdjust],
    ],
  })

  S.push({
    k: 3,
    no: '七',
    t: '经络辨证',
    lines: [
      ['主病经', c.diff.primary ? mName(c.diff.primary) : ''],
      ['受累经', c.diff.secondary.map(mName).join('、')],
      ['经间关系', c.diff.relation],
      ['病变层次', c.diff.layer],
      ['病性', arrText(c.diff.natures)],
      ['病机', c.diff.mechanism],
    ],
  })

  S.push({
    k: 3,
    no: '八',
    t: '诊断',
    lines: [
      ['中医诊断', c.dx.tcm],
      ['西医参考', c.dx.west],
    ],
  })

  S.push({
    k: 4,
    no: '九',
    t: '治则治法',
    lines: [
      ['治法', c.tx.principle],
      ['经典依据', arrText(c.tx.rules)],
    ],
  })

  S.push({
    k: 4,
    no: '十',
    t: '针灸处方与方义',
    custom: 'rx',
    lines: [['配穴法', arrText(c.rx.combos)]],
  })

  S.push({
    k: 5,
    no: '十一',
    t: '刺灸操作',
    lines: [
      ['体位', c.op.position],
      ['补泻手法', arrText(c.op.techniques)],
      ['留针行针', `留针${c.op.retention}分钟 · 行针${c.op.rounds}次`],
      [
        '灸法',
        c.op.moxa && c.op.moxa !== '无'
          ? `${c.op.moxa}${c.op.moxaDose ? ' · ' + c.op.moxaDose : ''}${
              c.op.moxaFeel.length ? ' · 灸感：' + c.op.moxaFeel.join('、') : ''
            }`
          : '未施灸',
      ],
      ['其他疗法', c.op.others.length ? `${c.op.others.join('、')}${c.op.otherNote ? ' · ' + c.op.otherNote : ''}` : ''],
      ['异常处理', c.op.incident],
    ],
  })

  S.push({
    k: 6,
    no: '十二',
    t: '即时疗效与经络复察',
    lines: [
      [
        'VAS评分',
        c.out.before || c.out.after
          ? `针前 ${c.out.before} → 针后 ${c.out.after}（${
              c.out.before - c.out.after >= 0 ? '↓' : '↑'
            }${Math.abs(c.out.before - c.out.after)}）`
          : '',
      ],
      ['经络复察', c.out.examChange],
    ],
  })

  S.push({
    k: 6,
    no: '十三',
    t: '疗程计划与医嘱',
    lines: [
      ['频次疗程', `${c.plan.freq} · ${c.plan.course}`],
      ['医嘱', [...c.plan.advice, c.plan.adviceNote].filter(Boolean).join('；')],
      ['复诊察经重点', c.plan.nextFocus],
    ],
  })

  return S
}

/* ---------------------------------------------------------------- 纯文本 */

/** 察经一节的一行（`◈ 穴名（经脉）：类型 · 描述`） */
export function findingLine(c: CaseDoc, i: number): string {
  const f = c.exam.findings[i]
  return `  ◈ ${f.point}（${mName(f.mer)}）：${f.types.join('、')}${f.note ? ' · ' + f.note : ''}`
}

/** 处方一节的一行（`◈ 穴名 代码（简称·主/配穴）— 方义`） */export function rxLine(c: CaseDoc, i: number): string {
  const p = c.rx.points[i]
  return `  ◈ ${p.name}${p.code && p.code !== 'EX' ? ' ' + p.code : ''}（${mShort(p.mer)}·${p.role}）— ${
    p.rationale || '方义待补'
  }`
}

/**
 * 纯文本医案 —— **与向导原版 `caseText()` 逐字一致**（含 `═` 分隔线与 `＿＿＿＿` 占位）。
 *
 * 之所以必须逐字一致：这段文本是医生粘到 Word / 医院病历系统里的东西，占位符是他们
 * 手写补齐的锚点。想输出干净版本请用 [`caseMarkdown`]。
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
 *    这样 `病变层次=经脉`、`体位=仰卧位`、`留针20分钟`、`频次=隔日1次` 这些**默认值**
 *    不会把草稿撑成十三个空标题，而一旦某节里有一个字段被改过，**整节的默认值也照常输出**
 *    （医生选了坐位，就该看到「体位：坐位」和「留针20分钟」，不能只留半节）；
 * 3. **唯一的显式例外是「禁忌排查」**：无禁忌时连默认的「已排查，未见特殊禁忌」也不写 ——
 *    那是一句谁都没做过的断言，检索时还会被当成正文命中。
 *
 * 因此同一份 case 在两次输出里行数不同是正常的 —— 两侧的**节标题与字段名**才是契约，
 * 测试按标题/字段名断言，不按行数。
 */
export function caseMarkdown(c: CaseDoc): string {
  const S = composeSections(c)
  // 结构完全同形（同 13 节、同标签、同顺序），逐节逐行对齐取默认值
  const blank = composeSections(blankCase())
  const blocks: string[] = ['# 针灸医案（经络辨证）', '', '> 定位 · 归经 · 察经 · 辨经 · 立法 · 选穴 · 施术 · 验效']

  S.forEach((sec, i) => {
    const blankLines = new Map(blank[i].lines.map(([k, v]) => [k, v]))
    const lines: string[] = []

    if (sec.custom === 'findings') {
      for (const f of c.exam.findings) {
        const types = f.types.join('、')
        lines.push(`- ◈ **${f.point}**（${mName(f.mer)}）：${[types, oneLine(f.note)].filter(Boolean).join(' · ')}`)
      }
    }

    for (const [k, v] of sec.lines) {
      let text = oneLine(v)
      if (!text) continue
      if (k === '禁忌排查' && !c.exam.contra.length) continue
      // 「性别年龄」在缺年龄时会拼出「女 · ＿岁」（纯文本需要这个占位，医生手写补）——
      // note.md 里不留占位，缺年龄就只写性别。
      if (k === '性别年龄') text = text.replace(/\s*·\s*＿岁$/, '')
      lines.push(kv(k, text))
    }

    if (sec.custom === 'rx') {
      for (const p of c.rx.points) {
        const code = p.code && p.code !== 'EX' ? ' ' + p.code : ''
        lines.push(
          `- ◈ **${p.name}**${code}（${mShort(p.mer)}·${p.role}）— ${oneLine(p.rationale) || '方义待补'}`
        )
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

  // 附图是**附录**，不进 13 节结构：`caseText()` 与向导原版逐字一致，多一节就破了那层契约；
  // 而打印/预览/正文三处都要图，所以统一挂在节后、落款前。无图时整块不出现。
  if (c.photos.length) blocks.push('', '## 附 · 图片', '', ...photoLines(c.photos))

  // 落款：有医师才写「医师签名」，否则退成记录日期 —— `note.md` 里不出现 `＿＿＿＿`
  // （签名占位对空白模板有意义，对已保存的医案只是噪声）。
  const doctor = oneLine(c.meta.doctor)
  blocks.push('', '---', '', doctor ? `医师签名：${doctor} · ${c.meta.date}` : `记录日期：${c.meta.date}`)
  return blocks.join('\n') + '\n'
}

/* ---------------------------------------------------------------- 空白模板 */

/**
 * 空白模板文本。`md=true` 给 Markdown（下载用），否则给纯文本（粘贴到 Word 用）——
 * 与原版向导 `tplText(md)` 同源同形。
 */
export function tplText(md = false): string {
  let out = md
    ? '# 针灸病例记录模板（经络辨证专用）\n\n> 仅针灸经络思路：定位→归经→察经→辨经→立法→选穴→施术→验效\n'
    : '针灸病例记录模板（经络辨证专用）\n' + '═'.repeat(30) + '\n'

  for (const s of TPL) {
    out += md ? `\n## 【${s[0]} · ${s[1]}】\n\n> 书写要点：${s[2]}\n\n` : `\n【${s[0]} · ${s[1]}】\n书写要点：${s[2]}\n`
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
