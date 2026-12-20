//! `/api/value/tokens`: the Value tab's Paid-by-token and Traded-by-pair tables, read from
//! `value.sqlite`'s `paid_tokens`, `traded_pairs` and `token_prices`.
//!
//! Dollars: XRP at the window's XRP price (as `/api/value`), RLUSD at $1, another token at the
//! XRP-volume-weighted median of its window samples (XRP per unit) times the XRP price, when the
//! samples are enough to trust ([`MIN_SAMPLES`], [`MIN_LEDGERS`], [`MIN_SAMPLE_XRP_DROPS`]).
//! A pair is worth its XRP side, else its RLUSD side; token prices never price a pair.

use crate::db::Pool;
use crate::model::Window;
use crate::side_db::{window_bounds, Bounds};
use crate::value::{weighted_median, window_price, DROPS};
use ingest_value::extract::{RLUSD_CURRENCIES, RLUSD_ISSUER};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

// A token's price comes from its own XRP trades, which anyone can make: a few self-trades at an
// absurd price, then a huge "payment" in the token, would top the Paid table. So a token is
// priced only when its window samples are several (MIN_SAMPLES), spread over several ledgers
// (MIN_LEDGERS, so one ledger's burst of fills is not enough) and carry real XRP volume
// (MIN_SAMPLE_XRP_DROPS, so the cost of faking a price is at least 100 XRP of trades).

/// Fewest window samples that price a token.
const MIN_SAMPLES: usize = 3;
/// Fewest distinct ledgers (seq) the window samples must come from.
const MIN_LEDGERS: usize = 3;
/// Least XRP (in drops) the window samples must carry in all: 100 XRP.
const MIN_SAMPLE_XRP_DROPS: i64 = 100_000_000;
/// Rows shown per table.
const TOP: usize = 10;

/// A token: (currency, issuer).
type Key = (String, String);

fn is_xrp(k: &Key) -> bool {
    k.0 == "XRP" && k.1.is_empty()
}

fn is_rlusd(k: &Key) -> bool {
    k.0 == RLUSD_CURRENCIES[0] && k.1 == RLUSD_ISSUER
}

/// A token's JSON: `{currency, issuer, label}`.
fn token_json(k: &Key) -> Value {
    json!({ "currency": k.0, "issuer": k.1, "label": ingest_value::token_label(&k.0) })
}

/// One table row before ordering: its sort fields and its JSON (without `share`).
struct Row {
    usd: Option<f64>,
    count: i64,
    /// Label then issuer, per side for a pair; the last tie-break is the code itself.
    labels: Vec<String>,
    issuers: Vec<String>,
    codes: Vec<String>,
    json: Value,
}

/// Priced rows by USD desc, then unpriced rows; ties by count desc, then label, issuer, code.
fn order(a: &Row, b: &Row) -> Ordering {
    let by_usd = match (a.usd, b.usd) {
        (Some(x), Some(y)) => y.total_cmp(&x),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    };
    by_usd
        .then(b.count.cmp(&a.count))
        .then_with(|| a.labels.cmp(&b.labels))
        .then_with(|| a.issuers.cmp(&b.issuers))
        .then_with(|| a.codes.cmp(&b.codes))
}

/// A table's JSON: `{total_usd, rows}`, the rows ordered, cut to the top 10 and given their
/// share of the priced total of all rows. `total_usd` is null when no row is priced.
fn table(mut rows: Vec<Row>) -> Value {
    let priced: Vec<f64> = rows.iter().filter_map(|r| r.usd).collect();
    let total = (!priced.is_empty()).then(|| priced.iter().sum::<f64>());
    rows.sort_by(order);
    rows.truncate(TOP);
    let rows: Vec<Value> = rows
        .into_iter()
        .map(|mut r| {
            // A priced total of $0 gives every priced row a share of 0.
            let share = r
                .usd
                .zip(total)
                .map(|(u, t)| if t > 0.0 { u / t } else { 0.0 });
            r.json["usd"] = json!(r.usd);
            r.json["share"] = json!(share);
            r.json
        })
        .collect();
    json!({ "total_usd": total, "rows": rows })
}

/// One token's window samples.
#[derive(Default)]
struct Samples {
    /// Each sample's (XRP per token unit, XRP drops).
    prices: Vec<(f64, i64)>,
    /// The ledgers (seq) they come from.
    ledgers: HashSet<i64>,
    /// Their XRP sides, summed.
    xrp_drops: i64,
}

