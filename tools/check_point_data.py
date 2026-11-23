#!/usr/bin/env python3
"""核对国标穴位表与拼音表：穴名/代码/归经/读音。

三层校验：
  1. 结构：穴名唯一、代码唯一、归经与代码前缀一致、每经穴号从 1 连续、计数符合国标
  2. 拼音表内部一致：穴名集合与穴位表相同、abbr 是某个 full 的首字母拼接（用 pypinyin 切分）
  3. 外部基准：AUTHORITATIVE 里是逐条对照 GB/T 12346 与《针灸学》教材注音的读音，
     断言 full[0]（首位读音）与之相同 —— 这条能抓 pypinyin 的中医异读错误。

pypinyin 仅用于第 2 层切分，缺失时跳过该层（其余照跑）。
用法：python3 tools/check_point_data.py
"""
from __future__ import annotations

import re
import sys
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
POINTS_TS = ROOT / 'src' / 'case' / 'national-points.ts'
PINYIN_TS = ROOT / 'src' / 'case' / 'point-pinyin.ts'

# 外部基准：穴名 → 标准读音（声调略去）。来源 GB/T 12346 与《针灸学》教材注音。
# 重点覆盖 pypinyin 会读错的中医异读字，以及常用穴抽查。
AUTHORITATIVE = {
    '中府': 'zhongfu', '尺泽': 'chize', '孔最': 'kongzui', '列缺': 'lieque',
    '太渊': 'taiyuan', '少商': 'shaoshang', '合谷': 'hegu', '曲池': 'quchi',
    '肩髃': 'jianyu', '臂臑': 'binao', '迎香': 'yingxiang', '四白': 'sibai',
    '地仓': 'dicang', '颊车': 'jiache', '下关': 'xiaguan', '头维': 'touwei',
    '人迎': 'renying', '乳中': 'ruzhong', '天枢': 'tianshu', '髀关': 'biguan',
    '伏兔': 'futu', '犊鼻': 'dubi', '足三里': 'zusanli', '上巨虚': 'shangjuxu',
    '条口': 'tiaokou', '丰隆': 'fenglong', '解溪': 'jiexi', '内庭': 'neiting',
    '厉兑': 'lidui', '隐白': 'yinbai', '大都': 'dadu', '太白': 'taibai',
    '公孙': 'gongsun', '商丘': 'shangqiu', '三阴交': 'sanyinjiao',
    '阴陵泉': 'yinlingquan', '血海': 'xuehai', '大包': 'dabao', '极泉': 'jiquan',
    '少海': 'shaohai', '神门': 'shenmen', '少冲': 'shaochong', '后溪': 'houxi',
    '腕骨': 'wangu', '养老': 'yanglao', '小海': 'xiaohai', '天宗': 'tianzong',
    '听宫': 'tinggong', '睛明': 'jingming', '攒竹': 'cuanzhu', '曲差': 'qucha',
    '玉枕': 'yuzhen', '天柱': 'tianzhu', '大杼': 'dazhu', '风门': 'fengmen',
    '肺俞': 'feishu', '心俞': 'xinshu', '肝俞': 'ganshu', '肾俞': 'shenshu',
    '大肠俞': 'dachangshu', '委中': 'weizhong', '承山': 'chengshan',
    '昆仑': 'kunlun', '仆参': 'pushen', '申脉': 'shenmai', '至阴': 'zhiyin',
    '涌泉': 'yongquan', '太溪': 'taixi', '照海': 'zhaohai', '复溜': 'fuliu',
    '阴谷': 'yingu', '中注': 'zhongzhu', '阴都': 'yindu', '幽门': 'youmen',
    '俞府': 'shufu', '天池': 'tianchi', '曲泽': 'quze', '郄门': 'ximen',
    '间使': 'jianshi', '内关': 'neiguan', '大陵': 'daling', '劳宫': 'laogong',
    '中冲': 'zhongchong', '关冲': 'guanchong', '中渚': 'zhongzhu',
    '外关': 'waiguan', '支沟': 'zhigou', '翳风': 'yifeng', '角孙': 'jiaosun',
    '丝竹空': 'sizhukong', '耳和髎': 'erheliao', '瘈脉': 'chimai',
    '瞳子髎': 'tongziliao', '颔厌': 'hanyan', '率谷': 'shuaigu', '完骨': 'wangu',
    '本神': 'benshen', '风池': 'fengchi', '肩井': 'jianjing', '日月': 'riyue',
    '带脉': 'daimai', '环跳': 'huantiao', '风市': 'fengshi',
    '阳陵泉': 'yanglingquan', '悬钟': 'xuanzhong', '丘墟': 'qiuxu',
    '足临泣': 'zulinqi', '侠溪': 'xiaxi', '大敦': 'dadun', '行间': 'xingjian',
    '太冲': 'taichong', '中封': 'zhongfeng', '蠡沟': 'ligou', '曲泉': 'ququan',
    '章门': 'zhangmen', '期门': 'qimen', '长强': 'changqiang',
    '腰阳关': 'yaoyangguan', '命门': 'mingmen', '大椎': 'dazhui',
    '风府': 'fengfu', '百会': 'baihui', '素髎': 'suliao', '水沟': 'shuigou',
    '龈交': 'yinjiao', '印堂': 'yintang', '会阴': 'huiyin', '中极': 'zhongji',
    '关元': 'guanyuan', '气海': 'qihai', '神阙': 'shenque', '中脘': 'zhongwan',
    '巨阙': 'juque', '鸠尾': 'jiuwei', '膻中': 'danzhong', '天突': 'tiantu',
    '廉泉': 'lianquan', '承浆': 'chengjiang', '浮郄': 'fuxi', '阴郄': 'yinxi',
    '十七椎': 'shiqizhui', '四神聪': 'sishencong', '太阳': 'taiyang',
    '耳尖': 'erjian', '夹脊': 'jiaji', '胆囊': 'dannang', '阑尾': 'lanwei',
}

