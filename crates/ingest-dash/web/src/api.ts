// Types mirror crates/ingest-dash/src/model.rs and events.rs exactly.

export type Window = '1h' | '6h' | '24h';
export const WINDOWS: readonly Window[] = ['1h', '6h', '24h'];
export const WINDOW_SECS: Record<Window, number> = { '1h': 3600, '6h': 21_600, '24h': 86_400 };

export interface LedgerRow {
  seq: number;
  hash: string;
  /** Unix seconds. */
  close_time: number;
  tx_count: number;
  source: string;
}
export interface TypeCounts { tes: number; tec: number; other: number; fee_drops: number }
export interface SourceCounts { light: number; backfill: number; unknown: number }
export interface Bucket {
  t: number;
  by_type: Record<string, TypeCounts>;
  ledgers: SourceCounts;
  not_aggregated: number;
  expected: number;
}
export interface Totals {
  by_type: Record<string, TypeCounts>;
  txs: number;
  ledgers: number;
  txs_per_ledger: number;
  success_rate: number;
  /** Per hour of covered time; `null` when no time in the window is covered (never 0 for missing). */
  fees_per_hour_drops: number | null;
}
export interface Coverage {
  ledgers: SourceCounts;
  gaps: number;
  not_aggregated: number;
  earliest_seq: number | null;
  backfill_servers: (string | null)[];
}
export interface Snapshot {
  /** Stamped per response. */
  server_time: number;
  window: Window;
  bucket_secs: number;
  tip: LedgerRow | null;
  cadence: LedgerRow[];
  cadence_gaps: number[];
  avg_close_s: number | null;
  series: Bucket[];
  totals: Totals;
  coverage: Coverage;
}
/** SSE `ledger` data: the LedgerRow fields flattened, plus the server's minute bucket. */
export interface LedgerEvent extends LedgerRow { minute: Bucket }

// ---- runtime guards (used for the contract test) ----
type Rec = Record<string, unknown>;
const isRec = (v: unknown): v is Rec => typeof v === 'object' && v !== null && !Array.isArray(v);
const num = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const isArr = (v: unknown, f: (x: unknown) => boolean): boolean => Array.isArray(v) && v.every(f);
const isRow = (v: unknown): v is LedgerRow =>
  isRec(v) && num(v.seq) && typeof v.hash === 'string' && num(v.close_time) && num(v.tx_count) && typeof v.source === 'string';
const isTypeCounts = (v: unknown): boolean =>
  isRec(v) && num(v.tes) && num(v.tec) && num(v.other) && num(v.fee_drops);
const isSource = (v: unknown): boolean => isRec(v) && num(v.light) && num(v.backfill) && num(v.unknown);
const isTypeMap = (v: unknown): boolean => isRec(v) && Object.values(v).every(isTypeCounts);
export const isBucket = (v: unknown): v is Bucket =>
  isRec(v) && num(v.t) && isTypeMap(v.by_type) && isSource(v.ledgers) && num(v.not_aggregated) && num(v.expected);
const isTotals = (v: unknown): boolean =>
  isRec(v) && isTypeMap(v.by_type) && num(v.txs) && num(v.ledgers) && num(v.txs_per_ledger) &&
  num(v.success_rate) && (v.fees_per_hour_drops === null || num(v.fees_per_hour_drops));
const isCoverage = (v: unknown): boolean =>
  isRec(v) && isSource(v.ledgers) && num(v.gaps) && num(v.not_aggregated) &&
  (v.earliest_seq === null || num(v.earliest_seq)) &&
  isArr(v.backfill_servers, (s) => s === null || typeof s === 'string');

export function isSnapshot(v: unknown): v is Snapshot {
  return (
    isRec(v) &&
    num(v.server_time) &&
    (WINDOWS as readonly unknown[]).includes(v.window) &&
    num(v.bucket_secs) &&
    (v.tip === null || isRow(v.tip)) &&
    isArr(v.cadence, isRow) &&
    isArr(v.cadence_gaps, num) &&
    (v.avg_close_s === null || num(v.avg_close_s)) &&
    isArr(v.series, isBucket) &&
    isTotals(v.totals) &&
    isCoverage(v.coverage)
  );
}
export const isLedgerEvent = (v: unknown): v is LedgerEvent => isRec(v) && isRow(v) && isBucket(v.minute);

