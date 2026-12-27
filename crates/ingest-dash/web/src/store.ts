import { signal } from '@preact/signals';
import {
  fetchSnapshot, openEvents, WINDOW_SECS,
  type Bucket, type Coverage, type LedgerEvent, type Snapshot, type Totals, type TypeCounts, type Window,
} from './api';

export const snapshot = signal<Snapshot | null>(null);
export const windowSel = signal<Window>('1h');
export type Tab = 'activity' | 'batch' | 'value' | 'swaps' | 'bots' | 'events' | 'explorer';
/** The selected tab; `#batch`, `#value`, `#swaps`, `#bots`, `#events` or `#explorer` in the URL selects that tab, anything else Activity. */
export const tabSel = signal<Tab>('activity');
export const tabFromHash = (hash: string): Tab => (hash === '#batch' ? 'batch' : hash === '#value' ? 'value' : hash === '#swaps' ? 'swaps' : hash === '#bots' ? 'bots' : hash === '#events' ? 'events' : hash === '#explorer' || hash.startsWith('#explorer/') ? 'explorer' : 'activity');
/** The ledger in `#explorer/<seq>`, or `null`: the Explorer tab's leading card. */
export function explorerSeqFromHash(hash: string): number | null {
  const m = /^#explorer\/([1-9]\d{0,14})$/.exec(hash);
  return m ? Number(m[1]) : null;
}
/** The newest ledger or gap the event stream reported; 0 before the first. */
export const lastLedgerSeq = signal(0);

/** Selects a tab and mirrors it in the URL hash (empty for Activity). */
export function selectTab(t: Tab): void {
  tabSel.value = t;
  if (t !== 'activity') { if (tabFromHash(location.hash) !== t) location.hash = t; }
  else if (location.hash !== '') history.pushState(null, '', location.pathname + location.search);
}

/** Follows the URL hash (initially, and on back/forward or an edited hash). Returns an unsubscriber. */
export function syncTabWithHash(): () => void {
  const sync = () => { tabSel.value = tabFromHash(location.hash); };
  sync();
  addEventListener('hashchange', sync);
  addEventListener('popstate', sync);
  return () => { removeEventListener('hashchange', sync); removeEventListener('popstate', sync); };
}

/** False until the event stream opens, and while it is down. */
export const streamUp = signal(false);
/** Server clock minus client clock, in seconds. */
export const clockOffsetS = signal(0);
export const loadError = signal<string | null>(null);
/** Bumped whenever a snapshot is (re)loaded from the server; never on a live event. */
export const loadEpoch = signal(0);

const CADENCE_MAX = 256;
/** The 24h view refetches at most this often on ledger events. */
export const REFETCH_MIN_MS = 30_000;
/** Gap events within this long are coalesced into one background refetch. */
export const GAP_REFETCH_MS = 2_000;

const present = (b: Bucket) => b.ledgers.light + b.ledgers.backfill + b.ledgers.unknown;

/** Mirrors the server's totals. Fees are per hour of covered time: a bucket with n of m ledgers covers n/m of `bucketSecs`, a missing one nothing; `null` when nothing is covered. */
export function recomputeTotals(series: Bucket[], bucketSecs: number): Totals {
  const by_type: Record<string, TypeCounts> = {};
  let ledgers = 0;
  let covered = 0;
  for (const b of series) {
    const n = present(b);
    ledgers += n;
    // Same operation order as the server so the floats agree.
    if (n > 0) covered += (bucketSecs * n) / b.expected;
    for (const [k, c] of Object.entries(b.by_type)) {
      const t = (by_type[k] ??= { tes: 0, tec: 0, other: 0, fee_drops: 0 });
      t.tes += c.tes; t.tec += c.tec; t.other += c.other; t.fee_drops += c.fee_drops;
    }
  }
  let txs = 0, tes = 0, fees = 0;
  for (const c of Object.values(by_type)) {
    txs += c.tes + c.tec + c.other; tes += c.tes; fees += c.fee_drops;
  }
  return {
    by_type, txs, ledgers,
    txs_per_ledger: ledgers === 0 ? 0 : txs / ledgers,
    success_rate: txs === 0 ? 0 : tes / txs,
    fees_per_hour_drops: covered > 0 ? Math.floor((fees * 3600) / covered) : null,
  };
}

/** Coverage counts derived from the series, as the server computes them; the rest is kept. */
export function recomputeCoverage(series: Bucket[], prev: Coverage): Coverage {
  const ledgers = { light: 0, backfill: 0, unknown: 0 };
  let not_aggregated = 0, gaps = 0;
  for (const b of series) {
    ledgers.light += b.ledgers.light; ledgers.backfill += b.ledgers.backfill; ledgers.unknown += b.ledgers.unknown;
    not_aggregated += b.not_aggregated;
    gaps += b.expected - present(b) - b.not_aggregated;
  }
  return { ...prev, ledgers, not_aggregated, gaps };
}

