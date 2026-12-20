//! `challenger-ingest run`: fetch, process, backfill and the dashboard in one supervised process.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use ingest_log::{LogWriter, Stop};
use ingest_process::Outcome;
use log::{error, info, warn};

use crate::supervise::{panic_message, set, short_error, supervise, Shared, State, Status};

/// How long a shutdown may take before `run` gives up and exits 1.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(15);

/// Flags for `run`. Each stage's `Args` is built from these; defaults match the stages'.
#[derive(clap::Args, Debug, Clone)]
pub struct RunArgs {
    /// Log directory: written by fetch, read by process.
    #[arg(long, default_value = "data/log")]
    pub log_dir: PathBuf,
    /// SQLite database.
    #[arg(long, default_value = "data/ingest.sqlite")]
    pub db: PathBuf,

    /// Light node JSON-RPC address.
    #[arg(long, default_value = "http://127.0.0.1:5005")]
    pub rpc: String,
    /// First ledger to fetch when the log is empty (default: the node's validated tip).
    #[arg(long)]
    pub start: Option<u32>,
    /// Fetch: tip poll interval in milliseconds.
    #[arg(long, default_value_t = 1000)]
    pub poll_ms: u64,

    /// Process: also store each transaction and its metadata as JSON.
    #[arg(long)]
    pub store_json: bool,
    /// Process: only write these transaction types to `txs`, e.g. `--types Payment,OfferCreate`.
    #[arg(long, value_delimiter = ',')]
    pub types: Vec<String>,
    /// Process: records per database transaction while catching up.
    #[arg(long, default_value_t = 200)]
    pub batch: usize,

    /// Delete the rows about single transactions (`txs`, and `batch_inner` in the batch database)
    /// this many days older than the newest ledger (default: keep them). The dashboard does not
    /// use them, and the log still has them.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub keep_days: Option<u32>,

    /// Batch: SQLite database written by the batch stage.
    #[arg(long, default_value = "data/batch.sqlite")]
    pub batch_db: PathBuf,
    /// Do not run the batch stage.
    #[arg(long)]
    pub no_batch: bool,

    /// Value: SQLite database written by the value stage.
    #[arg(long, default_value = "data/value.sqlite")]
    pub value_db: PathBuf,
    /// Do not run the value stage.
    #[arg(long)]
    pub no_value: bool,

    /// Route: SQLite database written by the route stage.
    #[arg(long, default_value = "data/route.sqlite")]
    pub route_db: PathBuf,
    /// Do not run the route stage.
    #[arg(long)]
    pub no_route: bool,

    /// Events: SQLite database written by the events stage.
    #[arg(long, default_value = "data/events.sqlite")]
    pub events_db: PathBuf,
    /// Do not run the events stage.
    #[arg(long)]
    pub no_events: bool,

    /// Compress finished log files with zstd, about 6 times smaller, and remove the originals.
    /// Every stage reads both kinds, but builds from before this option read only the originals.
    #[arg(long)]
    pub compress_log: bool,

    /// Dashboard: address to listen on.
    #[arg(long, default_value = "127.0.0.1:8080")]
    pub listen: String,
    /// Dashboard: maximum concurrent event-stream clients.
    #[arg(long, default_value_t = 200)]
    pub max_clients: usize,
    /// Dashboard: database poll interval in milliseconds.
    #[arg(long, default_value_t = 250)]
    pub dash_poll_ms: u64,

    /// Backfill: run a pass at start and then every `<n>s`, `<n>m` or `<n>h`. Off when absent.
    #[arg(long, value_parser = parse_every)]
    pub backfill_every: Option<Duration>,
    /// Backfill: full-history JSON-RPC server.
    #[arg(long, default_value = "https://s2.ripple.com:51234")]
    pub source: String,
    /// Backfill: delay between source requests in milliseconds.
    #[arg(long, default_value_t = 250)]
    pub delay_ms: u64,
    /// Backfill: ledgers per archive chunk.
    #[arg(long, default_value_t = 100)]
    pub chunk: u32,
    /// Backfill: archive directory.
    #[arg(long, default_value = "data/backfill")]
    pub archive_dir: PathBuf,
}

impl RunArgs {
    fn fetch_args(&self) -> ingest_fetch::Args {
        ingest_fetch::Args {
            rpc: self.rpc.clone(),
            log_dir: self.log_dir.clone(),
            start: self.start,
            poll_ms: self.poll_ms,
            metrics: None,
        }
    }