export async function fetchSnapshot(window: Window): Promise<Snapshot> {
  const r = await fetch(`/api/snapshot?window=${window}`);
  if (!r.ok) throw new Error(`snapshot ${r.status}`);
  const j: unknown = await r.json();
  if (!isSnapshot(j)) throw new Error('snapshot: unexpected shape');
  return j;
}

export interface EventHandlers {
  ledger(e: LedgerEvent): void;
  gap(seq: number): void;
  heartbeat(serverTime: number): void;
  resync(): void;
  open(): void;
  error(): void;
}

export const RECONNECT_MIN_MS = 1000;
export const RECONNECT_MAX_MS = 30_000;
const ES_CLOSED = 2;

/**
 * Opens `/api/events`. While the browser retries on its own (CONNECTING) nothing is done; when the
 * EventSource gives up (readyState CLOSED, e.g. a 503 at `--max-clients`) it is closed and a new
 * one is opened after 1 s doubling to 30 s, reset on `open`. Returns a closer.
 */
export function openEvents(h: EventHandlers): () => void {
  let es: EventSource | undefined;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let delay = RECONNECT_MIN_MS;
  let stopped = false;
  let outage = false;

  const connect = () => {
    timer = undefined;
    const cur = new EventSource('/api/events');
    es = cur;
    const on = (name: string, f: (d: Rec) => void) =>
      cur.addEventListener(name, (m) => {
        try {
          const d: unknown = JSON.parse((m as MessageEvent<string>).data);
          if (isRec(d)) f(d);
        } catch { /* malformed frame: ignore */ }
      });
    cur.addEventListener('open', () => {
      delay = RECONNECT_MIN_MS;
      h.open();
      // A new EventSource sends no Last-Event-ID, so missed ledgers cannot be replayed: refetch once.
      if (outage) { outage = false; h.resync(); }
    });
    cur.addEventListener('error', () => {
      outage = true;
      h.error();
      if (stopped || cur.readyState !== ES_CLOSED) return;
      cur.close();
      timer ??= setTimeout(connect, delay);
      delay = Math.min(delay * 2, RECONNECT_MAX_MS);
    });
    on('ledger', (d) => { if (isLedgerEvent(d)) h.ledger(d); });
    on('gap', (d) => { if (num(d.seq)) h.gap(d.seq); });
    on('heartbeat', (d) => { if (num(d.server_time)) h.heartbeat(d.server_time); });
    on('resync', () => h.resync());
  };
  connect();
  return () => {
    stopped = true;
    clearTimeout(timer);
    es?.close();
  };
}

// ---- Batch tab: mirrors crates/ingest-dash/src/batch.rs `query()` exactly ----

/** Batch-level share (outcome `all` or `partial` over batches); `null` when there are no batches. */
export type Share = number | null;
export interface BatchCoverage {
  first_ledger: number | null;
  last_ledger: number | null;
  ledgers_in_window: number;
  gap_ledgers: number;
  /** `ingest.sqlite` tip minus the stage's newest ledger; `null` when either is unknown. */
  lag_ledgers: number | null;
}
/** One covered bucket; buckets with no processed ledger are absent (a break, not zero). */
export interface BatchBucket { t: number; all: number; partial: number; none: number }
export interface BatchTotals {
  batches: number;
  applied_share: Share;
  fee_drops: number;
  wasted_fee_drops: number;
  senders: number;
  traders: number;
}
export interface PatternRow { pattern: string; count: number; applied_share: Share }
export interface TraderRow { trader: string; count: number; senders: number; applied_share: Share; fee_drops: number }
export interface PairRow { assets: string[]; label: string; count: number; applied_share: Share }
export interface BatchShape {
  mode: Record<string, number>;
  /** Keyed by the inner transaction count as a string. */
  n_inner: Record<string, number>;
  accounts: { single: number; multi: number };
}
export interface BatchData {
  running: true;
  window: Window;
  server_time: number;
  /** The window `[window_start, window_end)` in Unix seconds, anchored on the ingest tip. */
  window_start: number;
  window_end: number;
  coverage: BatchCoverage;
  series: BatchBucket[];
  totals: BatchTotals;
  patterns: PatternRow[];
  traders: TraderRow[];
  shape: BatchShape;
  pairs: PairRow[];
}
export interface BatchNotRunning { running: false; reason: string }
export type BatchReport = BatchData | BatchNotRunning;

