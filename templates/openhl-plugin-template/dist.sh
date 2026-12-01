#!/bin/sh
# Builds the plugin and packages it as dist/<id>-<version>.ohlp (see dist.ps1).
set -e
cargo build --release
id=$(sed -n 's/^id *= *"\(.*\)"/\1/p' plugin.toml | head -1)
ver=$(sed -n 's/^version *= *"\(.*\)"/\1/p' plugin.toml | head -1)
stage="dist/$id"
mkdir -p "$stage"
cp plugin.toml "$stage/"
cp "target/wasm32-wasip2/release/$(echo "$id" | tr - _).wasm" "$stage/plugin.wasm"
for f in config.default.toml README.md LICENSE*; do [ -f "$f" ] && cp "$f" "$stage/"; done
(cd "$stage" && zip -q -r "../$id-$ver.ohlp" .)
echo "wrote dist/$id-$ver.ohlp"
