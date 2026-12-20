//! `/api/bots`: the Bots tab's data: who makes the swaps in `route.sqlite`, what same-ledger
//! arbitrage earns, and which accounts act together.
//!
//! Accounts are classified on the 24 hours up to the tip whatever the window, so that a short
//! window does not turn a bot into a person. The figures are the window's own.
//!
//! Arbitrage mostly runs inside Batch transactions, which pay the fees, so its costs come from
//! `batch.sqlite`. Without that file, or while it is behind, they are `null`, not zero.

use crate::db::Pool;
use crate::model::Window;
use crate::route::{coverage, is_burst, is_xrp, runs, Failure, Token, BURST_LEAD_SECS};
use crate::side_db::{window_bounds, Bounds, SideDb};
use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub struct BotsApi {
    route: SideDb,
    batch: SideDb,
}

impl BotsApi {
    pub fn new(route: &Path, batch: &Path) -> BotsApi {
        BotsApi {
            route: SideDb::new("bots", PathBuf::from(route), ingest_route::SCHEMA_VERSION)
                .day_cache(DAY_CACHE_SECS),
            batch: SideDb::new("bots", PathBuf::from(batch), ingest_batch::SCHEMA_VERSION),
        }
    }

    /// The JSON body for `window` at time `now`, with the window anchored on the tip of
    /// `ingest`. Blocks: call it from a blocking thread.
    pub fn body(&self, ingest: &Pool, window: Window, now: i64) -> Result<Vec<u8>> {
        self.route.body(window, now, |conn| {
            query(conn, &self.batch, ingest, window, now)
        })
    }
}

/// Accounts are classified on this long up to the end of the window.
const CLASSIFY_SECS: i64 = 86_400;
/// Fewest same-ledger round trips with a gain in that time that make an arbitrage account. Accounts
/// that keep losing on them are after something else, such as volume.
const ARBITRAGE_MIN_TRIPS: i64 = 3;
/// Fewest successful swaps in that time that make a frequent trader.
const FREQUENT_MIN_SWAPS: i64 = 100;
/// A round trip sells what it bought, within this share: swaps round and tokens take fees.
const TRIP_TOLERANCE: f64 = 0.01;
/// Fewest bursts an account must take part in to be grouped. On Mainnet accounts are in a handful
/// or in 80 and more, with almost none between.
const GROUP_MIN_BURSTS: usize = 10;
/// Accounts are grouped when the bursts they share are at least this share of all the bursts
/// either took part in.
const GROUP_MIN_OVERLAP: f64 = 0.7;
/// Fewest accounts in a group.
const GROUP_MIN_ACCOUNTS: usize = 10;
/// The 24h view reads every batch of the day, about 2 s of work.
const DAY_CACHE_SECS: i64 = 60;
/// The batch stage is behind when it lacks more than one in this many of the window's ledgers. The
/// two stages read the same log, so in step they differ by a ledger or two.
const BATCH_LAG_SHARE: i64 = 100;
/// Rows in each top list.
const TOP_N: usize = 10;

/// An account, as its index in [`Swaps::names`].
type Id = usize;

/// The swaps of the classification period, per account.
#[derive(Default)]
struct Swaps {
    ids: HashMap<String, Id>,
    names: Vec<String>,
    per: Vec<Account>,
    /// Failures by conversion, in ledger order.
    failures: HashMap<(Token, Token), Vec<Failure>>,
}

#[derive(Default, Clone)]
struct Account {
    /// Over the classification period.
    day_succeeded: i64,
    /// Round trips with a gain.
    day_trips: i64,
    /// Over the window.
    succeeded: i64,
    failed: i64,
    swap_fees: i64,
    trips: i64,
    profitable: i64,
    gross: f64,
}

impl Account {
    fn in_window(&self) -> bool {
        self.succeeded + self.failed > 0
    }
}

/// What an account bought of one token with XRP in a ledger and has not sold back yet.
#[derive(Default)]
struct Position {
    /// Purchases in order: (drops spent, tokens bought).
    bought: Vec<(f64, f64)>,
    /// Sales not matched with purchases yet: tokens sold, drops received.
    sold: f64,
    received: f64,
}

impl Position {
    /// Adds a sale. When the sales so far come to the latest purchases, that is a round trip:
    /// both are dropped and the gain in drops is returned.
    fn sell(&mut self, tokens: f64, drops: f64) -> Option<f64> {
        self.sold += tokens;
        self.received += drops;
        let (mut spent, mut amount) = (0.0, 0.0);
        for i in (0..self.bought.len()).rev() {
            spent += self.bought[i].0;
            amount += self.bought[i].1;
            if (self.sold - amount).abs() <= TRIP_TOLERANCE * amount {
                let gain = self.received - spent;
                self.bought.truncate(i);
                (self.sold, self.received) = (0.0, 0.0);
                return Some(gain);
            }
        }
        if self.sold > amount {
            // Tokens it already had are in the sale too.
            *self = Position::default();
        }
        None
    }
}

