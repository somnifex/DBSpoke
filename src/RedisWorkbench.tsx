import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { Download, Plus, RefreshCw, Search, Trash2 } from 'lucide-react';
import { api, createReadRequest, type Profile, type ReadRequest, type RedisBytes, type RedisChange, type RedisDeletePreview, type RedisKeyPage, type RedisValue, type RedisWriteOutcome, type ResultSet } from './api';
import { CancelReadButton } from './CancelReadButton';
import { useDraftDialog } from './useDraftDialog';
import { NativeDirectory } from './NativeDirectory';
import { usePaneStatus } from './workspaceTabs';
import { confirmAction } from './confirmAction';
import { CopyValue } from './MessageRecords';
import { useTargetName } from './preferences';
import { errorMessage } from './errorMessage';

const emptyBytes: RedisBytes = { encoding: 'utf8', value: '' };
type ReadStatus = { historyFailed: boolean; elapsedMs: number; cancelled: boolean };

type Draft = { kind: 'create' } | { kind: 'update'; key: RedisBytes; original: RedisBytes }
  | { kind: 'delete'; key: RedisBytes; keyType?: string; original?: RedisBytes }
  | { kind: 'hash'; key?: RedisBytes; field?: RedisBytes; original?: RedisBytes; remove?: boolean }
  | { kind: 'set'; key?: RedisBytes; member?: RedisBytes }
  | { kind: 'listAppend'; key?: RedisBytes }
  | { kind: 'listItem'; key: RedisBytes; index: string; original: RedisBytes; remove?: boolean }
  | { kind: 'expiry'; key: RedisBytes; keyType: string; original: string; remove?: boolean }
  | { kind: 'sorted'; key?: RedisBytes; member?: RedisBytes; original?: string; remove?: boolean }
  | { kind: 'streamAppend'; key?: RedisBytes }
  | { kind: 'streamDelete'; key: RedisBytes; original: RedisBytes[] };

function display(bytes: RedisBytes) {
  return bytes.encoding === 'hex' ? '0x' + bytes.value : JSON.stringify(bytes.value);
}

function ttlLabel(ttl: string | null) {
  if (ttl === null) return '永久';
  const value = Number(ttl);
  const unit = [[86400000,'天'],[3600000,'小时'],[60000,'分钟'],[1000,'秒']] as const;
  const found = unit.find(([size]) => value >= size);
  return `剩余 TTL ${ttl} ms` + (found ? `（约 ${+(value / found[0]).toFixed(1)} ${found[1]}）` : '');
}

function cellLabel(kind: string, column: number) {
  if (kind === 'stream') return column === 0 ? '条目 ID' : column % 2 ? '字段' : '值';
  if (kind === 'hash') return column === 0 ? '字段' : '值';
  if (kind === 'zset') return column === 0 ? '成员' : '分数';
  return kind === 'set' ? '成员' : kind === 'list' ? '元素' : '值';
}

