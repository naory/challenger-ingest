//! `/api/route`: the Routes tab's data, read from `route.sqlite`.
//!
//! Most failed swaps come in bursts: hundreds of accounts failing the same conversion within a
//! few ledgers. A burst is reported as one event, so it does not swamp everything else.

use crate::db::Pool;
use crate::model::Window;
use crate::side_db::{window_bounds, Bounds, SideDb};
use crate::value::expected_ledgers;
use anyhow::Result;
use ingest_route::{BURST_GAP_LEDGERS, BURST_MIN_ACCOUNTS, BURST_MIN_FAILURES};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Rows in each top list.
const TOP_N: usize = 10;
/// Failures are read from this long before the window, so that a burst running across its start
/// is recognised. Only what falls inside the window is counted.
pub(crate) const BURST_LEAD_SECS: i64 = 600;

/// A token: (currency, issuer).
pub(crate) type Token = (String, String);

pub(crate) fn is_xrp(t: &Token) -> bool {
    t.0 == "XRP" && t.1.is_empty()
}

fn token_json(t: &Token) -> Value {
    json!({"currency": t.0, "issuer": t.1, "label": ingest_value::token_label(&t.0)})
}

fn share(part: i64, total: i64) -> Value {
    if total == 0 {
        Value::Null
    } else {
        json!(part as f64 / total as f64)
    }
}

pub(crate) struct Failure {
    pub seq: i64,
    pub close_time: i64,
    pub account: String,
}

/// Splits one conversion's failures, in ledger order, wherever the gap is too long for a burst.
pub(crate) fn runs(failures: &[Failure]) -> impl Iterator<Item = &[Failure]> {
    failures.chunk_by(|a, b| b.seq - a.seq <= BURST_GAP_LEDGERS)
}

fn accounts(run: &[Failure]) -> usize {
    run.iter()
        .map(|f| f.account.as_str())
        .collect::<HashSet<_>>()
        .len()
}

pub(crate) fn is_burst(run: &[Failure]) -> bool {
    run.len() >= BURST_MIN_FAILURES && accounts(run) >= BURST_MIN_ACCOUNTS
}

/// The part of a burst inside the window.
struct Burst<'a> {
    from: &'a Token,
    to: &'a Token,
    run: &'a [Failure],
}

#[derive(Default)]
struct TokenAgg {
    succeeded: i64,
    other_failures: i64,
    bursts: i64,
    burst_failures: i64,
}

impl TokenAgg {
    /// What the token is ranked by: a burst counts once.
    fn events(&self) -> i64 {
        self.succeeded + self.other_failures + self.bursts
    }
}

pub struct RouteApi {
    db: SideDb,
}

impl RouteApi {
    pub fn new(path: &Path) -> RouteApi {
        RouteApi {
            db: SideDb::new("route", PathBuf::from(path), ingest_route::SCHEMA_VERSION),
        }
    }

    /// The JSON body for `window` at time `now`, with the window anchored on the tip of
    /// `ingest`. Blocks: call it from a blocking thread.
    pub fn body(&self, ingest: &Pool, window: Window, now: i64) -> Result<Vec<u8>> {
        self.db
            .body(window, now, |conn| query(conn, ingest, window, now))
    }
}

/// Applies `f` to each token of a conversion that is not XRP.
fn each_token(
    by_token: &mut HashMap<Token, TokenAgg>,
    (from, to): &(Token, Token),
    f: impl Fn(&mut TokenAgg),
) {
    for t in [from, to] {
        if !is_xrp(t) {
            f(by_token.entry(t.clone()).or_default());
        }
    }
}

