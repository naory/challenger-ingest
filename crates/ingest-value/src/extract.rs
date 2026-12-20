//! Measures the value one logged ledger moved: payments delivered to other accounts (Paid),
//! exchange and AMM fills (Traded), XRP/RLUSD price samples and x402 payments, in total and by
//! token (Paid) and by pair (Traded), with XRP price samples of other tokens.

use ingest_log::LedgerRecord;
use ingest_process::decode::{decode, DecodedTx};
use serde_json::Value;

/// One XRP/RLUSD fill with at least 1 XRP on its XRP side.
#[derive(Debug, Clone, PartialEq)]
pub struct PriceSample {
    /// RLUSD per XRP.
    pub price: f64,
    /// The fill's XRP side, kept as a weight.
    pub xrp_drops: u64,
}

/// One x402 payment settled by the t54 facilitator (also counted in Paid).
#[derive(Debug, Clone, PartialEq)]
pub struct X402Payment {
    pub hash: String,
    pub payer: String,
    pub payee: String,
    pub xrp_drops: u64,
    pub rlusd: f64,
    /// Delivered in a token other than XRP or RLUSD.
    pub unpriced: bool,
}

/// A token: currency code and issuer. XRP is `("XRP", "")`, an MPT is `(issuance id, "")`, and
/// RLUSD always carries its hex code.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TokenKey {
    pub currency: String,
    pub issuer: String,
}

impl TokenKey {
    pub fn new(currency: &str, issuer: &str) -> Self {
        // Text `RLUSD` and its hex are one token.
        let currency = if issuer == RLUSD_ISSUER && is_rlusd_currency(currency) {
            RLUSD_CURRENCIES[0]
        } else {
            currency
        };
        TokenKey {
            currency: currency.to_owned(),
            issuer: issuer.to_owned(),
        }
    }

    fn xrp() -> Self {
        TokenKey::new("XRP", "")
    }

    pub fn is_xrp(&self) -> bool {
        self.currency == "XRP" && self.issuer.is_empty()
    }

    fn is_rlusd(&self) -> bool {
        self.currency == RLUSD_CURRENCIES[0] && self.issuer == RLUSD_ISSUER
    }
}

/// Counted payments in one token (Paid rules).
#[derive(Debug, Clone, PartialEq)]
pub struct PaidToken {
    pub token: TokenKey,
    pub payments: u32,
    /// Delivered amount: drops for XRP, token units otherwise.
    pub amount: f64,
}

/// Fills of one pair (Traded rules). `a` and `b` are in pair order: XRP first, then RLUSD,
/// then by `(currency, issuer)`.
#[derive(Debug, Clone, PartialEq)]
pub struct PairFills {
    pub a: TokenKey,
    pub b: TokenKey,
    pub fills: u32,
    /// XRP side of every fill that has one.
    pub xrp_drops: u64,
    /// RLUSD side of every fill that has one.
    pub rlusd: f64,
    /// Fills with neither an XRP nor an RLUSD side.
    pub unpriced: u32,
}

/// One fill between XRP and a token other than RLUSD, with at least 1 XRP and some token.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenSample {
    pub token: TokenKey,
    /// XRP per token unit.
    pub xrp_per_unit: f64,
    /// The fill's XRP side, kept as a weight.
    pub xrp_drops: u64,
}

/// What one ledger moved, in native units.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LedgerValue {
    pub paid_xrp_drops: u64,
    pub paid_rlusd: f64,
    /// Payments in other tokens, by count.
    pub paid_unpriced: u32,
    pub traded_xrp_drops: u64,
    pub traded_rlusd: f64,
    /// Fills with neither an XRP nor an RLUSD side, by count.
    pub traded_unpriced: u32,
    pub prices: Vec<PriceSample>,
    pub x402: Vec<X402Payment>,
    /// Paid by token, one row per token.
    pub paid_tokens: Vec<PaidToken>,
    /// Traded by pair, one row per pair.
    pub pairs: Vec<PairFills>,
    /// Token price samples, one per fill.
    pub token_prices: Vec<TokenSample>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Extracted {
    pub value: LedgerValue,
    /// `(tx_index, hash, error)` for transactions that could not be decoded.
    pub decode_errors: Vec<(u32, String, String)>,
}

/// RLUSD's currency code as it appears on the ledger (hex of `RLUSD`), and as text.
pub const RLUSD_CURRENCIES: [&str; 2] = ["524C555344000000000000000000000000000000", "RLUSD"];
pub const RLUSD_ISSUER: &str = "rMxCKbEDwqr76QuheSUMdEGf4B9xJ8m5De";
/// Transactions whose AMM balance changes are pool administration, not fills.
pub const AMM_ADMIN: [&str; 7] = [
    "AMMCreate",
    "AMMDeposit",
    "AMMWithdraw",
    "AMMBid",
    "AMMVote",
    "AMMDelete",
    "AMMClawback",
];
/// `SourceTag` of the t54 x402 facilitator.
pub const X402_SOURCE_TAG: u64 = 804_681_468;
/// Text in a hex-decoded memo field that marks a t54 x402 payment.
pub const X402_MEMO_MARK: &str = "t54-xrpl-x402";
/// Smallest XRP side of a fill that gives a price sample (1 XRP).
pub const MIN_SAMPLE_DROPS: u64 = 1_000_000;
/// `lsfAMMNode`: set on an AMM account's trust lines for its pool assets.
const LSF_AMM_NODE: u64 = 0x0100_0000;

/// Decodes every transaction in the ledger and measures them. Each decoded transaction gets
/// its id as `tx_json.hash`, so x402 rows can name it.
pub fn extract(ledger: &LedgerRecord) -> Extracted {
    let mut decode_errors = Vec::new();
    let mut decoded = Vec::with_capacity(ledger.txs.len());
    for tx in &ledger.txs {
        match decode(tx) {
            Ok(mut d) => {
                if let Value::Object(o) = &mut d.tx_json {
                    o.insert(
                        "hash".to_owned(),
                        Value::String(tx.hash.to_ascii_uppercase()),
                    );
                }
                decoded.push(d);
            }
            Err(e) => decode_errors.push((tx.index, tx.hash.clone(), e)),
        }
    }
    Extracted {
        value: value_of(&decoded),
        decode_errors,
    }
}

/// Measures decoded transactions of one ledger. Pure, so it can run on hand-built metadata.
pub fn value_of(txs: &[DecodedTx]) -> LedgerValue {
    let amms = amm_accounts(txs);
    let mut v = LedgerValue::default();
    for d in txs.iter().filter(|d| d.result.starts_with("tes")) {
        let account = d.account.as_deref().unwrap_or_default();
        paid(d, account, &mut v);
        for fill in offer_fills(d, account)
            .into_iter()
            .chain(amm_fills(d, &amms))
        {
            fill.record(&mut v);
        }
    }
    v
}

/// What an amount is denominated in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asset {
    Xrp,
    Rlusd,
    Other,
}

fn asset_of(amount: &Value) -> Asset {
    match amount {
        Value::String(_) => Asset::Xrp,
        Value::Object(o) => {
            let currency = o.get("currency").and_then(Value::as_str);
            let issuer = o.get("issuer").and_then(Value::as_str);
            if currency.is_some_and(is_rlusd_currency) && issuer == Some(RLUSD_ISSUER) {
                Asset::Rlusd
            } else {
                Asset::Other
            }
        }
        _ => Asset::Other,
    }
}

