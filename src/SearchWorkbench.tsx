import { memo, useEffect, useMemo, useRef, useState } from 'react';
import { api, createReadRequest, type ObjectColumn, type Profile, type ReadRequest, type SearchIndex, type SearchPage, type SearchQuery, type SearchTask, type SearchWrite } from './api';
import { CancelReadButton } from './CancelReadButton';
import { SearchInput } from './SearchInput';
import { jobLogPending, jobSummary } from './jobSummary';
import { useDraftDialog } from './useDraftDialog';
import { acceptTask, isPolling, updateTask, type WriteTarget, type WriteTask } from './searchTasks';
import { AlertTriangle, ChevronDown, ChevronRight, Download, History, Inbox, Plus, RefreshCw, Search, Send, X } from 'lucide-react';
import { NativeDirectory } from './NativeDirectory';
import { CopyValue, MessageRecords, ReadTimer, RocketComposer } from './MessageRecords';
import { confirmAction } from './confirmAction';
import type { PublishReceipt } from './api';
import { usePaneStatus } from './workspaceTabs';
import { useTargetName } from './preferences';
import { recordFields, recordSummary } from './recordFields';
import { errorMessage } from './errorMessage';

type RecordsPage = SearchPage<string> & { elapsedMs?: number };
const JOB_ACTIONS = { start: '启用调度', stop: '暂停调度', trigger: '触发一次' } as const;
type JobAction = import('./api').JobAction;
type Draft = WriteTarget & { kind: 'add' | 'edit' | 'delete' | 'view'; action?: JobAction; original?: string; needsPrimaryKey?: boolean; collectionRevision?: string };
type TriggerReceipt = WriteTarget & { id: string; group?: number; submitted: Date; unknown: boolean };

const PAGE_SIZE = 50;
const MAX_LOG_CHECKS = 10;
const TASK_LABELS: Record<SearchTask['status'], string> = {
  enqueued: '排队中', processing: '处理中', succeeded: '已完成', failed: '失败', canceled: '已取消',
};
const taskTime = new Intl.DateTimeFormat(undefined, {
  year: 'numeric', month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit', fractionalSecondDigits: 3,
});

function messageAddress(document: string, field: 'name' | 'partition' | 'queue') {
  try {
    const value = JSON.parse(document)?.[field];
    if (field === 'partition' && Number.isInteger(value) && value >= 0) return String(value);
    if (typeof value === 'string' && value.trim() && !/[\r\n]/.test(value)) return value;
  } catch {
    // A row without a usable address is still available in the detail view.
  }
}