impl Samples {
    /// XRP per unit: the XRP-volume-weighted median, when the samples pass all three
    /// thresholds; else unpriced.
    fn price(mut self) -> Option<f64> {
        let enough = self.prices.len() >= MIN_SAMPLES
            && self.ledgers.len() >= MIN_LEDGERS
            && self.xrp_drops >= MIN_SAMPLE_XRP_DROPS;
        if enough {
            weighted_median(&mut self.prices)
        } else {
            None
        }
    }
}

/// Runs `sql` (with `?1 = start`, `?2 = end`) and folds its rows into one accumulator per
/// distinct value of the first `N` (text) columns. Done here rather than with `GROUP BY`, which
/// sorts: a handful of keys over a day of rows is faster to hash, without allocating per row.
fn sum_by_key<const N: usize, A: Default>(
    conn: &Connection,
    sql: &str,
    start: i64,
    end: i64,
    mut add: impl FnMut(&rusqlite::Row, &mut A) -> rusqlite::Result<()>,
) -> rusqlite::Result<Vec<([String; N], A)>> {
    // Keyed by the columns joined with NUL, which no code or issuer holds.
    let mut sums: HashMap<String, ([String; N], A)> = HashMap::new();
    let mut joined = String::new();
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(params![start, end])?;
    while let Some(r) = rows.next()? {
        joined.clear();
        for i in 0..N {
            joined.push_str(r.get_ref(i)?.as_str()?);
            joined.push('\0');
        }
        if !sums.contains_key(joined.as_str()) {
            let mut cols = joined.split('\0');
            let cols = std::array::from_fn(|_| cols.next().unwrap_or_default().to_owned());
            sums.insert(joined.clone(), (cols, A::default()));
        }
        let entry = sums.get_mut(joined.as_str()).expect("inserted above");
        add(r, &mut entry.1)?;
    }
    Ok(sums.into_values().collect())
}

/// The `/api/value/tokens` JSON for `window` at time `now`, over the window of `/api/value`.
pub fn query(
    conn: &Connection,
    ingest: &Pool,
    window: Window,
    now: i64,
) -> rusqlite::Result<Value> {
    let Bounds { start, end, .. } = window_bounds(ingest, window, now);
    let (xrp_price, _, _) = window_price(conn, start, end)?;

    // Token prices: each token's window samples.
    let mut samples: HashMap<Key, Samples> = sum_by_key::<2, Samples>(
        conn,
        "SELECT currency, issuer, xrp_per_unit, seq, xrp_drops FROM token_prices
         WHERE close_time >= ?1 AND close_time < ?2",
        start,
        end,
        |r, acc| {
            let drops: i64 = r.get(4)?;
            acc.prices.push((r.get(2)?, drops));
            acc.ledgers.insert(r.get(3)?);
            acc.xrp_drops += drops;
            Ok(())
        },
    )?
    .into_iter()
    .map(|([currency, issuer], s)| ((currency, issuer), s))
    .collect();

    let mut paid = Vec::new();
    {
        let sums = sum_by_key::<2, (i64, f64)>(
            conn,
            "SELECT currency, issuer, payments, amount FROM paid_tokens
             WHERE close_time >= ?1 AND close_time < ?2",
            start,
            end,
            |r, acc| {
                acc.0 += r.get::<_, i64>(2)?;
                acc.1 += r.get::<_, f64>(3)?;
                Ok(())
            },
        )?;
        for ([currency, issuer], (payments, amount)) in sums {
            let k: Key = (currency, issuer);
            let (usd, priced_by) = if is_xrp(&k) {
                (xrp_price.map(|p| amount / DROPS * p), None)
            } else if is_rlusd(&k) {
                (Some(amount), None)
            } else {
                let s = samples.remove(&k).unwrap_or_default();
                let n = s.prices.len();
                let per_unit = s.price();
                let usd = per_unit.zip(xrp_price).map(|(u, p)| amount * u * p);
                (usd, Some(n))
            };
            let mut json = token_json(&k);
            json["payments"] = json!(payments);
            json["priced_by"] = json!(priced_by);
            paid.push(Row {
                usd,
                count: payments,
                labels: vec![ingest_value::token_label(&k.0)],
                issuers: vec![k.1.clone()],
                codes: vec![k.0],
                json,
            });
        }
    }

    let mut traded = Vec::new();
    {
        let sums = sum_by_key::<4, (i64, i64, f64)>(
            conn,
            "SELECT a_currency, a_issuer, b_currency, b_issuer, fills, xrp_drops, rlusd
             FROM traded_pairs WHERE close_time >= ?1 AND close_time < ?2",
            start,
            end,
            |r, acc| {
                acc.0 += r.get::<_, i64>(4)?;
                acc.1 += r.get::<_, i64>(5)?;
                acc.2 += r.get::<_, f64>(6)?;
                Ok(())
            },
        )?;
        for ([ac, ai, bc, bi], (fills, drops, rlusd)) in sums {
            let (a, b): (Key, Key) = ((ac, ai), (bc, bi));
            // Never a token price: the XRP side, else the RLUSD side, else unpriced.
            // Accepted: a pair with XRP ignores RLUSD from its fills that lacked an XRP side.
            let usd = if is_xrp(&a) || is_xrp(&b) {
                xrp_price.map(|p| drops as f64 / DROPS * p)
            } else if is_rlusd(&a) || is_rlusd(&b) {
                Some(rlusd)
            } else {
                None
            };
            traded.push(Row {
                usd,
                count: fills,
                labels: vec![
                    ingest_value::token_label(&a.0),
                    ingest_value::token_label(&b.0),
                ],
                issuers: vec![a.1.clone(), b.1.clone()],
                codes: vec![a.0.clone(), b.0.clone()],
                json: json!({ "a": token_json(&a), "b": token_json(&b), "fills": fills }),
            });
        }
    }

    Ok(json!({
        "running": true,
        "window": window.as_str(),
        "window_start": start,
        "window_end": end,
        "paid": table(paid),
        "traded": table(traded),
    }))
}

