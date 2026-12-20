//! SQLite schema and writes. Every record and the reader position after it are committed in
//! the same transaction, so a restart never loses or double-counts a ledger.

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use ingest_log::{GapRecord, LedgerRecord, Position, Record};
use log::warn;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::decode::{decode, result_class, DecodedTx};

/// Seconds between the Unix epoch and the Ripple epoch (2000-01-01 UTC).
pub const RIPPLE_EPOCH_OFFSET: i64 = 946_684_800;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS ledgers (
    seq        INTEGER PRIMARY KEY,
    hash       TEXT NOT NULL,
    tx_root    TEXT NOT NULL,
    close_time INTEGER NOT NULL,          -- Unix seconds
    tx_count   INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS gaps (
    seq        INTEGER PRIMARY KEY,
    reason     TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS txs (
    ledger_seq INTEGER NOT NULL,
    tx_index   INTEGER NOT NULL,
    hash       TEXT NOT NULL,
    tx_type    TEXT NOT NULL,             -- 'UNDECODED' if decoding failed
    result     TEXT NOT NULL,
    account    TEXT,
    fee_drops  INTEGER,
    close_time INTEGER NOT NULL,          -- Unix seconds, copied from the ledger
    tx_json    TEXT,                      -- only with --store-json
    meta_json  TEXT,                      -- only with --store-json
    PRIMARY KEY (ledger_seq, tx_index)
);
CREATE INDEX IF NOT EXISTS txs_hash ON txs (hash);
CREATE INDEX IF NOT EXISTS txs_account ON txs (account);
CREATE INDEX IF NOT EXISTS txs_type_time ON txs (tx_type, close_time);
CREATE TABLE IF NOT EXISTS decode_errors (
    ledger_seq INTEGER NOT NULL,
    tx_index   INTEGER NOT NULL,
    hash       TEXT NOT NULL,
    error      TEXT NOT NULL,
    PRIMARY KEY (ledger_seq, tx_index)
);
CREATE TABLE IF NOT EXISTS hourly_by_type (
    hour         INTEGER NOT NULL,        -- Unix seconds at the start of the hour
    tx_type      TEXT NOT NULL,
    result_class TEXT NOT NULL,           -- tes | tec | other
    tx_count     INTEGER NOT NULL,
    fee_drops    INTEGER NOT NULL,
    PRIMARY KEY (hour, tx_type, result_class)
);
CREATE TABLE IF NOT EXISTS minute_by_type (
    minute       INTEGER NOT NULL,        -- Unix seconds at the start of the minute
    tx_type      TEXT NOT NULL,
    result_class TEXT NOT NULL,           -- tes | tec | other
    tx_count     INTEGER NOT NULL,
    fee_drops    INTEGER NOT NULL,
    PRIMARY KEY (minute, tx_type, result_class)
);
CREATE TABLE IF NOT EXISTS backfill_runs (
    lo         INTEGER NOT NULL,
    hi         INTEGER NOT NULL,
    source_url TEXT,
    filled_at  INTEGER NOT NULL,
    PRIMARY KEY (lo, hi)
);
CREATE TABLE IF NOT EXISTS reader (
    id         INTEGER PRIMARY KEY CHECK (id = 1),
    segment    INTEGER NOT NULL,
    offset     INTEGER NOT NULL,
    last_seq   INTEGER
);
CREATE TABLE IF NOT EXISTS settings (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL
);
";

/// What the processor stores.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Also store each transaction and its metadata as JSON.
    pub store_json: bool,
    /// Transaction types that get a row in `txs`. Empty means all. Aggregates always cover
    /// every type.
    pub types: BTreeSet<String>,
}

impl Options {
    fn keeps(&self, tx_type: &str) -> bool {
        self.types.is_empty() || self.types.contains(tx_type)
    }

    /// The type filter as stored in `settings`: sorted names, comma-separated, or `*`.
    fn types_setting(&self) -> String {
        if self.types.is_empty() {
            "*".into()
        } else {
            self.types.iter().cloned().collect::<Vec<_>>().join(",")
        }
    }
}

/// Where a ledger came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedgerSource {
    /// Read from the live ingest log.
    Light,
    /// Filled in by the backfill.
    Backfill,
}

impl LedgerSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            LedgerSource::Light => "light",
            LedgerSource::Backfill => "backfill",
        }
    }
}

/// Opens or creates the database.
pub fn open(path: &std::path::Path) -> Result<Connection> {
    let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
    init(&conn)?;
    Ok(conn)
}