export function SearchWorkbench({ profile, active, catalogRevision, onHistorySaved, directory }: {
  directory?: HTMLElement | null;
  profile: Profile; active: boolean; catalogRevision: number; onHistorySaved: () => void;
}) {
  const [indexOffset, setIndexOffset] = useState(0);
  const [indexResult, setIndexResult] = useState<{ revision: string; page: SearchPage<SearchIndex> }>();
  const [indexError, setIndexError] = useState('');
  const [index, setIndex] = useState('');
  const [recordOffset, setRecordOffset] = useState(0);
  const [recordResult, setRecordResult] = useState<{ revision: string; page: RecordsPage }>();
  const [recordError, setRecordError] = useState('');
  const [recordCancelled, setRecordCancelled] = useState(false);
  const [searchRequestInProgress, setSearchRequestInProgress] = useState<ReadRequest>();
  const [historyFailed, setHistoryFailed] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [exportMessage, setExportMessage] = useState<{ page: RecordsPage; text: string; failed?: boolean }>();
  const [text, setText] = useState('');
  const [filter, setFilter] = useState('');
  const catalogControls = useRef<HTMLElement>(null);
  const recordControls = useRef<HTMLDivElement>(null);
  const addressInput = useRef<HTMLInputElement>(null);
  const positionInput = useRef<HTMLInputElement>(null);
  const [sample, setSample] = useState<{
    scope: string; request?: ReadRequest; page?: RecordsPage;
    error?: string; cancelled?: boolean; historyFailed?: boolean;
  }>();
  const [query, setQuery] = useState<Pick<SearchQuery, 'text' | 'filter'>>();
  const queryChanged = query && (text !== query.text || (filter.trim() || undefined) !== query.filter);
  const [revision, setRevision] = useState(0);
  const [catalogRetry, setCatalogRetry] = useState(0);
  const [recordRetry, setRecordRetry] = useState(0);
  const [draft, setDraft] = useState<Draft>();
  const [published, setPublished] = useState<{ revision: string; index: string; destination: string; time: Date; receipt?: PublishReceipt | null }>();
  const [view, setView] = useState<'catalog' | 'messages' | 'fields'>('catalog');
  const [receipts, setReceipts] = useState<TriggerReceipt[]>([]);
  const [logChecks, setLogChecks] = useState<number>();
  const [logCheckError, setLogCheckError] = useState('');
  const configRead = useRef<ReadRequest | undefined>(undefined);
  const [configPending, setConfigPending] = useState<ReadRequest>();
  const [configError, setConfigError] = useState('');
  const [tasks, setTasks] = useState<WriteTask[]>([]);
  const target = profile.meilisearch!;
  const targetName = useTargetName(profile);
  const isMeili = !target.engine || target.engine === 'meilisearch';
  const isElastic = target.engine === 'elasticsearch' || target.engine === 'opensearch';
  const isChroma = target.engine === 'chroma';
  const isQdrant = target.engine === 'qdrant';
  const isWeaviate = target.engine === 'weaviate';
  const isEtcd = target.engine === 'etcd';
  const isMongo = target.engine === 'mongodb';
  const isZooKeeper = target.engine === 'zookeeper';
  const isNacos = target.engine === 'nacos';
  const isXxlJob = target.engine === 'xxljob';
  const isMqtt = target.engine === 'mqtt';
  const isKafka = target.engine === 'kafka';
  const isPulsar = target.engine === 'pulsar';
  const isRocket = target.engine === 'rocketmq';
  const queueReading = isPulsar || isRocket;
  const partitioned = isKafka || queueReading;
  const messaging = isMqtt || partitioned;
  const isRabbitMq = target.engine === 'rabbitmq';
  const rabbitQueue = isRabbitMq && index === '队列';
  const addressField = rabbitQueue ? 'name' : isRocket ? 'queue' : partitioned ? 'partition' : undefined;
  const messageTarget = isMqtt ? text || target.namespace || '' : rabbitQueue ? text : text.trim();
  const offsetValid = (s: string) => /^\d{1,19}$/.test(s) && BigInt(s) <= 9223372036854775807n;
  const canSample = !sample?.request && !!messageTarget && (isMqtt || !!messageTarget.trim())
    && (!rabbitQueue || !profile.readOnly) && (!isRocket || offsetValid(filter.trim()));
  const admin = isNacos || isXxlJob;
  const jobTasks = isXxlJob && index === '任务';
  const jobLogs = isXxlJob && index === '执行日志';
  const directoryLabel = partitioned ? (isRocket ? '队列' : '分区') : isRabbitMq ? (rabbitQueue ? '队列' : '交换机') : isNacos ? '配置' : isXxlJob ? (jobLogs ? '日志' : jobTasks ? '任务' : '执行器') : isZooKeeper ? '节点' : isEtcd ? '键值' : '文档';
  const start = filter.trim() || undefined;
  const position = isPulsar ? start || 'earliest' : start ? '偏移 ' + start : '末尾最多 ' + PAGE_SIZE + ' 个偏移';
  // 同一主题可修改取样条件，已返回的结果始终标出请求提交时的位置。
  const sampleScope = partitioned ? `${directoryLabel} ${JSON.stringify(messageTarget)} · ${position}`
    : (rabbitQueue ? '队列 ' : '订阅主题 ') + JSON.stringify(messageTarget);
  const showingSample = !partitioned || view === 'messages' ? sample : undefined;
  const recordLabel = showingSample || isMqtt ? '消息' : directoryLabel;
  const isVector = isQdrant || isChroma || isWeaviate || target.engine === 'milvus';
  const usesCollections = isVector || isMongo;
  const catalogLabel = isMqtt ? '订阅' : partitioned ? '主题' : isNacos ? '命名空间' : isXxlJob || isRabbitMq ? '类别' : isZooKeeper ? '根节点' : isEtcd ? '键空间' : usesCollections ? '集合' : '索引';
  const connectionRevision = profile.searchRevision ?? '';
  const [displayRevision, setDisplayRevision] = useState(connectionRevision);
  const indexes = indexResult?.revision === connectionRevision ? indexResult.page : undefined;
  const catalog = recordResult?.revision === connectionRevision ? recordResult.page : undefined;
  const records = partitioned && view === 'fields' ? undefined : showingSample || partitioned && view === 'messages' ? showingSample?.page : catalog;
  const receipt = published?.revision === connectionRevision && published.index === index ? published.receipt : undefined;
  const canFill = isRocket && receipt?.queue && receipt.offset && offsetValid(receipt.offset)
    && catalog?.results.some(row => messageAddress(row,'queue') === receipt.queue);
  const details = indexes?.results.find(({ uid }) => uid === index);
  const activeTask = tasks.find((item) => item.revision === connectionRevision);
  const checkingTask = isPolling(activeTask);
  const canWrite = !!connectionRevision && !profile.readOnly && !checkingTask && !activeTask?.error && !!details && !jobLogs && !rabbitQueue;
  usePaneStatus(exporting || !!draft, tasks.some(t => t.error || isPolling(t)) || receipts.length ? '有待复查的任务，关闭将清除任务提示' : sample?.request ? '仍在取样，关闭仅停止客户端等待' : undefined);

  if (displayRevision !== connectionRevision) {
    setDisplayRevision(connectionRevision);
    setIndexOffset(0);
    setIndexResult(undefined);
    setIndexError('');
    selectIndex('');
    setRecordError('');
  }

  useEffect(() => {
    let current = true;
    setIndexResult(undefined);
    setIndexError('');
    void api.searchIndexes(profile.id, connectionRevision, indexOffset).then((page) => {
      if (current) setIndexResult({ revision: connectionRevision, page });
    })
      .catch((error) => { if (current) setIndexError(errorMessage(error)); });
    return () => { current = false; };
  }, [profile.id, connectionRevision, indexOffset, revision, catalogRevision, catalogRetry]);

  useEffect(() => {
    let current = true;
    setRecordResult(undefined);
    setRecordError('');
    setRecordCancelled(false);
    setHistoryFailed(false);
    setExportMessage(undefined);
    if (!index || isMqtt) { setSearchRequestInProgress(undefined); return; }
    const pending = createReadRequest();
    setSearchRequestInProgress(pending);
    const request = query
      ? api.searchRecords(profile.id, connectionRevision, index, { ...query, offset: recordOffset, limit: PAGE_SIZE }, pending)
      : api.searchDocuments(profile.id, connectionRevision, index, recordOffset, pending);
    void request.then(({ result, history, elapsedMs, cancelled }) => {
      if (history === 'saved') onHistorySaved();
      if (!current) return;
      setHistoryFailed(history === 'failed');
      if (cancelled) { setRecordCancelled(true); return; }
      if ('Err' in result) throw new Error(result.Err);
      const page = result.Ok;
      setRecordResult({ revision: connectionRevision, page: 'hits' in page
        ? { results: page.hits, offset: page.offset, limit: page.limit, total: page.estimatedTotalHits, elapsedMs }
        : page });
    })
      .catch((error) => { if (current) setRecordError(errorMessage(error)); })
      .finally(() => {
        pending.finish();
        if (current) setSearchRequestInProgress(undefined);
      });
    return () => {
      current = false;
      void pending.stop().catch(() => {});
    };
  }, [profile.id, connectionRevision, index, isMqtt, query, recordOffset, revision, catalogRevision, recordRetry, onHistorySaved]);

  const logJobId = jobLogs && recordOffset === 0 ? query?.text.trim() : undefined;
  const checkingLogs = active && !!logJobId && logChecks !== undefined && logChecks < MAX_LOG_CHECKS
    && !!records && !searchRequestInProgress;
  useEffect(() => {
    if (!checkingLogs || !logJobId) return;
    let current = true;
    const request = createReadRequest();
    const timer = window.setTimeout(async () => {
      const start = performance.now();
      try {
        const page = await api.refreshJobLogs(profile.id, connectionRevision, logJobId, request);
        if (!current || !page) return;
        const { hits, offset, limit, estimatedTotalHits } = page;
        setRecordResult({ revision: connectionRevision, page: {
          results: hits, offset, limit, total: estimatedTotalHits, elapsedMs: Math.round(performance.now() - start),
        } });
        const waiting = !hits.length || hits.some(jobLogPending);
        setLogChecks(count => waiting && count !== undefined ? count + 1 : undefined);
      } catch (error) {
        if (current) {
          setLogChecks(undefined);
          setLogCheckError(errorMessage(error));
        }
      } finally {
        request.finish();
      }
    }, 1000);
    return () => {
      current = false;
      window.clearTimeout(timer);
      void request.stop().catch(() => {});
    };
  }, [checkingLogs, logChecks, logJobId, profile.id, connectionRevision, query, revision, catalogRevision]);

  const taskUid = activeTask?.uid;
  const taskIndex = activeTask?.index;
  useEffect(() => {
    if (!checkingTask || !taskUid || !taskIndex) return;
    const key = { revision: connectionRevision, index: taskIndex, uid: taskUid };
    let current = true;
    let timer: number;
    let attempts = 0;
    async function check() {
      try {
        const result = await api.searchTask(profile.id, key.revision, key.index, key.uid);
        if (!current) return;
        setTasks((items) => updateTask(items, key, { result }));
        if (result.status === 'succeeded') setRevision((value) => value + 1);
        if (result.status === 'enqueued' || result.status === 'processing') {
          if (++attempts < 30) timer = window.setTimeout(() => void check(), 1000);
          else setTasks((items) => updateTask(items, key, { error: '任务仍在运行，请稍后复查。' }));
        }
      } catch (error) {
        if (current) setTasks((items) => updateTask(items, key, { error: errorMessage(error) || '读取任务状态失败' }));
      }
    }
    void check();
    return () => { current = false; window.clearTimeout(timer); };
  }, [profile.id, connectionRevision, taskIndex, taskUid, checkingTask]);

  function openDraft(input: Pick<Draft, 'kind' | 'original' | 'needsPrimaryKey' | 'action'>) {
    cancelConfigRead();
    if (input.kind === 'add') setPublished(undefined);
    setDraft({ ...input, name: targetName, index, revision: connectionRevision, endpoint: target.endpoint,
      collectionRevision: isMongo && input.kind === 'add' ? details?.createdAt : undefined });
  }

  function cancelConfigRead() {
    const pending = configRead.current;
    configRead.current = undefined;
    void pending?.stop().catch(() => {});
    setConfigPending(undefined);
    setConfigError('');
  }

  useEffect(() => cancelConfigRead, [profile.id, connectionRevision, index, records, active]);

  async function openRow(kind: 'view' | 'edit' | 'delete', original: string) {
    if (!isNacos) return openDraft({ kind, original });
    cancelConfigRead();
    const request = createReadRequest();
    configRead.current = request;
    setConfigPending(request);
    try {
      const { group, dataId } = JSON.parse(original);
      if (typeof group !== 'string' || !group || group.includes('/') || typeof dataId !== 'string' || !dataId) {
        throw new Error('配置组或 Data ID 无效，请刷新列表');
      }
      const run = await api.searchDocument(profile.id, connectionRevision, index, group + '/' + dataId, request);
      if (run.history === 'saved') onHistorySaved();
      if (configRead.current !== request) return;
      setHistoryFailed(run.history === 'failed');
      if (run.cancelled) return;
      if ('Err' in run.result) setConfigError(run.result.Err);
      else openDraft({ kind, original: run.result.Ok });
    } catch (error) {
      if (configRead.current === request) setConfigError(errorMessage(error));
    } finally {
      request.finish();
      if (configRead.current === request) {
        configRead.current = undefined;
        setConfigPending(undefined);
      }
    }
  }

  const sampleRequest = sample?.request;
  useEffect(() => () => { void sampleRequest?.stop().catch(() => {}); }, [sampleRequest]);

  async function sampleMessages() {
    if (!canSample || !(rabbitQueue || messaging)) return;
    const scope = sampleScope;
    const request = createReadRequest();
    setView('messages');
    setSample({ scope, request });
    try {
      const { result, elapsedMs, history, cancelled } = await api.searchRecords(profile.id, connectionRevision, index,
        { text: messageTarget, filter: rabbitQueue ? 'sample' : start, offset: 0, limit: PAGE_SIZE }, request);
      if (history === 'saved') onHistorySaved();
      setSample((current) => {
        if (current?.request !== request) return current;
        const completed = { scope, historyFailed: history === 'failed' };
        if (cancelled) return { ...completed, cancelled };
        if ('Err' in result) return { ...completed, error: result.Err };
        const { hits, offset, limit, estimatedTotalHits } = result.Ok;
        return { ...completed, page: { results: hits, offset, limit, total: estimatedTotalHits, elapsedMs } };
      });
    } catch (error) {
      setSample((current) => current?.request === request ? { scope, error: errorMessage(error) } : current);
    } finally {
      request.finish();
    }
  }

  async function exportPage() {
    if (!records || exporting) return;
    setExporting(true);
    setExportMessage(undefined);
    try {
      const saved = await api.exportCsv({
        columns: ['document'],
        rows: records.results.map((document) => [{ type: 'text', value: document }]),
      });
      if (saved) setExportMessage({ page: records, text: '已导出当前' + recordLabel + '页' });
    } catch (error) {
      setExportMessage({ page: records, text: '导出失败。' + errorMessage(error), failed: true });
    } finally {
      setExporting(false);
    }
  }

  function selectIndex(uid: string) {
    setView('catalog');
    setPublished(undefined);
    setSample(undefined);
    setLogChecks(undefined);
    setLogCheckError('');
    setIndex(uid);
    setRecordOffset(0);
    setText('');
    setFilter('');
    setQuery(undefined);
    setRecordResult(undefined);
  }

  function fillAddress(address: string, offset?: string) {
    changeAddress(address);
    if (offset !== undefined) setFilter(offset);
    (positionInput.current ?? addressInput.current)?.focus();
  }

  function changeAddress(address: string) {
    if ((isRocket || isKafka) && address !== text) setFilter('');
    setText(address);
  }

  function readPage(offset: number) {
    recordControls.current?.focus();
    if (offset === recordOffset) setRecordRetry(value => value + 1);
    else setRecordOffset(offset);
  }

  return <section className={'search-workbench' + (partitioned ? ' message-workbench' : '')} hidden={!active} aria-label="搜索工作台">
    <NativeDirectory key={connectionRevision} host={directory} title={catalogLabel} names={indexes?.results.map(({ uid }) => uid)}
      selected={indexes?.results.findIndex(item => item.uid === index)} select={i => { if (indexes && index !== indexes.results[i].uid) selectIndex(indexes.results[i].uid); }}>
      {partitioned && addressField && recordResult?.revision === connectionRevision && recordResult.page.results.map(row => {
        const address = messageAddress(row, addressField);
        return address && <button className="directory-child" key={address} title={address} aria-pressed={text === address} onClick={() => fillAddress(address)}><span>{directoryLabel} · {address}</span></button>;
      })}
    </NativeDirectory>
    <header className="search-bar native-header" ref={catalogControls} tabIndex={-1} role="group" aria-label={catalogLabel + '目录操作'}>
      <label>{catalogLabel} <select value={details?.uid ?? ''} disabled={!indexes?.results.length} onChange={(event) => selectIndex(event.target.value)}>
        <option value="">选择{catalogLabel}</option>
        {indexes?.results.map(({ uid }) => <option key={uid} value={uid}>{uid}</option>)}
      </select></label>
      {isXxlJob && target.namespace && <span>执行器组 {target.namespace}</span>}
      {!isEtcd && !isZooKeeper && !isXxlJob && !isRabbitMq && !isMqtt && (indexOffset > 0 || (indexes?.total ?? 0) > PAGE_SIZE) && <>
        <button disabled={!indexes || indexOffset === 0} onClick={() => { selectIndex(''); setIndexOffset(Math.max(0, indexOffset - PAGE_SIZE)); }}>上一页{catalogLabel}</button>
        <button disabled={!indexes || indexOffset + PAGE_SIZE >= indexes.total} onClick={() => { selectIndex(''); setIndexOffset(indexOffset + PAGE_SIZE); }}>下一页{catalogLabel}</button>
      </>}
      <button onClick={() => { setView('catalog'); setSample(undefined); setRevision((value) => value + 1); }}><RefreshCw size={14}/>刷新</button>
      {profile.readOnly && <span>只读连接</span>}
      {partitioned && <><span className="spacer"/><span className="muted">{isRocket ? target.database ? 'Proxy' : 'Broker 直连' : isKafka ? 'Kafka' : 'Pulsar'}</span>
        {!profile.readOnly && <button className="bordered" disabled={!canWrite} onClick={() => openDraft({kind:'add'})}><Send size={14}/>发布消息</button>}</>}
    </header>
    {!indexes && <div className="workbench-feedback"><p role={indexError ? 'alert' : 'status'} className={indexError ? 'error' : undefined}>{indexError || '正在读取' + catalogLabel + '…'}</p>
      {indexError && <button type="button" className="bordered" onClick={() => {
        catalogControls.current?.focus();
        setCatalogRetry(value => value + 1);
      }}><RefreshCw size={14} aria-hidden="true"/>重试读取{catalogLabel}</button>}</div>}
    {indexes && !indexes.results.length && <div className="native-empty" role="status"><Inbox size={22} aria-hidden="true"/><strong>暂无{catalogLabel}</strong></div>}
    {indexes?.results.length && !index ? <div className="native-empty"><Inbox size={22} aria-hidden="true"/><strong>未选择{catalogLabel}</strong></div> : null}
    {index && <div className="native-heading">
      <div className="data-name"><strong>{index}</strong><CopyValue key={index} label={'复制' + catalogLabel + '名称'} value={index}/></div>
      {details && !isEtcd && !isZooKeeper && !admin && !isRabbitMq && !messaging && <span className="document-key">{details.primaryKey ? '文档主键 · ' + details.primaryKey : '索引尚未定义文档主键'}</span>}
    </div>}
    {published && published.revision === connectionRevision && published.index === index &&
      <div role="status" className="publish-receipt"><div>{published.time.toLocaleTimeString()} · 服务端已确认发布{!isRocket && ' · ' + published.destination}
        {isRocket && (receipt?.queue && receipt.offset ? ` · 队列 ${receipt.queue} · 偏移 ${receipt.offset}` : ' · 未取得可信的实际队列和偏移')}
        {receipt?.messageId && <div>{isRocket ? '回执消息 ID' : '消息 ID'} · <span className="receipt-id">{receipt.messageId}</span></div>}</div>
        {canFill && <button type="button" disabled={!!sampleRequest} onClick={() => fillAddress(receipt.queue!,receipt.offset)}>填入取样条件</button>}
        <button className="icon" aria-label="关闭发布回执" onClick={() => setPublished(undefined)}><X size={14}/></button></div>}
    {receipts.length > 0 && <div className="job-receipts" aria-live="polite">
      {receipts.map((receipt) => <div className="search-bar" key={receipt.submitted.getTime()}>
      <span>{receipt.submitted.toLocaleString()} · {receipt.name} · {receipt.endpoint}
        {receipt.group && ' · 执行器组 ' + receipt.group} · 任务 {receipt.id} · {receipt.unknown ? '受理状态未知，请核对后再操作' : '已受理，执行结果待确认'}</span>
      {receipt.revision === connectionRevision && isXxlJob ? <button type="button" onClick={() => {
        selectIndex('执行日志');
        setText(receipt.id);
        setQuery({ text: receipt.id });
        setLogChecks(0);
      }}><History size={15} />查看任务历史日志</button> : <span>连接配置已更改，请在原调度中心核对。</span>}
      <button type="button" className="icon" title="关闭本次触发提示" aria-label={'关闭任务 ' + receipt.id + ' 的本次触发提示'}
        onClick={() => setReceipts((items) => items.filter((item) => item !== receipt))}><X size={15} /></button>
      </div>)}
    </div>}
    {tasks.map((task) => <div className="search-bar" role="status" key={task.revision}>
      <span><time dateTime={task.submitted.toISOString()}>{taskTime.format(task.submitted)}</time> · {task.name} · {task.endpoint} · {task.index} · 任务 {task.uid} · {task.result ? TASK_LABELS[task.result.status] : '已受理'}
        {task.result?.error && ' · ' + task.result.error.code}
        {task.result?.status === 'succeeded' && task.result.affected !== null && ' · 影响 ' + task.result.affected + ' 条'}
        {task.error && ' · ' + task.error}
        {task !== activeTask && ' · 连接配置已更改，请在原服务核对任务。'}</span>
      {task === activeTask && task.error && <button onClick={() => setTasks((items) => updateTask(items, task, { error: undefined }))}>复查任务</button>}
      {(task !== activeTask || task.error) && <button type="button" className="icon" title="关闭任务提示"
        aria-label={'关闭 ' + taskTime.format(task.submitted) + ' 提交的 ' + task.index + ' 任务 ' + task.uid + ' 的提示'}
        onClick={() => setTasks((items) => items.filter((item) => item !== task))}><X size={15} /></button>}
    </div>)}
    {index && <>
      <form className={'search-bar' + (partitioned ? ' sample-bar' : ' record-query')} onSubmit={(event) => {
        event.preventDefault();
        if (messaging) return void sampleMessages();
        setSample(undefined);
        setLogChecks(undefined);
        setLogCheckError('');
        setRecordOffset(0);
        setQuery({ text, filter: filter.trim() || undefined });
      }}>
        {!isMongo && <label>{isMqtt ? '订阅主题' : isKafka ? '分区编号' : isPulsar ? '分区地址' : isRocket ? '队列（Broker/编号）' : isRabbitMq ? (rabbitQueue ? '队列名称' : '交换机名称') : isNacos ? '配置 Data ID' : isXxlJob ? (jobLogs ? '任务 ID' : '名称') : isZooKeeper ? '父节点路径' : isEtcd ? '键前缀' : isVector ? '向量查询（JSON）' : '搜索'} <input ref={addressInput} required={queueReading} value={text} onChange={(event) => changeAddress(event.target.value)} placeholder={isRocket ? 'broker-a/0' : isMqtt ? target.namespace : isZooKeeper ? index : isEtcd ? 'UTF-8 文本或 hex: 前缀' : isVector ? '{"vector":[0.1,0.2]}' : undefined} /></label>}
        {!isEtcd && !isZooKeeper && !isXxlJob && !isRabbitMq && !isMqtt && <label>{isKafka ? '起始偏移（可选）' : isPulsar ? '取样起点（earliest 或 latest）' : isRocket ? '起始偏移' : isNacos ? '配置组' : isMongo ? '过滤条件（Extended JSON）' : isElastic || isChroma || isQdrant || isWeaviate ? '过滤条件（JSON）' : '过滤表达式'} <input ref={positionInput} placeholder={isRocket ? '例如 0' : undefined} inputMode={isRocket ? 'numeric' : undefined} required={isRocket} value={filter} onChange={(event) => setFilter(event.target.value)} /></label>}
        {!(partitioned && sampleRequest) && <button className="primary" type="submit" disabled={messaging && !canSample}>{!messaging && <Search size={14} aria-hidden="true"/>}{isMqtt ? '取样 3 秒' : partitioned ? '读取消息' : isEtcd ? '扫描键' : isZooKeeper ? '浏览子节点' : '搜索' + directoryLabel}</button>}
        {!sample && searchRequestInProgress && <CancelReadButton key={searchRequestInProgress.queryId} request={searchRequestInProgress} label={query ? '取消搜索' : '取消浏览'} />}
        {!isMqtt && !partitioned && <button type="button" disabled={!query && !recordCancelled && !sample} onClick={() => {
          setSample(undefined);
          setRecordOffset(0);
          if (query) setQuery(undefined);
          else if (recordOffset === 0) setRevision((value) => value + 1);
        }}>浏览全部</button>}
        {rabbitQueue && !profile.readOnly && <button type="button" className="bordered" disabled={!canSample}
          onClick={() => void sampleMessages()}>取样并重新入队</button>}
        {sampleRequest && <div className="sample-progress" key={sampleRequest.queryId}>
          <ReadTimer/><CancelReadButton request={sampleRequest} label={partitioned ? '停止等待' : '取消取样'} />
        </div>}
        {!profile.readOnly && !jobLogs && !rabbitQueue && !partitioned && <button type="button" className="bordered" disabled={!canWrite} onClick={() => openDraft({ kind: 'add', needsPrimaryKey: isMeili && !details?.primaryKey })}>
          {isRabbitMq || messaging ? <><Send size={14} aria-hidden="true"/>发布消息</> : <><Plus size={14} aria-hidden="true"/>{isEtcd ? '新增键' : '新增' + recordLabel}</>}
        </button>}
      </form>
      {rabbitQueue && !profile.readOnly && <p>载荷超过 50,000 字节将截断。重新入队可能改变顺序和重投标记。</p>}
      {isMqtt && <p>{target.namespace && <>默认主题 {JSON.stringify(target.namespace)} · </>}QoS 0 · 3 秒 · 最多 {PAGE_SIZE} 条 / 8 MiB</p>}
      {isRocket && <aside className="sample-risk" aria-label="RocketMQ 取样影响提示"><AlertTriangle size={15}/><span><strong>取样影响</strong> · {target.database ? 'Proxy 即时拉取' : '直连空队列可能等待约 20 秒'} · 最多 {PAGE_SIZE} 条 · 不提交消费偏移。Broker 可能记录处理中消息并创建重试主题。</span></aside>}
      {isRocket && filter.trim() && !offsetValid(filter.trim()) && <p role="alert" className="error">请输入 0 到 9223372036854775807 之间的整数偏移。</p>}
      {partitioned && <nav className="view-switch" aria-label="消息视图">
        <button aria-pressed={view === 'catalog'} onClick={() => setView('catalog')}>{directoryLabel}{catalog && ' · ' + catalog.total}</button>
        <button aria-pressed={view === 'messages'} onClick={() => setView('messages')}>取样消息{sample?.page && ' · ' + sample.page.results.length}</button>
        <button aria-pressed={view === 'fields'} onClick={() => setView('fields')}>字段结构</button>
      </nav>}
      {!isMeili && (!partitioned || view === 'fields') && <SearchFields inline={partitioned} rocket={isRocket}
        message={messaging || rabbitQueue} sample={sample?.page} scope={sample?.scope} key={JSON.stringify(['fields', connectionRevision, index, revision])} connection={profile.id} revision={connectionRevision} index={index} />}
      {!messaging && <DocumentLookup key={JSON.stringify(['lookup', connectionRevision, index, revision])}
        connectionId={profile.id} revision={connectionRevision} index={index}
        isMeili={isMeili} isEtcd={isEtcd} isZooKeeper={isZooKeeper} recordLabel={directoryLabel} keyLabel={isRabbitMq ? (rabbitQueue ? '队列名称' : '交换机名称') : isNacos ? '配置组/Data ID' : isXxlJob ? recordLabel + ' ID' : undefined}
        canWrite={canWrite && !!details?.primaryKey && !isRabbitMq} openDraft={openDraft} onHistorySaved={onHistorySaved} />}
      {partitioned && view === 'messages' && !sample && <div className="native-empty"><Inbox size={22} aria-hidden="true"/><strong>尚未取样</strong></div>}
      {showingSample && !showingSample.page && <p role={showingSample.error ? 'alert' : 'status'} className={showingSample.error ? 'error' : undefined}>
        {showingSample.scope} · {showingSample.cancelled ? (rabbitQueue ? '已取消取样，服务端可能已重新入队' : partitioned ? '已停止等待，服务端可能仍在处理' : '已取消取样') : showingSample.error || '正在取样…'}
      </p>}
      {showingSample?.error && <button type="button" className="bordered" onClick={() => addressInput.current?.focus()}>检查取样条件</button>}
      {!showingSample && queryChanged && <p className="scope-note" role="status">条件已更改，{recordError || recordCancelled ? '重试将使用上次提交的条件。' : '当前列表仍按上次提交的条件读取。'}</p>}
      {(showingSample ? showingSample.historyFailed : historyFailed) && <p role="status">本次{showingSample ? '取样' : '搜索'}的历史记录保存失败。</p>}
      {records && jobLogs && query?.text.trim() && <div className="search-bar">
        <span role="status">任务 {query.text.trim()} 的历史日志 · 请按调度时间和日志 ID 核对本次执行</span>
        {logJobId && (checkingLogs
          ? <button type="button" onClick={() => setLogChecks(undefined)}>停止自动复查</button>
          : <button type="button" onClick={() => { setLogCheckError(''); setLogChecks(0); }}>复查执行状态</button>)}
        {logJobId && logChecks === MAX_LOG_CHECKS && <span role="status">自动复查已结束，稍后可再次复查。</span>}
        {logJobId && logCheckError && <span role="alert" className="error">复查失败，保留上次结果。{logCheckError}</span>}
      </div>}
      {(records || (!isMqtt && !showingSample && (!partitioned || view === 'catalog'))) && <div ref={recordControls} tabIndex={-1}
        role="group" aria-label={recordLabel + '读取状态'} className={records ? 'search-bar record-controls' : 'workbench-feedback'}>
        {!records ? <>
          <p role={recordError ? 'alert' : 'status'} className={recordError ? 'error' : undefined}>{recordError || (recordCancelled ? '已取消读取' : '正在读取' + directoryLabel + '…')}{recordOffset > 0 && ' · 从第 ' + (recordOffset + 1) + ' 条开始'}</p>
          {(recordError || recordCancelled) && <button type="button" className="bordered" onClick={() => readPage(recordOffset)}><RefreshCw size={14} aria-hidden="true"/>重新读取{directoryLabel}</button>}
        </> : <>
          {!showingSample && (recordOffset > 0 || records.total > PAGE_SIZE) && <><button disabled={!recordOffset} onClick={() => readPage(Math.max(0, recordOffset - PAGE_SIZE))}>上一页{directoryLabel}</button>
          <button disabled={records.results.length < PAGE_SIZE || recordOffset + PAGE_SIZE >= (isElastic || isVector ? Math.min(records.total, 10_000) : records.total)} onClick={() => readPage(recordOffset + PAGE_SIZE)}>下一页</button></>}
          {showingSample ? <span className="sample-summary" role="status">
            <strong>{records.results.length} 条消息</strong> · {records.elapsedMs} ms · {showingSample.scope}
            {showingSample.scope !== sampleScope && <small>条件已更改，仍显示上次取样</small>}
          </span>
            : <span role="status">{records.elapsedMs !== undefined ? '预计 ' : ''}{records.total}{isEtcd ? ' 个键' : ' 条' + recordLabel}{recordOffset > 0 && ' · 从第 ' + (recordOffset + 1) + ' 条开始'}{records.elapsedMs !== undefined && ' · 本页 ' + records.results.length + ' 条 · ' + records.elapsedMs + ' ms'}</span>}
          <button type="button" disabled={exporting} onClick={() => void exportPage()}><Download size={14} aria-hidden="true"/>{exporting ? '正在导出…' : '导出当前页 CSV'}</button>
        </>}
      </div>}
      {records && <>
        {exportMessage?.page === records && <p role={exportMessage.failed ? 'alert' : 'status'}>{exportMessage.text}</p>}
        {configPending && <button type="button" onClick={cancelConfigRead}>取消读取配置</button>}
        {configError && <p role="alert" className="error">{configError}</p>}
        {showingSample ? <MessageRecords rows={records.results} engine={target.engine ?? ''}
          scope={showingSample.scope} elapsedMs={records.elapsedMs} historyFailed={showingSample.historyFailed}/> : <ul className="search-records">
          {records.results.map((document, position) => {
            const address = !showingSample && addressField && messageAddress(document, addressField);
            return <li key={position}>
              <button className={'search-document' + (jobTasks || jobLogs ? ' job-summary' : '')} title={'查看' + recordLabel} onClick={() => void openRow('view', document)}>
                {jobTasks || jobLogs ? jobSummary(document, index) : partitioned && address ? address : <RecordSummary source={document} primaryKey={details?.primaryKey}/>}
              </button>
              {address && <button type="button" aria-label={'填入' + directoryLabel + ' ' + address} onClick={() => {
                fillAddress(address);
              }}>填入{directoryLabel}</button>}
              {canWrite && !messaging && !isRabbitMq && details?.primaryKey && (!query || admin) && !isEtcd && <>
                <button aria-label={'编辑第 ' + (recordOffset + position + 1) + ' 条' + recordLabel} onClick={() => void openRow('edit', document)}>编辑</button>
                <button className="danger" aria-label={'删除第 ' + (recordOffset + position + 1) + ' 条' + recordLabel} onClick={() => void openRow('delete', document)}>删除</button>
                {jobTasks && (Object.keys(JOB_ACTIONS) as JobAction[]).map((action) => <button key={action} type="button" onClick={() => openDraft({ kind: 'edit', action, original: document })}>{JOB_ACTIONS[action]}</button>)}
              </>}
            </li>;
          })}
          {!records.results.length && <li className="native-empty" role="status"><Inbox size={22} aria-hidden="true"/><strong>{partitioned ? '当前主题暂无可读' + directoryLabel : query ? '没有符合条件的' + directoryLabel : '暂无' + directoryLabel}</strong></li>}
        </ul>}
      </>}
    </>}
    {draft && <DocumentDialog active={active} draft={draft} index={draft.index} name={draft.name + ' · ' + draft.endpoint}
      isMeili={isMeili} isEtcd={isEtcd} isMongo={isMongo} isZooKeeper={isZooKeeper} recordLabel={recordLabel}
      publish={isRabbitMq || messaging} adminTemplate={isKafka ? { partition: null, key: null, payload: { encoding: 'utf8', value: '' } } : queueReading ? { key: null, ...(isRocket ? { tag: null } : {}), payload: { encoding: 'utf8', value: '' } } : isMqtt ? { topic: text || target.namespace || '', payload: { encoding: 'utf8', value: '' }, retain: false } : isRabbitMq ? { exchange: '', routingKey: '', properties: {}, payload: { encoding: 'utf8', value: '' } } : isNacos ? { group: 'DEFAULT_GROUP', dataId: '', content: '', type: 'text' } : isXxlJob ? xxlJobTemplate(draft.index, target.database === '3.5', target.namespace) : undefined}
      isElastic={isElastic} rocket={isRocket}
      vectorField={isChroma ? 'embedding' : isQdrant ? 'vector' : isWeaviate ? 'properties' : undefined}
      stale={draft.revision !== connectionRevision} close={() => setDraft(undefined)} save={async (change) => {
      const submitted = new Date();
      const outcome = await api.searchWrite(profile.id, draft.revision, draft.index, change, draft.collectionRevision);
      if (change.kind === 'jobAction' && change.action === 'trigger') {
        const job = JSON.parse(change.original);
        setReceipts((items) => [{ name: draft.name, endpoint: draft.endpoint, index: draft.index,
          revision: draft.revision, id: String(job.id), group: job.jobGroup, submitted, unknown: outcome.status === 'unknown' }, ...items]);
      }
      if (outcome.status === 'unknown') return false;
      if (outcome.status === 'applied' && (messaging || isRabbitMq) && change.kind === 'upsert') {
        const message = JSON.parse(change.document);
        let destination = '主题 ' + JSON.stringify(isMqtt ? message.topic : draft.index);
        if (isRabbitMq) {
          const exchange = message.exchange ? '交换机 ' + JSON.stringify(message.exchange) : '默认交换机';
          destination = exchange + ' · 路由键 ' + JSON.stringify(message.routingKey);
        }
        if (isKafka && Number.isInteger(message.partition)) destination += ' · 分区 ' + message.partition;
        setPublished({ revision: draft.revision, index: draft.index, destination, time: new Date(), receipt: outcome.receipt });
      }
      if (outcome.status === 'accepted') setTasks((items) => acceptTask(items, {
        name: draft.name, index: draft.index, revision: draft.revision, endpoint: draft.endpoint, uid: outcome.uid, submitted,
      }));
      else setRevision((value) => value + 1);
      setDraft(undefined);
      return true;
    }} />}
  </section>;
}

