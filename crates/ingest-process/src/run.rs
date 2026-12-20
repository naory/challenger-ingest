//! `ingest-process`: reads the ingest log written by `ingest-fetch`, decodes each transaction with
//! `xrpl-codec`, and writes rows and hourly aggregates to SQLite.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::{db, migrate};
use anyhow::{bail, Context, Result};
use ingest_log::{LogReader, Record, Stop};
use log::{info, warn};
use xrpl_codec::TransactionType;

/// Rows of `txs` deleted between two batches of ledgers at most, so that none waits long.
const PRUNE_ROWS: usize = 20_000;
/// Longest [`prune_steps`] goes on between two batches while catching up.
const PRUNE_LIMIT: Duration = Duration::from_secs(5);

/// Arguments for the log-to-SQLite processor.
#[derive(clap::Args, Debug, Clone)]
pub struct Args {
    /// Log directory written by ingest-fetch.
    #[arg(long, default_value = "data/log")]
    pub log_dir: PathBuf,
    /// SQLite database.
    #[arg(long, default_value = "data/ingest.sqlite")]
    pub db: PathBuf,
    /// Keep running and process new ledgers as they are logged.
    #[arg(long, conflicts_with_all = ["classify_sources", "rebuild_minutes"])]
    pub follow: bool,
    /// Also store each transaction and its metadata as JSON (about 12x larger database).
    #[arg(long)]
    pub store_json: bool,
    /// Only write these transaction types to `txs`, e.g. `--types Payment,OfferCreate`.
    /// Names as in rippled's `TransactionType`. Hourly aggregates still count every type.
    #[arg(long, value_delimiter = ',')]
    pub types: Vec<String>,
    /// Records per database transaction while catching up.
    #[arg(long, default_value_t = 200)]
    pub batch: usize,
    /// Delete rows of `txs` this many days older than the newest ledger (default: keep them).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub keep_days: Option<u32>,
    /// Append one CSV line per record once committed: seq, gap, txs, committed_unix_ms.
    #[arg(long)]
    pub metrics: Option<PathBuf>,
    /// Once, then exit: mark `unknown` ledgers as `light` or `backfill` from the log.
    #[arg(long, conflicts_with = "rebuild_minutes")]
    pub classify_sources: bool,
    /// Once, then exit: count ledgers missing from the minute aggregates, reading the log and
    /// the backfill archives.
    #[arg(long)]
    pub rebuild_minutes: bool,
    /// Backfill archive directory, for `--rebuild-minutes`.
    #[arg(long, default_value = "data/backfill")]
    pub backfill_dir: PathBuf,
}

/// How long `run` keeps draining the log after stop, by default. `challenger-ingest run` allows a
/// shutdown 15 s in all.
pub const DRAIN_LIMIT: Duration = Duration::from_secs(10);

/// How a [`run`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    /// The last ledger committed (`None`: the database is empty).
    pub last: Option<u32>,
    /// The log was read to its end: nothing in it was left unprocessed.
    pub at_end: bool,
}

impl Args {
    /// Whether this mode checks `stop`. The one-shot modes do not, so a signal handler should
    /// not be installed for them: the default action (exit) is what stops them.
    pub fn honours_stop(&self) -> bool {
        !self.classify_sources && !self.rebuild_minutes
    }
}

