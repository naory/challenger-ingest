//! Fills gap runs, newest ledger first, each anchored to a ledger the light node verified.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use ingest_log::{LedgerRecord, Record};
use ingest_process::db::{self, LedgerSource, Options};
use log::{info, warn};
use rusqlite::Connection;

use crate::source::Source;
use crate::verify::{check_header, check_ledger, parse_hash};

/// What one pass over the gaps did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Pass {
    /// Ledgers verified and written.
    pub filled: u64,
    /// Gap ledgers with no verified ledger after them yet (the fetcher hasn't got past them).
    pub no_anchor: u64,
    /// Runs that failed, with the reason. Their gaps stay.
    pub failed: Vec<((u32, u32), String)>,
}

/// One pass: for each gap run, fill up to `chunk` ledgers from its newest end.
pub fn fill_pass(
    conn: &mut Connection,
    source: &mut dyn Source,
    source_url: &str,
    archive_dir: &Path,
    opts: &Options,
    chunk: u32,
) -> Result<Pass> {
    let mut pass = Pass::default();
    for (a, b) in db::gap_runs(conn)? {
        let Some(anchor) = db::ledger_hash(conn, b + 1)? else {
            pass.no_anchor += u64::from(b - a + 1);
            continue;
        };
        let lo = a.max((b + 1).saturating_sub(chunk.max(1)));
        match fetch_run(source, lo, b, &anchor) {
            Ok(records) => {
                write_archive(archive_dir, lo, b, &records)?;
                let tx = conn.transaction()?;
                for r in records {
                    db::apply_record(&tx, &Record::Ledger(r), opts, LedgerSource::Backfill)?;
                }
                tx.execute(
                    "INSERT OR REPLACE INTO backfill_runs (lo, hi, source_url, filled_at) \
                     VALUES (?1, ?2, ?3, ?4)",
                    rusqlite::params![lo, b, source_url, unix_now()],
                )?;
                tx.commit()?;
                pass.filled += u64::from(b - lo + 1);
                info!("filled {lo}..={b} (gap run {a}..={b})");
            }
            Err(e) => {
                warn!("gap run {a}..={b}: {e}");
                pass.failed.push(((a, b), e));
            }
        }
    }
    Ok(pass)
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Fetches and checks ledgers `lo..=hi`, walking back from the anchor `hi + 1`.
fn fetch_run(
    source: &mut dyn Source,
    lo: u32,
    hi: u32,
    anchor_hex: &str,
) -> Result<Vec<LedgerRecord>, String> {
    let anchor = parse_hash(anchor_hex)?;
    let next = source.ledger(hi + 1, false)?;
    let mut expected = check_header(hi + 1, &next.ledger_data, &anchor)
        .map_err(|e| format!("anchor: {e}"))?
        .parent_hash;
    let mut records = Vec::with_capacity((hi - lo + 1) as usize);
    for seq in (lo..=hi).rev() {
        let ledger = source.ledger(seq, true)?;
        let (record, parent) = check_ledger(seq, &ledger, &expected)?;
        records.push(record);
        expected = parent;
    }
    records.reverse();
    Ok(records)
}

fn archive_path(dir: &Path, lo: u32, hi: u32) -> PathBuf {
    dir.join(format!("ledgers-{lo:010}-{hi:010}.jsonl"))
}

/// Writes the records as one JSONL file, atomically (temp file, sync, rename).
fn write_archive(dir: &Path, lo: u32, hi: u32, records: &[LedgerRecord]) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = archive_path(dir, lo, hi);
    let tmp = path.with_extension("jsonl.tmp");
    let mut f = File::create(&tmp).with_context(|| format!("creating {}", tmp.display()))?;
    for r in records {
        serde_json::to_writer(&mut f, &Record::Ledger(r.clone()))?;
        f.write_all(b"\n")?;
    }
    f.sync_all()?;
    fs::rename(&tmp, &path).with_context(|| format!("renaming to {}", path.display()))?;
    Ok(())
}