/// How much of the window the route stage has processed.
pub(crate) fn coverage(
    conn: &Connection,
    ingest: &Pool,
    start: i64,
    end: i64,
    tip_seq: Option<i64>,
) -> rusqlite::Result<Value> {
    let (first, last, in_window): (Option<i64>, Option<i64>, i64) = conn.query_row(
        "SELECT min(seq), max(seq), count(*) FROM ledgers WHERE close_time >= ?1 AND close_time < ?2",
        [start, end],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let newest: Option<i64> = conn.query_row("SELECT max(seq) FROM ledgers", [], |r| r.get(0))?;
    Ok(json!({
        "first_ledger": first, "last_ledger": last, "ledgers_in_window": in_window,
        "expected_ledgers": expected_ledgers(ingest, start, tip_seq, last),
        "lag_ledgers": tip_seq.zip(newest).map(|(t, l)| t - l),
    }))
}

fn query(conn: &Connection, ingest: &Pool, window: Window, now: i64) -> rusqlite::Result<Value> {
    let Bounds {
        start,
        end,
        tip_seq,
    } = window_bounds(ingest, window, now);

    let (mut amm, mut book, mut both, mut none) = (0i64, 0i64, 0i64, 0i64);
    let (mut split, mut multi_step, mut split_multi_step) = (0i64, 0i64, 0i64);
    let (mut failed, mut sales, mut flips) = (0i64, 0i64, 0i64);
    let mut senders: HashSet<String> = HashSet::new();
    let mut succeeded: HashMap<(Token, Token), i64> = HashMap::new();
    let mut failures: HashMap<(Token, Token), Vec<Failure>> = HashMap::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT seq, close_time, account, from_currency, from_issuer, to_currency, to_issuer,
                    result = 'tesSUCCESS', offers, pools, flip, combined
             FROM swaps WHERE close_time >= ?1 AND close_time < ?2 ORDER BY seq, tx_index",
        )?;
        let mut rows = stmt.query([start - BURST_LEAD_SECS, end])?;
        while let Some(r) = rows.next()? {
            let close_time: i64 = r.get(1)?;
            let in_window = close_time >= start;
            let ok: bool = r.get(7)?;
            if ok && !in_window {
                continue;
            }
            let pair: (Token, Token) = ((r.get(3)?, r.get(4)?), (r.get(5)?, r.get(6)?));
            let account: String = r.get(2)?;
            if in_window && !senders.contains(&account) {
                senders.insert(account.clone());
            }
            if !ok {
                failed += i64::from(in_window);
                failures.entry(pair).or_default().push(Failure {
                    seq: r.get(0)?,
                    close_time,
                    account,
                });
                continue;
            }
            let (offers, pools): (i64, i64) = (r.get(8)?, r.get(9)?);
            *match (pools > 0, offers > 0) {
                (true, false) => &mut amm,
                (false, true) => &mut book,
                (true, true) => &mut both,
                (false, false) => &mut none,
            } += 1;
            match r.get::<_, Option<String>>(11)?.as_deref() {
                Some("split") => split += 1,
                Some("multi_step") => multi_step += 1,
                Some("split_multi_step") => split_multi_step += 1,
                _ => {}
            }
            if !is_xrp(&pair.0) {
                sales += 1;
                flips += i64::from(r.get::<_, bool>(10)?);
            }
            *succeeded.entry(pair).or_default() += 1;
        }
    }

    let mut by_token: HashMap<Token, TokenAgg> = HashMap::new();
    for (pair, n) in &succeeded {
        each_token(&mut by_token, pair, |a| a.succeeded += n);
    }
    let mut bursts: Vec<Burst> = Vec::new();
    for (pair, fails) in &failures {
        for run in runs(fails) {
            let burst = is_burst(run);
            let inside = &run[run.partition_point(|f| f.close_time < start)..];
            if inside.is_empty() {
                continue;
            }
            let n = inside.len() as i64;
            each_token(&mut by_token, pair, |a| {
                if burst {
                    a.bursts += 1;
                    a.burst_failures += n;
                } else {
                    a.other_failures += n;
                }
            });
            if burst {
                bursts.push(Burst {
                    from: &pair.0,
                    to: &pair.1,
                    run: inside,
                });
            }
        }
    }
    let n_bursts = bursts.len();
    let burst_failures: i64 = bursts.iter().map(|b| b.run.len() as i64).sum();

    bursts.sort_unstable_by(|a, b| {
        (b.run.len().cmp(&a.run.len()))
            .then(b.run[0].seq.cmp(&a.run[0].seq))
            .then_with(|| (a.from, a.to).cmp(&(b.from, b.to)))
    });
    let bursts: Vec<Value> = bursts
        .iter()
        .take(TOP_N)
        .map(|b| {
            let (head, tail) = (&b.run[0], &b.run[b.run.len() - 1]);
            json!({
                "from": token_json(b.from), "to": token_json(b.to),
                "start": head.close_time, "first_ledger": head.seq, "last_ledger": tail.seq,
                "failures": b.run.len(), "accounts": accounts(b.run),
            })
        })
        .collect();

    let mut tokens: Vec<(Token, TokenAgg)> = by_token.into_iter().collect();
    tokens.sort_unstable_by(|a, b| (b.1.events().cmp(&a.1.events())).then_with(|| a.0.cmp(&b.0)));
    let tokens: Vec<Value> = tokens
        .iter()
        .take(TOP_N)
        .map(|(t, a)| {
            json!({
                "currency": t.0, "issuer": t.1, "label": ingest_value::token_label(&t.0),
                "succeeded": a.succeeded, "other_failures": a.other_failures,
                "bursts": a.bursts, "burst_failures": a.burst_failures,
            })
        })
        .collect();

    let ok = amm + book + both + none;
    Ok(json!({
        "running": true,
        "window": window.as_str(),
        "window_start": start,
        "window_end": end,
        "coverage": coverage(conn, ingest, start, end, tip_seq)?,
        "totals": {
            "swaps": ok + failed, "succeeded": ok, "bursts": n_bursts,
            "burst_failures": burst_failures, "other_failures": failed - burst_failures,
            "accounts": senders.len(),
        },
        "routes": { "amm": amm, "book": book, "both": both, "none": none },
        // How the `both` swaps combined pools and offers.
        "combined": {
            "split": split, "multi_step": multi_step, "split_multi_step": split_multi_step,
        },
        "flips": { "count": flips, "sales": sales, "share": share(flips, sales) },
        "tokens": tokens,
        "bursts": bursts,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    const NOW: i64 = 1_800_000_000;
    const XRP: (&str, &str) = ("XRP", "");
    const FOO: (&str, &str) = ("FOO", "rFoo");
    const BAR: (&str, &str) = ("BAR", "rBar");

    struct Fx {
        _dir: tempfile::TempDir,
        path: PathBuf,
        ingest: Pool,
        conn: Connection,
        next: std::cell::Cell<i64>,
    }

    fn fx() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let ing = dir.path().join("ingest.sqlite");
        ingest_process::db::open(&ing).unwrap();
        let path = dir.path().join("route.sqlite");
        Fx {
            conn: ingest_route::db::open(&path).unwrap(),
            path,
            ingest: Pool::new(&ing).unwrap(),
            _dir: dir,
            next: Default::default(),
        }
    }

    struct S {
        seq: i64,
        account: String,
        from: (&'static str, &'static str),
        to: (&'static str, &'static str),
        result: &'static str,
        offers: i64,
        pools: i64,
        flip: bool,
        combined: Option<&'static str>,
    }

    /// A successful AMM sale of FOO for XRP in ledger `seq`.
    fn s(seq: i64) -> S {
        S {
            seq,
            account: "rA".into(),
            from: FOO,
            to: XRP,
            result: "tesSUCCESS",
            offers: 0,
            pools: 1,
            flip: false,
            combined: None,
        }
    }

    /// Ledger 1000 closes 1000 s before `NOW`; ledgers are 4 s apart.
    fn close(seq: i64) -> i64 {
        NOW - 1000 + (seq - 1000) * 4
    }

    impl Fx {
        fn add(&self, x: S) {
            let i = self.next.get();
            self.next.set(i + 1);
            self.conn
                .execute(
                    "INSERT INTO swaps (seq, tx_index, close_time, hash, account, to_self, from_currency,
                        from_issuer, to_currency, to_issuer, result, partial, paths, offers, pools, combined,
                        sent, delivered, flip, fee_drops)
                     VALUES (?1,?2,?3,?4,?5,1,?6,?7,?8,?9,?10,0,0,?11,?12,?14,NULL,NULL,?13,0)",
                    params![
                        x.seq, i, close(x.seq), format!("H{i}"), x.account, x.from.0, x.from.1,
                        x.to.0, x.to.1, x.result, x.offers, x.pools, x.flip, x.combined
                    ],
                )
                .unwrap();
        }

        /// `n` dry FOO sales in ledger `seq`, from accounts `first..first + n`.
        fn dry(&self, seq: i64, first: usize, n: usize) {
            for a in first..first + n {
                self.add(S {
                    account: format!("r{a}"),
                    result: "tecPATH_DRY",
                    pools: 0,
                    ..s(seq)
                });
            }
        }

        fn get(&self) -> Value {
            let api = RouteApi::new(&self.path);
            serde_json::from_slice(&api.body(&self.ingest, Window::H1, NOW).unwrap()).unwrap()
        }
    }

    #[test]
    fn missing_db_reports_not_running() {
        let f = fx();
        let api = RouteApi::new(&f.path.with_file_name("none.sqlite"));
        let v: Value =
            serde_json::from_slice(&api.body(&f.ingest, Window::H1, NOW).unwrap()).unwrap();
        assert_eq!(v, json!({"running": false, "reason": "not started"}));
    }

    #[test]
    fn empty_window_has_null_shares_and_no_rows() {
        let v = fx().get();
        assert_eq!(v["running"], true);
        assert_eq!(v["window"], "1h");
        assert_eq!(v["totals"]["swaps"], 0);
        assert!(v["flips"]["share"].is_null(), "{v}");
        assert_eq!(v["tokens"], json!([]));
        assert_eq!(v["bursts"], json!([]));
        assert!(v["coverage"]["last_ledger"].is_null());
    }

    #[test]
    fn successful_swaps_split_by_route() {
        let f = fx();
        f.add(s(1000));
        f.add(s(1000));
        f.add(S {
            offers: 2,
            pools: 0,
            ..s(1000)
        });
        f.add(S {
            offers: 1,
            pools: 1,
            ..s(1000)
        });
        f.add(S {
            offers: 0,
            pools: 0,
            ..s(1000)
        });
        f.dry(1000, 0, 1);
        let v = f.get();
        assert_eq!(
            v["routes"],
            json!({"amm": 2, "book": 1, "both": 1, "none": 1})
        );
        assert_eq!(v["totals"]["swaps"], 6);
        assert_eq!(v["totals"]["succeeded"], 5);
        assert_eq!(v["totals"]["accounts"], 2);
    }

    #[test]
    fn combined_routes_split_by_kind() {
        let f = fx();
        let both = |kind| S {
            offers: 1,
            combined: Some(kind),
            ..s(1000)
        };
        f.add(both("split"));
        f.add(both("split"));
        f.add(both("multi_step"));
        f.add(both("split_multi_step"));
        f.add(s(1000));
        let v = f.get();
        assert_eq!(v["routes"]["both"], 4);
        assert_eq!(
            v["combined"],
            json!({"split": 2, "multi_step": 1, "split_multi_step": 1})
        );
    }

    #[test]
    fn flips_are_a_share_of_successful_token_sales() {
        let f = fx();
        f.add(S {
            flip: true,
            ..s(1000)
        });
        f.add(s(1000));
        // Buying with XRP is not a token sale.
        f.add(S {
            from: XRP,
            to: FOO,
            ..s(1000)
        });
        assert_eq!(
            f.get()["flips"],
            json!({"count": 1, "sales": 2, "share": 0.5})
        );
    }

    #[test]
    fn a_burst_is_one_event() {
        let f = fx();
        f.dry(1000, 0, 15);
        f.dry(1005, 15, 15); // 5 ledgers later: the same burst
        f.add(s(1006));
        let v = f.get();
        assert_eq!(v["totals"]["bursts"], 1);
        assert_eq!(v["totals"]["burst_failures"], 30);
        assert_eq!(v["totals"]["other_failures"], 0);
        let b = &v["bursts"][0];
        assert_eq!(b["from"]["label"], "FOO");
        assert_eq!(b["to"]["label"], "XRP");
        assert_eq!((&b["failures"], &b["accounts"]), (&json!(30), &json!(30)));
        assert_eq!(
            (&b["first_ledger"], &b["last_ledger"]),
            (&json!(1000), &json!(1005))
        );
        assert_eq!(b["start"], close(1000));
        let t = &v["tokens"][0];
        assert_eq!(t["label"], "FOO");
        assert_eq!(t["succeeded"], 1);
        assert_eq!(t["other_failures"], 0);
        assert_eq!(t["bursts"], 1);
        assert_eq!(t["burst_failures"], 30);
    }

    #[test]
    fn a_gap_over_five_ledgers_ends_a_burst() {
        let f = fx();
        f.dry(1000, 0, 20);
        f.dry(1006, 0, 20);
        assert_eq!(f.get()["totals"]["bursts"], 2);
    }

    #[test]
    fn few_failures_or_few_accounts_are_not_a_burst() {
        let f = fx();
        f.dry(1000, 0, 19);
        for _ in 0..3 {
            f.dry(1100, 0, 9); // 27 failures, 9 accounts
        }
        let v = f.get();
        assert_eq!(v["totals"]["bursts"], 0);
        assert_eq!(v["totals"]["other_failures"], 46);
    }

    #[test]
    fn tokens_rank_by_events_not_by_failures() {
        let f = fx();
        f.dry(1000, 0, 50);
        for _ in 0..3 {
            f.add(S {
                from: BAR,
                ..s(1000)
            });
        }
        let v = f.get();
        assert_eq!(v["tokens"][0]["label"], "BAR");
        assert_eq!(v["tokens"][1]["label"], "FOO");
    }

    #[test]
    fn a_token_to_token_swap_counts_for_both() {
        let f = fx();
        f.add(S { to: BAR, ..s(1000) });
        let v = f.get();
        assert_eq!(v["tokens"].as_array().unwrap().len(), 2);
        assert_eq!(v["totals"]["swaps"], 1);
    }

    #[test]
    fn a_burst_crossing_the_window_start_is_recognised_and_counts_only_inside() {
        let f = fx();
        // The 1h window is [NOW + 60 - 3600, NOW + 60) (NOW starts a minute).
        let first = (0..1000).find(|&q| close(q) >= NOW + 60 - 3600).unwrap();
        f.dry(first - 1, 0, 15);
        f.dry(first, 15, 15);
        let v = f.get();
        assert_eq!(v["totals"]["swaps"], 15);
        assert_eq!(v["totals"]["bursts"], 1);
        assert_eq!(v["totals"]["burst_failures"], 15);
        assert_eq!(v["bursts"][0]["first_ledger"], first);
    }

    #[test]
    fn coverage_is_measured_against_the_ingest_ledgers() {
        let f = fx();
        let ing = Connection::open(f._dir.path().join("ingest.sqlite")).unwrap();
        for seq in 1000..1010 {
            ing.execute(
                "INSERT INTO ledgers (seq, hash, tx_root, close_time, tx_count) VALUES (?1, ?1, ?1, ?2, 0)",
                params![seq, close(seq)],
            )
            .unwrap();
        }
        for seq in [1000, 1001, 1004] {
            f.conn
                .execute(
                    "INSERT INTO ledgers VALUES (?1, ?2)",
                    params![seq, close(seq)],
                )
                .unwrap();
        }
        assert_eq!(
            f.get()["coverage"],
            json!({"first_ledger": 1000, "last_ledger": 1004, "ledgers_in_window": 3,
                   "expected_ledgers": 5, "lag_ledgers": 5})
        );
    }
}
