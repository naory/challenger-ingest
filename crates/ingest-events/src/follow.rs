//! Looks up what an event's pool holds an hour, a day and a week later.
//!
//! A pool that is not known when its time comes, because ledgers were missed, is looked up once it
//! is. After a tenth of the time more, its state then is taken as not known.

use anyhow::Result;
use rusqlite::{params, Transaction};

/// How long after an event its pool is looked at, in seconds.
pub const AFTER_SECS: [i64; 3] = [3_600, 86_400, 604_800];
/// The share of that time by which it may be late.
const LATE: i64 = 10;

/// Plans the lookups for an event in a pool.
pub fn plan(tx: &Transaction<'_>, event: i64, close_time: i64) -> Result<()> {
    for after in AFTER_SECS {
        tx.execute(
            "INSERT INTO followups (event_id, after_secs, due) VALUES (?1, ?2, ?3)",
            [event, after, close_time + after],
        )?;
    }
    Ok(())
}

/// Does the lookups that are due. Call it before applying the ledger that closed at `close_time`,
/// so that the pools are as they were when it did.
pub fn look(tx: &Transaction<'_>, close_time: i64) -> Result<()> {
    type Due = (i64, i64, i64, Option<f64>, Option<f64>);
    let due: Vec<Due> = tx
        .prepare_cached(
            "SELECT f.event_id, f.after_secs, f.due, p.xrp, p.tokens
             FROM followups f JOIN events e ON e.id = f.event_id LEFT JOIN pools p ON p.amm = e.amm
             WHERE f.at IS NULL AND f.due <= ?1",
        )?
        .query_map([close_time], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (event, after, due, xrp, tokens) in due {
        let pool = xrp.zip(tokens);
        if pool.is_none() && close_time <= due + after / LATE {
            continue;
        }
        tx.execute(
            "UPDATE followups SET at = ?3, xrp = ?4, tokens = ?5
             WHERE event_id = ?1 AND after_secs = ?2",
            params![
                event,
                after,
                close_time,
                pool.map(|p| p.0),
                pool.map(|p| p.1)
            ],
        )?;
    }
    Ok(())
}
