//! `ingest-backfill`: fills the gaps `ingest-process` recorded, from a full-history rippled.
//!
//! The server is not trusted. Each gap run is anchored to the next ledger the light node
//! verified by quorum, and every backfilled ledger must hash into that chain and have a
//! transaction tree matching its header. See `verify.rs`.

pub mod fill;
pub mod source;
pub mod verify;

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use ingest_log::Stop;
use ingest_process::db;
use log::{info, warn};

use crate::fill::{apply_archives, fill_pass};
use crate::source::{HttpSource, Source};

/// Arguments for filling gaps.
#[derive(clap::Args, Debug, Clone)]
pub struct Args {
    /// SQLite database written by ingest-process.
    #[arg(long, default_value = "data/ingest.sqlite")]
    pub db: PathBuf,
    /// Where filled ledgers are kept as JSONL, one file per filled range.
    #[arg(long, default_value = "data/backfill")]
    pub archive_dir: PathBuf,
    /// Full-history rippled JSON-RPC endpoint.
    #[arg(long, default_value = "https://s2.ripple.com:51234")]
    pub source: String,
    /// Milliseconds to wait before each request to the source.
    #[arg(long, default_value_t = 250)]
    pub delay_ms: u64,
    /// Ledgers fetched per database commit and archive file.
    #[arg(long, default_value_t = 100)]
    pub chunk: u32,
    /// Stop after filling this many ledgers (default: all gaps).
    #[arg(long)]
    pub max_ledgers: Option<u64>,
    /// List the gap runs and exit.
    #[arg(long)]
    pub list: bool,
    /// Don't fetch: re-apply the archive files (after rebuilding the database from the log).
    #[arg(long)]
    pub from_archive: bool,
}

impl Args {
    /// Whether this mode checks `stop`. `--list` and `--from-archive` do not, so a signal
    /// handler should not be installed for them: the default action (exit) is what stops them.
    pub fn honours_stop(&self) -> bool {
        !self.list && !self.from_archive
    }
}

/// What a run did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Ledgers filled (applied, under `--from-archive`).
    pub filled: u64,
    /// Gap ledgers still open afterwards.
    pub left: u64,
}

/// Fills gaps from `args.source` until none are fillable, `--max-ledgers` is reached, or
/// `stop` is requested.
pub fn run(args: &Args, stop: &Stop) -> Result<Outcome> {
    let mut source = HttpSource::new(
        &args.source,
        Duration::from_millis(args.delay_ms),
        stop.clone(),
    );
    run_with(args, stop, &mut source)
}

/// [`run`] with the source supplied, for tests.
pub fn run_with(args: &Args, stop: &Stop, source: &mut dyn Source) -> Result<Outcome> {
    let mut conn = db::open(&args.db)?;
    // Store what the processor stores.
    let opts = db::load_options(&conn)?;

    if args.list {
        let runs = db::gap_runs(&conn)?;
        let total: u64 = runs.iter().map(|(a, b)| u64::from(b - a + 1)).sum();
        println!("{total} gap ledgers in {} runs", runs.len());
        for (a, b) in runs {
            let anchor = db::ledger_hash(&conn, b + 1)?.is_some();
            println!(
                "{a}..={b} ({} ledgers){}",
                b - a + 1,
                if anchor {
                    ""
                } else {
                    "  no verified ledger after it yet"
                }
            );
        }
        return Ok(Outcome {
            filled: 0,
            left: total,
        });
    }

    if args.from_archive {
        let n = apply_archives(&mut conn, &args.archive_dir, &opts)?;
        info!("applied {n} ledgers from {}", args.archive_dir.display());
        return Ok(Outcome {
            filled: n,
            left: gap_ledgers(&conn)?,
        });
    }

    let mut filled = 0u64;
    loop {
        if stop.is_set() {
            break;
        }
        let budget = args.max_ledgers.map(|m| m.saturating_sub(filled));
        if budget == Some(0) {
            break;
        }
        let chunk = budget.map_or(args.chunk, |b| args.chunk.min(b as u32));
        let pass = fill_pass(
            &mut conn,
            source,
            &args.source,
            &args.archive_dir,
            &opts,
            chunk,
        )?;
        filled += pass.filled;
        if pass.filled == 0 {
            // A stop makes the source fail on purpose; that is not worth a warning.
            if !stop.is_set() {
                for ((a, b), e) in &pass.failed {
                    warn!("not filled: {a}..={b}: {e}");
                }
            }
            if pass.no_anchor > 0 {
                info!(
                    "{} gap ledgers have no verified ledger after them yet; run again later",
                    pass.no_anchor
                );
            }
            break;
        }
    }
    let left = gap_ledgers(&conn)?;
    info!("filled {filled} ledgers; {left} gap ledgers left");
    Ok(Outcome { filled, left })
}

