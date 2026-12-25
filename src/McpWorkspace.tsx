import { useEffect, useLayoutEffect, useRef, useState, type RefObject } from 'react';
import { ArrowLeft, History, KeyRound, RefreshCw, Settings2, ShieldCheck } from 'lucide-react';
import { api, type AgentProfile, type ClientInfo, type HttpStatus } from './api';
import { AgentDialog } from './AgentDialog';
import { AgentSettings, type AgentDraft } from './AgentSettings';
import { isProduction, useAgentData, useExpiry } from './AgentPolicy';
import { confirmAction } from './confirmAction';
import { type usePreferences } from './preferences';
import { GroupMembers } from './GroupMembers';
import { Modal, Configuration, KeyActions, KeyForm, KeyList, Secret, expiryText, keyGrants, keyState, keyTitle, type KeyTab, type ManageKey, type OpenKey } from './McpKeys';
import { Grants } from './McpPermissions';
import { McpActivity, McpApprovals } from './McpActivity';
import { Decisions, RuleEditor, RuleSummary, type RuleTarget } from './McpRules';
import './mcp-workspace.css';

const pages = {
  settings:['全局权限与接入',Settings2], keys:['密钥',KeyRound], approvals:['审批',ShieldCheck], activity:['调用记录',History],
} as const;
const tabs = {configuration:'接入配置',permissions:'有效权限',activity:'调用记录',settings:'密钥设置'};
export type McpLocation = {page:keyof typeof pages; client?:string; tab?:KeyTab; failures?:boolean};
export type McpControl = {navigate:(next:McpLocation)=>void; busy:boolean; reason:string};
type Preferences = ReturnType<typeof usePreferences>;
export type McpProps = {location:RefObject<McpLocation>; prefs:Preferences; pending:number; exit:RefObject<McpControl|null>};

