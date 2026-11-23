#!/usr/bin/env python3
"""从 docs/经络列表.txt（2006 版国标穴位表）生成 src/case/national-points.ts。

一次性构建工具，运行时零依赖。源文件格式：
  经脉标题  `1｜手太阴肺经（LU，11穴）`
  穴位行    `中府LU1、云门LU2、…`（可有「头面颈：」等分组前缀）
  别名      穴名前 `夹脊（华佗夹脊）EX-B2` 或代码后 `水沟GV26（即人中）`
  印堂      单独说明行 `印堂GV29：原为经外奇穴…`

⚠️ 源行「原为经外奇穴」也含「经外奇穴」四字，奇穴大标题必须用
`startswith('2006版国标')` 判定，否则印堂会被吃掉，总数从 408 变 407。

现行图谱 data.ts 的 P_INDEX 有 5 个穴名不在国标：安眠、牵正（经验穴，保留为补充穴）、
胆囊穴 / 膝眼 / 阑尾穴（国标分别作 胆囊 EX-LE6 / 内膝眼 EX-LE4 / 阑尾 EX-LE7，收为别名）。
"""
from __future__ import annotations

import json
import re
import subprocess
import sys
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
SRC = ROOT / 'docs' / '经络列表.txt'
OUT = ROOT / 'zhiluo' / 'src' / 'case' / 'national-points.ts'

POINT = re.compile(
    r'([\u4e00-\u9fff]{1,6})(?:（([^）]+)）)?'
    r'((?:EX-[A-Z]{1,3}|[A-Z]{2})\d{1,2})'
    r'(?:（([^）]+)）)?'
)
HEAD = re.compile(r'^\d+｜[^（]+（([A-Z]{2})，\d+穴')

# 每经应有穴数，含 GV 的印堂（29）。源文件改版时用它拦截，避免静默少穴。
EXPECTED = {
    'LU': 11, 'LI': 20, 'ST': 45, 'SP': 21, 'HT': 9, 'SI': 19, 'BL': 67,
    'KI': 27, 'PC': 9, 'TE': 23, 'GB': 44, 'LR': 14, 'GV': 29, 'CV': 24, 'EX': 46,
}
# P_INDEX 里图上有、但国标未收的旧名 → 国标规范名（None = 保留为补充穴）
LEGACY_ALIAS = {'胆囊穴': '胆囊', '膝眼': '内膝眼', '阑尾穴': '阑尾'}
LEGACY_EXTRA = ['安眠', '牵正']

# 源文件与 GB/T 12346 正名不一致的字（异体/形近字），按国标规范化，
# 原名收为别名：老数据里的旧写法仍能检索到同一穴。
NAME_FIX = {'耳禾髎': '耳和髎', '瘛脉': '瘈脉'}   # TE22 / TE18


def parse() -> list[dict]:
    rows: list[dict] = []
    for raw in SRC.read_text(encoding='utf-8').splitlines():
        line = raw.strip()
        if not line:
            continue
        if line.startswith('印堂GV29'):
            rows.append({'name': '印堂', 'code': 'GV29', 'mer': 'GV', 'aliases': []})
            continue
        if line.startswith('2006版国标') and '经外奇穴' in line:
            continue
        if HEAD.match(line) or 'dokumen.pub' in line:
            continue
        # 去掉「头面颈：」「背腰第一侧线：」等分组前缀
        body = re.sub(r'^[^：]{2,10}：', '', line)
        for m in POINT.finditer(body):
            name, before, code, after = m.groups()
            aliases = []
            for a in (before, after):
                if not a:
                    continue
                a = a.strip()
                if a.startswith('即'):
                    a = a[1:]
                if a and a != name:
                    aliases.append(a)
            rows.append({
                'name': name,
                'code': code,
                'mer': 'EX' if code.startswith('EX-') else code[:2],
                'aliases': aliases,
            })
    return rows


