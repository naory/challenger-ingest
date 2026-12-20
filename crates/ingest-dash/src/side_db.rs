//! A side database: a SQLite file written by another stage (`batch.sqlite`, `value.sqlite`)
//! and read here on demand.
//!
//! The file may not exist yet, may have another schema version, or may vanish while running.
//! None of that is an error for the dashboard: the answer is `{"running": false, "reason": ...}`
//! and the next request tries again. The reason is one of a few fixed strings; the detail
//! (path, versions, errors) goes to the server log.

use crate::db::Pool;
use crate::model::Window;
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// A response is reused for this long.
const CACHE_SECS: i64 = 10;
/// A not-running answer is reused for this long, while the file stays the same.
const NOT_RUNNING_CACHE_SECS: i64 = 2;

pub struct SideDb {
    /// The stage that writes the file, for log lines.
    stage: &'static str,
    path: PathBuf,
    schema_version: i64,
    /// How long the 24h answer is reused.
    day_cache_secs: i64,
    state: Mutex<State>,
    /// Number of times the queries ran (not cache hits); for tests.
    queries: AtomicU64,
    /// Number of times a pool was opened on the file; for tests.
    opens: AtomicU64,
}

#[derive(Default)]
struct State {
    /// Opened on first use: the file may appear after the dashboard starts.
    pool: Option<Pool>,
    /// Identity of the file `pool` was opened on, to notice a delete and recreate.
    ident: Option<FileId>,
    cache: HashMap<Window, (i64, Vec<u8>)>,
    /// The last not-running answer (any window): when, for which file, and the body.
    not_running: Option<(i64, Option<FileId>, Vec<u8>)>,
}

/// Which file a path points at: device and inode on unix, else creation and modification time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct FileId(u64, u64);

fn file_id(path: &Path) -> Option<FileId> {
    let m = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(FileId(m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let secs = |t: std::io::Result<std::time::SystemTime>| {
            t.ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos() as u64)
        };
        Some(FileId(secs(m.created()), secs(m.modified())))
    }
}