/** Gaps older than the oldest ledger in the cadence strip can never be drawn. */
function pruneGaps(gaps: number[], cadence: { seq: number }[]): number[] {
  const oldest = cadence[0]?.seq;
  return oldest === undefined ? gaps : gaps.filter((g) => g >= oldest);
}

function withTip(s: Snapshot, e: LedgerEvent): Snapshot {
  const { minute: _m, ...row } = e;
  const tip = !s.tip || row.seq >= s.tip.seq ? row : s.tip;
  const cadence = [...s.cadence.filter((r) => r.seq !== row.seq), row]
    .sort((a, b) => a.seq - b.seq)
    .slice(-CADENCE_MAX);
  return { ...s, tip, cadence, cadence_gaps: pruneGaps(s.cadence_gaps, cadence) };
}

/** Pure. Merges a live ledger into a snapshot; never mutates `s`. */
export function applyLedger(s: Snapshot, e: LedgerEvent): Snapshot {
  const next = withTip(s, e);
  // Minute buckets are never merged into 5-minute buckets (24h): the app refetches instead.
  if (s.bucket_secs !== 60) return next;
  const cutoff = next.tip!.close_time - WINDOW_SECS[s.window];
  const series = [...s.series.filter((b) => b.t !== e.minute.t), e.minute]
    .sort((a, b) => a.t - b.t)
    .filter((b) => b.t + s.bucket_secs > cutoff);
  return { ...next, series, totals: recomputeTotals(series, s.bucket_secs), coverage: recomputeCoverage(series, s.coverage) };
}

/** Pure. Records a gap sequence number once, dropping gaps older than the cadence strip. */
export function applyGap(s: Snapshot, seq: number): Snapshot {
  const gaps = s.cadence_gaps.includes(seq) ? s.cadence_gaps : [...s.cadence_gaps, seq];
  const cadence_gaps = pruneGaps(gaps, s.cadence);
  return cadence_gaps.length === s.cadence_gaps.length && cadence_gaps.every((g, i) => g === s.cadence_gaps[i])
    ? s
    : { ...s, cadence_gaps };
}

// ---- effects ----
let lastFetchMs = 0;
let refetchTimer: ReturnType<typeof setTimeout> | undefined;
let gapTimer: ReturnType<typeof setTimeout> | undefined;

function stampClock(serverTime: number) {
  clockOffsetS.value = serverTime - Date.now() / 1000;
}

/** Fetches the selected window (`background`: triggered by live events, keeps table order); a response for a window no longer selected is dropped. */
export async function loadSnapshot(opts: { background?: boolean } = {}): Promise<void> {
  const w = windowSel.value;
  lastFetchMs = Date.now();
  try {
    const s = await fetchSnapshot(w);
    if (w !== windowSel.value) return;
    stampClock(s.server_time);
    snapshot.value = s;
    // Event-triggered background refetches must not make the table re-sort.
    if (!opts.background) loadEpoch.value += 1;
    loadError.value = null;
  } catch (err) {
    if (w === windowSel.value) loadError.value = String(err);
  }
}

/** 24h: refetch at most once per REFETCH_MIN_MS. */
function scheduleRefetch() {
  if (refetchTimer !== undefined) return;
  const wait = Math.max(0, lastFetchMs + REFETCH_MIN_MS - Date.now());
  refetchTimer = setTimeout(() => {
    refetchTimer = undefined;
    void loadSnapshot({ background: true });
  }, wait);
}

/**
 * A gap may be interpolated into a minute whose bucket the stream never resends, so the drawn
 * series would stay complete: refetch in the background, coalescing a burst of gaps into one.
 */
function scheduleGapRefetch() {
  if (gapTimer !== undefined) return;
  gapTimer = setTimeout(() => {
    gapTimer = undefined;
    void loadSnapshot({ background: true });
  }, GAP_REFETCH_MS);
}

export function selectWindow(w: Window): void {
  if (w === windowSel.value) return;
  windowSel.value = w;
  void loadSnapshot();
}

/** Connects the event stream to the signals. Returns a closer. */
export function wireEvents(): () => void {
  const close = openEvents({
    ledger(e) {
      lastLedgerSeq.value = e.seq;
      const s = snapshot.value;
      if (!s) return;
      snapshot.value = applyLedger(s, e);
      // The first ledger over an empty database: fetch the full window so the chart gets its axis.
      if (!s.tip) void loadSnapshot({ background: true });
      else if (s.bucket_secs !== 60) scheduleRefetch();
    },
    gap(seq) {
      lastLedgerSeq.value = seq;
      if (snapshot.value) snapshot.value = applyGap(snapshot.value, seq);
      scheduleGapRefetch();
    },
    heartbeat: stampClock,
    resync: () => { void loadSnapshot(); },
    open: () => { streamUp.value = true; },
    error: () => { streamUp.value = false; },
  });
  return () => {
    close();
    clearTimeout(refetchTimer);
    refetchTimer = undefined;
    clearTimeout(gapTimer);
    gapTimer = undefined;
  };
}
