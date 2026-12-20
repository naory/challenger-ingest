//! `value.sqlite`: schema and writes. Every record and the reader position after it are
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
    seq             INTEGER PRIMARY KEY,
    close_time      INTEGER NOT NULL,     -- Unix seconds
    paid_xrp_drops  INTEGER NOT NULL,
    paid_rlusd      REAL NOT NULL,
    paid_unpriced   INTEGER NOT NULL,
    traded_xrp_drops INTEGER NOT NULL,
    traded_rlusd    REAL NOT NULL,
    traded_unpriced INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS ledgers_close_time ON ledgers (close_time);
CREATE TABLE IF NOT EXISTS prices (
    seq        INTEGER NOT NULL,
    close_time INTEGER NOT NULL,          -- Unix seconds
    price      REAL NOT NULL,             -- RLUSD per XRP
    xrp_drops  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS prices_close_time ON prices (close_time);
CREATE TABLE IF NOT EXISTS x402 (
    seq        INTEGER NOT NULL,
    close_time INTEGER NOT NULL,          -- Unix seconds
    hash       TEXT PRIMARY KEY,
    payer      TEXT NOT NULL,
    payee      TEXT NOT NULL,
    xrp_drops  INTEGER NOT NULL,
    rlusd      REAL NOT NULL,
    unpriced   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS x402_close_time ON x402 (close_time);
CREATE TABLE IF NOT EXISTS paid_tokens (
    seq        INTEGER NOT NULL,
    close_time INTEGER NOT NULL,          -- Unix seconds
    currency   TEXT NOT NULL,
    issuer     TEXT NOT NULL,
    payments   INTEGER NOT NULL,
    amount     REAL NOT NULL              -- drops for XRP, token units otherwise
);
CREATE INDEX IF NOT EXISTS paid_tokens_close_time ON paid_tokens (close_time);
CREATE TABLE IF NOT EXISTS traded_pairs (
    seq        INTEGER NOT NULL,
    close_time INTEGER NOT NULL,          -- Unix seconds
    a_currency TEXT NOT NULL,
    a_issuer   TEXT NOT NULL,
    b_currency TEXT NOT NULL,
    b_issuer   TEXT NOT NULL,
    fills      INTEGER NOT NULL,
    xrp_drops  INTEGER NOT NULL,
    rlusd      REAL NOT NULL,
    unpriced   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS traded_pairs_close_time ON traded_pairs (close_time);
CREATE TABLE IF NOT EXISTS token_prices (
    seq          INTEGER NOT NULL,
    close_time   INTEGER NOT NULL,        -- Unix seconds
    currency     TEXT NOT NULL,
    issuer       TEXT NOT NULL,
    xrp_per_unit REAL NOT NULL,
    xrp_drops    INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS token_prices_close_time ON token_prices (close_time);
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
             the value stage will rebuild it from the log",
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
    pub paid_xrp_drops: u64,
    pub paid_rlusd: f64,
    pub traded_xrp_drops: u64,
    pub traded_rlusd: f64,
    pub decode_errors: u64,
}

impl std::ops::AddAssign for Applied {
    fn add_assign(&mut self, o: Self) {
        self.ledgers += o.ledgers;
        self.paid_xrp_drops += o.paid_xrp_drops;
        self.paid_rlusd += o.paid_rlusd;
        self.traded_xrp_drops += o.traded_xrp_drops;
        self.traded_rlusd += o.traded_rlusd;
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
    let found = extract::extract(l);
    let v = &found.value;
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO ledgers (seq, close_time, paid_xrp_drops, paid_rlusd,
                paid_unpriced, traded_xrp_drops, traded_rlusd, traded_unpriced)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            l.seq,
            close_time,
            v.paid_xrp_drops as i64,
            v.paid_rlusd,
            v.paid_unpriced,
            v.traded_xrp_drops as i64,
            v.traded_rlusd,
            v.traded_unpriced,
        ],
    )?;
    if inserted == 0 {
        warn!("ledger {} is already in the database, skipping", l.seq);
        return Ok(());
    }
    applied.ledgers += 1;
    applied.paid_xrp_drops += v.paid_xrp_drops;
    applied.paid_rlusd += v.paid_rlusd;
    applied.traded_xrp_drops += v.traded_xrp_drops;
    applied.traded_rlusd += v.traded_rlusd;

    for (index, hash, error) in &found.decode_errors {
        warn!("ledger {} tx {index} ({hash}): {error}", l.seq);
        tx.execute(
            "INSERT OR REPLACE INTO decode_errors (ledger_seq, tx_index, hash, error)
             VALUES (?1, ?2, ?3, ?4)",
            params![l.seq, index, hash, error],
        )?;
        applied.decode_errors += 1;
    }

    let mut price = tx.prepare_cached(
        "INSERT INTO prices (seq, close_time, price, xrp_drops) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for p in &v.prices {
        price.execute(params![l.seq, close_time, p.price, p.xrp_drops as i64])?;
    }
    let mut x402 = tx.prepare_cached(
        "INSERT OR IGNORE INTO x402 (seq, close_time, hash, payer, payee, xrp_drops, rlusd, unpriced)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;
    for x in &v.x402 {
        x402.execute(params![
            l.seq,
            close_time,
            x.hash,
            x.payer,
            x.payee,
            x.xrp_drops as i64,
            x.rlusd,
            x.unpriced
        ])?;
    }
    let mut paid = tx.prepare_cached(
        "INSERT INTO paid_tokens (seq, close_time, currency, issuer, payments, amount)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    for p in &v.paid_tokens {
        paid.execute(params![
            l.seq,
            close_time,
            p.token.currency,
            p.token.issuer,
            p.payments,
            p.amount
        ])?;
    }
    let mut pair = tx.prepare_cached(
        "INSERT INTO traded_pairs (seq, close_time, a_currency, a_issuer, b_currency, b_issuer,
                fills, xrp_drops, rlusd, unpriced)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?;
    for p in &v.pairs {
        pair.execute(params![
            l.seq,
            close_time,
            p.a.currency,
            p.a.issuer,
            p.b.currency,
            p.b.issuer,
            p.fills,
            p.xrp_drops as i64,
            p.rlusd,
            p.unpriced
        ])?;
    }
    let mut tprice = tx.prepare_cached(
        "INSERT INTO token_prices (seq, close_time, currency, issuer, xrp_per_unit, xrp_drops)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    for t in &v.token_prices {
        tprice.execute(params![
            l.seq,
            close_time,
            t.token.currency,
            t.token.issuer,
            t.xrp_per_unit,
            t.xrp_drops as i64
        ])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_and_sets_schema_version() {
        let dir = tempfile::tempdir().unwrap();
        let conn = open(&dir.path().join("value.sqlite")).unwrap();
        let v: String = conn
            .query_row(
                "SELECT value FROM settings WHERE key='schema_version'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v, "2");
        let j: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(j, "wal");
    }

    #[test]
    fn v1_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("value.sqlite");
        // A schema 1 file: no token tables.
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE ledgers (seq INTEGER PRIMARY KEY, close_time INTEGER NOT NULL);
             CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO settings (key, value) VALUES ('schema_version', '1');",
        )
        .unwrap();
        drop(conn);
        let tables = || -> Vec<String> {
            let conn = Connection::open(&path).unwrap();
            let mut stmt = conn
                .prepare("SELECT name FROM sqlite_master ORDER BY name")
                .unwrap();
            let names = stmt.query_map([], |r| r.get(0)).unwrap();
            names.collect::<rusqlite::Result<_>>().unwrap()
        };
        let before = tables();
        let err = open(&path).unwrap_err().to_string();
        assert!(err.contains("delete the file"), "{err}");
        assert!(err.contains(&path.display().to_string()), "{err}");
        // Refused untouched: no schema 2 tables were added.
        assert_eq!(tables(), before);
    }
}
