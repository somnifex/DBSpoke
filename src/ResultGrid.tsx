import { useContext, useEffect, useId, useImperativeHandle, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type Ref } from 'react';
import { PreferencesContext } from './preferences';
import { useVirtualizer } from '@tanstack/react-virtual';
import type { ResultSet } from './api';
import { Columns3, Filter, Copy, TableProperties, Download, NotebookText, Scan } from 'lucide-react';
import { quoteClipboardField } from './gridClipboard';
import { display, rowIndexes, type Sort } from './gridView';
import { SortHeader } from './SortHeader';
import { SearchInput } from './SearchInput';
import { isImeKey } from './ime';

interface Position { row: number; column: number }
interface Selection { anchor: Position; active: Position; allThrough?: Position }
export interface GridSession {
  filter: string;
  hidden: number[];
  sort?: Sort;
  controls: boolean;
  selection?: Selection;
  rowOffset: number;
  atEnd: boolean;
  left: number;
}

// 虚拟列表和卸载回调可能存活到切换结果集。只传视图状态，防止保留首批预览数据。
function useGridViewport(
  sessions: Record<number, GridSession>, index: number, saved: GridSession | undefined, count: number, rowHeight: number,
  { filter, hidden, sort, controls, selection }: Pick<GridSession, 'filter' | 'hidden' | 'sort' | 'controls' | 'selection'>,
) {
  const scroll = useRef<HTMLDivElement>(null);
  const virtual = useVirtualizer({
    count,
    getScrollElement: () => scroll.current,
    estimateSize: () => rowHeight,
    initialOffset: saved?.atEnd ? count * rowHeight : (saved?.rowOffset ?? 0) * rowHeight,
    overscan: 12,
    scrollMargin: rowHeight,
    scrollPaddingStart: rowHeight,
  });
  const rows = virtual.getVirtualItems();
  const active = selection?.active;
  // 卸载时编辑器可能已移除，导致网格临时缩小。以网格上次实际显示的高度判断是否在末尾。
  const viewport = virtual.scrollRect?.height;
  useLayoutEffect(() => {
    const node = scroll.current;
    return () => {
      if (!node) return;
      const remaining = node.scrollHeight - node.scrollTop - (viewport || node.clientHeight);
      const lastSelected = selection?.active.row === count - 1;
      sessions[index] = {filter, hidden, sort, controls, selection, rowOffset:node.scrollTop / rowHeight, left:node.scrollLeft,
        atEnd:node.scrollTop > 0 && (remaining <= 1 || lastSelected && remaining < rowHeight)};
    };
  }, [sessions,index,filter,hidden,sort,controls,selection,rowHeight,count,viewport]);
  const restored = useRef(!saved);
  const previousHeight = useRef(rowHeight);
  useLayoutEffect(() => {
    if (!restored.current && saved && rows.length && scroll.current) {
      scroll.current.scrollTo(saved.left, saved.atEnd ? scroll.current.scrollHeight : saved.rowOffset * rowHeight);
      restored.current = true;
    }
  }, [rows.length, saved, rowHeight]);
  useLayoutEffect(() => {
    if (previousHeight.current === rowHeight) return;
    previousHeight.current = rowHeight;
    virtual.measure();
    if (active) virtual.scrollToIndex(active.row, { align: 'auto' });
  }, [rowHeight, virtual]);
  return { scroll, virtual, rows };
}

