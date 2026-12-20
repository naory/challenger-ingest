// @vitest-environment jsdom
import { cleanup, fireEvent, render } from '@testing-library/preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { snapOf } from '../activity/testutil';
import { loadError, snapshot, streamUp } from '../store';
import { Boot } from './Boot';

beforeEach(() => { streamUp.value = false; loadError.value = null; snapshot.value = null; });
afterEach(() => { cleanup(); vi.unstubAllGlobals(); loadError.value = null; snapshot.value = null; });

describe('Boot', () => {
  it('shows real steps and skeletons while loading', () => {
    const { container } = render(<Boot />);
    for (const t of ['Connecting', 'Loading snapshot', 'Waiting for first ledger']) expect(container.textContent).toContain(t);
    expect(container.querySelector('.skeleton')).not.toBeNull();
    expect(container.querySelector('[aria-live]')).toBeNull();
  });

  it('empty_database_message', () => {
    snapshot.value = snapOf([], {}, { tip: null });
    const { container } = render(<Boot />);
    expect(container.textContent).toContain('No ledgers yet – is ingest-process running?');
  });

  it('fetch_error_shows_retry', async () => {
    const f = vi.fn(async () => { throw new Error('boom'); });
    vi.stubGlobal('fetch', f);
    loadError.value = 'Error: boom';
    const { container, getByRole } = render(<Boot />);
    expect(container.textContent).toContain('boom');
    expect(container.querySelector('.spinner')).toBeNull();
    await act(async () => { fireEvent.click(getByRole('button', { name: 'Retry' })); });
    expect(f).toHaveBeenCalledTimes(1);
  });
});
