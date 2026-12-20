//! The route stage: reads the ingest log and writes `route.sqlite`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use ingest_log::{LogReader, Stop};
use log::{info, warn};

use crate::db;

/// Arguments for the route stage.
#[derive(clap::Args, Debug, Clone)]
pub struct Args {
    /// Log directory written by ingest-fetch.
    #[arg(long, default_value = "data/log")]
    pub log_dir: PathBuf,
    /// Route SQLite database.
    #[arg(long, default_value = "data/route.sqlite")]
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

/// Processes the log into `route.sqlite`. `stop` is checked after each committed batch (and,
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
        "route: {} ledgers, {} swaps ({} failed, {} same-ledger flips)",
        t.ledgers, t.swaps, t.failed, t.flips
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ingest_log::{GapRecord, LogWriter, Record, Stop};
    use rusqlite::Connection;
    use std::path::Path;
    use std::time::Duration;

    fn fixture() -> Vec<Record> {
        include_str!("../../ingest-batch/tests/fixtures/ledgers-109005196-7.jsonl")
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn write_log(dir: &Path, records: &[Record]) {
        let mut w = LogWriter::open(dir.join("log")).unwrap();
        for r in records {
            w.append(r).unwrap();
        }
    }

    fn args(dir: &Path, follow: bool) -> Args {
        Args {
            log_dir: dir.join("log"),
            db: dir.join("route.sqlite"),
            follow,
            batch: 200,
        }
    }

    fn get<T: rusqlite::types::FromSql>(dir: &Path, sql: &str) -> T {
        Connection::open(dir.join("route.sqlite"))
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    fn counts(dir: &Path) -> (i64, i64) {
        (
            get(dir, "SELECT count(*) FROM ledgers"),
            get(dir, "SELECT count(*) FROM swaps"),
        )
    }

    #[test]
    fn processes_fixture_and_resumes() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        write_log(p, &fixture());
        let a = args(p, false);
        let out = run(&a, &Stop::new(), None).unwrap();
        assert_eq!((out.last, out.at_end), (Some(109005197), true));
        assert_eq!(counts(p), (2, 13));
        assert_eq!(get::<i64>(p, "SELECT count(*) FROM swaps WHERE flip"), 5);
        // Close times are Unix seconds, not Ripple epoch, and the same in both tables.
        assert!(get::<i64>(p, "SELECT min(close_time) FROM ledgers") > 1_700_000_000);
        assert_eq!(
            get::<i64>(
                p,
                "SELECT count(*) FROM swaps s JOIN ledgers l USING (seq, close_time)"
            ),
            13
        );

        let out = run(&a, &Stop::new(), None).unwrap();
        assert_eq!(out.last, Some(109005197));
        assert_eq!(counts(p), (2, 13));
    }

    #[test]
    fn stores_every_field_of_a_swap() {
        let dir = tempfile::tempdir().unwrap();
        write_log(dir.path(), &fixture());
        run(&args(dir.path(), false), &Stop::new(), None).unwrap();
        let row: String = get(
            dir.path(),
            "SELECT json_array(seq, hash, length(account) > 25, to_self, from_currency,
                    from_issuer, to_currency, to_issuer, result, partial, paths, offers, pools,
                    sent, delivered, flip, fee_drops)
             FROM swaps WHERE seq = 109005196 AND tx_index = 31",
        );
        assert_eq!(
            row,
            "[109005196,\"EA64B12C2B8618FD6D34FAFA93F9EEB824D60A25C6327DEC737701B201B73E26\",\
             1,1,\"XRP\",\"\",\"53706F7469667900000000000000000000000000\",\
             \"r4cUykXVqBKgiSkdMfg1o6iGMviKR6Kika\",\"tesSUCCESS\",1,1,2,1,26589.0,\
             28455909102.411,0,0]"
        );
    }

