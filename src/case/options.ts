// 病例模板（docs/病例页面-复诊对照4.html）的选项表与查表。
//
// 纯常量 / 纯函数，零 Vue / 零 Tauri / 零 DOM ⇒ `node --test` 可直接 import。
// 与 `data.ts` 的分工：`data.ts` 是脚本生成的经脉/分区/穴位基础数据（勿手改），
// 这里放**模板表单的 chip 选项、快速录入组、对穴组、五法穴位快选**。
//
// 来源：`docs/病例页面-复诊对照4.html` 内联 script 的 OPT / DUI_LAYOUT（v4 · 患者信息精简版）。
// 改这里等于改表单可选项，务必与模板保持一致（测试会钉组数与关键项）。

import { ALL_M, EXTRA, MER, mColor, mName } from './data.ts'
import { NATIONAL_INDEX, NATIONAL_POINTS } from './national-points.ts'
import { POINT_PINYIN } from './point-pinyin.ts'
import type { CaseDoc, CaseRxPoint } from './types.ts'

/** 五法（诊察手法顺序：切、循推、审、扪、按） */
export const ACTS = ['切', '循推', '审', '扪', '按'] as const
export type Act = (typeof ACTS)[number]

/** 「无 / 无异常」是阴性记录，不作为阳性标签入库 */
export const NEG_TAGS = ['无', '无异常']

/**
 * 各法穴位选中后的「指下/反应」下拉：
 * 循推 → 形质；审 → 络脉；扪 → 温度；按 → 反应；切按脉动点记录，不选经/穴。
 */
export const PT_SIGN: Record<string, [string, string]> = {
  审: ['络脉', 'shen_vessel'],
  循推: ['形质', 'xt_shape'],
  扪: ['温度', 'men_temp'],
  按: ['反应', 'an_react'],
}

/* ---------------------------------------------------------------- 选项表（OPT） */