const numOrNull = (v: unknown) => v === null || num(v);
const str = (v: unknown): v is string => typeof v === 'string';
const isNumMap = (v: unknown) => isRec(v) && Object.values(v).every(num);
const isBatchBucket = (v: unknown) => isRec(v) && num(v.t) && num(v.all) && num(v.partial) && num(v.none);
const isBatchCoverage = (v: unknown) =>
  isRec(v) && numOrNull(v.first_ledger) && numOrNull(v.last_ledger) && num(v.ledgers_in_window) &&
  num(v.gap_ledgers) && numOrNull(v.lag_ledgers);
const isBatchTotals = (v: unknown) =>
  isRec(v) && num(v.batches) && numOrNull(v.applied_share) && num(v.fee_drops) && num(v.wasted_fee_drops) &&
  num(v.senders) && num(v.traders);
const isPattern = (v: unknown) => isRec(v) && str(v.pattern) && num(v.count) && numOrNull(v.applied_share);
const isTrader = (v: unknown) =>
  isRec(v) && str(v.trader) && num(v.count) && num(v.senders) && numOrNull(v.applied_share) && num(v.fee_drops);
const isPair = (v: unknown) =>
  isRec(v) && isArr(v.assets, str) && str(v.label) && num(v.count) && numOrNull(v.applied_share);
const isShape = (v: unknown) =>
  isRec(v) && isNumMap(v.mode) && isNumMap(v.n_inner) && isRec(v.accounts) && num(v.accounts.single) && num(v.accounts.multi);

export function isBatchReport(v: unknown): v is BatchReport {
  if (!isRec(v)) return false;
  if (v.running === false) return str(v.reason);
  return (
    v.running === true &&
    (WINDOWS as readonly unknown[]).includes(v.window) &&
    num(v.server_time) &&
    num(v.window_start) &&
    num(v.window_end) &&
    isBatchCoverage(v.coverage) &&
    isArr(v.series, isBatchBucket) &&
    isBatchTotals(v.totals) &&
    isArr(v.patterns, isPattern) &&
    isArr(v.traders, isTrader) &&
    isShape(v.shape) &&
    isArr(v.pairs, isPair)
  );
}

export async function fetchBatch(window: Window): Promise<BatchReport> {
  const r = await fetch(`/api/batch?window=${window}`);
  if (!r.ok) throw new Error(`batch ${r.status}`);
  const j: unknown = await r.json();
  if (!isBatchReport(j)) throw new Error('batch: unexpected shape');
  return j;
}

// ---- Value KPIs: mirrors crates/ingest-dash/src/value.rs `query()` exactly ----

export interface ValueCoverage {
  first_ledger: number | null;
  last_ledger: number | null;
  /** Ledgers the value stage has a row for in the window. */
  ledgers_in_window: number;
  /** The ingest tip's seq minus the seq at the window's start; `null` when unknown. */
  expected_ledgers: number | null;
  /** `ingest.sqlite` tip minus the stage's newest ledger; `null` when either is unknown. */
  lag_ledgers: number | null;
}
export interface XrpPrice {
  /** RLUSD per XRP; `null` when there is no sample in or before the window. */
  value: number | null;
  samples: number;
  /** Unix seconds of the earlier sample used when the window has none; else `null`. */
  as_of: number | null;
}
export interface ValueMeasure {
  /** `null` when the window has XRP value and the price is unknown. */
  usd: number | null;
  typical_usd: number | null;
  /** In XRP and RLUSD. */
  xrp: number;
  rlusd: number;
  unpriced: number;
}
export interface X402Measure {
  payments: number;
  payers: number;
  payees: number;
  usd: number | null;
  xrp: number;
  rlusd: number;
  unpriced: number;
}
export interface ValueData {
  running: true;
  window: Window;
  window_start: number;
  window_end: number;
  coverage: ValueCoverage;
  xrp_price: XrpPrice;
  paid: ValueMeasure;
  traded: ValueMeasure;
  x402: X402Measure;
}
export interface ValueNotRunning { running: false; reason: string }
export type ValueReport = ValueData | ValueNotRunning;

const isValueCoverage = (v: unknown) =>
  isRec(v) && numOrNull(v.first_ledger) && numOrNull(v.last_ledger) && num(v.ledgers_in_window) &&
  numOrNull(v.expected_ledgers) && numOrNull(v.lag_ledgers);
