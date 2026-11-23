// 病例字典（`~/.zhiluo/case_dict.db` 的只读视图）在前端的**解析与降级**。
//
// ## 契约来源
//
// `get_case_dict_cmd` 返回 Rust `casedict::DictSnapshot` 的 serde JSON —— **字段名是
// snake_case**（`schema_version` / `group_code` / `bind_path` / …），不是 camelCase。
// Rust 侧改动必须同步改这里；错一个键就是「下拉框空白 + 不报错」的静默失败。
//
// ## 降级是硬要求
//
// `case.json` 里存的是 `dict_item.code`（稳定键），**label 只在显示层**。所以字典缺失 /
// 版本落后 / 用户删了某项时，前端必须把未知 code **显示成 code 本身**，不得报错、不得留空
// —— 医案正文（`note.md`）里有中文穴名兜底，可读性不依赖字典。

export interface DictGroup {
  code: string
  label: string
  /** 指向病例 JSON 的字段路径（如 `chief.region`）—— 表单据此自动绑定 */
  bind_path: string
  /** `select` | `chips` */
  widget: string
  multi: boolean
  sort: number
  remark: string
}

export interface DictItem {
  group_code: string
  /** 写进病例的稳定键 */
  code: string
  /** 只管显示；字典缺失时用 code 顶替 */
  label: string
  hint: string
  /** 该选项适用的经脉 id（归经提示用） */
  meridians: string[]
  extra: unknown
  sort: number
  /** `seed` | `user` */
  origin: string
}

export interface DictMeridian {
  code: string
  name: string
  short: string
  six: string
  color: string
  sort: number
}

export interface DictSnapshot {
  schema_version: number
  seed_version: string
  groups: DictGroup[]
  items: DictItem[]
  meridians: DictMeridian[]
}

const isObj = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !Array.isArray(v)
const str = (v: unknown) => (typeof v === 'string' ? v : typeof v === 'number' ? String(v) : '')
const num = (v: unknown, d = 0) => (Number.isFinite(Number(v)) ? Number(v) : d)
const arr = (v: unknown) => (Array.isArray(v) ? v : [])

/** 缺省快照：字典读不出来时的**空表**（不是 `null`，调用方不必到处判空） */
export function emptyDict(): DictSnapshot {
  return { schema_version: 0, seed_version: '', groups: [], items: [], meridians: [] }
}

/**
 * 把 IPC 回来的任意值收成 `DictSnapshot`。
 *
 * 三条原则：**形状错就当空**、**单条错就跳过那一条**、**永不抛**。
 * 字典是显示层的附件，坏掉最多让下拉框退化成「只有已选值」，不该让整个病例页白屏。
 */
export function normalizeDictSnapshot(raw: unknown): DictSnapshot {
  if (!isObj(raw)) return emptyDict()

  const groups: DictGroup[] = arr(raw.groups)
    .filter(isObj)
    .map((g) => ({
      code: str(g.code),
      label: str(g.label) || str(g.code),
      bind_path: str(g.bind_path),
      widget: str(g.widget) === 'chips' ? 'chips' : 'select',
      multi: g.multi === true || g.multi === 1,
      sort: num(g.sort),
      remark: str(g.remark),
    }))
    .filter((g) => g.code !== '')

  const items: DictItem[] = arr(raw.items)
    .filter(isObj)
    .map((i) => ({
      group_code: str(i.group_code),
      code: str(i.code),
      label: str(i.label) || str(i.code),
      hint: str(i.hint),
      meridians: arr(i.meridians).map(str).filter(Boolean),
      extra: i.extra,
      sort: num(i.sort),
      origin: str(i.origin) || 'seed',
    }))
    .filter((i) => i.group_code !== '' && i.code !== '')

  const meridians: DictMeridian[] = arr(raw.meridians)
    .filter(isObj)
    .map((m) => ({
      code: str(m.code),
      name: str(m.name) || str(m.code),
      short: str(m.short) || str(m.code),
      six: str(m.six),
      color: str(m.color),
      sort: num(m.sort),
    }))
    .filter((m) => m.code !== '')

  return {
    schema_version: num(raw.schema_version),
    seed_version: str(raw.seed_version),
    groups,
    items,
    meridians,
  }
}

/** 按 `code` 取字段组 */
export const dictGroup = (d: DictSnapshot, code: string): DictGroup | undefined =>
  d.groups.find((g) => g.code === code)

/** 按 `bind_path` 取字段组 —— 表单靠它把「字典行」绑到「病例字段」 */
export const dictGroupByPath = (d: DictSnapshot, bindPath: string): DictGroup | undefined =>
  d.groups.find((g) => g.bind_path === bindPath)

/** 某组的选项，按 `sort` 再按 `code`（与 Rust 的 `ORDER BY sort, code` 同序） */
export function dictItems(d: DictSnapshot, groupCode: string): DictItem[] {
  return d.items
    .filter((i) => i.group_code === groupCode)
    .slice()
    .sort((a, b) => a.sort - b.sort || (a.code < b.code ? -1 : a.code > b.code ? 1 : 0))
}

/** 选项的 label；**查不到就返回 code 本身**（降级口径，见文件头） */
export function dictLabel(d: DictSnapshot, groupCode: string, code: string): string {
  if (!code) return ''
  const hit = d.items.find((i) => i.group_code === groupCode && i.code === code)
  return hit ? hit.label : code
}

/** 一批 code → label，保持原顺序（多选 chip 的显示用） */
export const dictLabels = (d: DictSnapshot, groupCode: string, codes: string[]): string[] =>
  codes.map((c) => dictLabel(d, groupCode, c))

/** 反查：界面上的 label（或 code 本身）→ 稳定键 code；认不出返回 `''` */
export function dictCodeOf(d: DictSnapshot, groupCode: string, labelOrCode: string): string {
  const s = labelOrCode.trim()
  if (!s) return ''
  const byCode = d.items.find((i) => i.group_code === groupCode && i.code === s)
  if (byCode) return byCode.code
  const byLabel = d.items.find((i) => i.group_code === groupCode && i.label === s)
  return byLabel ? byLabel.code : ''
}

/** 经脉主数据；查不到时把 code 当名称（不返回 undefined，调用方少一层判空） */
export function dictMeridian(d: DictSnapshot, code: string): DictMeridian {
  const hit = d.meridians.find((m) => m.code === code)
  if (hit) return hit
  return { code, name: code || '未注明', short: code || '未注明', six: '', color: '#988c74', sort: 9999 }
}
