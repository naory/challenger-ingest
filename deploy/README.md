# Deploying challenger-ingest

Two processes: `challenger-light` (the light node, JSON-RPC on 5005) and `challenger-ingest run`
(fetch, process, dashboard in one supervised process). Data lives under the working directory:
`data/log`, `data/ingest.sqlite`, and `data/backfill` if backfill is on.

## Docker Compose

```sh
docker compose -f deploy/docker-compose.yml up -d --build
# dashboard: http://127.0.0.1:8080  (health: /healthz)
```

The light node publishes no ports. The dashboard is bound to localhost only; put a TLS proxy in
front of it to expose it. Data is in the `ingest-data` volume. To build one image:
`docker build -f deploy/Dockerfile --target ingest .` (or `--target light`). The light node is
built from https://github.com/LJ-XRPL/challenger at `8087981`, the version in the README's quick
start.

The light node answers only requests addressed to `127.0.0.1`, so the two containers share one
network, and nothing else can reach the node. That network belongs to the `light` container. If
Docker restarts `light` by itself after a crash, `ingest` is left in the old network, cannot reach
the node and shows `fetch` as failing in `/healthz`. `docker compose restart ingest` fixes it;
ingest carries on where it stopped. Restarting or recreating `light` through Compose restarts
`ingest` too (this needs Docker Compose 2.17 or later).

Both images were built and run together on arm64 Linux in December 2026, with the light node at
`8087981`. The systemd units below were tried the same month in a Debian 12 container that runs
systemd, not yet on a real server.

## systemd

Build both programs as in the README's quick start, then, as root, from the repository:

```sh
useradd --system --create-home --home /var/lib/challenger-ingest xrpl
install -m 0755 "$HOME/.cargo/bin/challenger-light" target/release/challenger-ingest /usr/local/bin/
cp deploy/systemd/*.service /etc/systemd/system/
systemctl daemon-reload
systemctl enable --now challenger-ingest   # pulls in challenger-light
```

`cargo install` puts `challenger-light` in `~/.cargo/bin` of the user who ran it; change that path
if you built as another user. The dashboard is then on <http://127.0.0.1:8080>, and
`journalctl -u challenger-ingest -u challenger-light -f` shows both logs.

Both units are sandboxed: no new privileges, a read-only file system apart from their own
directory under `/var/lib`, and no access to `/home`. `systemd-analyze security challenger-ingest`
lists what is and is not restricted.

The data volume also holds `batch.sqlite`, `value.sqlite`, `route.sqlite` and `events.sqlite`, written by the
batch, value, route and events stages next to `ingest.sqlite`; delete any of them (with `challenger-ingest` stopped) to rebuild it from the log.

`challenger-ingest` stops cleanly on SIGTERM (exit 0) within 15 s; the unit allows 20 s.
`challenger-light` runs with `HOME=/var/lib/challenger-light` (its `StateDirectory`), so its
identity is kept there and not in the `xrpl` user's home.

## Backfill

Off by default. Add `--backfill-every 1h` (and optionally `--source`) to the command to fill
gaps from a full-history server; this makes outbound requests to `--source`. While process is catching
up, a backfill pass may fail with "database is locked" (shown as `last_error` in `/healthz`);
it retries at the next interval.

## Checks

`deploy/check.sh` validates the compose file and units and that every flag they use exists in
`challenger-ingest run --help`.
