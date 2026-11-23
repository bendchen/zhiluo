#!/usr/bin/env python3
"""attach_ft.py —— 附件链路功能验收（导入 → 落盘 → 上行 → 对端下达）

验的是「CLI 导入必须与 GUI `import_to_library` 等价」这条链：

1. `build-md-library` 一次导入：清单 `attachment` 表回填、源附件拷进库根 `_attachments/`、
   库索引重建；
2. 落盘逐字节等于源附件；`verify-library --deep` 无问题；重复导入幂等（零拷贝）；
3. **增量场景**（缺陷回归）：云端已初始化、库里还没有附件 ⇒ 重跑导入后附件行 `dirty=1`、
   `cloud-sync up` 必须把附件传上去（`native/attachments/…` 与 `native/_unlinked_attachments/…`），
   且脏闩清零、`cloud_key` 回填；
4. 只读端 `cloud-init reader` 能把附件逐字节拉回。

期望值不写死：直接从**派生索引**（`{index_dir}/index.db`）的 `attachment` 表算，
换个账号/目录照样成立。

用法：
  python3 tools/tests/attach_ft.py                       # 默认 /My Drafts/
  python3 tools/tests/attach_ft.py --folder /<your-folder>/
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
DEFAULT_FOLDER = "/My Drafts/"  # 65 篇、135 条附件行（其中 2 条 db-missing）
SECRET = "attach-ft-secret"
ARGS = None
results = []


def check(name, cond, detail=""):
    results.append((name, bool(cond)))
    print(("  PASS  " if cond else "  FAIL  ") + name + (f"   [{detail}]" if detail else ""))


def md5(p):
    h = hashlib.md5()
    with open(p, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


def q(lib, sql):
    c = sqlite3.connect(f"file:{lib}/export.db?mode=ro", uri=True)
    try:
        return c.execute(sql).fetchone()[0]
    finally:
        c.close()


def settings(home_dir, lib, role):
    os.makedirs(home_dir, exist_ok=True)
    s = {
        "library_dir": lib, "font_size": 16, "theme": "system", "read_width": 860,
        "allow_remote": False,
        "sync": {
            "enabled": True, "role": role, "local_root": "",
            "endpoint": f"http://127.0.0.1:{ARGS.port}", "bucket": "wiz", "prefix": "",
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
        print("      out:", p.stdout.strip()[-1200:])
        print("      err:", p.stderr.strip()[-800:])
    return p


def ensure_home(home):
    os.makedirs(home, exist_ok=True)
    return home


def is_att_key(key):
    # Tier1–3 → native/attachments/…；Tier4 → native/_unlinked_attachments/…
    return "/attachments/" in key or "/_unlinked_attachments/" in key


def expected_counts():
    """从派生索引算期望：附件行数 / 有文件的附件行数。"""
    idx = os.path.join(ARGS.index_dir, "index.db")
    if not os.path.isfile(idx):
        raise SystemExit(f"❌ 派生索引不存在：{idx}（先跑 wiz-cli build-index）")
    c = sqlite3.connect(f"file:{idx}?mode=ro", uri=True)
    try:
        rows = c.execute("select count(*) from attachment").fetchone()[0]
        files = c.execute("select count(*) from attachment where tier <> 0").fetchone()[0]
    finally:
        c.close()
    return rows, files


def import_lib(lib, home):
    return run(ensure_home(home), "build-md-library", lib, "--folder", ARGS.folder,
               "--data-dir", ARGS.data_dir, "--index-dir", ARGS.index_dir)


def files_of(lib):
    root = os.path.join(lib, "_attachments")
    if not os.path.isdir(root):
        return []
    return [os.path.join(dp, f) for dp, _, fs in os.walk(root) for f in fs]


def main():
    exp_rows, exp_files = expected_counts()
    print(f"期望：附件行 {exp_rows} 条 / 有文件 {exp_files} 条（来自派生索引）\n")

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

        # ---------- 1. 首次导入 ----------
        lib = os.path.join(ARGS.work, "lib-att")
        p = import_lib(lib, os.path.join(ARGS.work, "h1"))
        print(p.stdout.strip()[-1200:])
        check("首次导入成功", p.returncode == 0, p.stderr.strip()[-300:])
        check(f"清单 attachment = {exp_rows} 行", q(lib, "select count(*) from attachment") == exp_rows,
              str(q(lib, "select count(*) from attachment")))
        check(f"待上行（dirty<>0）= {exp_files}", q(lib, "select count(*) from attachment where dirty<>0") == exp_files,
              str(q(lib, "select count(*) from attachment where dirty<>0")))
        got = files_of(lib)
        check(f"_attachments/ 落盘 {exp_files} 个文件", len(got) == exp_files, str(len(got)))

        same, missing = 0, 0
        for f in got:
            src = os.path.join(ARGS.data_dir, "attachments", os.path.relpath(f, os.path.join(lib, "_attachments")))
            if not os.path.isfile(src):
                missing += 1
            elif md5(f) == md5(src):
                same += 1
        check("附件与源逐字节一致", same == len(got) and missing == 0, f"{same}/{len(got)}，源缺 {missing}")

        p = run(os.path.join(ARGS.work, "h1"), "verify-library", "--library-dir", lib, "--deep")
        check("verify-library --deep 无问题",
              p.returncode == 0 and "未发现问题" in p.stdout, p.stdout.strip()[-200:])

        # 幂等：重复导入零拷贝
        p = import_lib(lib, os.path.join(ARGS.work, "h1"))
        check("重复导入幂等（本轮拷贝 0）", p.returncode == 0 and "本轮拷贝 0" in p.stdout,
              [l for l in p.stdout.splitlines() if "本轮拷贝" in l][-1:] or "")

        # ---------- 2. 增量场景：云端先初始化，再补附件 ----------
        lib2 = os.path.join(ARGS.work, "lib-inc")
        shutil.copytree(lib, lib2)
        shutil.rmtree(os.path.join(lib2, "_attachments"), ignore_errors=True)
        c = sqlite3.connect(os.path.join(lib2, "export.db"))
        c.execute("DELETE FROM attachment")
        c.execute("DELETE FROM attachment_doc")
        c.commit()
        c.close()
        check("夹具：库内 0 条附件行、无 _attachments/",
              q(lib2, "select count(*) from attachment") == 0
              and not os.path.isdir(os.path.join(lib2, "_attachments")))

        a_home = settings(os.path.join(ARGS.work, "a", "home"), lib2, "writer")
        b_lib = os.path.join(ARGS.work, "b", "lib")
        b_home = settings(os.path.join(ARGS.work, "b", "home"), b_lib, "reader")

        p = run(a_home, "cloud-init", "writer")
        s = state()
        att_objs = [o for o in s["objects"] if is_att_key(o["key"])]
        check("writer 初始化成功", p.returncode == 0, p.stderr.strip()[-200:])
        check("云端此时 0 个附件对象", len(att_objs) == 0, f"对象总数 {len(s['objects'])}")

        p = import_lib(lib2, a_home)
        check("增量导入成功", p.returncode == 0, p.stderr.strip()[-300:])
        check(f"增量导入后 attachment = {exp_rows} 行", q(lib2, "select count(*) from attachment") == exp_rows)
        check("增量导入的附件行已置脏", q(lib2, "select count(*) from attachment where dirty<>0") == exp_files,
              str(q(lib2, "select count(*) from attachment where dirty<>0")))

        p = run(a_home, "cloud-sync", "up")
        s = state()
        att_objs = [o for o in s["objects"] if is_att_key(o["key"])]
        check("上行成功", p.returncode == 0, p.stderr.strip()[-300:])
        check(f"云端出现 {exp_files} 个附件对象", len(att_objs) == exp_files, str(len(att_objs)))
        check("上行后附件脏闩清空", q(lib2, "select count(*) from attachment where dirty<>0") == 0,
              str(q(lib2, "select count(*) from attachment where dirty<>0")))
        check("附件 cloud_key 已回填",
              q(lib2, "select count(*) from attachment where tier<>0 and (cloud_key is null or cloud_key='')") == 0)

        # ---------- 3. 只读端回读 ----------
        p = run(b_home, "cloud-init", "reader")
        check("reader 初始化成功", p.returncode == 0, p.stderr.strip()[-300:])
        check(f"B 清单 attachment = {exp_rows} 行", q(b_lib, "select count(*) from attachment") == exp_rows)
        got_b = files_of(b_lib)
        check(f"B 落盘 {exp_files} 个附件", len(got_b) == exp_files, str(len(got_b)))
        root_a, root_b = os.path.join(lib2, "_attachments"), os.path.join(b_lib, "_attachments")
        same = sum(
            1 for f in files_of(lib2)
            if os.path.isfile(os.path.join(root_b, os.path.relpath(f, root_a)))
            and md5(f) == md5(os.path.join(root_b, os.path.relpath(f, root_a)))
        )
        check("A/B 附件逐字节一致", same == exp_files, f"{same}/{exp_files}")
    finally:
        stub.terminate()

    bad = [r for r in results if not r[1]]
    print("\n" + "=" * 60)
    print(f"附件链路：{len(results) - len(bad)}/{len(results)} 通过")
    for name, _ in bad:
        print(f"  ✗ {name}")
    return 1 if bad else 0


def parse_args():
    ap = argparse.ArgumentParser(description="知络 附件链路功能验收（导入 + 同步）")
    ap.add_argument("--cli", default="")
    ap.add_argument("--work", default="/tmp/wiz-attach-ft")
    ap.add_argument("--folder", default=DEFAULT_FOLDER)
    ap.add_argument("--data-dir", default=DEFAULT_SOURCE)
    ap.add_argument("--index-dir", default=DEFAULT_INDEX_DIR)
    ap.add_argument("--port", type=int, default=19201)
    return ap.parse_args()


if __name__ == "__main__":
    ARGS = parse_args()
    if not ARGS.cli:
        ARGS.cli = DEFAULT_CLI if os.path.isfile(DEFAULT_CLI) else DEBUG_CLI
    if not os.path.isfile(ARGS.cli):
        print(f"❌ 找不到 wiz-cli：{ARGS.cli}（先在 src-tauri 下 cargo build -p wiz-cli）")
        sys.exit(1)
    shutil.rmtree(ARGS.work, ignore_errors=True)
    os.makedirs(ARGS.work, exist_ok=True)
    print(f"工作目录：{ARGS.work}")
    sys.exit(main())