impl Swaps {
    fn id(&mut self, account: &str) -> Id {
        if let Some(&i) = self.ids.get(account) {
            return i;
        }
        let i = self.names.len();
        self.ids.insert(account.to_owned(), i);
        self.names.push(account.to_owned());
        self.per.push(Account::default());
        i
    }

    /// Reads `[from, end)`, counting what is at or after `start` for the window.
    fn read(conn: &Connection, from: i64, start: i64, end: i64) -> rusqlite::Result<Swaps> {
        let mut out = Swaps::default();
        // Of the ledger being read.
        let mut ledger = 0;
        let mut positions: HashMap<(Id, Token), Position> = HashMap::new();
        let mut stmt = conn.prepare_cached(
            "SELECT seq, close_time, account, from_currency, from_issuer, to_currency, to_issuer,
                    result = 'tesSUCCESS', sent, delivered, fee_drops, to_self
             FROM swaps WHERE close_time >= ?1 AND close_time < ?2 ORDER BY seq, tx_index",
        )?;
        let mut rows = stmt.query([from - BURST_LEAD_SECS, end])?;
        while let Some(r) = rows.next()? {
            let (seq, close_time): (i64, i64) = (r.get(0)?, r.get(1)?);
            let ok: bool = r.get(7)?;
            // The time before `from` only completes the bursts that run across it.
            let in_day = close_time >= from;
            if ok && !in_day {
                continue;
            }
            let in_window = close_time >= start;
            let pair: (Token, Token) = ((r.get(3)?, r.get(4)?), (r.get(5)?, r.get(6)?));
            let account = r.get_ref(2)?.as_str()?;
            if !ok {
                if in_day {
                    let i = out.id(account);
                    out.per[i].failed += i64::from(in_window);
                    out.per[i].swap_fees += if in_window { r.get(10)? } else { 0 };
                }
                out.failures.entry(pair).or_default().push(Failure {
                    seq,
                    close_time,
                    account: account.to_owned(),
                });
                continue;
            }
            let i = out.id(account);
            let a = &mut out.per[i];
            a.day_succeeded += 1;
            if in_window {
                a.succeeded += 1;
                a.swap_fees += r.get::<_, i64>(10)?;
            }
            let (Some(sent), Some(delivered)) =
                (r.get::<_, Option<f64>>(8)?, r.get::<_, Option<f64>>(9)?)
            else {
                continue;
            };
            if !r.get::<_, bool>(11)? {
                continue;
            }
            if seq != ledger {
                ledger = seq;
                positions.clear();
            }
            let (sold, got) = pair;
            if is_xrp(&sold) {
                let p = positions.entry((i, got)).or_default();
                p.bought.push((sent, delivered));
            } else if is_xrp(&got) {
                let Some(gain) =
                    (positions.get_mut(&(i, sold))).and_then(|p| p.sell(sent, delivered))
                else {
                    continue;
                };
                a.day_trips += i64::from(gain > 0.0);
                if in_window {
                    a.trips += 1;
                    a.profitable += i64::from(gain > 0.0);
                    a.gross += gain;
                }
            }
        }
        Ok(out)
    }

    /// The accounts in each burst of the classification period, which starts at `from`, and whether
    /// any of the burst falls in the window.
    fn bursts(&self, from: i64, start: i64) -> Vec<(BTreeSet<Id>, bool)> {
        // In a fixed order, so that equal groupings come out the same every time.
        let mut pairs: Vec<_> = self.failures.iter().collect();
        pairs.sort_unstable_by_key(|(pair, _)| *pair);
        pairs
            .iter()
            .flat_map(|(_, fails)| runs(fails))
            .filter(|run| is_burst(run) && run.iter().any(|f| f.close_time >= from))
            .map(|run| {
                let who = run
                    .iter()
                    .filter_map(|f| self.ids.get(&f.account).copied())
                    .collect();
                (who, run.iter().any(|f| f.close_time >= start))
            })
            .collect()
    }
}