const isPrice = (v: unknown) => isRec(v) && numOrNull(v.value) && num(v.samples) && numOrNull(v.as_of);
const isMeasure = (v: unknown) =>
  isRec(v) && numOrNull(v.usd) && numOrNull(v.typical_usd) && num(v.xrp) && num(v.rlusd) && num(v.unpriced);
const isX402 = (v: unknown) =>
  isRec(v) && num(v.payments) && num(v.payers) && num(v.payees) && numOrNull(v.usd) && num(v.xrp) &&
  num(v.rlusd) && num(v.unpriced);

export function isValueReport(v: unknown): v is ValueReport {
  if (!isRec(v)) return false;
  if (v.running === false) return str(v.reason);
  return (
    v.running === true &&
    (WINDOWS as readonly unknown[]).includes(v.window) &&
    num(v.window_start) &&
    num(v.window_end) &&
    isValueCoverage(v.coverage) &&
    isPrice(v.xrp_price) &&
    isMeasure(v.paid) &&
    isMeasure(v.traded) &&
    isX402(v.x402)
  );
}

export async function fetchValue(window: Window): Promise<ValueReport> {
  const r = await fetch(`/api/value?window=${window}`);
  if (!r.ok) throw new Error(`value ${r.status}`);
  const j: unknown = await r.json();
  if (!isValueReport(j)) throw new Error('value: unexpected shape');
  return j;
}

// ---- Value tab: mirrors crates/ingest-dash/src/value.rs `series_query()` exactly ----

/** One bucket's Paid or Traded, all at the window price. */
export interface ValueBucketMeasure {
  /** `null` when the bucket has XRP value and the window price is unknown. */
  usd: number | null;
  /** Median of the bucket's per-ledger USD, zero-value ledgers included. */
  typical_usd: number | null;
  unpriced: number;
}
/** One bucket with at least one value ledger; buckets without are absent (a break, not zero). */
export interface ValueBucket {
  /** Bucket start, Unix seconds. */
  t: number;
  /** Ledgers the value stage has a row for in the bucket. */
  ledgers: number;
  /** Ingest ledgers in the bucket (up to the stage's newest); `null` when unknown. */
  expected: number | null;
  paid: ValueBucketMeasure;
  traded: ValueBucketMeasure;
  /** The bucket's own XRP-volume-weighted median price (RLUSD per XRP), `null` without samples; `samples` counts trades. */
  price: { value: number | null; samples: number };
  x402: { payments: number; usd: number | null };
}
export interface ValueSeries {
  running: true;
  window: Window;
  window_start: number;
  window_end: number;
  bucket_secs: number;
  series: ValueBucket[];
}
export type ValueSeriesReport = ValueSeries | ValueNotRunning;

const isBucketMeasure = (v: unknown) => isRec(v) && numOrNull(v.usd) && numOrNull(v.typical_usd) && num(v.unpriced);
const isValueBucket = (v: unknown) =>
  isRec(v) && num(v.t) && num(v.ledgers) && numOrNull(v.expected) && isBucketMeasure(v.paid) &&
  isBucketMeasure(v.traded) && isRec(v.price) && numOrNull(v.price.value) && num(v.price.samples) &&
  isRec(v.x402) && num(v.x402.payments) && numOrNull(v.x402.usd);

export function isValueSeries(v: unknown): v is ValueSeries {
  return (
    isRec(v) &&
    v.running === true &&
    (WINDOWS as readonly unknown[]).includes(v.window) &&
    num(v.window_start) &&
    num(v.window_end) &&
    num(v.bucket_secs) &&
    isArr(v.series, isValueBucket)
  );
}
export const isValueSeriesReport = (v: unknown): v is ValueSeriesReport =>
  isRec(v) && v.running === false ? str(v.reason) : isValueSeries(v);

export async function fetchValueSeries(window: Window): Promise<ValueSeriesReport> {
  const r = await fetch(`/api/value/series?window=${window}`);
  if (!r.ok) throw new Error(`value series ${r.status}`);
  const j: unknown = await r.json();
  if (!isValueSeriesReport(j)) throw new Error('value series: unexpected shape');
  return j;
}

// ---- Value tab tables: mirrors crates/ingest-dash/src/value_tokens.rs `query()` exactly ----