/// Processes the log into the database. One-shot modes ignore `stop` and `drain`. Otherwise
/// `stop` is checked after each committed batch, and the reader position always commits with
/// its batch. Without follow, or with `drain` `None`, `run` returns after the batch in which
/// stop is first seen. In follow mode with `drain` `Some(limit)` it keeps reading until the log
/// is empty, but for at most `limit` after it first sees stop.
pub fn run(args: &Args, stop: &Stop, drain: Option<Duration>) -> Result<Outcome> {
    // Fail on a `--types` typo before touching the database.
    parse_types(&args.types)?;
    if let Some(parent) = args.db.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut conn = db::open(&args.db)?;
    // One-shot upgrades run before `record_types`, which would overwrite the stored settings
    // with this command line's defaults.
    if args.classify_sources {
        migrate::classify_sources(&mut conn, &args.log_dir)?;
        return Ok(Outcome {
            last: db::load_position(&conn)?.1,
            at_end: true,
        });
    }
    if args.rebuild_minutes {
        migrate::rebuild_minutes(&mut conn, &args.log_dir, &args.backfill_dir)?;
        return Ok(Outcome {
            last: db::load_position(&conn)?.1,
            at_end: true,
        });
    }
    let opts = record_options(&conn, args)?;
    let (pos, mut last) = db::load_position(&conn)?;
    match last {
        Some(seq) => info!("resuming after ledger {seq}"),
        None => info!("starting from the beginning of {}", args.log_dir.display()),
    }
    if !opts.types.is_empty() {
        info!("storing only {:?} in txs", opts.types);
    }
    let mut reader = LogReader::new(&args.log_dir, pos);
    let mut metrics = match &args.metrics {
        Some(path) => {
            let new = !path.exists();
            let mut f = OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .with_context(|| format!("opening {}", path.display()))?;
            if new {
                writeln!(f, "seq,gap,txs,committed_unix_ms")?;
            }
            Some(f)
        }
        None => None,
    };
    let mut batch_rows: Vec<(u32, bool, usize)> = Vec::new();

    let mut total = db::Applied::default();
    let mut last_report = Instant::now();
    // When stop was first seen while draining.
    let mut draining_since: Option<Instant> = None;
    let at_end = loop {
        // Taken before reading: ledgers may be logged between the read and a stop seen after it.
        let stopping = stop.is_set();
        let tx = conn.transaction()?;
        let mut n = 0;
        while n < args.batch.max(1) {
            let Some((record, after)) = reader.next_record()? else {
                break;
            };
            total += db::apply(&tx, &record, after, &opts)?;
            last = Some(record.seq());
            if metrics.is_some() {
                batch_rows.push(match &record {
                    Record::Ledger(l) => (l.seq, false, l.txs.len()),
                    Record::Gap(g) => (g.seq, true, 0),
                });
            }
            n += 1;
        }
        tx.commit()?;
        if let Some(out) = metrics.as_mut() {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis());
            for (seq, gap, txs) in batch_rows.drain(..) {
                writeln!(out, "{seq},{},{txs},{now}", u8::from(gap))?;
            }
        }
        let more = match args.keep_days {
            Some(days) => prune_steps(n >= args.batch.max(1), stop, || {
                Ok(db::prune(&conn, days, PRUNE_ROWS)? == PRUNE_ROWS)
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
        } else if stop.is_set() {
            match drain.filter(|_| args.follow) {
                None => break false,
                Some(limit) => {
                    let since = *draining_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= limit {
                        warn!("stopping before the end of the log: drain limit {limit:?} reached");
                        break false;
                    }
                }
            }
        }
        if last_report.elapsed() >= Duration::from_secs(60) {
            report(&total);
            last_report = Instant::now();
        }
    };
    report(&total);
    Ok(Outcome { last, at_end })
}

/// Stores `args`' `--store-json` and `--types` in the database, where backfill reads them, and
/// returns them. Warns when the type filter changed. Fails on an unknown type name.
pub fn record_options(conn: &rusqlite::Connection, args: &Args) -> Result<db::Options> {
    let opts = db::Options {
        store_json: args.store_json,
        types: parse_types(&args.types)?,
    };
    if let Some(before) = db::record_types(conn, &opts)? {
        warn!(
            "type filter changed from {before}: rows in txs from here on follow the new filter, \
             earlier rows stay as they were"
        );
    }
    Ok(opts)
}

/// Checks `--types` names against the codec, so a typo fails at startup instead of silently
/// storing nothing.
fn parse_types(names: &[String]) -> Result<std::collections::BTreeSet<String>> {
    let mut out = std::collections::BTreeSet::new();
    for name in names.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
        if TransactionType::from_name(name).is_none() {
            bail!("unknown transaction type {name:?} (names are case-sensitive, e.g. Payment, OfferCreate)");
        }
        out.insert(name.to_owned());
    }
    Ok(out)
}

fn report(t: &db::Applied) {
    info!(
        "processed {} ledgers, {} gaps, {} txs ({} stored, {} decode errors)",
        t.ledgers, t.gaps, t.txs, t.txs_stored, t.decode_errors
    );
}

/// Deletes old rows between two batches of ledgers, with `step`, which returns whether more are
/// left; so does this. Live, that is one step, so that no ledger waits long. While catching up,
/// each batch adds more than a step deletes, so it goes on until none are left, for a limited time.
/// Does nothing once `stop` is requested.
pub fn prune_steps(
    catching_up: bool,
    stop: &Stop,
    mut step: impl FnMut() -> Result<bool>,
) -> Result<bool> {
    let started = Instant::now();
    let mut more = false;
    while !stop.is_set() {
        more = step()?;
        if !more || !catching_up || started.elapsed() >= PRUNE_LIMIT {
            break;
        }
    }
    Ok(more)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_takes_one_step_live_and_keeps_up_while_catching_up() {
        let steps = |catching_up, stop: &Stop, stop_after: u32| {
            let mut done = 0;
            let more = prune_steps(catching_up, stop, || {
                done += 1;
                if done == stop_after {
                    stop.request();
                }
                Ok(done < 10)
            })
            .unwrap();
            (done, more)
        };
        assert_eq!(steps(false, &Stop::new(), 99), (1, true));
        assert_eq!(steps(true, &Stop::new(), 99), (10, false));
        // Stop ends it after the step it came in, or before the first.
        let stop = Stop::new();
        assert_eq!(steps(true, &stop, 3), (3, true));
        assert_eq!(steps(true, &stop, 99), (0, false));
    }

    #[test]
    fn parse_types_accepts_known_names_and_rejects_typos() {
        let ok = parse_types(&["Payment".into(), " OfferCreate".into(), "".into()]).unwrap();
        assert_eq!(
            ok.into_iter().collect::<Vec<_>>(),
            vec!["OfferCreate", "Payment"]
        );
        assert!(parse_types(&["payment".into()]).is_err());
        assert!(parse_types(&["Paymnet".into()]).is_err());
        assert!(parse_types(&[]).unwrap().is_empty());
    }
}
