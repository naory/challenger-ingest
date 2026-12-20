//! The batch stage: reads the ingest log and writes `batch.sqlite`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use ingest_log::{LogReader, Stop};
use log::{info, warn};

use crate::db;

/// Arguments for the batch stage.
#[derive(clap::Args, Debug, Clone)]
pub struct Args {
    /// Log directory written by ingest-fetch.
    #[arg(long, default_value = "data/log")]
    pub log_dir: PathBuf,
    /// Batch SQLite database.
    #[arg(long, default_value = "data/batch.sqlite")]
    pub db: PathBuf,
    /// Keep running and process new ledgers as they are logged.
    #[arg(long)]
    pub follow: bool,
    /// Records per database transaction while catching up.
    #[arg(long, default_value_t = 200)]
    pub batch: usize,
    /// Delete rows of `batch_inner` this many days older than the newest ledger (default: keep
    /// them).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub keep_days: Option<u32>,
}

/// How a [`run`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunOutcome {
    /// The last ledger committed (`None`: the database is empty).
    pub last: Option<u32>,
    /// The log was read to its end: nothing in it was left unprocessed.
    pub at_end: bool,
}

/// Processes the log into `batch.sqlite`. `stop` is checked after each committed batch (and,
/// while draining, after each record), and the reader position always commits with its
/// batch. Without follow, or with `drain` `None`, `run` returns after the batch in which stop
/// is first seen. In follow mode with `drain` `Some(limit)` it keeps reading until the log is
/// empty, but for at most `limit` after it first sees stop: past the limit it commits what it
/// applied and returns mid-batch.
pub fn run(args: &Args, stop: &Stop, drain: Option<Duration>) -> Result<RunOutcome> {
    if let Some(parent) = args.db.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut conn = db::open(&args.db)?;
    let (pos, mut last) = db::load_position(&conn)?;
    match last {
        Some(seq) => info!("resuming after ledger {seq}"),
        None => info!("starting from the beginning of {}", args.log_dir.display()),
    }
    let mut reader = LogReader::new(&args.log_dir, pos);
    let mut total = db::Applied::default();
    let mut last_report = Instant::now();
    // When stop was first seen while draining.
    let mut draining_since: Option<Instant> = None;
    let drain = drain.filter(|_| args.follow);
    // Stop was seen while draining and the drain limit has run out.
    let mut drain_over = |stop: &Stop| match drain {
        Some(limit) if stop.is_set() => {
            let since = *draining_since.get_or_insert_with(Instant::now);
            let over = since.elapsed() >= limit;
            if over {
                warn!("stopping before the end of the log: drain limit {limit:?} reached");
            }
            over
        }
        _ => false,
    };
    let at_end = loop {
        // Taken before reading: ledgers may be logged between the read and a stop seen after it.
        let stopping = stop.is_set();
        let tx = conn.transaction()?;
        let mut n = 0;
        let mut over = false;
        while n < args.batch.max(1) {
            let Some((record, after)) = reader.next_record()? else {
                break;
            };
            total += db::apply(&tx, &record, after)?;
            last = Some(record.seq());
            n += 1;
            // Checked per record, so a big batch cannot outlast the drain limit.
            if drain_over(stop) {
                over = true;
                break;
            }
        }
        tx.commit()?;

        if over {
            break false;
        }
        let more = match args.keep_days {
            Some(days) => ingest_process::prune_steps(n >= args.batch.max(1), stop, || {
                db::prune(&mut conn, days)
            })?,
            None => false,
        };
        if n == 0 {
            if stopping || (!args.follow && !more) {
                break true;
            }
            if args.follow {
                stop.sleep(Duration::from_millis(500));
            }
        } else if stop.is_set() && (drain.is_none() || drain_over(stop)) {
            break false;
        }
        if last_report.elapsed() >= Duration::from_secs(60) {
            report(&total);
            last_report = Instant::now();
        }
    };
    report(&total);
    Ok(RunOutcome { last, at_end })
}

