//! Snapshot queries over the read-only database.
//!
//! Counts come from `minute_by_type`, never from `txs` (the processor may filter `txs` by type).
//! Every bucket of the window is returned, including empty ones, with the number of ledgers
//! expected in it, so the client can tell a quiet minute from a missing one.

use crate::model::{
    Bucket, Coverage, LedgerRow, Snapshot, SourceCounts, Totals, TypeCounts, Window,
};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

/// Ledgers in the cadence strip.
const CADENCE_LEN: u32 = 256;
/// Close interval assumed for placing gaps when fewer than two ledgers are known.
const DEFAULT_CLOSE_S: f64 = 4.0;

/// Places each gap at an estimated close time. A gap between present ledgers `p` and `n` is
/// interpolated linearly; beyond the first or last present ledger it is extrapolated with
/// `avg_close_s`. `present` must be sorted by seq. With no present ledgers nothing is placed.
pub fn place_gaps(present: &[(u32, i64)], gaps: &[u32], avg_close_s: f64) -> Vec<(u32, i64)> {
    if present.is_empty() {
        return Vec::new();
    }
    gaps.iter()
        .map(|&g| {
            let i = present.partition_point(|&(seq, _)| seq < g);
            let t = match (i.checked_sub(1).map(|j| present[j]), present.get(i)) {
                (Some((ps, pt)), Some(&(ns, nt))) => {
                    pt + (nt - pt) * i64::from(g - ps) / i64::from(ns - ps)
                }
                (Some((ps, pt)), None) => pt + (f64::from(g - ps) * avg_close_s).round() as i64,
                (None, Some(&(ns, nt))) => nt - (f64::from(ns - g) * avg_close_s).round() as i64,
                (None, None) => unreachable!("present is not empty"),
            };
            (g, t)
        })
        .collect()
}

/// One 60 s bucket starting at `minute`, with the same coverage rules as `build_snapshot`.
pub fn minute_bucket(conn: &Connection, minute: i64) -> Result<Bucket> {
    let avg = avg_close(&cadence(conn)?).unwrap_or(DEFAULT_CLOSE_S);
    let mut b = buckets(conn, minute, minute + 60, 60, avg)?.buckets;
    Ok(b.pop().expect("one bucket"))
}

/// Buckets of `[start, end)` plus the facts about the range that coverage needs.
struct Range {
    buckets: Vec<Bucket>,
    gaps: u32,
    /// Lowest and highest seq of ledgers closed inside the range.
    seqs: Option<(u32, u32)>,
}

pub(crate) fn ledger_row(r: &rusqlite::Row) -> rusqlite::Result<LedgerRow> {
    Ok(LedgerRow {
        seq: r.get(0)?,
        hash: r.get(1)?,
        close_time: r.get(2)?,
        tx_count: r.get(3)?,
        source: r.get(4)?,
    })
}

pub(crate) const LEDGER_COLS: &str = "seq, hash, close_time, tx_count, source";

