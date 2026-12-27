//! `/api/value`: the Activity tab's Paid, Traded and x402 stats, read from `value.sqlite`;
//! `/api/value/series`: the same per bucket, for the Value tab's charts;
//! `/api/value/tokens`: Paid by token and Traded by pair (in [`crate::value_tokens`]).
//!
//! The file is written by the value stage in native units (XRP drops, RLUSD); USD is worked out
//! here, at the window's XRP price. [`SideDb`] handles the file not existing yet, having another
//! schema version, or vanishing while running.

use crate::db::Pool;
use crate::model::Window;
use crate::side_db::{window_bounds, Bounds, SideDb};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

/// Drops per XRP.
pub(crate) const DROPS: f64 = 1_000_000.0;

pub struct ValueApi {
    db: SideDb,
    /// The same file, for `/api/value/series`: its own cache.
    series_db: SideDb,
    /// The same file, for `/api/value/tokens`: its own cache.
    tokens_db: SideDb,
}

impl ValueApi {
    pub fn new(path: &Path) -> ValueApi {
        let db = || SideDb::new("value", path.to_path_buf(), ingest_value::SCHEMA_VERSION);
        ValueApi {
            db: db(),
            series_db: db(),
            tokens_db: db(),
        }
    }

    #[cfg(test)]
    pub fn query_count(&self) -> u64 {
        self.db.query_count()
    }

    #[cfg(test)]
    pub fn series_query_count(&self) -> u64 {
        self.series_db.query_count()
    }

    #[cfg(test)]
    pub fn tokens_query_count(&self) -> u64 {
        self.tokens_db.query_count()
    }

    /// The JSON body for `window` at time `now`. The window ends at the end of `ingest`'s tip's
    /// bucket (as `/api/snapshot`), and `lag_ledgers` is measured from that tip;
    /// `expected_ledgers` stops at the value stage's newest ledger in the window. Blocks: call
    /// it from a blocking thread.
    pub fn body(&self, ingest: &Pool, window: Window, now: i64) -> Result<Vec<u8>> {
        self.db
            .body(window, now, |conn| query(conn, ingest, window, now))
    }

    /// The JSON body of `/api/value/series` for `window` at time `now`: the window of
    /// [`ValueApi::body`] in buckets of `window.bucket_secs()`, every bucket's USD at the
    /// window's price. Blocks: call it from a blocking thread.
    pub fn series_body(&self, ingest: &Pool, window: Window, now: i64) -> Result<Vec<u8>> {
        self.series_db
            .body(window, now, |conn| series_query(conn, ingest, window, now))
    }

    /// The JSON body of `/api/value/tokens` for `window` at time `now`: the window of
    /// [`ValueApi::body`], its top tokens paid and pairs traded. Blocks: call it from a
    /// blocking thread.
    pub fn tokens_body(&self, ingest: &Pool, window: Window, now: i64) -> Result<Vec<u8>> {
        self.tokens_db.body(window, now, |conn| {
            crate::value_tokens::query(conn, ingest, window, now)
        })
    }
}

/// Native-unit sums for one measure (Paid, Traded or x402).
#[derive(Default)]
struct Sums {
    drops: i64,
    rlusd: f64,
    unpriced: i64,
}

impl Sums {
    fn add(&mut self, drops: i64, rlusd: f64, unpriced: i64) {
        self.drops += drops;
        self.rlusd += rlusd;
        self.unpriced += unpriced;
    }
}

/// USD for an amount at `price` (RLUSD per XRP), RLUSD at $1. Unknown when there is XRP and no
/// price.
pub(crate) fn usd(drops: i64, rlusd: f64, price: Option<f64>) -> Option<f64> {
    match price {
        _ if drops == 0 => Some(rlusd),
        Some(p) => Some(drops as f64 / DROPS * p + rlusd),
        None => None,
    }
}

/// The median; of an even count, the mean of the two middle values. `None` when empty.
pub(crate) fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_unstable_by(f64::total_cmp);
    let m = v.len() / 2;
    Some(if v.len() % 2 == 1 {
        v[m]
    } else {
        (v[m - 1] + v[m]) / 2.0
    })
}

/// The XRP-volume-weighted (lower) median of `samples`, each (price, weight in XRP drops): the
/// first price, in ascending order, at which the weight so far reaches half the total. Always one
/// of the samples, so dust-sized samples cannot drag it. `None` when empty.
pub(crate) fn weighted_median(samples: &mut [(f64, i64)]) -> Option<f64> {
    samples.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let total: i128 = samples.iter().map(|&(_, w)| i128::from(w)).sum();
    let mut so_far: i128 = 0;
    for &(p, w) in samples.iter() {
        so_far += i128::from(w);
        if 2 * so_far >= total {
            return Some(p);
        }
    }
    None
}

/// The median of each ledger's USD; `per_ledger` holds each ledger's (drops, RLUSD). Unknown
/// when any ledger's USD is.
fn typical_usd(per_ledger: &[(i64, f64)], price: Option<f64>) -> Option<f64> {
    per_ledger
        .iter()
        .map(|&(d, r)| usd(d, r, price))
        .collect::<Option<Vec<f64>>>()
        .and_then(median)
}

/// One measure's JSON. `per_ledger` holds each ledger's (drops, RLUSD), for `typical_usd`.
fn measure(s: &Sums, per_ledger: &[(i64, f64)], price: Option<f64>) -> Value {
    json!({
        "usd": usd(s.drops, s.rlusd, price),
        "typical_usd": typical_usd(per_ledger, price),
        "xrp": s.drops as f64 / DROPS,
        "rlusd": s.rlusd,
        "unpriced": s.unpriced,
    })
}

