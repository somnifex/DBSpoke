import { useEffect, useRef, useState } from 'react';
import { ChevronLeft, ChevronRight, RefreshCw, Search, X } from 'lucide-react';
import {
  api,
  type AgentAuditEntry,
  type AgentGrant,
  type AgentProfile,
  type HistoryPage,
  type AuditFilter,
  type ClientInfo,
} from './api';
import { confirmAction } from './confirmAction';

const dateFormat = new Intl.DateTimeFormat('zh-CN', { dateStyle: 'short', timeStyle: 'medium' });

function timeRange(period: string, from: string, through: string) {
  const now = Math.floor(Date.now() / 1000);
  if (period === 'custom') {
    const start = from ? Date.parse(from + 'T00:00:00') / 1000 : undefined;
    const last = through ? new Date(through + 'T00:00:00') : undefined;
    // 本地日可能跨夏令时边界，按日历取次日零点。
    const end = last ? last.setDate(last.getDate() + 1) / 1000 : undefined;
    return { start, end };
  }
  return { start: period ? now - Number(period) : undefined, end: undefined };
}

export function AgentAuditDialog({
  grants,
  profiles,
  clients,
  connection,
  recentFailures,
  close,
}: {
  grants: AgentGrant[];
  profiles: AgentProfile[];
  clients: ClientInfo[];
  connection?: string;
  recentFailures?: string;
  close: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [page, setPage] = useState<HistoryPage<AgentAuditEntry>>({ entries: [], hasMore: false });
  const { entries, hasMore } = page;
  const [busy, setBusy] = useState(true);
  const [clearing, setClearing] = useState(false);
  const [pages, setPages] = useState<number[]>([]);
  const [error, setError] = useState('');
  const [period, setPeriod] = useState(recentFailures ? '600' : '');
  const [from, setFrom] = useState('');
  const [through, setThrough] = useState('');
  const [filter, setFilter] = useState<AuditFilter>(() => ({ changes: false, search: '', connection,
    client: recentFailures, succeeded: recentFailures ? false : undefined, ...timeRange(period, '', '') }));
  const [text, setText] = useState('');
  const request = useRef(0);

  async function load(clear = false, next: number[] = [], query = filter) {
    const id = ++request.current;
    setBusy(true);
    setError('');
    try {
      if (clear) {
        setClearing(true);
        await api.clearAgentAudit();
        if (id !== request.current) return;
        setPage({ entries: [], hasMore: false });
        setPages([]);
      }
      const result = await api.agentAudit(next.at(-1), query);
      if (id !== request.current) return;
      setPage(result);
      setPages(next);
    } catch (failure) {
      if (id === request.current) setError(String(failure));
    } finally {
      if (clear) setClearing(false);
      if (id === request.current) setBusy(false);
    }
  }

  function apply(patch: Partial<AuditFilter>) {
    if (clearing) return;
    const next = { ...filter, search: text.trim(), ...timeRange(period, from, through), ...patch };
    setFilter(next);
    setPage({ entries: [], hasMore: false });
    setPages([]);
    if (next.start != null && next.end != null && next.start >= next.end) {
      ++request.current;
      setBusy(false);
      setError('结束日期不能早于开始日期');
      return;
    }
    void load(false, [], next);
  }

  useEffect(() => {
    dialog.current?.showModal();
    void load();
    return () => { ++request.current; };
  }, []);

  function dismiss() {
    dialog.current?.close();
    close();
  }

  return (
    <dialog
      className="history-dialog audit-dialog"
      ref={dialog}
      aria-labelledby="agent-audit-heading"
      onCancel={(event) => {
        event.preventDefault();
        event.stopPropagation();
        if (!busy) dismiss();
      }}
    >
      <header className="dialog-header">
        <h2 id="agent-audit-heading">{filter.changes ? '权限变更' : 'Agent 调用记录'}</h2>
        <button type="button" className="icon" onClick={dismiss} disabled={busy} aria-label="关闭" title="关闭">
          <X size={16} />
        </button>
      </header>
      <div className="dialog-fields">
        <form
          onSubmit={(e) => {
            e.preventDefault();
            apply({});
          }}
        >
          <fieldset className="audit-filters" aria-label="筛选记录" disabled={clearing}>
            <div className="access-choices" role="group" aria-label="记录类型">
              {[false, true].map((changes) => (
                <button
                  type="button"
                  key={String(changes)}
                  aria-pressed={filter.changes === changes}
                  onClick={() => apply({ changes, succeeded: undefined })}
                >
                  {changes ? '权限变更' : '工具调用'}
                </button>
              ))}
            </div>
            <div className="audit-search">
              <input
                aria-label="搜索记录"
                type="search"
                value={text}
                placeholder="密钥、连接或操作"
                onChange={(e) => setText(e.target.value)}
              />
              <button type="submit" className="bordered"><Search size={15} />搜索</button>
            </div>
            <select
              aria-label="按密钥筛选"
              value={filter.client ?? ''}
              onChange={(e) => apply({ client: e.target.value || undefined })}
            >
              <option value="">全部密钥</option>
              {clients.map((c) => (
                <option key={c.id} value={c.id}>
                  {c.name} · {c.id.slice(0, 8)}
                </option>
              ))}
            </select>
            <select
              aria-label="按连接筛选"
              value={filter.connection ?? ''}
              onChange={(e) => apply({ connection: e.target.value || undefined })}
            >
              <option value="">全部连接</option>
              {profiles.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                </option>
              ))}
            </select>
            {!filter.changes && (
              <select
                aria-label="按状态筛选"
                value={filter.succeeded == null ? '' : String(filter.succeeded)}
                onChange={(e) => apply({ succeeded: e.target.value === '' ? undefined : e.target.value === 'true' })}
              >
                <option value="">全部状态</option>
                <option value="true">成功</option>
                <option value="false">失败</option>
              </select>
            )}
            <select aria-label="按时间筛选" value={period} onChange={(event) => {
              const value = event.target.value;
              setPeriod(value);
              apply(timeRange(value, from, through));
            }}>
              <option value="">全部时间</option>
              <option value="600">近 10 分钟</option>
              <option value="86400">近 24 小时</option>
              <option value="604800">近 7 天</option>
              <option value="custom">自定义日期</option>
            </select>
            {period === 'custom' && <div className="audit-dates">
              <label>开始日期<input type="date" value={from} onChange={(e) => {
                setFrom(e.target.value);
                apply(timeRange(period, e.target.value, through));
              }}/></label>
              <label>结束日期（含）<input type="date" value={through} onChange={(e) => {
                setThrough(e.target.value);
                apply(timeRange(period, from, e.target.value));
              }}/></label>
            </div>}
            <button type="button" onClick={() => {
              setFrom(''); setThrough(''); setPeriod(''); setText('');
              apply({ search: '', connection: undefined, client: undefined, succeeded: undefined, start: undefined, end: undefined });
            }}>清除筛选</button>
          </fieldset>
        </form>
        {error && (
          <p className="error" role="alert">
            {error}
          </p>
        )}
        {busy && <p role="status">{clearing ? '正在清空调用记录…' : filter.changes ? '正在更新权限变更…' : '正在更新调用记录…'}</p>}
        {!busy && !error && !entries.length && (
          <p className="access-empty" role="status">{filter.changes ? '暂无匹配的权限变更' : '暂无 Agent 调用记录'}</p>
        )}
        {!!entries.length && (
          <div key={pages.length} className="history-table" tabIndex={0} role="region" aria-label={filter.changes ? '权限变更明细' : 'Agent 调用明细'}>
            <table>
              <thead>
                <tr>
                  {['时间', '密钥', '连接', ...(filter.changes ? ['变更'] : ['工具', '状态', '耗时', '返回行数'])].map(
                    (label) => (
                      <th key={label} scope="col">
                        {label}
                      </th>
                    )
                  )}
                </tr>
              </thead>
              <tbody>
                {entries.map((entry) => (
                  <tr className="data-row" key={entry.id}>
                    <td>{dateFormat.format(entry.createdAt * 1000)}</td>
                    <td title={entry.grantId}>
                      {clients.find((c) => c.id === entry.grantId)?.name ??
                        grants.find(({ client }) => client === entry.grantId)?.name ??
                        (entry.grantId ? '已撤销 · ' + entry.grantId.slice(0, 8) : '全局')}
                    </td>
                    <td title={entry.connection ?? undefined}>
                      {profiles.find(({ id }) => id === entry.connection)?.name ??
                        entry.connection ??
                        (entry.operation === 'list_connections' ? '多个连接' : '—')}
                    </td>
                    <td>{entry.operation}</td>
                    {!filter.changes && (
                      <>
                        <td className={entry.succeeded ? '' : 'error'}>{entry.succeeded ? '完成' : '失败'}</td>
                        <td>{entry.elapsedMs === null ? '—' : entry.elapsedMs + ' ms'}</td>
                        <td>{entry.returnedRows ?? '—'}</td>
                      </>
                    )}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>
      <footer className="dialog-footer">
        {!filter.changes && (
          <button
            className="danger"
            type="button"
            disabled={busy || !entries.length}
            onClick={async () => {
              if (await confirmAction('清空调用记录', '清空全部本地 Agent 调用记录？', '确认清空')) await load(true);
            }}
          >
            清空调用记录
          </button>
        )}
        <div className="spacer" />
        <button type="button" disabled={busy || !pages.length} onClick={() => void load(false, pages.slice(0, -1))}>
          <ChevronLeft size={15} />上一页
        </button>
        <span>第 {pages.length + 1} 页</span>
        <button type="button" disabled={busy || !hasMore} onClick={() => void load(false, [...pages, entries.at(-1)!.id])}>
          下一页<ChevronRight size={15} />
        </button>
        <button type="button" disabled={busy} onClick={() => apply({})}>
          <RefreshCw size={15} />刷新
        </button>
      </footer>
    </dialog>
  );
}