export const OPT: Record<string, string[]> = {
  response: ['痊愈', '显效', '好转', '有效', '无效', '加重'],
  side: ['左', '右', '双侧'],
  // v4 安全筛查十项（模板《针灸科病历记录模板》同位）；「以上均无」与其余互斥（Chips 的 none）
  contra: [
    '妊娠/备孕',
    '出血性疾病/服用抗凝药',
    '心脏起搏器/金属植入',
    '严重心血管疾病',
    '晕针/晕血史',
    '局部皮肤感染/破溃',
    '糖尿病（愈合差，慎灸）',
    '癫痫/精神紧张',
    '精神疾病（不能配合）',
    '以上均无',
  ],
  // 时间敏感的动态筛查项：复诊沿用时清空，请医生重新确认（妊娠三个月前未孕不代表本次未孕）
  contra_temporal: ['妊娠/备孕'],
  // 主症性质（v4 扩充 11 项）
  nature: ['胀痛', '刺痛', '酸痛', '隐痛', '灼痛', '绞痛', '麻木', '放射', '瘙痒', '灼热', '蚁行感'],
  // 过敏史 chips；「否认过敏」与其余互斥（Chips 的 none）
  allergy: ['否认过敏', '药物过敏', '食物过敏', '胶布/金属过敏'],
  // 舌质 12 项（模板 8 项 + 舌尖红 / 舌体裂痕 / 淡 / 暗；暗红 = 红+暗 组合点选）
  tongue_color: ['淡红', '淡白', '淡', '红', '暗', '绛', '舌尖红', '紫暗', '胖大', '齿痕', '点刺', '舌体裂痕'],
  // 舌苔 6 项
  tongue_coat: ['薄白', '白腻', '黄腻', '灰黑苔', '少苔', '剥苔'],
  // 脉象 10 项（兼脉走 exam.pulseNote 自由输入）
  pulse: ['浮', '沉', '迟', '数', '弦', '滑', '细', '涩', '濡', '弱'],
  // 望诊 · 神
  spirit: ['有神', '少神', '呆滞'],
  // 问诊常用项（点选拼入 exam.inquiry，再点移除；手工输入反向点亮）
  inquiry: [
    '纳可', '寐安', '二便调', '畏寒', '怕热', '自汗', '盗汗', '无汗', '纳差', '便溏',
    '便秘', '夜尿多', '多梦', '易焦虑', '易怒', '乏力',
  ],
  shen_site: [
    '面部', '上臂', '前臂', '大腿', '小腿', '躯干', '鱼际', '耳郭', '肘', '膝',
    '舌下静脉', '面色', '爪甲', '肺俞区', '背俞区', '小儿指纹', '疮疖处', '其他部位',
  ],
  shen_vessel: ['浮络显现', '色青（多寒痛）', '色赤（多有热）', '暴黑（多久痹）', '充盈', '沉陷不明显'],
  shen_skin: [
    '红斑', '红肿', '丘疹', '皮疹', '瘀斑', '脱屑', '抓痕', '结痂', '渗液', '干燥',
    '皲裂', '色泽改变', '暗红', '色素沉着', '痤疮', '粉刺', '脓疱', '囊肿', '无',
  ],
  shen_symptom: ['瘙痒', '疼痛', '灼热', '麻木'],
  shen_other: ['痧症', '疮疖', '体表肿物', '无'],
  xt_site: ['肘以下', '膝以下', '上臂', '前臂', '大腿', '小腿', '腕踝', '胸腹', '背俞', '其他部位'],
  xt_layer: ['浅层', '中层', '深层', '浅中深三层'],
  xt_shape: [
    '结块', '结节', '条索', '结络', '脆络', '串珠样', '片状结块', '缝隙狭窄', '凹陷', '饱满',
    '肌肉紧张度增高', '松软下陷', '肌肉收细', '经筋拘束', '滞涩感', '水泡样', '粘连', '分离',
    '僵硬', '光滑', '无异常',
  ],
  xt_reaction: ['过敏性疼痛', '胀满', '迟钝', '无'],
  // 切候脉动点十处（《六章·经络诊察》：额角候头气、耳前候面气、颊部候齿气、人迎候胃气、
  // 冲门候脾经盆腔、太溪候肾气、冲阳候胃气盛衰、太冲候肝）
  qie_point: ['额角', '耳前', '颊部（大迎）', '人迎', '寸口', '腹部', '冲门', '太溪', '冲阳', '太冲', '其他脉动点'],
  qie_state: ['洪大·实', '充盈', '虚小·虚', '微弱·寒', '节律不齐', '左右不等', '正常'],
  qie_depth: ['浮', '中', '沉', '难及'],
  men_site: [
    '额头', '胃脘', '胸腹', '下腹', '背部', '腰部', '肺俞', '大椎', '膏肓', '心俞', '脾俞',
    '肾俞', '八髎', '气海', '关元', '次髎', '其他部位',
  ],
  men_temp: ['凉', '温', '热', '左凉右温', '右凉左温', '无明显差'],
  men_dynamic: ['按之渐温', '按之渐冷', '先凉后热', '先热后凉'],
  men_moist: ['润', '干', '潮湿', '脱屑'],
  an_site: [
    '胃脘', '中脘', '脐旁左', '脐旁右', '脐下二寸', '脐中', '上脘—神阙', '巨阙—鸠尾', '胸胁',
    '少腹', '下腹', '背俞', '募穴', '腹部', '颈部', '其他部位',
  ],
  an_pluck_site: ['肘', '膝', '腘', '股', '项', '其他部位'],
  an_react: ['喜按', '拒按', '压痛', '结节', '硬块', '硬', '紧张', '松软', '麻', '舒适感', '无异常'],
  an_pluck_react: ['硬结', '松弛', '僵', '短', '缓', '紧', '条索', '无异常'],
  abd_sign: ['胃脘冷硬', '下腹凉', '下腹硬满', '全腹凉', '腹部拘急', '腹部松软', '拒按', '喜按', '压痛'],
  mer: MER.map((m) => `${m.id} ${m.name.replace(/经$/, '')}`),
  dx_site: ['脏腑', '经脉', '经络缝隙', '经筋', '表里', '气血', '上下', '五体（皮脉肉筋骨）'],
  // 病性（v4 补 五虚一逆：阳虚 / 阴虚 / 气虚 / 血虚 / 气逆）
  dx_prop: ['寒', '热', '虚', '实', '燥', '湿', '风', '气滞', '血瘀', '痰', '水饮', '郁', '阳虚', '阴虚', '气虚', '血虚', '气逆'],
  dx_course: ['病史短·新病', '久病', '反复发作', '突变加重', '宿疾并存'],
  abn_judge: ['多处异常', '变动突出', '单处轻微', '与主症关系密切', '与主症无关'],
  dx_relation: ['本经自病', '表里经同病', '同名经同病', '太阴阳明循环', '手足同病', '多经同病', '上下同病', '左右同病'],
  map_dir: ['经脉→症候', '症候→经脉', '双向互证'],
  map_proof: ['是动病', '络脉病', '经筋病', '是主病候', '经络气化', '脏腑功能', '循行部位', '交会穴'],
  map_result: ['吻合·可定病变经脉', '部分吻合·需再察', '不能对接·查宿疾或经络疲劳', '舍症从脉', '舍脉从症'],
  layers: ['皮部', '络脉', '经脉', '经筋', '分肉缝隙', '奇经'],
  abn_other: ['既往病痕迹', '症未显现·超前', '经络疲劳/紊乱', '并存宿疾', '待再察'],
  sel_basis: [
    '经脉间联系（本经·表里·邻近）',
    '器官组织所属',
    '脏腑所主',
    '是主病候',
    '经络气化特点',
    '经络诊察阳性反应',
    '症候结构与经脉循行',
  ],
  sel_method: ['本经', '表里经', '同名经', '五行生克', '开阖枢相配', '奇经八脉', '六经辨证'],
  sel_detail: [
    '阴病取阳', '阳病取阴', '阴阳并取', '太阴阳明循环', '病在手取足', '病在足取手',
    '手足同名同取', '对侧同名·巨刺缪刺', '虚者补其母', '实者泻其子', '相乘（木乘土）',
    '相侮（木侮金）', '手太阴+足太阳（开·宣散透达）', '手少阴+足少阳（枢·君相安位）',
    '手厥阴+足阳明（阖·理气降逆）', '手阳明+足厥阴（阖·开四关）', '督脉', '任脉', '冲脉',
    '带脉', '阴跷', '阳跷', '阴维', '阳维',
  ],
  acu_class: [
    '五输·井', '五输·荥', '五输·输', '五输·经', '五输·合', '原穴', '络穴', '郄穴',
    '背俞', '募穴', '八脉交会', '下合穴', '交会穴', '阳性反应点',
  ],
  combos: [
    '本经：原合', '本经：郄合', '本经：合络', '本经：原郄', '本经：合井', '五输子母',
    '表里：原合', '表里：原络', '表里：合井', '同名：原原', '同名：络络', '同名：合合',
    '奇经：八脉交会', '对穴', '单穴',
  ],
  techniques: ['平补平泻', '提插补泻', '捻转补泻', '徐疾补泻', '迎随补泻', '呼吸补泻', '开阖补泻'],
  others: ['电针', '刺络放血', '拔罐', '皮肤针', '穴位注射', '皮内针'],
  advice: [
    '避风寒·保暖', '调饮食·忌生冷肥甘', '畅情志·戒躁怒', '起居有常·勿过劳',
    '导引锻炼(八段锦/太极)', '按时服药', '记录症状日记', '忌烟酒', '定期复诊',
  ],
}

