import { useEffect, useRef, useState } from 'react';
import { ChevronLeft, ChevronRight, RefreshCw, Search, X } from 'lucide-react';
import { api, type HistoryEntry, type HistoryPage } from './api';
import { confirmAction } from './confirmAction';
import { SearchInput } from './SearchInput';

const statusLabel: Record<HistoryEntry['status'], string> = {
  completed: '完成', failed: '失败', cancelled: '已取消', unknown: '服务器终态未知',
};
const dateFormat = new Intl.DateTimeFormat('zh-CN', { dateStyle: 'short', timeStyle: 'medium' });
const numberFormat = new Intl.NumberFormat('zh-CN');

export function HistoryDialog({ close, revision }: { close: () => void; revision: number }) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [search, setSearch] = useState('');
  const [pages, setPages] = useState<number[]>([]);
  const [page, setPage] = useState<HistoryPage<HistoryEntry>>();
  const entries = page?.entries;
  const [clearing, setClearing] = useState(false);
  const [refresh, setRefresh] = useState(0);
  const [loadError, setLoadError] = useState('');
  const [clearError, setClearError] = useState('');
  const [enabled, setEnabled] = useState<boolean>();
  const [saving, setSaving] = useState(false);
  const [settingsError, setSettingsError] = useState('');
  const [settingsRetry, setSettingsRetry] = useState(0);

  useEffect(() => {
    const node = dialog.current!;
    node.showModal();
    return () => {
      if (node.open) node.close();
    };
  }, []);

  useEffect(() => {
    let active = true;
    setSettingsError('');
    void api.queryHistoryEnabled().then((value) => {
      if (active) setEnabled(value);
    }).catch((error) => {
      if (active) setSettingsError('读取记录设置失败。' + String(error));
    });
    return () => { active = false; };
  }, [settingsRetry]);

  useEffect(() => {
    if (clearing) return;
    let active = true;
    setPage(undefined);
    setLoadError('');
    void api.queryHistory(search, pages.at(-1)).then((items) => {
      if (active) setPage(items);
    }).catch((error) => {
      if (active) setLoadError(String(error));
    });
    return () => { active = false; };
  }, [search, clearing, revision, refresh, pages]);

  async function clear() {
    if (!await confirmAction('清空查询历史', '清空全部本地查询历史？', '确认清空')) return;
    setClearing(true);
    setClearError('');
    try {
      await api.clearQueryHistory();
      setPages([]);
      setPage({entries:[], hasMore:false});
    } catch (error) {
      setClearError(String(error));
    } finally {
      setClearing(false);
    }
  }

  async function updateSettings(next: boolean) {
    setSaving(true);
    setSettingsError('');
    try {
      await api.setQueryHistoryEnabled(next);
      setEnabled(next);
      setRefresh((value) => value + 1);
    } catch (error) {
      setSettingsError('保存记录设置失败。' + String(error));
    } finally {
      setSaving(false);
    }
  }

  return <dialog className="history-dialog query-history" ref={dialog} aria-labelledby="history-heading" onCancel={(event) => {
    event.preventDefault();
    if (!clearing && !saving) close();
  }}>
    <header className="dialog-header">
      <h2 id="history-heading">查询历史</h2>
      <button type="button" className="icon" disabled={clearing || saving} onClick={close} aria-label="关闭" title="关闭"><X size={16} /></button>
    </header>
    <div className="history-tools">
      <label className="filter-box"><Search size={15}/><SearchInput autoFocus aria-label="查询目标" disabled={clearing} placeholder="搜索查询目标" value={search} onValueChange={text => {setSearch(text); setPages([]);}} /></label>
      <label className="check"><input type="checkbox" checked={enabled === true} disabled={enabled === undefined || clearing || saving} onChange={(event) => void updateSettings(event.target.checked)} />保存查询历史</label>
    </div>
    {settingsError && <p className="error" role="alert">{settingsError}
      {enabled === undefined && <button disabled={clearing} onClick={() => setSettingsRetry(n => n+1)}>重试读取</button>}
    </p>}
    <div className="dialog-fields">
      {loadError && <p className="error" role="alert">读取历史失败。{loadError}<button onClick={() => setRefresh(n => n+1)}>重试</button></p>}
      {!loadError && (clearing || !entries) && <p role="status">{clearing ? '正在清空…' : '正在读取历史…'}</p>}
      {!clearing && entries?.length === 0 && <p role="status">{pages.length ? '当前页没有记录' : search.trim() ? '没有匹配记录' : '暂无查询历史'}</p>}
      {!clearing && !!entries?.length && <div className="history-table" tabIndex={0} aria-label="查询历史记录">
        <table>
          <thead><tr>{['查询目标', '完成时间', '状态', '耗时', '返回行数'].map((label) => <th key={label} scope="col">{label}</th>)}</tr></thead>
          <tbody>{entries.map((entry) => <tr className="data-row" key={entry.id}>
            <td title={entry.target}>{entry.target}</td>
            <td>{dateFormat.format(entry.finishedAt * 1000)}</td>
            <td data-status={entry.status}>{statusLabel[entry.status]}</td>
            <td>{numberFormat.format(entry.elapsedMs)} ms</td>
            <td>{numberFormat.format(entry.returnedRows)}</td>
          </tr>)}</tbody>
        </table>
      </div>}
    </div>
    {clearError && <p className="error" role="alert">清空历史失败。{clearError}</p>}
    <footer className="dialog-footer">
      <button type="button" className="danger" disabled={clearing || saving || (!search.trim() && entries?.length === 0)} onClick={() => void clear()}>清空全部历史</button>
      <div className="spacer" />
      <button type="button" disabled={clearing || !pages.length} onClick={() => setPages(pages.slice(0,-1))}><ChevronLeft size={15}/>上一页</button>
      <span role="status">第 {pages.length+1} 页{entries?.length ? ' · ' + entries.length + ' 条' : ''}</span>
      <button type="button" disabled={clearing || !page?.hasMore} onClick={() => entries?.length && setPages([...pages,entries.at(-1)!.id])}>下一页<ChevronRight size={15}/></button>
      <button type="button" disabled={clearing} onClick={() => {setPages([]); setRefresh((value) => value + 1);}}><RefreshCw size={14}/>刷新</button>
    </footer>
  </dialog>;
}