#[cfg(test)]
mod tests {
    use crate::model::Window;
    use crate::value::tests::{close, fx, perf_fixture, price, Fx, NOW, XRP};
    use crate::value::ValueApi;
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use ingest_value::extract::{RLUSD_CURRENCIES, RLUSD_ISSUER};
    use rusqlite::{params, Connection};
    use serde_json::Value;
    use std::sync::Arc;
    use tower::ServiceExt;

    const RL: (&str, &str) = (RLUSD_CURRENCIES[0], RLUSD_ISSUER);
    const XRPK: (&str, &str) = ("XRP", "");

    fn paid(conn: &Connection, t: i64, tok: (&str, &str), payments: i64, amount: f64) {
        conn.execute(
            "INSERT INTO paid_tokens (seq, close_time, currency, issuer, payments, amount)
             VALUES (10, ?1, ?2, ?3, ?4, ?5)",
            params![t, tok.0, tok.1, payments, amount],
        )
        .unwrap();
    }

    /// One `traded_pairs` row: (fills, XRP drops, RLUSD, unpriced).
    fn pair(conn: &Connection, t: i64, a: (&str, &str), b: (&str, &str), v: (i64, i64, f64, i64)) {
        conn.execute(
            "INSERT INTO traded_pairs (seq, close_time, a_currency, a_issuer, b_currency,
                b_issuer, fills, xrp_drops, rlusd, unpriced)
             VALUES (10, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![t, a.0, a.1, b.0, b.1, v.0, v.1, v.2, v.3],
        )
        .unwrap();
    }

    /// A token price sample in ledger `seq` with an XRP side of `drops`.
    fn sample_drops(
        conn: &Connection,
        seq: i64,
        t: i64,
        tok: (&str, &str),
        xrp_per_unit: f64,
        drops: i64,
    ) {
        conn.execute(
            "INSERT INTO token_prices (seq, close_time, currency, issuer, xrp_per_unit, xrp_drops)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![seq, t, tok.0, tok.1, xrp_per_unit, drops],
        )
        .unwrap();
    }

    /// A 40 XRP sample in ledger `seq`: three from three ledgers are enough to price a token.
    fn sample(conn: &Connection, seq: i64, t: i64, tok: (&str, &str), xrp_per_unit: f64) {
        sample_drops(conn, seq, t, tok, xrp_per_unit, 40 * XRP);
    }

