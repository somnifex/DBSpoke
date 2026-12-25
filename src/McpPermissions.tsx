import { useContext, useState } from 'react';
import { Plus } from 'lucide-react';
import { type AgentGrant, type AgentProfile, type ClientInfo } from './api';
import { type AgentData, names } from './AgentPolicy';
import { keyState, keyTitle, Modal } from './McpKeys';
import { PreferencesContext } from './preferences';
import { decisionText } from './McpRules';
import { SearchInput } from './SearchInput';

export type StartEdit = (client:ClientInfo,profiles:AgentProfile[])=>void;
const source = {global:'全局',group:'分组',connection:'独立'};
const actions = {insert:'新增',update:'更新',delete:'删除'};
function status(data:AgentData,item:ClientInfo,grant:AgentGrant) {
  if (data.policy.settings.paused) return '全局已暂停';
  if (keyState(item)!=='有效') return keyState(item);
  if (grant.expiresAt!=null && grant.expiresAt*1000<=Date.now()) return '授权已到期';
  return grant.effective==='deny' ? grant.restriction || '禁止访问' : '';
}
function operations(grant:AgentGrant) {
  return grant.effective==='query' && grant.write!=='disabled'
    ? Array.from(new Set(grant.writeGrants.flatMap(g=>g.actions))) : [];
}
function fields(grant:AgentGrant) {
  return grant.objects.reduce((n,o)=>n+o.fields.length,0);
}
function matches(text:string,...values:(string | undefined)[]) {
  return values.join(' ').toLowerCase().includes(text.trim().toLowerCase());
}
function blocked(data:AgentData,profile:AgentProfile) {
  const policy=data.policy.settings;
  return !profile.adapter.agentStructure ? '不支持 MCP' : policy.ceiling==='deny' || policy.overrides[profile.id]==='deny' ? '全局禁止' : '';
}
export function Grants({data,profile,edit,create}: {data:AgentData;profile:AgentProfile;edit:StartEdit;create:()=>void}) {
  const {labels}=useContext(PreferencesContext);
  const [query,setQuery]=useState('');
  const [filter,setFilter]=useState('');
  const [detail,setDetail]=useState<string>();
  const [adding,setAdding]=useState(false);
  const grants=data.grants.filter(g=>g.connection===profile.id);
  const rows=grants.flatMap(g=>{
    const p=profile;
    const client=data.clients.find(c=>c.id===g.client);
    if (!client) return [];
    const reason=status(data,client,g);
    const group=data.groups.find(x=>x.id===p.groupId)?.name;
    return [{g,p,client,reason,group}];
  });
  const selected=rows.find(r=>r.g.id===detail);
  const decision=selected && data.dynamic?.decisions.find(d=>d.client===selected.client.id && d.connection===selected.p.id);
  const shown=rows.filter(({g,p,client,reason,group})=>matches(query,keyTitle(client),group,labels[p.id]?.environment,p.adapter.id) &&
    (!filter || (filter==='deny'?!!reason:!reason && (filter==='write'?operations(g).length>0:g.effective===filter))));
  const available=data.clients.filter(c=>!grants.some(g=>g.client===c.id));
  const add=<button className="primary" disabled={data.policy.settings.paused || !!blocked(data,profile)} onClick={()=>setAdding(true)}><Plus size={15}/>添加精确授权</button>;
  return <>
    {blocked(data,profile) && <p role="status">{blocked(data,profile)}</p>}
    {!grants.length ? <div className="mc-empty">暂无密钥配置精确清单{add}</div> : <>
      <div className="mc-row mc-filters"><SearchInput aria-label="搜索授权" placeholder="搜索密钥" value={query} onValueChange={setQuery}/>
        <select aria-label="筛选权限" value={filter} onChange={e=>setFilter(e.target.value)}><option value="">全部权限</option><option value="structure">查看结构</option><option value="query">查询数据</option><option value="write">包含写入</option><option value="deny">不可用</option></select><span className="spacer"/>{add}</div>
      {!shown.length && <p role="status">没有匹配的授权</p>}
      {!!shown.length && <details open className="mc-grant-group">
        <summary>密钥 · {shown.length}</summary>
        {shown.map(({g,p,client,reason})=><div key={g.id} className="mc-grant-row">
          <button title={keyTitle(client)} onClick={()=>setDetail(g.id)}><bdi>{keyTitle(client)}</bdi></button>
          <button title={reason || '权限详情'} onClick={()=>setDetail(g.id)}><span>{reason || [names[g.effective],...operations(g).map(a=>actions[a])].join('、')}</span></button>
          <span>{g.objects.length} 个对象 · {fields(g)} 个字段</span><span>{source[g.source]}</span>
          <button onClick={()=>edit(client,[p])}>编辑</button>
        </div>)}
      </details>}
    </>}
    {adding && <Modal title={'添加授权 · '+profile.name} close={()=>setAdding(false)}><div className="dialog-fields">
      {!available.length && <p>暂无可添加的密钥</p>}
      {available.map(c=><button key={c.id} onClick={()=>{setAdding(false);edit(c,[profile]);}}>{keyTitle(c)} · {keyState(c)}</button>)}
      <button className="bordered" onClick={()=>{setAdding(false);create();}}><Plus size={15}/>创建密钥</button></div></Modal>}
    {selected && <Modal panel title="权限详情" close={()=>setDetail(undefined)}>
      <div className="dialog-fields"><strong>{keyTitle(selected.client)}</strong><span>{selected.p.name} · {selected.p.adapter.label || selected.p.adapter.id} · {labels[selected.p.id]?.environment || '未设置环境'}</span>
        <dl><dt>有效权限</dt><dd>{decision ? decisionText(decision) : '待核实'}</dd>
          <dt>精确清单</dt><dd>{selected.reason || names[selected.g.effective]}</dd>
          <dt>全局上限</dt><dd>{names[data.policy.settings.ceiling]}</dd>
          <dt>权限来源</dt><dd>{source[selected.g.source]} {selected.group}</dd>
          <dt>读取设置</dt><dd>{names[selected.g.configured]}</dd>
          <dt>有效上限</dt><dd>{names[selected.g.ceiling]}</dd>
          <dt>已配写入动作</dt><dd>{operations(selected.g).map(a=>actions[a]).join('、') || '无'}</dd>
          <dt>有效期</dt><dd>{selected.g.expiresAt ? new Date(selected.g.expiresAt*1000).toLocaleString() : '跟随密钥'}</dd></dl>
        {selected.g.restriction && <p role="status">{selected.g.restriction}</p>}

        <h3>已保存范围</h3>
        {selected.g.objects.map(o=><details key={JSON.stringify([o.schema,o.name])}><summary>{[o.schema,o.name].filter(Boolean).join('.')} · {o.query?'查询数据':'查看结构'}</summary><p>{o.fields.join('、')}</p></details>)}
        {selected.g.writeGrants.map(w=><p key={w.object}>{w.object} · {w.actions.map(a=>actions[a]).join('、')} · {w.fields.join('、')}</p>)}
      </div><footer className="dialog-footer"><span className="spacer"/><button className="primary" onClick={()=>{setDetail(undefined);edit(selected.client,[selected.p]);}}>编辑权限</button></footer>
    </Modal>}
  </>;
}
