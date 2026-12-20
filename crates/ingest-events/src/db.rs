//! `events.sqlite`: schema and writes. Every record and the reader position after it are
//! committed in the same transaction, so a restart never loses or double-counts a ledger.

use std::path::Path;

use anyhow::{bail, Context, Result};
use ingest_log::{GapRecord, LedgerRecord, Position, Record};
use ingest_process::db::RIPPLE_EPOCH_OFFSET;
use log::warn;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::{detect, follow, moves, SCHEMA_VERSION};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS ledgers (
    seq        INTEGER PRIMARY KEY,
    close_time INTEGER NOT NULL           -- Unix seconds
);
CREATE INDEX IF NOT EXISTS ledgers_close_time ON ledgers (close_time);
CREATE TABLE IF NOT EXISTS events (
    id         INTEGER PRIMARY KEY,
    kind       TEXT NOT NULL,             -- withdrawal, price_drop or new_group
    seq        INTEGER NOT NULL,          -- for a new group, where its burst began
    tx_index   INTEGER NOT NULL,
    close_time INTEGER NOT NULL,          -- Unix seconds
    hash       TEXT,                      -- NULL for a new group
    account    TEXT NOT NULL,             -- for a new group, one of its accounts
    amm        TEXT,                      -- NULL for a new group
    currency   TEXT,                      -- the token side; NULL when not seen yet
    issuer     TEXT,
    detail     TEXT NOT NULL              -- JSON, by kind: see `detect`
);
CREATE INDEX IF NOT EXISTS events_close_time ON events (close_time);
CREATE INDEX IF NOT EXISTS events_amm ON events (amm, kind);
-- What an event's pool held some time later: see `follow`.
CREATE TABLE IF NOT EXISTS followups (
    event_id   INTEGER NOT NULL,
    after_secs INTEGER NOT NULL,
    due        INTEGER NOT NULL,          -- Unix seconds
    at         INTEGER,                   -- when it was looked up; NULL until then
    xrp        REAL,                      -- drops; NULL with `at` set when not known
    tokens     REAL,
    PRIMARY KEY (event_id, after_secs)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS followups_due ON followups (due) WHERE at IS NULL;
-- The last known balances of every pool of XRP and one token.
CREATE TABLE IF NOT EXISTS pools (
    amm        TEXT PRIMARY KEY,
    currency   TEXT,
    issuer     TEXT,
    xrp        REAL,                      -- drops; NULL until a transaction shows it
    tokens     REAL,
    deleted    INTEGER NOT NULL DEFAULT 0 -- 1 once its account is gone: it stays empty
) WITHOUT ROWID;
-- Recent changes to them, and every deposit.
CREATE TABLE IF NOT EXISTS pool_moves (
    amm           TEXT NOT NULL,
    seq           INTEGER NOT NULL,
    tx_index      INTEGER NOT NULL,
    close_time    INTEGER NOT NULL,
    tx_type       TEXT NOT NULL,
    account       TEXT NOT NULL,
    xrp_before    REAL,
    tokens_before REAL,
    xrp           REAL,
    tokens        REAL,
    PRIMARY KEY (amm, seq, tx_index)
) WITHOUT ROWID;
-- Failed swaps of bursts that may still grow.
CREATE TABLE IF NOT EXISTS failures (
    from_currency TEXT NOT NULL,
    from_issuer   TEXT NOT NULL,
    to_currency   TEXT NOT NULL,
    to_issuer     TEXT NOT NULL,
    seq           INTEGER NOT NULL,
    tx_index      INTEGER NOT NULL,
    close_time    INTEGER NOT NULL,
    account       TEXT NOT NULL,
    PRIMARY KEY (from_currency, from_issuer, to_currency, to_issuer, seq, tx_index)
) WITHOUT ROWID;
-- Every account that took part in a burst.
CREATE TABLE IF NOT EXISTS burst_accounts (
    account    TEXT PRIMARY KEY,
    first_seq  INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS reader (
    id         INTEGER PRIMARY KEY CHECK (id = 1),
    segment    INTEGER NOT NULL,
    offset     INTEGER NOT NULL,
    last_seq   INTEGER
);
CREATE TABLE IF NOT EXISTS decode_errors (
    ledger_seq INTEGER NOT NULL,
    tx_index   INTEGER NOT NULL,
    hash       TEXT NOT NULL,
    error      TEXT NOT NULL,
    PRIMARY KEY (ledger_seq, tx_index)
);
CREATE TABLE IF NOT EXISTS settings (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL
);
";

/// Opens or creates the database. Fails, before changing the file, if it was written with
/// another schema version.
pub fn open(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
    conn.execute_batch("PRAGMA busy_timeout = 5000;")?;
    let has_settings: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'settings')",
        [],
        |r| r.get(0),
    )?;
    let have: Option<String> = if has_settings {
        conn.query_row(
            "SELECT value FROM settings WHERE key = 'schema_version'",
            [],
            |r| r.get(0),
        )
        .optional()?
    } else {
        None
    };
    match &have {
        Some(v) if *v != SCHEMA_VERSION.to_string() => bail!(
            "{} has schema version {v}, this build needs {SCHEMA_VERSION}: delete the file and \
             the events stage will rebuild it from the log",
            path.display()
        ),
        _ => {}
    }
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
    conn.execute_batch(SCHEMA)?;
    if have.is_none() {
        conn.execute(
            "INSERT INTO settings (key, value) VALUES ('schema_version', ?1)",
            params![SCHEMA_VERSION.to_string()],
        )?;
    }
    Ok(conn)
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

/// Totals from one or more [`apply`] calls.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Applied {
    pub ledgers: u64,
    pub events: u64,
    pub decode_errors: u64,
}

