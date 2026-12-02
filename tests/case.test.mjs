/**
 * 病例向导纯逻辑的单测。
 *
 * ## 这组测试守住什么
 *
 * 1. **`caseText()` 与原版向导逐字一致** —— 不是靠「看起来差不多」，而是把
 *    `acupuncture-notes/Qwen_html.html` 里的**原始函数**现场求值，喂原始 seed 病例，
 *    两边字符串做全等比较。原版是这套医案格式的事实标准（医生认这个版式）。
 * 2. **`caseMarkdown()` 里不许出现 `＿＿＿＿`** —— 它写进 `note.md` 进 FTS5，
 *    占位符会变成检索摘要里的噪声，而 2 字词（合谷/太冲/腰痛）本来就退化到 LIKE 全表扫。
 * 3. **脏数据进不来** —— `case.json` 是用户可达文件，`normalizeCase()` 必须把
 *    `null` / 类型错 / 废弃字段 / 越界数值全部吸收掉，且**不抛**。
 * 4. **字典降级不报错** —— 未知 code 显示 code 本身（`case_dict.db` 可能缺失、可能落后）。
 *
 * ## 依赖源文件
 *
 * 第 1 条要读 `acupuncture-notes/Qwen_html.html`。该文件不在本仓库内，缺失时**跳过**
 * 该测试（其余照跑）—— 跳过会打印原因，不会被误读成「通过」。
 */
import { test } from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

import {
  MER, EXTRA, ALL_M, REGIONS, QUALITIES, STEPS, TPL,
  mName, mShort, mColor, P_INDEX,
} from '../src/case/data.ts'
import {
  SCHEMA_VERSION, blankCase, normalizeCase, stepDone, today,
} from '../src/case/types.ts'
import {
  composeSections, caseText, caseMarkdown, tplText, caseTitle, qualityText,
  CASES_ROOT, caseLocation, caseNameFromTitle, caseRelocation, nextDistinctName,
} from '../src/case/text.ts'
import {
  emptyDict, normalizeDictSnapshot, dictGroupByPath, dictItems, dictLabel, dictCodeOf, dictMeridian,
} from '../src/case/dict.ts'
import {
  normalizeQuery, searchPoints, findPointHits, resolvePointName,
} from '../src/case/point-search.ts'
import {
  NATIONAL_POINTS, NATIONAL_NAMES, NATIONAL_INDEX, NATIONAL_ALIAS,
} from '../src/case/national-points.ts'
import { POINT_PINYIN } from '../src/case/point-pinyin.ts'

const HERE = path.dirname(fileURLToPath(import.meta.url))
const ORIGIN_HTML = path.resolve(HERE, '../../acupuncture-notes/Qwen_html.html')

/* ---------------------------------------------------------------- 夹具 */

/** 一份「填满」的病例：六个步骤全部达成，用于断言完整输出 */
function fullCase() {
  const c = blankCase()
  c.meta = { name: '王秀兰', gender: '女', age: '52', occupation: '会计', date: '2026-11-13', visit: 3, doctor: '陈医生' }
  c.chief = { text: '右侧颞部搏动性头痛反复发作', region: '颞侧 / 偏头 / 耳周', side: '右侧', duration: '2年，加重1周' }
  c.history = { onset: '2年前因加班劳累后起病', triggers: ['情志怫郁', '劳损/姿势'], worse: '午后加重', better: '静卧稍缓', prior: '曾服止痛药' }
  c.trace = { from: '右颞部率谷处', along: '耳上绕耳后翳风', to: '牵及目锐眦', qualities: ['胀痛', '灼痛'], other: '伴耳鸣、口苦' }
  c.exam = {
    findings: [
      { point: '外关', mer: 'TE', types: ['压痛'], note: '右侧明显' },
      { point: '翳风', mer: 'TE', types: ['结节', '压痛'], note: '黄豆大结节' },
    ],
    compare: '右侧显著重于左侧',
    general: '平素怕热，口干口苦',
    tongue: '舌边尖红，苔薄黄',
    pulse: '脉弦略数',
    contra: [],
    contraAdjust: '',
  }
  c.diff = { primary: 'TE', secondary: ['GB', 'LR'], relation: '同名经', layer: '经脉', natures: ['气滞', '郁热'], mechanism: '少阳经气郁滞，郁而化热' }
  c.dx = { tcm: '头痛（少阳经头痛·气郁化热）', west: '偏头痛（无先兆）' }
  c.tx = { principle: '疏利手足少阳经气，清热通络止痛', rules: ['盛则泻之', '热则疾之'] }
  c.rx = {
    points: [
      { name: '率谷', code: 'GB8', mer: 'GB', role: '主穴', rationale: '局部取穴，直捣病所' },
      { name: '外关', code: 'TE5', mer: 'TE', role: '主穴', rationale: '络穴通阳维，循经远取' },
      { name: '太阳', code: 'EX', mer: 'EX', role: '配穴', rationale: '经外奇穴，疏风止痛' },
    ],
    combos: ['本经近远取', '上下·八脉交会'],
  }
  c.op = {
    position: '坐位', techniques: ['捻转补泻', '迎随补泻'], retention: 20, rounds: 2,
    moxa: '无', moxaDose: '', moxaFeel: [], others: ['电针'],
    otherNote: '率谷-风池接电针疏密波', incident: '无',
  }
  c.out = { before: 7, after: 2, examChange: '外关压痛由(+++)减为(+)' }
  c.plan = { freq: '每周2次', course: '10次/疗程', advice: ['情志调摄'], adviceNote: '忌熬夜', nextFocus: '复察外关压痛' }
  return c
}

/* ---------------------------------------------------------------- 常量表 */