fn init(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000;",
    )?;
    conn.execute_batch(SCHEMA)?;
    // Columns added after the first release. `ADD COLUMN` has no `IF NOT EXISTS`.
    let mut have = BTreeSet::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(ledgers)")?;
        let names = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for n in names {
            have.insert(n?);
        }
    }
    if !have.contains("source") {
        conn.execute_batch(
            "ALTER TABLE ledgers ADD COLUMN source TEXT NOT NULL DEFAULT 'unknown'",
        )?;
    }
    if !have.contains("minute_agg") {
        // 1 = this ledger's transactions are counted in `minute_by_type`.
        conn.execute_batch("ALTER TABLE ledgers ADD COLUMN minute_agg INTEGER NOT NULL DEFAULT 0")?;
    }
    conn.execute_batch("CREATE INDEX IF NOT EXISTS ledgers_close_time ON ledgers (close_time)")?;
    Ok(())
}

/// Records the type filter in use. Returns the previous filter if this run uses a different
/// one, so the caller can warn that `txs` will have different types before and after this
/// point.
pub fn record_types(conn: &Connection, opts: &Options) -> Result<Option<String>> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES ('store_json', ?1)
         ON CONFLICT (key) DO UPDATE SET value = ?1",
        params![opts.store_json.to_string()],
    )?;
    let now = opts.types_setting();
    let before: Option<String> = conn
        .query_row("SELECT value FROM settings WHERE key = 'types'", [], |r| {
            r.get(0)
        })
        .optional()?;
    conn.execute(
        "INSERT INTO settings (key, value) VALUES ('types', ?1)
         ON CONFLICT (key) DO UPDATE SET value = ?1",
        params![now],
    )?;
    Ok(before.filter(|b| *b != now))
}

/// The options the processor last ran with, so the backfill stores the same things.
pub fn load_options(conn: &Connection) -> Result<Options> {
    let get = |key: &str| -> Result<Option<String>> {
        Ok(conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?)
    };
    let types = match get("types")?.as_deref() {
        None | Some("*") => BTreeSet::new(),
        Some(list) => list.split(',').map(str::to_owned).collect(),
    };
    Ok(Options {
        store_json: get("store_json")?.as_deref() == Some("true"),
        types,
    })
}

