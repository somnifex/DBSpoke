import { useContext, useEffect, useRef, useState } from 'react';
import { Check, Copy, Plug, Activity, ChevronRight, CheckCircle2, CircleAlert, ShieldCheck } from 'lucide-react';
import { api, type AgentPolicy, type HttpStatus } from './api';
import { RuleSummary, type EditRule } from './McpRules';
import { impactText, isProduction, levels, names, type AgentData } from './AgentPolicy';
import { PreferencesContext } from './preferences';
import { confirmAction } from './confirmAction';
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
};
function parseTerms(text: string) {
  return [...new Set(text.split(/[,，\n]/).map((s) => s.trim()).filter(Boolean))];
}

export function AgentSettings({ data, reload, lock, draft, edit, onHttp, editRule }: {
  editRule: EditRule;
  data: AgentData; reload: () => Promise<void>; lock: (busy: boolean) => void;
  draft: AgentDraft; edit: (value: Partial<AgentDraft>) => void;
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
  const acting = useRef(false);
  const settings = data?.policy.settings;
  const overrides = data?.profiles.filter((p) => Object.hasOwn(data.policy.settings.overrides, p.id)) ?? [];
  const selectedOverrides = overrides.filter((p) => checked.includes(p.id));
  const disabled = busy;
  function productionWarning() {
    // 暂停期间判定会隐藏连接，不能仅根据当前可见结果提示生产目标。
    const names = data.profiles.filter(p => isProduction(environments[p.id]?.environment)).map(p => p.name);
    return names.length ? `\n工作区包含生产环境「${names.join('」、「')}」，请核对恢复后的访问范围。` : '';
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
          : '连接的独立设置仍然生效。更改默认行为不会授予写入权限。') +
        (next.paused ? '全局访问仍处于暂停状态。' : '')
      : patch.overrides
      ? `将清除 ${restored.length} 个连接的全局例外，适用于所有密钥。保留密钥精确授权。`
      : patch.sensitiveTerms
        ? `保存 ${labels.length} 个附加敏感词。用于标记字段和排除批量只读，不会撤销已有授权。`
        : patch.ceiling
          ? `权限上限改为「${names[next.ceiling]}」，对所有连接生效。`
          : next.paused
            ? '暂停所有密钥并保留授权。'
            : '恢复所有未单独暂停的有效密钥。' + productionWarning();
    const affected = patch.overrides
      ? restored
          .map((p) => `${p.name} · ${names[settings.overrides[p.id]]} → 清除全局例外`)
          .join('\n')
      : '';
    if (
      !(await confirmAction(
        '确认权限变化',
        summary + '\n' + (patch.write === 'disabled' ? '已移除的动作需要重新授予。' : '保留精确授权清单，放宽后仍有效的授权可能恢复。'),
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
      <RuleSummary data={data} target={{kind:'global',client:null,id:''}} edit={editRule}/>
      <small className="muted">所有密钥共用默认权限。分组和连接的例外可在侧栏编辑菜单中设置。</small>
          <div className="mcp-line">
            <div className="mcp-title"><ShieldCheck size={16} /><strong>权限上限与写入</strong></div>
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
      {error && <p role="alert" className="error">{error} <button disabled={busy} onClick={() => void run(reload)}>重新读取</button></p>}
      {feedback && (
        <p className="success" role="status">
          {feedback}
        </p>
      )}
      <div className="mcp-more">
        <fieldset disabled={disabled} className="mcp-management">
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
              权限快照：{data.dynamic ? new Set(data.dynamic.decisions.filter(d=>d.visible).map(d=>d.connection)).size : '未知'} 个连接可见{!!overrides.length && <> · 全局例外 {overrides.length} 个</>}
              {data.dynamic && <> · 侧栏例外 {data.dynamic.rules.filter(r=>!r.client && r.kind!=='global').length} 项</>}
            </span>
            <details className="mcp-help" open={termsOpen} onToggle={(e) => setTermsOpen(e.currentTarget.open)}>
              <summary><ChevronRight size={16} />{overrides.length ? '批量恢复与敏感字段' : '敏感字段'}</summary>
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
              <button
                className="bordered restore-global"
                onClick={() => void run(() => change({ overrides: {} }))}
              >
                清除全部全局例外（{overrides.length}）
              </button>
              </>}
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
      </div>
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
    </section>
  );
}
