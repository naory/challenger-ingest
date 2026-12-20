use anyhow::{anyhow, Context, Result};
use rusqlite::{Connection, OpenFlags};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Opens the database read-only. The writer is `ingest-process`; the dashboard never writes.
pub fn open_ro(path: &Path) -> Result<Connection> {
    if !path.exists() {
        return Err(anyhow!(
            "{}: no database. Start ingest-process first.",
            path.display()
        ));
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("opening {}", path.display()))?;
    conn.execute_batch("PRAGMA query_only = ON; PRAGMA busy_timeout = 5000;")?;
    Ok(conn)
}

/// A small pool of read-only connections. Queries run on blocking threads, one connection each.
/// At most `MAX_OPEN` connections exist at once; past that, `get` waits for one to come back.
pub struct Pool {
    path: PathBuf,
    state: Mutex<PoolState>,
    returned: Condvar,
    max_open: usize,
    max_wait: Duration,
}

struct PoolState {
    idle: Vec<Connection>,
    /// Connections open: idle plus handed out.
    open: usize,
}

/// Number of connections kept open while idle.
const POOL_SIZE: usize = 2;
/// Most connections open at once, idle or in use.
const MAX_OPEN: usize = 4;
/// How long `get` waits for a connection before giving up.
const MAX_WAIT: Duration = Duration::from_secs(10);

impl Pool {
    pub fn new(path: &Path) -> Result<Pool> {
        Pool::with_limits(path, MAX_OPEN, MAX_WAIT)
    }

    fn with_limits(path: &Path, max_open: usize, max_wait: Duration) -> Result<Pool> {
        let idle = (0..POOL_SIZE.min(max_open))
            .map(|_| open_ro(path))
            .collect::<Result<Vec<_>>>()?;
        Ok(Pool {
            path: path.to_path_buf(),
            state: Mutex::new(PoolState {
                open: idle.len(),
                idle,
            }),
            returned: Condvar::new(),
            max_open,
            max_wait,
        })
    }

    fn lock(&self) -> MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes an idle connection, opens one while fewer than `MAX_OPEN` are open, or waits for
    /// one to be returned. Blocks: call it from a blocking thread.
    pub fn get(&self) -> Result<PooledConn<'_>> {
        let deadline = Instant::now() + self.max_wait;
        let mut st = self.lock();
        loop {
            if let Some(conn) = st.idle.pop() {
                return Ok(self.wrap(conn));
            }
            if st.open < self.max_open {
                st.open += 1;
                drop(st);
                return match open_ro(&self.path) {
                    Ok(conn) => Ok(self.wrap(conn)),
                    Err(e) => {
                        self.lock().open -= 1;
                        self.returned.notify_one();
                        Err(e)
                    }
                };
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(anyhow!(
                    "no database connection free after {:?}",
                    self.max_wait
                ));
            }
            st = self
                .returned
                .wait_timeout(st, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    fn wrap(&self, conn: Connection) -> PooledConn<'_> {
        PooledConn {
            pool: self,
            conn: Some(conn),
        }
    }
}

/// A connection that returns to its pool when dropped.
pub struct PooledConn<'a> {
    pool: &'a Pool,
    conn: Option<Connection>,
}

impl Deref for PooledConn<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.conn.as_ref().expect("connection present until drop")
    }
}

impl Drop for PooledConn<'_> {
    fn drop(&mut self) {
        if let Some(c) = self.conn.take() {
            let mut st = self.pool.lock();
            if st.idle.len() < POOL_SIZE {
                st.idle.push(c);
            } else {
                st.open -= 1;
                drop(c);
            }
            drop(st);
            self.pool.returned.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn temp_db() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.sqlite");
        ingest_process::db::open(&path).unwrap();
        (dir, path)
    }

    #[test]
    fn open_ro_rejects_writes() {
        let (_d, path) = temp_db();
        let conn = open_ro(&path).unwrap();
        let err = conn
            .execute(
                "INSERT INTO ledgers (seq, hash, tx_root, close_time, tx_count, source, minute_agg) \
                 VALUES (1, 'h', 'r', 0, 0, 'light', 1)",
                [],
            )
            .unwrap_err();
        assert!(
            err.to_string().contains("readonly") || err.to_string().contains("read-only"),
            "{err}"
        );
        let n: i64 = conn
            .query_row("SELECT count(*) FROM ledgers", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn pool_waits_instead_of_opening_past_its_cap() {
        let (_d, path) = temp_db();
        let pool = Pool::new(&path).unwrap();
        let held: Vec<_> = (0..4).map(|_| pool.get().unwrap()).collect();
        std::thread::scope(|s| {
            let (tx, rx) = mpsc::channel();
            let pool = &pool;
            s.spawn(move || {
                let c = pool.get().unwrap();
                tx.send(()).unwrap();
                drop(c);
            });
            assert!(
                rx.recv_timeout(Duration::from_millis(150)).is_err(),
                "a fifth connection was opened"
            );
            drop(held);
            rx.recv_timeout(Duration::from_secs(5))
                .expect("waiter gets a returned connection");
        });
        assert!(pool.lock().open <= MAX_OPEN);
    }

    #[test]
    fn pool_gives_up_after_max_wait() {
        let (_d, path) = temp_db();
        let pool = Pool::with_limits(&path, 1, Duration::from_millis(50)).unwrap();
        let held = pool.get().unwrap();
        assert!(pool.get().is_err());
        drop(held);
        assert!(pool.get().is_ok());
    }
}