/// Groups accounts that take part in the same bursts. Each joins the group whose first member,
/// the one in most bursts, it overlaps most, or starts its own.
fn group(swaps: &Swaps, bursts: &[(BTreeSet<Id>, bool)]) -> Vec<Vec<Id>> {
    let mut seen: HashMap<Id, Vec<usize>> = HashMap::new();
    for (b, (who, _)) in bursts.iter().enumerate() {
        for &a in who {
            seen.entry(a).or_default().push(b);
        }
    }
    let mut order: Vec<(Id, Vec<usize>)> = seen
        .into_iter()
        .filter(|(_, b)| b.len() >= GROUP_MIN_BURSTS)
        .collect();
    order.sort_unstable_by(|a, b| {
        (b.1.len().cmp(&a.1.len())).then_with(|| swaps.names[a.0].cmp(&swaps.names[b.0]))
    });
    let mut groups: Vec<(Vec<usize>, Vec<Id>)> = Vec::new();
    for (account, mine) in order {
        let best = groups
            .iter_mut()
            .map(|g| (overlap(&g.0, &mine), g))
            .filter(|(o, _)| *o >= GROUP_MIN_OVERLAP)
            .max_by(|a, b| a.0.total_cmp(&b.0));
        match best {
            Some((_, g)) => g.1.push(account),
            None => groups.push((mine, vec![account])),
        }
    }
    groups
        .into_iter()
        .map(|(_, members)| members)
        .filter(|m| m.len() >= GROUP_MIN_ACCOUNTS)
        .collect()
}

/// Shared bursts over all bursts of either; both lists are ascending.
fn overlap(a: &[usize], b: &[usize]) -> f64 {
    let shared = a.iter().filter(|x| b.binary_search(x).is_ok()).count();
    shared as f64 / (a.len() + b.len() - shared) as f64
}

/// What batches cost in the window, in drops, and who was behind them.
#[derive(Default)]
struct Batches {
    fees_by_trader: HashMap<String, i64>,
    /// By sender: fees, and batches per trader.
    senders: HashMap<String, (i64, HashMap<String, i64>)>,
}

impl Batches {
    fn read(conn: &Connection, start: i64, end: i64) -> rusqlite::Result<Batches> {
        let mut out = Batches::default();
        let mut stmt = conn.prepare_cached(
            "SELECT sender, trader, count(*), sum(fee_drops) FROM batches
             WHERE close_time >= ?1 AND close_time < ?2 GROUP BY sender, trader",
        )?;
        let mut rows = stmt.query([start, end])?;
        while let Some(r) = rows.next()? {
            let (sender, trader): (String, String) = (r.get(0)?, r.get(1)?);
            let (n, fees): (i64, i64) = (r.get(2)?, r.get(3)?);
            *out.fees_by_trader.entry(trader.clone()).or_default() += fees;
            let s = out.senders.entry(sender).or_default();
            s.0 += fees;
            *s.1.entry(trader).or_default() += n;
        }
        Ok(out)
    }
}

#[derive(Default)]
struct Who {
    accounts: i64,
    succeeded: i64,
    failed: i64,
}

impl Who {
    fn add(&mut self, a: &Account) {
        self.accounts += i64::from(a.in_window());
        self.succeeded += a.succeeded;
        self.failed += a.failed;
    }

    fn json(&self) -> Value {
        json!({"accounts": self.accounts, "succeeded": self.succeeded, "failed": self.failed})
    }
}

/// Ledgers the stage behind `conn` has processed in `[start, end)`.
fn ledgers(conn: &Connection, start: i64, end: i64) -> rusqlite::Result<i64> {
    conn.query_row(
        "SELECT count(*) FROM ledgers WHERE close_time >= ?1 AND close_time < ?2",
        [start, end],
        |r| r.get(0),
    )
}

