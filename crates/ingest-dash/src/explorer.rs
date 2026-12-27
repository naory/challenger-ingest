//! `/api/explorer`: the Explorer tab's data, one card per ledger.
//!
//! Built at request time from what is already stored: `ledgers`, `gaps` and `txs` in the ingest
//! database, and the per-ledger totals in `value.sqlite`. Nothing is written.

use crate::db::Pool;
use crate::side_db::SideDb;
use crate::value::{usd, window_price};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::Path;

/// Ledgers in a page when the request names no `limit`.
pub(crate) const DEFAULT_LIMIT: i64 = 12;
/// The most ledgers in one page.
pub(crate) const MAX_LIMIT: i64 = 48;

/// Digits of the type index in `tiles`. Types past the last digit share it.
// Asked for separately: together, SQLite walks every row instead of reading each end of the index.
const Q_NEWEST: &str = "SELECT MAX(seq) FROM ledgers";
const Q_OLDEST: &str = "SELECT MIN(seq) FROM ledgers";
const Q_TOP_CLOSE: &str =
    "SELECT close_time FROM ledgers WHERE seq <= ?1 ORDER BY seq DESC LIMIT 1";
const Q_OLDEST_TXS: &str = "SELECT MIN(ledger_seq) FROM txs";
const Q_LEDGERS: &str =
    "SELECT seq, close_time, source, tx_count FROM ledgers WHERE seq BETWEEN ?1 AND ?2";
const Q_TXS: &str = "SELECT ledger_seq, tx_type, result FROM txs WHERE ledger_seq BETWEEN ?1 AND ?2
     ORDER BY ledger_seq, tx_index";
const Q_VALUES: &str = "SELECT seq, paid_xrp_drops, paid_rlusd, paid_unpriced,
            traded_xrp_drops, traded_rlusd, traded_unpriced
     FROM ledgers WHERE seq BETWEEN ?1 AND ?2";
#[cfg(test)]
const INGEST_QUERIES: &[&str] = &[
    Q_NEWEST,
    Q_OLDEST,
    Q_TOP_CLOSE,
    Q_OLDEST_TXS,
    Q_LEDGERS,
    Q_TXS,
];
#[cfg(test)]
const VALUE_QUERIES: &[&str] = &[
    Q_VALUES,
    crate::value::Q_PRICE_SAMPLES,
    crate::value::Q_PRICE_BEFORE,
];
/// Dollar amounts on a page use the volume-weighted price of this long before its newest ledger,
/// the way `/api/value` prices a window.
const PRICE_WINDOW_S: i64 = 300;
const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

pub struct ExplorerApi {
    value: SideDb,
}

impl ExplorerApi {
    pub fn new(value_db: &Path) -> ExplorerApi {
        ExplorerApi {
            value: SideDb::new(
                "value",
                value_db.to_path_buf(),
                ingest_value::SCHEMA_VERSION,
            ),
        }
    }

    /// The JSON body of one page. Blocks: call it from a blocking thread.
    pub fn body(&self, ingest: &Pool, before: Option<i64>, limit: i64) -> Result<Vec<u8>> {
        let conn = ingest.get()?;
        let span = span(&conn, before, limit)?;
        // Only the value database's own rows are read while it is held, so a slow page does not
        // hold up the others.
        let value = self.value.read(|v| match &span {
            Some(span) => read_value(v, span).map(Some),
            None => Ok(None),
        });
        let page = build(&conn, span, value.is_some(), value.flatten())?;
        Ok(serde_json::to_vec(&page)?)
    }
}

struct Tx {
    tx_type: String,
    result: String,
}

/// The ledgers a page covers.
struct Span {
    newest: i64,
    oldest: i64,
    lo: i64,
    hi: i64,
    /// Close time of the newest ledger in the page.
    top_close: Option<i64>,
}

type Values = (Option<f64>, HashMap<i64, LedgerValue>);

