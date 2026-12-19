#!/usr/bin/env bash
# 校验 dmp 直读：对每个传入的 dump 跑一遍抽取，再检查结果有没有错位/脏值。
# 用法： bash scripts/validate-dmp.sh <file.dmp> [file2.dmp ...]
#       bash scripts/validate-dmp.sh --keep  <file.dmp>   # 保留产物目录
# 说明：路径一律由参数传入，本脚本不含任何真实数据路径（避免把业务路径写进仓库）。
set -uo pipefail

BIN="${BIN:-./target/release/pii-graph}"
OUT_ROOT="${OUT_ROOT:-/tmp/dmp-validate}"
KEEP=0
if [[ "${1:-}" == "--keep" ]]; then KEEP=1; shift; fi

[[ $# -ge 1 ]] || { echo "用法：bash scripts/validate-dmp.sh [--keep] <file.dmp> [...]" >&2; exit 2; }
[[ -x "$BIN" ]] || { echo "找不到 $BIN，先 cargo build --release" >&2; exit 2; }

fail=0
for f in "$@"; do
  [[ -f "$f" ]] || { echo "跳过（不存在）：$f" >&2; fail=1; continue; }
  name="$(basename "$f" .dmp)"
  out="$OUT_ROOT/$name"
  rm -rf "$out"; mkdir -p "$out"
  stamp="$(head -c 24 "$f" | tr -d '\000-\037' | tr -cd '[:print:]')"

  printf '\n=== %s（%s）\n' "$name" "$(du -h "$f" | cut -f1)"
  printf '    头部：%s\n' "$stamp"
  t0=$(date +%s)
  "$BIN" dmp --input "$f" --out "$out" 2>&1 | tail -3
  printf '    用时：%ss\n' "$(( $(date +%s) - t0 ))"

  python3 - "$out" <<'PY'
import collections, glob, os, sys
d = sys.argv[1]
tsvs = [p for p in glob.glob(os.path.join(d, "*.tsv")) if not os.path.basename(p).startswith("_")]
bad = [p for p in tsvs if any(k in open(p, encoding="utf-8", errors="replace").read(4096)
                              for k in ("CREATE TABLE", "INSERT INTO", "CREATE UNIQUE"))]
names, ids, adds, rows = collections.Counter(), collections.Counter(), collections.Counter(), 0
for p in tsvs:
    for line in open(p, encoding="utf-8", errors="replace"):
        c = line.rstrip("\n").split("\t")
        if len(c) < 11:
            continue
        rows += 1
        for v in (c[0], c[1]):
            if v:
                names[len(v)] += 1
        for v in (c[2], c[3]):
            if v:
                ids[len(v)] += 1
        for v in (c[8], c[9]):
            if v:
                adds["带门牌号" if any(ch.isdigit() for ch in v) else "无数字"] += 1
print(f"    表 {len(tsvs)} 张 · 行 {rows}")
print(f"    姓名长度 {sorted(names.items())[:6]}")
print(f"    证件长度 {sorted(ids.items())[:6]}")
print(f"    地址形态 {dict(adds)}")
print("    DDL 混入：" + ("有 → " + ", ".join(map(os.path.basename, bad)) if bad else "无"))
PY
  [[ $KEEP -eq 1 ]] || echo "    产物：${out}（--keep 可保留）"
done
exit $fail