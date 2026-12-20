import type { RouteBurst, RouteData, RouteTokenRow, TokenRef } from '../api';
import { fmtShare, hhmm, int } from '../batch/format';
import { RankTable, type Col } from '../batch/RankTable';
import { windowSel } from '../store';
import { TokenName } from '../value/TokenName';
import { shownNames, tokenKey } from '../value/TokenTables';
import { Coverage } from './Coverage';
import { RouteMix } from './RouteMix';
import { routeAt, routeError, routeReport } from './store';
import '../activity/activity.css';
import '../batch/batch.css';
import '../value/value.css';
import './route.css';

function Stats({ r }: { r: RouteData }) {
  const { totals: t, flips } = r;
  return (
    <section class="stats route-stats" aria-label="Swap statistics">
      <div class="stat"><span class="k">Swaps</span><span class="v num">{int(t.succeeded)}<small> succeeded</small></span></div>
      <div class="stat"><span class="k">Failure bursts</span><span class="v num">{int(t.bursts)}<small> · {int(t.burst_failures)} swaps</small></span></div>
      <div class="stat"><span class="k">Other failures</span><span class="v num">{int(t.other_failures)}<small> swaps</small></span></div>
      <div class="stat"><span class="k">Same-ledger resales</span><span class="v num">{fmtShare(flips.share)}<small> of token sales</small></span></div>
    </section>
  );
}

function Running({ r }: { r: RouteData }) {
  if (r.coverage.ledgers_in_window === 0) {
    return <><Coverage c={r.coverage} /><section class="chart-card batch-state">No ledgers processed in this window yet</section></>;
  }
  const names = shownNames([...r.tokens, ...r.bursts.flatMap((b) => [b.from, b.to])]);
  const name = (t: TokenRef) => <TokenName t={t} name={names.get(tokenKey(t))!} />;
  const tokens: Col<RouteTokenRow>[] = [
    { label: 'Token', cell: name },
    { label: 'Succeeded', num: true, cell: (t) => int(t.succeeded) },
    { label: 'Bursts', num: true, cell: (t) => int(t.bursts) },
    { label: 'In bursts', num: true, wide: true, cell: (t) => int(t.burst_failures) },
    { label: 'Other failures', num: true, cell: (t) => int(t.other_failures) },
  ];
  const bursts: Col<RouteBurst>[] = [
    { label: 'Conversion', cell: (b) => <span class="tok-pair">{name(b.from)}<span class="sep"> → </span>{name(b.to)}</span> },
    { label: 'Start', num: true, cell: (b) => hhmm(b.start) },
    { label: 'Failures', num: true, cell: (b) => int(b.failures) },
    { label: 'Accounts', num: true, cell: (b) => int(b.accounts) },
    { label: 'Ledgers', num: true, wide: true, cell: (b) => int(b.last_ledger - b.first_ledger + 1) },
  ];
  return (
    <>
      <Stats r={r} />
      <Coverage c={r.coverage} />
      <p class="explainer">
        A burst is 20 or more failures of the same conversion, from 10 or more accounts, with no gap over 5 ledgers.
        A same-ledger resale sold more of a token than the account had left of what it held when the ledger began.
      </p>
      <RouteMix routes={r.routes} combined={r.combined} />
      <div class="batch-grid">
        <RankTable id="route-tokens-h" title="Outcomes by token (a burst ranks as one event)" cols={tokens} rows={r.tokens} rowKey={tokenKey} empty="No swaps in this window" />
        <RankTable id="route-bursts-h" title="Largest failure bursts" cols={bursts} rows={r.bursts}
          rowKey={(b) => `${tokenKey(b.from)}/${tokenKey(b.to)}/${b.first_ledger}`} empty="No failure bursts in this window" />
      </div>
    </>
  );
}

/** The Swaps tab body: renders the latest `/api/route` report (polling is started by the app). */
export function RouteTab() {
  const r = routeReport.value;
  const err = routeError.value;
  const at = routeAt.value;
  const sel = windowSel.value;
  if (!r) {
    return <section class="chart-card batch-state" aria-live="polite">{err ? `Could not load swap analysis: ${err}` : 'Loading swap analysis…'}</section>;
  }
  // The report shown is not the one asked for: say so rather than pass old data off as current.
  const stale = err
    ? `Showing data from ${at === null ? 'earlier' : hhmm(at)}; refresh failed`
    : r.running && r.window !== sel ? `Loading ${sel}…` : null;
  return (
    <>
      {stale === null ? null : <p class="stale-note" role="status">{stale}</p>}
      {r.running ? <Running r={r} /> : (
        <section class="chart-card batch-state">
          <p class="state-title">Swap analysis is not running</p>
          <p class="reason">{r.reason}</p>
        </section>
      )}
    </>
  );
}
