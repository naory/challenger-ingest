//! `/api/batch`: the batch (XLS-56) tab's data, read from `batch.sqlite`.
//!
//! The file is written by the batch stage; [`SideDb`] handles it not existing yet, having
//! another schema version, or vanishing while running.

use crate::db::Pool;
use crate::model::Window;
use crate::side_db::{window_bounds, Bounds, SideDb};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Rows in each top list.
const TOP_N: usize = 10;

pub struct BatchApi {
    db: SideDb,
}

impl BatchApi {
    pub fn new(path: &Path) -> BatchApi {
        BatchApi {
            db: SideDb::new("batch", PathBuf::from(path), ingest_batch::SCHEMA_VERSION),
        }
    }

    #[cfg(test)]
    pub fn query_count(&self) -> u64 {
        self.db.query_count()
    }

    #[cfg(test)]
    pub fn open_count(&self) -> u64 {
        self.db.open_count()
    }

    /// The JSON body for `window` at time `now`. `ingest` supplies the tip: the window ends at
    /// the end of the tip's bucket (as `/api/snapshot`), or of `now`'s when there is no tip, and
    /// `lag_ledgers` is measured from it. Blocks: call it from a blocking thread.
    pub fn body(&self, ingest: &Pool, window: Window, now: i64) -> Result<Vec<u8>> {
        self.db
            .body(window, now, |conn| query(conn, ingest, window, now))
    }
}

#[derive(Default)]
struct Agg {
    n: i64,
    ok: i64,
}

impl Agg {
    fn add(&mut self, ok: bool) {
        self.n += 1;
        self.ok += i64::from(ok);
    }
}

#[derive(Default)]
struct TraderAgg {
    agg: Agg,
    fee: i64,
    senders: HashSet<String>,
}

impl TraderAgg {
    fn add(&mut self, ok: bool, fee: i64, sender: &str) {
        self.agg.add(ok);
        self.fee += fee;
        if !self.senders.contains(sender) {
            self.senders.insert(sender.to_owned());
        }
    }
}

/// Anything with a batch count, for ordering the top lists.
trait Counted {
    fn count(&self) -> i64;
}

impl Counted for Agg {
    fn count(&self) -> i64 {
        self.n
    }
}

impl Counted for TraderAgg {
    fn count(&self) -> i64 {
        self.agg.n
    }
}

/// The entry for `key`, allocating the key only the first time it is seen.
fn entry<'a, V: Default>(m: &'a mut HashMap<String, V>, key: &str) -> &'a mut V {
    if !m.contains_key(key) {
        m.insert(key.to_owned(), V::default());
    }
    m.get_mut(key).expect("just inserted")
}

/// The `TOP_N` entries by count, ties broken by key ascending.
fn top<V: Counted>(m: HashMap<String, V>, f: impl Fn(&str, &V) -> Value) -> Vec<Value> {
    let mut v: Vec<(String, V)> = m.into_iter().collect();
    v.sort_unstable_by(|a, b| b.1.count().cmp(&a.1.count()).then_with(|| a.0.cmp(&b.0)));
    v.truncate(TOP_N);
    v.iter().map(|(k, a)| f(k, a)).collect()
}

fn share(applied: i64, total: i64) -> Value {
    if total == 0 {
        Value::Null
    } else {
        json!(applied as f64 / total as f64)
    }
}

