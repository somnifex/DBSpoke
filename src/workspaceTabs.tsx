import { createContext, useContext, useLayoutEffect, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { desktop, windowsDesktop } from './api';
import type { usePreferences } from './preferences';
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

type Choice = 'exit' | 'tray';
type DesktopPage = 'settings' | 'http' | 'approvals';
type Workspace = PaneStatus & {
  transaction: boolean;
  rollback: () => Promise<void>;
  navigate: (page: DesktopPage) => void;
};

function askClose(): Promise<{choice: Choice; remember: boolean} | undefined> {
  const dialog = document.createElement('dialog');
  dialog.className = 'confirm-action';
  dialog.setAttribute('aria-labelledby', 'close-title');
  dialog.setAttribute('aria-describedby', 'close-detail');
  dialog.innerHTML = `<header class="dialog-header"><h2 id="close-title">关闭 DBSpoke</h2></header>
    <p id="close-detail">转到后台将保留会话和已开启的本机 MCP 服务。单击系统托盘图标可恢复窗口，右键可退出。</p>
    <footer class="dialog-footer"><label class="check"><input type="checkbox">记住我的选择</label>
      <button autofocus>取消</button><button class="bordered" value="tray">转到后台</button>
      <button class="danger bordered" value="exit">退出应用</button></footer>`;
  document.body.append(dialog);
  return new Promise(resolve => {
    for (const button of dialog.querySelectorAll('button')) button.onclick = () => dialog.close(button.value);
    dialog.onclose = () => {
      const choice = dialog.returnValue;
      const remember = dialog.querySelector('input')!.checked;
      dialog.remove();
      resolve(choice === 'tray' || choice === 'exit' ? {choice, remember} : undefined);
    };
    dialog.showModal();
  });
}

// 窗口关闭和托盘退出共用同一份已提交状态；隐藏绝不进入回滚路径。
export function useWindowClose(status: () => Workspace, notify: (text: string) => void, prefs: ReturnType<typeof usePreferences>) {
  const snapshot = useRef({status,prefs});
  useLayoutEffect(() => {snapshot.current = {status,prefs};});
  useLayoutEffect(() => {
    if (!windowsDesktop || !prefs.ready) return;
    void invoke('configure_tray', {always:prefs.value.alwaysShowTrayIcon}).catch(error => notify(String(error)));
  }, [notify, prefs.ready, prefs.value.alwaysShowTrayIcon]);
  useLayoutEffect(() => {
    if (!desktop) return;
    let closing = false;
    let reminded = false;
    const current = getCurrentWindow();
    async function request(source: 'close' | 'exit' | 'minimize') {
      const {value, ready, rememberClose} = snapshot.current.prefs;
      const minimize = source === 'minimize';
      if (closing || document.querySelector('.confirm-action')) return;
      if (minimize && (!value.minimizeToTray || !ready)) return;
      const modal = [...document.querySelectorAll<HTMLDialogElement>('dialog[open]')].at(-1);
      if (modal && !minimize) {
        // 托盘命令不能代替用户拒绝审批、放弃草稿或关闭确认框。
        if (source === 'close' && modal.dispatchEvent(new Event('cancel', { cancelable:true }))) modal.close();
        return;
      }
      closing = true;
      try {
        if (minimize && !await current.isMinimized()) return;
        const behavior = minimize ? 'tray' : source === 'exit' || !windowsDesktop || !ready ? 'exit' : value.closeBehavior;
        const answer = behavior === 'ask' ? await askClose() : {choice:behavior, remember:false};
        if (!answer) return;
        if (answer.remember) {
          if (!await rememberClose(answer.choice)) {notify('未能记住关闭方式，请检查设置后重试。');return;}
          // 等偏好保存状态完成渲染，仍以最新工作台状态判断是否可退出。
          await new Promise(requestAnimationFrame);
        }
        const {busy,reason,transaction} = snapshot.current.status();
        if (answer.choice === 'tray') {
          const remind = !reminded && value.backgroundReminder && behavior !== 'ask';
          if (transaction || remind) {
            if (minimize) await invoke('restore_window');
            const message = [transaction && '当前有未提交的事务，后台运行可能持续占用数据库连接和锁。',
              '后台会保留当前会话。单击系统托盘图标可恢复窗口，右键选择「退出 DBSpoke」可完全退出。'].filter(Boolean).join('\n');
            if (!await confirmAction('转到系统托盘', message, '转到后台')) return;
          }
          if (!transaction && snapshot.current.status().transaction) return;
          await invoke('background_window', {minimized:minimize && !transaction && !remind});
          reminded = true;
          return;
        }
        if (busy) { notify('仍有查询、导出、提交、文件操作或设置保存正在进行，请在结束后退出。'); return; }
        if (reason && !await confirmAction('退出 DBSpoke', reason + '\n退出会清除本次会话中的编辑和任务提示。', '确认退出')) return;
        const latest = snapshot.current.status();
        if (latest.busy || latest.reason !== reason || document.querySelector('dialog[open]')) return;
        const root = document.getElementById('root');
        if (root) root.inert = true;
        try { await latest.rollback(); await current.destroy(); }
        finally { if (root) root.inert = false; }
      } catch (error) { notify('窗口操作失败。' + String(error)); }
      finally { closing = false; }
    }
    const listeners = [current.onCloseRequested(event => {
      event.preventDefault();
      return request('close');
    })];
    if (windowsDesktop) listeners.push(current.listen<string>('desktop-action', ({payload}) => {
      if (payload === 'exit' || payload === 'minimize') void request(payload);
      else if (!closing && !document.querySelector('dialog[open]') && ['settings','http','approvals'].includes(payload)) {
        snapshot.current.status().navigate(payload as DesktopPage);
      }
    }));
    listeners.forEach(listener => void listener.catch(error => notify('窗口事件未能启用。' + String(error))));
    return () => { for (const listener of listeners) void listener.then(remove => remove()).catch(() => {}); };
  }, [notify]);
}
