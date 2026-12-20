//! `/api/unusual`: the Events tab's data: the last week's events in `events.sqlite`, newest first.
//! Each comes with what its pool held later, and `outcomes` sums that up over every event stored.
//! (`/api/events` is the live ledger stream.) They are rare, so there is no window to choose.

use crate::db::Pool;
use crate::model::Window;
use crate::side_db::{ingest_tip, SideDb};
use anyhow::Result;
use ingest_events::detect::LEARNING_SECS;
use ingest_events::follow::AFTER_SECS;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub struct UnusualApi {
    db: SideDb,
}

impl UnusualApi {
    pub fn new(path: &Path) -> UnusualApi {
        UnusualApi {
            db: SideDb::new("events", PathBuf::from(path), ingest_events::SCHEMA_VERSION),
        }
    }

    /// The JSON body at time `now`. Blocks: call it from a blocking thread.
    pub fn body(&self, ingest: &Pool, now: i64) -> Result<Vec<u8>> {
        // There is one answer, so one cache entry.
        self.db
            .body(Window::H1, now, |conn| query(conn, ingest, now))
    }
}

/// How far back events are shown.
const SHOW_SECS: i64 = 7 * 86_400;
/// Events listed; the counts cover them all.
const LIST_MAX: i64 = 50;

fn query(conn: &Connection, ingest: &Pool, now: i64) -> rusqlite::Result<Value> {
    let from = now - SHOW_SECS;
    let count = |kind: &str| -> rusqlite::Result<i64> {
        conn.query_row(
            "SELECT count(*) FROM events WHERE kind = ?1 AND close_time >= ?2",
            params![kind, from],
            |r| r.get(0),
        )
    };
    let mut events: Vec<Value> = conn
        .prepare_cached(
            "SELECT id, kind, seq, close_time, hash, account, amm, currency, issuer, detail
             FROM events WHERE close_time >= ?1 ORDER BY close_time DESC, id DESC LIMIT ?2",
        )?
        .query_map([from, LIST_MAX], |r| {
            let token = r
                .get::<_, Option<String>>(7)?
                .zip(r.get::<_, Option<String>>(8)?);
            let detail: String = r.get(9)?;
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "kind": r.get::<_, String>(1)?,
                "seq": r.get::<_, i64>(2)?,
                "close_time": r.get::<_, i64>(3)?,
                "hash": r.get::<_, Option<String>>(4)?,
                "account": r.get::<_, String>(5)?,
                "amm": r.get::<_, Option<String>>(6)?,
                "token": token.map(|(c, i)| {
                    let label = ingest_value::token_label(&c);
                    json!({"currency": c, "issuer": i, "label": label})
                }),
                "detail": serde_json::from_str::<Value>(&detail).unwrap_or_default(),
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for e in &mut events {
        e["after"] = Value::Array(after(conn, e["id"].as_i64().unwrap_or_default())?);
    }
    Ok(json!({
        "running": true,
        "counts": {
            "withdrawal": count("withdrawal")?, "price_drop": count("price_drop")?,
            "new_group": count("new_group")?,
        },
        "watched": watched(conn, ingest, from, now)?,
        "events": events,
        "outcomes": outcomes(conn)?,
    }))
}

/// Whether a follow-up found at most a hundredth of the XRP the pool held at its event: there is no
/// price to speak of then. NULL when not known.
const EMPTIED: &str = "(f.xrp <= 0 OR f.tokens <= 0 OR f.xrp <= 0.01
    * coalesce(json_extract(e.detail, '$.xrp'), json_extract(e.detail, '$.xrp_after'), 0))";

/// The pool's price in a follow-up against that right after its event, as a change: -0.1 is 10%
/// lower. NULL when either is not known.
const CHANGE: &str = "f.xrp / f.tokens / json_extract(e.detail, '$.price') - 1";

/// What the pool of event `id` held later, soonest first.
fn after(conn: &Connection, id: i64) -> rusqlite::Result<Vec<Value>> {
    conn.prepare_cached(&format!(
        "SELECT f.after_secs, f.at, f.xrp, {CHANGE}, {EMPTIED} FROM followups f JOIN events e ON e.id = f.event_id
         WHERE f.event_id = ?1 ORDER BY f.after_secs"
    ))?
    .query_map([id], |r| {
        let xrp: Option<f64> = r.get(2)?;
        let emptied = r.get::<_, Option<bool>>(4)?.unwrap_or(false);
        let state = match (r.get::<_, Option<i64>>(1)?, xrp) {
            (None, _) => "pending",
            (_, None) => "unknown",
            _ if emptied => "emptied",
            _ => "known",
        };
        Ok(json!({
            "secs": r.get::<_, i64>(0)?, "state": state, "xrp": xrp,
            "change": r.get::<_, Option<f64>>(3)?.filter(|_| !emptied),
        }))
    })?
    .collect()
}

/// Price drops, then withdrawals by label. An emptied pool has no price to follow.
const GROUPS: [&str; 3] = ["price_drop", "brief", "unclear"];

/// The median price change after each group of events, how many it is of, and in how many more the
/// pool was emptied by then.
fn outcomes(conn: &Connection) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {EMPTIED}, {CHANGE} AS change FROM followups f JOIN events e ON e.id = f.event_id
         WHERE coalesce(json_extract(e.detail, '$.label'), e.kind) = ?1 AND f.after_secs = ?2
            AND f.xrp IS NOT NULL ORDER BY change"
    ))?;
    let mut out = Vec::new();
    for group in GROUPS {
        let mut after = Vec::new();
        for secs in AFTER_SECS {
            let found: Vec<(bool, Option<f64>)> = stmt
                .query_map(params![group, secs], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let emptied = found.iter().filter(|f| f.0).count();
            let changes: Vec<f64> = (found.iter().filter(|f| !f.0))
                .filter_map(|f| f.1)
                .collect();
            after.push(json!({
                "secs": secs, "known": changes.len(), "emptied": emptied,
                "median": median(&changes),
            }));
        }
        out.push(json!({"group": group, "after": after}));
    }
    Ok(out)
}

