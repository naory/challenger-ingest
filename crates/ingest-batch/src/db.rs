//! `batch.sqlite`: schema and writes. Every record and the reader position after it are
//! committed in the same transaction, so a restart never loses or double-counts a ledger.

use std::path::Path;

use anyhow::{bail, Context, Result};
use ingest_log::{GapRecord, LedgerRecord, Position, Record};
use ingest_process::db::RIPPLE_EPOCH_OFFSET;
use log::warn;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use crate::{extract, SCHEMA_VERSION};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS batches (
    hash        TEXT PRIMARY KEY,
    ledger_seq  INTEGER NOT NULL,
    tx_index    INTEGER NOT NULL,
    close_time  INTEGER NOT NULL,         -- Unix seconds
    sender      TEXT NOT NULL,
    trader      TEXT NOT NULL,
    mode        TEXT NOT NULL,
    outcome     TEXT NOT NULL,
    n_inner     INTEGER NOT NULL,
    n_applied   INTEGER NOT NULL,
    n_accounts  INTEGER NOT NULL,
    fee_drops   INTEGER NOT NULL,
    pattern     TEXT NOT NULL,
    assets      TEXT NOT NULL             -- sorted, joined with ' / '
);
CREATE INDEX IF NOT EXISTS batches_close_time ON batches (close_time);
CREATE INDEX IF NOT EXISTS batches_trader_time ON batches (trader, close_time);
CREATE TABLE IF NOT EXISTS batch_inner (
    batch_hash  TEXT NOT NULL,
    pos         INTEGER NOT NULL,
    inner_hash  TEXT NOT NULL,
    tx_type     TEXT NOT NULL,
    account     TEXT NOT NULL,
    applied     INTEGER NOT NULL,
    PRIMARY KEY (batch_hash, pos)
);
CREATE TABLE IF NOT EXISTS batch_minute (
    minute        INTEGER NOT NULL,       -- Unix seconds at the start of the minute
    outcome       TEXT NOT NULL,
    mode          TEXT NOT NULL,
    n_inner       INTEGER NOT NULL,
    multi_account INTEGER NOT NULL,
    batches       INTEGER NOT NULL,
    fee_drops     INTEGER NOT NULL,
    PRIMARY KEY (minute, outcome, mode, n_inner, multi_account)
);
CREATE TABLE IF NOT EXISTS ledgers (
    seq        INTEGER PRIMARY KEY,
    close_time INTEGER NOT NULL,          -- Unix seconds
    batches    INTEGER NOT NULL
);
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

/// Opens or creates the database. Fails if it was written with another schema version.
pub fn open(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000;",
    )?;
    conn.execute_batch(SCHEMA)?;
    let have: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = 'schema_version'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    match have {
        None => {
            conn.execute(
                "INSERT INTO settings (key, value) VALUES ('schema_version', ?1)",
                params![SCHEMA_VERSION.to_string()],
            )?;
        }
        Some(v) if v == SCHEMA_VERSION.to_string() => {}
        Some(v) => bail!(
            "{} has schema version {v}, this build needs {SCHEMA_VERSION}: delete the file and \
             the batch stage will rebuild it from the log",
            path.display()
        ),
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

/// Counts from one [`apply`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    pub ledgers: u64,
    pub batches: u64,
    /// Batches with outcome `all` or `partial`.
    pub applied: u64,
    pub decode_errors: u64,
}

impl std::ops::AddAssign for Applied {
    fn add_assign(&mut self, o: Self) {
        self.ledgers += o.ledgers;
        self.batches += o.batches;
        self.applied += o.applied;
        self.decode_errors += o.decode_errors;
    }
}

/// Seconds of batches whose contents [`prune`] deletes at a time.
const PRUNE_SECS: i64 = 600;

