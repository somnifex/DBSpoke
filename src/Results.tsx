import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { CircleAlert, CircleCheck, CircleStop, Clock3, Hourglass, ChevronDown, ChevronUp, Download, Maximize2, Minimize2 } from 'lucide-react';
import { api, type ResultSet } from './api';
import type { Tab } from './main';
import { ResultGrid, type GridSession } from './ResultGrid';

export interface ResultSession {
  selected?: number;
  top?: number;
  grids: Record<number, GridSession>;
}

export interface ExportStatus { index: number; busy?: boolean; text?: string; failed?: boolean }

export const RESULTS_MIN = 25;
export const RESULTS_MAX = 70;
export const RESULTS_STEP = 5;

function resultLabel(position: number, output: Tab['output'], stopped: string) {
  const number = position + 1;
  if (output?.stoppedAtStatement === number) {
    const reason = output.outcomeUnknown ? '写入结果未知' : output.cancelled ? stopped : '执行失败';
    return `第 ${number} 条 · ${reason}`;
  }
  if (output?.completedStatements != null && number <= output.completedStatements) return `第 ${number} 条 · 已完成`;
  return number;
}

// 切回仍在接收的标签时，滚动位置的清理函数不应引用当时的结果预览。
function useResultsScroll(session: ResultSession) {
  const section = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    const element = section.current!;
    element.scrollTop = session.top ?? 0;
    return () => { session.top = element.scrollTop; };
  }, [session]);
  return section;
}