test('常量表规模与向导原版一致（防手改/防切片切错）', () => {
  assert.equal(MER.length, 14, '带循行图的经脉：十二经 + 任督')
  assert.equal(EXTRA.length, 6, '无图的奇经：冲/带/阴跷/阳跷/阴维/阳维')
  assert.equal(ALL_M.length, 20, '与字典库 meridian 表 20 行对齐')
  assert.equal(REGIONS.length, 24, '症状分区')
  assert.equal(QUALITIES.length, 8, '症状性质')
  assert.equal(STEPS.length, 6, '六步向导')
  assert.equal(TPL.length, 13, '空白模板 13 节')
  assert.ok(Object.keys(P_INDEX).length >= 150, '穴位索引过小: ' + Object.keys(P_INDEX).length)
})

/* ---------------------------------------------------------------- 穴位拼音检索 */

// 拼音检索的候选源 = 界面实际用的国标穴位表（不是图谱的 183 穴 P_INDEX）
const POINT_NAMES = NATIONAL_NAMES

test('拼音简写/全拼可定位穴位：zf 与 zhongfu 都找到中府', () => {
  assert.equal(searchPoints('zf', POINT_NAMES)[0], '中府')
  assert.equal(searchPoints('zhongfu', POINT_NAMES)[0], '中府')
  assert.equal(searchPoints('ZF', POINT_NAMES)[0], '中府')
  assert.equal(searchPoints('z-f', POINT_NAMES)[0], '中府')
  assert.equal(searchPoints('zhong fu', POINT_NAMES)[0], '中府')
  assert.equal(searchPoints('zhong', POINT_NAMES)[0], '中府')
})

test('多音异读：中医读音的简拼也能命中', () => {
  assert.equal(searchPoints('dcs', POINT_NAMES)[0], '大肠俞')
  assert.equal(searchPoints('dachangshu', POINT_NAMES)[0], '大肠俞')
  assert.ok(searchPoints('xm', POINT_NAMES).includes('郄门'))
  assert.equal(searchPoints('xj', POINT_NAMES)[0], '行间')
  assert.equal(searchPoints('ws', POINT_NAMES)[0], '胃俞')
})

test('汉字输入仍按穴名包含；空查询无候选', () => {
  assert.ok(searchPoints('中', POINT_NAMES).includes('中府'))
  assert.deepEqual(searchPoints('', POINT_NAMES), [])
  assert.deepEqual(searchPoints('   ', POINT_NAMES), [])
  assert.equal(normalizeQuery('Zhōng-Fú'), 'zhongfu')
})

test('提交解析：唯一全拼命中转规范穴名，简写歧义/自由文本/无命中不动', () => {
  assert.deepEqual(resolvePointName('zhongfu', POINT_NAMES), {
    name: '中府', resolved: true, ambiguous: false,
  })
  // zf 同时命中中府/中封：不擅自猜测，交给候选列表让用户选
  assert.deepEqual(resolvePointName('zf', POINT_NAMES), {
    name: 'zf', resolved: false, ambiguous: true,
  })
  assert.equal(resolvePointName('腹部', POINT_NAMES).name, '腹部')
  assert.equal(resolvePointName('zzzz', POINT_NAMES).resolved, false)
})

test('rank 排序：精确优先于前缀，前缀优先于包含', () => {
  const hits = findPointHits('zhong', POINT_NAMES, 20)
  assert.ok(hits.length > 1)
  for (let i = 1; i < hits.length; i++) {
    assert.ok(hits[i - 1].rank <= hits[i].rank)
  }
})

/* ---------------------------------------------------------------- 国标穴位表（2006 版） */

test('国标穴位表：362 经穴 + 46 奇穴 + 2 图谱经验穴 = 410', () => {
  assert.equal(NATIONAL_NAMES.length, 410)
  assert.equal(NATIONAL_POINTS.filter((p) => p.mer !== 'EX').length, 362)
  assert.equal(NATIONAL_POINTS.filter((p) => p.code.startsWith('EX-')).length, 46)
  assert.equal(NATIONAL_POINTS.filter((p) => p.code === 'EX').length, 2)
  const counts = {}
  for (const p of NATIONAL_POINTS) counts[p.mer] = (counts[p.mer] || 0) + 1
  assert.equal(counts.LU, 11)
  assert.equal(counts.BL, 67)
  assert.equal(counts.GV, 29) // 含 2006 版归入督脉的印堂 GV29
  assert.equal(counts.EX, 48)
  assert.deepEqual([NATIONAL_INDEX['中府'].code, NATIONAL_INDEX['中府'].mer], ['LU1', 'LU'])
})

test('国标代码与归经：经穴 / 奇穴 / 图谱经验穴三类都正确', () => {
  assert.deepEqual([NATIONAL_INDEX['水沟'].code, NATIONAL_INDEX['水沟'].mer], ['GV26', 'GV'])
  assert.deepEqual([NATIONAL_INDEX['胆囊'].code, NATIONAL_INDEX['胆囊'].mer], ['EX-LE6', 'EX'])
  assert.deepEqual([NATIONAL_INDEX['安眠'].code, NATIONAL_INDEX['安眠'].mer], ['EX', 'EX'])
})

