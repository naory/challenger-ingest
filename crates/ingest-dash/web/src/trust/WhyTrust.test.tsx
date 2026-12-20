// @vitest-environment jsdom
import { cleanup, fireEvent, render } from '@testing-library/preact';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { reducedMotion } from '../motion';
import { snapshot } from '../store';
import { snapOf } from '../activity/testutil';
import { WhyTrust } from './WhyTrust';

afterEach(() => { cleanup(); snapshot.value = null; localStorage.clear(); });

describe('WhyTrust', () => {
  it('drawer_closes_on_escape_and_traps_focus', () => {
    const onClose = vi.fn();
    const { getByRole } = render(<><button>outside</button><WhyTrust open onClose={onClose} /></>);
    const dlg = getByRole('dialog');
    const f = [...dlg.querySelectorAll<HTMLElement>('button, [href], input')];
    expect(f.length).toBeGreaterThan(2);
    expect(dlg.contains(document.activeElement)).toBe(true);
    f.at(-1)!.focus();
    fireEvent.keyDown(f.at(-1)!, { key: 'Tab' });
    expect(document.activeElement).toBe(f[0]);
    fireEvent.keyDown(f[0]!, { key: 'Tab', shiftKey: true });
    expect(document.activeElement).toBe(f.at(-1));
    fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('esc_and_tab_trap_survive_a_click_on_drawer_text', () => {
    const onClose = vi.fn();
    const { getByRole, getByText } = render(<WhyTrust open onClose={onClose} />);
    const dlg = getByRole('dialog');
    expect(dlg.getAttribute('tabindex')).toBe('-1');
    // clicking non-focusable text leaves focus on the panel/body, outside the focusable set
    (getByText('Credits') as HTMLElement).click();
    dlg.focus();
    fireEvent.keyDown(document.body, { key: 'Tab' });
    expect(dlg.contains(document.activeElement) && document.activeElement !== dlg).toBe(true);
    fireEvent.keyDown(document.body, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('focus_returns_to_the_opener_on_close', () => {
    const Host = ({ open }: { open: boolean }) => <><button id="opener">open</button><WhyTrust open={open} onClose={() => {}} /></>;
    const { rerender, container } = render(<Host open={false} />);
    const opener = container.querySelector<HTMLElement>('#opener')!;
    opener.focus();
    rerender(<Host open />);
    expect(document.activeElement).not.toBe(opener);
    rerender(<Host open={false} />);
    expect(document.activeElement).toBe(opener);
  });

  it('renders nothing when closed', () => {
    const { queryByRole } = render(<WhyTrust open={false} onClose={() => {}} />);
    expect(queryByRole('dialog')).toBeNull();
  });

  it('drawer_shows_server_not_recorded_for_null', () => {
    const s = snapOf([], {});
    s.coverage.backfill_servers = ['s1.ripple.com', null];
    snapshot.value = s;
    const { getByRole } = render(<WhyTrust open onClose={() => {}} />);
    const t = getByRole('dialog').textContent!;
    expect(t).toContain('s1.ripple.com');
    expect(t).toContain('server not recorded');
    expect(t).toContain('ingest-process --classify-sources');
    expect(t).toContain('Built on Challenger Light (MIT). Not affiliated with its authors.');
    expect(t).toContain('transaction tree root');
    expect(t).not.toMatch(/on your device|full history|no rate limits/i);
  });

  it('motion switch persists and updates reducedMotion', () => {
    const { getByRole } = render(<WhyTrust open onClose={() => {}} />);
    fireEvent.click(getByRole('button', { name: 'Reduced' }));
    expect(localStorage.getItem('motion')).toBe('reduced');
    expect(reducedMotion.value).toBe(true);
    fireEvent.click(getByRole('button', { name: 'Full' }));
    expect(localStorage.getItem('motion')).toBe('full');
  });
});
