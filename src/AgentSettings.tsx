import { useContext, useEffect, useRef, useState } from 'react';
import {
  Check,
  Copy,
  Eye,
  EyeOff,
  KeyRound,
  Plug,
  X,
  Activity,
  ChevronRight,
  CheckCircle2,
  CircleAlert,
  History,
  Plus,
  ShieldCheck,
} from 'lucide-react';
import { api, type AgentGroup, type AgentProfile, type AgentPolicy, type ClientInfo, type HttpStatus, type ScopePolicySnapshot } from './api';
import { AgentAuditDialog } from './AgentAuditDialog';
import { GroupMembers } from './GroupMembers';
import { effectiveAccess, impactText, isProduction, levels, names, useAgentData, useExpiry } from './AgentPolicy';
import { PreferencesContext } from './preferences';
import { confirmAction } from './confirmAction';
import { isImeKey } from './ime';
import { SearchInput } from './SearchInput';
import './agent.css';

function CopyField({ value, label, secret = false }: { value: string; label: string; secret?: boolean }) {
  const input = useRef<HTMLInputElement>(null);
  const [visible, setVisible] = useState(false);
  const [copyState, setCopyState] = useState<'idle' | 'copying' | 'copied' | 'manual'>('idle');
  const masked = secret && !visible;
  useEffect(() => {
    if (copyState !== 'copied') return;
    const timer = setTimeout(() => setCopyState('idle'), 2200);
    return () => clearTimeout(timer);
  }, [copyState]);
  useEffect(() => {
    if (copyState !== 'manual' || masked) return;
    input.current?.focus();
    input.current?.select();
  }, [copyState, masked]);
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
          type={masked ? 'password' : 'text'}
          readOnly
          aria-label={label}
          autoComplete="off"
          spellCheck={false}
          value={value}
        />
        {secret && (
          <button
            type="button"
            className="icon"
            aria-label={visible ? '隐藏密钥' : '显示密钥'}
            title={visible ? '隐藏密钥' : '显示密钥'}
            onClick={() => setVisible(!visible)}
          >
            {visible ? <EyeOff size={16} /> : <Eye size={16} />}
          </button>
        )}
        <button type="button" aria-label={'复制' + label} className="bordered" aria-disabled={copyState === 'copying'} onClick={() => void copy()}>
          {copyState === 'copied' ? <Check size={15} /> : <Copy size={15} />}复制
        </button>
      </div>
      <span role="status">
        {copyState === 'copying' && '正在复制…'}
        {copyState === 'copied' && '已复制'}
        {copyState === 'manual' && (masked
          ? '复制失败，请显示密钥后手动复制。'
          : '已选中，请使用系统复制快捷键。')}
      </span>
    </div>
  );
}

// 明文只驻留在本次签发窗口。刷新列表不会重新生成密钥或关闭窗口。
function NewKey({ name, value, endpoint, close }: { name: string; value: string; endpoint: string; close: () => void }) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const node = dialog.current!;
    node.showModal();
    return () => node.close();
  }, []);
  const http = endpoint.startsWith('http://');
  async function dismiss() {
    if (await confirmAction('关闭密钥窗口', '关闭后无法再次查看密钥。', '已保存，关闭'))
      close();
  }
  return (
    <dialog
      ref={dialog}
      className="mcp-issued"
      aria-labelledby="key-heading"
      onCancel={(e) => {
        e.preventDefault();
        e.stopPropagation();
        void dismiss();
      }}
    >
      <header className="dialog-header">
        <h2 id="key-heading">{name} · 接入信息</h2>
        <button type="button" className="icon" aria-label="关闭密钥窗口" onClick={() => void dismiss()}>
          <X size={16} />
        </button>
      </header>
      <div className="dialog-fields">
        <strong>接入接口 · {http ? 'Streamable HTTP' : '本机 stdio'}</strong>
        <CopyField label="接入接口" value={endpoint} />
        <strong>密钥 · {http ? 'Bearer' : 'DBSPOKE_AGENT_TOKEN'}</strong>
        <CopyField label="密钥" value={value} secret />
        <p id="key-visibility"><CircleAlert size={16} aria-hidden="true" />关闭后无法再次查看密钥。</p>
      </div>
      <footer className="dialog-footer">
        <span className="spacer" />
        <button type="button" className="primary" aria-describedby="key-visibility" onClick={close}>
          已保存密钥
        </button>
      </footer>
    </dialog>
  );
}

