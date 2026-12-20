//! Value analysis: what each logged ledger moved, as payments delivered to other accounts
//! (Paid) and exchange and AMM fills (Traded), plus XRP/RLUSD price samples and x402 payments.
//! Stored in `value.sqlite`.

pub mod db;
pub mod extract;
mod run;

pub use extract::{
    extract, token_label, value_of, Extracted, LedgerValue, PaidToken, PairFills, PriceSample,
    TokenKey, TokenSample, X402Payment,
};
pub use ingest_process::DRAIN_LIMIT;
pub use run::{run, Args, RunOutcome};

/// Version of the `value.sqlite` schema, stored in `settings` under `schema_version`.
pub const SCHEMA_VERSION: i64 = 2;
