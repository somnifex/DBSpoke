import { createContext, useContext, useLayoutEffect, useRef } from 'react';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { desktop } from './api';
import { confirmAction } from './confirmAction';

export type PaneStatus = { busy?: boolean; reason?: string };
export const PaneContext = createContext<{id: string; states: Map<string, PaneStatus>} | null>(null);

export function usePaneStatus(busy: boolean, reason?: string) {
  const pane = useContext(PaneContext);
  useLayoutEffect(() => {
    if (!pane) return;
    pane.states.set(pane.id, {busy,reason});
    return () => { pane.states.delete(pane.id); };
  }, [pane,busy,reason]);
}

// 只注册一次，回调读取最近一次已提交的工作台状态。
export function useWindowClose(status: () => PaneStatus & {rollback: () => Promise<void>}, notify: (text: string) => void) {
  const snapshot = useRef(status);
  useLayoutEffect(() => {snapshot.current = status;});
  useLayoutEffect(() => {
    if (!desktop) return;
    let closing = false;
    const current = getCurrentWindow();
    const unlisten = current.onCloseRequested(async event => {
      event.preventDefault();
      if (closing || document.querySelector('.confirm-action')) return;
      const modal = [...document.querySelectorAll<HTMLDialogElement>('dialog[open]')].at(-1);
      if (modal) {
        if (modal.dispatchEvent(new Event('cancel', { cancelable:true }))) modal.close();
        return;
      }
      const {busy,reason} = snapshot.current();
      if (busy) { notify('仍有查询、导出、提交、文件操作或设置保存正在进行，请在结束后退出。'); return; }
      closing = true;
      try {
        if (reason && !await confirmAction('退出 DBSpoke', reason + '\n退出会清除本次会话中的编辑和任务提示。', '确认退出')) return;
        const latest = snapshot.current();
        if (latest.busy || latest.reason !== reason) return;
        const root = document.getElementById('root');
        if (root) root.inert = true;
        try { await latest.rollback(); await current.destroy(); }
        finally { if (root) root.inert = false; }
      } catch (error) { notify('窗口关闭失败。' + String(error)); }
      finally { closing = false; }
    });
    void unlisten.catch(error => notify('窗口退出保护未能启用。' + String(error)));
    return () => { void unlisten.then(remove => remove()).catch(() => {}); };
  }, [notify]);
}
