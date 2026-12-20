//! Batch (XLS-56) analysis: reads logged ledgers and extracts one row per Batch transaction,
//! and stores them in `batch.sqlite`.

pub mod db;
pub mod extract;
mod run;

pub use extract::{display_asset, extract, BatchRow, InnerTx, LedgerBatches, Mode, Outcome};
pub use ingest_process::DRAIN_LIMIT;
pub use run::{run, Args, RunOutcome};

/// Version of the `batch.sqlite` schema, stored in `settings` under `schema_version`.
pub const SCHEMA_VERSION: i64 = 1;
