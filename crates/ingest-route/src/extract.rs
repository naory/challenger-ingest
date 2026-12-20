//! Finds the swaps in one logged ledger and reads how each was executed from its metadata.

use std::collections::HashMap;

use ingest_log::LedgerRecord;
use ingest_process::decode::{decode, DecodedTx};
use ingest_value::extract::{
    amm_accounts, amm_fills, drops, entry_type, nodes, offer_fills, token_of, units, Fill,
};
use ingest_value::TokenKey;
use serde_json::Value;

const TF_PARTIAL_PAYMENT: u64 = 0x0002_0000;
/// Balances and amounts are compared as `f64`; a smaller relative difference is rounding.
const ROUNDING: f64 = 1e-9;

/// How a swap that traded with both pools and offers combined them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combined {
    /// One pair, filled by both.
    Split,
    /// Pools and offers traded different pairs, so some of it took several steps.
    MultiStep,
    /// Several pairs, at least one of them filled by both.
    SplitMultiStep,
}

impl Combined {
    /// As stored in `route.sqlite`.
    pub fn as_str(self) -> &'static str {
        match self {
            Combined::Split => "split",
            Combined::MultiStep => "multi_step",
            Combined::SplitMultiStep => "split_multi_step",
        }
    }
}

/// One `Payment` that converts one token to another.
#[derive(Debug, Clone, PartialEq)]
pub struct Swap {
    pub tx_index: u32,
    pub hash: String,
    pub account: String,
    /// The destination is the sender: a trade, not a payment to someone else.
    pub to_self: bool,
    /// When the transaction allowed any issuer, the one used, or an empty issuer if it failed.
    pub from: TokenKey,
    pub to: TokenKey,
    pub result: String,
    /// `tfPartialPayment` is set.
    pub partial: bool,
    /// Alternative paths listed in the transaction, not counting the default path.
    pub paths: u32,
    /// Other accounts' offers filled, and AMM pools traded with. Both are 0 when an issuer
    /// converted its own tokens or the sender filled its own offer.
    pub offers: u32,
    pub pools: u32,
    /// How pools and offers were combined; `None` unless both were used
    /// and every pair is known.
    pub combined: Option<Combined>,
    /// The fee paid. An inner transaction of a Batch pays none: the Batch does.
    pub fee_drops: u64,
    /// What the sender gave up: drops for XRP, token units otherwise. `None` when the swap
    /// failed, or when no balance shows it: an MPT, or an issuer filling its own offer.
    pub sent: Option<f64>,
    /// What arrived, in the same units. `None` when the swap failed.
    pub delivered: Option<f64>,
    /// Sold more of a trust line token than the sender had left of what it held when the ledger
    /// began, so some of it arrived earlier in the same ledger.
    pub flip: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Extracted {
    pub swaps: Vec<Swap>,
    /// `(tx_index, hash, error)` for transactions that could not be decoded.
    pub decode_errors: Vec<(u32, String, String)>,
}

/// Decodes every transaction in the ledger and finds its swaps.
pub fn extract(ledger: &LedgerRecord) -> Extracted {
    let (txs, decode_errors) = decode_ledger(ledger);
    Extracted {
        swaps: swaps_of(&txs),
        decode_errors,
    }
}

/// Decodes every transaction in the ledger, each with its id as `tx_json.hash`. Also returns
/// `(tx_index, hash, error)` for those that could not be decoded.
pub fn decode_ledger(ledger: &LedgerRecord) -> (Vec<DecodedTx>, Vec<(u32, String, String)>) {
    let mut errors = Vec::new();
    let mut decoded = Vec::with_capacity(ledger.txs.len());
    for tx in &ledger.txs {
        match decode(tx) {
            Ok(mut d) => {
                if let Value::Object(o) = &mut d.tx_json {
                    o.insert("hash".into(), Value::String(tx.hash.to_ascii_uppercase()));
                }
                decoded.push(d);
            }
            Err(e) => errors.push((tx.index, tx.hash.clone(), e)),
        }
    }
    (decoded, errors)
}

/// Finds the swaps in one ledger's decoded transactions, given in any order. Each must carry its
/// id as `tx_json.hash`.
pub fn swaps_of(txs: &[DecodedTx]) -> Vec<Swap> {
    let pools = amm_accounts(txs);
    let mut ordered: Vec<(u32, &DecodedTx)> = txs.iter().map(|d| (tx_index(d), d)).collect();
    ordered.sort_by_key(|(i, _)| *i);
    let mut opening = OpeningBalances::default();
    let mut swaps = Vec::new();
    for (index, d) in ordered {
        opening.see(d);
        swaps.extend(swap_of(index, d, &pools, &opening));
        opening.spend(d);
    }
    swaps
}

/// Its position in the ledger.
pub fn tx_index(d: &DecodedTx) -> u32 {
    d.meta_json
        .get("TransactionIndex")
        .and_then(Value::as_u64)
        .and_then(|i| u32::try_from(i).ok())
        .unwrap_or_default()
}

/// What each trust line still has of its balance from when the ledger began, by holder and
/// token. What leaves a line is taken from that balance first.
#[derive(Default)]
struct OpeningBalances(HashMap<(String, TokenKey), Opening>);

struct Opening {
    held: f64,
    left: f64,
}

impl OpeningBalances {
    /// Records the lines `d` is the first to touch. Call before reading `d`'s swap.
    fn see(&mut self, d: &DecodedTx) {
        for line in lines(d) {
            for (holder, peer, sign) in line.sides() {
                let held = (sign * line.before).max(0.0);
                self.0
                    .entry((holder.to_owned(), TokenKey::new(&line.currency, peer)))
                    .or_insert(Opening { held, left: held });
            }
        }
    }