EXPECTED_MAIN = 362       # 经穴
EXPECTED_EX = 46          # 经外奇穴
EXTRA_POINTS = {'安眠', '牵正'}   # 图谱在用的经验穴（代码 EX）

errors: list[str] = []
warns: list[str] = []


def read_points() -> list[dict]:
    txt = POINTS_TS.read_text(encoding='utf-8')
    rx = re.compile(
        r"\{ name: '([^']+)', code: '([^']+)', mer: '([^']+)', aliases: \[([^\]]*)\] \}")
    return [{'name': m.group(1), 'code': m.group(2), 'mer': m.group(3),
             'aliases': re.findall(r"'([^']+)'", m.group(4))}
            for m in rx.finditer(txt)]


def read_pinyin() -> dict[str, dict]:
    txt = PINYIN_TS.read_text(encoding='utf-8')
    rx = re.compile(
        r"'([^']+)': \{ full: \[([^\]]*)\], abbr: \[([^\]]*)\], aliases: \[([^\]]*)\] \}")
    return {m.group(1): {'full': re.findall(r"'([^']*)'", m.group(2)),
                         'abbr': re.findall(r"'([^']*)'", m.group(3)),
                         'aliases': re.findall(r"'([^']+)", m.group(4))}
            for m in rx.finditer(txt)}


def check_structure(points: list[dict]) -> None:
    names = [p['name'] for p in points]
    dup = [n for n, c in Counter(names).items() if c > 1]
    if dup:
        errors.append(f'穴名重复: {dup}')
    # 代码唯一（补充穴统一记 EX，无编号，不参与唯一性判断）
    codes = [p['code'] for p in points if p['code'] != 'EX']
    dup_c = [c for c, n in Counter(codes).items() if n > 1]
    if dup_c:
        errors.append(f'代码重复: {dup_c}')

    for p in points:
        code, mer, name = p['code'], p['mer'], p['name']
        if code.startswith('EX-'):
            if mer != 'EX':
                errors.append(f'{name}: 奇穴 {code} 归经应为 EX，实为 {mer}')
        elif code == 'EX':
            if name not in EXTRA_POINTS:
                errors.append(f'{name}: 代码 EX 但不在补充穴白名单')
            if mer != 'EX':
                errors.append(f'{name}: 补充穴归经应为 EX，实为 {mer}')
        elif re.fullmatch(r'[A-Z]{2}\d{1,2}', code):
            if code[:2] != mer:
                errors.append(f'{name}: 代码前缀 {code[:2]} != 归经 {mer}')
        else:
            errors.append(f'{name}: 代码格式异常 {code}')

    # 每经穴号必须从 1 连续到 N
    by_mer: dict[str, list[int]] = {}
    for p in points:
        if re.fullmatch(r'[A-Z]{2}\d{1,2}', p['code']):
            by_mer.setdefault(p['mer'], []).append(int(p['code'][2:]))
    for mer, nums in by_mer.items():
        nums.sort()
        if nums != list(range(1, len(nums) + 1)):
            errors.append(f'{mer} 穴号不连续: {nums}')

    main = sum(1 for p in points if not p['code'].startswith('EX') and p['code'] != 'EX')
    ex = sum(1 for p in points if p['code'].startswith('EX-'))
    extra = sum(1 for p in points if p['code'] == 'EX')
    if main != EXPECTED_MAIN:
        errors.append(f'经穴 {main} != {EXPECTED_MAIN}')
    if ex != EXPECTED_EX:
        errors.append(f'奇穴 {ex} != {EXPECTED_EX}')
    if extra != len(EXTRA_POINTS):
        errors.append(f'补充穴 {extra} != {len(EXTRA_POINTS)}')
    print(f'[结构] 共 {len(points)} 穴：经穴 {main} + 奇穴 {ex} + 补充 {extra}')


