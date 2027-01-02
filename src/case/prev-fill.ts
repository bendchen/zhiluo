// 复诊「带入上诊内容」的字段拷贝口径（纯函数，零 Vue / DOM，node --test 可直接 import）。
//
// 复诊建草稿默认「只带人、不带辨」；医生若想沿用上诊某项再按本诊改，
// 可点该项旁的「带入上诊内容」按钮，按下面的白名单逐项拷贝。
// 只覆盖**有值**的字段，不替医生下结论；上诊为空时按钮不可用。

import type { CaseDoc } from './types.ts'

/** 默认不带入、但允许按项显式带入上诊的字段路径白名单 */
export const PREV_FILL_PATHS = [
  // 一 · 患者信息节内的病史项（起病 / 性质 / 加重缓解 / 诊疗经过 / 伴随：复诊默认重录，按需带入）
  'history.onset', 'history.nature', 'history.factors', 'history.prior', 'history.accompany',
  // 一 · 患者信息节内的四诊与禁忌调整（v4：舌质 / 舌苔 / 补充 / 望闻问 / 脉象 / 兼脉）
  'exam.spirit', 'exam.face', 'exam.body', 'exam.tongueColor', 'exam.tongueCoat', 'exam.tongueNote',
  'exam.hearing', 'exam.inquiry', 'exam.pulse', 'exam.pulseNote', 'exam.contraAdjust',
  // 二 · 经络诊察
  'exam.findings',
  // 三 · 辨经与诊断
  'diff.struct', 'diff.site', 'diff.prop', 'diff.course', 'diff.other', 'diff.chronic',
  'diff.abn', 'diff.judge', 'diff.dir', 'diff.map', 'diff.result',
  'diff.primary', 'diff.secondary', 'diff.relation', 'diff.layer', 'diff.otherWhy',
  'dx.tcm',
  // 四 · 选经
  'sel.basis', 'sel.method', 'sel.detail', 'sel.condition', 'sel.main', 'sel.aux',
  'sel.side', 'sel.why',
  // 五 · 选穴配穴
  'rx.points', 'rx.rationale', 'rx.combos', 'rx.classes',
  // 六 · 施术方案
  'op.position', 'op.technique', 'op.techniques', 'op.retention', 'op.rounds',
  'op.moxa', 'op.moxaDose', 'op.others', 'op.otherNote', 'op.incident',
  // 七 · 验效复察（out.before 已自动接上诊针后，out.after 属本诊治后，均不可带入）
  'out.metric', 'out.frequency', 'out.response', 'out.examChange',
  'out.freq', 'out.course', 'out.advice', 'out.adviceNote', 'out.nextFocus',
] as const

const ALLOWED = new Set<string>(PREV_FILL_PATHS)

function splitPath(path: string): [string, string] | null {
  if (!ALLOWED.has(path)) return null
  const i = path.indexOf('.')
  if (i <= 0 || i === path.length - 1) return null
  return [path.slice(0, i), path.slice(i + 1)]
}

function sectionOf(doc: CaseDoc, sec: string): Record<string, unknown> | null {
  const obj = (doc as unknown as Record<string, unknown>)[sec]
  return obj && typeof obj === 'object' ? (obj as Record<string, unknown>) : null
}

/** 取上诊某字段的值；非白名单路径一律返回 '' */
export function prevFieldValue(doc: CaseDoc, path: string): unknown {
  const p = splitPath(path)
  if (!p) return ''
  const sec = sectionOf(doc, p[0])
  return sec ? sec[p[1]] : ''
}

/** 上诊该字段是否有可带入内容（空串 / 空数组 / 空对象 / null 视为无） */
export function hasPrevValue(doc: CaseDoc, path: string): boolean {
  const v = prevFieldValue(doc, path)
  if (v == null) return false
  if (typeof v === 'string') return v.trim() !== ''
  if (Array.isArray(v)) return v.length > 0
  if (typeof v === 'object') return Object.keys(v).length > 0
  return true
}

/** 深拷贝，避免本诊与上诊共享嵌套引用 */
function cloneVal(v: unknown): unknown {
  if (Array.isArray(v)) return v.map(cloneVal)
  if (v && typeof v === 'object') {
    return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, cloneVal(x)]))
  }
  return v
}

/** 按路径把上诊有值的字段拷进本诊，返回实际带入的条数 */
export function copyPrevFields(cur: CaseDoc, prev: CaseDoc, paths: readonly string[]): number {
  let n = 0
  for (const path of paths) {
    const p = splitPath(path)
    if (!p || !hasPrevValue(prev, path)) continue
    const target = sectionOf(cur, p[0])
    if (!target) continue
    target[p[1]] = cloneVal(prevFieldValue(prev, path))
    n++
  }
  return n
}