    #[test]
    fn replayed_ledger_does_not_duplicate_rows() {
        let dir = tempfile::tempdir().unwrap();
        write_log(dir.path(), &fixture());
        run(&args(dir.path(), false), &Stop::new(), None).unwrap();
        let conn = Connection::open(dir.path().join("route.sqlite")).unwrap();
        conn.execute_batch("DELETE FROM reader;").unwrap();
        drop(conn);
        run(&args(dir.path(), false), &Stop::new(), None).unwrap();
        assert_eq!(counts(dir.path()), (2, 13));
    }

    #[test]
    fn decode_error_is_recorded_and_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let mut records = fixture();
        let Record::Ledger(l) = &mut records[0] else {
            panic!()
        };
        l.txs[0].tx_blob = "FFFF".into();
        write_log(dir.path(), &records);
        run(&args(dir.path(), false), &Stop::new(), None).unwrap();
        assert_eq!(
            get::<i64>(dir.path(), "SELECT count(*) FROM decode_errors"),
            1
        );
        assert_eq!(counts(dir.path()).0, 2);
    }

    #[test]
    fn gap_counts_and_no_ledger_row() {
        let dir = tempfile::tempdir().unwrap();
        let mut records = fixture();
        records.push(Record::Gap(GapRecord {
            seq: 109005198,
            reason: "test".into(),
        }));
        write_log(dir.path(), &records);
        let out = run(&args(dir.path(), false), &Stop::new(), None).unwrap();
        assert_eq!(out.last, Some(109005198));
        assert_eq!(counts(dir.path()).0, 2);
        assert_eq!(
            get::<i64>(
                dir.path(),
                "SELECT CAST(value AS INTEGER) FROM settings WHERE key='gap_ledgers'"
            ),
            1
        );
    }

    #[test]
    fn stop_without_follow_returns() {
        let dir = tempfile::tempdir().unwrap();
        write_log(dir.path(), &fixture());
        let stop = Stop::new();
        stop.request();
        let mut a = args(dir.path(), false);
        a.batch = 1;
        let out = run(&a, &stop, None).unwrap();
        assert_eq!((out.last, out.at_end), (Some(109005196), false));
        assert_eq!(counts(dir.path()).0, 1);
    }

    #[test]
    fn follow_drains_until_end() {
        let dir = tempfile::tempdir().unwrap();
        write_log(dir.path(), &fixture());
        let stop = Stop::new();
        stop.request();
        let mut a = args(dir.path(), true);
        a.batch = 1;
        let out = run(&a, &stop, Some(Duration::from_secs(10))).unwrap();
        assert_eq!((out.last, out.at_end), (Some(109005197), true));
        assert_eq!(counts(dir.path()).0, 2);
    }

    #[test]
    fn exceeded_drain_limit_stops_within_one_record() {
        let dir = tempfile::tempdir().unwrap();
        write_log(dir.path(), &fixture());
        let stop = Stop::new();
        stop.request();
        // A batch big enough for the whole log: the limit must stop it inside the batch.
        let out = run(&args(dir.path(), true), &stop, Some(Duration::ZERO)).unwrap();
        assert_eq!((out.last, out.at_end), (Some(109005196), false));
        // The position committed with the applied record: a rerun picks up the next one.
        let out = run(&args(dir.path(), false), &Stop::new(), None).unwrap();
        assert_eq!((out.last, out.at_end), (Some(109005197), true));
        assert_eq!(counts(dir.path()), (2, 13));
    }

    #[test]
    fn file_of_another_schema_version_is_refused_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("route.sqlite");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO settings (key, value) VALUES ('schema_version', '999');",
        )
        .unwrap();
        drop(conn);
        write_log(dir.path(), &fixture());
        let err = run(&args(dir.path(), false), &Stop::new(), None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("delete the file"), "{err}");
        assert_eq!(
            get::<i64>(
                dir.path(),
                "SELECT count(*) FROM sqlite_master WHERE type='table'"
            ),
            1
        );
    }
}
