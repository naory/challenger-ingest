import { CoverageStat } from '../activity/StatRow';
import { valueReport } from '../activity/value';
import { PriceStat, ValueStats } from '../activity/ValueStats';
import { hhmm } from '../batch/format';
import { windowSel } from '../store';
import { valueSeries, valueSeriesAt, valueSeriesError, valueTokens, valueTokensAt, valueTokensError } from './store';
import { TokenTables } from './TokenTables';
import { ValueCharts } from './ValueCharts';
import '../activity/activity.css';
import './value.css';

/** "Showing data from hh:mm; refresh failed": a refresh failed after the data shown. */
const staleNote = (at: number | null) => (
  <p class="stale-note" role="status">{`Showing data from ${at === null ? 'earlier' : hhmm(at)}; refresh failed`}</p>
);

/**
 * The Value tab body: headline from `/api/value`, charts from `/api/value/series`, token tables
 * from `/api/value/tokens` (polling is started by the app).
 */
export function ValueTab() {
  const r = valueReport.value;
  const s = valueSeries.value;
  const tk = valueTokens.value;
  // All come from the same side database: any one not running stops the tab.
  const down = r && !r.running ? r : s && !s.running ? s : tk && !tk.running ? tk : null;
  if (down) {
    return (
      <section class="chart-card value-state">
        <p class="state-title">Value not running</p>
        <p class="reason">{down.reason}</p>
      </section>
    );
  }
  const err = valueSeriesError.value;
  const at = valueSeriesAt.value;
  // A series for another window (kept until the new one lands) is not drawn under this one.
  const shown = s && s.running && s.window === windowSel.value ? s : null;
  const tokErr = valueTokensError.value;
  const tokens = tk && tk.running && tk.window === windowSel.value ? tk : null;
  return (
    <>
      <section class="stats value-stats" aria-label="Value statistics">
        <ValueStats />
        <PriceStat />
        <CoverageStat />
      </section>
      <div class="value-charts">
        {shown ? (
          <>
            {/* A refresh failed after this series: keep it, but say since when. */}
            {err ? staleNote(at) : null}
            <ValueCharts s={shown} />
          </>
        ) : (
          <section class="chart-card value-state" aria-live="polite">
            {err ? `Could not load value over time: ${err}` : 'Loading value over time…'}
          </section>
        )}
      </div>
      <div class="value-tokens-slot">
        {tokens ? (
          <>
            {tokErr ? staleNote(valueTokensAt.value) : null}
            <TokenTables t={tokens} />
          </>
        ) : (
          <section class="chart-card value-state" aria-live="polite">
            {tokErr ? `Could not load top tokens: ${tokErr}` : 'Loading top tokens…'}
          </section>
        )}
      </div>
    </>
  );
}
