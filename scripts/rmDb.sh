# 方式 A：硬删整个库（最干净，断点也一起清掉）
rm -rf "$(cd "$(dirname "$0")/.." && pwd)/data/db3"

# 方式 B：保留目录，下次导入前重建
#./target/release/pii-graph ingest --db ./data/db3 --input <要导入的路径> --reset