test('国标别名：汉字 / 拼音都能定位规范穴名，提交时归一', () => {
  assert.equal(NATIONAL_ALIAS['人中'], '水沟')
  assert.equal(NATIONAL_ALIAS['胆囊穴'], '胆囊')
  assert.equal(NATIONAL_ALIAS['膝眼'], '内膝眼')
  assert.equal(searchPoints('renzhong', POINT_NAMES)[0], '水沟')
  assert.ok(searchPoints('rz', POINT_NAMES).includes('水沟')) // rz 亦命中乳中
  assert.equal(searchPoints('人中', POINT_NAMES)[0], '水沟')
  assert.equal(searchPoints('鼻通', POINT_NAMES)[0], '上迎香')
  assert.equal(searchPoints('胆囊穴', POINT_NAMES)[0], '胆囊')
  assert.deepEqual(resolvePointName('人中', POINT_NAMES), {
    name: '水沟', resolved: true, ambiguous: false,
  })
  assert.deepEqual(resolvePointName('胆囊穴', POINT_NAMES), {
    name: '胆囊', resolved: true, ambiguous: false,
  })
})

test('国标新增穴位：旧 183 穴表没有的穴也能按拼音定位', () => {
  assert.ok(!('三阳络' in P_INDEX), '三阳络应只存在于国标表')
  assert.equal(searchPoints('syl', POINT_NAMES)[0], '三阳络')
  assert.equal(searchPoints('shangjuxu', POINT_NAMES)[0], '上巨虚')
  assert.equal(searchPoints('zusanli', POINT_NAMES)[0], '足三里')
})

test('穴位读音：中医异读按国标标准读音命中（pypinyin 默认读音曾读错）', () => {
  // 攒竹 cuánzhú：pypinyin 只给 zǎn，正音此前完全缺失（输 cuanzhu 查不到）
  assert.equal(searchPoints('cuanzhu', POINT_NAMES)[0], '攒竹')
  assert.equal(searchPoints('zanzhu', POINT_NAMES)[0], '攒竹') // 默认读音保留作容错
  // 仆参 púshēn：参读 shēn，不是 cān
  assert.equal(searchPoints('pushen', POINT_NAMES)[0], '仆参')
  assert.equal(searchPoints('pucan', POINT_NAMES)[0], '仆参')
  // 阴都 yīndū：都读 dū，不是 dōu
  assert.equal(searchPoints('yindu', POINT_NAMES)[0], '阴都')
  assert.equal(searchPoints('yindou', POINT_NAMES)[0], '阴都')
  // 龈交 yínjiāo：龈读 yín，不是 kěn
  assert.equal(searchPoints('yinjiao', POINT_NAMES)[0], '龈交')
  assert.equal(searchPoints('kenjiao', POINT_NAMES)[0], '龈交')
  // 其余异读：标准读音排在首位
  assert.equal(searchPoints('xingjian', POINT_NAMES)[0], '行间')
  assert.equal(searchPoints('ximen', POINT_NAMES)[0], '郄门')
  assert.equal(searchPoints('shuaigu', POINT_NAMES)[0], '率谷')
  assert.equal(searchPoints('changqiang', POINT_NAMES)[0], '长强')
  assert.equal(searchPoints('dazhui', POINT_NAMES)[0], '大椎')
  assert.equal(searchPoints('dachangshu', POINT_NAMES)[0], '大肠俞')
  assert.equal(searchPoints('shufu', POINT_NAMES)[0], '俞府')
})

test('穴位名文字：源文件错字按国标正名，旧写法仍可解析', () => {
  // TE22 国标作「耳和髎」，「耳禾髎」是别名（源文件误写）
  assert.ok('耳和髎' in NATIONAL_INDEX)
  assert.ok(!('耳禾髎' in NATIONAL_INDEX), '耳禾髎不应作为规范名')
  assert.equal(NATIONAL_ALIAS['耳禾髎'], '耳和髎')
  assert.equal(NATIONAL_INDEX['耳和髎'].code, 'TE22')
  // TE18 国标作「瘈脉」，源文件作「瘛脉」（异体字）
  assert.equal(NATIONAL_INDEX['瘈脉'].code, 'TE18')
  assert.equal(NATIONAL_ALIAS['瘛脉'], '瘈脉')
  // 旧写法提交时归一为规范名
  assert.deepEqual(resolvePointName('耳禾髎', POINT_NAMES), {
    name: '耳和髎', resolved: true, ambiguous: false,
  })
  assert.deepEqual(resolvePointName('瘛脉', POINT_NAMES), {
    name: '瘈脉', resolved: true, ambiguous: false,
  })
})

test('每个穴位的全拼与简拼都能查回自己（防新增穴漏写拼音）', () => {
  const missing = []
  for (const name of POINT_NAMES) {
    const d = POINT_PINYIN[name]
    if (!d) {
      missing.push(`${name}:无拼音条目`)
      continue
    }
    for (const q of [...d.full, ...d.abbr]) {
      if (!searchPoints(q, POINT_NAMES, 30).includes(name)) missing.push(`${name}@${q}`)
    }
  }
  assert.deepEqual(missing, [])
})

test('经脉查表：正常命中，未知 id 原样回显（不静默变成「经外」）', () => {
  assert.equal(mName('TE'), '手少阳三焦经')
  assert.equal(mShort('TE'), '三焦经')
  assert.equal(mColor('TE'), '#0fa3a8')
  // 空值 / EX 才是「阿是/经外」—— 这是原版口径，保留
  assert.equal(mName(''), '阿是/经外')
  assert.equal(mName('EX'), '阿是/经外')
  assert.equal(mShort('EX'), '经外')
  // 拼错的 id 必须可见：原版这里会返回「阿是/经外」，把人骗过去
  assert.equal(mName('TEE'), 'TEE')
  assert.equal(mShort('TEE'), 'TEE')
})

/* ---------------------------------------------------------------- 13 节结构 */