export function ResultGrid({ result: source, pending, sessions, index, exportCsv, requestExport, partial }: {
  requestExport?: Ref<() => void>;
  partial?: boolean;
  result: ResultSet;
  pending: boolean;
  sessions: Record<number, GridSession>;
  index: number;
  exportCsv?: (data: Pick<ResultSet,'columns'|'rows'>, label: string) => Promise<void>;
}) {
  const [saved] = useState(() => sessions[index]);
  const [filter, setFilter] = useState(saved?.filter ?? '');
  const [hidden, setHidden] = useState<number[]>(saved?.hidden ?? []);
  const [sort, setSort] = useState<Sort | undefined>(saved?.sort);
  const [scope, setScope] = useState<'visible' | 'source' | 'range'>();
  const exportDialog = useRef<HTMLDialogElement>(null);
  const customized = !!(hidden.length || filter || sort);
  const [controls, setControls] = useState(saved?.controls ?? false);
  const [record, setRecord] = useState(false);
  // 重名列在界面标注原始位置，复制与导出仍使用数据库返回的列名。
  const headers = useMemo(() => {
    const counts = new Map<string, number>();
    for (const name of source.columns) counts.set(name, (counts.get(name) ?? 0) + 1);
    return source.columns.map((name, i) => !name || counts.get(name)! > 1 ? `${name || '未命名'} · 第 ${i+1} 列` : name);
  }, [source.columns]);
  const visible = useMemo(() => source.columns.map((_, i) => i).filter(i => !hidden.includes(i)), [source.columns,hidden]);
  const {result, indexes} = useMemo(() => {
    if (!customized) return { result: source, indexes: undefined };
    const indexes = rowIndexes(source.rows,visible,filter,sort);
    const rows = indexes.map(i => hidden.length ? visible.map(col => source.rows[i][col]) : source.rows[i]);
    return {result: {...source, columns:visible.map(col => source.columns[col]),rows}, indexes};
  }, [visible,hidden,filter,source,sort,customized]);
  const rowHeight = useContext(PreferencesContext).density === 'compact' ? 28 : 32;
  const dialog = useRef<HTMLDialogElement>(null);
  const activeCell = useRef<HTMLTableCellElement>(null);
  const id = useId();
  const [selection, setSelection] = useState<Selection | undefined>(saved?.selection);
  const [detail, setDetail] = useState<Position>();
  const [manualCopy, setManualCopy] = useState<string>();
  const [feedback, setFeedback] = useState('');
  const filterInput = useRef<HTMLInputElement>(null);
  const focusFilter = useRef(false);
  useLayoutEffect(() => {
    if (controls && focusFilter.current) filterInput.current?.focus();
    focusFilter.current = false;
  }, [controls]);
  function resetSelection() {
    setSelection(undefined); setFeedback(''); setDetail(undefined); setRecord(false);
    scroll.current?.scrollTo(0,0);
  }
  const { scroll, virtual, rows } = useGridViewport(sessions, index, saved, result.rows.length, rowHeight,
    { filter, hidden, sort, controls, selection });
  const active = selection?.active;
  const activeRendered = active && rows.some(({ index }) => index === active.row);
  const cellId = (row: number, column: number) => id + '-' + row + '-' + column;
  const description = [
    pending ? '正在接收结果' : partial && '部分结果',
    `已加载 ${source.rows.length} 行`,
    filter && `筛选后 ${result.rows.length} 行`,
    `显示 ${visible.length} 列`,
    hidden.length > 0 && `隐藏 ${hidden.length} 列`,
    sort && '本地排序',
    result.truncated && '结果已截断',
  ].filter(Boolean).join('，');
  // WebView2 可能缓存隐藏说明。范围或状态改变时更新引用，保留网格节点与焦点。
  const summaryId = `${id}-${description.replaceAll(' ', '-')}`;
  const range = selection?.allThrough ? {
    top: 0, left: 0, bottom: selection.allThrough.row, right: selection.allThrough.column,
  } : selection && {
    top: Math.min(selection.anchor.row, selection.active.row),
    bottom: Math.max(selection.anchor.row, selection.active.row),
    left: Math.min(selection.anchor.column, selection.active.column),
    right: Math.max(selection.anchor.column, selection.active.column),
  };
  useImperativeHandle(requestExport, () => () => {
    if (!exportCsv) return;
    if (customized || partial || source.truncated) setScope('visible');
    else void exportCsv(source,'当前结果');
  });
  useLayoutEffect(() => {
    if (scope && !exportDialog.current?.open) exportDialog.current?.showModal();
  }, [scope]);

  useEffect(() => {
    if (!detail && manualCopy === undefined) return;
    const modal = dialog.current;
    if (!modal?.open) modal?.showModal();
    if (manualCopy !== undefined) {
      const text = modal?.querySelector('textarea');
      text?.focus();
      text?.select();
    }
  }, [detail, manualCopy]);

  const previousActive = useRef(saved?.selection?.active);
  useEffect(() => {
    const container = scroll.current;
    const cell = activeCell.current;
    if (!activeRendered || !container || !cell || previousActive.current === active) return;
    previousActive.current = active;
    const bounds = container.getBoundingClientRect();
    const target = cell.getBoundingClientRect();
    const right = bounds.left + container.clientWidth;
    if (target.left < bounds.left) container.scrollLeft += target.left - bounds.left;
    else if (target.right > right) container.scrollLeft += target.right - right;
  }, [active, activeRendered]);

  function move(position: Position, extend = false) {
    setSelection((previous) => ({ anchor: extend && previous ? previous.anchor : position, active: position }));
    setFeedback('');
  }

  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if (!active || event.target !== event.currentTarget || isImeKey(event.nativeEvent) || event.altKey) return;
    if ((event.ctrlKey || event.metaKey) && !event.shiftKey) {
      if (event.key.toLowerCase() === 'c') {
        event.preventDefault();
        void copySelection();
        return;
      }
      if (event.key.toLowerCase() === 'a') {
        event.preventDefault();
        setSelection({ anchor: active, active, allThrough: {
          row: result.rows.length - 1, column: result.columns.length - 1,
        } });
        setFeedback('');
        return;
      }
    }
    let { row, column } = active;
    switch (event.key) {
      case 'ArrowUp': row--; break;
      case 'ArrowDown': row++; break;
      case 'ArrowLeft': column--; break;
      case 'ArrowRight': column++; break;
      case 'PageDown':
      case 'PageUp': {
        const pageRows = Math.max(1, Math.floor(event.currentTarget.clientHeight / rowHeight) - 1);
        row += event.key === 'PageDown' ? pageRows : -pageRows;
        break;
      }
      case 'Home':
        column = 0;
        if (event.ctrlKey || event.metaKey) row = 0;
        break;
      case 'End':
        column = result.columns.length - 1;
        if (event.ctrlKey || event.metaKey) row = result.rows.length - 1;
        break;
      case 'Enter':
        event.preventDefault();
        setDetail(active);
        return;
      default: return;
    }
    event.preventDefault();
    row = Math.max(0, Math.min(result.rows.length - 1, row));
    column = Math.max(0, Math.min(result.columns.length - 1, column));
    move({ row, column }, event.shiftKey);
    virtual.scrollToIndex(row, { align: 'auto' });
  }

  function selectedText(headers = false) {
    if (!range) return '';
    if (!headers && range.top === range.bottom && range.left === range.right) {
      const value = display(result.rows[range.top][range.left]);
      if (!/[\t\r\n]/.test(value)) return value;
    }
    const heading = headers ? result.columns.slice(range.left,range.right + 1).map(quoteClipboardField).join('\t') + '\r\n' : '';
    return heading + result.rows.slice(range.top, range.bottom + 1)
      .map((row) => row.slice(range.left, range.right + 1).map((cell) => quoteClipboardField(display(cell))).join('\t'))
      .join('\r\n');
  }

  async function copySelection(headers = false) {
    if (!range) return;
    const text = selectedText(headers);
    try {
      await navigator.clipboard.writeText(text);
      setFeedback(headers ? '已复制选区和列名' : '已复制选区');
    } catch {
      setManualCopy(text);
    }
  }

  function exportRange() {
    if (!range || !exportCsv) return;
    setFeedback('');
    void exportCsv({
      columns: result.columns.slice(range.left,range.right + 1),
      rows: result.rows.slice(range.top,range.bottom + 1).map(row => row.slice(range.left,range.right + 1)),
    }, `选区 ${range.bottom-range.top+1} 行 × ${range.right-range.left+1} 列`);
  }

  // The final response can have fewer cells than the streamed preview.
  if (range && (range.bottom >= result.rows.length || range.right >= result.columns.length)) {
    const first = { row: 0, column: 0 };
    setSelection(result.rows.length && result.columns.length ? { anchor: first, active: first } : undefined);
    setFeedback('');
    setManualCopy(undefined);
    setDetail(undefined);
    setRecord(false);
    return null;
  }

  return <>
    {controls && <div className="result-filters">
      <label className="filter-box"><Filter size={14}/><SearchInput ref={filterInput} disabled={pending} aria-label="筛选已加载的可见列" placeholder="筛选已加载的可见列" value={filter} onValueChange={text => {resetSelection(); setFilter(text);}}/></label>
      <div className="column-checks" role="group" aria-label="显示列">{headers.map((name,i) => <label key={i}>
        <input type="checkbox" checked={!hidden.includes(i)} disabled={pending || visible.length === 1 && visible[0] === i} onChange={e => {
          resetSelection(); if (sort?.column === i) setSort(undefined);
          setHidden(e.target.checked ? hidden.filter(c => c !== i) : [...hidden,i]);
        }}/>{name}</label>)}</div>
      <button onClick={() => {resetSelection(); setFilter(''); setHidden([]); setSort(undefined); filterInput.current?.focus();}}>重置</button>
    </div>}
    {!!filter && !result.rows.length && <p className="result-notice" role="status">可见列没有匹配的行。<button onClick={() => {
      resetSelection(); setFilter('');
      if (controls) filterInput.current?.focus();
      else scroll.current?.focus();
    }}>清除筛选</button></p>}
    <div className="grid-scroll result-grid" ref={scroll} tabIndex={0} role="grid"
      aria-label="查询结果表格" aria-rowcount={result.rows.length + 1} aria-colcount={result.columns.length} aria-multiselectable="true"
      aria-describedby={summaryId}
      aria-activedescendant={active && activeRendered ? cellId(active.row, active.column) : undefined}
      onFocus={e => { if (e.target === e.currentTarget && !active && result.rows.length) move({ row: 0, column: 0 }); }} onKeyDown={onKeyDown}
      onCopy={(event) => {
        if (!range) return;
        event.preventDefault();
        event.clipboardData.setData('text/plain', selectedText());
        setFeedback('已复制选区');
      }}>
      <table role="presentation">
        {/* WebView2 的 thead 媒体查询缓存会随结果装卸增长，独立行组保留列头语义。 */}
        <tbody role="rowgroup"><tr role="row" aria-rowindex={1}>{visible.map(i => <SortHeader key={i} column={i} label={headers[i]} sort={sort} scope="仅排序已加载结果" disabled={pending || !source.rows.length} onSort={order => {resetSelection(); setSort(order);}}/>)}</tr></tbody>
        <tbody role="rowgroup">
          {!!rows.length && <tr aria-hidden="true" style={{ height: Math.max(0, rows[0].start - rowHeight) }}><td colSpan={result.columns.length} /></tr>}
          {rows.map((row) => <tr className="data-row" role="row" key={row.key} aria-rowindex={row.index + 2}>
            {result.rows[row.index].map((cell, column) => {
              const current = active?.row === row.index && active.column === column;
              const selected = !!range && row.index >= range.top && row.index <= range.bottom && column >= range.left && column <= range.right;
              const emptyText = cell.type === 'text' && cell.value === '';
              return <td key={column} id={cellId(row.index, column)} role="gridcell" ref={current ? activeCell : undefined}
                aria-selected={selected} className={cell.type === 'null' || emptyText ? 'null' : ''} data-active={current || undefined}
                onClick={(event) => {
                  scroll.current?.focus({ preventScroll: true });
                  move({ row: row.index, column }, event.shiftKey);
                }} onDoubleClick={() => setDetail({ row: row.index, column })}>
                {emptyText ? '空文本' : display(cell)}
              </td>;
            })}
          </tr>)}
          {!!rows.length && <tr aria-hidden="true" style={{ height: Math.max(0, virtual.getTotalSize() - rows.at(-1)!.end + rowHeight) }}><td colSpan={result.columns.length} /></tr>}
        </tbody>
      </table>
    </div>
    <div className="result-count result-grid-footer">
      <span hidden id={summaryId}>{description}</span>
      <button title="本地筛选和显示列" aria-label="本地筛选和显示列" aria-expanded={controls} disabled={pending || !source.rows.length} onClick={() => {
        focusFilter.current = !controls;
        setControls(!controls);
      }}><Columns3 size={15}/>筛选与列</button>
      <span>{result.rows.length}{filter && ' / ' + source.rows.length} 行{hidden.length > 0 && ` · 隐藏 ${hidden.length} 列`}{sort && ' · 本地排序'}{result.truncated ? ' · 结果已截断' : ''}</span>
      {range && <span className="selection-size">选区 {range.bottom - range.top + 1} 行 × {range.right - range.left + 1} 列</span>}
      <span className="spacer" role="status">{feedback}</span>
      <button className="grid-action" aria-label="复制选区" title="复制选区" disabled={!range} onClick={() => void copySelection()}><Copy size={14}/><span>复制选区</span></button>
      <button className="grid-action" aria-label="带列名复制" title="带列名复制" disabled={!range} onClick={() => void copySelection(true)}><TableProperties size={14}/><span>带列名复制</span></button>
      <button className="grid-action export-selection" aria-label="导出选区 CSV" title="导出选区 CSV" disabled={!range || !exportCsv} onClick={exportRange}><Download size={14}/><span>导出选区 CSV</span></button>
      <button className="grid-action" aria-label="查看记录" title="查看记录" disabled={!active} onClick={() => { setRecord(true); setDetail(active); }}><NotebookText size={14}/><span>查看记录</span></button>
      <button className="grid-action" aria-label="查看单元格" title="查看单元格" disabled={!active} onClick={() => setDetail(active)}><Scan size={14}/><span>查看单元格</span></button>
    </div>
    {scope && <dialog className="export-dialog" ref={exportDialog} aria-labelledby={id + '-export'} onCancel={() => setScope(undefined)}>
      <header className="dialog-header"><h2 id={id + '-export'}>导出 CSV · 结果集 {index + 1}</h2></header>
      <form onSubmit={event => {
        event.preventDefault(); exportDialog.current?.close(); setScope(undefined);
        if (scope === 'range') exportRange();
        else if (scope === 'source') void exportCsv?.(source, '原始结果');
        else void exportCsv?.(result, `可见结果 ${result.rows.length} 行 × ${result.columns.length} 列`);
      }}>
        <div className="dialog-fields">
          <p className="muted">已加载数据 · 含列名{(source.truncated || partial) && <strong> · 结果不完整</strong>}</p>
          <label><input type="radio" name="scope" checked={scope === 'visible'} onChange={() => setScope('visible')}/>当前视图 · {result.rows.length} 行 × {result.columns.length} 列{!result.rows.length && '（仅列名）'}{sort && ' · 按显示顺序'}</label>
          {range && <label><input type="radio" name="scope" checked={scope === 'range'} onChange={() => setScope('range')}/>选区 · {range.bottom-range.top+1} 行 × {range.right-range.left+1} 列</label>}
          {customized && <label><input type="radio" name="scope" checked={scope === 'source'} onChange={() => setScope('source')}/>原始结果 · {source.rows.length} 行 × {source.columns.length} 列{hidden.length > 0 && <strong>包含 {hidden.length} 个隐藏列</strong>}</label>}
        </div>
        <footer className="dialog-footer"><span className="spacer"/><button type="button" onClick={() => {exportDialog.current?.close(); setScope(undefined);}}>取消</button><button className="primary" disabled={!exportCsv}>选择保存位置</button></footer>
      </form>
    </dialog>}
    {(detail || manualCopy !== undefined) && <dialog ref={dialog} className="result-cell-dialog" aria-labelledby={id + '-heading'} onClose={() => {
      setDetail(undefined);
      setRecord(false);
      setManualCopy(undefined);
      scroll.current?.focus({ preventScroll: true });
    }}>
      <header className="dialog-header"><h2 id={id + '-heading'}>{manualCopy !== undefined ? '复制选区'
        : detail && `${record ? '完整记录' : headers[visible[detail.column]]} · 原结果第 ${(indexes?.[detail.row] ?? detail.row) + 1} 行`}</h2></header>
      <div className="dialog-fields">
        {manualCopy !== undefined ? <>
          <p role="status">剪贴板写入失败，内容已选中</p>
          <textarea aria-label="选区内容" readOnly value={manualCopy} onCopy={(event) => {
            const field = event.currentTarget;
            if (field.selectionStart === 0 && field.selectionEnd === field.value.length) {
              event.preventDefault();
              event.clipboardData.setData('text/plain', manualCopy);
              setFeedback('已复制选区');
            }
          }} />
        </> : detail && record ? <dl className="record-detail">{source.rows[indexes?.[detail.row] ?? detail.row].map((cell,i) =>
          <div key={i}><dt>{headers[i]}<small>{cell.type}{hidden.includes(i) && ' · 已隐藏'}</small></dt><dd>{cell.type === 'text' && !cell.value ? '空文本' : display(cell)}</dd></div>)}</dl>
          : detail && <textarea aria-label="单元格完整值" readOnly autoFocus value={display(result.rows[detail.row][detail.column])}
          placeholder={result.rows[detail.row][detail.column].type === 'text' ? '空文本' : undefined} />}
      </div>
      <form method="dialog" className="dialog-footer"><button>关闭</button></form>
    </dialog>}
  </>;
}
