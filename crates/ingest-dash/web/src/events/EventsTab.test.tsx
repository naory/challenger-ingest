// @vitest-environment jsdom
import { cleanup, render } from '@testing-library/preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import fixture from '../__fixtures__/unusual.json';
import { isUnusualReport, type Followup, type UnusualData, type UnusualEvent } from '../api';
import { EventsTab } from './EventsTab';
import { loadUnusual, unusualAt, unusualError, unusualReport } from './store';

const NOW = 1_797_700_000;
const base = { close_time: NOW - 7200, seq: 109_000_000, hash: 'ABC', account: 'rActorActorActorActor', amm: 'rPoolPoolPoolPool', token: { currency: 'PEB', issuer: 'rI', label: 'PEB' }, after: [] };
const withdrawal = (detail: object, over: object = {}) => ({
  ...base, id: 1, kind: 'withdrawal',
  detail: { label: 'brief', xrp_before: 2_380_000_000, xrp_after: 249_000_000, deposit_seq: 108_999_996, deposit_time: NOW - 7216, earlier: 0, price: 5, ...detail }, ...over,
}) as UnusualEvent;
const drop = { ...base, id: 2, kind: 'price_drop', detail: { fall: 0.12, max_fall: 0.25, price: 5, xrp: 6_000_000_000 } } as UnusualEvent;
const group = { ...base, id: 3, kind: 'new_group', hash: null, amm: null, detail: { accounts: 14, new: 11, failed: 167 } } as UnusualEvent;

const data = (events: UnusualEvent[]): UnusualData => ({
  running: true,
  counts: { withdrawal: 10, price_drop: 13, new_group: 2 },
  watched: { since: NOW - 4 * 86_400, ledgers: 80_000, missing: 0, lag_ledgers: 0, learning_until: null },
  events,
  outcomes: [],
});
const look = (secs: number, over: object) => ({ secs, state: 'known', xrp: 5_800_000_000, change: -0.031, ...over }) as Followup;
const show = (d: UnusualData) => { unusualReport.value = d; return render(<EventsTab />).container; };
const items = (c: Element) => [...c.querySelectorAll('.event')].map((e) => e.textContent!);

afterEach(() => {
  cleanup(); vi.unstubAllGlobals();
  unusualReport.value = null; unusualError.value = null; unusualAt.value = null;
});

describe('unusual events contract', () => {
  it('accepts the real server JSON and a not-running answer', () => {
    expect(isUnusualReport(fixture)).toBe(true);
    expect(isUnusualReport({ running: false, reason: 'not started' })).toBe(true);
    expect(isUnusualReport(data([withdrawal({ deposit_seq: null, deposit_time: null }, { token: null }), drop, group]))).toBe(true);
  });
  it('rejects mangled reports but skips kinds it does not know', () => {
    expect(isUnusualReport({ ...data([]), counts: {} })).toBe(false);
    expect(isUnusualReport(data([{ ...drop, detail: {} } as UnusualEvent]))).toBe(false);
    expect(isUnusualReport(data([{ ...drop, account: null } as unknown as UnusualEvent]))).toBe(false);
    expect(isUnusualReport(data([{ ...drop, after: undefined } as unknown as UnusualEvent]))).toBe(false);
    expect(isUnusualReport(data([{ ...drop, after: [look(3600, { state: 'odd' })] } as UnusualEvent]))).toBe(false);
    expect(isUnusualReport({ ...data([]), outcomes: [{ group: 'brief', after: [{ secs: 3600 }] }] })).toBe(false);
    const later = { ...drop, id: 9, kind: 'something_new', detail: {} } as unknown as UnusualEvent;
    expect(isUnusualReport(data([later]))).toBe(true);
    expect(items(show(data([later, drop])))).toHaveLength(1);
  });
});

