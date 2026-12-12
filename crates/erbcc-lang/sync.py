#!/usr/bin/env python3
"""从上游 erbcc-rs 抽取语言前端模块，生成 `erbcc-lang` crate 的源码副本。

**这个 crate 的定位**：`emuera-lsp` 要的是「编译器怎么理解 ERB」这一半，而不是整套编译流水线。
上游 `erbcc-rs` 是一个 60+ 模块的构建期工具（含容器编码、增量编译、四件套对拍），直接 path
依赖会让 LSP 变成「必须同机 checkout 兄弟仓」的私有工具（实测新 clone 编不过）。所以这里把
**语言前端闭包**抽成一个可独立发布的 crate，`clone 即可编`。

抽取纪律（可机检）：
1. 模块集合是**闭包**：脚本会扫 `crate::X` 引用，发现闭包外的模块立刻报错退出 —— 上游新增
   耦合时这里先红，不会静默少拷一个文件。
2. 只允许一处非上游文件：`src/corpus_cache.rs`（IO shim，见该文件 KDoc）。上游那份依赖
   `pipeline`（整套构建编排），对语言前端是纯负担。
3. 每次同步写 `upstream.lock`（上游 git rev + 每个文件的 sha256），`check_upstream.py` 用它
   报漂移。

用法：
    python sync.py --upstream /path/to/eratw-android/tools/erbcc-rs
    python sync.py --upstream ... --check      # 只报漂移，不写文件
"""
import argparse
import hashlib
import json
import os
import re
import subprocess
import sys

MODULES = [
    "lexer",
    "logical",
    "tables",
    "keywords",
    "stmt",
    "config",
    "scan",
    "types",
    "java_unicode_upper",
]

# 由本 crate 自带、不从上游拷的模块（IO shim）
PROVIDED = {"corpus_cache"}

# 词表 TSV：上游放在 `tests/data/` 下（`stmt.rs` 里 `include_str!` 就指那儿）。
# 全部四份一起拷：三份是 LSP 要嵌入的词表，`fold.tsv` 是可折性探针（对拍用）。
DATA_FILES = ["funcodes.tsv", "builtins.tsv", "opcodes.tsv", "fold.tsv"]

HERE = os.path.dirname(os.path.abspath(__file__))
LOCK = os.path.join(HERE, "upstream.lock")


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 16), b""):
            h.update(chunk)
    return h.hexdigest()


def crate_refs(text):
    return sorted(set(re.findall(r"crate::([a-z_][a-z0-9_]*)", text)))


def upstream_rev(upstream):
    try:
        return subprocess.check_output(
            ["git", "-C", upstream, "rev-parse", "HEAD"], text=True
        ).strip()
    except Exception:
        return None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--upstream", required=True, help="上游 erbcc-rs 目录（含 src/）")
    ap.add_argument("--check", action="store_true", help="只检查漂移，不写文件")
    args = ap.parse_args()

    src = os.path.join(args.upstream, "src")
    if not os.path.isdir(src):
        sys.exit(f"上游 src 不存在: {src}")

    # 1) 闭包自检：扫引用，任何闭包外模块即失败
    allowed = set(MODULES) | PROVIDED
    bad = []
    for m in MODULES:
        p = os.path.join(src, m + ".rs")
        if not os.path.exists(p):
            sys.exit(f"上游缺模块 {m}.rs")
        refs = crate_refs(open(p, encoding="utf-8", errors="replace").read())
        for r in refs:
            if r not in allowed:
                bad.append(f"{m}.rs → crate::{r}")
    if bad:
        sys.exit(
            "闭包外引用（先在本脚本 MODULES 里补，或确认上游是否新增耦合）：\n  "
            + "\n  ".join(bad)
        )

    # 2) 比对 / 拷贝（源码模块 + 词表 TSV）
    files = {}
    drift = []
    pairs = [(os.path.join(src, m + ".rs"), os.path.join(HERE, "src", m + ".rs"), f"src/{m}.rs") for m in MODULES]
    for name in DATA_FILES:
        pairs.append((
            os.path.join(args.upstream, "tests", "data", name),
            os.path.join(HERE, "tests", "data", name),
            f"tests/data/{name}",
        ))
    for up, local, label in pairs:
        if not os.path.exists(up):
            sys.exit(f"上游缺文件: {up}")
        up_sha = sha256(up)
        files[label] = up_sha
        if args.check:
            if not os.path.exists(local) or sha256(local) != up_sha:
                drift.append(label)
            continue
        os.makedirs(os.path.dirname(local), exist_ok=True)
        with open(up, "rb") as f:
            data = f.read()
        with open(local, "wb") as f:
            f.write(data)

    if args.check:
        if drift:
            print("漂移（需重跑 sync.py）：")
            for d in drift:
                print("  " + d)
            sys.exit(1)
        print("无漂移：本地副本与上游逐字节相同")
        return

    lock = {
        "upstream": os.path.abspath(args.upstream),
        "upstream_rev": upstream_rev(args.upstream),
        "modules": MODULES,
        "provided": sorted(PROVIDED),
        "files": files,
    }
    with open(LOCK, "w", encoding="utf-8", newline="\n") as f:
        json.dump(lock, f, ensure_ascii=False, indent=2, sort_keys=True)
        f.write("\n")
    print(f"已同步 {len(MODULES)} 个模块；upstream_rev={lock['upstream_rev']}")


if __name__ == "__main__":
    main()