    fn process_args(&self) -> ingest_process::Args {
        ingest_process::Args {
            log_dir: self.log_dir.clone(),
            db: self.db.clone(),
            follow: true,
            store_json: self.store_json,
            types: self.types.clone(),
            batch: self.batch,
            keep_days: self.keep_days,
            metrics: None,
            classify_sources: false,
            rebuild_minutes: false,
            backfill_dir: self.archive_dir.clone(),
        }
    }

    /// `None` with `--no-batch`.
    fn batch_args(&self) -> Option<ingest_batch::Args> {
        (!self.no_batch).then(|| ingest_batch::Args {
            log_dir: self.log_dir.clone(),
            db: self.batch_db.clone(),
            follow: true,
            batch: self.batch,
            keep_days: self.keep_days,
        })
    }

    /// `None` with `--no-value`.
    fn value_args(&self) -> Option<ingest_value::Args> {
        (!self.no_value).then(|| ingest_value::Args {
            log_dir: self.log_dir.clone(),
            db: self.value_db.clone(),
            follow: true,
            batch: self.batch,
        })
    }

    /// `None` with `--no-route`.
    fn route_args(&self) -> Option<ingest_route::Args> {
        (!self.no_route).then(|| ingest_route::Args {
            log_dir: self.log_dir.clone(),
            db: self.route_db.clone(),
            follow: true,
            batch: self.batch,
        })
    }

    /// `None` with `--no-events`.
    fn events_args(&self) -> Option<ingest_events::Args> {
        (!self.no_events).then(|| ingest_events::Args {
            log_dir: self.log_dir.clone(),
            db: self.events_db.clone(),
            follow: true,
            batch: self.batch,
        })
    }

    /// `None` unless `--backfill-every` is given.
    fn backfill_args(&self) -> Option<(ingest_backfill::Args, Duration)> {
        let every = self.backfill_every?;
        let args = ingest_backfill::Args {
            db: self.db.clone(),
            archive_dir: self.archive_dir.clone(),
            source: self.source.clone(),
            delay_ms: self.delay_ms,
            chunk: self.chunk,
            max_ledgers: None,
            list: false,
            from_archive: false,
        };
        Some((args, every))
    }

    fn dash_args(&self) -> ingest_dash::Args {
        ingest_dash::Args {
            db: self.db.clone(),
            batch_db: self.batch_db.clone(),
            value_db: self.value_db.clone(),
            route_db: self.route_db.clone(),
            events_db: self.events_db.clone(),
            listen: self.listen.clone(),
            max_clients: self.max_clients,
            poll_ms: self.dash_poll_ms,
        }
    }
}

/// Parses `<n>s`, `<n>m` or `<n>h` with `n >= 1`.
pub fn parse_every(s: &str) -> Result<Duration> {
    let unit = match s.chars().last() {
        Some('s') => 1,
        Some('m') => 60,
        Some('h') => 3600,
        _ => bail!("{s:?}: expected <n>s, <n>m or <n>h"),
    };
    let n = &s[..s.len() - 1];
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        bail!("{s:?}: expected <n>s, <n>m or <n>h with a whole number n");
    }
    let n: u64 = n
        .parse()
        .with_context(|| format!("{s:?}: number too large"))?;
    if n == 0 {
        bail!("{s:?}: the interval must be at least 1");
    }
    n.checked_mul(unit)
        .map(Duration::from_secs)
        .with_context(|| format!("{s:?}: interval too large"))
}

/// A stage thread and the stop that ends it.
struct Stage {
    name: &'static str,
    stop: Stop,
    handle: JoinHandle<()>,
}

fn shared(state: State) -> Shared {
    Arc::new(Mutex::new(Status::new(state)))
}

fn spawn(name: &'static str, body: impl FnOnce(Stop) + Send + 'static) -> Result<Stage> {
    let stop = Stop::new();
    let handle = std::thread::Builder::new().name(name.into()).spawn({
        let stop = stop.clone();
        move || body(stop)
    })?;
    Ok(Stage { name, stop, handle })
}

/// How often the log is checked for finished files. One is finished about every 10 hours.
const COMPRESS_EVERY: Duration = Duration::from_secs(600);