export function RedisWorkbench({ profile, revision, active, catalogRevision, onHistorySaved, directory }: {
  directory?: HTMLElement | null;
  profile: Profile; revision: string; active: boolean; catalogRevision: number; onHistorySaved: () => void;
}) {
  const [filter, setFilter] = useState('');
  const targetName = useTargetName(profile);
  const [lookup, setLookup] = useState<RedisBytes>(emptyBytes);
  const [scan, setScan] = useState({ cursor: '0', pattern: '', recordHistory: false });
  const [page, setPage] = useState<RedisKeyPage>();
  const [selection, setSelection] = useState<{ key: RedisBytes; cursor: string; recordHistory: boolean }>();
  const [detail, setDetail] = useState<RedisValue>();
  const [exporting, setExporting] = useState(false);
  const [exportMessage, setExportMessage] = useState<{ batch: RedisKeyPage | RedisValue; text: string; failed?: boolean }>();
  const [status, setStatus] = useState('');
  const [reviews, setReviews] = useState<{ revision: string; target: string; key: RedisBytes }[]>([]);
  const [scanError, setScanError] = useState('');
  const [readError, setReadError] = useState('');
  const [scanRun, setScanRun] = useState<ReadStatus>();
  const [readRun, setReadRun] = useState<ReadStatus>();
  const [scanRequest, setScanRequest] = useState<ReadRequest>();
  const [keyRequest, setKeyRequest] = useState<ReadRequest>();
  const [draft, setDraftState] = useState<{ edit: Draft; revision: string; target: string }>();
  const [displayRevision, setDisplayRevision] = useState(revision);
  const [displayCatalogRevision, setDisplayCatalogRevision] = useState(catalogRevision);
  const currentRevision = useRef(revision);
  const scanStatus = useRef<HTMLParagraphElement>(null);
  const readStatus = useRef<HTMLParagraphElement>(null);
  useLayoutEffect(() => { currentRevision.current = revision; }, [revision]);

  if (displayRevision !== revision || displayCatalogRevision !== catalogRevision) {
    const changedTarget = displayRevision !== revision;
    setDisplayRevision(revision);
    setDisplayCatalogRevision(catalogRevision);
    if (changedTarget) {
      setStatus('');
      setFilter('');
      setLookup(emptyBytes);
    }
    setScan({ cursor: '0', pattern: changedTarget ? '' : scan.pattern, recordHistory: false });
    setPage(undefined);
    setSelection(undefined);
    setDetail(undefined);
    setScanError('');
    setReadError('');
    setScanRun(undefined);
    setReadRun(undefined);
  }

  function setDraft(edit?: Draft) {
    const target = profile.redis;
    setDraftState(edit && target ? {
      edit, revision, target: targetName + ' · ' + target.host + ':' + target.port + ' / DB ' + target.database,
    } : undefined);
  }

  useEffect(() => {
    let current = true;
    const request = createReadRequest();
    setScanRequest(request);
    const pattern: RedisBytes | null = scan.pattern ? { encoding: 'utf8', value: scan.pattern } : null;
    void api.redisKeys(profile.id, revision, scan.cursor, pattern, scan.recordHistory, request).then(({ result, history, elapsedMs, cancelled }) => {
      if (history === 'saved') onHistorySaved();
      if (!current) return;
      setScanRun({ historyFailed: history === 'failed', elapsedMs, cancelled });
      if (cancelled) return;
      if ('Ok' in result) setPage(result.Ok);
      else setScanError(result.Err);
    }).catch((error) => { if (current) setScanError(errorMessage(error)); }).finally(() => {
      request.finish();
      if (current) setScanRequest(undefined);
    });
    return () => { current = false; void request.stop().catch(() => {}); };
  }, [profile.id, revision, scan, onHistorySaved]);

  useEffect(() => {
    if (!selection) { setKeyRequest(undefined); return; }
    let current = true;
    const request = createReadRequest();
    setKeyRequest(request);
    void api.redisRead(profile.id, revision, selection.key, selection.cursor, selection.recordHistory, request).then(({ result, history, elapsedMs, cancelled }) => {
      if (history === 'saved') onHistorySaved();
      if (!current) return;
      setReadRun({ historyFailed: history === 'failed', elapsedMs, cancelled });
      if (cancelled) return;
      if ('Ok' in result) setDetail(result.Ok);
      else setReadError(result.Err);
    }).catch((error) => { if (current) setReadError(errorMessage(error)); }).finally(() => {
      request.finish();
      if (current) setKeyRequest(undefined);
    });
    return () => { current = false; void request.stop().catch(() => {}); };
  }, [profile.id, revision, selection, onHistorySaved]);

  function scanPage(cursor: string, pattern: string, recordHistory = true) {
    setPage(undefined);
    setScanError('');
    setScanRun(undefined);
    setScan({ cursor, pattern, recordHistory });
  }

  function inspect(key: RedisBytes, cursor = '0', recordHistory = true) {
    if (recordHistory) setStatus('');
    setDetail(undefined);
    setReadError('');
    setReadRun(undefined);
    setSelection({ key, cursor, recordHistory });
  }

  async function exportBatch(batch: RedisKeyPage | RedisValue, result: Pick<ResultSet, 'columns' | 'rows'>, label: string) {
    if (exporting) return;
    setExporting(true);
    setExportMessage(undefined);
    try {
      if (await api.exportCsv(result)) setExportMessage({ batch, text: '已导出' + label });
    } catch (error) {
      setExportMessage({ batch, text: '导出失败。' + errorMessage(error), failed: true });
    } finally {
      setExporting(false);
    }
  }

  const original = detail?.stringEditable ? detail.rows[0]?.[0] : undefined;
  const deletable = detail && ['string', 'hash', 'list', 'set', 'zset', 'stream'].includes(detail.kind);
  const retryScan = !page && !scanRequest && (scanError || scanRun?.cancelled);
  const retryRead = !detail && !keyRequest && (readError || readRun?.cancelled);
  // 只有 LRANGE 和 ZRANGE 的游标表示行偏移。其他类型保留批内编号。
  const rowOffset = selection && (detail?.kind === 'list' || detail?.kind === 'zset')
    ? BigInt(selection.cursor) : undefined;
  usePaneStatus(exporting || !!draft, reviews.length ? `有 ${reviews.length} 个 Redis 键的写入结果待核对` : undefined);
  return <section className="search-workbench" aria-label="Redis 工作台" hidden={!active}>
    <NativeDirectory key={revision} host={directory} title="键" names={page?.keys.map(display)} selected={page?.keys.findIndex(key => key.encoding === selection?.key.encoding && key.value === selection.key.value)} select={i => { if (page) inspect(page.keys[i]); }}/>
    <form className="search-bar native-header redis-scan" onSubmit={(event) => { event.preventDefault(); scanPage('0', filter); }}>
      <label>匹配键 <input placeholder="session:*" spellCheck={false} value={filter} onChange={(event) => setFilter(event.target.value)} /></label>
      <button className="primary"><Search size={14} aria-hidden="true"/>扫描</button>
      {scanRequest && <CancelReadButton key={scanRequest.queryId} request={scanRequest} label="取消扫描" />}
      <span className="spacer"/><span className="muted">DB {profile.redis?.database}{profile.readOnly && ' · 只读连接'}</span>
      {!profile.readOnly && <select aria-label="新增 Redis 键" value="" onChange={e => {
        const kind = e.target.value;
        if (kind === 'create' || kind === 'hash' || kind === 'set' || kind === 'listAppend' || kind === 'sorted' || kind === 'streamAppend') setDraft({kind});
      }}><option value="" disabled>新增键…</option><option value="create">字符串</option><option value="hash">Hash</option><option value="set">Set</option><option value="listAppend">List</option><option value="sorted">有序集合</option><option value="streamAppend">Stream</option></select>}
    </form>
    <form className="search-bar redis-lookup" onSubmit={(event) => { event.preventDefault(); inspect(lookup); }}>
      <label>键编码 <select value={lookup.encoding} onChange={(event) => {
        setLookup((previous) => ({ ...previous, encoding: event.target.value === 'hex' ? 'hex' : 'utf8' }));
      }}><option value="utf8">UTF-8</option><option value="hex">十六进制</option></select></label>
      <label>键名 <input spellCheck={false} value={lookup.value} onChange={(event) => {
        setLookup((previous) => ({ ...previous, value: event.target.value }));
      }} /></label>
      <button className="bordered">打开指定键</button>
    </form>
    {status && <p className="success" role="status">{status}</p>}
    {reviews.map((item, i) => <div className="redis-review search-bar" key={i} role="status">
      <span>写入结果未知 · {item.target} · {display(item.key)}{revision !== item.revision && ' · 连接已变更，请在原目标核对'}</span>
      {revision === item.revision && <button className="bordered" onClick={() => inspect(item.key)}>重读原键</button>}
      <button onClick={() => setReviews(list => list.filter(entry => entry !== item))}>已核对，关闭提示</button>
    </div>)}
    <div className="workbench-feedback">
      <p ref={scanStatus} tabIndex={-1} role={scanError ? 'alert' : 'status'} className={scanError ? 'error' : undefined}>
        {scanError || (page ? '本批 ' + page.keys.length + ' 个键' : scanRun?.cancelled ? '已取消扫描' : '正在扫描键…')}
        {!!page?.keys.length && (page.nextCursor ? ' · 可继续扫描' : ' · 扫描结束')}
        {scanRun && ' · ' + scanRun.elapsedMs + ' ms'}
      </p>
      {retryScan && <button type="button" className="bordered" onClick={() => {
        scanStatus.current?.focus();
        scanPage(scan.cursor, scan.pattern, scan.recordHistory);
      }}><RefreshCw size={14} aria-hidden="true"/>重试扫描</button>}
      {retryScan && filter === scan.pattern && <span className="muted">保留当前匹配模式和游标。</span>}
    </div>
    {filter !== scan.pattern && <p className="scope-note" role="status">匹配模式已更改，本批仍使用{scan.pattern ? '原模式 ' + JSON.stringify(scan.pattern) : '全部键'}。{retryScan && '重试将沿用原游标。'}</p>}
    {scanRun?.historyFailed && <p role="status">本次扫描的历史记录保存失败。</p>}
    {page && <>
      {!page.keys.length && <div className="native-empty redis-empty" role="status"><strong>{page.nextCursor ? '游标尚未结束，空批次不代表数据库为空' : '扫描结束，本批没有匹配的键'}</strong></div>}
      {!directory && <ul className="search-records" aria-label="Redis 键">
        {page.keys.map((key, index) => <li key={index}><button className="search-document" type="button" onClick={() => inspect(key)}>{display(key)}</button></li>)}
      </ul>}
      <div className="search-bar">
        {page.nextCursor && <button className="bordered" onClick={() => {
          scanStatus.current?.focus();
          scanPage(page.nextCursor!, scan.pattern);
        }}>继续扫描</button>}
        <button className="bordered" disabled={exporting} onClick={() => void exportBatch(page, {
          columns: ['key'],
          rows: page.keys.map((key) => [{ type: 'text', value: JSON.stringify(key) }]),
        }, '本批键')}><Download size={14} aria-hidden="true"/>导出本批键 CSV</button>
        {exportMessage?.batch === page && <span role={exportMessage.failed ? 'alert' : 'status'} className={exportMessage.failed ? 'error' : undefined}>{exportMessage.text}</span>}
      </div>
    </>}
    {selection && <section className="redis-value" aria-label="键详情">
      <div className="search-bar redis-actions">
        <div className="data-name">
          <strong>{display(selection.key)}</strong>
          <CopyValue key={display(selection.key)} label="复制键名" value={selection.key.value}/>
        </div>
        {!keyRequest && (!retryRead || selection.cursor !== '0') && <button onClick={() => inspect(selection.key)}><RefreshCw size={14} aria-hidden="true"/>{selection.cursor === '0' ? '重新读取' : '从头读取'}</button>}
        {keyRequest && <CancelReadButton key={keyRequest.queryId} request={keyRequest} label="取消读键" />}
        {!profile.readOnly && detail?.kind === 'hash' && <button onClick={() => setDraft({ kind: 'hash', key: selection.key })}>新增字段</button>}
        {!profile.readOnly && detail?.kind === 'set' && <button onClick={() => setDraft({ kind: 'set', key: selection.key })}>新增成员</button>}
        {!profile.readOnly && detail?.kind === 'list' && <button onClick={() => setDraft({ kind: 'listAppend', key: selection.key })}>追加元素</button>}
        {!profile.readOnly && detail?.kind === 'zset' && <button onClick={() => setDraft({ kind: 'sorted', key: selection.key })}>新增成员</button>}
        {!profile.readOnly && detail?.kind === 'stream' && <button onClick={() => setDraft({ kind: 'streamAppend', key: selection.key })}>追加条目</button>}
        {!profile.readOnly && detail?.expiry != null && <button onClick={() => setDraft({ kind: 'expiry', key: selection.key, keyType: detail.kind, original: detail.expiry! })}>设置 TTL</button>}
        {!profile.readOnly && detail?.expiry != null && detail.expiry !== '-1' && <button onClick={() => setDraft({ kind: 'expiry', key: selection.key, keyType: detail.kind, original: detail.expiry!, remove: true })}>清除 TTL</button>}
        {!profile.readOnly && original && <button onClick={() => setDraft({ kind: 'update', key: selection.key, original })}>编辑值</button>}
        {!profile.readOnly && (deletable || readError) && <button className="danger" onClick={() => setDraft({ kind: 'delete', key: selection.key, keyType: detail?.kind, original })}><Trash2 size={14} aria-hidden="true"/>删除键</button>}
      </div>
      <div className="workbench-feedback">
        <p ref={readStatus} tabIndex={-1} role={readError ? 'alert' : 'status'} className={readError ? 'error' : undefined}>
          {readError || (detail ? detail.kind + ' · ' + ttlLabel(detail.ttlMs) : readRun?.cancelled ? '已取消读键' : '正在读取键…')}
          {detail && ' · 本批 ' + detail.rows.length + ' 条'}
          {rowOffset !== undefined && !!detail?.rows.length && (detail.rows.length === 1
            ? ` · 第 ${rowOffset + 1n} 项` : ` · 第 ${rowOffset + 1n}–${rowOffset + BigInt(detail.rows.length)} 项`)}
          {readRun && ' · ' + readRun.elapsedMs + ' ms'}
        </p>
        {retryRead && <button type="button" className="bordered" onClick={() => {
          readStatus.current?.focus();
          inspect(selection.key, selection.cursor, selection.recordHistory);
        }}><RefreshCw size={14} aria-hidden="true"/>重试读取本批</button>}
      </div>
      {readRun?.historyFailed && <p role="status">本次读键的历史记录保存失败。</p>}
      {detail && <>
        {detail.rows.length ? <ol className="redis-rows" role="list">{detail.rows.map((row, index) => {
          const rowIndex = (rowOffset ?? 0n) + BigInt(index);
          const position = String(rowIndex + 1n);
          return <li key={index}>
            <span className="redis-position">{position}</span>
            {row.map((cell, column) => <div className="redis-cell" key={column}>
              <small>{cellLabel(detail.kind, column)}{cell.encoding === 'hex' && ' · HEX'}</small>
              <CopyValue label={`复制第 ${position} 项${cellLabel(detail.kind,column)}${cell.encoding === 'hex' ? '（十六进制）' : ''}`} value={cell.value}/><pre tabIndex={0}>{display(cell)}</pre>
            </div>)}
            {!profile.readOnly && detail.kind === 'hash' && row.length === 2 && <div>
              <button aria-label={'编辑字段 ' + display(row[0])} onClick={() => setDraft({ kind: 'hash', key: selection.key, field: row[0], original: row[1] })}>编辑字段</button>
              <button className="danger" aria-label={'删除字段 ' + display(row[0])} onClick={() => setDraft({ kind: 'hash', key: selection.key, field: row[0], original: row[1], remove: true })}>删除字段</button>
            </div>}
            {!profile.readOnly && detail.kind === 'set' && row.length === 1 && <button className="danger" aria-label={'删除成员 ' + display(row[0])} onClick={() => setDraft({ kind: 'set', key: selection.key, member: row[0] })}>删除成员</button>}
            {!profile.readOnly && detail.kind === 'list' && row.length === 1 && <div>
              <button aria-label={`编辑第 ${position} 个元素`} onClick={() => setDraft({ kind: 'listItem', key: selection.key, index: String(rowIndex), original: row[0] })}>编辑元素</button>
              <button className="danger" aria-label={`删除第 ${position} 个元素`} onClick={() => setDraft({ kind: 'listItem', key: selection.key, index: String(rowIndex), original: row[0], remove: true })}>删除元素</button>
            </div>}
            {!profile.readOnly && detail.kind === 'zset' && row.length === 2 && <div>
              <button aria-label={'编辑分数 ' + display(row[0])} onClick={() => setDraft({ kind: 'sorted', key: selection.key, member: row[0], original: row[1].value })}>编辑分数</button>
              <button className="danger" aria-label={'删除成员 ' + display(row[0])} onClick={() => setDraft({ kind: 'sorted', key: selection.key, member: row[0], original: row[1].value, remove: true })}>删除成员</button>
            </div>}
            {!profile.readOnly && detail.kind === 'stream' && row.length > 1 && <button className="danger" aria-label={'删除条目 ' + row[0].value} onClick={() => setDraft({ kind: 'streamDelete', key: selection.key, original: row })}>删除条目</button>}
          </li>;
        })}</ol> : <p role="status">本批没有可展示的值</p>}
        <div className="search-bar">
          {detail.nextCursor && <button className="bordered" onClick={() => {
            readStatus.current?.focus();
            inspect(selection.key, detail.nextCursor!);
          }}>读取下一批值</button>}
          <button className="bordered" disabled={exporting} onClick={() => {
            const key = JSON.stringify(selection.key);
            void exportBatch(detail, {
              columns: ['key', 'type', 'row'],
              rows: detail.rows.map((row) => [
                { type: 'text', value: key },
                { type: 'text', value: detail.kind },
                { type: 'text', value: JSON.stringify(row) },
              ]),
            }, '本批值');
          }}><Download size={14} aria-hidden="true"/>导出本批值 CSV</button>
          {exportMessage?.batch === detail && <span role={exportMessage.failed ? 'alert' : 'status'} className={exportMessage.failed ? 'error' : undefined}>{exportMessage.text}</span>}
        </div>
      </>}
    </section>}
    {draft && <RedisWriteDialog active={active} draft={draft.edit} target={draft.target} profileId={profile.id} revision={draft.revision} stale={draft.revision !== revision} close={() => setDraft(undefined)} review={(key) => {
      setDraft(undefined);
      setStatus('');
      setReviews(list => [{revision:draft.revision, target:draft.target, key}, ...list.filter(item =>
        item.revision !== draft.revision || item.key.encoding !== key.encoding || item.key.value !== key.value)]);
      if (draft.revision !== revision) return;
      scanPage('0', scan.pattern, false);
      inspect(key);
    }} save={async (change) => {
      const outcome = await api.redisWrite(profile.id, draft.revision, change);
      if (outcome === 'unknown') return outcome;
      setDraft(undefined);
      if (draft.revision !== currentRevision.current) {
        setStatus('原目标写入已确认 · ' + draft.target + ' · ' + display(change.key));
        return outcome;
      }
      const deletedField = change.kind === 'hashField' && !change.value;
      const deletedMember = (change.kind === 'setMember' && change.remove) || (change.kind === 'sortedMember' && change.score === undefined);
      const deletedItem = change.kind === 'listItem' && !change.value;
      let text = '键已写入';
      if (change.kind === 'delete') text = '键已删除';
      else if (deletedField) text = '字段已删除';
      else if (deletedMember) text = '成员已删除';
      else if (deletedItem) text = '元素已删除';
      else if (change.kind === 'expiry') text = change.ttlMs ? 'TTL 已设置' : 'TTL 已清除';
      else if (change.kind === 'streamDelete') text = '条目已删除';
      setStatus(text + ' · ' + draft.target + ' · ' + display(change.key));
      scanPage('0', scan.pattern, false);
      if (change.kind === 'delete' || deletedField || deletedMember || deletedItem) { setSelection(undefined); setDetail(undefined); }
      else inspect(change.key, '0', false);
      return outcome;
    }} />}
  </section>;
}