/// The `limit` ledgers below `before`, or the newest ones, kept inside the recorded range.
/// `None` when nothing is recorded.
fn span(ingest: &Connection, before: Option<i64>, limit: i64) -> Result<Option<Span>> {
    let newest: Option<i64> = ingest.query_row(Q_NEWEST, [], |r| r.get(0))?;
    let oldest: Option<i64> = ingest.query_row(Q_OLDEST, [], |r| r.get(0))?;
    let (Some(newest), Some(oldest)) = (newest, oldest) else {
        return Ok(None);
    };
    let limit = limit.clamp(1, MAX_LIMIT);
    let hi = before.map_or(newest, |b| b.saturating_sub(1).clamp(oldest, newest));
    let lo = (hi - limit + 1).max(oldest);
    let top_close = ingest
        .query_row(Q_TOP_CLOSE, [hi], |r| r.get(0))
        .optional()?;
    Ok(Some(Span {
        newest,
        oldest,
        lo,
        hi,
        top_close,
    }))
}

/// One page of ledgers, newest first and contiguous: the `limit` ledgers below `before`, or the
/// newest ones. Never reaches outside the recorded range.
#[cfg(test)]
pub(crate) fn page(
    ingest: &Connection,
    value: Option<&Connection>,
    before: Option<i64>,
    limit: i64,
) -> Result<Value> {
    let span = span(ingest, before, limit)?;
    let values = match (value, &span) {
        (Some(v), Some(span)) => Some(read_value(v, span)?),
        _ => None,
    };
    build(ingest, span, value.is_some(), values)
}

fn build(
    ingest: &Connection,
    span: Option<Span>,
    value_running: bool,
    values: Option<Values>,
) -> Result<Value> {
    let Some(Span {
        newest,
        oldest,
        lo,
        hi,
        ..
    }) = span
    else {
        return Ok(json!({
            "newest": null, "oldest": null, "oldest_with_txs": null,
            "value_running": value_running, "xrp_price": null, "ledgers": [],
        }));
    };
    let oldest_with_txs: Option<i64> = ingest.query_row(Q_OLDEST_TXS, [], |r| r.get(0))?;

    let mut ledgers: HashMap<i64, (i64, String, i64)> = HashMap::new();
    let mut stmt = ingest.prepare(Q_LEDGERS)?;
    for row in stmt.query_map([lo, hi], |r| {
        Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?)))
    })? {
        let (seq, rest) = row?;
        ledgers.insert(seq, rest);
    }
    let mut txs: HashMap<i64, Vec<Tx>> = HashMap::new();
    let mut stmt = ingest.prepare(Q_TXS)?;
    for row in stmt.query_map([lo, hi], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            Tx {
                tx_type: r.get(1)?,
                result: r.get(2)?,
            },
        ))
    })? {
        let (seq, tx) = row?;
        txs.entry(seq).or_default().push(tx);
    }
    let (price, mut values) = values.unwrap_or_default();

    let cards: Vec<Value> = (lo..=hi)
        .rev()
        .map(|seq| match ledgers.get(&seq) {
            None => json!({"seq": seq, "gap": true}),
            Some((close_time, source, tx_count)) => {
                let rows = txs.remove(&seq).unwrap_or_default();
                let complete = rows.len() as i64 == *tx_count;
                let (types, tiles) = if complete {
                    breakdown(&rows)
                } else {
                    (Vec::new(), String::new())
                };
                json!({
                    "seq": seq, "close_time": close_time, "source": source,
                    "tx_count": tx_count, "complete": complete,
                    "types": types, "tiles": tiles,
                    "value": values.remove(&seq).map(|v| v.json(price)),
                })
            }
        })
        .collect();
    Ok(json!({
        "newest": newest, "oldest": oldest, "oldest_with_txs": oldest_with_txs,
        "value_running": value_running, "xrp_price": price, "ledgers": cards,
    }))
}

