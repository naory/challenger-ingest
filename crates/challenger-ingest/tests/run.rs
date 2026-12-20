//! End to end: `challenger-ingest run` against a fake light node.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// A JSON-RPC light node whose validated tip starts at 1000 and advances by 1 every 200 ms.
/// A `stalled` node accepts connections but never answers.
fn fake_node(stalled: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let started = Instant::now();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { continue };
            std::thread::spawn(move || {
                if stalled {
                    std::thread::sleep(Duration::from_secs(300));
                } else {
                    let _ = answer(conn, started);
                }
            });
        }
    });
    format!("http://{addr}")
}

fn tip(started: Instant) -> u64 {
    1000 + started.elapsed().as_millis() as u64 / 200
}

/// Answers one request, then closes the connection.
fn answer(conn: TcpStream, started: Instant) -> std::io::Result<()> {
    let mut r = BufReader::new(conn.try_clone()?);
    let mut len = 0;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body)?;
    let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let tip = tip(started);
    let result = match req["method"].as_str() {
        Some("ledger") => json!({"status": "success", "validated": true, "ledger_index": tip}),
        Some("tx_set") => {
            let seq = req["params"][0]["ledger_index"].as_u64().unwrap_or(0);
            if seq > tip {
                json!({"status": "error", "error": "lgrNotFound", "error_message": "not yet"})
            } else {
                json!({
                    "status": "success",
                    "validated": true,
                    "ledger_index": seq,
                    "ledger_hash": format!("{seq:064X}"),
                    "transaction_hash": format!("{:064X}", seq + 1),
                    "close_time": 850_000_000 + seq * 4,
                    "tx_count": 0,
                    "transactions": [],
                })
            }
        }
        _ => json!({"status": "error", "error": "unknownCmd", "error_message": ""}),
    };
    let body = json!({ "result": result }).to_string();
    let mut w = conn;
    write!(
        w,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    )?;
    w.flush()
}

/// A port nobody listens on, not handed out before, and below the ephemeral ranges of Linux
/// (32768+) and macOS (49152+). It is probed by connecting: a socket bound here as a probe can be
/// inherited by a child another test is spawning, which then holds the port.
fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let base = 20_000 + (std::process::id() % 100) as u16 * 100;
    loop {
        let port = base + NEXT.fetch_add(1, Ordering::Relaxed);
        if TcpStream::connect(("127.0.0.1", port)).is_err() {
            return port;
        }
    }
}

/// The `run` child process, killed on drop.
struct Run {
    child: Child,
    port: u16,
    dir: tempfile::TempDir,
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Run {
    fn start() -> Run {
        Run::start_with(false)
    }

    fn start_with(stalled_node: bool) -> Run {
        Run::start_args(stalled_node, &[])
    }

    fn start_args(stalled_node: bool, extra: &[&str]) -> Run {
        let dir = tempfile::tempdir().unwrap();
        let port = free_port();
        let out = std::fs::File::create(dir.path().join("run.out")).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_challenger-ingest"))
            .arg("run")
            .args(["--rpc", &fake_node(stalled_node)])
            .arg("--log-dir")
            .arg(dir.path().join("log"))
            .arg("--db")
            .arg(dir.path().join("ingest.sqlite"))
            .args(["--listen", &format!("127.0.0.1:{port}")])
            .args(["--poll-ms", "100", "--dash-poll-ms", "100"])
            .arg("--batch-db")
            .arg(dir.path().join("batch.sqlite"))
            .arg("--value-db")
            .arg(dir.path().join("value.sqlite"))
            .arg("--route-db")
            .arg(dir.path().join("route.sqlite"))
            .arg("--events-db")
            .arg(dir.path().join("events.sqlite"))
            .args(extra)
            .stdout(Stdio::null())
            .stderr(out)
            .spawn()
            .unwrap();
        Run { child, port, dir }
    }

    fn log_dir(&self) -> PathBuf {
        self.dir.path().join("log")
    }

    fn batch_db(&self) -> PathBuf {
        self.dir.path().join("batch.sqlite")
    }

    fn value_db(&self) -> PathBuf {
        self.dir.path().join("value.sqlite")
    }

    fn route_db(&self) -> PathBuf {
        self.dir.path().join("route.sqlite")
    }

    fn events_db(&self) -> PathBuf {
        self.dir.path().join("events.sqlite")
    }

    fn db(&self) -> PathBuf {
        self.dir.path().join("ingest.sqlite")
    }

    fn output(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("run.out")).unwrap_or_default()
    }

