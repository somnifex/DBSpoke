import { useEffect, useLayoutEffect, useRef, useState, useMemo } from 'react';
import { ArrowLeft, ChevronRight, Database, Eye, History, KeyRound, PenLine, X } from 'lucide-react';
import { AgentAuditDialog } from './AgentAuditDialog';
import { SearchInput } from './SearchInput';
import { isImeKey } from './ime';
import { confirmAction } from './confirmAction';
import { GrantTemplates } from './GrantTemplates';
import type { usePreferences } from './preferences';
import {
  api,
  type Access,
  type Adapter,
  type AgentObjectGrant,
  type AgentPolicy,
  type AgentWriteColumn,
  type AgentWriteGrant,
  type AgentProfile,
  type ClientInfo,
  type Profile,
  type SchemaObject,
} from './api';
import {
  effectiveAccess,
  isProduction,
  levels,
  localDateTime,
  names,
  type AgentData,
  useAgentData,
  useExpiry,
} from './AgentPolicy';

import { AccessTree, FieldList } from './AccessTree';
import {
  canRead,
  changeScope,
  differences,
  fieldCount,
  indexDirectory,
  limitMessage,
  objectKey,
  objectLabel,
  risk,
  structureOnlyField,
  type Batch,
  type Columns,
} from './agentScope';
import './agent.css';

/** Agent 权限编辑器只需要连接身份和用于配对的版本，不暴露连接凭据。 */
export type AgentTarget = Pick<Profile, 'id' | 'name' | 'sqlRevision' | 'searchRevision' | 'redisRevision'> & {
  revision?: string;
};

function nameConfirmation(driver: Adapter['id']) {
  if (driver === 'meilisearch')
    return '按索引名称授权。同一连接内，重建同名索引或交换索引后，原索引名继续使用所选字段和操作权限。';
  if (driver === 'kwdb') return '按名称授予结构权限。同名替换对象可继承结构权限，关系表的查询权限须重新配对。';
  return '按名称授权。同一连接和命名空间内的同名替换对象可继承所选权限。';
}

type WriteMetadata = { columns: AgentWriteColumn[]; error?: string };

function writeTableIssue(metadata: WriteMetadata | undefined, fields: string[]) {
  if (!metadata) return '正在核对 SQLite 表结构…';
  if (metadata.error) return metadata.error;
  const keys = metadata.columns.filter(column => column.primaryKey);
  if (!keys.length) return '此表没有主键，无法开启 Agent 写入。';
  if (metadata.columns.some(column => !column.writable)) return '此表含生成列或隐藏列，无法开启 Agent 写入。';
  const missing = keys.filter(column => !fields.includes(column.name));
  return missing.length ? '请先勾选全部主键字段的读取权限。还需选择 ' + missing.map(column => column.name).join('、') : '';
}

function writeDraftIssue(grants: AgentWriteGrant[], scope: AgentObjectGrant[], tables: Map<string, WriteMetadata>) {
  for (const grant of grants) {
    const table = tables.get(grant.object);
    const read = scope.find(entry => entry.query && entry.name === grant.object);
    const prefix = '「' + grant.object + '」';
    if (!read) return prefix + '需要先允许查询，或取消写入。';
    const issue = writeTableIssue(table, read.fields);
    if (issue) return prefix + issue;
    if (grant.fields.some(name => !read.fields.includes(name) || !table?.columns.some(column => column.name === name && column.writable)))
      return prefix + '可写字段已变化，请重新选择。';
    if (!grant.fields.length && grant.actions.some(action => action !== 'delete'))
      return prefix + '请选择可写字段，或取消新增和更新。';
    if (grant.actions.includes('update') && !table?.columns.some(column => !column.primaryKey && grant.fields.includes(column.name)))
      return prefix + '更新需要至少一个非主键的可写字段。';
  }
  return '';
}

function writeScopeText(grants: AgentWriteGrant[]) {
  const labels = { insert: '新增', update: '更新', delete: '删除整行' };
  return grants.map(grant => {
    const fields = grant.fields.map(field => JSON.stringify(field)).join('、');
    return [JSON.stringify(grant.object), grant.actions.map(action => labels[action]).join('、'), fields].filter(Boolean).join(' · ');
  }).join('\n');
}

function scopeText(scope: AgentObjectGrant[]) {
  return scope
    .map((item) => `${objectLabel(item)} · ${item.fields.join('、')} · ${item.query ? '只读查询' : '仅结构'}`)
    .join('\n');
}

export function AgentDialog({
  target,
  connections,
  close,
  environment,
  initialClient,
  preferences,
  goToKeys,
  onConnection,
  onApplied,
}: {
  environment?: string;
  initialClient?: string;
  preferences: ReturnType<typeof usePreferences>;
  goToKeys: () => void;
  target: AgentTarget;
  connections?: AgentProfile[];
  onConnection?: (id: string) => void;
  onApplied?: (message: string) => void;
  close: () => Promise<void>;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const { data, error: loadError, loading, reload } = useAgentData();
  const [showConnections, setShowConnections] = useState(false);
  const multiple = !!onConnection && !!connections && connections.length > 1;
  const back = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => {
    if (!multiple || !matchMedia('(max-width: 760px)').matches) return;
    if (showConnections) dialog.current?.querySelector<HTMLButtonElement>('.agent-connections [aria-current]')?.focus();
    else back.current?.focus();
  }, [showConnections, multiple]);
  const [busy, setBusy] = useState(false);
  const [dirty, setDirty] = useState(false);
  const [notice, setNotice] = useState('');
  const [error, setError] = useState('');
  const [audit, setAudit] = useState(false);
  const [selectedKey, setKey] = useState('');
  const key = initialClient ?? selectedKey;
  const [pendingBatch, setPendingBatch] = useState(false);
  const running = useRef(false);
  const revision = target.revision ?? target.sqlRevision ?? target.searchRevision ?? target.redisRevision
    ?? connections?.find(item => item.id === target.id)?.revision;
  const profile = data?.profiles.find((p) => p.id === target.id && p.revision === revision);
  const current = key ? data?.clients.find((c) => c.id === key) : data?.clients[0];
  useEffect(() => {
    const node = dialog.current!;
    node.showModal();
    return () => node.close();
  }, []);

  async function perform(action: () => Promise<void>, discardDraft = false) {
    if (running.current) return;
    running.current = true;
    try {
      if (discardDraft && !(await discard())) return;
      setBusy(true);
      setError('');
      setNotice('');
      await action();
    } catch (failure) {
      setError(String(failure));
    } finally {
      running.current = false;
      setBusy(false);
    }
  }
  async function discard() {
    // 重读失败保留原表单。重读成功发现目标已变更时，编辑器及其草稿已卸载。
    if (!profile || !dirty) return true;
    return confirmAction('放弃授权草稿', '尚未应用的连接权限和字段选择将被清除。', '放弃草稿');
  }
  function dismiss() {
    void perform(close, true);
  }
  async function saved(message: string) {
    setDirty(false);
    setNotice(message);
    onApplied?.(message);
    await reload();
  }
  const blocked = busy || loading || !!loadError;
  const switchingBlocked = busy || loading || pendingBatch;
  function switchTo(id: string) {
    if (id === target.id) {
      setShowConnections(false);
      return;
    }
    void perform(async () => {
      onConnection?.(id);
      setDirty(false);
      setShowConnections(false);
    }, true);
  }
  const feedback = (
    <div className="connection-feedback">
      {notice && !error && (
        <p role="status" className="success">
          {notice}
        </p>
      )}
      {(error || loadError) && (
        <p role="alert" className="error">
          {loadError || error}{' '}
          <button
            type="button"
            disabled={busy || loading}
            onClick={() =>
              void perform(async () => {
                await reload();
              }, true)
            }
          >
            重新读取
          </button>
        </p>
      )}
    </div>
  );
  return (
    <dialog
      className="connection-dialog agent-dialog"
      aria-busy={busy}
      aria-labelledby="agent-heading"
      ref={dialog}
      onCancel={(e) => {
        e.preventDefault();
        if (e.target === e.currentTarget) dismiss();
      }}
    >
      <header className="dialog-header">
        <h2 id="agent-heading" title={target.name}><Database size={15} aria-hidden="true" /> <bdi>{target.name}</bdi> · 精确授权</h2>
        <div className="agent-context">
          <KeyRound size={15} aria-hidden="true" />
          {initialClient || !data || data.clients.length <= 1 ? (
            <bdi title={current ? `${current.name} · ${current.id.slice(0, 8)}` : key}>{current?.name ?? (loading ? key || '读取密钥…' : key ? '原密钥不可用' : '暂无密钥')}</bdi>
          ) : (
            <select aria-label="授权密钥" value={current?.id ?? ''} disabled={switchingBlocked}
              onChange={(event) => {
                const id = event.target.value;
                void perform(async () => { setKey(id); setDirty(false); }, true);
              }}>
              {!current && <option value="" disabled>请选择密钥</option>}
              {data.clients.map((client) => <option key={client.id} value={client.id}>{client.name} · {client.id.slice(0, 8)}</option>)}
            </select>
          )}
        </div>
        {environment && (
          <span className="access-environment" title={environment} data-production={isProduction(environment)}>
            {environment}
          </span>
        )}
        <button type="button" disabled={busy || !data} onClick={() => setAudit(true)}>
          <History size={15} />调用记录
        </button>
        <button type="button" className="icon" disabled={busy} onClick={dismiss} aria-label="关闭 MCP 权限">
          <X size={16} />
        </button>
      </header>
      <div className="agent-workspace" data-multiple={multiple} data-connections={showConnections}>
        {multiple && (
          <nav className="agent-connections" aria-label="已选连接">
            <strong>连接 · {connections.length}</strong>
            {connections.map((connection) => (
              <button type="button" key={connection.id} disabled={switchingBlocked}
                aria-current={connection.id === target.id || undefined} onClick={() => switchTo(connection.id)}>
                <Database size={15} aria-hidden="true" />
                <span title={connection.name}>{connection.name}</span>
              </button>
            ))}
          </nav>
        )}
        <div className="agent-editor">
          {multiple && <button ref={back} type="button" className="agent-back" disabled={switchingBlocked}
            onClick={() => setShowConnections(true)}><ArrowLeft size={15} />返回连接</button>}
          {data && profile ? (
            <ConnectionEditor
              key={JSON.stringify([profile.id, profile.revision, data.snapshot, current?.id])}
              profile={profile}
              data={data}
              client={current}
              environment={environment}
              preferences={preferences}
              goToKeys={() => void perform(async () => goToKeys(), true)}
              blocked={blocked}
              dirty={setDirty}
              perform={perform}
              saved={saved}
              batchRunning={setPendingBatch}
              feedback={feedback}
              dismiss={dismiss}
            />
          ) : (
            <>
              {loading ? (
                <p className="dialog-fields" role="status">
                  正在读取 MCP 权限…
                </p>
              ) : (
                !loadError && (
                  <p className="dialog-fields error" role="alert">
                    原连接已变更或不可用。请返回核对连接，再重新设置权限。
                  </p>
                )
              )}
              {feedback}
              {!loading && <footer className="dialog-footer">
                <button type="button" disabled={busy} onClick={dismiss}>返回连接</button>
              </footer>}
            </>
          )}
        </div>
      </div>
      {audit && data && (
        <AgentAuditDialog
          profiles={data.profiles}
          clients={data.clients}
          connection={target.id}
          grants={data.grants}
          close={() => setAudit(false)}
        />
      )}
    </dialog>
  );
}

