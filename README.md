# challenger-ingest

Records every validated XRP Ledger transaction from your own
[challenger](https://github.com/LJ-XRPL/challenger) light node into SQLite, with a live dashboard
on top. The live feed uses no public RPC server, so there are no rate limits, and every
transaction set is proven against a ledger header that the network's validators signed.

![The dashboard's Activity tab](docs/images/dashboard.png)

## Status

Early and experimental. There are two parts:

- **Ingest** (`ingest-fetch`, `ingest-process`, `ingest-backfill`) is the core: an append-only log of raw
  ledgers, and a database built from it.
- **The dashboard** (`ingest-dash`, and the `ingest-batch`, `ingest-value`, `ingest-route` and
  `ingest-events` stages that feed it) is an experiment, at this stage, in uncovering patterns in
  that data. Its rules and thresholds are first guesses and will change. What it shows are patterns
  in public ledger data: not proof of who owns an account, not predictions, and not financial advice.

## Quick start

You need git, Rust 1.89+, Node 22+, [pnpm](https://pnpm.io/installation) and a C/C++ toolchain with
CMake. On Debian or Ubuntu, also `pkg-config` and `libssl-dev`.

**1. Install the light node.** This is the version this repo is tested with:

```sh
cargo install --locked --git https://github.com/LJ-XRPL/challenger \
  --rev 8087981f1622d3bbf16c6fb14968bf61883aeb6a xrpl-light-client
```

**2. Clone and build ingest and the dashboard:**

```sh
git clone https://github.com/naory/challenger-ingest.git
cd challenger-ingest
./scripts/build.sh
```

**3. Run both,** each in its own terminal:

```sh
challenger-light --no-tui --network mainnet --rpc 127.0.0.1:5005
```

```sh
./target/release/challenger-ingest run --compress-log --keep-days 3
```

**4. Open <http://127.0.0.1:8080>.** The first ledgers appear once the light node has found peers
and seen a validated ledger, usually within a minute or so. `curl http://127.0.0.1:8080/healthz`
shows the state of each stage. Ctrl-C stops either program; on the next start, ingest carries on
where it stopped.

### What to expect

- **History starts when you start it.** The charts fill in as ledgers arrive, and the Bots and
  Events tabs need about a day to learn what is normal.
- **Disk use is more than 1 GB a day,** even with the two options above. `--compress-log` compresses
  finished log files, and `--keep-days 3` drops old rows that the dashboard does not read. The log
  itself is never deleted.
- **Memory and CPU are small:** about 120 MB for both programs together, and a fraction of one core.
- **Network traffic is about 8 GB in and 4 GB out a day,** nearly all of it the light node's.
- **The light node sends an uptime signal** every minute to challenger's public leaderboard. It
  carries a node id and callsign that are made on the first start and kept after that. Add
  `--no-leaderboard` to turn it off.
- **Ledgers closed while it is off are missing.** `--backfill-every 1h` fills them in the main
  database from a public full-history server, and checks every ledger by hash. It is off by default,
  and it is the only part of ingest that contacts a public server. See [Gaps](docs/data.md#gaps).
- **The dashboard has no login.** It listens on your machine only; put a proxy with a login in front
  before exposing it.

## The dashboard

| Tab | Shows |
|---|---|
| Activity | transactions by type and result, ledger by ledger |
| Batch | [Batch (XLS-56)](https://github.com/XRPLF/XRPL-Standards/tree/master/XLS-0056-batch) transactions and how they turned out |
| Value | value paid and traded, the top tokens and pairs, and x402 payments |
| Swaps | how swaps were routed (AMM, DEX or both), which fail, and bursts of failures |
| Bots | who makes the swaps, same-ledger arbitrage after fees, and accounts that act together |
| Events | large withdrawals from AMM pools, sharp price drops, and what the price did afterwards |
| Explorer | each ledger as a card: its transactions by type, and the value paid and traded |

More in [docs/dashboard.md](docs/dashboard.md).

## How it works

```
challenger-light ──tx_set RPC──▶ fetch ──▶ data/log ──┬─▶ process ─▶ ingest.sqlite ─┐
 (P2P, proves each tx set      (raw blobs,            ├─▶ batch ───▶ batch.sqlite ──┤
  against the validated header) no decoding)          ├─▶ value ───▶ value.sqlite ──┼─▶ dash :8080
                                                      ├─▶ route ───▶ route.sqlite ──┤
                                                      └─▶ events ──▶ events.sqlite ─┘
```

- **The light node** follows mainnet over the peer-to-peer network and serves `tx_set`: the raw
  transactions and metadata of a quorum-validated ledger, proven against the ledger header.
- **Fetch** takes every validated ledger in order and appends one JSON line per ledger to the log.
  It doesn't decode anything.
- **The other stages** each read the log, decode it with `xrpl-codec`, the codec the light node
  itself uses, and write their own database.

`challenger-ingest run` runs them all in one process and restarts any that fail. Fetching and decoding are
kept apart by the log because:

- the fetcher keeps logging while a database is down or slow;
- the log keeps the raw bytes, so after a decoder fix you can rebuild a database from the log
  instead of fetching history again.

| Crate | What it does |
|---|---|
| `challenger-ingest` | the `challenger-ingest` program: all stages under one supervisor |
| `ingest-log` | the append-only log that every stage shares |
| `ingest-fetch` | light node to log |
| `ingest-process` | log to `ingest.sqlite`: a row per transaction, and totals per hour and minute |
| `ingest-backfill` | fills gaps from a full-history server, verified by hash chain |
| `ingest-batch`, `ingest-value`, `ingest-route`, `ingest-events` | *experimental:* what the dashboard's tabs read |
| `ingest-dash` | *experimental:* the dashboard's server and web app |

## Documentation

- [Running it](docs/running.md): stages and options, running them separately
- [Log, database and gaps](docs/data.md): file format, tables, example query, backfill, checks
- [Dashboard](docs/dashboard.md): development, API, exposing it
- [Deployment](deploy/README.md): Docker Compose and systemd

## Related

[challenger-events](https://github.com/naory/challenger-events) runs on the same light node, but
watches only the accounts you choose and tells you by webhook or stream what happened to them. It is
a separate program, not the `ingest-events` crate here, which looks for unusual events across the
whole ledger for the dashboard.

## Security and contributing

See [SECURITY.md](SECURITY.md) to report a vulnerability and [CONTRIBUTING.md](CONTRIBUTING.md)
before sending a change.

## Development

```sh
cargo test --workspace                     # needs no Node
pnpm -C crates/ingest-dash/web install
pnpm -C crates/ingest-dash/web test
```

## License

[MIT](LICENSE). The dashboard bundles the Inter and JetBrains Mono fonts under the
[SIL Open Font License 1.1](crates/ingest-dash/web/public/licenses/).