function xxlJobTemplate(section: string, renamed: boolean, group?: string) {
  if (section === '执行器') return { appname: '', [renamed ? 'name' : 'title']: '', addressType: 0, addressList: '' };
  return { jobGroup: Number(group || 0), [renamed ? 'name' : 'jobDesc']: '', author: '', scheduleType: 'NONE', scheduleConf: '',
    misfireStrategy: 'DO_NOTHING', executorRouteStrategy: 'FIRST', executorHandler: '', executorParam: '',
    executorBlockStrategy: 'SERIAL_EXECUTION', executorTimeout: 0, executorFailRetryCount: 0, glueType: 'BEAN' };
}

function FieldTable({ fields, rocket, message, sample, scope }: {
  fields: ObjectColumn[]; rocket: boolean; message: boolean; sample?: RecordsPage; scope?: string;
}) {
  const input = useRef<HTMLInputElement>(null);
  const [filter, setFilter] = useState('');
  const term = filter.trim().toLowerCase();
  // 只使用本次取样的可见结果。保留原始数字文本，不从目录推断字段授权。
  const examples = useMemo(() => {
    const values = new Map<string, string>();
    if (message && sample) {
      for (const row of sample.results) {
        for (const { name, raw } of recordFields(row)) {
          if (values.has(name)) continue;
          const value = name === 'payload' ? recordFields(raw).find(field => field.name === 'value')?.raw ?? raw : raw;
          const preview = Array.from(value.slice(0, 73));
          values.set(name, preview.length > 36 ? preview.slice(0, 35).join('') + '…' : value);
        }
        if (fields.every(field => values.has(field.name))) break;
      }
    }
    return values;
  }, [message, sample, fields]);
  const matches = term ? fields.filter(field => field.name.toLowerCase().includes(term) || field.declaredType.toLowerCase().includes(term)) : fields;
  return <div className="field-browser">
    <div className="field-search">
      <div className="filter-box">
        <Search size={14} aria-hidden="true"/>
        <SearchInput ref={input} value={filter} onValueChange={setFilter} aria-label="搜索字段或类型" placeholder="搜索字段或类型"/>
        {filter && <button type="button" className="icon" aria-label="清除字段筛选" title="清除筛选"
          onClick={() => { setFilter(''); input.current?.focus(); }}><X size={14} aria-hidden="true"/></button>}
      </div>
      <span role="status">{term ? matches.length + ' / ' : ''}{fields.length} 个字段</span>
      {message && sample && <span className="field-scope">{scope}</span>}
    </div>
    {matches.length ? <table className="field-structure" aria-label="字段结构">
      <thead><tr><th scope="col">字段</th><th scope="col">类型与含义</th>
        {message && <><th scope="col">取样示例</th><th scope="col">读取权限</th></>}
      </tr></thead>
      <tbody>{matches.map(field => <tr className="data-row" key={field.name}>
        <td>{field.name}</td><td>{field.declaredType}{rocket && field.name === 'messageId' && ' · 取样消息 ID 可能与回执不同，请按主题、队列和偏移核对。'}</td>
        {message && <><td>{examples.get(field.name) ?? '—'}</td><td>{examples.has(field.name) ? '已读取' : '未验证'}</td></>}
      </tr>)}</tbody>
    </table> : <p className="native-empty">没有匹配的字段</p>}
  </div>;
}

