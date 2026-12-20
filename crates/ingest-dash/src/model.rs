//! JSON shapes served by the dashboard.

use serde::Serialize;
use std::collections::BTreeMap;

/// The time span a snapshot covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub enum Window {
    #[serde(rename = "1h")]
    H1,
    #[serde(rename = "6h")]
    H6,
    #[serde(rename = "24h")]
    H24,
}

impl Window {
    pub fn parse(s: &str) -> Option<Window> {
        match s {
            "1h" => Some(Window::H1),
            "6h" => Some(Window::H6),
            "24h" => Some(Window::H24),
            _ => None,
        }
    }

    pub fn secs(self) -> i64 {
        match self {
            Window::H1 => 3600,
            Window::H6 => 21_600,
            Window::H24 => 86_400,
        }
    }

    pub fn bucket_secs(self) -> i64 {
        match self {
            Window::H1 | Window::H6 => 60,
            Window::H24 => 300,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Window::H1 => "1h",
            Window::H6 => "6h",
            Window::H24 => "24h",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct LedgerRow {
    pub seq: u32,
    pub hash: String,
    /// Unix seconds.
    pub close_time: i64,
    pub tx_count: u32,
    pub source: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct TypeCounts {
    pub tes: u64,
    pub tec: u64,
    pub other: u64,
    pub fee_drops: u64,
}

impl TypeCounts {
    pub fn txs(&self) -> u64 {
        self.tes + self.tec + self.other
    }

    pub fn add(&mut self, o: &TypeCounts) {
        self.tes += o.tes;
        self.tec += o.tec;
        self.other += o.other;
        self.fee_drops += o.fee_drops;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct SourceCounts {
    pub light: u32,
    pub backfill: u32,
    /// Anything that is not `light` or `backfill`, including `unknown`.
    pub unknown: u32,
}

impl SourceCounts {
    pub fn count(&mut self, source: &str) {
        match source {
            "light" => self.light += 1,
            "backfill" => self.backfill += 1,
            _ => self.unknown += 1,
        }
    }

    pub fn total(&self) -> u32 {
        self.light + self.backfill + self.unknown
    }

    pub fn add(&mut self, o: &SourceCounts) {
        self.light += o.light;
        self.backfill += o.backfill;
        self.unknown += o.unknown;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct Bucket {
    /// Unix seconds at the start of the bucket.
    pub t: i64,
    pub by_type: BTreeMap<String, TypeCounts>,
    /// Ledgers whose transactions are in `by_type` (`minute_agg = 1`).
    pub ledgers: SourceCounts,
    /// Ledgers present but not in the minute aggregates.
    pub not_aggregated: u32,
    /// Present + not aggregated + gaps placed in this bucket.
    pub expected: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct Totals {
    pub by_type: BTreeMap<String, TypeCounts>,
    pub txs: u64,
    pub ledgers: u32,
    pub txs_per_ledger: f64,
    /// tes / txs, 0 when there are no transactions.
    pub success_rate: f64,
    /// Fees over the seconds the aggregated ledgers cover (a bucket with n of m ledgers covers
    /// n/m of it), per hour. `None` when nothing is covered: missing time is never zero fees.
    pub fees_per_hour_drops: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct Coverage {
    pub ledgers: SourceCounts,
    pub gaps: u32,
    pub not_aggregated: u32,
    pub earliest_seq: Option<u32>,
    pub backfill_servers: Vec<Option<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct Snapshot {
    pub server_time: i64,
    pub window: &'static str,
    pub bucket_secs: u32,
    pub tip: Option<LedgerRow>,
    /// The last 256 ledgers, ascending.
    pub cadence: Vec<LedgerRow>,
    pub cadence_gaps: Vec<u32>,
    pub avg_close_s: Option<f64>,
    /// Every bucket in the window, ascending. Buckets without ledgers are present with
    /// `expected: 0` so the client draws them as gaps, never as zero.
    pub series: Vec<Bucket>,
    pub totals: Totals,
    pub coverage: Coverage,
}

/// A snapshot serialized with the time of the response instead of the time it was built, so a
/// cached snapshot is never served with a stale `server_time`. Borrows every field.
#[derive(Serialize)]
pub struct SnapshotAt<'a> {
    server_time: i64,
    window: &'a str,
    bucket_secs: u32,
    tip: &'a Option<LedgerRow>,
    cadence: &'a [LedgerRow],
    cadence_gaps: &'a [u32],
    avg_close_s: Option<f64>,
    series: &'a [Bucket],
    totals: &'a Totals,
    coverage: &'a Coverage,
}

impl Snapshot {
    pub fn at(&self, now: i64) -> SnapshotAt<'_> {
        // Destructure so a new field is a compile error here rather than a silent omission.
        let Snapshot {
            server_time: _,
            window,
            bucket_secs,
            tip,
            cadence,
            cadence_gaps,
            avg_close_s,
            series,
            totals,
            coverage,
        } = self;
        SnapshotAt {
            server_time: now,
            window,
            bucket_secs: *bucket_secs,
            tip,
            cadence,
            cadence_gaps,
            avg_close_s: *avg_close_s,
            series,
            totals,
            coverage,
        }
    }
}
