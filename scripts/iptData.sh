# 批量导入示例（把路径换成你自己的数据目录）
./target/release/pii-graph build --db ./data/db \
  --input /path/to/sg1 \
  --input /path/to/sg2 \
  --threads 16

# 网络卷（SMB/AFP/NFS）上的目录：逐个文件先暂存到本地盘再解析
./target/release/pii-graph build --db ./data/db4 \
  --input /Volumes/share/sg \
  --threads 8