test('13 节结构与节序', () => {
  const S = composeSections(blankCase())
  assert.equal(S.length, 13)
  assert.deepEqual(
    S.map((s) => s.no),
    ['一', '二', '三', '四', '五', '六', '七', '八', '九', '十', '十一', '十二', '十三']
  )
  assert.deepEqual(
    S.map((s) => s.k),
    [1, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 6, 6],
    '节 → 向导步的映射'
  )
  assert.deepEqual(
    S.filter((s) => s.custom).map((s) => s.custom),
    ['findings', 'rx'],
    '只有「五 经络诊察」与「十 处方」是列表节'
  )
})

test('症状性质补病性', () => {
  assert.equal(qualityText('胀痛'), '胀痛（气滞）')
  assert.equal(qualityText('不存在的性质'), '不存在的性质')
})

/* ---------------------------------------------------------------- 纯文本 */

test('纯文本：空病例保留 13 节标题与 ＿＿＿＿ 占位（原版口径）', () => {
  const t = caseText(blankCase())
  const lines = t.split('\n')
  assert.equal(lines[0], '针灸医案（经络辨证）')
  assert.equal(lines[1], '═'.repeat(30))
  for (const s of composeSections(blankCase())) {
    assert.ok(t.includes(`【${s.no} · ${s.t}】`), `缺节标题: ${s.t}`)
  }
  assert.ok(t.includes('  姓名：＿＿＿＿'), '空字段必须是全角占位')
  assert.ok(t.includes('  ◈ ＿＿＿＿'), '空列表节必须有占位行')
  assert.ok(t.trimEnd().endsWith('医师签名：＿＿＿＿ · ' + blankCase().meta.date))
})

test('纯文本：完整病例逐项落位', () => {
  const c = fullCase()
  const t = caseText(c)
  assert.ok(t.includes('  姓名：王秀兰'))
  assert.ok(t.includes('  性别年龄：女 · 52岁'))
  assert.ok(t.includes('  诊次：第3诊'))
  assert.ok(t.includes('  放射路线：自 右颞部率谷处 → 沿 耳上绕耳后翳风 → 至 牵及目锐眦'))
  assert.ok(t.includes('  症状性质：胀痛（气滞）、灼痛（郁热）'))
  assert.ok(t.includes('  主病经：手少阳三焦经'))
  assert.ok(t.includes('  受累经：足少阳胆经、足厥阴肝经'))
  assert.ok(t.includes('  ◈ 外关（手少阳三焦经）：压痛 · 右侧明显'))
  assert.ok(t.includes('  ◈ 率谷 GB8（胆经·主穴）— 局部取穴，直捣病所'))
  assert.ok(t.includes('  ◈ 太阳（经外·配穴）— 经外奇穴，疏风止痛'), 'EX 代码不输出，经脉显示「经外」')
  assert.ok(t.includes('  留针行针：留针20分钟 · 行针2次'))
  assert.ok(t.includes('  灸法：未施灸'))
  assert.ok(t.includes('  其他疗法：电针 · 率谷-风池接电针疏密波'))
  assert.ok(t.includes('  VAS评分：针前 7 → 针后 2（↓5）'))
  assert.ok(t.includes('  禁忌排查：已排查，未见特殊禁忌'))
})

test('纯文本：禁忌项加 ⚠ 且该节被标记', () => {
  const c = fullCase()
  c.exam.contra = ['妊娠', '晕针史']
  const t = caseText(c)
  assert.ok(t.includes('  禁忌排查：⚠ 妊娠、晕针史'))
  assert.equal(composeSections(c).find((s) => s.no === '六').warn, true)
  assert.equal(composeSections(fullCase()).find((s) => s.no === '六').warn, false)
})

test('纯文本：与原版 caseText() 逐字一致（读源文件，缺失则跳过）', (t) => {
  if (!fs.existsSync(ORIGIN_HTML)) {
    t.skip('源文件不在: ' + ORIGIN_HTML)
    return
  }
  const html = fs.readFileSync(ORIGIN_HTML, 'utf8')
  const cut = (a, b) => {
    const i = html.indexOf(a)
    const j = html.indexOf(b, i)
    assert.ok(i >= 0 && j > i, `切片失败: ${a} … ${b}`)
    return html.slice(i, j)
  }
  // 只取**纯函数**部分（数据块 + 时间/ID 工具 + blankCase/seedCases + 13 节生成），
  // 不碰 DOM —— 这样原版代码可以原样在 node 里跑，不受界面改版影响。
  const code = [
    cut('/* ================= 基础数据 ================= */', '/* ================= 工具 ================= */'),
    cut('const uid=', 'const nowTime='),
    cut('function blankCase()', 'function seedCases()'),
    cut('function seedCases()', 'let state='),
    cut('const arrText=', 'function renderPreview'),
    cut('function caseText(c)', 'let pvTimer=null'),
  ].join('\n')

  const origin = new Function(code + '\nreturn { seedCases, caseText };')()
  const seeds = origin.seedCases()
  assert.equal(seeds.length, 3, '原版内置 3 个示例病例')

  for (const raw of seeds) {
    // 原版 seed 带着 needle/deqi/propMer/propTo 四个废弃字段 —— 正是清洗要吃掉的东西；
    // 它们本来就不进正文，所以清洗前后**正文必须完全一致**。
    const cleaned = normalizeCase(JSON.parse(JSON.stringify(raw)))
    assert.equal(
      caseText(cleaned),
      origin.caseText(raw),
      `正文与源实现不一致：${raw.meta.name}`
    )
  }
})

/* ---------------------------------------------------------------- Markdown */

