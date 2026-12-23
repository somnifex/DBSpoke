import { useEffect, useMemo, useRef, useState, type ClipboardEvent, type KeyboardEvent } from 'react';
import { SearchInput } from './SearchInput';
import { isImeKey } from './ime';
import { ChevronLeft, ChevronRight, Download, FileCode, Plus, RefreshCw, Trash2, Undo2, X } from 'lucide-react';
import { api, isGridChangeError, usesOracle, type Cell, type Change, type FieldValue, type GridRowOutcome, type Profile, type TableColumn, type TableData } from './api';
import { parseClipboardRows } from './gridClipboard';
import { confirmAction } from './confirmAction';
import { usePaneStatus } from './workspaceTabs';
import { useTargetName } from './preferences';
import { rowIndexes, type Sort } from './gridView';
import { SortHeader } from './SortHeader';

type Draft = { values: FieldValue[]; deleted?: boolean };
type GridField = { row: number; column: number; insertion: boolean };
const outcomeLabels = { applied: '已写入', failed: '失败', unknown: '结果未知', skipped: '未执行' };
const MAX_INSERT_ROWS = 100;

export function TableView({ profile, schema, table, close, openQuery, targetAvailable = true }: {
  targetAvailable?: boolean;
  profile: Profile;
  schema: string | null;
  table: string;
  close: () => void;
  openQuery?: () => void;
}) {
  const [page, setPage] = useState({ offset: 0, previous: [] as number[] });
  const currentName = useTargetName(profile);
  const targetName = targetAvailable ? currentName : profile.name;
  const [rangeDraft, setRangeDraft] = useState({ start: '', stop: '' });
  const [timeRange, setTimeRange] = useState<typeof rangeDraft | null>(null);
  const [supportsTimeRange, setSupportsTimeRange] = useState(false);
  const [refresh, setRefresh] = useState(0);
  const [data, setData] = useState<TableData>();
  const [filter, setFilter] = useState('');
  const [filterColumn, setFilterColumn] = useState(-1);
  const [sort, setSort] = useState<Sort>();
  const indexes = useMemo(() => data ? rowIndexes(data.rows,
    filterColumn < 0 ? data.columns.map((_,i) => i) : [filterColumn], filter, sort) : [], [data,filterColumn,filter,sort]);
  const [drafts, setDrafts] = useState<Record<number, Draft>>({});
  const [inserts, setInserts] = useState<FieldValue[][]>([]);
  const [busy, setBusy] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [exportMessage, setExportMessage] = useState<{ text: string; failed?: boolean }>();
  const [error, setError] = useState('');
  const [failedIndex, setFailedIndex] = useState<number>();
  const [active, setActive] = useState<GridField>();
  const [cellEditor, setCellEditor] = useState<{ field: GridField; value: string; original: string; readOnly: boolean; initial?: Cell }>();
  const [preview, setPreview] = useState(false);
  const [outcomes, setOutcomes] = useState<GridRowOutcome[]>();
  const [copyFeedback, setCopyFeedback] = useState('');
  const [manualReview, setManualReview] = useState('');
  const [lockedRows, setLockedRows] = useState<number[]>([]);
  const [needsRefresh, setNeedsRefresh] = useState(false);
  const grid = useRef<HTMLTableElement>(null);
  const filterInput = useRef<HTMLInputElement>(null);
  const returnToEdit = useRef<HTMLButtonElement>(null);
  const previewDialog = useRef<HTMLDialogElement>(null);
  const reviewList = useRef<HTMLUListElement>(null);
  const previewButton = useRef<HTMLButtonElement>(null);
  const returnFromPreview = useRef<GridField | 'preview' | 'toolbar' | null>(null);
  const cellDialog = useRef<HTMLDialogElement>(null);
  const cellTextArea = useRef<HTMLTextAreaElement>(null);
  const cellTrigger = useRef<HTMLElement>(null);
  const reviewText = useRef<HTMLTextAreaElement>(null);
  const closeButton = useRef<HTMLButtonElement>(null);
  const focusNewRow = useRef(false);
  const draftCount = Object.keys(drafts).length;
  const dirty = draftCount > 0 || inserts.length > 0;
  const hiddenDrafts = filter && draftCount ? draftCount - indexes.filter(i => drafts[i]).length : 0;
  usePaneStatus(busy || exporting, dirty ? '表数据有未提交或待核对的变更' : undefined);

  useEffect(() => { closeButton.current?.focus({ preventScroll: true }); }, []);

  useEffect(() => {
    if (!focusNewRow.current) return;
    focusNewRow.current = false;
    const table = grid.current;
    const viewport = table?.parentElement;
    const row = table?.tBodies[0].lastElementChild;
    if (!viewport || !row) return;
    const left = viewport.getBoundingClientRect().left + viewport.clientLeft;
    const right = left + viewport.clientWidth;
    let nearest: HTMLInputElement | undefined;
    let distance = Infinity;
    for (const field of row.querySelectorAll<HTMLInputElement>('input:enabled')) {
      const rect = field.getBoundingClientRect();
      const delta = Math.max(left - rect.left, rect.right - right, 0);
      if (delta < distance) { nearest = field; distance = delta; }
      if (delta === 0) break;
    }
    nearest?.focus({ preventScroll: true });
    if (distance > 0) nearest?.scrollIntoView({ inline: 'nearest', block: 'nearest' });
  }, [inserts.length]);

  useEffect(() => {
    let active = true;
    setData(undefined);
    setFilter(''); setFilterColumn(-1); setSort(undefined);
    setError('');
    setExportMessage(undefined);
    setActive(undefined);
    setLockedRows([]);
    setNeedsRefresh(false);
    void api.browse(profile, schema, table, page.offset, timeRange).then((next) => {
      if (active) {
        setData(next);
        setSupportsTimeRange(next.supportsTimeRange);
      }
    }).catch((failure) => { if (active) setError(String(failure)); });
    return () => { active = false; };
  }, [profile, schema, table, page.offset, refresh, timeRange]);

  useEffect(() => {
    if (targetAvailable && needsRefresh && !dirty) setRefresh((version) => version + 1);
  }, [needsRefresh, dirty, targetAvailable]);

  const editable = !!data?.editable && !profile.readOnly && targetAvailable;
  const navigationBlocked = !targetAvailable || dirty || busy || exporting;
  const staleNotice = '原连接已变更或删除，已保留表数据和草稿。';
  const tableLabel = schema && profile.network?.driver !== 'iotdb' ? `${schema}.${table}` : table;
  const oracle = usesOracle(profile.network?.driver);
  const access = data?.gridAccess;
  const uniqueKey = !!access?.fixedKey.length && !data?.columns.some(column => column.primaryKey);
  const isKey = (column: TableColumn) => column.primaryKey || access?.fixedKey.includes(column.name);
  const canUpdate = (column: TableColumn) => column.writable && access?.update !== false
    && (!access?.updateFields || access.updateFields.includes(column.name)) && !access?.fixedKey.includes(column.name);
  const hasStableKey = (row: Cell[]) => data?.columns.every((column, index) => !isKey(column) || row[index].type !== 'null');

  function editedCell(column: TableColumn, original: Cell | undefined, text: string): Cell {
    if (oracle && column.declaredType === 'RAW') return { type: 'blob', value: text };
    return typedCell(column, original, text);
  }

  function applyTimeRange(range: typeof rangeDraft | null) {
    if (navigationBlocked) return;
    setData(undefined);
    setError('');
    setPage({ offset: 0, previous: [] });
    setTimeRange(range);
    setRefresh((version) => version + 1);
  }

  async function exportPage() {
    if (!data || dirty || busy || exporting || needsRefresh) return;
    setExporting(true);
    setExportMessage(undefined);
    try {
      const saved = await api.exportCsv({ columns: data.columns.map(({ name }) => name), rows: indexes.map(i => data.rows[i]) });
      if (saved) setExportMessage({ text: filter || sort ? `已导出本页视图 ${indexes.length} 行 · ${data.columns.length} 列` : '已导出当前页' });
    } catch (error) {
      setExportMessage({ text: '导出失败：' + String(error), failed: true });
    } finally {
      setExporting(false);
    }
  }

  function discard() {
    setDrafts({}); setInserts([]); setActive(undefined); setError('');
  }

  const changes = preview && data ? [
    ...Object.entries(drafts).map(([index, draft]) => {
      const row = Number(index);
      const original = data.rows[row];
      const change: Change = draft.deleted ? { kind: 'delete', original } : { kind: 'update', original, values: draft.values };
      return { row: page.offset + row + 1, change };
    }),
    ...inserts.map((values, row) => ({ row: row + 1, change: { kind: 'insert', values } as const })),
  ] : [];
  const invalidBinary = changes.flatMap(({ row, change }) => {
    if (change.kind === 'delete') return [];
    return change.values.filter(({ value }) => invalidBlob(value)).map(({ column }) => ({
      row, column, insertion: change.kind === 'insert',
    }));
  });
  const firstInvalid = invalidBinary[0];
  const hasUnknown = outcomes?.some(({ status }) => status === 'unknown');
  const deleted = Object.values(drafts).filter((draft) => draft.deleted).length;

  useEffect(() => {
    if (!reviewList.current) return;
    const index = failedIndex ?? outcomes?.findIndex(({ status }) => status === (hasUnknown ? 'unknown' : 'failed'));
    if (index === undefined) return;
    const item = reviewList.current.children[index] as HTMLLIElement | undefined;
    if (item) {
      item.focus({ preventScroll: true });
      item.scrollIntoView({ block: 'nearest' });
    } else {
      reviewList.current.focus();
    }
  }, [outcomes, hasUnknown, failedIndex]);

  useEffect(() => {
    if (preview) {
      if (previewDialog.current && !previewDialog.current.open) {
        previewDialog.current.showModal();
        returnToEdit.current?.focus({ preventScroll: true });
      }
      return;
    }
    const target = returnFromPreview.current;
    returnFromPreview.current = null;
    if (!target) return;
    if (target === 'toolbar') {
      closeButton.current?.focus();
    } else if (target === 'preview') {
      previewButton.current?.focus();
    } else {
      const index = target.insertion ? indexes.length + target.row : indexes.indexOf(target.row);
      const row = grid.current?.tBodies[0]?.rows[index];
      const input = row?.cells[target.column + 1]?.querySelector<HTMLInputElement>('input:not(:disabled)');
      const rowAction = row?.cells[0]?.querySelector<HTMLButtonElement>('button:not(:disabled)');
      (input ?? rowAction ?? previewButton.current)?.focus();
    }
  }, [preview, indexes]);
  useEffect(() => {
    if (!cellDialog.current || cellDialog.current.open) return;
    cellDialog.current.showModal();
    cellTextArea.current?.focus();
  }, [cellEditor]);
  useEffect(() => {
    if (manualReview) {
      reviewText.current?.focus();
      reviewText.current?.select();
    }
  }, [manualReview]);

  async function copyReview() {
    if (!data || !outcomes || !hasUnknown) return;
    const dialog = previewDialog.current;
    const record = JSON.stringify({
      target: {
        connection: profile.name, connectionId: profile.id, revision: profile.sqlRevision, schema, table,
        ...(profile.network ? { host: profile.network.host, port: profile.network.port, database: profile.network.database } : { path: profile.path }),
      },
      changes: changes.map(({ row, change }, index) => ({
        row, operation: change.kind, outcome: outcomes[index].status,
        [uniqueKey ? 'uniqueKey' : 'primaryKey']: change.kind === 'insert' ? undefined : data.columns.flatMap((field, column) =>
          isKey(field) ? [{ column: field.name, value: change.original[column] }] : []),
        fields: change.kind === 'delete' ? undefined : change.values.map(({ column, value }) => ({
          column: data.columns[column].name,
          original: change.kind === 'update' ? change.original[column] : undefined,
          value,
        })),
      })),
    }, null, 2);
    try {
      await navigator.clipboard.writeText(record);
      if (previewDialog.current === dialog) setCopyFeedback('已复制核对记录。');
    } catch {
      if (previewDialog.current !== dialog) return;
      setManualReview(record);
      reviewText.current?.focus();
      reviewText.current?.select();
      setCopyFeedback('请使用系统复制快捷键复制核对记录。');
    }
  }

  async function commit() {
    if (!data?.writeMode || !editable || busy || exporting || !changes.length || outcomes || firstInvalid) return;
    setBusy(true);
    setFailedIndex(undefined);
    setError('');
    try {
      const result = await api.apply(profile, schema, table, data.columns.map((column) => column.name),
        changes.map(({ change }) => change), data.writeMode, data.tableRevision);
      if (result.mode === 'perRow') {
        setOutcomes(result.rows);
        return;
      }
      if (result.mode === 'unknown') {
        setOutcomes(changes.map(() => ({ status: 'unknown', message: result.message })));
        return;
      }
      returnFromPreview.current = 'toolbar';
      setPreview(false);
      discard();
      setNeedsRefresh(false);
      setRefresh((version) => version + 1);
    } catch (failure) {
      if (isGridChangeError(failure)) {
        if (changes[failure.changeIndex]) setFailedIndex(failure.changeIndex);
        setError(failure.message);
      } else {
        setError(String(failure));
      }
    } finally {
      setBusy(false);
    }
  }

  function finishReview(keepPending: boolean) {
    returnFromPreview.current = 'preview';
    if (outcomes && keepPending) {
      const existing = changes.length - inserts.length;
      const completed = changes.slice(0, existing).flatMap(({ row }, index) => outcomes[index].status === 'applied' ? [row - page.offset - 1] : []);
      const pending = changes.find((_, index) => outcomes[index].status !== 'applied');
      if (pending) focusPendingChange(pending, 0);
      if (outcomes.some(({ status }) => status === 'applied')) setNeedsRefresh(true);
      setLockedRows((previous) => [...previous, ...completed]);
      setDrafts((previous) => Object.fromEntries(Object.entries(previous).filter(([row]) => !completed.includes(Number(row)))));
      setInserts((previous) => previous.filter((_, index) => outcomes[existing + index].status !== 'applied'));
      setActive(undefined);
    } else if (outcomes) {
      returnFromPreview.current = 'toolbar';
      setDrafts({});
      setInserts([]);
      setActive(undefined);
      setPage({ offset: 0, previous: [] });
      setNeedsRefresh(false);
      setRefresh((version) => version + 1);
    } else if (firstInvalid) {
      const { row, column, insertion } = firstInvalid;
      if (!insertion && !indexes.includes(row - page.offset - 1)) setFilter('');
      returnFromPreview.current = { row: row - 1 - (insertion ? 0 : page.offset), column, insertion };
    } else if (error && changes.length) {
      const failed = changes[failedIndex ?? 0];
      focusPendingChange(failed, failed.row - 1);
    }
    setFailedIndex(undefined);
    setOutcomes(undefined);
    setCopyFeedback('');
    setManualReview('');
    setPreview(false);
  }

  function focusPendingChange({ row, change }: { row: number; change: Change }, insertionIndex: number) {
    const insertion = change.kind === 'insert';
    if (!insertion && !indexes.includes(row - page.offset - 1)) setFilter('');
    const column = change.kind === 'delete' ? -1 : change.values[0]?.column
      ?? data?.columns.findIndex(({ writable }) => writable) ?? -1;
    returnFromPreview.current = { row: insertion ? insertionIndex : row - page.offset - 1, column, insertion };
  }

  function undoChange({row,change}: {row:number; change:Change}, column?: number) {
    if (busy || outcomes) return;
    setFailedIndex(undefined); setError(''); setActive(undefined);
    if (change.kind === 'insert') {
      if (column === undefined) setInserts(items => items.filter((_,i) => i !== row - 1));
      else setInserts(items => items.map((values,i) => i === row - 1 ? values.filter(field => field.column !== column) : values));
    } else {
      const i = row - page.offset - 1;
      const next = {...drafts};
      if (column === undefined) delete next[i];
      else {
        const values = next[i].values.filter(field => field.column !== column);
        if (values.length) next[i] = {values};
        else delete next[i];
      }
      setDrafts(next);
    }
    if (changes.length === 1 && (column === undefined || change.kind === 'update' && change.values.length === 1)) {
      returnFromPreview.current = 'toolbar'; setPreview(false);
    } else reviewList.current?.focus({preventScroll:true});
  }

  function editCells(row: number, column: number, matrix: (string | null)[][]) {
    if (!data || !editable || busy) return;
    const current = { ...drafts };
    const start = indexes.indexOf(row);
    if (start < 0) return;
    for (const [dy, cells] of matrix.entries()) {
      const sourceRow = indexes[start + dy];
      const original = data.rows[sourceRow];
      if (!original || lockedRows.includes(sourceRow) || !hasStableKey(original) || current[sourceRow]?.deleted) {
        setError('目标区域超出当前页，或包含待删除、已写入、缺少稳定行键的行。');
        return;
      }
      const values = new Map(current[sourceRow]?.values.map((field) => [field.column, field.value]));
      for (const [dx, value] of cells.entries()) {
        const index = column + dx;
        const target = data.columns[index];
        if (!target || !canUpdate(target)) {
          setError('目标区域包含只读字段，或超出当前表的列范围。');
          return;
        }
        const cell = value === null ? { type: 'null' } as const : editedCell(target, original[index], value);
        if (JSON.stringify(cell) === JSON.stringify(original[index])) values.delete(index);
        else values.set(index, cell);
      }
      if (values.size) current[sourceRow] = { values: [...values].map(([column, value]) => ({ column, value })) };
      else delete current[sourceRow];
    }
    setDrafts(current);
    setError('');
  }

  function editInsert(row: number, column: number, value?: Cell) {
    if (!editable || busy) return;
    setInserts((rows) => rows.map((fields, index) => {
      if (index !== row) return fields;
      const remaining = fields.filter((field) => field.column !== column);
      return value ? [...remaining, { column, value }] : remaining;
    }));
  }

  function openCellEditor(trigger: HTMLElement, field: GridField, value?: Cell, readOnly = false) {
    const original = readOnly && value?.type === 'null' ? 'NULL' : cellText(value).replace(/\r\n?/g, '\n');
    cellTrigger.current = trigger;
    setCellEditor({ field, value: original, original, readOnly, initial: value });
  }

  function onCellKey(event: KeyboardEvent<HTMLInputElement>, field: GridField, value?: Cell) {
    if (isImeKey(event.nativeEvent) || event.altKey || event.metaKey || event.ctrlKey) return;
    if (event.key === 'F2') {
      event.preventDefault();
      openCellEditor(event.currentTarget, field, value, !editable);
      return;
    }
    if (!['ArrowUp', 'ArrowDown', 'Enter'].includes(event.key)) return;
    if (event.shiftKey && event.key !== 'Enter') return;
    event.preventDefault();
    const direction = event.key === 'ArrowUp' || event.shiftKey ? -1 : 1;
    const rows = grid.current?.tBodies[0]?.rows;
    const current = event.currentTarget.closest('tr');
    if (!rows || !current) return;
    for (let i = current.sectionRowIndex + direction; i >= 0 && i < rows.length; i += direction) {
      const next = rows[i].cells[field.column + 1]?.querySelector<HTMLInputElement>('input:enabled');
      if (next) {
        next.focus();
        break;
      }
    }
  }

  function closeCellEditor() {
    cellDialog.current?.close();
    setCellEditor(undefined);
    cellTrigger.current?.focus({ preventScroll: true });
    cellTrigger.current = null;
  }

  function saveCellEditor(emptyText = false) {
    if (!cellEditor || cellEditor.readOnly || !data || !editable) return;
    const { field: { row, column, insertion }, initial, original } = cellEditor;
    const value = emptyText ? '' : cellEditor.value;
    if (emptyText || value !== original) {
      if (insertion) {
        editInsert(row, column, editedCell(data.columns[column], initial, value));
      } else {
        editCells(row, column, [[value]]);
      }
    }
    closeCellEditor();
  }

  function pasteCells(event: ClipboardEvent<HTMLInputElement>, row: number, column: number, insertion: boolean) {
    const text = event.clipboardData.getData('text');
    if (!/[\t\r\n]/.test(text)) return;
    event.preventDefault();
    const matrix = parseClipboardRows(text);
    const mismatch = matrix.findIndex((fields) => fields.length !== matrix[0].length);
    if (mismatch !== -1) {
      setError('粘贴区域第 ' + (mismatch + 1) + ' 行有 ' + matrix[mismatch].length + ' 列，首行有 ' + matrix[0].length + ' 列。请核对列数。');
      return;
    }
    if (!insertion) {
      editCells(row, column, matrix);
      return;
    }
    if (!data || !editable || busy) return;
    if (row + matrix.length > MAX_INSERT_ROWS) {
      setError('最多可暂存 ' + MAX_INSERT_ROWS + ' 行新增数据。');
      return;
    }

    const next = [...inserts];
    for (const [dy, cells] of matrix.entries()) {
      const fields = new Map(next[row + dy]?.map((field) => [field.column, field.value]));
      for (const [dx, text] of cells.entries()) {
        const index = column + dx;
        const target = data.columns[index];
        if (!target?.writable) {
          setError('目标区域包含只读字段，或超出当前表的列范围。');
          return;
        }
        fields.set(index, editedCell(target, fields.get(index), text));
      }
      next[row + dy] = [...fields].map(([column, value]) => ({ column, value }));
    }
    setInserts(next);
    setError('');
  }

  const activeWritable = editable && !!active && !!data?.columns[active.column]?.writable && (
    active.insertion ? !!inserts[active.row] : !!data?.rows[active.row] && !lockedRows.includes(active.row)
      && canUpdate(data.columns[active.column]) && !drafts[active.row]?.deleted && hasStableKey(data.rows[active.row])
  );

  return <section className="table-view" aria-label={table}>
    <div className="query-toolbar">
      <strong className="target" title={`${targetName} / ${tableLabel}`}><span>{targetName} / {tableLabel}</span></strong>
      <div className="toolbar-actions">
        <button className="icon" aria-label="在编辑器中查询" title={dirty ? '提交或撤销变更后打开查询' : '在编辑器中查询'} disabled={navigationBlocked || !openQuery} onClick={openQuery}><FileCode size={15} /></button>
        <button className="icon" title="刷新" aria-label="刷新" disabled={navigationBlocked} onClick={() => setRefresh((version) => version + 1)}><RefreshCw size={14} /></button>
        <button disabled={!editable || access?.insert === false || busy || inserts.length >= MAX_INSERT_ROWS} onClick={() => {
          focusNewRow.current = true;
          setInserts((items) => [...items, []]);
        }}><Plus size={14} />新增行</button>
        {editable && <button disabled={!activeWritable || busy} onClick={() => {
          if (!active) return;
          if (active.insertion) editInsert(active.row, active.column, { type: 'null' });
          else editCells(active.row, active.column, [[null]]);
        }}>设为 NULL</button>}
        {active?.insertion && <button disabled={!activeWritable || busy} onClick={() => editInsert(active.row, active.column)}>使用默认值</button>}
        <button disabled={!dirty || busy} onClick={discard}><Undo2 size={14} />撤销全部</button>
        <button ref={previewButton} className="primary" disabled={!dirty || busy || exporting} onClick={() => { setError(''); setPreview(true); }}>预览变更</button>
        <button ref={closeButton} className="icon" title="关闭表数据" aria-label="关闭表数据" disabled={busy || exporting} onClick={async () => {
          if (!dirty || await confirmAction('关闭表数据', '撤销全部待提交变更并关闭表数据？', '撤销并关闭')) close();
        }}><X size={15} /></button>
      </div>
    </div>
    {!targetAvailable && <p role="status" className="result-notice">{staleNotice}</p>}
    {supportsTimeRange && <form className="table-time-range" aria-label="时间范围" onSubmit={(event) => {
      event.preventDefault();
      applyTimeRange({ start: rangeDraft.start.trim(), stop: rangeDraft.stop.trim() });
    }}>
      <label>起始时间（含）<input value={rangeDraft.start} onChange={(event) => setRangeDraft({ ...rangeDraft, start: event.target.value })} placeholder="2026-01-01T00:00:00Z" required /></label>
      <label>结束时间（不含）<input value={rangeDraft.stop} onChange={(event) => setRangeDraft({ ...rangeDraft, stop: event.target.value })} placeholder="2026-01-02T00:00:00Z" required /></label>
      <button type="submit" disabled={navigationBlocked}>应用时间范围</button>
      <button type="button" disabled={navigationBlocked || (!timeRange && !rangeDraft.start && !rangeDraft.stop)} onClick={() => {
        setRangeDraft({ start: '', stop: '' });
        applyTimeRange(null);
      }}>恢复默认</button>
    </form>}
    {error && !preview && <p className="result-notice error" role="alert">{error}</p>}
    {exportMessage && <p className={'result-notice' + (exportMessage.failed ? ' error' : '')} role={exportMessage.failed ? 'alert' : 'status'}>{exportMessage.text}</p>}
    {!data && !error && <p className="result-notice" role="status">正在读取数据…</p>}
    {data && <>
      <div className="page-filter">
        <select aria-label="本页筛选字段" value={filterColumn} onChange={e => {setActive(undefined); setFilterColumn(Number(e.target.value));}}>
          <option value={-1}>全部字段</option>{data.columns.map(({name},i) => <option value={i} key={i}>{name}</option>)}
        </select>
        <SearchInput ref={filterInput} placeholder="筛选本页原始值" aria-label="筛选本页原始值" value={filter} onValueChange={text => {setFilter(text); setActive(undefined);}}/>
        {(!!filter || sort) && <><span className="muted">{indexes.length} / {data.rows.length} 行 · 仅本页{dirty && ' · 草稿不参与筛选与排序'}</span>
          <button onClick={() => {setActive(undefined); setFilter(''); setSort(undefined); setFilterColumn(-1); filterInput.current?.focus();}}>重置视图</button></>}
      </div>
      {!!filter && !indexes.length && <p className="result-notice" role="status">本页无匹配记录<button onClick={() => {setFilter(''); filterInput.current?.focus();}}>清除筛选</button></p>}
      <div className="grid-scroll" tabIndex={0}>
        <table ref={grid}>
          <thead><tr><th scope="col">行</th>{data.columns.map((column,i) => <SortHeader key={i} column={i} description={column.declaredType} scope="仅排序本页原始值" sort={sort} onSort={setSort} label={column.name + (column.primaryKey ? ' · 主键' : isKey(column) ? ' · 唯一键' : '')}/>)}</tr></thead>
          <tbody>
            {indexes.map(index => {
              const row = data.rows[index];
              const locked = lockedRows.includes(index);
              const stableKey = !locked && hasStableKey(row);
              return <tr key={index} className={'data-row' + (drafts[index]?.deleted ? ' deleted' : '')}>
              <td>{editable && access?.delete !== false && <button className="icon" title={drafts[index]?.deleted ? '恢复行' : '删除行'} aria-label={(drafts[index]?.deleted ? '恢复第 ' : '删除第 ') + (page.offset + index + 1) + ' 行'} disabled={busy || !stableKey} onClick={() => {
                setDrafts((previous) => {
                  const draft = previous[index];
                  const next = { ...previous };
                  if (draft?.deleted && !draft.values.length) delete next[index];
                  else next[index] = { values: draft?.values ?? [], deleted: !draft?.deleted };
                  return next;
                });
              }}>{drafts[index]?.deleted ? <Undo2 size={13} /> : <Trash2 size={13} />}</button>}{page.offset + index + 1}</td>
              {row.map((value, position) => {
                const column = data.columns[position];
                const pending = drafts[index]?.values.find((field) => field.column === position)?.value;
                const shown = pending ?? value;
                const field = { row: index, column: position, insertion: false };
                return <td key={column.name} className={fieldClass(active, index, position, false, !!pending)} title={locked ? '此行已写入，刷新后查看最新数据' : !stableKey ? '此行缺少可用于定位的键值' : !canUpdate(column) ? '只读字段' : undefined}>
                  {editable && canUpdate(column) && stableKey ? <input aria-label={column.name + '，第 ' + (page.offset + index + 1) + ' 行'} disabled={busy || drafts[index]?.deleted} value={cellText(shown)}
                    readOnly={isMultiline(shown)} title="双击或按 F2 编辑完整值"
                    onFocus={() => setActive(field)} onDoubleClick={(event) => openCellEditor(event.currentTarget, field, shown)} onKeyDown={(event) => onCellKey(event, field, shown)}
                    placeholder={fieldPlaceholder(shown)} onChange={(event) => editCells(index, position, [[event.target.value]])}
                    onPaste={(event) => pasteCells(event, index, position, false)} /> : <button type="button" className="table-cell-view" disabled={busy}
                      aria-label={column.name + '，第 ' + (page.offset + index + 1) + ' 行，查看完整值'}
                      onFocus={() => setActive(field)}
                      onClick={(event) => openCellEditor(event.currentTarget, field, shown, true)}>{fieldPlaceholder(shown) ?? cellText(shown)}</button>}
                </td>;
              })}
              </tr>;
            })}
            {inserts.map((values, index) => <tr key={'new-' + index} className="data-row changed">
              <td><button className="icon" title="取消新增行" aria-label="取消新增行" disabled={busy || !editable} onClick={() => {
                setInserts((items) => items.filter((_, position) => position !== index));
                setActive(undefined);
              }}><Trash2 size={13} /></button>新增</td>
              {data.columns.map((column, position) => {
                const value = values.find((field) => field.column === position)?.value;
                const field = { row: index, column: position, insertion: true };
                return <td key={column.name} className={fieldClass(active, index, position, true, false)}>{column.writable && <input aria-label={column.name + '，新增行 ' + (index + 1)} disabled={busy}
                  placeholder={fieldPlaceholder(value)} value={cellText(value)}
                  readOnly={!editable || isMultiline(value)} title={!editable ? '只读草稿' : '双击或按 F2 编辑完整值'}
                  onFocus={() => setActive(field)} onDoubleClick={(event) => openCellEditor(event.currentTarget, field, value, !editable)} onKeyDown={(event) => onCellKey(event, field, value)}
                  onPaste={(event) => pasteCells(event, index, position, true)}
                  onChange={(event) => editInsert(index, position, editedCell(column, value, event.target.value))} />}</td>;
              })}
            </tr>)}
          </tbody>
        </table>
      </div>
      <footer className="table-footer">
        <span>{indexes.length} 行{data.readOnlyReason && ' · ' + data.readOnlyReason}{dirty && ` · ${draftCount + inserts.length} 行待提交`}{hiddenDrafts > 0 && `（${hiddenDrafts} 行已被筛选隐藏）`}{needsRefresh && ' · 已写入的行将在刷新后更新'}</span>
        <button type="button" disabled={dirty || busy || exporting || needsRefresh}
          title={dirty ? '提交或撤销变更后导出' : needsRefresh ? '刷新后导出' : undefined}
          onClick={() => void exportPage()}><Download size={15} aria-hidden="true" />{exporting ? '正在导出…' : filter || sort ? `导出本页视图 CSV（${indexes.length} 行）` : '导出当前页 CSV'}</button>
        <button className="icon" title="上一页" aria-label="上一页" disabled={navigationBlocked || needsRefresh || !page.previous.length} onClick={() => setPage({ offset: page.previous.at(-1)!, previous: page.previous.slice(0, -1) })}><ChevronLeft size={15} /></button>
        <button className="icon" title="下一页" aria-label="下一页" disabled={navigationBlocked || needsRefresh || !data.hasMore} onClick={() => setPage({ offset: page.offset + data.rows.length, previous: [...page.previous, page.offset] })}><ChevronRight size={15} /></button>
      </footer>
    </>}
    {cellEditor && data && <dialog ref={cellDialog} className="result-cell-dialog" aria-labelledby="table-cell-heading" onCancel={(event) => {
      event.preventDefault();
      closeCellEditor();
    }}>
      <header className="dialog-header"><h2 id="table-cell-heading">{data.columns[cellEditor.field.column].name} · {cellEditor.field.insertion ? '新增行 ' + (cellEditor.field.row + 1) : '第 ' + (page.offset + cellEditor.field.row + 1) + ' 行'}</h2></header>
      <form onSubmit={(event) => { event.preventDefault(); saveCellEditor(); }}>
        <div className="dialog-fields">
          <textarea ref={cellTextArea} aria-label="单元格完整值" readOnly={cellEditor.readOnly} value={cellEditor.value}
            placeholder={fieldPlaceholder(cellEditor.initial)}
            onChange={(event) => setCellEditor({ ...cellEditor, value: event.target.value })} />
        </div>
        <footer className="dialog-footer">
          {!oracle && !cellEditor.readOnly && !cellEditor.value && (!cellEditor.initial || cellEditor.initial.type === 'null')
            && editedCell(data.columns[cellEditor.field.column], cellEditor.initial, '').type === 'text' &&
            <button type="button" onClick={() => saveCellEditor(true)}>设为空文本</button>}
          <button type="button" onClick={closeCellEditor}>{cellEditor.readOnly ? '关闭' : '取消'}</button>
          {!cellEditor.readOnly && <button className="primary" type="submit">暂存修改</button>}
        </footer>
      </form>
    </dialog>}
    {preview && data && <dialog ref={previewDialog} className="change-dialog" aria-labelledby="change-heading" onCancel={(event) => {
      event.preventDefault();
      if (!busy && !outcomes) finishReview(false);
    }}>
      <header className="dialog-header"><h2 id="change-heading">{outcomes ? '写入结果' : '预览变更'}</h2><span>{targetName} / {tableLabel}</span></header>
      <div className="dialog-fields">
        {!targetAvailable && <p role="alert" className="error">{staleNotice}</p>}
        {outcomes ? <p role="status">{outcomeSummary(outcomes)}</p>
          : <p>新增 {inserts.length} 行 · 修改 {changes.length - deleted - inserts.length} 行 · 删除 {deleted} 行</p>}
        {!outcomes && hiddenDrafts > 0 && <p role="status" className="target-warning">本次提交包含被筛选隐藏的 {hiddenDrafts} 行，请核对下方标记。</p>}
        {data.writeMode === 'perRow' && !outcomes && <p>逐行写入，成功的变更立即生效。</p>}
        {!!access?.fixedKey.length && !outcomes && <p>数据库按键合并写入。并发写入同一键时，后提交的值可能覆盖先前的值。</p>}
        {uniqueKey && deleted > 0 && profile.network?.driver === 'starrocks' && !outcomes && <p>StarRocks 核对原行后按唯一键删除。核对后发生的并发修改也可能被删除。</p>}
        {firstInvalid && <p role="alert" className="error">
          {invalidBinary.length} 个二进制值格式有误。请从{firstInvalid.insertion ? '新增行' : '修改行'} {firstInvalid.row}
          {' 的 '}{data.columns[firstInvalid.column].name} 开始检查。值须以 0x 开头，每字节两位十六进制数。
        </p>}
        {hasUnknown && <p role="alert">请核对结果未知的行。关闭并刷新会清除本次草稿，可先复制完整记录。</p>}
        <ul ref={reviewList} className="change-list" tabIndex={0} aria-label="逐行变更">{changes.map(({ row, change }, index) => <li key={change.kind + row} tabIndex={-1}>
          <div className="change-title"><strong>{change.kind === 'insert' ? '新增行 ' : change.kind === 'delete' ? '删除行 ' : '修改行 '}{row}</strong>
            {hiddenDrafts > 0 && change.kind !== 'insert' && !indexes.includes(row - page.offset - 1) && <span className="env">筛选已隐藏</span>}
            {!outcomes && <button disabled={busy} onClick={() => undoChange({row,change})}><Undo2 size={13}/>撤销整行变更</button>}</div>
          {failedIndex === index && <span className="error" role="alert">{error}</span>}
          {outcomes?.[index] && <span role="status">{outcomeLabels[outcomes[index].status]}{'message' in outcomes[index] && ' · ' + outcomes[index].message}</span>}
          {change.kind !== 'insert' && <span>{uniqueKey ? '原唯一键' : '原主键'} · {data.columns.map((column, index) => isKey(column)
            ? column.name + ' = ' + valueLabel(change.original[index]) : null).filter(Boolean).join('，')}</span>}
          {change.kind === 'insert' && !change.values.length ? <span>所有字段使用默认值</span> : <table className="change-fields">
            <thead><tr><th>字段</th><th>原值</th><th>新值</th>{!outcomes && change.kind !== 'delete' && <th>操作</th>}</tr></thead>
            <tbody>{(change.kind === 'delete' ? change.original.map((_,column) => ({column, value:undefined})) : change.values).map(({column,value}) =>
              <tr key={column}><td>{data.columns[column].name}</td>
                <td>{change.kind === 'insert' ? '—' : <PreviewValue cell={change.original[column]}/>}</td>
                <td>{value ? <><PreviewValue cell={value}/>{invalidBlob(value) && <span className="error"> · 无效十六进制</span>}</> : '删除'}</td>
                {!outcomes && change.kind !== 'delete' && <td><button disabled={busy} aria-label={`撤销 ${data.columns[column].name} 的变更`} onClick={() => undoChange({row,change},column)}>{change.kind === 'insert' ? '恢复默认' : '撤销'}</button></td>}
              </tr>)}</tbody>
          </table>}
        </li>)}</ul>
        {hasUnknown && <>
          <div className="change-review-actions">
            <button type="button" onClick={() => void copyReview()}>复制核对记录</button>
            <span role="status">{copyFeedback}</span>
          </div>
          {manualReview && <textarea ref={reviewText} className="change-review-text" aria-label="核对记录" readOnly spellCheck={false} rows={4} value={manualReview} />}
        </>}
        {error && failedIndex === undefined && <p role="alert" className="error">{error}</p>}
      </div>
      <footer className="dialog-footer"><div className="spacer" />
        {outcomes ? <>
          {outcomes.some(({ status }) => status === 'failed' || status === 'skipped') && !hasUnknown &&
            <button type="button" onClick={() => finishReview(true)}>保留未完成变更</button>}
          <button type="button" className="primary" onClick={() => finishReview(false)}>关闭并刷新</button>
        </> : <>
          <button ref={returnToEdit} type="button" disabled={busy} onClick={() => finishReview(false)}>返回编辑</button>
          <button type="button" className="primary" disabled={busy || exporting || !editable || !!firstInvalid} onClick={() => void commit()}>{busy ? '正在提交…' : '提交变更'}</button>
        </>}
      </footer>
    </dialog>}
  </section>;
}