export function McpSettings({location,prefs,pending,exit,draft,edit,unsaved}:McpProps & {
  draft:AgentDraft; edit:(value:Partial<AgentDraft>)=>void; unsaved:string;
}) {
  const {data,loading,error,reload,readSnapshot}=useAgentData(true);
  useExpiry(data?.clients,data?.grants);
  const [view,setView]=useState(location.current);
  const [keyForm,setKeyForm]=useState<{item?:ClientInfo}>();
  const [busy,setBusy]=useState(false);
  const [message,setMessage]=useState('');
  const [failure,setFailure]=useState('');
  const [http,setHttp]=useState<HttpStatus>();
  const [rule,setRule]=useState<RuleTarget>();
  const httpRead=useRef(0);
  const current=data?.clients.find(c=>c.id===view.client);
  const page=view.page;
  const tab=view.tab ?? 'configuration';
  const blocked=!!error || loading || busy;
  function updateHttp(value:HttpStatus|undefined){httpRead.current++;setHttp(value);}
  async function refreshHttp(){
    const seq=++httpRead.current;
    try { const value=await api.httpStatus(false); if (seq===httpRead.current) setHttp(value); }
    catch {if (seq===httpRead.current) setHttp(undefined);}
  }
  useEffect(()=>{
    void refreshHttp();
    const update=()=>{if(!document.querySelector('dialog[open]')) void refreshHttp();};
    window.addEventListener('focus',update);
    return ()=>{window.removeEventListener('focus',update);httpRead.current++;};
  },[]);
  useLayoutEffect(()=>{
    exit.current={navigate:next=>{if (!busy && !keyForm && !rule) navigate(next);},busy,reason:unsaved};
    return ()=>{exit.current=null;};
  });
  function navigate(next:McpLocation){
    location.current=next;
    setView(next);setMessage('');setFailure('');
    document.querySelector('.settings article')?.scrollTo(0,0);
  }
  const open:OpenKey=(item,tab)=>navigate({page:'keys',client:item.id,tab});
  const create=()=>setKeyForm({});
  const manage:ManageKey=async(item,action)=>{
    if (!data || blocked) return;
    if (action==='edit') {setKeyForm({item});return;}
    const [title,detail]={
      pause:['暂停密钥','停止访问，保留已有授权。'],resume:['恢复密钥','恢复仍然有效的授权。'],
      rotate:['重置密钥',`旧密钥立即失效。保留原授权和有效期（${expiryText(item)}）。请更新客户端配置。`],
      revoke:['撤销密钥','永久移除此密钥及其全部授权。'],
    }[action];
    const {saved,visible}=keyGrants(data,item);
    const prod=data.profiles.filter(p=>(saved.some(g=>g.connection===p.id) || visible?.some(d=>d.connection===p.id)) && isProduction(prefs.value.labels[p.id]?.environment));
    setBusy(true);setMessage('');setFailure('');
    try {
      if (!await confirmAction(title,`${keyTitle(item)} · ${visible?.length ?? "未知"} 个可见连接 · ${saved.length} 份精确清单\n${detail}`+(prod.length?'\n生产环境：'+prod.map(p=>p.name).join('、'):''),title)) return;
      await api.manageClient(item,action,action==='rotate'?item.expiresAt ?? undefined:undefined);
      if (action==='revoke' && current?.id===item.id) navigate({page:'keys'});
      if (action==='rotate') open(item,'configuration');
      setMessage(`已${title} · ${item.name}`);
      await reload();
    } catch (e) {setFailure(String(e));}
    finally {setBusy(false);}
  };
  function saved(id:string){
    const created=!keyForm?.item;
    setKeyForm(undefined);
    navigate({page:'keys',client:id,tab:created?'configuration':'settings'});
    setMessage(created?'密钥已创建':'密钥已保存');
    void reload();
  }
  const settingsProps={data:data!,reload,lock:setBusy,draft,edit,
    editRule:setRule,onHttp:updateHttp};
  return <section className="mc-workspace" aria-label="MCP 设置">
    <div className="mc-nav mc-row" role="group" aria-label="MCP 设置选项">
      {(Object.keys(pages) as (keyof typeof pages)[]).map(key=>{
        const [name,Icon]=pages[key];
        return <button key={key} disabled={busy} aria-current={page===key?'page':undefined} onClick={()=>navigate({page:key})}>
          <Icon size={15}/>{name}{key==='approvals' && pending>0 && <b>{pending}</b>}
        </button>;
      })}
      <span className="spacer"/><button className="icon" aria-label="刷新 MCP" disabled={busy || loading} onClick={()=>{void refreshHttp();void reload();}}><RefreshCw size={14}/></button>
    </div>
    <div className="mc-body">
      <div className="mc-notices">
        {data?.policy.settings.paused && <div className="mc-row" role="status">全局访问已暂停<button disabled={busy} onClick={()=>navigate({page:'settings'})}>查看设置</button></div>}
        {message && <span role="status">{message}</span>}
        {loading && <span role="status">读取中…</span>}
        {(error || failure) && <div className="mc-row error" role="alert">{error || failure}<button disabled={loading || busy} onClick={()=>{setFailure('');void reload();}}>重新读取</button></div>}
        {data?.ruleError && <div role="alert" className="error">{data.ruleError}<button disabled={busy || loading} onClick={()=>void reload()}>重试核实</button></div>}
        {unsaved && <span>{unsaved}</span>}
      </div>
      <div className="mc-content" inert={blocked}>
        {data && <>
          {page==='keys' && !view.client && <KeyList data={data} create={create} open={open} manage={manage} failure={setFailure}/>}
          {page==='keys' && view.client && !current && !loading && !error && <div className="mc-empty">密钥已失效<button onClick={()=>navigate({page:'keys'})}>返回密钥列表</button></div>}
          {page==='keys' && current && <div key={current.id}>
            <div className="mc-row mc-heading"><button onClick={()=>navigate({page:'keys'})}><ArrowLeft size={15}/>密钥</button><span>/</span><h2>{current.name}</h2></div>
            <div className="mc-row mc-meta"><span>{keyState(current)}</span><code>{current.id.slice(0,8)}</code><span>{expiryText(current)}</span>
              {current.recentFailures >= 3 && <button className="mcp-risk" onClick={()=>navigate({page:'keys',client:current.id,tab:'activity',failures:true})}>近 10 分钟失败 {current.recentFailures} 次</button>}
              {current.lastUsed && <span>最近调用 {new Date(current.lastUsed*1000).toLocaleString()}</span>}<span className="spacer"/>
              {tab!=='configuration' && <Secret key={current.generation} item={current} failure={setFailure}/>}
            </div>
            <div className="mc-tabs">{(Object.keys(tabs) as KeyTab[]).map(key=><button key={key} aria-pressed={key===tab} onClick={()=>open(current,key)}>{tabs[key]}</button>)}</div>
            {tab==='permissions' && <Decisions data={data} client={current} edit={setRule}>
              <span className="mcp-policy-sources">已保存 {keyGrants(data,current).saved.length} 份精确清单</span>
              <p className="muted">在侧栏的连接菜单中打开「MCP 权限」，可调整此密钥的对象、字段与写入动作。</p>
            </Decisions>}
            {tab==='configuration' && <Configuration key={current.generation} item={current} data={data} http={http} update={updateHttp} reload={reload} settings={()=>navigate({page:'settings'})} authorize={()=>open(current,'permissions')}/>}
            {tab==='activity' && <McpActivity data={data} client={current.id} failures={view.failures}/>}
            {tab==='settings' && <><dl><dt>名称</dt><dd>{current.name}</dd><dt>有效期</dt><dd>{expiryText(current)}</dd><dt>备注</dt><dd>{current.note || '—'}</dd></dl>
              <div className="mc-row"><KeyActions item={current} manage={manage}/></div></>}
          </div>}
          {page==='activity' && <><h2>调用记录</h2><McpActivity data={data}/></>}
          {page==='approvals' && <><h2>审批</h2><McpApprovals data={data}/></>}
          {page==='settings' && <><AgentSettings {...settingsProps}/>
            <details className="mc-templates"><summary>授权模板 · {prefs.value.grantTemplates.length}</summary>
              {prefs.value.grantTemplates.map(t=><div key={t.name} className="mc-row"><strong>{t.name}</strong>{t.pageLimit} 行 · {t.pageKib} KiB · {t.timeoutSeconds} 秒<span className="spacer"/>
                <button className="danger" disabled={prefs.saving || !prefs.ready} onClick={async()=>{if(await confirmAction('删除模板',t.name,'删除模板')) prefs.update(v=>({grantTemplates:v.grantTemplates.filter(a=>a!==t)}));}}>删除</button></div>)}
            </details></>}
        </>}
      </div>
    </div>
    {rule && data && <RuleEditor data={data} target={rule} close={()=>setRule(undefined)} reload={readSnapshot}
      saved={()=>{setRule(undefined);setMessage('MCP 权限已保存');void reload();}}/>}
    {keyForm && data && <KeyForm item={keyForm.item} names={data.clients} saved={saved} close={()=>setKeyForm(undefined)}/>}
  </section>;
}

