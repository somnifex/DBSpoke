import { useCallback, useRef, useState, type Dispatch, type SetStateAction } from 'react';
import { api } from './api';
import type { Tab } from './main';

type Request = { queryId: string; registered: boolean; requested: boolean };
type Target = { tabId: string; id: string; revision: string; schema: string | null };

// 慢查询和取消回调只持有执行参数及状态更新函数，不能捕获发起时的标签列表和旧结果。
export function useQueryTasks(setTabs: Dispatch<SetStateAction<Tab[]>>) {
  const running = useRef(new Map<string, Request>());
  const [catalogRevisions, setCatalogRevisions] = useState<Record<string, number>>({});
  const [historyRevision, setHistoryRevision] = useState(0);
  const refreshHistory = useCallback(() => setHistoryRevision(value => value + 1), []);

  function refreshCatalog(id: string) {
    setCatalogRevisions(revisions => ({ ...revisions, [id]: (revisions[id] ?? 0) + 1 }));
  }

  function patchTab(id: string, change: Partial<Tab>) {
    setTabs(items => items.map(item => item.id === id ? { ...item, ...change } : item));
  }

  async function sendCancellation(tabId: string, request: Request) {
    try {
      await api.cancel(request.queryId);
    } catch (error) {
      if (running.current.get(tabId) !== request) return;
      request.requested = false;
      patchTab(tabId, { cancelError: '取消请求失败：' + String(error), stopping: false });
    }
  }

  function cancel(tabId: string, pending?: string) {
    const request = running.current.get(tabId);
    if (!request || request.queryId !== pending || request.requested) return;
    request.requested = true;
    patchTab(tabId, { stopping: true, cancelError: undefined });
    if (request.registered) void sendCancellation(tabId, request);
  }

  async function execute({ tabId, id, revision, schema }: Target, sql: string, cursor?: number) {
    if (running.current.has(tabId)) return;
    const pending = crypto.randomUUID();
    const request = { queryId: pending, registered: false, requested: false };
    running.current.set(tabId, request);
    patchTab(tabId, {
      pending, started: Date.now(), runId: pending, resultSession: { grids: {} }, exportStatus: undefined,
      stopping: false, cancelError: undefined, executing: false, error: undefined, output: undefined,
      preview: undefined, historyFailed: false,
    });
    try {
      const { result, history, inTransaction, transactionAborted } = await api.run(id, tabId, pending, { sql, revision, cursor }, schema, event => {
        if (running.current.get(tabId) !== request) return;
        if (event.kind === 'registered') {
          request.registered = true;
          if (request.requested) void sendCancellation(tabId, request);
          return;
        }
        setTabs(items => items.map(current => {
          if (current.id !== tabId || current.pending !== pending || current.output || current.error) return current;
          if (event.kind === 'executing') return { ...current, executing: true };
          const rows = current.preview?.[event.index]?.rows ?? [];
          return { ...current, preview: { ...current.preview, [event.index]: {
            columns: event.columns, rows: rows.concat(event.rows), affected: null, truncated: false,
          } } };
        }));
      });
      patchTab(tabId, {
        inTransaction, transactionAborted, historyFailed: history === 'failed',
        ...('Ok' in result ? { output: result.Ok } : { error: result.Err }),
      });
      if ('Ok' in result && !inTransaction) refreshCatalog(id);
      if (history === 'saved') refreshHistory();
    } catch (error) {
      patchTab(tabId, { error: String(error) });
    } finally {
      running.current.delete(tabId);
      patchTab(tabId, { pending: undefined, stopping: false, preview: undefined });
    }
  }

  return { execute, cancel, patchTab, refreshCatalog, catalogRevisions, refreshHistory, historyRevision };
}
