use clap::Parser;
use ingest_log::Stop;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(flatten)]
    args: ingest_fetch::Args,
}

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let cli = Cli::parse();
    let stop = Stop::new();
    stop.on_signals()?;
    ingest_fetch::run(&cli.args, &stop)
}
