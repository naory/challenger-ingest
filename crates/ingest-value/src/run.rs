//! The value stage: reads the ingest log and writes `value.sqlite`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use ingest_log::{LogReader, Stop};
use log::{info, warn};

use crate::db;

/// Arguments for the value stage.
#[derive(clap::Args, Debug, Clone)]
pub struct Args {
    /// Log directory written by ingest-fetch.
    #[arg(long, default_value = "data/log")]
    pub log_dir: PathBuf,
    /// Value SQLite database.
    #[arg(long, default_value = "data/value.sqlite")]
    pub db: PathBuf,
    /// Keep running and process new ledgers as they are logged.
    #[arg(long)]
    pub follow: bool,
    /// Records per database transaction while catching up.
    #[arg(long, default_value_t = 200)]
    pub batch: usize,
}

/// How a [`run`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunOutcome {
    /// The last ledger committed (`None`: the database is empty).
    pub last: Option<u32>,
    /// The log was read to its end: nothing in it was left unprocessed.
    pub at_end: bool,
}

/// Processes the log into `value.sqlite`. `stop` is checked after each committed batch (and,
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
        if n == 0 {
            if !args.follow || stop.is_set() {
                break true;
            }
            stop.sleep(Duration::from_millis(500));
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
        "value: {} ledgers, paid {} XRP + {:.2} RLUSD, traded {} XRP + {:.2} RLUSD",
        t.ledgers,
        t.paid_xrp_drops / 1_000_000,
        t.paid_rlusd,
        t.traded_xrp_drops / 1_000_000,
        t.traded_rlusd
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::{RLUSD_CURRENCIES, RLUSD_ISSUER};
    use ingest_log::{GapRecord, LogWriter, Record, Stop};
    use rusqlite::{params, Connection};
    use std::path::Path;
    use std::time::Duration;

    fn fixture() -> Vec<Record> {
        include_str!("../../ingest-batch/tests/fixtures/ledgers-109005196-7.jsonl")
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
            db: dir.join("value.sqlite"),
            follow,
            batch: 200,
        }
    }

    fn count(dir: &Path, sql: &str) -> i64 {
        Connection::open(dir.join("value.sqlite"))
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    fn fcount(dir: &Path, sql: &str) -> f64 {
        Connection::open(dir.join("value.sqlite"))
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn processes_fixture_and_resumes() {
        let dir = tempfile::tempdir().unwrap();
        write_log(&dir.path().join("log"), &fixture());
        let a = args(dir.path(), false);
        let out = run(&a, &Stop::new(), None).unwrap();
        assert!(out.at_end);
        assert_eq!(out.last, Some(109005197));
        let p = dir.path();
        assert_eq!(count(p, "SELECT count(*) FROM ledgers"), 2);
        assert_eq!(count(p, "SELECT count(*) FROM prices"), 10);
        assert_eq!(count(p, "SELECT count(*) FROM x402"), 2);
        assert_token_rows_match_ledgers(p);
        assert_eq!(
            count(p, "SELECT paid_xrp_drops FROM ledgers WHERE seq=109005196"),
            75_749_750
        );
        assert_eq!(
            count(
                p,
                "SELECT traded_xrp_drops FROM ledgers WHERE seq=109005196"
            ),
            2_772_860_885
        );
        assert!(
            (fcount(p, "SELECT traded_rlusd FROM ledgers WHERE seq=109005196") - 1.677505).abs()
                < 1e-6
        );
        assert_eq!(
            count(p, "SELECT traded_unpriced FROM ledgers WHERE seq=109005196"),
            4
        );
        assert_eq!(
            count(p, "SELECT traded_unpriced FROM ledgers WHERE seq=109005197"),
            3
        );
        assert_eq!(
            count(p, "SELECT paid_xrp_drops FROM ledgers WHERE seq=109005197"),
            221_075_104
        );
        // Close times are Unix seconds, not Ripple epoch.
        assert!(count(p, "SELECT min(close_time) FROM ledgers") > 1_700_000_000);

        let out = run(&a, &Stop::new(), None).unwrap();
        assert_eq!(out.last, Some(109005197));
        assert_eq!(count(p, "SELECT count(*) FROM ledgers"), 2);
        assert_eq!(count(p, "SELECT count(*) FROM prices"), 10);
        assert_eq!(count(p, "SELECT count(*) FROM x402"), 2);
    }

    /// Per ledger, the token rows add up to the `ledgers` row.
    fn assert_token_rows_match_ledgers(dir: &Path) {
        let conn = Connection::open(dir.join("value.sqlite")).unwrap();
        assert!(
            conn.query_row("SELECT count(*) FROM paid_tokens", [], |r| r
                .get::<_, i64>(0))
                .unwrap()
                > 0
        );
        assert!(
            conn.query_row("SELECT count(*) FROM traded_pairs", [], |r| r
                .get::<_, i64>(0))
                .unwrap()
                > 0
        );
        let mut st = conn
            .prepare(
                "SELECT seq, paid_xrp_drops, paid_rlusd, paid_unpriced, traded_xrp_drops,
                        traded_rlusd, traded_unpriced FROM ledgers",
            )
            .unwrap();
        let rows: Vec<(i64, i64, f64, i64, i64, f64, i64)> = st
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(rows.len(), 2);
        let one = |sql: &str, seq: i64| -> f64 {
            conn.query_row(sql, [seq], |r| r.get::<_, Option<f64>>(0))
                .unwrap()
                .unwrap_or(0.0)
        };
        for (seq, pxrp, prlusd, punp, txrp, trlusd, tunp) in rows {
            assert_eq!(
                one(
                    "SELECT sum(amount) FROM paid_tokens WHERE seq=?1 AND currency='XRP' AND issuer=''",
                    seq
                ),
                pxrp as f64,
                "paid xrp {seq}"
            );
            let rl: f64 = conn
                .query_row(
                    "SELECT coalesce(sum(amount),0) FROM paid_tokens
                     WHERE seq=?1 AND currency=?2 AND issuer=?3",
                    params![seq, RLUSD_CURRENCIES[0], RLUSD_ISSUER],
                    |r| r.get(0),
                )
                .unwrap();
            assert!((rl - prlusd).abs() < 1e-6, "paid rlusd {seq}");
            let unp: i64 = conn
                .query_row(
                    "SELECT coalesce(sum(payments),0) FROM paid_tokens
                     WHERE seq=?1 AND NOT (currency='XRP' AND issuer='')
                       AND NOT (currency=?2 AND issuer=?3)",
                    params![seq, RLUSD_CURRENCIES[0], RLUSD_ISSUER],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(unp, punp, "paid unpriced {seq}");
            let (dx, tu): (i64, i64) = conn
                .query_row(
                    "SELECT coalesce(sum(xrp_drops),0), coalesce(sum(unpriced),0)
                     FROM traded_pairs WHERE seq=?1",
                    [seq],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(dx, txrp, "traded xrp {seq}");
            assert_eq!(tu, tunp, "traded unpriced {seq}");
            let tr: f64 = conn
                .query_row(
                    "SELECT coalesce(sum(rlusd),0) FROM traded_pairs
                     WHERE seq=?1 AND a_currency<>'XRP' AND b_currency<>'XRP'",
                    [seq],
                    |r| r.get(0),
                )
                .unwrap();
            assert!((tr - trlusd).abs() < 1e-6, "traded rlusd {seq}");
        }
    }

    #[test]
    fn replayed_ledger_does_not_duplicate_token_rows() {
        let dir = tempfile::tempdir().unwrap();
        write_log(&dir.path().join("log"), &fixture());
        run(&args(dir.path(), false), &Stop::new(), None).unwrap();
        let q = [
            "SELECT count(*) FROM paid_tokens",
            "SELECT count(*) FROM traded_pairs",
            "SELECT count(*) FROM token_prices",
        ];
        let before: Vec<i64> = q.iter().map(|s| count(dir.path(), s)).collect();
        assert!(
            before[0] > 0 && before[1] > 0 && before[2] > 0,
            "{before:?}"
        );
        let conn = Connection::open(dir.path().join("value.sqlite")).unwrap();
        conn.execute_batch("DELETE FROM reader;").unwrap();
        drop(conn);
        run(&args(dir.path(), false), &Stop::new(), None).unwrap();
        let after: Vec<i64> = q.iter().map(|s| count(dir.path(), s)).collect();
        assert_eq!(before, after);
    }

    #[test]
    fn replayed_ledger_does_not_duplicate_rows() {
        let dir = tempfile::tempdir().unwrap();
        write_log(&dir.path().join("log"), &fixture());
        run(&args(dir.path(), false), &Stop::new(), None).unwrap();
        let conn = Connection::open(dir.path().join("value.sqlite")).unwrap();
        conn.execute_batch("DELETE FROM reader;").unwrap();
        drop(conn);
        run(&args(dir.path(), false), &Stop::new(), None).unwrap();
        assert_eq!(count(dir.path(), "SELECT count(*) FROM ledgers"), 2);
        assert_eq!(count(dir.path(), "SELECT count(*) FROM prices"), 10);
        assert_eq!(count(dir.path(), "SELECT count(*) FROM x402"), 2);
    }

    #[test]
    fn decode_error_is_recorded_and_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let mut records = fixture();
        let Record::Ledger(l) = &mut records[0] else {
            panic!()
        };
        // A transaction that carries no value, so the totals stay the same.
        let idx = l
            .txs
            .iter()
            .position(|t| {
                ingest_process::decode::decode(t)
                    .is_ok_and(|d| d.tx_type != "Payment" && d.tx_type != "OfferCreate")
            })
            .unwrap();
        l.txs[idx].tx_blob = "FFFF".into();
        write_log(&dir.path().join("log"), &records);
        run(&args(dir.path(), false), &Stop::new(), None).unwrap();
        assert_eq!(count(dir.path(), "SELECT count(*) FROM decode_errors"), 1);
        assert_eq!(count(dir.path(), "SELECT count(*) FROM ledgers"), 2);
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
        let q = [
            "SELECT count(*) FROM prices",
            "SELECT count(*) FROM x402",
            "SELECT sum(paid_xrp_drops) FROM ledgers",
            "SELECT sum(traded_xrp_drops) FROM ledgers",
        ];
        let before: Vec<i64> = q.iter().map(|s| count(dir.path(), s)).collect();
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(dir.path().join(format!("value.sqlite{ext}")));
        }
        run(&a, &Stop::new(), None).unwrap();
        let after: Vec<i64> = q.iter().map(|s| count(dir.path(), s)).collect();
        assert_eq!(before, after);
    }
}