    /// Takes off what left each line in `d`. Call after reading `d`'s swap.
    fn spend(&mut self, d: &DecodedTx) {
        for line in lines(d) {
            for (holder, peer, sign) in line.sides() {
                let out = (sign * line.before).max(0.0) - (sign * line.after).max(0.0);
                let key = (holder.to_owned(), TokenKey::new(&line.currency, peer));
                if let Some(o) = self.0.get_mut(&key).filter(|_| out > 0.0) {
                    o.left = (o.left - out).max(0.0);
                }
            }
        }
    }

    /// Whether `sent` is more than `holder` has left of its opening balance.
    fn exceeded_by(&self, holder: &str, token: &TokenKey, sent: f64) -> bool {
        self.0
            .get(&(holder.to_owned(), token.clone()))
            .is_some_and(|o| sent - o.left > ROUNDING * sent.max(o.held))
    }
}

/// One trust line a transaction touched. Balances are from the low account's view.
struct Line {
    currency: String,
    low: String,
    high: String,
    before: f64,
    after: f64,
}

impl Line {
    /// `(holder, peer, sign)` for each end; `sign` turns a balance to the holder's view.
    fn sides(&self) -> [(&str, &str, f64); 2] {
        [(&self.low, &self.high, 1.0), (&self.high, &self.low, -1.0)]
    }
}

fn lines(d: &DecodedTx) -> impl Iterator<Item = Line> + '_ {
    nodes(d).filter_map(|(kind, node)| {
        if entry_type(node) != "RippleState" {
            return None;
        }
        let fields = node.get("FinalFields").or_else(|| node.get("NewFields"))?;
        let balance = fields.get("Balance")?;
        let after = units(balance);
        let before = match node.get("PreviousFields").and_then(|p| p.get("Balance")) {
            Some(b) => units(b),
            None if kind == "CreatedNode" => 0.0,
            None => after,
        };
        Some(Line {
            currency: text(balance, "currency"),
            low: text(fields.get("LowLimit")?, "issuer"),
            high: text(fields.get("HighLimit")?, "issuer"),
            before,
            after,
        })
    })
}

