// 穴名拼音检索：输入汉字 / 全拼 / 简拼（首字母）定位规范穴名。
// 纯逻辑、零 Vue/Tauri 依赖，供组件和测试共用。
import { POINT_PINYIN } from './point-pinyin.ts'
import { NATIONAL_ALIAS } from './national-points.ts'

export type PointHit = { name: string; rank: number; order: number }

/** 查询串归一化：小写，去空白/连字符/标点/数字，使 zF、z-f、zhong fu 等同义。 */
export function normalizeQuery(s: string): string {
  return s.trim().normalize('NFD').replace(/[\u0300-\u036f]/g, '').toLowerCase()
    .replace(/[\s\-_'’·.,，、/]/g, '').replace(/\d/g, '')
}

/** rank 越小越优先：0 精确，1 前缀，2 包含；-1 不匹配。 */
function rankOf(candidate: string, q: string): number {
  if (candidate === q) return 0
  if (candidate.startsWith(q)) return 1
  if (candidate.includes(q)) return 2
  return -1
}

/**
 * 按输入搜索候选穴名。汉字走穴名包含；拉丁字母走全拼/首字母变体。
 * 多音异读已在生成表中展开，任一正确读法均可命中。
 */
export function findPointHits(query: string, names: readonly string[], limit = 8): PointHit[] {
  const q = normalizeQuery(query)
  if (!q) return []
  const latin = /^[a-z]+$/.test(q)
  const hits: PointHit[] = []

  names.forEach((name, order) => {
    let rank = -1
    if (latin) {
      const p = POINT_PINYIN[name]
      if (!p) return
      // 默认读音在数组前部；一旦精确命中即可提前结束该穴的比较。
      for (const s of [...p.full, ...p.abbr]) {
        const r = rankOf(s, q)
        if (r >= 0 && (rank < 0 || r < rank)) rank = r
        if (rank === 0) break
      }
    } else {
      rank = rankOf(name, q)
      // 汉字别名也算命中：「人中」能找到「水沟」、「鼻通」找到「上迎香」
      if (rank < 0) {
        const p = POINT_PINYIN[name]
        if (p) {
          for (const a of p.aliases) {
            const r = rankOf(a, q)
            if (r >= 0 && (rank < 0 || r < rank)) rank = r
            if (rank === 0) break
          }
        }
      }
    }
    if (rank >= 0) hits.push({ name, rank, order })
  })

  hits.sort((a, b) => a.rank - b.rank || a.order - b.order)
  return hits.slice(0, limit)
}

export function searchPoints(query: string, names: readonly string[], limit = 8): string[] {
  return findPointHits(query, names, limit).map((h) => h.name)
}

export type PointResolution = {
  name: string
  resolved: boolean
  ambiguous: boolean
}

/**
 * 提交时把输入解析为规范穴名：仅当纯拉丁输入存在唯一精确命中时才转换，
 * 避免用户没点候选就把「zf」原样存进病例。多命中时原样返回并标记歧义。
 */
export function resolvePointName(input: string, names: readonly string[]): PointResolution {
  const raw = input.trim()
  // 国标别名精确命中直接归一到规范穴名（人中 → 水沟、胆囊穴 → 胆囊）
  const canonical = NATIONAL_ALIAS[raw]
  if (canonical) return { name: canonical, resolved: true, ambiguous: false }
  const q = normalizeQuery(raw)
  if (!q || !/^[a-z]+$/.test(q)) return { name: raw, resolved: false, ambiguous: false }
  const exact = findPointHits(raw, names, names.length).filter((h) => h.rank === 0)
  if (exact.length === 1) return { name: exact[0].name, resolved: true, ambiguous: false }
  if (exact.length > 1) return { name: raw, resolved: false, ambiguous: true }
  return { name: raw, resolved: false, ambiguous: false }
}
