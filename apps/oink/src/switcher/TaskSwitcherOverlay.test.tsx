// @vitest-environment jsdom
// SPDX-License-Identifier: GPL-3.0-only

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { TaskSwitcherOverlay } from './TaskSwitcherOverlay';
import { setLanguage } from '../i18n';
import type { TaskSwitcherState } from '../api/types';

afterEach(cleanup);
beforeEach(() => {
  setLanguage('zh-Hans');
});

const SAMPLE_STATE: TaskSwitcherState = {
  open: true,
  selected: 2,
  items: [
    {
      device: '11'.repeat(32),
      name: 'MacBook Pro',
      mode: 'local',
      focused: true,
    },
    {
      device: '22'.repeat(32),
      name: 'Workstation',
      mode: 'physical',
      thumbnail: 'data:image/jpeg;base64,/9j/4AAQ',
    },
    {
      device: '33'.repeat(32),
      name: 'Studio Display',
      mode: 'projected',
      session_id: 9,
      fullscreen: true,
      thumbnail: 'data:image/jpeg;base64,/9j/4AAQ',
    },
    {
      device: '33'.repeat(32),
      name: 'zsh — together',
      mode: 'window',
      window_id: 101,
      app_name: 'Terminal · Studio Display',
    },
  ],
};

describe('TaskSwitcherOverlay', () => {
  it('renders nothing when closed', () => {
    const { container } = render(
      <TaskSwitcherOverlay state={{ ...SAMPLE_STATE, open: false }} onSelect={vi.fn()} onCancel={vi.fn()} />,
    );
    expect(container.firstChild).toBeNull();
  });

  it('renders local, physical, and projected cards with selection and thumbnails, and commits on click', () => {
    const onSelect = vi.fn();
    const onCancel = vi.fn();
    render(<TaskSwitcherOverlay state={SAMPLE_STATE} onSelect={onSelect} onCancel={onCancel} />);

    const options = screen.getAllByRole('option');
    expect(options).toHaveLength(4);
    expect(options[2].getAttribute('aria-selected')).toBe('true');
    expect(options[2].textContent).toContain('全屏投射');
    expect(options[3].textContent).toContain('应用窗口');
    expect(options[3].textContent).toContain('Terminal · Studio Display');
    expect(options[1].textContent).toContain('跨屏直控');
    expect(options[0].textContent).toContain('本机');

    expect(screen.getAllByRole('img')).toHaveLength(2);
    fireEvent.click(options[1]);
    expect(onSelect).toHaveBeenCalledWith(1);

    fireEvent.keyDown(window, { key: 'Escape' });
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it.each([
    ['en', 'Full-screen view'],
    ['ja', '全画面投影'],
    ['ko', '전체 화면 투사'],
  ] as const)('localizes mode badges in %s', (lang, expected) => {
    setLanguage(lang);
    render(<TaskSwitcherOverlay state={SAMPLE_STATE} onSelect={vi.fn()} onCancel={vi.fn()} />);
    expect(screen.getAllByRole('option')[2].textContent).toContain(expected);
  });
});