fn gap_ledgers(conn: &rusqlite::Connection) -> Result<u64> {
    Ok(db::gap_runs(conn)?
        .iter()
        .map(|(a, b)| u64::from(b - a + 1))
        .sum())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify::SourceLedger;
    use clap::Parser;
    use ingest_log::{GapRecord, LedgerRecord, Record};
    use ingest_process::db::{LedgerSource, Options};
    use std::collections::HashMap;
    use xrpl_shamap::{compute_ledger_header_hash, LedgerHeader, SHAMap, SHAMapKind};

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        args: Args,
    }

    #[test]
    fn args_parse_like_before() {
        let a = Cli::try_parse_from([
            "x",
            "--db",
            "data/ingest.sqlite",
            "--archive-dir",
            "data/backfill",
        ])
        .unwrap()
        .args;
        assert_eq!(a.db, PathBuf::from("data/ingest.sqlite"));
        assert_eq!(a.archive_dir, PathBuf::from("data/backfill"));
        assert_eq!(a.source, "https://s2.ripple.com:51234");
        assert_eq!((a.delay_ms, a.chunk, a.max_ledgers), (250, 100, None));
        assert!(!a.list && !a.from_archive);
        assert!(Cli::try_parse_from(["x", "--list"]).unwrap().args.list);
    }

    /// `--list` and `--from-archive` never check stop, so they keep the default kill-on-signal
    /// behaviour.
    #[test]
    fn only_filling_honours_stop() {
        let parse = |extra: &[&str]| {
            let mut v = vec!["x"];
            v.extend(extra);
            Cli::try_parse_from(v).unwrap().args
        };
        assert!(parse(&[]).honours_stop());
        assert!(parse(&["--max-ledgers", "5"]).honours_stop());
        assert!(!parse(&["--list"]).honours_stop());
        assert!(!parse(&["--from-archive"]).honours_stop());
    }

    const FIRST: u32 = 1000;
    const N: u32 = 300;

    /// Empty ledgers FIRST..=FIRST+N (the last is the anchor), chained by parent hash.
    fn chain() -> (HashMap<u32, SourceLedger>, String) {
        let tx_hash = SHAMap::new(SHAMapKind::TransactionWithMeta).root_hash();
        let mut ledgers = HashMap::new();
        let mut parent = [0u8; 32];
        let mut hash = [0u8; 32];
        for seq in FIRST..=FIRST + N {
            let h = LedgerHeader {
                ledger_seq: seq,
                drops: 1,
                parent_hash: parent,
                tx_hash,
                account_hash: [7; 32],
                parent_close_time: 0,
                close_time: seq,
                close_time_resolution: 10,
                close_flags: 0,
                hash: [0; 32],
                validated: true,
                accepted: true,
            };
            hash = compute_ledger_header_hash(&h);
            parent = hash;
            ledgers.insert(
                seq,
                SourceLedger {
                    ledger_data: hex::encode(h.encode_raw(false)),
                    txs: vec![],
                },
            );
        }
        (ledgers, hex::encode_upper(hash))
    }

    /// A database file with FIRST..FIRST+N as one gap and FIRST+N verified.
    fn gap_db(dir: &std::path::Path, anchor_hash: &str) -> PathBuf {
        let path = dir.join("ingest.sqlite");
        let mut conn = db::open(&path).unwrap();
        let tx = conn.transaction().unwrap();
        let opts = Options::default();
        for seq in FIRST..FIRST + N {
            let rec = Record::Gap(GapRecord {
                seq,
                reason: "lgrNotFound".into(),
            });
            db::apply_record(&tx, &rec, &opts, LedgerSource::Backfill).unwrap();
        }
        let rec = Record::Ledger(LedgerRecord {
            seq: FIRST + N,
            hash: anchor_hash.into(),
            tx_root: "00".repeat(32),
            close_time: 0,
            txs: vec![],
        });
        db::apply_record(&tx, &rec, &opts, LedgerSource::Light).unwrap();
        tx.commit().unwrap();
        path
    }

    fn args(dir: &std::path::Path, db: PathBuf) -> Args {
        Args {
            db,
            archive_dir: dir.join("archive"),
            source: "https://example.test".into(),
            delay_ms: 0,
            chunk: 100,
            max_ledgers: None,
            list: false,
            from_archive: false,
        }
    }

    /// Serves the chain. Header-only requests are anchor requests, one per chunk.
    struct Fake {
        ledgers: HashMap<u32, SourceLedger>,
        stop: Stop,
        anchors: u32,
        /// Request stop (and fail like `HttpSource`) on this anchor request.
        stop_on_anchor: Option<u32>,
        /// Fail like a stopped source after this many full ledgers.
        stop_after_full: Option<u32>,
        full: u32,
    }

    impl Source for Fake {
        fn ledger(&mut self, seq: u32, with_txs: bool) -> Result<SourceLedger, String> {
            if !with_txs {
                self.anchors += 1;
                if self.stop_on_anchor == Some(self.anchors) {
                    self.stop.request();
                    return Err("stopped".into());
                }
            } else {
                if self.stop_after_full == Some(self.full) {
                    self.stop.request();
                    return Err("stopped".into());
                }
                self.full += 1;
            }
            self.ledgers
                .get(&seq)
                .cloned()
                .ok_or_else(|| "missing".into())
        }
    }

    fn fake(stop: &Stop) -> (Fake, String) {
        let (ledgers, anchor) = chain();
        (
            Fake {
                ledgers,
                stop: stop.clone(),
                anchors: 0,
                stop_on_anchor: None,
                stop_after_full: None,
                full: 0,
            },
            anchor,
        )
    }

    fn files(dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir).map_or(0, |d| d.count())
    }

    #[test]
    fn run_fills_everything_without_a_stop() {
        let dir = tempfile::tempdir().unwrap();
        let stop = Stop::new();
        let (mut src, anchor) = fake(&stop);
        let a = args(dir.path(), gap_db(dir.path(), &anchor));
        let out = run_with(&a, &stop, &mut src).unwrap();
        assert_eq!(
            out,
            Outcome {
                filled: 300,
                left: 0
            }
        );
        assert_eq!(files(&a.archive_dir), 3);
    }

    #[test]
    fn run_stops_between_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let stop = Stop::new();
        let (mut src, anchor) = fake(&stop);
        src.stop_on_anchor = Some(2);
        let a = args(dir.path(), gap_db(dir.path(), &anchor));
        let out = run_with(&a, &stop, &mut src).unwrap();
        assert_eq!(
            out,
            Outcome {
                filled: 100,
                left: 200
            }
        );
        assert_eq!(files(&a.archive_dir), 1);
    }

    #[test]
    fn run_does_not_start_when_stopped_already() {
        let dir = tempfile::tempdir().unwrap();
        let stop = Stop::new();
        stop.request();
        let (mut src, anchor) = fake(&stop);
        let a = args(dir.path(), gap_db(dir.path(), &anchor));
        let out = run_with(&a, &stop, &mut src).unwrap();
        assert_eq!(
            out,
            Outcome {
                filled: 0,
                left: 300
            }
        );
        assert_eq!(src.anchors, 0);
    }

    #[test]
    fn stop_mid_chunk_commits_nothing_for_that_chunk() {
        let dir = tempfile::tempdir().unwrap();
        let stop = Stop::new();
        let (mut src, anchor) = fake(&stop);
        src.stop_after_full = Some(150); // 50 ledgers into the second chunk
        let a = args(dir.path(), gap_db(dir.path(), &anchor));
        let out = run_with(&a, &stop, &mut src).unwrap();
        assert_eq!(
            out,
            Outcome {
                filled: 100,
                left: 200
            }
        );
        assert_eq!(files(&a.archive_dir), 1);
        let conn = db::open(&a.db).unwrap();
        let backfilled: i64 = conn
            .query_row("SELECT count(*) FROM backfill_runs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(backfilled, 1);
    }

    #[test]
    fn list_reports_gap_ledgers() {
        let dir = tempfile::tempdir().unwrap();
        let stop = Stop::new();
        let (mut src, anchor) = fake(&stop);
        let mut a = args(dir.path(), gap_db(dir.path(), &anchor));
        a.list = true;
        let out = run_with(&a, &stop, &mut src).unwrap();
        assert_eq!(
            out,
            Outcome {
                filled: 0,
                left: 300
            }
        );
        assert_eq!(src.anchors, 0);
    }
}
