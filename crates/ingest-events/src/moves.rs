//! Reads how transactions changed the balances of AMM pools that hold XRP and one trust line token.

use ingest_process::decode::DecodedTx;
use ingest_route::tx_index;
use ingest_value::extract::{amm_accounts, drops, entry_type, nodes, units};
use ingest_value::TokenKey;
use serde_json::Value;

/// What one transaction did to one pool. A side it did not change is `None`.
#[derive(Debug, Clone, PartialEq)]
pub struct Move {
    pub tx_index: u32,
    pub hash: String,
    pub tx_type: String,
    pub account: String,
    pub amm: String,
    /// Drops before and after.
    pub xrp: Option<(f64, f64)>,
    /// Token units before and after.
    pub token: Option<(TokenKey, f64, f64)>,
    /// The pool's account was deleted: it is empty, and no pool will have this account again.
    pub deleted: bool,
}

/// The pool changes in one ledger's decoded transactions, in order. Each transaction must carry
/// its id as `tx_json.hash`. A pool that a transaction changed two tokens of is left out: it has no
/// XRP side. MPT pools are too.
pub fn moves_of(txs: &[DecodedTx]) -> Vec<Move> {
    let amms = amm_accounts(txs);
    let mut ordered: Vec<(u32, &DecodedTx)> = txs.iter().map(|d| (tx_index(d), d)).collect();
    ordered.sort_by_key(|(i, _)| *i);
    let mut out = Vec::new();
    for (index, d) in ordered {
        if !d.result.starts_with("tes") {
            continue;
        }
        for amm in &amms {
            let mut tokens = token_changes(d, amm);
            let xrp = xrp_change(d, amm);
            if holds_mpt(d, amm) || tokens.len() > 1 || (tokens.is_empty() && xrp.is_none()) {
                continue;
            }
            out.push(Move {
                tx_index: index,
                hash: str_of(&d.tx_json, "hash").to_owned(),
                tx_type: d.tx_type.clone(),
                account: d.account.clone().unwrap_or_default(),
                amm: amm.clone(),
                xrp,
                token: tokens.pop(),
                deleted: is_deleted(d, amm),
            });
        }
    }
    out
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Whether the transaction shows that one side of the pool is an MPT.
fn holds_mpt(d: &DecodedTx, amm: &str) -> bool {
    nodes(d).any(|(_, node)| {
        let Some(fields) = node.get("FinalFields").or_else(|| node.get("NewFields")) else {
            return false;
        };
        str_of(fields, "Account") == amm
            && match entry_type(node) {
                "MPToken" => true,
                "AMM" => ["Asset", "Asset2"].iter().any(|side| {
                    (fields.get(side)).is_some_and(|a| a.get("mpt_issuance_id").is_some())
                }),
                _ => false,
            }
    })
}

/// A changed entry's final fields, and its balance before and after. `None` when the balance did
/// not change.
fn balance<'a>(kind: &str, node: &'a Value) -> Option<(&'a Value, Option<&'a Value>, &'a Value)> {
    let fields = node.get("FinalFields").or_else(|| node.get("NewFields"))?;
    let before = node.get("PreviousFields").and_then(|p| p.get("Balance"));
    if before.is_none() && kind != "CreatedNode" {
        return None;
    }
    Some((fields, before, fields.get("Balance")?))
}

fn xrp_change(d: &DecodedTx, amm: &str) -> Option<(f64, f64)> {
    nodes(d).find_map(|(kind, node)| {
        if entry_type(node) != "AccountRoot" {
            return None;
        }
        let (fields, before, after) = balance(kind, node)?;
        (str_of(fields, "Account") == amm)
            .then(|| (before.map_or(0, drops) as f64, drops(after) as f64))
    })
}

fn is_deleted(d: &DecodedTx, amm: &str) -> bool {
    nodes(d).any(|(kind, node)| {
        kind == "DeletedNode"
            && entry_type(node) == "AccountRoot"
            && (node.get("FinalFields")).is_some_and(|f| str_of(f, "Account") == amm)
    })
}