def main() -> None:
    rows = parse()
    # 先按国标正名规范化，原名降为别名（别名可检索，落库写规范名）
    for r in rows:
        canon = NAME_FIX.get(r['name'])
        if canon:
            if r['name'] not in r['aliases']:
                r['aliases'].append(r['name'])
            r['name'] = canon
    by_name: dict[str, dict] = {}
    for r in rows:
        old = by_name.get(r['name'])
        if old:
            if old['code'] != r['code']:
                sys.exit(f'同名不同码，拒绝生成：{r["name"]} {old["code"]} / {r["code"]}')
            for a in r['aliases']:
                if a not in old['aliases']:
                    old['aliases'].append(a)
        else:
            by_name[r['name']] = r

    # 先校验**纯国标**数据，再加兼容穴 —— 否则补充的 2 个经验穴会把 EX 从 46 抬到 48，
    # 让源文件少穴的真实错误被掩盖。
    national_counts = Counter(r['mer'] for r in by_name.values())
    for mer, want in EXPECTED.items():
        got = national_counts.get(mer, 0)
        if got != want:
            sys.exit(f'国标 {mer} 穴数 {got} != 预期 {want}，源文件可能改版，拒绝覆盖输出')

    # 国标旧名兼容：确认目标穴存在后收为别名，绝不凭空造穴
    for legacy, canonical in LEGACY_ALIAS.items():
        if canonical not in by_name:
            sys.exit(f'图谱旧名 {legacy} 的国标目标 {canonical} 不存在，拒绝生成')
        if legacy not in by_name[canonical]['aliases']:
            by_name[canonical]['aliases'].append(legacy)
    for name in LEGACY_EXTRA:
        if name in by_name:
            sys.exit(f'{name} 已在国标中，勿重复补充')
        by_name[name] = {'name': name, 'code': 'EX', 'mer': 'EX', 'aliases': []}

    # 按传统十四经流注顺序（而非字母序），同经按穴号。
    # 字母序会让 LR（中封 LR4）排在 LU（中府 LU1）前面，把 zf 的第一候选挤走。
    MER_ORDER = ['LU', 'LI', 'ST', 'SP', 'HT', 'SI', 'BL', 'KI', 'PC', 'TE',
                 'GB', 'LR', 'GV', 'CV', 'EX']

    def sort_key(item: tuple[str, dict]) -> tuple[int, int, str]:
        _name, r = item
        mer = MER_ORDER.index(r['mer']) if r['mer'] in MER_ORDER else len(MER_ORDER)
        m = re.search(r'(\d+)$', r['code'])
        return mer, (int(m.group(1)) if m else 0), _name

    points = [r for _name, r in sorted(by_name.items(), key=sort_key)]
    counts = Counter(r['mer'] for r in points)

    def q(s: str) -> str:
        return "'" + s.replace("'", "\\'") + "'"

    lines = [
        '// 本文件由 tools/gen_national_points.py 从 docs/经络列表.txt 生成，勿手改。',
        '// 数据源：2006 版国标（362 经穴 + 46 经外奇穴），另补图谱在用的安眠/牵正 2 个经验穴。',
        '// 别名（人中→水沟、胆囊穴→胆囊 等）一并收录，检索时按规范名落库。',
        'export type NationalPoint = { name: string; code: string; mer: string; aliases: string[] }',
        '',
        'export const NATIONAL_POINTS: NationalPoint[] = [',
    ]
    for r in points:
        aliases = ', '.join(q(a) for a in r['aliases'])
        lines.append(f"  {{ name: {q(r['name'])}, code: {q(r['code'])}, "
                     f"mer: {q(r['mer'])}, aliases: [{aliases}] }},")
    lines += [
        ']',
        '',
        'export const NATIONAL_INDEX: Record<string, NationalPoint> = {}',
        'for (const p of NATIONAL_POINTS) NATIONAL_INDEX[p.name] = p',
        '',
        '/** 别名 → 规范穴名（人中找到水沟、鼻通找到上迎香、胆囊穴找到胆囊） */',
        'export const NATIONAL_ALIAS: Record<string, string> = {}',
        'for (const p of NATIONAL_POINTS) {',
        "  for (const a of p.aliases) if (a !== p.name && !NATIONAL_ALIAS[a]) NATIONAL_ALIAS[a] = p.name",
        '}',
        '',
        '/** 输入框候选：国标规范穴名（不含别名，别名选中后仍写规范名） */',
        'export const NATIONAL_NAMES: string[] = NATIONAL_POINTS.map((p) => p.name)',
        '',
    ]
    OUT.write_text('\n'.join(lines), encoding='utf-8')
    print(f'生成 {OUT.relative_to(ROOT)}：{len(points)} 穴，'
          f'{sum(len(r["aliases"]) for r in points)} 别名；'
          f'各经 {json.dumps(dict(sorted(counts.items())), ensure_ascii=False)}')


if __name__ == '__main__':
    main()
