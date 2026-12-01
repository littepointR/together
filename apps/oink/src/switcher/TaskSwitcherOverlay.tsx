// SPDX-License-Identifier: GPL-3.0-only

import { useEffect } from 'react';
import type { TaskSwitcherItem, TaskSwitcherState } from '../api/types';
import { tr } from '../i18n';

function modeLabel(item: TaskSwitcherItem): string {
  if (item.mode === 'local') return tr('本机');
  if (item.mode === 'window') return tr('应用窗口');
  if (item.mode === 'projected') return item.fullscreen ? tr('全屏投射') : tr('窗口投射');
  return tr('跨屏直控');
}

export function TaskSwitcherOverlay({
  state,
  onSelect,
  onCancel,
}: {
  state: TaskSwitcherState | null;
  onSelect: (index: number) => void;
  onCancel: () => void;
}) {
  useEffect(() => {
    if (!state?.open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        onCancel();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [state?.open, onCancel]);

  if (!state?.open || !state.items.length) return null;

  return (
    <div
      className="task-switcher-backdrop"
      role="presentation"
      onClick={(e) => {
        if (e.target === e.currentTarget) onCancel();
      }}
    >
      <div
        className="task-switcher"
        role="dialog"
        aria-modal="false"
        aria-label={tr('跨设备任务切换器')}
      >
        <div className="task-switcher__cards" role="listbox" aria-label={tr('在线设备')}>
          {state.items.map((item, idx) => {
            const selected = idx === state.selected;
            return (
              <button
                key={`${item.device}:${item.session_id ?? 'phys'}:${item.window_id ?? 'dev'}`}
                type="button"
                role="option"
                aria-selected={selected}
                className="task-switcher__card"
                data-selected={selected ? 'true' : undefined}
                data-mode={item.mode}
                onClick={() => onSelect(idx)}
              >
                <div className="task-switcher__preview">
                  {item.thumbnail ? (
                    <img className="task-switcher__thumb" src={item.thumbnail} alt={item.name} />
                  ) : (
                    <svg className="task-switcher__placeholder" viewBox="0 0 64 40" aria-hidden="true" fill="none" stroke="currentColor" strokeWidth="2.2">
                      <rect x="8" y="6" width="48" height="28" rx="4" />
                      <path d="M24 38h16" />
                    </svg>
                  )}
                  <span className="task-switcher__badge">{modeLabel(item)}</span>
                  {item.focused && <span className="task-switcher__active-dot" aria-label={tr('当前焦点')} />}
                </div>
                <span className="task-switcher__name">{item.name}</span>
                {item.app_name && <span className="task-switcher__sub">{item.app_name}</span>}
              </button>
            );
          })}
        </div>
        <div className="task-switcher__hint">{tr('点击卡片或松开快捷键切换，Esc 取消')}</div>
      </div>
    </div>
  );
}
