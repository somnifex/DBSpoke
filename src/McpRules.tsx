import { useContext, useEffect, useRef, useState, type ReactNode } from 'react';
import { api, type AgentDecision, type AgentProfile, type AgentRead, type AgentRule, type AgentSelection, type ClientInfo } from './api';
import { type AgentData, isProduction } from './AgentPolicy';
import { Modal, keyTitle } from './McpKeys';
import { PreferencesContext } from './preferences';
import { SearchInput } from './SearchInput';
import { confirmAction } from './confirmAction';

export type RuleTarget = Pick<AgentRule, 'client' | 'kind' | 'id'>;
export type EditRule = (target: RuleTarget) => void;
const modes = {all:'全部已保存', selected:'指定分组或连接', none:'无'};
const reads = {off:'关闭', list:'仅列出', structure:'查看结构', query:'查询数据'};
const sources: Record<string,string> = {global:'全局', group:'分组', connection:'连接', exact:'精确授权'};
const selection = (mode: AgentSelection['mode']): AgentSelection => ({mode, groups:[], connections:[]});
function ruleAt(data: AgentData, target: RuleTarget): AgentRule {
  const saved = data.dynamic?.rules.find(r => r.kind === target.kind && r.client === target.client && r.id === target.id);
  if (saved) return {...saved, confirmTarget:false};
  const global = target.kind === 'global';
  return {...target, visible:global ? selection('all') : null, operate:global ? selection('all') : null,
    read:global ? 'off' : null, deny:false, byName:false, futureFields:false, confirmTarget:false};
}
function describe(value: AgentSelection | null) {
  return !value ? '跟随' : value.mode !== 'selected' ? modes[value.mode] : `${value.groups.length} 组、${value.connections.length} 个连接`;
}
function summary(rule: AgentRule) {
  return `可见：${describe(rule.visible)} · 操作：${describe(rule.operate)} · 读取：${rule.read ? reads[rule.read] : '跟随'}`;
}
export function decisionText(d: AgentDecision) {
  return [d.visible ? `可见 · ${reads[d.read]}` : '不可见', sources[d.source] || d.source, d.reason, d.verified ? '已核实' : '运行时待核实'].filter(Boolean).join(' · ');
}
function itemId(d: AgentDecision) { return JSON.stringify([d.client,d.connection]); }

// 仅使用 Rust 返回的判定。模拟不连接数据库，不读取对象，也不取回密钥。
export function RuleSummary({data, target, edit}: {data:AgentData; target:RuleTarget; edit:EditRule}) {
  if (!data.dynamic) return null;
  const rule = ruleAt(data,target);
  const resource = !target.client && target.kind !== 'global';
  const name = target.kind === 'global' ? '全局默认权限' : target.kind === 'group' ? '分组权限' : '连接权限';
  const pending = resource && target.kind === 'connection' && data.dynamic.decisions.some(d => d.connection === target.id && d.reason === '目标待确认');
  return <div className="mc-rule-summary mc-row">
    <strong>{name}</strong><span>{rule.deny ? '已禁用，所有密钥不可访问' : summary(rule)}</span>
    {pending && <span className="mcp-risk">目标待确认</span>}
    <span className="spacer"/><button className="bordered" data-rules={target.kind} onClick={()=>edit(target)}>编辑{name}</button>
  </div>;
}

