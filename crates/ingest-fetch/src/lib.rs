//! `ingest-fetch`: follows a challenger light node and appends each validated ledger's proven
//! transaction set (raw tx and metadata blobs) to the ingest log. It does not decode anything;
//! `ingest-process` does that from the log.

mod fetch;
mod node;

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use ingest_log::{LogWriter, Stop};
use log::info;

use crate::fetch::{Fetched, Fetcher, Policy, Step};
use crate::node::HttpNode;

/// Seconds between the Unix epoch and the Ripple epoch (2000-01-01 UTC).
const RIPPLE_EPOCH_OFFSET: u64 = 946_684_800;

/// Arguments for following the light node.
#[derive(clap::Args, Debug, Clone)]
pub struct Args {
    /// Light node JSON-RPC address (its `--rpc`).
    #[arg(long, default_value = "http://127.0.0.1:5005")]
    pub rpc: String,
    /// Log directory.
    #[arg(long, default_value = "data/log")]
    pub log_dir: PathBuf,
    /// First ledger to fetch when the log is empty. Defaults to the node's validated tip.
    /// Ignored when the log already has ledgers: it resumes after the last one.
    #[arg(long)]
    pub start: Option<u32>,
    /// Milliseconds between tip polls when caught up.
    #[arg(long, default_value_t = 1000)]
    pub poll_ms: u64,
    /// Append one CSV line per ledger written: seq, gap, txs, fetch_ms, tip_lag, close_unix,
    /// written_unix_ms.
    #[arg(long)]
    pub metrics: Option<PathBuf>,
}

/// Follows the node and appends to the log until `stop` is requested; returns `Ok(())` only
/// after a stop. A stop never writes a gap: every sleep goes through `stop`.
pub fn run(args: &Args, stop: &Stop) -> Result<()> {
    let log = LogWriter::open(&args.log_dir)?;
    match log.last_seq() {
        Some(last) => info!("resuming after ledger {last}"),
        None => info!("empty log at {}", args.log_dir.display()),
    }
    let mut metrics = match &args.metrics {
        Some(path) => {
            let new = !path.exists();
            let mut f = OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .with_context(|| format!("opening {}", path.display()))?;
            if new {
                writeln!(f, "seq,gap,txs,fetch_ms,tip_lag,close_unix,written_unix_ms")?;
            }
            Some(f)
        }
        None => None,
    };
    let policy = Policy {
        poll: Duration::from_millis(args.poll_ms),
        ..Policy::default()
    };
    let mut fetcher = Fetcher::new(HttpNode::new(&args.rpc), log, args.start, policy, {
        let stop = stop.clone();
        move |d| stop.sleep(d)
    });

    let mut minute = Minute::default();
    let mut last_report = Instant::now();
    while !stop.is_set() {
        let step = fetcher.step()?;
        if step == Step::Stopped {
            break;
        }
        if matches!(step, Step::Ledger(_) | Step::Gap(_)) {
            let f = fetcher.last_fetched().expect("set after every write");
            minute.add(f);
            if let Some(out) = metrics.as_mut() {
                writeln!(out, "{}", csv_line(f, unix_ms()))?;
            }
        }
        if last_report.elapsed() >= Duration::from_secs(60) {
            info!(
                "last minute: {}; next {}",
                minute.summary(),
                fetcher.next_seq().map_or("?".into(), |n| n.to_string())
            );
            minute = Minute::default();
            last_report = Instant::now();
        }
    }
    info!("stopped");
    Ok(())
}

fn unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

fn csv_line(f: &Fetched, written_unix_ms: u128) -> String {
    format!(
        "{},{},{},{},{},{},{}",
        f.seq,
        u8::from(f.gap),
        f.txs,
        f.elapsed.as_millis(),
        f.tip.saturating_sub(f.seq),
        f.close_time
            .map_or(String::new(), |c| (u64::from(c) + RIPPLE_EPOCH_OFFSET)
                .to_string()),
        written_unix_ms
    )
}