test('Markdown：空病例不产出空标题、不留占位符', () => {
  const md = caseMarkdown(blankCase())
  assert.ok(!md.includes('＿＿＿＿'), 'note.md 里不许出现占位符')
  assert.ok(!md.includes('＿＿'), 'note.md 里不许出现占位符')
  assert.ok(!md.includes('已排查，未见特殊禁忌'), '默认值不算记录内容')
  assert.ok(md.startsWith('# 针灸医案（经络辨证）'))
  assert.ok(md.includes('记录日期：' + blankCase().meta.date), '无医师时落款退成记录日期')
  // 空病例一节都没有：连「病变层次=经脉」「留针20分钟」这类默认值都不该把节撑起来
  const heads = md.split('\n').filter((l) => l.startsWith('## '))
  assert.deepEqual(heads, [], '空白草稿不该产出任何空标题')
})

test('Markdown：完整病例 13 节齐全，且是真标题层级', () => {
  const md = caseMarkdown(fullCase())
  const heads = md.split('\n').filter((l) => l.startsWith('## '))
  assert.equal(heads.length, 13)
  assert.ok(heads[0].startsWith('## 一 · 一般信息'))
  assert.ok(heads[12].startsWith('## 十三 · 疗程计划与医嘱'))
  assert.ok(md.includes('- **姓名**：王秀兰'))
  assert.ok(md.includes('- **主病经**：手少阳三焦经'))
  assert.ok(md.includes('- ◈ **外关**（手少阳三焦经）：压痛 · 右侧明显'))
  assert.ok(md.includes('- ◈ **率谷** GB8（胆经·主穴）— 局部取穴，直捣病所'))
  assert.ok(md.includes('医师签名：陈医生 · 2026-11-13'))
  assert.ok(!md.includes('\n\n\n'), '不连续空行')
})

test('Markdown：多行自由文本被压成单行（不让换行打断列表）', () => {
  const c = fullCase()
  c.history.onset = '第一行\n第二行\n\n第三行'
  const md = caseMarkdown(c)
  assert.ok(md.includes('- **起病经过**：第一行 第二行 第三行'))
  assert.ok(!md.includes('第一行\n第二行'))
})

test('Markdown：缺年龄时不留 `＿岁` 占位', () => {
  const c = blankCase()
  c.meta.name = '王秀兰'
  const md = caseMarkdown(c)
  assert.ok(!md.includes('＿'), 'note.md 里不许出现占位符')
  assert.ok(md.includes('- **性别年龄**：女'), '缺年龄就只写性别')
})

test('Markdown：有禁忌时才出现「禁忌排查」行', () => {
  const c = fullCase()
  c.exam.contra = ['妊娠']
  const md = caseMarkdown(c)
  assert.ok(md.includes('- **禁忌排查**：⚠ 妊娠'))
})

test('Markdown：默认值不撑节，但一节被填过就连同该节默认值一起输出', () => {
  const c = blankCase()
  c.op.position = '坐位'
  const md = caseMarkdown(c)
  assert.ok(md.includes('## 十一 · 刺灸操作'), '改过体位就该出现这一节')
  assert.ok(md.includes('- **体位**：坐位'))
  assert.ok(md.includes('- **留针行针**：留针20分钟 · 行针2次'), '同节默认值不能只留半节')
  assert.ok(!md.includes('## 十三 · 疗程计划与医嘱'), '没碰过的节仍然不出现')
  assert.ok(!md.includes('## 七 · 经络辨证'), '只有默认「病变层次」的节不该出现')
})

/* ---------------------------------------------------------------- 附图 */

test('附图：只收包内 index_files/ 条目，越界/宿主协议一律丢弃', () => {
  const c = normalizeCase({
    photos: [
      { entry: 'index_files/tongue_ab12cd34.png', caption: '舌象（初诊）' },
      { entry: '../../etc/passwd.png', caption: '路径穿越' },
      { entry: 'wiznote://{g}/index_files/a.png', caption: '宿主协议' },
      { entry: '', caption: '空条目' },
      { entry: 'index_files/x.png', caption: 123 },
      'not-an-object',
    ],
  })
  assert.deepEqual(
    c.photos.map((p) => p.entry),
    ['index_files/tongue_ab12cd34.png', 'index_files/x.png'],
    '只留 index_files/ 下的条目',
  )
  assert.equal(c.photos[0].caption, '舌象（初诊）')
  assert.equal(c.photos[1].caption, '123', '数字型图注按 str 归一为字符串（与其他文本字段同口径）')
  // 归一后的条目必须是相对路径：正文里写进去的就是它
  assert.ok(c.photos.every((p) => !p.entry.includes('://')))
})

test('附图：有图才出现「附 · 图片」附录，且不进 caseText', () => {
  const c = fullCase()
  assert.equal(c.photos.length, 0)
  assert.ok(!caseMarkdown(c).includes('附 · 图片'), '无图不留空附录')

  c.photos = [
    { entry: 'index_files/tongue_ab12cd34.png', caption: '舌象（治疗前）' },
    { entry: 'index_files/local_99aa88bb.jpg', caption: '' },
  ]
  const md = caseMarkdown(c)
  assert.ok(md.includes('## 附 · 图片'))
  assert.ok(md.includes('![舌象（治疗前）](index_files/tongue_ab12cd34.png)'), '图注即 alt')
  assert.ok(md.includes('![](index_files/local_99aa88bb.jpg)'), '无图注也要出图')
  assert.ok(md.indexOf('## 附 · 图片') < md.indexOf('医师签名：'), '附录在落款之前')
  assert.ok(!md.includes('wiznote://'), '正文不许出现宿主协议')

  // caseText 与向导原版逐字一致 ⇒ 不许因为加了图就多一节
  const text = caseText(c)
  assert.ok(!text.includes('图片'), '纯文本输出不含附图')
  assert.equal(text, caseText(fullCase()), '正文纯文本与有无图无关')
})

