import { fmtShare, int } from '../batch/format';

export interface SharePart { k: string; label: string; color: string; n: number }

/** One bar split into shares, every part named with its share and count in the key below it. */
export function ShareBar({ parts }: { parts: SharePart[] }) {
  const total = parts.reduce((s, p) => s + p.n, 0);
  const shown = parts.filter((p) => p.n > 0).map((p) => ({ ...p, text: `${p.label} ${fmtShare(p.n / total)} · ${int(p.n)}` }));
  return (
    <>
      <div class="mix-bar" aria-hidden="true">
        {shown.map((p) => <span key={p.k} title={p.text} style={{ flexGrow: p.n, background: p.color }} />)}
      </div>
      <ul class="mix-key">
        {shown.map((p) => (
          <li key={p.k}>
            <svg width="10" height="10" aria-hidden="true"><rect width="10" height="10" rx="2" fill={p.color} /></svg>
            <span class="num">{p.text}</span>
          </li>
        ))}
      </ul>
    </>
  );
}