fn is_rlusd_currency(c: &str) -> bool {
    RLUSD_CURRENCIES.iter().any(|r| r.eq_ignore_ascii_case(c))
}

/// The token of an amount: XRP drops, an MPT or a currency and issuer.
pub fn token_of(amount: &Value) -> Option<TokenKey> {
    match amount {
        Value::String(_) => Some(TokenKey::xrp()),
        Value::Object(o) => {
            if let Some(id) = o.get("mpt_issuance_id").and_then(Value::as_str) {
                return Some(TokenKey::new(id, ""));
            }
            let currency = o.get("currency").and_then(Value::as_str)?;
            let issuer = o.get("issuer").and_then(Value::as_str).unwrap_or_default();
            Some(TokenKey::new(currency, issuer))
        }
        _ => None,
    }
}

/// Longest label shown for a token code.
const MAX_LABEL: usize = 20;

/// A token's short name: `XRP`, a 40-hex code decoded when it reads as text (printable ASCII,
/// trailing zero bytes trimmed), or another code as it is, each trimmed and at most 20
/// characters. Anything else is `UNKNOWN`.
pub fn token_label(currency: &str) -> String {
    let bytes = if currency.len() == 40 && currency.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut b = hex::decode(currency).unwrap_or_default();
        let end = b.iter().rposition(|x| *x != 0).map_or(0, |p| p + 1);
        b.truncate(end);
        b
    } else {
        currency.as_bytes().to_vec()
    };
    if !bytes.iter().all(|b| (0x20..=0x7e).contains(b)) {
        return "UNKNOWN".to_owned();
    }
    let text = String::from_utf8_lossy(&bytes);
    let text = text.trim();
    if text.is_empty() || text.len() > MAX_LABEL {
        return "UNKNOWN".to_owned();
    }
    text.to_owned()
}

/// Pair order: XRP first, then RLUSD, then by `(currency, issuer)`.
fn pair_order(a: &TokenKey, b: &TokenKey) -> std::cmp::Ordering {
    let rank = |k: &TokenKey| match (k.is_xrp(), k.is_rlusd()) {
        (true, _) => 0,
        (_, true) => 1,
        _ => 2,
    };
    rank(a).cmp(&rank(b)).then_with(|| a.cmp(b))
}

/// Drops of an XRP amount (a string of drops).
pub fn drops(amount: &Value) -> i64 {
    amount
        .as_str()
        .and_then(|s| s.parse().ok())
        .unwrap_or_default()
}

/// The `value` of a token amount.
pub fn units(amount: &Value) -> f64 {
    amount
        .get("value")
        .and_then(Value::as_str)
        .and_then(|s| s.parse().ok())
        .unwrap_or_default()
}