/** A token: XRP is currency "XRP" with issuer ""; an MPT is its issuance id with issuer "". */
export interface TokenRef {
  currency: string;
  issuer: string;
  /** The decoded short name, "XRP", or "UNKNOWN" when the code does not read as one. */
  label: string;
}
export interface PaidTokenRow extends TokenRef {
  payments: number;
  /** `null` when the token is unpriced. */
  usd: number | null;
  /** Of the priced total of all rows (shown or not); `null` when unpriced. */
  share: number | null;
  /** Trades in the window that price the token; `null` for XRP and RLUSD. */
  priced_by: number | null;
}
export interface TradedPairRow {
  a: TokenRef;
  b: TokenRef;
  fills: number;
  usd: number | null;
  share: number | null;
}
export interface TokenTable<R> {
  /** Sum of all priced rows (top 10 or not); `null` when none is priced. */
  total_usd: number | null;
  /** Ordered, at most 10. */
  rows: R[];
}
export interface ValueTokens {
  running: true;
  window: Window;
  window_start: number;
  window_end: number;
  paid: TokenTable<PaidTokenRow>;
  traded: TokenTable<TradedPairRow>;
}
export type ValueTokensReport = ValueTokens | ValueNotRunning;

const isTokenRef = (v: unknown): boolean => isRec(v) && str(v.currency) && str(v.issuer) && str(v.label);
const isPaidTokenRow = (v: unknown) =>
  isRec(v) && isTokenRef(v) && num(v.payments) && numOrNull(v.usd) && numOrNull(v.share) && numOrNull(v.priced_by);
const isTradedPairRow = (v: unknown) =>
  isRec(v) && isTokenRef(v.a) && isTokenRef(v.b) && num(v.fills) && numOrNull(v.usd) && numOrNull(v.share);
const isTokenTable = (v: unknown, row: (x: unknown) => boolean) =>
  isRec(v) && numOrNull(v.total_usd) && isArr(v.rows, row);

export function isValueTokens(v: unknown): v is ValueTokens {
  return (
    isRec(v) &&
    v.running === true &&
    (WINDOWS as readonly unknown[]).includes(v.window) &&
    num(v.window_start) &&
    num(v.window_end) &&
    isTokenTable(v.paid, isPaidTokenRow) &&
    isTokenTable(v.traded, isTradedPairRow)
  );
}
export const isValueTokensReport = (v: unknown): v is ValueTokensReport =>
  isRec(v) && v.running === false ? str(v.reason) : isValueTokens(v);

export async function fetchValueTokens(window: Window): Promise<ValueTokensReport> {
  const r = await fetch(`/api/value/tokens?window=${window}`);
  if (!r.ok) throw new Error(`value tokens ${r.status}`);
  const j: unknown = await r.json();
  if (!isValueTokensReport(j)) throw new Error('value tokens: unexpected shape');
  return j;
}

// ---- Swaps tab: mirrors crates/ingest-dash/src/route.rs `query()` exactly ----

export interface RouteTokenRow extends TokenRef {
  succeeded: number;
  /** Failed swaps outside bursts. */
  other_failures: number;
  bursts: number;
  burst_failures: number;
}
/** Many accounts failing the same conversion within a few ledgers; only the part in the window. */
export interface RouteBurst {
  from: TokenRef;
  to: TokenRef;
  /** Close time of its first ledger, Unix seconds. */
  start: number;
  first_ledger: number;
  last_ledger: number;
  failures: number;
  accounts: number;
}
export interface RouteData {
  running: true;
  window: Window;
  window_start: number;
  window_end: number;
  coverage: ValueCoverage;
  totals: {
    swaps: number; succeeded: number; bursts: number; burst_failures: number; other_failures: number; accounts: number;
  };
  /** Successful swaps by what they traded with. */
  routes: { amm: number; book: number; both: number; none: number };
  /** The `both` swaps: one pair filled by both venues, different pairs, or several pairs with one filled by both. */
  combined: { split: number; multi_step: number; split_multi_step: number };
  /** Successful token sales that sold more than the account held when the ledger began. */
  flips: { count: number; sales: number; share: Share };
  /** Ordered by events (a burst counts once), at most 10. */
  tokens: RouteTokenRow[];
  /** Ordered by failures, at most 10. */
  bursts: RouteBurst[];
}
export type RouteReport = RouteData | { running: false; reason: string };

const hasNums = (v: unknown, ...keys: string[]) => isRec(v) && keys.every((k) => num(v[k]));
const isRouteToken = (v: unknown) => isTokenRef(v) && hasNums(v, 'succeeded', 'other_failures', 'bursts', 'burst_failures');
const isRouteBurst = (v: unknown) =>
  isRec(v) && isTokenRef(v.from) && isTokenRef(v.to) &&
  hasNums(v, 'start', 'first_ledger', 'last_ledger', 'failures', 'accounts');