export type Resource = {kind:'connection'|'group'; id:string; name:string; revision:string|number};
export function ResourcePermissions({target,prefs,close,keys}:{target:Resource;prefs:Preferences;close:()=>void;keys:()=>void}) {
  const {data,loading,error,reload,readSnapshot}=useAgentData(true);
  const [rule,setRule]=useState<RuleTarget>();
  const [editor,setEditor]=useState<{client:string;profile:AgentProfile;connections:AgentProfile[]}>();
  function editGrants(item:ClientInfo,connections:AgentProfile[]) {
    setEditor({client:item.id,profile:connections[0],connections});
  }
  const [busy,setBusy]=useState(false);
  const [message,setMessage]=useState('');
  const [selected,setSelected]=useState('');
  const profile=target.kind==='connection' ? data?.profiles.find(p=>p.id===target.id && p.revision===target.revision) : undefined;
  const group=target.kind==='group' ? data?.groups.find(g=>g.id===target.id && g.revision===target.revision) : undefined;
  const client=data?.clients.find(c=>c.id===selected);
  const parent=data?.groups.find(g=>g.id===profile?.groupId);
  useExpiry(data?.clients,data?.grants);
  async function run(change:()=>Promise<void>) {
    if (busy) return;
    setBusy(true);setMessage('');
    try {await change();} catch(e) {setMessage(String(e));} finally {setBusy(false);}
  }
  return <div className="mc-workspace">
    <Modal title={(target.kind==='group'?'分组':'连接')+' · '+target.name+' · MCP 权限'} busy={busy} close={close}>
      <div className="dialog-fields mc-resource">
        {loading && <span role="status">正在读取权限…</span>}
        {(error || data?.ruleError) && <p role="alert" className="error">{error || data?.ruleError}<button onClick={()=>void reload()}>重新读取</button></p>}
        {message && <p role="status">{message}</p>}
        {!error && data && (profile || group ? <div className="mc-connection" inert={busy || loading}>
          <p className="muted">{group ? '全局默认权限 · 适用于当前 '+group.connections+' 个连接和未来成员' : '上级权限 · '+(parent?.name ?? '全局默认权限')}</p>
          <RuleSummary data={data} target={{kind:target.kind,id:target.id,client:null}} edit={setRule}/>
          {profile && <>
            <Decisions data={data} profile={profile} edit={setRule}/>
            <h3>按密钥精确授权</h3>
            {!data.clients.length ? <button className="bordered manage-keys" onClick={keys}>前往创建密钥</button> : <Grants data={data} profile={profile} create={keys} edit={editGrants}/>}
          </>}
          {group && !data.clients.length && <button className="bordered manage-keys" onClick={keys}>前往创建密钥</button>}
          {group && <Decisions data={data} groupId={group.id} edit={setRule}/>}
          {group && !!data.clients.length && <details className="mcp-settings"><summary>批量调整成员的精确授权</summary>
            <label>密钥<select value={selected} onChange={e=>setSelected(e.target.value)}><option value="">请选择密钥</option>
              {data.clients.map(c=><option key={c.id} value={c.id}>{keyTitle(c)}</option>)}</select></label>
            {client && <GroupMembers edit={profiles=>editGrants(client,profiles)} key={client.id} group={group} profiles={data.profiles} client={client} stateRevision={data.policy.stateRevision} disabled={busy} paused={data.policy.settings.paused} run={run} reload={reload}/>}
          </details>}
        </div> : <p role="alert">目标已变更或已删除，请关闭后从侧栏重新打开。</p>)}
      </div>
    </Modal>
    {rule && data && <RuleEditor data={data} target={rule} close={()=>setRule(undefined)} reload={readSnapshot}
      saved={()=>{setRule(undefined);setMessage('MCP 权限已保存');void reload();}}/>}
    {editor && <AgentDialog connections={editor.connections} onConnection={id=>{
      const profile=editor.connections.find(p=>p.id===id);
      if (profile) setEditor({...editor,profile});
    }} target={editor.profile} initialClient={editor.client} preferences={prefs}
      environment={prefs.value.labels[editor.profile.id]?.environment} goToKeys={keys}
      close={async()=>{setEditor(undefined);await reload();}} onApplied={notice=>{setMessage(notice);void reload();}}/>}
  </div>;
}