/** 六 · 施术方案 → 逐穴刺法：逐穴覆盖上方通用手法；留空＝同上方通用手法（毫针）。
 *  揲 / 弹拨 / 搓针 / 水罐 / 隔姜灸 为王居易氏常用手法（医案讲习录高频），v4 补入 */
export const POINT_METHODS = [
  '毫针', '点刺', '点刺出血', '刺络放血', '皮肤针', '艾灸', '隔姜灸', '温针灸', '火针', '揿针', '穴位注射', '埋线',
  '揲', '弹拨', '搓针', '水罐',
]

/** 逐穴刺法的操作 / 剂量占位提示（随所选刺法变化） */
export const PM_PH: Record<string, string> = {
  毫针: '如：直刺 0.5～0.8 寸，提插捻转得气',
  点刺: '如：点刺 3～5 点，挤出微血，不留针',
  点刺出血: '如：三棱针点刺 3～5 点，出血数滴',
  刺络放血: '如：局部血络点刺放血，血色转鲜红为度',
  皮肤针: '如：皮肤针叩刺至局部潮红',
  艾灸: '如：艾条温和灸 10 分钟，以温热不灼为度',
  温针灸: '如：针后温针灸 2 壮',
  火针: '如：火针点刺 3 次，速进疾出',
  揿针: '如：揿针留 24 小时，嘱自行按压',
  穴位注射: '如：维生素 B12 0.5ml 穴注',
  埋线: '如：可吸收线 2cm 埋入',
  // ---- 王氏手法（医案讲习录高频）----
  揲: '分层捏提、由浅入深再回浅，最后上提（揪）；须先循摸证实异常（如至出痧）',
  弹拨: '如：垂直于肌纤维方向拨动，同时让患者活动该部帮助经筋复位',
  搓针: '如：局部反应点搓针法，以得气为度',
  水罐: '如：局部水罐 10 分钟，罐后察罐斑',
  隔姜灸: '如：隔姜灸 3 壮，以皮肤红润不起泡为度',
}

