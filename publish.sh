#!/usr/bin/env bash
# 影子库切换：导到 db-next 压紧，再原子换到 db-current。
#
# 为什么要这么绕：redb 2.x 只有独占锁的 open()，没有只读模式，
# 所以「同一个库文件一边写一边读」在文件系统层面就被拒绝了
# （报错 Database already open. Cannot acquire lock）。
# 唯一稳的做法是「两个库 + 换名字」：切换瞬间只有几秒停机。
#
# 用法：
#   ./publish.sh --db ./data/db-current --port 8811 -- \
#       --input /data/input-a --input /data/input-b
#
# 参数：
#   --db    当前对外服务的库（会被切换到新数据）
#   --port  Web 端口，默认 8811
#   --      之后的所有参数原样传给 ingest
set -euo pipefail
cd "$(dirname "$0")"

BIN=./target/release/pii-graph
DB=./data/db-current
PORT=8811

while [[ $# -gt 0 ]]; do
  case "$1" in
    --db)   DB="$2"; shift 2 ;;
    --port) PORT="$2"; shift 2 ;;
    --)     shift; break ;;
    *)      break ;;
  esac
done

NEXT="${DB}-next"
PREV="${DB}-prev"

if [[ ! -x "$BIN" ]]; then
  echo "先编译：cargo build --release" >&2
  exit 1
fi

echo "== 1/4 导入到影子库 $NEXT（服务照旧读 $DB）"
"$BIN" ingest --db "$NEXT" --reset "$@"

echo "== 2/4 压紧 $NEXT（B 树空洞回收，通常能小一半）"
"$BIN" compact --db "$NEXT" || true

echo "== 3/4 停旧服务"
"$BIN" stop --db "$DB" || true

echo "== 4/4 换库并重启服务"
rm -rf "$PREV"
if [[ -d "$DB" ]]; then
  mv "$DB" "$PREV"
fi
mv "$NEXT" "$DB"

# 后台起服务：nohup 会随脚本退出被杀，用 setsid 脱离会话
if command -v setsid >/dev/null 2>&1; then
  setsid nohup "$BIN" serve --db "$DB" --web ./web --port "$PORT" >/tmp/pii-graph-serve.log 2>&1 &
else
  nohup "$BIN" serve --db "$DB" --web ./web --port "$PORT" >/tmp/pii-graph-serve.log 2>&1 &
fi

sleep 1
echo
echo "完成。服务：http://127.0.0.1:${PORT}/   旧库备份：${PREV}"
echo "确认无误后可删除：rm -rf ${PREV}"