//! `challenger-ingest`: every pipeline stage as a subcommand, plus the supervised `run`.

mod run;
mod supervise;

use clap::{Parser, Subcommand};
use ingest_log::Stop;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Append every validated ledger to the log (same flags as `ingest-fetch`).
    Fetch(ingest_fetch::Args),
    /// Decode the log into SQLite (same flags as `ingest-process`).
    Process(ingest_process::Args),
    /// Extract Batch (XLS-56) transactions from the log into `batch.sqlite`.
    Batch(ingest_batch::Args),
    /// Measure paid and traded value from the log into `value.sqlite`.
    Value(ingest_value::Args),
    /// Record how each swap was routed from the log into `route.sqlite`.
    Route(ingest_route::Args),
    /// Record unusual events from the log into `events.sqlite`.
    Events(ingest_events::Args),
    /// Compress the finished files of the log with zstd, and remove the originals.
    Compress(CompressArgs),
    /// Fill gaps from a full-history server (same flags as `ingest-backfill`).
    Backfill(ingest_backfill::Args),
    /// Serve the live dashboard (same flags as `ingest-dash`).
    Dash(ingest_dash::Args),
    /// Run fetch, process, the dashboard and (optionally) backfill under one supervisor.
    Run(run::RunArgs),
}

#[derive(clap::Args)]
struct CompressArgs {
    /// Log directory written by ingest-fetch, which may be running.
    #[arg(long, default_value = "data/log")]
    log_dir: std::path::PathBuf,
}