export function Decisions({data, client, profile, groupId, edit, children}: {data:AgentData; groupId?:string; client?:ClientInfo; profile?:AgentProfile; edit:EditRule; children?:ReactNode}) {
  const [query,setQuery] = useState('');
  const [simulate,setSimulate] = useState(false);
  if (!data.dynamic) return children ?? null;
  const profiles = new Map(data.profiles.map(p => [p.id,p]));
  const entries = data.dynamic.decisions.filter(d => groupId ? profiles.get(d.connection)?.groupId===groupId : client ? d.client === client.id : d.connection === profile?.id);
  const clients = new Map(data.clients.map(c => [c.id,keyTitle(c)]));
  const groups = new Map(data.groups.map(g => [g.id,g.name]));
  const visible = entries.filter(d => d.visible);
  const rows = (simulate ? visible : entries).flatMap(d => {
    const p = profiles.get(d.connection);
    const name = groupId ? [p?.name,clients.get(d.client)].join(' · ') : client ? p?.name : clients.get(d.client);
    const group = p?.groupId && groups.get(p.groupId);
    if (!p || !name || ![name,group,decisionText(d)].join(' ').toLowerCase().includes(query.trim().toLowerCase())) return [];
    return [{d,name,group}];
  });
  return <><section className="mc-decisions" aria-label="有效权限">
    <div className="mc-row"><h3>{simulate ? '密钥视角' : '有效权限'}</h3>
      <span>上次刷新 · {visible.length} {groupId ? '项可见（按连接和密钥）' : '个可见'}</span>
      <span className="spacer"/>{client && <button className="bordered" aria-pressed={simulate} onClick={()=>{setSimulate(!simulate);setQuery('');}}>{simulate ? '返回管理' : '模拟此密钥'}</button>}</div>
    {simulate && <p>只展示密钥可见的连接。结果是本次刷新时的权限快照，不验证业务库。</p>}
    {entries.length > 5 && <div className="mc-filters mc-row"><SearchInput aria-label="筛选有效权限" placeholder="搜索名称、来源或原因" value={query} onValueChange={setQuery}/></div>}
    <div className="mc-decision-list">
      {!rows.length && <p role="status">{query ? '没有匹配的权限' : simulate ? '暂无可见连接' : '暂无判定结果'}</p>}
      {rows.map(({d,name,group})=><div className="mc-decision" key={itemId(d)}>
        <div><strong>{name}</strong>{client && group && !simulate && <span> · {group}</span>}<p>{decisionText(d)}</p></div>
        {profile && <button onClick={()=>edit({kind:'connection',client:d.client,id:d.connection})}>
          {data.dynamic?.rules.some(r=>r.client===d.client && r.kind==='connection' && r.id===d.connection && r.deny) ? '解除隐藏' : '对此密钥隐藏'}
        </button>}
      </div>)}
    </div>
  </section>{!simulate && children}</>;
}

function Scope({name, value, data, global, update}: {name:string; value:AgentSelection|null; data:AgentData; global:boolean; update:(value:AgentSelection|null)=>void}) {
  const [query,setQuery] = useState('');
  const {labels} = useContext(PreferencesContext);
  function choices(key:'groups'|'connections', items:{id:string;name:string}[]) {
    if (!value) return null;
    const checked = value[key];
    const ids = new Set(items.map(item=>item.id));
    const unlisted = checked.filter(id=>!ids.has(id));
    const options = [...items,...unlisted.map(id=>({id,name:`原选择已失效 · ${id.slice(0,8)}（取消勾选以移除）`}))];
    return options.filter(p=>p.name.toLowerCase().includes(query.trim().toLowerCase())).map(p=><label className="check" key={key+p.id}>
      <input type="checkbox" checked={checked.includes(p.id)} onChange={e=>update({...value,[key]:e.target.checked ? [...checked,p.id] : checked.filter(id=>id!==p.id)})}/>
      {key==='groups' ? '分组 · ' : '连接 · '}{p.name}{key==='connections' && isProduction(labels[p.id]?.environment) && ' · 生产环境'}
    </label>);
  }
  return <div className="mc-rule-scope">
    <label>{name}<select aria-label={name} value={value?.mode ?? ''} onChange={e=>{setQuery('');update(e.target.value ? selection(e.target.value as AgentSelection['mode']) : null);}}>
      {!global && <option value="">跟随上级</option>}
      {Object.entries(modes).map(([key,label])=><option key={key} value={key}>{label}</option>)}
    </select></label>
    {value?.mode==='selected' && <>
      <div role="status">已选 {describe(value)} · 包含筛选隐藏项</div>
      <SearchInput aria-label={'筛选'+name} value={query} placeholder="按名称筛选" onValueChange={setQuery}/>
      <div className="mc-rule-picks" role="group" aria-label={name+'选择'}>{choices('groups',data.groups)}{choices('connections',data.profiles)}</div>
    </>}
  </div>;
}