fn query(
    conn: &Connection,
    batch: &SideDb,
    ingest: &Pool,
    window: Window,
    now: i64,
) -> rusqlite::Result<Value> {
    let Bounds {
        start,
        end,
        tip_seq,
    } = window_bounds(ingest, window, now);
    let from = end - CLASSIFY_SECS;
    let swaps = Swaps::read(conn, from, start, end)?;
    let bursts = swaps.bursts(from, start);
    let groups = group(&swaps, &bursts);
    let wanted = ledgers(conn, start, end)?;
    let batches = batch
        .read(|c| {
            // Missing batches would pass for batches that cost nothing.
            let behind = (wanted - ledgers(c, start, end)?) * BATCH_LAG_SHARE > wanted;
            (!behind).then(|| Batches::read(c, start, end)).transpose()
        })
        .flatten();

    let grouped: HashSet<Id> = groups.iter().flatten().copied().collect();
    let (mut in_groups, mut arbitrage) = (Who::default(), Who::default());
    let (mut frequent, mut others) = (Who::default(), Who::default());
    for (i, a) in swaps.per.iter().enumerate() {
        if grouped.contains(&i) {
            &mut in_groups
        } else if a.day_trips >= ARBITRAGE_MIN_TRIPS {
            &mut arbitrage
        } else if a.day_succeeded >= FREQUENT_MIN_SWAPS {
            &mut frequent
        } else {
            &mut others
        }
        .add(a);
    }

    let mut traders: Vec<(&str, &Account)> = (swaps.names.iter().map(String::as_str))
        .zip(&swaps.per)
        .filter(|(_, a)| a.trips > 0)
        .collect();
    // Every batch run for the account counts, so failed attempts are paid for too.
    let fees = |(name, a): &(&str, &Account)| {
        let b = batches.as_ref()?;
        Some(a.swap_fees + b.fees_by_trader.get(*name).copied().unwrap_or(0))
    };
    // What is left after fees, or the gain when they are unknown.
    let left = |t: &(&str, &Account)| t.1.gross - fees(t).unwrap_or(0) as f64;
    traders.sort_unstable_by(|a, b| left(b).total_cmp(&left(a)).then(a.0.cmp(b.0)));
    let top: Vec<Value> = traders
        .iter()
        .take(TOP_N)
        .map(|t| {
            json!({"account": t.0, "trips": t.1.trips, "gross_drops": t.1.gross.round() as i64,
                   "fee_drops": fees(t)})
        })
        .collect();

    let mut groups: Vec<(i64, Value)> = groups
        .iter()
        .map(|g| group_json(g, &swaps, &bursts, batches.as_ref()))
        .collect();
    groups.sort_by_key(|(failed, _)| std::cmp::Reverse(*failed));

    Ok(json!({
        "running": true,
        "window": window.as_str(),
        "window_start": start,
        "window_end": end,
        "coverage": coverage(conn, ingest, start, end, tip_seq)?,
        "who": {
            "groups": in_groups.json(), "arbitrage": arbitrage.json(),
            "frequent": frequent.json(), "others": others.json(),
        },
        "arbitrage": {
            "accounts": traders.len(),
            "trips": traders.iter().map(|t| t.1.trips).sum::<i64>(),
            "profitable": traders.iter().map(|t| t.1.profitable).sum::<i64>(),
            "gross_drops": traders.iter().map(|t| t.1.gross).sum::<f64>().round() as i64,
            "fee_drops": traders.iter().map(fees).sum::<Option<i64>>(),
            "top": top,
        },
        "group_totals": {"groups": groups.len(), "accounts": grouped.len()},
        "groups": groups.into_iter().take(TOP_N).map(|(_, g)| g).collect::<Vec<_>>(),
    }))
}

