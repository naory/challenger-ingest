import type { ComponentChildren } from 'preact';
import type { Followup, GroupEvent, KnownEvent, Outcome, PriceDropEvent, UnusualData, UnusualEvent, WithdrawalEvent } from '../api';
import { isKnownEvent } from '../api';
import { fmtShare, hhmm, int } from '../batch/format';
import { Account } from '../batch/RankTable';
import { unusualAt, unusualError, unusualReport } from './store';
import '../activity/activity.css';
import '../batch/batch.css';
import '../route/route.css';
import './events.css';

const token = (e: UnusualEvent) => e.token?.label ?? 'Unknown token';
/** Drops as whole XRP. */
const xrp = (drops: number) => int(Math.round(drops / 1e6));
/** Unix seconds as local `Dec 19, 14:05`. */
const when = (t: number) =>
  `${new Date(t * 1000).toLocaleDateString('en-US', { month: 'short', day: 'numeric' })}, ${hhmm(t)}`;
const ago = (secs: number) => {
  const m = Math.max(1, Math.round(secs / 60));
  return m < 120 ? `${m} min` : m < 2880 ? `${Math.round(m / 60)} hours` : `${Math.round(m / 1440)} days`;
};

const WITHDRAWN = {
  brief: 'deposit taken back',
  emptied: 'pool emptied by its funder',
  unclear: 'large withdrawal',
} as const;

/** Headline and body of one event. */
function describe(e: KnownEvent): [string, ComponentChildren] {
  switch (e.kind) {
    case 'withdrawal': return withdrawal(e);
    case 'price_drop': return priceDrop(e);
    case 'new_group': return newGroup(e);
  }
}

function withdrawal(e: WithdrawalEvent): [string, ComponentChildren] {
  const d = e.detail;
  const since = d.deposit_seq === null || d.deposit_time === null ? null
    : d.label === 'brief' ? `${int(e.seq - d.deposit_seq)} ledgers after depositing`
      : `${ago(e.close_time - d.deposit_time)} after its last deposit`;
  return [`${token(e)}: ${WITHDRAWN[d.label]}`, (
    <>
      <p class="num">Pool went from {xrp(d.xrp_before)} → {xrp(d.xrp_after)} XRP{since ? `, ${since}` : ''}.</p>
      {d.earlier > 0 ? <p class="again">{int(d.earlier)} earlier large withdrawal{d.earlier === 1 ? '' : 's'} by this account</p> : null}
    </>
  )];
}

function priceDrop(e: PriceDropEvent): [string, ComponentChildren] {
  const { fall, max_fall, xrp: held } = e.detail;
  const deepest = fmtShare(max_fall);
  return [`${token(e)}: price down ${fmtShare(fall)} in 10 minutes`, (
    <p class="num">{deepest === fmtShare(fall) ? '' : `Down ${deepest} at the lowest within the hour. `}The pool held {xrp(held)} XRP.</p>
  )];
}

function newGroup(e: GroupEvent): [string, ComponentChildren] {
  const d = e.detail;
  return [`New account group: ${int(d.accounts)} accounts`, (
    <p class="num">{int(d.failed)} failed {token(e)} swaps together. {int(d.new)} of the accounts were in no burst before.</p>
  )];
}

const LATER: Record<number, string> = { 3600: '1 hour', 86_400: '1 day', 604_800: '1 week' };
const later = (secs: number) => LATER[secs] ?? ago(secs);
/** A change as `+7%` or `−3%`. */
function fmtChange(change: number): string {
  const pct = Math.round(change * 100);
  return pct === 0 ? 'unchanged' : `${pct > 0 ? '+' : '−'}${int(Math.abs(pct))}%`;
}

function followup(f: Followup): string {
  if (f.xrp === null) return 'not known, ledgers are missing';
  if (f.state === 'emptied') return `pool emptied, ${xrp(f.xrp)} XRP left`;
  return `${f.change === null ? '' : `price ${fmtChange(f.change)}, `}${xrp(f.xrp)} XRP in the pool`;
}

function Event({ e }: { e: KnownEvent }) {
  const [title, body] = describe(e);
  return (
    <li class="event">
      <div class="event-head">
        <h3>{title}</h3>
        <time class="num" dateTime={new Date(e.close_time * 1000).toISOString()}>{when(e.close_time)}</time>
      </div>
      {body}
      {e.after.filter((f) => f.state !== 'pending').map((f) => <p key={f.secs} class="num">{later(f.secs)} later: {followup(f)}</p>)}
      <p class="who">{e.kind === 'new_group' ? 'One of them' : e.kind === 'price_drop' ? 'Last trade by' : 'By'} <Account a={e.account} /> · ledger <span class="num">{int(e.seq)}</span></p>
    </li>
  );
}