export function pmPlaceholder(method: string): string {
  return PM_PH[method] || '操作 / 剂量（如：点刺3～5点；温针灸2壮）'
}

/** 常用对穴四组（0 常用 / 1 本经·表里·同名 / 2 奇经八脉 / 3 脏腑气血）的原始录入顺序 */
const DUI_RAW: [string, string][][] = [
  [
    ['太渊', '太白'], ['尺泽', '太渊'], ['大陵', '尺泽'], ['合谷', '太冲'], ['足三里', '丰隆'],
    ['内关', '内庭'], ['通里', '照海'], ['神门', '三阴交'], ['建里', '足三里'], ['气海', '照海'],
  ],
  [
    ['阴陵泉', '地机'], ['尺泽', '孔最'], ['太渊', '孔最'], ['尺泽', '列缺'], ['神门', '少海'],
    ['曲泉', '太冲'], ['曲泽', '大陵'], ['阴谷', '太溪'], ['太白', '足三里'], ['太白', '丰隆'],
    ['合谷', '列缺'], ['太溪', '飞扬'], ['神门', '支正'], ['神门', '太溪'], ['尺泽', '阴陵泉'],
    ['曲池', '足三里'],
  ],
  [
    ['列缺', '照海'], ['内关', '公孙'], ['外关', '足临泣'], ['申脉', '后溪'], ['内关', '照海'],
    ['外关', '申脉'], ['列缺', '后溪'], ['大椎', '后溪'], ['大椎', '足三里'], ['关元', '三阴交'],
  ],
  // 第 4 组「脏腑气血」（王居易对穴，医案讲习录；v4 新增）
  [
    ['太溪', '太冲'], ['内关', '蠡沟'], ['血海', '曲池'], ['阴郄', '复溜'], ['尺泽', '复溜'],
    ['复溜', '行间'], ['外关', '公孙'], ['支沟', '阳陵泉'], ['中脘', '丰隆'], ['人中', '委中'],
    ['腕骨', '京骨'], ['后顶', '后溪'], ['璇玑', '巨阙'], ['气海', '然谷'], ['商阳', '厉兑'],
    ['长强', '鸠尾'], ['至阳', '阳关'],
  ],
]