/// Compresses the finished files of the log.
pub fn compress(log_dir: &Path, stop: &Stop) -> Result<()> {
    let c = ingest_log::compress_finished(log_dir, stop)?;
    if c.segments > 0 {
        let gb = |bytes: u64| bytes as f64 / 1e9;
        info!(
            "compressed {} log files: {:.2} GB to {:.2} GB",
            c.segments,
            gb(c.before),
            gb(c.after)
        );
    }
    Ok(())
}

/// One pass of `name` now and then one every `every`. Errors and panics are recorded in
/// `last_error` and wait for the next pass; they are not restarts.
fn pass_loop(
    name: &str,
    status: &Shared,
    stop: &Stop,
    every: Duration,
    pass: impl Fn() -> Result<()>,
) {
    while !stop.is_set() {
        set(status, |s| s.state = State::Running);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&pass));
        let error = match outcome {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(short_error(&e)),
            Err(p) => Some(panic_message(p.as_ref())),
        };
        if let Some(e) = error {
            warn!("{name} pass failed: {e}; next pass in {every:?}");
            set(status, |s| {
                s.last_error = Some(e);
                s.state = State::Running;
            });
        }
        if !stop.sleep(every) {
            break;
        }
    }
    set(status, |s| s.state = State::Stopped);
}

/// Runs every stage until SIGINT or SIGTERM, then stops them in order: fetch, process (which
/// drains the log), backfill, compress, the dashboard. A second signal exits 130 at once; a shutdown
/// longer than 15 s exits 1.
pub fn run(args: RunArgs) -> Result<()> {
    prepare_db(&args)?;

    // Only signals ever request `main`: `on_signals` treats a signal while it is set as the
    // second one and exits 130.
    let main = Stop::new();
    main.on_signals()?;

    let backfill = args.backfill_args();
    let fetch_st = shared(State::Starting);
    let process_st = shared(State::Starting);
    let batch = args.batch_args();
    let batch_st = shared(if batch.is_some() {
        State::Starting
    } else {
        State::Off
    });
    let value = args.value_args();
    let value_st = shared(if value.is_some() {
        State::Starting
    } else {
        State::Off
    });
    let route = args.route_args();
    let route_st = shared(if route.is_some() {
        State::Starting
    } else {
        State::Off
    });
    let events = args.events_args();
    let events_st = shared(if events.is_some() {
        State::Starting
    } else {
        State::Off
    });
    let compress_st = shared(if args.compress_log {
        State::Starting
    } else {
        State::Off
    });
    let backfill_st = shared(if backfill.is_some() {
        State::Starting
    } else {
        State::Off
    });

    let process_outcome: Arc<Mutex<Option<Outcome>>> = Arc::default();
    let process = ProcessWatch {
        status: process_st.clone(),
        outcome: process_outcome.clone(),
    };

    let outcomes = Outcomes::default();

    let mut stages = Vec::new();
    let started = (|| -> Result<()> {
        let (st, a) = (fetch_st.clone(), args.fetch_args());
        stages.push(spawn("fetch", move |stop| {
            supervise(&st, &stop, || ingest_fetch::run(&a, &stop))
        })?);
        let (st, a, slot) = (
            process_st.clone(),
            args.process_args(),
            process_outcome.clone(),
        );
        stages.push(spawn("process", move |stop| {
            supervise(&st, &stop, || {
                // Only a run that returned cleanly leaves an outcome.
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                let o = ingest_process::run(&a, &stop, Some(ingest_process::DRAIN_LIMIT))?;
                *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(o);
                Ok(())
            })
        })?);
        if let Some(a) = batch {
            let (st, slot) = (batch_st.clone(), outcomes.batch.clone());
            stages.push(spawn("batch", move |stop| {
                supervise(&st, &stop, || {
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    let o = ingest_batch::run(&a, &stop, Some(ingest_batch::DRAIN_LIMIT))?;
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(o);
                    Ok(())
                })
            })?);
        }
        if let Some(a) = value {
            let (st, slot) = (value_st.clone(), outcomes.value.clone());
            stages.push(spawn("value", move |stop| {
                supervise(&st, &stop, || {
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    let o = ingest_value::run(&a, &stop, Some(ingest_value::DRAIN_LIMIT))?;
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(o);
                    Ok(())
                })
            })?);
        }
        if let Some(a) = route {
            let (st, slot) = (route_st.clone(), outcomes.route.clone());
            stages.push(spawn("route", move |stop| {
                supervise(&st, &stop, || {
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    let o = ingest_route::run(&a, &stop, Some(ingest_route::DRAIN_LIMIT))?;
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(o);
                    Ok(())
                })
            })?);
        }
        if let Some(a) = events {
            let (st, slot) = (events_st.clone(), outcomes.events.clone());
            stages.push(spawn("events", move |stop| {
                supervise(&st, &stop, || {
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    let o = ingest_events::run(&a, &stop, Some(ingest_events::DRAIN_LIMIT))?;
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(o);
                    Ok(())
                })
            })?);
        }
        if let Some((a, every)) = backfill {
            let st = backfill_st.clone();
            stages.push(spawn("backfill", move |stop| {
                pass_loop("backfill", &st, &stop, every, || {
                    let o = ingest_backfill::run(&a, &stop)?;
                    info!("backfill pass: filled {}, {} left", o.filled, o.left);
                    Ok(())
                })
            })?);
        }
        if args.compress_log {
            let (st, dir) = (compress_st.clone(), args.log_dir.clone());
            stages.push(spawn("compress", move |stop| {
                pass_loop("compress", &st, &stop, COMPRESS_EVERY, || {
                    compress(&dir, &stop)
                })
            })?);
        }
        Ok(())
    })();
    let rt = started.and_then(|()| {
        Ok(tokio::runtime::Builder::new_multi_thread()
            .thread_name("dash")
            .enable_all()
            .build()?)
    });
    let rt = match rt {
        Ok(rt) => rt,
        Err(e) => {
            let _ = shutdown(stages, &args, &process, &outcomes, None);
            return Err(e);
        }
    };

    let hook: ingest_dash::HealthHook = Arc::new(move || {
        let snap = |s: &Shared| {
            let s = s.lock().unwrap_or_else(|e| e.into_inner()).clone();
            serde_json::to_value(s).unwrap_or_default()
        };
        serde_json::json!({
            "fetch": snap(&fetch_st),
            "process": snap(&process_st),
            "batch": snap(&batch_st),
            "value": snap(&value_st),
            "route": snap(&route_st),
            "events": snap(&events_st),
            "backfill": snap(&backfill_st),
            "compress": snap(&compress_st),
        })
    });
    let (fire, fired) = tokio::sync::oneshot::channel::<()>();
    let dash = rt.spawn(ingest_dash::serve(
        args.dash_args(),
        async move {
            let _ = fired.await;
        },
        Some(hook),
    ));

    while main.sleep(Duration::from_millis(200)) {
        if dash.is_finished() {
            break;
        }
    }
    if main.is_set() {
        info!(
            "stopping: fetch, then process, batch, value, route and events (draining), then backfill and compress, then dash"
        );
    } else {
        error!("dashboard stopped; stopping the other stages");
    }
    shutdown(stages, &args, &process, &outcomes, Some((rt, dash, fire)))
}

