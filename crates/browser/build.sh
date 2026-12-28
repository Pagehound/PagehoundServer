#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
cargo build --locked -p pagehound-browser --target wasm32-unknown-unknown --release
out=crates/server/generated
wasm-bindgen --no-typescript --target web --out-dir "$out" --out-name player target/wasm32-unknown-unknown/release/pagehound_browser.wasm
# Start the generated module on load. All application code lives in Rust.
printf '\nawait __wbg_init();\n' >> "$out/player.js"