/// One group's window figures, with its failed swaps to order by.
fn group_json(
    members: &[Id],
    swaps: &Swaps,
    bursts: &[(BTreeSet<Id>, bool)],
    batches: Option<&Batches>,
) -> (i64, Value) {
    let mut sum = Who::default();
    let mut swap_fees = 0;
    for &m in members {
        sum.add(&swaps.per[m]);
        swap_fees += swaps.per[m].swap_fees;
    }
    // A burst is the group's when at least half of it took part.
    let joined = bursts
        .iter()
        .filter(|(who, in_window)| {
            *in_window && 2 * members.iter().filter(|m| who.contains(m)).count() >= members.len()
        })
        .count();
    let mut fees = None;
    let mut sends_for = Value::Null;
    let mut sent_batches = None;
    let mut own_share = None;
    if let Some(b) = batches {
        let mine: HashSet<&str> = members.iter().map(|&m| swaps.names[m].as_str()).collect();
        let sent: Vec<_> = mine.iter().filter_map(|m| b.senders.get(*m)).collect();
        fees = Some(swap_fees + sent.iter().map(|s| s.0).sum::<i64>());
        let mut traders: HashMap<&str, i64> = HashMap::new();
        for (trader, n) in sent.iter().flat_map(|s| &s.1) {
            *traders.entry(trader).or_default() += n;
        }
        let total: i64 = traders.values().sum();
        sent_batches = Some(total);
        let own: i64 = (traders.iter().filter(|(t, _)| mine.contains(*t)))
            .map(|(_, n)| n)
            .sum();
        own_share = (total > 0).then(|| own as f64 / total as f64);
        sends_for = traders
            .into_iter()
            .filter(|(t, n)| !mine.contains(t) && 2 * n > total)
            .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0)))
            .map_or(
                Value::Null,
                |(t, n)| json!({"account": t, "share": n as f64 / total as f64}),
            );
    }
    let json = json!({
        "accounts": members.len(), "example": swaps.names[members[0]], "bursts": joined,
        "failed": sum.failed, "succeeded": sum.succeeded, "fee_drops": fees,
        "batches": sent_batches, "sends_for": sends_for, "own_share": own_share,
    });
    (sum.failed, json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    use std::cell::Cell;

    const NOW: i64 = 1_800_000_000;
    const FOO: (&str, &str) = ("FOO", "rFoo");
    const BAR: (&str, &str) = ("BAR", "rBar");
    const XRP: (&str, &str) = ("XRP", "");

    struct Fx {
        dir: tempfile::TempDir,
        ingest: Pool,
        route: Connection,
        batch: Connection,
        next: Cell<i64>,
    }

    fn fx() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let ing = dir.path().join("ingest.sqlite");
        ingest_process::db::open(&ing).unwrap();
        Fx {
            ingest: Pool::new(&ing).unwrap(),
            route: ingest_route::db::open(&dir.path().join("route.sqlite")).unwrap(),
            batch: ingest_batch::db::open(&dir.path().join("batch.sqlite")).unwrap(),
            dir,
            next: Cell::new(0),
        }
    }

    /// Ledger 100,000 closes at `NOW`; ledgers are 4 s apart.
    fn close(seq: i64) -> i64 {
        NOW + (seq - 100_000) * 4
    }
    /// A ledger inside the 1h window, and one only inside the 24h window.
    const RECENT: i64 = 99_900;
    const EARLIER: i64 = 95_000;

    type Tok = (&'static str, &'static str);

    impl Fx {
        #[allow(clippy::too_many_arguments)]
        fn swap(&self, seq: i64, who: &str, from: Tok, to: Tok, ok: bool, sent: f64, got: f64) {
            let i = self.next.get();
            self.next.set(i + 1);
            self.route
                .execute(
                    "INSERT INTO swaps (seq, tx_index, close_time, hash, account, to_self,
                        from_currency, from_issuer, to_currency, to_issuer, result, partial, paths,
                        offers, pools, sent, delivered, flip, fee_drops)
                     VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?7, ?8, ?9, ?10, 0, 0, 0, 1, ?11, ?12, 0, 15)",
                    params![
                        seq,
                        i,
                        close(seq),
                        format!("H{i}"),
                        who,
                        from.0,
                        from.1,
                        to.0,
                        to.1,
                        if ok { "tesSUCCESS" } else { "tecPATH_DRY" },
                        ok.then_some(sent),
                        ok.then_some(got)
                    ],
                )
                .unwrap();
        }

        /// Buys 50 FOO for `cost` drops and sells them for `back` in the same ledger.
        fn trip(&self, seq: i64, who: &str, cost: f64, back: f64) {
            self.swap(seq, who, XRP, FOO, true, cost, 50.0);
            self.swap(seq, who, FOO, XRP, true, 50.0, back);
        }

        /// One burst: every account fails a sale of `token` in ledger `seq`.
        fn burst(&self, seq: i64, token: Tok, who: &[String]) {
            for a in who {
                self.swap(seq, a, token, XRP, false, 0.0, 0.0);
            }
        }

        fn batches(&self, seq: i64, n: i64, sender: &str, trader: &str, fee: i64) {
            for _ in 0..n {
                let i = self.next.get();
                self.next.set(i + 1);
                self.batch
                    .execute(
                        "INSERT INTO batches (hash, ledger_seq, tx_index, close_time, sender,
                            trader, mode, outcome, n_inner, n_applied, n_accounts, fee_drops,
                            pattern, assets)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'all_or_nothing', 'none', 2, 0, 1, ?7, '', '')",
                        params![format!("B{i}"), seq, i, close(seq), sender, trader, fee],
                    )
                    .unwrap();
            }
        }

        fn get(&self, w: Window) -> Value {
            let api = BotsApi::new(
                &self.dir.path().join("route.sqlite"),
                &self.dir.path().join("batch.sqlite"),
            );
            serde_json::from_slice(&api.body(&self.ingest, w, NOW).unwrap()).unwrap()
        }
    }

    fn names(prefix: &str, n: usize) -> Vec<String> {
        (0..n).map(|i| format!("{prefix}{i:03}")).collect()
    }

    #[test]
    fn missing_route_db_reports_not_running() {
        let f = fx();
        let api = BotsApi::new(
            &f.dir.path().join("none.sqlite"),
            &f.dir.path().join("batch.sqlite"),
        );
        let v: Value =
            serde_json::from_slice(&api.body(&f.ingest, Window::H1, NOW).unwrap()).unwrap();
        assert_eq!(v, json!({"running": false, "reason": "not started"}));
    }

    #[test]
    fn the_24h_answer_is_reused_for_a_minute_and_shorter_ones_for_ten_seconds() {
        let f = fx();
        let api = BotsApi::new(
            &f.dir.path().join("route.sqlite"),
            &f.dir.path().join("batch.sqlite"),
        );
        let queries = |w| {
            let before = api.route.query_count();
            for at in [0, 9, 11, 59, 61] {
                api.body(&f.ingest, w, NOW + at).unwrap();
            }
            api.route.query_count() - before
        };
        assert_eq!(queries(Window::H24), 2);
        assert_eq!(queries(Window::H1), 3);
    }

    #[test]
    fn empty_window_is_all_zero() {
        let v = fx().get(Window::H1);
        assert_eq!(v["running"], true);
        assert_eq!(
            v["who"]["others"],
            json!({"accounts": 0, "succeeded": 0, "failed": 0})
        );
        assert_eq!(v["arbitrage"]["trips"], 0);
        assert_eq!(v["groups"], json!([]));
    }

    #[test]
    fn a_round_trip_earns_what_came_back_less_every_batch_fee() {
        let f = fx();
        f.trip(RECENT, "rArb", 1_000.0, 1_700.0);
        f.trip(RECENT + 1, "rArb", 1_000.0, 900.0);
        // Failed batches cost too, whoever sends them for the trader.
        f.batches(RECENT, 2, "rArb", "rArb", 100);
        f.batches(RECENT, 1, "rHelper", "rArb", 50);
        let a = f.get(Window::H1)["arbitrage"].clone();
        assert_eq!((&a["trips"], &a["profitable"]), (&json!(2), &json!(1)));
        assert_eq!(a["gross_drops"], 600);
        // 250 for the batches, 4 x 15 for the swaps themselves.
        assert_eq!(a["fee_drops"], 310);
        assert_eq!(
            a["top"],
            json!([{"account": "rArb", "trips": 2, "gross_drops": 600, "fee_drops": 310}])
        );
    }

    #[test]
    fn arbitrage_ranks_by_what_is_left_after_fees() {
        let f = fx();
        f.trip(RECENT, "rCostly", 1_000.0, 9_000.0);
        f.trip(RECENT, "rCheap", 1_000.0, 6_000.0);
        f.batches(RECENT, 1, "rCostly", "rCostly", 5_000);
        let v = f.get(Window::H1);
        assert_eq!(v["arbitrage"]["top"][0]["account"], "rCheap");
    }

    #[test]
    fn a_group_sends_for_an_outsider_only_when_most_of_its_batches_are() {
        let f = fx();
        let who = names("rOne", 30);
        for i in 0..10 {
            f.burst(RECENT - 20 * i, FOO, &who);
        }
        assert_eq!(f.get(Window::H1)["groups"][0]["batches"], 0);
        f.batches(RECENT, 3, &who[0], &who[0], 100);
        f.batches(RECENT, 2, &who[0], "rOther", 100);
        let g = f.get(Window::H1)["groups"][0].clone();
        assert_eq!(g["batches"], 5);
        assert!(g["sends_for"].is_null(), "{g}");
    }

    #[test]
    fn a_round_trip_needs_one_account_one_ledger_and_the_same_amount() {
        let f = fx();
        // Another ledger.
        f.swap(RECENT, "rA", XRP, FOO, true, 1_000.0, 50.0);
        f.swap(RECENT + 1, "rA", FOO, XRP, true, 50.0, 2_000.0);
        // Another account.
        f.swap(RECENT, "rB", XRP, FOO, true, 1_000.0, 50.0);
        f.swap(RECENT, "rC", FOO, XRP, true, 50.0, 2_000.0);
        // Mostly tokens it already had.
        f.swap(RECENT, "rD", XRP, FOO, true, 1_000.0, 50.0);
        f.swap(RECENT, "rD", FOO, XRP, true, 500.0, 9_000.0);
        // Sold before it bought.
        f.swap(RECENT, "rE", FOO, XRP, true, 50.0, 2_000.0);
        f.swap(RECENT, "rE", XRP, FOO, true, 1_000.0, 50.0);
        assert_eq!(f.get(Window::H1)["arbitrage"]["trips"], 0);
    }

    #[test]
    fn fees_are_unknown_without_the_batch_database() {
        let f = fx();
        f.trip(RECENT, "rArb", 1_000.0, 1_700.0);
        let api = BotsApi::new(
            &f.dir.path().join("route.sqlite"),
            &f.dir.path().join("none.sqlite"),
        );
        let v: Value =
            serde_json::from_slice(&api.body(&f.ingest, Window::H1, NOW).unwrap()).unwrap();
        assert_eq!(v["arbitrage"]["gross_drops"], 700);
        assert!(v["arbitrage"]["fee_drops"].is_null(), "{v}");
        assert!(v["arbitrage"]["top"][0]["fee_drops"].is_null(), "{v}");
    }

    #[test]
    fn accounts_that_fail_together_are_a_group() {
        let f = fx();
        let (one, two) = (names("rOne", 30), names("rTwo", 25));
        for i in 0..12 {
            f.burst(RECENT - 20 * i, FOO, &two);
            if i < 10 {
                f.burst(RECENT - 20 * i, BAR, &one);
            }
        }
        f.batches(RECENT, 3, &two[0], "rBoss", 100);
        f.batches(RECENT, 1, &two[1], "rBoss", 100);
        f.batches(RECENT, 1, &two[1], &two[1], 100);
        let v = f.get(Window::H1);
        let g = v["groups"].as_array().unwrap();
        assert_eq!(g.len(), 2, "{v}");
        assert_eq!(
            g[0],
            json!({"accounts": 25, "example": "rTwo000", "bursts": 12, "failed": 300,
                   "succeeded": 0, "fee_drops": 300 * 15 + 500, "batches": 5, "own_share": 0.2,
                   "sends_for": {"account": "rBoss", "share": 0.8}})
        );
        assert_eq!(g[1]["accounts"], 30);
        assert_eq!(g[1]["bursts"], 10);
        assert!(g[1]["sends_for"].is_null());
        assert_eq!(
            v["who"]["groups"],
            json!({"accounts": 55, "succeeded": 0, "failed": 600})
        );
    }

    #[test]
    fn nine_shared_bursts_are_not_enough_for_a_group() {
        let f = fx();
        let who = names("rOne", 30);
        for i in 0..9 {
            f.burst(RECENT - 20 * i, FOO, &who);
        }
        let v = f.get(Window::H1);
        assert_eq!(v["groups"], json!([]));
        assert_eq!(v["who"]["others"]["failed"], 270);
    }

    #[test]
    fn who_swaps_is_judged_on_24_hours_and_counted_in_the_window() {
        let f = fx();
        // Three round trips make an arbitrage account; two do not.
        for i in 0..3 {
            f.trip(EARLIER + i, "rArb", 1_000.0, 1_100.0);
        }
        f.trip(EARLIER, "rOnce", 1_000.0, 1_100.0);
        f.trip(EARLIER + 1, "rOnce", 1_000.0, 1_100.0);
        // 100 successful swaps make a frequent trader.
        for i in 0..99 {
            f.swap(EARLIER + i, "rOften", XRP, FOO, true, 1.0, 1.0);
            f.swap(EARLIER + i, "rLess", XRP, FOO, true, 1.0, 1.0);
        }
        f.swap(RECENT, "rOften", XRP, FOO, true, 1.0, 1.0);
        f.swap(RECENT, "rArb", XRP, FOO, true, 1.0, 1.0);
        f.swap(RECENT, "rOnce", XRP, FOO, true, 1.0, 1.0);
        f.swap(RECENT, "rOnce", XRP, FOO, false, 1.0, 1.0);
        assert_eq!(
            f.get(Window::H1)["who"],
            json!({
                "groups": {"accounts": 0, "succeeded": 0, "failed": 0},
                "arbitrage": {"accounts": 1, "succeeded": 1, "failed": 0},
                "frequent": {"accounts": 1, "succeeded": 1, "failed": 0},
                "others": {"accounts": 1, "succeeded": 1, "failed": 1},
            })
        );
        // Over 24 h the same accounts, with everything they did.
        let v = f.get(Window::H24);
        assert_eq!(v["who"]["frequent"]["succeeded"], 100);
        assert_eq!(v["who"]["others"]["accounts"], 2);
        assert_eq!(v["arbitrage"]["trips"], 5);
    }

    #[test]
    fn a_round_trip_may_take_several_swaps() {
        let f = fx();
        // Bought in two, sold in one.
        f.swap(RECENT, "rBuys", XRP, FOO, true, 500.0, 25.0);
        f.swap(RECENT, "rBuys", XRP, FOO, true, 600.0, 25.0);
        f.swap(RECENT, "rBuys", FOO, XRP, true, 50.0, 2_000.0);
        // Bought in one, sold in two.
        f.swap(RECENT, "rSells", XRP, FOO, true, 1_000.0, 50.0);
        f.swap(RECENT, "rSells", FOO, XRP, true, 20.0, 700.0);
        f.swap(RECENT, "rSells", FOO, XRP, true, 30.0, 900.0);
        // Kept the first purchase and sold the second; then a separate trip.
        f.swap(RECENT, "rKeeps", XRP, FOO, true, 9_000.0, 400.0);
        f.trip(RECENT, "rKeeps", 1_000.0, 1_300.0);
        f.trip(RECENT, "rKeeps", 1_000.0, 1_400.0);
        let a = f.get(Window::H1)["arbitrage"].clone();
        let mut top: Vec<_> = (a["top"].as_array().unwrap().iter())
            .map(|t| {
                (
                    t["account"].clone(),
                    t["trips"].clone(),
                    t["gross_drops"].clone(),
                )
            })
            .collect();
        top.sort_by_key(|t| t.0.to_string());
        assert_eq!(
            json!(top),
            json!([["rBuys", 1, 900], ["rKeeps", 2, 700], ["rSells", 1, 600]])
        );
    }

    #[test]
    fn a_swap_paid_to_someone_else_is_not_part_of_a_round_trip() {
        let f = fx();
        f.trip(RECENT, "rBuyer", 1_000.0, 2_000.0);
        f.trip(RECENT, "rSeller", 1_000.0, 2_000.0);
        f.route
            .execute_batch(
                "UPDATE swaps SET to_self = 0 WHERE (account = 'rBuyer' AND to_currency = 'FOO')
                    OR (account = 'rSeller' AND to_currency = 'XRP')",
            )
            .unwrap();
        assert_eq!(f.get(Window::H1)["arbitrage"]["trips"], 0);
    }

    #[test]
    fn round_trips_that_lose_do_not_make_an_arbitrage_account() {
        let f = fx();
        for i in 0..5 {
            f.trip(RECENT + i, "rLoses", 1_000.0, 900.0);
        }
        let v = f.get(Window::H1);
        assert_eq!(v["who"]["arbitrage"]["accounts"], 0);
        assert_eq!(v["who"]["others"]["accounts"], 1);
        assert_eq!(v["arbitrage"]["trips"], 5);
    }

    #[test]
    fn fees_are_unknown_while_the_batch_database_is_behind() {
        let f = fx();
        f.trip(RECENT, "rArb", 1_000.0, 1_700.0);
        let who = names("rOne", 30);
        for i in 0..10 {
            f.burst(RECENT - 20 * i, FOO, &who);
        }
        let add = |c: &Connection, sql: &str, seqs: std::ops::Range<i64>| {
            for seq in seqs {
                c.execute(sql, params![seq, close(seq)]).unwrap();
            }
        };
        add(
            &f.route,
            "INSERT INTO ledgers (seq, close_time) VALUES (?1, ?2)",
            99_500..99_900,
        );
        let batch = "INSERT INTO ledgers (seq, close_time, batches) VALUES (?1, ?2, 0)";
        add(&f.batch, batch, 99_500..99_600);
        let v = f.get(Window::H1);
        assert!(v["arbitrage"]["fee_drops"].is_null(), "{v}");
        assert!(v["groups"][0]["batches"].is_null(), "{v}");
        // A moment behind is not missing.
        add(&f.batch, batch, 99_600..99_898);
        let v = f.get(Window::H1);
        assert_eq!(v["arbitrage"]["fee_drops"], 30);
        assert_eq!(v["groups"][0]["batches"], 0);
    }

    #[test]
    fn a_burst_that_ended_before_the_24_hours_does_not_count() {
        let f = fx();
        let who = names("rOne", 30);
        for i in 0..9 {
            f.burst(RECENT - 20 * i, FOO, &who);
        }
        // Within the lead-in, which only completes bursts that cross the start.
        let first = window_bounds(&f.ingest, Window::H24, NOW).start;
        f.burst(100_000 - (NOW - first) / 4 - 50, FOO, &who);
        assert_eq!(f.get(Window::H24)["groups"], json!([]));
    }

    #[test]
    fn every_group_is_counted_though_only_the_top_ones_are_listed() {
        let f = fx();
        // Twelve groups, each failing sales of its own token, and quiet in the last hour.
        for g in 0..12 {
            let who = names(&format!("r{g:02}x"), 20);
            for i in 0..10 {
                for a in &who {
                    f.swap(EARLIER - 20 * i, a, FOO, BAR, false, 0.0, 0.0);
                }
                f.route
                    .execute(
                        "UPDATE swaps SET from_issuer = ?1 WHERE account LIKE ?2",
                        params![format!("rIssuer{g}"), format!("r{g:02}x%")],
                    )
                    .unwrap();
            }
        }
        let v = f.get(Window::H1);
        assert_eq!(v["groups"].as_array().unwrap().len(), 10);
        assert_eq!(v["group_totals"], json!({"groups": 12, "accounts": 240}));
        assert_eq!(v["who"]["groups"]["accounts"], 0);
    }

    #[test]
    fn says_how_many_of_a_groups_batches_are_for_its_own_accounts() {
        let f = fx();
        let who = names("rOne", 30);
        for i in 0..10 {
            f.burst(RECENT - 20 * i, FOO, &who);
        }
        assert!(f.get(Window::H1)["groups"][0]["own_share"].is_null());
        f.batches(RECENT, 45, &who[0], "rA", 100);
        f.batches(RECENT, 45, &who[1], "rB", 100);
        f.batches(RECENT, 10, &who[1], &who[2], 100);
        let g = f.get(Window::H1)["groups"][0].clone();
        assert!(g["sends_for"].is_null());
        assert_eq!(g["own_share"], 0.1);
    }
}
