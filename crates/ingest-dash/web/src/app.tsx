import { useEffect, useRef, useState } from 'preact/hooks';
import { WINDOWS } from './api';
import { ActivityChart } from './activity/ActivityChart';
import { StatRow } from './activity/StatRow';
import { startValuePolling } from './activity/value';
import { TypeTable } from './activity/TypeTable';
import { BatchTab } from './batch/BatchTab';
import { startBatchPolling } from './batch/store';
import { Boot } from './boot/Boot';
import { BotsTab } from './bots/BotsTab';
import { startBotsPolling } from './bots/store';
import { EventsTab } from './events/EventsTab';
import { ExplorerTab } from './explorer/ExplorerTab';
import { startExplorer } from './explorer/store';
import { startUnusualPolling } from './events/store';
import { Heartbeat } from './heartbeat/Heartbeat';
import { reducedMotion } from './motion';
import { RouteTab } from './route/RouteTab';
import { startRoutePolling } from './route/store';
import { loadSnapshot, selectTab, selectWindow, snapshot, syncTabWithHash, tabSel, windowSel, wireEvents, type Tab } from './store';
import { WhyTrust } from './trust/WhyTrust';
import { startValueSeriesPolling } from './value/store';
import { ValueTab } from './value/ValueTab';

const TABS: [Tab, string][] = [['activity', 'Activity'], ['batch', 'Batch'], ['value', 'Value'], ['swaps', 'Swaps'], ['bots', 'Bots'], ['events', 'Events'], ['explorer', 'Explorer']];

/** Arrow keys move between tabs (roving tabindex), selecting and focusing the next one. */
function onTabKey(e: KeyboardEvent) {
  const d = e.key === 'ArrowRight' ? 1 : e.key === 'ArrowLeft' ? -1 : 0;
  if (d === 0) return;
  e.preventDefault();
  const i = TABS.findIndex(([id]) => id === tabSel.value);
  const [next] = TABS[(i + d + TABS.length) % TABS.length]!;
  selectTab(next);
  document.getElementById(`tab-${next}`)?.focus();
}

export function App() {
  const [trust, setTrust] = useState(false);
  const trustBtn = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    void loadSnapshot();
    return wireEvents();
  }, []);
  useEffect(() => syncTabWithHash(), []);
  const tab = tabSel.value;
  // The Batch tab polls only while it is selected (and the page is visible).
  useEffect(() => (tab === 'batch' ? startBatchPolling() : undefined), [tab]);
  // The value stats poll while Activity or Value is selected (and the page is visible); moving
  // between those two keeps the same poller.
  const valueStats = tab === 'activity' || tab === 'value';
  useEffect(() => (valueStats ? startValuePolling() : undefined), [valueStats]);
  // The value series polls only while the Value tab is selected (and the page is visible).
  useEffect(() => (tab === 'value' ? startValueSeriesPolling() : undefined), [tab]);
  // The Swaps tab polls only while it is selected (and the page is visible).
  useEffect(() => (tab === 'swaps' ? startRoutePolling() : undefined), [tab]);
  // The Bots tab polls only while it is selected (and the page is visible).
  useEffect(() => (tab === 'bots' ? startBotsPolling() : undefined), [tab]);
  // The Events tab polls only while it is selected (and the page is visible).
  useEffect(() => (tab === 'events' ? startUnusualPolling() : undefined), [tab]);
  // The Explorer tab loads only while it is selected (and the page is visible).
  useEffect(() => (tab === 'explorer' ? startExplorer() : undefined), [tab]);
  // The in-app switch also stops CSS animations (the OS flag is handled by media queries).
  useEffect(() => {
    document.documentElement.dataset.motion = reducedMotion.value ? 'reduced' : 'full';
  }, [reducedMotion.value]);

  const s = snapshot.value;
  return (
    <div class="shell">
      <Heartbeat />
      <div class="bar">
        <div class="tabs" role="tablist" aria-label="Views" onKeyDown={onTabKey}>
          {TABS.map(([id, label]) => (
            <button key={id} type="button" class="tab" role="tab" id={`tab-${id}`} aria-controls="panel"
              aria-selected={tab === id} tabIndex={tab === id ? 0 : -1} onClick={() => selectTab(id)}>{label}</button>
          ))}
        </div>
        <div class="bar-right">
          <button type="button" class="btn trust-btn" ref={trustBtn} onClick={() => setTrust(true)}>Why trust?</button>
          {/* Events always show the last 7 days; the Explorer shows ledgers, not a window. */}
          {tab === 'events' || tab === 'explorer' ? null : (
            <div class="seg" role="group" aria-label="Time window">
              {WINDOWS.map((w) => (
                <button key={w} aria-pressed={windowSel.value === w} onClick={() => selectWindow(w)}>
                  {w}
                </button>
              ))}
            </div>
          )}
        </div>
      </div>
      <main>
        <div class="panel" id="panel" role="tabpanel" aria-labelledby={`tab-${tab}`}>
          {tab === 'batch' ? (
            <BatchTab />
          ) : tab === 'value' ? (
            <ValueTab />
          ) : tab === 'swaps' ? (
            <RouteTab />
          ) : tab === 'bots' ? (
            <BotsTab />
          ) : tab === 'events' ? (
            <EventsTab />
          ) : tab === 'explorer' ? (
            <ExplorerTab />
          ) : s && s.tip ? (
            <>
              <StatRow />
              <ActivityChart />
              <TypeTable />
            </>
          ) : (
            <Boot />
          )}
        </div>
      </main>
      <WhyTrust open={trust} onClose={() => setTrust(false)} />
    </div>
  );
}
