/**
 * 病例（七节模板 v4）+ 病例索引相关纯逻辑单测。
 *
 * ## 这组测试守住什么
 *
 * 1. **七节结构与模板同源** —— `composeSections()` 是唯一的节定义；节标题、选项表
 *    （OPT / 五法 / 对穴）与 `docs/病例页面-复诊对照4.html` 逐项一致，
 *    模板改了而前端没跟上会在这里变红。
 * 2. **三种输出各守各的口径** —— `caseText()` 保留 `＿＿＿＿` 占位（人眼/粘贴）；
 *    `caseMarkdown()` 省略空字段且**不许出现占位符**（写进 `note.md` 进 FTS5）；
 *    `casePrintHtml()` 空节不打印、正文必须转义。
 * 3. **脏数据进不来** —— `case.json` 是用户可达文件，`normalizeCase()` 必须把
 *    `null` / 类型错 / 废弃字段 / 越界数值 / 旧六步-13 节-v3 字段全部吸收，且**不抛**；
 *    旧病例（v3 `exam.tongue/pulse` 字符串、旧禁忌十项、旧开阖枢简称）打开→改→保存全链路可用。
 * 4. **字典降级不报错** —— 未知 code 显示 code 本身（`case_dict.db` 可能缺失、可能落后）。
 *
 * ## 依赖源文件
 *
 * 模板同源测试读 `docs/病例页面-复诊对照4.html`；缺失时**跳过**该测试（其余照跑）——
 * 跳过会打印原因，不会被误读成「通过」。
 */
import { test } from 'node:test'
import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

import {
  MER, EXTRA, ALL_M, REGIONS, QUALITIES, STEPS,
  mName, mShort, mColor, P_INDEX,
} from '../src/case/data.ts'
import { SCHEMA_VERSION, blankCase, normalizeCase, today } from '../src/case/types.ts'
import {
  composeSections, caseText, caseMarkdown, tplText, TPL7, caseTitle, qualityText, canonOrder,
  findingText, rxText, rxMethodText, CASES_ROOT, caseLocation, caseNameFromTitle, caseRelocation,
  nextDistinctName,
} from '../src/case/text.ts'
import { parseQuickFinding } from '../src/case/exam-quick.ts'
import {
  ACTS, NEG_TAGS, OPT, PT_SIGN, DUI_LAYOUT, sortDuiGroup, CASE_SECTIONS,
  MER_IDS, MER_LABELS, MER12_IDS, MER12_LABELS, MER_SELECT, ALL_MER_SELECT, MER_PTS,
  EXTRA_MER_IDS, POINT_METHODS, PM_PH, pmPlaceholder, pointMerOf, pointCodeOf, splitTerms,
  symptomCandidates, symptomPoolOf, NONE_OPTS, DUI_TITLES,
} from '../src/case/options.ts'
import {
  emptyDict, normalizeDictSnapshot, dictGroupByPath, dictItems, dictLabel, dictCodeOf, dictMeridian,
} from '../src/case/dict.ts'
import {
  normalizeQuery, searchPoints, findPointHits, resolvePointName,
} from '../src/case/point-search.ts'
import { matchNamePinyin } from '../src/case/name-pinyin.ts'
import {
  NATIONAL_POINTS, NATIONAL_NAMES, NATIONAL_INDEX, NATIONAL_ALIAS,
} from '../src/case/national-points.ts'
import { POINT_PINYIN } from '../src/case/point-pinyin.ts'
import { PREV_FILL_PATHS, copyPrevFields, hasPrevValue } from '../src/case/prev-fill.ts'

const HERE = path.dirname(fileURLToPath(import.meta.url))
const TEMPLATE_HTML = path.resolve(HERE, '../../docs/病例页面-复诊对照4.html')

/* ---------------------------------------------------------------- 夹具 */

/** 一份「填满」的七节病例，用于断言完整输出 */
function fullCase() {
  const c = blankCase()
  c.meta = { name: '王秀兰', gender: '女', age: '52', occupation: '会计', date: '2026-11-13', visit: 3, doctor: '陈医生' }
  c.chief = { text: '右侧颞部搏动性头痛反复发作' }
  c.history = {
    onset: '2年前因加班劳累后起病',
    nature: ['胀痛', '灼热'],
    factors: '午后加重，静卧稍缓',
    prior: '曾服止痛药',
    accompany: '耳鸣偶作',
    past: '慢性胃炎',
    meds: '曾服布洛芬',
    allergy: ['药物过敏'],
    allergyNote: '青霉素皮试阳性',
    habits: '熬夜',
    menses: '周期规律',
  }
  c.exam = {
    findings: [
      { act: '循推', mer: 'TE', side: '右', tags: ['压痛'], note: '右侧明显', points: [{ name: '外关', sign: '' }], linked: true },
      { act: '审', mer: 'GB', side: '', tags: ['络脉'], note: '血络显现', points: [], linked: false },
    ],
    compare: '右侧显著重于左侧',
    spirit: '有神',
    face: '萎黄',
    body: '适中',
    tongueColor: ['红', '舌尖红', '齿痕'],
    tongueCoat: ['薄白', '黄腻'],
    tongueNote: '舌下络脉稍粗',
    hearing: '语声清晰',
    inquiry: '纳可，寐浅易醒',
    pulse: ['弦', '数'],
    pulseNote: '略数，左关明显',
    contra: [],
    contraAdjust: '',
    pick: { 审: { mer: '', sel: [] }, 循推: { mer: '', sel: [] }, 扪: { mer: '', sel: [] }, 按: { mer: '', sel: [] } },
  }
  c.diff = {
    struct: '少阳枢机不利',
    site: ['经脉'],
    prop: ['气滞', '郁热'],
    course: ['反复发作'],
    other: '伴耳鸣、口苦',
    chronic: '',
    abn: ['TE', 'GB', 'LR'],
    judge: ['多处异常'],
    dir: ['经脉→症候'],
    result: '吻合·可定病变经脉',
    primary: 'TE',
    secondary: ['GB', 'LR'],
    relation: '同名经',
    layer: ['经脉'],
    otherWhy: [],
    map: [{ sym: '偏头痛', mer: 'TE', proof: '循行部位' }],
  }
  c.dx = { tcm: '头痛（少阳经头痛·气郁化热）' }
  c.sel = {
    basis: ['经脉间联系（本经·表里·邻近）'],
    method: '本经',
    detail: ['太阴阳明循环'],
    condition: '主症与察经相符',
    main: 'TE',
    aux: ['GB'],
    side: '右侧',
    why: '手足少阳同病',
  }
  c.rx = {
    points: [
      { name: '率谷', role: '主穴', side: '左' },
      { name: '外关', role: '主穴', side: '双' },
      { name: '太阳', role: '配穴', side: '双' },
    ],
    rationale: '局部取穴，直捣病所',
    combos: ['本经：原合'],
    classes: ['五输·井'],
  }
  c.op = {
    position: '坐位',
    technique: '平补平泻',
    techniques: ['捻转补泻', '迎随补泻'],
    retention: 20,
    rounds: 2,
    moxa: '无',
    moxaDose: '',
    others: ['电针'],
    otherNote: '率谷-风池接电针疏密波',
    incident: '无',
  }
  c.out = {
    before: 7,
    after: 2,
    metric: '头痛VAS',
    frequency: '每周3次减为1次',
    response: '显效',
    examChange: '外关压痛由(+++)减为(+)',
    freq: '每周2次',
    course: '10次/疗程',
    advice: ['情志调摄'],
    adviceNote: '忌熬夜',
    nextFocus: '复察外关压痛',
  }
  return c
}

/* ---------------------------------------------------------------- 常量表 */

test('常量表规模与模板口径一致（防手改/防切片切错）', () => {
  assert.equal(MER.length, 14, '带循行图的经脉：十二经 + 任督')
  assert.equal(EXTRA.length, 6, '无图的奇经：冲/带/阴跷/阳跷/阴维/阳维')
  assert.equal(ALL_M.length, 20, '与字典库 meridian 表 20 行对齐')
  assert.equal(REGIONS.length, 24, '症状分区')
  assert.equal(QUALITIES.length, 8, '症状性质')
  assert.equal(STEPS.length, 6, '旧六步向导定义（data.ts 兼容保留）')
  assert.equal(TPL7.length, 7, '空白模板七节（与电子表单同源）')
  assert.ok(Object.keys(P_INDEX).length >= 150, '穴位索引过小: ' + Object.keys(P_INDEX).length)
  assert.deepEqual([...ACTS], ['切', '循推', '审', '扪', '按'], '五法顺序固定：切、循推、审、扪、按')
  assert.deepEqual(NEG_TAGS, ['无', '无异常'], '阴性记录不入库')
  assert.equal(DUI_LAYOUT.length, 4, '对穴四组：常用 / 本经·表里·同名 / 奇经八脉 / 脏腑气血')
  assert.deepEqual(DUI_LAYOUT.map((g) => g.length), [10, 16, 10, 17])
  assert.deepEqual(DUI_TITLES, ['对穴', '本经·表里·同名', '奇经八脉', '脏腑气血'])
  assert.deepEqual(NONE_OPTS, { contra: '以上均无', allergy: '否认过敏' }, 'v4「无/阴性」互斥选项')
  assert.deepEqual(
    CASE_SECTIONS.map((s) => [s.id, s.no, s.title]),
    [
      ['sec1', '一', '患者信息'],
      ['sec2', '二', '经络诊察'],
      ['sec3', '三', '辨经'],
      ['sec4', '四', '选经'],
      ['sec5', '五', '选穴配穴'],
      ['sec6', '六', '施术方案'],
      ['sec7', '七', '验效复察'],
    ],
  )
  assert.equal(MER_SELECT.length, 14, '极速录入经脉下拉：十二经 + 任督')
  assert.equal(ALL_MER_SELECT.length, 20, '含奇经的下拉（对接总表 / 异常经脉）')
})

test('常用对穴按第一穴名拼音升序（同第一穴按第二穴名）', () => {
  const key = (name) => POINT_PINYIN[name]?.full[0] ?? name
  for (const [gi, group] of DUI_LAYOUT.entries()) {
    assert.deepEqual(group, sortDuiGroup(group), `第 ${gi + 1} 组对穴显示顺序未按首穴名排序`)
    for (let i = 1; i < group.length; i++) {
      const a = group[i - 1], b = group[i]
      const c = key(a[0]).localeCompare(key(b[0])) || key(a[1]).localeCompare(key(b[1]))
      assert.ok(c <= 0, `第 ${gi + 1} 组 ${a.join('＋')} 应排在 ${b.join('＋')} 之前`)
    }
  }
})