fn buckets(conn: &Connection, start: i64, end: i64, width: i64, avg: f64) -> Result<Range> {
    let n = ((end - start) / width) as usize;
    let mut out: Vec<Bucket> = (0..n)
        .map(|i| Bucket {
            t: start + i as i64 * width,
            ..Bucket::default()
        })
        .collect();
    let idx = |t: i64| -> Option<usize> {
        (start..end)
            .contains(&t)
            .then(|| ((t - start) / width) as usize)
    };

    // Ledgers closed inside the range.
    let mut present: Vec<(u32, i64)> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT seq, close_time, source, minute_agg FROM ledgers \
             WHERE close_time >= ?1 AND close_time < ?2 ORDER BY seq",
        )?;
        let mut rows = stmt.query(params![start, end])?;
        while let Some(r) = rows.next()? {
            let (seq, t, source, agg): (u32, i64, String, i64) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            present.push((seq, t));
            if let Some(i) = idx(t) {
                let b = &mut out[i];
                if agg == 1 {
                    b.ledgers.count(&source);
                } else {
                    b.not_aggregated += 1;
                }
                b.expected += 1;
            }
        }
    }
    let seqs = present
        .iter()
        .map(|p| p.0)
        .min()
        .zip(present.iter().map(|p| p.0).max());

    // Neighbours just outside the range bound which gaps can land inside it.
    let neighbour = |sql: &str, t: i64| -> Result<Option<(u32, i64)>> {
        Ok(conn
            .query_row(sql, [t], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?)
    };
    let prev = neighbour(
        "SELECT seq, close_time FROM ledgers WHERE close_time < ?1 \
         ORDER BY close_time DESC, seq DESC LIMIT 1",
        start,
    )?;
    let next = neighbour(
        "SELECT seq, close_time FROM ledgers WHERE close_time >= ?1 \
         ORDER BY close_time, seq LIMIT 1",
        end,
    )?;
    let lo = prev.map_or(i64::MIN, |p| i64::from(p.0));
    let hi = next.map_or(i64::MAX, |n| i64::from(n.0));
    let gap_seqs: Vec<u32> = {
        let mut stmt =
            conn.prepare("SELECT seq FROM gaps WHERE seq > ?1 AND seq < ?2 ORDER BY seq")?;
        let rows = stmt.query_map(params![lo, hi], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut gaps = 0;
    if !gap_seqs.is_empty() {
        let mut known: Vec<(u32, i64)> = prev.into_iter().chain(present).chain(next).collect();
        known.sort_unstable();
        for (_, t) in place_gaps(&known, &gap_seqs, avg) {
            if let Some(i) = idx(t) {
                out[i].expected += 1;
                gaps += 1;
            }
        }
    }

    // Transaction counts; 5-minute buckets sum their minute rows in SQL.
    {
        let mut stmt = conn.prepare(
            "SELECT minute - minute % ?3 AS b, tx_type, result_class, \
                    SUM(tx_count), SUM(fee_drops) \
             FROM minute_by_type WHERE minute >= ?1 AND minute < ?2 \
             GROUP BY b, tx_type, result_class",
        )?;
        let mut rows = stmt.query(params![start, end, width])?;
        while let Some(r) = rows.next()? {
            let (t, ty, class, count, fee): (i64, String, String, i64, i64) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
            let Some(i) = idx(t) else { continue };
            let c = out[i].by_type.entry(ty).or_default();
            let count = count.max(0) as u64;
            match class.as_str() {
                "tes" => c.tes += count,
                "tec" => c.tec += count,
                _ => c.other += count,
            }
            c.fee_drops += fee.max(0) as u64;
        }
    }
    Ok(Range {
        buckets: out,
        gaps,
        seqs,
    })
}

/// The last `CADENCE_LEN` ledgers, ascending.
fn cadence(conn: &Connection) -> Result<Vec<LedgerRow>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {LEDGER_COLS} FROM ledgers ORDER BY seq DESC LIMIT ?1"
    ))?;
    let mut rows = stmt
        .query_map([CADENCE_LEN], ledger_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.reverse();
    Ok(rows)
}

fn avg_close(cadence: &[LedgerRow]) -> Option<f64> {
    match (cadence.first(), cadence.last()) {
        (Some(f), Some(l)) if l.seq > f.seq => {
            Some((l.close_time - f.close_time) as f64 / f64::from(l.seq - f.seq))
        }
        _ => None,
    }
}

/// Fees per hour of covered time. `buckets` yields `(present, expected)` ledgers per bucket of
/// `width` seconds; a bucket with n of m ledgers covers n/m of it, a missing one nothing, so
/// missing time never counts as zero fees. `None` when nothing is covered. The web client
/// (`recomputeTotals`) does the same float operations in the same order.
fn fees_per_hour(fees: u64, buckets: impl Iterator<Item = (u32, u32)>, width: i64) -> Option<u64> {
    let covered_s: f64 = buckets
        .filter(|&(present, _)| present > 0)
        .map(|(present, expected)| width as f64 * f64::from(present) / f64::from(expected))
        .fold(0.0, |a, x| a + x);
    (covered_s > 0.0).then(|| (fees as f64 * 3600.0 / covered_s).floor() as u64)
}

/// Builds the snapshot of `window` inside one read transaction, so every query sees the same
/// database state even while the writer commits.
pub fn build_snapshot(conn: &Connection, window: Window, now: i64) -> Result<Snapshot> {
    let tx = conn.unchecked_transaction()?;
    let snap = build_snapshot_in(&tx, window, now)?;
    tx.commit()?;
    Ok(snap)
}