export function isRouteReport(v: unknown): v is RouteReport {
  if (!isRec(v)) return false;
  if (v.running === false) return str(v.reason);
  return (
    v.running === true &&
    (WINDOWS as readonly unknown[]).includes(v.window) &&
    hasNums(v, 'window_start', 'window_end') &&
    isValueCoverage(v.coverage) &&
    hasNums(v.totals, 'swaps', 'succeeded', 'bursts', 'burst_failures', 'other_failures', 'accounts') &&
    hasNums(v.routes, 'amm', 'book', 'both', 'none') &&
    hasNums(v.combined, 'split', 'multi_step', 'split_multi_step') &&
    isRec(v.flips) && hasNums(v.flips, 'count', 'sales') && numOrNull(v.flips.share) &&
    isArr(v.tokens, isRouteToken) &&
    isArr(v.bursts, isRouteBurst)
  );
}

export async function fetchRoute(window: Window): Promise<RouteReport> {
  const r = await fetch(`/api/route?window=${window}`);
  if (!r.ok) throw new Error(`route ${r.status}`);
  const j: unknown = await r.json();
  if (!isRouteReport(j)) throw new Error('route: unexpected shape');
  return j;
}

// ---- Bots tab: mirrors crates/ingest-dash/src/bots.rs `query()` exactly ----

export interface WhoCounts { accounts: number; succeeded: number; failed: number }
export interface ArbitrageRow {
  account: string;
  trips: number;
  /** XRP back minus XRP spent, before fees, in drops. */
  gross_drops: number;
  /** Its swaps' fees and every batch run for it; `null` when the batch stage has no data or is behind. */
  fee_drops: number | null;
}
export interface AccountGroup {
  accounts: number;
  /** Its member in most bursts. */
  example: string;
  bursts: number;
  failed: number;
  succeeded: number;
  fee_drops: number | null;
  /** Batches its members sent; `null` when the batch stage has no data or is behind. */
  batches: number | null;
  /** The outside account it sends over half of its batches for, with their share. */
  sends_for: { account: string; share: number } | null;
  /** The share of its batches that are for its own members; `null` without batches. */
  own_share: number | null;
}
export interface BotsData {
  running: true;
  window: Window;
  window_start: number;
  window_end: number;
  coverage: ValueCoverage;
  /** Swaps in the window by kind of account; each account is in one kind, judged on 24 h. */
  who: { groups: WhoCounts; arbitrage: WhoCounts; frequent: WhoCounts; others: WhoCounts };
  arbitrage: {
    accounts: number; trips: number; profitable: number; gross_drops: number; fee_drops: number | null;
    /** Ordered by what is left after fees, at most 10. */
    top: ArbitrageRow[];
  };
  /** Every group found in the 24 hours, listed below or not. */
  group_totals: { groups: number; accounts: number };
  /** Ordered by failed swaps, at most 10. */
  groups: AccountGroup[];
}
export type BotsReport = BotsData | { running: false; reason: string };

const isWho = (v: unknown) => hasNums(v, 'accounts', 'succeeded', 'failed');
const isArbitrageRow = (v: unknown) =>
  isRec(v) && str(v.account) && hasNums(v, 'trips', 'gross_drops') && numOrNull(v.fee_drops);
const isAccountGroup = (v: unknown) =>
  isRec(v) && str(v.example) && hasNums(v, 'accounts', 'bursts', 'failed', 'succeeded') && numOrNull(v.fee_drops) && numOrNull(v.batches) && numOrNull(v.own_share) &&
  (v.sends_for === null || (isRec(v.sends_for) && str(v.sends_for.account) && num(v.sends_for.share)));

export function isBotsReport(v: unknown): v is BotsReport {
  if (!isRec(v)) return false;
  if (v.running === false) return str(v.reason);
  return (
    v.running === true &&
    (WINDOWS as readonly unknown[]).includes(v.window) &&
    hasNums(v, 'window_start', 'window_end') &&
    isValueCoverage(v.coverage) &&
    isRec(v.who) && isWho(v.who.groups) && isWho(v.who.arbitrage) && isWho(v.who.frequent) && isWho(v.who.others) &&
    isRec(v.arbitrage) && hasNums(v.arbitrage, 'accounts', 'trips', 'profitable', 'gross_drops') &&
    numOrNull(v.arbitrage.fee_drops) && isArr(v.arbitrage.top, isArbitrageRow) &&
    hasNums(v.group_totals, 'groups', 'accounts') &&
    isArr(v.groups, isAccountGroup)
  );
}

