//! Follow mode stops on request, with or without draining the log first.

use std::path::Path;
use std::time::{Duration, Instant};

use clap::Parser;
use ingest_log::{GapRecord, LedgerRecord, LogWriter, Record, Stop};
use ingest_process::{run, Args, Outcome, DRAIN_LIMIT};

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    args: Args,
}

fn write_log(dir: &Path, n: u32) {
    let mut w = LogWriter::open(dir).unwrap();
    for seq in 1..=n {
        let rec = if seq % 2 == 0 {
            Record::Gap(GapRecord {
                seq,
                reason: "x".into(),
            })
        } else {
            Record::Ledger(LedgerRecord {
                seq,
                hash: format!("{seq:064X}"),
                tx_root: "0".repeat(64),
                close_time: 1000 + seq,
                txs: vec![],
            })
        };
        w.append(&rec).unwrap();
    }
}

fn args(dir: &Path, extra: &[&str]) -> Args {
    let mut v = vec!["--follow"];
    v.extend(extra);
    args_once(dir, &v)
}

/// Like [`args`], without `--follow`.
fn args_once(dir: &Path, extra: &[&str]) -> Args {
    let log = dir.join("log");
    let db = dir.join("t.sqlite");
    let mut v = vec![
        "x".to_string(),
        "--log-dir".into(),
        log.display().to_string(),
        "--db".into(),
        db.display().to_string(),
    ];
    v.extend(extra.iter().map(|s| s.to_string()));
    Cli::try_parse_from(v).unwrap().args
}

fn count(dir: &Path) -> i64 {
    let conn = ingest_process::db::open(&dir.join("t.sqlite")).unwrap();
    let l: i64 = conn
        .query_row("SELECT count(*) FROM ledgers", [], |r| r.get(0))
        .unwrap();
    let g: i64 = conn
        .query_row("SELECT count(*) FROM gaps", [], |r| r.get(0))
        .unwrap();
    l + g
}

fn run_stopped(dir: &Path, drain: Option<Duration>) -> Outcome {
    let a = args(dir, &["--batch", "200"]);
    let stop = Stop::new();
    let s2 = stop.clone();
    let h = std::thread::spawn(move || run(&a, &s2, drain));
    stop.request();
    h.join().unwrap().unwrap()
}

#[test]
fn follow_drains_on_stop() {
    let dir = tempfile::tempdir().unwrap();
    write_log(&dir.path().join("log"), 300);
    let o = run_stopped(dir.path(), Some(DRAIN_LIMIT));
    assert_eq!(count(dir.path()), 300);
    assert_eq!(
        o,
        Outcome {
            last: Some(300),
            at_end: true
        }
    );
}

/// A drain that cannot finish before its deadline commits the current batch and returns, so a
/// SIGTERM during a long catch-up does not run into `run`'s 15 s shutdown limit.
#[test]
fn drain_stops_at_its_deadline() {
    let dir = tempfile::tempdir().unwrap();
    write_log(&dir.path().join("log"), 1000);
    let a = args(dir.path(), &["--batch", "100"]);
    let stop = Stop::new();
    stop.request();
    let o = run(&a, &stop, Some(Duration::ZERO)).unwrap();
    let n = count(dir.path());
    assert!(n < 1000, "drained past the deadline: {n}");
    assert_eq!(n % 100, 0, "not a whole number of batches: {n}");
    assert_eq!(
        o,
        Outcome {
            last: Some(n as u32),
            at_end: false
        }
    );
}

#[test]
fn follow_without_drain_stops_after_batch() {
    let dir = tempfile::tempdir().unwrap();
    write_log(&dir.path().join("log"), 300);
    let o = run_stopped(dir.path(), None);
    let n = count(dir.path());
    assert_eq!(o.last, Some(n as u32));
    assert!(n == 200 || n == 300, "{n}");
}

#[test]
fn follow_idle_stop_is_prompt() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("log")).unwrap();
    let a = args(dir.path(), &[]);
    let stop = Stop::new();
    let s2 = stop.clone();
    let t = Instant::now();
    let h = std::thread::spawn(move || run(&a, &s2, None));
    std::thread::sleep(Duration::from_millis(100));
    stop.request();
    h.join().unwrap().unwrap();
    assert!(t.elapsed() < Duration::from_secs(1));
}

