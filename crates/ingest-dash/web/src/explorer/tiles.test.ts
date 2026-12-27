import { describe, expect, it } from 'vitest';
import { decodeTiles } from './tiles';

describe('decodeTiles', () => {
  it('reads a type index and a result class per transaction', () => {
    expect(decodeTiles('0a1b0cza')).toEqual([
      { type: 0, cls: 'tes' }, { type: 1, cls: 'tec' }, { type: 0, cls: 'other' }, { type: 35, cls: 'tes' },
    ]);
  });
  it('is empty for no transactions', () => {
    expect(decodeTiles('')).toEqual([]);
  });
  it('gives nothing, and does not throw, for a string it cannot read', () => {
    expect(decodeTiles('0a1')).toEqual([]);
    expect(decodeTiles('0x')).toEqual([]);
    expect(decodeTiles('!a')).toEqual([]);
  });
});
