#!/usr/bin/env bash
# Builds target/release/challenger-ingest from source, with the dashboard page embedded.
# Needs Rust 1.89+, Node 22+ and pnpm (corepack enable).
set -euo pipefail
cd "$(dirname "$0")/.."

web=crates/ingest-dash/web
pnpm -C "$web" install --frozen-lockfile
pnpm -C "$web" build
pnpm -C "$web" size

cargo build --release --locked -p challenger-ingest

bin=target/release/challenger-ingest
# Without web/dist the server embeds a placeholder page; make sure the real bundle went in.
js=$(basename "$(ls "$web"/dist/assets/index-*.js)")
if ! grep -q "$js" "$bin"; then
  echo "build: $bin does not embed $js" >&2
  exit 1
fi
"$bin" --version
echo "build: OK -> $bin"
