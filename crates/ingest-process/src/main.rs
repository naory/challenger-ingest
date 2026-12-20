use clap::Parser;
use ingest_log::Stop;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(flatten)]
    args: ingest_process::Args,
}

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let cli = Cli::parse();
    let stop = Stop::new();
    // One-shot modes never check stop: leave them the default exit on signal.
    if cli.args.honours_stop() {
        stop.on_signals()?;
    }
    ingest_process::run(&cli.args, &stop, None)?;
    Ok(())
}