/** 穴名拼音排序键（取国标表的标准读音首项；未收录的穴名退回原名） */
const duoSortKey = (name: string): string => POINT_PINYIN[name]?.full[0] ?? name

/** 对穴组内按第一穴名拼音升序，同第一穴按第二穴名拼音升序 */
export function sortDuiGroup(group: readonly (readonly [string, string])[]): [string, string][] {
  return group.map((p): [string, string] => [p[0], p[1]]).sort((a, b) =>
    duoSortKey(a[0]).localeCompare(duoSortKey(b[0])) ||
    duoSortKey(a[1]).localeCompare(duoSortKey(b[1])),
  )
}

/** 常用对穴展示顺序（模板内联表已同步为同一顺序） */
export const DUI_LAYOUT: [string, string][][] = DUI_RAW.map(sortDuiGroup)

/** 对穴组标题（CaseForm 五节渲染用；与模板一致） */
export const DUI_TITLES = ['对穴', '本经·表里·同名', '奇经八脉', '脏腑气血']

/** v4 的「无 / 阴性」互斥选项：勾它清空同组其余项，勾其余项清它 */
export const NONE_OPTS: Record<string, string> = {
  contra: '以上均无',
  allergy: '否认过敏',
}

/* ---------------------------------------------------------------- 经脉 / 穴位查表 */

/** 经脉 chip 选项：[id, 全名]（含奇经） */
export const MER_OPTS: [string, string][] = ALL_M.map((m) => [m.id, m.name])
export const MER_DOTS: Record<string, string> = Object.fromEntries(ALL_M.map((m) => [m.id, mColor(m.id)]))
/** 仅十二经 + 任督（与模板 `MER` 同范围） */
export const MER12_OPTS: [string, string][] = MER.map((m) => [m.id, m.name])
export const MER12_DOTS: Record<string, string> = Object.fromEntries(MER.map((m) => [m.id, mColor(m.id)]))

/**
 * 模板经脉 chip 的显示名（短于 `m.name`：手太阴肺 / 足阳明胃 / 任脉…）。
 * 模板 `MER` / `MER_EXTRA` 的用词；`Chips` 的 `options` 传 id 数组、`labels` 传本表即可。
 */
const MER_CHIP_NAME: Record<string, string> = {
  LU: '手太阴肺', PC: '手厥阴心包', HT: '手少阴心', LI: '手阳明大肠', TE: '手少阳三焦', SI: '手太阳小肠',
  SP: '足太阴脾', LR: '足厥阴肝', KI: '足少阴肾', ST: '足阳明胃', BL: '足太阳膀胱', GB: '足少阳胆',
  CV: '任脉', GV: '督脉', CH: '冲脉', DAI: '带脉', YINW: '阴维', YANGW: '阳维', YINQ: '阴跷', YANGQ: '阳跷',
}
/** 全部经脉 id 列表（含奇经），与 `MER_LABELS` / `MER_DOTS` 配套给 `<Chips>` */
export const MER_IDS: string[] = ALL_M.map((m) => m.id)
export const MER_LABELS: Record<string, string> = Object.fromEntries(
  ALL_M.map((m) => [m.id, MER_CHIP_NAME[m.id] || m.name]),
)
/** 仅十二经 + 任督的 id 列表，与 `MER12_LABELS` / `MER12_DOTS` 配套 */
export const MER12_IDS: string[] = MER.map((m) => m.id)
export const MER12_LABELS: Record<string, string> = Object.fromEntries(
  MER.map((m) => [m.id, MER_CHIP_NAME[m.id] || m.name]),
)

/** 用于「极速录入」的经脉下拉选项（十二经 + 任督） */
export const MER_SELECT = MER.map((m) => ({ id: m.id, name: m.name }))
/** 对接总表 / 异常经脉等允许奇经的下拉 */
export const ALL_MER_SELECT = ALL_M.map((m) => ({ id: m.id, name: m.name }))

