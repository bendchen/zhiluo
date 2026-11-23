#!/usr/bin/env python3
"""从 src/case/national-points.ts（国标穴位表）生成 src/case/point-pinyin.ts。

一次性构建工具，运行时零依赖：应用离线运行，不引入 pinyin 库；生成的静态表
远小于一个拼音库。穴名与别名都参与拼音索引，别名命中后仍写规范穴名。

中医穴位有多音异读（大肠俞 shu / 郄门 xi / 行间 xing 等），pypinyin 默认读音
并不总对，因此对少数几个异读字补入经典读音。⚠️ 不要并入全部单字 heteronym：
「承」的异读 zhěng 会让「承扶 chengfu」也生成 zhengfu/zf，把 zf 的第一候选
从中府挤掉（410 穴池里实测踩到）。默认读音排在最前。

前置：先跑 `python3 tools/gen_national_points.py` 生成国标表。
用法：
  python3 -m pip install --target /tmp/pypinyin_lib pypinyin
  PYTHONPATH=/tmp/pypinyin_lib python3 tools/gen_point_pinyin.py
"""
from __future__ import annotations

import itertools
import re
import sys
from pathlib import Path

try:
    from pypinyin import Style, pinyin
except ImportError:
    sys.exit('需要 pypinyin：python3 -m pip install --target /tmp/pypinyin_lib pypinyin')

ROOT = Path(__file__).resolve().parent.parent
NATIONAL_TS = ROOT / 'src' / 'case' / 'national-points.ts'
OUT_TS = ROOT / 'src' / 'case' / 'point-pinyin.ts'

POINT_RE = re.compile(
    r"\{\s*name: '([^']+)',\s*code: '([^']+)',\s*mer: '([^']+)',\s*aliases: \[([^\]]*)\]\s*\}"
)


def read_points() -> list[tuple[str, list[str]]]:
    text = NATIONAL_TS.read_text(encoding='utf-8')
    points: list[tuple[str, list[str]]] = []
    for m in POINT_RE.finditer(text):
        name, _code, _mer, aliases_raw = m.groups()
        aliases = re.findall(r"'([^']+)'", aliases_raw)
        points.append((name, aliases))
    if len(points) < 400:
        sys.exit(f'抓到的国标穴名过少（{len(points)}），'
                 f'请先跑 tools/gen_national_points.py，拒绝覆盖输出')
    return points


# 中医穴位语境下 pypinyin 词组读音给错的字。值是**标准读音**（GB/T 12346 与
# 教材注音），生成时排到该字读音首位；pypinyin 默认读音保留在后作容错，
# 这样「输 zf 得中封」这类次序问题与「输 cuanzhu 查不到攒竹」都能解决。
# 只覆盖这些字：并入全部单字 heteronym 会造噪声（承 zhěng → zhengfu/zf 把
# zf 的第一候选从中府挤成承扶，410 穴池实测踩到）。
TCM_CANON: dict[str, str] = {
    '俞': 'shu',    # 背俞穴：肺俞/胃俞/大肠俞/俞府…（pypinyin 给 yú）
    '郄': 'xi',     # 郄门 PC4 / 阴郄 HT6 / 浮郄 BL38（给 qiè）
    '行': 'xing',   # 行间 LR2（给 háng）
    '椎': 'zhui',   # 大椎 GV14 / 十七椎（给 chuí）
    '长': 'chang',  # 长强 GV1（给 zhǎng）
    '率': 'shuai',  # 率谷 GB8（给 lǜ）
    '攒': 'cuan',   # 攒竹 BL2（给 zǎn，正确读音此前完全缺失）
    '参': 'shen',   # 仆参 BL61（给 cān，正确读音此前缺失）
    '都': 'du',     # 阴都 KI19（给 dōu；大都/中都本就 du）
    '龈': 'yin',    # 龈交 GV28（给 kěn，正确读音此前缺失）
}


def variants(word: str, cap: int = 8) -> tuple[list[str], list[str]]:
    """返回 (全拼变体, 首字母变体)，默认读音优先，最多 cap 个组合。"""
    # 必须 heteronym=False：只取词组默认读音。heteronym=True 会把「承」的 zhěng
    # 等全部单字读音带回来，噪声变体重新挤占正确穴位。
    per_char = pinyin(word, heteronym=False, style=Style.NORMAL)
    syllables: list[list[str]] = []
    for i, ch in enumerate(word):
        canon = TCM_CANON.get(ch)
        readings = ([canon, *(r for r in per_char[i] if r != canon)]
                    if canon else [*per_char[i]])
        uniq = list(dict.fromkeys(r for r in readings if re.fullmatch(r'[a-z]+', r)))
        if not uniq:
            return [], []
        syllables.append(uniq)

    full: list[str] = []
    abbr: list[str] = []
    for combo in itertools.product(*syllables):
        f = ''.join(combo)
        a = ''.join(s[0] for s in combo)
        if f not in full:
            full.append(f)
        if a not in abbr:
            abbr.append(a)
        if len(full) >= cap:
            break
    return full, abbr


def all_variants(name: str, aliases: list[str]) -> tuple[list[str], list[str]]:
    """规范名变体在前、别名变体在后，保证默认穴名的读音优先命中。"""
    full: list[str] = []
    abbr: list[str] = []
    for word in [name, *aliases]:
        f, a = variants(word)
        for target, values in ((full, f), (abbr, a)):
            for v in values:
                if v not in target:
                    target.append(v)
        if not f and word == name:
            raise SystemExit(f'无法生成拼音：{name}')
    return full, abbr


def main() -> None:
    rows: list[tuple[str, list[str], list[str], list[str]]] = []
    for name, aliases in read_points():
        full, abbr = all_variants(name, aliases)
        rows.append((name, full, abbr, aliases))

    lines = [
        '// 本文件由 tools/gen_point_pinyin.py 从国标穴位表生成，勿手工修改。',
        '// 规范穴名 → 全拼/首字母变体（含多音异读 + 别名读音，中医标准读音优先）。',
        '// 生成时使用 pypinyin，仅构建期依赖；应用运行时不引入任何拼音库。',
        'export type PointPinyin = { full: string[]; abbr: string[]; aliases: string[] }',
        '',
        'export const POINT_PINYIN: Record<string, PointPinyin> = {',
    ]
    for name, full, abbr, aliases in rows:
        f = ', '.join(f"'{x}'" for x in full)
        a = ', '.join(f"'{x}'" for x in abbr)
        al = ', '.join(f"'{x}'" for x in aliases)
        lines.append(f"  '{name}': {{ full: [{f}], abbr: [{a}], aliases: [{al}] }},")
    lines += ['}', '']
    OUT_TS.write_text('\n'.join(lines), encoding='utf-8')

    print(f'生成 {OUT_TS.relative_to(ROOT)}：{len(rows)} 穴，'
          f'全拼 {sum(len(f) for _, f, _, _ in rows)} / '
          f'首字母 {sum(len(a) for _, _, a, _ in rows)} 变体')


if __name__ == '__main__':
    main()
