//! Finds the events in one ledger, given the pool changes and failed swaps in it. All state is in
//! the database, so that it commits with the reader position.
//!
//! `detail` by kind, XRP in drops and prices in drops per token:
//! - `withdrawal`: `label` (`brief`, `emptied` or `unclear`), `xrp_before`, `xrp_after`, `price`
//!   after it (null when not known, or emptied), `deposit_seq` and `deposit_time` of the account's
//!   last deposit there, and `earlier`, the withdrawals already recorded for the account.
//! - `price_drop`: `fall` when it was noticed and `max_fall` within the hour, as shares of the
//!   price before, `price` when noticed, and `xrp`, what the pool held before.
//! - `new_group`: `accounts`, how many of them are `new`, and `failed` swaps.

use std::collections::HashSet;

use anyhow::Result;
use ingest_route::{Swap, BURST_GAP_LEDGERS, BURST_MIN_ACCOUNTS, BURST_MIN_FAILURES};
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::{json, Value};

use crate::follow;
use crate::moves::Move;

const DROPS: f64 = 1e6;

/// Least XRP in a pool for a withdrawal from it to be an event.
const WITHDRAWAL_MIN_POOL: f64 = 1_000.0 * DROPS;
/// Least share of the pool's XRP taken by one withdrawal.
const WITHDRAWAL_MIN_SHARE: f64 = 0.25;
/// A withdrawal is brief when most of it was deposited by the same account at most this many
/// ledgers before.
const BRIEF_LEDGERS: i64 = 10;
const BRIEF_MIN_SHARE: f64 = 0.5;
/// A pool is emptied when at most this share of its XRP is left.
const EMPTIED_SHARE: f64 = 0.01;

/// Least XRP in the pool at its highest price for a drop from it to be an event.
const DROP_MIN_POOL: f64 = 5_000.0 * DROPS;
/// Least fall in price.
const DROP_MIN_FALL: f64 = 0.10;
/// How far back the highest price is looked for.
const DROP_WINDOW_SECS: i64 = 600;
/// A pool's further falls within this time belong to the same event.
const DROP_QUIET_SECS: i64 = 3_600;

/// Least share of a burst's accounts that were in no burst before, for a new group.
const GROUP_MIN_NEW: f64 = 0.5;
/// Groups are not reported for this long from the first ledger: all of them would be new.
pub const LEARNING_SECS: i64 = 86_400;
/// A burst still going this many ledgers after it became one is judged then, and what follows as
/// another.
const BURST_WAIT_LEDGERS: i64 = 15;
/// Failures of a run that is no burst are dropped once they are this old.
const FAILURES_KEEP_LEDGERS: i64 = 150;

/// Pool changes other than deposits are kept this long.
const MOVES_KEEP_SECS: i64 = 86_400;
/// How often, in ledgers, older ones are deleted.
const PRUNE_EVERY: u32 = 1_000;

/// Records one ledger and the events it completes; returns how many.
pub fn ledger(
    tx: &Transaction<'_>,
    seq: u32,
    close_time: i64,
    moves: &[Move],
    swaps: &[Swap],
) -> Result<u64> {
    let mut events = 0;
    for m in moves {
        events += pool_move(tx, i64::from(seq), close_time, m)?;
    }
    events += failures(tx, i64::from(seq), close_time, swaps)?;
    if seq.is_multiple_of(PRUNE_EVERY) {
        tx.execute(
            "DELETE FROM pool_moves
             WHERE close_time < ?1 AND tx_type NOT IN ('AMMDeposit', 'AMMCreate')",
            [close_time - MOVES_KEEP_SECS],
        )?;
    }
    Ok(events)
}

/// Call when a ledger or transaction was missed: it may have changed any pool, so a balance from
/// before must not be paired with one from after. A deleted pool cannot change.
pub fn missed(tx: &Transaction<'_>) -> Result<()> {
    tx.execute(
        "UPDATE pools SET xrp = NULL, tokens = NULL
         WHERE deleted = 0 AND (xrp IS NOT NULL OR tokens IS NOT NULL)",
        [],
    )?;
    Ok(())
}

/// A pool's balances and token.
#[derive(Default)]
struct Pool {
    token: Option<(String, String)>,
    xrp: Option<f64>,
    tokens: Option<f64>,
}

/// Drops per token.
fn price(xrp: Option<f64>, tokens: Option<f64>) -> Option<f64> {
    match (xrp?, tokens?) {
        (x, t) if x > 0.0 && t > 0.0 => Some(x / t),
        _ => None,
    }
}

