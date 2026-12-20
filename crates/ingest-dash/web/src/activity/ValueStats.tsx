import type { ComponentChildren } from 'preact';
import { useEffect, useId, useLayoutEffect, useRef, useState } from 'preact/hooks';
import type { ValueData } from '../api';
import { hhmm, int } from '../batch/format';
import { selectTab, windowSel } from '../store';
import { valueAt, valueError, valueReport } from './value';

const DASH = '–';
/** The stage is shown as lagging when it is more than this many ledgers behind the ingest tip. */
export const LAG_LEDGERS = 10;
const UNITS: [string, number][] = [['', 1], ['k', 1e3], ['M', 1e6], ['B', 1e9]];

/** `$830`, `$18.7k`, `$4.1M`, `$1.2B` (one decimal, `.0` dropped); `null` is "–". */
export function compactUsd(n: number | null): string {
  if (n === null) return DASH;
  let i = 0;
  while (i < UNITS.length - 1 && Math.abs(n) >= UNITS[i + 1]![1]) i++;
  const at = (j: number) => (j === 0 ? Math.round(n) : Math.round((n / UNITS[j]![1]) * 10) / 10);
  let v = at(i);
  // 999.6 rounds to 1000: show it in the next unit as $1k.
  if (Math.abs(v) >= 1000 && i < UNITS.length - 1) v = at(++i);
  return `$${v.toLocaleString('en-US', { maximumFractionDigits: 1 })}${UNITS[i]![0]}`;
}

/** Small totals (x402 is mostly 0.001 RLUSD each) keep cents; larger ones are compact. */
export function smallUsd(n: number | null): string {
  if (n === null) return 'unknown';
  if (n > 0 && n < 0.01) return '<$0.01';
  if (n < 1000) return `$${n.toLocaleString('en-US', { minimumFractionDigits: n % 1 === 0 ? 0 : 2, maximumFractionDigits: 2 })}`;
  return compactUsd(n);
}

function priceLine(p: ValueData['xrp_price']): string {
  if (p.value === null) return 'XRP price unknown';
  const v = `XRP $${p.value.toLocaleString('en-US', { minimumFractionDigits: 3, maximumFractionDigits: 3 })} on-ledger`;
  return p.as_of === null ? v : `${v}, as of ${hhmm(p.as_of)}`;
}

/** Coverage notes for the tooltips; non-empty means the amber marker is shown. */
function coverageNotes(c: ValueData['coverage']): string[] {
  const notes: string[] = [];
  if (c.expected_ledgers !== null && c.ledgers_in_window < c.expected_ledgers) {
    notes.push(`Covers ${int(c.ledgers_in_window)} of ${int(c.expected_ledgers)} ledgers in this window`);
  }
  if (c.lag_ledgers !== null && c.lag_ledgers > LAG_LEDGERS) notes.push(`${int(c.lag_ledgers)} ledgers behind`);
  return notes;
}

/**
 * An info button that toggles a popover: opens on click, Enter or Space; closes on Escape, a
 * click outside, or focus leaving it. The popover describes the button even while closed.
 */
function InfoTip({ label, children }: { label: string; children: ComponentChildren }) {
  const id = useId();
  const [open, setOpen] = useState(false);
  const wrap = useRef<HTMLSpanElement>(null);
  const pop = useRef<HTMLDivElement>(null);
  // Enter/Space are handled on keydown; this swallows the click the browser may still send.
  const kbd = useRef(false);

  useEffect(() => {
    if (!open) return;
    const away = (e: Event) => { if (!wrap.current?.contains(e.target as Node)) setOpen(false); };
    document.addEventListener('pointerdown', away);
    return () => document.removeEventListener('pointerdown', away);
  }, [open]);

  // Keep the popover inside the viewport.
  useLayoutEffect(() => {
    const p = pop.current;
    if (!open || !p) return;
    p.style.transform = '';
    const r = p.getBoundingClientRect();
    const margin = 8;
    const dx = r.right > innerWidth - margin ? innerWidth - margin - r.right : r.left < margin ? margin - r.left : 0;
    if (dx !== 0) p.style.transform = `translateX(${Math.round(Math.max(dx, margin - r.left))}px)`;
  }, [open]);

  return (
    <span class="itip" ref={wrap}
      onKeyDown={(e) => { if (e.key === 'Escape' && open) { e.stopPropagation(); setOpen(false); } }}
      onFocusOut={(e) => { if (!wrap.current?.contains(e.relatedTarget as Node | null)) setOpen(false); }}>
      <button type="button" class="itip-btn" aria-label={`About ${label}`} aria-expanded={open}
        aria-controls={id} aria-describedby={id}
        onKeyDown={(e) => {
          if (e.key !== 'Enter' && e.key !== ' ') return;
          e.preventDefault();
          kbd.current = true;
          setOpen((o) => !o);
        }}
        onKeyUp={() => { setTimeout(() => { kbd.current = false; }, 0); }}
        onClick={() => { if (kbd.current) { kbd.current = false; return; } setOpen((o) => !o); }}>
        <svg width="14" height="14" viewBox="0 0 14 14" aria-hidden="true">
          <circle cx="7" cy="7" r="6" fill="none" stroke="currentColor" stroke-width="1.2" />
          <circle cx="7" cy="4.2" r="0.9" fill="currentColor" />
          <path d="M7 6.2v4.4" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
        </svg>
      </button>
      <div class="itip-pop" role="tooltip" id={id} ref={pop} tabIndex={-1} hidden={!open}>{children}</div>
    </span>
  );
}