/// Re-applies every archive file in `dir`, for a database rebuilt from the log. Ledgers
/// already present are skipped, so running it twice is harmless.
pub fn apply_archives(conn: &mut Connection, dir: &Path, opts: &Options) -> Result<u64> {
    let mut paths: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };
    paths.sort();
    let mut applied = 0;
    for path in paths {
        let text = fs::read_to_string(&path)?;
        let tx = conn.transaction()?;
        for line in text.lines() {
            let record: Record = serde_json::from_str(line)
                .with_context(|| format!("bad record in {}", path.display()))?;
            applied += db::apply_record(&tx, &record, opts, LedgerSource::Backfill)?.ledgers;
            if let Record::Ledger(l) = &record {
                tx.execute(
                    "UPDATE ledgers SET source = 'backfill' WHERE seq = ?1 AND source = 'unknown'",
                    [l.seq],
                )?;
            }
        }
        tx.commit()?;
    }
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify::SourceLedger;
    use ingest_log::GapRecord;
    use serde_json::Value;
    use std::collections::HashMap;

    const HEADERS: &str = include_str!("../tests/fixtures/headers_108985559_108985560.json");
    const LEDGER: &str = include_str!("../../ingest-process/tests/fixtures/ledger_108985559.json");
    const GAP: u32 = 108_985_559;
    const ANCHOR: u32 = 108_985_560;

    struct FakeSource {
        ledgers: HashMap<u32, SourceLedger>,
        calls: Vec<(u32, bool)>,
    }

    impl Source for FakeSource {
        fn ledger(&mut self, seq: u32, with_txs: bool) -> Result<SourceLedger, String> {
            self.calls.push((seq, with_txs));
            self.ledgers
                .get(&seq)
                .cloned()
                .ok_or_else(|| "lgrNotFound: ledger not found".into())
        }
    }

    fn headers() -> Value {
        serde_json::from_str(HEADERS).unwrap()
    }

    fn source() -> FakeSource {
        let h = headers();
        let Record::Ledger(l) = serde_json::from_str(LEDGER).unwrap() else {
            unreachable!()
        };
        let mut ledgers = HashMap::new();
        ledgers.insert(
            GAP,
            SourceLedger {
                ledger_data: h["108985559"]["ledger_data"].as_str().unwrap().into(),
                txs: l
                    .txs
                    .into_iter()
                    .map(|t| (t.tx_blob, t.meta_blob))
                    .collect(),
            },
        );
        ledgers.insert(
            ANCHOR,
            SourceLedger {
                ledger_data: h["108985560"]["ledger_data"].as_str().unwrap().into(),
                txs: vec![],
            },
        );
        FakeSource {
            ledgers,
            calls: vec![],
        }
    }

    /// A database where the light node verified ANCHOR and logged GAP as a gap.
    fn db_with_gap(anchor_hash: &str) -> Connection {
        let mut conn = db::open(Path::new(":memory:")).unwrap();
        let tx = conn.transaction().unwrap();
        let opts = Options::default();
        db::apply_record(
            &tx,
            &Record::Gap(GapRecord {
                seq: GAP,
                reason: "lgrNotFound".into(),
            }),
            &opts,
            LedgerSource::Backfill,
        )
        .unwrap();
        db::apply_record(
            &tx,
            &Record::Ledger(LedgerRecord {
                seq: ANCHOR,
                hash: anchor_hash.into(),
                tx_root: "00".repeat(32),
                close_time: 0,
                txs: vec![],
            }),
            &opts,
            LedgerSource::Light,
        )
        .unwrap();
        tx.commit().unwrap();
        conn
    }

    const URL: &str = "https://example.test";

    fn count(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn fills_a_gap_anchored_to_the_next_verified_ledger() {
        let anchor = headers()["108985560"]["ledger_hash"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut conn = db_with_gap(&anchor);
        let dir = tempfile::tempdir().unwrap();
        let mut src = source();
        let pass = fill_pass(
            &mut conn,
            &mut src,
            URL,
            dir.path(),
            &Options::default(),
            100,
        )
        .unwrap();
        assert_eq!(pass.filled, 1);
        assert!(pass.failed.is_empty());
        assert_eq!(src.calls, vec![(ANCHOR, false), (GAP, true)]);
        assert_eq!(count(&conn, "SELECT count(*) FROM gaps"), 0);
        assert_eq!(
            count(
                &conn,
                &format!("SELECT count(*) FROM txs WHERE ledger_seq = {GAP}")
            ),
            61
        );
        assert!(archive_path(dir.path(), GAP, GAP).exists());
        let src_col: String = conn
            .query_row("SELECT source FROM ledgers WHERE seq = ?1", [GAP], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(src_col, "backfill");
        let run: (u32, u32, String) = conn
            .query_row("SELECT lo, hi, source_url FROM backfill_runs", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(run, (GAP, GAP, URL.to_owned()));

        // Rebuild: a fresh database with the same gap, filled from the archive alone.
        let mut fresh = db_with_gap(&anchor);
        assert_eq!(
            apply_archives(&mut fresh, dir.path(), &Options::default()).unwrap(),
            1
        );
        assert_eq!(count(&fresh, "SELECT count(*) FROM gaps"), 0);
        assert_eq!(
            apply_archives(&mut fresh, dir.path(), &Options::default()).unwrap(),
            0
        );
    }

    #[test]
    fn archives_mark_unknown_rows_as_backfill() {
        let mut conn = db::open(Path::new(":memory:")).unwrap();
        for (seq, source) in [(GAP, "unknown"), (ANCHOR, "light")] {
            conn.execute(
                "INSERT INTO ledgers (seq, hash, tx_root, close_time, tx_count, source) \
                 VALUES (?1, 'AA', 'BB', 0, 0, ?2)",
                rusqlite::params![seq, source],
            )
            .unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        let rec = |seq| LedgerRecord {
            seq,
            hash: "AA".into(),
            tx_root: "BB".into(),
            close_time: 0,
            txs: vec![],
        };
        write_archive(dir.path(), GAP, ANCHOR, &[rec(GAP), rec(ANCHOR)]).unwrap();
        apply_archives(&mut conn, dir.path(), &Options::default()).unwrap();
        let get = |seq| -> String {
            conn.query_row("SELECT source FROM ledgers WHERE seq = ?1", [seq], |r| {
                r.get(0)
            })
            .unwrap()
        };
        assert_eq!(get(GAP), "backfill");
        assert_eq!(get(ANCHOR), "light");
        assert_eq!(count(&conn, "SELECT count(*) FROM backfill_runs"), 0);
    }

    #[test]
    fn refuses_data_that_does_not_chain_to_the_verified_anchor() {
        // The light node verified a different hash for ANCHOR than the server's header has.
        let mut conn = db_with_gap(&"AB".repeat(32));
        let dir = tempfile::tempdir().unwrap();
        let pass = fill_pass(
            &mut conn,
            &mut source(),
            URL,
            dir.path(),
            &Options::default(),
            100,
        )
        .unwrap();
        assert_eq!(pass.filled, 0);
        assert_eq!(pass.failed.len(), 1);
        assert!(pass.failed[0].1.contains("anchor"), "{:?}", pass.failed);
        assert_eq!(count(&conn, "SELECT count(*) FROM gaps"), 1);
        assert!(!archive_path(dir.path(), GAP, GAP).exists());
    }

    #[test]
    fn waits_for_an_anchor() {
        let anchor = headers()["108985560"]["ledger_hash"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut conn = db_with_gap(&anchor);
        conn.execute("DELETE FROM ledgers", []).unwrap();
        let mut src = source();
        let pass = fill_pass(
            &mut conn,
            &mut src,
            URL,
            Path::new("/nonexistent"),
            &Options::default(),
            100,
        )
        .unwrap();
        assert_eq!(pass.no_anchor, 1);
        assert!(src.calls.is_empty());
    }
}