export async function fetchBots(window: Window): Promise<BotsReport> {
  const r = await fetch(`/api/bots?window=${window}`);
  if (!r.ok) throw new Error(`bots ${r.status}`);
  const j: unknown = await r.json();
  if (!isBotsReport(j)) throw new Error('bots: unexpected shape');
  return j;
}

// ---- Events tab: mirrors crates/ingest-dash/src/unusual.rs `query()`; details from ingest-events' detect.rs ----

interface EventBase {
  id: number;
  /** For a new group, the ledger and time its burst began. */
  seq: number;
  close_time: number;
  hash: string | null;
  account: string;
  amm: string | null;
  token: TokenRef | null;
  /** Soonest first; empty for a new group. */
  after: Followup[];
}
/** What an event's pool held `secs` after it. */
export interface Followup {
  secs: number;
  /** Still to come, not known because ledgers were missed, or at most 1% of the XRP left. */
  state: 'pending' | 'unknown' | 'known' | 'emptied';
  /** Drops. */
  xrp: number | null;
  /** The price against that right after the event: -0.1 is 10% lower. */
  change: number | null;
}
/** The median `change` after the `known` events of a group, and how many more pools were `emptied`
 * by then, over all events stored. */
export interface Outcome {
  group: string;
  after: { secs: number; known: number; emptied: number; median: number | null }[];
}
/** XRP in drops. */
export interface WithdrawalEvent extends EventBase {
  kind: 'withdrawal';
  detail: {
    label: 'brief' | 'emptied' | 'unclear';
    xrp_before: number; xrp_after: number;
    /** The account's last deposit in the pool, if seen. */
    deposit_seq: number | null; deposit_time: number | null;
    /** Large withdrawals already recorded for the account. */
    earlier: number;
  };
}
export interface PriceDropEvent extends EventBase {
  kind: 'price_drop';
  /** Shares of the price before: when noticed, and at the lowest within the hour. */
  detail: { fall: number; max_fall: number; price: number; xrp: number };
}
export interface GroupEvent extends EventBase {
  kind: 'new_group';
  detail: { accounts: number; new: number; failed: number };
}
export type KnownEvent = WithdrawalEvent | PriceDropEvent | GroupEvent;
/** A newer server may send kinds this page does not know; they are not shown. */
export type UnusualEvent = KnownEvent | (EventBase & { kind: string; detail: unknown });
export interface UnusualData {
  running: true;
  /** Events in the last 7 days, listed or not. */
  counts: { withdrawal: number; price_drop: number; new_group: number };
  watched: { since: number | null; ledgers: number; missing: number; lag_ledgers: number | null; learning_until: number | null };
  /** Newest first, at most 50. */
  events: UnusualEvent[];
  outcomes: Outcome[];
}
export type UnusualReport = UnusualData | { running: false; reason: string };

const EVENT_KINDS: readonly string[] = ['withdrawal', 'price_drop', 'new_group'];
export const isKnownEvent = (e: UnusualEvent): e is KnownEvent => EVENT_KINDS.includes(e.kind);

const isEventDetail = (kind: unknown, d: unknown): boolean => {
  if (kind === 'withdrawal') {
    return isRec(d) && ['brief', 'emptied', 'unclear'].includes(d.label as string) &&
      hasNums(d, 'xrp_before', 'xrp_after', 'earlier') && numOrNull(d.deposit_seq) && numOrNull(d.deposit_time);
  }
  if (kind === 'price_drop') return hasNums(d, 'fall', 'max_fall', 'price', 'xrp');
  if (kind === 'new_group') return hasNums(d, 'accounts', 'new', 'failed');
  return str(kind);
};
const isFollowup = (v: unknown) =>
  isRec(v) && hasNums(v, 'secs') && ['pending', 'unknown', 'known', 'emptied'].includes(v.state as string) &&
  numOrNull(v.xrp) && numOrNull(v.change);
const isOutcome = (v: unknown) =>
  isRec(v) && str(v.group) &&
  isArr(v.after, (a) => isRec(a) && hasNums(a, 'secs', 'known', 'emptied') && numOrNull(a.median));
