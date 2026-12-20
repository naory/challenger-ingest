import { describe, expect, it } from 'vitest';

// No @types/node in this project: load fs dynamically through an untyped specifier.
const fsName: string = 'node:fs';
const { readFileSync } = (await import(/* @vite-ignore */ fsName)) as { readFileSync: (u: URL, enc: string) => string };
const css = (p: string) => readFileSync(new URL(p, import.meta.url), 'utf8');
const media = (c: string, q: string) => c.slice(c.indexOf(`@media (${q})`));

describe('mobile layout rules', () => {
  it('heartbeat header is sticky', () => {
    expect(css('./heartbeat/heartbeat.css')).toMatch(/\.hb \{[^}]*position: sticky/);
  });
  it('375 px: single column and compact heartbeat', () => {
    const m = media(css('./app.css'), 'max-width: 480px');
    expect(m).toMatch(/main, \.stats \{[^}]*grid-template-columns: minmax\(0, 1fr\)/);
    expect(m).toMatch(/\.hb-brand, \.hb-avg, \.hb-src \{ display: none/);
  });
  it('strip hidden below 420 px', () => {
    expect(css('./app.css')).toMatch(/@media \(max-width: 419px\) \{[^}]*\.strip[^}]*display: none/);
  });
});

describe('motion rules', () => {
  it('the chart tip glow is one-shot, never an endless pulse', () => {
    const c = css('./activity/activity.css');
    expect(c).toMatch(/\.tip-glow\.glow \{ animation: [^;]* 1; \}/);
    expect(c).not.toMatch(/infinite/);
    expect(c).toMatch(/prefers-reduced-motion: reduce\) \{ \.tip-glow\.glow \{ animation: none/);
  });
});

describe('font licences', () => {
  it('ships the OFL texts of both bundled fonts in public/licenses', () => {
    for (const f of ['inter-OFL.txt', 'jetbrains-mono-OFL.txt']) {
      expect(css(`../public/licenses/${f}`)).toContain('SIL Open Font License, Version 1.1');
    }
  });
});

describe('value KPIs layout', () => {
  it('375 px: the Value readout sticks below the heartbeat and keeps a fixed height', () => {
    const m = media(css('./value/value.css'), 'max-width: 480px');
    expect(m).toMatch(/\.value-charts-readout \{[^}]*position: sticky/);
    expect(m).toMatch(/\.value-charts-readout \{[^}]*top: var\(--hb-h/);
    expect(m).toMatch(/\.value-charts-readout \{[^}]*z-index: 5/);
    expect(m).toMatch(/\.value-charts-readout \{[^}]*min-height: /);
  });
  it('375 px: the seven Activity stats fit two rows (four columns, Coverage spans two)', () => {
    const m = media(css('./activity/activity.css'), 'max-width: 480px');
    expect(m).toMatch(/\.stats\.act-stats \{[^}]*grid-template-columns: repeat\(4, minmax\(0, 1fr\)\)/);
    expect(m).toMatch(/\.act-stats \.cov \{[^}]*grid-column: span 2/);
  });
  it('375 px: the five Value tab headline stats fit two rows (three columns, Coverage spans two)', () => {
    const m = media(css('./value/value.css'), 'max-width: 480px');
    expect(m).toMatch(/\.stats\.value-stats \{[^}]*grid-template-columns: repeat\(3, minmax\(0, 1fr\)\)/);
    expect(m).toMatch(/\.value-stats \.cov \{[^}]*grid-column: span 2/);
  });
});

describe('value charts layout', () => {
  it('fits_375px: the charts are stacked, one full-width column', () => {
    const c = css('./value/value.css');
    expect(c).toMatch(/\.value-charts \{[^}]*grid-template-columns: minmax\(0, 1fr\)/);
    expect(c).toMatch(/\.value-charts \.plot svg \{[^}]*width: 100%/);
    expect(c).not.toMatch(/\.value-charts \{[^}]*repeat\(/);
  });
});

describe('value token tables layout', () => {
  it('fits_375px: the tables scroll horizontally and the two sit in one column on phones', () => {
    const c = css('./value/value.css');
    expect(c).toMatch(/\.tok-scroll \{[^}]*overflow-x: auto/);
    expect(c).toMatch(/\.value-tokens \{[^}]*grid-template-columns: repeat\(auto-fit, minmax\(min\(100%, /);
    // Numbers stay on one line, so a long name scrolls rather than squeezing them.
    expect(c).toMatch(/\.value-tokens \.num \{[^}]*white-space: nowrap/);
  });
});
