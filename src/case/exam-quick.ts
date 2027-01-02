// 察经「一行快录」解析：把「外关 压痛」/「孔最 结节 左前臂」这类一行输入拆成
// 穴位（规范名，去重）、特征词（命中该手法卡的词表）、其余备注文字。
// 纯函数（零 Vue 依赖），供 ExamSection 与单测共用。
import { OPT, type Act } from './options.ts'
import { resolvePointName } from './point-search.ts'
import { NATIONAL_NAMES } from './national-points.ts'

/** 各手法卡可选特征词对应的词表键（与 ExamSection CARDS.groups 同口径，按法含腹诊） */
const TAG_KEYS: Record<string, string[]> = {
  切: ['qie_point', 'qie_state', 'qie_depth'],
  循推: ['xt_layer', 'xt_shape', 'xt_reaction'],
  审: ['shen_site', 'shen_vessel', 'shen_skin', 'shen_symptom', 'shen_other'],
  扪: ['men_site', 'men_temp', 'men_dynamic', 'men_moist'],
  按: ['an_site', 'an_react', 'an_pluck_site', 'an_pluck_react', 'abd_sign'],
}

export interface QuickParse {
  /** 规范穴名（按出现顺序，去重） */
  points: string[]
  /** 命中词表的特征词（如 压痛 / 结节 / 条索 / 凉） */
  signs: string[]
  /** 其余文字：并入备注 */
  texts: string[]
}

export function parseQuickFinding(raw: string, act: Act | string): QuickParse {
  const out: QuickParse = { points: [], signs: [], texts: [] }
  const text = raw.trim()
  if (!text) return out
  if (act === '切') {
    out.texts.push(text)
    return out
  }
  const pool = new Set((TAG_KEYS[act] || []).flatMap((k) => OPT[k] || []))
  for (const t of text.split(/[\s,，、;；]+/).filter(Boolean)) {
    const r = resolvePointName(t, NATIONAL_NAMES)
    // 中文规范穴名（如「外关」）resolvePointName 只归一别名/拼音，resolved 为 false ⇒ 需再查名称表
    const isPoint = !!r.name && !r.ambiguous && (r.resolved || NATIONAL_NAMES.includes(r.name))
    if (isPoint) {
      if (!out.points.includes(r.name)) out.points.push(r.name)
    } else if (pool.has(t)) {
      out.signs.push(t)
    } else {
      out.texts.push(t)
    }
  }
  return out
}