fn query(conn: &Connection, ingest: &Pool, window: Window, now: i64) -> rusqlite::Result<Value> {
    let width = window.bucket_secs();
    // The window ends at the end of the ingest tip's bucket, as `/api/snapshot`.
    let Bounds {
        start,
        end,
        tip_seq,
    } = window_bounds(ingest, window, now);

    // Coverage.
    let (first, last, in_window): (Option<i64>, Option<i64>, i64) = conn.query_row(
        "SELECT min(seq), max(seq), count(*) FROM ledgers WHERE close_time >= ?1 AND close_time < ?2",
        [start, end],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let newest: Option<i64> = conn.query_row("SELECT max(seq) FROM ledgers", [], |r| r.get(0))?;
    let gap_ledgers: i64 = conn
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM settings WHERE key = 'gap_ledgers'",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    let lag = tip_seq.zip(newest).map(|(t, l)| t - l);

    // Series: only buckets with at least one ledger.
    let mut series: Vec<i64> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT (close_time - close_time % ?3) FROM ledgers
             WHERE close_time >= ?1 AND close_time < ?2 ORDER BY 1",
        )?;
        let rows = stmt.query_map(params![start, end, width], |r| r.get::<_, i64>(0))?;
        for t in rows {
            series.push(t?);
        }
    }
    let mut counts: HashMap<(&'static str, i64), i64> = HashMap::new();
    let (mut total, mut applied, mut fees, mut wasted) = (0i64, 0i64, 0i64, 0i64);
    let mut mode: Map<String, Value> = Map::new();
    let mut n_inner: Vec<(i64, i64)> = Vec::new();
    let (mut single, mut multi) = (0i64, 0i64);
    {
        let mut stmt = conn.prepare(
            "SELECT minute, outcome, mode, n_inner, multi_account, batches, fee_drops
             FROM batch_minute WHERE minute >= ?1 AND minute < ?2",
        )?;
        let mut rows = stmt.query(params![start, end])?;
        let mut modes: std::collections::BTreeMap<String, i64> = Default::default();
        let mut inner: std::collections::BTreeMap<i64, i64> = Default::default();
        while let Some(r) = rows.next()? {
            let (minute, outcome, m, n, multi_acc, b, fee): (
                i64,
                String,
                String,
                i64,
                i64,
                i64,
                i64,
            ) = (
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            );
            total += b;
            fees += fee;
            let kind = match outcome.as_str() {
                "all" => "all",
                "partial" => "partial",
                _ => "none",
            };
            if kind == "none" {
                wasted += fee;
            } else {
                applied += b;
            }
            *counts.entry((kind, minute - minute % width)).or_default() += b;
            *modes.entry(m).or_default() += b;
            *inner.entry(n).or_default() += b;
            if multi_acc == 0 {
                single += b;
            } else {
                multi += b;
            }
        }
        for (k, v) in modes {
            mode.insert(k, json!(v));
        }
        n_inner.extend(inner);
    }
    let series: Vec<Value> = series
        .iter()
        .map(|t| {
            let c = |k| counts.get(&(k, *t)).copied().unwrap_or(0);
            json!({"t": t, "all": c("all"), "partial": c("partial"), "none": c("none")})
        })
        .collect();
    let n_inner: Map<String, Value> = n_inner
        .into_iter()
        .map(|(k, v)| (k.to_string(), json!(v)))
        .collect();

    // One pass over the window's batches for distinct counts and the top lists. Grouping in
    // SQL took ~0.5 s on 500,000 rows; hashing borrowed strings here is several times faster.
    let mut senders: HashSet<String> = HashSet::new();
    let mut by_trader: HashMap<String, TraderAgg> = HashMap::new();
    let mut by_pattern: HashMap<String, Agg> = HashMap::new();
    let mut by_assets: HashMap<String, Agg> = HashMap::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT trader, sender, pattern, assets, outcome <> 'none', fee_drops FROM batches
             WHERE close_time >= ?1 AND close_time < ?2",
        )?;
        let mut rows = stmt.query(params![start, end])?;
        while let Some(r) = rows.next()? {
            let (trader, sender) = (r.get_ref(0)?.as_str()?, r.get_ref(1)?.as_str()?);
            let (pattern, assets) = (r.get_ref(2)?.as_str()?, r.get_ref(3)?.as_str()?);
            let (ok, fee): (bool, i64) = (r.get(4)?, r.get(5)?);
            if !senders.contains(sender) {
                senders.insert(sender.to_owned());
            }
            entry(&mut by_trader, trader).add(ok, fee, sender);
            entry(&mut by_pattern, pattern).add(ok);
            if !assets.is_empty() {
                entry(&mut by_assets, assets).add(ok);
            }
        }
    }
    let (senders, traders) = (senders.len(), by_trader.len());
    let patterns = top(
        by_pattern,
        |k, a| json!({"pattern": k, "count": a.n, "applied_share": share(a.ok, a.n)}),
    );
    let trader_rows = top(by_trader, |k, a| {
        json!({"trader": k, "count": a.agg.n, "senders": a.senders.len(),
               "applied_share": share(a.agg.ok, a.agg.n), "fee_drops": a.fee})
    });
    let pairs = top(by_assets, |k, a| {
        let keys: Vec<&str> = k.split(" / ").collect();
        let label = keys
            .iter()
            .map(|k| ingest_batch::display_asset(k))
            .collect::<Vec<_>>()
            .join(" / ");
        json!({"assets": keys, "label": label, "count": a.n, "applied_share": share(a.ok, a.n)})
    });

    Ok(json!({
        "running": true,
        "window": window.as_str(),
        "server_time": now,
        "window_start": start,
        "window_end": end,
        "coverage": {
            "first_ledger": first, "last_ledger": last, "ledgers_in_window": in_window,
            "gap_ledgers": gap_ledgers, "lag_ledgers": lag,
        },
        "series": series,
        "totals": {
            "batches": total, "applied_share": share(applied, total), "fee_drops": fees,
            "wasted_fee_drops": wasted, "senders": senders, "traders": traders,
        },
        "patterns": patterns,
        "traders": trader_rows,
        "shape": { "mode": mode, "n_inner": n_inner, "accounts": {"single": single, "multi": multi} },
        "pairs": pairs,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use std::sync::Arc;
    use tower::ServiceExt;

    const NOW: i64 = 1_800_000_000;

    struct Fx {
        _dir: tempfile::TempDir,
        path: PathBuf,
        ingest: Pool,
    }

    impl Fx {
        fn ingest_path(&self) -> PathBuf {
            self._dir.path().join("ingest.sqlite")
        }
    }

    fn fx() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let ing = dir.path().join("ingest.sqlite");
        ingest_process::db::open(&ing).unwrap();
        Fx {
            path: dir.path().join("batch.sqlite"),
            ingest: Pool::new(&ing).unwrap(),
            _dir: dir,
        }
    }

    #[derive(Clone)]
    struct B<'a> {
        t: i64,
        sender: &'a str,
        trader: &'a str,
        outcome: &'a str,
        fee: i64,
        pattern: &'a str,
        assets: &'a str,
    }

    fn b(t: i64, outcome: &'static str, fee: i64) -> B<'static> {
        B {
            t,
            sender: "S",
            trader: "T",
            outcome,
            fee,
            pattern: "OfferCreate+OfferCreate",
            assets: "",
        }
    }

    fn insert(conn: &Connection, n: usize, x: &B) {
        let mode = "all_or_nothing";
        conn.execute(
            "INSERT INTO batches (hash, ledger_seq, tx_index, close_time, sender, trader, mode,
                outcome, n_inner, n_applied, n_accounts, fee_drops, pattern, assets)
             VALUES (?1, 1, 0, ?2, ?3, ?4, ?5, ?6, 2, 2, 1, ?7, ?8, ?9)",
            params![
                format!("H{n}-{}", x.t),
                x.t,
                x.sender,
                x.trader,
                mode,
                x.outcome,
                x.fee,
                x.pattern,
                x.assets
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO batch_minute (minute, outcome, mode, n_inner, multi_account, batches, fee_drops)
             VALUES (?1, ?2, ?3, 2, 0, 1, ?4)
             ON CONFLICT (minute, outcome, mode, n_inner, multi_account)
             DO UPDATE SET batches = batches + 1, fee_drops = fee_drops + ?4",
            params![x.t - x.t % 60, x.outcome, mode, x.fee],
        )
        .unwrap();
    }

    fn ledger(conn: &Connection, seq: i64, t: i64) {
        conn.execute(
            "INSERT INTO ledgers (seq, close_time, batches) VALUES (?1, ?2, 0)",
            params![seq, t],
        )
        .unwrap();
    }

    fn get(f: &Fx, w: Window) -> Value {
        serde_json::from_slice(&BatchApi::new(&f.path).body(&f.ingest, w, NOW).unwrap()).unwrap()
    }

    #[test]
    fn missing_db_reports_not_running() {
        let f = fx();
        let v = get(&f, Window::H1);
        assert_eq!(v["running"], false);
        assert_eq!(v["reason"], "not started", "{v}");
        assert!(!v.to_string().contains("batch.sqlite"), "{v}");
    }

    #[test]
    fn wrong_schema_reports_not_running() {
        let f = fx();
        let conn = ingest_batch::db::open(&f.path).unwrap();
        conn.execute(
            "UPDATE settings SET value = '2' WHERE key = 'schema_version'",
            [],
        )
        .unwrap();
        let v = get(&f, Window::H1);
        assert_eq!(v["running"], false);
        assert_eq!(v["reason"], "schema version mismatch", "{v}");
    }

    #[test]
    fn unreadable_file_reports_unavailable_without_detail() {
        let f = fx();
        std::fs::write(&f.path, b"not a database, just some bytes in the file").unwrap();
        let v = get(&f, Window::H1);
        assert_eq!(v["running"], false);
        assert_eq!(v["reason"], "unavailable", "{v}");
    }

    #[test]
    fn not_running_is_cached_for_2s() {
        let f = fx();
        let conn = ingest_batch::db::open(&f.path).unwrap();
        conn.execute(
            "UPDATE settings SET value = '2' WHERE key = 'schema_version'",
            [],
        )
        .unwrap();
        let api = BatchApi::new(&f.path);
        let run = |w, now| -> Value {
            serde_json::from_slice(&api.body(&f.ingest, w, now).unwrap()).unwrap()
        };
        assert_eq!(run(Window::H1, NOW)["running"], false);
        assert_eq!(api.open_count(), 1);
        assert_eq!(run(Window::H1, NOW + 1)["running"], false);
        assert_eq!(run(Window::H6, NOW + 1)["running"], false);
        assert_eq!(api.open_count(), 1, "reopened within 2 s");
        assert_eq!(run(Window::H1, NOW + 2)["running"], false);
        assert_eq!(api.open_count(), 2);
    }

    #[test]
    fn window_is_anchored_on_the_ingest_tip() {
        let f = fx();
        let conn = ingest_batch::db::open(&f.path).unwrap();
        // An old database: its tip closed well before the wall clock.
        let tip = NOW - 10_000;
        ledger(&conn, 10, tip - 50);
        insert(&conn, 0, &b(tip - 50, "all", 10));
        let ing = ingest_process::db::open(&f.ingest_path()).unwrap();
        ing.execute(
            "INSERT INTO ledgers (seq, hash, tx_root, close_time, tx_count, source, minute_agg)
             VALUES (15, 'h', 'r', ?1, 0, 'test', 0)",
            [tip],
        )
        .unwrap();
        let v = get(&f, Window::H1);
        assert_eq!(v["totals"]["batches"], 1, "{v}");
        let end = tip - tip.rem_euclid(60) + 60;
        assert_eq!(v["window_end"], end);
        assert_eq!(v["window_start"], end - 3600);
    }

    #[test]
    fn window_falls_back_to_now_without_a_tip() {
        let f = fx();
        ingest_batch::db::open(&f.path).unwrap();
        let v = get(&f, Window::H24);
        let end = NOW - NOW.rem_euclid(300) + 300;
        assert_eq!(v["window_end"], end);
        assert_eq!(v["window_start"], end - 86_400);
    }

    #[test]
    fn totals_and_shares() {
        let f = fx();
        let conn = ingest_batch::db::open(&f.path).unwrap();
        ledger(&conn, 10, NOW - 100);
        for (i, (o, fee)) in [("all", 10), ("partial", 20), ("none", 30)]
            .into_iter()
            .enumerate()
        {
            insert(&conn, i, &b(NOW - 100 - i as i64, o, fee));
        }
        let v = get(&f, Window::H1);
        assert_eq!(v["running"], true);
        assert_eq!(v["window"], "1h");
        assert_eq!(v["totals"]["batches"], 3);
        assert!((v["totals"]["applied_share"].as_f64().unwrap() - 2.0 / 3.0).abs() < 1e-9);
        assert_eq!(v["totals"]["fee_drops"], 60);
        assert_eq!(v["totals"]["wasted_fee_drops"], 30);
        assert_eq!(v["totals"]["senders"], 1);
        assert_eq!(v["totals"]["traders"], 1);
        assert_eq!(v["patterns"][0]["count"], 3);
        assert_eq!(v["shape"]["mode"]["all_or_nothing"], 3);
        assert_eq!(v["shape"]["n_inner"]["2"], 3);
        assert_eq!(v["shape"]["accounts"]["single"], 3);
        assert_eq!(v["coverage"]["ledgers_in_window"], 1);
        assert_eq!(v["coverage"]["first_ledger"], 10);
        assert_eq!(v["coverage"]["gap_ledgers"], 0);
        assert!(v["coverage"]["lag_ledgers"].is_null());
    }

    #[test]
    fn lag_and_gaps_come_from_the_tips_and_settings() {
        let f = fx();
        let conn = ingest_batch::db::open(&f.path).unwrap();
        ledger(&conn, 10, NOW - 100);
        conn.execute(
            "INSERT INTO settings (key, value) VALUES ('gap_ledgers', '4')",
            [],
        )
        .unwrap();
        let ing = ingest_process::db::open(&f.ingest_path()).unwrap();
        ing.execute(
            "INSERT INTO ledgers (seq, hash, tx_root, close_time, tx_count, source, minute_agg)
             VALUES (15, 'h', 'r', ?1, 0, 'test', 0)",
            [NOW - 50],
        )
        .unwrap();
        let v = get(&f, Window::H1);
        assert_eq!(v["coverage"]["lag_ledgers"], 5);
        assert_eq!(v["coverage"]["gap_ledgers"], 4);
    }

    #[test]
    fn empty_window_share_is_null() {
        let f = fx();
        let conn = ingest_batch::db::open(&f.path).unwrap();
        ledger(&conn, 10, NOW - 100);
        let v = get(&f, Window::H1);
        assert!(v["totals"]["applied_share"].is_null());
        assert_eq!(v["totals"]["batches"], 0);
        assert_eq!(v["patterns"].as_array().unwrap().len(), 0);
        assert_eq!(v["series"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn uncovered_minutes_are_omitted() {
        let f = fx();
        let conn = ingest_batch::db::open(&f.path).unwrap();
        ledger(&conn, 10, NOW - 600);
        ledger(&conn, 11, NOW - 300);
        insert(&conn, 0, &b(NOW - 300, "all", 10));
        let v = get(&f, Window::H1);
        let s = v["series"].as_array().unwrap();
        assert_eq!(s.len(), 2, "{s:?}");
        assert!(s.iter().all(|e| e["t"].as_i64().unwrap() % 60 == 0));
        assert_eq!(s[1]["all"], 1);
        assert_eq!(s[0]["all"], 0);
    }

    #[test]
    fn day_window_uses_300s_buckets() {
        let f = fx();
        let conn = ingest_batch::db::open(&f.path).unwrap();
        ledger(&conn, 10, NOW - 700);
        let v = get(&f, Window::H24);
        let s = v["series"].as_array().unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0]["t"].as_i64().unwrap() % 300, 0);
    }

    #[test]
    fn pairs_skip_empty_and_label() {
        let f = fx();
        let conn = ingest_batch::db::open(&f.path).unwrap();
        insert(&conn, 0, &b(NOW - 10, "all", 10));
        let mut x = b(NOW - 20, "all", 10);
        x.assets = "RLUSD.rMxCKbEDwqr76QuheSUMdEGf4B9xJ8m5De / XRP";
        insert(&conn, 1, &x);
        let v = get(&f, Window::H1);
        let pairs = v["pairs"].as_array().unwrap();
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0]["label"], "RLUSD / XRP");
        assert_eq!(pairs[0]["assets"][1], "XRP");
        assert_eq!(pairs[0]["count"], 1);
    }

    #[test]
    fn traders_count_senders() {
        let f = fx();
        let conn = ingest_batch::db::open(&f.path).unwrap();
        for (i, s) in ["A", "A", "B"].into_iter().enumerate() {
            let mut x = b(NOW - 10 - i as i64, "all", 5);
            x.sender = s;
            insert(&conn, i, &x);
        }
        let v = get(&f, Window::H1);
        assert_eq!(v["traders"][0]["trader"], "T");
        assert_eq!(v["traders"][0]["senders"], 2);
        assert_eq!(v["traders"][0]["count"], 3);
        assert_eq!(v["traders"][0]["fee_drops"], 15);
        assert_eq!(v["totals"]["senders"], 2);
    }

    #[test]
    fn top_lists_break_ties_by_key() {
        let f = fx();
        let conn = ingest_batch::db::open(&f.path).unwrap();
        for (i, p) in ["b", "a", "c"].into_iter().enumerate() {
            let mut x = b(NOW - 10 - i as i64, "all", 5);
            x.pattern = p;
            insert(&conn, i, &x);
        }
        let v = get(&f, Window::H1);
        let names: Vec<_> = v["patterns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["pattern"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["a", "b", "c"]);
    }

    #[test]
    fn cache_reuses_within_10s() {
        let f = fx();
        ingest_batch::db::open(&f.path).unwrap();
        let api = BatchApi::new(&f.path);
        api.body(&f.ingest, Window::H1, NOW).unwrap();
        api.body(&f.ingest, Window::H1, NOW + 5).unwrap();
        assert_eq!(api.query_count(), 1);
        api.body(&f.ingest, Window::H6, NOW + 5).unwrap();
        assert_eq!(api.query_count(), 2);
        api.body(&f.ingest, Window::H1, NOW + 10).unwrap();
        assert_eq!(api.query_count(), 3);
    }

    #[test]
    fn file_replaced_between_requests_serves_new_content() {
        let f = fx();
        let conn = ingest_batch::db::open(&f.path).unwrap();
        insert(&conn, 0, &b(NOW - 10, "all", 10));
        let api = BatchApi::new(&f.path);
        let run = |now| -> Value {
            serde_json::from_slice(&api.body(&f.ingest, Window::H1, now).unwrap()).unwrap()
        };
        assert_eq!(run(NOW)["totals"]["batches"], 1);
        drop(conn);
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", f.path.display()));
        }
        let conn = ingest_batch::db::open(&f.path).unwrap();
        for i in 0..3 {
            insert(&conn, i, &b(NOW - 10 - i as i64, "all", 10));
        }
        // Within the cache window, with no request in between.
        assert_eq!(run(NOW + 1)["totals"]["batches"], 3);
    }

    #[test]
    fn file_appearing_and_vanishing_is_followed() {
        let f = fx();
        let api = BatchApi::new(&f.path);
        let run = |now| -> Value {
            serde_json::from_slice(&api.body(&f.ingest, Window::H1, now).unwrap()).unwrap()
        };
        assert_eq!(run(NOW)["running"], false);
        let conn = ingest_batch::db::open(&f.path).unwrap();
        assert_eq!(run(NOW + 1)["running"], true);
        drop(conn);
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", f.path.display()));
        }
        assert_eq!(run(NOW + 2)["running"], false);
        ingest_batch::db::open(&f.path).unwrap();
        assert_eq!(run(NOW + 3)["running"], true);
    }

    #[tokio::test]
    async fn route_validates_window_and_serves_not_running() {
        let f = fx();
        let mut st = crate::AppState::new(
            f._dir.path().join("ingest.sqlite"),
            Arc::new(crate::events::EventHub::new(10)),
        )
        .unwrap();
        st.batch = BatchApi::new(&f.path);
        let app = crate::http::router(Arc::new(st));
        let r = app
            .clone()
            .oneshot(
                Request::get("/api/batch?window=2h")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), 400);
        let r = app
            .oneshot(
                Request::get("/api/batch?window=24h")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let v: Value =
            serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(v["running"], false);
    }

    #[test]
    #[ignore = "perf: cargo test --release -p ingest-dash -- --ignored perf_24h"]
    fn perf_24h_under_500ms() {
        let f = fx();
        let mut conn = ingest_batch::db::open(&f.path).unwrap();
        let tx = conn.transaction().unwrap();
        for s in 0..17_200 {
            ledger(&tx, 1000 + s, NOW - 86_000 + s * 5);
        }
        for i in 0..500_000usize {
            let t = NOW - 86_000 + (i as i64 * 86_000 / 500_000);
            let (tr, pat) = (
                format!("rTRADER{:04}", i % 1000),
                format!("pattern{:02}", i % 50),
            );
            let x = B {
                t,
                sender: &format!("rSENDER{:04}", i % 1700),
                trader: &tr,
                outcome: ["all", "partial", "none"][i % 3],
                fee: 10,
                pattern: &pat,
                assets: ["", "RLUSD.rX / XRP", "XRP / USD.rY"][i % 3],
            };
            insert(&tx, i, &x);
        }
        tx.commit().unwrap();
        let api = BatchApi::new(&f.path);
        let t0 = std::time::Instant::now();
        let body = api.body(&f.ingest, Window::H24, NOW).unwrap();
        let took = t0.elapsed();
        eprintln!("perf_24h: {took:?}, {} bytes", body.len());
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["totals"]["batches"], 500_000);
        assert!(took.as_millis() < 500, "took {took:?}");
    }
}
