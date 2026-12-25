import { invoke } from '@tauri-apps/api/core';
import { CircleAlert, CircleCheck, CircleDashed, Plug, RefreshCw } from 'lucide-react';
import { useEffect, useRef, useState } from 'react';
import { errorMessage } from './errorMessage';

type Status = 'connecting' | 'connected' | 'disconnected' | 'unknown' | 'unverified';
const description: Record<Status, string> = {
  connecting: '正在连接…',
  connected: '本窗口已连接',
  disconnected: '本窗口未连接',
  unknown: '本窗口连接状态未知，请重新连接',
  unverified: '连接检查成功',
};

// 只读取 Rust 会话状态。切换标签、关闭侧栏、托盘隐藏或前端计时器暂停均不续租或断开。
// 轮询生命周期可能长于查询标签，直接接收目录更新函数，避免持有工作台渲染时的结果集。
export function DesktopConnection({ id, revision, refresh }: { id: string; revision: string; refresh: (id: string) => void }) {
  const [status, setStatus] = useState<Status>();
  const [error, setError] = useState('');
  const [closing, setClosing] = useState(false);
  const action = useRef(0);
  const pending = useRef(false);
  useEffect(() => {
    let reading = false;
    let disposed = false;
    async function check() {
      if (reading || pending.current) return;
      reading = true;
      const sequence = action.current;
      try {
        const value = await invoke<Status>('desktop_status', { id, revision });
        if (!disposed && sequence === action.current) setStatus(value ?? 'unknown');
      } catch {
        if (!disposed && sequence === action.current) setStatus('unknown');
      } finally { reading = false; }
    }
    void check();
    const timer = window.setInterval(check, 3000);
    window.addEventListener('focus', check);
    return () => {
      disposed = true;
      action.current++;
      window.clearInterval(timer);
      window.removeEventListener('focus', check);
    };
  }, [id, revision]);

  async function change(disconnect: boolean) {
    if (closing || (!disconnect && (pending.current || status === 'connecting'))) return;
    const sequence = ++action.current;
    pending.current = true;
    setError('');
    if (disconnect) setClosing(true); else setStatus('connecting');
    try {
      if (disconnect) {
        await invoke('desktop_disconnect', { id });
        if (sequence === action.current) setStatus('disconnected');
      } else {
        const result = await invoke<Status>('desktop_connect', { id, revision });
        if (sequence === action.current) {
          setStatus(result ?? 'unknown');
          if (result === 'connected' || result === 'unverified') refresh(id);
        }
      }
    } catch (failure) {
      if (sequence === action.current) {
        setStatus('unknown');
        setError(errorMessage(failure));
      }
    } finally {
      if (sequence === action.current) {
        pending.current = false;
        setClosing(false);
      }
    }
  }

  const initial = status === 'disconnected';
  const StateIcon = error || status === 'unknown' ? CircleAlert : status === 'connected' || status === 'unverified' ? CircleCheck : CircleDashed;
  const Icon = initial ? Plug : RefreshCw;
  return <div className="connection-tools">
    <button type="button" disabled={!status || status === 'connecting' || closing}
      title="连接并刷新当前数据源" onClick={() => void change(false)}>
      <Icon size={14} aria-hidden="true"/>{initial ? '连接' : '重新连接'}
    </button>
    <button type="button" disabled={!status || initial || status === 'unverified' || closing}
      title="只断开本窗口的桌面会话，不关闭查询标签、事务或其他窗口" onClick={() => void change(true)}>
      {status === 'connecting' ? '取消' : '断开'}
    </button>
    <p role="status" data-state={closing || error ? undefined : status} className={error ? 'error' : undefined}>
      <StateIcon size={13} aria-hidden="true"/>{closing ? '正在断开…' : error || (status ? description[status] : '正在核实本窗口连接…')}
    </p>
  </div>;
}