// 草稿只随设置窗口保留，签发的密钥原文不进入草稿。
export type AgentDraft = {
  name: string;
  expires: string;
  port?: string;
  terms?: string;
  selected?: string;
  useStdio?: boolean;
  newGroupName?: string;
  rename?: { id: string; original: string; name: string };
};
function parseTerms(text: string) {
  return [...new Set(text.split(/[,，\n]/).map((s) => s.trim()).filter(Boolean))];
}
// 这里只定位连接，所有权限变更仍在连接编辑页确认。
function ConnectionShortcut({ targets, groups, disabled, open }: {
  targets: AgentProfile[];
  groups: AgentGroup[];
  disabled: boolean;
  open: (id: string) => void;
}) {
  const { labels } = useContext(PreferencesContext);
  const [filter, setFilter] = useState('');
  const [selected, setSelected] = useState('');
  const groupNames = new Map(groups.map(group => [group.id, group.name]));
  const term = filter.trim().toLowerCase();
  const options = targets.map(({ id, name, adapter, groupId }) => ({
    id, label: [name, groupId && groupNames.get(groupId), labels[id]?.environment, adapter.id].filter(Boolean).join(' · '),
  }));
  const matches = options.filter(option => option.label.toLowerCase().includes(term));
  const chosen = matches.length === 1 ? matches[0] : matches.find(option => option.id === selected);
  return <div className="mcp-split mcp-next">
    {targets.length > 1 && <SearchInput aria-label="筛选授权连接" placeholder="连接、分组、环境或驱动" disabled={disabled}
      value={filter} onValueChange={text => { setFilter(text); setSelected(''); }} />}
    <select aria-label="选择要授权的连接" value={chosen?.id ?? ''} disabled={disabled || !matches.length} onChange={e => setSelected(e.target.value)}>
      <option value="" disabled>{matches.length ? '选择连接（' + matches.length + '）' : '没有匹配的连接'}</option>
      {matches.map(option => <option key={option.id} value={option.id}>{option.label}</option>)}
    </select>
    <button type="button" className="bordered" disabled={disabled || !chosen} onClick={() => chosen && open(chosen.id)}>前往连接授权</button>
    {chosen && <small role="status">当前目标 · <bdi>{chosen.label}</bdi></small>}
  </div>;
}