function SearchFields({ connection, revision, index, inline, rocket, message, sample, scope }: {
  connection: string; revision: string; index: string; inline: boolean; rocket: boolean;
  message: boolean; sample?: RecordsPage; scope?: string;
}) {
  const fieldArea = useRef<HTMLDivElement>(null);
  const [expanded, setExpanded] = useState(inline);
  const [fields, setFields] = useState<ObjectColumn[]>();
  const [error, setError] = useState('');
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    if (!expanded) return;
    let current = true;
    setFields(undefined);
    setError('');
    void api.searchFields(connection, revision, index).then((value) => { if (current) setFields(value); })
      .catch((reason) => { if (current) setError(errorMessage(reason)); });
    return () => { current = false; };
  }, [connection, expanded, index, revision, retry]);
  const body = <div ref={fieldArea} tabIndex={-1} role="group" aria-label="字段信息">
    {error ? <div className="workbench-feedback"><p role="alert" className="error">{error}</p>
      <button type="button" className="bordered" onClick={() => {
        fieldArea.current?.focus();
        setRetry(value => value + 1);
      }}><RefreshCw size={14} aria-hidden="true"/>重试读取字段</button></div>
    : fields ? fields.length ? <FieldTable fields={fields} rocket={rocket} message={message} sample={sample} scope={scope}/>
      : <p role="status">服务端未返回字段结构</p>
      : <p role="status">正在读取字段…</p>}
  </div>;
  return inline ? body : <div className="fields-disclosure">
    <button type="button" className="fields-toggle" aria-expanded={expanded} onClick={() => setExpanded(value => !value)}>
      {expanded ? <ChevronDown size={14} aria-hidden="true" /> : <ChevronRight size={14} aria-hidden="true" />}字段结构
    </button>
    {expanded && body}
  </div>;
}