fn text(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn swap_of(index: u32, d: &DecodedTx, pools: &[String], opening: &OpeningBalances) -> Option<Swap> {
    if d.tx_type != "Payment" {
        return None;
    }
    let tx = &d.tx_json;
    let account = d.account.as_deref()?;
    let destination = tx.get("Destination").and_then(Value::as_str)?;
    let amount = tx.get("Amount")?;
    let done = d.result.starts_with("tes");
    let send_max = token_of(tx.get("SendMax")?)?;
    let from = resolve(&send_max, account, d, done, -1.0);
    let to = resolve(&token_of(amount)?, destination, d, done, 1.0);
    // With an unknown issuer, the same currency on both sides is not known to be converted.
    let unknown = |t: &TokenKey, holder: &str| t.issuer.is_empty() || t.issuer == holder;
    if from == to
        || (from.currency == to.currency && (unknown(&from, account) || unknown(&to, destination)))
    {
        return None;
    }

    let sent_of = |token| done.then(|| sent(d, account, token)).flatten();
    let sent = sent_of(&send_max);
    let delivered = done.then(|| size(d.meta_json.get("DeliveredAmount").unwrap_or(amount)));
    // An issuer holds none of its own token, so it cannot flip it.
    let flip = !from.is_xrp()
        && from.issuer != account
        && sent_of(&from).is_some_and(|sent| opening.exceeded_by(account, &from, sent));
    let (offers, pools) = if done {
        (offer_fills(d, account), amm_fills(d, pools))
    } else {
        (Vec::new(), Vec::new())
    };
    Some(Swap {
        tx_index: index,
        hash: text(tx, "hash"),
        account: account.to_owned(),
        to_self: account == destination,
        from,
        to,
        result: d.result.clone(),
        partial: tx.get("Flags").and_then(Value::as_u64).unwrap_or(0) & TF_PARTIAL_PAYMENT != 0,
        paths: tx
            .get("Paths")
            .and_then(Value::as_array)
            .map_or(0, |p| p.len() as u32),
        offers: offers.len() as u32,
        pools: pools.len() as u32,
        fee_drops: own_fee(d, account),
        combined: combined(&offers, &pools),
        sent,
        delivered,
        flip,
    })
}

/// The token `token` stands for. `SendMax` naming the sender as issuer, or `Amount` naming the
/// destination, means any issuer: it is the one whose line moved most in the direction of
/// `sign`. A failed swap moved none, so its issuer is left empty, the same for every account. A
/// holder that really is the issuer has no such line and keeps its own name.
fn resolve(token: &TokenKey, holder: &str, d: &DecodedTx, done: bool, sign: f64) -> TokenKey {
    if token.issuer != holder {
        return token.clone();
    }
    if !done {
        return TokenKey::new(&token.currency, "");
    }
    let mut best: Option<(f64, String)> = None;
    for line in lines(d).filter(|l| l.currency == token.currency) {
        for (a, peer, view) in line.sides() {
            let held = |balance: f64| (view * balance).max(0.0);
            let moved = sign * (held(line.after) - held(line.before));
            if a == holder && moved > best.as_ref().map_or(0.0, |(m, _)| *m) {
                best = Some((moved, peer.to_owned()));
            }
        }
    }
    best.map_or_else(
        || token.clone(),
        |(_, issuer)| TokenKey::new(&token.currency, &issuer),
    )
}

/// `None` unless both were used, or when a fill does not show both sides of its pair: an MPT
/// pool, or a change that rounded to zero.
fn combined(offers: &[Fill], pools: &[Fill]) -> Option<Combined> {
    if offers.is_empty() || pools.is_empty() {
        return None;
    }
    let pair = |f: &Fill| {
        let mut p: Vec<TokenKey> = f.tokens().into_iter().cloned().collect();
        p.sort();
        (p.len() == 2).then_some(p)
    };
    let offers: Vec<Vec<TokenKey>> = offers.iter().map(pair).collect::<Option<_>>()?;
    let pools: Vec<Vec<TokenKey>> = pools.iter().map(pair).collect::<Option<_>>()?;
    if !offers.iter().any(|o| pools.contains(o)) {
        return Some(Combined::MultiStep);
    }
    let one_pair = offers.iter().chain(&pools).all(|p| *p == offers[0]);
    Some(if one_pair {
        Combined::Split
    } else {
        Combined::SplitMultiStep
    })
}

/// Drops of an XRP amount, or the value of a token amount.
fn size(amount: &Value) -> f64 {
    if amount.is_string() {
        drops(amount) as f64
    } else {
        units(amount)
    }
}

/// The fee `account` paid for its transaction: a delegate pays it from its own account.
fn own_fee(d: &DecodedTx, account: &str) -> u64 {
    match d.tx_json.get("Delegate").and_then(Value::as_str) {
        Some(other) if other != account => 0,
        _ => d.fee_drops.unwrap_or(0),
    }
}

/// How much of `from` the sender gave up, without the fee. `None` when the metadata has no
/// balance for it: an MPT, or an issuer filling its own offer.
fn sent(d: &DecodedTx, account: &str, from: &TokenKey) -> Option<f64> {
    if from.is_xrp() {
        let fee = own_fee(d, account) as i64;
        return nodes(d).find_map(|(_, node)| {
            let fields = node.get("FinalFields")?;
            if entry_type(node) != "AccountRoot" || fields.get("Account")?.as_str()? != account {
                return None;
            }
            let before = drops(node.get("PreviousFields")?.get("Balance")?);
            Some((before - drops(fields.get("Balance")?) - fee) as f64)
        });
    }
    let mut total = None;
    for line in lines(d) {
        for (holder, peer, sign) in line.sides() {
            let token = TokenKey::new(&line.currency, peer);
            let matches =
                token == *from || (from.issuer == account && line.currency == from.currency);
            if holder == account && matches {
                *total.get_or_insert(0.0) += sign * (line.before - line.after);
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use ingest_log::Record;
    use serde_json::{json, Value};

    const ALICE: &str = "rAliceAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const BOB: &str = "rBobBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
    const ISSUER: &str = "rIssuerIIIIIIIIIIIIIIIIIIIIIIIIIII";
    const OTHER_ISSUER: &str = "rOtherOOOOOOOOOOOOOOOOOOOOOOOOOOOO";

    // ---------- fixture: expected values computed separately from a public server's JSON ----------

    fn fixture(seq: u32) -> Extracted {
        include_str!("../../ingest-batch/tests/fixtures/ledgers-109005196-7.jsonl")
            .lines()
            .find_map(|l| match serde_json::from_str::<Record>(l).unwrap() {
                Record::Ledger(l) if l.seq == seq => Some(extract(&l)),
                _ => None,
            })
            .unwrap()
    }

    /// `(tx_index, paths, offers, pools, flip)`
    fn routes(e: &Extracted) -> Vec<(u32, u32, u32, u32, bool)> {
        e.swaps
            .iter()
            .map(|s| (s.tx_index, s.paths, s.offers, s.pools, s.flip))
            .collect()
    }

    fn near(a: Option<f64>, b: f64) -> bool {
        a.is_some_and(|a| (a - b).abs() <= b.abs() * 1e-9)
    }

    #[test]
    fn fixture_routes_and_flips() {
        let e = fixture(109005196);
        assert!(e.decode_errors.is_empty(), "{:?}", e.decode_errors);
        assert_eq!(
            routes(&e),
            [
                (22, 0, 1, 0, false),
                (23, 0, 1, 0, false),
                (31, 1, 2, 1, false),
                (32, 0, 0, 1, true),
                (94, 1, 0, 3, false),
                (95, 0, 0, 1, true),
                (97, 1, 1, 2, false),
                (98, 0, 0, 1, true),
                (100, 1, 1, 2, false),
                (101, 0, 1, 0, true),
            ]
        );
        assert!(e.swaps.iter().all(|s| s.to_self && s.partial));
        assert_eq!(
            routes(&fixture(109005197)),
            [
                (20, 1, 0, 3, false),
                (21, 0, 0, 1, true),
                // Sells a token it already held, through a token/token pool.
                (32, 0, 0, 1, false),
            ]
        );
    }

    #[test]
    fn fixture_amounts_and_tokens() {
        let e = fixture(109005196);
        let buy = &e.swaps[0];
        assert_eq!(
            buy.hash,
            "4A88A1A1F6C06E6494B61C872E657F91308DFBDC0D051FDA4F3EAC22195A1799"
        );
        assert_eq!(buy.result, "tesSUCCESS");
        assert!(buy.from.is_xrp());
        assert_eq!(buy.to.issuer, ingest_value::extract::RLUSD_ISSUER);
        assert!(near(buy.sent, 123_167_901.0), "{:?}", buy.sent);
        assert!(
            near(buy.delivered, 93.54688712158477),
            "{:?}",
            buy.delivered
        );
        let sell = &e.swaps[3];
        assert!(sell.to.is_xrp());
        assert!(near(sell.sent, 28_455_909_102.411), "{:?}", sell.sent);
        assert!(near(sell.delivered, 26_743.0), "{:?}", sell.delivered);
    }

    // ---------- hand-built ----------

    fn iou(currency: &str, issuer: &str, value: &str) -> Value {
        json!({ "currency": currency, "issuer": issuer, "value": value })
    }

    fn tx(index: u32, tx: Value, result: &str, nodes: Vec<Value>) -> DecodedTx {
        let mut tx = tx;
        tx["hash"] = json!(format!("H{index}"));
        DecodedTx {
            tx_type: tx["TransactionType"].as_str().unwrap().to_owned(),
            result: result.to_owned(),
            account: tx["Account"].as_str().map(str::to_owned),
            fee_drops: Some(12),
            tx_json: tx,
            meta_json: json!({ "TransactionResult": result, "TransactionIndex": index,
                               "AffectedNodes": nodes }),
        }
    }

    fn pay(from: &str, to: &str, send_max: Value, amount: Value) -> Value {
        json!({ "TransactionType": "Payment", "Account": from, "Destination": to,
                "SendMax": send_max, "Amount": amount })
    }

    /// `holder`'s trust line for USD of `ISSUER` going from `prev` to `fin`.
    fn usd_line(holder: &str, prev: &str, fin: &str) -> Value {
        json!({ "ModifiedNode": { "LedgerEntryType": "RippleState",
            "FinalFields": { "Flags": 0, "Balance": iou("USD", "rrrrrrrrrrrrrrrrrrrrBZbvji", fin),
                "LowLimit": iou("USD", holder, "100"), "HighLimit": iou("USD", ISSUER, "0") },
            "PreviousFields": { "Balance": iou("USD", "rrrrrrrrrrrrrrrrrrrrBZbvji", prev) } } })
    }

    fn xrp_root(account: &str, prev: &str, fin: &str) -> Value {
        json!({ "ModifiedNode": { "LedgerEntryType": "AccountRoot",
            "FinalFields": { "Account": account, "Balance": fin },
            "PreviousFields": { "Balance": prev } } })
    }

    fn sell_usd(index: u32, prev: &str, fin: &str) -> DecodedTx {
        tx(
            index,
            pay(ALICE, ALICE, iou("USD", ISSUER, "50"), json!("1000")),
            "tesSUCCESS",
            vec![usd_line(ALICE, prev, fin)],
        )
    }

    #[test]
    fn failed_swap_is_kept_without_amounts() {
        let s = swaps_of(&[tx(
            0,
            pay(ALICE, ALICE, iou("USD", ISSUER, "50"), json!("1000")),
            "tecPATH_DRY",
            vec![xrp_root(ALICE, "100", "88")],
        )]);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].result, "tecPATH_DRY");
        assert_eq!((s[0].sent, s[0].delivered), (None, None));
        assert_eq!((s[0].offers, s[0].pools, s[0].flip), (0, 0, false));
    }

    #[test]
    fn payments_that_convert_nothing_are_not_swaps() {
        let usd = |issuer| iou("USD", issuer, "5");
        let plain = json!({ "TransactionType": "Payment", "Account": ALICE, "Destination": BOB,
                            "Amount": "5" });
        let txs = [
            tx(0, plain, "tesSUCCESS", vec![]),
            tx(
                1,
                pay(ALICE, BOB, usd(ISSUER), usd(ISSUER)),
                "tesSUCCESS",
                vec![],
            ),
            // "Any issuer" forms: SendMax names the sender, Amount names the destination.
            tx(
                2,
                pay(ALICE, BOB, usd(ALICE), usd(ISSUER)),
                "tesSUCCESS",
                vec![],
            ),
            tx(
                3,
                pay(ALICE, BOB, usd(ISSUER), usd(BOB)),
                "tesSUCCESS",
                vec![],
            ),
        ];
        assert_eq!(swaps_of(&txs), []);
    }

    #[test]
    fn same_currency_of_another_issuer_is_a_swap() {
        let s = swaps_of(&[tx(
            0,
            pay(
                ALICE,
                BOB,
                iou("USD", ISSUER, "5"),
                iou("USD", OTHER_ISSUER, "5"),
            ),
            "tesSUCCESS",
            vec![],
        )]);
        assert_eq!(s.len(), 1);
        assert!(!s[0].to_self);
    }

    #[test]
    fn fee_is_not_part_of_the_xrp_sent() {
        let buy = pay(ALICE, ALICE, json!("5000"), iou("USD", ISSUER, "1"));
        let root = || vec![xrp_root(ALICE, "10000", "8988")];
        let s = swaps_of(&[tx(0, buy.clone(), "tesSUCCESS", root())]);
        assert_eq!((s[0].sent, s[0].fee_drops), (Some(1000.0), 12));
        // A delegate pays the fee itself, so the sender's whole change was sent.
        let mut delegated = buy;
        delegated["Delegate"] = json!(BOB);
        let s = swaps_of(&[tx(0, delegated, "tesSUCCESS", root())]);
        assert_eq!((s[0].sent, s[0].fee_drops), (Some(1012.0), 0));
    }

    #[test]
    fn delivered_amount_wins_over_the_amount_asked_for() {
        let mut t = sell_usd(0, "50", "0");
        assert_eq!(
            swaps_of(std::slice::from_ref(&t))[0].delivered,
            Some(1000.0)
        );
        t.meta_json["DeliveredAmount"] = json!("700");
        assert_eq!(swaps_of(&[t])[0].delivered, Some(700.0));
    }

    #[test]
    fn flip_needs_the_tokens_to_arrive_earlier_in_the_ledger() {
        let receive = |index, prev, fin| {
            let p = json!({ "TransactionType": "Payment", "Account": BOB, "Destination": ALICE,
                            "Amount": iou("USD", ISSUER, "50") });
            tx(index, p, "tesSUCCESS", vec![usd_line(ALICE, prev, fin)])
        };
        // Given out of order: the ledger order is the metadata's index.
        let s = swaps_of(&[sell_usd(2, "60", "10"), receive(1, "10", "60")]);
        assert_eq!((s.len(), s[0].sent, s[0].flip), (1, Some(50.0), true));
        // Held before the ledger; more arrives only afterwards.
        let s = swaps_of(&[sell_usd(1, "60", "10"), receive(2, "10", "60")]);
        assert!(!s[0].flip);
    }

    #[test]
    fn opening_tokens_can_be_sold_only_once() {
        let receive = json!({ "TransactionType": "Payment", "Account": BOB, "Destination": ALICE,
                              "Amount": iou("USD", ISSUER, "100") });
        let s = swaps_of(&[
            sell_usd(0, "100", "0"),
            tx(1, receive, "tesSUCCESS", vec![usd_line(ALICE, "0", "100")]),
            sell_usd(2, "100", "0"),
        ]);
        assert_eq!((s[0].flip, s[1].flip), (false, true));
    }

    #[test]
    fn selling_an_opening_balance_in_parts_is_not_a_flip() {
        let s = swaps_of(&[sell_usd(0, "1000000000.3", "0.1"), sell_usd(1, "0.1", "0")]);
        assert_eq!((s[0].flip, s[1].flip), (false, false));
    }

    #[test]
    fn any_issuer_is_resolved_from_the_lines_that_moved() {
        // Naming yourself as the issuer means any issuer.
        let sell = pay(ALICE, ALICE, iou("USD", ALICE, "50"), json!("1000"));
        let s = swaps_of(&[tx(0, sell, "tesSUCCESS", vec![usd_line(ALICE, "50", "0")])]);
        assert_eq!(s[0].from, TokenKey::new("USD", ISSUER));
        assert_eq!(s[0].sent, Some(50.0));
        let buy = pay(ALICE, BOB, json!("1000"), iou("USD", BOB, "50"));
        let s = swaps_of(&[tx(0, buy, "tesSUCCESS", vec![usd_line(BOB, "0", "50")])]);
        assert_eq!(s[0].to, TokenKey::new("USD", ISSUER));
    }

    #[test]
    fn any_issuer_of_a_failed_swap_is_the_same_token_for_every_account() {
        let fail = |i, a| {
            let sell = pay(a, a, iou("USD", a, "50"), json!("1000"));
            tx(i, sell, "tecPATH_DRY", vec![])
        };
        let s = swaps_of(&[fail(0, ALICE), fail(1, BOB)]);
        assert_eq!(s[0].from, TokenKey::new("USD", ""));
        assert_eq!(s[0].from, s[1].from);
    }

    #[test]
    fn any_issuer_resolved_to_one_token_is_not_a_swap_and_to_two_is() {
        let line = |holder: &str, issuer: &str, prev, fin| {
            let mut l = usd_line(holder, prev, fin);
            l["ModifiedNode"]["FinalFields"]["HighLimit"] = iou("USD", issuer, "0");
            l
        };
        let send = |issuer| {
            swaps_of(&[tx(
                0,
                pay(ALICE, BOB, iou("USD", ALICE, "5"), iou("USD", BOB, "5")),
                "tesSUCCESS",
                vec![line(ALICE, ISSUER, "5", "0"), line(BOB, issuer, "0", "5")],
            )])
        };
        assert_eq!(send(ISSUER), []);
        let s = send(OTHER_ISSUER);
        assert_eq!(s[0].from, TokenKey::new("USD", ISSUER));
        assert_eq!(s[0].to, TokenKey::new("USD", OTHER_ISSUER));
    }

    #[test]
    fn a_pool_showing_one_side_is_not_guessed_at() {
        // Only the XRP side shows: the other is an MPT, or its change rounded to zero.
        let mut n = pool(POOL, "EUR");
        n[1]["ModifiedNode"]["PreviousFields"] = json!({});
        n.push(xrp_for("USD"));
        assert_eq!(combined(n), None);
    }

    #[test]
    fn new_trust_line_starts_empty() {
        let created = json!({ "CreatedNode": { "LedgerEntryType": "RippleState",
            "NewFields": { "Balance": iou("USD", "rrrrrrrrrrrrrrrrrrrrBZbvji", "50"),
                "LowLimit": iou("USD", ALICE, "100"), "HighLimit": iou("USD", ISSUER, "0") } } });
        let buy = tx(
            0,
            pay(ALICE, ALICE, json!("5000"), iou("USD", ISSUER, "50")),
            "tesSUCCESS",
            vec![created],
        );
        let s = swaps_of(&[buy, sell_usd(1, "50", "0")]);
        assert!(!s[0].flip && s[1].flip, "{s:?}");
    }

    const POOL: &str = "rPoolPPPPPPPPPPPPPPPPPPPPPPPPPPPPPP";
    const POOL_2: &str = "rPool2PPPPPPPPPPPPPPPPPPPPPPPPPPPPP";

    /// An XRP/`currency` pool giving XRP for the token.
    fn pool(account: &str, currency: &str) -> Vec<Value> {
        let root = xrp_root(account, "900", "800");
        let line = json!({ "ModifiedNode": { "LedgerEntryType": "RippleState",
            "FinalFields": { "Flags": 0x0100_0000, "Balance": iou(currency, "rrrrrrrrrrrrrrrrrrrrBZbvji", "20"),
                "LowLimit": iou(currency, account, "0"), "HighLimit": iou(currency, ISSUER, "0") },
            "PreviousFields": { "Balance": iou(currency, "rrrrrrrrrrrrrrrrrrrrBZbvji", "10") } } });
        vec![root, line]
    }

    /// Bob's offer, partly filled: it gives `gets` and takes `pays`, each `(before, after)`.
    fn offer(gets: (Value, Value), pays: (Value, Value)) -> Value {
        json!({ "ModifiedNode": { "LedgerEntryType": "Offer",
            "FinalFields": { "Account": BOB, "TakerGets": gets.1, "TakerPays": pays.1 },
            "PreviousFields": { "TakerGets": gets.0, "TakerPays": pays.0 } } })
    }

    fn xrp_for(currency: &str) -> Value {
        offer(
            (json!("500"), json!("400")),
            (iou(currency, ISSUER, "50"), iou(currency, ISSUER, "40")),
        )
    }

    fn combined(nodes: Vec<Value>) -> Option<Combined> {
        let sell = pay(ALICE, ALICE, iou("USD", ISSUER, "50"), json!("1000"));
        swaps_of(&[tx(0, sell, "tesSUCCESS", nodes)])[0].combined
    }

    #[test]
    fn pool_and_offer_on_one_pair_are_a_split() {
        let mut n = pool(POOL, "USD");
        n.push(xrp_for("USD"));
        assert_eq!(combined(n), Some(Combined::Split));
    }

    #[test]
    fn pool_and_offer_on_different_pairs_are_multi_step() {
        let mut n = pool(POOL, "USD");
        n.push(xrp_for("EUR"));
        assert_eq!(combined(n), Some(Combined::MultiStep));
    }

    #[test]
    fn a_split_step_of_a_longer_route_is_both() {
        let mut n = pool(POOL, "USD");
        n.extend(pool(POOL_2, "EUR"));
        n.push(xrp_for("USD"));
        assert_eq!(combined(n), Some(Combined::SplitMultiStep));
    }

    #[test]
    fn one_venue_is_not_combined() {
        assert_eq!(combined(pool(POOL, "USD")), None);
        assert_eq!(combined(vec![xrp_for("USD"), xrp_for("EUR")]), None);
    }

    #[test]
    fn an_issuer_selling_its_own_token_is_not_a_flip() {
        // The issuer's line to Alice: Alice's balance grows as the issuer sends.
        let s = swaps_of(&[tx(
            0,
            pay(ISSUER, ISSUER, iou("USD", ISSUER, "50"), json!("1000")),
            "tesSUCCESS",
            vec![usd_line(ALICE, "0", "50")],
        )]);
        assert_eq!((s[0].sent, s[0].flip), (Some(50.0), false));
    }
}