/// Without `--follow`, a stop still ends the run after a committed batch: the first signal
/// is not swallowed by a long catch-up.
#[test]
fn non_follow_stops_after_a_committed_batch() {
    let dir = tempfile::tempdir().unwrap();
    write_log(&dir.path().join("log"), 1000);
    let a = args_once(dir.path(), &["--batch", "100"]);
    let stop = Stop::new();
    stop.request();
    let o = run(&a, &stop, None).unwrap();
    let n = count(dir.path());
    assert!(n < 1000, "ran to the end: {n}");
    assert_eq!(n % 100, 0, "not a whole number of batches: {n}");
    assert!(n > 0);
    assert_eq!(
        o,
        Outcome {
            last: Some(n as u32),
            at_end: false
        }
    );
}

/// One-shot modes never check stop, so they keep the default kill-on-signal behaviour.
#[test]
fn only_modes_that_check_stop_honour_it() {
    let parse = |extra: &[&str]| {
        let mut v = vec!["x"];
        v.extend(extra);
        Cli::try_parse_from(v).unwrap().args
    };
    assert!(parse(&[]).honours_stop());
    assert!(parse(&["--follow"]).honours_stop());
    assert!(!parse(&["--classify-sources"]).honours_stop());
    assert!(!parse(&["--rebuild-minutes"]).honours_stop());
}

#[test]
fn args_parse_like_before() {
    let a = Cli::try_parse_from([
        "x",
        "--log-dir",
        "data/log",
        "--db",
        "data/ingest.sqlite",
        "--follow",
    ])
    .unwrap()
    .args;
    assert!(a.follow);
    assert_eq!(a.batch, 200);
    assert!(Cli::try_parse_from(["x", "--follow", "--classify-sources"]).is_err());
    assert!(Cli::try_parse_from(["x", "--follow", "--rebuild-minutes"]).is_err());
    assert!(Cli::try_parse_from(["x", "--classify-sources", "--rebuild-minutes"]).is_err());
}

#[test]
fn keep_days_deletes_old_transactions_while_running() {
    let dir = tempfile::tempdir().unwrap();
    let fixture: Record =
        serde_json::from_str(include_str!("fixtures/ledger_108985559.json")).unwrap();
    let mut w = LogWriter::open(dir.path().join("log")).unwrap();
    for (seq, day) in [(1, 0), (2, 5)] {
        let Record::Ledger(mut l) = fixture.clone() else {
            unreachable!()
        };
        l.seq = seq;
        l.close_time += day * 86_400;
        w.append(&Record::Ledger(l)).unwrap();
    }
    let txs = || {
        let conn = ingest_process::db::open(&dir.path().join("t.sqlite")).unwrap();
        let sql = "SELECT count(*), min(ledger_seq) FROM txs";
        conn.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
    };
    run(&args_once(dir.path(), &[]), &Stop::new(), None).unwrap();
    assert_eq!(txs(), (122, 1));
    run(
        &args_once(dir.path(), &["--keep-days", "3"]),
        &Stop::new(),
        None,
    )
    .unwrap();
    assert_eq!(txs(), (61, 2));
}

#[test]
fn keep_days_without_follow_deletes_them_all_before_it_ends() {
    let dir = tempfile::tempdir().unwrap();
    write_log(&dir.path().join("log"), 1);
    run(&args_once(dir.path(), &[]), &Stop::new(), None).unwrap();
    let conn = ingest_process::db::open(&dir.path().join("t.sqlite")).unwrap();
    // More than one step's worth, in a ledger that closed long before the newest.
    conn.execute_batch(
        "INSERT INTO ledgers (seq, hash, tx_root, close_time, tx_count)
             SELECT 9, 'H', 'R', close_time + 864000, 0 FROM ledgers;
         WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 45000)
         INSERT INTO txs (ledger_seq, tx_index, hash, tx_type, result, close_time)
             SELECT 1, i, 'T' || i, 'Payment', 'tesSUCCESS', 0 FROM n;",
    )
    .unwrap();
    run(
        &args_once(dir.path(), &["--keep-days", "3"]),
        &Stop::new(),
        None,
    )
    .unwrap();
    let left: i64 = conn
        .query_row("SELECT count(*) FROM txs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0);
}
