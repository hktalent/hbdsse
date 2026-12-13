#!/usr/bin/env bash
# 提交前自查：仓库里不能出现真实手机号、身份证、个人目录。
# 合成数据的约定：手机 138/139 + 0000 段，身份证 510104/510107/510108 + 19900101 + 顺序号。
set -u
cd "$(dirname "$0")/.."
fail=0

# 手机号：只放行 1380000xxxx / 1390000xxxx / 13800138000 这类明显合成值
git grep -nIE '\b1[3-9][0-9]{9}\b' -- . ':!target' | while IFS= read -r line; do
  num=$(printf '%s' "$line" | grep -oE '\b1[3-9][0-9]{9}\b' | head -1)
  case "$num" in
    13800000*|13900000*|13800138000|1380000000[0-9]|1390000000[0-9]) ;;
    *) echo "疑似真实手机号: $line" ;;
  esac
done

# 身份证：只放行合成号段与 GB 11643 公开样例
git grep -nIE '\b[1-9][0-9]{16}[0-9Xx]\b' -- . ':!target' | while IFS= read -r line; do
  id=$(printf '%s' "$line" | grep -oE '\b[1-9][0-9]{16}[0-9Xx]\b' | head -1)
  case "$id" in
    51010419900101*|51010719900101*|51010819900101*|51010719920202*|51010419900102*|11010519491231002X|51010819971220*) ;;
    *) echo "疑似真实身份证: $line" ;;
  esac
done

# 个人目录 / 本机路径
if git grep -nIE '/Users/[A-Za-z0-9._-]+|/home/[A-Za-z0-9._-]+/(Downloads|Desktop)' -- . ':!target' >/dev/null 2>&1; then
  echo "疑似个人路径:"; git grep -nIE '/Users/[A-Za-z0-9._-]+|/home/[A-Za-z0-9._-]+/(Downloads|Desktop)' -- . ':!target'
fi

echo "隐私自查完成：以上没有输出即通过"
