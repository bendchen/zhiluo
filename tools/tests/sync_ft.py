#!/usr/bin/env python3
"""sync_ft.py —— v7（目录化笔记 + 文件级快照）云同步功能验收

真 HTTP S3 替身 + 两套隔离 `ZHILUO_HOME`（A=writer / B=reader），全程不碰真实云端，
基线库是 `build-md-library` 的产物副本（原库只读）。

| # | 场景 | 关键断言 |
|---|---|---|
| 1 | writer 初始化 | 云端出现 `manifest.db`，对象数 > 笔记文件数 |
| 2 | reader 初始化 | 篇数一致、`note.md` 逐字节一致、**无残留 zip**（v7 目录形态） |
| 3 | 单篇增量 up→down | B 拿到第二轮正文且清单 md5 一致 |
| 4 | 版本历史 | `history` 至少 2 条（初始化 + 第二轮） |
| 5 | 恢复 | dry-run 预检 → 真恢复 → 有备份 → 再上行 → B 拿到恢复内容 |
| 6 | 只读端护栏 | reader 上行报 `READER_READONLY` |
| 7 | 云端 GC | 预检可跑且有保留/待删统计 |
| 8 | 空跑幂等 | 无改动再上行零对象上传 |

与 `lww_e2e.py` 的分工：那个验多写者冲突判据（D1/D2），本脚本验单写者全链路 + 目录形态。

用法：
  python3 tools/tests/sync_ft.py                          # 自动建基线库（默认 /My Drafts/）
  python3 tools/tests/sync_ft.py --lib <已有库>            # 复用已有库（复制后使用）
"""
import argparse
import hashlib
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import time
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
STUB = os.path.join(HERE, "s3stub.py")
DEFAULT_CLI = os.path.abspath(os.path.join(HERE, "..", "..", "src-tauri", "target", "release", "wiz-cli"))
DEBUG_CLI = os.path.abspath(os.path.join(HERE, "..", "..", "src-tauri", "target", "debug", "wiz-cli"))
DEFAULT_SOURCE = os.path.expanduser("~/.wiznote/<your-account>/data")
DEFAULT_INDEX_DIR = os.path.expanduser("~/.zhiluo")
DEFAULT_FOLDER = "/My Drafts/"  # 65 篇、含附件，建基线很快
SECRET = "sync-ft-secret"


def check(name, cond, detail=""):
    results.append((name, bool(cond)))
    print(("  PASS  " if cond else "  FAIL  ") + name + (f"   [{detail}]" if detail else ""))


def md5_of(path):
    with open(path, "rb") as f:
        return hashlib.md5(f.read()).hexdigest()


def settings(home_dir, lib, role, port):
    os.makedirs(home_dir, exist_ok=True)
    s = {
        "library_dir": lib, "font_size": 16, "theme": "system", "read_width": 860,
        "allow_remote": False,
        "sync": {
            "enabled": True, "role": role, "local_root": "",
            "endpoint": f"http://127.0.0.1:{port}", "bucket": "wiz", "prefix": "",
            "region": "us-east-1", "path_style": True, "access_key_id": "ft",
            "credential_user": "ft", "concurrency": 4, "auto_check_on_start": False,
            "initialized": True, "download_policy": "full",
        },
    }
    with open(os.path.join(home_dir, "settings.json"), "w", encoding="utf-8") as f:
        json.dump(s, f, ensure_ascii=False, indent=2)
    return home_dir


def run(home, *args, rc=0):
    env = dict(os.environ, ZHILUO_HOME=home, ZHILUO_SYNC_SECRET=SECRET)
    p = subprocess.run([ARGS.cli, *args], env=env, capture_output=True, text=True)
    if rc is not None and p.returncode != rc:
        print(f"    ! rc={p.returncode} 期望 {rc}: {' '.join(args)}")
        print("      out:", p.stdout.strip()[-900:])
        print("      err:", p.stderr.strip()[-600:])
    return p


def notes_of(lib):
    c = sqlite3.connect(f"file:{lib}/export.db?mode=ro", uri=True)
    try:
        return {g: (p, m) for g, p, m in
                c.execute("select guid, exported_path, exported_md5 from note")}
    finally:
        c.close()


def pick_guid(lib):
    c = sqlite3.connect(f"file:{lib}/export.db?mode=ro", uri=True)
    try:
        row = c.execute(
            "select guid from note where exported_size > 0 order by package_size asc limit 1"
        ).fetchone()
        return row[0] if row else None
    finally:
        c.close()