/// Saved reader position, or the start of the log.
pub fn load_position(conn: &Connection) -> Result<(Position, Option<u32>)> {
    let row = conn
        .query_row(
            "SELECT segment, offset, last_seq FROM reader WHERE id = 1",
            [],
            |r| Ok((r.get::<_, u32>(0)?, r.get::<_, u64>(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(match row {
        Some((segment, offset, last)) => (Position { segment, offset }, last),
        None => (Position::default(), None),
    })
}

/// Counts from one [`apply`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    pub ledgers: u64,
    pub gaps: u64,
    /// Transactions seen, including ones the type filter left out of `txs`.
    pub txs: u64,
    /// Transactions written to `txs`.
    pub txs_stored: u64,
    pub decode_errors: u64,
}

impl std::ops::AddAssign for Applied {
    fn add_assign(&mut self, o: Self) {
        self.ledgers += o.ledgers;
        self.gaps += o.gaps;
        self.txs += o.txs;
        self.txs_stored += o.txs_stored;
        self.decode_errors += o.decode_errors;
    }
}

/// Writes one record and the position after it. Must run inside `tx`.
pub fn apply(
    tx: &Transaction<'_>,
    record: &Record,
    after: Position,
    opts: &Options,
) -> Result<Applied> {
    let applied = apply_record(tx, record, opts, LedgerSource::Light)?;
    tx.execute(
        "INSERT INTO reader (id, segment, offset, last_seq) VALUES (1, ?1, ?2, ?3)
         ON CONFLICT (id) DO UPDATE SET segment = ?1, offset = ?2, last_seq = ?3",
        params![after.segment, after.offset, record.seq()],
    )?;
    Ok(applied)
}

/// Writes one record without touching the reader position. Used by the backfill, which
/// applies ledgers from outside the log.
pub fn apply_record(
    tx: &Transaction<'_>,
    record: &Record,
    opts: &Options,
    source: LedgerSource,
) -> Result<Applied> {
    let mut applied = Applied::default();
    match record {
        Record::Ledger(l) => apply_ledger(tx, l, opts, source, &mut applied)?,
        Record::Gap(g) => apply_gap(tx, g, &mut applied)?,
    }
    Ok(applied)
}

fn apply_gap(tx: &Transaction<'_>, g: &GapRecord, applied: &mut Applied) -> Result<()> {
    // When rebuilding a database, a backfilled ledger can be applied before the log's gap
    // record for it. The ledger wins.
    let inserted = tx.execute(
        "INSERT OR REPLACE INTO gaps (seq, reason)
         SELECT ?1, ?2 WHERE NOT EXISTS (SELECT 1 FROM ledgers WHERE seq = ?1)",
        params![g.seq, g.reason],
    )?;
    applied.gaps += inserted as u64;
    Ok(())
}

/// Gaps as inclusive runs of consecutive ledgers, oldest first.
pub fn gap_runs(conn: &Connection) -> Result<Vec<(u32, u32)>> {
    let mut stmt = conn.prepare("SELECT seq FROM gaps ORDER BY seq")?;
    let seqs = stmt
        .query_map([], |r| r.get::<_, u32>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for seq in seqs {
        match runs.last_mut() {
            Some((_, end)) if *end + 1 == seq => *end = seq,
            _ => runs.push((seq, seq)),
        }
    }
    Ok(runs)
}

/// Hash of a ledger in the database (uppercase hex), if present.
pub fn ledger_hash(conn: &Connection, seq: u32) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT hash FROM ledgers WHERE seq = ?1",
            params![seq],
            |r| r.get(0),
        )
        .optional()?)
}

/// Unix seconds at the start of the minute containing `close_time`.
pub(crate) fn minute_start(close_time: i64) -> i64 {
    close_time - close_time.rem_euclid(60)
}

/// Adds one transaction to `minute_by_type`. The single place that decides how a decoded (or
/// undecodable) transaction is counted, shared by `apply_ledger` and the minute rebuild.
pub(crate) fn bump_minute(
    tx: &Transaction<'_>,
    minute: i64,
    outcome: &Result<DecodedTx, String>,
) -> Result<()> {
    let (tx_type, class, fee) = match outcome {
        Ok(d) => (
            d.tx_type.as_str(),
            result_class(&d.result),
            d.fee_drops.unwrap_or(0) as i64,
        ),
        Err(_) => ("UNDECODED", "other", 0),
    };
    tx.prepare_cached(
        "INSERT INTO minute_by_type (minute, tx_type, result_class, tx_count, fee_drops)
         VALUES (?1, ?2, ?3, 1, ?4)
         ON CONFLICT (minute, tx_type, result_class)
         DO UPDATE SET tx_count = tx_count + 1, fee_drops = fee_drops + ?4",
    )?
    .execute(params![minute, tx_type, class, fee])?;
    Ok(())
}

fn apply_ledger(
    tx: &Transaction<'_>,
    l: &LedgerRecord,
    opts: &Options,
    source: LedgerSource,
    applied: &mut Applied,
) -> Result<()> {
    let close_time = i64::from(l.close_time) + RIPPLE_EPOCH_OFFSET;
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO ledgers (seq, hash, tx_root, close_time, tx_count, source, minute_agg)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1)",
        params![
            l.seq,
            l.hash,
            l.tx_root,
            close_time,
            l.txs.len(),
            source.as_str()
        ],
    )?;
    if inserted == 0 {
        // Already applied. Only possible if the position was reset by hand; skip it so the
        // aggregates are not counted twice.
        warn!("ledger {} is already in the database, skipping", l.seq);
        return Ok(());
    }
    // A backfill can fill a ledger that was a gap.
    tx.execute("DELETE FROM gaps WHERE seq = ?1", params![l.seq])?;
    applied.ledgers += 1;

    let hour = close_time - close_time.rem_euclid(3600);
    let mut insert_tx = tx.prepare_cached(
        "INSERT INTO txs (ledger_seq, tx_index, hash, tx_type, result, account, fee_drops,
                          close_time, tx_json, meta_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?;
    let mut bump = tx.prepare_cached(
        "INSERT INTO hourly_by_type (hour, tx_type, result_class, tx_count, fee_drops)
         VALUES (?1, ?2, ?3, 1, ?4)
         ON CONFLICT (hour, tx_type, result_class)
         DO UPDATE SET tx_count = tx_count + 1, fee_drops = fee_drops + ?4",
    )?;
    let minute = minute_start(close_time);
    let mut insert_err = tx.prepare_cached(
        "INSERT OR REPLACE INTO decode_errors (ledger_seq, tx_index, hash, error)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    for t in &l.txs {
        applied.txs += 1;
        let outcome = decode(t);
        bump_minute(tx, minute, &outcome)?;
        match outcome {
            Ok(d) => {
                let class = result_class(&d.result);
                let fee = d.fee_drops.unwrap_or(0) as i64;
                bump.execute(params![hour, d.tx_type, class, fee])?;
                if !opts.keeps(&d.tx_type) {
                    continue;
                }
                let (tx_json, meta_json) = if opts.store_json {
                    (Some(d.tx_json.to_string()), Some(d.meta_json.to_string()))
                } else {
                    (None, None)
                };
                insert_tx.execute(params![
                    l.seq,
                    t.index,
                    t.hash,
                    d.tx_type,
                    d.result,
                    d.account,
                    d.fee_drops.map(|f| f as i64),
                    close_time,
                    tx_json,
                    meta_json
                ])?;
                applied.txs_stored += 1;
            }
            Err(e) => {
                // Always recorded, whatever the filter: the type is unknown, and the raw
                // bytes are still in the log for a later re-run.
                warn!("ledger {} tx {} ({}): {e}", l.seq, t.index, t.hash);
                insert_err.execute(params![l.seq, t.index, t.hash, e])?;
                bump.execute(params![hour, "UNDECODED", "other", 0])?;
                applied.decode_errors += 1;
                if opts.types.is_empty() {
                    insert_tx.execute(params![
                        l.seq,
                        t.index,
                        t.hash,
                        "UNDECODED",
                        "",
                        None::<String>,
                        None::<i64>,
                        close_time,
                        None::<String>,
                        None::<String>
                    ])?;
                    applied.txs_stored += 1;
                }
            }
        }
    }
    Ok(())
}

