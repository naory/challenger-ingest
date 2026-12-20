//! Client for a full-history rippled JSON-RPC server.

use std::time::Duration;

use ingest_log::Stop;
use log::warn;
use serde_json::{json, Value};

use crate::verify::SourceLedger;

/// The error a source returns when a stop was requested.
pub const STOPPED: &str = "stopped";

/// Somewhere to get historical ledgers from. A trait so the backfill loop can be tested.
pub trait Source {
    /// Ledger `seq`: header only, or header and transactions.
    fn ledger(&mut self, seq: u32, with_txs: bool) -> Result<SourceLedger, String>;
}

/// A rippled server over HTTPS JSON-RPC, e.g. `https://s2.ripple.com:51234`.
pub struct HttpSource {
    url: String,
    agent: ureq::Agent,
    /// Pause before every request, to stay well inside public rate limits.
    delay: Duration,
    /// Interrupts the delay and the retry backoff.
    stop: Stop,
}

impl HttpSource {
    pub fn new(url: impl Into<String>, delay: Duration, stop: Stop) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build();
        Self {
            url: url.into(),
            agent,
            delay,
            stop,
        }
    }

    fn call(&self, params: Value) -> Result<Value, String> {
        let mut backoff = Duration::from_secs(2);
        for attempt in 1..=6 {
            if !self.stop.sleep(self.delay) {
                return Err(STOPPED.into());
            }
            let reply = self
                .agent
                .post(&self.url)
                .send_json(json!({ "method": "ledger", "params": [params] }));
            let retry = match reply {
                Ok(r) => {
                    let body: Value = r.into_json().map_err(|e| format!("bad reply: {e}"))?;
                    let result = body.get("result").cloned().unwrap_or(Value::Null);
                    match result.get("status").and_then(Value::as_str) {
                        Some("success") => return Ok(result),
                        _ => {
                            let code = result.get("error").and_then(Value::as_str).unwrap_or("");
                            // Rate limiting and overload are worth waiting out; anything else
                            // (lgrNotFound: no history this far back) is final.
                            if !matches!(code, "slowDown" | "tooBusy" | "noNetwork") {
                                return Err(format!(
                                    "{code}: {}",
                                    result
                                        .get("error_message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                ));
                            }
                            code.to_owned()
                        }
                    }
                }
                Err(ureq::Error::Status(code, _)) if code == 429 || code >= 500 => {
                    format!("HTTP {code}")
                }
                Err(e) => e.to_string(),
            };
            warn!(
                "{}: {retry} (attempt {attempt}); retrying in {backoff:?}",
                self.url
            );
            if !self.stop.sleep(backoff) {
                return Err(STOPPED.into());
            }
            backoff = (backoff * 2).min(Duration::from_secs(60));
        }
        Err(format!("{} kept failing", self.url))
    }
}

impl Source for HttpSource {
    fn ledger(&mut self, seq: u32, with_txs: bool) -> Result<SourceLedger, String> {
        let result = self.call(json!({
            "ledger_index": seq,
            "binary": true,
            "transactions": with_txs,
            "expand": with_txs,
        }))?;
        parse_ledger(&result, with_txs)
    }
}

/// Extracts the header and transactions from a binary `ledger` result.
pub fn parse_ledger(result: &Value, with_txs: bool) -> Result<SourceLedger, String> {
    let ledger = result.get("ledger").ok_or("reply has no ledger")?;
    let ledger_data = ledger
        .get("ledger_data")
        .and_then(Value::as_str)
        .ok_or("reply has no ledger_data")?
        .to_owned();
    let mut txs = Vec::new();
    if with_txs {
        let list = ledger
            .get("transactions")
            .and_then(Value::as_array)
            .ok_or("reply has no transactions")?;
        for t in list {
            let field = |k: &str| {
                t.get(k)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| format!("transaction without {k}"))
            };
            txs.push((field("tx_blob")?, field("meta")?));
        }
    }
    Ok(SourceLedger { ledger_data, txs })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_interrupts_the_request_delay() {
        let stop = Stop::new();
        stop.request();
        let mut s = HttpSource::new("http://127.0.0.1:1", Duration::from_secs(30), stop);
        let t = std::time::Instant::now();
        assert_eq!(s.ledger(1, false).unwrap_err(), STOPPED);
        assert!(t.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn parses_a_binary_ledger_reply() {
        let result = json!({
            "status": "success",
            "ledger": {
                "closed": true,
                "ledger_data": "AB",
                "transactions": [{ "tx_blob": "12", "meta": "20" }]
            }
        });
        let l = parse_ledger(&result, true).unwrap();
        assert_eq!(l.ledger_data, "AB");
        assert_eq!(l.txs, vec![("12".to_owned(), "20".to_owned())]);
        assert!(parse_ledger(&result, false).unwrap().txs.is_empty());
        assert!(parse_ledger(&json!({ "ledger": {} }), false).is_err());
    }
}