/// The types of one ledger, most frequent first, and its tiles: two characters per transaction,
/// the type's index and `a` (success), `b` (`tec`) or `c` (anything else).
fn breakdown(rows: &[Tx]) -> (Vec<Value>, String) {
    let mut counts: HashMap<&str, (i64, i64)> = HashMap::new();
    for tx in rows {
        let c = counts.entry(&tx.tx_type).or_default();
        if tx.result == "tesSUCCESS" {
            c.0 += 1;
        } else {
            c.1 += 1;
        }
    }
    let mut order: Vec<(&str, (i64, i64))> = counts.into_iter().collect();
    order.sort_by(|a, b| (b.1 .0 + b.1 .1).cmp(&(a.1 .0 + a.1 .1)).then(a.0.cmp(b.0)));
    let index: HashMap<&str, usize> = order.iter().enumerate().map(|(i, t)| (t.0, i)).collect();
    let mut tiles = String::with_capacity(rows.len() * 2);
    for tx in rows {
        let i = index[tx.tx_type.as_str()].min(DIGITS.len() - 1);
        tiles.push(DIGITS[i] as char);
        tiles.push(match tx.result.as_str() {
            "tesSUCCESS" => 'a',
            r if r.starts_with("tec") => 'b',
            _ => 'c',
        });
    }
    let types = order
        .into_iter()
        .map(|(t, (ok, failed))| json!({"type": t, "ok": ok, "failed": failed}))
        .collect();
    (types, tiles)
}

struct LedgerValue {
    paid_drops: i64,
    paid_rlusd: f64,
    paid_unpriced: i64,
    traded_drops: i64,
    traded_rlusd: f64,
    traded_unpriced: i64,
}

impl LedgerValue {
    fn json(&self, price: Option<f64>) -> Value {
        let mut m = Map::new();
        m.insert("paid_xrp_drops".into(), json!(self.paid_drops));
        m.insert("paid_rlusd".into(), json!(self.paid_rlusd));
        m.insert("paid_unpriced".into(), json!(self.paid_unpriced));
        m.insert("traded_xrp_drops".into(), json!(self.traded_drops));
        m.insert("traded_rlusd".into(), json!(self.traded_rlusd));
        m.insert("traded_unpriced".into(), json!(self.traded_unpriced));
        m.insert(
            "paid_usd".into(),
            json!(usd(self.paid_drops, self.paid_rlusd, price)),
        );
        m.insert(
            "traded_usd".into(),
            json!(usd(self.traded_drops, self.traded_rlusd, price)),
        );
        Value::Object(m)
    }
}