fn report(t: &db::Applied) {
    info!(
        "batch: {} ledgers, {} batches ({} applied), {} decode errors",
        t.ledgers, t.batches, t.applied, t.decode_errors
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ingest_log::{GapRecord, LogWriter, Record};
    use rusqlite::Connection;
    use std::path::Path;

    fn fixture() -> Vec<Record> {
        include_str!("../tests/fixtures/ledgers-109005196-7.jsonl")
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn write_log(dir: &Path, records: &[Record]) {
        let mut w = LogWriter::open(dir).unwrap();
        for r in records {
            w.append(r).unwrap();
        }
    }

    fn args(dir: &Path, follow: bool) -> Args {
        Args {
            log_dir: dir.join("log"),
            db: dir.join("batch.sqlite"),
            follow,
            batch: 200,
            keep_days: None,
        }
    }

    #[test]
    fn keep_days_drops_the_contents_of_old_batches_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut records = fixture();
        // The second ledger closes two days after the first.
        let Record::Ledger(l) = &mut records[1] else {
            unreachable!()
        };
        l.close_time += 2 * 86_400;
        write_log(&dir.path().join("log"), &records);
        let mut a = args(dir.path(), false);
        run(&a, &Stop::new(), None).unwrap();
        let inner = |op: &str| {
            count(
                dir.path(),
                &format!(
                    "SELECT count(*) FROM batch_inner JOIN batches ON hash = batch_hash
                     WHERE ledger_seq {op} 109005196"
                ),
            )
        };
        let (old, new) = (inner("="), inner(">"));
        assert!(old > 0 && new > 0);
        let batches = count(dir.path(), "SELECT count(*) FROM batches");

        a.keep_days = Some(3);
        run(&a, &Stop::new(), None).unwrap();
        assert_eq!((inner("="), inner(">")), (old, new));
        a.keep_days = Some(1);
        run(&a, &Stop::new(), None).unwrap();
        assert_eq!((inner("="), inner(">")), (0, new));
        assert_eq!(count(dir.path(), "SELECT count(*) FROM batches"), batches);
        // The next run goes on from there.
        run(&a, &Stop::new(), None).unwrap();
        assert_eq!(inner(">"), new);
    }

    fn count(dir: &Path, sql: &str) -> i64 {
        Connection::open(dir.join("batch.sqlite"))
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    fn batch_txs(records: &[Record]) -> i64 {
        records
            .iter()
            .map(|r| match r {
                Record::Ledger(l) => crate::extract(l).batches.len() as i64,
                _ => 0,
            })
            .sum()
    }

    #[test]
    fn processes_fixture_and_resumes() {
        let dir = tempfile::tempdir().unwrap();
        let records = fixture();
        write_log(&dir.path().join("log"), &records);
        let a = args(dir.path(), false);
        let out = run(&a, &Stop::new(), None).unwrap();
        assert!(out.at_end);
        let want = batch_txs(&records);
        assert!(want > 0);
        assert_eq!(count(dir.path(), "SELECT count(*) FROM ledgers"), 2);
        assert_eq!(count(dir.path(), "SELECT count(*) FROM batches"), want);
        assert_eq!(
            count(dir.path(), "SELECT sum(batches) FROM batch_minute"),
            want
        );
        assert_eq!(count(dir.path(), "SELECT sum(batches) FROM ledgers"), want);
        assert!(count(dir.path(), "SELECT count(*) FROM batch_inner") > want);
        assert_eq!(out.last, Some(109005197));

        let out = run(&a, &Stop::new(), None).unwrap();
        assert_eq!(out.last, Some(109005197));
        assert_eq!(count(dir.path(), "SELECT count(*) FROM batches"), want);
        assert_eq!(
            count(dir.path(), "SELECT sum(batches) FROM batch_minute"),
            want
        );
    }

    #[test]
    fn replayed_ledger_does_not_double_count_minutes() {
        let dir = tempfile::tempdir().unwrap();
        let records = fixture();
        write_log(&dir.path().join("log"), &records);
        run(&args(dir.path(), false), &Stop::new(), None).unwrap();
        let want = batch_txs(&records);
        // Reset the reader and the ledgers rows, as if a position were lost.
        let conn = Connection::open(dir.path().join("batch.sqlite")).unwrap();
        conn.execute_batch("DELETE FROM reader; DELETE FROM ledgers;")
            .unwrap();
        drop(conn);
        run(&args(dir.path(), false), &Stop::new(), None).unwrap();
        assert_eq!(count(dir.path(), "SELECT count(*) FROM batches"), want);
        assert_eq!(
            count(dir.path(), "SELECT sum(batches) FROM batch_minute"),
            want
        );
    }

    #[test]
    fn decode_error_is_recorded_and_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let mut records = fixture();
        let Record::Ledger(l) = &mut records[0] else {
            panic!()
        };
        // Corrupt a transaction that is not a Batch, so the batch rows stay the same.
        let idx = l
            .txs
            .iter()
            .position(|t| ingest_process::decode::decode(t).is_ok_and(|d| d.tx_type != "Batch"))
            .unwrap();
        l.txs[idx].tx_blob = "FFFF".into();
        write_log(&dir.path().join("log"), &records);
        run(&args(dir.path(), false), &Stop::new(), None).unwrap();
        assert_eq!(count(dir.path(), "SELECT count(*) FROM decode_errors"), 1);
        assert_eq!(
            count(dir.path(), "SELECT count(*) FROM batches"),
            batch_txs(&fixture())
        );
    }

    #[test]
    fn gap_counts_and_no_ledger_row() {
        let dir = tempfile::tempdir().unwrap();
        let mut records = fixture();
        records.push(Record::Gap(GapRecord {
            seq: 109005198,
            reason: "test".into(),
        }));
        write_log(&dir.path().join("log"), &records);
        let out = run(&args(dir.path(), false), &Stop::new(), None).unwrap();
        assert_eq!(out.last, Some(109005198));
        assert_eq!(count(dir.path(), "SELECT count(*) FROM ledgers"), 2);
        assert_eq!(
            count(
                dir.path(),
                "SELECT CAST(value AS INTEGER) FROM settings WHERE key='gap_ledgers'"
            ),
            1
        );
    }

    #[test]
    fn stop_without_follow_returns() {
        let dir = tempfile::tempdir().unwrap();
        write_log(&dir.path().join("log"), &fixture());
        let stop = Stop::new();
        stop.request();
        let mut a = args(dir.path(), false);
        a.batch = 1;
        let out = run(&a, &stop, None).unwrap();
        assert!(!out.at_end);
        assert_eq!(out.last, Some(109005196));
        assert_eq!(count(dir.path(), "SELECT count(*) FROM ledgers"), 1);
    }

    #[test]
    fn follow_drains_until_end() {
        let dir = tempfile::tempdir().unwrap();
        write_log(&dir.path().join("log"), &fixture());
        let stop = Stop::new();
        stop.request();
        let mut a = args(dir.path(), true);
        a.batch = 1;
        let out = run(&a, &stop, Some(Duration::from_secs(10))).unwrap();
        assert!(out.at_end);
        assert_eq!(out.last, Some(109005197));
        assert_eq!(count(dir.path(), "SELECT count(*) FROM ledgers"), 2);
    }

    #[test]
    fn exceeded_drain_limit_stops_within_one_record() {
        let dir = tempfile::tempdir().unwrap();
        write_log(&dir.path().join("log"), &fixture());
        let stop = Stop::new();
        stop.request();
        // A batch big enough for the whole log: the limit must stop it inside the batch.
        let a = args(dir.path(), true);
        let out = run(&a, &stop, Some(Duration::ZERO)).unwrap();
        assert!(!out.at_end);
        assert_eq!(out.last, Some(109005196));
        assert_eq!(count(dir.path(), "SELECT count(*) FROM ledgers"), 1);
        // The position committed with the applied record: a rerun picks up the next one.
        let out = run(&args(dir.path(), false), &Stop::new(), None).unwrap();
        assert!(out.at_end);
        assert_eq!(out.last, Some(109005197));
        assert_eq!(count(dir.path(), "SELECT count(*) FROM ledgers"), 2);
    }

    #[test]
    fn rebuilds_after_delete() {
        let dir = tempfile::tempdir().unwrap();
        write_log(&dir.path().join("log"), &fixture());
        let a = args(dir.path(), false);
        run(&a, &Stop::new(), None).unwrap();
        let b = count(dir.path(), "SELECT count(*) FROM batches");
        let i = count(dir.path(), "SELECT count(*) FROM batch_inner");
        let m = count(dir.path(), "SELECT sum(fee_drops) FROM batch_minute");
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(dir.path().join(format!("batch.sqlite{ext}")));
        }
        run(&a, &Stop::new(), None).unwrap();
        assert_eq!(count(dir.path(), "SELECT count(*) FROM batches"), b);
        assert_eq!(count(dir.path(), "SELECT count(*) FROM batch_inner"), i);
        assert_eq!(
            count(dir.path(), "SELECT sum(fee_drops) FROM batch_minute"),
            m
        );
    }
}
