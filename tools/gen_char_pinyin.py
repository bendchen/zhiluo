#!/usr/bin/env python3
"""生成 src/case/char-pinyin.ts：CJK 每字 → 全拼读音（含异读）。

患者姓名检索用（复诊调出 ⌘K）：输入 zjm 定位「张建民」。与穴位表
（gen_point_pinyin.py，词组默认读音）不同，人名用字必须取 **全部异读**：
单/曾/解/仇/乐/查… 姓氏读音各异，pypinyin 的词组默认读音在人名里靠不住。

文件格式：一条长字符串，每项 = 汉字 + `/` 连接的读音，运行时用正则
`/([\\u3400-\\u9fff])([a-z/]+)/g` 解析成 Map，避免 2 万条对象字面量的开销。
覆盖 CJK 基本区（U+4E00–U+9FFF）+ 扩展 A 区（U+3400–U+4DBF，含 䶮 等
姓名用字）。生成时使用 pypinyin，仅构建期依赖；应用运行时不引入任何拼音库。

用法：
  python3 -m pip install --target /tmp/pypinyin_lib pypinyin
  PYTHONPATH=/tmp/pypinyin_lib python3 tools/gen_char_pinyin.py
"""
from __future__ import annotations

import re
import sys
from pathlib import Path

try:
    from pypinyin import Style, pinyin
except ImportError:
    sys.exit('需要 pypinyin：python3 -m pip install --target /tmp/pypinyin_lib pypinyin')

ROOT = Path(__file__).resolve().parent.parent
OUT_TS = ROOT / 'src' / 'case' / 'char-pinyin.ts'

RANGES = [(0x3400, 0x4DBF), (0x4E00, 0x9FFF)]  # 扩展 A 区 + 基本区


def main() -> None:
    entries: list[str] = []
    for lo, hi in RANGES:
        for cp in range(lo, hi + 1):
            ch = chr(cp)
            readings = pinyin(ch, heteronym=True, style=Style.NORMAL)[0]
            uniq = list(dict.fromkeys(r for r in readings if re.fullmatch(r'[a-z]+', r)))
            if not uniq:
                continue
            entries.append(ch + '/'.join(uniq))

    raw = ''.join(entries)
    lines = [
        '// 本文件由 tools/gen_char_pinyin.py 生成（pypinyin heteronym），勿手工修改。',
        '// CJK 基本区 + 扩展 A 区每字读音，`/` 分隔多音，默认读音在最前。',
        '// 供 src/case/name-pinyin.ts 做患者姓名拼音检索（运行时零拼音库）。',
        'export const CHAR_PINYIN_RAW =',
    ]
    # 一行 ~120 字符，便于 diff 查看
    CHUNK = 40
    for i in range(0, len(raw), CHUNK):
        lines.append(f"  '{raw[i:i + CHUNK]}' +")
    # 末行去掉尾随的 " +"
    lines[-1] = lines[-1][:-2] + ';'
    lines.append('')
    OUT_TS.write_text('\n'.join(lines), encoding='utf-8')

    multi = sum(1 for e in entries if '/' in e)
    size = OUT_TS.stat().st_size
    print(f'生成 {OUT_TS.relative_to(ROOT)}：{len(entries)} 字（多音 {multi}），{size // 1024} KB')


if __name__ == '__main__':
    main()
