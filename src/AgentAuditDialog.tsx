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
import { SearchInput } from './SearchInput';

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

type Records = 'calls' | 'permissions' | 'keys' | 'approvals';
const titles = { calls: '工具调用', permissions: '权限变更', keys: '密钥操作', approvals: '审批历史' };

// Rust 将三类变更写入同一份脱敏日志。分类只依据操作字段，避免将密钥名当作审批结果。
function category(operation: string): Records {
  if (['拒绝 Agent 写入', '确认 Agent 写入', '设置此 Key 此连接默认允许 Agent 写入'].includes(operation)) return 'approvals';
  return operation.includes('密钥') ? 'keys' : 'permissions';
}

async function auditPage(before: number | undefined, query: AuditFilter, kind: Records, stale: () => boolean) {
  if (!query.changes) return api.agentAudit(before, query);
  const search = query.search || (kind === 'keys' ? '密钥' : kind === 'approvals' ? 'Agent 写入' : '');
  const entries: AgentAuditEntry[] = [];
  // 补足一页并多看一条，首批原始记录可能全属其他类别。
  for (;;) {
    const page = await api.agentAudit(before, { ...query, search });
    if (stale()) return;
    entries.push(...page.entries.filter(entry => category(entry.operation) === kind));
    if (entries.length > 200) return { entries: entries.slice(0, 200), hasMore: true };
    const cursor = page.entries.at(-1)?.id;
    if (!page.hasMore || cursor === undefined || (before !== undefined && cursor >= before)) return { entries, hasMore: false };
    before = cursor;
  }
}

type AuditProps = {
  grants: AgentGrant[];
  profiles: AgentProfile[];
  clients: ClientInfo[];
  connection?: string;
  client?: string;
  recentFailures?: string;
  approvals?: boolean;
};

export function AgentAuditDialog(props: AuditProps & { close: () => void }) {
  return <AgentAudit {...props}/>;
}

export function AgentAudit({ grants, profiles, clients, connection, client, recentFailures, close, approvals }: AuditProps & { close?: () => void }) {
  const [kind, setKind] = useState<Records>(approvals ? 'approvals' : 'calls');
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
  const [filter, setFilter] = useState<AuditFilter>(() => ({ changes: !!approvals, search: '', connection,
    client: recentFailures ?? client, succeeded: recentFailures ? false : undefined, ...timeRange(period, '', '') }));
  const [text, setText] = useState('');
  const request = useRef(0);

  async function load(clear = false, next: number[] = [], query = filter, view = kind) {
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
      const result = close ? await api.agentAudit(next.at(-1), query)
        : await auditPage(next.at(-1), query, view, () => id !== request.current);
      if (id !== request.current || !result) return;
      setPage(result);
      setPages(next);
    } catch (failure) {
      if (id === request.current) setError(close ? String(failure) : clear
        ? '无法核对清空结果，请刷新记录。' : `${titles[view]}读取失败，请刷新重试。`);
    } finally {
      if (clear) setClearing(false);
      if (id === request.current) setBusy(false);
    }
  }

  function apply(patch: Partial<AuditFilter>, view = kind) {
    if (clearing) return;
    const next = { ...filter, search: text.trim(), ...timeRange(period, from, through), ...patch, changes: view !== 'calls' };
    setKind(view);
    setFilter(next);
    setPage({ entries: [], hasMore: false });
    setPages([]);
    if (next.start != null && next.end != null && next.start >= next.end) {
      ++request.current;
      setBusy(false);
      setError('结束日期不能早于开始日期');
      return;
    }
    void load(false, [], next, view);
  }

  useEffect(() => {
    dialog.current?.showModal();
    void load();
    return () => { ++request.current; };
  }, []);

  function dismiss() {
    dialog.current?.close();
    close?.();
  }

  const views: Records[] = close ? ['calls', 'permissions'] : ['calls', 'permissions', 'keys'];
  const content = <>
      <div className="dialog-fields">
        <form
          onSubmit={(e) => {
            e.preventDefault();
            apply({});
          }}
        >
          <fieldset className="audit-filters" aria-label="筛选记录" disabled={clearing}>
            {!approvals && <div className="access-choices" role="group" aria-label="记录类型">
              {views.map(view => (
                <button type="button" key={view} aria-pressed={kind === view}
                  onClick={() => apply({ succeeded: undefined }, view)}>
                  {titles[view]}
                </button>
              ))}
            </div>}
            <div className="audit-search">
              <SearchInput aria-label="搜索记录" value={text} placeholder="密钥、连接或操作" onValueChange={setText}/>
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
        {busy && <p role="status">{clearing ? '正在清空调用记录…' : `正在更新${titles[kind]}…`}</p>}
        {!busy && !error && !entries.length && (
          <p className="access-empty" role="status">{kind === 'calls' ? '暂无 Agent 调用记录' : `暂无匹配的${titles[kind]}`}</p>
        )}
        {!!entries.length && (
          <div key={pages.length} className="history-table" tabIndex={0} role="region" aria-label={titles[kind] + '明细'}>
            <table>
              <thead>
                <tr>
                  {['时间', '密钥', '连接', ...(filter.changes ? [approvals ? '审批决定' : '操作'] : ['工具', '状态', '耗时', '返回行数'])].map(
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
                    <td>
                      <bdi>{clients.find((c) => c.id === entry.grantId)?.name ??
                        grants.find(({ client }) => client === entry.grantId)?.name ??
                        (entry.grantId ? '已撤销' : '全局')}</bdi>
                      {entry.grantId && <small> · {entry.grantId.slice(0, 8)}</small>}
                    </td>
                    <td>
                      <bdi>{profiles.find(({ id }) => id === entry.connection)?.name ??
                        (entry.connection ? '已移除 · ' + entry.connection.slice(0, 8) :
                        entry.operation === 'list_connections' ? '多个连接' : '—')}</bdi>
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
    </>;
  if (!close) return <section className="mc-audit" aria-label={approvals ? '审批历史' : '调用记录'}>{content}</section>;
  return (
    <dialog className="history-dialog audit-dialog" ref={dialog} aria-labelledby="agent-audit-heading"
      onCancel={event => {
        event.preventDefault();
        event.stopPropagation();
        if (!busy) dismiss();
      }}>
      <header className="dialog-header">
        <h2 id="agent-audit-heading">{filter.changes ? '权限变更' : 'Agent 调用记录'}</h2>
        <button type="button" className="icon" onClick={dismiss} disabled={busy} aria-label="关闭" title="关闭">
          <X size={16} />
        </button>
      </header>
      {content}
    </dialog>
  );
}
