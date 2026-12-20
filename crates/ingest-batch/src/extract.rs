//! Pulls Batch transactions, their inner transactions and outcomes out of one logged ledger.

use ingest_log::LedgerRecord;
use ingest_process::decode::{decode, DecodedTx};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};

/// How a batch's inner transactions are applied (from the four batch mode flag bits).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    AllOrNothing,
    OnlyOne,
    UntilFailure,
    Independent,
    Unknown,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::AllOrNothing => "all_or_nothing",
            Mode::OnlyOne => "only_one",
            Mode::UntilFailure => "until_failure",
            Mode::Independent => "independent",
            Mode::Unknown => "unknown",
        }
    }

    /// Maps `Flags`: only the four mode bits count, and exactly one must be set.
    pub fn from_flags(flags: u32) -> Mode {
        match flags & 0x000F_0000 {
            0x0001_0000 => Mode::AllOrNothing,
            0x0002_0000 => Mode::OnlyOne,
            0x0004_0000 => Mode::UntilFailure,
            0x0008_0000 => Mode::Independent,
            _ => Mode::Unknown,
        }
    }
}

/// How many inner transactions took effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    All,
    Partial,
    None,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::All => "all",
            Outcome::Partial => "partial",
            Outcome::None => "none",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InnerTx {
    pub pos: u32,
    pub hash: String,
    pub tx_type: String,
    pub account: String,
    pub applied: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchRow {
    pub hash: String,
    pub ledger_seq: u32,
    pub tx_index: u32,
    pub close_time: u32,
    pub sender: String,
    pub trader: String,
    pub mode: Mode,
    pub outcome: Outcome,
    pub n_inner: u32,
    pub n_applied: u32,
    pub n_accounts: u32,
    pub fee_drops: u64,
    pub pattern: String,
    pub assets: Vec<String>,
    pub inner: Vec<InnerTx>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LedgerBatches {
    pub batches: Vec<BatchRow>,
    /// `(tx_index, hash, error)` for transactions that could not be decoded.
    pub decode_errors: Vec<(u32, String, String)>,
}

const AMOUNT_FIELDS: [&str; 5] = ["Amount", "SendMax", "DeliverMin", "TakerPays", "TakerGets"];

/// Extracts every Batch transaction in the ledger. Outcome comes from the inner transactions
/// only: a batch counts as applied by the transactions in this ledger that name it as parent.
pub fn extract(ledger: &LedgerRecord) -> LedgerBatches {
    let mut out = LedgerBatches::default();
    let mut decoded: Vec<(u32, String, DecodedTx)> = Vec::new();
    for tx in &ledger.txs {
        match decode(tx) {
            Ok(d) => decoded.push((tx.index, tx.hash.to_ascii_uppercase(), d)),
            Err(e) => out.decode_errors.push((tx.index, tx.hash.clone(), e)),
        }
    }

    // Applied inner transactions, grouped by the batch they name as parent.
    let mut applied: HashMap<String, Vec<(&str, &DecodedTx)>> = HashMap::new();
    for (_, hash, d) in &decoded {
        if let Some(parent) = d.meta_json.get("ParentBatchID").and_then(Value::as_str) {
            applied
                .entry(parent.to_ascii_uppercase())
                .or_default()
                .push((hash, d));
        }
    }

    for (index, hash, d) in &decoded {
        if d.tx_type != "Batch" {
            continue;
        }
        let tx_blob = ledger
            .txs
            .iter()
            .find(|t| t.index == *index)
            .map(|t| t.tx_blob.as_str())
            .unwrap_or_default();
        match build_row(ledger, *index, hash, d, tx_blob, applied.get(hash)) {
            Ok(row) => out.batches.push(row),
            Err(e) => out.decode_errors.push((*index, hash.clone(), e)),
        }
    }
    out
}

fn build_row(
    ledger: &LedgerRecord,
    index: u32,
    hash: &str,
    d: &DecodedTx,
    tx_blob: &str,
    applied: Option<&Vec<(&str, &DecodedTx)>>,
) -> Result<BatchRow, String> {
    let sender = d.account.clone().ok_or("batch has no Account")?;
    let applied = applied.map(Vec::as_slice).unwrap_or_default();
    let inner_json: Vec<&Value> = d
        .tx_json
        .get("RawTransactions")
        .and_then(Value::as_array)
        .ok_or("batch has no RawTransactions")?
        .iter()
        .map(|w| w.get("RawTransaction").unwrap_or(w))
        .collect();
    let inner_ids = inner_ids(tx_blob)?;
    if inner_ids.len() != inner_json.len() {
        return Err(format!(
            "{} inner ids for {} inner transactions",
            inner_ids.len(),
            inner_json.len()
        ));
    }

    let applied_ids: HashSet<&str> = applied.iter().map(|(h, _)| *h).collect();
    let mut inner = Vec::with_capacity(inner_json.len());
    let mut assets = BTreeSet::new();
    for (pos, (json, id)) in inner_json.iter().zip(inner_ids).enumerate() {
        for f in AMOUNT_FIELDS {
            if let Some(key) = json.get(f).and_then(asset_key) {
                assets.insert(key);
            }
        }
        inner.push(InnerTx {
            pos: pos as u32,
            applied: applied_ids.contains(id.as_str()),
            hash: id,
            tx_type: json
                .get("TransactionType")
                .and_then(Value::as_str)
                .unwrap_or("Unknown")
                .to_owned(),
            account: json
                .get("Account")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        });
    }

    let n_inner = inner.len() as u32;
    let n_applied = applied.len() as u32;
    let outcome = if n_applied == 0 {
        Outcome::None
    } else if n_applied >= n_inner {
        Outcome::All
    } else {
        Outcome::Partial
    };
    let accounts: BTreeSet<&str> = std::iter::once(sender.as_str())
        .chain(inner.iter().map(|i| i.account.as_str()))
        .collect();
    let n_accounts = accounts.len() as u32;
    let flags = d.tx_json.get("Flags").and_then(Value::as_u64).unwrap_or(0) as u32;
    Ok(BatchRow {
        hash: hash.to_owned(),
        ledger_seq: ledger.seq,
        tx_index: index,
        close_time: ledger.close_time,
        trader: trader(&sender, &inner),
        sender,
        mode: Mode::from_flags(flags),
        outcome,
        n_inner,
        n_applied,
        n_accounts,
        fee_drops: d.fee_drops.unwrap_or(0),
        pattern: inner
            .iter()
            .map(|i| i.tx_type.as_str())
            .collect::<Vec<_>>()
            .join(" + "),
        assets: assets.into_iter().collect(),
        inner,
    })
}

/// Transaction ids of the inner transactions, in order, from the batch's own blob.
fn inner_ids(tx_blob: &str) -> Result<Vec<String>, String> {
    let bytes = hex::decode(tx_blob).map_err(|e| format!("tx_blob hex: {e}"))?;
    let obj = xrpl_codec::deserialize(&bytes).map_err(|e| format!("tx: {e}"))?;
    let Some(xrpl_codec::STValue::Array(arr)) = obj.get(&xrpl_codec::sf::RAW_TRANSACTIONS) else {
        return Err("no RawTransactions array".into());
    };
    arr.0
        .iter()
        .map(|(_, o)| {
            xrpl_codec::transaction_id(o)
                .map(|h| hex::encode_upper(h.0))
                .map_err(|e| format!("inner id: {e}"))
        })
        .collect()
}

/// The inner account with the most inner transactions other than the sender (ties: first);
/// the sender when every inner transaction is theirs.
fn trader(sender: &str, inner: &[InnerTx]) -> String {
    let mut order: Vec<&str> = Vec::new();
    let mut counts: HashMap<&str, u32> = HashMap::new();
    for i in inner.iter().filter(|i| i.account != sender) {
        let c = counts.entry(i.account.as_str()).or_insert(0);
        if *c == 0 {
            order.push(i.account.as_str());
        }
        *c += 1;
    }
    let mut best: Option<(&str, u32)> = None;
    for a in order {
        if best.is_none_or(|(_, n)| counts[a] > n) {
            best = Some((a, counts[a]));
        }
    }
    best.map_or_else(|| sender.to_owned(), |(a, _)| a.to_owned())
}

/// Asset key of one JSON amount: `XRP`, `<code>.<issuer>` or `MPT:<issuance id>`.
fn asset_key(v: &Value) -> Option<String> {
    match v {
        Value::String(_) => Some("XRP".to_owned()),
        Value::Object(o) => {
            if let Some(id) = o.get("mpt_issuance_id").and_then(Value::as_str) {
                return Some(format!("MPT:{id}"));
            }
            let code = o.get("currency").and_then(Value::as_str)?;
            let issuer = o.get("issuer").and_then(Value::as_str)?;
            Some(format!("{}.{issuer}", currency_text(code)))
        }
        _ => None,
    }
}

/// A 40-hex currency code as text when it is printable ASCII (trailing zero bytes trimmed),
/// otherwise the hex unchanged. Text with `/` or `.` stays hex too: those separate the parts
/// of asset keys and pair keys. Other codes pass through.
fn currency_text(code: &str) -> String {
    if code.len() == 40 && code.bytes().all(|b| b.is_ascii_hexdigit()) {
        if let Ok(bytes) = hex::decode(code) {
            let end = bytes.iter().rposition(|b| *b != 0).map_or(0, |p| p + 1);
            let t = &bytes[..end];
            if !t.is_empty()
                && t.iter()
                    .all(|b| (0x20..0x7f).contains(b) && *b != b'/' && *b != b'.')
            {
                return String::from_utf8_lossy(t).into_owned();
            }
        }
        return code.to_ascii_uppercase();
    }
    code.to_owned()
}

/// Short label for an asset key: the currency without its issuer (`RLUSD.rMxC...` is `RLUSD`).
pub fn display_asset(asset: &str) -> String {
    if let Some(id) = asset.strip_prefix("MPT:") {
        return format!("MPT:{}…", id.chars().take(8).collect::<String>());
    }
    let code = asset.split('.').next().unwrap_or(asset);
    if code.len() == 40 && code.bytes().all(|b| b.is_ascii_hexdigit()) {
        return format!("{}…", &code[..8]);
    }
    code.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ingest_log::Record;

    fn ledgers() -> Vec<LedgerRecord> {
        include_str!("../tests/fixtures/ledgers-109005196-7.jsonl")
            .lines()
            .map(|l| match serde_json::from_str::<Record>(l).unwrap() {
                Record::Ledger(l) => l,
                other => panic!("not a ledger: {other:?}"),
            })
            .collect()
    }

    fn ledger(seq: u32) -> LedgerRecord {
        ledgers().into_iter().find(|l| l.seq == seq).unwrap()
    }

    fn batch(seq: u32, prefix: &str) -> BatchRow {
        extract(&ledger(seq))
            .batches
            .into_iter()
            .find(|b| b.hash.starts_with(prefix))
            .unwrap_or_else(|| panic!("no batch {prefix}"))
    }

    #[test]
    fn all_or_nothing_applied() {
        let b = batch(109005196, "D31729AB");
        assert_eq!(b.mode, Mode::AllOrNothing);
        assert_eq!(b.mode.as_str(), "all_or_nothing");
        assert_eq!(b.outcome, Outcome::All);
        assert_eq!((b.n_inner, b.n_applied, b.n_accounts), (2, 2, 2));
        assert_eq!(b.sender, "rnpmsWN6DrskYBcohTPCDVM2mQQmwPz8kh");
        assert_eq!(b.trader, "rDa1rMpo4VeWZJwZqVP7792aByrrqkxSFN");
        assert_eq!(b.fee_drops, 50);
        assert_eq!(b.pattern, "Payment + Payment");
        assert_eq!(
            b.assets,
            ["RLUSD.rMxCKbEDwqr76QuheSUMdEGf4B9xJ8m5De", "XRP"]
        );
        assert!(b.inner.iter().all(|i| i.applied));
        let mut hashes: Vec<&str> = b.inner.iter().map(|i| &i.hash[..8]).collect();
        hashes.sort();
        assert_eq!(hashes, ["4A88A1A1", "F759F705"]);
    }

    #[test]
    fn all_or_nothing_none() {
        let b = batch(109005196, "12EFE1AA");
        assert_eq!(b.outcome, Outcome::None);
        assert_eq!(b.n_applied, 0);
        assert_eq!(b.sender, "rtabXG3LVRixr5umgbt1nkv4BwYa2GayJ");
        assert_eq!(b.trader, "rDa1rMpo4VeWZJwZqVP7792aByrrqkxSFN");
        assert!(b.inner.iter().all(|i| !i.applied));
    }

    #[test]
    fn single_account() {
        let b = batch(109005196, "0C623A39");
        assert_eq!(b.sender, "r9tcGwSyYPyUNT3SmiY5KEH7KgmFs8SGrz");
        assert_eq!(b.trader, b.sender);
        assert_eq!(b.n_accounts, 1);
        assert_eq!(b.fee_drops, 40);
        assert_eq!(b.assets, ["404.raHJ4Jz9PYk356wWaDMYw79B17iWtfsSMi", "XRP"]);
    }

    #[test]
    fn independent_eight() {
        let b = batch(109005196, "DCF0681B");
        assert_eq!(b.mode, Mode::Independent);
        assert_eq!((b.n_inner, b.n_applied), (8, 8));
        assert_eq!(b.trader, "rnt8PbBFT7idcLyj9PNgxjZi9Z1RiRX3QL");
        assert_eq!(b.fee_drops, 120);
        assert_eq!(b.pattern, ["OfferCreate"; 8].join(" + "));
        assert!(b.inner.iter().all(|i| i.applied));
    }

    #[test]
    fn partial_when_an_inner_tx_is_missing() {
        let mut l = ledger(109005196);
        let before = l.txs.len();
        l.txs.retain(|t| !t.hash.starts_with("EA187AEF"));
        assert_eq!(l.txs.len(), before - 1);
        let b = extract(&l)
            .batches
            .into_iter()
            .find(|b| b.hash.starts_with("DCF0681B"))
            .unwrap();
        assert_eq!(b.n_applied, 7);
        assert_eq!(b.outcome, Outcome::Partial);
        assert_eq!(b.inner.iter().filter(|i| i.applied).count(), 7);
    }

    #[test]
    fn ledger_counts() {
        for l in ledgers() {
            let n = l
                .txs
                .iter()
                .filter(|t| decode(t).is_ok_and(|d| d.tx_type == "Batch"))
                .count();
            let r = extract(&l);
            assert!(n > 0);
            assert_eq!(r.batches.len(), n);
            assert!(r.decode_errors.is_empty());
        }
    }

    #[test]
    fn non_ascii_hex_currency_stays_hex() {
        let code = "03930D02208264E2E40EC1B0C09E4DB96EE197B1";
        let v = serde_json::json!({"currency": code, "issuer": "rX", "value": "1"});
        let key = asset_key(&v).unwrap();
        assert_eq!(key, format!("{code}.rX"));
        assert_eq!(display_asset(&key), "03930D02…");
    }

    #[test]
    fn ascii_hex_currency_is_decoded() {
        let v = serde_json::json!({
            "currency": "524C555344000000000000000000000000000000",
            "issuer": "rX", "value": "1"
        });
        assert_eq!(asset_key(&v).unwrap(), "RLUSD.rX");
        assert_eq!(display_asset("RLUSD.rMxC"), "RLUSD");
        assert_eq!(display_asset("XRP"), "XRP");
    }

    #[test]
    fn hex_currency_with_separator_text_stays_hex() {
        // "A.B" and "A/B" decode to printable text but would break the `.` and ` / ` keys.
        for text in ["A.B", "A/B"] {
            let mut code = hex::encode_upper(text);
            code.push_str(&"0".repeat(40 - code.len()));
            let v = serde_json::json!({"currency": code, "issuer": "rX", "value": "1"});
            assert_eq!(asset_key(&v).unwrap(), format!("{code}.rX"), "{text}");
        }
    }

    #[test]
    fn mpt_amount_key_and_label() {
        let id = "0000012FFD9EE5DA93AC614B4DB94D7E0FCE415CA51BED47";
        let v = serde_json::json!({"mpt_issuance_id": id, "value": "100"});
        let key = asset_key(&v).unwrap();
        assert_eq!(key, format!("MPT:{id}"));
        assert_eq!(display_asset(&key), "MPT:0000012F…");
    }

    #[test]
    fn mode_flags() {
        for (flags, mode) in [
            (0x0001_0000, Mode::AllOrNothing),
            (0x0002_0000, Mode::OnlyOne),
            (0x0004_0000, Mode::UntilFailure),
            (0x0008_0000, Mode::Independent),
            (0x8001_0000, Mode::AllOrNothing),
            (0x8008_0000, Mode::Independent),
            (0x0003_0000, Mode::Unknown),
            (0, Mode::Unknown),
        ] {
            assert_eq!(Mode::from_flags(flags), mode, "{flags:#x}");
        }
    }
}