fn pool_move(tx: &Transaction<'_>, seq: i64, close_time: i64, m: &Move) -> Result<u64> {
    let known = tx
        .prepare_cached("SELECT currency, issuer, xrp, tokens FROM pools WHERE amm = ?1")?
        .query_row([&m.amm], |r| {
            let token = r.get::<_, Option<String>>(0)?.zip(r.get(1)?);
            Ok(Pool {
                token,
                xrp: r.get(2)?,
                tokens: r.get(3)?,
            })
        })
        .optional()?;
    if known.is_none() && m.xrp.is_none() {
        // Nothing shows that the pool has an XRP side.
        return Ok(0);
    }
    let mut pool = known.unwrap_or_default();
    // What the transaction shows wins over what was known: ledgers may be missing between them.
    let xrp_before = m.xrp.map(|x| x.0).or(pool.xrp);
    let tokens_before = m.token.as_ref().map(|t| t.1).or(pool.tokens);
    pool.xrp = m.xrp.map(|x| x.1).or(pool.xrp);
    if let Some((token, _, after)) = &m.token {
        pool.token = Some((token.currency.clone(), token.issuer.clone()));
        pool.tokens = Some(*after);
    }
    if m.deleted {
        (pool.xrp, pool.tokens) = (Some(0.0), Some(0.0));
    }
    let (currency, issuer) = pool.token.clone().unzip();
    tx.prepare_cached(
        "INSERT INTO pools (amm, currency, issuer, xrp, tokens, deleted)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (amm) DO UPDATE
         SET currency = ?2, issuer = ?3, xrp = ?4, tokens = ?5, deleted = ?6",
    )?
    .execute(params![
        m.amm,
        currency,
        issuer,
        pool.xrp,
        pool.tokens,
        m.deleted
    ])?;

    let mut found = None;
    if m.tx_type == "AMMWithdraw" {
        if let Some((before, after)) = m.xrp {
            if before >= WITHDRAWAL_MIN_POOL && before - after >= WITHDRAWAL_MIN_SHARE * before {
                let mut detail = withdrawal(tx, seq, m, before, after)?;
                if after > EMPTIED_SHARE * before {
                    detail["price"] = json!(price(pool.xrp, pool.tokens));
                }
                found = Some(("withdrawal", detail));
            }
        }
    }
    tx.prepare_cached(
        "INSERT INTO pool_moves (amm, seq, tx_index, close_time, tx_type, account, xrp_before,
                tokens_before, xrp, tokens)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?
    .execute(params![
        m.amm,
        seq,
        m.tx_index,
        close_time,
        m.tx_type,
        m.account,
        xrp_before,
        tokens_before,
        pool.xrp,
        pool.tokens
    ])?;
    if found.is_none() {
        found = price_drop(tx, close_time, m, &pool)?.map(|d| ("price_drop", d));
    }
    let Some((kind, detail)) = found else {
        return Ok(0);
    };
    tx.execute(
        "INSERT INTO events (kind, seq, tx_index, close_time, hash, account, amm, currency, issuer,
                detail)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            kind,
            seq,
            m.tx_index,
            close_time,
            m.hash,
            m.account,
            m.amm,
            currency,
            issuer,
            detail.to_string()
        ],
    )?;
    follow::plan(tx, tx.last_insert_rowid(), close_time)?;
    Ok(1)
}

