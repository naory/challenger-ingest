//! Live event stream: a poller thread watches the database and broadcasts to SSE clients.

use crate::db;
use crate::model::{Bucket, LedgerRow};
use crate::snapshot::{ledger_row, minute_bucket, SnapshotCache, LEDGER_COLS};
use crate::AppState;
use anyhow::Result;
use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{
        sse::{self, Sse},
        IntoResponse, Response,
    },
};
use rusqlite::Connection;
use serde::Serialize;
use std::collections::HashMap;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, watch};
use tokio::time::{interval_at, Instant, MissedTickBehavior};
use tokio_stream::wrappers::{
    errors::BroadcastStreamRecvError, BroadcastStream, IntervalStream, WatchStream,
};
use tokio_stream::{Stream, StreamExt};

/// Most ledgers read per poll, and most replayed for a `Last-Event-ID`.
const BATCH: u32 = 256;
/// Events buffered per client before it lags and is told to resync.
const CHANNEL_CAPACITY: usize = 1024;

/// One message on `/api/events`.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Ledger { ledger: LedgerRow, minute: Bucket },
    Gap { seq: u32 },
    Heartbeat { server_time: i64 },
    Resync,
}

/// `data:` of a `ledger` event: the row's fields plus its minute bucket.
#[derive(Serialize)]
struct LedgerData<'a> {
    #[serde(flatten)]
    ledger: &'a LedgerRow,
    minute: &'a Bucket,
}

impl Event {
    /// SSE `event:` name, `id:` and `data:` JSON.
    fn wire(&self) -> (&'static str, Option<u32>, String) {
        let json = |v: serde_json::Result<String>| v.expect("event serializes");
        match self {
            Event::Ledger { ledger, minute } => (
                "ledger",
                Some(ledger.seq),
                json(serde_json::to_string(&LedgerData { ledger, minute })),
            ),
            Event::Gap { seq } => ("gap", None, serde_json::json!({ "seq": seq }).to_string()),
            Event::Heartbeat { server_time } => (
                "heartbeat",
                None,
                serde_json::json!({ "server_time": server_time }).to_string(),
            ),
            Event::Resync => ("resync", None, "{}".to_string()),
        }
    }

    fn to_sse(&self) -> sse::Event {
        let (name, id, data) = self.wire();
        let ev = sse::Event::default().event(name).data(data);
        match id {
            Some(id) => ev.id(id.to_string()),
            None => ev,
        }
    }
}

/// Fans events out to the connected clients.
pub struct EventHub {
    tx: broadcast::Sender<Arc<Event>>,
    clients: AtomicUsize,
    max_clients: usize,
    heartbeat: Duration,
    /// Becomes `true` on server shutdown; every client stream then ends.
    shutdown: watch::Sender<bool>,
}

impl EventHub {
    pub const HEARTBEAT: Duration = Duration::from_secs(15);

    pub fn new(max_clients: usize) -> EventHub {
        EventHub::with_heartbeat(max_clients, EventHub::HEARTBEAT)
    }

    /// A hub whose clients get a heartbeat every `heartbeat` (tests use a short one).
    pub fn with_heartbeat(max_clients: usize, heartbeat: Duration) -> EventHub {
        EventHub {
            tx: broadcast::channel(CHANNEL_CAPACITY).0,
            clients: AtomicUsize::new(0),
            max_clients,
            heartbeat,
            shutdown: watch::channel(false).0,
        }
    }

    /// Ends every open event stream, and any opened later, so a graceful shutdown can finish.
    pub fn shutdown(&self) {
        self.shutdown.send_replace(true);
    }

    fn send(&self, ev: Event) {
        // An error only means nobody is listening.
        let _ = self.tx.send(Arc::new(ev));
    }

    /// Takes a client slot, or `None` when `max_clients` are connected.
    fn join(self: &Arc<Self>) -> Option<ClientSlot> {
        self.clients
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < self.max_clients).then_some(n + 1)
            })
            .ok()?;
        Some(ClientSlot(self.clone()))
    }
}