/// The ingest ledgers from the first one at or after `start` to the newest ledger the value
/// stage wrote in the window (`last`), capped at `tip_seq`; to `tip_seq` when it wrote none.
/// Stopping at `last` keeps a value stage that is just behind the tip from looking partial:
/// its lag is reported apart, as `lag_ledgers`. `None` without a tip, or when `ingest.sqlite`
/// cannot be read (logged).
pub(crate) fn expected_ledgers(
    ingest: &Pool,
    start: i64,
    tip_seq: Option<i64>,
    last: Option<i64>,
) -> Option<i64> {
    let tip = tip_seq?;
    let end = last.map_or(tip, |l| l.min(tip));
    let first = ingest.get().and_then(|conn| {
        conn.query_row(
            "SELECT seq FROM ledgers WHERE close_time >= ?1 ORDER BY close_time, seq LIMIT 1",
            [start],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .map_err(anyhow::Error::from)
    });
    match first {
        Ok(first) => Some(end - first? + 1),
        Err(e) => {
            log::warn!("reading ingest ledgers for coverage: {e:#}");
            None
        }
    }
}

pub(crate) const Q_PRICE_SAMPLES: &str =
    "SELECT price, xrp_drops FROM prices WHERE close_time >= ?1 AND close_time < ?2";
pub(crate) const Q_PRICE_BEFORE: &str = "SELECT price, close_time FROM prices WHERE close_time < ?1
     ORDER BY close_time DESC, seq DESC LIMIT 1";

/// The XRP price of `[start, end)`: the XRP-volume-weighted median of its samples, else the
/// latest earlier one.
/// Returns (price, close time of the earlier sample when that was used, samples in range).
pub(crate) fn window_price(
    conn: &Connection,
    start: i64,
    end: i64,
) -> rusqlite::Result<(Option<f64>, Option<i64>, usize)> {
    let mut samples: Vec<(f64, i64)> = conn
        .prepare(Q_PRICE_SAMPLES)?
        .query_map(params![start, end], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let n = samples.len();
    let (price, as_of) = match weighted_median(&mut samples) {
        Some(p) => (Some(p), None),
        None => conn
            .query_row(Q_PRICE_BEFORE, [start], |r| {
                Ok((Some(r.get::<_, f64>(0)?), Some(r.get::<_, i64>(1)?)))
            })
            .optional()?
            .unwrap_or((None, None)),
    };
    Ok((price, as_of, n))
}

fn query(conn: &Connection, ingest: &Pool, window: Window, now: i64) -> rusqlite::Result<Value> {
    let Bounds {
        start,
        end,
        tip_seq,
    } = window_bounds(ingest, window, now);

    // Per-ledger rows: sums, coverage and the medians.
    let (mut paid, mut traded) = (Sums::default(), Sums::default());
    let (mut paid_l, mut traded_l) = (Vec::new(), Vec::new());
    let (mut first, mut last) = (None::<i64>, None::<i64>);
    {
        let mut stmt = conn.prepare(
            "SELECT seq, paid_xrp_drops, paid_rlusd, paid_unpriced,
                    traded_xrp_drops, traded_rlusd, traded_unpriced
             FROM ledgers WHERE close_time >= ?1 AND close_time < ?2",
        )?;
        let mut rows = stmt.query(params![start, end])?;
        while let Some(r) = rows.next()? {
            let seq: i64 = r.get(0)?;
            first = Some(first.map_or(seq, |f| f.min(seq)));
            last = Some(last.map_or(seq, |l| l.max(seq)));
            let (pd, pr, pu): (i64, f64, i64) = (r.get(1)?, r.get(2)?, r.get(3)?);
            let (td, tr, tu): (i64, f64, i64) = (r.get(4)?, r.get(5)?, r.get(6)?);
            paid.add(pd, pr, pu);
            traded.add(td, tr, tu);
            paid_l.push((pd, pr));
            traded_l.push((td, tr));
        }
    }
    let newest: Option<i64> = conn.query_row("SELECT max(seq) FROM ledgers", [], |r| r.get(0))?;
    let lag = tip_seq.zip(newest).map(|(t, l)| t - l);

    let (price, as_of, n_samples) = window_price(conn, start, end)?;

    // x402 payments.
    let mut x402 = Sums::default();
    let (mut payments, mut payers, mut payees) = (0i64, HashSet::new(), HashSet::new());
    {
        let mut stmt = conn.prepare(
            "SELECT payer, payee, xrp_drops, rlusd, unpriced FROM x402
             WHERE close_time >= ?1 AND close_time < ?2",
        )?;
        let mut rows = stmt.query(params![start, end])?;
        while let Some(r) = rows.next()? {
            payments += 1;
            let (payer, payee) = (r.get_ref(0)?.as_str()?, r.get_ref(1)?.as_str()?);
            if !payers.contains(payer) {
                payers.insert(payer.to_owned());
            }
            if !payees.contains(payee) {
                payees.insert(payee.to_owned());
            }
            x402.add(r.get(2)?, r.get(3)?, r.get(4)?);
        }
    }

    Ok(json!({
        "running": true,
        "window": window.as_str(),
        "window_start": start,
        "window_end": end,
        "coverage": {
            "first_ledger": first,
            "last_ledger": last,
            "ledgers_in_window": paid_l.len(),
            "expected_ledgers": expected_ledgers(ingest, start, tip_seq, last),
            "lag_ledgers": lag,
        },
        "xrp_price": { "value": price, "samples": n_samples, "as_of": as_of },
        "paid": measure(&paid, &paid_l, price),
        "traded": measure(&traded, &traded_l, price),
        "x402": {
            "payments": payments,
            "payers": payers.len(),
            "payees": payees.len(),
            "usd": usd(x402.drops, x402.rlusd, price),
            "xrp": x402.drops as f64 / DROPS,
            "rlusd": x402.rlusd,
            "unpriced": x402.unpriced,
        },
    }))
}

/// One series bucket's rows.
#[derive(Default)]
struct Bucket {
    paid: Sums,
    traded: Sums,
    /// Each ledger's (drops, RLUSD), for `typical_usd`.
    paid_l: Vec<(i64, f64)>,
    traded_l: Vec<(i64, f64)>,
    /// XRP price samples: (price, XRP drops).
    prices: Vec<(f64, i64)>,
    x402: Sums,
    payments: i64,
}

/// Ingest ledgers per bucket start in `[start, end)`, up to seq `last` (the value stage's
/// newest ledger in the window) when given. Stopping at `last` keeps a value stage that is just
/// behind the tip from making the newest bucket look partial, as in [`expected_ledgers`].
/// `None` when `ingest.sqlite` cannot be read (logged).
fn ingest_counts(
    ingest: &Pool,
    start: i64,
    end: i64,
    width: i64,
    last: Option<i64>,
) -> Option<HashMap<i64, i64>> {
    let res = ingest.get().and_then(|conn| {
        let mut stmt = conn.prepare(
            "SELECT close_time - ((close_time % ?3) + ?3) % ?3, count(*) FROM ledgers
             WHERE close_time >= ?1 AND close_time < ?2 AND seq <= ?4 GROUP BY 1",
        )?;
        let cap = last.unwrap_or(i64::MAX);
        let counts = stmt
            .query_map(params![start, end, width, cap], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(counts)
    });
    res.map_err(|e| log::warn!("value: reading ingest ledgers for the series: {e:#}"))
        .ok()
}

fn series_query(
    conn: &Connection,
    ingest: &Pool,
    window: Window,
    now: i64,
) -> rusqlite::Result<Value> {
    let Bounds { start, end, .. } = window_bounds(ingest, window, now);
    let width = window.bucket_secs();
    let key = |t: i64| t - t.rem_euclid(width);
    let mut buckets: BTreeMap<i64, Bucket> = BTreeMap::new();
    let mut last = None::<i64>;
    {
        let mut stmt = conn.prepare(
            "SELECT close_time, paid_xrp_drops, paid_rlusd, paid_unpriced,
                    traded_xrp_drops, traded_rlusd, traded_unpriced, seq
             FROM ledgers WHERE close_time >= ?1 AND close_time < ?2",
        )?;
        let mut rows = stmt.query(params![start, end])?;
        while let Some(r) = rows.next()? {
            let seq: i64 = r.get(7)?;
            last = Some(last.map_or(seq, |l| l.max(seq)));
            let b = buckets.entry(key(r.get(0)?)).or_default();
            let (pd, pr, pu): (i64, f64, i64) = (r.get(1)?, r.get(2)?, r.get(3)?);
            let (td, tr, tu): (i64, f64, i64) = (r.get(4)?, r.get(5)?, r.get(6)?);
            b.paid.add(pd, pr, pu);
            b.traded.add(td, tr, tu);
            b.paid_l.push((pd, pr));
            b.traded_l.push((td, tr));
        }
    }
    // Prices and x402 rows only count in buckets the value stage wrote ledgers for.
    {
        let mut stmt = conn.prepare(
            "SELECT close_time, price, xrp_drops FROM prices
             WHERE close_time >= ?1 AND close_time < ?2",
        )?;
        let mut rows = stmt.query(params![start, end])?;
        while let Some(r) = rows.next()? {
            if let Some(b) = buckets.get_mut(&key(r.get(0)?)) {
                b.prices.push((r.get(1)?, r.get(2)?));
            }
        }
    }
    {
        let mut stmt = conn.prepare(
            "SELECT close_time, xrp_drops, rlusd, unpriced FROM x402
             WHERE close_time >= ?1 AND close_time < ?2",
        )?;
        let mut rows = stmt.query(params![start, end])?;
        while let Some(r) = rows.next()? {
            if let Some(b) = buckets.get_mut(&key(r.get(0)?)) {
                b.payments += 1;
                b.x402.add(r.get(1)?, r.get(2)?, r.get(3)?);
            }
        }
    }
    let (price, _, _) = window_price(conn, start, end)?;
    let expected = ingest_counts(ingest, start, end, width, last);

    let measure = |s: &Sums, per_ledger: &[(i64, f64)]| {
        json!({
            "usd": usd(s.drops, s.rlusd, price),
            "typical_usd": typical_usd(per_ledger, price),
            "unpriced": s.unpriced,
        })
    };
    let series: Vec<Value> = buckets
        .into_iter()
        .map(|(t, mut b)| {
            let samples = b.prices.len();
            json!({
                "t": t,
                "ledgers": b.paid_l.len(),
                "expected": expected.as_ref().map(|e| e.get(&t).copied().unwrap_or(0)),
                "paid": measure(&b.paid, &b.paid_l),
                "traded": measure(&b.traded, &b.traded_l),
                "price": { "value": weighted_median(&mut b.prices), "samples": samples },
                "x402": { "payments": b.payments, "usd": usd(b.x402.drops, b.x402.rlusd, price) },
            })
        })
        .collect();

    Ok(json!({
        "running": true,
        "window": window.as_str(),
        "window_start": start,
        "window_end": end,
        "bucket_secs": width,
        "series": series,
    }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use rusqlite::{params, Connection};
    use serde_json::Value;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tower::ServiceExt;

    pub(crate) const NOW: i64 = 1_800_000_000;
    pub(crate) const XRP: i64 = 1_000_000;

    pub(crate) struct Fx {
        pub(crate) dir: tempfile::TempDir,
        pub(crate) path: PathBuf,
        pub(crate) ingest: Pool,
    }

    impl Fx {
        pub(crate) fn ingest_conn(&self) -> Connection {
            ingest_process::db::open(&self.dir.path().join("ingest.sqlite")).unwrap()
        }
    }

    pub(crate) fn fx() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let ing = dir.path().join("ingest.sqlite");
        ingest_process::db::open(&ing).unwrap();
        Fx {
            path: dir.path().join("value.sqlite"),
            ingest: Pool::new(&ing).unwrap(),
            dir,
        }
    }

    /// One `ledgers` row: (paid XRP drops, paid RLUSD, traded XRP drops, traded RLUSD).
    fn ledger(conn: &Connection, seq: i64, t: i64, paid: (i64, f64), traded: (i64, f64)) {
        conn.execute(
            "INSERT INTO ledgers (seq, close_time, paid_xrp_drops, paid_rlusd, paid_unpriced,
                traded_xrp_drops, traded_rlusd, traded_unpriced)
             VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6, 0)",
            params![seq, t, paid.0, paid.1, traded.0, traded.1],
        )
        .unwrap();
    }

    pub(crate) fn price(conn: &Connection, seq: i64, t: i64, p: f64) {
        price_drops(conn, seq, t, p, 5 * XRP);
    }

    /// One `prices` row carrying `drops` of XRP volume.
    fn price_drops(conn: &Connection, seq: i64, t: i64, p: f64, drops: i64) {
        conn.execute(
            "INSERT INTO prices (seq, close_time, price, xrp_drops) VALUES (?1, ?2, ?3, ?4)",
            params![seq, t, p, drops],
        )
        .unwrap();
    }

    pub(crate) fn ingest_ledger(conn: &Connection, seq: i64, t: i64) {
        conn.execute(
            "INSERT INTO ledgers (seq, hash, tx_root, close_time, tx_count, source, minute_agg)
             VALUES (?1, 'h' || ?1, 'r', ?2, 0, 'test', 0)",
            params![seq, t],
        )
        .unwrap();
    }

    fn get(f: &Fx, w: Window) -> Value {
        serde_json::from_slice(&ValueApi::new(&f.path).body(&f.ingest, w, NOW).unwrap()).unwrap()
    }

    pub(crate) fn close(v: &Value, want: f64) {
        let got = v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"));
        assert!((got - want).abs() < 1e-9, "{got} != {want}");
    }

    #[test]
    fn missing_db_reports_not_running() {
        let f = fx();
        let v = get(&f, Window::H1);
        assert_eq!(v["running"], false);
        assert_eq!(v["reason"], "not started", "{v}");
        assert!(!v.to_string().contains("value.sqlite"), "{v}");
    }

    #[test]
    fn wrong_schema_reports_not_running() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        conn.execute(
            "UPDATE settings SET value = '99' WHERE key = 'schema_version'",
            [],
        )
        .unwrap();
        let v = get(&f, Window::H1);
        assert_eq!(v["running"], false);
        assert_eq!(v["reason"], "schema version mismatch", "{v}");
    }

    #[tokio::test]
    async fn window_must_be_listed() {
        let f = fx();
        ingest_value::db::open(&f.path).unwrap();
        let mut st = crate::AppState::new(
            f.dir.path().join("ingest.sqlite"),
            Arc::new(crate::events::EventHub::new(10)),
        )
        .unwrap();
        st.value = ValueApi::new(&f.path);
        let app = crate::http::router(Arc::new(st));
        for bad in ["2h", "1d", ""] {
            let r = app
                .clone()
                .oneshot(
                    Request::get(format!("/api/value?window={bad}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(r.status(), 400, "{bad}");
        }
        for ok in ["1h", "6h", "24h"] {
            let r = app
                .clone()
                .oneshot(
                    Request::get(format!("/api/value?window={ok}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(r.status(), 200, "{ok}");
            let v: Value =
                serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap();
            assert_eq!(v["running"], true, "{v}");
            assert_eq!(v["window"], ok);
        }
    }

    #[test]
    fn usd_and_typical() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        ledger(&conn, 10, NOW - 300, (10 * XRP, 5.0), (0, 0.0));
        ledger(&conn, 11, NOW - 200, (0, 0.0), (4 * XRP, 1.0));
        ledger(&conn, 12, NOW - 100, (2 * XRP, 0.0), (0, 0.0));
        price(&conn, 11, NOW - 200, 0.5);
        let v = get(&f, Window::H1);
        assert_eq!(v["running"], true, "{v}");
        assert_eq!(v["window"], "1h");
        close(&v["xrp_price"]["value"], 0.5);
        assert_eq!(v["xrp_price"]["samples"], 1);
        assert!(v["xrp_price"]["as_of"].is_null());
        close(&v["paid"]["usd"], 11.0);
        close(&v["paid"]["typical_usd"], 1.0);
        close(&v["paid"]["xrp"], 12.0);
        close(&v["paid"]["rlusd"], 5.0);
        assert_eq!(v["paid"]["unpriced"], 0);
        // Traded: 0, 3, 0 → total 3, median 0.
        close(&v["traded"]["usd"], 3.0);
        close(&v["traded"]["typical_usd"], 0.0);
        assert_eq!(v["coverage"]["ledgers_in_window"], 3);
        assert_eq!(v["coverage"]["first_ledger"], 10);
        assert_eq!(v["coverage"]["last_ledger"], 12);
        assert!(v["coverage"]["expected_ledgers"].is_null());
        assert!(v["coverage"]["lag_ledgers"].is_null());
    }

    #[test]
    fn even_count_median_is_mean_of_middle_two() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        for (i, rlusd) in [1.0, 2.0, 4.0, 100.0].into_iter().enumerate() {
            ledger(&conn, 10 + i as i64, NOW - 100, (0, rlusd), (0, 0.0));
        }
        let v = get(&f, Window::H1);
        // No price, but no XRP either: USD is the RLUSD.
        close(&v["paid"]["usd"], 107.0);
        close(&v["paid"]["typical_usd"], 3.0);
    }

    #[test]
    fn price_is_median_of_samples() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        for (i, p) in [0.9, 0.7, 0.8].into_iter().enumerate() {
            price(&conn, 10 + i as i64, NOW - 100, p);
        }
        // Outside the window: ignored.
        price(&conn, 1, NOW - 10_000, 5.0);
        let v = get(&f, Window::H1);
        close(&v["xrp_price"]["value"], 0.8);
        assert_eq!(v["xrp_price"]["samples"], 3);
        assert!(v["xrp_price"]["as_of"].is_null());
    }

    #[test]
    fn dust_cannot_move_xrp_price() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        for seq in [10, 11] {
            price_drops(&conn, seq, NOW - 100, 0.74, 50 * XRP);
        }
        // Ten 1-XRP samples at an absurd price: a plain median would be 5.0.
        for seq in 20..30 {
            price_drops(&conn, seq, NOW - 100, 5.0, XRP);
        }
        let v = get(&f, Window::H1);
        close(&v["xrp_price"]["value"], 0.74);
        assert_eq!(v["xrp_price"]["samples"], 12);
    }

    #[test]
    fn weighted_median_half_split_takes_lower() {
        assert_eq!(weighted_median(&mut []), None);
        assert_eq!(weighted_median(&mut [(2.0, 5), (1.0, 5)]), Some(1.0));
        // Just past half: the higher one.
        assert_eq!(weighted_median(&mut [(2.0, 6), (1.0, 5)]), Some(2.0));
        assert_eq!(
            weighted_median(&mut [(3.0, 1), (1.0, 1), (2.0, 1)]),
            Some(2.0)
        );
    }

    #[test]
    fn price_falls_back_to_earlier_sample() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        price(&conn, 1, NOW - 20_000, 0.4);
        price(&conn, 2, NOW - 10_000, 0.6);
        ledger(&conn, 10, NOW - 100, (2 * XRP, 0.0), (0, 0.0));
        let v = get(&f, Window::H1);
        close(&v["xrp_price"]["value"], 0.6);
        assert_eq!(v["xrp_price"]["samples"], 0);
        assert_eq!(v["xrp_price"]["as_of"], NOW - 10_000);
        close(&v["paid"]["usd"], 1.2);
    }

    #[test]
    fn unknown_price_gives_null_usd() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        ledger(&conn, 10, NOW - 100, (2 * XRP, 3.0), (0, 0.0));
        ledger(&conn, 11, NOW - 50, (0, 1.0), (0, 0.0));
        let v = get(&f, Window::H1);
        assert!(v["xrp_price"]["value"].is_null(), "{v}");
        assert_eq!(v["xrp_price"]["samples"], 0);
        assert!(v["xrp_price"]["as_of"].is_null());
        assert!(v["paid"]["usd"].is_null(), "{v}");
        assert!(v["paid"]["typical_usd"].is_null(), "{v}");
        close(&v["paid"]["xrp"], 2.0);
        close(&v["paid"]["rlusd"], 4.0);
        // Traded moved no XRP: its USD is known.
        close(&v["traded"]["usd"], 0.0);
    }

    #[test]
    fn partial_window_coverage() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        let ing = f.ingest_conn();
        // Ingest: a ledger every 4 s for two hours; tip at NOW - 2.
        let n = 1800;
        let first_seq = 1000;
        for i in 0..n {
            ingest_ledger(&ing, first_seq + i, NOW - 2 - (n - 1 - i) * 4);
        }
        let tip_seq = first_seq + n - 1;
        // Value: only the last 100, and 3 behind the tip.
        for seq in tip_seq - 102..=tip_seq - 3 {
            ledger(
                &conn,
                seq,
                NOW - 2 - (tip_seq - seq) * 4,
                (0, 0.0),
                (0, 0.0),
            );
        }
        let v = get(&f, Window::H1);
        let end = (NOW - 2) - (NOW - 2).rem_euclid(60) + 60;
        let start = end - 3600;
        assert_eq!(v["window_end"], end);
        assert_eq!(v["window_start"], start);
        // Hand-counted: ingest ledger i closes at NOW - 2 - (1799 - i) * 4, and the window
        // starts at NOW - 3600, so the first one in it is i = 900 (seq 1900). Expected runs to
        // value's newest ledger (tip - 3 = 2796), not the tip: 2796 - 1900 + 1.
        assert_eq!(v["coverage"]["ledgers_in_window"], 100);
        assert_eq!(v["coverage"]["expected_ledgers"], 897);
        assert_eq!(v["coverage"]["first_ledger"], tip_seq - 102);
        assert_eq!(v["coverage"]["last_ledger"], tip_seq - 3);
        assert_eq!(v["coverage"]["lag_ledgers"], 3);
    }

    #[test]
    fn one_behind_without_gaps_is_full_coverage() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        let ing = f.ingest_conn();
        // Ingest: a ledger every 4 s for two hours; tip at NOW - 2.
        let n = 1800;
        for i in 0..n {
            ingest_ledger(&ing, 1000 + i, NOW - 2 - (n - 1 - i) * 4);
        }
        let tip_seq = 1000 + n - 1;
        // Value: every ingest ledger in the window but the tip.
        for seq in 1900..tip_seq {
            ledger(
                &conn,
                seq,
                NOW - 2 - (tip_seq - seq) * 4,
                (0, 0.0),
                (0, 0.0),
            );
        }
        let v = get(&f, Window::H1);
        assert_eq!(v["coverage"]["lag_ledgers"], 1, "{v}");
        assert_eq!(v["coverage"]["ledgers_in_window"], 899);
        assert_eq!(v["coverage"]["expected_ledgers"], 899);
    }

    #[test]
    fn x402_counts_distinct() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        price(&conn, 10, NOW - 100, 0.5);
        for (i, (payer, payee, drops, rlusd, unpriced)) in [
            ("A", "S", 2 * XRP, 0.0, 0),
            ("A", "S", 0, 1.5, 0),
            ("B", "S", 0, 0.0, 1),
            ("C", "T", 4 * XRP, 0.0, 0),
        ]
        .into_iter()
        .enumerate()
        {
            conn.execute(
                "INSERT INTO x402 (seq, close_time, hash, payer, payee, xrp_drops, rlusd, unpriced)
                 VALUES (10, ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    NOW - 100,
                    format!("H{i}"),
                    payer,
                    payee,
                    drops,
                    rlusd,
                    unpriced
                ],
            )
            .unwrap();
        }
        let v = get(&f, Window::H1);
        let x = &v["x402"];
        assert_eq!(x["payments"], 4, "{v}");
        assert_eq!(x["payers"], 3);
        assert_eq!(x["payees"], 2);
        assert_eq!(x["unpriced"], 1);
        close(&x["xrp"], 6.0);
        close(&x["rlusd"], 1.5);
        close(&x["usd"], 4.5);
    }

    #[test]
    fn cache_reuses_within_10s() {
        let f = fx();
        ingest_value::db::open(&f.path).unwrap();
        let api = ValueApi::new(&f.path);
        api.body(&f.ingest, Window::H1, NOW).unwrap();
        api.body(&f.ingest, Window::H1, NOW + 5).unwrap();
        assert_eq!(api.query_count(), 1);
        api.body(&f.ingest, Window::H6, NOW + 5).unwrap();
        assert_eq!(api.query_count(), 2);
        api.body(&f.ingest, Window::H1, NOW + 10).unwrap();
        assert_eq!(api.query_count(), 3);
    }

    fn get_series(f: &Fx, w: Window) -> Value {
        let body = ValueApi::new(&f.path)
            .series_body(&f.ingest, w, NOW)
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    fn x402_row(conn: &Connection, hash: &str, t: i64, drops: i64, rlusd: f64) {
        conn.execute(
            "INSERT INTO x402 (seq, close_time, hash, payer, payee, xrp_drops, rlusd, unpriced)
             VALUES (10, ?1, ?2, 'A', 'S', ?3, ?4, 0)",
            params![t, hash, drops, rlusd],
        )
        .unwrap();
    }

    /// The series' `t` values.
    fn ts(v: &Value) -> Vec<i64> {
        v["series"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["t"].as_i64().unwrap())
            .collect()
    }

    #[test]
    fn series_buckets_by_window_width() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        // NOW is a multiple of 300.
        ledger(&conn, 10, NOW - 295, (XRP, 0.0), (0, 0.0));
        ledger(&conn, 11, NOW - 290, (XRP, 0.0), (0, 0.0));
        ledger(&conn, 12, NOW - 119, (XRP, 0.0), (0, 0.0));
        ledger(&conn, 13, NOW - 30, (XRP, 0.0), (0, 0.0));
        let v = get_series(&f, Window::H1);
        let total = get(&f, Window::H1);
        assert_eq!(v["running"], true, "{v}");
        assert_eq!(v["window"], "1h");
        assert_eq!(v["bucket_secs"], 60);
        assert_eq!(v["window_start"], total["window_start"]);
        assert_eq!(v["window_end"], total["window_end"]);
        assert_eq!(ts(&v), [NOW - 300, NOW - 120, NOW - 60]);
        let counts: Vec<i64> = v["series"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["ledgers"].as_i64().unwrap())
            .collect();
        assert_eq!(counts, [2, 1, 1]);

        let v = get_series(&f, Window::H6);
        assert_eq!(v["window"], "6h");
        assert_eq!(v["bucket_secs"], 60);
        assert_eq!(ts(&v), [NOW - 300, NOW - 120, NOW - 60]);

        let v = get_series(&f, Window::H24);
        assert_eq!(v["window"], "24h");
        assert_eq!(v["bucket_secs"], 300);
        assert_eq!(ts(&v), [NOW - 300]);
        assert_eq!(v["series"][0]["ledgers"], 4);
    }

    #[test]
    fn bucket_without_value_rows_is_omitted() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        let ing = f.ingest_conn();
        ingest_ledger(&ing, 9, NOW - 200);
        ingest_ledger(&ing, 10, NOW - 100);
        ledger(&conn, 10, NOW - 100, (0, 1.0), (0, 0.0));
        let v = get_series(&f, Window::H1);
        assert_eq!(ts(&v), [NOW - 120], "{v}");
        assert_eq!(v["series"][0]["expected"], 1);
    }

    #[test]
    fn partial_bucket_reports_expected() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        let ing = f.ingest_conn();
        // Value is missing ledgers 5..10 of the bucket: a gap, not lag (it has the last one).
        for i in 0..15 {
            ingest_ledger(&ing, 100 + i, NOW - 120 + i * 4);
            if !(5..10).contains(&i) {
                ledger(&conn, 100 + i, NOW - 120 + i * 4, (0, 1.0), (0, 0.0));
            }
        }
        let v = get_series(&f, Window::H1);
        assert_eq!(ts(&v), [NOW - 120], "{v}");
        assert_eq!(v["series"][0]["ledgers"], 10);
        assert_eq!(v["series"][0]["expected"], 15);
    }

    #[test]
    fn newest_bucket_not_partial_when_one_behind() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        let ing = f.ingest_conn();
        // Ingest: a ledger every 4 s for 10 minutes; tip at NOW - 2 (mid-bucket).
        let n = 150;
        for i in 0..n {
            ingest_ledger(&ing, 1000 + i, NOW - 2 - (n - 1 - i) * 4);
        }
        let tip_seq = 1000 + n - 1;
        // Value: every ingest ledger but the tip.
        for seq in 1000..tip_seq {
            ledger(
                &conn,
                seq,
                NOW - 2 - (tip_seq - seq) * 4,
                (0, 1.0),
                (0, 0.0),
            );
        }
        let v = get_series(&f, Window::H1);
        let series = v["series"].as_array().unwrap();
        assert!(series.len() > 1, "{v}");
        for b in series {
            assert_eq!(b["ledgers"], b["expected"], "{b}");
        }
    }

    #[test]
    fn series_sums_match_window_totals() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        for i in 0..40 {
            let t = NOW - 3000 + i * 70;
            ledger(
                &conn,
                100 + i,
                t,
                (i * XRP / 3, 0.25 * i as f64),
                ((40 - i) * XRP, 1.5),
            );
            if i % 3 == 0 {
                price(&conn, 100 + i, t, 0.5 + i as f64 / 100.0);
            }
            if i % 4 == 0 {
                x402_row(&conn, &format!("H{i}"), t, 1000 * i, 0.001);
            }
        }
        for w in [Window::H1, Window::H24] {
            let s = get_series(&f, w);
            let total = get(&f, w);
            for m in ["paid", "traded", "x402"] {
                let sum: f64 = s["series"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|b| b[m]["usd"].as_f64().unwrap())
                    .sum();
                let want = total[m]["usd"].as_f64().unwrap();
                assert!((sum - want).abs() < 1e-6, "{m}: {sum} != {want}");
            }
        }
    }

    #[test]
    fn bucket_price_is_its_own_median() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        ledger(&conn, 10, NOW - 290, (XRP, 0.0), (0, 0.0));
        price(&conn, 10, NOW - 290, 0.5);
        price(&conn, 10, NOW - 285, 0.7);
        ledger(&conn, 11, NOW - 100, (XRP, 0.0), (0, 0.0));
        // Window price: weighted median of 0.5, 0.7, 0.9 (equal weights) = 0.7, used for every
        // bucket's USD.
        price(&conn, 11, NOW - 3000, 0.9);
        let v = get_series(&f, Window::H1);
        assert_eq!(ts(&v), [NOW - 300, NOW - 120], "{v}");
        // The bucket's own: 0.5 and 0.7 weigh the same, so the lower.
        close(&v["series"][0]["price"]["value"], 0.5);
        assert_eq!(v["series"][0]["price"]["samples"], 2);
        close(&v["series"][0]["paid"]["usd"], 0.7);
        assert!(v["series"][1]["price"]["value"].is_null(), "{v}");
        assert_eq!(v["series"][1]["price"]["samples"], 0);
        close(&v["series"][1]["paid"]["usd"], 0.7);
    }

    #[test]
    fn bucket_typical_includes_zero_ledgers() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        for (i, rlusd) in [0.0, 0.0, 9.0].into_iter().enumerate() {
            ledger(&conn, 10 + i as i64, NOW - 100, (0, rlusd), (0, 0.0));
        }
        let v = get_series(&f, Window::H1);
        let b = &v["series"][0];
        close(&b["paid"]["usd"], 9.0);
        close(&b["paid"]["typical_usd"], 0.0);
        assert_eq!(b["paid"]["unpriced"], 0);
    }

    #[test]
    fn no_price_nulls_xrp_buckets() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        ledger(&conn, 10, NOW - 290, (2 * XRP, 1.0), (0, 0.0));
        ledger(&conn, 11, NOW - 100, (0, 3.0), (0, 0.0));
        let v = get_series(&f, Window::H1);
        let (a, b) = (&v["series"][0], &v["series"][1]);
        assert!(a["paid"]["usd"].is_null(), "{v}");
        assert!(a["paid"]["typical_usd"].is_null(), "{v}");
        close(&b["paid"]["usd"], 3.0);
        close(&b["paid"]["typical_usd"], 3.0);
        assert!(b["price"]["value"].is_null());
    }

    #[test]
    fn x402_per_bucket() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        ledger(&conn, 10, NOW - 100, (0, 0.0), (0, 0.0));
        price(&conn, 10, NOW - 100, 0.5);
        x402_row(&conn, "H1", NOW - 100, 2 * XRP, 0.0);
        x402_row(&conn, "H2", NOW - 90, 0, 0.25);
        let v = get_series(&f, Window::H1);
        let x = &v["series"][0]["x402"];
        assert_eq!(x["payments"], 2, "{v}");
        close(&x["usd"], 1.25);
    }

    #[tokio::test]
    async fn series_window_must_be_listed() {
        let f = fx();
        ingest_value::db::open(&f.path).unwrap();
        let mut st = crate::AppState::new(
            f.dir.path().join("ingest.sqlite"),
            Arc::new(crate::events::EventHub::new(10)),
        )
        .unwrap();
        st.value = ValueApi::new(&f.path);
        let app = crate::http::router(Arc::new(st));
        let req = |w: &str| {
            Request::get(format!("/api/value/series?window={w}"))
                .body(Body::empty())
                .unwrap()
        };
        for bad in ["2h", "1d", ""] {
            let r = app.clone().oneshot(req(bad)).await.unwrap();
            assert_eq!(r.status(), 400, "{bad}");
        }
        for ok in ["1h", "6h", "24h"] {
            let r = app.clone().oneshot(req(ok)).await.unwrap();
            assert_eq!(r.status(), 200, "{ok}");
            let v: Value =
                serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap();
            assert_eq!(v["running"], true, "{v}");
            assert_eq!(v["window"], ok);
            assert!(v["series"].is_array(), "{v}");
        }
    }

    #[test]
    fn series_missing_db_reports_not_running() {
        let f = fx();
        let v = get_series(&f, Window::H1);
        assert_eq!(
            v,
            serde_json::json!({"running": false, "reason": "not started"})
        );
        assert!(!v.to_string().contains("value.sqlite"), "{v}");
    }

    #[test]
    fn series_cache_reuses_within_10s() {
        let f = fx();
        ingest_value::db::open(&f.path).unwrap();
        let api = ValueApi::new(&f.path);
        api.series_body(&f.ingest, Window::H1, NOW).unwrap();
        api.series_body(&f.ingest, Window::H1, NOW + 5).unwrap();
        assert_eq!(api.series_query_count(), 1);
        api.series_body(&f.ingest, Window::H6, NOW + 5).unwrap();
        assert_eq!(api.series_query_count(), 2);
        api.series_body(&f.ingest, Window::H1, NOW + 10).unwrap();
        assert_eq!(api.series_query_count(), 3);
        // The two endpoints do not share a cache.
        api.body(&f.ingest, Window::H1, NOW + 10).unwrap();
        assert_eq!(api.query_count(), 1);
    }

    /// 24 hours of mainnet-like data: 22,000 ledgers, 30,000 price samples, 2,000 x402
    /// payments. Returns the fixture and the ledger count.
    pub(crate) fn perf_fixture() -> (Fx, i64) {
        let f = fx();
        let mut conn = ingest_value::db::open(&f.path).unwrap();
        let tx = conn.transaction().unwrap();
        let n = 22_000;
        for s in 0..n {
            let t = NOW - 86_000 + s * 86_000 / n;
            ledger(&tx, 1000 + s, t, (s * 1000, 0.5), (s * 300, 1.25));
        }
        for i in 0..30_000 {
            price(
                &tx,
                1000 + i % n,
                NOW - 86_000 + i * 86_000 / 30_000,
                0.5 + (i % 7) as f64 / 100.0,
            );
        }
        for i in 0..2_000 {
            tx.execute(
                "INSERT INTO x402 (seq, close_time, hash, payer, payee, xrp_drops, rlusd, unpriced)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1000, 0, 0)",
                params![
                    1000 + i,
                    NOW - 86_000 + i * 40,
                    format!("H{i}"),
                    format!("rPAYER{}", i % 300),
                    format!("rPAYEE{}", i % 20)
                ],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        let ing = f.ingest_conn();
        let itx = ing.unchecked_transaction().unwrap();
        for s in 0..n {
            ingest_ledger(&itx, 1000 + s, NOW - 86_000 + s * 86_000 / n);
        }
        itx.commit().unwrap();
        (f, n)
    }

    #[test]
    #[ignore = "perf: cargo test --release -p ingest-dash -- --ignored value::tests::perf_24h"]
    fn perf_24h_under_200ms() {
        let (f, n) = perf_fixture();
        let api = ValueApi::new(&f.path);
        let t0 = std::time::Instant::now();
        let body = api.body(&f.ingest, Window::H24, NOW).unwrap();
        let took = t0.elapsed();
        eprintln!("perf_24h (value): {took:?}, {} bytes", body.len());
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["coverage"]["ledgers_in_window"], n, "{v}");
        assert_eq!(v["xrp_price"]["samples"], 30_000);
        assert!(took.as_millis() < 200, "took {took:?}");
    }

    #[test]
    #[ignore = "perf: cargo test --release -p ingest-dash -- --ignored value::tests::perf_series_24h"]
    fn perf_series_24h_under_200ms() {
        let (f, n) = perf_fixture();
        let api = ValueApi::new(&f.path);
        let t0 = std::time::Instant::now();
        let body = api.series_body(&f.ingest, Window::H24, NOW).unwrap();
        let took = t0.elapsed();
        eprintln!("perf_series_24h (value): {took:?}, {} bytes", body.len());
        let v: Value = serde_json::from_slice(&body).unwrap();
        let series = v["series"].as_array().unwrap();
        let ledgers: i64 = series.iter().map(|b| b["ledgers"].as_i64().unwrap()).sum();
        let samples: i64 = series
            .iter()
            .map(|b| b["price"]["samples"].as_i64().unwrap())
            .sum();
        assert_eq!(ledgers, n, "{v}");
        assert_eq!(samples, 30_000);
        assert!(took.as_millis() < 200, "took {took:?}");
    }
}
