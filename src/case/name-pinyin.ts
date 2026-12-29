// 姓名拼音检索：输入汉字 / 全拼 / 简拼 / 混拼（zhangjm）定位患者。
// 纯逻辑、零 Vue/Tauri 依赖，供组件和测试共用（与 point-search.ts 同一套路）。
// 读音表由 tools/gen_char_pinyin.py 生成（char-pinyin.ts），含异读，
// 姓氏多音（单 shan、曾 zeng、解 xie、仇 qiu…）任一读法均可命中。
import { CHAR_PINYIN_RAW } from './char-pinyin.ts'

/** 查询串归一化：小写、去声调符号与分隔符。**保留数字**——目录名可能是「张三1」。 */
function normalizeNameQuery(s: string): string {
  return s.trim().normalize('NFD').replace(/[\u0300-\u036f]/g, '').toLowerCase()
    .replace(/[\s\-_'’·.,，、/]/g, '')
}

type Tok = { readings: string[]; abbrs: string[] }

const CHAR_MAP = new Map<string, string[]>()
for (const m of CHAR_PINYIN_RAW.matchAll(/([\u3400-\u4dbf\u4e00-\u9fff])([a-z/]+)/g)) {
  CHAR_MAP.set(m[1], m[2].split('/'))
}

/** 姓名解析缓存：选择器每次击键都要对所有患者跑一遍，名字集合稳定、值得缓存 */
const tokCache = new Map<string, Tok[]>()
const TOK_CACHE_MAX = 2048

/** 姓名 → token 序列。ASCII 字母数字按字面参与匹配；生僻字堵死该路径。 */
function tokensOf(name: string): Tok[] {
  const hit = tokCache.get(name)
  if (hit) return hit
  const toks: Tok[] = []
  for (const ch of name) {
    if (/[a-z0-9]/i.test(ch)) {
      const c = ch.toLowerCase()
      toks.push({ readings: [c], abbrs: [c] })
      continue
    }
    if (/[\s·．.．]/.test(ch)) continue // 姓名分隔符直接跳过
    const rs = CHAR_MAP.get(ch)
    if (rs) {
      toks.push({ readings: rs, abbrs: [...new Set(rs.map((r) => r[0]))] })
    } else {
      toks.push({ readings: [], abbrs: [] })
    }
  }
  if (tokCache.size >= TOK_CACHE_MAX) tokCache.clear()
  tokCache.set(name, toks)
  return toks
}

/**
 * 姓名 vs 拼音查询的匹配度。
 * 返回 rank：0 整名全拼/简拼精确（zjm→张建民），1 整名前缀（zhangj→张建…），
 * 2 从名字中段命中（jianmin→张建民），-1 不匹配。
 * 每个汉字可按「该字任一读音的整段」或「该字任一读音的首字母」消耗查询，
 * 因此全拼 / 简拼 / 混拼（zhangjm）天然都支持。
 */
export function matchNamePinyin(name: string, query: string): number {
  const q = normalizeNameQuery(query)
  if (!q) return -1
  const toks = tokensOf(name)
  if (!toks.length) return -1
  // dfs(i, j) = 从第 i 个字开始消耗 q[j..]，最少剩几个字没被查询覆盖；∞ = 不可行
  const memo = new Map<number, number>()
  function dfs(i: number, j: number): number {
    if (j === q.length) return toks.length - i
    if (i >= toks.length) return Infinity
    const key = i * (q.length + 1) + j
    const hit = memo.get(key)
    if (hit !== undefined) return hit
    const t = toks[i]
    let best = Infinity
    for (const r of t.readings) {
      if (!r) continue
      if (q.startsWith(r, j)) best = Math.min(best, dfs(i + 1, j + r.length))
      else if (r.startsWith(q.slice(j))) best = Math.min(best, toks.length - i) // 查询停在该字读音中途
    }
    if (t.abbrs.some((a) => a === q[j])) best = Math.min(best, dfs(i + 1, j + 1))
    memo.set(key, best)
    return best
  }
  const whole = dfs(0, 0)
  if (whole === 0) return 0
  if (whole < Infinity) return 1
  for (let s = 1; s < toks.length; s++) {
    if (dfs(s, 0) < Infinity) return 2
  }
  return -1
}
