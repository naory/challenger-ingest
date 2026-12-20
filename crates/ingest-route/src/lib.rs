//! Route analysis: how each currency-converting payment (a swap) in the log was executed:
//! its outcome, the order book offers and AMM pools it used, and whether it sold tokens the
//! sender did not yet hold when the ledger began. Stored in `route.sqlite`.

pub mod db;
pub mod extract;
mod run;

pub use extract::{decode_ledger, extract, swaps_of, tx_index, Extracted, Swap};
pub use ingest_process::DRAIN_LIMIT;
pub use run::{run, Args, RunOutcome};

/// Version of the `route.sqlite` schema, stored in `settings` under `schema_version`.
pub const SCHEMA_VERSION: i64 = 3;

/// A burst is many accounts failing the same conversion together. Failures this many ledgers apart
/// or closer belong to the same one.
pub const BURST_GAP_LEDGERS: i64 = 5;
/// Fewest failures in a burst.
pub const BURST_MIN_FAILURES: usize = 20;
/// Fewest distinct accounts in a burst.
pub const BURST_MIN_ACCOUNTS: usize = 10;