test('与模板 v4 同源：七节标题 / 选项表 / 对穴（读模板，缺失则跳过）', (t) => {
  if (!fs.existsSync(TEMPLATE_HTML)) {
    t.skip('模板不在: ' + TEMPLATE_HTML)
    return
  }
  const html = fs.readFileSync(TEMPLATE_HTML, 'utf8')

  // 七节标题：`<header><span class="no">一</span><h2>患者信息</h2></header>`
  const secs = [...html.matchAll(/<header><span class="no">([^<]+)<\/span><h2>([^<]+)<\/h2><\/header>/g)]
    .map((m) => [m[1], m[2]])
  assert.deepEqual(secs, composeSections(blankCase()).map((s) => [s.no, s.t]), '七节标题 / 节序必须与模板一致')

  // 选项表整段在模板内联脚本里，是纯数据 —— 直接在 node 里求值与前端导出逐项比
  const from = html.indexOf('const ACTS = ')
  const to = html.indexOf('const BIND_CHIPS = ')
  assert.ok(from >= 0 && to > from, '模板选项表切片失败')
  const T = new Function(
    `${html.slice(from, to)}\nreturn { ACTS, NEG_TAGS, MER, MER_EXTRA, PT_SIGN, OPT, POINT_METHODS, PM_PH, DUI_LAYOUT }`,
  )()

  assert.deepEqual([...ACTS], T.ACTS)
  assert.deepEqual(NEG_TAGS, T.NEG_TAGS)
  assert.deepEqual(PT_SIGN, T.PT_SIGN, '五法穴位「指下/反应」下拉')
  // mer 列表随 data.ts 的经脉表顺序（生成文件，十二经顺序与模板手写表不同），只比成员；
  // spirit 在模板里是硬编码 select（不经 OPT），App 才进 OPT —— 剔除后单独钉契约
  const normOpt = (o) => {
    const { spirit, ...rest } = o
    return { ...rest, mer: [...o.mer].sort() }
  }
  assert.deepEqual(normOpt(OPT), normOpt(T.OPT), 'OPT 必须与模板逐项一致')
  assert.deepEqual(OPT.spirit, ['有神', '少神', '呆滞'])
  assert.match(
    html,
    /<select class="inp" data-bind="exam\.spirit"><option value="">选择…<\/option><option>有神<\/option><option>少神<\/option><option>呆滞<\/option><\/select>/,
    '模板「神」下拉选项必须与 OPT.spirit 同词',
  )
  assert.deepEqual(POINT_METHODS, T.POINT_METHODS, '逐穴刺法选项必须与模板逐项一致')
  assert.deepEqual(PM_PH, T.PM_PH, '逐穴刺法操作占位必须与模板逐项一致')
  assert.equal(pmPlaceholder('点刺'), '如：点刺 3～5 点，挤出微血，不留针')
  assert.equal(pmPlaceholder(''), '操作 / 剂量（如：点刺3～5点；温针灸2壮）', '未选刺法用通用占位')
  assert.deepEqual(DUI_LAYOUT, T.DUI_LAYOUT, '对穴四组必须与模板逐项一致')

  // 经脉 chip 显示名：模板用短名（手太阴肺 / 胆经…），不带「经」字
  const names = (ids) => ids.map((id) => MER_LABELS[id]).sort()
  assert.deepEqual(names(MER12_IDS), T.MER.map((p) => p[1]).sort(), '十二经 + 任督 chip 显示名')
  assert.deepEqual(names(EXTRA_MER_IDS), T.MER_EXTRA.map((p) => p[1]).sort(), '奇经 chip 显示名')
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

test('姓名拼音：简拼 zjm 精确命中张建民（rank 0），全拼/大写/分隔符同效', () => {
  assert.equal(matchNamePinyin('张建民', 'zjm'), 0)
  assert.equal(matchNamePinyin('张建民', 'zhangjianmin'), 0)
  assert.equal(matchNamePinyin('张建民', 'ZJM'), 0)
  assert.equal(matchNamePinyin('张·建民', 'zjm'), 0) // 分隔符不影响
})

test('姓名拼音：拼满整名的混拼 zhangjm 也算精确（rank 0），拼到一半 zhangj 算前缀（rank 1），中段 jianmin 算包含（rank 2）', () => {
  assert.equal(matchNamePinyin('张建民', 'zhangjm'), 0)
  assert.equal(matchNamePinyin('张建民', 'zhangj'), 1)
  assert.equal(matchNamePinyin('张建民', 'zj'), 1) // zh + j 的前缀形态
  assert.equal(matchNamePinyin('张建民', 'jianmin'), 2)
})

test('姓名拼音：数字目录名照常参与（张三1），简拼 zs1 精确、zs 为前缀', () => {
  assert.equal(matchNamePinyin('张三1', 'zs1'), 0)
  assert.equal(matchNamePinyin('张三1', 'zhangsan1'), 0)
  assert.equal(matchNamePinyin('张三1', 'zs'), 1)
  assert.equal(matchNamePinyin('张三1', 'z'), 1)
})

test('姓名拼音：姓氏异读任选其一如 曾 zeng/ceng、单 shan；生僻外文/乱串不误报', () => {
  assert.equal(matchNamePinyin('曾国藩', 'zeng'), 1)
  assert.equal(matchNamePinyin('曾国藩', 'ceng'), 1)
  assert.equal(matchNamePinyin('单田芳', 'shan'), 1)
  assert.equal(matchNamePinyin('单田芳', 'dan'), 1)
  assert.equal(matchNamePinyin('张建民', 'www'), -1)
  assert.equal(matchNamePinyin('张建民', 'wjm'), -1) // w 不在任一读音首字母
  assert.equal(matchNamePinyin('', 'zjm'), -1)
  assert.equal(matchNamePinyin('张建民', ''), -1)
})

test('姓名拼音：重名/重拼不打架 —— 张建民 与 张建民1 都能被 zjm 找到，精确者排前', () => {
  const names = ['张建民1', '张建民']
  const ranked = names
    .map((n) => ({ n, r: matchNamePinyin(n, 'zjm') }))
    .filter((x) => x.r >= 0)
    .sort((a, b) => a.r - b.r)
    .map((x) => x.n)
  assert.deepEqual(ranked, ['张建民', '张建民1'])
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

/* ---------------------------------------------------------------- 七节结构 */

test('七节结构与节序：一患者信息 … 七验效复察', () => {
  const S = composeSections(blankCase())
  assert.equal(S.length, 7)
  assert.deepEqual(S.map((s) => s.no), ['一', '二', '三', '四', '五', '六', '七'])
  assert.deepEqual(
    S.map((s) => s.t),
    ['患者信息', '经络诊察', '辨经', '选经', '选穴配穴', '施术方案', '验效复察'],
  )
  assert.deepEqual(S.map((s) => s.k), [1, 2, 3, 4, 5, 6, 7], '节序即向导步序')
  assert.deepEqual(
    S.filter((s) => s.custom).map((s) => [s.k, s.custom]),
    [[2, 'findings'], [5, 'rx']],
    '只有「二 经络诊察」与「五 选穴配穴」是列表节',
  )
  // 目录条与节定义同源（CASE_SECTIONS 是 CaseStudio 顶部目录用的镜像）
  assert.deepEqual(
    CASE_SECTIONS.map((s) => [s.no, s.title]),
    S.map((s) => [s.no, s.t]),
  )
})

test('症状性质补病性', () => {
  assert.equal(qualityText('胀痛'), '胀痛（气滞）')
  assert.equal(qualityText('不存在的性质'), '不存在的性质')
})

/* ---------------------------------------------------------------- 穴位查表（验效/处方输出用） */

test('穴位查经/查代码：经外与未知穴落 EX', () => {
  assert.deepEqual([pointCodeOf('率谷'), pointMerOf('率谷')], ['GB8', 'GB'])
  assert.deepEqual([pointCodeOf('外关'), pointMerOf('外关')], ['TE5', 'TE'])
  assert.deepEqual([pointCodeOf('太阳'), pointMerOf('太阳')], ['EX-HN5', 'EX'])
  assert.deepEqual([pointCodeOf('不存在穴'), pointMerOf('不存在穴')], ['EX', 'EX'])
})

test('MER_PTS：每经穴名按国标表反查回本经', () => {
  assert.equal(Object.keys(MER_PTS).length, 14)
  assert.equal(MER_PTS.LU.length, 11)
  for (const [mer, names] of Object.entries(MER_PTS)) {
    assert.ok(names.length > 0, `${mer} 应有穴位`)
    for (const n of names) assert.equal(pointMerOf(n), mer, `${n} 应属 ${mer}`)
  }
})

test('splitTerms：自由文本按中英文标点/空白切回条目', () => {
  assert.deepEqual(splitTerms('脉浮紧、脉弦细；脉数'), ['脉浮紧', '脉弦细', '脉数'])
  assert.deepEqual(splitTerms('淡红舌，薄白苔 齿痕舌'), ['淡红舌', '薄白苔', '齿痕舌'])
  assert.deepEqual(splitTerms(''), [])
})

test('symptomCandidates：从主诉/起病经过抽症状短语，滤时间诊治叙述并保序去重', () => {
  // 真实病例句型（docs/病例示例1.txt）：一句多症，混有日期、检查、治疗与面积描述
  const onset = '自去年开始双侧小腿正面出现小片红疹，伴随瘙痒，夜晚加重，自行涂抹激素软膏，症状有所缓解。' +
    '今年4月，红疹复发并开始扩散，面积约巴掌大小。5月骑电动车摔倒，X射线检查无明显骨折，' +
    '右侧大腿外侧出现大面积瘀斑，有明显红肿，数日后红肿未消，且小腿红疹加重，' +
    '面积扩大到整个小腿前侧，并伴有持续瘙痒，就诊时有抓破痕迹。'
  assert.deepEqual(symptomCandidates('双侧小腿红疹瘙痒反复发作2年', onset), [
    '双侧小腿红疹瘙痒反复发作',
    '双侧小腿正面小片红疹',
    '瘙痒',
    '夜晚加重',
    '右侧大腿外侧大面积瘀斑',
    '红肿',
    '红肿未消',
    '小腿红疹加重',
  ])

  // 真实病例句型（docs/病例示例2.txt）：分号/顿号混排
  assert.deepEqual(
    symptomCandidates(
      '面部中重度痤疮，病程10年。',
      '长期便秘，既往一周一行，治疗时约每周2次；伴月经不调，咽喉常有不适，脾胃偏弱、纳食不多，睡眠多梦。',
    ),
    ['面部中重度痤疮', '长期便秘', '月经不调', '咽喉常有不适', '脾胃偏弱', '纳食不多', '睡眠多梦'],
  )

  // 自定义症状回流：已录入对接总表的 sym 保持顺序并去重
  assert.deepEqual(symptomCandidates('纳差、便溏', '便溏', '纳差', '  '), ['纳差', '便溏'])
  assert.deepEqual(symptomCandidates('', null, undefined), [])
  assert.ok(symptomCandidates(Array.from({ length: 30 }, (_, i) => `症状${i}`).join('，')).length <= 24)
})

test('symptomCandidates：括注里的「手术」等噪声不连坐症状（耳闷(手术后多年)→耳闷），尾标破折号剥净', () => {
  // 真机反馈：主诉有「耳闷(手术后多年)」，辨经候选里却没有耳闷（手术命中噪声表整段被丢）
  assert.deepEqual(
    symptomCandidates('耳闷(手术后多年)。前额涨晕－。右胯酸痛－。前列腺增生。'),
    ['耳闷', '前额涨晕', '右胯酸痛', '前列腺增生'],
  )
  // 全角/半角括号、未闭合括号、括注含时间/治疗词均不误杀主体症状
  assert.deepEqual(symptomCandidates('耳闷（手术后多年）'), ['耳闷'])
  assert.deepEqual(symptomCandidates('耳鸣(左耳'), ['耳鸣'])
  assert.deepEqual(symptomCandidates('高血压(口服药物)，头晕'), ['高血压', '头晕'])
  // 纯括注段（剥完为空）不产出候选；括注里的症状描述不替代主体
  assert.deepEqual(symptomCandidates('（手术后多年）。'), [])
  assert.deepEqual(symptomCandidates('头痛(夜间加重)'), ['头痛'])
})

test('symptomCandidates：长度上限 20——13 字症候短句仍入候选，超长整句仍被过滤，两端同口径', () => {
  // 真机反馈（王明建第2诊）：起病经过「左脚好转。右腿上外侧上台阶或骑车时疼。」
  // 主症 13 字 > 旧上限 12 被整段静默丢弃 ⇒ 辨经「对接与旁证」候选池里找不到该输入
  assert.deepEqual(
    symptomCandidates('左脚扭伤多年痛', '左脚好转。右腿上外侧上台阶或骑车时疼。'),
    ['左脚扭伤多年痛', '左脚好转', '右腿上外侧上台阶或骑车时疼'],
  )
  // 上限仍须挡住无标点、无噪声词的整句叙述（22 字）
  assert.deepEqual(symptomCandidates('夜间平卧时双侧小腿外侧自膝下至足踝部持续发凉'), [])
  // 跨端契约：桌面与鸿蒙两处常量必须一字不差
  const get = (s) => (s.match(/const SYMPTOM_MAX_LEN = (\d+)/) || [])[1]
  const desk = fs.readFileSync(path.join(HERE, '../src/case/options.ts'), 'utf8')
  assert.equal(get(desk), '20', '桌面端 SYMPTOM_MAX_LEN')
  const hm = path.resolve(HERE, '../../harmony/entry/src/main/ets/case/options.ts')
  if (fs.existsSync(hm)) assert.equal(get(fs.readFileSync(hm, 'utf8')), get(desk), '鸿蒙端须与桌面同口径')
})

test('symptomPoolOf：舌质/舌苔/补充纳入候选池，与辨经/验效共用同一口径', () => {
  const c = blankCase()
  c.chief.text = '双小腿红疹瘙痒2年'
  c.history.onset = '遇寒加重，夜晚瘙痒；乏力、纳差'
  // 注意：候选池有最短 2 字过滤 —— 单字舌色（淡 / 红 / 暗）不会进池，胖大 / 齿痕等两字词进池
  c.exam.tongueColor = ['淡白', '胖大', '齿痕']
  c.exam.tongueCoat = ['白腻']
  c.exam.tongueNote = '津液少'
  c.history.factors = '劳累后加重'
  c.diff.other = '便溏'
  c.diff.map = [{ sym: '抓痕', mer: 'SP', proof: '循行部位' }]
  assert.deepEqual(symptomPoolOf(c), [
    '双小腿红疹瘙痒',
    '遇寒加重', '夜晚瘙痒',
    '乏力', '纳差',
    '淡白', '胖大', '齿痕',
    '白腻', '津液少',
    '劳累后加重', '便溏', '抓痕',
  ])
})

test('辨经对接总表：症状候选池点选填入 + 新增行沿用上一行经脉与旁证', () => {
  const src = fs.readFileSync(path.join(HERE, '../src/components/case/DiffSection.vue'), 'utf8')
  assert.match(src, /import\s*\{[\s\S]*?symptomPoolOf[\s\S]*?\}\s*from '\.\.\/\.\.\/case\/options\.ts'/, '候选池须复用统一口径')
  assert.match(src, /const symCandidates = computed\(\(\) => symptomPoolOf\(props\.doc\)\)/, '须用 symptomPoolOf(props.doc)')
  assert.match(src, /v-for="s in symCandidates"[\s\S]*?@click="pickSym\(s\)"/, '候选 chip 须可点选填入')
  assert.match(src, /const mer = mapMer\.v \|\| \(last \? last\.mer : ''\)/, '新增行须沿用上一行经脉')
  assert.match(src, /const proof = mapProof\.v \|\| \(last \? last\.proof : ''\)/, '新增行须沿用上一行旁证')
})

test('验效复察评分指标：与症状候选池同样列出可选项', () => {
  const src = fs.readFileSync(path.join(HERE, '../src/components/case/CaseForm.vue'), 'utf8')
  assert.match(src, /const metricCandidates = computed\(/, '须有评分指标候选 computed')
  assert.ok(src.includes('symptomPoolOf(props.doc)'), '评分指标须复用症状候选池口径')
  assert.match(src, /v-for="s in metricCandidates"[\s\S]*?@click="pickMetric\(s\)"/, '评分指标候选须可点选填入')
})

test('findingText / rxText：列表行只此一处拼装，纯文本与 Markdown 共用', () => {
  const c = blankCase()
  c.exam.findings = [
    { act: '循推', mer: 'TE', side: '右', tags: ['压痛', '结节'], note: '右侧明显', points: [{ name: '外关', sign: '结块' }], linked: true },
    { act: '切', mer: '', side: '', tags: ['洪大·实'], note: '', points: [], linked: false },
  ]
  assert.equal(findingText(c, 0), '循推（手少阳三焦经） · 右 · 主症相关：压痛、结节 · 外关·结块 · 右侧明显')
  assert.equal(findingText(c, 1), '切：洪大·实')

  c.rx.points = [
    { name: '率谷', role: '主穴', side: '左' },
    { name: '太阳', role: '配穴', side: '' },
    { name: '不存在穴', role: '反应点', side: '双' },
    { name: '大椎', role: '配穴', side: '—' },
    { name: '足三里', role: '主穴', side: '双', method: '温针灸', note: '针后温针灸 2 壮' },
    { name: '身柱', role: '配穴', side: '', method: '点刺', note: '' },
    { name: '曲池', role: '配穴', side: '右', method: '', note: '悬灸 10 分钟' },
  ]
  assert.equal(rxText(c, 0), '率谷 GB8（胆经·主穴·左）')
  assert.equal(rxText(c, 1), '太阳 EX-HN5（经外·配穴）', '缺 side 不留空 ·')
  assert.equal(rxText(c, 2), '不存在穴（经外·反应点·双）', '无国标代码不输出占位')
  assert.equal(rxText(c, 3), '大椎 GV14（督脉·配穴）', 'side 为 — 视作无侧别')
  assert.equal(rxText(c, 4), '足三里 ST36（胃经·主穴·双）·温针灸（针后温针灸 2 壮）', '逐穴刺法 + 操作剂量')
  assert.equal(rxText(c, 5), '身柱 GV12（督脉·配穴）·点刺', '只选刺法时只带刺法')
  assert.equal(rxText(c, 6), '曲池 LI11（大肠经·配穴·右）·悬灸 10 分钟', '未选刺法只有操作说明')
  assert.equal(
    rxMethodText(c),
    '足三里·温针灸（针后温针灸 2 壮）；身柱·点刺；曲池（悬灸 10 分钟）',
    '六节逐穴刺法只列指定过的穴',
  )
  assert.equal(rxMethodText(blankCase()), '', '没有逐穴刺法时为空')
})

test('逐穴刺法：进六节文本（纯文本 / Markdown / 打印），随处方行一起输出', async () => {
  const c = blankCase()
  c.rx.points = [
    { name: '足三里', role: '主穴', side: '双', method: '温针灸', note: '针后温针灸 2 壮' },
    { name: '身柱', role: '配穴', side: '', method: '点刺', note: '3～5 点，挤出微血' },
    { name: '合谷', role: '配穴', side: '右', method: '', note: '' },
  ]
  const sec6 = composeSections(c).find((s) => s.t === '施术方案')
  assert.equal(
    sec6.lines.find(([k]) => k === '逐穴刺法')[1],
    '足三里·温针灸（针后温针灸 2 壮）；身柱·点刺（3～5 点，挤出微血）',
  )
  assert.ok(caseText(c).includes('  逐穴刺法：足三里·温针灸（针后温针灸 2 壮）；身柱·点刺（3～5 点，挤出微血）'))
  assert.ok(caseText(c).includes('◈ 足三里 ST36（胃经·主穴·双）·温针灸（针后温针灸 2 壮）'))
  const md = caseMarkdown(c)
  assert.ok(md.includes('逐穴刺法'), 'Markdown 六节含逐穴刺法')
  assert.ok(md.includes('足三里·温针灸（针后温针灸 2 壮）'))
  const { casePrintHtml } = await import('../src/caseexport.ts')
  const html = casePrintHtml(c)
  assert.ok(html.includes('逐穴刺法'), '打印六节含逐穴刺法')
  assert.ok(html.includes('身柱·点刺'), '打印逐穴刺法含身柱点刺')
  // 未指定刺法的穴位不撑出「逐穴刺法」行
  const onlyPlain = blankCase()
  onlyPlain.rx.points = [{ name: '合谷', role: '主穴', side: '双', method: '', note: '' }]
  assert.equal(rxMethodText(onlyPlain), '')
})

/* ---------------------------------------------------------------- 纯文本 */

test('纯文本：空病例保留七节标题与 ＿＿＿＿ 占位', () => {
  const t = caseText(blankCase())
  const lines = t.split('\n')
  assert.equal(lines[0], '针灸医案（经络辨证）')
  assert.equal(lines[1], '═'.repeat(30))
  for (const s of composeSections(blankCase())) {
    assert.ok(t.includes(`【${s.no} · ${s.t}】`), `缺节标题: ${s.t}`)
  }
  assert.equal((t.match(/^【. · .+】$/gm) || []).length, 7, '纯文本恰好七节')
  assert.ok(t.includes('  姓名：＿＿＿＿'), '空字段必须是全角占位')
  assert.ok(t.includes('  ◈ ＿＿＿＿'), '空列表节必须有占位行')
  assert.ok(t.trimEnd().endsWith('医师签名：＿＿＿＿ · ' + blankCase().meta.date))
})

test('纯文本：完整病例逐项落位', () => {
  const c = fullCase()
  const t = caseText(c)
  // 一 患者信息
  assert.ok(t.includes('  姓名：王秀兰'))
  assert.ok(t.includes('  性别：女'))
  assert.ok(t.includes('  年龄：52岁'))
  assert.ok(t.includes('  职业/生活状态：会计'))
  assert.ok(t.includes('  诊次：第3诊'))
  assert.ok(t.includes('  就诊日期：2026-11-13'))
  assert.ok(t.includes('  主诉：右侧颞部搏动性头痛反复发作'))
  assert.ok(t.includes('  起病情况：2年前因加班劳累后起病'))
  assert.ok(t.includes('  主症性质：胀痛、灼热'))
  assert.ok(t.includes('  加重/缓解因素：午后加重，静卧稍缓'))
  assert.ok(t.includes('  诊疗经过：曾服止痛药'))
  assert.ok(t.includes('  伴随症状：耳鸣偶作'))
  assert.ok(t.includes('  既往史：慢性胃炎'))
  assert.ok(t.includes('  用药史：曾服布洛芬'))
  assert.ok(t.includes('  过敏史：药物过敏；青霉素皮试阳性'))
  assert.ok(t.includes('  嗜好：熬夜'))
  assert.ok(t.includes('  月经/婚育史：周期规律'))
  assert.ok(t.includes('  神：有神'))
  assert.ok(t.includes('  面色：萎黄'))
  assert.ok(t.includes('  形体：适中'))
  assert.ok(t.includes('  舌质：红、舌尖红、齿痕'))
  assert.ok(t.includes('  舌苔：薄白、黄腻'))
  assert.ok(t.includes('  舌象补充：舌下络脉稍粗'))
  assert.ok(t.includes('  闻诊：语声清晰'))
  assert.ok(t.includes('  问诊：纳可，寐浅易醒'))
  assert.ok(t.includes('  脉象：数、弦'), '多选按词表顺序归一输出（词表序：…数、弦…），不随点选先后漂移')
  assert.ok(t.includes('  兼脉/脉象补充：略数，左关明显'))
  assert.ok(t.includes('  禁忌筛查：已排查，未见特殊禁忌'))
  // 二 经络诊察（五法 finding 行）
  assert.ok(t.includes('  ◈ 循推（手少阳三焦经） · 右 · 主症相关：压痛 · 外关 · 右侧明显'))
  assert.ok(t.includes('  ◈ 审（足少阳胆经）：络脉 · 血络显现'))
  assert.ok(!t.includes('左右对比'), 'v4 已删「左右对比」格（遗留字段不渲染）')
  // 三 辨经
  assert.ok(t.includes('  症候结构：少阳枢机不利'))
  assert.ok(t.includes('  病位：经脉'))
  assert.ok(t.includes('  病性：气滞、郁热'))
  assert.ok(t.includes('  异常经脉：手少阳三焦经、足厥阴肝经、足少阳胆经'), '多选按经脉词表序输出（TE→LR→GB）')
  assert.ok(t.includes('  对接与旁证：偏头痛 → 手少阳三焦经（循行部位）'))
  assert.ok(t.includes('  病变经脉：手少阳三焦经'))
  assert.ok(t.includes('  受累经脉：足厥阴肝经、足少阳胆经'), '多选按经脉词表序输出（LR→GB）')
  assert.ok(t.includes('  病变层次：经脉'))
  assert.ok(t.includes('  中医诊断：头痛（少阳经头痛·气郁化热）'))
  assert.ok(!t.includes('病机'), '辨经结论只留中医诊断（病机一句话已并入）')
  assert.ok(!t.includes('西医'), '西医参考诊断已删')
  // 四 选经
  assert.ok(t.includes('  主经：手少阳三焦经'))
  assert.ok(t.includes('  辅经：足少阳胆经'))
  assert.ok(!t.includes('治法：') && !t.includes('治疗目标'), '选经「治法与目标」已删')
  // 五 选穴配穴
  assert.ok(t.includes('  配穴法：本经：原合'))
  assert.ok(t.includes('  方义：局部取穴，直捣病所'))
  assert.ok(t.includes('  ◈ 率谷 GB8（胆经·主穴·左）'))
  assert.ok(t.includes('  ◈ 外关 TE5（三焦经·主穴·双）'))
  assert.ok(t.includes('  ◈ 太阳 EX-HN5（经外·配穴·双）'))
  // 六 施术方案
  assert.ok(t.includes('  体位：坐位'))
  assert.ok(t.includes('  补泻手法：平补平泻'))
  assert.ok(t.includes('  手法：捻转补泻、迎随补泻'))
  assert.ok(t.includes('  留针：20分钟'))
  assert.ok(t.includes('  行针：2次'))
  assert.ok(t.includes('  灸法：无'))
  assert.ok(t.includes('  其他疗法：电针'))
  assert.ok(t.includes('  参数/操作说明：率谷-风池接电针疏密波'))
  // 七 验效复察
  assert.ok(t.includes('  评分指标：头痛VAS'))
  assert.ok(t.includes('  VAS评分：针前 7 → 针后 2（↓5）'))
  assert.ok(t.includes('  综合疗效：显效'))
  assert.ok(t.includes('  医嘱：情志调摄；忌熬夜'))
  assert.ok(t.includes('  下次复诊察经重点：复察外关压痛'))
  assert.ok(t.endsWith('医师签名：陈医生 · 2026-11-13\n'))
  // 旧 13 节字段不残留
  assert.ok(!t.includes('放射路线'), '旧六步字段不进七节正文')
})

test('纯文本：VAS 持平与加重各有写法', () => {
  const c = fullCase()
  c.out.before = 5
  c.out.after = 5
  assert.ok(caseText(c).includes('  VAS评分：针前 5 → 针后 5（持平）'))
  c.out.after = 8
  assert.ok(caseText(c).includes('  VAS评分：针前 5 → 针后 8（↑3）'))
})

test('纯文本：禁忌项加 ⚠ 且「一 患者信息」节被标记', () => {
  const c = fullCase()
  c.exam.contra = ['妊娠', '晕针史']
  const t = caseText(c)
  assert.ok(t.includes('  禁忌筛查：⚠ 妊娠、晕针史'))
  assert.equal(composeSections(c).find((s) => s.no === '一').warn, true)
  assert.equal(composeSections(fullCase()).find((s) => s.no === '一').warn, false)
})

/* ---------------------------------------------------------------- Markdown */

test('Markdown：空病例不产出空标题、不留占位符', () => {
  const md = caseMarkdown(blankCase())
  assert.ok(!md.includes('＿＿＿＿'), 'note.md 里不许出现占位符')
  assert.ok(!md.includes('＿＿'), 'note.md 里不许出现占位符')
  assert.ok(!md.includes('已排查，未见特殊禁忌'), '默认值不算记录内容')
  assert.ok(md.startsWith('# 针灸医案（经络辨证）'))
  assert.ok(md.includes('记录日期：' + blankCase().meta.date), '无医师时落款退成记录日期')
  // 空病例一节都没有：默认值（性别女 / 留针 / VAS 0）不该把任何节撑起来
  const heads = md.split('\n').filter((l) => l.startsWith('## '))
  assert.deepEqual(heads, [], '空白草稿不该产出任何空标题')
})

test('Markdown：完整病例七节齐全，且是真标题层级', () => {
  const md = caseMarkdown(fullCase())
  const heads = md.split('\n').filter((l) => l.startsWith('## '))
  assert.equal(heads.length, 7)
  assert.equal(heads[0], '## 一 · 患者信息')
  assert.equal(heads[1], '## 二 · 经络诊察')
  assert.equal(heads[6], '## 七 · 验效复察')
  assert.ok(md.includes('- **姓名**：王秀兰'))
  assert.ok(md.includes('- **病变经脉**：手少阳三焦经'))
  assert.ok(md.includes('- ◈ 循推（手少阳三焦经） · 右 · 主症相关：压痛 · 外关 · 右侧明显'))
  assert.ok(md.includes('- ◈ 率谷 GB8（胆经·主穴·左）'))
  assert.ok(md.includes('医师签名：陈医生 · 2026-11-13'))
  assert.ok(!md.includes('\n\n\n'), '不连续空行')
})

test('Markdown：多行自由文本被压成单行（不让换行打断列表）', () => {
  const c = fullCase()
  c.history.onset = '第一行\n第二行\n\n第三行'
  const md = caseMarkdown(c)
  assert.ok(md.includes('- **起病情况**：第一行 第二行 第三行'))
  assert.ok(!md.includes('第一行\n第二行'))
})

test('Markdown：缺年龄时不留 `＿岁` 占位', () => {
  const c = blankCase()
  c.meta.name = '王秀兰'
  const md = caseMarkdown(c)
  assert.ok(!md.includes('＿'), 'note.md 里不许出现占位符')
  assert.ok(!md.includes('岁'), '缺年龄不出现年龄行')
  assert.ok(md.includes('- **性别**：女'), '同节默认值随被填过的节一起输出')
})

test('Markdown：有禁忌时才出现「禁忌筛查」行', () => {
  const c = fullCase()
  c.exam.contra = ['妊娠']
  const md = caseMarkdown(c)
  assert.ok(md.includes('- **禁忌筛查**：⚠ 妊娠'))
  assert.ok(!caseMarkdown(fullCase()).includes('禁忌筛查'))
})

test('Markdown：默认值不撑节，但一节被填过就连同该节默认值一起输出', () => {
  const c = blankCase()
  c.op.position = '坐位'
  const md = caseMarkdown(c)
  assert.ok(md.includes('## 六 · 施术方案'), '填过体位就该出现这一节')
  assert.ok(md.includes('- **体位**：坐位'))
  assert.ok(!md.includes('## 七 · 验效复察'), '没碰过的节仍然不出现')
  assert.ok(!md.includes('## 四 · 选经'), '没碰过的节仍然不出现')

  const d = blankCase()
  d.meta.name = '王秀兰'
  const md2 = caseMarkdown(d)
  assert.ok(md2.includes('## 一 · 患者信息'))
  assert.ok(md2.includes('- **性别**：女'), '被填过的节连默认字段一起输出')
  assert.ok(!md2.includes('已排查，未见特殊禁忌'), '唯一的显式例外：无禁忌不写禁忌行')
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

  // 附图是附录：纯文本输出不含图片，且与有无图无关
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
  assert.deepEqual(c.diff.layer, [], '默认病变层次为空数组')
  assert.equal(c.op.moxa, '', '灸法默认未选')
  assert.equal(c.schemaVersion, SCHEMA_VERSION)
  assert.deepEqual(c.exam.findings, [])
  assert.deepEqual(c.rx.points, [])
})

test('清洗：留针默认20分钟 / 行针默认1次，仍可留空（空串），显式 0 保留、负数夹到 0', () => {
  const blank = blankCase()
  assert.equal(blank.op.retention, 20, '留针默认20分钟')
  assert.equal(blank.op.rounds, 1, '行针默认1次')
  const c = normalizeCase({ op: { retention: 0, rounds: -5 } })
  assert.equal(c.op.retention, 0)
  assert.equal(c.op.rounds, 0)
  const n = normalizeCase({ op: { retention: '30', rounds: '' } })
  assert.equal(n.op.retention, 30)
  assert.equal(n.op.rounds, '')
})

test('清洗：旧六步 / 13 节字段只读迁入七节模型，不丢文本', () => {
  const c = normalizeCase({
    history: { triggers: ['受寒', '劳累'], worse: '遇冷加重', better: '得温缓解' },
    diff: { natures: ['寒凝'], layer: '经脉' },
    tx: { principle: '温经散寒' },
    plan: { freq: '隔日1次', course: '2周', advice: ['避风寒'], adviceNote: '注意保暖', nextFocus: '复察' },
    exam: {
      findings: [
        { point: '合谷', mer: 'LI', types: ['压痛'] },
        { point: '手三里', mer: 'LI', types: ['结节'] },
        { point: '太冲', mer: 'LR', types: ['温度偏低'] },
        { point: '曲池', mer: 'LI', types: ['色泽改变'] },
      ],
    },
    rx: {
      points: [
        { name: '合谷', code: 'LI4', mer: 'LI', role: '主穴', rationale: '面口合谷收', side: '左' },
        { name: '太冲' },
      ],
    },
  })
  // 旧 history
  assert.equal(c.history.onset, '诱因：受寒、劳累')
  assert.equal(c.history.factors, '加重：遇冷加重；缓解：得温缓解')
  // 旧 diff / tx
  assert.deepEqual(c.diff.prop, ['寒凝'])
  assert.deepEqual(c.diff.layer, ['经脉'])
  assert.equal(Object.hasOwn(c.sel, 'principle'), false, 'tx.principle 随「治法与目标」删除')
  assert.equal(Object.hasOwn(c.sel, 'goal'), false, 'sel.goal 随「治法与目标」删除')
  // 旧 plan → out
  assert.equal(c.out.freq, '隔日1次')
  assert.equal(c.out.course, '2周')
  assert.deepEqual(c.out.advice, ['避风寒'])
  assert.equal(c.out.adviceNote, '注意保暖')
  assert.equal(c.out.nextFocus, '复察')
  // 旧 findings：按反应类型猜手法，原文进 tags / points
  assert.deepEqual(
    c.exam.findings.map((f) => [f.act, f.points[0]?.name, f.tags[0]]),
    [['按', '合谷', '压痛'], ['循推', '手三里', '结节'], ['扪', '太冲', '温度偏低'], ['审', '曲池', '色泽改变']],
  )
  // 旧 rx：rationale 提到行级 → 整方方义；role / side 有缺省；无逐穴刺法补空串
  assert.deepEqual(c.rx.points, [
    { name: '合谷', role: '主穴', side: '左', method: '', note: '' },
    { name: '太冲', role: '配穴', side: '双', method: '', note: '' },
  ])
  assert.equal(c.rx.rationale, '面口合谷收')
})

test('清洗：旧 exam.general 并入 history.onset，两格合一后旧数据不丢、字段不再落盘', () => {
  // 两格都有：并成一段（换行分隔），不互相覆盖
  const both = normalizeCase({ history: { onset: '2年前起病' }, exam: { general: '平素怕热，口干口苦' } })
  assert.equal(both.history.onset, '2年前起病\n平素怕热，口干口苦')
  assert.equal(Object.hasOwn(both.exam, 'general'), false, 'general 已废弃')
  assert.ok(!JSON.stringify(both).includes('"general"'), '写回不残留 exam.general')
  // 只有 general：直接成为起病经过（不带前导换行）
  const only = normalizeCase({ exam: { general: '乏力、纳差' } })
  assert.equal(only.history.onset, '乏力、纳差')
  // 幂等：再归一一次不变
  assert.deepEqual(normalizeCase(JSON.parse(JSON.stringify(both))), both)
  // 空 general 不动 onset
  assert.equal(normalizeCase({ history: { onset: '遇寒加重' }, exam: { general: '' } }).history.onset, '遇寒加重')
})

test('清洗：旧 diff.mechanism 并入 dx.tcm，dx.west 丢弃不再落盘', () => {
  // 两格都有：并成一句（；分隔），不互相覆盖
  const both = normalizeCase({
    diff: { mechanism: '少阳经气郁滞，郁而化热' },
    dx: { tcm: '头痛（少阳头痛）', west: '偏头痛' },
  })
  assert.equal(both.dx.tcm, '头痛（少阳头痛）；少阳经气郁滞，郁而化热')
  assert.equal(Object.hasOwn(both.dx, 'west'), false, 'west 已废弃')
  assert.equal(Object.hasOwn(both.diff, 'mechanism'), false, 'mechanism 已废弃')
  assert.ok(!JSON.stringify(both).includes('"west"'), '写回不残留 dx.west')
  assert.ok(!JSON.stringify(both).includes('"mechanism"'), '写回不残留 diff.mechanism')
  // 只有 mechanism：直接成为中医诊断
  const only = normalizeCase({ diff: { mechanism: '脾虚湿蕴' } })
  assert.equal(only.dx.tcm, '脾虚湿蕴')
  // 幂等
  assert.deepEqual(normalizeCase(JSON.parse(JSON.stringify(both))), both)
})

test('v3→v4 迁移：旧舌象 / 脉象字符串按词表归并，归并不进的落补充字段（一字不丢）', () => {
  const c = normalizeCase({
    exam: { tongue: '红，舌尖红，白腻苔，齿痕舌，舌下络脉稍粗', pulse: '脉弦、滑，尺弱' },
  })
  // 命中词表的（含剥「苔/舌」后缀）进对应数组；「舌下络脉稍粗」「尺弱」归并不进 → 落补充
  assert.deepEqual(c.exam.tongueColor, ['红', '舌尖红', '齿痕'])
  assert.deepEqual(c.exam.tongueCoat, ['白腻'])
  assert.equal(c.exam.tongueNote, '舌下络脉稍粗')
  // 脉象：剥「脉」前缀命中十项的进数组，其余进 pulseNote
  assert.deepEqual(c.exam.pulse, ['弦', '滑'])
  assert.equal(c.exam.pulseNote, '尺弱')
  // 新数组字段有值时旧字符串只兜底、不覆盖；pulseNote 是独立补充格，不影响旧 pulse 的归并
  const both = normalizeCase({
    exam: { tongue: '苔黄腻', pulse: '脉弦', tongueColor: ['淡白'], tongueCoat: ['少苔'], pulseNote: '左关明显' },
  })
  assert.deepEqual(both.exam.tongueColor, ['淡白'])
  assert.deepEqual(both.exam.tongueCoat, ['少苔'])
  assert.deepEqual(both.exam.pulse, ['弦'], '新 pulse 数组为空 ⇒ 旧字符串仍归并（pulseNote 只管补充格）')
  assert.equal(both.exam.pulseNote, '左关明显')
  // 幂等：迁移产物再归一不变
  assert.deepEqual(normalizeCase(JSON.parse(JSON.stringify(c))), c)
})

test('v3→v4 迁移：旧禁忌十项按别名归并为 v4 词表，归并不进的并入处理意见（提示不丢）', () => {
  const c = normalizeCase({ exam: { contra: ['妊娠', '晕针史', '心脏起搏器(禁电针)', '过饥过劳醉酒'] } })
  assert.deepEqual(c.exam.contra, ['妊娠/备孕', '晕针/晕血史', '心脏起搏器/金属植入'])
  assert.ok(
    c.exam.contraAdjust.includes('既往筛查：过饥过劳醉酒'),
    '归并不进的旧筛查项须并入处理意见',
  )
  // 幂等：处理意见不再被二次追加
  const again = normalizeCase(JSON.parse(JSON.stringify(c)))
  assert.equal(again.exam.contraAdjust, c.exam.contraAdjust)
  // v4 词表内的原值直通，不进处理意见
  const v4 = normalizeCase({ exam: { contra: ['糖尿病（愈合差，慎灸）'] } })
  assert.deepEqual(v4.exam.contra, ['糖尿病（愈合差，慎灸）'])
  assert.equal(v4.exam.contraAdjust, '')
})

test('v3→v4 迁移：旧「开阖枢相配」三条简称升为四组全称，新写法直通', () => {
  const c = normalizeCase({ sel: { detail: ['太阴+太阳', '少阴+少阳', '厥阴+阳明'] } })
  assert.deepEqual(c.sel.detail, [
    '手太阴+足太阳（开·宣散透达）',
    '手少阴+足少阳（枢·君相安位）',
    '手厥阴+足阳明（阖·理气降逆）',
  ])
  // v4 全称与自由写法原样保留
  const v4 = normalizeCase({ sel: { detail: ['手太阴+足太阳（开·宣散透达）', '自定义细则'] } })
  assert.deepEqual(v4.sel.detail, ['手太阴+足太阳（开·宣散透达）', '自定义细则'])
})

test('旧病例全链路：v3 形状 case.json 打开→新版本修改→保存→再打开（不抛、不丢、幂等）', () => {
  // 典型 v3 病例：舌/脉是字符串、禁忌是旧词、无 v4 新字段、带已废弃格的残留值
  const v3raw = {
    meta: { name: '王秀兰', gender: '女', age: '52', date: '2026-11-13', visit: 3, doctor: '陈医生' },
    chief: { text: '右侧颞部搏动性头痛反复发作' },
    history: { onset: '2年前起病', prior: '曾服止痛药', meds: '曾服布洛芬', menses: '周期规律' },
    exam: {
      tongue: '舌红，黄腻苔',
      pulse: '脉弦、数',
      compare: '右侧显著重于左侧',
      contra: ['妊娠'],
      findings: [{ act: '循推', mer: 'TE', side: '右', tags: ['压痛'], note: '', points: [{ name: '外关', sign: '' }], linked: true }],
    },
    diff: { primary: 'TE', prop: ['气滞'] },
  }
  const opened = normalizeCase(v3raw)
  assert.equal(opened.exam.tongueNote, '舌红', '归并不进的「舌红」落补充，不丢')
  assert.deepEqual(opened.exam.tongueCoat, ['黄腻'])
  assert.deepEqual(opened.exam.pulse, ['弦', '数'])
  assert.deepEqual(opened.exam.contra, ['妊娠/备孕'], '旧禁忌按别名归并')

  // 用新版本修改：填写 v4 新字段并按现行为全量序列化保存
  opened.history.nature = ['胀痛', '灼热']
  opened.history.allergy = ['药物过敏']
  opened.exam.inquiry = '纳可，寐浅易醒'
  opened.exam.tongueColor = ['红']
  const saved = JSON.parse(JSON.stringify(opened))
  assert.equal(typeof saved.schemaVersion, 'number')

  const reopened = normalizeCase(saved)
  assert.deepEqual(reopened.history.nature, ['胀痛', '灼热'], 'v4 新字段保存后原样读回')
  assert.deepEqual(reopened.history.allergy, ['药物过敏'])
  assert.equal(reopened.exam.inquiry, '纳可，寐浅易醒')
  assert.deepEqual(reopened.exam.tongueColor, ['红'])
  assert.deepEqual(reopened.exam.tongueCoat, ['黄腻'], '迁移产物随保存固化，再打开不重跑字符串归并')
  assert.equal(reopened.exam.tongueNote, '舌红')
  assert.deepEqual(reopened.exam.pulse, ['弦', '数'])
  assert.equal(reopened.exam.compare, '右侧显著重于左侧', '遗留字段 round-trip：旧数据不丢（只是不再渲染）')
  assert.equal(reopened.history.meds, '曾服布洛芬', '遗留字段 round-trip：用药史照常读写')
  assert.deepEqual(reopened.exam.contra, ['妊娠/备孕'])
  // 再保存再打开完全幂等 —— 「用新版本改内容并保存」反复进行不会累积漂移
  const resaved = JSON.parse(JSON.stringify(reopened))
  assert.deepEqual(normalizeCase(resaved), reopened)
})

test('清洗：脏数据不抛，形状错按默认值走', () => {
  for (const junk of [null, undefined, 0, 'x', [], [1, 2], { meta: null }, { exam: { findings: 'nope' } }]) {
    const c = normalizeCase(junk)
    assert.equal(c.schemaVersion, SCHEMA_VERSION)
    assert.ok(c.id.length > 0)
    assert.deepEqual(c.exam.findings, [])
    assert.equal(c.op.retention, '', '缺字段时间留空值（不是 0）')
    assert.equal(c.op.rounds, '')
    assert.equal(c.out.before, 0)
  }
})

test('清洗：findings / points 里混入非对象项被跳过', () => {
  const c = normalizeCase({
    exam: { findings: [null, 'x', { point: '合谷', mer: 'LI', types: ['压痛'] }] },
    rx: { points: [{ name: '合谷' }, 3] },
  })
  assert.equal(c.exam.findings.length, 1)
  assert.equal(c.exam.findings[0].act, '按', '旧 finding 无 act 时按反应类型兜底为「按」')
  assert.equal(c.exam.findings[0].mer, 'LI')
  assert.deepEqual(c.exam.findings[0].points, [{ name: '合谷', sign: '' }])
  assert.equal(c.rx.points.length, 1)
  assert.equal(c.rx.points[0].role, '配穴', 'role 缺省为配穴')
  assert.equal(c.rx.points[0].side, '双', 'side 缺省为双')
  assert.equal(c.rx.points[0].method, '', 'method 缺省为空串（同上方通用手法）')
  assert.equal(c.rx.points[0].note, '', 'note 缺省为空串')
})

test('清洗：逐穴刺法 method / note 按白名单保留，非字符串归一为空串', () => {
  const c = normalizeCase({
    rx: {
      points: [
        { name: '足三里', role: '主穴', side: '双', method: '温针灸', note: '针后温针灸 2 壮' },
        { name: '身柱', method: true, note: { x: 1 } },
        { name: '大椎', method: '点刺出血', note: null },
      ],
    },
  })
  assert.deepEqual(c.rx.points, [
    { name: '足三里', role: '主穴', side: '双', method: '温针灸', note: '针后温针灸 2 壮' },
    { name: '身柱', role: '配穴', side: '双', method: '', note: '' },
    { name: '大椎', role: '配穴', side: '双', method: '点刺出血', note: '' },
  ])
  // 写回再读幂等（method / note 不丢）
  assert.deepEqual(normalizeCase(JSON.parse(JSON.stringify(c))).rx.points, c.rx.points)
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

test('空白模板：七节、与电子表单同源、两种输出同源', () => {
  const plain = tplText(false)
  const md = tplText(true)
  // 节序 / 节名必须与 composeSections 一致（同取 CASE_SECTIONS）
  assert.equal(TPL7.length, 7, '空白模板应七节')
  assert.deepEqual(
    TPL7.map((x) => [x[0], x[1]]),
    composeSections(blankCase()).map((x) => [x.no, x.t]),
    '空白模板节名必须与七节电子表单一致',
  )
  for (const s of TPL7) {
    assert.ok(s[2].length > 10, '每节须有书写要点: ' + s[1])
    assert.ok(s[3].length >= 3, '每节占位行过少: ' + s[1])
    assert.ok(plain.includes(`【${s[0]} · ${s[1]}】`), '纯文本缺节: ' + s[1])
    assert.ok(md.includes(`## ${s[0]} · ${s[1]}`), 'Markdown 缺节: ' + s[1])
  }
  // 新模板题记与关键占位
  assert.ok(md.startsWith('# 针灸病例记录模板（经络辨证 · 七节）'))
  assert.ok(md.includes('经脉者，所以能决死生，处百病，调虚实，不可不通——《灵枢·经脉》'), 'Markdown 缺模板题记')
  assert.ok(plain.includes('禁忌与风险筛查（先筛后针）：'), '纯文本缺禁忌筛查占位')
  assert.ok(plain.includes('VAS 评分：'), '纯文本缺 VAS 评分占位')
  assert.ok(plain.includes('下次复诊察经重点：'), '纯文本缺下次复诊察经重点')
  assert.ok(plain.includes('◈ '), '纯文本缺察经/处方列表占位')
  assert.ok(md.includes('- ◈ '), 'Markdown 缺察经/处方列表占位')
  assert.equal(plain.split('\n').filter((l) => l.startsWith('【')).length, 7)
  // 旧 13 节模板不得再出现在模板文本里
  for (const old of ['十三 ·', '一般信息与诊次', '刺灸操作', '针灸病例记录模板（经络辨证专用）']) {
    assert.ok(!plain.includes(old), '纯文本仍残留旧 13 节模板：' + old)
    assert.ok(!md.includes(old), 'Markdown 仍残留旧 13 节模板：' + old)
  }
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
  d.rx.points.push({ name: '肾俞', role: '主穴', side: '双' })
  d.exam.findings.push({ act: '按', mer: 'BL', side: '', tags: ['压痛'], note: '', points: [{ name: '委中', sign: '' }], linked: false })
  d.exam.contra = ['妊娠']
  const html = casePrintHtml(d)
  assert.ok(html.includes('肾俞'), '处方穴名进打印页')
  assert.ok(html.includes('委中'), '察经阳性反应（穴位）进打印页')
  assert.ok(html.includes('pc-warn'), '有禁忌时「一 患者信息」节带告警类名')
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
  // 复诊草稿（同一患者）保存时不再弹「同名患者」：只有姓名改成别的患者才问
  assert.match(studio, /const sameFollowup =\s*kind\.value === 'followup' &&/, '复诊保存未跳过同名弹窗')
  assert.match(studio, /if \(!sameFollowup\) await resolveDuplicateName\(\)/, '同名询问未按复诊放行')
})

/* ---------------------------------------------------------------- 七节录入接线 */

test('七节录入顺序：CaseForm 的 sec1→sec7 单调递增，五法/辨经/验效在对应节内', () => {
  // 表单结构 = 七节模板：一 患者信息 → 二 经络诊察 → 三 辨经 → 四 选经 → 五 选穴配穴
  // → 六 施术方案 → 七 验效复察。顺序写反或节被吞掉会在这里变红。
  const form = fs.readFileSync(path.join(HERE, '../src/components/case/CaseForm.vue'), 'utf8')
  const idx = (needle, what) => {
    const at = form.indexOf(needle)
    assert.notEqual(at, -1, `${what} 锚点没找到：${needle}`)
    assert.equal(form.indexOf(needle, at + 1), -1, `${what} 锚点出现多次，下标比较不成立：${needle}`)
    return at
  }
  // sec2 / sec3 由独立子组件承载（五法卡、辨经面板），节锚点仍在组件根节点上
  const examSrc = fs.readFileSync(path.join(HERE, '../src/components/case/ExamSection.vue'), 'utf8')
  const diffSrc = fs.readFileSync(path.join(HERE, '../src/components/case/DiffSection.vue'), 'utf8')
  assert.match(examSrc, /<section id="sec2" class="sec">[\s\S]*?<span class="no">二<\/span>[\s\S]*?<h2>经络诊察<\/h2>/)
  assert.match(diffSrc, /<section id="sec3" class="sec">[\s\S]*?<span class="no">三<\/span>[\s\S]*?<h2>辨经<\/h2>/)

  const sec1 = idx('id="sec1"', '第一节')
  const exam = idx('<ExamSection', '经络诊察')
  const diff = idx('<DiffSection', '辨经')
  const sec4 = idx('id="sec4"', '第四节')
  const sec5 = idx('id="sec5"', '第五节')
  const sec6 = idx('id="sec6"', '第六节')
  const sec7 = idx('id="sec7"', '第七节')
  const photos = idx('<CasePhotos', '附图')
  assert.ok(sec1 < exam, '五法诊察组件必须在「一 患者信息」之后')
  assert.ok(exam < diff, '辨经必须在经络诊察之后')
  assert.ok(diff < sec4, '辨经必须在「四 选经」之前')
  assert.ok(sec4 < sec5 && sec5 < sec6 && sec6 < sec7, '四 选经 → 五 选穴配穴 → 六 施术方案 → 七 验效复察')
  assert.ok(sec7 < photos, '附图属于「七 验效复察」节内')

  // 旧六步/13 节的表单字段不该残留在七节表单里
  for (const old of ['症状分区', '放射路线', '既往诊治经过', '留针行针', 'STEPS']) {
    assert.ok(!form.includes(old), `CaseForm 仍残留旧模型内容：${old}`)
  }
})

test('七节表单接线：v4 患者信息/四诊字段齐全，选经/处方/验效字段齐全', () => {
  const form = fs.readFileSync(path.join(HERE, '../src/components/case/CaseForm.vue'), 'utf8')
  // 七节关键字段的 v-model 都在（缺一个整节就不可录）
  for (const m of [
    'v-model="doc.exam.contra"',
    'v-model="doc.history.nature"',
    'v-model="doc.history.allergy"',
    'v-model="doc.history.allergyNote"',
    'v-model="doc.history.habits"',
    'v-model="doc.exam.spirit"',
    'v-model="doc.exam.face"',
    'v-model="doc.exam.body"',
    'v-model="doc.exam.tongueColor"',
    'v-model="doc.exam.tongueCoat"',
    'v-model="doc.exam.tongueNote"',
    'v-model="doc.exam.hearing"',
    'v-model="doc.exam.inquiry"',
    'v-model="doc.exam.pulse"',
    'v-model="doc.exam.pulseNote"',
    'v-model="doc.sel.basis"',
    'v-model="doc.sel.why"',
    'v-model="doc.rx.combos"',
    'v-model="doc.rx.rationale"',
    'v-model="doc.op.position"',
    ':model-value="doc.out.response"',
    'v-model="doc.out.advice"',
  ]) {
    assert.ok(form.includes(m), `七节表单缺字段接线：${m}`)
  }
  // v4 互斥「无 / 阴性」选项必须接到两处 chips（禁忌、过敏）
  assert.ok(form.includes(':none="NONE_OPTS.contra"'), '禁忌筛查缺互斥「以上均无」')
  assert.ok(form.includes(':none="NONE_OPTS.allergy"'), '过敏史缺互斥「否认过敏」')
})

test('四/五选经与选穴分块：治法与目标已删，方义与配穴法与穴类同级成第 4 块', () => {
  const form = fs.readFileSync(path.join(HERE, '../src/components/case/CaseForm.vue'), 'utf8')
  assert.ok(!form.includes('治法与目标'), '选经不再有「治法与目标」块')
  assert.ok(!form.includes('doc.sel.principle') && !form.includes('doc.sel.goal'), '治法/治疗目标字段接线已删')
  assert.ok(!form.includes("'sel.principle'") && !form.includes("'sel.goal'"), '上诊带入白名单不再引用治法/目标')
  const i3 = form.indexOf('<h3>配穴法与穴类</h3>')
  const i4 = form.indexOf('<h3>方义</h3>')
  assert.ok(i3 >= 0 && i4 > i3, '方义须在配穴法与穴类之后另起一块')
  assert.equal(form.split('<h3>方义</h3>').length - 1, 1, '方义块只应有一处')
  assert.ok(form.slice(i4 - 60, i4).includes('<span class="n">4</span>'), '方义块编号应为 4')
  const seg3 = form.slice(i3, i4)
  assert.ok(!seg3.includes('doc.rx.rationale'), '方义输入应移出配穴法与穴类块')
  const seg4 = form.slice(i4, form.indexOf('id="sec6"'))
  assert.ok(seg4.includes('doc.rx.rationale'), '第 4 块须接方义输入')
  // 数据库清洗：旧 sel.principle / sel.goal 不再落盘
  const cleaned = normalizeCase({ sel: { principle: '温经散寒', goal: '止痛' } })
  assert.ok(!Object.hasOwn(cleaned.sel, 'principle') && !Object.hasOwn(cleaned.sel, 'goal'))
  assert.ok(!JSON.stringify(cleaned).includes('"principle"') && !JSON.stringify(cleaned).includes('"goal"'))
})

test('六 · 逐穴刺法：表单逐穴下拉 + 操作说明，处方 pill 带刺法小标', () => {
  const form = fs.readFileSync(path.join(HERE, '../src/components/case/CaseForm.vue'), 'utf8')
  assert.ok(form.includes('v-model="p.method"'), '逐穴刺法下拉未接 p.method')
  assert.ok(form.includes('v-model="p.note"'), '逐穴操作说明未接 p.note')
  assert.ok(form.includes('v-for="m in POINT_METHODS"'), '刺法选项应取 POINT_METHODS')
  assert.ok(form.includes(':placeholder="pmPlaceholder(p.method)"'), '操作说明占位应随刺法变化')
  assert.ok(form.includes('class="pmtag"'), '处方 pill 应带刺法小标')
  assert.ok(form.includes('同上方手法'), '未选刺法＝同上方手法')
  // 位置：在六节内、手法（多选）之后、留针之前
  const sec6 = form.indexOf('id="sec6"')
  const iTech = form.indexOf('v-model="doc.op.techniques"')
  const iPM = form.indexOf('class="pm-block"')
  const iRet = form.indexOf('<span>留针（分钟）</span>')
  assert.ok(sec6 >= 0 && sec6 < iTech && iTech < iPM && iPM < iRet, '逐穴刺法必须位于六节 手法 → 留针 之间')
  // 仅对处方里已有的穴显示行（未入方时提示先入方）
  assert.ok(form.includes('v-for="p in doc.rx.points" :key="p.name" class="pm-row"'), '逐穴刺法应按处方逐穴一行')
})

test('复诊层接线：左轨 ⌘K 调出 / 常驻对照 / 只读历史 / 清空本诊确认', () => {
  const studio = fs.readFileSync(path.join(HERE, '../src/components/case/CaseStudio.vue'), 'utf8')
  assert.match(studio, /⟲ 复诊调出 <kbd>⌘K<\/kbd>/, '左轨复诊调出入口')
  assert.match(studio, /<span>复诊对照<\/span>/, '左轨常驻复诊对照面板')
  assert.match(studio, /@click="openHistory\(c\.v\)"/, '点历史列头进只读')
  assert.match(studio, /async function openHistory\(/, 'openHistory 未定义')
  assert.match(studio, /kind\.value = 'history'/, '历史诊次必须切到只读 kind')
  assert.match(studio, /const readonly = computed\(\(\) => kind\.value === 'history'\)/)
  assert.match(studio, /@click="fromHistory"|@click="fromHistory\(\)"/) // 只读横幅「以此诊为基础复诊」
  assert.match(studio, /@click="backDraft"/) // 「返回本诊草稿」
  assert.match(studio, /function startFollowup\(/, '复诊沿用只带人')
  assert.match(studio, /kind\.value = 'followup'/)
  assert.match(studio, /title: '清空本诊录入？'/, '清空本诊必须弹确认')
  assert.match(studio, /danger: true/, '清空是不可逆操作，弹窗按危险样式')
  assert.match(studio, /@prev-action="applyPrevAction"/, '上诊带入动作接线')
  assert.match(studio, /function applyPrevAction\(/)
  assert.match(studio, /rxPoints: CaseRxPoint\[\] = d\?\.rx\.points\.length/, '上诊参照应带上诊处方逐穴明细')
  assert.match(studio, /d\.rx\.points = b\.rxPoints\.length/, '带入上诊处方应带逐穴刺法')
  assert.match(studio, /已带入上诊处方与逐穴刺法/, '带入处方提示应说明已带逐穴刺法')
  // 诊次取「目录既有最大诊次 + 1」：从旧诊「以此诊为基础复诊」不能撞已有第2诊
  assert.match(studio, /Math\.max\(b\.visit, \.\.\.dirVisits\) \+ 1/, '复诊诊次未按目录最大诊次+1')
  assert.match(studio, /const dirVisits = Object\.values\(briefs\.value\)/, '复诊诊次未查同患者既有诊次')
  // 选择器年龄为空不拼出「· 岁」
  assert.match(studio, /p\.last\.age \? p\.last\.age \+ '岁' : ''/, '患者选择器空年龄仍拼「岁」')
})

test('病例库入右栏：首签 / 只看当前患者 / 图谱暂隐 / 顶栏返回在前侧栏殿后', () => {
  const studio = fs.readFileSync(path.join(HERE, '../src/components/case/CaseStudio.vue'), 'utf8')
  assert.match(studio, /<button :class="\{ on: tab === 'lib' \}" @click="tab = 'lib'">病例库<\/button>/, '病例库是右栏页签')
  assert.ok(studio.indexOf("tab = 'lib'") < studio.indexOf("tab = 'preview'"), '病例库页签置首')
  assert.doesNotMatch(studio, /@click="tab = 'map'"/, '经络图谱页签暂隐（tab 代码保留）')
  assert.doesNotMatch(studio, /class="rail-list"/, '病例库不再挂在左轨')
  assert.match(studio, /v-if="curPatient"/, '「只看当前患者」开关')
  assert.match(studio, /libOnlyCur\.value = true/, '进病例自动开启只看当前患者')
  assert.match(studio, /if \(libOnlyCur\.value && \(!b \|\| b\.name !== curPatient\.value\)\) return false/, '筛选生效')
  const iBack = studio.indexOf('← 返回')
  const iSide = studio.indexOf("{{ sideOpen ? '侧栏 ▸' : '◂ 侧栏' }}")
  assert.ok(iBack !== -1 && iSide !== -1 && iBack < iSide, '顶栏顺序：返回在前、侧栏最后')
  assert.match(studio, /class="btn accent"/, '侧栏按钮用醒目色（accent）')
  assert.match(studio, /tab\.value = 'preview'/, '新建/预约初诊默认签改为医案预览')
  assert.match(studio, /if \(sideOpen\.value\) tab\.value = 'lib'/, '展开侧栏默认落病例库签')
})

test('模板口径：灸量/部位走 append-mode 拼音快选，题记四处同源', () => {
  // ① 「灸量 / 部位」支持拼音快选：PointInput appendMode —— 选中的穴名**追加**到文本尾
  //    （「肾俞、」→「肾俞、命门、」），检索词只取最后一个分隔符之后的部分。
  const form = fs.readFileSync(path.join(HERE, '../src/components/case/CaseForm.vue'), 'utf8')
  const pt = fs.readFileSync(path.join(HERE, '../src/components/case/PointInput.vue'), 'utf8')
  const paper = fs.readFileSync(path.join(HERE, '../src/components/case/CasePaper.vue'), 'utf8')
  const xport = fs.readFileSync(path.join(HERE, '../src/caseexport.ts'), 'utf8')

  const iMoxa = form.indexOf('<span>灸量 / 部位</span>')
  assert.notEqual(iMoxa, -1, '灸量/部位字段没找到')
  const iAppend = form.indexOf('append-mode')
  assert.notEqual(iAppend, -1, '灸量/部位字段未接 append-mode')
  assert.ok(iAppend > iMoxa, 'append-mode 必须出现在灸量/部位字段上')
  assert.equal(form.indexOf('append-mode', iAppend + 1), -1, 'append-mode 应只出现一次')
  assert.match(pt, /appendMode\?: boolean/)
  assert.match(pt, /tailQuery/)

  // ② 题记四处同源：桌面预览 / 打印 / note.md / 手机端
  const newTag = '经脉者，所以能决死生，处百病，调虚实，不可不通——《灵枢·经脉》'
  const oldTag = '定位 · 归经 · 察经 · 辨经 · 立法 · 选穴 · 施术 · 验效'
  for (const [what, s] of [['CasePaper', paper], ['caseexport', xport]]) {
    assert.ok(s.includes(newTag), `${what} 题记未替换`)
    assert.ok(!s.includes(oldTag), `${what} 旧题记残留`)
  }
  const md = caseMarkdown(fullCase())
  assert.ok(md.includes(newTag), 'note.md 题记未替换')
  assert.ok(!md.includes(oldTag), 'note.md 旧题记残留')
  const harmonyText = path.resolve(HERE, '../../harmony/entry/src/main/ets/case/text.ts')
  if (fs.existsSync(harmonyText)) {
    const ht = fs.readFileSync(harmonyText, 'utf8')
    assert.ok(ht.includes(newTag), '手机端 note.md 题记未替换')
    assert.ok(!ht.includes(oldTag), '手机端 旧题记残留')
  }
})

/* ---------------------------------------------------------------- 复诊字段级「带入上诊内容」 */

test('prev-fill：白名单覆盖默认不带入项，且排除自动延续/本诊专属字段', () => {
  const p = new Set(PREV_FILL_PATHS)
  for (const k of [
    // v4 一节病史项（复诊默认重录，按需带入）
    'history.onset', 'history.nature', 'history.factors', 'history.prior', 'history.accompany',
    // v4 四诊（望闻问切舌脉）
    'exam.spirit', 'exam.face', 'exam.body', 'exam.tongueColor', 'exam.tongueCoat', 'exam.tongueNote',
    'exam.hearing', 'exam.inquiry', 'exam.pulse', 'exam.pulseNote',
    'exam.contraAdjust', 'exam.findings',
    'diff.struct', 'diff.map', 'dx.tcm',
    'sel.main', 'rx.points', 'op.retention', 'out.metric', 'out.frequency', 'out.nextFocus',
  ]) {
    assert.ok(p.has(k), `白名单缺：${k}`)
  }
  for (const k of ['out.before', 'out.after', 'exam.contra', 'photos', 'chief.text', 'meta.name']) {
    assert.ok(!p.has(k), `不应允许带入：${k}`)
  }
})

test('prev-fill：按项深拷贝上诊有值字段，空值不覆盖，非白名单不写', () => {
  const prev = blankCase()
  prev.exam.tongueColor = ['淡', '胖大']
  prev.exam.inquiry = '纳可，便溏'
  prev.diff.map = [{ sym: '瘙痒', mer: 'SP', proof: '循行部位' }]
  prev.diff.struct = ''
  prev.op.retention = 30
  const cur = blankCase()
  cur.diff.struct = '本诊原有'
  assert.equal(
    copyPrevFields(cur, prev, ['exam.tongueColor', 'exam.inquiry', 'diff.map', 'diff.struct', 'op.retention', 'out.after']),
    4,
  )
  assert.deepEqual(cur.exam.tongueColor, ['淡', '胖大'])
  assert.equal(cur.exam.inquiry, '纳可，便溏')
  assert.deepEqual(cur.diff.map, [{ sym: '瘙痒', mer: 'SP', proof: '循行部位' }])
  assert.equal(cur.diff.struct, '本诊原有', '上诊空字段不得冲掉本诊已有内容')
  assert.equal(cur.op.retention, 30)
  assert.equal(cur.out.after, 0, '非白名单路径不得写入')
  cur.diff.map[0].sym = '改过'
  assert.equal(prev.diff.map[0].sym, '瘙痒', '须深拷贝，不能与上诊共享引用')
  cur.exam.tongueColor.push('齿痕')
  assert.deepEqual(prev.exam.tongueColor, ['淡', '胖大'], '数组字段也须深拷贝')
  assert.equal(hasPrevValue(prev, 'diff.struct'), false)
  assert.equal(hasPrevValue(prev, 'exam.findings'), false)
})

test('复诊字段级带入接线：上诊完整文书从各入口传入表单，各节按钮可用', () => {
  const studio = fs.readFileSync(path.join(HERE, '../src/components/case/CaseStudio.vue'), 'utf8')
  assert.ok(studio.includes(':prev-doc="prevFullDoc"'), 'CaseForm 未接上诊完整文书')
  assert.ok(studio.includes('prevFullDoc.value = baseDoc'), '复诊调出须带上诊完整文书')
  assert.ok(studio.includes('prevFullDoc.value = ebDoc'), '编辑旧诊须带上诊完整文书')
  assert.ok(studio.includes('prevDoc: prevFullDoc.value'), '本地草稿须存上诊完整文书')
  const btn = fs.readFileSync(path.join(HERE, '../src/components/case/PrevFillBtn.vue'), 'utf8')
  assert.ok(btn.includes('copyPrevFields('), '按钮须走白名单拷贝')
  const counts = { 'CaseForm.vue': 25, 'ExamSection.vue': 1, 'DiffSection.vue': 4 }
  for (const [f, n] of Object.entries(counts)) {
    const src = fs.readFileSync(path.join(HERE, '../src/components/case', f), 'utf8')
    assert.equal((src.match(/<PrevFillBtn/g) || []).length, n, `${f} 带入上诊按钮数量变化`)
    assert.ok(src.includes('prevDoc'), `${f} 未接 prevDoc`)
  }
  const form = fs.readFileSync(path.join(HERE, '../src/components/case/CaseForm.vue'), 'utf8')
  for (const p of ['exam.contraAdjust', 'exam.tongueNote', 'exam.inquiry', 'sel.basis', 'out.metric', 'out.frequency', 'out.nextFocus']) {
    assert.ok(form.includes(`paths="${p}"`), `CaseForm 缺带入按钮：${p}`)
  }
  const exam = fs.readFileSync(path.join(HERE, '../src/components/case/ExamSection.vue'), 'utf8')
  // 经络诊察＝整节一个按钮（v4「左右对比」已删，只剩阳性反应记录整块带入）
  assert.ok(exam.includes(":paths=\"['exam.findings']\""), '经络诊察节头须整块带入')
  const diff = fs.readFileSync(path.join(HERE, '../src/components/case/DiffSection.vue'), 'utf8')
  assert.ok(diff.includes(":paths=\"['diff.primary', 'diff.secondary'"), '辨经结论缺带入按钮')
})

test('PrevFillBtn 多路径必须用 :paths 动态绑定（静态 paths="[...]" 会被当作单个字符串路径而永久禁用）', () => {
  for (const f of ['CaseForm.vue', 'ExamSection.vue', 'DiffSection.vue']) {
    const src = fs.readFileSync(path.join(HERE, '../src/components/case', f), 'utf8')
    // 匹配未加冒号的静态数组属性：` paths="[` 且前面不是 `:`
    const bad = src.match(/(?<!:)\bpaths="\[/g) || []
    assert.equal(bad.length, 0, `${f} 存在静态 paths="[...]" 绑定，按钮会永远置灰`)
  }
  // 阳性对照：数组写法确实出现在动态绑定里（避免正则写错造成的假绿）
  const form = fs.readFileSync(path.join(HERE, '../src/components/case/CaseForm.vue'), 'utf8')
  assert.ok((form.match(/:paths="\[/g) || []).length === 5, 'CaseForm 应有 5 个动态多路径绑定（v4 新增过敏史多路径）')
  // 行为面佐证：字符串包装后的路径不在白名单 ⇒ hasPrevValue 永远 false ⇒ 按钮 disabled
  const fake = "['sel.main', 'sel.aux']"
  const prev = blankCase()
  prev.sel.main = 'KI'
  assert.equal(copyPrevFields(blankCase(), prev, [fake]), 0)
  assert.equal(copyPrevFields(blankCase(), prev, ['sel.main', 'sel.aux']), 1)
})

/* ---------------------------------------------------------------- 录入提速项（P0/P1）回归 */

test('canonOrder：同组多选按词表顺序归一，词表外值原顺序附后', () => {
  assert.deepEqual(canonOrder(['弦', '数'], OPT.pulse), ['数', '弦'])
  assert.deepEqual(canonOrder(['数', '弦'], OPT.pulse), ['数', '弦'])
  assert.deepEqual(canonOrder(['齿痕', '红', '舌尖红'], OPT.tongue_color), ['红', '舌尖红', '齿痕'])
  assert.deepEqual(canonOrder(['未知项', '弦', '未知2'], OPT.pulse), ['弦', '未知项', '未知2'])
  assert.deepEqual(canonOrder([], OPT.pulse), [])
  assert.deepEqual(canonOrder(undefined, OPT.pulse), [])
})

test('正文输出稳定：点选顺序不同，caseMarkdown 逐字一致', () => {
  const a = blankCase()
  a.exam.tongueColor = ['齿痕', '舌尖红', '红']
  a.exam.pulse = ['弦', '数']
  a.diff.abn = ['GB', 'TE']
  a.out.advice = ['定期复诊', '避风寒·保暖']
  const b = blankCase()
  b.exam.tongueColor = ['红', '齿痕', '舌尖红']
  b.exam.pulse = ['数', '弦']
  b.diff.abn = ['TE', 'GB']
  b.out.advice = ['避风寒·保暖', '定期复诊']
  const ma = caseMarkdown(a)
  const mb = caseMarkdown(b)
  assert.equal(ma, mb, '同一组多选点选顺序不同，正文必须一致')
  assert.ok(ma.includes('- **舌质**：红、舌尖红、齿痕'))
  assert.ok(ma.includes('- **脉象**：数、弦'))
  assert.ok(ma.includes('- **医嘱**：避风寒·保暖；定期复诊'))
})

test('快录解析：穴名 + 特征词 + 备注一行拆开；未知名不冒充穴位', () => {
  const p1 = parseQuickFinding('外关 压痛', '按')
  assert.deepEqual(p1.points, ['外关'])
  assert.deepEqual(p1.signs, ['压痛'])
  assert.deepEqual(p1.texts, [])
  const p2 = parseQuickFinding('孔最、尺泽 结节 左前臂', '循推')
  assert.deepEqual(p2.points, ['孔最', '尺泽'])
  assert.deepEqual(p2.signs, ['结节'])
  assert.deepEqual(p2.texts, ['左前臂'])
  // 重复穴名去重、别名归一（人中 → 水沟）
  const p3 = parseQuickFinding('人中 人中', '按')
  assert.deepEqual(p3.points, ['水沟'])
  // 「压痛」不是穴位，不能被当成穴名收进去
  const p4 = parseQuickFinding('压痛', '按')
  assert.deepEqual(p4.points, [])
  assert.deepEqual(p4.signs, ['压痛'])
  // 切＝脉动点：整段作备注文字
  const p5 = parseQuickFinding('右人迎洪大', '切')
  assert.deepEqual(p5.points, [])
  assert.deepEqual(p5.texts, ['右人迎洪大'])
})

test('提速接线：保存并下一诊/快捷键/全部核对/日期快捷/刺法套用/处方模板/对穴搜索/词表筛选/记变化', () => {
  const read = (f) => fs.readFileSync(path.join(HERE, '../src/components/case', f), 'utf8')
  const studio = read('CaseStudio.vue')
  assert.ok(studio.includes('async function saveAndNext'), '缺保存并下一诊')
  assert.ok(studio.includes('briefFromDoc'), '缺摘要兜底构造')
  assert.ok(studio.includes('＋ 下一诊'), '顶栏缺下一诊按钮')
  assert.ok(studio.includes("e.key.toLowerCase() === 's'"), '缺 Ctrl/⌘+S 保存')
  assert.ok(studio.includes('/^[1-7]$/.test(e.key)'), '缺 Alt+1..7 跳节')

  const form = read('CaseForm.vue')
  for (const s of [
    'function checkAllCk', '全部核对',
    'function setDateFromPrev', '上诊+7天',
    'function setAllMethods', '全部毫针', 'function usePrevMethods', '沿用上诊刺法',
    'function saveRxTpl', 'function applyRxTpl', 'const duoQuery', 'duoGroups',
  ]) {
    assert.ok(form.includes(s), `CaseForm 缺提速接线：${s}`)
  }

  const exam = read('ExamSection.vue')
  for (const s of ['function quickAdd', 'function reuseFinding', 'prevReused', 'lastMer', 'lastSide', '沿用此条', '快录：']) {
    assert.ok(exam.includes(s), `ExamSection 缺提速接线：${s}`)
  }

  const chips = read('Chips.vue')
  for (const s of ['search?: boolean', 'shownOptions', 'chipq']) {
    assert.ok(chips.includes(s), `Chips 缺筛选接线：${s}`)
  }
})