export function AgentSettings({
  lock,
  draft,
  edit,
  goToConnection,
}: {
  lock: (busy: boolean) => void;
  draft: AgentDraft;
  edit: (value: Partial<AgentDraft>) => void;
  goToConnection?: (connection?: string, client?: string) => Promise<void>;
}) {
  const { data, loading, error: loadError, reload } = useAgentData();
  const { labels: environments } = useContext(PreferencesContext);
  const [checked, setChecked] = useState<string[]>([]);
  const [command, setCommand] = useState('');
  const [http, setHttp] = useState<HttpStatus>();
  const savedPort = String(http?.port || '');
  const port = draft.port ?? savedPort;
  const invalidPort = port !== '' && (!/^\d+$/.test(port) || Number(port) < 1024 || Number(port) > 65535);
  const [moreOpen, setMoreOpen] = useState(!!(draft.newGroupName || draft.rename || draft.name || draft.expires || draft.terms !== undefined || draft.port !== undefined));
  const [termsOpen, setTermsOpen] = useState(draft.terms !== undefined);
  const [httpError, setHttpError] = useState('');
  const { useStdio = false, selected } = draft;
  const endpoint = useStdio ? command : http?.running && !http.error ? (http.endpoint ?? '') : '';
  const [diagnosed, setDiagnosed] = useState(false);
  const [pathError, setPathError] = useState('');
  const [error, setError] = useState('');
  const [feedback, setFeedback] = useState('');
  const [busy, setBusy] = useState(false);
  const { name, expires } = draft;
  const [issued, setIssued] = useState<{ name: string; value: string; endpoint: string }>();
  const [audit, setAudit] = useState<{ recentFailures?: string }>();
  const { newGroupName = '', rename } = draft;
  const editingGroupName = rename?.name ?? '';
  const [groupPolicies, setGroupPolicies] = useState<{
    clientId: string; snapshot: number; items: Record<string, ScopePolicySnapshot>; errors: Record<string, string>;
  }>();
  const [groupPolicyRetry, setGroupPolicyRetry] = useState(0);
  const intent = useRef('');
  const acting = useRef(false);
  const expired = useExpiry(data?.clients, data?.grants);
  const current = data?.clients.find((c) => c.id === selected) ?? data?.clients[0];
  const currentGroupPolicies = groupPolicies && groupPolicies.clientId === current?.id && groupPolicies.snapshot === data?.snapshot ? groupPolicies.items : {};
  const settings = data?.policy.settings;
  const overrides = data?.profiles.filter((p) => Object.hasOwn(data.policy.settings.overrides, p.id)) ?? [];
  const selectedOverrides = overrides.filter((p) => checked.includes(p.id));
  const denied = data?.profiles.filter((p) => data.policy.settings.ceiling === 'deny' || data.policy.settings.overrides[p.id] === 'deny').length ?? 0;
  const activeClients = new Set(data?.clients.filter((c) => !expired(c) && !c.paused && !settings?.paused).map((c) => c.id));
  const effective = data?.grants.filter((g) => activeClients.has(g.client) && !expired(g) && g.effective !== 'deny') ?? [];
  const authorized = new Set(effective.map((g) => g.connection)).size;
  const targets = data?.profiles.filter((p) => p.adapter.agentStructure) ?? [];
  const disabled = busy || loading || !!loadError;
  const expiry = expires ? Math.floor(new Date(expires).getTime() / 1000) : undefined;
  const count = data?.grants.filter((g) => g.client === current?.id).length ?? 0;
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
  const usable = effective.filter((g) => g.client === current?.id).length;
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
    const ids = new Set(data?.grants.filter((g) => (!client || g.client === client) && !expired(g)).map((g) => g.connection));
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
      setDiagnosed(check);
      if (check) await reload();
    } catch (error) {
      if (seq !== httpRead.current) return;
      setHttp(undefined);
      setDiagnosed(false);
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
    setDiagnosed(false);
    try {
      httpRead.current++;
      const next = await api.configureHttp(enabled, value);
      setHttp(next);
      if (applyPort || draft.port === String(next.port || '')) edit({ port: undefined });
      if (enabled) edit({ useStdio: false });
      if (next.enabled === enabled && next.running === enabled && !next.external && !next.error) setFeedback(enabled ? '接口已开启' : '接口已关闭');
    } catch (e) {
      await readHttp();
      setHttpError(String(e));
    }
  }
  useEffect(() => {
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
  async function issue() {
    const title = name.trim() || (data?.clients.length ? `本机密钥 ${data.clients.length + 1}` : '本机密钥');
    intent.current ||= crypto.randomUUID();
    const key = await api.issueAgentKey(title, intent.current, expiry);
    intent.current = '';
    setIssued({ name: title, value: key.token, endpoint });
    edit({ name: '', expires: '', selected: key.id });
    setFeedback('密钥已生成');
    await reload();
  }
  async function manage(item: ClientInfo, action: 'rotate' | 'revoke' | 'pause' | 'resume') {
    const title = { rotate: '重置密钥', revoke: '撤销密钥', pause: '暂停密钥', resume: '恢复密钥' }[action];
    const message = {
      rotate: `原密钥立即失效，新密钥${expires ? '有效至 ' + expires : '长期有效'}。请在客户端更新密钥。`,
      revoke: '将永久移除此密钥及全部关联授权。',
      pause: '暂时阻止此密钥访问，保留已授予的范围。',
      resume: '恢复此密钥仍然保留的权限。',
    }[action];
    const warning = action === 'resume' || action === 'rotate' ? productionWarning(item.id) : '';
    if (!(await confirmAction(title, `「${item.name}」关联 ${count} 个连接。${message}${warning}`, '确认' + title))) return;
    const value = await api.manageClient(item, action, action === 'rotate' ? expiry : undefined);
    if (value) {
      setIssued({ name: item.name, value, endpoint });
      edit({ expires: '' });
    }
    if (action === 'revoke') edit({ selected: undefined });
    setFeedback('已完成' + title);
    await reload();
  }
  const writeLabel = { disabled: '禁止', confirm: '每次确认', allow: '默认允许' };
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
    <section className="mcp-settings" aria-label="MCP 接入与默认权限">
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
              检测接入
            </button>
          </div>
        )}
        {diagnosed && http?.checked && (
          <small role="status">
            {loadError
              ? '权限读取失败'
              : !current
                ? '暂无密钥'
                : expired(current)
                  ? '密钥已到期'
                  : current.paused || settings?.paused
                    ? '访问已暂停'
                    : !usable
                      ? '暂无有效授权'
                      : '本地授权有效 ' + usable + ' 个连接'}
          </small>
        )}
      </div>
      {loading && <p role="status">正在读取权限…</p>}
      {data && settings && (
        <>
          <div className="mcp-line mcp-keys">
            <div className="mcp-title">
              <KeyRound size={16} />
              <strong>密钥</strong>
              {useStdio && <code>DBSPOKE_AGENT_TOKEN</code>}
            </div>
            {!current ? (
              <div className="mcp-split">
                <span className="muted">暂无密钥</span>
                <button className="primary issue-key" disabled={disabled || !endpoint} onClick={() => void run(issue)}>
                  <Plus size={15} />生成密钥
                </button>
              </div>
            ) : (
              <div className="mcp-split">
                {data.clients.length > 1 ? (
                  <select
                    aria-label="当前密钥"
                    value={current.id}
                    disabled={disabled}
                    onChange={(e) => {
                      edit({ selected: e.target.value });
                      setFeedback('');
                    }}
                  >
                    {data.clients.map((c) => (
                      <option key={c.id} value={c.id}>
                        {c.name} · {c.id.slice(0, 8)}
                      </option>
                    ))}
                  </select>
                ) : (
                  <strong>{current.name}</strong>
                )}
                <span className="mcp-key-summary" role="status">
                  {expired(current) ? '已到期' : current.paused || settings.paused ? '已暂停' : '有效'} · {usable} / {count}{' '}
                  个连接授权有效
                </span>
                <button
                  className="bordered reset-key"
                  disabled={disabled || !endpoint}
                  onClick={() => void run(() => manage(current, 'rotate'))}
                >
                  重置密钥
                </button>
              </div>
            )}
            {current && (
              <small>
                {current.lastSuccess
                  ? '最近成功调用 · ' + new Date(current.lastSuccess * 1000).toLocaleString()
                  : '尚无成功调用记录'}
              </small>
            )}
            {current && !!data.profiles.length && !loading && !loadError && (
              <small className="mcp-policy-sources" role="status">
                权限来源 · 全局 {current.globalDefaults} · 分组 {current.groupDefaults} · 连接独立设置 {current.connectionDefaults}
              </small>
            )}
            {current?.recentFailures != null && current.recentFailures >= 3 && (
              <p className="mcp-risk" role="status">
                近 10 分钟有 {current.recentFailures} 次失败。<button onClick={() => setAudit({recentFailures: current.id})}>查看记录</button>
              </p>
            )}
            {goToConnection && !data.profiles.length && (
              <div className="mcp-split"><span className="muted">暂无连接</span><button className="bordered" disabled={disabled} onClick={() => void run(() => goToConnection())}><Plus size={15} />新建连接</button></div>
            )}
            {goToConnection && !!targets.length && current && activeClients.has(current.id) && (
              <ConnectionShortcut key={current.id} targets={targets} groups={data.groups} disabled={disabled}
                open={id => void run(() => goToConnection(id, current.id))} />
            )}
            {useStdio && (
              <button className="mcp-back-http" onClick={() => edit({ useStdio: false })}>返回 HTTP</button>
            )}
          </div>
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
            {!!data.profiles.length && (
              <small>
                所有密钥合计 · 本地授权有效 {authorized} 个连接 · 全局强制禁止 {denied} 个 · 全局例外 {overrides.length} 个
              </small>
            )}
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
        </>
      )}
      {(loadError || error) && (
        <p role="alert" className="error">
          {[error, loadError].filter(Boolean).join(' ')}{' '}
          <button disabled={busy || loading} onClick={() => void run(reload)}>
            重新读取
          </button>
        </p>
      )}
      {feedback && (
        <p className="success" role="status">
          {feedback}
        </p>
      )}
      {data && settings && (
        <details className="mcp-more" open={moreOpen} onToggle={(e) => setMoreOpen(e.currentTarget.open)}>
          <summary><ChevronRight size={16} />更多选项</summary>
          <fieldset disabled={busy}>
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
                  <button className="bordered" aria-pressed={useStdio} onClick={() => edit({ useStdio: !useStdio })}>
                    {useStdio ? '切回 HTTP 签发' : '使用 stdio 签发密钥'}
                    <ChevronRight size={14} />
                  </button>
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
          </fieldset>
          <fieldset disabled={disabled} className="mcp-management">
            <h3>密钥管理</h3>
            {current && (
              <>
                <p>
                  {current.name} ·{' '}
                  {current.expiresAt ? '到期 ' + new Date(current.expiresAt * 1000).toLocaleString() : '长期有效'} ·{' '}
                  {current.lastUsed ? '最近使用 ' + new Date(current.lastUsed * 1000).toLocaleString() : '暂无访问记录'}
                </p>
                <div className="access-choices">
                  <button
                    className="pause-key"
                    disabled={expired(current)}
                    onClick={() => void run(() => manage(current, current.paused ? 'resume' : 'pause'))}
                  >
                    {current.paused ? '恢复密钥' : '暂停密钥'}
                  </button>
                  <button className="danger" onClick={() => void run(() => manage(current, 'revoke'))}>
                    撤销密钥
                  </button>
                </div>
              </>
            )}
            <label>
              新密钥名称
              <input
                aria-label="新密钥名称"
                value={name}
                maxLength={100}
                placeholder="本机密钥"
                onChange={(e) => edit({ name: e.target.value })}
              />
            </label>
            <label>
              生成或重置后的有效期
              <input type="datetime-local" value={expires} onChange={(e) => edit({ expires: e.target.value })} />
            </label>
            <div className="access-choices" aria-label="密钥有效期快捷选择">
              {[1, 24, 168, 0].map((hours, i) => (
                <button
                  key={hours}
                  onClick={() => {
                    const date = new Date(Date.now() + hours * 3600000);
                    date.setMinutes(date.getMinutes() - date.getTimezoneOffset());
                    edit({ expires: hours ? date.toISOString().slice(0, 16) : '' });
                  }}
                >
                  {['1 小时', '1 天', '7 天', '长期有效'][i]}
                </button>
              ))}
            </div>
            {current && (
              <button className="bordered issue-key" disabled={!endpoint} onClick={() => void run(issue)}>
                添加密钥
              </button>
            )}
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
              <button className="audit-open" onClick={() => setAudit({})}>
                <History size={15} />调用记录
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
        </details>
      )}
      {audit && data && (
        <AgentAuditDialog
          clients={data.clients}
          grants={data.grants}
          profiles={data.profiles}
          recentFailures={audit.recentFailures}
          close={() => setAudit(undefined)}
        />
      )}
      {issued && (
        <NewKey
          name={issued.name}
          value={issued.value}
          endpoint={issued.endpoint}
          close={() => {
            setIssued(undefined);
            requestAnimationFrame(() => {
              // 关闭后用户可能已开始筛选，仅在焦点丢失时恢复。
              if (document.activeElement && document.activeElement !== document.body) return;
              document
                .querySelector<HTMLButtonElement>(
                  '.mcp-settings .reset-key:enabled, .mcp-settings [role=alert] button:enabled'
                )
                ?.focus();
            });
          }}
        />
      )}
    </section>
  );
}