function BytesField({ label, data, disabled, setData }: { label: string; data: RedisBytes; disabled: boolean; setData: (data: RedisBytes) => void }) {
  return <fieldset className="redis-bytes" disabled={disabled}>
    <legend>{label}</legend>
    <label>编码 <select value={data.encoding} onChange={(event) => setData({ ...data, encoding: event.target.value === 'hex' ? 'hex' : 'utf8' })}>
      <option value="utf8">UTF-8</option><option value="hex">十六进制</option>
    </select></label>
    <textarea aria-label={label} rows={3} spellCheck={false} value={data.value} onChange={(event) => setData({ ...data, value: event.target.value })} />
  </fieldset>;
}

function RedisWriteDialog({ active, draft, target, profileId, revision, stale, close, review, save }: {
  active: boolean;
  draft: Draft; target: string; close: () => void;
  profileId: string; revision: string;
  stale: boolean;
  review: (key: RedisBytes) => void; save: (change: RedisChange) => Promise<RedisWriteOutcome>;
}) {
  const { dialog, headingId } = useDraftDialog(active);
  const [key, setKey] = useState(draft.kind === 'create' ? emptyBytes : draft.key ?? emptyBytes);
  const [value, setValue] = useState(draft.kind === 'hash' || draft.kind === 'update' || draft.kind === 'listItem' ? draft.original ?? emptyBytes : emptyBytes);
  const [field, setField] = useState(draft.kind === 'hash' ? draft.field ?? emptyBytes : emptyBytes);
  const [member, setMember] = useState(draft.kind === 'set' || draft.kind === 'sorted' ? draft.member ?? emptyBytes : emptyBytes);
  const [score, setScore] = useState(draft.kind === 'sorted' ? draft.original ?? '' : '');
  const [fields, setFields] = useState<[RedisBytes, RedisBytes][]>([[emptyBytes, emptyBytes]]);
  const [ttl, setTtl] = useState('');
  const content = JSON.stringify([key,value,field,member,score,fields,ttl]);
  const initial = useRef(content);
  async function dismiss() {
    if (!busy && !unknown && (initial.current === content || await confirmAction('放弃编辑', '关闭后将丢弃本次输入。','丢弃并关闭'))) close();
  }
  const [busy, setBusy] = useState(false);
  const [unknown, setUnknown] = useState(false);
  const [error, setError] = useState('');
  const [deletePreview, setDeletePreview] = useState<RedisDeletePreview>();
  const deleteSubmitted = useRef(false);
  const reviewButton = useRef<HTMLButtonElement>(null);
  const removing = draft.kind === 'delete' || draft.kind === 'streamDelete'
    || (draft.kind === 'set' && !!draft.member) || ('remove' in draft && !!draft.remove);
  const newKey = draft.kind === 'create' || !draft.key;
  let heading: string;
  switch (draft.kind) {
    case 'create': heading = '新增字符串键'; break;
    case 'update': heading = '编辑字符串值'; break;
    case 'delete': heading = '删除整个键'; break;
    case 'hash': heading = removing ? '删除 Hash 字段' : newKey ? '新增 Hash 键' : draft.field ? '编辑 Hash 字段' : '新增 Hash 字段'; break;
    case 'set': heading = removing ? '删除 Set 成员' : newKey ? '新增 Set' : '新增 Set 成员'; break;
    case 'listAppend': heading = newKey ? '新增 List' : '追加 List 元素'; break;
    case 'listItem': heading = removing ? '删除 List 元素' : '编辑 List 元素'; break;
    case 'expiry': heading = draft.remove ? '清除 TTL' : '设置 TTL'; break;
    case 'sorted': heading = removing ? '删除有序集合成员' : newKey ? '新增有序集合' : draft.member ? '编辑有序集合分数' : '新增有序集合成员'; break;
    case 'streamAppend': heading = newKey ? '新增 Stream' : '追加 Stream 条目'; break;
    case 'streamDelete': heading = '删除 Stream 条目'; break;
  }
  useEffect(() => { if (active && unknown) reviewButton.current?.focus(); }, [active, unknown]);
  useEffect(() => {
    if (draft.kind !== 'delete' || deleteSubmitted.current) return;
    if (!active || stale || unknown) {
      setDeletePreview(undefined);
      return;
    }
    let current = true;
    let token: string | undefined;
    setError('');
    function cancel(value: string) {
      void api.cancelRedisDelete(value).catch(() => {});
    }
    void api.prepareRedisDelete(profileId, revision, draft.key, draft.keyType, draft.original).then((value) => {
      token = value.token;
      if (current) setDeletePreview(value);
      else cancel(value.token);
    }).catch((error) => { if (current) setError(errorMessage(error)); });
    return () => {
      current = false;
      if (token && !deleteSubmitted.current) cancel(token);
    };
  }, [active, draft, profileId, revision, stale, unknown]);

  async function submit() {
    if (draft.kind === 'delete' && (!deletePreview || deleteSubmitted.current)) return;
    setBusy(true);
    setError('');
    let change: RedisChange;
    switch (draft.kind) {
      case 'create': change = { kind: 'create', key, value, ttlMs: ttl || undefined }; break;
      case 'update': change = { kind: 'update', key, original: draft.original, value }; break;
      case 'delete':
        deleteSubmitted.current = true;
        change = { kind: 'delete', key, token: deletePreview!.token };
        setDeletePreview(undefined);
        break;
      case 'hash': change = { kind: 'hashField', key, field, original: draft.original, value: removing ? undefined : value, newKey }; break;
      case 'set': change = { kind: 'setMember', key, member, remove: removing, newKey }; break;
      case 'listAppend': change = { kind: 'listAppend', key, value, newKey }; break;
      case 'listItem': change = { kind: 'listItem', key, index: draft.index, original: draft.original, value: removing ? undefined : value }; break;
      case 'expiry': change = { kind: 'expiry', key, keyType: draft.keyType, original: draft.original, ttlMs: draft.remove ? undefined : ttl }; break;
      case 'sorted': change = { kind: 'sortedMember', key, member, original: draft.original, score: removing ? undefined : score, newKey }; break;
      case 'streamAppend': change = { kind: 'streamAppend', key, fields, newKey }; break;
      case 'streamDelete': change = { kind: 'streamDelete', key, original: draft.original }; break;
    }
    try { if (await save(change) === 'unknown') setUnknown(true); }
    catch (error) { setError(errorMessage(error)); }
    finally { setBusy(false); }
  }

  return <dialog ref={dialog} className="redis-write-dialog" aria-labelledby={headingId} onCancel={(event) => { event.preventDefault(); void dismiss(); }}>
    <form onSubmit={(event) => { event.preventDefault(); if (active && !busy && !unknown && !stale) void submit(); }}>
      <header className="dialog-header"><h2 id={headingId}>{heading}</h2></header>
      <fieldset className="dialog-fields" disabled={busy || unknown || stale}>
        <p className="data-target">{target}</p>
        {newKey ? <BytesField label="键" data={key} disabled={busy} setData={setKey} /> : <p>目标键 {display(key)}</p>}
        {draft.kind === 'delete' && <>
          <p>将删除整个 {deletePreview?.keyType ?? draft.keyType ?? 'Redis'} 键及其内容。</p>
          {!deletePreview && !busy && !error && !unknown && !stale && <p role="status">正在核对目标键…</p>}
        </>}
        {draft.kind === 'hash' && (draft.field ? <p>字段 {display(field)}</p> : <BytesField label="字段" data={field} disabled={busy} setData={setField} />)}
        {draft.kind === 'listItem' && <p>列表位置 {String(BigInt(draft.index) + 1n)} · 原值 {display(draft.original)}</p>}
        {!removing && (draft.kind === 'create' || draft.kind === 'update' || draft.kind === 'hash' || draft.kind === 'listAppend' || draft.kind === 'listItem') && <BytesField label="值" data={value} disabled={busy} setData={setValue} />}
        {(draft.kind === 'set' || draft.kind === 'sorted') && (draft.member ? <p>成员 {display(member)}</p> : <BytesField label="成员" data={member} disabled={busy} setData={setMember} />)}
        {draft.kind === 'sorted' && (removing ? <p>分数 {draft.original}</p> : <label>分数 <input value={score} disabled={busy} required onChange={(event) => setScore(event.target.value)} /></label>)}
        {draft.kind === 'streamAppend' && <>
          {fields.map(([name, value], index) => <div className="redis-pair" key={index}>
            <BytesField label={'字段 ' + (index + 1)} data={name} disabled={busy} setData={(data) => setFields((previous) => previous.map((pair, i) => i === index ? [data, pair[1]] : pair))} />
            <BytesField label={'字段值 ' + (index + 1)} data={value} disabled={busy} setData={(data) => setFields((previous) => previous.map((pair, i) => i === index ? [pair[0], data] : pair))} />
            {fields.length > 1 && <button type="button" disabled={busy} onClick={() => setFields((previous) => previous.filter((_, i) => i !== index))}>移除字段 {index + 1}</button>}
          </div>)}
          <button type="button" disabled={busy || fields.length >= 100} onClick={() => setFields((previous) => [...previous, [emptyBytes, emptyBytes]])}><Plus size={14} aria-hidden="true"/>添加字段</button>
        </>}
        {draft.kind === 'streamDelete' && <p>条目 ID {draft.original[0].value}</p>}
        {draft.kind === 'create' && <label>TTL 毫秒（可选） <input inputMode="numeric" pattern="[0-9]+" value={ttl} disabled={busy} onChange={(event) => setTtl(event.target.value)} /></label>}
        {draft.kind === 'expiry' && !draft.remove && <label>TTL 毫秒 <input inputMode="numeric" pattern="[0-9]+" required value={ttl} disabled={busy} onChange={(event) => setTtl(event.target.value)} /></label>}
        {error && <p className="error" role="alert">{error}</p>}
      </fieldset>
      {stale && <p className="result-notice error" role="alert">连接配置已更改。此草稿对应上方的原目标。</p>}
      {unknown && <p className="result-notice error" role="alert">Redis 写入结果未知，请核对原目标键。关闭此窗口会清除本次输入。</p>}
      <footer className="dialog-footer">
        {unknown ? <button ref={reviewButton} type="button" className="primary" onClick={() => review(key)}>{stale ? '关闭核对' : '关闭并重新读取'}</button> : <>
          <button type="button" autoFocus={removing} onClick={() => void dismiss()} disabled={busy}>取消</button>
          <button className={removing ? 'danger bordered' : 'primary'} disabled={busy || stale || (draft.kind === 'delete' && !deletePreview)}>{busy ? '正在提交…' : removing ? '确认删除' : '提交写入'}</button>
        </>}
      </footer>
    </form>
  </dialog>;
}
