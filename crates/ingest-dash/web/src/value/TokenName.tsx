import { useEffect, useId, useLayoutEffect, useRef, useState } from 'preact/hooks';
import type { TokenRef } from '../api';

/** What opened the popover: hover and focus close when they end; a click or a key keeps it. */
type Open = null | 'hover' | 'focus' | 'pinned';
/** A hover-opened popover waits this long before closing, so the pointer can cross to it. */
export const HOVER_CLOSE_MS = 150;

/** A value with a copy button when `navigator.clipboard` is available. */
function Copyable({ what, value }: { what: string; value: string }) {
  const [copied, setCopied] = useState(false);
  const copy = () => {
    void navigator.clipboard?.writeText(value).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    }, () => {});
  };
  return (
    <dd>
      <span class="mono tok-val">{value}</span>
      {navigator.clipboard ? (
        <button type="button" class="tok-copy" aria-label={`Copy ${what}`} onClick={copy}>{copied ? 'copied' : 'copy'}</button>
      ) : null}
    </dd>
  );
}

/**
 * A token's shown name (as text, never markup) that opens a details popover: the full code, its
 * decoded name when it has one, and the full issuer. Opens on hover, focus, click, Enter or
 * Space; closes on Escape, a click outside, or the pointer or focus leaving it, like Activity's
 * info popovers (a clicked one stays open when focus leaves to nowhere). The popover is fixed to the viewport so a scrolling table does not clip it.
 */
export function TokenName({ t, name, note }: { t: TokenRef; name: string; note?: string | null }) {
  const id = useId();
  const [open, setOpen] = useState<Open>(null);
  const wrap = useRef<HTMLSpanElement>(null);
  const btn = useRef<HTMLButtonElement>(null);
  const pop = useRef<HTMLDivElement>(null);
  // Enter/Space are handled on keydown; this swallows the click the browser may still send.
  const kbd = useRef(false);
  const toggle = () => setOpen((o) => (o === 'pinned' ? null : 'pinned'));
  const leaveTimer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const stay = () => { clearTimeout(leaveTimer.current); leaveTimer.current = undefined; };
  const enter = () => { stay(); setOpen((o) => o ?? 'hover'); };
  const leave = () => {
    stay();
    leaveTimer.current = setTimeout(() => setOpen((o) => (o === 'hover' ? null : o)), HOVER_CLOSE_MS);
  };
  useEffect(() => stay, []);

  useEffect(() => {
    if (!open) return;
    const away = (e: Event) => { if (!wrap.current?.contains(e.target as Node)) setOpen(null); };
    // Escape closes it wherever focus is (a hover-opened popover never had it).
    const esc = (e: KeyboardEvent) => { if (e.key === 'Escape') setOpen(null); };
    document.addEventListener('pointerdown', away);
    document.addEventListener('keydown', esc);
    return () => {
      document.removeEventListener('pointerdown', away);
      document.removeEventListener('keydown', esc);
    };
  }, [open]);

  // Under the name, kept inside the viewport, and following it when the page or table scrolls;
  // closed once the name scrolls sideways out of its table.
  useLayoutEffect(() => {
    const p = pop.current;
    const b = btn.current;
    if (!open || !p || !b) return;
    const box = b.closest('.tok-scroll');
    const place = () => {
      const r = b.getBoundingClientRect();
      const c = box?.getBoundingClientRect();
      if (c && (r.right < c.left || r.left > c.right)) {
        setOpen(null);
        return;
      }
      const margin = 8;
      const w = p.offsetWidth;
      p.style.top = `${Math.round(r.bottom + 4)}px`;
      p.style.left = `${Math.round(Math.max(margin, Math.min(r.left, innerWidth - margin - w)))}px`;
    };
    place();
    addEventListener('scroll', place, true);
    addEventListener('resize', place);
    return () => { removeEventListener('scroll', place, true); removeEventListener('resize', place); };
  }, [open]);

  const decoded = t.label !== 'UNKNOWN' && t.label !== t.currency ? t.label : null;
  return (
    <span class="tok" ref={wrap}
      onMouseEnter={enter}
      onMouseLeave={leave}
      onKeyDown={(e) => { if (e.key === 'Escape' && open) { e.stopPropagation(); setOpen(null); } }}
      onFocusOut={(e) => {
        // Focus going nowhere (Safari does not focus a clicked button; a click on the popover's
        // text) leaves a pinned popover open; focus moving to another element outside closes it.
        const to = e.relatedTarget as Node | null;
        if (wrap.current?.contains(to)) return;
        setOpen((o) => (o === 'pinned' && to === null ? o : null));
      }}>
      <button type="button" class="tok-name" ref={btn} aria-expanded={open !== null} aria-controls={id}
        onFocus={() => setOpen((o) => o ?? 'focus')}
        onKeyDown={(e) => {
          if (e.key !== 'Enter' && e.key !== ' ') return;
          e.preventDefault();
          kbd.current = true;
          toggle();
        }}
        onKeyUp={() => { setTimeout(() => { kbd.current = false; }, 0); }}
        onClick={() => { if (kbd.current) { kbd.current = false; return; } toggle(); }}>
        {name}
      </button>
      <div class="itip-pop tok-pop" role="group" aria-label={`${name} details`} id={id} ref={pop} hidden={open === null}
        onMouseEnter={stay} onMouseLeave={leave}>
        <dl>
          <dt>Code</dt>
          <Copyable what="code" value={t.currency} />
          {decoded !== null ? <><dt>Name</dt><dd>{decoded}</dd></> : null}
          <dt>Issuer</dt>
          {t.issuer ? <Copyable what="issuer" value={t.issuer} /> : <dd>—</dd>}
        </dl>
        {note ? <p>{note}</p> : null}
      </div>
    </span>
  );
}