function ConnectionEditor({
  data,
  profile,
  client,
  environment,
  preferences,
  goToKeys,
  blocked: parentBlocked,
  dirty,
  batchRunning,
  perform,
  saved,
  feedback,
  dismiss,
}: {
  environment?: string;
  preferences: ReturnType<typeof usePreferences>;
  goToKeys: () => void;
  data: AgentData;
  profile: AgentProfile;
  client?: ClientInfo;
  blocked: boolean;
  dirty: (changed: boolean) => void;
  batchRunning: (pending: boolean) => void;
  perform: (action: () => Promise<void>) => Promise<void>;
  saved: (message: string) => Promise<void>;
  feedback: React.ReactNode;
  dismiss: () => void;
}) {
  const { id, adapter } = profile;
  const { settings: globalSettings } = data.policy;
  const [scopePolicy, setScopePolicy] = useState<Awaited<ReturnType<typeof api.scopePolicy>>>();
  const [scopePolicyLoading, setScopePolicyLoading] = useState(!!client);
  const [scopePolicyError, setScopePolicyError] = useState('');
  const [scopePolicyRetry, setScopePolicyRetry] = useState(0);
  const parentGroup = data.groups.find((group) => group.id === profile.groupId);
  useEffect(() => {
    // 切换密钥会重建连接编辑器。首次接入还没有密钥，无需等待连接策略。
    if (!client) return;
    let active = true;
    setScopePolicyLoading(true);
    setScopePolicyError('');
    setScopePolicy(undefined);
    void api.scopePolicy(client.id, 'connection', id).then((value) => {
      if (!active) return;
      setAccess(value.followsParent ? null : value.settings.defaultAccess);
      setCeiling(value.settings.ceiling);
      setWritePolicy(value.settings.write);
      setScopePolicy(value);
    }).catch((reason) => {
      if (active) setScopePolicyError(String(reason) || '暂时无法读取连接权限。');
    }).finally(() => { if (active) setScopePolicyLoading(false); });
    return () => { active = false; };
  }, [client?.id, id, data.snapshot, scopePolicyRetry]);
  const blocked = parentBlocked || scopePolicyLoading || !!scopePolicyError;
  const parentSettings = scopePolicy?.parentSettings ?? globalSettings;
  const parentScopeName = scopePolicy?.parentScopeId === 'global' ? '全局默认' : parentGroup?.name ?? '分组';
  const [access, setAccess] = useState<Access | null>(null);
  const [ceiling, setCeiling] = useState<Access>('query');
  const [writePolicy, setWritePolicy] = useState<AgentPolicy['write']>('disabled');
  const settings = {
    ...(scopePolicy?.settings ?? globalSettings),
    defaultAccess: access ?? parentSettings.defaultAccess,
    ceiling: levels[Math.min(
      levels.indexOf(access === null ? parentSettings.ceiling : ceiling),
      levels.indexOf(globalSettings.ceiling),
    )],
    paused: globalSettings.paused,
    overrides: { ...globalSettings.overrides },
    sensitiveTerms: globalSettings.sensitiveTerms,
  };
  const existing = data.grants.find((g) => g.connection === id && g.client === client?.id);
  const original = useMemo(() => existing?.objects ?? [], [existing]);
  const [scope, setScope] = useState(original);
  const [writeGrants, setWriteGrants] = useState<AgentWriteGrant[]>(() => existing?.writeGrants ?? []);
  const [byName, setByName] = useState(false);
  const nameCheck = useRef<HTMLInputElement>(null);
  const [object, setObject] = useState('');
  const [exactName, setExactName] = useState('');
  const [catalog, setCatalog] = useState<Columns>(() => new Map());
  const [writeMetadata, setWriteMetadata] = useState<Map<string, WriteMetadata>>(() => new Map());
  const [tab, setTab] = useState<'read' | 'write'>('read');
  const [fieldFilter, setFieldFilter] = useState('');
  const [onlySavedFields, setOnlySavedFields] = useState(false);
  const [exclude, setExclude] = useState('');
  const [batchNote, setBatchNote] = useState('');
  const [progress, setProgress] = useState('');
  useLayoutEffect(() => {
    batchRunning(!!progress);
    return () => batchRunning(false);
  }, [batchRunning, progress]);
  const [pane, setPane] = useState<'objects' | 'fields'>('objects');
  const fieldHeading = useRef<HTMLElement>(null);
  // 单栏切换会隐藏刚才的对象按钮。字段加载完成时不再移动焦点。
  useLayoutEffect(() => {
    if (pane === 'fields' && matchMedia('(max-width: 760px)').matches) fieldHeading.current?.focus();
  }, [pane, object]);
  const [catalogBusy, setCatalogBusy] = useState(false);
  const [pausedRead, setPausedRead] = useState(false);
  const [fieldBusy, setFieldBusy] = useState(false);
  const request = useRef(0);
  const catalogRead = useRef(0);
  const completedFields = useRef<Columns | null>(null);
  useEffect(
    () => () => {
      request.current++;
      catalogRead.current++;
    },
    []
  );
  const columns = catalog.get(object) ?? [];
  const savedFields = useMemo(() => new Set(original.find((o) => objectKey(o) === object)?.fields), [original, object]);
  const visible = columns.filter((c) => (!onlySavedFields || savedFields.has(c.name)) && c.name.toLowerCase().includes(fieldFilter.trim().toLowerCase()));
  const filtered = !!fieldFilter || onlySavedFields;
  const [catalogRevision, setCatalogRevision] = useState('');
  const [catalogError, setCatalogError] = useState('');
  const [fieldError, setFieldError] = useState('');
  const [retry, setRetry] = useState(0);
  const [limitError, setLimitError] = useState('');
  const [intent] = useState(() => crypto.randomUUID());
  const terms = settings.sensitiveTerms ?? [];
  const [until, setUntil] = useState(localDateTime(existing?.expiresAt));
  const [rows, setRows] = useState(String(existing?.pageLimit ?? 100));
  const [kib, setKib] = useState(String(existing?.pageKib ?? 256));
  const [seconds, setSeconds] = useState(String(existing?.timeoutSeconds ?? 30));
  const manual = useRef<{ until?: number; rows?: number; kib?: number; seconds?: number }>({});
  const grantExpiresAt = until ? Math.floor(Date.parse(until) / 1000) : undefined;
  const pageLimit = Number(rows);
  const pageKib = Number(kib);
  const timeoutSeconds = Number(seconds);
  const expired = useExpiry(data.clients, data.grants, grantExpiresAt);
  const grantExpired = !!existing && expired(existing);
  const constraintChanged =
    grantExpiresAt !== (existing?.expiresAt ?? undefined) || pageLimit !== (existing?.pageLimit ?? 100) ||
    pageKib !== (existing?.pageKib ?? 256) || timeoutSeconds !== (existing?.timeoutSeconds ?? 30);
  const invalidLimit = !Number.isInteger(pageLimit) || pageLimit < 1 || pageLimit > 100;
  const invalidBytes = !Number.isInteger(pageKib) || pageKib < 1 || pageKib > 256;
  const invalidTimeout = !Number.isInteger(timeoutSeconds) || timeoutSeconds < 1 || timeoutSeconds > 30;
  const invalidDate =
    grantExpiresAt != null && (!Number.isFinite(grantExpiresAt) || expired({ expiresAt: grantExpiresAt }));
  const level = effectiveAccess({ ...settings, overrides: { [id]: access ?? settings.defaultAccess } }, id);
  const allowQuery = level === 'query' && adapter.agentQuery;
  const exactKind = adapter.id === 'zookeeper' ? 'node' : ['redis', 'etcd'].includes(adapter.id) ? 'key' : undefined;
  const exactLabel =
    exactKind === 'node' ? 'ZooKeeper 绝对节点路径' : adapter.id === 'etcd' ? 'etcd 完整键名' : 'Redis 完整键名';
  const [objects, setObjects] = useState<SchemaObject[]>(() =>
    exactKind ? original.map((o) => ({ name: o.name, schema: null, kind: exactKind })) : []
  );
  const directory = useMemo(() => indexDirectory(objects), [objects]);
  const selected = directory.byKey.get(object);
  const selectedScope = scope.find((o) => objectKey(o) === object);
  const selectedWrite = writeGrants.find((grant) => grant.object === selected?.name);
  const writesEnabled = adapter.id === 'sqlite' && allowQuery && writePolicy !== 'disabled' && globalSettings.write !== 'disabled';
  const metadata = selected && writeMetadata.get(selected.name);
  const writeColumns = metadata?.columns ?? [];
  // 编辑器按连接、目标版本、快照和 Key 重建。优先读取当前表，其余写入草稿逐表核对。
  // 目录与写入字段读取共享同一目标。目录失败时延后字段核对，避免缓存同一次故障。
  const pendingTable = catalogRevision && writesEnabled && adapter.id === 'sqlite'
    ? selected && selectedScope?.query && !metadata ? selected.name : writeGrants.find(grant => !writeMetadata.has(grant.object))?.object
    : undefined;
  useEffect(() => {
    if (!pendingTable || !profile.revision) return;
    let active = true;
    const save = (result: WriteMetadata) => {
      if (active) setWriteMetadata(previous => new Map(previous).set(pendingTable, result));
    };
    void api.sqliteAgentWriteColumns(id, profile.revision, pendingTable).then(
      columns => save({ columns }),
      reason => save({ columns: [], error: String(reason) || '无法核对表结构。' })
    );
    return () => { active = false; };
  }, [id, profile.revision, pendingTable]);
  const fields = selectedScope?.fields ?? [];
  const writeIssue = writeTableIssue(metadata, fields);
  const meili = adapter.id === 'meilisearch';
  const structureOnly = meili && fields.some(structureOnlyField);
  const queryable = !!selected && canRead(selected) && !structureOnly;
  const picked = useMemo(() => scope.flatMap(entry => {
    const item = directory.byKey.get(objectKey(entry));
    return item ? [item] : [];
  }), [directory, scope]);
  const disabledRead = !adapter.agentQuery || !adapter.agentStructure || globalSettings.ceiling !== 'query';
  const fieldQuery = selectedScope?.query ?? (allowQuery && queryable);
  const targetRevision = exactKind ? profile.revision : catalogRevision;
  const missing = useMemo(() => {
    return new Set(scope.filter((o) => {
      const key = objectKey(o);
      if (catalogRevision && !directory.byKey.has(key)) return true;
      const loaded = catalog.get(key);
      return loaded && o.fields.some((name) => !loaded.some((column) => column.name === name));
    }).map(objectKey));
  }, [scope, directory, catalogRevision, catalog]);
  const reason = !adapter.agentStructure
    ? '此数据源不支持 MCP 访问'
    : !client
      ? data.clients.length ? '原密钥不可用' : '暂无密钥'
      : settings.paused
        ? '全局访问已暂停'
        : expired(client)
          ? '密钥已到期'
          : client.paused
            ? '密钥已暂停'
            : '';
  const canEdit = !!scopePolicy && !reason && level !== 'deny';
  const missingFile = existing && adapter.id === 'duckdb' && !existing.duckFileBound;
  const missingName =
    existing &&
    !existing.byName &&
    (adapter.agentStructureByName || (adapter.agentQueryByName && original.some((o) => o.query)));
  const needsName = scope.some((o) => adapter.agentStructureByName || (adapter.agentQueryByName && o.query));
  // 仅修改策略时，Rust 保留精确清单；连接上明确禁止访问才撤销。
  const originalWrites = existing?.writeGrants ?? [];
  const nextWrites = writesEnabled ? writeGrants : [];
  const writeGrantChanged = writesEnabled && JSON.stringify(nextWrites) !== JSON.stringify(originalWrites);
  const incompleteWrite = writeDraftIssue(nextWrites, scope, writeMetadata);
  const grantScopeChanged = useMemo(() =>
    scope.length !== original.length ||
    scope.some((entry) => {
      const key = objectKey(entry);
      const saved = original.find((o) => objectKey(o) === key);
      return (
        !saved ||
        entry.query !== saved.query ||
        entry.fields.length !== saved.fields.length ||
        entry.fields.some((field) => !saved.fields.includes(field))
      );
    }), [scope, original]);
  const policyChanged = !!scopePolicy && (scopePolicy.followsParent ? access !== null || writePolicy !== parentSettings.write : access !== scopePolicy.settings.defaultAccess || ceiling !== scopePolicy.settings.ceiling || writePolicy !== scopePolicy.settings.write);
  const pair =
    level !== 'deny' && (constraintChanged || grantScopeChanged || writeGrantChanged || !!(canEdit && (missingFile || missingName) && !policyChanged));
  const showNameCheck = canEdit && needsName && pair;
  const canSubmit =
    !blocked &&
    !progress &&
    !fieldBusy &&
    (pair
      ? !!(
          canEdit &&
          !incompleteWrite &&
          !invalidDate &&
          !invalidLimit &&
          !invalidBytes && !invalidTimeout && !missing.size &&
          targetRevision &&
          scope.length &&
          (!needsName || byName) &&
          (allowQuery || !scope.some((o) => o.query))
        )
      : policyChanged && !!client && !expired(client));
  const hasDraft = policyChanged || grantScopeChanged || writeGrantChanged || constraintChanged || !!exactName || byName;
  useEffect(() => dirty(!!scopePolicy && hasDraft), [scopePolicy, hasDraft, dirty]);

  useEffect(() => {
    if (!canEdit || exactKind || catalogRevision || pausedRead) {
      setCatalogBusy(false);
      return;
    }
    const call = ++catalogRead.current;
    setCatalogError('');
    setCatalogBusy(true);
    void api
      .objects(id, profile.revision)
      .then(([items, version]) => {
        if (call === catalogRead.current) {
          setObjects(items);
          setCatalogRevision(version);
        }
      })
      .catch((error) => {
        if (call === catalogRead.current) setCatalogError(String(error));
      })
      .finally(() => {
        if (call === catalogRead.current) setCatalogBusy(false);
      });
    return () => {
      catalogRead.current++;
    };
  }, [canEdit, id, profile.revision, exactKind, catalogRevision, retry, pausedRead]);

  useEffect(() => {
    if (!selected || !targetRevision || !canEdit || catalog.has(object) || pausedRead) {
      setFieldBusy(false);
      return;
    }
    const call = ++request.current;
    setFieldError('');
    setFieldBusy(true);
    void api
      .describe(id, selected, targetRevision)
      .then((result) => {
        if (call === request.current) setCatalog((old) => new Map(old).set(object, result));
      })
      .catch((error) => {
        if (call === request.current) setFieldError(String(error));
      })
      .finally(() => {
        if (call === request.current) setFieldBusy(false);
      });
    return () => {
      request.current++;
    };
  }, [id, selected, targetRevision, canEdit, retry, object, catalog, pausedRead]);

  function selectObject(value: string) {
    setPane('fields');
    setPausedRead(false);
    if (value === object) return;
    setObject(value);
    setFieldError('');
    setFieldFilter('');
    setOnlySavedFields(false);
    setLimitError('');
    setBatchNote('');
  }
  function stopRead() {
    if (progress) {
      request.current++;
      // 已交付的批次可以继续使用，仍在读取的批次由请求序号拦截。
      if (completedFields.current) setCatalog(completedFields.current);
      completedFields.current = null;
      setProgress('');
      setBatchNote('已停止，授权草稿保持不变。');
      return;
    }
    request.current++;
    catalogRead.current++;
    setCatalogBusy(false);
    setFieldBusy(false);
    setPausedRead(true);
  }
  function retryRead() {
    setPausedRead(false);
    setRetry((value) => value + 1);
  }

  function readFields(part: SchemaObject[], scanId?: string) {
    if (adapter.id === 'sqlite' && (part.length > 1 || scanId)) {
      return api.describeSqliteTables(id, part.map((item) => item.name), targetRevision, scanId);
    }
    if (part.length > 1 && adapter.id === 'postgres') {
      const tables = part.map(({ schema, name }): [string, string] => {
        if (!schema) throw Error('对象缺少 Schema，请重新读取目录。');
        return [schema, name];
      });
      return api.describePostgresTables(id, tables, targetRevision);
    }
    return Promise.all(part.map(async (item) => {
      try {
        return await api.describe(id, item, targetRevision);
      } catch (e) {
        throw Error(`${objectLabel(item)} 无法读取字段。${String(e)}`);
      }
    }));
  }

  // 读取元数据期间不改草稿。取消、某个分支失败或超限时，保留原来的选择。
  async function batch(items: SchemaObject[], action?: Batch) {
    if (!items.length || progress || fieldBusy || blocked) return;
    setLimitError('');
    setBatchNote('');
    if ((action === 'select' || action === 'selectQuery' || action === 'query' || action === 'structure') && new Set([...scope, ...items].map(objectKey)).size > 100) {
      setLimitError(limitMessage);
      return;
    }
    const sequence = ++request.current;
    const cache = new Map(catalog);
    const required = items.filter(
      (o) =>
        !cache.has(objectKey(o)) &&
        action !== 'remove' &&
        action !== 'exclude' &&
        (action !== 'sensitive' || scope.some((s) => objectKey(s) === objectKey(o)))
    );
    const step = adapter.id === 'sqlite' || adapter.id === 'postgres' ? 20 : 4;
    const scanId = adapter.id === 'sqlite' && required.length > step ? crypto.randomUUID() : undefined;
    completedFields.current = cache;
    try {
      for (let i = 0; i < required.length; i += step) {
        setProgress(`正在核对字段 ${i} / ${required.length}`);
        const part = required.slice(i, i + step);
        const fields = await readFields(part, scanId);
        if (sequence !== request.current) return;
        if (fields.length !== part.length || fields.some(value => !Array.isArray(value)))
          throw Error('字段目录不完整，请重新读取。');
        part.forEach((item, index) => cache.set(objectKey(item), fields[index]));
        if (i % 40 === 0) await new Promise((resolve) => setTimeout(resolve, 0));
        if (sequence !== request.current) return;
      }
      if (!action) {
        setBatchNote('已检索全部候选对象的字段。');
        return;
      }
      const result = changeScope(scope, items, cache, action, meili, exclude, terms);
      const removed = action === 'exclude' || action === 'sensitive' ? fieldCount(scope) - fieldCount(result.scope) : undefined;
      if (removed === 0) {
        setLimitError('所选对象的草稿中没有匹配字段。');
        return;
      }
      changeReadScope(result.scope);
      setByName(false);
      setBatchNote(
        removed ? '已从草稿排除 ' + removed + ' 个字段' :
        result.excluded ? `已跳过 ${result.excluded} 个敏感字段，可单独勾选。` : ''
      );
    } catch (error) {
      if (sequence === request.current) setLimitError(String(error).replace(/^Error: /, ''));
    } finally {
      // 停止或离开页面时也要等在途命令返回，避免先关闭、后收到旧连接。
      if (scanId) void api.closeSqliteScan(scanId).catch(() => { /* 桌面端会回收空闲句柄。 */ });
      if (sequence === request.current) {
        completedFields.current = null;
        setCatalog(cache);
        // 批量重试若已补齐当前对象，关闭该对象单独读取留下的失败或停止提示。
        if (cache.has(object)) {
          setFieldError('');
          setPausedRead(false);
        }
        setProgress('');
      }
    }
  }

  function changeReadScope(next: AgentObjectGrant[]) {
    setScope(next);
    setWriteGrants(previous => previous.flatMap(grant => {
      const entry = next.find(item => item.name === grant.object && item.query);
      if (!entry) return [];
      const columns = writeMetadata.get(grant.object)?.columns;
      if (columns?.some(column => column.primaryKey && !entry.fields.includes(column.name))) return [];
      const fields = grant.fields.filter(field => entry.fields.includes(field));
      const actions = grant.actions.filter(action => action === 'delete' || fields.length || !grant.fields.length);
      return actions.length ? [{ ...grant, actions, fields }] : [];
    }));
  }
  function updateScope(next: string[], query: boolean) {
    if (!selected) return;
    if (next.length > 100 || (!selectedScope && scope.length >= 100)) {
      setLimitError('每个连接最多选择 100 个对象，每个对象最多选择 100 个字段。请缩小范围。');
      return;
    }
    setLimitError('');
    setBatchNote('');
    setByName(false);
    const entry = { name: selected.name, schema: selected.schema, fields: next, query };
    changeReadScope(
      !next.length
        ? scope.filter((o) => objectKey(o) !== object)
        : selectedScope
          ? scope.map((o) => (objectKey(o) === object ? entry : o))
          : [...scope, entry]
    );
  }
  function choose(next: Access | null, read = false) {
    setAccess(next);
    if (next === 'deny') setWritePolicy('disabled');
    if (next === null) {
      setWritePolicy(parentSettings.write);
      setCeiling(parentSettings.ceiling);
    }
    if (next !== null) setCeiling(globalSettings.ceiling);
    setByName(false);
    setLimitError('');
    setTab('read');
    setBatchNote('');
    // 只有新选对象可随首次选择查询一起授权。切换策略不改写已有对象或写入动作。
    if (read && selected && queryable && !reason && fields.length && !selectedScope?.query &&
        !original.some(entry => objectKey(entry) === object)) {
      selectFields('read');
    }
  }
  function selectFields(action: 'all' | 'clear' | 'read' | 'sensitive') {
    const next = new Set(fields);
    let high = 0;
    const read = action === 'read' || fieldQuery;
    if (action !== 'read' || !fields.length)
      for (const column of visible) {
        const name = column.name;
        if (
          action === 'clear' ||
          (action === 'sensitive' && risk(name, column.comment, terms))
        )
          next.delete(name);
        else if (action !== 'sensitive' && !(read && meili && structureOnlyField(name))) {
          if (risk(name, column.comment, terms)) high++;
          else next.add(name);
        }
      }
    if (action === 'read' && fields.length) {
      if (!catalog.has(object) || fields.some((f) => !columns.some((c) => c.name === f))) {
        setLimitError('字段未加载或已变化，请核对后重试。');
        return;
      }
      for (const column of columns) if (risk(column.name, column.comment, terms) && next.delete(column.name)) high++;
    }
    if (next.size > 100) {
      setLimitError(limitMessage);
      return;
    }
    if (action === 'read' && !next.size) {
      setLimitError('没有可批量查询的字段，请手动勾选。');
      return;
    }
    if (action === 'read' && level !== 'query') { setAccess('query'); setCeiling(globalSettings.ceiling); }
    updateScope([...next], read);
    if (high) setBatchNote(`已跳过 ${high} 个敏感字段，可单独勾选。`);
  }
  const revoking = policyChanged && access === 'deny';
  const nextScope = revoking ? [] : pair ? scope : original;
  const savedWrites = revoking ? [] : pair ? nextWrites : originalWrites;
  const listedScope = level === 'deny' ? original : scope;
  const delta = useMemo(() => differences(original, nextScope), [original, nextScope]);
  const changedObjects = useMemo(() => new Set([...delta.added, ...delta.removed].map(objectKey)), [delta]);
  const sensitive = (constraintChanged || grantExpired ? nextScope : delta.added).flatMap((entry) => {
    const known = new Map(catalog.get(objectKey(entry))?.map((c) => [c.name, c.comment]));
    return entry.fields
      .filter((name) => risk(name, known.get(name), terms))
      .map((name) => objectLabel(entry) + ' / ' + name);
  });
  const production = isProduction(environment);
  const savedLevel = reason || grantExpired || missingFile || !existing ? 'deny' : existing.effective;
  function applyTemplate(duration: number | null, limit: number, size = 256, timeout = 30) {
    // 切换模板可以替换上个模板的值，但不能放宽已保存或手工输入的限制。
    const now = Math.floor(Date.now() / 1000);
    const draft = manual.current;
    const bound = Math.min(duration ? now + duration : Infinity,
      !grantExpired && existing?.expiresAt ? existing.expiresAt : Infinity,
      draft.until && draft.until > now ? draft.until : Infinity);
    setUntil(localDateTime(Number.isFinite(bound) ? bound : undefined));
    setRows(String(Math.min(limit, existing?.pageLimit ?? 100, draft.rows ?? 100)));
    setKib(String(Math.min(size, existing?.pageKib ?? 256, draft.kib ?? 256)));
    setSeconds(String(Math.min(timeout, existing?.timeoutSeconds ?? 30, draft.seconds ?? 30)));
    setByName(false);
  }
  function editLimit(key: 'rows' | 'kib' | 'seconds', input: HTMLInputElement) {
    manual.current[key] = input.validity.valid && input.value ? input.valueAsNumber : undefined;
    ({ rows: setRows, kib: setKib, seconds: setSeconds })[key](input.value);
    setByName(false);
  }
  async function save() {
    if (!scopePolicy || !client) throw Error('密钥或连接策略不可用，请重新读取。');
    const nextSettings = { ...scopePolicy.settings, defaultAccess: access ?? parentSettings.defaultAccess, ceiling: access === null ? parentSettings.ceiling : ceiling, write: writePolicy };
    const update = { settings: nextSettings, revision: scopePolicy.revision, followsParent: access === null, parentRevision: scopePolicy.parentRevision, parentScopeId: scopePolicy.parentScopeId, targetRevision: profile.revision };
    const target = `密钥「${client.name}」在连接「${profile.name}」`;
    const changes = revoking && existing
      ? `${target}的对象授权将被撤销。收回的权限需要重新授予。`
      : policyChanged && level === 'deny' && existing
        ? `${target}将暂停访问。保留精确清单，放宽限制后原授权可能恢复。`
        : policyChanged && level === 'structure' && original.some((item) => item.query)
          ? `${target}将失去记录读取权限。${pair ? '按预览更新精确清单。' : '保留精确清单，放宽限制后原授权可能恢复。'}`
          : '';
    const lines = [
      `${production ? '生产环境 · ' : ''}${target} · ${client.id.slice(0, 8)} · ${access === null ? '跟随上级' : '独立设置'} · ${names[level]}`,
    ];
    if (policyChanged) lines.push(`Agent 写入策略 · ${writePolicy === 'disabled' ? '禁止' : writePolicy === 'confirm' ? '每次确认' : '默认允许'}。全局设置仍限制最高权限。`);
    if (changes) lines.push(changes);
    if (savedWrites.length && !writesEnabled) lines.push('保留已配置的写入动作，当前限制下不能执行。');
    else if (nextWrites.length) lines.push('Agent 写入涉及 ' + nextWrites.length + ' 张表，' + (writePolicy === 'allow' ? '已授权动作将免确认执行。' : '每次写入前确认。'));
    else if (originalWrites.length) lines.push('保存后将移除该连接的 Agent 写入授权。');
    if (pair && client) {
      lines.push(`密钥「${client.name}」 · ${scope.length} 个对象 · ${fieldCount(scope)} 个字段`);
      if (existing && constraintChanged)
        lines.push(
          `原限制 · ${existing.expiresAt ? new Date(existing.expiresAt * 1000).toLocaleString() : '跟随密钥'} · 每页 ${existing.pageLimit} 行 / ${existing.pageKib} KiB · ${existing.timeoutSeconds} 秒`
        );
      lines.push(
        `本连接 · ${grantExpiresAt ? new Date(grantExpiresAt * 1000).toLocaleString() + ' 到期' : '跟随密钥有效期'} · 每页最多 ${pageLimit} 行 / ${pageKib} KiB · 读取超时 ${timeoutSeconds} 秒`
      );
      if (grantExpired) lines.push('原授权已到期，本次将重新授予下列范围。');
      lines.push(
        `新增 ${fieldCount(delta.added)} · 移除 ${fieldCount(delta.removed)} · 保留 ${fieldCount(delta.same)} 个字段权限`
      );
      if (existing) lines.push('未列入新范围的权限将移除，旧游标失效。');
      if (needsName) lines.push(nameConfirmation(adapter.id));
      if (sensitive.length) lines.push(`包含 ${sensitive.length} 个疑似敏感字段，请确认可以提供给外部客户端。`);
    } else if (!changes) lines.push('仅更新此密钥的连接权限，不新增对象或字段授权。');
    if (
      !(await confirmAction('确认 MCP 权限', lines.join('\n'), '确认应用', [
        { title: '受影响的密钥与连接', text: changes, expanded: true },
        { title: '保存后的 Agent 写入配置', text: writeScopeText(savedWrites), expanded: true },
        { title: '原 Agent 写入权限', text: writeScopeText(originalWrites), expanded: true },
        { title: '敏感字段', text: sensitive.join('\n'), expanded: true },
        { title: '新增权限', text: scopeText(delta.added), expanded: true },
        { title: '移除权限', text: scopeText(delta.removed), expanded: true },
        { title: '原范围', text: scopeText(original) },
        { title: '保存后范围', text: scopeText(nextScope), expanded: constraintChanged || grantExpired },
      ]))
    )
      return;
    if (writePolicy === 'allow' && globalSettings.write !== 'disabled' && level === 'query' && (policyChanged || writeGrantChanged)) {
      const confirmed = await confirmAction('确认此连接默认允许写入',
        '密钥「' + client.name + '」在连接「' + profile.name + '」上已授权的 SQLite 写入将跳过逐次确认。取消将放弃本次保存。',
        '启用默认允许', [{ title: '免确认写入范围', text: writeScopeText(nextWrites), expanded: true }]);
      if (!confirmed) return;
    }
    if (expired(client) || (pair && grantExpiresAt != null && expired({ expiresAt: grantExpiresAt })))
      throw Error('密钥或授权已到期，请核对有效期后重新预览。');
    if (pair && client) {
      await api.pairAgent(client.name, id, scope, needsName && byName, targetRevision, {
        client: client.id,
        generation: client.generation,
        replace: existing?.id,
        intent,
        scopePolicy: update,
        grantExpiresAt,
        pageLimit,
        pageKib,
        timeoutSeconds,
        writeGrants: nextWrites,
      });
    } else await api.changeScopePolicy(client.id, 'connection', id, update);
    await saved(pair ? '对象和字段权限已保存' : '连接规则已保存');
  }
  if (client && !scopePolicy) {
    return (
      <>
        <div className="dialog-fields">
          {scopePolicyError ? (
            <p role="alert" className="error">
              无法读取密钥「{client.name}」的连接权限。{scopePolicyError}{' '}
              <button type="button" disabled={parentBlocked || scopePolicyLoading} onClick={() => setScopePolicyRetry(n => n + 1)}>
                重新读取权限
              </button>
            </p>
          ) : (
            <p role="status">正在读取密钥「{client.name}」的连接权限…</p>
          )}
          {feedback}
        </div>
        <footer className="dialog-footer">
          <button type="button" disabled={parentBlocked} onClick={dismiss}>取消</button>
        </footer>
      </>
    );
  }
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        if (canSubmit) void perform(save);
      }}
    >
      <fieldset
        disabled={blocked || !!progress}
        className="dialog-fields"
        onKeyDown={(e) => {
          if (!isImeKey(e.nativeEvent) && e.key === 'Enter' && e.target instanceof HTMLInputElement) e.preventDefault();
        }}
      >
        <div className="agent-primary">
        <div className="mcp-split rules-row">
          <div className="agent-mode" role="group" aria-label="权限类型">
            <button type="button" aria-pressed={tab === 'read'} onClick={() => setTab('read')}>
              <Eye size={15} />读取
            </button>
            {adapter.id === 'sqlite' && <button type="button" aria-pressed={tab === 'write'} disabled={!canEdit}
              onClick={() => setTab('write')}><PenLine size={15} />写入{nextWrites.length > 0 && ` · ${nextWrites.length}`}</button>}
          </div>
          <div className="access-choices" role="group" aria-label="读取权限" hidden={tab !== 'read'}>
            {levels.map((value) => (
              <button
                key={value}
                type="button"
                data-rule={value}
                aria-pressed={level === value}
                disabled={
                  value === 'query'
                    ? disabledRead
                    : value === 'structure' && (!adapter.agentStructure || globalSettings.ceiling === 'deny')
                }
                onClick={() => choose(value, value === 'query')}
              >
                {names[value]}
              </button>
            ))}
          </div>
          <span className="access-level" title="这里只显示精确清单。有效权限请在侧栏的 MCP 权限中核对，数据库账号及对象状态在调用时复核。">
            {existing
              ? `精确清单 · ${names[savedLevel] ?? '待核对'} · ${original.length} 个对象 · ${fieldCount(original)} 个字段`
              : '暂无精确清单'}
          </span>
        </div>
        {existing && level === 'deny' && policyChanged && <p className="error">{revoking ? '将撤销此密钥的连接授权，恢复访问后需重新授权。' : '当前限制下暂停访问，精确清单保留。放宽后原授权可能恢复。'}</p>}
        {adapter.agentStructure && !adapter.agentQuery && <p>仅支持查看结构</p>}
        {(reason || existing?.restriction) && <p role="status">{reason || existing?.restriction}</p>}
        {adapter.agentStructure && (!data.clients.length || settings.paused || (client && (client.paused || expired(client)))) &&
          <button type="button" className="bordered manage-keys" onClick={goToKeys}>{data.clients.length ? '管理密钥' : '前往创建密钥'}</button>}
        {canEdit && !!missing.size && <p role="alert" className="mcp-risk">有 {missing.size} 个对象或字段不可用，请移除失效项或撤销授权。</p>}
        {missingFile && <p className="error">已失效。旧授权未绑定数据库文件，须重新配对。</p>}
        {missingName && (
          <p className="error">
            {adapter.agentStructureByName ? '已失效。' : '查询已失效。'}旧授权缺少按名称确认，须重新配对。
          </p>
        )}
        {canEdit && adapter.id === 'sqlite' && (
          <section className="agent-write-policy" hidden={tab !== 'write'} aria-label="本连接 Agent 写入策略">
            <span>SQLite 普通表 · 单行操作</span>
            <label>写入确认方式
              <select aria-label="本连接写入确认方式" value={writePolicy} disabled={blocked || globalSettings.write === 'disabled'} onChange={(event) => {
                if (access === null) {
                  setAccess(parentSettings.defaultAccess);
                  setCeiling(parentSettings.ceiling);
                }
                setByName(false);
                setWritePolicy(event.target.value as AgentPolicy['write']);
                // 禁写后不再携带尚未确认的新动作；仅保存策略不会改写已存清单。
                if (event.target.value === 'disabled') setWriteGrants([]);
              }}>
                <option value="disabled">禁止 Agent 写入</option>
                <option value="confirm">每次写入前确认</option>
                <option value="allow">默认允许</option>
              </select>
            </label>
            {globalSettings.write === 'disabled' ? <span>全局已禁止写入</span> : writePolicy === 'allow' && (
              <span className="error">已授权动作免逐次确认</span>
            )}
            {!allowQuery && <p>请先在读取中允许查询。</p>}
          </section>
        )}
        {incompleteWrite && <p role="status" className="error">{incompleteWrite}</p>}
        {canEdit && (
          <>
            {exactKind && (
              <div className="field-row exact-object">
                <label>
                  {exactLabel}
                  <input
                    autoComplete="off"
                    spellCheck={false}
                    maxLength={1024}
                    placeholder={adapter.id === 'etcd' ? 'UTF-8 文本或 hex: 前缀' : undefined}
                    value={exactName}
                    onChange={(e) => setExactName(e.target.value)}
                  />
                </label>
                <button
                  type="button"
                  className="bordered"
                  disabled={!exactName}
                  onClick={() =>
                    void perform(async () => {
                      const candidate: SchemaObject = { name: exactName, schema: null, kind: exactKind };
                      const checked = await api.describe(id, candidate, targetRevision);
                      setCatalog((prev) => new Map(prev).set(objectKey(candidate), checked));
                      if (!objects.some((o) => o.name === exactName)) setObjects([...objects, candidate]);
                      selectObject(objectKey(candidate));
                      setExactName('');
                    })
                  }
                >
                  核对{exactKind === 'node' ? '节点' : '键名'}
                </button>
              </div>
            )}
            {catalogError && (
              <div role="alert" className="error">
                {catalogError}{' '}
                <button type="button" onClick={retryRead}>
                  重试读取对象
                </button>
              </div>
            )}
            {pausedRead && (
              <p role="status">
                已停止加载。
                <button type="button" onClick={retryRead}>
                  重新加载
                </button>
              </p>
            )}
            <div className="access-tabs access-choices">
              <button type="button" aria-pressed={pane === 'objects'} onClick={() => setPane('objects')}>
                {pane === 'fields' && <ArrowLeft size={14} />}对象
              </button>
              <button type="button" aria-pressed={pane === 'fields'} disabled={!selected} onClick={() => setPane('fields')}>
                {tab === 'write' ? '写入动作' : '字段'}{selected ? ' · ' + fields.length : ''}
              </button>
            </div>
            <div className="access-panes" data-pane={pane}>
              <AccessTree
                items={directory.items}
                scope={scope}
                original={original}
                changed={changedObjects}
                current={object}
                catalog={catalog}
                meili={meili}
                readOnly={tab === 'write'}
                toggle={(items, state) => void batch(items, state === 'none' ? (allowQuery ? 'selectQuery' : 'select') : 'remove')}
                loading={catalogBusy || fieldBusy}
                open={selectObject}
                onSearchAll={(items) => void batch(items)}
              />
              <section className="agent-fields" aria-label="字段权限">
                {!selected ? (
                  <div className="access-empty">{tab === 'write' ? '选择已允许查询的表' : '选择对象以查看字段'}</div>
                ) : (
                  <>
                    <div className="mcp-split field-heading">
                      <strong ref={fieldHeading} tabIndex={0}>{objectLabel(selected)}</strong>
                      <span>
                        已选 {fields.length} / {columns.length}
                      </span>
                    </div>
                    {fieldError && (
                      <div role="alert" className="error">
                        {fieldError}{' '}
                        <button type="button" onClick={retryRead}>
                          重试读取字段
                        </button>
                      </div>
                    )}
                    {!!columns.length && tab === 'read' && (
                      <>
                        <div className="field-tools">
                          <SearchInput
                            placeholder="搜索字段"
                            aria-label="搜索字段"
                            value={fieldFilter}
                            onValueChange={setFieldFilter}
                          />
                          <button type="button" data-fields="all" onClick={() => selectFields('all')}>
                            {filtered ? '全选匹配' : '全选'}
                          </button>
                          <button type="button" data-fields="clear" onClick={() => selectFields('clear')}>
                            {filtered ? '清空匹配' : '清空'}
                          </button>
                          <button type="button" onClick={() => selectFields('sensitive')}>
                            排除敏感
                          </button>
                          {!!savedFields.size && <label className="check"><input type="checkbox" checked={onlySavedFields}
                            onChange={(e) => setOnlySavedFields(e.target.checked)}/>仅已保存字段</label>}
                        </div>
                        {!visible.length && <p className="access-empty">没有匹配字段。</p>}
                        <FieldList
                          columns={visible}
                          fields={fields}
                          query={fieldQuery}
                          meili={meili}
                          update={updateScope}
                          search={object + fieldFilter + onlySavedFields}
                          terms={terms}
                        />
                        <div className="mcp-split field-actions">
                          <label className="check">
                            <input
                              type="checkbox"
                              className="scope-query"
                              disabled={!fields.length || !allowQuery || !queryable}
                              checked={!!selectedScope?.query}
                              onChange={(e) => updateScope(fields, e.target.checked)}
                            />
                            查询所选字段
                          </label>
                          <button
                            className="bordered"
                            type="button"
                            data-fields="read"
                            disabled={disabledRead || !queryable || !!selectedScope?.query}
                            hidden={!!fields.length && allowQuery}
                            onClick={() => selectFields('read')}
                          >
                            {fields.length ? '允许查询' : filtered ? '查询匹配字段' : '全选并查询'}
                          </button>
                        </div>
                      </>
                    )}
                    {tab === 'write' && !selectedScope?.query && <p>请先允许查询此表的字段。</p>}
                    {tab === 'write' && adapter.id === 'sqlite' && selectedScope?.query && <div className="write-actions" role="group" aria-label={objectLabel(selected) + ' Agent 写入授权'}>
                          <strong>Agent 写入动作</strong>
                          {(['insert','update','delete'] as const).map((action) => {
                            const grant = selectedWrite;
                            const checked = !!grant?.actions.includes(action);
                            return <label className="check" key={action}>
                              <input type="checkbox" aria-label={`${objectLabel(selected)} ${action === 'insert' ? '新增' : action === 'update' ? '更新' : '删除'}`}
                                disabled={!writesEnabled || (!checked && (!!writeIssue || (action !== 'delete' && !writeColumns.some(column => fields.includes(column.name) && (action === 'insert' || !column.primaryKey)))))}
                                checked={checked} onChange={(event) => {
                                const actions = new Set(grant?.actions ?? []);
                                event.target.checked ? actions.add(action) : actions.delete(action);
                                const next = writeGrants.filter((item) => item.object !== selected.name);
                                const retained = (grant?.fields ?? []).filter(field => actions.has('insert') || (actions.has('update') && writeColumns.some(column => column.name === field && !column.primaryKey)));
                                if (actions.size) next.push({ object: selected.name, actions: [...actions], fields: retained });
                                setByName(false);
                                setWriteGrants(next);
                              }}/>{action === 'insert' ? '允许新增' : action === 'update' ? '允许更新' : '允许删除'}
                            </label>;
                          })}
                          {selectedWrite?.actions.includes('delete') && <p className="muted">删除操作会核对所有已授权字段的原值。</p>}
                          {!!selectedWrite?.actions.some((action) => action === 'insert' || action === 'update') && <div className="write-field-list"><small>可写字段（主键仅限新增）</small>{writeColumns.filter((column) => column.writable && (selectedWrite.actions.includes('insert') || !column.primaryKey)).map((column) => <label className="check" key={column.name}>
                            <input type="checkbox" aria-label={selected.name + ' 可写字段 ' + column.name} checked={selectedWrite.fields.includes(column.name)} disabled={!writesEnabled || !fields.includes(column.name)} onChange={(event) => {
                              setByName(false);
                              const fields = new Set(selectedWrite.fields);
                              event.target.checked ? fields.add(column.name) : fields.delete(column.name);
                              const next = writeGrants.filter((item) => item.object !== selected.name);
                              const actions = selectedWrite.actions.filter((action) => action === 'delete' || fields.size > 0);
                              if (actions.length) next.push({ object: selected.name, actions, fields: [...fields] });
                              setWriteGrants(next);
                            }}/>{column.name}
                          </label>)}</div>}
                          {writesEnabled && writeIssue && <p role="status" className="muted">{writeIssue}</p>}
                          {writesEnabled && metadata?.error && <button type="button" className="bordered" onClick={() => {
                            setWriteMetadata(previous => {
                              const next = new Map(previous);
                              next.delete(selected.name);
                              return next;
                            });
                          }}>重新读取表结构</button>}
                    </div>}
                    {!columns.length && !fieldBusy && !fieldError && !pausedRead && <p>此对象没有可授权字段。</p>}
                    {meili && (
                      <p>查询仅支持顶层字段。对象或数组会返回完整 JSON。{structureOnly && '请先取消勾选仅结构字段。'}</p>
                    )}
                  </>
                )}
              </section>
            </div>
            {tab === 'read' && !!picked.length && (
              <details className="agent-exclude">
                <summary><ChevronRight size={16} />批量调整 · {picked.length} 个已选对象</summary>
                <div className="batch-tools">
                  <button type="button" disabled={!allowQuery || fieldBusy} onClick={() => void batch(picked, 'query')}>查询所选字段</button>
                  <button type="button" disabled={fieldBusy} onClick={() => void batch(picked, 'structure')}>仅查看结构</button>
                  <button type="button" disabled={fieldBusy} onClick={() => void batch(picked, 'sensitive')}>排除敏感字段</button>
                  <textarea rows={2} spellCheck={false} aria-label="跨表排除字段名" placeholder="字段名，逗号或换行分隔"
                    value={exclude} onChange={(event) => setExclude(event.target.value)} />
                  <button type="button" disabled={fieldBusy || !exclude.trim()} onClick={() => void batch(picked, 'exclude')}>跨表排除</button>
                </div>
              </details>
            )}
            {adapter.id === 'kwdb' && <p>时序库仅支持结构授权</p>}
            {adapter.id === 'duckdb' && <p>替换数据库文件后须重新配对。</p>}
          </>
        )}
        {!!listedScope.length && (
          <details className="grant-list" open={!!missing.size || !!missingName || !!missingFile || level === 'deny'}>
            <summary>
              <ChevronRight size={16} />{revoking ? '此密钥将撤销的范围' : level === 'deny' ? '已保存的精确范围' : '查看草稿范围'} · {listedScope.length} 个对象 · {fieldCount(listedScope)} 个字段
            </summary>
            <ul className="agent-grants" aria-label="授权预览">
              {listedScope.map((entry) => (
                <li key={objectKey(entry)}>
                  <div>
                    <strong>{objectLabel(entry)}</strong>
                    {missing.has(objectKey(entry)) && <span className="error"> · 对象或字段未找到</span>}
                    <p>
                      {entry.fields.join('、')} ·{' '}
                      {level === 'deny'
                        ? (revoking ? '将撤销' : '暂停访问')
                        : missingFile || missingName
                          ? '需重新配对'
                          : invalidDate
                            ? '已到期'
                            : entry.query
                              ? '只读查询'
                              : '仅结构'}
                    </p>
                  </div>
                  {canEdit && (
                    <>
                      <button
                        type="button"
                        disabled={!directory.byKey.has(objectKey(entry))}
                        onClick={() => selectObject(objectKey(entry))}
                      >
                        编辑
                      </button>
                      <button
                        type="button"
                        aria-label={'移除 ' + objectLabel(entry)}
                        onClick={() => {
                          setByName(false);
                          changeReadScope(scope.filter((o) => objectKey(o) !== objectKey(entry)));
                        }}
                      >
                        移除
                      </button>
                    </>
                  )}
                </li>
              ))}
            </ul>
          </details>
        )}
        {canEdit && (invalidLimit || invalidDate || invalidBytes || invalidTimeout) && (
          <p role="alert" className="error">
            {invalidLimit ? '每页行数应为 1 至 100 的整数。' : invalidBytes ? '每页数据量应为 1 至 256 KiB 的整数。' : invalidTimeout ? '读取超时应为 1 至 30 秒的整数。' : '授权时间已过，请设置未来的到期时间或选择跟随密钥。'}
          </p>
        )}
        {(production || !!sensitive.length) && pair && (
          <p className="mcp-risk">
            {production && '生产环境'}{production && !!sensitive.length && ' · '}
            {sensitive.length ? `涉及 ${sensitive.length} 个疑似敏感字段。` : ''}
          </p>
        )}
        {showNameCheck && (
          <label className="check">
            <input
              ref={nameCheck}
              type="checkbox"
              className="confirm-name"
              checked={byName}
              onChange={(e) => setByName(e.target.checked)}
            />
            {nameConfirmation(adapter.id)}
          </label>
        )}
        {canEdit && !scope.length && existing && <p>移除全部对象需撤销该密钥的授权。</p>}
        </div>
        <div className="grant-settings" aria-label="高级设置">
          <details className="grant-limits" open={grantExpired || undefined}>
            <summary><ChevronRight size={16} />高级设置</summary>
            <div className="mcp-split agent-source">
              <strong>精确授权与写入</strong>
              <span>{access === null ? `跟随${parentScopeName}` : '独立设置'} · 有效上限 {names[settings.ceiling]}</span>
              <span>{parentScopeName} · {names[parentSettings.defaultAccess]} · 上限 {names[parentSettings.ceiling]}</span>
              <div className="access-choices">
                <button type="button" data-rule="follow" aria-pressed={access === null} onClick={() => choose(null)}>跟随上级</button>
                <button type="button" data-rule="copy" title="将上级精确授权和写入设置填入草稿，不修改动态规则" onClick={() => {
                  choose(null);
                  setAccess(parentSettings.defaultAccess);
                }}>代入精确配置</button>
              </div>
            </div>
            {canEdit && <div className="agent-limits">
            <strong>期限与限制</strong>
            <div className="access-choices">
              <button type="button" onClick={() => applyTemplate(3600, 10)}>临时排查 · 1 小时 / 10 行</button>
              <button type="button" onClick={() => applyTemplate(86400, 50)}>单日分析 · 1 天 / 50 行</button>
              <button type="button" onClick={() => applyTemplate(604800, 100)}>一周报表 · 7 天 / 100 行</button>
            </div>
            <div className="grant-controls">
              <label>授权到期时间<input aria-label="本连接到期时间" type="datetime-local" step="1" value={until} onChange={(e) => {
                manual.current.until = Date.parse(e.target.value) / 1000;
                setUntil(e.target.value);
                setByName(false);
              }}/></label>
              <button type="button" onClick={() => {
                manual.current.until = undefined;
                setUntil('');
                setByName(false);
              }}>跟随密钥</button>
              <label>每页最多返回行数<input type="number" min="1" max="100" aria-invalid={invalidLimit} value={rows} onChange={(e) => editLimit('rows', e.target)}/></label>
              <label>每页数据量（KiB）<input type="number" min="1" max="256" value={kib} aria-invalid={invalidBytes} onChange={(e) => editLimit('kib', e.target)}/></label>
              <label>读取超时（秒）<input type="number" min="1" max="30" value={seconds} aria-invalid={invalidTimeout} onChange={(e) => editLimit('seconds', e.target)}/></label>
            </div>
            {preferences && <GrantTemplates preferences={preferences} apply={applyTemplate} expiresAt={grantExpiresAt}
              limits={{pageLimit, pageKib, timeoutSeconds}} invalid={invalidLimit || invalidDate || invalidBytes || invalidTimeout}/>}
            </div>}
          </details>
        </div>
      </fieldset>
      <div className="access-status">
        {(progress || fieldBusy || catalogBusy) && (
          <div role="status">
            {progress || (fieldBusy ? '正在加载字段…' : '正在读取对象…')}
            <button type="button" onClick={stopRead}>
              停止加载
            </button>
          </div>
        )}
        {limitError && (
          <div role="alert" className="error">
            {limitError}
          </div>
        )}
        {batchNote && <div role="status">{batchNote}</div>}
        {feedback}
      </div>
      <footer className="dialog-footer">
        {existing && (
          <button
            type="button"
            className="danger"
            disabled={blocked || !!progress}
            onClick={() =>
              void perform(async () => {
                if (
                  !(await confirmAction(
                    '撤销授权',
                    `撤销「${existing.name}」对「${profile.name}」的全部访问权限？\n${scopeText(existing.objects)}\n该页未保存的更改将丢弃。`,
                    '撤销授权'
                  ))
                )
                  return;
                await api.revokeAgent(existing.id, data.policy.stateRevision);
                await saved('连接授权已撤销');
              })
            }
          >
            撤销此密钥授权
          </button>
        )}
        <span className="draft-count" role="status" aria-atomic="true">
          授权草稿 · {nextScope.length} 个对象 · {fieldCount(nextScope)} 个字段
        </span>
        {showNameCheck && !byName && (
          <button
            type="button"
            className="review-name"
            disabled={blocked || !!progress}
            onClick={() => {
              nameCheck.current?.focus({ preventScroll: true });
              nameCheck.current?.parentElement?.scrollIntoView({ block: 'nearest' });
            }}
          >
            前往确认按名称授权
          </button>
        )}
        <div className="spacer" />
        {hasDraft && (
          <button
            type="button"
            disabled={blocked || !!progress}
            onClick={() => {
              setAccess(scopePolicy?.followsParent ? null : scopePolicy?.settings.defaultAccess ?? null);
              setCeiling(scopePolicy?.settings.ceiling ?? 'query');
              setWritePolicy(scopePolicy?.settings.write ?? 'disabled');
              setScope(original);
              setWriteGrants(existing?.writeGrants ?? []);
              setExactName('');
              setExclude('');
              setByName(false);
              setTab('read');
              setLimitError('');
              setBatchNote('');
              manual.current = {};
              setUntil(localDateTime(existing?.expiresAt));
              setRows(String(existing?.pageLimit ?? 100));
              setKib(String(existing?.pageKib ?? 256));
              setSeconds(String(existing?.timeoutSeconds ?? 30));
            }}
          >
            还原草稿
          </button>
        )}
        <button type="button" disabled={blocked} onClick={dismiss}>
          返回
        </button>
        <button type="submit" className="primary" disabled={!canSubmit}>
          预览并应用
        </button>
      </footer>
    </form>
  );
}
