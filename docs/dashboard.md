# Dashboard

The dashboard is experimental: see [Status](../README.md#status).

`ingest-dash` serves a live dashboard over the processor's database. The web app lives in
`crates/ingest-dash/web` (Vite + Preact, pnpm). Build it, then build the server so it embeds `dist`:

```sh
pnpm -C crates/ingest-dash/web install
pnpm -C crates/ingest-dash/web test     # unit tests
pnpm -C crates/ingest-dash/web build    # writes web/dist
pnpm -C crates/ingest-dash/web size     # first-load JS must stay <= 90 KB gzip
cargo build --release -p ingest-dash
./target/release/ingest-dash --db data/ingest.sqlite --listen 127.0.0.1:8080
```

Without `web/dist` the server builds and serves a placeholder page; `cargo test --workspace`
needs no Node. `web/dist` is git-ignored.

The page bundles two fonts, Inter (`@fontsource-variable/inter`) and JetBrains Mono
(`@fontsource/jetbrains-mono`), both under the SIL Open Font License 1.1. Their licence texts
are in `crates/ingest-dash/web/public/licenses/` and are served with the page at
`/licenses/inter-OFL.txt` and `/licenses/jetbrains-mono-OFL.txt`.

Run it next to the processor (`challenger-ingest process --follow`), then open `http://127.0.0.1:8080`.
The page shows the live ledger strip, activity chart and coverage; `/api/snapshot?window=1h|6h|24h`,
`/api/events` (server-sent events: `ledger`, `gap`, `heartbeat`, `resync`) and `/healthz` back it.
The Swaps tab reads `/api/route?window=1h|6h|24h`, served from `--route-db` (default
`data/route.sqlite`): swap outcomes by token, the AMM/DEX mix of successful swaps,
same-ledger resales, and failure bursts. A burst is 20 or more failures of one conversion from 10
or more accounts with no gap over 5 ledgers; it ranks as one event.
The Bots tab reads `/api/bots?window=1h|6h|24h`, from `--route-db` and, for fees, `--batch-db`:
who makes the swaps, what same-ledger arbitrage earns after fees, and which accounts act together.
Accounts are judged on the last 24 hours whatever the window; the rules are the constants at the
top of `crates/ingest-dash/src/bots.rs`. They are patterns in the ledger, not proof of who owns what.
Round trips in MPTs are not counted: the route stage does not read MPT balances.
The Events tab reads `/api/unusual`, from `--events-db` (default `data/events.sqlite`): the events
of the last 7 days, newest first, whatever the window. They say what happened, not what will.
Each withdrawal and price drop also gets its pool looked up an hour, a day and a week later, and
`outcomes` gives the median price change since, over every event stored. Pools emptied by then are
counted apart, and those whose state then is not known, because ledgers were missed, are left out.
The Explorer tab reads `/api/explorer?before=<seq>&limit=<n>` (the newest ledgers without `before`;
`limit` is 12 by default and 48 at most): one card per ledger, newest first, with a tile per
transaction coloured by type, the counts by type, and the value paid and traded from `--value-db`.
It is built from the stored rows when asked for, so the breakdown reaches back as far as the
per-transaction rows do: `--keep-days` and `--types` shorten it, and an older ledger shows its
count and value only. A ledger that was missed shows as "Not recorded", and one filled by backfill
has no value. `#explorer/<seq>` in the address opens the tab on that ledger.
A client that reconnects with `Last-Event-ID` gets up to 256 missed ledgers replayed; further
behind, the stream opens with `resync` and the page reloads its snapshot.

The server speaks plain HTTP and has no authentication, and it does not check the `Host` header.
Everything it serves is derived from public ledger data, plus the stage health in `/healthz`. To
expose it, keep `--listen` on `127.0.0.1` and put a TLS reverse proxy with a login in front. The event stream already sends
`X-Accel-Buffering: no`, so nginx needs no extra buffering setting for `/api/events`; just
proxy it with HTTP/1.1 and a long `proxy_read_timeout`.

To fill gaps from a full-history server and then show them as backfilled:

```sh
./target/release/challenger-ingest backfill --db data/ingest.sqlite --archive-dir data/backfill
```

If ledgers show an `unknown` source or are missing from the minute totals, see
[Recomputing sources and minute totals](running.md#recomputing-sources-and-minute-totals).