function outcomeSummary(outcomes: GridRowOutcome[]) {
  const counts = { applied: 0, failed: 0, unknown: 0, skipped: 0 };
  for (const { status } of outcomes) counts[status]++;
  return (Object.keys(counts) as GridRowOutcome['status'][])
    .filter((status) => counts[status])
    .map((status) => outcomeLabels[status] + ' ' + counts[status] + ' 行')
    .join(' · ');
}

function fieldClass(active: GridField | undefined, row: number, column: number, insertion: boolean, changed: boolean) {
  const selected = active?.row === row && active.column === column && active.insertion === insertion;
  return [changed && 'changed', selected && 'active-field'].filter(Boolean).join(' ');
}

function PreviewValue({cell}: {cell:Cell}) {
  if (cell.type === 'null') return <i>NULL</i>;
  if (cell.type === 'text' && !cell.value) return <i>空文本</i>;
  if (cell.value.length <= 240) return <code>{valueLabel(cell)}</code>;
  return <details><summary>{valueLabel(cell)} 展开完整值</summary><code>{cell.value}</code></details>;
}

function valueLabel(cell: Cell): string {
  if (cell.type === 'null') return 'NULL';
  const value = cell.value.length > 240 ? cell.value.slice(0, 240) + '…' : cell.value;
  return cell.type === 'text' ? JSON.stringify(value) : value;
}

