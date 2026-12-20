//! Unusual events in the log: large withdrawals from AMM pools, sharp price drops in them, and
//! failure bursts by accounts not seen in one before. Stored in `events.sqlite`.
//!
//! The rules were chosen by replaying four days of Mainnet. They say what happened, not what will.

pub mod db;
pub mod detect;
pub mod follow;
pub mod moves;
mod run;

pub use ingest_process::DRAIN_LIMIT;
pub use run::{run, Args, RunOutcome};

/// Version of the `events.sqlite` schema, stored in `settings` under `schema_version`.
pub const SCHEMA_VERSION: i64 = 2;