/** The amber marker; `label` is its text for screen readers. */
const Mark = ({ label }: { label: string }) => (
  <>
    <svg class="vmark" width="12" height="12" viewBox="0 0 12 12" aria-hidden="true">
      <path d="M6 1 11 6 6 11 1 6z" fill="currentColor" />
    </svg>
    <span class="sr-only">{label} </span>
  </>
);

/** A plain click on a label link opens the Value tab in place and focuses its tab button. */
function openValueTab(e: MouseEvent) {
  if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
  e.preventDefault();
  selectTab('value');
  document.getElementById('tab-value')?.focus();
}

/** One value stat; with `link`, its label is a link to the Value tab, next to (not around) the info button. */
function Stat({ label, value, subs, tip, mark, link = false }: {
  label: string; value: string; subs: string[]; tip: ComponentChildren; mark: string | null; link?: boolean;
}) {
  return (
    <div class="stat vstat">
      <div class="k-row">
        {link ? <a class="k" href="#value" onClick={openValueTab}>{label}</a> : <span class="k">{label}</span>}
        <InfoTip label={label}>{tip}</InfoTip>
      </div>
      <span class="v num">{mark !== null && <Mark label={mark} />}{value}</span>
      {subs.map((s) => <span key={s} class="sub num">{s}</span>)}
    </div>
  );
}

const BOTH = 'A few large transfers can dominate the total; typical ledger is the median.';
const NO_PRICE = 'No XRP/RLUSD trade on the ledger yet, so XRP amounts cannot be priced.';
const n = (d: ValueData | null, f: (d: ValueData) => number) => (d ? `${int(f(d))} ` : '');

/**
 * The value report to show under the selected window (a report for another window is not), and
 * the sub-line that stands in for the numbers when there is none.
 */
function shownValue(): { d: ValueData | null; none: string | null } {
  const r = valueReport.value;
  const cur = r && (!r.running || r.window === windowSel.value) ? r : null;
  const none = cur && !cur.running ? 'Value not running' : !cur && valueError.value ? 'Value unavailable' : null;
  return { d: cur?.running ? cur : null, none };
}

/**
 * Paid, Traded and x402: three stats from `/api/value`. On Activity (`link`) their labels link
 * to the Value tab.
 */
export function ValueStats({ link = false }: { link?: boolean }) {
  const { d, none } = shownValue();
  const subs = (f: (d: ValueData) => string[]) => (d ? f(d) : none ? [none] : []);
  const notes = d ? coverageNotes(d.coverage) : [];
  // A refresh failed after this report: keep its numbers, but say since when.
  const stale = d && valueError.value && valueAt.value !== null ? `Not updated since ${hhmm(valueAt.value)}` : null;
  const mark = notes.length > 0 ? 'partial data' : stale ? 'not updated' : null;
  const noPrice = d?.xrp_price.value === null ? <p>{NO_PRICE}</p> : null;
  const extra = [...notes, ...(stale ? [stale] : [])].map((t) => <p key={t} class="warn">{t}</p>);

  return (
    <>
      <Stat label="Paid" mark={mark} link={link}
        value={d ? compactUsd(d.paid.usd) : DASH}
        subs={subs((d) => [`typical ledger ${compactUsd(d.paid.typical_usd)}`])}
        tip={<>
          <p>Payments delivered to another account, at the amount delivered. XRP at the on-ledger price, RLUSD at $1. Not counted: payments to self, failed transactions, {n(d, (d) => d.paid.unpriced)}payments in other tokens.</p>
          <p>{BOTH}</p>
          {noPrice}
          {extra}
        </>} />
      <Stat label="Traded" mark={mark} link={link}
        value={d ? compactUsd(d.traded.usd) : DASH}
        subs={subs((d) => [`typical ledger ${compactUsd(d.traded.typical_usd)}`, priceLine(d.xrp_price)])}
        tip={<>
          <p>Each exchange or AMM fill counted once, valued by its XRP side, or by its RLUSD side. Not counted: {n(d, (d) => d.traded.unpriced)}fills between other tokens.</p>
          <p>Includes trading bots' executed fills.</p>
          <p>{BOTH}</p>
          {noPrice}
          {extra}
        </>} />
      <Stat label="x402" mark={mark} link={link}
        value={d ? int(d.x402.payments) : DASH}
        subs={subs((d) => [`${int(d.x402.payers)} payers · ${int(d.x402.payees)} services`])}
        tip={<>
          <p>Payments settled by the t54 x402 facilitator, recognised by its source tag and memo. A convention, not proof; other facilitators are not counted.{d ? ` Total ${smallUsd(d.x402.usd)}.` : ''}</p>
          <p>Also counted in Paid.</p>
          {noPrice}
          {extra}
        </>} />
    </>
  );
}

/** The window's XRP price as its own stat (the Value tab's headline). */
export function PriceStat() {
  const { d, none } = shownValue();
  const p = d?.xrp_price;
  const subs = !p ? (none ? [none] : [])
    : p.value === null ? ['XRP price unknown']
    : [`${int(p.samples)} ${p.samples === 1 ? 'trade' : 'trades'}`, ...(p.as_of === null ? [] : [`as of ${hhmm(p.as_of)}`])];
  return (
    <Stat label="XRP price" mark={null}
      value={p && p.value !== null ? `$${p.value.toLocaleString('en-US', { minimumFractionDigits: 3, maximumFractionDigits: 3 })}` : DASH}
      subs={subs}
      tip={<>
        <p>RLUSD per XRP: the XRP-volume-weighted median of the window's on-ledger XRP/RLUSD trades. XRP amounts in Paid, Traded and x402 are valued at it.</p>
        {p && p.as_of !== null ? <p>No trade in this window, so the latest earlier trade is used.</p> : null}
        {p && p.value === null ? <p>{NO_PRICE}</p> : null}
      </>} />
  );
}
