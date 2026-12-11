BIN := ./target/release/pii-graph

.PHONY: build demo ingest serve clean

build:
	cargo build --release

demo: build
	$(BIN) gen-demo --out ./data/sample --rows 4000

ingest: build
	$(BIN) ingest --db ./data/db --input ./data/sample --format auto --workers 4 --reset

serve: build
	$(BIN) serve --db ./data/db --web ./web --port 8811

clean:
	rm -rf ./data/db ./target
