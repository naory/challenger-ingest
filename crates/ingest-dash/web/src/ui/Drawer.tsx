import type { ComponentChildren } from 'preact';
import { useEffect, useRef } from 'preact/hooks';
import './ui.css';

const FOCUSABLE = 'button:not([disabled]), [href], input:not([disabled]), select, textarea, [tabindex]:not([tabindex="-1"])';

/** Right drawer (bottom sheet below 640 px). Esc closes, Tab is trapped, focus returns on close. */
export function Drawer({ open, onClose, title, children }: { open: boolean; onClose: () => void; title: string; children: ComponentChildren }) {
  const panel = useRef<HTMLDivElement>(null);
  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => {
    if (!open) return;
    const prev = document.activeElement as HTMLElement | null;
    panel.current?.querySelector<HTMLElement>(FOCUSABLE)?.focus();
    // On document, so Esc and the Tab trap survive a click on non-focusable drawer text.
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') { e.preventDefault(); close.current(); return; }
      if (e.key !== 'Tab' || !panel.current) return;
      const p = panel.current;
      const f = [...p.querySelectorAll<HTMLElement>(FOCUSABLE)];
      if (f.length === 0) return;
      const first = f[0]!, last = f.at(-1)!;
      const a = document.activeElement;
      const inside = p.contains(a) && a !== p;
      if (e.shiftKey && (a === first || !inside)) { e.preventDefault(); last.focus(); }
      else if (!e.shiftKey && (a === last || !inside)) { e.preventDefault(); first.focus(); }
    };
    document.addEventListener('keydown', onKey);
    return () => { document.removeEventListener('keydown', onKey); prev?.focus?.(); };
  }, [open]);
  if (!open) return null;

  return (
    <div class="drawer-root">
      <div class="drawer-scrim" onClick={onClose} />
      <div class="drawer" role="dialog" aria-modal="true" aria-labelledby="drawer-title" tabIndex={-1} ref={panel}>
        <div class="drawer-head">
          <h2 id="drawer-title">{title}</h2>
          <button type="button" class="btn" onClick={onClose} aria-label="Close">Close</button>
        </div>
        <div class="drawer-body">{children}</div>
      </div>
    </div>
  );
}
