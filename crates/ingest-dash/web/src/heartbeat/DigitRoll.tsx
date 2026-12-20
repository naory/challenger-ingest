import { reducedMotion } from '../motion';

/**
 * Ledger number. A digit that changes remounts and rolls in (400 ms, transform + opacity only).
 * Reduced motion: plain swap. Not an aria-live region; the label carries the whole number.
 */
export function DigitRoll({ value, animate }: { value: number; animate: boolean }) {
  const text = value.toLocaleString('en-US');
  const roll = animate && !reducedMotion.value;
  return (
    <span class="digits mono" role="img" aria-label={text}>
      {[...text].map((ch, i) => (
        // Keyed from the right so a digit keeps its column; the digit itself is in the key so it remounts on change.
        <span key={`${text.length - i}:${ch}`} class={roll && ch !== ',' ? 'dg dg-roll' : 'dg'} aria-hidden="true">{ch}</span>
      ))}
    </span>
  );
}