const isUnusualEvent = (v: unknown) =>
  isRec(v) && hasNums(v, 'id', 'seq', 'close_time') && str(v.account) &&
  (v.hash === null || str(v.hash)) && (v.amm === null || str(v.amm)) &&
  (v.token === null || isTokenRef(v.token)) && isArr(v.after, isFollowup) && isEventDetail(v.kind, v.detail);

export function isUnusualReport(v: unknown): v is UnusualReport {
  if (!isRec(v)) return false;
  if (v.running === false) return str(v.reason);
  return (
    v.running === true &&
    hasNums(v.counts, 'withdrawal', 'price_drop', 'new_group') &&
    isRec(v.watched) && hasNums(v.watched, 'ledgers', 'missing') &&
    numOrNull(v.watched.since) && numOrNull(v.watched.lag_ledgers) && numOrNull(v.watched.learning_until) &&
    isArr(v.events, isUnusualEvent) && isArr(v.outcomes, isOutcome)
  );
}

export async function fetchUnusual(): Promise<UnusualReport> {
  const r = await fetch('/api/unusual');
  if (!r.ok) throw new Error(`unusual ${r.status}`);
  const j: unknown = await r.json();
  if (!isUnusualReport(j)) throw new Error('unusual: unexpected shape');
  return j;
}

// ---- Explorer tab: mirrors crates/ingest-dash/src/explorer.rs `page()` exactly ----

export interface ExplorerType { type: string; ok: number; failed: number }
export interface ExplorerValue {
  paid_xrp_drops: number; paid_rlusd: number; paid_unpriced: number;
  traded_xrp_drops: number; traded_rlusd: number; traded_unpriced: number;
  /** XRP at the page's price plus RLUSD at $1; `null` when there is XRP and no price. */
  paid_usd: number | null; traded_usd: number | null;
}
export interface ExplorerLedger {
  seq: number; close_time: number; source: string; tx_count: number;
  /** False when the stored transaction rows no longer number `tx_count`: no types, no tiles. */
  complete: boolean;
  types: ExplorerType[];
  /** Two characters per transaction, in ledger order: see `explorer/tiles.ts`. */
  tiles: string;
  value: ExplorerValue | null;
}
export interface ExplorerGap { seq: number; gap: true }
export type ExplorerCard = ExplorerLedger | ExplorerGap;
export interface ExplorerPage {
  newest: number | null; oldest: number | null; oldest_with_txs: number | null;
  value_running: boolean; xrp_price: number | null;
  /** Newest first, contiguous. */
  ledgers: ExplorerCard[];
}
export const isGapCard = (c: ExplorerCard): c is ExplorerGap => 'gap' in c;

const isExplorerValue = (v: unknown): boolean =>
  isRec(v) && num(v.paid_xrp_drops) && num(v.paid_rlusd) && num(v.paid_unpriced)
  && num(v.traded_xrp_drops) && num(v.traded_rlusd) && num(v.traded_unpriced)
  && numOrNull(v.paid_usd) && numOrNull(v.traded_usd);
const isExplorerCard = (v: unknown): boolean => {
  if (!isRec(v) || !num(v.seq)) return false;
  if ('gap' in v) return v.gap === true;
  return num(v.close_time) && typeof v.source === 'string' && num(v.tx_count)
    && typeof v.complete === 'boolean' && typeof v.tiles === 'string'
    && isArr(v.types, (t) => isRec(t) && typeof t.type === 'string' && num(t.ok) && num(t.failed))
    && (v.value === null || isExplorerValue(v.value));
};
export function isExplorerPage(v: unknown): v is ExplorerPage {
  return isRec(v) && numOrNull(v.newest) && numOrNull(v.oldest) && numOrNull(v.oldest_with_txs)
    && typeof v.value_running === 'boolean' && numOrNull(v.xrp_price) && isArr(v.ledgers, isExplorerCard);
}

export async function fetchExplorer(before?: number, limit?: number): Promise<ExplorerPage> {
  const q = new URLSearchParams();
  if (before !== undefined) q.set('before', String(before));
  if (limit !== undefined) q.set('limit', String(limit));
  const qs = q.toString();
  const r = await fetch(`/api/explorer${qs ? `?${qs}` : ''}`);
  if (!r.ok) throw new Error(`explorer ${r.status}`);
  const j: unknown = await r.json();
  if (!isExplorerPage(j)) throw new Error('explorer: unexpected shape');
  return j;
}
