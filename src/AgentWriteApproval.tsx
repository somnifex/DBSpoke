import { useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from 'react';
import { ShieldAlert } from 'lucide-react';
import { isProduction } from './AgentPolicy';
import { api, type Preferences, type AgentWriteDecision, type AgentWriteField, type PendingAgentWrite } from './api';
import './agent.css';

function Fields({ fields }: { fields: AgentWriteField[] }) {
  return fields.map(({ field, value }) => <div key={field}>
    <bdi>{JSON.stringify(field)}</bdi> = <bdi>{value.type === 'null' ? 'NULL' : value.type === 'text' ? JSON.stringify(value.value) : value.value}</bdi>
  </div>);
}

// 工作台和审批页共用一次轮询，工作台只在数量变化时更新角标。
type QueueSnapshot = { queue: PendingAgentWrite[]; unavailable: boolean; loading: boolean };
const initial: QueueSnapshot = { queue: [], unavailable: false, loading: true };
let snapshot = initial;
let version = 0;
let timer: number;
let reading = false;
const listeners = new Set<() => void>();

function publish(queue: PendingAgentWrite[], unavailable: boolean) {
  if (!queue.length && !snapshot.queue.length && !snapshot.loading && unavailable === snapshot.unavailable) return;
  snapshot = { queue, unavailable, loading: false };
  listeners.forEach(listener => listener());
}

async function refresh() {
  if (reading) return;
  reading = true;
  const current = ++version;
  const pending = await api.pendingAgentWrites().catch(() => null);
  if (current !== version) return;
  reading = false;
  const now = Date.now();
  publish((pending ?? snapshot.queue).filter(item => item.expiresAt * 1000 > now), pending === null);
}

function resolved(id: string) {
  // 决定或过期后立即重读，先前在途的快照不能复活旧请求。
  ++version;
  reading = false;
  publish(snapshot.queue.filter(item => item.request.requestId !== id), snapshot.unavailable);
  void refresh();
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  if (listeners.size === 1) {
    void refresh();
    timer = window.setInterval(refresh, 1200);
    window.addEventListener('focus', refresh);
  }
  return () => {
    listeners.delete(listener);
    if (listeners.size) return;
    window.clearInterval(timer);
    window.removeEventListener('focus', refresh);
    ++version;
    reading = false;
    snapshot = initial;
  };
}

export function useAgentWriteQueue() {
  return useSyncExternalStore(subscribe, () => snapshot);
}

export function approvalKey(item: PendingAgentWrite) {
  return JSON.stringify([item.request.requestId, item.target, item.generation, item.policyRevision]);
}

export function AgentWriteQueue({ labels, onCount, managed = false }: {
  labels?: Preferences['labels']; onCount?: (count: number) => void; managed?: boolean;
}) {
  const { queue, unavailable } = useAgentWriteQueue();
  useEffect(() => { onCount?.(queue.length); }, [onCount, queue.length]);
  if (managed || !queue.length) return null;
  return <AgentWriteApproval key={approvalKey(queue[0])} current={queue[0]} labels={labels} count={queue.length} unavailable={unavailable}/>;
}

export function AgentWriteApproval({ current, labels, count, unavailable }: {
  current: PendingAgentWrite; labels?: Preferences['labels']; count: number; unavailable: boolean;
}) {
  const { request, generation, target, policyRevision, expiresAt } = current;
  const environment = labels ? labels[request.connection]?.environment.trim() || '未设置' : '暂时无法读取';
  const dialog = useRef<HTMLDialogElement>(null);
  const safeChoice = useRef<HTMLButtonElement>(null);
  const submitting = useRef(false);
  const [timed, setTimed] = useState('15');
  const [busy, setBusy] = useState(false);
  const [confirmDefault, setConfirmDefault] = useState(false);
  const [error, setError] = useState('');
  const validMinutes = /^\d+$/.test(timed) && Number(timed) >= 1 && Number(timed) <= 1440;
  useLayoutEffect(() => {
    const element = dialog.current!;
    element.showModal();
    return () => element.close();
  }, []);
  useLayoutEffect(() => {
    if (unavailable) setConfirmDefault(false);
    if (!busy) safeChoice.current?.focus();
  }, [confirmDefault, busy, unavailable]);
  useLayoutEffect(() => {
    const timer = window.setTimeout(() => resolved(request.requestId), Math.max(0, expiresAt * 1000 - Date.now()));
    return () => window.clearTimeout(timer);
  }, [expiresAt, request.requestId, resolved]);

  async function decide(decision: AgentWriteDecision) {
    if (submitting.current || !dialog.current?.open) return;
    if (unavailable && decision.kind !== 'deny') return;
    if (Date.now() >= expiresAt * 1000) return resolved(request.requestId);
    submitting.current = true;
    setBusy(true);
    setError('');
    try {
      await api.decideAgentWrite(request.requestId, target, generation, policyRevision, decision);
      if (dialog.current?.open) resolved(request.requestId);
    } catch (reason) {
      if (!dialog.current?.open) return;
      submitting.current = false;
      setError(String(reason));
      setConfirmDefault(false);
      setBusy(false);
    }
  }
  function cancel() {
    if (busy) return;
    if (confirmDefault) setConfirmDefault(false);
    else void decide({ kind: 'deny' });
  }
  const action = { insert: '新增', update: '更新', delete: '删除' }[request.action];
  const production = isProduction(environment);
  return <dialog ref={dialog} id="agent-write-approval" className="agent-write-approval" aria-labelledby="agent-write-title"
    aria-describedby="approval-environment approval-impact" onCancel={event => { event.preventDefault(); cancel(); }}>
    <header className="dialog-header">
      <div><h2 id="agent-write-title"><ShieldAlert size={18} />Agent 请求{action}一行记录</h2>
        <span>队列 {count} 项 · 有效至 {new Date(expiresAt * 1000).toLocaleString()}</span></div>
      <button type="button" disabled={busy} onClick={cancel}>{confirmDefault ? '返回' : '拒绝并关闭'}</button>
    </header>
    <section className="approval-detail" aria-label="写入详情" tabIndex={0}>
      <dl>
        <dt>连接</dt><dd><bdi>{current.connectionName}</bdi></dd>
        <dt>环境</dt><dd id="approval-environment" data-production={production}>
          {production && !environment.includes('生产') && '生产环境 · '}<bdi>{environment}</bdi>
        </dd>
        <dt>客户端</dt><dd>{current.sessionAvailable ? '本机 stdio' : '本机 HTTP'} · 无法核实应用名称</dd>
        <dt>密钥</dt><dd><bdi>{current.keyName}</bdi></dd>
        <dt>执行方式</dt><dd id="approval-impact">批准后，客户端需重新提交原请求。写入成功后无法在工作台撤销。</dd>
        <dt className="approval-section">SQLite 文件</dt><dd className="approval-section"><bdi>{current.targetLabel}</bdi></dd>
        <dt>数据表</dt><dd><bdi>{request.object}</bdi></dd>
        {request.key.length > 0 && <><dt>主键</dt><dd><Fields fields={request.key}/></dd></>}
        {request.expected.length > 0 && <><dt>原值条件</dt><dd><Fields fields={request.expected}/></dd></>}
        {request.values.length > 0 && <><dt>新值</dt><dd><Fields fields={request.values}/></dd></>}
        <dt className="approval-section">请求编号</dt><dd className="approval-section"><code>{request.requestId}</code></dd>
        <dt>版本</dt><dd>授权策略 {policyRevision} · 密钥授权 {generation}</dd>
      </dl>
    </section>
    <footer className="dialog-footer approval-actions">
      {unavailable && <p role="alert" className="error">暂时无法核对请求，正在重新连接。恢复前只能拒绝。</p>}
      {error && <p role="alert" className="error">{error}</p>}
      {/* Orca 会缓存对话框说明。动态范围由当前获焦的安全选项播报。 */}
      <p id="approval-scope" className={confirmDefault ? 'mcp-risk' : undefined} aria-live="polite" aria-atomic="true">{confirmDefault
        ? '此密钥在本连接已授权的所有 SQLite 写入都将免确认，仍受全局禁写限制。可在连接的 MCP 权限中恢复每次确认。'
        : (current.sessionAvailable ? '限时和会话授权' : '限时授权') + '仅适用于此密钥、连接、表、动作和字段，期间可写入不同行。' + (current.sessionAvailable ? '会话授权最长 24 小时。' : '')}</p>
      {confirmDefault ? <div key="confirm">
        <button ref={safeChoice} aria-describedby="approval-scope" type="button" disabled={busy} onClick={cancel}>取消</button>
        <button type="button" className="danger" disabled={busy} onClick={() => void decide({ kind: 'default' })}>确认默认允许</button>
      </div> : <div key="choices">
        <button ref={safeChoice} aria-describedby="approval-scope" className="primary" type="button" disabled={busy} onClick={cancel}>拒绝</button>
        <button type="button" disabled={busy || unavailable} onClick={() => void decide({ kind: 'once' })}>仅允许本次</button>
        <div className="approval-duration">
          <label><input type="number" aria-label="授权分钟数，1 至 1440" min="1" max="1440" disabled={busy} value={timed}
            aria-invalid={!validMinutes} aria-describedby={!validMinutes ? 'minutes-error' : undefined} onChange={event => setTimed(event.target.value)} /> 分钟</label>
          <button type="button" disabled={busy || unavailable || !validMinutes} onClick={() => void decide({ kind: 'timed', seconds: Number(timed) * 60 })}>限时允许</button>
        </div>
        {current.sessionAvailable && <button type="button" disabled={busy || unavailable} onClick={() => void decide({ kind: 'session' })}>允许到本次会话结束</button>}
        <button type="button" disabled={busy || unavailable} onClick={() => setConfirmDefault(true)}>此连接默认允许…</button>
      </div>}
      {!confirmDefault && !validMinutes && <p id="minutes-error" className="error">请输入 1 到 1440 之间的整数分钟数。</p>}
    </footer>
  </dialog>;
}