const GROUP_NAME: Record<string, string> = {
  price_drop: 'Price drops', brief: 'Deposits taken back', unclear: 'Other withdrawals',
};
/** Fewer events than this say nothing about the next one. */
const ENOUGH = 5;

function Outcomes({ outcomes }: { outcomes: Outcome[] }) {
  const rows = outcomes.filter((o) => o.group in GROUP_NAME);
  if (rows.length === 0) return null;
  return (
    <section class="chart-card" aria-labelledby="next-h">
      <h2 class="chart-title" id="next-h">What came next</h2>
      <table class="outcomes num">
        <thead><tr><th scope="col">After</th>{rows[0]!.after.map((a) => <th key={a.secs} scope="col">{later(a.secs)}</th>)}</tr></thead>
        <tbody>
          {rows.map((o) => (
            <tr key={o.group}>
              <th scope="row">{GROUP_NAME[o.group]}</th>
              {o.after.map((a) => {
                const enough = a.median !== null && a.known >= ENOUGH;
                return (
                  <td key={a.secs}>
                    {enough ? fmtChange(a.median!) : '–'}
                    {a.known > 0 ? <small>{enough ? `${int(a.known)} events` : `only ${int(a.known)}`}</small> : null}
                    {a.emptied > 0 ? <small>{int(a.emptied)} emptied</small> : null}
                    {a.known + a.emptied === 0 ? <small>none yet</small> : null}
                  </td>
                );
              })}
            </tr>
          ))}
        </tbody>
      </table>
      <p class="mix-note">Middle price change since the event, over every event so far. Shown from {ENOUGH} events. Pools emptied since have no price, so they are counted apart.</p>
    </section>
  );
}

function Watched({ w }: { w: UnusualData['watched'] }) {
  return (
    <div class="cov-line">
      <span class="num">
        {w.since === null ? null : `Watched since ${when(w.since)}`}
        {w.missing > 0 ? ` · ${int(w.missing)} ledgers missing, so events can be too` : ''}
      </span>
      {w.lag_ledgers !== null && w.lag_ledgers > 5 ? <span class="lag num">{int(w.lag_ledgers)} ledgers behind</span> : null}
    </div>
  );
}

function Running({ r }: { r: UnusualData }) {
  const { counts, watched } = r;
  if (watched.ledgers === 0) return <section class="chart-card batch-state">No ledgers processed yet</section>;
  const known = r.events.filter(isKnownEvent);
  const total = counts.withdrawal + counts.price_drop + counts.new_group;
  return (
    <>
      <section class="stats event-stats" aria-label="Events in the last 7 days">
        <div class="stat"><span class="k">Large withdrawals</span><span class="v num">{int(counts.withdrawal)}</span></div>
        <div class="stat"><span class="k">Price drops</span><span class="v num">{int(counts.price_drop)}</span></div>
        <div class="stat"><span class="k">New account groups</span><span class="v num">{int(counts.new_group)}</span></div>
      </section>
      <Watched w={watched} />
      <Outcomes outcomes={r.outcomes} />
      <section class="chart-card" aria-labelledby="events-h">
        <h2 class="chart-title" id="events-h">Unusual events, last 7 days</h2>
        {known.length === 0 ? <p class="none-note">Nothing unusual in the last 7 days</p>
          : <ul class="events">{known.map((e) => <Event key={e.id} e={e} />)}</ul>}
        {total > known.length && known.length > 0 ? <p class="mix-note">The newest {int(known.length)} of {int(total)}.</p> : null}
      </section>
      <p class="explainer table-note">
        What happened, not a forecast. Withdrawals: 25% or more of a pool with 1,000 XRP. Price drops: 10% or more within 10 minutes in a pool with 5,000 XRP.
        New groups: a failure burst where at least half the accounts were in none before.
        Prices later are compared with the one right after the event, so a minus means it kept falling.
        {watched.learning_until === null ? '' : ` New groups are reported from ${when(watched.learning_until)}, after a day of learning what is normal.`}
      </p>
    </>
  );
}

/** The Events tab body: renders the latest `/api/unusual` report (polling is started by the app). */
export function EventsTab() {
  const r = unusualReport.value;
  const err = unusualError.value;
  const at = unusualAt.value;
  if (!r) {
    return <section class="chart-card batch-state" aria-live="polite">{err ? `Could not load events: ${err}` : 'Loading events…'}</section>;
  }
  return (
    <>
      {err ? <p class="stale-note" role="status">{`Showing data from ${at === null ? 'earlier' : hhmm(at)}; refresh failed`}</p> : null}
      {r.running ? <Running r={r} /> : (
        <section class="chart-card batch-state">
          <p class="state-title">Event detection is not running</p>
          <p class="reason">{r.reason}</p>
        </section>
      )}
    </>
  );
}
