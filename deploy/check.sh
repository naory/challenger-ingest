#!/usr/bin/env bash
# Static checks for the deployment files. Run from anywhere.
set -u
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
fail=0
bad() { echo "FAIL: $*"; fail=1; }

files="deploy/Dockerfile deploy/docker-compose.yml deploy/systemd/challenger-light.service deploy/systemd/challenger-ingest.service deploy/README.md"
for f in $files; do [ -f "$f" ] || bad "missing $f"; done
[ "$fail" = 0 ] || { echo "check: FAILED"; exit 1; }

if docker compose version >/dev/null 2>&1; then
  docker compose -f deploy/docker-compose.yml config -q || bad "docker compose config"
elif command -v docker-compose >/dev/null 2>&1; then
  docker-compose -f deploy/docker-compose.yml config -q || bad "docker-compose config"
else
  echo "skip: docker compose not available"
fi

for u in deploy/systemd/*.service; do
  if command -v systemd-analyze >/dev/null 2>&1; then
    systemd-analyze verify "$u" || bad "systemd-analyze $u"
  else
    for k in '^\[Unit\]' '^\[Service\]' '^\[Install\]' '^ExecStart=' '^Restart=on-failure' \
             '^KillSignal=SIGTERM' '^TimeoutStopSec=20' '^User=xrpl' '^WorkingDirectory='; do
      grep -q "$k" "$u" || bad "$u lacks $k"
    done
  fi
done
for k in '^Requires=challenger-light.service' '^After=challenger-light.service'; do
  grep -q "$k" deploy/systemd/challenger-ingest.service || bad "challenger-ingest.service lacks $k"
done

# Docker build stages match the runtime's Debian (glibc, OpenSSL), and builds are pinned.
grep -q '^FROM rust:[0-9.]*-slim ' deploy/Dockerfile && bad "Dockerfile: rust build stage not pinned to bookworm"
[ "$(grep -c '^FROM rust:1.89-slim-bookworm AS ' deploy/Dockerfile)" = 2 ] || bad "Dockerfile: build stages must use rust:1.89-slim-bookworm"
grep -q '^FROM debian:bookworm-slim AS runtime' deploy/Dockerfile || bad "Dockerfile: runtime must be debian:bookworm-slim"
grep -q 'cargo install --locked ' deploy/Dockerfile || bad "Dockerfile: cargo install without --locked"
grep -qE 'corepack prepare pnpm@[0-9]+\.[0-9]+\.[0-9]+ --activate' deploy/Dockerfile || bad "Dockerfile: pnpm version not pinned"
# systemd first boot: the xrpl user has a home, the light node its own state dir as HOME.
grep -qE '^useradd .*(--create-home|-m )' deploy/README.md || bad "README: useradd without --create-home"
grep -q '^Environment=HOME=/var/lib/challenger-light' deploy/systemd/challenger-light.service || bad "challenger-light.service lacks Environment=HOME=/var/lib/challenger-light"
grep -q '^StateDirectory=challenger-light' deploy/systemd/challenger-light.service || bad "challenger-light.service lacks StateDirectory=challenger-light"

cargo build --release -p challenger-ingest >/dev/null 2>&1 || bad "cargo build"
help="$(./target/release/challenger-ingest run --help)"
# flags of `challenger-ingest run` used in compose (command list) and the unit ExecStart
used="$( { grep -h 'challenger-ingest run' deploy/docker-compose.yml deploy/systemd/challenger-ingest.service
           grep -h -A8 'command:' deploy/docker-compose.yml; } | grep -o -- '--[a-z][a-z-]*' | sort -u)"
for flag in $used; do
  case "$flag" in --no-tui|--network) continue;; esac  # challenger-light flags
  echo "$help" | grep -qE -- "(^|[[:space:],])${flag}([[:space:]=<,]|$)" || bad "flag $flag not in 'challenger-ingest run --help'"
done

[ "$fail" = 0 ] && echo "check: OK" || { echo "check: FAILED"; exit 1; }