function DocumentLookup({ connectionId, revision, index, canWrite, isMeili, isEtcd, isZooKeeper, recordLabel, keyLabel, openDraft, onHistorySaved }: {
  connectionId: string;
  revision: string;
  index: string;
  canWrite: boolean;
  isMeili: boolean;
  isEtcd: boolean;
  isZooKeeper: boolean;
  recordLabel: string;
  keyLabel?: string;
  openDraft: (draft: Pick<Draft, 'kind' | 'original'>) => void;
  onHistorySaved: () => void;
}) {
  const [id, setId] = useState('');
  const [document, setDocument] = useState<string>();
  const [pending, setPending] = useState<ReadRequest>();
  const [cancelled, setCancelled] = useState(false);
  const [error, setError] = useState('');
  const [historyFailed, setHistoryFailed] = useState(false);
  const [elapsedMs, setElapsedMs] = useState<number>();
  const requestRef = useRef<ReadRequest | undefined>(undefined);

  useEffect(() => () => { void pending?.stop().catch(() => {}); }, [pending]);
  useEffect(() => () => { requestRef.current = undefined; }, []);

  async function lookup() {
    const request = createReadRequest();
    const lookupId = isMeili ? id.trim() : id;
    requestRef.current = request;
    setPending(request);
    setCancelled(false);
    setError('');
    setDocument(undefined);
    setHistoryFailed(false);
    setElapsedMs(undefined);
    try {
      const { result, history, elapsedMs, cancelled } = await api.searchDocument(connectionId, revision, index, lookupId, request);
      if (history === 'saved') onHistorySaved();
      if (requestRef.current !== request) return;
      setHistoryFailed(history === 'failed');
      setElapsedMs(elapsedMs);
      if (cancelled) setCancelled(true);
      else if ('Ok' in result) setDocument(result.Ok);
      else setError(result.Err);
    } catch (error) {
      if (requestRef.current === request) setError(errorMessage(error));
    } finally {
      request.finish();
      if (requestRef.current === request) {
        requestRef.current = undefined;
        setPending(undefined);
      }
    }
  }

  return <form className="search-bar record-lookup" onSubmit={(event) => {
    event.preventDefault();
    if (!pending && (isEtcd ? id : id.trim())) void lookup();
  }}>
    <label>{isZooKeeper ? '节点路径' : isEtcd ? '键名' : keyLabel ?? '文档主键'} <input value={id} readOnly={!!pending} spellCheck={false} onChange={(event) => {
      setId(event.target.value);
      setDocument(undefined);
      setError('');
      setHistoryFailed(false);
      setElapsedMs(undefined);
      setCancelled(false);
    }} /></label>
    <button type="submit" disabled={!!pending || !(isEtcd ? id : id.trim())}>{pending ? '正在查找…' : isZooKeeper ? '读取节点' : isEtcd ? '读取键值' : '按主键查找'}</button>
    {pending && <CancelReadButton key={pending.queryId} request={pending} label="取消查找" />}
    {cancelled && <span role="status">已取消读取</span>}
    {error && <span role="alert" className="error">{error}</span>}
    {historyFailed && <span role="status">本次查找的历史记录保存失败。</span>}
    {document !== undefined && <>
      <span role="status">{isEtcd ? '已找到键' : '已找到' + recordLabel} · {elapsedMs} ms</span>
      <button type="button" onClick={() => openDraft({ kind: 'view', original: document })}>{isEtcd ? '查看值' : '查看' + recordLabel}</button>
      {canWrite && <>
        <button type="button" onClick={() => openDraft({ kind: 'edit', original: document })}>{isEtcd ? '编辑值' : '编辑' + recordLabel}</button>
        <button type="button" className="danger" onClick={() => openDraft({ kind: 'delete', original: document })}>{isEtcd ? '删除键' : '删除' + recordLabel}</button>
      </>}
    </>}
  </form>;
}