/// Creates the database before the dashboard opens its pool on it, and stores process's
/// options before any stage starts, so backfill's first pass uses the same filter.
fn prepare_db(args: &RunArgs) -> Result<()> {
    if let Some(parent) = args.db.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let conn = ingest_process::db::open(&args.db)?;
    ingest_process::record_options(&conn, &args.process_args())?;
    Ok(())
}

/// What `shutdown` needs to say how process ended.
struct ProcessWatch {
    status: Shared,
    /// Set by each process run that returns cleanly; cleared when a run starts.
    outcome: Arc<Mutex<Option<Outcome>>>,
}

/// How the last run of each side stage ended: set by each run that returns cleanly, cleared when
/// a run starts.
#[derive(Default)]
struct Outcomes {
    batch: Arc<Mutex<Option<ingest_batch::RunOutcome>>>,
    value: Arc<Mutex<Option<ingest_value::RunOutcome>>>,
    route: Arc<Mutex<Option<ingest_route::RunOutcome>>>,
    events: Arc<Mutex<Option<ingest_events::RunOutcome>>>,
}

type Dash = (
    tokio::runtime::Runtime,
    tokio::task::JoinHandle<Result<()>>,
    tokio::sync::oneshot::Sender<()>,
);

/// Stops `stages` in order (process, batch, value, route and events together), then the dashboard,
/// under the 15 s limit. Returns the dashboard's result.
fn shutdown(
    stages: Vec<Stage>,
    args: &RunArgs,
    process: &ProcessWatch,
    outcomes: &Outcomes,
    dash: Option<Dash>,
) -> Result<()> {
    let mut names: Vec<&'static str> = stages.iter().map(|s| s.name).collect();
    if dash.is_some() {
        names.push("dash");
    }
    let still = Arc::new(Mutex::new(names));
    let (done, wait) = mpsc::channel::<()>();
    {
        let still = still.clone();
        std::thread::Builder::new()
            .name("shutdown".into())
            .spawn(move || {
                if let Err(mpsc::RecvTimeoutError::Timeout) = wait.recv_timeout(SHUTDOWN_LIMIT) {
                    let names = still.lock().unwrap_or_else(|e| e.into_inner()).join(", ");
                    error!("shutdown timed out; still running: {names}");
                    std::process::exit(1);
                }
            })?;
    }
    let finished = |name: &str| {
        still
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|n| *n != name);
    };

    // Batch, value, route and events drain alongside process, so all five are asked to stop together.
    let with_process: Vec<_> = stages
        .iter()
        .filter(|s| matches!(s.name, "batch" | "value" | "route" | "events"))
        .map(|s| s.stop.clone())
        .collect();
    for stage in stages {
        // Process's state when asked to stop: restarting means it was not draining.
        let state_before = snapshot(&process.status).state;
        stage.stop.request();
        if stage.name == "process" {
            for s in &with_process {
                s.request();
            }
        }
        if stage.handle.join().is_err() {
            error!("{} thread panicked", stage.name);
        }
        finished(stage.name);
        if stage.name == "batch" {
            match *outcomes.batch.lock().unwrap_or_else(|e| e.into_inner()) {
                Some(o) if o.at_end => info!("batch drained to {}", seq_text(o.last)),
                Some(o) => warn!("batch stopped at {}: drain limit reached", seq_text(o.last)),
                None => warn!("batch was not running cleanly at shutdown"),
            }
        }
        if stage.name == "value" {
            match *outcomes.value.lock().unwrap_or_else(|e| e.into_inner()) {
                Some(o) if o.at_end => info!("value drained to {}", seq_text(o.last)),
                Some(o) => warn!("value stopped at {}: drain limit reached", seq_text(o.last)),
                None => warn!("value was not running cleanly at shutdown"),
            }
        }
        if stage.name == "route" {
            match *outcomes.route.lock().unwrap_or_else(|e| e.into_inner()) {
                Some(o) if o.at_end => info!("route drained to {}", seq_text(o.last)),
                Some(o) => warn!("route stopped at {}: drain limit reached", seq_text(o.last)),
                None => warn!("route was not running cleanly at shutdown"),
            }
        }
        if stage.name == "events" {
            match *outcomes.events.lock().unwrap_or_else(|e| e.into_inner()) {
                Some(o) if o.at_end => info!("events drained to {}", seq_text(o.last)),
                Some(o) => warn!(
                    "events stopped at {}: drain limit reached",
                    seq_text(o.last)
                ),
                None => warn!("events was not running cleanly at shutdown"),
            }
        }
        if stage.name == "process" {
            let outcome = *process.outcome.lock().unwrap_or_else(|e| e.into_inner());
            let mut status = snapshot(&process.status);
            status.state = state_before;
            let db_last = match outcome {
                Some(o) => o.last,
                None => db_position(args).unwrap_or_else(|e| {
                    warn!("cannot read process's position: {e:#}");
                    None
                }),
            };
            // Fetch has stopped, so the log's lock is free. Only needed when not drained.
            let log_last = if outcome.is_some_and(|o| o.at_end) {
                db_last
            } else {
                LogWriter::open(&args.log_dir)
                    .map(|w| w.last_seq())
                    .unwrap_or_else(|e| {
                        warn!("cannot read the log's last ledger: {e}");
                        None
                    })
            };
            let report = process_report(outcome, &status, db_last, log_last);
            if outcome.is_some_and(|o| o.at_end) {
                info!("{report}");
            } else {
                warn!("{report}");
            }
        }
    }

    let result = match dash {
        Some((rt, handle, fire)) => {
            let _ = fire.send(());
            let r = match rt.block_on(handle) {
                Ok(r) => r,
                Err(e) => Err(anyhow::anyhow!("dashboard task failed: {e}")),
            };
            rt.shutdown_timeout(Duration::from_secs(1));
            finished("dash");
            r
        }
        None => Ok(()),
    };
    let _ = done.send(());
    result
}

