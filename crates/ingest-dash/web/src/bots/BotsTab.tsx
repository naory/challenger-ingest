import type { AccountGroup, ArbitrageRow, BotsData } from '../api';
import { fmtShare, fmtXrp, hhmm, int } from '../batch/format';
import { Account, RankTable, type Col } from '../batch/RankTable';
import { Coverage } from '../route/Coverage';
import { ShareBar } from '../route/ShareBar';
import { windowSel } from '../store';
import { botsAt, botsError, botsReport } from './store';
import '../activity/activity.css';
import '../batch/batch.css';
import '../route/route.css';

/** Drops as XRP with a minus sign for a loss; "–" when unknown. */
const signedXrp = (drops: number | null) =>
  drops === null ? '–' : drops < 0 ? `−${fmtXrp(-drops)}` : fmtXrp(drops);
const net = (a: { gross_drops: number; fee_drops: number | null }) =>
  a.fee_drops === null ? null : a.gross_drops - a.fee_drops;
const xrp = (drops: number | null) => (drops === null ? '–' : fmtXrp(drops));

/** The first three colours and their order are RouteMix's, validated there; people are the neutral. */
const KINDS = [
  { k: 'arbitrage', label: 'Arbitrage', color: '#8B7BFF' },
  { k: 'frequent', label: 'Frequent traders', color: '#2FA8D4' },
  { k: 'groups', label: 'Account groups', color: '#4A64D8' },
  { k: 'others', label: 'Everyone else', color: '#7C8AA8' },
] as const;

const ARBITRAGE: Col<ArbitrageRow>[] = [
  { label: 'Account', cell: (a) => <Account a={a.account} /> },
  { label: 'Round trips', num: true, cell: (a) => int(a.trips) },
  { label: 'Gain', num: true, wide: true, cell: (a) => signedXrp(a.gross_drops) },
  { label: 'Fees', num: true, wide: true, cell: (a) => xrp(a.fee_drops) },
  { label: 'Profit (XRP)', num: true, cell: (a) => signedXrp(net(a)) },
];
const GROUPS: Col<AccountGroup>[] = [
  { label: 'Accounts', cell: (g) => <span class="num">{int(g.accounts)}</span> },
  { label: 'Bursts', num: true, cell: (g) => int(g.bursts) },
  { label: 'Failed', num: true, cell: (g) => int(g.failed) },
  { label: 'Succeeded', num: true, wide: true, cell: (g) => int(g.succeeded) },
  { label: 'Fees (XRP)', num: true, wide: true, cell: (g) => xrp(g.fee_drops) },
  {
    label: 'Sends batches for', num: true,
    cell: (g) => (g.sends_for ? <Account a={g.sends_for.account} /> : g.batches === null ? '–' : g.batches === 0 ? 'none' : (g.own_share ?? 0) > 0.5 ? 'own accounts' : 'several accounts'),
  },
];

function Stats({ r }: { r: BotsData }) {
  const { who, arbitrage } = r;
  const all = KINDS.reduce((s, { k }) => s + who[k].succeeded, 0);
  const people = who.others.succeeded + who.others.failed;
  const profit = net(arbitrage);
  return (
    <section class="stats route-stats" aria-label="Bot statistics">
      <div class="stat"><span class="k">Swaps by bots</span><span class="v num">{fmtShare(all === 0 ? null : 1 - who.others.succeeded / all)}<small> of successful</small></span></div>
      <div class="stat"><span class="k">Arbitrage profit</span><span class="v num">{signedXrp(profit ?? arbitrage.gross_drops)}<small>{profit === null ? ' XRP before fees' : ' XRP'}</small></span></div>
      <div class="stat"><span class="k">Account groups</span><span class="v num">{int(r.group_totals.groups)}<small> · {int(r.group_totals.accounts)} accounts</small></span></div>
      <div class="stat"><span class="k">Success without bots</span><span class="v num">{fmtShare(people === 0 ? null : who.others.succeeded / people)}<small> of swaps</small></span></div>
    </section>
  );
}

function Running({ r }: { r: BotsData }) {
  if (r.coverage.ledgers_in_window === 0) {
    return <><Coverage c={r.coverage} /><section class="chart-card batch-state">No ledgers processed in this window yet</section></>;
  }
  const parts = KINDS.map((k) => ({ ...k, n: r.who[k.k].succeeded }));
  return (
    <>
      <Stats r={r} />
      <Coverage c={r.coverage} />
      <section class="chart-card" aria-labelledby="who-h">
        <h2 class="chart-title" id="who-h">Who made the successful swaps</h2>
        {parts.every((p) => p.n === 0) ? <p class="none-note">No successful swaps in this window</p> : <ShareBar parts={parts} />}
        <p class="mix-note">
          Judged on the last 24 hours. Arbitrage: 3 or more same-ledger round trips that gained XRP. Frequent: 100 or more successful swaps.
          Groups: below. These are patterns, so a busy person can count as a bot and a quiet bot can be missed.
        </p>
      </section>
      <div class="batch-grid">
        <div>
          <RankTable id="arb-h" title="Same-ledger arbitrage" cols={ARBITRAGE} rows={r.arbitrage.top} rowKey={(a) => a.account} empty="No round trips in this window" />
          <p class="explainer table-note">A round trip buys a token with XRP and sells it back in the same ledger, in one swap or several. Profit is after all the account's swap and batch fees, failed batches included.</p>
        </div>
        <div>
          <RankTable id="groups-h" title="Accounts that act together" cols={GROUPS} rows={r.groups} rowKey={(g) => g.example} empty="No groups in the last 24 hours" />
          <p class="explainer table-note">A group is 10 or more accounts that keep failing in the same bursts, at least 10 of them in 24 hours. That does not prove they have one owner.</p>
        </div>
      </div>
    </>
  );
}

/** The Bots tab body: renders the latest `/api/bots` report (polling is started by the app). */
export function BotsTab() {
  const r = botsReport.value;
  const err = botsError.value;
  const at = botsAt.value;
  const sel = windowSel.value;
  if (!r) {
    return <section class="chart-card batch-state" aria-live="polite">{err ? `Could not load bot analysis: ${err}` : 'Loading bot analysis…'}</section>;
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
          <p class="state-title">Bot analysis is not running</p>
          <p class="reason">{r.reason}</p>
        </section>
      )}
    </>
  );
}