/**
 * 经脉 → 该经穴位名列表（按国标代码顺序）。
 * 模板的 `MER_PTS` 手写表只有部分常用穴；这里用国标 362 经穴表派生，更全且不会漏。
 */
export const MER_PTS: Record<string, string[]> = (() => {
  const out: Record<string, string[]> = {}
  for (const m of MER) out[m.id] = []
  for (const p of NATIONAL_POINTS) {
    if (out[p.mer]) out[p.mer].push(p.name)
  }
  return out
})()

/** 穴名 → 所属经脉 id（经外 / 查不到给 EX） */
export function pointMerOf(name: string): string {
  return NATIONAL_INDEX[name]?.mer || 'EX'
}

/** 穴名 → 国标代码 */
export function pointCodeOf(name: string): string {
  return NATIONAL_INDEX[name]?.code || 'EX'
}

/** 经脉全名（模板里用短口径不带「经」字；这里保持 data.ts 的规范全名） */
export const merLabel = mName

/** 拆术语：舌象 / 脉象 / 月经婚育 自由文本按分隔符切回条目（与模板 splitTerms 同口径） */
export function splitTerms(v: string | null | undefined): string[] {
  return String(v == null ? '' : v)
    .split(/[,，、;；/\s]+/)
    .filter(Boolean)
}

/* ---------------------------------------------------------------- 症状候选池
 *
 * 大夫在「主诉 / 起病经过 / 一般情况 / 加重缓解」里已经口述过的症状，
 * 到「辨经 · 对接总表」不该再敲第二遍。这里把自由文本拆成短症状短语，
 * 剥掉时间、连接词与诊治动作，按首次出现顺序去重，作为**候选**呈现。
 *
 * 口径刻意保守：只提供点选，不替医生写进 diff 结论；漏抽可自由输入，
 * 记入对接总表后其 sym 会回流候选池，即「自定义症状」的沉淀方式。
 */

/** 症状短语的分隔标点（比 splitTerms 多「。」与换行，病史常一句多症） */
const SYMPTOM_SPLIT_RE = /[,，、;；。\n\r/]+/
/** 括注（病程/诱因/侧别等补充说明，如「耳闷(手术后多年)」）先整段剥离，
 *  否则括注里的「手术/治疗/服用」会撞噪声词表，把真症状（耳闷）连坐丢弃 */