fn median(sorted: &[f64]) -> Option<f64> {
    let mid = sorted.len() / 2;
    match sorted.len() {
        0 => None,
        n if n % 2 == 1 => Some(sorted[mid]),
        _ => Some((sorted[mid - 1] + sorted[mid]) / 2.0),
    }
}

/// The ledgers of the time shown that the stage has read. Events in missing ones are not known.
fn watched(conn: &Connection, ingest: &Pool, from: i64, now: i64) -> rusqlite::Result<Value> {
    let (since, first, last, ledgers): (Option<i64>, Option<i64>, Option<i64>, i64) = conn
        .query_row(
            "SELECT min(close_time), min(seq), max(seq), count(*) FROM ledgers
             WHERE close_time >= ?1",
            [from],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
    let begun: Option<i64> =
        conn.query_row("SELECT min(close_time) FROM ledgers", [], |r| r.get(0))?;
    let missing = first.zip(last).map_or(0, |(f, l)| l - f + 1 - ledgers);
    Ok(json!({
        "since": since,
        "ledgers": ledgers,
        "missing": missing,
        "lag_ledgers": ingest_tip(ingest).zip(last).map(|((tip, _), l)| tip - l),
        "learning_until": begun.map(|b| b + LEARNING_SECS).filter(|until| *until > now),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 86_400;

    struct Fx {
        dir: tempfile::TempDir,
        ingest: Pool,
        events: Connection,
    }

    fn fx() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let ing = dir.path().join("ingest.sqlite");
        ingest_process::db::open(&ing).unwrap();
        Fx {
            ingest: Pool::new(&ing).unwrap(),
            events: ingest_events::db::open(&dir.path().join("events.sqlite")).unwrap(),
            dir,
        }
    }

    impl Fx {
        fn event(&self, kind: &str, seq: i64, at: i64, currency: Option<&str>, detail: Value) {
            self.events
                .execute(
                    "INSERT INTO events (kind, seq, tx_index, close_time, hash, account, amm,
                        currency, issuer, detail)
                     VALUES (?1, ?2, 0, ?3, 'H', 'rA', 'rPool', ?4, 'rIss', ?5)",
                    params![kind, seq, at, currency, detail.to_string()],
                )
                .unwrap();
        }

        fn ledger(&self, seq: i64, at: i64) {
            self.events
                .execute(
                    "INSERT INTO ledgers (seq, close_time) VALUES (?1, ?2)",
                    [seq, at],
                )
                .unwrap();
        }

        fn get(&self) -> Value {
            let api = UnusualApi::new(&self.dir.path().join("events.sqlite"));
            serde_json::from_slice(&api.body(&self.ingest, NOW).unwrap()).unwrap()
        }
    }

    #[test]
    fn missing_file_reports_not_running() {
        let f = fx();
        let api = UnusualApi::new(&f.dir.path().join("none.sqlite"));
        let v: Value = serde_json::from_slice(&api.body(&f.ingest, NOW).unwrap()).unwrap();
        assert_eq!(v, json!({"running": false, "reason": "not started"}));
    }

    #[test]
    fn lists_the_week_newest_first_with_readable_tokens() {
        let f = fx();
        f.event("price_drop", 5, NOW - 8 * DAY, Some("OLD"), json!({}));
        f.event("withdrawal", 10, NOW - DAY, None, json!({"label": "brief"}));
        // A group is recorded after later events, but belongs where its burst began.
        f.event(
            "price_drop",
            30,
            NOW - 50,
            Some("5245414C00000000000000000000000000000000"),
            json!({"fall": 0.2}),
        );
        f.event("new_group", 20, NOW - 100, Some("FOO"), json!({"new": 11}));
        let v = f.get();
        assert_eq!(
            v["counts"],
            json!({"withdrawal": 1, "price_drop": 1, "new_group": 1})
        );
        let e = v["events"].as_array().unwrap();
        assert_eq!(
            e.iter().map(|e| e["seq"].clone()).collect::<Vec<_>>(),
            [30, 20, 10]
        );
        assert_eq!(
            e[0],
            json!({"id": 3, "kind": "price_drop", "seq": 30, "close_time": NOW - 50, "hash": "H",
                   "account": "rA", "amm": "rPool", "detail": {"fall": 0.2}, "after": [],
                   "token": {"currency": "5245414C00000000000000000000000000000000",
                             "issuer": "rIss", "label": "REAL"}})
        );
        assert!(e[2]["token"].is_null());
    }

    #[test]
    fn lists_at_most_fifty_but_counts_them_all() {
        let f = fx();
        for i in 0..60 {
            f.event("withdrawal", i, NOW - 1000 + i, Some("FOO"), json!({}));
        }
        let v = f.get();
        assert_eq!(v["events"].as_array().unwrap().len(), 50);
        assert_eq!(v["events"][0]["seq"], 59);
        assert_eq!(v["counts"]["withdrawal"], 60);
    }

    /// One lookup of event `id`: at `at`, or still to come.
    fn after(f: &Fx, id: i64, secs: i64, at: Option<i64>, pool: Option<(f64, f64)>) {
        f.events
            .execute(
                "INSERT INTO followups (event_id, after_secs, due, at, xrp, tokens)
                 VALUES (?1, ?2, 0, ?3, ?4, ?5)",
                params![id, secs, at, pool.map(|p| p.0), pool.map(|p| p.1)],
            )
            .unwrap();
    }

    #[test]
    fn events_say_what_their_pool_held_later() {
        let f = fx();
        let at = NOW - 2 * DAY;
        f.event("price_drop", 5, at, None, json!({"price": 10.0}));
        after(&f, 1, 86_400, Some(at + DAY), None);
        after(&f, 1, 3_600, Some(at + 3_604), Some((1200.0, 100.0)));
        after(&f, 1, 604_800, None, None);
        f.event(
            "withdrawal",
            4,
            at - 1,
            None,
            json!({"label": "emptied", "price": null}),
        );
        after(&f, 2, 3_600, Some(at + 3_600), Some((0.0, 0.0)));
        let v = f.get();
        let change = v["events"][0]["after"][0]["change"].as_f64().unwrap();
        assert!((change - 0.2).abs() < 1e-9);
        assert_eq!(v["events"][0]["after"][0]["xrp"], 1200.0);
        assert_eq!(
            v["events"][0]["after"].as_array().unwrap()[1..],
            [
                json!({"secs": 86_400, "state": "unknown", "xrp": null, "change": null}),
                json!({"secs": 604_800, "state": "pending", "xrp": null, "change": null})
            ]
        );
        // An empty pool has no price.
        assert_eq!(
            v["events"][1]["after"],
            json!([{"secs": 3_600, "state": "emptied", "xrp": 0.0, "change": null}])
        );
    }

    #[test]
    fn outcomes_are_the_median_change_over_all_events() {
        let f = fx();
        // Older than the week listed, as any event a week old is.
        for (i, price) in [5.0, 8.0, 9.0, 20.0].into_iter().enumerate() {
            f.event(
                "price_drop",
                i as i64,
                NOW - 9 * DAY,
                None,
                json!({"price": 10.0}),
            );
            after(&f, i as i64 + 1, 604_800, Some(NOW), Some((price, 1.0)));
        }
        f.event("price_drop", 9, NOW, None, json!({"price": 10.0}));
        after(&f, 5, 604_800, Some(NOW), None);
        f.event(
            "withdrawal",
            10,
            NOW,
            None,
            json!({"label": "brief", "price": 10.0}),
        );
        after(&f, 6, 3_600, Some(NOW), Some((7.0, 1.0)));
        let v = f.get();
        let o = v["outcomes"].as_array().unwrap();
        let groups: Vec<_> = o.iter().map(|o| o["group"].as_str().unwrap()).collect();
        assert_eq!(groups, ["price_drop", "brief", "unclear"]);
        assert_eq!(
            o[0]["after"][0],
            json!({"secs": 3_600, "known": 0, "emptied": 0, "median": null})
        );
        assert_eq!(
            (&o[0]["after"][2]["secs"], &o[0]["after"][2]["known"]),
            (&json!(604_800), &json!(4))
        );
        let median = |g: usize, a: usize| o[g]["after"][a]["median"].as_f64().unwrap();
        assert!((median(0, 2) - -0.15).abs() < 1e-9);
        assert!((median(1, 0) - -0.3).abs() < 1e-9);
    }

    #[test]
    fn outcomes_count_the_pools_that_were_emptied_since() {
        let f = fx();
        let held = json!({"price": 10.0, "xrp": 6e9});
        // Empty, down to dust at an absurd price, and alive.
        for (i, pool) in [(0.0, 0.0), (1e6, 1.0), (5e9, 5e8)].into_iter().enumerate() {
            f.event("price_drop", i as i64, NOW - DAY, None, held.clone());
            after(&f, i as i64 + 1, 3_600, Some(NOW), Some(pool));
        }
        let v = f.get();
        assert_eq!(
            v["outcomes"][0]["after"][0],
            json!({"secs": 3_600, "known": 1, "emptied": 2, "median": 0.0})
        );
        let states: Vec<_> = (v["events"].as_array().unwrap().iter())
            .map(|e| {
                (
                    e["after"][0]["state"].clone(),
                    e["after"][0]["change"].clone(),
                )
            })
            .collect();
        assert_eq!(
            states,
            [
                (json!("known"), json!(0.0)),
                (json!("emptied"), Value::Null),
                (json!("emptied"), Value::Null)
            ]
        );
    }

    #[test]
    fn says_what_was_watched() {
        let f = fx();
        assert_eq!(
            f.get()["watched"],
            json!({"since": null, "ledgers": 0, "missing": 0, "lag_ledgers": null, "learning_until": null})
        );
        let ing = Connection::open(f.dir.path().join("ingest.sqlite")).unwrap();
        ing.execute(
            "INSERT INTO ledgers (seq, hash, tx_root, close_time, tx_count) VALUES (110, 'h', 'r', ?1, 0)",
            [NOW],
        )
        .unwrap();
        f.ledger(100, NOW - 400);
        f.ledger(101, NOW - 396);
        f.ledger(105, NOW - 380);
        assert_eq!(
            f.get()["watched"],
            json!({"since": NOW - 400, "ledgers": 3, "missing": 3, "lag_ledgers": 5,
                   "learning_until": NOW - 400 + DAY})
        );
        // Only the week shown counts, and after a day it has learnt.
        f.ledger(50, NOW - 9 * DAY);
        let w = f.get()["watched"].clone();
        assert_eq!((&w["since"], &w["missing"]), (&json!(NOW - 400), &json!(3)));
        assert!(w["learning_until"].is_null());
    }
}