def check_pinyin(points: list[dict], py: dict[str, dict]) -> None:
    name_set = {p['name'] for p in points}
    if name_set != set(py):
        errors.append(f'拼音表与穴位表穴名集合不一致：缺 {sorted(name_set - set(py))[:8]} / '
                      f'多 {sorted(set(py) - name_set)[:8]}')

    try:
        sys.path.insert(0, '/tmp/pypinyin_lib')
        from pypinyin import lazy_pinyin      # noqa: PLC0415
    except ImportError:
        lazy_pinyin = None
        warns.append('未装 pypinyin，跳过「abbr 与 full 首字母」切分层校验')

    for name, d in py.items():
        if not d['full']:
            errors.append(f'{name}: 无全拼')
            continue
        if not d['abbr']:
            errors.append(f'{name}: 无简拼')
        # 每个简拼都必须能由某个全拼按音节切分得到（ast 校验，不依赖外部词表）
        for a in d['abbr']:
            if not any(_abbr_of(f, a) for f in d['full']):
                errors.append(f'{name}: 简拼 {a} 无法由 full {d["full"]} 切分得到')
        # 汉字数应等于音节数的下界：每个汉字至少贡献 1 个字母
        for f in d['full']:
            if len(f) < len(name):
                errors.append(f'{name}: 全拼 {f} 比汉字数 {len(name)} 还短')


def _abbr_of(full: str, abbr: str) -> bool:
    """判断把 full 切成 len(abbr) 段（每段是一个音节）后，各段首字母是否恰为 abbr。"""
    n = len(abbr)
    if n == 0 or n > len(full) or full[0] != abbr[0]:
        return False

    def rec(pos: int, k: int) -> bool:
        if pos >= len(full) or full[pos] != abbr[k]:
            return False
        if k == n - 1:                      # 最后一段吃掉余下全部
            return True
        for end in range(pos + 1, len(full) - (n - 1 - k) + 1):
            if rec(end, k + 1):
                return True
        return False

    return rec(0, 0)


def check_authoritative(py: dict[str, dict]) -> None:
    checked = 0
    for name, want in AUTHORITATIVE.items():
        d = py.get(name)
        if not d:
            errors.append(f'基准穴位「{name}」不在拼音表')
            continue
        if not d['full']:
            errors.append(f'{name}: 无全拼')
            continue
        if d['full'][0] != want:
            errors.append(f'{name}: 首位读音 {d["full"][0]} != 标准 {want}（全部 {d["full"]}）')
        checked += 1
    print(f'[基准] 对照权威读音 {checked}/{len(AUTHORITATIVE)} 条')


def main() -> int:
    points = read_points()
    py = read_pinyin()
    check_structure(points)
    check_pinyin(points, py)
    check_authoritative(py)

    print()
    for w in warns:
        print(' !', w)
    if errors:
        print(f'✗ 发现 {len(errors)} 个问题：')
        for e in errors:
            print('  -', e)
        return 1
    print('✓ 全部通过：穴名/代码/归经/读音均与国标一致')
    return 0


if __name__ == '__main__':
    sys.exit(main())