impl std::ops::AddAssign for Applied {
    fn add_assign(&mut self, o: Self) {
        self.ledgers += o.ledgers;
        self.events += o.events;
        self.decode_errors += o.decode_errors;
    }
}

/// Writes one record and the reader position after it, in the caller's transaction.
pub fn apply(tx: &Transaction<'_>, record: &Record, after: Position) -> Result<Applied> {
    let mut applied = Applied::default();
    match record {
        Record::Ledger(l) => apply_ledger(tx, l, &mut applied)?,
        Record::Gap(g) => apply_gap(tx, g)?,
    }
    tx.execute(
        "INSERT INTO reader (id, segment, offset, last_seq) VALUES (1, ?1, ?2, ?3)
         ON CONFLICT (id) DO UPDATE SET segment = ?1, offset = ?2, last_seq = ?3",
        params![after.segment, after.offset, record.seq()],
    )?;
    Ok(applied)
}

fn apply_gap(tx: &Transaction<'_>, g: &GapRecord) -> Result<()> {
    detect::missed(tx)?;
    tx.execute(
        "INSERT INTO settings (key, value) VALUES ('gap_ledgers', '1')
         ON CONFLICT (key) DO UPDATE SET value = CAST(value AS INTEGER) + 1",
        [],
    )?;
    warn!("ledger {} is a gap in the log: {}", g.seq, g.reason);
    Ok(())
}

fn apply_ledger(tx: &Transaction<'_>, l: &LedgerRecord, applied: &mut Applied) -> Result<()> {
    let close_time = i64::from(l.close_time) + RIPPLE_EPOCH_OFFSET;
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO ledgers (seq, close_time) VALUES (?1, ?2)",
        params![l.seq, close_time],
    )?;
    if inserted == 0 {
        warn!("ledger {} is already in the database, skipping", l.seq);
        return Ok(());
    }
    applied.ledgers += 1;

    let (txs, errors) = ingest_route::decode_ledger(l);
    for (index, hash, error) in &errors {
        warn!("ledger {} tx {index} ({hash}): {error}", l.seq);
        tx.execute(
            "INSERT OR REPLACE INTO decode_errors (ledger_seq, tx_index, hash, error)
             VALUES (?1, ?2, ?3, ?4)",
            params![l.seq, index, hash, error],
        )?;
        applied.decode_errors += 1;
    }

    // Before anything in this ledger, and before forgetting the pools for what could not be read.
    follow::look(tx, close_time)?;
    if !errors.is_empty() {
        detect::missed(tx)?;
    }
    let swaps = ingest_route::swaps_of(&txs);
    applied.events += detect::ledger(tx, l.seq, close_time, &moves::moves_of(&txs), &swaps)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lookup_due_in_a_ledger_that_cannot_be_decoded_still_sees_the_pool_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = open(&dir.path().join("events.sqlite")).unwrap();
        conn.execute_batch(
            "INSERT INTO pools VALUES ('rPool', 'FOO', 'rFoo', 1.0, 2.0, 0);
             INSERT INTO events VALUES (1, 'price_drop', 1, 0, 0, 'H', 'rA', 'rPool', NULL, NULL, '{}');
             INSERT INTO followups (event_id, after_secs, due) VALUES (1, 3600, 3600);",
        )
        .unwrap();
        let tx = conn.transaction().unwrap();
        let ledger = Record::Ledger(LedgerRecord {
            seq: 5,
            hash: "L".into(),
            tx_root: String::new(),
            close_time: 0,
            txs: vec![ingest_log::TxRecord {
                index: 0,
                hash: "T".into(),
                tx_blob: "00".into(),
                meta_blob: "00".into(),
            }],
        });
        let applied = apply(&tx, &ledger, Position::default()).unwrap();
        assert_eq!(applied.decode_errors, 1);
        tx.commit().unwrap();
        let get = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, Option<f64>>(0));
        assert_eq!(get("SELECT xrp FROM followups").unwrap(), Some(1.0));
        assert_eq!(get("SELECT xrp FROM pools").unwrap(), None);
    }

    #[test]
    fn a_gap_forgets_what_the_pools_held() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = open(&dir.path().join("events.sqlite")).unwrap();
        conn.execute_batch("INSERT INTO pools VALUES ('rPool', 'FOO', 'rFoo', 1.0, 2.0, 0)")
            .unwrap();
        let tx = conn.transaction().unwrap();
        let gap = Record::Gap(GapRecord {
            seq: 5,
            reason: "test".into(),
        });
        apply(&tx, &gap, Position::default()).unwrap();
        tx.commit().unwrap();
        let row: (String, Option<f64>, Option<f64>) = conn
            .query_row("SELECT currency, xrp, tokens FROM pools", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(row, ("FOO".into(), None, None));
    }
}
