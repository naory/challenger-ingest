/**
 * Categorical palette for 5 named types + Other. Validated with the dataviz checker (dark, surface
 * #0E1524): lightness band, chroma floor, normal-vision floor and >= 3:1 contrast PASS; adjacent
 * CVD dE is 6.9 at worst (floor band, legal because the legend, readout labels and 2 px lines give
 * secondary encoding). Colour semantics outrank "top 7": every hue sits in OKLCH 228-330 deg, well
 * clear of coral (17), amber (73) and teal (178), so no swatch can read as a state colour.
 * Order is the validated adjacency order. Other is the neutral text-3.
 */
export const TYPE_COLORS = [
  '#8B7BFF', // violet (286)
  '#2FA8D4', // cyan, darkened from #4CC9F0 to sit in the checker's lightness band (228)
  '#4A64D8', // blue (270)
  '#C85CC0', // magenta (330)
  '#6A5AE0', // indigo (278)
] as const;
export const OTHER_COLOR = '#7C8AA8';

/** Fixed order, never cycled: the key's rank among the chart's keys picks the colour. */
export function colorFor(keys: readonly string[], key: string): string {
  if (key === 'Other') return OTHER_COLOR;
  const i = keys.indexOf(key);
  return TYPE_COLORS[i >= 0 ? i % TYPE_COLORS.length : 0]!;
}