    fn get(f: &Fx, w: Window) -> Value {
        let body = ValueApi::new(&f.path)
            .tokens_body(&f.ingest, w, NOW)
            .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    fn rows<'a>(v: &'a Value, table: &str) -> &'a Vec<Value> {
        v[table]["rows"].as_array().unwrap()
    }

    /// Each paid row's (label, issuer).
    fn paid_keys(v: &Value) -> Vec<(String, String)> {
        rows(v, "paid")
            .iter()
            .map(|r| {
                (
                    r["label"].as_str().unwrap().to_owned(),
                    r["issuer"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    fn keys(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn paid_rows_ranked_by_usd() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        price(&conn, 10, NOW - 100, 0.5);
        paid(&conn, NOW - 100, XRPK, 2, (10 * XRP) as f64);
        paid(&conn, NOW - 90, RL, 1, 20.0);
        paid(&conn, NOW - 80, ("USD", "rA"), 4, 1.0);
        for seq in 1..=3 {
            sample(&conn, seq, NOW - 80, ("USD", "rA"), 2.0);
        }
        // Two ledgers of one token: summed.
        paid(&conn, NOW - 70, XRPK, 1, (2 * XRP) as f64);
        let v = get(&f, Window::H1);
        assert_eq!(v["running"], true, "{v}");
        assert_eq!(v["window"], "1h");
        assert!(
            v["window_start"].is_i64() && v["window_end"].is_i64(),
            "{v}"
        );
        let r = rows(&v, "paid");
        assert_eq!(r.len(), 3, "{v}");
        assert_eq!(r[0]["currency"], RL.0);
        assert_eq!(r[0]["issuer"], RL.1);
        assert_eq!(r[0]["label"], "RLUSD");
        assert_eq!(r[0]["payments"], 1);
        close(&r[0]["usd"], 20.0);
        assert!(r[0]["priced_by"].is_null(), "{v}");
        assert_eq!(r[1]["currency"], "XRP");
        assert_eq!(r[1]["issuer"], "");
        assert_eq!(r[1]["label"], "XRP");
        assert_eq!(r[1]["payments"], 3);
        close(&r[1]["usd"], 6.0);
        assert!(r[1]["priced_by"].is_null(), "{v}");
        assert_eq!(r[2]["label"], "USD");
        assert_eq!(r[2]["payments"], 4);
        close(&r[2]["usd"], 1.0);
        assert_eq!(r[2]["priced_by"], 3);
        close(&v["paid"]["total_usd"], 27.0);
    }

    #[test]
    fn unpriced_rows_after_priced_by_count() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        price(&conn, 10, NOW - 100, 0.5);
        paid(&conn, NOW - 100, XRPK, 1, XRP as f64);
        paid(&conn, NOW - 100, ("FOO", "rA"), 2, 1e9);
        paid(&conn, NOW - 100, ("BBB", "rA"), 5, 1.0);
        paid(&conn, NOW - 100, ("AAA", "rB"), 5, 1.0);
        paid(&conn, NOW - 100, ("AAA", "rA"), 5, 1.0);
        pair(
            &conn,
            NOW - 100,
            ("FOO", "rA"),
            ("BAR", "rB"),
            (9, 0, 0.0, 9),
        );
        pair(&conn, NOW - 100, XRPK, ("FOO", "rA"), (1, XRP, 0.0, 0));
        pair(
            &conn,
            NOW - 100,
            ("AAA", "rA"),
            ("BAR", "rB"),
            (9, 0, 0.0, 9),
        );
        let v = get(&f, Window::H1);
        assert_eq!(
            paid_keys(&v),
            keys(&[
                ("XRP", ""),
                ("AAA", "rA"),
                ("AAA", "rB"),
                ("BBB", "rA"),
                ("FOO", "rA")
            ]),
            "{v}"
        );
        for r in &rows(&v, "paid")[1..] {
            assert!(r["usd"].is_null() && r["share"].is_null(), "{r}");
            assert_eq!(r["priced_by"], 0, "{r}");
        }
        let t: Vec<String> = rows(&v, "traded")
            .iter()
            .map(|r| format!("{}/{}", r["a"]["label"], r["b"]["label"]))
            .collect();
        assert_eq!(
            t,
            [r#""XRP"/"FOO""#, r#""AAA"/"BAR""#, r#""FOO"/"BAR""#],
            "{v}"
        );
    }

    #[test]
    fn token_needs_three_samples() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        price(&conn, 10, NOW - 100, 0.5);
        paid(&conn, NOW - 100, ("USD", "rA"), 1, 10.0);
        sample(&conn, 1, NOW - 100, ("USD", "rA"), 2.0);
        sample(&conn, 2, NOW - 90, ("USD", "rA"), 2.0);
        // A sample of the same code from another issuer is another token.
        sample(&conn, 3, NOW - 90, ("USD", "rB"), 2.0);
        let v = get(&f, Window::H1);
        let r = &rows(&v, "paid")[0];
        assert!(r["usd"].is_null(), "{v}");
        assert_eq!(r["priced_by"], 2);
        assert!(v["paid"]["total_usd"].is_null(), "{v}");

        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        price(&conn, 10, NOW - 100, 0.5);
        paid(&conn, NOW - 100, ("USD", "rA"), 1, 10.0);
        for (seq, t) in [(1, 100), (2, 90), (3, 80)] {
            sample(&conn, seq, NOW - t, ("USD", "rA"), 2.0);
        }
        let v = get(&f, Window::H1);
        let r = &rows(&v, "paid")[0];
        close(&r["usd"], 10.0);
        assert_eq!(r["priced_by"], 3);
    }

    /// The one paid row in a fresh fixture: 1 unit of USD.rA paid, XRP at $0.5, and the
    /// samples given as (seq, XRP per unit, XRP drops).
    fn priced_with(samples: &[(i64, f64, i64)]) -> Value {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        price(&conn, 10, NOW - 100, 0.5);
        paid(&conn, NOW - 100, ("USD", "rA"), 1, 1.0);
        for &(seq, p, drops) in samples {
            sample_drops(&conn, seq, NOW - 100, ("USD", "rA"), p, drops);
        }
        let v = get(&f, Window::H1);
        rows(&v, "paid")[0].clone()
    }

    #[test]
    fn token_needs_three_ledgers() {
        // Three samples, plenty of XRP, one ledger: a burst of self-trades.
        let r = priced_with(&[(7, 2.0, 50 * XRP), (7, 2.0, 50 * XRP), (7, 2.0, 50 * XRP)]);
        assert!(r["usd"].is_null(), "{r}");
        assert_eq!(r["priced_by"], 3);
        // Four samples over two ledgers: still not enough.
        let two = [
            (7, 2.0, 50 * XRP),
            (7, 2.0, 50 * XRP),
            (8, 2.0, 50 * XRP),
            (8, 2.0, 50 * XRP),
        ];
        let r = priced_with(&two);
        assert!(r["usd"].is_null(), "{r}");
        assert_eq!(r["priced_by"], 4);
        // Three ledgers: priced (1 unit × 2 XRP × $0.5).
        let r = priced_with(&[(7, 2.0, 50 * XRP), (8, 2.0, 50 * XRP), (9, 2.0, 50 * XRP)]);
        close(&r["usd"], 1.0);
    }

    #[test]
    fn token_needs_100_xrp_volume() {
        let r = priced_with(&[(1, 2.0, 33 * XRP), (2, 2.0, 33 * XRP), (3, 2.0, 33 * XRP)]);
        assert!(r["usd"].is_null(), "99 XRP: {r}");
        assert_eq!(r["priced_by"], 3);
        let r = priced_with(&[(1, 2.0, 33 * XRP), (2, 2.0, 33 * XRP), (3, 2.0, 34 * XRP)]);
        close(&r["usd"], 1.0);
    }

    #[test]
    fn token_even_count_takes_lower_weighted_median() {
        let r = priced_with(&[
            (1, 1.0, 40 * XRP),
            (2, 100.0, 40 * XRP),
            (3, 2.0, 40 * XRP),
            (4, 4.0, 40 * XRP),
        ]);
        // Equal weights split at 2 | 4: the lower, 2 XRP per unit, × $0.5.
        close(&r["usd"], 1.0);
        assert_eq!(r["priced_by"], 4);
    }

    #[test]
    fn dust_cannot_move_token_price() {
        let mut samples: Vec<(i64, f64, i64)> =
            vec![(1, 2.0, 40 * XRP), (2, 2.0, 40 * XRP), (3, 2.0, 40 * XRP)];
        // A hundred 1-XRP self-trades at 1000 XRP per unit: a plain median would be 1000.
        samples.extend((100..200).map(|seq| (seq, 1000.0, XRP)));
        let r = priced_with(&samples);
        // 1 unit × 2 XRP × $0.5.
        close(&r["usd"], 1.0);
        assert_eq!(r["priced_by"], 103);
    }

    #[test]
    fn token_usd_is_median_times_xrp_price() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        price(&conn, 10, NOW - 100, 0.5);
        paid(&conn, NOW - 100, ("USD", "rA"), 1, 3.0);
        // Outside the window: ignored.
        paid(&conn, NOW - 10_000, ("USD", "rA"), 1, 1000.0);
        sample(&conn, 9, NOW - 10_000, ("USD", "rA"), 100.0);
        for (seq, p) in [(1, 10.0), (2, 1.0), (3, 2.0)] {
            sample(&conn, seq, NOW - 100, ("USD", "rA"), p);
        }
        let v = get(&f, Window::H1);
        let r = &rows(&v, "paid")[0];
        assert_eq!(r["payments"], 1, "{v}");
        // 3 units × 2 XRP × $0.5.
        close(&r["usd"], 3.0);
        assert_eq!(r["priced_by"], 3);

        // Without an XRP price nothing but RLUSD is priced.
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        paid(&conn, NOW - 100, ("USD", "rA"), 1, 3.0);
        paid(&conn, NOW - 100, XRPK, 1, XRP as f64);
        paid(&conn, NOW - 100, RL, 1, 4.0);
        for seq in 1..=3 {
            sample(&conn, seq, NOW - 100, ("USD", "rA"), 2.0);
        }
        let v = get(&f, Window::H1);
        let r = rows(&v, "paid");
        assert_eq!(r[0]["label"], "RLUSD", "{v}");
        close(&r[0]["usd"], 4.0);
        assert!(r[1]["usd"].is_null() && r[2]["usd"].is_null(), "{v}");
        close(&v["paid"]["total_usd"], 4.0);
    }

    #[test]
    fn copycat_not_priced_as_rlusd() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        paid(&conn, NOW - 100, (RL.0, "rFake"), 1, 100.0);
        paid(&conn, NOW - 100, RL, 1, 5.0);
        let v = get(&f, Window::H1);
        let r = rows(&v, "paid");
        assert_eq!(r[0]["issuer"], RL.1, "{v}");
        close(&r[0]["usd"], 5.0);
        assert!(r[0]["priced_by"].is_null());
        assert_eq!(r[1]["issuer"], "rFake");
        assert_eq!(r[1]["label"], "RLUSD");
        assert!(r[1]["usd"].is_null(), "{v}");
        assert_eq!(r[1]["priced_by"], 0);
        // A pair with the copycat is token/token: unpriced.
        pair(
            &conn,
            NOW - 100,
            (RL.0, "rFake"),
            ("USD", "rA"),
            (1, 0, 0.0, 1),
        );
        let v = get(&f, Window::H1);
        assert!(rows(&v, "traded")[0]["usd"].is_null(), "{v}");
    }

    #[test]
    fn pair_usd_never_uses_token_price() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        price(&conn, 10, NOW - 100, 0.5);
        for tok in [("USD", "rA"), ("EUR", "rB")] {
            for seq in 1..=3 {
                sample(&conn, seq, NOW - 100, tok, 2.0);
            }
        }
        pair(
            &conn,
            NOW - 100,
            ("EUR", "rB"),
            ("USD", "rA"),
            (40, 0, 0.0, 40),
        );
        pair(&conn, NOW - 100, XRPK, ("USD", "rA"), (2, 2 * XRP, 0.0, 0));
        pair(&conn, NOW - 90, XRPK, ("USD", "rA"), (1, 2 * XRP, 0.0, 0));
        pair(&conn, NOW - 100, RL, ("USD", "rA"), (3, 0, 3.0, 0));
        // The XRP side wins over the RLUSD side.
        pair(&conn, NOW - 100, XRPK, RL, (1, 20 * XRP, 7.0, 0));
        // A one-sided fill: the missing side is the empty key.
        pair(&conn, NOW - 100, XRPK, ("", ""), (1, 6 * XRP, 0.0, 0));
        let v = get(&f, Window::H1);
        let r = rows(&v, "traded");
        assert_eq!(r.len(), 5, "{v}");
        assert_eq!(
            r[0]["a"],
            serde_json::json!({"currency": "XRP", "issuer": "", "label": "XRP"})
        );
        assert_eq!(
            r[0]["b"],
            serde_json::json!({"currency": RL.0, "issuer": RL.1, "label": "RLUSD"})
        );
        assert_eq!(r[0]["fills"], 1);
        close(&r[0]["usd"], 10.0);
        // $3 each: more fills first.
        assert_eq!(r[1]["a"]["label"], "RLUSD", "{v}");
        assert_eq!(r[1]["b"]["label"], "USD");
        assert_eq!(r[1]["fills"], 3);
        close(&r[1]["usd"], 3.0);
        assert_eq!(r[2]["a"]["label"], "XRP");
        assert_eq!(r[2]["b"]["label"], "UNKNOWN", "{v}");
        assert_eq!(r[2]["b"]["currency"], "");
        assert_eq!(r[2]["b"]["issuer"], "");
        close(&r[2]["usd"], 3.0);
        // Two ledgers of one pair: summed.
        assert_eq!(r[3]["a"]["label"], "XRP");
        assert_eq!(r[3]["b"]["issuer"], "rA");
        assert_eq!(r[3]["fills"], 3);
        close(&r[3]["usd"], 2.0);
        assert_eq!(r[4]["a"]["label"], "EUR");
        assert_eq!(r[4]["fills"], 40);
        assert!(r[4]["usd"].is_null() && r[4]["share"].is_null(), "{v}");
        close(&v["traded"]["total_usd"], 18.0);

        // Without an XRP price an XRP pair is unpriced, even with RLUSD on it.
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        pair(&conn, NOW - 100, XRPK, RL, (1, 20 * XRP, 7.0, 0));
        let v = get(&f, Window::H1);
        assert!(rows(&v, "traded")[0]["usd"].is_null(), "{v}");
        assert!(v["traded"]["total_usd"].is_null(), "{v}");
    }

    #[test]
    fn shares_of_priced_total() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        // Each token at 1 XRP per unit, XRP at $1.
        price(&conn, 10, NOW - 100, 1.0);
        // 12 priced tokens worth $1..$12 (total 78), the two smallest beyond the top 10; and
        // an unpriced one with the most payments.
        for i in 1..=12 {
            let tok = (format!("T{i:02}"), "rA".to_owned());
            paid(&conn, NOW - 100, (&tok.0, &tok.1), 1, i as f64);
            for seq in 1..=3 {
                sample(&conn, seq, NOW - 100, (&tok.0, &tok.1), 1.0);
            }
        }
        paid(&conn, NOW - 100, ("ZZZ", "rA"), 99, 1.0);
        let v = get(&f, Window::H1);
        close(&v["paid"]["total_usd"], 78.0);
        let r = rows(&v, "paid");
        assert_eq!(r.len(), 10, "{v}");
        assert_eq!(r[0]["label"], "T12");
        close(&r[0]["share"], 12.0 / 78.0);
        close(&r[9]["share"], 3.0 / 78.0);
        let shown: f64 = r.iter().map(|r| r["share"].as_f64().unwrap()).sum();
        close(&Value::from(shown), 75.0 / 78.0);

        // Pairs: shares of the priced pairs' total; the unpriced pair has none.
        pair(&conn, NOW - 100, XRPK, ("USD", "rA"), (1, 3 * XRP, 0.0, 0));
        pair(&conn, NOW - 100, RL, ("USD", "rA"), (1, 0, 1.0, 0));
        pair(
            &conn,
            NOW - 100,
            ("EUR", "rB"),
            ("USD", "rA"),
            (5, 0, 0.0, 5),
        );
        let v = ValueApi::new(&f.path)
            .tokens_body(&f.ingest, Window::H6, NOW)
            .unwrap();
        let v: Value = serde_json::from_slice(&v).unwrap();
        close(&v["traded"]["total_usd"], 4.0);
        let r = rows(&v, "traded");
        close(&r[0]["share"], 0.75);
        close(&r[1]["share"], 0.25);
        assert!(r[2]["share"].is_null(), "{v}");

        // Nothing at all: empty tables, no totals.
        let f = fx();
        ingest_value::db::open(&f.path).unwrap();
        let v = get(&f, Window::H1);
        assert!(v["paid"]["total_usd"].is_null(), "{v}");
        assert!(v["traded"]["total_usd"].is_null(), "{v}");
        assert_eq!(rows(&v, "paid").len(), 0);
        assert_eq!(rows(&v, "traded").len(), 0);
    }

    #[test]
    fn top_ten_only() {
        let f = fx();
        let conn = ingest_value::db::open(&f.path).unwrap();
        for i in 0..15 {
            let c = format!("C{i:02}");
            paid(&conn, NOW - 100, (&c, "rA"), 100 - i, 1.0);
            pair(
                &conn,
                NOW - 100,
                (&c, "rA"),
                ("ZZZ", "rB"),
                (100 - i, 0, 0.0, 100 - i),
            );
        }
        let v = get(&f, Window::H1);
        let r = rows(&v, "paid");
        assert_eq!(r.len(), 10, "{v}");
        assert_eq!(r[0]["label"], "C00");
        assert_eq!(r[9]["label"], "C09");
        let r = rows(&v, "traded");
        assert_eq!(r.len(), 10, "{v}");
        assert_eq!(r[9]["a"]["label"], "C09");
    }

    #[tokio::test]
    async fn tokens_window_must_be_listed() {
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
            Request::get(format!("/api/value/tokens?window={w}"))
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
            assert!(
                v["paid"]["rows"].is_array() && v["traded"]["rows"].is_array(),
                "{v}"
            );
        }
    }

    #[test]
    fn tokens_missing_db_reports_not_running() {
        let f = fx();
        let v = get(&f, Window::H1);
        assert_eq!(
            v,
            serde_json::json!({"running": false, "reason": "not started"})
        );
    }

    #[test]
    fn tokens_cache_reuses_within_10s() {
        let f = fx();
        ingest_value::db::open(&f.path).unwrap();
        let api = ValueApi::new(&f.path);
        api.tokens_body(&f.ingest, Window::H1, NOW).unwrap();
        api.tokens_body(&f.ingest, Window::H1, NOW + 5).unwrap();
        assert_eq!(api.tokens_query_count(), 1);
        api.tokens_body(&f.ingest, Window::H6, NOW + 5).unwrap();
        assert_eq!(api.tokens_query_count(), 2);
        api.tokens_body(&f.ingest, Window::H1, NOW + 10).unwrap();
        assert_eq!(api.tokens_query_count(), 3);
        // The other endpoints do not share its cache.
        api.body(&f.ingest, Window::H1, NOW + 10).unwrap();
        api.series_body(&f.ingest, Window::H1, NOW + 10).unwrap();
        assert_eq!(api.query_count(), 1);
        assert_eq!(api.series_query_count(), 1);
        assert_eq!(api.tokens_query_count(), 3);
    }

    #[test]
    #[ignore = "perf: cargo test --release -p ingest-dash -- --ignored value_tokens::tests::perf_tokens_24h"]
    fn perf_tokens_24h_under_200ms() {
        // The value perf fixture (22,000 ledgers, 30,000 XRP price samples), plus 5 tokens paid
        // and 5 pairs traded in every ledger, and 30,000 token price samples.
        let (f, n) = perf_fixture();
        let mut conn = ingest_value::db::open(&f.path).unwrap();
        let tx = conn.transaction().unwrap();
        let toks = [
            ("XRP".to_owned(), String::new()),
            (RL.0.to_owned(), RL.1.to_owned()),
            (
                "5553440000000000000000000000000000000000".to_owned(),
                "rUSDissuer".to_owned(),
            ),
            ("SOLO".to_owned(), "rSOLOissuer".to_owned()),
            ("CSC".to_owned(), "rCSCissuer".to_owned()),
        ];
        let tok = |i: usize| (toks[i].0.as_str(), toks[i].1.as_str());
        {
            let mut p = tx
                .prepare(
                    "INSERT INTO paid_tokens (seq, close_time, currency, issuer, payments, amount)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )
                .unwrap();
            let mut q = tx
                .prepare(
                    "INSERT INTO traded_pairs (seq, close_time, a_currency, a_issuer, b_currency,
                        b_issuer, fills, xrp_drops, rlusd, unpriced)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, 2, ?7, ?8, ?9)",
                )
                .unwrap();
            for s in 0..n {
                let t = NOW - 86_000 + s * 86_000 / n;
                for (i, (c, iss)) in toks.iter().enumerate() {
                    p.execute(params![
                        1000 + s,
                        t,
                        c,
                        iss,
                        1 + i as i64,
                        1000.0 + s as f64
                    ])
                    .unwrap();
                }
                for (a, b) in [(0, 1), (0, 2), (0, 3), (1, 2), (3, 4)] {
                    let (a, b) = (tok(a), tok(b));
                    let drops = if a.0 == "XRP" { 5 * XRP } else { 0 };
                    let rlusd = if a.0 == RL.0 { 2.5 } else { 0.0 };
                    let unpriced = if drops == 0 && rlusd == 0.0 { 2 } else { 0 };
                    q.execute(params![
                        1000 + s,
                        t,
                        a.0,
                        a.1,
                        b.0,
                        b.1,
                        drops,
                        rlusd,
                        unpriced
                    ])
                    .unwrap();
                }
            }
            let mut r = tx
                .prepare(
                    "INSERT INTO token_prices (seq, close_time, currency, issuer, xrp_per_unit,
                        xrp_drops) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )
                .unwrap();
            for i in 0..30_000 {
                let (c, iss) = tok(2 + (i % 3) as usize);
                r.execute(params![
                    1000 + i % n,
                    NOW - 86_000 + i * 86_000 / 30_000,
                    c,
                    iss,
                    0.5 + (i % 11) as f64 / 10.0,
                    2 * XRP
                ])
                .unwrap();
            }
        }
        tx.commit().unwrap();
        let api = ValueApi::new(&f.path);
        let t0 = std::time::Instant::now();
        let body = api.tokens_body(&f.ingest, Window::H24, NOW).unwrap();
        let took = t0.elapsed();
        eprintln!("perf_tokens_24h (value): {took:?}, {} bytes", body.len());
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(rows(&v, "paid").len(), 5, "{v}");
        assert_eq!(rows(&v, "traded").len(), 5, "{v}");
        let payments: i64 = rows(&v, "paid")
            .iter()
            .map(|r| r["payments"].as_i64().unwrap())
            .sum();
        assert_eq!(payments, 15 * n);
        let priced_by: i64 = rows(&v, "paid")
            .iter()
            .filter_map(|r| r["priced_by"].as_i64())
            .sum();
        assert_eq!(priced_by, 30_000);
        assert!(took.as_millis() < 200, "took {took:?}");
    }
}
