//! `route.sqlite`: schema and writes. Every record and the reader position after it are
//! committed in the same transaction, so a restart never loses or double-counts a ledger.

use std::path::Path;

use anyhow::{bail, Context, Result};
use ingest_log::{GapRecord, LedgerRecord, Position, Record};
use ingest_process::db::RIPPLE_EPOCH_OFFSET;
use log::warn;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::{extract, SCHEMA_VERSION};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS ledgers (
    seq        INTEGER PRIMARY KEY,
    close_time INTEGER NOT NULL           -- Unix seconds
);
CREATE INDEX IF NOT EXISTS ledgers_close_time ON ledgers (close_time);
CREATE TABLE IF NOT EXISTS swaps (
    seq           INTEGER NOT NULL,
    tx_index      INTEGER NOT NULL,
    close_time    INTEGER NOT NULL,       -- Unix seconds
    hash          TEXT NOT NULL,
    account       TEXT NOT NULL,
    to_self       INTEGER NOT NULL,
    from_currency TEXT NOT NULL,          -- as in value.sqlite: XRP has no issuer, nor has a
                                          -- failed swap that allowed any issuer
    from_issuer   TEXT NOT NULL,
    to_currency   TEXT NOT NULL,
    to_issuer     TEXT NOT NULL,
    result        TEXT NOT NULL,
    partial       INTEGER NOT NULL,
    paths         INTEGER NOT NULL,       -- listed in the transaction, not necessarily used
    offers        INTEGER NOT NULL,       -- other accounts' offers filled
    pools         INTEGER NOT NULL,       -- AMM pools traded with
    combined      TEXT,                   -- split, multi_step or split_multi_step; NULL unless both
                                          -- were used and every pair is known
    sent          REAL,                   -- drops for XRP, token units otherwise
    delivered     REAL,                   -- same units
    fee_drops     INTEGER NOT NULL,       -- paid by the account: 0 inside a Batch or with a delegate
    flip          INTEGER NOT NULL,       -- sold tokens that arrived earlier in this ledger
    PRIMARY KEY (seq, tx_index)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS swaps_close_time ON swaps (close_time);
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
             the route stage will rebuild it from the log",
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
    pub swaps: u64,
    pub failed: u64,
    pub flips: u64,
    pub decode_errors: u64,
}

impl std::ops::AddAssign for Applied {
    fn add_assign(&mut self, o: Self) {
        self.ledgers += o.ledgers;
        self.swaps += o.swaps;
        self.failed += o.failed;
        self.flips += o.flips;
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

    let found = extract::extract(l);
    for (index, hash, error) in &found.decode_errors {
        warn!("ledger {} tx {index} ({hash}): {error}", l.seq);
        tx.execute(
            "INSERT OR REPLACE INTO decode_errors (ledger_seq, tx_index, hash, error)
             VALUES (?1, ?2, ?3, ?4)",
            params![l.seq, index, hash, error],
        )?;
        applied.decode_errors += 1;
    }

    let mut swap = tx.prepare_cached(
        "INSERT INTO swaps (seq, tx_index, close_time, hash, account, to_self, from_currency,
                from_issuer, to_currency, to_issuer, result, partial, paths, offers, pools,
                combined, sent, delivered, flip, fee_drops)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
                 ?19, ?20)",
    )?;
    for s in &found.swaps {
        swap.execute(params![
            l.seq,
            s.tx_index,
            close_time,
            s.hash,
            s.account,
            s.to_self,
            s.from.currency,
            s.from.issuer,
            s.to.currency,
            s.to.issuer,
            s.result,
            s.partial,
            s.paths,
            s.offers,
            s.pools,
            s.combined.map(extract::Combined::as_str),
            s.sent,
            s.delivered,
            s.flip,
            s.fee_drops,
        ])?;
        applied.swaps += 1;
        applied.failed += u64::from(!s.result.starts_with("tes"));
        applied.flips += u64::from(s.flip);
    }
    Ok(())
}
