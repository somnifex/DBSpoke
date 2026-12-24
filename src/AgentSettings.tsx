import { useContext, useEffect, useRef, useState } from 'react';
import { Check, Copy, Plug, Activity, ChevronRight, CheckCircle2, CircleAlert, Plus, ShieldCheck } from 'lucide-react';
import { api, type AgentGroup, type AgentPolicy, type HttpStatus, type ScopePolicySnapshot } from './api';
import { GroupMembers } from './GroupMembers';
import { effectiveAccess, impactText, isProduction, levels, names, type AgentData } from './AgentPolicy';
import { PreferencesContext } from './preferences';
import { confirmAction } from './confirmAction';
import { isImeKey } from './ime';
import './agent.css';

export function CopyField({ value, label }: { value: string; label: string }) {
  const input = useRef<HTMLInputElement>(null);
  const [copyState, setCopyState] = useState<'idle' | 'copying' | 'copied' | 'manual'>('idle');
  useEffect(() => {
    if (copyState !== 'copied') return;
    const timer = setTimeout(() => setCopyState('idle'), 2200);
    return () => clearTimeout(timer);
  }, [copyState]);
  useEffect(() => {
    if (copyState !== 'manual') return;
    input.current?.focus();
    input.current?.select();
  }, [copyState]);
  async function copy() {
    if (copyState === 'copying') return;
    setCopyState('copying');
    try {
      await navigator.clipboard.writeText(value);
      setCopyState('copied');
    } catch {
      setCopyState('manual');
    }
  }
  return (
    <div className="mcp-copy">
      <div className="field-row">
        <input
          ref={input}
          type="text" readOnly
          aria-label={label}
          autoComplete="off"
          spellCheck={false}
          value={value}
        />
        <button type="button" aria-label={'复制' + label} className="bordered" aria-disabled={copyState === 'copying'} onClick={() => void copy()}>
          {copyState === 'copied' ? <Check size={15} /> : <Copy size={15} />}复制
        </button>
      </div>
      <span role="status">
        {copyState === 'copying' && '正在复制…'}
        {copyState === 'copied' && '已复制'}
        {copyState === 'manual' && '复制失败，请手动复制。'}
      </span>
    </div>
  );
}

const writeLabel = {disabled: '禁止', confirm: '每次确认', allow: '默认允许'};

export type AgentDraft = {
  port?: string;
  terms?: string;
  newGroupName?: string;
  rename?: { id: string; original: string; name: string };
};
function parseTerms(text: string) {
  return [...new Set(text.split(/[,，\n]/).map((s) => s.trim()).filter(Boolean))];
}