test('附图：图注里的方括号不会剪断 Markdown 结构', () => {
  const c = blankCase()
  c.photos = [{ entry: 'index_files/a_11112222.png', caption: '舌[象]图' }]
  const md = caseMarkdown(c)
  assert.ok(md.includes('![舌象图](index_files/a_11112222.png)'), '方括号被 imageSnippet 剔掉')
})

/* ---------------------------------------------------------------- 清洗 */

test('清洗：废弃字段被丢弃，structure 只剩白名单', () => {
  const raw = {
    id: 'abc',
    meta: { name: '张三', age: 45, visit: '2' },
    op: { needle: '0.30×40mm', deqi: ['酸'], propMer: 'TE', propTo: '沿经上传', retention: 30 },
  }
  const c = normalizeCase(raw)
  assert.equal(c.id, 'abc')
  assert.equal(c.meta.name, '张三')
  assert.equal(c.meta.age, '45', '数字型文本字段归一为字符串')
  assert.equal(c.meta.visit, 2, '字符串数字归一为整数')
  assert.equal(c.op.retention, 30)
  assert.equal(Object.hasOwn(c.op, 'needle'), false, 'needle 是废弃字段')
  assert.equal(Object.hasOwn(c.op, 'deqi'), false, 'deqi 是废弃字段')
  assert.equal(Object.hasOwn(c.op, 'propMer'), false, 'propMer 是废弃字段')
  assert.equal(Object.hasOwn(c.op, 'propTo'), false, 'propTo 是废弃字段')
  assert.equal(c.schemaVersion, SCHEMA_VERSION)
  // 序列化后再看一遍：白名单必须真的落盘干净
  const json = JSON.stringify(c)
  for (const dead of ['needle', 'deqi', 'propMer', 'propTo']) {
    assert.ok(!json.includes(`"${dead}"`), `落盘 JSON 仍含 ${dead}`)
  }
})

test('清洗：缺失字段补默认值，越界数值被夹住', () => {
  const c = normalizeCase({ meta: { visit: -3 }, op: { retention: 9999, rounds: 99 }, out: { before: 88 } })
  assert.equal(c.meta.visit, 1)
  assert.equal(c.op.retention, 180)
  assert.equal(c.op.rounds, 20)
  assert.equal(c.out.before, 10)
  assert.equal(c.meta.gender, '女', '默认性别')
  assert.equal(c.diff.layer, '经脉', '默认病变层次')
  assert.equal(c.op.moxa, '无')
  assert.equal(c.schemaVersion, SCHEMA_VERSION)
  assert.deepEqual(c.exam.findings, [])
  assert.deepEqual(c.rx.points, [])
})

test('清洗：脏数据不抛，形状错按默认值走', () => {
  for (const junk of [null, undefined, 0, 'x', [], [1, 2], { meta: null }, { exam: { findings: 'nope' } }]) {
    const c = normalizeCase(junk)
    assert.equal(c.schemaVersion, SCHEMA_VERSION)
    assert.ok(c.id.length > 0)
    assert.deepEqual(c.exam.findings, [])
    assert.equal(typeof c.op.retention, 'number')
  }
})

test('清洗：findings / points 里混入非对象项被跳过', () => {
  const c = normalizeCase({
    exam: { findings: [null, 'x', { point: '合谷', mer: 'LI', types: ['压痛'] }] },
    rx: { points: [{ name: '合谷' }, 3] },
  })
  assert.equal(c.exam.findings.length, 1)
  assert.equal(c.exam.findings[0].point, '合谷')
  assert.equal(c.rx.points.length, 1)
  assert.equal(c.rx.points[0].role, '配穴', 'role 缺省为配穴')
  assert.equal(c.rx.points[0].mer, 'EX', 'mer 缺省为经外')
})

test('清洗：id/created 缺失时新生成，已有则保留', () => {
  const a = normalizeCase({})
  const b = normalizeCase({})
  assert.notEqual(a.id, b.id, 'id 不能撞')
  const c = normalizeCase({ id: 'keep-me', created: 1700000000000, updated: 1700000000001 })
  assert.equal(c.id, 'keep-me')
  assert.equal(c.created, 1700000000000)
})

test('清洗：归一后可直接再归一（幂等）', () => {
  const once = normalizeCase(fullCase())
  const twice = normalizeCase(JSON.parse(JSON.stringify(once)))
  assert.deepEqual(twice, once)
})

/* ---------------------------------------------------------------- 进度 */

test('六步进度：空病例全未完成，填满后全完成', () => {
  assert.deepEqual(stepDone(blankCase()), [false, false, false, false, false, false])
  assert.deepEqual(stepDone(fullCase()), [true, true, true, true, true, true])
})

test('六步进度：逐步点亮（边界与向导同口径）', () => {
  const c = blankCase()
  c.meta.name = '李四'
  c.chief.text = '腰痛'
  assert.deepEqual(stepDone(c).slice(0, 2), [false, false], '只差归经依据时第 1 步仍算未完成')
  c.trace.along = '沿足太阳经'
  assert.equal(stepDone(c)[0], true, '分区或循行二者有一即可')
  c.diff.primary = 'BL'
  assert.equal(stepDone(c)[2], false, '有主病经但没有病性 ⇒ 未完成')
  c.diff.natures = ['寒凝']
  assert.equal(stepDone(c)[2], true)
})

/* ---------------------------------------------------------------- 标题 */