    /// `/healthz` body, whatever the status code; `None` if the server does not answer.
    fn health(&self) -> Option<Value> {
        let url = format!("http://127.0.0.1:{}/healthz", self.port);
        let resp = match ureq::get(&url).timeout(Duration::from_secs(2)).call() {
            Ok(r) => r,
            Err(ureq::Error::Status(_, r)) => r,
            Err(_) => return None,
        };
        resp.into_json().ok()
    }

    /// Polls `/healthz` until `ok` holds, for at most `limit`.
    fn wait_health(&mut self, limit: Duration, ok: impl Fn(&Value) -> bool) -> Value {
        let t = Instant::now();
        let mut last = None;
        while t.elapsed() < limit {
            if let Ok(Some(st)) = self.child.try_wait() {
                panic!("run exited early with {st}:\n{}", self.output());
            }
            if let Some(v) = self.health() {
                if ok(&v) {
                    return v;
                }
                last = Some(v);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!(
            "condition not met within {limit:?}; last health {last:?}\n{}",
            self.output()
        );
    }

    fn wait_exit(&mut self, limit: Duration) -> ExitStatus {
        let t = Instant::now();
        while t.elapsed() < limit {
            if let Some(st) = self.child.try_wait().unwrap() {
                return st;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("run still up after {limit:?}:\n{}", self.output());
    }

    #[cfg(unix)]
    fn sigterm(&self) {
        let rc = unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM) };
        assert_eq!(rc, 0);
    }
}

fn running(v: &Value, stage: &str) -> bool {
    v["stages"][stage]["state"] == "running"
}

fn tip_at_least(v: &Value, n: u64) -> bool {
    v["tip"].as_u64().is_some_and(|t| t >= n)
}

#[test]
fn run_flows_ledgers_to_the_dashboard() {
    let mut run = Run::start();
    let v = run.wait_health(Duration::from_secs(10), |v| {
        running(v, "fetch") && running(v, "process") && tip_at_least(v, 1000)
    });
    assert_eq!(v["stages"]["backfill"]["state"], "off", "{v}");
    run.wait_health(Duration::from_secs(10), |v| running(v, "batch"));
    assert!(run.batch_db().exists());
    run.wait_health(Duration::from_secs(10), |v| running(v, "value"));
    assert!(run.value_db().exists());
    run.wait_health(Duration::from_secs(10), |v| running(v, "route"));
    assert!(run.route_db().exists());
    run.wait_health(Duration::from_secs(10), |v| running(v, "events"));
    assert!(run.events_db().exists());

    let url = format!("http://127.0.0.1:{}/api/events", run.port);
    let resp = ureq::get(&url)
        .timeout(Duration::from_secs(10))
        .call()
        .unwrap();
    let mut lines = BufReader::new(resp.into_reader()).lines();
    let t = Instant::now();
    loop {
        let line = lines.next().expect("stream ended").expect("read event");
        if line.trim() == "event: ledger" || line.trim() == "event:ledger" {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(10), "no ledger event");
    }
}

#[test]
fn no_batch_leaves_it_off() {
    let mut run = Run::start_args(false, &["--no-batch"]);
    let v = run.wait_health(Duration::from_secs(10), |v| {
        running(v, "fetch") && running(v, "process")
    });
    assert_eq!(v["stages"]["batch"]["state"], "off", "{v}");
    assert!(!run.batch_db().exists());
}

#[test]
fn no_value_leaves_it_off() {
    let mut run = Run::start_args(false, &["--no-value"]);
    let v = run.wait_health(Duration::from_secs(10), |v| {
        running(v, "fetch") && running(v, "process")
    });
    assert_eq!(v["stages"]["value"]["state"], "off", "{v}");
    assert!(!run.value_db().exists());
}

#[test]
fn no_route_leaves_it_off() {
    let mut run = Run::start_args(false, &["--no-route"]);
    let v = run.wait_health(Duration::from_secs(10), |v| {
        running(v, "fetch") && running(v, "process")
    });
    assert_eq!(v["stages"]["route"]["state"], "off", "{v}");
    assert!(!run.route_db().exists());
}

#[test]
fn compress_log_runs_only_when_asked_for() {
    let mut run = Run::start_args(false, &["--compress-log"]);
    let v = run.wait_health(Duration::from_secs(10), |v| running(v, "compress"));
    assert!(v["stages"]["compress"]["last_error"].is_null(), "{v}");
    let mut run = Run::start();
    let v = run.wait_health(Duration::from_secs(10), |v| running(v, "fetch"));
    assert_eq!(v["stages"]["compress"]["state"], "off", "{v}");
}

#[test]
fn no_events_leaves_it_off() {
    let mut run = Run::start_args(false, &["--no-events"]);
    let v = run.wait_health(Duration::from_secs(10), |v| {
        running(v, "fetch") && running(v, "process")
    });
    assert_eq!(v["stages"]["events"]["state"], "off", "{v}");
    assert!(!run.events_db().exists());
}

fn max_db_seq(db: &Path) -> Option<u32> {
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.query_row("SELECT MAX(seq) FROM ledgers", [], |r| r.get(0))
        .unwrap()
}

#[cfg(unix)]
#[test]
fn sigterm_drains_and_exits_zero() {
    let mut run = Run::start();
    run.wait_health(Duration::from_secs(10), |v| tip_at_least(v, 1005));
    run.sigterm();
    let st = run.wait_exit(Duration::from_secs(15));
    let out = run.output();
    assert_eq!(st.code(), Some(0), "{out}");
    assert!(out.contains("process drained to"), "{out}");
    assert!(
        out.contains("batch drained to") || out.contains("batch stopped at"),
        "{out}"
    );
    assert!(
        out.contains("value drained to") || out.contains("value stopped at"),
        "{out}"
    );
    assert!(
        out.contains("route drained to") || out.contains("route stopped at"),
        "{out}"
    );
    assert!(
        out.contains("events drained to") || out.contains("events stopped at"),
        "{out}"
    );

    let log_last = ingest_log::LogWriter::open(run.log_dir())
        .unwrap()
        .last_seq();
    assert!(log_last.is_some());
    assert_eq!(max_db_seq(&run.db()), log_last, "{out}");
}

/// The node never answers, so fetch sits in its HTTP call and the first signal's shutdown
/// cannot finish before the second one arrives.
#[cfg(unix)]
#[test]
fn second_signal_exits_now() {
    let mut run = Run::start_with(true);
    run.wait_health(Duration::from_secs(10), |v| {
        running(v, "fetch") && running(v, "process")
    });
    run.sigterm();
    std::thread::sleep(Duration::from_millis(50));
    run.sigterm();
    let st = run.wait_exit(Duration::from_secs(2));
    assert_eq!(st.code(), Some(130), "{}", run.output());
}

/// Process fails while another writer holds the database's write lock: its writes time out
/// after `busy_timeout` (5 s) with "database is locked". chmod cannot do this: SQLite keeps
/// writing through the descriptors it already has open, and root ignores permissions anyway.
#[test]
fn run_survives_process_failure() {
    let mut run = Run::start();
    run.wait_health(Duration::from_secs(10), |v| {
        running(v, "process") && tip_at_least(v, 1000)
    });

    let mut blocker = rusqlite::Connection::open(run.db()).unwrap();
    let lock = blocker
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let v = run.wait_health(Duration::from_secs(10), |v| {
        v["stages"]["process"]["restarts"]
            .as_u64()
            .is_some_and(|n| n >= 1)
    });
    assert!(
        v["stages"]["process"]["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("locked")),
        "{v}"
    );
    assert!(running(&v, "fetch"), "{v}");

    drop(lock);
    drop(blocker);
    let before = v["tip"].as_u64().unwrap_or(0);
    run.wait_health(Duration::from_secs(70), |v| {
        running(v, "process") && tip_at_least(v, before + 5)
    });
}

/// Fetch is stuck in an HTTP call to a node that never answers: one signal, and the shutdown
/// passes its 15 s limit, names the stage still running and exits 1.
#[cfg(unix)]
#[test]
fn shutdown_past_the_limit_exits_one() {
    let mut run = Run::start_with(true);
    run.wait_health(Duration::from_secs(10), |v| running(v, "fetch"));
    let t = Instant::now();
    run.sigterm();
    let st = run.wait_exit(Duration::from_secs(25));
    let out = run.output();
    assert_eq!(st.code(), Some(1), "{out}");
    assert!(t.elapsed() >= Duration::from_secs(14), "{:?}", t.elapsed());
    assert!(
        out.contains(
            "shutdown timed out; still running: fetch, process, batch, value, route, events, dash"
        ),
        "{out}"
    );
}