/// The tokens `amm` holds that changed. Its own LP tokens are a debt to it, so not among them.
fn token_changes(d: &DecodedTx, amm: &str) -> Vec<(TokenKey, f64, f64)> {
    let mut out = Vec::new();
    for (kind, node) in nodes(d) {
        if entry_type(node) != "RippleState" {
            continue;
        }
        let Some((fields, before, after)) = balance(kind, node) else {
            continue;
        };
        let limit = |key| fields.get(key).map_or("", |l| str_of(l, "issuer"));
        let (low, high) = (limit("LowLimit"), limit("HighLimit"));
        // Balances are from the low account's view.
        let (issuer, sign) = if low == amm {
            (high, 1.0)
        } else if high == amm {
            (low, -1.0)
        } else {
            continue;
        };
        let (was, is) = (sign * before.map_or(0.0, units), sign * units(after));
        if was > 0.0 || is > 0.0 {
            let token = TokenKey::new(str_of(after, "currency"), issuer);
            out.push((token, was.max(0.0), is.max(0.0)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const POOL: &str = "rPoolPPPPPPPPPPPPPPPPPPPPPPPPPPPPP";
    const ALICE: &str = "rAliceAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const ISSUER: &str = "rIssuerIIIIIIIIIIIIIIIIIIIIIIIIIII";
    const OTHER: &str = "rOtherOOOOOOOOOOOOOOOOOOOOOOOOOOOO";

    fn tx(index: u32, tx_type: &str, result: &str, nodes: Vec<Value>) -> DecodedTx {
        DecodedTx {
            tx_type: tx_type.into(),
            account: Some(ALICE.into()),
            result: result.into(),
            fee_drops: Some(12),
            tx_json: json!({"hash": format!("H{index}")}),
            meta_json: json!({"TransactionIndex": index, "AffectedNodes": nodes}),
        }
    }

    fn root(kind: &str, account: &str, before: Option<&str>, after: &str) -> Value {
        let fields = json!({"Account": account, "Balance": after, "AMMID": "AB"});
        let mut node = json!({"LedgerEntryType": "AccountRoot"});
        node[if kind == "CreatedNode" {
            "NewFields"
        } else {
            "FinalFields"
        }] = fields;
        if let Some(b) = before {
            node["PreviousFields"] = json!({"Balance": b});
        }
        json!({ kind: node })
    }

    /// A trust line from `holder`'s view; the holder is the high account.
    fn line(holder: &str, issuer: &str, currency: &str, before: f64, after: f64) -> Value {
        json!({"ModifiedNode": {
            "LedgerEntryType": "RippleState",
            "FinalFields": {
                "Balance": {"currency": currency, "issuer": "rrr", "value": (-after).to_string()},
                "LowLimit": {"currency": currency, "issuer": issuer, "value": "0"},
                "HighLimit": {"currency": currency, "issuer": holder, "value": "0"}},
            "PreviousFields": {
                "Balance": {"currency": currency, "issuer": "rrr", "value": (-before).to_string()}}}})
    }

    #[test]
    fn reads_both_sides_of_a_pool_in_transaction_order() {
        let swap = |i, before, after| {
            vec![
                root("ModifiedNode", POOL, Some(before), after),
                line(
                    POOL,
                    ISSUER,
                    "FOO",
                    50.0 - f64::from(i),
                    49.0 - f64::from(i),
                ),
            ]
        };
        let m = moves_of(&[
            tx(7, "Payment", "tesSUCCESS", swap(1, "2000", "3000")),
            tx(3, "OfferCreate", "tesSUCCESS", swap(0, "1000", "2000")),
        ]);
        assert_eq!(m.len(), 2);
        assert_eq!(
            m[0],
            Move {
                tx_index: 3,
                hash: "H3".into(),
                tx_type: "OfferCreate".into(),
                account: ALICE.into(),
                amm: POOL.into(),
                xrp: Some((1000.0, 2000.0)),
                token: Some((TokenKey::new("FOO", ISSUER), 50.0, 49.0)),
                deleted: false,
            }
        );
        assert_eq!((m[1].tx_index, m[1].xrp), (7, Some((2000.0, 3000.0))));
    }

    #[test]
    fn a_new_pool_starts_from_nothing_and_a_deleted_one_ends_there() {
        let m = moves_of(&[
            tx(
                0,
                "AMMCreate",
                "tesSUCCESS",
                vec![root("CreatedNode", POOL, None, "500")],
            ),
            tx(
                1,
                "AMMWithdraw",
                "tesSUCCESS",
                vec![root("DeletedNode", POOL, Some("500"), "0")],
            ),
        ]);
        assert_eq!(m[0].xrp, Some((0.0, 500.0)));
        assert_eq!(m[1].xrp, Some((500.0, 0.0)));
        assert_eq!((m[0].deleted, m[1].deleted), (false, true));
    }

    #[test]
    fn skips_mpt_pools() {
        let mpt = json!({"ModifiedNode": {
            "LedgerEntryType": "MPToken",
            "FinalFields": {"Account": POOL, "MPTAmount": "90", "MPTokenIssuanceID": "00AB"},
            "PreviousFields": {"MPTAmount": "100"}}});
        let entry = json!({"ModifiedNode": {
            "LedgerEntryType": "AMM",
            "FinalFields": {
                "Account": POOL,
                "Asset": {"currency": "XRP"}, "Asset2": {"mpt_issuance_id": "00AB"}}}});
        let xrp = || root("ModifiedNode", POOL, Some("1000"), "2000");
        let m = moves_of(&[
            tx(0, "Payment", "tesSUCCESS", vec![xrp(), mpt]),
            // Only XRP moves, but the pool's entry names the other side.
            tx(1, "AMMWithdraw", "tesSUCCESS", vec![entry, xrp()]),
        ]);
        assert!(m.is_empty(), "{m:?}");
    }

    #[test]
    fn skips_failures_other_accounts_and_pools_of_two_tokens() {
        let touched = || vec![root("ModifiedNode", POOL, None, "0")];
        let mut two = touched();
        two.push(line(POOL, ISSUER, "FOO", 5.0, 4.0));
        two.push(line(POOL, OTHER, "BAR", 5.0, 6.0));
        let paid = vec![json!({"ModifiedNode": {
            "LedgerEntryType": "AccountRoot",
            "FinalFields": {"Account": ALICE, "Balance": "5"},
            "PreviousFields": {"Balance": "10"}}})];
        let failed = vec![root("ModifiedNode", POOL, Some("1"), "2")];
        let m = moves_of(&[
            tx(0, "Payment", "tesSUCCESS", two),
            tx(1, "Payment", "tesSUCCESS", paid),
            tx(2, "Payment", "tecPATH_DRY", failed),
            tx(3, "AMMVote", "tesSUCCESS", touched()),
        ]);
        assert!(m.is_empty(), "{m:?}");
    }
}