/// A connected client; frees its slot when the stream is dropped.
struct ClientSlot(Arc<EventHub>);

impl Drop for ClientSlot {
    fn drop(&mut self) {
        self.0.clients.fetch_sub(1, Ordering::AcqRel);
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// `Ledger` events for `rows`, each with its minute bucket (computed once per minute).
fn ledger_events(conn: &Connection, rows: Vec<LedgerRow>) -> Result<Vec<Event>> {
    let mut minutes: HashMap<i64, Bucket> = HashMap::new();
    rows.into_iter()
        .map(|ledger| {
            let m = ledger.close_time - ledger.close_time.rem_euclid(60);
            let minute = match minutes.get(&m) {
                Some(b) => b.clone(),
                None => {
                    let b = minute_bucket(conn, m)?;
                    minutes.insert(m, b.clone());
                    b
                }
            };
            Ok(Event::Ledger { ledger, minute })
        })
        .collect()
}

/// Up to `BATCH` ledgers with `seq > after`, ascending.
fn ledgers_after(conn: &Connection, after: u32) -> Result<Vec<LedgerRow>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {LEDGER_COLS} FROM ledgers WHERE seq > ?1 ORDER BY seq LIMIT ?2"
    ))?;
    let rows = stmt.query_map([after, BATCH], ledger_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// What the poller has already seen.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Cursor {
    last_seq: u32,
    last_gap: u32,
    count: i64,
    max_seq: u32,
}