test('笔记标题：患者 · 第N诊 · 主诉（截断、去斜杠）', () => {
  const c = fullCase()
  assert.equal(caseTitle(c), '王秀兰 · 第3诊 · 右侧颞部搏动性头痛反复发作')
  c.chief.text = '肩痛/活动受限，上举与后伸均明显受限且夜间加重'
  const t = caseTitle(c)
  assert.ok(!t.includes('/'), '目录名不能含 /')
  assert.ok(t.includes('／'), '斜杠替换为全角')
  assert.ok(t.length <= '王秀兰 · 第3诊 · '.length + 21, '主诉截断到 20 字 + 省略号')
  c.meta.name = ''
  assert.ok(caseTitle(c).startsWith('未命名 · 第3诊'))
})

test('日期用本地时区（不用 toISOString）', () => {
  // 本地 2026-01-01 00:30 在东八区是 UTC 前一天；toISOString 会给出 2025-12-31
  assert.equal(today(new Date(2026, 0, 1, 0, 30)), '2026-01-01')
})

/* ---------------------------------------------------------------- 模板 */

test('空白模板：13 节、两种输出同源', () => {
  const plain = tplText(false)
  const md = tplText(true)
  for (const s of TPL) {
    assert.ok(plain.includes(`【${s[0]} · ${s[1]}】`), '纯文本缺节: ' + s[1])
    assert.ok(md.includes(`## 【${s[0]} · ${s[1]}】`), 'Markdown 缺节: ' + s[1])
  }
  assert.ok(md.startsWith('# 针灸病例记录模板'))
  assert.ok(plain.split('\n').filter((l) => l.startsWith('【')).length === 13)
})

/* ---------------------------------------------------------------- 字典 */

test('字典：形状坏掉时退化为空表，不抛', () => {
  for (const junk of [null, undefined, 'x', 3, [], {}]) {
    const d = normalizeDictSnapshot(junk)
    assert.deepEqual(d.groups, [])
    assert.deepEqual(d.items, [])
    assert.deepEqual(d.meridians, [])
    assert.equal(d.schema_version, 0)
  }
  assert.deepEqual(emptyDict().items, [])
})

test('字典：snake_case 契约（Rust `DictSnapshot` 的 serde 形状）', () => {
  const raw = {
    schema_version: 1,
    seed_version: 'qwen-html-20261113',
    groups: [
      { code: 'region', label: '症状分区', bind_path: 'chief.region', widget: 'select', multi: false, sort: 1, remark: '' },
      { code: 'natures', label: '病性', bind_path: 'diff.natures', widget: 'chips', multi: true, sort: 2, remark: '' },
    ],
    items: [
      { group_code: 'natures', code: 'qizhi', label: '气滞', hint: '', meridians: [], extra: {}, sort: 2, origin: 'seed' },
      { group_code: 'natures', code: 'xueyu', label: '血瘀', hint: '', meridians: [], extra: {}, sort: 1, origin: 'seed' },
      { group_code: 'region', code: 'temple', label: '颞侧 / 偏头 / 耳周', hint: '', meridians: ['TE', 'GB'], extra: {}, sort: 1, origin: 'seed' },
    ],
    meridians: [{ code: 'TE', name: '手少阳三焦经', short: '三焦经', six: 'shaoyang', color: '#0fa3a8', sort: 6 }],
  }
  const d = normalizeDictSnapshot(raw)
  assert.equal(d.schema_version, 1)
  assert.equal(d.seed_version, 'qwen-html-20261113')
  assert.equal(d.groups.length, 2)
  assert.equal(dictGroupByPath(d, 'diff.natures').code, 'natures')
  assert.equal(dictGroupByPath(d, 'diff.natures').multi, true)
  assert.equal(dictGroupByPath(d, 'chief.region').widget, 'select')
  // 选项按 sort 排，不依赖后端顺序
  assert.deepEqual(dictItems(d, 'natures').map((i) => i.code), ['xueyu', 'qizhi'])
})

test('字典：未知 code 降级为 code 本身（不报错、不留空）', () => {
  const d = normalizeDictSnapshot({
    items: [{ group_code: 'natures', code: 'qizhi', label: '气滞' }],
  })
  assert.equal(dictLabel(d, 'natures', 'qizhi'), '气滞')
  assert.equal(dictLabel(d, 'natures', 'my_custom'), 'my_custom', '用户自建/字典缺失 ⇒ 显示 code')
  assert.equal(dictLabel(d, 'natures', ''), '')
  assert.equal(dictLabel(emptyDict(), 'natures', 'qizhi'), 'qizhi', '空字典同样降级')
})

test('字典：label ↔ code 双向可查', () => {
  const d = normalizeDictSnapshot({
    items: [
      { group_code: 'natures', code: 'qizhi', label: '气滞' },
      { group_code: 'natures', code: '血瘀', label: '血瘀' },
    ],
  })
  assert.equal(dictCodeOf(d, 'natures', '气滞'), 'qizhi')
  assert.equal(dictCodeOf(d, 'natures', 'qizhi'), 'qizhi', '本来就是 code 也认')
  assert.equal(dictCodeOf(d, 'natures', '血瘀'), '血瘀', 'label 与 code 同名不歧义')
  assert.equal(dictCodeOf(d, 'natures', '不存在'), '')
})

test('字典：经脉查不到时把 code 当名称', () => {
  const d = normalizeDictSnapshot({ meridians: [{ code: 'TE', name: '手少阳三焦经' }] })
  assert.equal(dictMeridian(d, 'TE').name, '手少阳三焦经')
  assert.equal(dictMeridian(d, 'TE').short, 'TE', 'short 缺失用 code 顶')
  assert.equal(dictMeridian(d, 'ZZ').name, 'ZZ')
  assert.equal(dictMeridian(d, '').name, '未注明')
})