export function AgentSettings({ data, reload, lock, draft, edit, groupsOnly, currentId, selectKey, onHttp }: {
  data: AgentData; reload: () => Promise<void>; lock: (busy: boolean) => void;
  draft: AgentDraft; edit: (value: Partial<AgentDraft>) => void;
  groupsOnly: boolean; currentId?: string; selectKey: (id: string) => void;
  onHttp: (status: HttpStatus | undefined) => void;
}) {
  const { labels: environments } = useContext(PreferencesContext);
  const [checked, setChecked] = useState<string[]>([]);
  const [command, setCommand] = useState('');
  const [http, setHttp] = useState<HttpStatus>();
  const savedPort = String(http?.port || '');
  const port = draft.port ?? savedPort;
  const invalidPort = port !== '' && (!/^\d+$/.test(port) || Number(port) < 1024 || Number(port) > 65535);
  const [termsOpen, setTermsOpen] = useState(draft.terms !== undefined);
  const [httpError, setHttpError] = useState('');
  const [pathError, setPathError] = useState('');
  const [error, setError] = useState('');
  const [feedback, setFeedback] = useState('');
  const [busy, setBusy] = useState(false);
  const { newGroupName = '', rename } = draft;
  const editingGroupName = rename?.name ?? '';
  const [groupPolicies, setGroupPolicies] = useState<{
    clientId: string; snapshot: number; items: Record<string, ScopePolicySnapshot>; errors: Record<string, string>;
  }>();
  const [groupPolicyRetry, setGroupPolicyRetry] = useState(0);
  const acting = useRef(false);
  const current = groupsOnly ? data.clients.find(c => c.id === currentId) : undefined;
  const currentGroupPolicies = groupPolicies && groupPolicies.clientId === current?.id && groupPolicies.snapshot === data?.snapshot ? groupPolicies.items : {};
  const settings = data?.policy.settings;
  const overrides = data?.profiles.filter((p) => Object.hasOwn(data.policy.settings.overrides, p.id)) ?? [];
  const selectedOverrides = overrides.filter((p) => checked.includes(p.id));
  const disabled = busy;
  useEffect(() => {
    if (!current || !data) { setGroupPolicies(undefined); return; }
    let active = true;
    const clientId = current.id;
    const snapshot = data.snapshot;
    const items: Record<string, ScopePolicySnapshot> = {};
    const errors: Record<string, string> = {};
    void Promise.all(data.groups.map(async ({ id }) => {
      try { items[id] = await api.scopePolicy(clientId, 'group', id); }
      catch (reason) { errors[id] = String(reason) || '读取失败'; }
    })).then(() => { if (active) setGroupPolicies({ clientId, snapshot, items, errors }); });
    return () => { active = false; };
  }, [current?.id, data?.snapshot, groupPolicyRetry]);
  async function saveGroupPolicy(groupId: string, update: ScopePolicySnapshot['settings'], followsParent: boolean, title: string) {
    if (!current) return;
    const snapshot = currentGroupPolicies[groupId] ?? await api.scopePolicy(current.id, 'group', groupId);
    const parent = snapshot.parentSettings;
    const proposed = followsParent ? parent : update;
    const groupName = data?.groups.find((group) => group.id === groupId)?.name ?? '此分组';
    const preview = [
      groupName + ' · 密钥「' + current.name + '」',
      followsParent ? '恢复跟随全局配置' : '保存为独立配置',
      '默认权限：' + names[snapshot.settings.defaultAccess] + ' → ' + names[proposed.defaultAccess],
      '权限上限：' + names[snapshot.settings.ceiling] + ' → ' + names[proposed.ceiling] + '（全局上限：' + names[parent.ceiling] + '）',
      '写入：' + writeLabel[snapshot.settings.write] + ' → ' + writeLabel[proposed.write],
      '分组策略版本 ' + snapshot.revision + ' · 上级版本 ' + snapshot.parentRevision,
      '已撤销的对象和字段不会因权限放宽而恢复。',
    ];
    if (!(await confirmAction(title, preview.join('\n'), '保存分组策略'))) return;
    if (proposed.write === 'allow' && (snapshot.settings.write !== 'allow' || followsParent !== snapshot.followsParent)) {
      if (!(await confirmAction('启用分组默认允许', groupName + ' · 密钥「' + current.name + '」\n采用此策略的连接将跳过已授权 SQLite 写入的逐次确认。取消将放弃本次修改。', '启用默认允许'))) return;
    }
    const revision = await api.changeScopePolicy(current.id, 'group', groupId, {
      settings: proposed, revision: snapshot.revision, followsParent,
      parentRevision: snapshot.parentRevision, parentScopeId: snapshot.parentScopeId,
    });
    setFeedback(`${groupName} 策略已保存，版本 ${revision}`);
    await reload();
  }
  async function renameGroup(group: AgentGroup) {
    const name = editingGroupName.trim();
    if (!name || name === group.name) return;
    await api.renameAgentGroup(group.id, name, group.revision);
    edit({ rename: undefined });
    setFeedback('分组已重命名为「' + name + '」。');
    await reload();
  }
  function productionWarning(client?: string) {
    const ids = new Set(data?.grants.filter((g) => (!client || g.client === client) && (g.expiresAt == null || g.expiresAt > Date.now()/1000)).map((g) => g.connection));
    const names = data?.profiles.filter((p) => ids.has(p.id) && isProduction(environments[p.id]?.environment)).map((p) => p.name);
    return names?.length ? `\n涉及生产环境「${names.join('」、「')}」，请核对保留的访问范围。` : '';
  }
  const terms = settings?.sensitiveTerms ?? [];
  // 等价的分隔符或重复词只在输入框内保留，避免输入逗号时光标跳回。
  const [termInput, setTermInput] = useState<{ saved: string; text: string }>();
  const savedTerms = terms.join('，');
  const inputTerms = draft.terms ?? (termInput?.saved === savedTerms ? termInput.text : savedTerms);
  const labels = parseTerms(inputTerms);
  const invalidTerms = labels.length > 50 || labels.some((label) => [...label].length > 64);
  async function readEndpoint() {
    setPathError('');
    try {
      setCommand(await api.agentEndpoint());
    } catch (reason) {
      setPathError(String(reason));
    }
  }
  const httpRead = useRef(0);
  async function readHttp(check = false) {
    const seq = ++httpRead.current;
    setHttpError('');
    try {
      const status = await api.httpStatus(check);
      if (seq !== httpRead.current) return;
      setHttp(status);
      onHttp(status);
      if (check) await reload();
    } catch (error) {
      if (seq !== httpRead.current) return;
      setHttp(undefined);
      onHttp(undefined);
      setHttpError(String(error));
    }
  }
  async function configure(enabled: boolean, value: number, applyPort = false) {
    if (
      http?.running &&
      !(await confirmAction(
        enabled ? '更换接口地址' : '关闭本机接口',
        enabled
          ? '更换端口后客户端需更新地址。'
          : '使用此地址的客户端将断开。已保存的授权将保留，stdio 接入不受影响。',
        enabled ? '更换端口' : '关闭接口'
      ))
    )
      return;
    setHttpError('');
    try {
      httpRead.current++;
      const next = await api.configureHttp(enabled, value);
      setHttp(next);
      onHttp(next);
      if (applyPort || draft.port === String(next.port || '')) edit({ port: undefined });
      if (next.enabled === enabled && next.running === enabled && !next.external && !next.error) setFeedback(enabled ? '接口已开启' : '接口已关闭');
    } catch (e) {
      await readHttp();
      setHttpError(String(e));
    }
  }
  useEffect(() => {
    if (groupsOnly) return;
    void readEndpoint();
    void readHttp();
    const refresh = () => { if (!acting.current) void readHttp(); };
    window.addEventListener('focus', refresh);
    return () => { window.removeEventListener('focus', refresh); httpRead.current++; };
  }, []);
  async function run(action: () => Promise<void>) {
    if (acting.current) return;
    acting.current = true;
    lock(true);
    setBusy(true);
    setError('');
    setFeedback('');
    try {
      await action();
    } catch (e) {
      setError(String(e));
    } finally {
      acting.current = false;
      setBusy(false);
      lock(false);
    }
  }
  async function change(patch: Partial<AgentPolicy>) {
    if (!data || !settings) return;
    const next = { ...settings, ...patch };
    const impacts = await api.changePolicy(next, data.policy.revision, false);
    const restored = overrides.filter((p) => !Object.hasOwn(next.overrides, p.id));
    const summary = patch.write
      ? '全局 Agent 写入策略从「' + writeLabel[settings.write] + '」改为「' + writeLabel[patch.write] + '」。' +
        (patch.write === 'disabled'
          ? '所有密钥和连接都将禁止 Agent 写入。已有的写入授权将被移除，重新开启后需再次授权。'
          : '分组和连接的独立设置仍然生效。更改默认行为不会授予写入权限。') +
        (next.paused ? '全局访问仍处于暂停状态。' : '')
      : patch.overrides
      ? `将清除 ${restored.length} 个连接的全局例外，适用于所有密钥。保留各密钥的分组和连接配置。`
      : patch.sensitiveTerms
        ? `保存 ${labels.length} 个附加敏感词。用于标记字段和排除批量只读，不会撤销已有授权。`
        : patch.defaultAccess
          ? `全局默认权限改为「${names[next.defaultAccess]}」。仅影响跟随全局的连接。`
          : patch.ceiling
            ? `权限上限改为「${names[next.ceiling]}」，对所有连接生效。`
            : next.paused
              ? '暂停所有密钥并保留授权。'
              : '恢复所有未单独暂停的有效密钥。' + productionWarning();
    const affected = patch.overrides
      ? restored
          .map((p) => `${p.name} · ${names[settings.overrides[p.id]]} → 清除全局例外`)
          .join('\n')
      : data.profiles.filter((p) => effectiveAccess(settings, p.id) !== effectiveAccess(next, p.id))
          .map((p) => `${p.name} · ${names[effectiveAccess(settings, p.id)]} → ${names[effectiveAccess(next, p.id)]}`).join('\n');
    if (
      !(await confirmAction(
        '确认权限变化',
        summary + '\n' + (impacts.length && patch.paused == null ? '收回的权限需要重新授予。' : '现有授权范围保持不变。'),
        '确认应用',
        [
          { title: patch.overrides ? '清除全局例外的连接' : '全局规则变化（不含密钥独立配置）', text: affected, expanded: true },
          { title: '受影响的授权', text: impactText(data, impacts), expanded: true },
        ]
      ))
    )
      return;
    await api.changePolicy(next, data.policy.revision, true);
    if (patch.overrides) setChecked([]);
    if (patch.sensitiveTerms) {
      edit({ terms: undefined });
      setTermInput(undefined);
    }
    setFeedback('全局设置已保存');
    await reload();
  }
  return (
    <section className="mcp-settings" aria-label={groupsOnly ? "分组权限" : "MCP 接入与默认权限"}>
      {!groupsOnly && <>
      <div className="mcp-line service-line">
        <div className="mcp-split">
          <div className="mcp-title">
            <Plug size={16} />
            <strong>接入接口</strong>
            <span className="muted">仅限本机</span>
          </div>
          {http?.external ? (
            <button className="bordered" disabled={busy} onClick={() => void run(() => readHttp())}>刷新</button>
          ) : http && (
            <button
              role="switch"
              aria-label="本机 HTTP 服务"
              aria-checked={http.running}
              disabled={busy}
              onClick={() => void run(() => configure(!http.running, http.port))}
              className="mcp-switch"
            >
              <span />
              {http.running ? '已开启' : http.enabled ? '重试启动' : '开启服务'}
            </button>
          )}
        </div>
        {http?.endpoint ? (
          <CopyField key={http.endpoint} value={http.endpoint} label="接入接口" />
        ) : (
          <small>
            {http
              ? http.error ? '接口不可用' : http.enabled ? '本机服务未启动' : '本机服务已关闭'
              : httpError
                ? '未能读取接口状态。'
                : '正在读取接口…'}
          </small>
        )}
        {(httpError || http?.error) && (
          <p role="alert" className="error">
            {httpError || http?.error}
            {http && !http.external ? (
              <button className="bordered" disabled={busy} onClick={() => void run(() => configure(true, 0, true))}>
                自动选择端口
              </button>
            ) : (
              <button disabled={busy} onClick={() => void run(() => readHttp())}>
                重试读取接口
              </button>
            )}
          </p>
        )}
        {http?.enabled && !http.running && !http.external && (
          <button disabled={busy} onClick={() => void run(() => configure(false, http.port))}>
            取消自动启动
          </button>
        )}
        {http?.running && (
          <div className="mcp-split mcp-service-status">
            <span className={http.error ? 'error' : 'success'}>
              {http.error ? <CircleAlert size={15} /> : <CheckCircle2 size={15} />}
              {http.error ? '检测未通过' : http.external ? '其他窗口运行中' : http.checked ? '接口检测通过' : '服务运行中'}
            </span>
            <button disabled={busy} onClick={() => void run(() => readHttp(true))}>
              <Activity size={15} />
              检测服务
            </button>
          </div>
        )}
      </div>
            <div className="mcp-split">
              <strong>本机端口</strong>
              <div className="access-choices">
                <input
                  aria-label="本机端口"
                  type="text"
                  inputMode="numeric"
                  aria-invalid={invalidPort}
                  aria-describedby={invalidPort ? 'port-error' : undefined}
                  disabled={!http || http.external}
                  placeholder="自动"
                  value={port}
                  onChange={(e) => {
                    const value = e.target.value;
                    edit({ port: value === savedPort ? undefined : value });
                    setHttpError('');
                  }}
                />
                <button
                  className="bordered"
                  disabled={!http || http.external || invalidPort || (http.running && draft.port === undefined)}
                  onClick={() => void run(() => configure(true, Number(port), true))}
                >
                  {http?.running ? '应用端口' : '应用并开启'}
                </button>
                {draft.port !== undefined && (
                  <button onClick={() => { edit({ port: undefined }); setHttpError(''); }}>还原端口</button>
                )}
              </div>
            </div>
            {invalidPort && <small role="alert" id="port-error" className="error">端口范围为 1024–65535</small>}
            <details className="mcp-help">
              <summary><ChevronRight size={16} />stdio 接入</summary>
              {command ? (
                <>
                  <CopyField value={command} label="stdio 命令" />
                  <p>密钥环境变量 <code>DBSPOKE_AGENT_TOKEN</code></p>
                </>
              ) : pathError ? (
                <p role="alert" className="error">
                  {pathError}
                  <button onClick={() => void readEndpoint()}>重试读取命令</button>
                </p>
              ) : (
                <small>读取中…</small>
              )}
            </details>
          <div className="mcp-line">
            <div className="mcp-split">
              <div className="mcp-title">
                <ShieldCheck size={16} />
                <strong>全局默认权限</strong>
              </div>
              <div className="access-choices" role="group" aria-label="全局默认权限">
                {levels.map((level) => (
                  <button
                    key={level}
                    data-default={level}
                    aria-pressed={settings.defaultAccess === level}
                    disabled={disabled || levels.indexOf(level) > levels.indexOf(settings.ceiling)}
                    onClick={() => {
                      if (level !== settings.defaultAccess) void run(() => change({ defaultAccess: level }));
                    }}
                  >
                    {names[level]}
                  </button>
                ))}
              </div>
            </div>
            <div className="mcp-split mcp-write-default">
              <label htmlFor="mcp-write-mode">全局 Agent 写入策略</label>
              <select id="mcp-write-mode" aria-label="全局 Agent 写入默认行为" disabled={disabled} value={settings.write} onChange={(event) => {
                const write = event.target.value as AgentPolicy['write'];
                if (write === 'allow') void run(async () => {
                  if (!(await confirmAction('启用全局默认允许', '默认允许的 SQLite 连接将跳过已授权写入的逐次确认。', '启用默认允许'))) return;
                  await change({ write });
                });
                else void run(() => change({ write }));
              }}>
                <option value="disabled">禁止 Agent 写入</option><option value="confirm">每次写入前确认</option><option value="allow">默认允许</option>
              </select>
            </div>
            {settings.write === 'allow' && <p className="mcp-risk">已设为默认允许的 SQLite 写入将跳过逐次确认。</p>}
            {settings.ceiling !== 'query' && <small>全局权限上限 · {names[settings.ceiling]}</small>}
            {settings.paused && (
              <p role="status">
                所有密钥均已暂停。
                <button disabled={disabled} onClick={() => void run(() => change({ paused: false }))}>
                  恢复全部
                </button>
              </p>
            )}
          </div>
      </>}
      {error && <p role="alert" className="error">{error} <button disabled={busy} onClick={() => void run(reload)}>重新读取</button></p>}
      {feedback && (
        <p className="success" role="status">
          {feedback}
        </p>
      )}
      <div className="mcp-more">
        {groupsOnly ? <fieldset disabled={busy}>
          {data.clients.length > 0 && <label>密钥<select aria-label="分组权限密钥" value={current?.id ?? ''} onChange={e => selectKey(e.target.value)}>
            <option disabled value="">选择密钥</option>
            {data.clients.map(c => <option key={c.id} value={c.id}>{c.name} · {c.id.slice(0,8)}</option>)}
          </select></label>}
            <section className="mcp-groups" aria-labelledby="mcp-groups-title">
              <h3 id="mcp-groups-title">连接分组</h3>
              {data.groups.map((group) => <div className="mcp-group-row" key={group.id}>
                {rename?.id === group.id ? <div className="mcp-group-rename">
                  <input
                    aria-label={group.name + '分组名称'}
                    autoFocus
                    maxLength={100}
                    value={editingGroupName}
                    onChange={(event) => edit({ rename: { ...rename, name: event.target.value } })}
                    onKeyDown={(event) => {
                      if (isImeKey(event.nativeEvent)) return;
                      if (event.key === 'Escape') { event.preventDefault(); edit({ rename: undefined }); }
                      if (event.key === 'Enter' && editingGroupName.trim() && editingGroupName.trim() !== group.name) void run(() => renameGroup(group));
                    }}
                  />
                  <button type="button" disabled={disabled || !editingGroupName.trim() || editingGroupName.trim() === group.name} onClick={() => void run(() => renameGroup(group))}>保存名称</button>
                  <button type="button" className="bordered" disabled={busy} onClick={() => { edit({ rename: undefined }); }}>取消</button>
                </div> : <><strong>{group.name}</strong><span>{group.connections} 个连接</span>
                  <button type="button" className="bordered" disabled={disabled || !!rename} onClick={() => edit({ rename: { id: group.id, name: group.name, original: group.name } })}>重命名</button>
                </>}
                {current && (() => {
                  const scope = currentGroupPolicies[group.id];
                  if (!scope) {
                    const failure = groupPolicies?.clientId === current.id && groupPolicies.snapshot === data.snapshot && groupPolicies.errors[group.id];
                    return <div className="mcp-group-policy">{failure
                      ? <p role="alert" className="error">读取分组策略失败。{failure} <button type="button" disabled={disabled} onClick={() => setGroupPolicyRetry((value) => value + 1)}>重新读取</button></p>
                      : <small role="status">正在读取分组权限…</small>}</div>;
                  }
                  const { settings: policy, followsParent: follows } = scope;
                  return <div className="mcp-group-policy">
                    <small>{follows ? '跟随全局默认' : '独立策略'} · 上级默认 {names[scope.parentSettings.defaultAccess]} · 全局上限 {names[scope.parentSettings.ceiling]}
                      {follows && <span>Agent 写入策略 {writeLabel[policy.write]}{policy.write === 'allow' && '（仅限已授权动作）'}</span>}
                    </small>
                    {follows && <button type="button" className="bordered" disabled={disabled} onClick={() => void run(() => saveGroupPolicy(group.id, scope.parentSettings, false, '开始独立设置分组权限'))}>独立设置</button>}
                    {!follows && <><label>默认权限
                      <select aria-label={group.name + '默认权限'} disabled={disabled} value={policy.defaultAccess} onChange={(event) => {
                        const access = event.target.value as AgentPolicy['defaultAccess'];
                        void run(() => saveGroupPolicy(group.id, {...policy, defaultAccess: access}, false, '修改分组默认权限'));
                      }}>
                        {levels.map((level) => <option value={level} key={level}>{names[level]}</option>)}
                      </select>
                    </label>
                    <label>权限上限
                      <select aria-label={group.name + '权限上限'} disabled={disabled} value={policy.ceiling} onChange={(event) => {
                        const ceiling = event.target.value as AgentPolicy['ceiling'];
                        void run(() => saveGroupPolicy(group.id, {...policy, ceiling}, false, '修改分组权限上限'));
                      }}>
                        {levels.map((level) => <option value={level} key={level} disabled={levels.indexOf(level) > levels.indexOf(scope.parentSettings.ceiling)}>{names[level]}</option>)}
                      </select>
                    </label></>}
                    {!follows && <label>Agent 写入策略
                      <select aria-label={group.name + ' Agent 写入策略'} disabled={disabled || settings.write === 'disabled'} value={policy.write} onChange={(event) => {
                        const write = event.target.value as AgentPolicy['write'];
                        void run(() => saveGroupPolicy(group.id, {...policy, write}, false, '修改分组写入策略'));
                      }}>
                        <option value="disabled">禁止</option><option value="confirm">每次确认</option><option value="allow">默认允许</option>
                      </select>
                    </label>}
                    {!follows && settings.write === 'disabled' && <small>全局已禁止 Agent 写入</small>}
                    {!follows && <div className="access-choices">
                      <button type="button" className="bordered" disabled={disabled} onClick={() => void run(() => saveGroupPolicy(group.id, scope.parentSettings, true, '恢复分组跟随'))}>恢复跟随全局</button>
                      <button type="button" className="bordered" disabled={disabled} onClick={() => void run(() => saveGroupPolicy(group.id, scope.parentSettings, false, '重新代入全局配置'))}>重新代入全局</button>
                    </div>}
                  </div>;
                })()}
                {current && <GroupMembers key={current.id} group={group} client={current} profiles={data.profiles}
                  stateRevision={data.policy.stateRevision} disabled={disabled || !currentGroupPolicies[group.id]} paused={settings.paused} run={run} reload={reload} />}
                <button type="button" className="mcp-remove-group" disabled={disabled} onClick={() => void run(async () => {
                  if (!(await confirmAction('删除分组', `删除「${group.name}」后，${group.connections} 个连接将移出该分组，跟随分组的连接将保留当前配置，转为独立设置。`, '删除分组'))) return;
                  try {
                    await api.deleteAgentGroup(group.id, group.revision);
                    if (rename?.id === group.id) edit({ rename: undefined });
                  } finally {
                    await reload();
                  }
                })}>删除分组</button>
              </div>)}
              <div className="mcp-group-create">
                <input aria-label="新分组名称" maxLength={100} placeholder="新分组名称" value={newGroupName} onChange={(event) => edit({ newGroupName: event.target.value })} />
                <button type="button" disabled={disabled || !newGroupName.trim()} onClick={() => void run(async () => {
                  await api.createAgentGroup(newGroupName);
                  edit({ newGroupName: undefined });
                  await reload();
                })}><Plus size={15} />新建分组</button>
              </div>
            </section>
        </fieldset> : <fieldset disabled={disabled} className="mcp-management">
            <label>
              所有连接的权限上限
              <select
                value={settings.ceiling}
                onChange={(e) => {
                  const ceiling = e.target.value as AgentPolicy['ceiling'];
                  void run(() => change({ ceiling }));
                }}
              >
                {levels.map((level) => (
                  <option key={level} value={level}>
                    {names[level]}
                  </option>
                ))}
              </select>
            </label>
            <span className="mcp-key-summary" role="status">
              本地授权有效 {new Set(data.grants.filter(g => g.effective !== 'deny' && !settings.paused &&
                (g.expiresAt == null || g.expiresAt > Date.now()/1000) && data.clients.some(c => c.id === g.client && !c.paused &&
                  (c.expiresAt == null || c.expiresAt > Date.now()/1000))).map(g => g.connection)).size} 个连接 · 全局强制禁止 {data.profiles.filter(p => settings.ceiling === 'deny' || settings.overrides[p.id] === 'deny').length} 个 · 全局例外 {overrides.length} 个
            </span>
            <details className="mcp-help" open={termsOpen} onToggle={(e) => setTermsOpen(e.currentTarget.open)}>
              <summary><ChevronRight size={16} />批量恢复与敏感字段</summary>
              {!!overrides.length && <>
                <div className="restore-list" role="group" aria-label="选择要清除全局例外的连接">
                  {overrides.map((p) => <label key={p.id}>
                    <input type="checkbox" checked={checked.includes(p.id)} onChange={(e) => setChecked(e.target.checked ? [...checked, p.id] : checked.filter((id) => id !== p.id))}/>
                    <span>{p.name} · {p.adapter.id}</span><small>{names[settings.overrides[p.id]]}</small>
                  </label>)}
                </div>
                <button className="bordered restore-selected" disabled={!selectedOverrides.length} onClick={() => {
                  const remaining = {...settings.overrides};
                  for (const profile of selectedOverrides) delete remaining[profile.id];
                  void run(() => change({ overrides: remaining }));
                }}>清除所选全局例外（{selectedOverrides.length}）</button>
              </>}
              <button
                className="bordered restore-global"
                disabled={!overrides.length}
                onClick={() => void run(() => change({ overrides: {} }))}
              >
                清除全部全局例外（{overrides.length}）
              </button>
              <label>
                附加高风险词
                <input
                  aria-label="附加高风险词"
                  aria-invalid={invalidTerms}
                  aria-describedby={invalidTerms ? 'term-help' : undefined}
                  placeholder="敏感词，逗号分隔"
                  value={inputTerms}
                  onChange={(e) => {
                    const text = e.target.value;
                    setTermInput({ saved: savedTerms, text });
                    edit({ terms: parseTerms(text).join('，') === savedTerms ? undefined : text });
                  }}
                />
              </label>
              {invalidTerms && <p id="term-help" className="error" role="alert">最多 50 个词，每个最多 64 字。</p>}
              <button
                className="bordered save-terms"
                disabled={invalidTerms || labels.join('，') === savedTerms}
                onClick={() => void run(() => change({ sensitiveTerms: labels }))}
              >
                保存敏感词
              </button>
              {draft.terms !== undefined && (
                <button onClick={() => { edit({ terms: undefined }); setTermInput(undefined); }}>还原敏感词</button>
              )}
            </details>
            <div className="access-choices">
              <button className="pause-all" onClick={() => void run(() => change({ paused: !settings.paused }))}>
                {settings.paused ? '恢复所有密钥' : '暂停所有密钥'}
              </button>
              <button
                onClick={() =>
                  void run(async () => {
                    if (await api.exportAgentSkill()) setFeedback('已导出 SKILL.md');
                  })
                }
              >
                导出 Agent Skill
              </button>
            </div>
          </fieldset>
        }
      </div>
    </section>
  );
}