const RecordSummary = memo(function RecordSummary({ source, primaryKey }: { source: string; primaryKey?: string | null }) {
  const {title, detail} = recordSummary(source, primaryKey);
  return <span className="record-summary"><strong>{title}</strong>{detail && <small>{detail}</small>}</span>;
});

function RecordDetails({ source }: { source: string }) {
  const fields = useMemo(() => recordFields(source, 101), [source]);
  const [raw, setRaw] = useState(!fields.length);
  const [search, setSearch] = useState('');
  const matches = fields.slice(0, 100).filter(field => field.name.toLowerCase().includes(search.trim().toLowerCase()));
  return <section className="record-inspector" aria-label="记录内容">
    <div className="view-switch">
      {!!fields.length && <button type="button" aria-pressed={!raw} onClick={() => setRaw(false)}>字段</button>}
      <button type="button" aria-pressed={raw} onClick={() => setRaw(true)}>完整原文</button>
      <span className="spacer"/><CopyValue value={source} label="复制完整原文"/>
    </div>
    {raw ? <textarea readOnly rows={10} aria-label="完整原文" value={source} spellCheck={false}/> : <>
      <SearchInput value={search} onValueChange={setSearch} placeholder="按字段名筛选" aria-label="按字段名筛选"/>
      {fields.length > 100 && <p className="muted">仅展示并筛选前 100 个字段</p>}
      {matches.length ? <dl className="record-detail">{matches.map(({name, raw}, i) => <div key={i}>
        <dt>{name || '""'}</dt><dd>{raw}</dd>
      </div>)}</dl> : <p className="muted" role="status">没有匹配的字段</p>}
    </>}
  </section>;
}

