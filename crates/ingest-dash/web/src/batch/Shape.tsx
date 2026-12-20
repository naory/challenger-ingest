import type { BatchShape } from '../api';
import { fmtShare, MODE_LABEL } from './format';
import '../activity/activity.css';
import './batch.css';

type Part = { label: string; n: number };

function Line({ k, parts }: { k: string; parts: Part[] }) {
  const total = parts.reduce((s, p) => s + p.n, 0);
  return (
    <div class="shape-row">
      <dt>{k}</dt>
      <dd>
        {total === 0 ? '–' : parts.filter((p) => p.n > 0).map((p, i) => (
          <span class="shape-part" key={p.label}>
            {i > 0 ? <span class="sep" aria-hidden="true"> · </span> : null}
            {p.label} <span class="num">{fmtShare(p.n / total)}</span>
          </span>
        ))}
      </dd>
    </div>
  );
}

/** Mode, inner-transaction count and single versus multi-account, each as shares of batches. */
export function Shape({ s }: { s: BatchShape }) {
  const byCount = (a: Part, b: Part) => b.n - a.n || (a.label < b.label ? -1 : 1);
  const modes = Object.entries(s.mode).map(([k, n]) => ({ label: MODE_LABEL[k] ?? k, n })).sort(byCount);
  const inner = Object.entries(s.n_inner)
    .sort(([a], [b]) => Number(a) - Number(b))
    .map(([k, n]) => ({ label: `${k} inner`, n }));
  const accounts = [{ label: 'Multi-account', n: s.accounts.multi }, { label: 'Single account', n: s.accounts.single }];
  return (
    <section class="chart-card shape" aria-labelledby="shape-h">
      <h2 class="chart-title" id="shape-h">Shape</h2>
      <dl>
        <Line k="Mode" parts={modes} />
        <Line k="Inner transactions" parts={inner} />
        <Line k="Accounts" parts={accounts} />
      </dl>
    </section>
  );
}