/// The price for the page and the value rows of its ledgers.
fn read_value(value: &Connection, span: &Span) -> rusqlite::Result<Values> {
    let (lo, hi) = (span.lo, span.hi);
    let price = match span.top_close {
        Some(t) => window_price(value, t - PRICE_WINDOW_S, t + 1)?.0,
        None => None,
    };
    let mut stmt = value.prepare(Q_VALUES)?;
    let rows = stmt.query_map([lo, hi], |r| {
        Ok((
            r.get(0)?,
            LedgerValue {
                paid_drops: r.get(1)?,
                paid_rlusd: r.get(2)?,
                paid_unpriced: r.get(3)?,
                traded_drops: r.get(4)?,
                traded_rlusd: r.get(5)?,
                traded_unpriced: r.get(6)?,
            },
        ))
    })?;
    Ok((price, rows.collect::<rusqlite::Result<_>>()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    const T: i64 = 1_800_000_000;

    struct Fx {
        _dir: tempfile::TempDir,
        ingest: Connection,
        value: Connection,
    }

    fn fx() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        Fx {
            ingest: ingest_process::db::open(&dir.path().join("ingest.sqlite")).unwrap(),
            value: ingest_value::db::open(&dir.path().join("value.sqlite")).unwrap(),
            _dir: dir,
        }
    }

    /// A ledger with one row in `txs` per `(type, result)`.
    fn ledger(f: &Fx, seq: i64, txs: &[(&str, &str)]) {
        ledger_counted(f, seq, txs.len() as i64, txs);
    }

    fn ledger_counted(f: &Fx, seq: i64, tx_count: i64, txs: &[(&str, &str)]) {
        f.ingest
            .execute(
                "INSERT INTO ledgers (seq, hash, tx_root, close_time, tx_count, source)
                 VALUES (?1, 'H', 'R', ?2, ?3, 'light')",
                params![seq, T + seq, tx_count],
            )
            .unwrap();
        for (i, (tx_type, result)) in txs.iter().enumerate() {
            f.ingest
                .execute(
                    "INSERT INTO txs (ledger_seq, tx_index, hash, tx_type, result, close_time)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        seq,
                        i as i64,
                        format!("{seq}-{i}"),
                        tx_type,
                        result,
                        T + seq
                    ],
                )
                .unwrap();
        }
    }

    fn value(f: &Fx, seq: i64, paid: (i64, f64), traded: (i64, f64)) {
        f.value
            .execute(
                "INSERT INTO ledgers VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6, 2)",
                params![seq, T + seq, paid.0, paid.1, traded.0, traded.1],
            )
            .unwrap();
    }

    fn seqs(page: &Value) -> Vec<i64> {
        page["ledgers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["seq"].as_i64().unwrap())
            .collect()
    }

    fn get(f: &Fx, before: Option<i64>, limit: i64) -> Value {
        page(&f.ingest, Some(&f.value), before, limit).unwrap()
    }

    #[test]
    fn newest_page_is_contiguous_and_newest_first() {
        let f = fx();
        for seq in 10..=14 {
            ledger(&f, seq, &[("Payment", "tesSUCCESS")]);
        }
        let p = get(&f, None, 3);
        assert_eq!(seqs(&p), vec![14, 13, 12]);
        assert_eq!(p["newest"], 14);
        assert_eq!(p["oldest"], 10);
        assert_eq!(p["oldest_with_txs"], 10);
        assert_eq!(p["ledgers"][0]["close_time"], T + 14);
        assert_eq!(p["ledgers"][0]["source"], "light");
    }

    #[test]
    fn a_gap_inside_the_range_is_a_gap_card() {
        let f = fx();
        for seq in [10, 11, 13, 15] {
            ledger(&f, seq, &[]);
        }
        f.ingest
            .execute(
                "INSERT INTO gaps (seq, reason) VALUES (12, 'lgrNotFound')",
                [],
            )
            .unwrap();
        let p = get(&f, None, 10);
        assert_eq!(seqs(&p), vec![15, 14, 13, 12, 11, 10]);
        // 12 is in `gaps`, 14 is in neither table.
        assert_eq!(p["ledgers"][3], json!({"seq": 12, "gap": true}));
        assert_eq!(p["ledgers"][1], json!({"seq": 14, "gap": true}));
    }

    #[test]
    fn types_and_tiles_follow_the_transactions() {
        let f = fx();
        ledger(
            &f,
            7,
            &[
                ("Payment", "tesSUCCESS"),
                ("OfferCreate", "tecUNFUNDED_OFFER"),
                ("Payment", "tesSUCCESS"),
                ("Payment", "tefPAST_SEQ"),
            ],
        );
        let l = &get(&f, None, 1)["ledgers"][0];
        assert_eq!(
            l["types"],
            json!([
                {"type": "Payment", "ok": 2, "failed": 1},
                {"type": "OfferCreate", "ok": 0, "failed": 1},
            ])
        );
        assert_eq!(l["tiles"], "0a1b0a0c");
        assert_eq!(l["complete"], true);
        assert_eq!(l["tx_count"], 4);
    }

    #[test]
    fn equal_counts_are_ordered_by_name() {
        let f = fx();
        ledger(
            &f,
            7,
            &[("TrustSet", "tesSUCCESS"), ("AMMDeposit", "tesSUCCESS")],
        );
        let l = &get(&f, None, 1)["ledgers"][0];
        assert_eq!(l["types"][0]["type"], "AMMDeposit");
        assert_eq!(l["tiles"], "1a0a");
    }

    #[test]
    fn a_pruned_or_filtered_ledger_is_not_complete() {
        let f = fx();
        ledger_counted(
            &f,
            7,
            5,
            &[("Payment", "tesSUCCESS"), ("Payment", "tesSUCCESS")],
        );
        ledger_counted(&f, 8, 3, &[]);
        let p = get(&f, None, 2);
        for l in p["ledgers"].as_array().unwrap() {
            assert_eq!(l["complete"], false, "{l}");
            assert_eq!(l["tiles"], "");
            assert_eq!(l["types"], json!([]));
        }
        assert_eq!(p["ledgers"][0]["tx_count"], 3);
        assert_eq!(p["oldest_with_txs"], 7);
    }

    #[test]
    fn before_pages_back_and_is_clamped() {
        let f = fx();
        for seq in 10..=80 {
            ledger(&f, seq, &[]);
        }
        assert_eq!(seqs(&get(&f, Some(12), 5)), vec![11, 10]);
        assert_eq!(seqs(&get(&f, Some(999), 2)), vec![80, 79]);
        assert_eq!(seqs(&get(&f, Some(81), 2)), vec![80, 79]);
        // Below the first recorded ledger there is nothing: the nearest end is shown.
        assert_eq!(seqs(&get(&f, Some(3), 2)), vec![10]);
        assert_eq!(seqs(&get(&f, Some(i64::MIN), 2)), vec![10]);
        assert_eq!(seqs(&get(&f, None, 0)), vec![80]);
        assert_eq!(seqs(&get(&f, None, -4)), vec![80]);
        assert_eq!(seqs(&get(&f, None, 500)).len(), MAX_LIMIT as usize);
    }

    #[test]
    fn value_joins_by_ledger_and_prices_in_dollars() {
        let f = fx();
        ledger(&f, 10, &[]);
        ledger(&f, 11, &[]);
        value(&f, 10, (10_000_000, 5.0), (0, 0.0));
        value(&f, 11, (0, 3.0), (4_000_000, 1.0));
        let p = get(&f, None, 2);
        assert!(p["xrp_price"].is_null());
        assert_eq!(p["value_running"], true);
        let v = &p["ledgers"][1]["value"];
        assert_eq!(v["paid_xrp_drops"], 10_000_000);
        assert_eq!(v["paid_rlusd"], 5.0);
        assert_eq!(v["traded_unpriced"], 2);
        assert!(
            v["paid_usd"].is_null(),
            "XRP with no price has no dollar value"
        );
        assert_eq!(v["traded_usd"], 0.0);
        // RLUSD alone needs no price.
        assert_eq!(p["ledgers"][0]["value"]["paid_usd"], 3.0);

        f.value
            .execute("INSERT INTO prices VALUES (9, ?1, 0.5, 1)", [T + 9])
            .unwrap();
        f.value
            .execute("INSERT INTO prices VALUES (12, ?1, 9.0, 1)", [T + 12])
            .unwrap();
        let p = get(&f, None, 2);
        assert_eq!(p["xrp_price"], 0.5, "a later ledger's price is not used");
        assert_eq!(p["ledgers"][1]["value"]["paid_usd"], 10.0);
        assert_eq!(p["ledgers"][0]["value"]["traded_usd"], 3.0);
    }

    #[test]
    fn a_ledger_the_value_stage_has_not_reached_has_no_value() {
        let f = fx();
        ledger(&f, 10, &[]);
        let p = get(&f, None, 1);
        assert!(p["ledgers"][0]["value"].is_null());
        assert_eq!(p["value_running"], true);
    }

    #[test]
    fn without_a_value_database_cards_still_come() {
        let f = fx();
        ledger(&f, 10, &[("Payment", "tesSUCCESS")]);
        let p = page(&f.ingest, None, None, 5).unwrap();
        assert_eq!(p["value_running"], false);
        assert!(p["xrp_price"].is_null());
        assert!(p["ledgers"][0]["value"].is_null());
        assert_eq!(p["ledgers"][0]["tiles"], "0a");
    }

    #[test]
    fn an_empty_database_is_an_empty_page() {
        let f = fx();
        let p = get(&f, Some(5), 5);
        assert_eq!(p["ledgers"], json!([]));
        assert!(p["newest"].is_null() && p["oldest"].is_null());
        assert!(p["oldest_with_txs"].is_null());
    }

    #[test]
    fn more_than_35_types_share_the_last_digit() {
        let f = fx();
        let names: Vec<String> = (0..40).map(|i| format!("T{i:02}")).collect();
        let txs: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "tesSUCCESS")).collect();
        ledger(&f, 7, &txs);
        let l = &get(&f, None, 1)["ledgers"][0];
        let tiles = l["tiles"].as_str().unwrap();
        assert_eq!(tiles.len(), 80);
        assert_eq!(&tiles[68..72], "yaza");
        assert!(tiles.ends_with("zaza"));
        assert_eq!(l["types"].as_array().unwrap().len(), 40);
    }

    fn plan(conn: &Connection, sql: &str) -> String {
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let n = stmt.parameter_count();
        let rows: Vec<String> = stmt
            .query_map(rusqlite::params_from_iter(vec![1i64; n]), |r| r.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        rows.join("; ")
    }

    #[test]
    fn no_query_walks_a_whole_table() {
        let f = fx();
        for sql in INGEST_QUERIES {
            let p = plan(&f.ingest, sql);
            assert!(!p.contains("SCAN"), "{sql}\n  plans as: {p}");
        }
        for sql in VALUE_QUERIES {
            let p = plan(&f.value, sql);
            assert!(!p.contains("SCAN"), "{sql}\n  plans as: {p}");
        }
    }

    #[test]
    fn the_price_is_weighted_by_volume_not_one_sample() {
        let f = fx();
        ledger(&f, 10, &[("Payment", "tesSUCCESS")]);
        value(&f, 10, (2_000_000, 0.0), (0, 0.0));
        for (price, drops) in [(9.0, 1i64), (0.5, 1_000_000_000), (9.0, 1)] {
            f.value
                .execute(
                    "INSERT INTO prices VALUES (10, ?1, ?2, ?3)",
                    params![T + 10, price, drops],
                )
                .unwrap();
        }
        let p = get(&f, None, 1);
        assert_eq!(p["xrp_price"], 0.5);
        assert_eq!(p["ledgers"][0]["value"]["paid_usd"], 1.0);
    }

    /// The web tests check `web/src/__fixtures__/explorer.json` against the page's validator;
    /// this ties that file to what `page` really sends.
    #[test]
    fn the_web_fixture_has_the_keys_this_sends() {
        fn keys(v: &Value) -> Vec<String> {
            let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
            k.sort();
            k
        }
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("web/src/__fixtures__/explorer.json");
        let fixture: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let f = fx();
        ledger(&f, 10, &[("Payment", "tesSUCCESS")]);
        ledger(&f, 12, &[("Payment", "tecPATH_DRY")]);
        value(&f, 12, (1, 0.0), (1, 0.0));
        let sent = get(&f, None, 3);
        assert_eq!(keys(&fixture), keys(&sent));
        let pick = |page: &Value, gap: bool| -> Value {
            page["ledgers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c.get("gap").is_some() == gap && (gap || !c["value"].is_null()))
                .cloned()
                .unwrap()
        };
        assert_eq!(keys(&pick(&fixture, true)), keys(&pick(&sent, true)));
        let (theirs, ours) = (pick(&fixture, false), pick(&sent, false));
        assert_eq!(keys(&theirs), keys(&ours));
        assert_eq!(keys(&theirs["value"]), keys(&ours["value"]));
        assert_eq!(keys(&theirs["types"][0]), keys(&ours["types"][0]));
    }
}
