mod batch;
mod bots;
mod db;
mod events;
mod explorer;
mod http;
mod model;
mod route;
mod side_db;
mod snapshot;
mod unusual;
mod value;
mod value_tokens;

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Returns the per-stage health shown under `stages` in `/healthz`.
pub type HealthHook = Arc<dyn Fn() -> serde_json::Value + Send + Sync>;

/// Application state shared by all handlers.
pub struct AppState {
    pub pool: db::Pool,
    pub snapshots: Arc<snapshot::SnapshotCache>,
    pub events: Arc<events::EventHub>,
    /// The batch tab's source. `new` points it beside the ingest database; `serve_on` replaces
    /// it with `--batch-db`.
    pub batch: batch::BatchApi,
    /// The value stats' source. `new` points it beside the ingest database; `serve_on` replaces
    /// it with `--value-db`.
    pub value: value::ValueApi,
    /// The routes tab's source. `new` points it beside the ingest database; `serve_on` replaces
    /// it with `--route-db`.
    pub route: route::RouteApi,
    /// The Bots tab's source, on the same files as `route` and `batch`.
    pub bots: bots::BotsApi,
    /// The Events tab's source. `new` points it beside the ingest database; `serve_on` replaces
    /// it with `--events-db`.
    pub unusual: unusual::UnusualApi,
    /// The Explorer tab's source: the ingest database, and `--value-db` for each ledger's value.
    pub explorer: explorer::ExplorerApi,
    /// Extra health detail reported under `stages` by `/healthz`.
    pub health: Option<HealthHook>,
}

impl AppState {
    pub fn new(db_path: PathBuf, events: Arc<events::EventHub>) -> anyhow::Result<AppState> {
        Ok(AppState {
            pool: db::Pool::new(&db_path)?,
            snapshots: Arc::default(),
            events,
            // `serve_on` sets the real paths from the `--*-db` options.
            batch: batch::BatchApi::new(&db_path.with_file_name("batch.sqlite")),
            value: value::ValueApi::new(&db_path.with_file_name("value.sqlite")),
            route: route::RouteApi::new(&db_path.with_file_name("route.sqlite")),
            bots: bots::BotsApi::new(
                &db_path.with_file_name("route.sqlite"),
                &db_path.with_file_name("batch.sqlite"),
            ),
            unusual: unusual::UnusualApi::new(&db_path.with_file_name("events.sqlite")),
            explorer: explorer::ExplorerApi::new(&db_path.with_file_name("value.sqlite")),
            health: None,
        })
    }
}

#[derive(clap::Args, Debug, Clone)]
pub struct Args {
    /// SQLite database written by ingest-process.
    #[arg(long, default_value = "data/ingest.sqlite")]
    pub db: PathBuf,
    /// SQLite database written by the batch stage.
    #[arg(long, default_value = "data/batch.sqlite")]
    pub batch_db: PathBuf,
    /// SQLite database written by the value stage.
    #[arg(long, default_value = "data/value.sqlite")]
    pub value_db: PathBuf,
    /// SQLite database written by the route stage.
    #[arg(long, default_value = "data/route.sqlite")]
    pub route_db: PathBuf,
    /// SQLite database written by the events stage.
    #[arg(long, default_value = "data/events.sqlite")]
    pub events_db: PathBuf,
    /// Address to listen on.
    #[arg(long, default_value = "127.0.0.1:8080")]
    pub listen: String,
    /// Maximum concurrent event-stream clients.
    #[arg(long, default_value_t = 200)]
    pub max_clients: usize,
    /// Database poll interval in milliseconds.
    #[arg(long, default_value_t = 250)]
    pub poll_ms: u64,
}

/// Runs the dashboard until `shutdown` resolves.
pub async fn serve(
    args: Args,
    shutdown: impl Future<Output = ()> + Send + 'static,
    health: Option<HealthHook>,
) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(&args.listen).await?;
    serve_on(listener, args, shutdown, health).await
}

/// As [`serve`], on an already bound listener.
pub async fn serve_on(
    listener: tokio::net::TcpListener,
    args: Args,
    shutdown: impl Future<Output = ()> + Send + 'static,
    health: Option<HealthHook>,
) -> anyhow::Result<()> {
    // Opening the pool fails fast with a clear message when the database is missing.
    let hub = Arc::new(events::EventHub::new(args.max_clients));
    let mut state = AppState::new(args.db.clone(), hub.clone())?;
    state.health = health;
    state.batch = batch::BatchApi::new(&args.batch_db);
    state.value = value::ValueApi::new(&args.value_db);
    state.explorer = explorer::ExplorerApi::new(&args.value_db);
    state.route = route::RouteApi::new(&args.route_db);
    state.bots = bots::BotsApi::new(&args.route_db, &args.batch_db);
    state.unusual = unusual::UnusualApi::new(&args.events_db);
    let state = Arc::new(state);
    events::spawn_poller(
        args.db,
        hub.clone(),
        state.snapshots.clone(),
        Duration::from_millis(args.poll_ms.max(1)),
    );
    log::info!("listening on http://{}", listener.local_addr()?);
    axum::serve(listener, http::router(state))
        .with_graceful_shutdown(async move {
            shutdown.await;
            log::info!("shutting down");
            // Open event streams never finish on their own; end them so the drain completes.
            hub.shutdown();
        })
        .await?;
    Ok(())
}

/// Resolves on Ctrl-C or, on unix, SIGTERM. A handler that cannot be installed is logged and
/// never fires, rather than shutting the server down at once.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            log::error!("cannot listen for Ctrl-C: {e}");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let term = async {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(e) => {
                log::error!("cannot listen for SIGTERM: {e}");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = term => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn serve_stops_on_shutdown_future() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.sqlite");
        ingest_process::db::open(&db).unwrap();
        let args = Args {
            db,
            batch_db: dir.path().join("batch.sqlite"),
            value_db: dir.path().join("value.sqlite"),
            route_db: dir.path().join("route.sqlite"),
            events_db: dir.path().join("events.sqlite"),
            listen: "127.0.0.1:0".into(),
            max_clients: 4,
            poll_ms: 50,
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(serve_on(
            listener,
            args,
            async move {
                let _ = rx.await;
            },
            None,
        ));
        tokio::time::sleep(Duration::from_millis(100)).await;
        tx.send(()).unwrap();
        let res = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("serve returns within 2s")
            .unwrap();
        assert!(res.is_ok());
    }
}