function cellText(cell?: Cell): string { return cell && cell.type !== 'null' ? cell.value : ''; }

function fieldPlaceholder(cell?: Cell) {
  if (!cell) return '默认值';
  if (cell.type === 'null') return 'NULL';
  if (cell.type === 'text' && cell.value === '') return '空文本';
}

function isMultiline(cell?: Cell) { return /\r|\n/.test(cellText(cell)); }

function invalidBlob(cell: Cell) {
  return cell.type === 'blob' && (cell.value.length % 2 !== 0 || !/^0x[0-9a-fA-F]*$/.test(cell.value));
}

function typedCell(column: TableColumn, original: Cell | undefined, text: string): Cell {
  if (original && original.type !== 'null') return { type: original.type, value: text };
  const declared = column.declaredType.trim().toUpperCase();
  if (/^(?:BYTEA|VARBYTEA|TINYBLOB|BLOB|MEDIUMBLOB|LONGBLOB|BINARY|VARBINARY)(?:\(|$)/.test(declared)) return { type: 'blob', value: text };
  if (/^(?:DECIMAL|NUMERIC)\b/.test(declared)) return { type: 'decimal', value: text };
  if (/^(?:INT|INTEGER|TINYINT|SMALLINT|MEDIUMINT|BIGINT|INT2|INT4|INT8|OID)\b/.test(declared)) return { type: 'integer', value: text };
  if (/^(?:REAL|FLOAT|FLOAT4|FLOAT8|DOUBLE)\b/.test(declared)) return { type: 'real', value: text };
  return { type: 'text', value: text };
}