/// The last ledger process committed.
fn db_position(args: &RunArgs) -> Result<Option<u32>> {
    let conn = ingest_process::db::open(&args.db)?;
    Ok(ingest_process::db::load_position(&conn)?.1)
}

fn snapshot(s: &Shared) -> Status {
    s.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn seq_text(seq: Option<u32>) -> String {
    seq.map_or_else(|| "nothing".to_owned(), |s| s.to_string())
}

/// The shutdown line for process. `outcome` is what its last run returned (`None`: it did not
/// return cleanly, or was not running); `status` has the state it was in when stop was
/// requested. "drained" only when the log was read to its end.
fn process_report(
    outcome: Option<Outcome>,
    status: &Status,
    db_last: Option<u32>,
    log_last: Option<u32>,
) -> String {
    match outcome {
        Some(Outcome {
            last: None,
            at_end: true,
        }) => "process drained to nothing (empty database)".to_owned(),
        Some(Outcome { last, at_end: true }) => format!("process drained to {}", seq_text(last)),
        Some(Outcome {
            last,
            at_end: false,
        }) => format!(
            "process stopped at {} (log at {}): drain limit reached",
            seq_text(last),
            seq_text(log_last)
        ),
        None => {
            let state = serde_json::to_value(status.state)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default();
            let error = status
                .last_error
                .as_deref()
                .map(|e| format!(", last error: {e}"))
                .unwrap_or_default();
            format!(
                "process was not running cleanly at shutdown ({state}{error}); stopped at {} \
                 (log at {})",
                seq_text(db_last),
                seq_text(log_last)
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        run: RunArgs,
    }

    #[test]
    fn parse_every_accepts_units() {
        assert_eq!(parse_every("30s").unwrap(), Duration::from_secs(30));
        assert_eq!(parse_every("10m").unwrap(), Duration::from_secs(600));
        assert_eq!(parse_every("1h").unwrap(), Duration::from_secs(3600));
        for bad in ["0m", "10", "m", "-1s", "", "1d", "1.5h"] {
            assert!(parse_every(bad).is_err(), "{bad:?} accepted");
        }
    }

    fn status(state: State, last_error: Option<&str>) -> Status {
        let mut s = Status::new(state);
        s.last_error = last_error.map(str::to_owned);
        s
    }

    #[test]
    fn process_report_says_drained_only_at_the_end_of_the_log() {
        let ok = status(State::Running, None);
        let done = |last, at_end| Some(Outcome { last, at_end });
        assert_eq!(
            process_report(done(Some(1200), true), &ok, Some(1200), Some(1200)),
            "process drained to 1200"
        );
        assert_eq!(
            process_report(done(None, true), &ok, None, None),
            "process drained to nothing (empty database)"
        );
        assert_eq!(
            process_report(done(Some(900), false), &ok, Some(900), Some(1200)),
            "process stopped at 900 (log at 1200): drain limit reached"
        );
    }

    #[test]
    fn process_report_names_an_unclean_stage() {
        let restarting = status(State::Restarting, Some("database is locked"));
        let r = process_report(None, &restarting, Some(900), Some(1200));
        assert_eq!(
            r,
            "process was not running cleanly at shutdown (restarting, last error: database is \
             locked); stopped at 900 (log at 1200)"
        );
        assert!(!r.contains("drained"));
        // Running when stopped, but failed while draining.
        let r = process_report(
            None,
            &status(State::Running, Some("panic: boom")),
            None,
            Some(5),
        );
        assert_eq!(
            r,
            "process was not running cleanly at shutdown (running, last error: panic: boom); \
             stopped at nothing (log at 5)"
        );
    }

    /// Backfill reads the stored options at the start of its first pass, which may come before
    /// process has started: `run` stores them before any stage.
    #[test]
    fn prepare_db_stores_the_process_options() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("d/ingest.sqlite");
        let a = Cli::try_parse_from([
            "run",
            "--db",
            db.to_str().unwrap(),
            "--types",
            "Payment,OfferCreate",
            "--store-json",
        ])
        .unwrap()
        .run;
        prepare_db(&a).unwrap();
        let conn = ingest_process::db::open(&db).unwrap();
        let o = ingest_process::db::load_options(&conn).unwrap();
        assert!(o.store_json);
        assert_eq!(
            o.types.into_iter().collect::<Vec<_>>(),
            ["OfferCreate", "Payment"]
        );

        let bad = Cli::try_parse_from(["run", "--db", db.to_str().unwrap(), "--types", "Paymnet"])
            .unwrap()
            .run;
        assert!(
            prepare_db(&bad).is_err(),
            "a typo in --types must fail at startup"
        );
    }

    #[test]
    fn run_args_defaults_match_stages() {
        let a = Cli::try_parse_from(["run"]).unwrap().run;
        assert_eq!(a.log_dir, PathBuf::from("data/log"));
        assert_eq!(a.db, PathBuf::from("data/ingest.sqlite"));
        assert_eq!(a.listen, "127.0.0.1:8080");
        assert_eq!(a.rpc, "http://127.0.0.1:5005");
        assert_eq!(a.backfill_every, None);
        assert_eq!(a.dash_poll_ms, 250);
        assert!(a.backfill_args().is_none());
        assert_eq!(a.batch_db, PathBuf::from("data/batch.sqlite"));
        assert!(!a.no_batch);
        assert_eq!(a.value_db, PathBuf::from("data/value.sqlite"));
        assert!(!a.no_value);
        assert_eq!(a.route_db, PathBuf::from("data/route.sqlite"));
        assert!(!a.no_route);
        assert_eq!(a.events_db, PathBuf::from("data/events.sqlite"));
        assert!(!a.no_events);
        assert!(!a.compress_log, "removes files, so only when asked for");
        assert_eq!(a.process_args().keep_days, None);
        assert_eq!(a.batch_args().unwrap().keep_days, None);
        let a = Cli::try_parse_from(["run", "--keep-days", "3"])
            .unwrap()
            .run;
        assert_eq!(a.process_args().keep_days, Some(3));
        assert_eq!(a.batch_args().unwrap().keep_days, Some(3));
        assert!(Cli::try_parse_from(["run", "--keep-days", "0"]).is_err());
    }

    #[test]
    fn batch_args_follow_and_share_batch_size() {
        let a = Cli::try_parse_from(["run", "--batch", "50"]).unwrap().run;
        let b = a.batch_args().unwrap();
        assert_eq!(b.batch, 50);
        assert!(b.follow);
        assert_eq!(b.db, PathBuf::from("data/batch.sqlite"));
        assert_eq!(b.log_dir, a.log_dir);
        assert_eq!(a.dash_args().batch_db, a.batch_db);
        let a = Cli::try_parse_from(["run", "--no-batch"]).unwrap().run;
        assert!(a.batch_args().is_none());
    }

    #[test]
    fn value_args_follow_and_share_batch_size() {
        let a = Cli::try_parse_from(["run", "--batch", "50"]).unwrap().run;
        let v = a.value_args().unwrap();
        assert_eq!(v.batch, 50);
        assert!(v.follow);
        assert_eq!(v.db, PathBuf::from("data/value.sqlite"));
        assert_eq!(v.log_dir, a.log_dir);
        assert_eq!(a.dash_args().value_db, a.value_db);
        let a = Cli::try_parse_from(["run", "--no-value"]).unwrap().run;
        assert!(a.value_args().is_none());
    }

    #[test]
    fn route_args_follow_and_share_batch_size() {
        let a = Cli::try_parse_from(["run", "--batch", "50"]).unwrap().run;
        let r = a.route_args().unwrap();
        assert_eq!(r.batch, 50);
        assert!(r.follow);
        assert_eq!(r.db, PathBuf::from("data/route.sqlite"));
        assert_eq!(r.log_dir, a.log_dir);
        assert_eq!(a.dash_args().route_db, a.route_db);
        let a = Cli::try_parse_from(["run", "--no-route"]).unwrap().run;
        assert!(a.route_args().is_none());
    }

    #[test]
    fn events_args_follow_and_share_batch_size() {
        let a = Cli::try_parse_from(["run", "--batch", "50"]).unwrap().run;
        let r = a.events_args().unwrap();
        assert_eq!(r.batch, 50);
        assert!(r.follow);
        assert_eq!(r.db, PathBuf::from("data/events.sqlite"));
        assert_eq!(r.log_dir, a.log_dir);
        assert_eq!(a.dash_args().events_db, a.events_db);
        let a = Cli::try_parse_from(["run", "--no-events"]).unwrap().run;
        assert!(a.events_args().is_none());
    }
}
