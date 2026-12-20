/** Path for a polyline where `undefined` (a missing bucket) breaks the line. */
export function sparkPath(values: readonly (number | undefined)[], w: number, h: number): string {
  const defined = values.filter((v): v is number => v !== undefined);
  if (defined.length === 0) return '';
  const max = Math.max(...defined, 1e-9);
  const pad = 3;
  const n = values.length;
  const x = (i: number) => (n <= 1 ? w / 2 : (i / (n - 1)) * w);
  const y = (v: number) => h - pad - (v / max) * (h - 2 * pad);
  let d = '';
  let pen = false;
  values.forEach((v, i) => {
    if (v === undefined) { pen = false; return; }
    const px = x(i).toFixed(1), py = y(v).toFixed(1);
    d += pen ? `L${px} ${py}` : `M${px} ${py}`;
    // a lone point is drawn as a zero-length segment (round caps make it a dot)
    if (!pen && (i === n - 1 || values[i + 1] === undefined)) d += `L${px} ${py}`;
    pen = true;
  });
  return d;
}

export function Sparkline({ values, color, w = 96, h = 40 }: { values: readonly (number | undefined)[]; color: string; w?: number; h?: number }) {
  return (
    <svg class="spark" width={w} height={h} viewBox={`0 0 ${w} ${h}`} aria-hidden="true" focusable="false">
      <path d={sparkPath(values, w, h)} fill="none" stroke={color} stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" />
    </svg>
  );
}
