use clap::Parser;

#[derive(Parser)]
#[command(about = "Live dashboard over the ingest-process SQLite database")]
struct Cli {
    #[command(flatten)]
    args: ingest_dash::Args,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let cli = Cli::parse();
    ingest_dash::serve(cli.args, ingest_dash::shutdown_signal(), None).await
}