export function Results({ tab, supportsSavepoints, stopReading, size, resize, setExportStatus, toggleMaximized }: {
  toggleMaximized?: () => void;
  stopReading?: boolean;
  tab: Tab;
  supportsSavepoints: boolean;
  size: number;
  resize: (size: number) => void;
  setExportStatus: (status: ExportStatus | undefined) => void;
}) {
  const [session] = useState<ResultSession>(() => tab.resultSession ?? {grids:{}});
  const [selectedIndex, setIndex] = useState(session.selected);
  const section = useResultsScroll(session);
  const requestExport = useRef<() => void>(null);
  const exportStatus = tab.exportStatus;
  const exportDisabled = !!(tab.pending || tab.closing || exportStatus?.busy);
  const output = tab.output;
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    if (!tab.pending) return;
    const timer = setInterval(() => setNow(Date.now()), 500);
    return () => clearInterval(timer);
  }, [tab.pending]);
  const stopped = stopReading ? '已停止等待' : '已取消';
  const sets = output?.results ?? tab.preview ?? {};
  const indexes = Object.keys(sets).map(Number);
  const stoppedIndex = output?.stoppedAtStatement == null ? undefined : output.stoppedAtStatement - 1;
  if (stoppedIndex !== undefined && !sets[stoppedIndex]) indexes.push(stoppedIndex);
  const index = selectedIndex !== undefined && indexes.includes(selectedIndex) ? selectedIndex : indexes[0] ?? 0;
  const result = sets[index];
  async function exportCsv(data: Pick<ResultSet,'columns'|'rows'>, label: string) {
    if (exportDisabled) return;
    setExportStatus({index, busy:true});
    try {
      const saved = await api.exportCsv(data);
      setExportStatus(saved ? {index, text:'已导出' + label} : undefined);
    } catch (error) {
      setExportStatus({index, text:'导出失败：' + String(error), failed:true});
    }
  }
  const state = tab.pending ? 'pending' : output?.outcomeUnknown ? 'error' : output?.cancelled ? 'cancelled'
    : tab.error || output?.error ? 'error' : output ? 'done' : 'idle';
  const [StatusIcon, status] = ({
    pending: [Hourglass, tab.stopping ? '正在取消…' : tab.preview ? '正在接收结果…' : tab.executing ? '正在执行…' : '正在连接…'],
    error: [CircleAlert, output?.outcomeUnknown ? '写入结果未知' : '执行失败'],
    cancelled: [CircleStop, stopped], done: [CircleCheck, '执行完成'], idle: [Clock3, '未执行'],
  } as const)[state];
  return <section ref={section} className="results" id="query-results" aria-label="查询结果">
    <div className="result-header">
      {indexes.length > 1 ? <label className="result-pager">结果集 <select value={index} onChange={(event) => {
        session.selected = Number(event.target.value);
        setIndex(session.selected);
      }}>
        {indexes.map((position) => <option value={position} key={position}>{resultLabel(position, output, stopped)}</option>)}
      </select></label> : <strong>结果</strong>}
      <span role="status" className="query-state" data-state={state}><StatusIcon size={14} aria-hidden="true"/>{status}{output ? ' · ' + output.elapsedMs + ' ms' : ''}</span>
      {tab.pending && tab.started && <span>{Math.max(0, (now - tab.started) / 1000).toFixed(1)} s</span>}
      {exportStatus?.busy && <span role="status">正在导出结果 {exportStatus.index + 1}…</span>}
      {!!result?.columns.length && <button className="icon export" disabled={exportDisabled} aria-label="导出当前结果为 CSV" title="导出当前结果为 CSV"
        onClick={() => requestExport.current?.()}><Download size={15} /></button>}
      <div className="results-size-actions">
        {!tab.maximized && <>
        <button className="icon" aria-label="扩大结果区" title="扩大结果区" disabled={size >= RESULTS_MAX} onClick={() => resize(size + RESULTS_STEP)}><ChevronUp size={15} /></button>
        <button className="icon" aria-label="缩小结果区" title="缩小结果区" disabled={size <= RESULTS_MIN} onClick={() => resize(size - RESULTS_STEP)}><ChevronDown size={15} /></button>
        </>}
        {toggleMaximized && <button className="icon" aria-label={tab.maximized ? '还原结果区' : '最大化结果区'} title={tab.maximized ? '还原结果区' : '最大化结果区'} onClick={toggleMaximized}>{tab.maximized ? <Minimize2 size={15}/> : <Maximize2 size={15}/>}</button>}
      </div>
    </div>
    {exportStatus?.text && exportStatus.index === index && <p className={'result-notice' + (exportStatus.failed ? ' error' : '')}
      role={exportStatus.failed ? 'alert' : 'status'}>{exportStatus.text}</p>}
    {tab.historyFailed && <p className="result-notice" role="status">本次查询的历史记录保存失败。</p>}
    {output?.cancelled && stopReading && <p className="result-notice" role="status">服务端可能仍在执行，请先核对实际结果。</p>}
    {tab.cancelError && <p className="result-notice error" role="alert">{tab.cancelError}</p>}
    {tab.inTransaction && tab.transactionAborted && <p className="result-notice error" role="status">{supportsSavepoints ? '事务已中止，请回滚事务，或在编辑器中回滚到已有的保存点。' : '事务已中止，请回滚事务。'}</p>}
    {(tab.error || output?.error) && <p className="result-notice error" role="alert">{tab.error || output?.error}</p>}
    {output?.outcomeUnknown && <p className="result-notice error" role="alert">请核对数据库中的实际变更，再决定是否重试。</p>}
    {output?.rolledBack && <p className="result-notice">查询结束时已回滚未提交的事务。</p>}
    {output?.resultsTruncated && <p className="result-notice" role="status">仅显示前 {output.results.length} 个结果集。</p>}
    {output?.stoppedAtStatement != null && <p className="result-notice error" role="alert">脚本在第 {output.stoppedAtStatement} 条语句处停止。</p>}
    {output?.completedStatements != null && output.completedStatements > 1 && !output?.stoppedAtStatement && <p className="result-notice" role="status">已完成 {output.completedStatements} 条语句。</p>}
    {index === stoppedIndex && !!result?.columns.length && <p className="result-notice" role="status">仅显示停止前收到的部分结果。</p>}
    {result && (result.columns.length ? <ResultGrid key={index} pending={!!tab.pending} result={result}
      sessions={session.grids} index={index} requestExport={requestExport} partial={index === stoppedIndex || output?.cancelled} exportCsv={exportDisabled ? undefined : exportCsv}/>
      : <p className="result-notice">{result.affected == null ? '服务端未返回影响行数' : '影响 ' + result.affected + ' 行'}</p>)}
  </section>;
}
