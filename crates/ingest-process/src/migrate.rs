//! One-shot upgrades for a database made before `ledgers.source` and `minute_by_type`.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use ingest_log::{list_segments, Record, Segment};
use log::{info, warn};
use rusqlite::{params, Connection};

use crate::db;
use crate::decode::decode;

/// Result of [`classify_sources`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Classified {
    pub light: u64,
    pub backfill: u64,
    pub still_unknown: u64,
}

/// Result of [`rebuild_minutes`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Rebuilt {
    pub ledgers: u64,
    pub still_missing: u64,
}

/// Files in `dir` with extension `jsonl`, sorted. A missing directory is empty.
fn jsonl_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut paths: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };
    paths.sort();
    Ok(paths)
}

/// A file of records: a log segment or a backfill archive.
enum Source {
    Segment(u32),
    Archive(PathBuf),
}

impl Source {
    fn open(&self, log_dir: &Path) -> Result<(Box<dyn BufRead>, PathBuf)> {
        Ok(match self {
            Source::Segment(start) => {
                let (segment, path) = Segment::open(log_dir, *start)?;
                (Box::new(segment), path)
            }
            Source::Archive(path) => {
                let file =
                    File::open(path).with_context(|| format!("opening {}", path.display()))?;
                (Box::new(BufReader::new(file)), path.clone())
            }
        })
    }
}

/// Calls `f` for each complete record in `reader`, the contents of `path`. A partial last line (a
/// log still being written) is ignored.
fn for_each_record(
    mut reader: impl BufRead,
    path: &Path,
    mut f: impl FnMut(Record) -> Result<()>,
) -> Result<()> {
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        if !line.ends_with('\n') {
            return Ok(());
        }
        let record = serde_json::from_str(&line)
            .with_context(|| format!("bad record in {}", path.display()))?;
        f(record)?;
    }
}

/// Marks `unknown` ledgers by where they came from: a ledger record in the log is `light`; a
/// gap record in the log for a ledger now in the database means a backfill filled it.
/// Ledgers with any other source are left alone.
pub fn classify_sources(conn: &mut Connection, log_dir: &Path) -> Result<Classified> {
    let mut out = Classified::default();
    for start in list_segments(log_dir)? {
        let (reader, path) = Source::Segment(start).open(log_dir)?;
        let tx = conn.transaction()?;
        for_each_record(reader, &path, |record| {
            let (source, n) = match &record {
                Record::Ledger(l) => ("light", l.seq),
                Record::Gap(g) => ("backfill", g.seq),
            };
            let changed = tx.execute(
                "UPDATE ledgers SET source = ?2 WHERE seq = ?1 AND source = 'unknown'",
                params![n, source],
            )? as u64;
            match record {
                Record::Ledger(_) => out.light += changed,
                Record::Gap(_) => out.backfill += changed,
            }
            Ok(())
        })?;
        tx.commit()?;
    }
    out.still_unknown = conn.query_row(
        "SELECT count(*) FROM ledgers WHERE source = 'unknown'",
        [],
        |r| r.get::<_, i64>(0),
    )? as u64;
    info!(
        "classified {} light, {} backfill, {} still unknown",
        out.light, out.backfill, out.still_unknown
    );
    Ok(out)
}