/// Deletes up to `limit` of the oldest rows in `txs` from ledgers that closed more than
/// `keep_days` before the newest. Returns how many.
pub fn prune(conn: &Connection, keep_days: u32, limit: usize) -> Result<usize> {
    let keep_from: Option<u32> = conn
        .prepare_cached(
            "SELECT seq FROM ledgers
             WHERE close_time >= (SELECT max(close_time) FROM ledgers) - ?1
             ORDER BY close_time, seq LIMIT 1",
        )?
        .query_row([i64::from(keep_days) * 86_400], |r| r.get(0))
        .optional()?;
    let Some(keep_from) = keep_from else {
        return Ok(0);
    };
    Ok(conn
        .prepare_cached(
            "DELETE FROM txs WHERE rowid IN
                (SELECT rowid FROM txs WHERE ledger_seq < ?1 ORDER BY ledger_seq LIMIT ?2)",
        )?
        .execute(params![keep_from, limit])?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_drops_only_old_transactions_a_few_at_a_time() {
        let mut conn = db();
        let at = |seq: u32, secs: u32| {
            let Record::Ledger(mut l) = ledger() else {
                unreachable!()
            };
            l.seq = seq;
            l.close_time = 800_000_000 + secs;
            Record::Ledger(l)
        };
        let day = 86_400;
        let opts = Options::default();
        run(
            &mut conn,
            &[at(10, 0), at(11, day - 1), at(12, day), at(13, 2 * day)],
            &opts,
        );
        let left = |c: &Connection| {
            let q = |seq| {
                count(
                    c,
                    &format!("SELECT count(*) FROM txs WHERE ledger_seq = {seq}"),
                )
            };
            [q(10), q(11), q(12), q(13)]
        };
        assert_eq!(prune(&conn, 2, 1000).unwrap(), 0);
        assert_eq!(prune(&conn, 1, 70).unwrap(), 70);
        assert_eq!(left(&conn), [0, 52, 61, 61]);
        assert_eq!(prune(&conn, 1, 70).unwrap(), 52);
        assert_eq!(prune(&conn, 1, 70).unwrap(), 0);
        assert_eq!(left(&conn), [0, 0, 61, 61]);
        // A backfill can still add old ones.
        run(&mut conn, &[at(5, 10)], &opts);
        assert_eq!(prune(&conn, 1, 1000).unwrap(), 61);
        // Everything else stays.
        assert_eq!(count(&conn, "SELECT count(*) FROM ledgers"), 5);
        assert_eq!(
            count(&conn, "SELECT sum(tx_count) FROM minute_by_type"),
            5 * 61
        );
        assert_eq!(prune(&db(), 1, 10).unwrap(), 0);
    }

    const FIXTURE: &str = include_str!("../tests/fixtures/ledger_108985559.json");

    fn ledger() -> Record {
        serde_json::from_str(FIXTURE).unwrap()
    }

    #[test]
    fn open_sets_busy_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let conn = open(&dir.path().join("t.db")).unwrap();
        let ms: i64 = conn
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ms, 5000);
    }

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        init(&conn).unwrap();
        conn
    }

    fn run(conn: &mut Connection, records: &[Record], opts: &Options) -> Applied {
        let tx = conn.transaction().unwrap();
        let mut total = Applied::default();
        for (i, r) in records.iter().enumerate() {
            let after = Position {
                segment: 0,
                offset: i as u64 + 1,
            };
            total += apply(&tx, r, after, opts).unwrap();
        }
        tx.commit().unwrap();
        total
    }

    fn count(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn types(list: &[&str]) -> Options {
        Options {
            types: list.iter().map(|s| s.to_string()).collect(),
            ..Options::default()
        }
    }

    #[test]
    fn stores_a_real_mainnet_ledger() {
        let mut conn = db();
        let a = run(&mut conn, &[ledger()], &Options::default());
        assert_eq!(
            a,
            Applied {
                ledgers: 1,
                gaps: 0,
                txs: 61,
                txs_stored: 61,
                decode_errors: 0
            }
        );
        assert_eq!(count(&conn, "SELECT count(*) FROM txs"), 61);
        assert_eq!(count(&conn, "SELECT sum(tx_count) FROM hourly_by_type"), 61);
        assert_eq!(
            count(&conn, "SELECT count(*) FROM txs WHERE tx_json IS NOT NULL"),
            0
        );
        assert_eq!(count(&conn, "SELECT last_seq FROM reader"), 108_985_559);
    }

    #[test]
    fn the_type_filter_limits_rows_but_not_aggregates() {
        let mut conn = db();
        let opts = Options {
            store_json: true,
            ..types(&["Payment"])
        };
        let a = run(&mut conn, &[ledger()], &opts);
        let payments = count(
            &conn,
            "SELECT sum(tx_count) FROM hourly_by_type WHERE tx_type = 'Payment'",
        );
        assert!(payments > 0 && payments < 61);
        assert_eq!(a.txs, 61);
        assert_eq!(a.txs_stored as i64, payments);
        assert_eq!(
            count(&conn, "SELECT count(*) FROM txs WHERE tx_type != 'Payment'"),
            0
        );
        assert_eq!(
            count(&conn, "SELECT count(*) FROM txs WHERE tx_json IS NULL"),
            0
        );
        assert_eq!(count(&conn, "SELECT sum(tx_count) FROM hourly_by_type"), 61);
    }

    #[test]
    fn a_ledger_applied_twice_is_not_counted_twice() {
        let mut conn = db();
        run(&mut conn, &[ledger()], &Options::default());
        let again = run(&mut conn, &[ledger()], &Options::default());
        assert_eq!(again.ledgers, 0);
        assert_eq!(count(&conn, "SELECT sum(tx_count) FROM hourly_by_type"), 61);
    }

    #[test]
    fn a_ledger_fills_its_gap() {
        let mut conn = db();
        let gap = Record::Gap(GapRecord {
            seq: 108_985_559,
            reason: "lgrNotFound".into(),
        });
        run(&mut conn, &[gap], &Options::default());
        assert_eq!(count(&conn, "SELECT count(*) FROM gaps"), 1);
        run(&mut conn, &[ledger()], &Options::default());
        assert_eq!(count(&conn, "SELECT count(*) FROM gaps"), 0);
    }

    #[test]
    fn a_tampered_blob_is_a_decode_error_even_when_filtered() {
        let mut rec = ledger();
        let Record::Ledger(l) = &mut rec else {
            unreachable!()
        };
        // Same length, different bytes: the id check fails.
        let blob = &mut l.txs[0].tx_blob;
        let last = blob.pop().unwrap();
        blob.push(if last == '0' { '1' } else { '0' });

        // Without a filter the bad tx keeps its row in `txs`; with one it has no type to match.
        for (opts, undecoded_rows) in [(Options::default(), 1), (types(&["Payment"]), 0)] {
            let mut conn = db();
            let a = run(&mut conn, std::slice::from_ref(&rec), &opts);
            assert_eq!(a.decode_errors, 1);
            assert_eq!(count(&conn, "SELECT count(*) FROM decode_errors"), 1);
            assert_eq!(
                count(
                    &conn,
                    "SELECT count(*) FROM txs WHERE tx_type = 'UNDECODED'"
                ),
                undecoded_rows
            );
            assert_eq!(count(&conn, "SELECT sum(tx_count) FROM hourly_by_type"), 61);
        }
    }

    #[test]
    fn gap_runs_group_consecutive_ledgers() {
        let mut conn = db();
        let gaps: Vec<Record> = [5, 6, 7, 10, 12, 13]
            .into_iter()
            .map(|seq| {
                Record::Gap(GapRecord {
                    seq,
                    reason: "x".into(),
                })
            })
            .collect();
        run(&mut conn, &gaps, &Options::default());
        assert_eq!(gap_runs(&conn).unwrap(), vec![(5, 7), (10, 10), (12, 13)]);
    }

    #[test]
    fn a_gap_record_does_not_hide_a_ledger_already_applied() {
        let mut conn = db();
        run(&mut conn, &[ledger()], &Options::default());
        let gap = Record::Gap(GapRecord {
            seq: 108_985_559,
            reason: "lgrNotFound".into(),
        });
        let a = run(&mut conn, &[gap], &Options::default());
        assert_eq!(a.gaps, 0);
        assert_eq!(count(&conn, "SELECT count(*) FROM gaps"), 0);
    }

    #[test]
    fn options_round_trip_through_settings() {
        let conn = db();
        assert!(load_options(&conn).unwrap().types.is_empty());
        let opts = Options {
            store_json: true,
            ..types(&["Payment", "OfferCreate"])
        };
        record_types(&conn, &opts).unwrap();
        let back = load_options(&conn).unwrap();
        assert!(back.store_json);
        assert_eq!(back.types, opts.types);
    }

    #[test]
    fn a_changed_type_filter_is_reported() {
        let conn = db();
        assert_eq!(record_types(&conn, &Options::default()).unwrap(), None);
        assert_eq!(record_types(&conn, &Options::default()).unwrap(), None);
        assert_eq!(
            record_types(&conn, &types(&["Payment", "OfferCreate"])).unwrap(),
            Some("*".into())
        );
        assert_eq!(
            record_types(&conn, &types(&["OfferCreate", "Payment"])).unwrap(),
            None
        );
    }

    #[test]
    fn minute_aggregates_match_hourly_for_fixture() {
        let mut conn = db();
        run(&mut conn, &[ledger()], &Options::default());
        let sums = |t: &str| -> (i64, i64) {
            conn.query_row(
                &format!("SELECT sum(tx_count), sum(fee_drops) FROM {t}"),
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        assert_eq!(sums("minute_by_type"), sums("hourly_by_type"));
        assert_eq!(sums("minute_by_type").0, 61);
        let close_time = count(&conn, "SELECT close_time FROM ledgers");
        assert_eq!(
            count(&conn, "SELECT count(DISTINCT minute) FROM minute_by_type"),
            1
        );
        assert_eq!(
            count(&conn, "SELECT min(minute) FROM minute_by_type"),
            close_time - close_time % 60
        );
    }

    #[test]
    fn new_ledgers_record_source_and_minute_flag() {
        let row = |conn: &Connection| -> (String, i64) {
            conn.query_row(
                "SELECT source, minute_agg FROM ledgers WHERE seq = 108985559",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        let mut light = db();
        run(&mut light, &[ledger()], &Options::default());
        assert_eq!(row(&light), ("light".to_string(), 1));

        let mut backfill = db();
        let t = backfill.transaction().unwrap();
        apply_record(&t, &ledger(), &Options::default(), LedgerSource::Backfill).unwrap();
        t.commit().unwrap();
        assert_eq!(row(&backfill), ("backfill".to_string(), 1));
    }

    #[test]
    fn old_schema_rows_become_unknown() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE ledgers (
                 seq        INTEGER PRIMARY KEY,
                 hash       TEXT NOT NULL,
                 tx_root    TEXT NOT NULL,
                 close_time INTEGER NOT NULL,
                 tx_count   INTEGER NOT NULL
             );
             INSERT INTO ledgers VALUES (1, 'H', 'R', 1000, 0);",
        )
        .unwrap();
        init(&conn).unwrap();
        init(&conn).unwrap();
        let row: (String, i64) = conn
            .query_row(
                "SELECT source, minute_agg FROM ledgers WHERE seq = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(row, ("unknown".to_string(), 0));
        assert_eq!(count(&conn, "SELECT count(*) FROM minute_by_type"), 0);
        assert_eq!(count(&conn, "SELECT count(*) FROM backfill_runs"), 0);
        assert_eq!(
            count(
                &conn,
                "SELECT count(*) FROM sqlite_master WHERE name = 'ledgers_close_time'"
            ),
            1
        );
    }
}
