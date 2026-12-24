import { useContext, useState } from 'react';
import { ChevronRight, Database, Folder, Plus, TriangleAlert } from 'lucide-react';
import { type AgentGrant, type AgentProfile, type ClientInfo } from './api';
import { type AgentData, isProduction, names } from './AgentPolicy';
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
function Availability({data,item}:{data:AgentData;item:ClientInfo}) {
  const reason=data.policy.settings.paused?'全局已暂停':keyState(item)!=='有效'?`密钥${keyState(item)}`:'';
  return reason ? <span role="status">{reason}</span>:null;
}

export function ConnectionPicker({data,item,edit,back,newConnection}: {data:AgentData;item:ClientInfo;edit:StartEdit;back:()=>void;newConnection:()=>void}) {
  const {labels}=useContext(PreferencesContext);
  const [query,setQuery]=useState('');
  const [driver,setDriver]=useState('');
  const [env,setEnv]=useState('');
  // 目标变化时旧勾选失效，不能把同名连接或新目标带进授权编辑器。
  const [picked,setPicked]=useState(new Map<string,string>());
  const selected=data.profiles.filter(p=>picked.get(p.id)===p.revision && !blocked(data,p));
  const visible=data.profiles.filter(p=>(!driver || p.adapter.id===driver) && (!env || labels[p.id]?.environment===env) &&
    matches(query,p.name,data.groups.find(g=>g.id===p.groupId)?.name,p.adapter.label,p.adapter.id,labels[p.id]?.environment));
  const hidden=selected.filter(p=>!visible.includes(p)).length;
  function select(items:AgentProfile[],value:boolean) {
    const next=new Map(picked);
    for (const p of items) if (value) next.set(p.id,p.revision); else next.delete(p.id);
    setPicked(next);
  }
  return <div className="mc-pick">
    <div className="mc-row mc-heading"><button onClick={back}>返回</button><h2>{keyTitle(item)} / 添加授权</h2><Availability data={data} item={item}/></div>
    <div className="mc-row mc-filters"><SearchInput autoFocus aria-label="搜索授权连接" placeholder="搜索连接、分组或环境" value={query} onValueChange={setQuery}/>
      <select aria-label="连接类型" value={driver} onChange={e=>setDriver(e.target.value)}><option value="">全部类型</option>{[...new Set(data.profiles.map(p=>p.adapter.id))].map(id=><option key={id}>{id}</option>)}</select>
      <select aria-label="连接环境" value={env} onChange={e=>setEnv(e.target.value)}><option value="">全部环境</option>{[...new Set(data.profiles.map(p=>labels[p.id]?.environment).filter(Boolean))].map(e=><option key={e}>{e}</option>)}</select>
    </div>
    <div className="mc-scroll">
      {!data.profiles.length ? <div className="mc-empty">暂无连接<button className="bordered" onClick={newConnection}><Plus size={15}/>新建连接</button></div> : !visible.length ? <p role="status">没有匹配的连接</p> :
      [...data.groups,{id:null,name:'未分组'}].map(group=>{
        const members=visible.filter(p=>p.groupId===group.id);
        const batch=members.filter(p=>!blocked(data,p) && !isProduction(labels[p.id]?.environment));
        const all=batch.every(p=>selected.includes(p));
        if (!members.length) return null;
        return <section key={group.id??''}><div className="mc-row mc-section"><Folder size={15}/><strong>{group.name}</strong><span className="spacer"/>
          {!!batch.length && <button onClick={()=>select(batch,!all)}>{all?'取消选择':'选择非生产连接'} ({batch.length})</button>}</div>
          {members.map(p=>{
            const lock=blocked(data,p);
            const env=labels[p.id]?.environment;
            const grant=data.grants.find(g=>g.client===item.id && g.connection===p.id);
            return <label className="mc-pick-row" key={p.id}><input type="checkbox" disabled={!!lock} checked={selected.includes(p)} onChange={e=>select([p],e.target.checked)}/>
              <bdi>{p.name}</bdi><span>{p.adapter.label || p.adapter.id}</span><span className={isProduction(env)?'error':''}>{isProduction(env) && <TriangleAlert size={14}/>} {env || '—'}</span>
              <span>{lock || (grant ? status(data,item,grant) || names[grant.effective] : p.adapter.agentQuery?'无精确清单':'仅支持结构')}</span></label>;
          })}</section>;
      })}
    </div>
    <div className="mc-row mc-bottom"><span role="status">已选 {selected.length} 个连接{hidden>0 && ` · 筛选隐藏 ${hidden} 个`}{picked.size!==selected.length && ' · 已排除变更目标'}</span>
      <span className="spacer"/><button onClick={back}>取消</button><button className="primary" disabled={!selected.length || data.policy.settings.paused || keyState(item)!=='有效'} onClick={()=>edit(item,selected)}>配置权限</button></div>
  </div>;
}