const SYMPTOM_PAREN_RE = /[（(][^（）()]*[）)]/g
/** 未闭合的括注（医生少打右括号）从（起剥到段尾 */
const SYMPTOM_OPEN_PAREN_RE = /[（(][^（）()]*$/
/** 首尾修饰标点：半角/全角破折号、减号、波浪号等（主诉速记常带「前额涨晕－」） */
const SYMPTOM_TRIM_RE = /^[\s：:（）()·—\-－–~～]+|[\s：:（）()·—\-－–~～]+$/g
/** 时间/日期叙述：连同「自」「开始/以来」一起剥掉，留下后面的症状 */
const SYMPTOM_TIME_RE = /(?:自)?(?:去年|今年|明年|前天|昨天|今日|昨日|数日后|\d+\s*(?:年|月|日|周|小时|天))(?:开始|以来|初|底|时)?/g
/** 片段开头的连接/言说词 */
const SYMPTOM_LEAD_RE = /^(?:且|并|又|再|同时|伴有|伴随|伴|出现|有|感|觉|仍|持续|逐渐|明显|可见|见|主要|以|为)+/
/** 明确非症状的诊治/检查/量度/叙述词，命中该片段即弃 */
const SYMPTOM_NOISE_RE = /(?:检查|射线|拍片|化验|手术|涂抹|外涂|口服|服用|注射|治疗|用药|处方|就诊|确诊|诊断|面积(?:约|扩大)|大小|病史|病程|既往|每周|一周|每月|每日|自行|有所|未见|无明显|症状|病情|患者|自感|约|复发(?:并|后)|扩散|扩大|摔倒|骑电动车)/
/** 短语长度上限：再长就是整句叙述，不适合当症状候选项。
 *  20 字：真机反馈「右腿上外侧上台阶或骑车时疼」13 字是单个症候短句，12 字上限会把它当叙述静默丢弃 */
const SYMPTOM_MAX_LEN = 20

/** 从若干自由文本字段提取症状短语候选（纯函数，保持出现顺序，去重） */
export function symptomCandidates(...texts: (string | null | undefined)[]): string[] {
  const out: string[] = []
  const seen = new Set<string>()
  for (const text of texts) {
    for (const raw of String(text == null ? '' : text).split(SYMPTOM_SPLIT_RE)) {
      let s = raw
        .replace(SYMPTOM_PAREN_RE, '')
        .replace(SYMPTOM_OPEN_PAREN_RE, '')
        .trim()
        .replace(SYMPTOM_TRIM_RE, '')
        .replace(SYMPTOM_TIME_RE, '')
        .replace(/(?:出现|见有|感有|觉有)/g, '')
        .replace(SYMPTOM_LEAD_RE, '')
        .trim()
      if (s.length < 2 || s.length > SYMPTOM_MAX_LEN) continue
      if (!/[\u4e00-\u9fa5]/.test(s) || SYMPTOM_NOISE_RE.test(s)) continue
      if (seen.has(s)) continue
      seen.add(s)
      out.push(s)
      if (out.length >= 24) return out
    }
  }
  return out
}

/**
 * 本诊候选池的唯一口径：辨经「对接总表」与验效复察「评分指标」共用。
 * 含舌象（舌质 / 舌苔 / 补充点选后即成候选），并回流对接总表已录入的自定义症状。
 */
export function symptomPoolOf(doc: Pick<CaseDoc, 'chief' | 'history' | 'exam' | 'diff'>): string[] {
  return symptomCandidates(
    doc.chief.text,
    doc.history.onset,
    doc.exam.tongueColor.join('，'),
    doc.exam.tongueCoat.join('，'),
    doc.exam.tongueNote,
    doc.history.factors,
    doc.diff.other,
    ...doc.diff.map.map((r) => r.sym),
  )
}

/** 七节目录（CaseStudio 顶部目录条与页面节头共用） */
export const CASE_SECTIONS: { id: string; no: string; title: string }[] = [
  { id: 'sec1', no: '一', title: '患者信息' },
  { id: 'sec2', no: '二', title: '经络诊察' },
  { id: 'sec3', no: '三', title: '辨经' },
  { id: 'sec4', no: '四', title: '选经' },
  { id: 'sec5', no: '五', title: '选穴配穴' },
  { id: 'sec6', no: '六', title: '施术方案' },
  { id: 'sec7', no: '七', title: '验效复察' },
]

/** 体部/经脉下拉等需要的奇经选项数（测试钉口径用） */
export const EXTRA_MER_IDS = EXTRA.map((m) => m.id)

/** 上诊参照信息（复诊沿用条 / 上诊阳性 / 上诊辨经 / 上诊处方 / 上诊针后 / 上诊四诊）：由 CaseStudio 计算传入表单 */
export interface CasePrev {
  visit: number
  date: string
  chief: string
  primary: string
  secondary: string[]
  main: string[]
  aux: string[]
  vasBefore: number
  vasAfter: number
  /** 上诊阳性反应摘要（无全文时为空） */
  findingsText: string
  /** 上诊处方摘要（主穴｜配穴） */
  rxText: string
  /** 上诊处方逐穴明细（含逐穴刺法 method / note；无全文时只有穴名与默认角色/侧别） */
  rxPoints: CaseRxPoint[]
  /** 上诊四诊：舌质 / 舌苔 / 脉象 / 问诊（v4 复诊预选沿用与「同上诊四诊」用） */
  tongue: string[]
  coat: string[]
  pulse: string[]
  inquiry: string
  /** 上诊四诊一行摘要（`舌 … · 苔 … · 脉 … · 问诊`；无全文时为空） */
  fourText: string
}