fn build_snapshot_in(conn: &Connection, window: Window, now: i64) -> Result<Snapshot> {
    let width = window.bucket_secs();
    let cadence = cadence(conn)?;
    let tip = cadence.last().cloned();
    let avg_close_s = avg_close(&cadence);

    let cadence_gaps: Vec<u32> = match (cadence.first(), cadence.last()) {
        (Some(f), Some(l)) => {
            let mut stmt =
                conn.prepare("SELECT seq FROM gaps WHERE seq > ?1 AND seq < ?2 ORDER BY seq")?;
            let rows = stmt.query_map([f.seq, l.seq], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        }
        _ => Vec::new(),
    };

    // The window ends at the end of the tip's bucket, so an old database still shows its data.
    let range = match &tip {
        Some(t) => {
            let end = t.close_time - t.close_time.rem_euclid(width) + width;
            let start = end - window.secs();
            buckets(
                conn,
                start,
                end,
                width,
                avg_close_s.unwrap_or(DEFAULT_CLOSE_S),
            )?
        }
        None => Range {
            buckets: Vec::new(),
            gaps: 0,
            seqs: None,
        },
    };

    let mut by_type: BTreeMap<String, TypeCounts> = BTreeMap::new();
    let mut ledgers = SourceCounts::default();
    let mut not_aggregated = 0;
    for b in &range.buckets {
        for (ty, c) in &b.by_type {
            by_type.entry(ty.clone()).or_default().add(c);
        }
        ledgers.add(&b.ledgers);
        not_aggregated += b.not_aggregated;
    }
    let txs: u64 = by_type.values().map(TypeCounts::txs).sum();
    let tes: u64 = by_type.values().map(|c| c.tes).sum();
    let fees: u64 = by_type.values().map(|c| c.fee_drops).sum();
    // Only aggregated ledgers contribute transactions, so they are the denominator.
    let agg_ledgers = ledgers.total();
    let totals = Totals {
        txs,
        ledgers: agg_ledgers,
        txs_per_ledger: if agg_ledgers == 0 {
            0.0
        } else {
            txs as f64 / f64::from(agg_ledgers)
        },
        success_rate: if txs == 0 {
            0.0
        } else {
            tes as f64 / txs as f64
        },
        fees_per_hour_drops: fees_per_hour(
            fees,
            range
                .buckets
                .iter()
                .map(|b| (b.ledgers.total(), b.expected)),
            width,
        ),
        by_type,
    };

    let earliest_seq: Option<u32> =
        conn.query_row("SELECT MIN(seq) FROM ledgers", [], |r| r.get(0))?;
    let backfill_servers: Vec<Option<String>> = match range.seqs {
        Some((lo, hi)) => {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT source_url FROM backfill_runs \
                 WHERE lo <= ?2 AND hi >= ?1 ORDER BY source_url",
            )?;
            let rows = stmt.query_map([lo, hi], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        }
        None => Vec::new(),
    };

    Ok(Snapshot {
        server_time: now,
        window: window.as_str(),
        bucket_secs: width as u32,
        tip,
        cadence,
        cadence_gaps,
        avg_close_s,
        series: range.buckets,
        totals,
        coverage: Coverage {
            ledgers,
            gaps: range.gaps,
            not_aggregated,
            earliest_seq,
            backfill_servers,
        },
    })
}

/// The highest ledger seq, 0 for an empty database (ledger seqs start far above it).
fn tip_seq(conn: &Connection) -> Result<u32> {
    Ok(conn
        .query_row("SELECT MAX(seq) FROM ledgers", [], |r| {
            r.get::<_, Option<u32>>(0)
        })?
        .unwrap_or(0))
}

fn window_index(window: Window) -> usize {
    match window {
        Window::H1 => 0,
        Window::H6 => 1,
        Window::H24 => 2,
    }
}

/// Snapshots per window, rebuilt when the tip moves or after `invalidate()`.
///
/// A cached snapshot keeps the `server_time` of its build; serve it with `Snapshot::at(now)`.
#[derive(Default)]
pub struct SnapshotCache {
    inner: Mutex<CacheInner>,
    /// One per window, held while building it, so concurrent misses share one build.
    building: [Mutex<()>; 3],
}

#[derive(Default)]
struct CacheInner {
    /// Bumped by `invalidate()`; a build started under an older generation is not stored.
    generation: u64,
    entries: HashMap<Window, (u32, Arc<Snapshot>)>,
}

/// Outcome of a cache lookup.
enum Lookup {
    Hit(Arc<Snapshot>),
    /// Build, then `store` with this generation.
    Miss(u64),
}

impl SnapshotCache {
    pub fn get(&self, conn: &Connection, window: Window, now: i64) -> Result<Arc<Snapshot>> {
        let tip = tip_seq(conn)?;
        if let Lookup::Hit(snap) = self.lookup(window, tip) {
            return Ok(snap);
        }
        // Single flight: one build per window at a time. Whoever waited re-checks the cache, which
        // the build it waited for has usually just filled. Callers are blocking threads.
        let _building = self.building[window_index(window)]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let generation = match self.lookup(window, tip_seq(conn)?) {
            Lookup::Hit(snap) => return Ok(snap),
            Lookup::Miss(g) => g,
        };
        let snap = Arc::new(build_snapshot(conn, window, now)?);
        self.store(window, generation, snap.clone());
        Ok(snap)
    }

    fn lookup(&self, window: Window, tip: u32) -> Lookup {
        let inner = self.lock();
        match inner.entries.get(&window) {
            Some((seq, snap)) if *seq == tip => Lookup::Hit(snap.clone()),
            _ => Lookup::Miss(inner.generation),
        }
    }

    /// Stores `snap` unless the cache was invalidated since `generation` was read, or a newer
    /// snapshot of the window is already stored. Returns whether it was stored.
    fn store(&self, window: Window, generation: u64, snap: Arc<Snapshot>) -> bool {
        let mut inner = self.lock();
        if inner.generation != generation {
            return false;
        }
        let tip = snap.tip.as_ref().map_or(0, |t| t.seq);
        if matches!(inner.entries.get(&window), Some((seq, _)) if *seq > tip) {
            return false;
        }
        inner.entries.insert(window, (tip, snap));
        true
    }

    /// Forgets every cached snapshot, including builds still in flight.
    pub fn invalidate(&self) {
        let mut inner = self.lock();
        inner.generation += 1;
        inner.entries.clear();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CacheInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::db;
    use rusqlite::params;
    use std::path::{Path, PathBuf};

    pub type TxSpec<'a> = &'a [(&'a str, &'a str, u64)];
    pub type LedgerSpec<'a> = (u32, i64, &'a str, bool, TxSpec<'a>);

    /// Writes ledgers, their minute aggregates and gaps with plain SQL into a fresh schema.
    pub fn write_db(path: &Path, ledgers: &[LedgerSpec], gaps: &[u32]) {
        let conn = ingest_process::db::open(path).unwrap();
        for &(seq, close, source, agg, txs) in ledgers {
            conn.execute(
                "INSERT INTO ledgers (seq, hash, tx_root, close_time, tx_count, source, minute_agg) \
                 VALUES (?1, ?2, 'r', ?3, ?4, ?5, ?6)",
                params![seq, format!("H{seq}"), close, txs.len() as i64, source, agg as i64],
            )
            .unwrap();
            if agg {
                for &(ty, class, fee) in txs {
                    conn.execute(
                        "INSERT INTO minute_by_type (minute, tx_type, result_class, tx_count, fee_drops) \
                         VALUES (?1, ?2, ?3, 1, ?4) \
                         ON CONFLICT (minute, tx_type, result_class) DO UPDATE SET \
                         tx_count = tx_count + 1, fee_drops = fee_drops + excluded.fee_drops",
                        params![close - close % 60, ty, class, fee as i64],
                    )
                    .unwrap();
                }
            }
        }
        for g in gaps {
            conn.execute(
                "INSERT INTO gaps (seq, reason) VALUES (?1, 'test')",
                params![g],
            )
            .unwrap();
        }
    }

    pub struct TestDb {
        _dir: tempfile::TempDir,
        pub path: PathBuf,
        pub conn: Connection,
    }

    pub fn db_with(ledgers: &[LedgerSpec], gaps: &[u32]) -> TestDb {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.sqlite");
        write_db(&path, ledgers, gaps);
        let conn = db::open_ro(&path).unwrap();
        TestDb {
            _dir: dir,
            path,
            conn,
        }
    }

    fn bucket(s: &Snapshot, t: i64) -> &Bucket {
        s.series.iter().find(|b| b.t == t).expect("bucket")
    }

    #[test]
    fn place_gaps_interpolates_between_neighbours() {
        let present = [(10, 1000), (14, 1012)];
        assert_eq!(
            place_gaps(&present, &[11, 12, 13], 4.0),
            vec![(11, 1003), (12, 1006), (13, 1009)]
        );
        assert_eq!(place_gaps(&present, &[15], 4.0), vec![(15, 1016)]);
        assert_eq!(place_gaps(&present, &[8], 4.0), vec![(8, 992)]);
    }

    #[test]
    fn buckets_count_coverage() {
        let d = db_with(
            &[
                (100, 60, "light", true, &[]),
                (101, 65, "backfill", true, &[]),
                (102, 70, "unknown", false, &[]),
                (104, 130, "light", true, &[]),
            ],
            &[103],
        );
        let s = build_snapshot(&d.conn, Window::H1, 1000).unwrap();
        assert_eq!(s.series.len(), 60);
        let b = bucket(&s, 60);
        assert_eq!(
            b.ledgers,
            crate::model::SourceCounts {
                light: 1,
                backfill: 1,
                unknown: 0
            }
        );
        assert_eq!(b.not_aggregated, 1);
        assert_eq!(b.expected, 4);
        assert_eq!(bucket(&s, 120).expected, 1);
        assert_eq!(s.coverage.gaps, 1);
        assert_eq!(s.coverage.not_aggregated, 1);
        assert_eq!(s.coverage.ledgers.light, 2);
        assert_eq!(s.coverage.earliest_seq, Some(100));
        assert_eq!(s.cadence_gaps, vec![103]);
        assert_eq!(s.tip.as_ref().unwrap().seq, 104);
        assert_eq!(s.server_time, 1000);

        // The single-minute bucket follows the same rules.
        assert_eq!(&minute_bucket(&d.conn, 60).unwrap(), b);
    }

    #[test]
    fn missing_bucket_is_present_with_zero_ledgers() {
        let d = db_with(
            &[
                (1, 0, "light", true, &[("Payment", "tes", 10)]),
                (2, 120, "light", true, &[("Payment", "tes", 10)]),
            ],
            &[],
        );
        let s = build_snapshot(&d.conn, Window::H1, 200).unwrap();
        let b = bucket(&s, 60);
        assert_eq!(b.expected, 0);
        assert!(b.by_type.is_empty());
        assert_eq!(s.series.last().unwrap().t, 120);
        assert!(s.series.windows(2).all(|w| w[1].t - w[0].t == 60));
    }

    #[test]
    fn totals_include_undecoded() {
        let d = db_with(
            &[(
                1,
                600,
                "light",
                true,
                &[
                    ("Payment", "tes", 12),
                    ("Payment", "tes", 12),
                    ("UNDECODED", "other", 0),
                ],
            )],
            &[],
        );
        let s = build_snapshot(&d.conn, Window::H1, 600).unwrap();
        assert_eq!(s.totals.by_type["Payment"].tes, 2);
        assert_eq!(s.totals.by_type["UNDECODED"].other, 1);
        assert_eq!(s.totals.txs, 3);
        assert_eq!(s.totals.ledgers, 1);
        assert!((s.totals.success_rate - 2.0 / 3.0).abs() < 1e-12);
        // One fully covered minute: 24 drops in 60 s.
        assert_eq!(s.totals.fees_per_hour_drops, Some(24 * 60));
        assert_eq!(s.totals.txs_per_ledger, 3.0);
    }

    #[test]
    fn window_24h_uses_5_minute_buckets() {
        let d = db_with(
            &[
                (1, 0, "light", true, &[("Payment", "tes", 1)]),
                (2, 240, "light", true, &[("Payment", "tes", 1)]),
            ],
            &[],
        );
        let s = build_snapshot(&d.conn, Window::H24, 300).unwrap();
        assert_eq!(s.bucket_secs, 300);
        assert_eq!(s.window, "24h");
        assert_eq!(s.series.len(), 288);
        let b = bucket(&s, 0);
        assert_eq!(b.by_type["Payment"].tes, 2);
        assert_eq!(b.ledgers.light, 2);
    }

    #[test]
    fn avg_close_is_span_over_seq() {
        let ledgers: Vec<LedgerSpec> = (0..=10u32)
            .map(|i| {
                let t = if i == 10 { 39 } else { i as i64 * 4 };
                (100 + i, t, "light", true, &[] as TxSpec)
            })
            .collect();
        let d = db_with(&ledgers, &[]);
        let s = build_snapshot(&d.conn, Window::H1, 100).unwrap();
        assert_eq!(s.avg_close_s, Some(3.9));
        assert_eq!(s.cadence.len(), 11);
        assert_eq!(s.cadence.first().unwrap().seq, 100);
    }

    #[test]
    fn empty_database_has_no_series() {
        let d = db_with(&[], &[]);
        let s = build_snapshot(&d.conn, Window::H1, 100).unwrap();
        assert!(s.tip.is_none());
        assert!(s.series.is_empty());
        assert_eq!(s.avg_close_s, None);
        assert_eq!(s.coverage.earliest_seq, None);
    }

    #[test]
    fn snapshot_reads_while_writer_holds_a_transaction() {
        let d = db_with(&[(1, 0, "light", true, &[])], &[]);
        let path = d.path.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            let w = ingest_process::db::open(&path).unwrap();
            w.execute_batch(
                "BEGIN IMMEDIATE; INSERT INTO ledgers \
                 (seq, hash, tx_root, close_time, tx_count, source, minute_agg) \
                 VALUES (2, 'h', 'r', 4, 0, 'light', 1);",
            )
            .unwrap();
            tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(200));
            w.execute_batch("COMMIT").unwrap();
        });
        rx.recv().unwrap();
        let started = std::time::Instant::now();
        let s = build_snapshot(&d.conn, Window::H1, 10).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_millis(150));
        assert_eq!(s.tip.unwrap().seq, 1);
        writer.join().unwrap();
    }

    #[test]
    fn invalidate_during_a_build_discards_it() {
        let d = db_with(&[(1, 0, "light", true, &[])], &[]);
        let cache = SnapshotCache::default();
        // The steps of `get`, in order, with `invalidate()` landing mid-build.
        let Lookup::Miss(generation) = cache.lookup(Window::H1, 1) else {
            panic!("empty cache hit")
        };
        let stale = Arc::new(build_snapshot(&d.conn, Window::H1, 10).unwrap());
        cache.invalidate();
        assert!(!cache.store(Window::H1, generation, stale.clone()));
        let next = cache.get(&d.conn, Window::H1, 11).unwrap();
        assert!(!Arc::ptr_eq(&stale, &next));
        assert!(Arc::ptr_eq(
            &next,
            &cache.get(&d.conn, Window::H1, 12).unwrap()
        ));
    }

    #[test]
    fn older_build_does_not_replace_newer() {
        let d = db_with(
            &[(1, 0, "light", true, &[]), (2, 4, "light", true, &[])],
            &[],
        );
        let cache = SnapshotCache::default();
        let newer = cache.get(&d.conn, Window::H1, 10).unwrap();
        let mut old = (*newer).clone();
        old.tip.as_mut().unwrap().seq = 1;
        assert!(!cache.store(Window::H1, 0, Arc::new(old)));
        assert!(Arc::ptr_eq(
            &newer,
            &cache.get(&d.conn, Window::H1, 11).unwrap()
        ));
    }

    #[test]
    fn stamped_snapshot_matches_snapshot_except_time() {
        let d = db_with(&[(1, 0, "light", true, &[("Payment", "tes", 1)])], &[]);
        let s = build_snapshot(&d.conn, Window::H1, 10).unwrap();
        let plain = serde_json::to_value(&s).unwrap();
        assert_eq!(serde_json::to_value(s.at(10)).unwrap(), plain);
        let mut later = serde_json::to_value(s.at(99)).unwrap();
        assert_eq!(later["server_time"], 99);
        later["server_time"] = plain["server_time"].clone();
        assert_eq!(later, plain);
    }

    #[test]
    fn backfill_servers_overlap_window() {
        let d = db_with(
            &[
                (10, 60, "backfill", true, &[]),
                (11, 64, "light", true, &[]),
            ],
            &[],
        );
        let w = ingest_process::db::open(&d.path).unwrap();
        w.execute_batch(
            "INSERT INTO backfill_runs (lo, hi, source_url, filled_at) VALUES \
             (5, 10, 'wss://a', 0), (1, 3, 'wss://old', 0), (9, 10, NULL, 0);",
        )
        .unwrap();
        let s = build_snapshot(&d.conn, Window::H1, 100).unwrap();
        assert_eq!(
            s.coverage.backfill_servers,
            vec![None, Some("wss://a".to_string())]
        );
    }

    #[test]
    fn fees_per_hour_divide_by_covered_time() {
        // Minute 600: 1 of 1 ledgers. Minute 660: 2 of 3 (gap 3 is placed at 666). The rest of
        // the hour is missing and must not count as zero-fee time.
        const FEE: TxSpec = &[("Payment", "tes", 12)];
        let fee = FEE;
        let d = db_with(
            &[
                (1, 600, "light", true, fee),
                (2, 662, "light", true, fee),
                (4, 670, "light", true, fee),
            ],
            &[3],
        );
        let s = build_snapshot(&d.conn, Window::H1, 700).unwrap();
        assert_eq!(bucket(&s, 660).expected, 3);
        // covered = 60 + 60 * 2 / 3 = 100 s; 36 drops * 3600 / 100
        assert_eq!(s.totals.fees_per_hour_drops, Some(1296));
    }

    #[test]
    fn fees_per_hour_matches_the_web_fixture() {
        // The JSON contract fixture the web client is tested against.
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("web/src/__fixtures__/snapshot-1h.json");
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let n = |v: &serde_json::Value| v.as_u64().unwrap();
        let buckets: Vec<(u32, u32)> = v["series"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| {
                let l = &b["ledgers"];
                let present = n(&l["light"]) + n(&l["backfill"]) + n(&l["unknown"]);
                (present as u32, n(&b["expected"]) as u32)
            })
            .collect();
        let fees: u64 = v["totals"]["by_type"]
            .as_object()
            .unwrap()
            .values()
            .map(|c| n(&c["fee_drops"]))
            .sum();
        let width = v["bucket_secs"].as_i64().unwrap();
        assert_eq!(
            fees_per_hour(fees, buckets.into_iter(), width),
            v["totals"]["fees_per_hour_drops"].as_u64()
        );
    }

    #[test]
    fn fees_per_hour_is_null_without_covered_time() {
        let d = db_with(&[(1, 600, "light", false, &[])], &[]);
        let s = build_snapshot(&d.conn, Window::H1, 700).unwrap();
        assert_eq!(s.totals.fees_per_hour_drops, None);
        assert!(serde_json::to_value(&s).unwrap()["totals"]["fees_per_hour_drops"].is_null());
    }

    #[test]
    fn concurrent_misses_build_once() {
        const PAY: TxSpec = &[("Payment", "tes", 1)];
        let ledgers: Vec<LedgerSpec> = (0..2000u32)
            .map(|i| (1000 + i, i64::from(i) * 4, "light", true, PAY))
            .collect();
        let d = db_with(&ledgers, &[]);
        let cache = SnapshotCache::default();
        let barrier = std::sync::Barrier::new(8);
        let snaps: Vec<Arc<Snapshot>> = std::thread::scope(|sc| {
            let hs: Vec<_> = (0..8)
                .map(|_| {
                    sc.spawn(|| {
                        let conn = db::open_ro(&d.path).unwrap();
                        barrier.wait();
                        cache.get(&conn, Window::H24, 10).unwrap()
                    })
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert!(
            snaps.iter().all(|s| Arc::ptr_eq(s, &snaps[0])),
            "every concurrent miss shares one build"
        );
    }

    thread_local! {
        static MID_BUILD_WRITE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    }

    /// Trace hook: the first time the snapshot asks for `MIN(seq)`, a writer inserts an older
    /// ledger. A snapshot inside one read transaction must not see it.
    fn write_mid_build(sql: &str) {
        if !sql.contains("MIN(seq)") {
            return;
        }
        if let Some(path) = MID_BUILD_WRITE.with(|w| w.borrow_mut().take()) {
            let w = ingest_process::db::open(&path).unwrap();
            w.execute(
                "INSERT INTO ledgers (seq, hash, tx_root, close_time, tx_count, source, minute_agg) \
                 VALUES (5, 'h', 'r', 0, 0, 'light', 1)",
                [],
            )
            .unwrap();
        }
    }

    #[test]
    fn snapshot_reads_one_database_state() {
        let mut d = db_with(
            &[(10, 60, "light", true, &[]), (11, 64, "light", true, &[])],
            &[],
        );
        MID_BUILD_WRITE.with(|w| *w.borrow_mut() = Some(d.path.clone()));
        d.conn.trace(Some(write_mid_build));
        let s = build_snapshot(&d.conn, Window::H1, 100).unwrap();
        d.conn.trace(None);
        assert!(MID_BUILD_WRITE.with(|w| w.borrow().is_none()), "hook ran");
        // The cadence (read first) has no seq 5, so earliest_seq must not either.
        assert_eq!(s.cadence.first().unwrap().seq, 10);
        assert_eq!(s.coverage.earliest_seq, Some(10));
        assert!(d.conn.is_autocommit(), "transaction ended");
    }
}