/// Deletes the next of the `batch_inner` rows of batches more than `keep_days` older than the
/// newest ledger. `settings` holds how far it got. Returns whether more are left.
pub fn prune(conn: &mut Connection, keep_days: u32) -> Result<bool> {
    let end = |order: &str| {
        conn.prepare_cached(&format!(
            "SELECT close_time FROM ledgers ORDER BY seq {order} LIMIT 1"
        ))?
        .query_row([], |r| r.get::<_, i64>(0))
        .optional()
    };
    let (Some(first), Some(newest)) = (end("ASC")?, end("DESC")?) else {
        return Ok(false);
    };
    let from = conn
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM settings WHERE key = 'inner_pruned_to'",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(first);
    let keep_from = newest - i64::from(keep_days) * 86_400;
    let to = keep_from.min(from + PRUNE_SECS);
    if to <= from {
        return Ok(false);
    }
    let tx = conn.transaction()?;
    tx.execute(
        "DELETE FROM batch_inner WHERE batch_hash IN
            (SELECT hash FROM batches WHERE close_time >= ?1 AND close_time < ?2)",
        [from, to],
    )?;
    tx.execute(
        "INSERT INTO settings (key, value) VALUES ('inner_pruned_to', ?1)
         ON CONFLICT (key) DO UPDATE SET value = ?1",
        [to.to_string()],
    )?;
    tx.commit()?;
    Ok(to < keep_from)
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
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO ledgers (seq, close_time, batches) VALUES (?1, ?2, ?3)",
        params![l.seq, close_time, found.batches.len()],
    )?;
    if inserted == 0 {
        warn!("ledger {} is already in the database, skipping", l.seq);
        return Ok(());
    }
    applied.ledgers += 1;

    for (index, hash, error) in &found.decode_errors {
        warn!("ledger {} tx {index} ({hash}): {error}", l.seq);
        tx.execute(
            "INSERT OR REPLACE INTO decode_errors (ledger_seq, tx_index, hash, error)
             VALUES (?1, ?2, ?3, ?4)",
            params![l.seq, index, hash, error],
        )?;
        applied.decode_errors += 1;
    }

    let mut insert = tx.prepare_cached(
        "INSERT OR IGNORE INTO batches (hash, ledger_seq, tx_index, close_time, sender, trader,
                mode, outcome, n_inner, n_applied, n_accounts, fee_drops, pattern, assets)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
    )?;
    let mut insert_inner = tx.prepare_cached(
        "INSERT OR IGNORE INTO batch_inner (batch_hash, pos, inner_hash, tx_type, account, applied)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    let mut bump = tx.prepare_cached(
        "INSERT INTO batch_minute (minute, outcome, mode, n_inner, multi_account, batches, fee_drops)
         VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)
         ON CONFLICT (minute, outcome, mode, n_inner, multi_account)
         DO UPDATE SET batches = batches + 1, fee_drops = fee_drops + ?6",
    )?;
    for b in &found.batches {
        let b_time = i64::from(b.close_time) + RIPPLE_EPOCH_OFFSET;
        let new = insert.execute(params![
            b.hash,
            b.ledger_seq,
            b.tx_index,
            b_time,
            b.sender,
            b.trader,
            b.mode.as_str(),
            b.outcome.as_str(),
            b.n_inner,
            b.n_applied,
            b.n_accounts,
            b.fee_drops as i64,
            b.pattern,
            b.assets.join(" / "),
        ])?;
        if new == 0 {
            continue;
        }
        for i in &b.inner {
            insert_inner.execute(params![
                b.hash, i.pos, i.hash, i.tx_type, i.account, i.applied
            ])?;
        }
        bump.execute(params![
            b_time - b_time.rem_euclid(60),
            b.outcome.as_str(),
            b.mode.as_str(),
            b.n_inner,
            i64::from(b.n_accounts > 1),
            b.fee_drops as i64,
        ])?;
        applied.batches += 1;
        if b.outcome != extract::Outcome::None {
            applied.applied += 1;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pragma(conn: &Connection, name: &str) -> String {
        conn.query_row(&format!("PRAGMA {name}"), [], |r| r.get::<_, String>(0))
            .or_else(|_| {
                conn.query_row(&format!("PRAGMA {name}"), [], |r| {
                    Ok(r.get::<_, i64>(0)?.to_string())
                })
            })
            .unwrap()
    }

    #[test]
    fn opens_and_sets_schema_version() {
        let dir = tempfile::tempdir().unwrap();
        let conn = open(&dir.path().join("batch.sqlite")).unwrap();
        let v: String = conn
            .query_row(
                "SELECT value FROM settings WHERE key='schema_version'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v, "1");
        assert_eq!(pragma(&conn, "journal_mode"), "wal");
        assert_eq!(pragma(&conn, "busy_timeout"), "5000");
    }

    #[test]
    fn refuses_other_schema_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("batch.sqlite");
        let conn = open(&path).unwrap();
        conn.execute(
            "UPDATE settings SET value='2' WHERE key='schema_version'",
            [],
        )
        .unwrap();
        drop(conn);
        let err = open(&path).unwrap_err().to_string();
        assert!(err.contains("delete"), "{err}");
        assert!(err.contains(&path.display().to_string()), "{err}");
    }
}