fn paid(d: &DecodedTx, account: &str, v: &mut LedgerValue) {
    if d.tx_type != "Payment" {
        return;
    }
    let Some(dest) = d.tx_json.get("Destination").and_then(Value::as_str) else {
        return;
    };
    if dest == account {
        return;
    }
    let amount = d
        .meta_json
        .get("DeliveredAmount")
        .or_else(|| d.tx_json.get("Amount"));
    let (mut xrp_drops, mut rlusd, mut unpriced) = (0, 0.0, false);
    match amount.map(|a| (asset_of(a), a)) {
        Some((Asset::Xrp, a)) => xrp_drops = drops(a).unsigned_abs(),
        Some((Asset::Rlusd, a)) => rlusd = units(a),
        _ => unpriced = true,
    }
    v.paid_xrp_drops += xrp_drops;
    v.paid_rlusd += rlusd;
    v.paid_unpriced += u32::from(unpriced);
    if let Some((a, token)) = amount.and_then(|a| Some((a, token_of(a)?))) {
        let delivered = if token.is_xrp() {
            xrp_drops as f64
        } else {
            units(a)
        };
        let i = match v.paid_tokens.iter().position(|p| p.token == token) {
            Some(i) => i,
            None => {
                v.paid_tokens.push(PaidToken {
                    token,
                    payments: 0,
                    amount: 0.0,
                });
                v.paid_tokens.len() - 1
            }
        };
        v.paid_tokens[i].payments += 1;
        v.paid_tokens[i].amount += delivered;
    }
    if is_x402(&d.tx_json) {
        v.x402.push(X402Payment {
            hash: str_field(&d.tx_json, "hash"),
            payer: account.to_owned(),
            payee: dest.to_owned(),
            xrp_drops,
            rlusd,
            unpriced,
        });
    }
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// t54's mark: the facilitator's `SourceTag` and a memo naming `t54-xrpl-x402`.
fn is_x402(tx: &Value) -> bool {
    if tx.get("SourceTag").and_then(Value::as_u64) != Some(X402_SOURCE_TAG) {
        return false;
    }
    let Some(memos) = tx.get("Memos").and_then(Value::as_array) else {
        return false;
    };
    memos.iter().any(|m| {
        let memo = m.get("Memo").unwrap_or(m);
        ["MemoType", "MemoData", "MemoFormat"].iter().any(|f| {
            memo.get(*f)
                .and_then(Value::as_str)
                .and_then(|h| hex::decode(h).ok())
                .is_some_and(|b| String::from_utf8_lossy(&b).contains(X402_MEMO_MARK))
        })
    })
}

/// The sides of one fill, as absolute amounts moved.
#[derive(Debug, Default)]
pub struct Fill {
    xrp_drops: Option<u64>,
    rlusd: Option<f64>,
    /// Each token seen on the fill, with its absolute change (drops for XRP), in order seen.
    tokens: Vec<(TokenKey, f64)>,
}

impl Fill {
    /// The tokens traded, normally two. An AMM side whose change rounded to zero is missing.
    pub fn tokens(&self) -> Vec<&TokenKey> {
        self.tokens.iter().map(|(t, _)| t).collect()
    }

    /// Adds one side's change. A zero change leaves the side unset, so an unchanged side never
    /// values the fill; its token still names the fill's pair.
    fn add(&mut self, token: Option<TokenKey>, asset: Asset, xrp_drops: u64, units: f64) {
        match asset {
            Asset::Xrp if xrp_drops > 0 => *self.xrp_drops.get_or_insert(0) += xrp_drops,
            Asset::Rlusd if units > 0.0 => *self.rlusd.get_or_insert(0.0) += units,
            _ => {}
        }
        let Some(token) = token else {
            return;
        };
        let amount = if asset == Asset::Xrp {
            xrp_drops as f64
        } else {
            units
        };
        match self.tokens.iter_mut().find(|(t, _)| *t == token) {
            Some((_, a)) => *a += amount,
            None => self.tokens.push((token, amount)),
        }
    }

    /// Valued by the XRP side, else the RLUSD side, else unpriced. An XRP/RLUSD fill with at
    /// least 1 XRP and some RLUSD is also a price sample; XRP and another token, a token
    /// sample. Also adds the fill to its pair's row.
    fn record(self, v: &mut LedgerValue) {
        match (self.xrp_drops, self.rlusd) {
            (Some(x), rlusd) => {
                v.traded_xrp_drops += x;
                if let Some(r) = rlusd.filter(|&r| r > 0.0 && x >= MIN_SAMPLE_DROPS) {
                    v.prices.push(PriceSample {
                        price: r / (x as f64 / 1e6),
                        xrp_drops: x,
                    });
                }
            }
            (None, Some(r)) => v.traded_rlusd += r,
            (None, None) => v.traded_unpriced += 1,
        }
        let (a, b) = self.pair();
        if let (Some(x), true) = (self.xrp_drops, a.is_xrp()) {
            if let Some(&(_, units)) = self.tokens.iter().find(|(t, _)| *t == b) {
                if x >= MIN_SAMPLE_DROPS && units > 0.0 && !b.is_rlusd() {
                    v.token_prices.push(TokenSample {
                        token: b.clone(),
                        xrp_per_unit: (x as f64 / 1e6) / units,
                        xrp_drops: x,
                    });
                }
            }
        }
        let i = match v.pairs.iter().position(|p| p.a == a && p.b == b) {
            Some(i) => i,
            None => {
                v.pairs.push(PairFills {
                    a,
                    b,
                    fills: 0,
                    xrp_drops: 0,
                    rlusd: 0.0,
                    unpriced: 0,
                });
                v.pairs.len() - 1
            }
        };
        let row = &mut v.pairs[i];
        row.fills += 1;
        row.xrp_drops += self.xrp_drops.unwrap_or(0);
        row.rlusd += self.rlusd.unwrap_or(0.0);
        row.unpriced += u32::from(self.xrp_drops.is_none() && self.rlusd.is_none());
    }

    /// The fill's two tokens in pair order. A fill seen with more than two keeps the two that
    /// come first in pair order; a missing side is the empty key.
    fn pair(&self) -> (TokenKey, TokenKey) {
        let mut keys: Vec<&TokenKey> = self.tokens.iter().map(|(t, _)| t).collect();
        keys.sort_by(|a, b| pair_order(a, b));
        let mut keys = keys.into_iter().cloned();
        (
            keys.next().unwrap_or_default(),
            keys.next().unwrap_or_default(),
        )
    }
}

/// `(node kind, node body)` for each affected node.
pub fn nodes(d: &DecodedTx) -> impl Iterator<Item = (&str, &Value)> {
    d.meta_json
        .get("AffectedNodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|n| n.as_object()?.iter().next())
        .map(|(k, v)| (k.as_str(), v))
}

pub fn entry_type(node: &Value) -> &str {
    node.get("LedgerEntryType")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// Accounts known to be AMMs in this ledger: an `AccountRoot` with `AMMID` in any transaction's
/// metadata, or the holder side of a trust line flagged `lsfAMMNode`.
pub fn amm_accounts(txs: &[DecodedTx]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |a: &str| {
        if !a.is_empty() && !out.iter().any(|x| x == a) {
            out.push(a.to_owned());
        }
    };
    for d in txs {
        for (_, node) in nodes(d) {
            let Some(fields) = node.get("FinalFields").or_else(|| node.get("NewFields")) else {
                continue;
            };
            match entry_type(node) {
                "AccountRoot" if fields.get("AMMID").is_some() => {
                    add(fields
                        .get("Account")
                        .and_then(Value::as_str)
                        .unwrap_or_default());
                }
                "RippleState"
                    if fields.get("Flags").and_then(Value::as_u64).unwrap_or(0) & LSF_AMM_NODE
                        != 0 =>
                {
                    // The AMM holds the pool asset, so it is the side with a positive balance.
                    let balance = fields.get("Balance").map(units).unwrap_or_default();
                    let side = if balance > 0.0 {
                        "LowLimit"
                    } else {
                        "HighLimit"
                    };
                    if balance != 0.0 {
                        add(&limit_issuer(fields, side));
                    }
                }
                _ => {}
            }
        }
    }
    out
}

fn limit_issuer(fields: &Value, limit: &str) -> String {
    fields
        .get(limit)
        .map(|l| str_field(l, "issuer"))
        .unwrap_or_default()
}

/// Each other owner's offer whose amounts went down is one fill, by previous minus final.
pub fn offer_fills(d: &DecodedTx, account: &str) -> Vec<Fill> {
    let mut out = Vec::new();
    for (kind, node) in nodes(d) {
        if entry_type(node) != "Offer" || !matches!(kind, "ModifiedNode" | "DeletedNode") {
            continue;
        }
        let (Some(fin), Some(prev)) = (node.get("FinalFields"), node.get("PreviousFields")) else {
            continue;
        };
        if prev.get("TakerGets").is_none() && prev.get("TakerPays").is_none() {
            continue;
        }
        if fin.get("Account").and_then(Value::as_str) == Some(account) {
            continue;
        }
        let mut fill = Fill::default();
        for side in ["TakerGets", "TakerPays"] {
            let Some(f) = fin.get(side) else {
                continue;
            };
            // A side missing from `PreviousFields` did not change: it names the pair only.
            let (xrp_drops, units) = match prev.get(side) {
                Some(p) => (
                    (drops(p) - drops(f)).unsigned_abs(),
                    (units(p) - units(f)).abs(),
                ),
                None => (0, 0.0),
            };
            fill.add(token_of(f), asset_of(f), xrp_drops, units);
        }
        out.push(fill);
    }
    out
}

/// Each AMM account whose balances changed in a non-admin transaction is one fill: the XRP
/// change of its `AccountRoot` and the changes of the trust lines where it holds a pool asset.
pub fn amm_fills(d: &DecodedTx, amms: &[String]) -> Vec<Fill> {
    if AMM_ADMIN.contains(&d.tx_type.as_str()) || amms.is_empty() {
        return Vec::new();
    }
    // One fill per AMM account, in the order they first appear.
    let mut fills: Vec<(String, Fill)> = Vec::new();
    fn fill_for<'a>(fills: &'a mut Vec<(String, Fill)>, a: &str) -> &'a mut Fill {
        let i = match fills.iter().position(|(x, _)| x == a) {
            Some(i) => i,
            None => {
                fills.push((a.to_owned(), Fill::default()));
                fills.len() - 1
            }
        };
        &mut fills[i].1
    }
    let is_amm = |a: &str| amms.iter().any(|x| x == a);
    for (_, node) in nodes(d) {
        let (Some(fin), Some(prev)) = (node.get("FinalFields"), node.get("PreviousFields")) else {
            continue;
        };
        let Some(prev_balance) = prev.get("Balance") else {
            continue;
        };
        let Some(fin_balance) = fin.get("Balance") else {
            continue;
        };
        match entry_type(node) {
            "AccountRoot" => {
                let a = fin
                    .get("Account")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if is_amm(a) {
                    let delta = (drops(fin_balance) - drops(prev_balance)).unsigned_abs();
                    fill_for(&mut fills, a).add(Some(TokenKey::xrp()), Asset::Xrp, delta, 0.0);
                }
            }
            "RippleState" => {
                let low = limit_issuer(fin, "LowLimit");
                let high = limit_issuer(fin, "HighLimit");
                let currency = str_field(fin_balance, "currency");
                // `Balance` is from the low account's view.
                for (a, other, sign) in [(&low, &high, 1.0), (&high, &low, -1.0)] {
                    if !is_amm(a) {
                        continue;
                    }
                    let (p, f) = (sign * units(prev_balance), sign * units(fin_balance));
                    if p <= 0.0 && f <= 0.0 {
                        // The AMM is the issuer here (its LP token), not holding a pool asset.
                        continue;
                    }
                    let asset = if is_rlusd_currency(&currency) && other == RLUSD_ISSUER {
                        Asset::Rlusd
                    } else {
                        Asset::Other
                    };
                    let token = TokenKey::new(&currency, other);
                    fill_for(&mut fills, a).add(Some(token), asset, 0, (f - p).abs());
                }
            }
            _ => {}
        }
    }
    fills.into_iter().map(|(_, f)| f).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ingest_log::Record;
    use serde_json::json;

    const RLUSD_HEX: &str = "524C555344000000000000000000000000000000";
    const ALICE: &str = "rAliceAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const BOB: &str = "rBobBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
    const CAROL: &str = "rCarolCCCCCCCCCCCCCCCCCCCCCCCCCCCC";
    const DAVE: &str = "rDaveDDDDDDDDDDDDDDDDDDDDDDDDDDDDD";
    const AMM: &str = "rAMMxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx";
    const ISSUER: &str = "rIssuerIIIIIIIIIIIIIIIIIIIIIIIIIII";

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    // ---------- fixture ----------

    fn ledger(seq: u32) -> LedgerRecord {
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../ingest-batch/tests/fixtures/ledgers-109005196-7.jsonl"
        ))
        .lines()
        .filter_map(|l| match serde_json::from_str::<Record>(l).unwrap() {
            Record::Ledger(l) if l.seq == seq => Some(l),
            _ => None,
        })
        .next()
        .unwrap()
    }

    fn one_tx(seq: u32, hash: &str) -> LedgerValue {
        let l = ledger(seq);
        let tx = l
            .txs
            .iter()
            .find(|t| t.hash == hash)
            .expect("tx in fixture");
        value_of(&[decode(tx).unwrap()])
    }

    fn sorted_prices(v: &LedgerValue) -> Vec<f64> {
        let mut p: Vec<f64> = v.prices.iter().map(|s| s.price).collect();
        p.sort_by(f64::total_cmp);
        p
    }

    #[test]
    fn fixture_ledger_109005196() {
        let e = extract(&ledger(109005196));
        assert!(e.decode_errors.is_empty(), "{:?}", e.decode_errors);
        let v = e.value;
        assert_eq!(v.paid_xrp_drops, 75_749_750);
        assert!(close(v.paid_rlusd, 0.001), "{}", v.paid_rlusd);
        assert_eq!(v.traded_xrp_drops, 2_772_860_885);
        // The brief's 1.604195 and 0 left out pools whose AccountRoot is not in the ledger's
        // metadata (found here by `lsfAMMNode`): RLUSD/token pools in EA64B12C (0.020193),
        // 6F73EC0C (0.037941) and 2B08A1CB (0.015176), and four token/token pool fills
        // (07D60E6E: 2, 6F73EC0C: 1, 2B08A1CB: 1).
        assert!(close(v.traded_rlusd, 1.677505), "{}", v.traded_rlusd);
        assert_eq!((v.paid_unpriced, v.traded_unpriced), (0, 4));
        assert_eq!(v.prices.len(), 8);
        assert!(
            close(sorted_prices(&v)[0], 0.75882),
            "{:?}",
            sorted_prices(&v)
        );
        assert_eq!(v.x402.len(), 1);
        assert_eq!(
            v.x402[0].hash,
            "CE06ADC64704803778DD87C072C00465D8B1A333FFC3A906D3C78177C57CF122"
        );
        assert!(close(v.x402[0].rlusd, 0.001));
        assert!(!v.x402[0].unpriced);
    }

    #[test]
    fn fixture_ledger_109005197() {
        let e = extract(&ledger(109005197));
        assert!(e.decode_errors.is_empty(), "{:?}", e.decode_errors);
        let v = e.value;
        assert_eq!(v.paid_xrp_drops, 221_075_104);
        assert!(close(v.paid_rlusd, 0.001), "{}", v.paid_rlusd);
        assert_eq!(v.traded_xrp_drops, 352_903_020);
        assert!(close(v.traded_rlusd, 0.0), "{}", v.traded_rlusd);
        // Token/token pool fills in DD6E4B7A (2) and 35C8463F (1); see fixture_token_pool_fill.
        assert_eq!((v.paid_unpriced, v.traded_unpriced), (0, 3));
        let p = sorted_prices(&v);
        assert_eq!(p.len(), 2);
        assert!(close(p[0], 0.758994) && close(p[1], 0.759308), "{p:?}");
        assert_eq!(v.x402.len(), 1);
        assert_eq!(
            v.x402[0].hash,
            "E747CBF766E9689BEF970711F4C1DF9AF5A6AC2CAD84C76504A6CEEBC8A2769F"
        );
        assert!(close(v.x402[0].rlusd, 0.001));
    }

    #[test]
    fn fixture_offer_fills() {
        let v = one_tx(
            109005196,
            "772520686F286C39A6E5F5941DEB2391ADD274E1C34B60A43F72F3FEE9239B94",
        );
        assert_eq!(v.traded_xrp_drops, 552_703_314);
        let p = sorted_prices(&v);
        assert_eq!(p.len(), 2);
        assert!(close(p[0], 0.75882) && close(p[1], 0.758827), "{p:?}");
    }

    #[test]
    fn fixture_amm_fill() {
        let v = one_tx(
            109005196,
            "53E3CE554324DEAB18DD3EA0C809B22EFD645BC6844AFE6F813772DCF46D7801",
        );
        assert_eq!(v.traded_xrp_drops, 178_291_545);
        assert!(v.prices.is_empty());
    }

    #[test]
    fn fixture_rlusd_fill() {
        let v = one_tx(
            109005196,
            "C78906C3D144ED6690EE42C806BDAB6E282DDF45465C66054DE75EF1210BFFE0",
        );
        assert!(close(v.traded_rlusd, 1.604195), "{}", v.traded_rlusd);
    }

    #[test]
    fn fixture_token_pool_fill() {
        // A self swap USDV -> XAUa through pool r9e4As..., whose AccountRoot never appears in
        // the ledger; its two trust lines carry lsfAMMNode.
        let v = one_tx(
            109005197,
            "35C8463F476D86B5DB8D96CA9D3B96492A1259030C84991606706B6E0A2896ED",
        );
        assert_eq!(v.traded_unpriced, 1);
        assert_eq!(v.paid_unpriced, 0, "payment to self");
    }

    // ---------- hand-built ----------

    fn dtx(tx: Value, meta: Value) -> DecodedTx {
        DecodedTx {
            tx_type: tx["TransactionType"].as_str().unwrap().to_owned(),
            result: meta["TransactionResult"].as_str().unwrap().to_owned(),
            account: tx["Account"].as_str().map(str::to_owned),
            fee_drops: Some(12),
            tx_json: tx,
            meta_json: meta,
        }
    }

    fn meta(result: &str, nodes: Vec<Value>) -> Value {
        json!({ "TransactionResult": result, "TransactionIndex": 0, "AffectedNodes": nodes })
    }

    fn payment(from: &str, to: &str, amount: Value) -> Value {
        json!({ "TransactionType": "Payment", "Account": from, "Destination": to,
                "Amount": amount, "hash": "H" })
    }

    fn rlusd(v: &str) -> Value {
        json!({ "currency": RLUSD_HEX, "issuer": RLUSD_ISSUER, "value": v })
    }

    fn tok(c: &str, v: &str) -> Value {
        json!({ "currency": c, "issuer": ISSUER, "value": v })
    }

    /// An offer node: `(gets, pays)` before and after.
    fn offer(kind: &str, owner: &str, prev: (Value, Value), fin: (Value, Value)) -> Value {
        json!({ kind: { "LedgerEntryType": "Offer",
            "FinalFields": { "Account": owner, "TakerGets": fin.0, "TakerPays": fin.1 },
            "PreviousFields": { "TakerGets": prev.0, "TakerPays": prev.1 } } })
    }

    fn amm_root(prev: &str, fin: &str) -> Value {
        json!({ "ModifiedNode": { "LedgerEntryType": "AccountRoot",
            "FinalFields": { "Account": AMM, "AMMID": "AB", "Balance": fin },
            "PreviousFields": { "Balance": prev } } })
    }

    /// A trust line; `Balance` is from `low`'s view.
    fn line(low: &str, high: &str, currency: &str, prev: &str, fin: &str) -> Value {
        let bal = |v: &str| json!({ "currency": currency, "issuer": "rrrrrrrrrrrrrrrrrrrrBZbWVi", "value": v });
        json!({ "ModifiedNode": { "LedgerEntryType": "RippleState",
            "FinalFields": { "Balance": bal(fin), "Flags": 0,
                "LowLimit": { "currency": currency, "issuer": low, "value": "0" },
                "HighLimit": { "currency": currency, "issuer": high, "value": "0" } },
            "PreviousFields": { "Balance": bal(prev) } } })
    }

    fn memo(text: &str) -> Value {
        json!([{ "Memo": { "MemoData": hex::encode_upper(text) } }])
    }

    #[test]
    fn payment_to_self_is_not_paid() {
        let v = value_of(&[dtx(
            payment(ALICE, ALICE, json!("5000000")),
            meta("tesSUCCESS", vec![]),
        )]);
        assert_eq!(v, LedgerValue::default());
        let v = value_of(&[dtx(
            payment(ALICE, BOB, json!("5000000")),
            meta("tesSUCCESS", vec![]),
        )]);
        assert_eq!(v.paid_xrp_drops, 5_000_000);
    }

    #[test]
    fn partial_payment_uses_delivered_amount() {
        let mut m = meta("tesSUCCESS", vec![]);
        m["DeliveredAmount"] = rlusd("2.5");
        let v = value_of(&[dtx(payment(ALICE, BOB, rlusd("100")), m)]);
        assert!(close(v.paid_rlusd, 2.5), "{}", v.paid_rlusd);
    }

    #[test]
    fn failed_tx_counts_nothing() {
        let nodes = vec![offer(
            "ModifiedNode",
            CAROL,
            (json!("10000000"), rlusd("8")),
            (json!("5000000"), rlusd("4")),
        )];
        let v = value_of(&[dtx(
            payment(ALICE, BOB, json!("5000000")),
            meta("tecPATH_DRY", nodes),
        )]);
        assert_eq!(v, LedgerValue::default());
    }

    #[test]
    fn partly_filled_offer_is_one_fill_by_its_delta() {
        let tx = json!({ "TransactionType": "OfferCreate", "Account": ALICE });
        let nodes = vec![offer(
            "ModifiedNode",
            CAROL,
            (json!("10000000"), rlusd("8")),
            (json!("5000000"), rlusd("4.2")),
        )];
        let v = value_of(&[dtx(tx, meta("tesSUCCESS", nodes))]);
        assert_eq!(v.traded_xrp_drops, 5_000_000);
        assert!(close(v.traded_rlusd, 0.0));
        assert_eq!(v.prices.len(), 1);
        assert!(close(v.prices[0].price, 0.76));
        assert_eq!(v.prices[0].xrp_drops, 5_000_000);
    }

    #[test]
    fn own_offer_change_is_not_a_fill() {
        let tx = json!({ "TransactionType": "OfferCreate", "Account": ALICE });
        let nodes = vec![offer(
            "ModifiedNode",
            ALICE,
            (json!("10000000"), rlusd("8")),
            (json!("5000000"), rlusd("4")),
        )];
        let v = value_of(&[dtx(tx, meta("tesSUCCESS", nodes))]);
        assert_eq!(v, LedgerValue::default());
    }

    /// An offer node whose `PreviousFields` hold only `TakerPays`.
    fn offer_pays_only(owner: &str, gets: Value, pays: (Value, Value)) -> Value {
        json!({ "ModifiedNode": { "LedgerEntryType": "Offer",
            "FinalFields": { "Account": owner, "TakerGets": gets, "TakerPays": pays.1 },
            "PreviousFields": { "TakerPays": pays.0 } } })
    }

    #[test]
    fn offer_with_only_xrp_side_changed_is_valued_by_it_without_a_sample() {
        let tx = json!({ "TransactionType": "OfferCreate", "Account": ALICE });
        let nodes = vec![offer_pays_only(
            CAROL,
            rlusd("4"),
            (json!("10000000"), json!("5000000")),
        )];
        let v = value_of(&[dtx(tx, meta("tesSUCCESS", nodes))]);
        assert_eq!(v.traded_xrp_drops, 5_000_000);
        assert!(close(v.traded_rlusd, 0.0));
        assert_eq!(v.traded_unpriced, 0);
        assert!(v.prices.is_empty(), "{:?}", v.prices);
    }

    #[test]
    fn offer_with_only_rlusd_side_changed_is_valued_by_it() {
        let tx = json!({ "TransactionType": "OfferCreate", "Account": ALICE });
        let nodes = vec![offer_pays_only(
            CAROL,
            json!("5000000"),
            (rlusd("8"), rlusd("4.5")),
        )];
        let v = value_of(&[dtx(tx, meta("tesSUCCESS", nodes))]);
        assert_eq!(v.traded_xrp_drops, 0);
        assert!(close(v.traded_rlusd, 3.5), "{}", v.traded_rlusd);
        assert_eq!(v.traded_unpriced, 0);
        assert!(v.prices.is_empty(), "{:?}", v.prices);
    }

    #[test]
    fn xrp_changed_with_unchanged_rlusd_side_gives_no_sample() {
        let tx = json!({ "TransactionType": "OfferCreate", "Account": ALICE });
        let nodes = vec![offer(
            "ModifiedNode",
            CAROL,
            (json!("10000000"), rlusd("8")),
            (json!("5000000"), rlusd("8")),
        )];
        let v = value_of(&[dtx(tx, meta("tesSUCCESS", nodes))]);
        assert_eq!(v.traded_xrp_drops, 5_000_000);
        assert!(v.prices.is_empty(), "{:?}", v.prices);
    }

    #[test]
    fn deleted_offer_without_previous_fields_is_not_a_fill() {
        let tx = json!({ "TransactionType": "OfferCreate", "Account": ALICE });
        let node = json!({ "DeletedNode": { "LedgerEntryType": "Offer",
            "FinalFields": { "Account": CAROL, "TakerGets": "5000000", "TakerPays": rlusd("4") } } });
        let v = value_of(&[dtx(tx, meta("tesSUCCESS", vec![node]))]);
        assert_eq!(v, LedgerValue::default());
    }

    #[test]
    fn amm_swap_is_one_fill_with_a_price() {
        let tx = json!({ "TransactionType": "OfferCreate", "Account": ALICE });
        let nodes = vec![
            amm_root("100000000", "110000000"),
            line(AMM, RLUSD_ISSUER, RLUSD_HEX, "1000", "992.4"),
        ];
        let v = value_of(&[dtx(tx, meta("tesSUCCESS", nodes))]);
        assert_eq!(v.traded_xrp_drops, 10_000_000);
        assert!(close(v.traded_rlusd, 0.0));
        assert_eq!(v.prices.len(), 1);
        assert!(close(v.prices[0].price, 0.76), "{:?}", v.prices);
    }

    #[test]
    fn amm_rlusd_line_read_from_the_high_side() {
        // AMM is the high account: its holding shows as a negative low-view balance.
        let tx = json!({ "TransactionType": "OfferCreate", "Account": ALICE });
        let nodes = vec![
            amm_root("100000000", "110000000"),
            line(RLUSD_ISSUER, AMM, RLUSD_HEX, "-1000", "-992.4"),
        ];
        let v = value_of(&[dtx(tx, meta("tesSUCCESS", nodes))]);
        assert_eq!(v.prices.len(), 1);
        assert!(close(v.prices[0].price, 0.76), "{:?}", v.prices);
    }

    #[test]
    fn amm_deposit_is_not_a_fill() {
        let tx = json!({ "TransactionType": "AMMDeposit", "Account": ALICE });
        let nodes = vec![
            amm_root("100000000", "110000000"),
            line(AMM, RLUSD_ISSUER, RLUSD_HEX, "1000", "1076"),
        ];
        let v = value_of(&[dtx(tx, meta("tesSUCCESS", nodes))]);
        assert_eq!(v, LedgerValue::default());
    }

    #[test]
    fn lp_token_transfer_is_not_an_amm_fill() {
        // The AMM issues its LP token, so on those lines it is the issuer, not a holder.
        let deposit = dtx(
            json!({ "TransactionType": "AMMDeposit", "Account": CAROL }),
            meta("tesSUCCESS", vec![amm_root("1", "2")]),
        );
        let lp = "03AABBCCDDEEFF00112233445566778899AABBCC";
        let transfer = dtx(
            payment(
                ALICE,
                BOB,
                json!({ "currency": lp, "issuer": AMM, "value": "5" }),
            ),
            meta(
                "tesSUCCESS",
                vec![
                    line(ALICE, AMM, lp, "10", "5"),
                    line(AMM, BOB, lp, "-1", "-6"),
                ],
            ),
        );
        let v = value_of(&[deposit, transfer]);
        assert_eq!(v.traded_unpriced, 0);
        assert_eq!(v.paid_unpriced, 1);
    }

    #[test]
    fn amm_found_by_trust_line_flag() {
        // A token/token pool's AccountRoot is not in the metadata; its lines carry lsfAMMNode.
        let mut a = line(AMM, ISSUER, "USD", "100", "90");
        let mut b = line(ISSUER, AMM, "EUR", "-50", "-55");
        a["ModifiedNode"]["FinalFields"]["Flags"] = json!(LSF_AMM_NODE);
        b["ModifiedNode"]["FinalFields"]["Flags"] = json!(LSF_AMM_NODE);
        let tx = json!({ "TransactionType": "OfferCreate", "Account": ALICE });
        let v = value_of(&[dtx(tx, meta("tesSUCCESS", vec![a, b]))]);
        assert_eq!(v.traded_unpriced, 1);
    }

    #[test]
    fn token_token_fill_is_unpriced() {
        let tx = json!({ "TransactionType": "OfferCreate", "Account": ALICE });
        let nodes = vec![offer(
            "DeletedNode",
            CAROL,
            (tok("USD", "10"), tok("EUR", "20")),
            (tok("USD", "0"), tok("EUR", "0")),
        )];
        let v = value_of(&[dtx(tx, meta("tesSUCCESS", nodes))]);
        assert_eq!(v.traded_unpriced, 1);
        assert_eq!(v.traded_xrp_drops, 0);
        assert!(close(v.traded_rlusd, 0.0));
    }

    #[test]
    fn rlusd_hex_currency_is_priced() {
        let tx = json!({ "TransactionType": "OfferCreate", "Account": ALICE });
        let text = json!({ "currency": "RLUSD", "issuer": RLUSD_ISSUER, "value": "3" });
        let text_after = json!({ "currency": "RLUSD", "issuer": RLUSD_ISSUER, "value": "1" });
        let wrong = json!({ "currency": RLUSD_HEX, "issuer": ISSUER, "value": "9" });
        let wrong_after = json!({ "currency": RLUSD_HEX, "issuer": ISSUER, "value": "0" });
        let nodes = vec![
            offer(
                "ModifiedNode",
                CAROL,
                (rlusd("10"), tok("USD", "10")),
                (rlusd("4"), tok("USD", "4")),
            ),
            offer(
                "ModifiedNode",
                DAVE,
                (text, tok("USD", "3")),
                (text_after, tok("USD", "1")),
            ),
            offer(
                "ModifiedNode",
                BOB,
                (wrong, tok("USD", "9")),
                (wrong_after, tok("USD", "0")),
            ),
        ];
        let v = value_of(&[dtx(tx, meta("tesSUCCESS", nodes))]);
        assert!(close(v.traded_rlusd, 8.0), "{}", v.traded_rlusd);
        assert_eq!(v.traded_unpriced, 1, "wrong issuer is not RLUSD");
    }

    #[test]
    fn dust_xrp_rlusd_fill_gives_no_sample() {
        let tx = json!({ "TransactionType": "OfferCreate", "Account": ALICE });
        let nodes = vec![offer(
            "ModifiedNode",
            CAROL,
            (json!("1500000"), rlusd("1")),
            (json!("1000000"), rlusd("0.62")),
        )];
        let v = value_of(&[dtx(tx, meta("tesSUCCESS", nodes))]);
        assert_eq!(v.traded_xrp_drops, 500_000);
        assert!(v.prices.is_empty());
    }

    #[test]
    fn multi_hop_counts_each_fill_once() {
        // The AMM's AccountRoot shows up only in another transaction of the same ledger.
        let deposit = dtx(
            json!({ "TransactionType": "AMMDeposit", "Account": DAVE }),
            meta("tesSUCCESS", vec![amm_root("1", "2")]),
        );
        let nodes = vec![
            offer(
                "ModifiedNode",
                CAROL,
                (tok("EUR", "10"), tok("USD", "10")),
                (tok("EUR", "5"), tok("USD", "5")),
            ),
            offer(
                "DeletedNode",
                DAVE,
                (tok("GBP", "4"), tok("EUR", "5")),
                (tok("GBP", "0"), tok("EUR", "0")),
            ),
            line(AMM, ISSUER, "JPY", "1000", "1500"),
            line(AMM, ISSUER, "GBP", "100", "96"),
        ];
        let pay = dtx(
            payment(ALICE, BOB, tok("JPY", "500")),
            meta("tesSUCCESS", nodes),
        );
        let v = value_of(&[deposit, pay]);
        assert_eq!(v.paid_unpriced, 1);
        assert_eq!(v.traded_unpriced, 3);
    }

    #[test]
    fn x402_needs_tag_and_memo() {
        let mark = "{\"scheme\":\"t54-xrpl-x402\"}";
        let mut tag_only = payment(ALICE, BOB, rlusd("0.001"));
        tag_only["SourceTag"] = json!(X402_SOURCE_TAG);
        let mut memo_only = payment(ALICE, BOB, rlusd("0.001"));
        memo_only["Memos"] = memo(mark);
        let mut both = payment(CAROL, DAVE, rlusd("0.001"));
        both["SourceTag"] = json!(X402_SOURCE_TAG);
        both["Memos"] = memo(mark);
        both["hash"] = json!("BOTH");
        let v = value_of(&[
            dtx(tag_only, meta("tesSUCCESS", vec![])),
            dtx(memo_only, meta("tesSUCCESS", vec![])),
            dtx(both, meta("tesSUCCESS", vec![])),
        ]);
        assert!(close(v.paid_rlusd, 0.003));
        assert_eq!(
            v.x402,
            [X402Payment {
                hash: "BOTH".into(),
                payer: CAROL.into(),
                payee: DAVE.into(),
                xrp_drops: 0,
                rlusd: 0.001,
                unpriced: false,
            }]
        );
    }

    #[test]
    fn x402_to_self_is_not_x402() {
        let mut p = payment(ALICE, ALICE, rlusd("0.001"));
        p["SourceTag"] = json!(X402_SOURCE_TAG);
        p["Memos"] = memo("t54-xrpl-x402");
        let v = value_of(&[dtx(p, meta("tesSUCCESS", vec![]))]);
        assert!(v.x402.is_empty());
        assert!(close(v.paid_rlusd, 0.0));
    }

    // ---------- by token and pair ----------

    fn key(currency: &str, issuer: &str) -> TokenKey {
        TokenKey {
            currency: currency.into(),
            issuer: issuer.into(),
        }
    }

    fn xrp_key() -> TokenKey {
        key("XRP", "")
    }

    fn rlusd_key() -> TokenKey {
        key(RLUSD_HEX, RLUSD_ISSUER)
    }

    fn is_xrp(k: &TokenKey) -> bool {
        *k == xrp_key()
    }

    /// The Global Constraints consistency between the token and pair vectors and the totals.
    fn assert_consistent(v: &LedgerValue) {
        let paid_xrp: f64 = v
            .paid_tokens
            .iter()
            .filter(|p| is_xrp(&p.token))
            .map(|p| p.amount)
            .sum();
        assert_eq!(paid_xrp as u64, v.paid_xrp_drops);
        let paid_rlusd: f64 = v
            .paid_tokens
            .iter()
            .filter(|p| p.token == rlusd_key())
            .map(|p| p.amount)
            .sum();
        assert!(
            close(paid_rlusd, v.paid_rlusd),
            "{paid_rlusd} {}",
            v.paid_rlusd
        );
        let other: u32 = v
            .paid_tokens
            .iter()
            .filter(|p| !is_xrp(&p.token) && p.token != rlusd_key())
            .map(|p| p.payments)
            .sum();
        assert_eq!(other, v.paid_unpriced);

        let xrp: u64 = v.pairs.iter().map(|p| p.xrp_drops).sum();
        assert_eq!(xrp, v.traded_xrp_drops);
        let rlusd: f64 = v
            .pairs
            .iter()
            .filter(|p| !is_xrp(&p.a))
            .map(|p| p.rlusd)
            .sum();
        assert!(close(rlusd, v.traded_rlusd), "{rlusd} {}", v.traded_rlusd);
        let unpriced: u32 = v.pairs.iter().map(|p| p.unpriced).sum();
        assert_eq!(unpriced, v.traded_unpriced);
        // One row per key, each key in pair order.
        for (i, p) in v.pairs.iter().enumerate() {
            assert!(pair_order(&p.a, &p.b).is_le(), "{p:?}");
            assert!(v.pairs[..i].iter().all(|q| (&q.a, &q.b) != (&p.a, &p.b)));
        }
        for (i, p) in v.paid_tokens.iter().enumerate() {
            assert!(v.paid_tokens[..i].iter().all(|q| q.token != p.token));
        }
    }

    #[test]
    fn paid_tokens_match_paid_totals() {
        for seq in [109005196, 109005197] {
            let v = extract(&ledger(seq)).value;
            assert!(!v.paid_tokens.is_empty());
            assert_consistent(&v);
        }
        let v = extract(&ledger(109005196)).value;
        let x = v.paid_tokens.iter().find(|p| is_xrp(&p.token)).unwrap();
        assert!(close(x.amount, 75_749_750.0), "{x:?}");
    }

    #[test]
    fn pairs_match_traded_totals() {
        for seq in [109005196, 109005197] {
            let v = extract(&ledger(seq)).value;
            assert!(!v.pairs.is_empty());
            assert_consistent(&v);
        }
        let v = extract(&ledger(109005196)).value;
        let fills: u32 = v.pairs.iter().map(|p| p.fills).sum();
        assert!(fills >= v.prices.len() as u32 + v.traded_unpriced);
        let xrp_rlusd = v
            .pairs
            .iter()
            .find(|p| is_xrp(&p.a) && p.b == rlusd_key())
            .unwrap();
        assert!(xrp_rlusd.fills >= 8, "{xrp_rlusd:?}");
        // RLUSD fills are XRP prices, not token samples.
        assert!(v.token_prices.iter().all(|s| s.token != rlusd_key()));
    }

    #[test]
    fn copycat_rlusd_is_its_own_token() {
        let fake = json!({ "currency": RLUSD_HEX, "issuer": ISSUER, "value": "7" });
        let text = json!({ "currency": "RLUSD", "issuer": RLUSD_ISSUER, "value": "2" });
        let v = value_of(&[
            dtx(payment(ALICE, BOB, fake), meta("tesSUCCESS", vec![])),
            dtx(payment(ALICE, BOB, rlusd("1")), meta("tesSUCCESS", vec![])),
            dtx(payment(ALICE, BOB, text), meta("tesSUCCESS", vec![])),
        ]);
        assert_eq!(
            v.paid_tokens,
            [
                PaidToken {
                    token: key(RLUSD_HEX, ISSUER),
                    payments: 1,
                    amount: 7.0
                },
                PaidToken {
                    token: rlusd_key(),
                    payments: 2,
                    amount: 3.0
                },
            ]
        );
        assert_consistent(&v);
    }

    #[test]
    fn pair_key_is_ordered() {
        let tx = json!({ "TransactionType": "OfferCreate", "Account": ALICE });
        let nodes = vec![
            // USD/XRP then XRP/USD: one XRP/USD row.
            offer(
                "ModifiedNode",
                CAROL,
                (tok("USD", "10"), json!("10000000")),
                (tok("USD", "5"), json!("5000000")),
            ),
            offer(
                "ModifiedNode",
                DAVE,
                (json!("3000000"), tok("USD", "3")),
                (json!("1000000"), tok("USD", "1")),
            ),
            // EUR/RLUSD then RLUSD/EUR: one RLUSD/EUR row.
            offer(
                "ModifiedNode",
                CAROL,
                (tok("EUR", "4"), rlusd("4")),
                (tok("EUR", "2"), rlusd("2")),
            ),
            offer(
                "ModifiedNode",
                DAVE,
                (rlusd("3"), tok("EUR", "3")),
                (rlusd("2"), tok("EUR", "2")),
            ),
            // USD/EUR then EUR/USD: one EUR/USD row.
            offer(
                "ModifiedNode",
                CAROL,
                (tok("USD", "4"), tok("EUR", "4")),
                (tok("USD", "2"), tok("EUR", "2")),
            ),
            offer(
                "ModifiedNode",
                DAVE,
                (tok("EUR", "3"), tok("USD", "3")),
                (tok("EUR", "1"), tok("USD", "1")),
            ),
        ];
        let v = value_of(&[dtx(tx, meta("tesSUCCESS", nodes))]);
        assert_eq!(
            v.pairs,
            [
                PairFills {
                    a: xrp_key(),
                    b: key("USD", ISSUER),
                    fills: 2,
                    xrp_drops: 7_000_000,
                    rlusd: 0.0,
                    unpriced: 0
                },
                PairFills {
                    a: rlusd_key(),
                    b: key("EUR", ISSUER),
                    fills: 2,
                    xrp_drops: 0,
                    rlusd: 3.0,
                    unpriced: 0
                },
                PairFills {
                    a: key("EUR", ISSUER),
                    b: key("USD", ISSUER),
                    fills: 2,
                    xrp_drops: 0,
                    rlusd: 0.0,
                    unpriced: 2
                },
            ]
        );
        assert_consistent(&v);
    }

    #[test]
    fn multi_hop_pairs_once() {
        let deposit = dtx(
            json!({ "TransactionType": "AMMDeposit", "Account": DAVE }),
            meta("tesSUCCESS", vec![amm_root("1", "2")]),
        );
        let nodes = vec![
            offer(
                "ModifiedNode",
                CAROL,
                (tok("EUR", "10"), tok("USD", "10")),
                (tok("EUR", "5"), tok("USD", "5")),
            ),
            offer(
                "DeletedNode",
                DAVE,
                (tok("GBP", "4"), tok("EUR", "5")),
                (tok("GBP", "0"), tok("EUR", "0")),
            ),
            line(AMM, ISSUER, "JPY", "1000", "1500"),
            line(AMM, ISSUER, "GBP", "100", "96"),
        ];
        let pay = dtx(
            payment(ALICE, BOB, tok("JPY", "500")),
            meta("tesSUCCESS", nodes),
        );
        let v = value_of(&[deposit, pay]);
        assert_eq!(
            v.paid_tokens,
            [PaidToken {
                token: key("JPY", ISSUER),
                payments: 1,
                amount: 500.0
            }]
        );
        let mut keys: Vec<(String, String, u32)> = v
            .pairs
            .iter()
            .map(|p| (p.a.currency.clone(), p.b.currency.clone(), p.fills))
            .collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                ("EUR".into(), "GBP".into(), 1),
                ("EUR".into(), "USD".into(), 1),
                ("GBP".into(), "JPY".into(), 1),
            ]
        );
        assert_consistent(&v);
    }

    #[test]
    fn token_sample_needs_one_xrp() {
        let tx = json!({ "TransactionType": "OfferCreate", "Account": ALICE });
        let small = vec![offer(
            "ModifiedNode",
            CAROL,
            (json!("1500000"), tok("SOL", "10")),
            (json!("1000000"), tok("SOL", "9")),
        )];
        let v = value_of(&[dtx(tx.clone(), meta("tesSUCCESS", small))]);
        assert_eq!(v.traded_xrp_drops, 500_000);
        assert!(v.token_prices.is_empty(), "{:?}", v.token_prices);

        let big = vec![offer(
            "ModifiedNode",
            CAROL,
            (tok("SOL", "10"), json!("5000000")),
            (tok("SOL", "6"), json!("3000000")),
        )];
        let v = value_of(&[dtx(tx, meta("tesSUCCESS", big))]);
        assert_eq!(
            v.token_prices,
            [TokenSample {
                token: key("SOL", ISSUER),
                xrp_per_unit: 0.5,
                xrp_drops: 2_000_000
            }]
        );
        assert!(v.prices.is_empty());
    }

    #[test]
    fn token_sample_from_amm_swap() {
        let tx = json!({ "TransactionType": "OfferCreate", "Account": ALICE });
        let nodes = vec![
            amm_root("100000000", "104000000"),
            line(ISSUER, AMM, "SOL", "-100", "-92"),
        ];
        let v = value_of(&[dtx(tx, meta("tesSUCCESS", nodes))]);
        assert_eq!(
            v.token_prices,
            [TokenSample {
                token: key("SOL", ISSUER),
                xrp_per_unit: 0.5,
                xrp_drops: 4_000_000
            }]
        );
        assert_eq!(v.pairs.len(), 1);
        assert_eq!(
            (&v.pairs[0].a, &v.pairs[0].b),
            (&xrp_key(), &key("SOL", ISSUER))
        );
    }

    #[test]
    fn rlusd_fill_is_not_a_token_sample() {
        let tx = json!({ "TransactionType": "OfferCreate", "Account": ALICE });
        let nodes = vec![offer(
            "ModifiedNode",
            CAROL,
            (json!("10000000"), rlusd("8")),
            (json!("5000000"), rlusd("4.2")),
        )];
        let v = value_of(&[dtx(tx, meta("tesSUCCESS", nodes))]);
        assert_eq!(v.prices.len(), 1);
        assert!(v.token_prices.is_empty(), "{:?}", v.token_prices);
        assert_eq!(v.pairs.len(), 1);
        assert!(close(v.pairs[0].rlusd, 3.8), "{:?}", v.pairs);
    }

    #[test]
    fn mpt_payment_keyed_by_issuance_id() {
        let id = "0000012FFD9EE5DA93AC614B4DB94D7E0FCE415CA51BED47";
        let amount = json!({ "mpt_issuance_id": id, "value": "250" });
        let v = value_of(&[dtx(payment(ALICE, BOB, amount), meta("tesSUCCESS", vec![]))]);
        assert_eq!(
            v.paid_tokens,
            [PaidToken {
                token: key(id, ""),
                payments: 1,
                amount: 250.0
            }]
        );
        assert_eq!(v.paid_unpriced, 1);
        assert_consistent(&v);
    }

    #[test]
    fn unparseable_amount_counts_payment_with_zero() {
        let v = value_of(&[
            dtx(
                payment(ALICE, BOB, tok("USD", "abc")),
                meta("tesSUCCESS", vec![]),
            ),
            dtx(
                payment(ALICE, BOB, json!("xyz")),
                meta("tesSUCCESS", vec![]),
            ),
        ]);
        assert_eq!(
            v.paid_tokens,
            [
                PaidToken {
                    token: key("USD", ISSUER),
                    payments: 1,
                    amount: 0.0
                },
                PaidToken {
                    token: xrp_key(),
                    payments: 1,
                    amount: 0.0
                },
            ]
        );
        assert_consistent(&v);
    }

    #[test]
    fn label_readable_hex_decodes() {
        assert_eq!(
            token_label("534F4C4F00000000000000000000000000000000"),
            "SOLO"
        );
        assert_eq!(token_label(RLUSD_HEX), "RLUSD");
        assert_eq!(token_label("XRP"), "XRP");
    }

    #[test]
    fn label_unreadable_is_unknown() {
        // Non-ASCII bytes.
        assert_eq!(
            token_label("E282AC0000000000000000000000000000000000"),
            "UNKNOWN"
        );
        // Control characters, in hex and as text.
        assert_eq!(
            token_label("0353414E44000000000000000000000000000000"),
            "UNKNOWN"
        );
        assert_eq!(token_label("US\u{7}"), "UNKNOWN");
        assert_eq!(token_label("A\nB"), "UNKNOWN");
        // 21 printable characters (a 40-hex code holds at most 20, so only as text).
        assert_eq!(token_label("ABCDEFGHIJKLMNOPQRSTU"), "UNKNOWN");
        assert_eq!(
            token_label(&hex::encode_upper("ABCDEFGHIJKLMNOPQRST")),
            "ABCDEFGHIJKLMNOPQRST"
        );
        // All zeros, blank, empty and an MPT issuance id.
        assert_eq!(token_label(&"0".repeat(40)), "UNKNOWN");
        assert_eq!(
            token_label(&format!("{:0<40}", hex::encode_upper("   "))),
            "UNKNOWN"
        );
        assert_eq!(token_label(""), "UNKNOWN");
        assert_eq!(
            token_label("0000012FFD9EE5DA93AC614B4DB94D7E0FCE415CA51BED47"),
            "UNKNOWN"
        );
    }

    #[test]
    fn label_three_letter_passes() {
        assert_eq!(token_label("USD"), "USD");
        assert_eq!(token_label("EUR"), "EUR");
        assert_eq!(token_label(" ZZ"), "ZZ");
    }
}
