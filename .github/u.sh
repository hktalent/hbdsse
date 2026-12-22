echo "MTk3MC0wMS0xMCAwMDoxMzozMw=="|base64 -d|xargs -I % ./target/release/pii-graph tools --date "%" --input data