def build_base():
    """建一份基线库（只读源 → 建库），返回库路径。已存在则复用。"""
    lib = os.path.join(ARGS.work, "base-lib")
    if os.path.isfile(os.path.join(lib, "export.db")):
        print(f"基线库：复用 {lib}")
        return lib
    home = os.path.join(ARGS.work, "build-home")
    os.makedirs(home, exist_ok=True)
    print(f"基线库：建库 {lib}（{ARGS.folder}）")
    p = run(home, "build-md-library", lib, "--folder", ARGS.folder,
            "--data-dir", ARGS.data_dir, "--index-dir", ARGS.index_dir)
    if p.returncode != 0:
        raise SystemExit(f"❌ 建基线库失败（rc={p.returncode}）")
    print("  " + [l for l in p.stdout.splitlines() if "导出完成" in l][0].strip())
    return lib


def main():
    global ARGS, results
    results = []

    base = build_base()
    n_base = len(notes_of(base))
    guid = ARGS.guid or pick_guid(base)
    if not guid:
        print("❌ 基线库里没有可用篇目（exported_size > 0）")
        return 1

    a_lib = os.path.join(ARGS.work, "a", "lib")
    os.makedirs(os.path.dirname(a_lib), exist_ok=True)
    shutil.rmtree(a_lib, ignore_errors=True)
    shutil.copytree(base, a_lib)
    a_home = settings(os.path.join(ARGS.work, "a", "home"), a_lib, "writer", ARGS.port)
    b_lib = os.path.join(ARGS.work, "b", "lib")
    b_home = settings(os.path.join(ARGS.work, "b", "home"), b_lib, "reader", ARGS.port)

    stub = subprocess.Popen([sys.executable, STUB, "--port", str(ARGS.port),
                             "--log", os.path.join(ARGS.work, "stub.log")],
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def state():
        with urllib.request.urlopen(f"http://127.0.0.1:{ARGS.port}/__ctl/state") as r:
            return json.load(r)

    try:
        for _ in range(80):
            try:
                state()
                break
            except Exception:
                time.sleep(0.1)
        print(f"夹具：A 库 {n_base} 篇（测试篇 {guid}）；云端 = 空替身 127.0.0.1:{ARGS.port}\n")

        # ---------- 1. writer 初始化（全量铸版上行） ----------
        p = run(a_home, "cloud-init", "writer")
        s = state()
        check("writer 初始化成功（rc=0）", p.returncode == 0, p.stderr.strip()[-200:])
        check("云端出现 manifest.db", any(o["key"].endswith("manifest.db") for o in s["objects"]),
              f"对象 {len(s['objects'])} 个")
        check("云端对象数 > 笔记文件数（含快照与清单）", len(s["objects"]) > n_base,
              f"{len(s['objects'])} 对象")

        # ---------- 2. reader 初始化（差量下行） ----------
        p = run(b_home, "cloud-init", "reader")
        a_notes, b_notes = notes_of(a_lib), notes_of(b_lib)
        check("reader 初始化成功（rc=0）", p.returncode == 0, p.stderr.strip()[-200:])
        check("下行篇数一致", len(a_notes) == len(b_notes), f"A={len(a_notes)} B={len(b_notes)}")
        same = sum(
            1 for g, (rel, _) in a_notes.items()
            if g in b_notes and b_notes[g][0] == rel
            and md5_of(os.path.join(b_lib, rel, "note.md")) == md5_of(os.path.join(a_lib, rel, "note.md"))
        )
        check("B 落盘目录 + note.md 逐字节一致", same == len(a_notes), f"{same}/{len(a_notes)}")
        check("B 无残留 zip 包（v7 目录形态）",
              not any(f.endswith(".zip") for _, _, fs in os.walk(b_lib) for f in fs))

        # ---------- 3. 单篇改动：A 上 → B 下 ----------
        edited = os.path.join(ARGS.work, "edited.md")
        with open(edited, "w", encoding="utf-8") as f:
            f.write("# 功能测试 v2\n\n第二轮内容（同步验证）。\n")
        run(a_home, "save-note", guid, "--file", edited, "--md", "--library-dir", a_lib)
        p = run(a_home, "cloud-sync", "up")
        check("上行增量成功", p.returncode == 0, p.stderr.strip()[-200:])
        p = run(b_home, "cloud-sync", "down")
        check("下行增量成功", p.returncode == 0, p.stderr.strip()[-200:])
        rel = a_notes[guid][0]
        check("B 拿到第二轮正文（逐字节）",
              md5_of(os.path.join(b_lib, rel, "note.md")) == md5_of(os.path.join(a_lib, rel, "note.md")),
              rel)
        check("B 清单行 md5 与 A 一致", notes_of(b_lib)[guid][1] == notes_of(a_lib)[guid][1])

        # ---------- 4. 历史 ----------
        p = run(a_home, "history", guid)
        check("历史列表非空", p.returncode == 0 and "共" in p.stdout)
        check("历史至少 2 条（初始化 + 第二轮）", p.stdout.count("#") >= 2)

        # ---------- 5. 恢复（dry-run → 真恢复 → 校验字节） ----------
        p = run(a_home, "restore", guid, "--revision", "1", "--dry-run")
        check("恢复预检通过", p.returncode == 0 and "预检" in p.stdout, p.stderr.strip()[-200:])
        p = run(a_home, "restore", guid, "--revision", "1")
        check("恢复执行成功", p.returncode == 0, p.stderr.strip()[-200:])
        cur = open(os.path.join(a_lib, rel, "note.md"), "rb").read()
        check("恢复后正文 != 第二轮版本", hashlib.md5(cur).hexdigest() != md5_of(edited))
        check("恢复后有备份（反悔窗口）", "备份" in p.stdout and "（无）" not in p.stdout)
        p = run(a_home, "cloud-sync", "up")
        check("恢复后可再上行（走正常提交序）", p.returncode == 0, p.stderr.strip()[-200:])
        p = run(b_home, "cloud-sync", "down")
        check("B 下行拿到恢复后的内容",
              open(os.path.join(b_lib, rel, "note.md"), "rb").read() == cur)

        # ---------- 6. 只读端约束 ----------
        p = run(b_home, "cloud-sync", "up", rc=None)
        check("reader 拒绝上行（READER_READONLY）",
              p.returncode != 0 and "READER_READONLY" in (p.stdout + p.stderr))

        # ---------- 7. 云端 GC 预检 ----------
        p = run(a_home, "cloud-gc")
        check("cloud-gc 预检可跑（默认不删）", p.returncode == 0, p.stderr.strip()[-200:])
        check("预检有保留/待删统计",
              ("保留" in p.stdout) or ("待删" in p.stdout) or ("删除" in p.stdout))

        # ---------- 8. 二次上行零对象（幂等） ----------
        # 空跑不打网络（设计 §4.3）：CLI 打「无变更（远端 revision N ≤ 本地 M）」
        p = run(a_home, "cloud-sync", "up")
        zero = ("无变更" in p.stdout) or ("上传 0" in p.stdout) or ("零对象" in p.stdout)
        check("无改动再上行：零对象上传（空跑）", p.returncode == 0 and zero,
              p.stdout.strip()[-160:])
    finally:
        stub.terminate()


    bad = [r for r in results if not r[1]]
    print("\n" + "=" * 60)
    print(f"功能测试：{len(results) - len(bad)}/{len(results)} 通过")
    for name, _ in bad:
        print(f"  ✗ {name}")
    return 1 if bad else 0


def parse_args():
    ap = argparse.ArgumentParser(description="知络 v7 云同步功能验收（真 HTTP 替身）")
    ap.add_argument("--cli", default="")
    ap.add_argument("--work", default="/tmp/wiz-sync-ft")
    ap.add_argument("--lib", default="", help="复用已有库（会复制一份使用，原库不动）")
    ap.add_argument("--folder", default=DEFAULT_FOLDER)
    ap.add_argument("--data-dir", default=DEFAULT_SOURCE)
    ap.add_argument("--index-dir", default=DEFAULT_INDEX_DIR)
    ap.add_argument("--guid", default="", help="测试篇（默认自动挑一篇）")
    ap.add_argument("--port", type=int, default=19199)
    return ap.parse_args()


if __name__ == "__main__":
    ARGS = parse_args()
    if not ARGS.cli:
        ARGS.cli = DEFAULT_CLI if os.path.isfile(DEFAULT_CLI) else DEBUG_CLI
    if not os.path.isfile(ARGS.cli):
        print(f"❌ 找不到 wiz-cli：{ARGS.cli}（先在 src-tauri 下 cargo build -p wiz-cli）")
        sys.exit(1)
    if ARGS.lib:
        # 复用模式：把 --lib 复制进工作目录当基线（原库只读，一个字节都不写）
        os.makedirs(ARGS.work, exist_ok=True)
        base_dst = os.path.join(ARGS.work, "base-lib")
        if not os.path.isfile(os.path.join(base_dst, "export.db")):
            shutil.copytree(ARGS.lib, base_dst)
    print(f"工作目录：{ARGS.work}（跑完自行删除）")
    sys.exit(main())