fn withdrawal(tx: &Transaction<'_>, seq: i64, m: &Move, before: f64, after: f64) -> Result<Value> {
    let deposit: Option<(i64, i64)> = tx
        .query_row(
            "SELECT seq, close_time FROM pool_moves
             WHERE amm = ?1 AND account = ?2 AND tx_type IN ('AMMDeposit', 'AMMCreate')
             ORDER BY seq DESC, tx_index DESC LIMIT 1",
            [&m.amm, &m.account],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let just_added: f64 = tx.query_row(
        "SELECT total(max(xrp - xrp_before, 0)) FROM pool_moves
         WHERE amm = ?1 AND account = ?2 AND tx_type IN ('AMMDeposit', 'AMMCreate') AND seq >= ?3",
        params![m.amm, m.account, seq - BRIEF_LEDGERS],
        |r| r.get(0),
    )?;
    let label = match deposit {
        _ if just_added >= BRIEF_MIN_SHARE * (before - after) => "brief",
        Some(_) if after <= EMPTIED_SHARE * before => "emptied",
        _ => "unclear",
    };
    let earlier: i64 = tx.query_row(
        "SELECT count(*) FROM events WHERE kind = 'withdrawal' AND account = ?1",
        [&m.account],
        |r| r.get(0),
    )?;
    Ok(json!({
        "label": label, "xrp_before": before, "xrp_after": after,
        "price": null, "deposit_seq": deposit.map(|d| d.0), "deposit_time": deposit.map(|d| d.1),
        "earlier": earlier,
    }))
}

/// Compares the pool after its latest change with its highest price in the time before. Deepens
/// the pool's last event if that is recent, else returns a new one's detail.
fn price_drop(
    tx: &Transaction<'_>,
    close_time: i64,
    m: &Move,
    pool: &Pool,
) -> Result<Option<Value>> {
    let Some(now) = price(pool.xrp, pool.tokens) else {
        return Ok(None);
    };
    // Before a withdrawal already reported, the price was of a different pool.
    let reset: (i64, i64) = tx
        .prepare_cached(
            "SELECT seq, tx_index FROM events WHERE amm = ?1 AND kind = 'withdrawal'
             ORDER BY id DESC LIMIT 1",
        )?
        .query_row([&m.amm], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .unwrap_or_default();
    let recent: Option<(i64, f64, f64)> = tx
        .prepare_cached(
            "SELECT id, json_extract(detail, '$.fall'), json_extract(detail, '$.price')
             FROM events WHERE amm = ?1 AND kind = 'price_drop' AND close_time > ?2
                AND (seq, tx_index) > (?3, ?4)
             ORDER BY id DESC LIMIT 1",
        )?
        .query_row(
            params![m.amm, close_time - DROP_QUIET_SECS, reset.0, reset.1],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((id, fall, noticed)) = recent {
        let high = noticed / (1.0 - fall);
        tx.execute(
            "UPDATE events SET detail = json_set(detail, '$.max_fall', ?2)
             WHERE id = ?1 AND json_extract(detail, '$.max_fall') < ?2",
            params![id, 1.0 - now / high],
        )?;
        return Ok(None);
    }

    let mut high: Option<(f64, f64)> = None;
    let mut consider = |xrp: Option<f64>, tokens: Option<f64>| {
        if let (Some(p), Some(x)) = (price(xrp, tokens), xrp) {
            if high.is_none_or(|(best, _)| p > best) {
                high = Some((p, x));
            }
        }
    };
    let mut stmt = tx.prepare_cached(
        "SELECT close_time, seq, tx_index, xrp, tokens, xrp_before, tokens_before
         FROM pool_moves WHERE amm = ?1 ORDER BY seq DESC, tx_index DESC",
    )?;
    let mut rows = stmt.query([&m.amm])?;
    let mut first = (None, None);
    while let Some(r) = rows.next()? {
        if r.get::<_, i64>(0)? < close_time - DROP_WINDOW_SECS {
            break;
        }
        consider(r.get(3)?, r.get(4)?);
        if (r.get::<_, i64>(1)?, r.get::<_, i64>(2)?) == reset {
            first = (None, None);
            break;
        }
        first = (r.get(5)?, r.get(6)?);
    }
    // The pool as it was when the time began.
    consider(first.0, first.1);
    let Some((high, xrp)) = high.filter(|(_, xrp)| *xrp >= DROP_MIN_POOL) else {
        return Ok(None);
    };
    let fall = 1.0 - now / high;
    Ok((fall >= DROP_MIN_FALL)
        .then(|| json!({"fall": fall, "max_fall": fall, "price": now, "xrp": xrp})))
}

/// Adds the ledger's failed swaps to the open runs, and judges the runs that ended.
fn failures(tx: &Transaction<'_>, seq: i64, close_time: i64, swaps: &[Swap]) -> Result<u64> {
    let mut add = tx.prepare_cached(
        "INSERT INTO failures (from_currency, from_issuer, to_currency, to_issuer, seq, tx_index,
                close_time, account)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;
    // Runs that ended before this ledger, so that its failures do not join them.
    let mut events = judge(tx, seq, close_time)?;
    for s in swaps.iter().filter(|s| !s.result.starts_with("tes")) {
        add.execute(params![
            s.from.currency,
            s.from.issuer,
            s.to.currency,
            s.to.issuer,
            seq,
            s.tx_index,
            close_time,
            s.account
        ])?;
    }
    events += judge(tx, seq, close_time)?;
    Ok(events)
}

/// One conversion's open run of failures.
struct Run {
    pair: [String; 4],
    first: i64,
    last: i64,
    failed: i64,
    accounts: i64,
}

fn judge(tx: &Transaction<'_>, seq: i64, close_time: i64) -> Result<u64> {
    let runs: Vec<Run> = tx
        .prepare_cached(
            "SELECT from_currency, from_issuer, to_currency, to_issuer, min(seq), max(seq),
                    count(*), count(DISTINCT account)
             FROM failures GROUP BY 1, 2, 3, 4",
        )?
        .query_map([], |r| {
            Ok(Run {
                pair: [r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?],
                first: r.get(4)?,
                last: r.get(5)?,
                failed: r.get(6)?,
                accounts: r.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut events = 0;
    for run in runs {
        let burst =
            run.failed >= BURST_MIN_FAILURES as i64 && run.accounts >= BURST_MIN_ACCOUNTS as i64;
        if seq - run.last <= BURST_GAP_LEDGERS {
            if !burst {
                tx.prepare_cached(
                    "DELETE FROM failures WHERE from_currency = ?1 AND from_issuer = ?2
                        AND to_currency = ?3 AND to_issuer = ?4 AND seq < ?5",
                )?
                .execute(params![
                    run.pair[0],
                    run.pair[1],
                    run.pair[2],
                    run.pair[3],
                    seq - FAILURES_KEEP_LEDGERS
                ])?;
                continue;
            }
            if seq - burst_since(tx, &run)? < BURST_WAIT_LEDGERS {
                continue;
            }
        }
        if burst {
            events += new_group(tx, close_time, &run)?;
        }
        tx.prepare_cached(
            "DELETE FROM failures WHERE from_currency = ?1 AND from_issuer = ?2
                AND to_currency = ?3 AND to_issuer = ?4",
        )?
        .execute(rusqlite::params_from_iter(&run.pair))?;
    }
    Ok(events)
}

/// The ledger in which a run's failures so far first made a burst.
fn burst_since(tx: &Transaction<'_>, run: &Run) -> Result<i64> {
    let mut stmt = tx.prepare_cached(
        "SELECT seq, account FROM failures WHERE from_currency = ?1 AND from_issuer = ?2
            AND to_currency = ?3 AND to_issuer = ?4 ORDER BY seq, tx_index",
    )?;
    let mut rows = stmt.query(rusqlite::params_from_iter(&run.pair))?;
    let (mut failed, mut accounts) = (0, HashSet::new());
    while let Some(r) = rows.next()? {
        failed += 1;
        accounts.insert(r.get::<_, String>(1)?);
        if failed >= BURST_MIN_FAILURES && accounts.len() >= BURST_MIN_ACCOUNTS {
            return Ok(r.get(0)?);
        }
    }
    Ok(run.last)
}

/// Remembers a burst's accounts, and records it if at least half of them are new.
fn new_group(tx: &Transaction<'_>, close_time: i64, run: &Run) -> Result<u64> {
    let [from_currency, from_issuer, to_currency, to_issuer] = &run.pair;
    let new = tx.execute(
        "INSERT OR IGNORE INTO burst_accounts (account, first_seq)
         SELECT DISTINCT account, ?5 FROM failures WHERE from_currency = ?1 AND from_issuer = ?2
            AND to_currency = ?3 AND to_issuer = ?4",
        params![
            from_currency,
            from_issuer,
            to_currency,
            to_issuer,
            run.first
        ],
    )? as i64;
    let learning: bool = tx.query_row(
        "SELECT ?1 < min(close_time) + ?2 FROM ledgers",
        [close_time, LEARNING_SECS],
        |r| Ok(r.get::<_, Option<bool>>(0)?.unwrap_or(true)),
    )?;
    if learning || (new as f64) < GROUP_MIN_NEW * run.accounts as f64 {
        return Ok(0);
    }
    let (currency, issuer) = if from_currency == "XRP" && from_issuer.is_empty() {
        (to_currency, to_issuer)
    } else {
        (from_currency, from_issuer)
    };
    let detail = json!({"accounts": run.accounts, "new": new, "failed": run.failed});
    // An account that is itself new stands for the group.
    tx.execute(
        "INSERT INTO events (kind, seq, tx_index, close_time, account, currency, issuer, detail)
         SELECT 'new_group', f.seq, f.tx_index, f.close_time, f.account, ?5, ?6, ?7
         FROM failures f JOIN burst_accounts b ON b.account = f.account AND b.first_seq = ?8
         WHERE f.from_currency = ?1 AND f.from_issuer = ?2 AND f.to_currency = ?3
            AND f.to_issuer = ?4
         ORDER BY f.seq, f.tx_index LIMIT 1",
        params![
            from_currency,
            from_issuer,
            to_currency,
            to_issuer,
            currency,
            issuer,
            detail.to_string(),
            run.first
        ],
    )?;
    Ok(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ingest_value::TokenKey;
    use rusqlite::Connection;
    use std::cell::Cell;

    const XRP: f64 = 1e6;
    const T0: i64 = 1_800_000_000;
    const DAY: u32 = 21_600;

    struct Fx {
        _dir: tempfile::TempDir,
        conn: Connection,
        next: Cell<u32>,
    }

    fn fx() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let conn = crate::db::open(&dir.path().join("events.sqlite")).unwrap();
        let f = Fx {
            _dir: dir,
            conn,
            next: Cell::new(0),
        };
        f.ledger(1, &[], &[]);
        f
    }

    impl Fx {
        /// Ledgers close 4 s apart.
        fn ledger(&self, seq: u32, moves: &[Move], swaps: &[Swap]) {
            let tx = self.conn.unchecked_transaction().unwrap();
            let close_time = T0 + i64::from(seq) * 4;
            // As `db::apply` does.
            follow::look(&tx, close_time).unwrap();
            tx.execute(
                "INSERT INTO ledgers (seq, close_time) VALUES (?1, ?2)",
                params![seq, close_time],
            )
            .unwrap();
            ledger(&tx, seq, close_time, moves, swaps).unwrap();
            tx.commit().unwrap();
        }

        fn mv(&self, tx_type: &str, who: &str, xrp: (f64, f64), tokens: (f64, f64)) -> Move {
            let i = self.next.get();
            self.next.set(i + 1);
            Move {
                tx_index: i,
                hash: format!("H{i}"),
                tx_type: tx_type.into(),
                account: who.into(),
                amm: "rPool".into(),
                xrp: (xrp.0 != xrp.1).then_some((xrp.0 * XRP, xrp.1 * XRP)),
                token: (tokens.0 != tokens.1)
                    .then(|| (TokenKey::new("FOO", "rFoo"), tokens.0, tokens.1)),
                deleted: false,
            }
        }

        /// `n` failed sales of `token`, one per account.
        fn fails(&self, token: &str, prefix: &str, n: usize) -> Vec<Swap> {
            (0..n)
                .map(|a| {
                    let i = self.next.get();
                    self.next.set(i + 1);
                    Swap {
                        tx_index: i,
                        hash: format!("H{i}"),
                        account: format!("{prefix}{a:02}"),
                        to_self: true,
                        from: TokenKey::new(token, "rIss"),
                        to: TokenKey::new("XRP", ""),
                        result: "tecPATH_DRY".into(),
                        partial: false,
                        paths: 0,
                        offers: 0,
                        pools: 0,
                        combined: None,
                        fee_drops: 12,
                        sent: None,
                        delivered: None,
                        flip: false,
                    }
                })
                .collect()
        }

        /// `(kind, seq, account, token, detail)` in order.
        #[allow(clippy::type_complexity)]
        fn events(&self) -> Vec<(String, u32, Option<String>, Option<String>, Value)> {
            self.conn
                .prepare("SELECT kind, seq, account, currency, detail FROM events ORDER BY id")
                .unwrap()
                .query_map([], |r| {
                    let detail: String = r.get(4)?;
                    let detail = serde_json::from_str(&detail).unwrap();
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, detail))
                })
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        }

        fn kinds(&self) -> Vec<(String, Value)> {
            self.events()
                .into_iter()
                .map(|e| (e.0, e.4["label"].clone()))
                .collect()
        }
    }

    // ---------- withdrawals ----------

    #[test]
    fn a_quarter_taken_from_a_pool_of_a_thousand_xrp_is_an_event() {
        let f = fx();
        // Just under the share, and from a pool just under the size.
        f.ledger(
            2,
            &[f.mv("AMMWithdraw", "rA", (2000.0, 1501.0), (20.0, 15.01))],
            &[],
        );
        f.ledger(
            3,
            &[f.mv("AMMWithdraw", "rA", (999.0, 0.0), (9.0, 0.0))],
            &[],
        );
        // A trade is not a withdrawal.
        f.ledger(
            4,
            &[f.mv("Payment", "rA", (2000.0, 1400.0), (20.0, 28.6))],
            &[],
        );
        assert!(f.events().is_empty());
        f.ledger(
            5,
            &[f.mv("AMMWithdraw", "rA", (2000.0, 1500.0), (20.0, 15.0))],
            &[],
        );
        let e = f.events();
        assert_eq!(e.len(), 1);
        assert_eq!((e[0].0.as_str(), e[0].1), ("withdrawal", 5));
        assert_eq!(
            (e[0].2.as_deref(), e[0].3.as_deref()),
            (Some("rA"), Some("FOO"))
        );
        assert_eq!(
            e[0].4,
            json!({"label": "unclear", "xrp_before": 2000.0 * XRP, "xrp_after": 1500.0 * XRP,
                   "price": 100.0 * XRP, "deposit_seq": null, "deposit_time": null,
                   "earlier": 0})
        );
    }

    #[test]
    fn a_deposit_taken_back_within_ten_ledgers_is_brief() {
        let f = fx();
        f.ledger(
            10,
            &[f.mv("AMMDeposit", "rA", (300.0, 2300.0), (3.0, 3.0))],
            &[],
        );
        f.ledger(
            12,
            &[f.mv("Payment", "rB", (2300.0, 2400.0), (3.0, 2.9))],
            &[],
        );
        f.ledger(
            20,
            &[f.mv("AMMWithdraw", "rA", (2400.0, 400.0), (2.9, 2.9))],
            &[],
        );
        let e = f.events();
        assert_eq!(e[0].4["label"], "brief");
        assert_eq!(e[0].4["deposit_seq"], 10);
        assert_eq!(e[0].4["deposit_time"], T0 + 40);

        // One ledger longer, and not emptied: nothing to call it.
        f.ledger(
            30,
            &[f.mv("AMMDeposit", "rA", (400.0, 2300.0), (3.0, 3.0))],
            &[],
        );
        f.ledger(
            41,
            &[f.mv("AMMWithdraw", "rA", (2300.0, 400.0), (3.0, 3.0))],
            &[],
        );
        assert_eq!(f.events()[1].4["label"], "unclear");
        assert_eq!(f.events()[1].4["earlier"], 1);
    }

    #[test]
    fn a_pool_emptied_by_whoever_funded_it_is_told_apart() {
        let f = fx();
        f.ledger(
            10,
            &[f.mv("AMMCreate", "rA", (0.0, 2500.0), (0.0, 10.0))],
            &[],
        );
        f.ledger(
            200,
            &[f.mv("AMMWithdraw", "rA", (2500.0, 0.0), (10.0, 0.0))],
            &[],
        );
        // Emptied by an account not seen funding it.
        f.ledger(
            300,
            &[f.mv("AMMDeposit", "rC", (0.0, 2500.0), (0.0, 10.0))],
            &[],
        );
        f.ledger(
            400,
            &[f.mv("AMMWithdraw", "rB", (2500.0, 0.0), (10.0, 0.0))],
            &[],
        );
        let labels: Vec<_> = f.kinds();
        assert_eq!(labels[0], ("withdrawal".into(), json!("emptied")));
        assert_eq!(labels[1], ("withdrawal".into(), json!("unclear")));
        assert_eq!(f.events()[1].4["earlier"], 0);
        // What is left of such a pool has no meaningful price.
        assert!(f.events()[0].4["price"].is_null());
    }

    // ---------- what came after ----------

    const HOUR: u32 = 900;

    /// `(after_secs, seconds since the event, XRP, tokens)`.
    type After = (i64, Option<i64>, Option<f64>, Option<f64>);

    impl Fx {
        fn after(&self, event: i64) -> Vec<After> {
            self.conn
                .prepare(
                    "SELECT after_secs, at - e.close_time, f.xrp / 1e6, tokens
                     FROM followups f JOIN events e ON e.id = event_id
                     WHERE event_id = ?1 ORDER BY after_secs",
                )
                .unwrap()
                .query_map([event], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        }

        fn gap(&self) {
            let tx = self.conn.unchecked_transaction().unwrap();
            missed(&tx).unwrap();
            tx.commit().unwrap();
        }
    }

    /// A withdrawal in ledger 10 that leaves 1,000 XRP and 10 tokens.
    fn withdrawn() -> Fx {
        let f = fx();
        f.ledger(
            10,
            &[f.mv("AMMWithdraw", "rA", (2000.0, 1000.0), (20.0, 10.0))],
            &[],
        );
        f
    }

    const PENDING: (Option<i64>, Option<f64>, Option<f64>) = (None, None, None);

    fn is(after: &After, want: (Option<i64>, Option<f64>, Option<f64>)) -> bool {
        (after.1, after.2, after.3) == want
    }

    #[test]
    fn a_pool_is_looked_at_an_hour_a_day_and_a_week_later() {
        let f = withdrawn();
        let a = f.after(1);
        assert_eq!(
            a.iter().map(|a| a.0).collect::<Vec<_>>(),
            [3600, 86_400, 604_800]
        );
        assert!(a.iter().all(|a| is(a, PENDING)), "{a:?}");

        f.ledger(
            500,
            &[f.mv("Payment", "rB", (1000.0, 800.0), (10.0, 12.5))],
            &[],
        );
        f.ledger(10 + HOUR - 1, &[], &[]);
        assert!(is(&f.after(1)[0], PENDING));
        // What the ledger at the hour itself changes is after it.
        f.ledger(
            10 + HOUR,
            &[f.mv("Payment", "rB", (800.0, 500.0), (12.5, 20.0))],
            &[],
        );
        assert!(is(&f.after(1)[0], (Some(3600), Some(800.0), Some(12.5))));
        f.ledger(10 + DAY, &[], &[]);
        f.ledger(10 + 7 * DAY, &[], &[]);
        let a = f.after(1);
        assert!(is(&a[0], (Some(3600), Some(800.0), Some(12.5))), "{a:?}");
        assert!(is(&a[1], (Some(86_400), Some(500.0), Some(20.0))), "{a:?}");
        assert!(is(&a[2], (Some(604_800), Some(500.0), Some(20.0))), "{a:?}");
    }

    #[test]
    fn after_missed_ledgers_it_waits_for_the_pool_to_be_seen_again() {
        let f = withdrawn();
        f.gap();
        f.ledger(10 + HOUR, &[], &[]);
        assert!(is(&f.after(1)[0], PENDING));
        // One side is not enough for a price.
        f.ledger(
            20 + HOUR,
            &[f.mv("AMMDeposit", "rB", (900.0, 950.0), (9.0, 9.0))],
            &[],
        );
        f.ledger(21 + HOUR, &[], &[]);
        assert!(is(&f.after(1)[0], PENDING));
        f.ledger(
            50 + HOUR,
            &[f.mv("Payment", "rB", (950.0, 900.0), (9.0, 9.5))],
            &[],
        );
        f.ledger(51 + HOUR, &[], &[]);
        assert!(is(
            &f.after(1)[0],
            (Some(3600 + 41 * 4), Some(900.0), Some(9.5))
        ));
    }

    #[test]
    fn a_pool_not_seen_again_soon_enough_is_not_known() {
        let f = withdrawn();
        f.gap();
        // Seen only once a tenth of the hour has gone by.
        f.ledger(
            11 + HOUR + HOUR / 10,
            &[f.mv("Payment", "rB", (950.0, 900.0), (9.0, 9.5))],
            &[],
        );
        assert!(
            is(&f.after(1)[0], (Some(3600 + 364), None, None)),
            "{:?}",
            f.after(1)
        );
        f.ledger(5000, &[], &[]);
        assert!(is(&f.after(1)[0], (Some(3600 + 364), None, None)));
        assert!(is(&f.after(1)[1], PENDING));
    }

    #[test]
    fn a_deleted_pool_stays_empty_whatever_is_missed() {
        let f = fx();
        let mut m = f.mv("AMMWithdraw", "rA", (2000.0, 0.0), (20.0, 0.0));
        m.deleted = true;
        f.ledger(10, &[m], &[]);
        f.gap();
        f.ledger(10 + HOUR, &[], &[]);
        assert!(
            is(&f.after(1)[0], (Some(3600), Some(0.0), Some(0.0))),
            "{:?}",
            f.after(1)
        );
    }

    #[test]
    fn what_is_left_of_a_drained_pool_has_no_price_whoever_drained_it() {
        let f = fx();
        f.ledger(
            10,
            &[f.mv("AMMWithdraw", "rA", (2500.0, 0.5), (10.0, 0.001))],
            &[],
        );
        let e = &f.events()[0].4;
        assert_eq!(e["label"], "unclear");
        assert!(e["price"].is_null());
    }

    #[test]
    fn price_drops_are_followed_too_but_not_groups() {
        let f = fx();
        f.ledger(
            10,
            &[f.mv("Payment", "rA", (6000.0, 5600.0), (100.0, 107.2))],
            &[],
        );
        assert_eq!(f.after(1).len(), 3);

        let f = fx();
        f.ledger(2 * DAY, &[], &f.fails("FOO", "rN", 20));
        f.ledger(2 * DAY + 10, &[], &[]);
        assert_eq!(f.kinds()[0].0, "new_group");
        assert!(f.after(1).is_empty());
    }

    // ---------- price drops ----------

    fn drops(f: &Fx) -> Vec<(u32, Value)> {
        f.events()
            .into_iter()
            .filter(|e| e.0 == "price_drop")
            .map(|e| (e.1, e.4))
            .collect()
    }

    #[test]
    fn a_tenth_off_within_ten_minutes_in_a_big_pool_is_one_event() {
        let f = fx();
        f.ledger(
            10,
            &[f.mv("Payment", "rA", (6000.0, 6100.0), (100.0, 100.0 / 1.0167))],
            &[],
        );
        f.ledger(
            50,
            &[f.mv("Payment", "rB", (5900.0, 5850.0), (103.0, 105.0))],
            &[],
        );
        let d = drops(&f);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!(d[0].0, 50);
        let near = |v: &Value, want: f64| (v.as_f64().unwrap() - want).abs() < 1e-3;
        let high = 6100.0 * XRP / (100.0 / 1.0167);
        assert!(
            near(&d[0].1["fall"], 1.0 - 5850.0 * XRP / 105.0 / high),
            "{d:?}"
        );
        assert!(near(&d[0].1["max_fall"], d[0].1["fall"].as_f64().unwrap()));

        // It falls further within the hour: the same event, deeper. A recovery changes nothing.
        f.ledger(
            100,
            &[f.mv("Payment", "rB", (5850.0, 4000.0), (105.0, 154.0))],
            &[],
        );
        f.ledger(
            120,
            &[f.mv("Payment", "rB", (4000.0, 5000.0), (154.0, 123.0))],
            &[],
        );
        let d = drops(&f);
        assert_eq!(d.len(), 1);
        assert!(
            near(&d[0].1["max_fall"], 1.0 - 4000.0 * XRP / 154.0 / high),
            "{d:?}"
        );
        assert!(d[0].1["fall"].as_f64().unwrap() < 0.12);
    }

    #[test]
    fn a_first_trade_is_compared_with_the_pool_before_it() {
        let f = fx();
        f.ledger(
            10,
            &[f.mv("Payment", "rA", (6000.0, 5600.0), (100.0, 107.2))],
            &[],
        );
        assert_eq!(drops(&f).len(), 1);
    }

    #[test]
    fn small_slow_and_shallow_drops_are_not_events() {
        let f = fx();
        // 4,900 XRP at the high.
        f.ledger(
            10,
            &[f.mv("Payment", "rA", (4900.0, 4400.0), (100.0, 111.5))],
            &[],
        );
        assert!(drops(&f).is_empty());
        let f = fx();
        // 5% and then almost 7%, over ten minutes later.
        f.ledger(
            10,
            &[f.mv("Payment", "rA", (6000.0, 5850.0), (100.0, 102.6))],
            &[],
        );
        f.ledger(
            170,
            &[f.mv("Payment", "rA", (5850.0, 5650.0), (102.6, 106.2))],
            &[],
        );
        assert!(drops(&f).is_empty());
    }

    #[test]
    fn a_side_the_transaction_left_alone_keeps_its_last_balance() {
        let f = fx();
        f.ledger(
            10,
            &[f.mv("Payment", "rA", (6000.0, 6001.0), (100.0, 99.99))],
            &[],
        );
        // Only tokens come in.
        f.ledger(
            11,
            &[f.mv("AMMDeposit", "rA", (6001.0, 6001.0), (99.99, 120.0))],
            &[],
        );
        assert_eq!(drops(&f).len(), 1);
    }

    #[test]
    fn a_withdrawal_already_reported_is_not_also_a_price_drop() {
        let f = fx();
        f.ledger(
            10,
            &[f.mv("Payment", "rB", (8000.0, 8001.0), (100.0, 99.99))],
            &[],
        );
        f.ledger(
            11,
            &[f.mv("AMMWithdraw", "rA", (8001.0, 4000.0), (99.99, 99.99))],
            &[],
        );
        f.ledger(
            12,
            &[f.mv("Payment", "rB", (4000.0, 3990.0), (99.99, 100.3))],
            &[],
        );
        assert_eq!(f.kinds().len(), 1);
        assert_eq!(f.kinds()[0].0, "withdrawal");
    }

    #[test]
    fn a_withdrawal_does_not_deepen_an_earlier_price_drop() {
        let f = fx();
        f.ledger(
            10,
            &[f.mv("Payment", "rB", (8000.0, 7500.0), (100.0, 106.8))],
            &[],
        );
        let before = drops(&f);
        assert_eq!(before.len(), 1);
        f.ledger(
            20,
            &[f.mv("AMMWithdraw", "rA", (7500.0, 3000.0), (106.8, 106.8))],
            &[],
        );
        f.ledger(
            21,
            &[f.mv("Payment", "rB", (3000.0, 2999.0), (106.8, 106.9))],
            &[],
        );
        assert_eq!(drops(&f), before);
    }

    #[test]
    fn a_balance_from_before_missing_ledgers_makes_no_price() {
        let f = fx();
        f.ledger(
            10,
            &[f.mv("Payment", "rA", (10000.0, 10001.0), (100.0, 99.99))],
            &[],
        );
        // Missed: a deposit that doubled both sides.
        let tx = f.conn.unchecked_transaction().unwrap();
        missed(&tx).unwrap();
        tx.commit().unwrap();
        f.ledger(
            12,
            &[f.mv("AMMDeposit", "rA", (20000.0, 20100.0), (0.0, 0.0))],
            &[],
        );
        f.ledger(
            13,
            &[f.mv("Payment", "rA", (20100.0, 20101.0), (200.0, 199.99))],
            &[],
        );
        assert!(drops(&f).is_empty(), "{:?}", drops(&f));
        // Once both sides were seen again, drops are too.
        f.ledger(
            14,
            &[f.mv("Payment", "rA", (20101.0, 18000.0), (199.99, 223.5))],
            &[],
        );
        assert_eq!(drops(&f).len(), 1);
    }

    #[test]
    fn a_small_recent_deposit_does_not_make_a_large_withdrawal_brief() {
        let f = fx();
        f.ledger(
            10,
            &[f.mv("AMMCreate", "rA", (0.0, 50000.0), (0.0, 10.0))],
            &[],
        );
        f.ledger(
            5000,
            &[f.mv("AMMDeposit", "rA", (50000.0, 50010.0), (10.0, 10.002))],
            &[],
        );
        f.ledger(
            5005,
            &[f.mv("AMMWithdraw", "rA", (50010.0, 0.0), (10.002, 0.0))],
            &[],
        );
        assert_eq!(f.events()[0].4["label"], "emptied");
        // Several recent deposits count together.
        f.ledger(
            6000,
            &[f.mv("AMMDeposit", "rB", (0.0, 1000.0), (0.0, 10.0))],
            &[],
        );
        f.ledger(
            6001,
            &[f.mv("AMMDeposit", "rB", (1000.0, 2000.0), (10.0, 20.0))],
            &[],
        );
        f.ledger(
            6005,
            &[f.mv("AMMWithdraw", "rB", (2000.0, 0.0), (20.0, 0.0))],
            &[],
        );
        assert_eq!(f.events()[1].4["label"], "brief");
    }

    // ---------- account groups ----------

    /// Closes any open burst.
    fn quiet(f: &Fx, seq: u32) {
        f.ledger(seq, &[], &[]);
    }

    fn groups(f: &Fx) -> Vec<(u32, Value)> {
        f.events()
            .into_iter()
            .filter(|e| e.0 == "new_group")
            .map(|e| (e.1, e.4))
            .collect()
    }

    #[test]
    fn accounts_never_in_a_burst_before_are_a_new_group() {
        let f = fx();
        let s = DAY + 10;
        f.ledger(s, &[], &f.fails("FOO", "rNew", 12));
        f.ledger(s + 2, &[], &f.fails("FOO", "rNew", 12));
        assert!(groups(&f).is_empty(), "the burst may still grow");
        quiet(&f, s + 8);
        let g = groups(&f);
        assert_eq!(g, [(s, json!({"accounts": 12, "new": 12, "failed": 24}))]);
        assert_eq!(f.events()[0].2.as_deref(), Some("rNew00"));
        assert_eq!(f.events()[0].3.as_deref(), Some("FOO"));
        // The same accounts again, selling another token.
        f.ledger(s + 100, &[], &f.fails("BAR", "rNew", 24)[..24]);
        quiet(&f, s + 200);
        assert_eq!(groups(&f).len(), 1 + 1, "12 of the 24 are new");
        f.ledger(s + 300, &[], &f.fails("FOO", "rNew", 24));
        quiet(&f, s + 400);
        assert_eq!(groups(&f).len(), 2);
    }

    #[test]
    fn the_first_day_only_teaches_what_is_normal() {
        let f = fx();
        f.ledger(100, &[], &f.fails("FOO", "rOld", 20));
        quiet(&f, 200);
        f.ledger(DAY + 100, &[], &f.fails("FOO", "rOld", 20));
        quiet(&f, DAY + 200);
        assert!(groups(&f).is_empty());
    }

    #[test]
    fn too_few_failures_or_accounts_or_too_long_between_them_is_no_burst() {
        let f = fx();
        let s = DAY + 10;
        f.ledger(s, &[], &f.fails("FOO", "rA", 19));
        f.ledger(s + 6, &[], &f.fails("FOO", "rA", 19));
        for i in 0..4 {
            f.ledger(s + 7 + i, &[], &f.fails("BAR", "rB", 9));
        }
        let mut ok = f.fails("BAZ", "rC", 30);
        for x in &mut ok {
            x.result = "tesSUCCESS".into();
        }
        f.ledger(s + 20, &[], &ok);
        quiet(&f, s + 100);
        assert!(groups(&f).is_empty());
    }

    /// One account failing a sale of FOO every 4 ledgers.
    fn trickle(f: &Fx, from: u32, to: u32) {
        for seq in (from..to).step_by(4) {
            f.ledger(seq, &[], &f.fails("FOO", "rBot", 1));
        }
    }

    #[test]
    fn a_burst_on_top_of_scattered_failures_is_one_event() {
        let f = fx();
        let s = DAY + 10;
        trickle(&f, s, s + 60);
        let new = f.fails("FOO", "rNew", 30);
        for (i, part) in new.chunks(10).enumerate() {
            f.ledger(s + 60 + i as u32, &[], part);
        }
        quiet(&f, s + 100);
        let g = groups(&f);
        assert_eq!(g.len(), 1, "{g:?}");
        assert_eq!(
            (&g[0].1["accounts"], &g[0].1["new"]),
            (&json!(31), &json!(31))
        );
    }

    #[test]
    fn dropping_old_failures_keeps_the_start_of_a_burst() {
        let f = fx();
        let s = DAY + 10;
        trickle(&f, s, s + 149);
        let new = f.fails("FOO", "rNew", 16);
        f.ledger(s + 149, &[], &new[..8]);
        f.ledger(s + 150, &[], &[]);
        f.ledger(s + 151, &[], &new[8..]);
        quiet(&f, s + 200);
        assert_eq!(groups(&f).len(), 1);
        // The trickle itself does not pile up.
        let f = fx();
        trickle(&f, s, s + 2000);
        let kept: i64 = f
            .conn
            .query_row("SELECT count(*) FROM failures", [], |r| r.get(0))
            .unwrap();
        assert!(kept < 45, "{kept}");
    }

    #[test]
    fn a_burst_that_goes_on_is_reported_after_a_minute_and_only_once() {
        let f = fx();
        let s = DAY + 10;
        for i in 0..40 {
            f.ledger(s + i, &[], &f.fails("FOO", "rNew", 10));
            assert_eq!(groups(&f).len(), usize::from(i >= 16), "at ledger {i}");
        }
        quiet(&f, s + 100);
        assert_eq!(groups(&f).len(), 1);
    }
}
