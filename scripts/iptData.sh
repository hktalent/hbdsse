./target/release/pii-graph ingest --db ./data/db3 --input "$1" --format auto

./target/release/pii-graph ingest --db ./data/db3 --reset \
  --input /data/input-a \
  --input /data/input-b \
  --format auto