/// Whether `cmd` gets [`Stop::on_signals`]: only the stages that check stop. One-shot modes
/// keep the default exit on signal. `dash` and `run` install their own handling.
fn handles_signals(cmd: &Cmd) -> bool {
    match cmd {
        Cmd::Fetch(_) => true,
        Cmd::Process(a) => a.honours_stop(),
        Cmd::Batch(_) | Cmd::Value(_) | Cmd::Route(_) | Cmd::Events(_) | Cmd::Compress(_) => true,
        Cmd::Backfill(a) => a.honours_stop(),
        Cmd::Dash(_) | Cmd::Run(_) => false,
    }
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let mut logger =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    if matches!(cli.cmd, Cmd::Run(_)) {
        // Under `run`, every line names its stage thread: fetch, process, backfill or dash.
        logger.format(|buf, rec| {
            use std::io::Write;
            let thread = std::thread::current();
            writeln!(
                buf,
                "[{} {:<5} {} {}] {}",
                buf.timestamp(),
                rec.level(),
                thread.name().unwrap_or("?"),
                rec.target(),
                rec.args()
            )
        });
    }
    logger.init();
    let stop = Stop::new();
    if handles_signals(&cli.cmd) {
        stop.on_signals()?;
    }
    match cli.cmd {
        Cmd::Fetch(args) => ingest_fetch::run(&args, &stop),
        Cmd::Process(args) => {
            ingest_process::run(&args, &stop, None)?;
            Ok(())
        }
        Cmd::Batch(args) => {
            ingest_batch::run(&args, &stop, None)?;
            Ok(())
        }
        Cmd::Value(args) => {
            ingest_value::run(&args, &stop, None)?;
            Ok(())
        }
        Cmd::Route(args) => {
            ingest_route::run(&args, &stop, None)?;
            Ok(())
        }
        Cmd::Events(args) => {
            ingest_events::run(&args, &stop, None)?;
            Ok(())
        }
        Cmd::Compress(args) => run::compress(&args.log_dir, &stop),
        Cmd::Backfill(args) => {
            ingest_backfill::run(&args, &stop)?;
            Ok(())
        }
        Cmd::Dash(args) => tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?
            .block_on(ingest_dash::serve(
                args,
                ingest_dash::shutdown_signal(),
                None,
            )),
        Cmd::Run(args) => run::run(args),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(line.split_whitespace())
    }

    #[test]
    fn subcommands_parse_like_the_old_binaries() {
        for line in [
            "challenger-ingest fetch",
            "challenger-ingest fetch --rpc http://127.0.0.1:5005 --log-dir data/log",
            "challenger-ingest process --log-dir data/log --db data/ingest.sqlite --follow",
            "challenger-ingest process --db data/ingest.sqlite --log-dir data/log --classify-sources",
            "challenger-ingest process --db data/ingest.sqlite --log-dir data/log --rebuild-minutes --backfill-dir data/backfill",
            "challenger-ingest process --types Payment,OfferCreate --store-json",
            "challenger-ingest backfill --list",
            "challenger-ingest backfill",
            "challenger-ingest backfill --db data/ingest.sqlite --archive-dir data/backfill",
            "challenger-ingest backfill --from-archive",
            "challenger-ingest dash --db data/ingest.sqlite --listen 127.0.0.1:8080",
        ] {
            if let Err(e) = parse(line) {
                panic!("`{line}` failed to parse: {e}");
            }
        }
        assert!(parse("challenger-ingest fetch --no-such-flag").is_err());
    }

    #[test]
    fn batch_subcommand_parses() {
        let Cmd::Batch(a) = parse("challenger-ingest batch --follow").unwrap().cmd else {
            panic!("not batch")
        };
        assert!(a.follow);
        assert_eq!(a.log_dir, std::path::PathBuf::from("data/log"));
        assert_eq!(a.db, std::path::PathBuf::from("data/batch.sqlite"));
        assert_eq!(a.batch, 200);
    }

    #[test]
    fn value_subcommand_parses() {
        let Cmd::Value(a) = parse("challenger-ingest value --follow").unwrap().cmd else {
            panic!("not value")
        };
        assert!(a.follow);
        assert_eq!(a.log_dir, std::path::PathBuf::from("data/log"));
        assert_eq!(a.db, std::path::PathBuf::from("data/value.sqlite"));
        assert_eq!(a.batch, 200);
    }

    #[test]
    fn route_subcommand_parses() {
        let Cmd::Route(a) = parse("challenger-ingest route --follow").unwrap().cmd else {
            panic!("not route")
        };
        assert!(a.follow);
        assert_eq!(a.log_dir, std::path::PathBuf::from("data/log"));
        assert_eq!(a.db, std::path::PathBuf::from("data/route.sqlite"));
        assert_eq!(a.batch, 200);
    }

    #[test]
    fn events_subcommand_parses() {
        let Cmd::Events(a) = parse("challenger-ingest events --follow").unwrap().cmd else {
            panic!("not events")
        };
        assert!(a.follow);
        assert_eq!(a.log_dir, std::path::PathBuf::from("data/log"));
        assert_eq!(a.db, std::path::PathBuf::from("data/events.sqlite"));
        assert_eq!(a.batch, 200);
    }

    #[test]
    fn compress_subcommand_parses() {
        let Cmd::Compress(a) = parse("challenger-ingest compress").unwrap().cmd else {
            panic!("not compress")
        };
        assert_eq!(a.log_dir, std::path::PathBuf::from("data/log"));
    }

    #[test]
    fn signal_handler_only_for_modes_that_stop() {
        let handles = |line: &str| handles_signals(&parse(line).unwrap().cmd);
        assert!(handles("challenger-ingest fetch"));
        assert!(handles("challenger-ingest process"));
        assert!(handles("challenger-ingest process --follow"));
        assert!(handles("challenger-ingest batch --follow"));
        assert!(handles("challenger-ingest value --follow"));
        assert!(handles("challenger-ingest route --follow"));
        assert!(handles("challenger-ingest events --follow"));
        assert!(handles("challenger-ingest compress"));
        assert!(handles("challenger-ingest backfill"));
        assert!(!handles("challenger-ingest process --classify-sources"));
        assert!(!handles("challenger-ingest process --rebuild-minutes"));
        assert!(!handles("challenger-ingest backfill --list"));
        assert!(!handles("challenger-ingest backfill --from-archive"));
    }
}