impl Cursor {
    /// `(count(*), max(seq))` of `ledgers`; a change means the snapshot may be stale.
    fn ledger_stats(conn: &Connection) -> Result<(i64, u32)> {
        Ok(conn.query_row(
            "SELECT count(*), coalesce(max(seq), 0) FROM ledgers",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    fn read(conn: &Connection) -> Result<Cursor> {
        let (count, max_seq) = Cursor::ledger_stats(conn)?;
        let last_gap =
            conn.query_row("SELECT coalesce(max(seq), 0) FROM gaps", [], |r| r.get(0))?;
        Ok(Cursor {
            last_seq: max_seq,
            last_gap,
            count,
            max_seq,
        })
    }
}

struct Poller {
    path: PathBuf,
    conn: Option<Connection>,
    /// `None` until the database has been read once; nothing before that is announced.
    cursor: Option<Cursor>,
}

impl Poller {
    fn new(path: PathBuf) -> Poller {
        let mut p = Poller {
            path,
            conn: None,
            cursor: None,
        };
        if let Err(e) = p.init() {
            log::warn!("event poller: {e:#}; retrying");
            p.conn = None;
        }
        p
    }

    fn conn(&mut self) -> Result<&Connection> {
        if self.conn.is_none() {
            self.conn = Some(db::open_ro(&self.path)?);
        }
        Ok(self.conn.as_ref().expect("just opened"))
    }

    fn init(&mut self) -> Result<()> {
        let cursor = Cursor::read(self.conn()?)?;
        self.cursor = Some(cursor);
        Ok(())
    }

    /// One poll: announce new ledgers and gaps, and invalidate the cache on any change.
    fn tick(&mut self, hub: &EventHub, cache: &SnapshotCache) -> Result<()> {
        let Some(cur) = self.cursor else {
            return self.init();
        };
        let conn = self.conn()?;
        let (count, max_seq) = Cursor::ledger_stats(conn)?;
        let rows = ledgers_after(conn, cur.last_seq)?;
        let gaps: Vec<u32> = {
            let mut stmt =
                conn.prepare_cached("SELECT seq FROM gaps WHERE seq > ?1 ORDER BY seq LIMIT ?2")?;
            let rows = stmt.query_map([cur.last_gap, BATCH], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let next = Cursor {
            last_seq: rows.last().map_or(cur.last_seq, |r| r.seq),
            last_gap: gaps.last().copied().unwrap_or(cur.last_gap),
            count,
            max_seq,
        };
        if next == cur {
            return Ok(());
        }
        let events = ledger_events(conn, rows)?;
        // Before the events go out, so a client reacting to one never gets a stale snapshot.
        cache.invalidate();
        for ev in events {
            hub.send(ev);
        }
        for seq in gaps {
            hub.send(Event::Gap { seq });
        }
        self.cursor = Some(next);
        Ok(())
    }
}

/// Watches the database every `poll` on its own thread and its own read-only connection.
/// A failed poll is logged and retried on the next tick. The thread ends once nothing but it
/// holds `hub`.
pub fn spawn_poller(
    db_path: PathBuf,
    hub: Arc<EventHub>,
    cache: Arc<SnapshotCache>,
    poll: Duration,
) -> std::thread::JoinHandle<()> {
    // Read the starting point before returning, so nothing written afterwards is missed.
    let mut poller = Poller::new(db_path);
    std::thread::Builder::new()
        .name("event-poller".into())
        .spawn(move || {
            while Arc::strong_count(&hub) > 1 {
                if let Err(e) = poller.tick(&hub, &cache) {
                    log::warn!("event poller: {e:#}; retrying");
                    poller.conn = None;
                }
                std::thread::sleep(poll);
            }
        })
        .expect("spawn event poller")
}

/// The events for a client: `replay` first, then live events (skipping ledgers up to
/// `skip_through`, which the replay covered) merged with heartbeats. A lagging client gets
/// `Resync`. The stream ends when `shutdown` becomes `true`.
fn live(
    rx: broadcast::Receiver<Arc<Event>>,
    replay: Vec<Arc<Event>>,
    skip_through: u32,
    heartbeat: Duration,
    shutdown: watch::Receiver<bool>,
) -> impl Stream<Item = Arc<Event>> {
    let events = BroadcastStream::new(rx).filter_map(move |r| match r {
        Ok(ev) => match &*ev {
            Event::Ledger { ledger, .. } if ledger.seq <= skip_through => None,
            _ => Some(ev),
        },
        Err(BroadcastStreamRecvError::Lagged(_)) => Some(Arc::new(Event::Resync)),
    });
    let mut beat = interval_at(Instant::now() + heartbeat, heartbeat);
    beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let beats = IntervalStream::new(beat).map(|_| {
        Arc::new(Event::Heartbeat {
            server_time: unix_now(),
        })
    });
    // `None` marks shutdown; the stream ends there. `WatchStream` yields the current value
    // first, so a client arriving after shutdown ends at once.
    let stop = WatchStream::new(shutdown)
        .filter(|&down| down)
        .map(|_| None);
    tokio_stream::iter(replay)
        .chain(events.merge(beats))
        .map(Some)
        .merge(stop)
        .take_while(Option::is_some)
        .filter_map(|ev| ev)
}

/// Ledgers after `after` to replay, or `None` (resync) when there are more than `BATCH` or
/// `after` is beyond the tip (the client saw a different database).
fn replay(conn: &Connection, after: u32) -> Result<Option<Vec<Event>>> {
    let (n, tip): (u32, u32) = conn.query_row(
        "SELECT (SELECT count(*) FROM ledgers WHERE seq > ?1), \
                (SELECT coalesce(max(seq), 0) FROM ledgers)",
        [after],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if n > BATCH || after > tip {
        return Ok(None);
    }
    Ok(Some(ledger_events(conn, ledgers_after(conn, after)?)?))
}

/// `GET /api/events`: server-sent events. With `Last-Event-ID: n`, ledgers after `n` are
/// replayed first when there are at most 256 of them, otherwise the stream opens with `resync`.
pub async fn api_events(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let Some(slot) = state.events.join() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "5")],
            "too many event-stream clients",
        )
            .into_response();
    };
    // Subscribe before reading the replay so nothing falls between the two.
    let rx = state.events.tx.subscribe();
    let last_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u32>().ok());
    let (replayed, skip_through) = match last_id {
        None => (Vec::new(), 0),
        Some(n) => {
            let st = state.clone();
            let res = tokio::task::spawn_blocking(move || replay(&*st.pool.get()?, n)).await;
            match res {
                Ok(Ok(Some(evs))) => (evs, n),
                Ok(Ok(None)) => (vec![Event::Resync], 0),
                Ok(Err(e)) => {
                    log::warn!("event replay after {n}: {e:#}");
                    (vec![Event::Resync], 0)
                }
                Err(e) => {
                    log::warn!("event replay after {n}: {e}");
                    (vec![Event::Resync], 0)
                }
            }
        }
    };
    let skip_through = replayed.iter().fold(skip_through, |m, ev| match ev {
        Event::Ledger { ledger, .. } => m.max(ledger.seq),
        _ => m,
    });
    let replayed = replayed.into_iter().map(Arc::new).collect();
    let stream = live(
        rx,
        replayed,
        skip_through,
        state.events.heartbeat,
        state.events.shutdown.subscribe(),
    )
    .map(move |ev| {
        let _slot = &slot;
        Ok::<_, Infallible>(ev.to_sse())
    });
    ([("x-accel-buffering", "no")], Sse::new(stream)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::tests::{write_db, LedgerSpec, TxSpec};
    use std::io::{BufRead, BufReader, Read};
    use std::net::SocketAddr;
    use std::time::Instant;
    use tokio_stream::StreamExt;

    const NO_TXS: TxSpec = &[];

    struct Server {
        addr: SocketAddr,
        path: PathBuf,
        _dir: tempfile::TempDir,
        state: Arc<AppState>,
    }

    /// A database with `ledgers`, a hub, the poller and the router served on 127.0.0.1:0.
    async fn server(ledgers: &[LedgerSpec<'_>], max_clients: usize) -> Server {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.sqlite");
        write_db(&path, ledgers, &[]);
        let hub = Arc::new(EventHub::with_heartbeat(
            max_clients,
            Duration::from_millis(200),
        ));
        let state = Arc::new(AppState::new(path.clone(), hub.clone()).unwrap());
        spawn_poller(
            path.clone(),
            hub,
            state.snapshots.clone(),
            Duration::from_millis(20),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = crate::http::router(state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        Server {
            addr,
            path,
            _dir: dir,
            state,
        }
    }

    fn ledgers(seqs: std::ops::RangeInclusive<u32>) -> Vec<LedgerSpec<'static>> {
        seqs.map(|s| (s, 600 + i64::from(s - 1000) * 4, "light", true, NO_TXS))
            .collect()
    }

    fn agent() -> ureq::Agent {
        ureq::AgentBuilder::new()
            .timeout_read(Duration::from_secs(5))
            .build()
    }

    #[derive(Debug)]
    struct Ev {
        event: String,
        id: Option<String>,
        data: serde_json::Value,
    }

    struct Client {
        resp_headers: Vec<(String, String)>,
        status: u16,
        r: BufReader<Box<dyn Read + Send + Sync>>,
    }

    fn connect(addr: SocketAddr, last_id: Option<u32>) -> Result<Client, Box<ureq::Error>> {
        let mut req = agent().get(&format!("http://{addr}/api/events"));
        if let Some(id) = last_id {
            req = req.set("Last-Event-ID", &id.to_string());
        }
        let resp = req.call().map_err(Box::new)?;
        let resp_headers = resp
            .headers_names()
            .into_iter()
            .map(|n| {
                let v = resp.header(&n).unwrap_or("").to_string();
                (n, v)
            })
            .collect();
        Ok(Client {
            resp_headers,
            status: resp.status(),
            r: BufReader::new(resp.into_reader()),
        })
    }

    impl Client {
        fn header(&self, name: &str) -> Option<&str> {
            self.resp_headers
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }

        /// The next event, heartbeats included.
        fn next_any(&mut self) -> Ev {
            let (mut event, mut id, mut data) = (String::new(), None, String::new());
            loop {
                let mut line = String::new();
                let n = self.r.read_line(&mut line).expect("read event");
                assert!(n > 0, "stream ended");
                let line = line.trim_end_matches(['\r', '\n']);
                if line.is_empty() {
                    if event.is_empty() && data.is_empty() {
                        continue;
                    }
                    return Ev {
                        event,
                        id,
                        data: serde_json::from_str(&data).expect("json data"),
                    };
                }
                if let Some(v) = line.strip_prefix("event:") {
                    event = v.trim_start().to_string();
                } else if let Some(v) = line.strip_prefix("id:") {
                    id = Some(v.trim_start().to_string());
                } else if let Some(v) = line.strip_prefix("data:") {
                    data.push_str(v.trim_start());
                }
            }
        }

        /// The next event that is not a heartbeat.
        fn next(&mut self) -> Ev {
            loop {
                let ev = self.next_any();
                if ev.event != "heartbeat" {
                    return ev;
                }
            }
        }
    }

    async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        tokio::task::spawn_blocking(f).await.unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn new_ledgers_arrive_in_order() {
        let s = server(&[], 10).await;
        let (addr, path) = (s.addr, s.path.clone());
        blocking(move || {
            let mut c = connect(addr, None).unwrap();
            write_db(
                &path,
                &[
                    (1001, 600, "light", true, NO_TXS),
                    (1002, 604, "backfill", true, NO_TXS),
                ],
                &[],
            );
            for seq in [1001, 1002] {
                let ev = c.next();
                assert_eq!(ev.event, "ledger", "{ev:?}");
                assert_eq!(ev.id.as_deref(), Some(seq.to_string().as_str()));
                assert_eq!(ev.data["seq"], seq);
                assert_eq!(ev.data["hash"], format!("H{seq}"));
                assert!(ev.data["close_time"].is_i64());
                assert!(ev.data["tx_count"].is_u64());
                assert!(ev.data["source"].is_string());
                assert_eq!(ev.data["minute"]["t"], 600);
                assert!(ev.data["minute"]["expected"].as_u64().unwrap() >= 1);
            }
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn gap_event_is_sent() {
        let s = server(&ledgers(1000..=1000), 10).await;
        let (addr, path) = (s.addr, s.path.clone());
        blocking(move || {
            let mut c = connect(addr, None).unwrap();
            write_db(&path, &[], &[1005]);
            let ev = c.next();
            assert_eq!(ev.event, "gap");
            assert_eq!(ev.id, None);
            assert_eq!(ev.data, serde_json::json!({ "seq": 1005 }));
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn last_event_id_replays_recent() {
        let s = server(&ledgers(1001..=1005), 10).await;
        let (addr, path) = (s.addr, s.path.clone());
        blocking(move || {
            let mut c = connect(addr, Some(1002)).unwrap();
            for seq in [1003, 1004, 1005] {
                let ev = c.next();
                assert_eq!(ev.event, "ledger");
                assert_eq!(ev.id.as_deref(), Some(seq.to_string().as_str()));
                assert!(ev.data["minute"]["expected"].as_u64().unwrap() >= 1);
            }
            // Live events continue after the replay, without repeating it.
            write_db(&path, &ledgers(1006..=1006), &[]);
            assert_eq!(c.next().id.as_deref(), Some("1006"));
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn last_event_id_too_old_resyncs() {
        let s = server(&ledgers(1001..=1400), 10).await;
        let addr = s.addr;
        blocking(move || {
            let mut c = connect(addr, Some(1001)).unwrap();
            assert_eq!(c.next_any().event, "resync");
            // An id beyond the tip comes from another database: resync too.
            let mut c = connect(addr, Some(5000)).unwrap();
            assert_eq!(c.next_any().event, "resync");
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn events_response_disables_proxy_buffering() {
        let s = server(&[], 10).await;
        let addr = s.addr;
        blocking(move || {
            let c = connect(addr, None).unwrap();
            assert_eq!(c.status, 200);
            assert_eq!(c.header("x-accel-buffering"), Some("no"));
            assert_eq!(c.header("cache-control"), Some("no-cache"));
            assert!(c
                .header("content-type")
                .unwrap()
                .starts_with("text/event-stream"));
            assert_eq!(c.header("content-encoding"), None);
            assert_eq!(c.header("x-content-type-options"), Some("nosniff"));
            assert_eq!(c.header("referrer-policy"), Some("no-referrer"));
            assert!(c.header("content-security-policy").is_some());
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn heartbeat_is_sent() {
        let s = server(&[], 10).await;
        let addr = s.addr;
        blocking(move || {
            let mut c = connect(addr, None).unwrap();
            let ev = c.next_any();
            assert_eq!(ev.event, "heartbeat");
            assert!(ev.data["server_time"].as_i64().unwrap() > 1_700_000_000);
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn max_clients_returns_503() {
        let s = server(&[], 1).await;
        let addr = s.addr;
        blocking(move || {
            let first = connect(addr, None).unwrap();
            match connect(addr, None).map_err(|e| *e) {
                Err(ureq::Error::Status(503, r)) => {
                    assert_eq!(r.header("retry-after"), Some("5"));
                }
                Err(e) => panic!("expected 503, got {e}"),
                Ok(c) => panic!("expected 503, got {}", c.status),
            }
            // The slot is released once the first client goes away.
            drop(first);
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match connect(addr, None).map_err(|e| *e) {
                    Ok(c) => {
                        assert_eq!(c.status, 200);
                        break;
                    }
                    Err(ureq::Error::Status(503, _)) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(e) => panic!("slot not released: {e}"),
                }
            }
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn backfill_below_tip_invalidates_cache() {
        let s = server(
            &[
                (1001, 600, "light", true, NO_TXS),
                (1003, 608, "light", true, NO_TXS),
            ],
            10,
        )
        .await;
        let (addr, path) = (s.addr, s.path.clone());
        blocking(move || {
            let light = || -> u64 {
                let v: serde_json::Value = agent()
                    .get(&format!("http://{addr}/api/snapshot"))
                    .call()
                    .unwrap()
                    .into_json()
                    .unwrap();
                v["coverage"]["ledgers"]["light"].as_u64().unwrap()
            };
            assert_eq!(light(), 2);
            write_db(&path, &[(1002, 604, "light", true, NO_TXS)], &[]);
            let deadline = Instant::now() + Duration::from_secs(3);
            while light() != 3 {
                assert!(Instant::now() < deadline, "snapshot still stale");
                std::thread::sleep(Duration::from_millis(20));
            }
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn poller_survives_query_errors() {
        let s = server(&ledgers(1000..=1000), 10).await;
        let (addr, path) = (s.addr, s.path.clone());
        blocking(move || {
            let mut c = connect(addr, None).unwrap();
            let w = ingest_process::db::open(&path).unwrap();
            w.execute_batch("DROP TABLE gaps").unwrap();
            std::thread::sleep(Duration::from_millis(150));
            // Reopening the writer recreates the table.
            write_db(&path, &ledgers(1001..=1001), &[1003]);
            let ev = c.next();
            assert_eq!(ev.id.as_deref(), Some("1001"), "{ev:?}");
            assert_eq!(c.next().data, serde_json::json!({ "seq": 1003 }));
        })
        .await;
    }

    #[tokio::test]
    async fn lagged_receiver_resyncs() {
        let (tx, rx) = broadcast::channel(4);
        for seq in 0..20 {
            tx.send(Arc::new(Event::Gap { seq })).unwrap();
        }
        let (_stop, stop_rx) = watch::channel(false);
        let mut s = Box::pin(live(rx, Vec::new(), 0, Duration::from_secs(60), stop_rx));
        assert_eq!(*s.next().await.unwrap(), Event::Resync);
        assert_eq!(*s.next().await.unwrap(), Event::Gap { seq: 16 });
    }

    #[tokio::test]
    async fn replay_comes_first_and_is_not_repeated() {
        let (tx, rx) = broadcast::channel(16);
        let row = |seq| LedgerRow {
            seq,
            hash: String::new(),
            close_time: 0,
            tx_count: 0,
            source: "light".into(),
        };
        let ledger = |seq| {
            Arc::new(Event::Ledger {
                ledger: row(seq),
                minute: Bucket::default(),
            })
        };
        tx.send(ledger(5)).unwrap();
        tx.send(ledger(6)).unwrap();
        let (_stop, stop_rx) = watch::channel(false);
        let mut s = Box::pin(live(
            rx,
            vec![ledger(4), ledger(5)],
            5,
            Duration::from_secs(60),
            stop_rx,
        ));
        for seq in [4, 5, 6] {
            assert_eq!(s.next().await.unwrap(), ledger(seq));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn shutdown_ends_open_streams() {
        let s = server(&[], 10).await;
        let (addr, hub) = (s.addr, s.state.events.clone());
        blocking(move || {
            let mut c = connect(addr, None).unwrap();
            assert_eq!(c.next_any().event, "heartbeat");
            let started = Instant::now();
            hub.shutdown();
            // Read to EOF: heartbeats already in flight may still arrive.
            loop {
                let mut line = String::new();
                if c.r
                    .read_line(&mut line)
                    .expect("stream ends, not times out")
                    == 0
                {
                    break;
                }
                assert!(
                    started.elapsed() < Duration::from_secs(1),
                    "stream still open"
                );
            }
            assert!(started.elapsed() < Duration::from_secs(1));
            // A client connecting after shutdown is not held open either.
            let mut late = connect(addr, None).unwrap();
            let mut rest = String::new();
            late.r.read_to_string(&mut rest).unwrap();
            assert_eq!(rest, "");
        })
        .await;
    }

    #[tokio::test]
    async fn live_stream_ends_on_shutdown() {
        let (tx, rx) = broadcast::channel(4);
        let (stop, stop_rx) = watch::channel(false);
        let mut s = Box::pin(live(rx, Vec::new(), 0, Duration::from_millis(10), stop_rx));
        assert!(matches!(*s.next().await.unwrap(), Event::Heartbeat { .. }));
        stop.send_replace(true);
        tx.send(Arc::new(Event::Gap { seq: 1 })).unwrap();
        let end = tokio::time::timeout(Duration::from_secs(1), async {
            while s.next().await.is_some() {}
        })
        .await;
        assert!(end.is_ok(), "stream did not end");
    }

    #[test]
    fn ledger_event_flattens_row() {
        let ev = Event::Ledger {
            ledger: LedgerRow {
                seq: 7,
                hash: "AB".into(),
                close_time: 65,
                tx_count: 3,
                source: "light".into(),
            },
            minute: Bucket {
                t: 60,
                ..Bucket::default()
            },
        };
        let (name, id, data) = ev.wire();
        assert_eq!(name, "ledger");
        assert_eq!(id, Some(7));
        let v: serde_json::Value = serde_json::from_str(&data).unwrap();
        assert_eq!(v["seq"], 7);
        assert_eq!(v["hash"], "AB");
        assert_eq!(v["close_time"], 65);
        assert_eq!(v["tx_count"], 3);
        assert_eq!(v["source"], "light");
        assert_eq!(v["minute"]["t"], 60);
        assert_eq!(Event::Resync.wire(), ("resync", None, "{}".to_string()));
        assert_eq!(
            Event::Heartbeat { server_time: 9 }.wire(),
            ("heartbeat", None, r#"{"server_time":9}"#.to_string())
        );
    }
}
