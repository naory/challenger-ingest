# Log, database and gaps

## Log format

`data/log/ledgers-<first seq, 10 digits>.jsonl` holds one segment of 10 000 ledgers (about 10
hours of mainnet). Each line is one record:

```json
{"kind":"ledger","seq":108985600,"hash":"…","tx_root":"…","close_time":850490000,
 "txs":[{"index":0,"hash":"…","tx_blob":"…","meta_blob":"…"}]}
{"kind":"gap","seq":108985601,"reason":"lgrNotFound: …"}
```

`close_time` is in seconds since the Ripple epoch (2000-01-01 UTC). Blobs are uppercase hex.

`challenger-ingest compress`, or `run --compress-log`, compresses finished segments with zstd to
`ledgers-<first seq>.jsonl.zst`, about 6 times smaller. The segment being written is left alone.
Each copy is read back and compared with its original before the original is removed. A segment is
skipped, with an error, unless its own size plus 1 GiB is free on the disk. Every stage
reads both kinds, and their saved positions stay valid. It is off by default, because builds from
before it was added read only `.jsonl` files: for one of those, run `zstd -d --rm` on the files
first. To look at one by hand: `zstdcat data/log/ledgers-0109000000.jsonl.zst | head -1`.

## Database

This is `data/ingest.sqlite`, written by `ingest-process`. The batch, value, route and events stages
each write their own file next to it.

| Table | Contents |
|---|---|
| `ledgers` | seq, hash, tx root, close time (Unix seconds), tx count |
| `txs` | one row per transaction: type, result, account, fee. Add `--store-json` for the full tx and metadata JSON, and `--types` to limit which types get rows (see below). |
| `hourly_by_type` | per hour, type and result class (`tes` / `tec` / `other`): count and total fee |
| `gaps` | ledgers not fetched, with the reason |
| `decode_errors` | transactions the codec couldn't decode. They also appear in `txs` with type `UNDECODED`; their raw bytes are still in the log. |
| `reader` | the processor's position in the log |

### Storing only some types

```sh
./target/release/challenger-ingest process --types Payment,OfferCreate --store-json
```

`--types` limits which transactions get rows in `txs`. Names are rippled's `TransactionType`
values, case-sensitive; an unknown name fails at startup. Every transaction is still decoded and
counted in `hourly_by_type`, so the aggregates cover all types. Decoding everything costs little:
about 40,000 transactions a second including the SQLite writes, against roughly 25 a second on
mainnet. The filter is about database size, especially with `--store-json`, which is about 12
times larger.

The filter in use is kept in `settings`. If a run uses a different one, the processor warns:
rows before and after that point follow different filters. To apply a new filter to past
ledgers, delete the database and process the log again.

### Limiting how long rows are kept

`txs` is by far the largest table, at about 0.8 GB a day, followed by `batch_inner` in
`batch.sqlite` at 0.35 GB. The dashboard reads neither. `challenger-ingest run --keep-days 3` deletes
their rows once they are 3 days older than the newest ledger, a few at a time between ledgers.
Everything else stays. The file does not shrink, but the space is used again. To get old rows
back, delete the database and process the log again without the option.

Example query:

```sql
SELECT datetime(hour, 'unixepoch') AS hour, tx_type, result_class, tx_count, fee_drops
FROM hourly_by_type ORDER BY hour DESC, tx_count DESC LIMIT 20;
```

## Gaps

The light node can only serve ledgers whose validation it watched, and it keeps the last 256
(about 15 minutes). So the fetcher writes a `gap` record, and the processor a row in `gaps`, for:

- ledgers that closed while the node was down or before it started;
- ledgers more than ~15 minutes behind when the fetcher catches up.

The fetcher waits out a node outage without writing gaps. When the node comes back, the ledgers
it missed come back as `lgrNotFound`, and become gaps then.

`ingest-backfill` fills them from a full-history rippled, by default `https://s2.ripple.com:51234`.
It doesn't trust that server:

1. A gap run `a..b` is anchored to ledger `b+1`, which the light node verified by quorum. The
   server's header for `b+1` must hash to that ledger's hash. Its `parent_hash` then gives
   the hash ledger `b` must have, and so on back to `a`.
2. Every backfilled header must hash (`LWR\0`) to the expected hash.
3. The transaction tree rebuilt from the returned blobs must have the header's
   `transaction_hash` as its root, and the metadata indexes must be 0..n-1.

A wrong, partial or tampered answer fails a hash check and the gap stays.

```sh
./target/release/challenger-ingest backfill --list   # gap runs, and which have no verified ledger after them yet
./target/release/challenger-ingest backfill          # fill them (a 250 ms pause before each request; ~1 s per ledger)
```

A run at the very end of the log has no anchor until the fetcher has logged a ledger after
it. Run the backfill again later.

Each filled chunk (up to 100 ledgers) is written to `data/backfill/ledgers-<a>-<b>.jsonl`, in
the log's record format, then applied to the database in one transaction. The backfill uses
the same `--types` and `--store-json` settings the processor last ran with. After rebuilding
the database from the log, run `challenger-ingest backfill --from-archive` to re-apply the filled ledgers
without fetching them again.

## Checks

`ingest-process` checks every transaction:

- its blob must hash to the logged transaction id;
- its metadata's `TransactionIndex` must match its position in the ledger.

`ingest-fetch` rejects a `tx_set` reply that isn't validated, is for the wrong ledger, has the
wrong number of transactions, or is out of order. A rejected reply stops the fetcher instead of
writing a gap, because it means a node bug or the wrong node version.