/// Per-minute counters for the log line.
#[derive(Default)]
struct Minute {
    ledgers: u64,
    gaps: u64,
    txs: u64,
    fetch_ms: Vec<u128>,
    max_lag: u32,
}

impl Minute {
    fn add(&mut self, f: &Fetched) {
        if f.gap {
            self.gaps += 1;
        } else {
            self.ledgers += 1;
            self.txs += f.txs as u64;
            self.fetch_ms.push(f.elapsed.as_millis());
        }
        self.max_lag = self.max_lag.max(f.tip.saturating_sub(f.seq));
    }

    fn summary(&mut self) -> String {
        if self.fetch_ms.is_empty() {
            return format!("0 ledgers, {} gaps", self.gaps);
        }
        self.fetch_ms.sort_unstable();
        let pct = |p: usize| self.fetch_ms[(self.fetch_ms.len() - 1) * p / 100];
        format!(
            "{} ledgers ({} txs), {} gaps; fetch ms p50 {} p95 {} max {}; max lag {} ledgers",
            self.ledgers,
            self.txs,
            self.gaps,
            pct(50),
            pct(95),
            pct(100),
            self.max_lag
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        args: Args,
    }

    #[test]
    fn args_parse_like_before() {
        let c = Cli::try_parse_from([
            "ingest-fetch",
            "--rpc",
            "http://127.0.0.1:5005",
            "--log-dir",
            "data/log",
        ])
        .unwrap();
        assert_eq!(c.args.rpc, "http://127.0.0.1:5005");
        assert_eq!(c.args.log_dir, PathBuf::from("data/log"));
        assert_eq!(
            (c.args.start, c.args.poll_ms, c.args.metrics),
            (None, 1000, None)
        );
        let c = Cli::try_parse_from([
            "ingest-fetch",
            "--start",
            "5",
            "--poll-ms",
            "300",
            "--metrics",
            "m.csv",
        ])
        .unwrap();
        assert_eq!(c.args.start, Some(5));
        assert_eq!(c.args.poll_ms, 300);
        assert_eq!(c.args.metrics, Some(PathBuf::from("m.csv")));
    }

    #[test]
    fn stops_within_a_second_while_node_down() {
        let dir = tempfile::tempdir().unwrap();
        let args = Cli::try_parse_from([
            "ingest-fetch",
            "--rpc",
            "http://127.0.0.1:9",
            "--log-dir",
            dir.path().to_str().unwrap(),
        ])
        .unwrap()
        .args;
        let stop = Stop::new();
        let s = stop.clone();
        let h = std::thread::spawn(move || run(&args, &s));
        std::thread::sleep(Duration::from_millis(200));
        let t = Instant::now();
        stop.request();
        h.join().unwrap().unwrap();
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    fn fetched(seq: u32, gap: bool, ms: u64) -> Fetched {
        Fetched {
            seq,
            gap,
            txs: if gap { 0 } else { 10 },
            close_time: (!gap).then_some(850_000_000),
            elapsed: Duration::from_millis(ms),
            tip: seq + 2,
        }
    }

    #[test]
    fn csv_line_has_unix_close_time_and_lag() {
        assert_eq!(
            csv_line(&fetched(7, false, 640), 1_234),
            "7,0,10,640,2,1796684800,1234"
        );
        assert_eq!(csv_line(&fetched(8, true, 3000), 5), "8,1,0,3000,2,,5");
    }

    #[test]
    fn minute_summary_reports_percentiles() {
        let mut m = Minute::default();
        for (i, ms) in [100, 200, 300, 400, 1000].into_iter().enumerate() {
            m.add(&fetched(i as u32, false, ms));
        }
        m.add(&fetched(9, true, 0));
        assert_eq!(
            m.summary(),
            "5 ledgers (50 txs), 1 gaps; fetch ms p50 300 p95 400 max 1000; max lag 2 ledgers"
        );
    }
}