/// Why the tab cannot show data: the fixed text sent to the client.
struct NotRunning(&'static str);

impl SideDb {
    /// `stage` names the writer in log lines; `schema_version` is the `settings` value this
    /// build reads.
    pub fn new(stage: &'static str, path: PathBuf, schema_version: i64) -> SideDb {
        SideDb {
            stage,
            path,
            schema_version,
            day_cache_secs: CACHE_SECS,
            state: Mutex::default(),
            queries: AtomicU64::new(0),
            opens: AtomicU64::new(0),
        }
    }

    /// Reuses the 24h answer for `secs` instead, for a view that is slow to compute over a day.
    pub fn day_cache(mut self, secs: i64) -> SideDb {
        self.day_cache_secs = secs;
        self
    }

    #[cfg(test)]
    pub fn query_count(&self) -> u64 {
        self.queries.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn open_count(&self) -> u64 {
        self.opens.load(Ordering::Relaxed)
    }

    /// `reason` for the client; `detail` only to the server log.
    fn not_running(&self, reason: &'static str, detail: impl std::fmt::Display) -> NotRunning {
        log::warn!("{}: {detail}", self.stage);
        NotRunning(reason)
    }

    /// The JSON body for `window` at time `now`: `compute`'s answer, run inside one read
    /// transaction on the side database once its schema version checks out, or a not-running
    /// answer. Both are cached. Blocks: call it from a blocking thread.
    pub fn body(
        &self,
        window: Window,
        now: i64,
        compute: impl FnOnce(&Connection) -> rusqlite::Result<Value>,
    ) -> Result<Vec<u8>> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        // A file deleted and recreated since the pool was opened: its connections still read
        // the old one. Start over.
        let id = file_id(&self.path);
        if st.pool.is_some() && st.ident != id {
            st.pool = None;
            st.cache.clear();
        }
        let keep = match window {
            Window::H24 => self.day_cache_secs,
            _ => CACHE_SECS,
        };
        if let Some((at, body)) = st.cache.get(&window) {
            if (0..keep).contains(&(now - at)) && id.is_some() {
                return Ok(body.clone());
            }
        }
        if let Some((at, ident, body)) = &st.not_running {
            if (0..NOT_RUNNING_CACHE_SECS).contains(&(now - at)) && *ident == id {
                return Ok(body.clone());
            }
        }
        st.not_running = None;
        st.cache.remove(&window);
        let out: Value = match self.compute(&mut st, compute) {
            Ok(v) => v,
            Err(NotRunning(reason)) => {
                st.pool = None;
                let body = serde_json::to_vec(&json!({"running": false, "reason": reason}))?;
                st.not_running = Some((now, id, body.clone()));
                return Ok(body);
            }
        };
        let body = serde_json::to_vec(&out)?;
        st.cache.insert(window, (now, body.clone()));
        Ok(body)
    }

    /// What `read` finds in the database, uncached, or `None` when it is not running. For a view
    /// that can do without it. Blocks: call it from a blocking thread.
    pub fn read<T>(&self, read: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Option<T> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.pool.is_some() && st.ident != file_id(&self.path) {
            st.pool = None;
        }
        let out = self.compute(&mut st, read).ok();
        if out.is_none() {
            st.pool = None;
        }
        out
    }

    fn compute<T>(
        &self,
        st: &mut State,
        compute: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> Result<T, NotRunning> {
        let path = self.path.display();
        let stage = self.stage;
        if !self.path.exists() {
            return Err(self.not_running(
                "not started",
                format_args!("{path} does not exist; the {stage} stage has not started"),
            ));
        }
        if st.pool.is_none() {
            st.ident = file_id(&self.path);
            self.opens.fetch_add(1, Ordering::Relaxed);
            st.pool = Some(Pool::new(&self.path).map_err(|e| {
                self.not_running("unavailable", format_args!("cannot open {path}: {e:#}"))
            })?);
        }
        let pool = st.pool.as_ref().expect("pool just set");
        let conn = pool.get().map_err(|e| {
            self.not_running("unavailable", format_args!("cannot open {path}: {e:#}"))
        })?;
        self.queries.fetch_add(1, Ordering::Relaxed);
        let fail = |e: rusqlite::Error| {
            self.not_running("unavailable", format_args!("cannot read {path}: {e:#}"))
        };
        let tx = conn.unchecked_transaction().map_err(fail)?;
        let version: Option<String> = tx
            .query_row(
                "SELECT value FROM settings WHERE key = 'schema_version'",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(fail)?;
        let want = self.schema_version.to_string();
        if version.as_deref() != Some(want.as_str()) {
            return Err(self.not_running(
                "schema version mismatch",
                format_args!(
                    "{path} has schema version {}, this build needs {want}: delete the file and \
                     the {stage} stage will rebuild it from the log",
                    version.as_deref().unwrap_or("(none)")
                ),
            ));
        }
        compute(&tx).map_err(fail)
    }
}

/// A window's time range, anchored on the ingest tip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    /// Inclusive, Unix seconds.
    pub start: i64,
    /// Exclusive, Unix seconds.
    pub end: i64,
    /// The highest ledger in `ingest.sqlite`, if any.
    pub tip_seq: Option<i64>,
}

/// The window ends at the end of the ingest tip's bucket (as `/api/snapshot`), or of `now`'s
/// when there is no tip.
pub fn window_bounds(ingest: &Pool, window: Window, now: i64) -> Bounds {
    let tip = ingest_tip(ingest);
    let width = window.bucket_secs();
    let anchor = tip.map_or(now, |(_, close_time)| close_time);
    let end = anchor - anchor.rem_euclid(width) + width;
    Bounds {
        start: end - window.secs(),
        end,
        tip_seq: tip.map(|(seq, _)| seq),
    }
}

/// The tip of `ingest.sqlite` as (seq, close time), or `None` when it is empty or cannot be
/// read.
pub(crate) fn ingest_tip(pool: &Pool) -> Option<(i64, i64)> {
    let conn = pool.get().ok()?;
    conn.query_row(
        "SELECT seq, close_time FROM ledgers ORDER BY seq DESC LIMIT 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    struct Fx {
        dir: tempfile::TempDir,
        path: PathBuf,
    }

    fn fx() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        Fx {
            path: dir.path().join("side.sqlite"),
            dir,
        }
    }

    fn make(path: &Path, version: &str) {
        let c = Connection::open(path).unwrap();
        c.execute_batch(
            "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE t (x INTEGER);",
        )
        .unwrap();
        c.execute(
            "INSERT INTO settings VALUES ('schema_version', ?1)",
            [version],
        )
        .unwrap();
    }

    fn run(db: &SideDb, w: Window, now: i64) -> Value {
        let body = db
            .body(w, now, |c| {
                let n: i64 = c.query_row("SELECT count(*) FROM t", [], |r| r.get(0))?;
                Ok(json!({"running": true, "n": n}))
            })
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    #[test]
    fn reasons_are_generic() {
        let f = fx();
        let db = SideDb::new("test", f.path.clone(), 3);
        let v = run(&db, Window::H1, NOW);
        assert_eq!(v, json!({"running": false, "reason": "not started"}));
        make(&f.path, "2");
        let v = run(&db, Window::H1, NOW + 2);
        assert_eq!(
            v,
            json!({"running": false, "reason": "schema version mismatch"})
        );
    }

    #[test]
    fn runs_compute_and_caches_per_window() {
        let f = fx();
        make(&f.path, "3");
        let db = SideDb::new("test", f.path.clone(), 3);
        assert_eq!(run(&db, Window::H1, NOW)["n"], 0);
        assert_eq!(run(&db, Window::H1, NOW + 9)["n"], 0);
        assert_eq!(db.query_count(), 1);
        run(&db, Window::H24, NOW + 9);
        assert_eq!(db.query_count(), 2);
        assert_eq!(db.open_count(), 1);
    }

    #[test]
    fn compute_error_is_unavailable() {
        let f = fx();
        make(&f.path, "3");
        let db = SideDb::new("test", f.path.clone(), 3);
        let body = db
            .body(Window::H1, NOW, |c| {
                c.query_row("SELECT nope FROM t", [], |r| r.get::<_, i64>(0))?;
                Ok(Value::Null)
            })
            .unwrap();
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v, json!({"running": false, "reason": "unavailable"}));
    }

    #[test]
    fn bounds_anchor_on_the_tip_or_now() {
        let f = fx();
        let ing = f.dir.path().join("ingest.sqlite");
        let c = ingest_process::db::open(&ing).unwrap();
        let pool = Pool::new(&ing).unwrap();
        let b = window_bounds(&pool, Window::H24, NOW);
        let end = NOW - NOW.rem_euclid(300) + 300;
        assert_eq!(
            b,
            Bounds {
                start: end - 86_400,
                end,
                tip_seq: None
            }
        );
        let tip = NOW - 10_000;
        c.execute(
            "INSERT INTO ledgers (seq, hash, tx_root, close_time, tx_count, source, minute_agg)
             VALUES (15, 'h', 'r', ?1, 0, 'test', 0)",
            [tip],
        )
        .unwrap();
        let b = window_bounds(&pool, Window::H1, NOW);
        let end = tip - tip.rem_euclid(60) + 60;
        assert_eq!(
            b,
            Bounds {
                start: end - 3600,
                end,
                tip_seq: Some(15)
            }
        );
    }
}
