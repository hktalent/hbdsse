#!/bin/sh
# 切换一个库「当前生效的代」，并可选清掉其它代。
#
# 一个库（<db>/）里可以有多代 gen-<ms>/，但同一时刻只有 CURRENT 里写的那一代会被
# serve/query 读取。只有「建完」的代才有 manifest.json；没建完的（只剩 build.json +
# jobs/ + spool/）指向它会让 serve 直接报「不是段目录（缺 manifest.json）」。
#
# 用法：
#   scripts/switch-gen.sh <db目录> --status           # 看有哪些段、CURRENT 指哪一代、是否建完
#   scripts/switch-gen.sh <db目录> <gen-号>           # 切到这一代（必须已建完）
#   scripts/switch-gen.sh <db目录> <gen-号> --gc      # 切过去，并删掉其它代
#
# 注意：build 成功时会自己把新一代登记成新的一段并原子切换 CURRENT，旧段不会被删；
# 一般不缺空间就不用 --gc——删段等于丢数据。
set -eu

DB=${1:-}
ACT=${2:-}
GC=${3:-}

if [ -z "$DB" ] || [ -z "$ACT" ]; then
  sed -n '11,17p' "$0" | sed 's/^# \{0,1\}//'
  exit 2
fi

[ -d "$DB" ] || { echo "没有这个库目录：$DB" >&2; exit 1; }

cur=$(tr -d '[:space:]' < "$DB/CURRENT" 2>/dev/null || true)

# 段清单：<db>/PARTS 里每行「段号<TAB>目录名」；没有清单的老库把 CURRENT 当代第 0 段
part_of() {
  [ -f "$DB/PARTS" ] || { [ "$1" = "$cur" ] && echo "0"; return; }
  awk -F'\t' -v g="$1" '$2==g {print $1}' "$DB/PARTS" | head -1
}

records_of() {
  sed -n 's/.*"records"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$1" 2>/dev/null | head -1
}

status() {
  echo "库：$DB"
  if [ -z "$cur" ]; then
    echo "CURRENT：缺失"
  else
    echo "CURRENT：$cur"
  fi
  echo
  printf '%-22s %-8s %-10s %s\n' "代" "大小" "状态" "记录数"
  for d in "$DB"/gen-*; do
    [ -d "$d" ] || continue
    g=$(basename "$d")
    sz=$(du -sh "$d" 2>/dev/null | cut -f1)
    if [ -f "$d/manifest.json" ]; then
      st="已建完"
      rec=$(records_of "$d/manifest.json")
      rec=${rec:-?}
    else
      st="未建完"
      rec="-"
    fi
    mark=""
    pn=$(part_of "$g" || true)
    if [ -n "${pn:-}" ]; then
      mark="  第 ${pn} 段"
    else
      mark="  （未登记，serve 不读）"
    fi
    [ "$g" = "$cur" ] && mark="$mark  <- CURRENT"
    printf '%-22s %-8s %-10s %s%s\n' "$g" "${sz:--}" "$st" "$rec" "$mark"
  done
  pidf=$(dirname "$DB")/$(basename "$DB").pid
  if [ -f "$pidf" ]; then
    pid=$(cat "$pidf" 2>/dev/null || true)
    if [ -n "${pid:-}" ] && ps -p "$pid" >/dev/null 2>&1; then
      used=$(lsof -p "$pid" 2>/dev/null | grep -o 'gen-[0-9][0-9]*' | sort -u | tr '\n' ' ')
      echo
      echo "运行中的服务：PID $pid"
      echo "正在读取：${used:-（还没打开段文件）}"
    fi
  fi
}

case "$ACT" in
  --status|status)
    status
    exit 0
    ;;
  --help|-h)
    sed -n '11,17p' "$0" | sed 's/^# \{0,1\}//'
    exit 0
    ;;
esac

target=$ACT
[ -d "$DB/$target" ] || { echo "没有这一代：$DB/$target" >&2; exit 1; }

if [ ! -f "$DB/$target/manifest.json" ]; then
  echo "拒绝切换：${target} 还没建完（缺 manifest.json，只有 build.json/jobs/spool）。" >&2
  echo "先让它建完（同样的输入会断点续跑）：" >&2
  echo "  pii-graph build --db $DB --input <源目录> --threads 8" >&2
  exit 1
fi

if [ "$target" = "$cur" ]; then
  echo "CURRENT 已经是 ${target}，不用切。"
else
  printf '%s\n' "$target" > "$DB/.CURRENT.tmp"
  mv "$DB/.CURRENT.tmp" "$DB/CURRENT"
  echo "已切换 CURRENT：${cur:-（空）} -> ${target}"
  echo "记录 $(records_of "$DB/$target/manifest.json") 条；serve 开着热加载会自动换代，否则重启 serve。"
fi

if [ "$GC" = "--gc" ]; then
  # 段清单跟着收敛成只剩目标这一段，否则被删的段还留在 PARTS 里会让 serve 装载失败
  printf '0\t%s\n' "$target" > "$DB/.PARTS.tmp"
  mv "$DB/.PARTS.tmp" "$DB/PARTS"
  echo "PARTS 已重置为：第 0 段 $target"
  for d in "$DB"/gen-*; do
    [ -d "$d" ] || continue
    g=$(basename "$d")
    [ "$g" = "$target" ] && continue
    sz=$(du -sh "$d" 2>/dev/null | cut -f1)
    rm -rf "$d"
    echo "已删除 ${g}（回收 ${sz:-?}）"
  done
fi

status