export function Grants({data,item,profile,edit,pick,create,groups}: {data:AgentData;item?:ClientInfo;profile?:AgentProfile;edit:StartEdit;pick:(c:ClientInfo)=>void;create:()=>void;groups:(c:ClientInfo)=>void}) {
  const {labels}=useContext(PreferencesContext);
  const [query,setQuery]=useState('');
  const [filter,setFilter]=useState('');
  const [detail,setDetail]=useState<string>();
  const [adding,setAdding]=useState(false);
  const grants=data.grants.filter(g=>item ? g.client===item.id : g.connection===profile?.id);
  const rows=grants.flatMap(g=>{
    const p=profile ?? data.profiles.find(p=>p.id===g.connection);
    const client=item ?? data.clients.find(c=>c.id===g.client);
    if (!client || !p) return [];
    const reason=status(data,client,g);
    const group=data.groups.find(x=>x.id===p.groupId)?.name;
    return [{g,p,client,reason,group}];
  });
  const selected=rows.find(r=>r.g.id===detail);
  const decision=selected && data.dynamic?.decisions.find(d=>d.client===selected.client.id && d.connection===selected.p.id);
  const shown=rows.filter(({g,p,client,reason,group})=>matches(query,item?p.name:keyTitle(client),group,labels[p.id]?.environment,p.adapter.id) &&
    (!filter || (filter==='deny'?!!reason:!reason && (filter==='write'?operations(g).length>0:g.effective===filter))));
  const available=data.clients.filter(c=>!grants.some(g=>g.client===c.id));
  const add=<button className="primary" disabled={data.policy.settings.paused || (item ? keyState(item)!=='有效': !!profile && !!blocked(data,profile))} onClick={()=>item?pick(item):setAdding(true)}><Plus size={15}/>添加精确授权</button>;
  return <>
    {item && <Availability data={data} item={item}/>}
    {profile && blocked(data,profile) && <p role="status">{blocked(data,profile)}</p>}
    {!grants.length ? <div className="mc-empty">{item?'暂无精确清单':'暂无密钥配置精确清单'}{add}</div> : <>
      <div className="mc-row mc-filters"><SearchInput aria-label="搜索授权" placeholder={item?'搜索连接或分组':'搜索密钥'} value={query} onValueChange={setQuery}/>
        <select aria-label="筛选权限" value={filter} onChange={e=>setFilter(e.target.value)}><option value="">全部权限</option><option value="structure">查看结构</option><option value="query">查询数据</option><option value="write">包含写入</option><option value="deny">不可用</option></select><span className="spacer"/>{add}</div>
      {!shown.length && <p role="status">没有匹配的授权</p>}
      {Array.from(new Set(shown.map(r=>item?r.group || '未分组':''))).map(group=><details open className="mc-grant-group" key={group}>
        <summary>{group || '密钥'} · {shown.filter(r=>(item?r.group || '未分组':'')===group).length}</summary>
        {shown.filter(r=>(item?r.group || '未分组':'')===group).map(({g,p,client,reason})=><div key={g.id} className="mc-grant-row">
          <button title={item?p.name:keyTitle(client)} onClick={()=>setDetail(g.id)}><bdi>{item?p.name:keyTitle(client)}</bdi></button>
          <button title={reason || '权限详情'} onClick={()=>setDetail(g.id)}><span>{reason || [names[g.effective],...operations(g).map(a=>actions[a])].join('、')}</span></button>
          <span>{g.objects.length} 个对象 · {fields(g)} 个字段</span><span>{source[g.source]}</span>
          <button onClick={()=>edit(client,[p])}>编辑</button>
        </div>)}
      </details>)}
    </>}
    {profile && adding && <Modal title={'添加授权 · '+profile.name} close={()=>setAdding(false)}><div className="dialog-fields">
      {!available.length && <p>暂无可添加的密钥</p>}
      {available.map(c=><button key={c.id} disabled={keyState(c)!=='有效'} onClick={()=>{setAdding(false);edit(c,[profile]);}}>{keyTitle(c)} · {keyState(c)}</button>)}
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
        {selected.group && <button onClick={()=>{setDetail(undefined);groups(selected.client);}}>分组权限</button>}
        <h3>已保存范围</h3>
        {selected.g.objects.map(o=><details key={JSON.stringify([o.schema,o.name])}><summary>{[o.schema,o.name].filter(Boolean).join('.')} · {o.query?'查询数据':'查看结构'}</summary><p>{o.fields.join('、')}</p></details>)}
        {selected.g.writeGrants.map(w=><p key={w.object}>{w.object} · {w.actions.map(a=>actions[a]).join('、')} · {w.fields.join('、')}</p>)}
      </div><footer className="dialog-footer"><span className="spacer"/><button className="primary" onClick={()=>{setDetail(undefined);edit(selected.client,[selected.p]);}}>编辑权限</button></footer>
    </Modal>}
  </>;
}

export function ConnectionList({data,current,choose}:{data:AgentData;current?:string;choose:(id:string)=>void}) {
  const [query,setQuery]=useState('');
  const {labels}=useContext(PreferencesContext);
  return <div className="mc-tree"><SearchInput aria-label="搜索数据库连接" placeholder="搜索连接" value={query} onValueChange={setQuery}/>
    {[...data.groups,{id:null,name:'未分组'}].map(group=>{
      const items=data.profiles.filter(p=>p.groupId===group.id && matches(query,group.name,p.name,p.adapter.id,labels[p.id]?.environment));
      return items.length>0 && <details open key={group.id??''}><summary><ChevronRight size={14}/>{group.name}</summary>
        {items.map(p=><button key={p.id} aria-pressed={current===p.id} title={p.name} onClick={()=>choose(p.id)}><Database size={14}/><bdi>{p.name}</bdi><small title="可见此连接的密钥数">{data.dynamic?.decisions.filter(d=>d.connection===p.id && d.visible).length ?? '—'}</small></button>)}
      </details>;
    })}</div>;
}
