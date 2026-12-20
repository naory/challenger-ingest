import { useEffect, useRef } from 'preact/hooks';
import { startClock, now } from '../clock';
import { pageHidden, reducedMotion } from '../motion';
import { clockOffsetS, snapshot, streamUp } from '../store';
import { formatAgo, liveState } from '../time';
import { DigitRoll } from './DigitRoll';
import { LedgerStrip } from './LedgerStrip';
import { chipFor, LiveChip, sourceKind } from './LiveChip';
import './heartbeat.css';

/** 3 animations per second at most (ring, digit roll and strip slide start together). */
const MIN_GAP_MS = 350;

const SRC_LABEL = {
  light: 'verified by light node',
  backfill: 'backfilled',
  unknown: 'provenance unknown',
} as const;

export function Heartbeat() {
  useEffect(() => startClock(), []);
  // Publish the header's height (it wraps to 72-92 px on phones) for sticky elements below it.
  const hdr = useRef<HTMLElement>(null);
  useEffect(() => {
    const el = hdr.current;
    if (!el) return;
    const set = () => document.documentElement.style.setProperty('--hb-h', `${el.offsetHeight}px`);
    set();
    if (typeof ResizeObserver === 'undefined') return;
    const ro = new ResizeObserver(set);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  const snap = snapshot.value;
  const tip = snap?.tip ?? null;
  const { state, ageS } = liveState(tip?.close_time ?? null, now.value / 1000, clockOffsetS.value, streamUp.value);

  // New-tip animations are decided synchronously during render from the previous seq (no
  // effect + setState, so the strip renders once per tip). Rate limit: only a +1 step at least
  // MIN_GAP_MS after the previous animation start animates, so at most 3 per second.
  const prev = useRef<number | null>(null);
  const fired = useRef<number | null>(null);
  const lastStart = useRef(-Infinity);
  const seq = tip?.seq ?? null;
  if (seq !== prev.current) {
    const t = Date.now();
    if (prev.current !== null && seq !== null && seq - prev.current === 1 && t - lastStart.current >= MIN_GAP_MS) {
      fired.current = seq;
      lastStart.current = t;
    }
    prev.current = seq;
  }
  const isNew = seq !== null && fired.current === seq;
  const chip = chipFor(state, ageS, tip?.source);
  const animate = isNew && !reducedMotion.value;
  const showRing = animate && chip.tone === 'verified';

  const src = sourceKind(tip?.source);
  const hdrSource = state === 'live' ? null : src;

  return (
    <header ref={hdr} class={`hb${pageHidden.value ? ' hb-paused' : ''}`} id="slot-heartbeat">
      <div class="hb-main">
        <span class={`mark mark-${chip.tone}`} aria-hidden="true">
          <span class="mark-dot" />
          {showRing && <span key={tip!.seq} class="ring" data-seq={tip!.seq} />}
        </span>
        <div class="hb-text">
          <div class="hb-line">
            <span class="hb-brand">XRPL</span>
            {tip ? (
              <>
                <span class="hb-ledger">Ledger <span aria-hidden="true">#</span><DigitRoll value={tip.seq} animate={animate} /></span>
                <span class="hb-ago num">closed {formatAgo(ageS)} ago</span>
                {hdrSource && <span class={`hb-src hb-src-${hdrSource}`}>{SRC_LABEL[hdrSource]}</span>}
              </>
            ) : (
              <span class="hb-ago">Waiting for the first ledger</span>
            )}
          </div>
          <LiveChip state={state} ageS={ageS} source={tip?.source} />
        </div>
      </div>
      <div class="hb-side">
        <LedgerStrip cadence={snap?.cadence ?? []} gaps={snap?.cadence_gaps ?? []} slide={animate} />
        <span class="hb-avg num">
          {snap?.avg_close_s != null ? `avg close ${snap.avg_close_s.toFixed(1)} s` : 'avg close n/a'}
        </span>
      </div>
    </header>
  );
}