/* ---------------------------------------------------------------- 打印 HTML
 *
 * 打印页是**成稿**，不是草稿：空字段必须整行消失（否则打出一堆只剩标签的空行），
 * 正文里的 `<` 必须转义（否则用户写个「VAS<3」就把表格撕开）。
 * 节结构仍来自 `composeSections()`，所以这里只校验"取哪些行、怎么转义"。
 */

test('打印 HTML：空病例不输出任何空行与空节', async () => {
  const { casePrintHtml } = await import('../src/caseexport.ts')
  const html = casePrintHtml(blankCase())
  assert.ok(html.includes('pc-head'), '页眉恒在')
  assert.ok(html.includes('记录日期'), '落款恒在')
  // 没有任何一行是「有标签没内容」
  assert.equal(/<div class="pc-row"><b>[^<]*<\/b><span><\/span><\/div>/.test(html), false)
  // 空病例**一节都不该打印**：所有字段都是默认值，撑出一节就等于宣称"做过"
  const secs = html.match(/<h2>/g) || []
  assert.equal(secs.length, 0, `空白病例不该打印任何节，实得 ${secs.length}`)
})

test('打印 HTML：正文必须转义，不许把用户输入当标签', async () => {
  const { casePrintHtml } = await import('../src/caseexport.ts')
  const d = blankCase()
  d.meta.name = '张三'
  d.chief.text = 'VAS<3 且 <script>alert(1)</script>'
  const html = casePrintHtml(d)
  assert.equal(html.includes('<script>'), false, '不得出现裸 <script>')
  assert.ok(html.includes('VAS&lt;3'), '小于号被转义')
})

test('打印 HTML：处方与察经进正文，禁忌节带告警标记', async () => {
  const { casePrintHtml } = await import('../src/caseexport.ts')
  const d = blankCase()
  d.meta.name = '李四'
  d.chief.text = '腰痛'
  d.diff.primary = 'BL'
  d.rx.points.push({ name: '肾俞', code: 'BL23', mer: 'BL', role: '主穴', rationale: '' })
  d.exam.findings.push({ point: '委中', mer: 'BL', types: ['压痛'], note: '' })
  d.exam.contra = ['妊娠']
  const html = casePrintHtml(d)
  assert.ok(html.includes('肾俞'), '处方穴名进打印页')
  assert.ok(html.includes('委中'), '察经阳性反应进打印页')
  assert.ok(html.includes('pc-warn'), '有禁忌时该节带告警类名')
})

/* ---------------------------------------------------------------- 目录归属
 *
 * 改患者姓名时标题和目录必须一起变。只 rename 不 move 会留下
 * 「标题是新名字、文件还在旧名字目录」；后端已支持一次原子完成，
 * 这里钉住前端判断「要不要搬家」的纯函数与调用接线。
 */

test('caseLocation：姓名是目录名，未填姓名落病例根目录', () => {
  const d = blankCase()
  assert.equal(caseLocation(d), CASES_ROOT)
  d.meta.name = '  王秀兰  '
  assert.equal(caseLocation(d), `${CASES_ROOT}/王秀兰`, '姓名要 trim，目录不能带空白')
})

test('caseNameFromTitle：从磁盘标题还原姓名', () => {
  assert.equal(caseNameFromTitle('王秀兰 · 第3诊 · 腰痛'), '王秀兰')
  assert.equal(caseNameFromTitle(''), '')
})

test('caseRelocation：只有姓名变化才给新目录', () => {
  const d = blankCase()
  d.meta.name = '李秀兰'
  d.meta.visit = 2
  d.chief.text = '头痛'

  assert.equal(caseRelocation('王秀兰 · 第1诊 · 腰痛', d), `${CASES_ROOT}/李秀兰`)
  // 只改主诉/诊次 ⇒ 不搬，别把用户手动整理到别处的笔记拽回病例根目录
  assert.equal(caseRelocation('李秀兰 · 第1诊 · 腰痛', d), undefined)
  assert.equal(caseRelocation(caseTitle(d), d), undefined)
})

test('病例改名接线：renameNote 必须拿到 caseRelocation 的结果', () => {
  const vue = fs.readFileSync(path.join(HERE, '../src/components/case/CaseStudio.vue'), 'utf8')
  assert.match(
    vue,
    /api\.renameNote\(guid\.value, title, caseRelocation\(noteTitle\.value, d\)\)/,
    '改名保存没传重定位结果 ⇒ 目录会留在旧姓名下',
  )
})

test('nextDistinctName：同名按最小可用序号加在姓名后面', () => {
  assert.equal(nextDistinctName('张三', []), '张三')
  assert.equal(nextDistinctName('张三', ['张三']), '张三1')
  assert.equal(nextDistinctName('张三', ['张三', '张三1']), '张三2')
  assert.equal(nextDistinctName('张三', ['张三', '张三2']), '张三1', '空缺的 1 优先')
  assert.equal(nextDistinctName(' 张三 ', ['张三']), '张三1', '前后空白不进姓名')
})

test('同名二选一接线：失焦检测 + 建篇前询问', () => {
  const form = fs.readFileSync(path.join(HERE, '../src/components/case/CaseForm.vue'), 'utf8')
  const studio = fs.readFileSync(path.join(HERE, '../src/components/case/CaseStudio.vue'), 'utf8')
  assert.match(form, /v-model="doc\.meta\.name"[^>]*@blur="emit\('name-blur'\)"/)
  assert.match(studio, /@name-blur="onNameBlur"/)
  assert.match(studio, /await resolveDuplicateName\(\)/)
  assert.match(studio, /confirmText: '新建同名患者'/)
  assert.match(studio, /cancelText: '老患者续诊'/)
})