function DocumentDialog({ active, draft, index, name, isMeili, isEtcd, isMongo, isZooKeeper, recordLabel, adminTemplate, publish, rocket, isElastic, vectorField, stale, close, save }: {
  rocket: boolean;
  active: boolean;
  draft: Draft;
  index: string;
  name: string;
  isMeili: boolean;
  isEtcd: boolean;
  isMongo: boolean;
  isZooKeeper: boolean;
  recordLabel: string;
  publish: boolean;
  adminTemplate?: Record<string, unknown>;
  isElastic: boolean;
  vectorField?: 'vector' | 'embedding' | 'properties';
  stale: boolean;
  close: () => void;
  save: (change: SearchWrite) => Promise<boolean>;
}) {
  const { dialog, headingId } = useDraftDialog(active);
  const closeButton = useRef<HTMLButtonElement>(null);
  const emptyDocument = isZooKeeper ? { path: index === '/' ? '/' : index + '/', value: { encoding: 'utf8', value: '' } } : isEtcd ? { key: { encoding: 'utf8', value: '' }, value: { encoding: 'utf8', value: '' } }
    : isMongo ? { document: {} }
    : vectorField === 'embedding' ? { id: '', embedding: [], document: '', metadata: {} }
    : vectorField === 'properties' ? { id: '', properties: {} }
    : vectorField === 'vector' ? { id: 0, vector: [], payload: {} }
      : isElastic ? { _id: '', _source: {} } : isMeili ? {} : { id: '' };
  const [initial] = useState(() => draft.original ?? JSON.stringify(adminTemplate ?? emptyDocument, null, 2));
  const [document, setDocument] = useState(initial);
  const [invalid, setInvalid] = useState('');
  const [primaryKey, setPrimaryKey] = useState('');
  const [busy, setBusy] = useState(false);
  const [unknown, setUnknown] = useState(false);
  const [error, setError] = useState('');
  const readOnly = draft.kind === 'view' || draft.kind === 'delete' || !!draft.action || unknown || stale;
  const heading = publish && draft.kind === 'add' ? '发布消息' : draft.action ? JOB_ACTIONS[draft.action] : (isZooKeeper ? { add: '新增节点', edit: '编辑节点值', delete: '删除节点', view: '查看节点' } : isEtcd ? { add: '新增键', edit: '编辑值', delete: '删除键', view: '查看键值' }
    : { add: '新增' + recordLabel, edit: '编辑' + recordLabel, delete: '删除' + recordLabel, view: '查看' + recordLabel })[draft.kind];
  const confirming = draft.kind === 'delete' || !!draft.action;
  useEffect(() => { if (active && (confirming || unknown)) closeButton.current?.focus(); }, [active, confirming, unknown]);

  async function dismiss() {
    if (busy) return;
    if (!unknown && (document !== initial || primaryKey) && !await confirmAction('放弃编辑', '关闭后将丢弃此次输入。', '丢弃并关闭')) return;
    close();
  }

  async function submit() {
    if (invalid) return;
    setError('');
    setBusy(true);
    try {
      let change: SearchWrite;
      if (draft.action) {
        if (!draft.original) throw new Error('请重新读取任务');
        change = { kind: 'jobAction', action: draft.action, original: draft.original };
      } else if (draft.kind === 'delete') {
        change = { kind: 'delete', document };
      } else {
        change = { kind: 'upsert', document, original: draft.original,
          primaryKey: draft.needsPrimaryKey ? primaryKey.trim() : undefined };
      }
      const accepted = await save(change);
      if (!accepted) setUnknown(true);
    } catch (error) {
      setError(errorMessage(error));
    } finally {
      setBusy(false);
    }
  }

  return <dialog ref={dialog} className="result-cell-dialog" aria-busy={busy} aria-labelledby={headingId} onCancel={(event) => { event.preventDefault(); if (!unknown) void dismiss(); }}>
    <form onSubmit={(event) => { event.preventDefault(); if (active && draft.kind !== 'view' && !busy && !unknown && !stale) void submit(); }}>
      <header className="dialog-header"><h2 id={headingId}>{heading}</h2></header>
      <div className="dialog-fields">
        <p className="data-target">{name} / {index}</p>
        {draft.needsPrimaryKey && <label>主键字段 <input autoFocus required readOnly={busy || unknown || stale} value={primaryKey} onChange={(event) => setPrimaryKey(event.target.value)} /></label>}
        {draft.kind === 'view' ? <RecordDetails source={document}/> : rocket && draft.kind === 'add' ? <RocketComposer value={document} disabled={readOnly || busy} change={setDocument} invalid={setInvalid}/> :
        <label>{isEtcd ? '键值 JSON' : publish && draft.kind === 'add' ? '消息 JSON' : recordLabel + ' JSON'} <textarea autoFocus={!draft.needsPrimaryKey && !confirming} rows={8} value={document} readOnly={readOnly || busy} spellCheck={false} onChange={(event) => setDocument(event.target.value)} /></label>}
        {adminTemplate && recordLabel === '配置' && draft.kind === 'delete' && <p>删除前会复查配置。复查后其他人同时提交的修改也可能被删除。</p>}
        {draft.action === 'trigger' && <p>将执行一次任务。请按调度时间和日志 ID 核对结果。</p>}
        {isMeili && draft.kind === 'add' && !draft.needsPrimaryKey && <p>已有相同主键时，所填字段会更新现有文档。</p>}
        {error && <p className="error" role="alert">{error}</p>}
        {stale && <p className="error" role="alert">连接已更改，草稿仍关联原目标。</p>}
        {unknown && <p className="error" role="alert">{publish ? '发布结果未知。请先核对原目标的投递记录，避免重复发布。'
          : isMeili ? '写入结果未知。请核对原索引的任务列表和实际数据。'
          : draft.action ? '写入结果未知。请核对原调度中心的状态或执行日志。'
          : '写入结果未知。请核对原目标上的记录。'}关闭窗口会清除本次输入。</p>}
      </div>
      <footer className="dialog-footer">
        <button ref={closeButton} type="button" disabled={busy} onClick={() => void dismiss()}>{draft.kind === 'view' || unknown ? '关闭' : '取消'}</button>
        {draft.kind !== 'view' && !unknown && <button className={draft.kind === 'delete' ? 'danger bordered' : 'primary'} disabled={busy || stale || !!invalid || !document.trim() || (draft.needsPrimaryKey && !primaryKey.trim())}>{busy ? '正在提交…' : draft.kind === 'delete' ? '确认删除' : draft.action ? '确认' + JOB_ACTIONS[draft.action] : publish ? '确认发布' : '提交写入'}</button>}
      </footer>
    </form>
  </dialog>;
}
