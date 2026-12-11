#!/usr/bin/env bash
# 真实数据一键导入：自动递归遍历目录，识别 txt / csv / tsv / sql / xls / xlsx / ods。
# 可随时 Ctrl-C 或 kill -9，重跑同一条命令会从断点继续；重复数据自动丢弃。
#
# 用法：
#   ./run-real.sh /data/A /data/B        # 导指定目录（可多个，也可以直接给文件）
#   ./run-real.sh --reset /data/A        # 先清空库再导
#   DB=./data/my-db ./run-real.sh /data/A
set -euo pipefail
cd "$(dirname "$0")"

DB="${DB:-./data/real-db}"
BIN=./target/release/pii-graph
RESET=""
INPUTS=()

for a in "$@"; do
  case "$a" in
    --reset|-r) RESET="--reset" ;;
    *) INPUTS+=("$a") ;;
  esac
done
if [ ${#INPUTS[@]} -eq 0 ]; then
  echo "用法：./run-real.sh /路径/目录A [/路径/目录B ...] 或直接给文件"
  echo "      ./run-real.sh --reset /路径/目录A"
  exit 1
fi

for d in "${INPUTS[@]}"; do
  [ -e "$d" ] || { echo "路径不存在：$d"; exit 1; }
done

if [ ! -x "$BIN" ]; then
  echo "先编译：cargo build --release"; exit 1
fi

echo "== 库：$DB"
echo "== 输入：${INPUTS[*]}"
echo "== 可随时中断，重跑同一条命令自动续传 =="

# --per-disk: 每块物理盘开几个读线程（SSD 4~8，机械盘 2）
# --ckpt-secs: 断点落盘间隔（秒）
# --batch:     每批落键阈值（内存换速度，默认 20 万）
"$BIN" ingest --db "$DB" --input "${INPUTS[@]}" --format auto \
       --per-disk 4 --ckpt-secs 5 --batch 1000000 $RESET

echo
echo "== 整理库（回收 B 树空洞，可跳过）=="
"$BIN" compact --db "$DB" || true

echo
echo "== 统计 =="
"$BIN" stats --db "$DB"
"$BIN" size-scan --db "$DB"

echo
echo "== 起服务 =="
echo "  $BIN serve --db $DB --web ./web --port 8811"
echo "  浏览器打开 http://127.0.0.1:8811/?q=姓名"