describe('EventsTab', () => {
  it('counts the week by kind', () => {
    const c = show(data([]));
    expect([...c.querySelectorAll('.stat')].map((e) => e.textContent)).toEqual([
      'Large withdrawals10', 'Price drops13', 'New account groups2',
    ]);
  });

  it('says what kind of withdrawal it was', () => {
    const [brief, emptied, unclear] = items(show(data([
      withdrawal({}),
      withdrawal({ label: 'emptied', xrp_after: 0, deposit_time: NOW - 7200 - 660 }, { id: 4 }),
      withdrawal({ label: 'unclear', deposit_seq: null, deposit_time: null }, { id: 5 }),
    ])));
    expect(brief).toContain('PEB: deposit taken back');
    expect(brief).toContain('4 ledgers after depositing');
    expect(brief).toContain('2,380 → 249 XRP');
    expect(emptied).toContain('PEB: pool emptied by its funder');
    expect(emptied).toContain('11 min after its last deposit');
    expect(unclear).toContain('PEB: large withdrawal');
    expect(unclear).not.toContain('after depositing');
  });

  it('flags an account that did it before', () => {
    const [first, again] = items(show(data([withdrawal({}), withdrawal({ earlier: 3 }, { id: 4 })])));
    expect(first).not.toContain('earlier');
    expect(again).toContain('3 earlier large withdrawals by this account');
    cleanup();
    expect(items(show(data([withdrawal({ earlier: 1 })])))[0]).toContain('1 earlier large withdrawal by this account');
  });

  it('shows a price drop and how deep it went', () => {
    const [deeper] = items(show(data([drop])));
    expect(deeper).toContain('PEB: price down 12% in 10 minutes');
    expect(deeper).toContain('25% at the lowest within the hour');
    expect(deeper).toContain('6,000 XRP');
    cleanup();
    const [flat] = items(show(data([{ ...drop, detail: { fall: 0.12, max_fall: 0.12, price: 5, xrp: 6_000_000_000 } } as UnusualEvent])));
    expect(flat).not.toContain('at the lowest');
  });

  it('shows a new group without claiming who owns it', () => {
    const [g] = items(show(data([group])));
    expect(g).toContain('New account group: 14 accounts');
    expect(g).toContain('167 failed PEB swaps');
    expect(g).toContain('11 of the accounts were in no burst before');
  });

  it('says what the pool held later, and what is not known', () => {
    const after = [look(3600, {}), look(86_400, { state: 'unknown', xrp: null, change: null }), look(604_800, { state: 'pending', xrp: null, change: null })];
    const [e] = items(show(data([{ ...drop, after } as UnusualEvent])));
    expect(e).toContain('1 hour later: price −3%, 5,800 XRP in the pool');
    expect(e).toContain('1 day later: not known');
    expect(e).not.toContain('1 week');
    cleanup();
    const texts = items(show(data([
      { ...drop, id: 5, after: [look(3600, { change: 0.074 })] },
      { ...drop, id: 6, after: [look(3600, { change: 0.001 })] },
      { ...drop, id: 7, after: [look(3600, { state: 'emptied', change: null, xrp: 12_000_000 })] },
      { ...drop, id: 8, after: [look(3600, { change: null, xrp: 388_000_000 })] },
      { ...drop, id: 9, after: [look(3600, { state: 'pending', xrp: null, change: null })] },
    ] as UnusualEvent[])));
    expect(texts[0]).toContain('price +7%');
    expect(texts[1]).toContain('price unchanged');
    expect(texts[2]).toContain('1 hour later: pool emptied, 12 XRP left');
    expect(texts[3]).toContain('1 hour later: 388 XRP in the pool');
    expect(texts[4]).not.toContain('later');
  });

  it('sums up what came next, but not from a few events', () => {
    const d = data([drop]);
    const cell = (secs: number, known: number, median: number | null, emptied = 0) => ({ secs, known, median, emptied });
    d.outcomes = [
      { group: 'price_drop', after: [cell(3600, 12, -0.02), cell(86_400, 5, 0.1, 3), cell(604_800, 0, null)] },
      { group: 'brief', after: [cell(3600, 4, -0.5), cell(86_400, 1, -0.5, 2), cell(604_800, 0, null, 1)] },
    ];
    const c = show(d);
    const rows = [...c.querySelectorAll('.outcomes tr')].map((r) => [...r.children].map((x) => x.textContent));
    expect(rows).toEqual([
      ['After', '1 hour', '1 day', '1 week'],
      ['Price drops', '−2%12 events', '+10%5 events3 emptied', '–none yet'],
      ['Deposits taken back', '–only 4', '–only 12 emptied', '–1 emptied'],
    ]);
  });

  it('names a pool whose token is not known yet', () => {
    expect(items(show(data([withdrawal({}, { token: null })])))[0]).toContain('Unknown token: deposit taken back');
  });

  it('says these are not predictions, and what it could not see', () => {
    const d = data([]);
    d.watched = { ...d.watched, missing: 1234, lag_ledgers: 500, learning_until: NOW };
    const t = show(d).textContent!;
    expect(t).toContain('not a forecast');
    expect(t).toContain('1,234 ledgers missing');
    expect(t).toContain('500 ledgers behind');
    expect(t).toContain('New groups are reported from');
    expect(t).toContain('Nothing unusual');
  });

  it('does not call an unread log quiet', () => {
    const d = data([]);
    d.watched = { since: null, ledgers: 0, missing: 0, lag_ledgers: null, learning_until: null };
    const c = show(d);
    expect(c.textContent).toContain('No ledgers processed yet');
    expect(c.textContent).not.toContain('Nothing unusual');
  });

  it('shows why it is not running, and a failed refresh', () => {
    unusualReport.value = { running: false, reason: 'not started' };
    const { container, rerender } = render(<EventsTab />);
    expect(container.textContent).toContain('Event detection is not running');
    unusualReport.value = data([drop]); unusualError.value = 'Error: unusual 500';
    rerender(<EventsTab />);
    expect(container.querySelector('.stale-note')!.textContent).toContain('refresh failed');
  });
});

describe('loadUnusual', () => {
  it('keeps the newest response when an older one arrives late', async () => {
    const answers: ((r: Response) => void)[] = [];
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>((r) => { answers.push(r); })));
    const old = loadUnusual(), latest = loadUnusual();
    answers[1]!(new Response(JSON.stringify(data([drop]))));
    await latest;
    answers[0]!(new Response(JSON.stringify(data([]))));
    await old;
    expect((unusualReport.value as UnusualData).events).toHaveLength(1);
  });
});