export function RuleEditor({data,target,close,saved,reload}: {data:AgentData;target:RuleTarget;close:()=>void;saved:()=>void;reload:()=>Promise<unknown>}) {
  // 编辑期间锚定同一版目标、密钥、规则及判定；刷新不能给旧草稿换上新版本。
  const [base] = useState(data);
  const [initial] = useState(()=>ruleAt(base,target));
  const [draft,setDraft] = useState(initial);
  const [failure,setFailure] = useState('');
  const [busy,setBusy] = useState(false);
  const running = useRef(false);
  const {labels} = useContext(PreferencesContext);
  const snapshot = base.dynamic!;
  const global = target.kind==='global';
  const resource = !global && !target.client;
  const client = base.clients.find(c=>c.id===target.client);
  const profile = target.kind==='connection' ? base.profiles.find(p=>p.id===target.id) : undefined;
  const group = target.kind==='group' ? base.groups.find(g=>g.id===target.id) : undefined;
  const title = [global ? '全局默认权限' : client ? keyTitle(client) : '所有密钥', group && '分组 · '+group.name, profile && '连接 · '+profile.name].filter(Boolean).join(' / ');
  const dirty = JSON.stringify(draft)!==JSON.stringify(initial);
  const empty = [draft.visible,draft.operate].some(s=>s?.mode==='selected' && !s.groups.length && !s.connections.length);
  const stale = [draft.visible,draft.operate].some(s=>s?.mode==='selected' &&
    (s.groups.some(id=>!base.groups.some(g=>g.id===id)) || s.connections.some(id=>!base.profiles.some(p=>p.id===id))));
  const bulk = draft.read==='structure' || draft.read==='query';
  const pending = resource && profile && snapshot.decisions.some(d=>d.connection===profile.id && d.reason==='目标待确认');
  const [endpoint,setEndpoint] = useState<string>();
  useEffect(()=>{
    if (!pending || !profile) return;
    let active=true;
    void api.list().then(items=>{
      const p=items.find(p=>p.id===profile.id && (p.sqlRevision ?? p.searchRevision ?? p.redisRevision)===profile.revision);
      if (!p) throw Error('目标已改变');
      const server=p.network ?? p.redis;
      const address=server ? `${server.host}:${server.port} / ${server.database}` : p.meilisearch ? new URL(p.meilisearch.endpoint).host : p.path;
      if (!address) throw Error('缺少地址');
      if (active) setEndpoint(`${profile.adapter.label || profile.adapter.id} · ${address} · 版本 ${profile.revision.slice(0,12)}`);
    }).catch(()=>{if(active) setEndpoint('');});
    return ()=>{active=false;};
  },[pending,profile]);
  function patch(next:Partial<AgentRule>) {setDraft(old=>({...old,...next}));}
  async function dismiss() {
    if (running.current) return;
    if (!dirty || await confirmAction('放弃权限草稿',title,'放弃草稿')) close();
  }
  async function refresh() {
    if (running.current || !await confirmAction('重新读取权限','重读成功后将关闭草稿，请重新核对目标和当前规则。','放弃并重读')) return;
    running.current=true;setBusy(true);
    try {
      if (await reload()) close();
      else setFailure('重读失败。草稿仍保留，请再次尝试。');
    } finally {running.current=false;setBusy(false);}
  }
  async function apply() {
    if (running.current || !dirty || empty || stale) return;
    running.current=true;setBusy(true);setFailure('');
    try {
      const preview = await api.changeAgentRule(draft,snapshot.revision,false);
      if (preview.revision!==snapshot.revision) throw Error('授权版本不一致，请重新读取。');
      const before = new Map(snapshot.decisions.map(d=>[itemId(d),d]));
      const profiles = new Map(base.profiles.map(p=>[p.id,p]));
      const clients = new Map(base.clients.map(c=>[c.id,keyTitle(c)]));
      const changes: string[] = [];
      const production = new Set<string>();
      for (const d of preview.decisions) {
        const old = before.get(itemId(d));
        const p = profiles.get(d.connection);
        const who = clients.get(d.client);
        if (!old || !p || !who || !before.delete(itemId(d))) throw Error('预览范围已变化，请重新读取。');
        if (decisionText(old)===decisionText(d)) continue;
        if (isProduction(labels[p.id]?.environment)) production.add(p.name);
        changes.push(`${who} / ${p.name}\n${decisionText(old)} → ${decisionText(d)}`);
      }
      if (before.size) throw Error('预览不完整，请重新读取。');
      const details = [title,resource && draft.deny ? '对所有密钥禁用此资源' : !client && summary(draft),
        draft.client && draft.deny && '对此密钥明确隐藏，恢复跟随不会解除隐藏。',
        initial.deny && !draft.deny && '将解除此处的否决，原有有效授权可能恢复。',
        draft.confirmTarget && `确认当前目标可重新纳入 MCP 权限，适用于所有密钥。\n${endpoint}`,
        `当前有 ${changes.length} 项判定变化。`,
        !client && !draft.deny && `动态范围也将适用于今后符合条件的连接、组成员和对象。`,
        draft.byName && '按名称授权：同名替换对象可能继承权限。',draft.futureFields && '也将纳入符合条件的新增字段。',
        production.size>0 && `涉及生产环境：${[...production].join('、')}`,
        '精确对象和字段限制仍然有效，不会新增写入动作。'].filter(Boolean).join('\n');
      const selected = (value:AgentSelection|null) => value?.mode==='selected' ? [
        ...value.groups.map(id=>'分组 · '+(base.groups.find(g=>g.id===id)?.name ?? '已失效')),
        ...value.connections.map(id=>'连接 · '+(profiles.get(id)?.name ?? '已失效')+' · '+id.slice(0,8)),
      ].join('\n') : '';
      if (!await confirmAction('预览 MCP 权限',details,'确认应用',[
        {title:'指定可见范围',text:selected(draft.visible),expanded:true},
        {title:'指定操作范围',text:selected(draft.operate),expanded:true},
        {title:'有效权限变化',text:changes.join('\n\n'),expanded:true},
      ])) return;
      await api.changeAgentRule(draft,snapshot.revision,true);
      saved();
    } catch (error) {setFailure(String(error)+' 草稿已保留，请核对权限后重新预览。');}
    finally {running.current=false;setBusy(false);}
  }
  return <Modal title="MCP 权限" close={()=>void dismiss()}>
    <fieldset className="dialog-fields mc-rule-form" disabled={busy}>
      <strong>{title}</strong>
      {resource && <>
        <label className="check"><input type="checkbox" checked={draft.deny} onChange={e=>patch({deny:e.target.checked})}/>禁用此资源，对所有密钥生效</label>
        <p>禁用不会删除已保存的授权。解除后，原有授权可能重新生效。</p>
        {pending && <>
          <p role="status">{endpoint ?? '正在核对当前目标…'}</p>
          {endpoint==='' ? <p role="alert" className="error">无法核实目标地址，不能重新纳入。<button onClick={()=>void refresh()}>重新读取</button></p> :
            <label className="check mcp-risk"><input type="checkbox" disabled={!endpoint} checked={draft.confirmTarget} onChange={e=>patch({confirmTarget:e.target.checked})}/>此连接是副本或已更换目标。我已核对当前目标，允许重新纳入动态授权。</label>}
        </>}
      </>}
      {client ? <label className="check"><input type="checkbox" checked={draft.deny} onChange={e=>patch({deny:e.target.checked})}/>对此密钥隐藏连接，恢复跟随也不会解除</label> : <>
        <p>{global ? '所有密钥共享默认权限。读取关闭时仍可单独授予精确权限。' : '对所有密钥生效。读取设置会限制精确授权，不能突破上级范围、权限上限或禁用。'}</p>
        {global ? <>
        <Scope name="可见范围" global={global} value={draft.visible} data={base} update={visible=>patch({visible})}/>
        <Scope name="操作范围" global={global} value={draft.operate} data={base} update={operate=>patch({operate})}/>
        </> : <label>操作范围<select aria-label="操作范围" value={draft.operate?.mode ?? ''} onChange={e=>patch({operate:e.target.value ? selection('none') : null})}>
          <option value="">跟随上级</option><option value="none">仅列出，禁止操作</option>
        </select></label>}
        {stale && <p className="error" role="alert">范围包含已删除的分组或连接，请先移除失效项。</p>}
        {empty && <p className="error" role="alert">请选择至少一项，或将范围设为「无」。</p>}
        <label>读取预设<select aria-label="读取预设" value={draft.read ?? ''} onChange={e=>patch({read:(e.target.value || null) as AgentRead|null,byName:false,futureFields:false})}>
          {!global && <option value="">跟随上级</option>}
          {Object.entries(reads).map(([value,label])=><option key={value} value={value}>{label}</option>)}
        </select></label>
        {bulk && <>
          <p>动态结构和查询仅适用于已绑定文件的 SQLite 和 DuckDB 普通表。首次发现锁定字段，排除敏感字段。其他数据源请从侧栏的连接菜单添加精确授权。</p>
          {draft.read==='query' && <label className="check"><input type="checkbox" checked={draft.byName} onChange={e=>patch({byName:e.target.checked})}/>确认按名称查询，同一目标内的同名替换对象可能继承权限。未确认时仅开放结构。</label>}
          <label className="check"><input type="checkbox" checked={draft.futureFields} onChange={e=>patch({futureFields:e.target.checked})}/>另行允许纳入符合条件的新增字段</label>
        </>}
        {!global && <button className="bordered" onClick={()=>patch({visible:null,operate:null,read:null,byName:false,futureFields:false})}>恢复跟随，保留否决</button>}
      </>}
      {failure && <div role="alert" className="error">{failure}<button onClick={()=>void refresh()}>重新读取</button></div>}
    </fieldset>
    <footer className="dialog-footer"><span role="status">{busy ? '处理中…' : `版本 ${snapshot.revision}`}</span><span className="spacer"/>
      <button disabled={busy} onClick={()=>void dismiss()}>取消</button><button className="primary" disabled={busy || !dirty || empty || stale} onClick={()=>void apply()}>预览并应用</button></footer>
  </Modal>;
}
