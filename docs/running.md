# Running challenger-ingest

`challenger-ingest run` runs everything as one supervised process next to the light node. The
[README](../README.md) has the quick start; this page has the details.

## How `run` behaves

- A stage that fails restarts with backoff (1 s doubling to 60 s); `/healthz` shows each stage's
  state under `stages`.
- SIGINT or SIGTERM drains the log into the database for at most 10 s (past that, process stops
  at a committed batch and resumes there next start) and exits 0 (1 if the shutdown passes
  15 s; a second signal exits 130).
- The batch stage (`ingest_batch`) also runs, reading the same log into `--batch-db` (default
  `data/batch.sqlite`); `--no-batch` turns it off (`/healthz` shows `batch` as `off`). It drains
  with process on shutdown. To rebuild it, stop `run`, delete `data/batch.sqlite` and start again:
  it is rebuilt from the log.
- The value stage (`ingest_value`) also runs, reading the same log into `--value-db` (default
  `data/value.sqlite`); `--no-value` turns it off (`/healthz` shows `value` as `off`). It drains
  with process and batch on shutdown. To rebuild it, stop `run`, delete `data/value.sqlite`,
  `data/value.sqlite-wal` and `data/value.sqlite-shm` and start again: it is rebuilt from the
  log. A build with a newer value schema needs this too (stop `run` first, then delete all
  three files): the stage refuses an older file.
- The route stage (`ingest_route`) also runs, reading the same log into `--route-db` (default
  `data/route.sqlite`); `--no-route` turns it off (`/healthz` shows `route` as `off`). It stores
  one row in `swaps` for each payment that converts one token to another: its result, the offers
  and AMM pools it used, what was sent and delivered, and whether it sold tokens that only
  arrived earlier in the same ledger (`flip`). It drains with process on shutdown. To rebuild it,
  stop `run`, delete `data/route.sqlite` and its `-wal` and `-shm` files, and start again.
- The events stage (`ingest_events`) also runs, reading the same log into `--events-db` (default
  `data/events.sqlite`); `--no-events` turns it off (`/healthz` shows `events` as `off`). It
  records large withdrawals from AMM pools, sharp price drops in them, and failure bursts by
  accounts not seen in one before; the first day only teaches it which accounts are known. The
  rules are the constants at the top of `crates/ingest-events/src/detect.rs`. Only pools of XRP and
  a trust line token are followed, from the first transaction that shows them. It drains with
  process on shutdown. To rebuild it, stop `run`, delete `data/events.sqlite` and its `-wal` and
  `-shm` files, and start again.
- Backfill is off unless you pass `--backfill-every <n>s|m|h`. When on, it contacts `--source`
  (default `https://s2.ripple.com:51234`), a public server. While process is catching up, a
  backfill pass may report "database is locked" in `/healthz`; it retries at the next interval.
- Ledgers filled by backfill go into `ingest.sqlite` only; the log keeps the gap, so the batch,
  value, route and events stages never see them. A Batch or Activity window that
  covers a filled gap shows a coverage note: Batch counts "gap ledgers skipped", and Paid, Traded and x402 say
  "Covers N of M ledgers".
- Only one writer may use a log directory, so don't run `ingest-fetch` alongside `run`.
- Dockerfile, compose and systemd units are in [`deploy/`](../deploy/README.md).

## Running the stages separately

Each stage is also a subcommand of `challenger-ingest` (`challenger-ingest --help`), and fetch, process,
backfill and the dashboard have their own binaries too. Start the light node as in the
quick start, then:

```sh
# Fetcher. On an empty log it starts at the current validated tip.
cargo run --release -p ingest-fetch -- --rpc http://127.0.0.1:5005 --log-dir data/log

# Processor, following the log.
cargo run --release -p ingest-process -- --log-dir data/log --db data/ingest.sqlite --follow
```

They can be stopped and restarted at any time, in any order:

- **The fetcher** resumes after the last ledger in the log. If it was killed mid-write, the
  partial line is truncated on restart.
- **The processor** resumes from the reader position saved in the database.

## Recomputing sources and minute totals

`ingest.sqlite` records where each ledger came from (`light` or `backfill`) and keeps totals per
minute in `minute_by_type`. Both are written as ledgers arrive. Two commands recompute them from
the log and the backfill archives, for ledgers whose source is `unknown` or that are missing from
the minute totals. Each exits when done:

```sh
./target/release/challenger-ingest process --db data/ingest.sqlite --log-dir data/log --classify-sources
./target/release/challenger-ingest process --db data/ingest.sqlite --log-dir data/log --rebuild-minutes --backfill-dir data/backfill
```

`--classify-sources` marks ledgers seen in the log as `light` and ledgers the log has only a
gap for as `backfill`. `--rebuild-minutes` counts every ledger not yet in the minute
aggregates, reading the log and the backfill archives, and skips any whose hash differs.