/// Counts the transactions of every ledger with `minute_agg = 0` into `minute_by_type`, using
/// the log and the backfill archives as the source. A record only counts if its hash equals
/// the database row's.
pub fn rebuild_minutes(
    conn: &mut Connection,
    log_dir: &Path,
    backfill_dir: &Path,
) -> Result<Rebuilt> {
    // seq -> (hash, close_time) of ledgers still to count.
    let mut todo: HashMap<u32, (String, i64)> = HashMap::new();
    {
        let mut stmt =
            conn.prepare("SELECT seq, hash, close_time FROM ledgers WHERE minute_agg = 0")?;
        for row in stmt.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))? {
            let (seq, v) = row?;
            todo.insert(seq, v);
        }
    }
    let segments = list_segments(log_dir)?.into_iter().map(Source::Segment);
    let archives = jsonl_files(backfill_dir)?.into_iter().map(Source::Archive);

    let mut rebuilt = 0u64;
    for source in segments.chain(archives) {
        if todo.is_empty() {
            break;
        }
        let (reader, path) = source.open(log_dir)?;
        let tx = conn.transaction()?;
        for_each_record(reader, &path, |record| {
            let Record::Ledger(l) = record else {
                return Ok(());
            };
            let Some((hash, close_time)) = todo.get(&l.seq) else {
                return Ok(());
            };
            if !hash.eq_ignore_ascii_case(&l.hash) {
                warn!(
                    "ledger {}: hash {} in {} differs from the database's {hash}, skipping",
                    l.seq,
                    l.hash,
                    path.display()
                );
                return Ok(());
            }
            let minute = db::minute_start(*close_time);
            for t in &l.txs {
                db::bump_minute(&tx, minute, &decode(t))?;
            }
            tx.execute("UPDATE ledgers SET minute_agg = 1 WHERE seq = ?1", [l.seq])?;
            todo.remove(&l.seq);
            rebuilt += 1;
            Ok(())
        })?;
        tx.commit()?;
    }
    let out = Rebuilt {
        ledgers: rebuilt,
        still_missing: todo.len() as u64,
    };
    info!(
        "rebuilt minute aggregates for {} ledgers, {} not found in the log or archive",
        out.ledgers, out.still_missing
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{self, RIPPLE_EPOCH_OFFSET};
    use ingest_log::{GapRecord, LogWriter, Record};

    const FIXTURE: &str = include_str!("../tests/fixtures/ledger_108985559.json");
    const TXS: i64 = 61;

    fn ledger(seq: u32) -> Record {
        let Record::Ledger(mut l) = serde_json::from_str::<Record>(FIXTURE).unwrap() else {
            unreachable!()
        };
        l.seq = seq;
        l.hash = format!("{seq:064X}");
        Record::Ledger(l)
    }

    struct Env {
        log: tempfile::TempDir,
        archive: tempfile::TempDir,
        conn: Connection,
    }

    /// Log: ledger 10, gap 11, ledger 12. Archive: ledger 11. Database: 10..=13, unknown.
    fn env() -> Env {
        let log = tempfile::tempdir().unwrap();
        let archive = tempfile::tempdir().unwrap();
        let mut w = LogWriter::open(log.path()).unwrap();
        w.append(&ledger(10)).unwrap();
        w.append(&Record::Gap(GapRecord {
            seq: 11,
            reason: "lgrNotFound".into(),
        }))
        .unwrap();
        w.append(&ledger(12)).unwrap();
        let line = serde_json::to_string(&ledger(11)).unwrap();
        std::fs::write(
            archive.path().join("ledgers-0000000011-0000000011.jsonl"),
            format!("{line}\n"),
        )
        .unwrap();

        let conn = db::open(&log.path().join("t.sqlite")).unwrap();
        let Record::Ledger(l) = ledger(10) else {
            unreachable!()
        };
        let close = i64::from(l.close_time) + RIPPLE_EPOCH_OFFSET;
        for seq in 10..=13u32 {
            conn.execute(
                "INSERT INTO ledgers (seq, hash, tx_root, close_time, tx_count, source, minute_agg)
                 VALUES (?1, ?2, 'R', ?3, ?4, 'unknown', 0)",
                rusqlite::params![seq, format!("{seq:064X}"), close, TXS],
            )
            .unwrap();
        }
        Env { log, archive, conn }
    }

    fn count(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn source(conn: &Connection, seq: u32) -> String {
        conn.query_row("SELECT source FROM ledgers WHERE seq = ?1", [seq], |r| {
            r.get(0)
        })
        .unwrap()
    }

    #[test]
    fn classify_marks_log_ledgers_light_and_gaps_backfill() {
        let mut e = env();
        e.conn
            .execute(
                "INSERT INTO ledgers (seq, hash, tx_root, close_time, tx_count, source)
                 VALUES (5, 'H', 'R', 0, 0, 'light')",
                [],
            )
            .unwrap();
        let r = classify_sources(&mut e.conn, e.log.path()).unwrap();
        assert_eq!(
            r,
            Classified {
                light: 2,
                backfill: 1,
                still_unknown: 1
            }
        );
        assert_eq!(source(&e.conn, 10), "light");
        assert_eq!(source(&e.conn, 11), "backfill");
        assert_eq!(source(&e.conn, 12), "light");
        assert_eq!(source(&e.conn, 13), "unknown");
        assert_eq!(source(&e.conn, 5), "light");
    }

    #[test]
    fn rebuild_counts_each_ledger_once() {
        let mut e = env();
        let r = rebuild_minutes(&mut e.conn, e.log.path(), e.archive.path()).unwrap();
        assert_eq!(
            r,
            Rebuilt {
                ledgers: 3,
                still_missing: 1
            }
        );
        let sum = |c: &Connection| count(c, "SELECT sum(tx_count) FROM minute_by_type");
        assert_eq!(sum(&e.conn), 3 * TXS);
        assert_eq!(
            count(&e.conn, "SELECT count(*) FROM ledgers WHERE minute_agg = 1"),
            3
        );
        let again = rebuild_minutes(&mut e.conn, e.log.path(), e.archive.path()).unwrap();
        assert_eq!(
            again,
            Rebuilt {
                ledgers: 0,
                still_missing: 1
            }
        );
        assert_eq!(sum(&e.conn), 3 * TXS);
    }

    #[test]
    fn compressed_segments_are_read_too() {
        let mut e = env();
        let mut w = LogWriter::open(e.log.path()).unwrap();
        w.append(&ledger(ingest_log::SEGMENT_LEDGERS)).unwrap();
        let c = ingest_log::compress_finished(e.log.path(), &ingest_log::Stop::new()).unwrap();
        assert_eq!(c.segments, 1);
        let r = rebuild_minutes(&mut e.conn, e.log.path(), e.archive.path()).unwrap();
        assert_eq!(r.ledgers, 3);
        let c = classify_sources(&mut e.conn, e.log.path()).unwrap();
        assert_eq!((c.light, c.backfill), (2, 1));
    }

    #[test]
    fn rebuild_skips_hash_mismatch() {
        let mut e = env();
        e.conn
            .execute("UPDATE ledgers SET hash = 'OTHER' WHERE seq = 12", [])
            .unwrap();
        let r = rebuild_minutes(&mut e.conn, e.log.path(), e.archive.path()).unwrap();
        assert_eq!(
            r,
            Rebuilt {
                ledgers: 2,
                still_missing: 2
            }
        );
        assert_eq!(
            count(&e.conn, "SELECT minute_agg FROM ledgers WHERE seq = 12"),
            0
        );
        assert_eq!(
            count(&e.conn, "SELECT sum(tx_count) FROM minute_by_type"),
            2 * TXS
        );
    }
}
