import { useEffect, useLayoutEffect, useRef, useState, type RefObject } from 'react';
import { ArrowLeft, Database, History, KeyRound, Plug, Plus, RefreshCw, Settings2, ShieldCheck } from 'lucide-react';
import { api, type AgentProfile, type ClientInfo, type HttpStatus } from './api';
import { AgentDialog } from './AgentDialog';
import { AgentSettings, type AgentDraft } from './AgentSettings';
import { isProduction, useAgentData, useExpiry } from './AgentPolicy';
import { confirmAction } from './confirmAction';
import { type usePreferences } from './preferences';
import { SettingsFeedback } from './Settings';
import { Configuration, KeyActions, KeyForm, KeyList, Secret, expiryText, keyGrants, keyState, keyTitle, type KeyTab, type ManageKey, type OpenKey } from './McpKeys';
import { ConnectionList, ConnectionPicker, Grants, type StartEdit } from './McpPermissions';
import { McpActivity, McpApprovals } from './McpActivity';
import { Decisions, RuleEditor, RuleSummary, type RuleTarget } from './McpRules';
import './mcp-workspace.css';

const pages = {
  keys: ['密钥',KeyRound], connections:['数据库权限',Database], approvals:['审批',ShieldCheck], activity:['调用记录',History], settings:['设置',Settings2],
} as const;
const tabs = {permissions:'数据库权限',configuration:'接入配置',activity:'调用记录',settings:'密钥设置'};
export type McpLocation = {page:keyof typeof pages; client?:string; tab?:KeyTab; connection?:string; groups?:boolean; failures?:boolean};
type Props = {
  location: RefObject<McpLocation>; prefs: ReturnType<typeof usePreferences>; pending:number; close:()=>void;
  newConnection:()=>void; creating:boolean;
  exit:RefObject<{leave:()=>void; navigate:(next:McpLocation)=>void; busy:boolean; reason:string}|null>;
};
type Editor = {client:string; connections:AgentProfile[]; target:AgentProfile};

export function McpWorkspace({location,prefs,pending,close,newConnection,creating,exit}:Props) {
  const {data,loading,error,reload,readSnapshot}=useAgentData(true);
  useExpiry(data?.clients,data?.grants);
  const [view,setView]=useState(location.current);
  const [keyForm,setKeyForm]=useState<{item?:ClientInfo}>();
  const [draft,setDraft]=useState<AgentDraft>({});
  const [busy,setBusy]=useState(false);
  const [message,setMessage]=useState('');
  const [failure,setFailure]=useState('');
  const [http,setHttp]=useState<HttpStatus>();
  const [picking,setPicking]=useState(false);
  const [editor,setEditor]=useState<Editor>();
  const [rule,setRule]=useState<RuleTarget>();
  const [connectionHistory,setConnectionHistory]=useState(false);
  const scroll=useRef<HTMLDivElement>(null);
  const wasCreating=useRef(creating);
  const httpRead=useRef(0);
  const current=data?.clients.find(c=>c.id===view.client);
  const summary=data && current ? keyGrants(data,current) : undefined;
  const profile=data?.profiles.find(p=>p.id===view.connection) ?? (!view.connection ? data?.profiles[0] : undefined);
  const page=view.page;
  const tab=view.tab ?? 'permissions';
  const blocked=!!error || loading || busy;
  const changes = [draft.newGroupName?.trim() && '新分组名称',
    draft.rename && draft.rename.name !== draft.rename.original && '分组改名',
    draft.port !== undefined && '端口', draft.terms !== undefined && '敏感词'].filter(Boolean);
  const unsaved = changes.length ? `MCP 设置未保存：${changes.join('、')}` : '';
  const activeNav=useRef<HTMLButtonElement>(null);
  useLayoutEffect(()=>{activeNav.current?.focus();},[]);
  useEffect(()=>{
    if (wasCreating.current && !creating) void reload();
    wasCreating.current=creating;
  },[creating]);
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
  async function leave(){
    if (busy || editor || keyForm || rule) return;
    if (unsaved && !await confirmAction('放弃 MCP 草稿',unsaved,'放弃草稿')) return;
    close();
  }
  useLayoutEffect(()=>{
    exit.current={leave:()=>void leave(), navigate:next=>{if (!busy && !editor && !keyForm && !rule) navigate(next);}, busy, reason:unsaved};
    return ()=>{exit.current=null;};
  });
  function navigate(next:McpLocation){
    location.current=next;
    setView(next);setPicking(false);setConnectionHistory(false);setMessage('');setFailure('');
    if (scroll.current) scroll.current.scrollTop=0;
  }
  const open:OpenKey=(item,tab)=>navigate({page:'keys',client:item.id,tab});
  const groups=(item:ClientInfo)=>navigate({page:'connections',groups:true,client:item.id});
  const pick=(item:ClientInfo)=>{open(item,'permissions');setPicking(true);};
  const edit:StartEdit=(item,connections)=>{
    if (!connections.length) return;
    setFailure('');setMessage('');setEditor({client:item.id,connections,target:connections[0]});
  };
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
    navigate({page:'keys',client:id,tab:created?'permissions':'settings'});
    setMessage(created?'密钥已创建':'密钥已保存');
    void reload();
  }
  const settingsProps={data:data!,reload,lock:setBusy,draft,edit:(value:Partial<AgentDraft>)=>setDraft(old=>({...old,...value})),
    editRule:setRule,currentId:view.client,selectKey:(client:string)=>navigate({...view,client}),onHttp:updateHttp};
  const permissions={data:data!,pick,edit,create,groups};
  return <section className="mc-workspace" aria-label="MCP 管理">
    <nav className="mc-nav" aria-label="MCP 导航"><strong>MCP 管理</strong>
      {(Object.keys(pages) as (keyof typeof pages)[]).map(key=>{
        const [name,Icon]=pages[key];
        return <button key={key} ref={page===key?activeNav:null} disabled={busy} aria-current={page===key?'page':undefined} onClick={()=>navigate({page:key})}>
          <Icon size={16}/>{name}{key==='approvals' && pending>0 && <b>{pending}</b>}
        </button>;
      })}
      <span className="spacer"/><button disabled={busy} onClick={()=>void leave()}><ArrowLeft size={16}/>返回工作台</button>
    </nav>
    <div className="mc-body">
      <div className="mc-notices">
        {data?.policy.settings.paused && <div className="mc-row" role="status">全局访问已暂停<button disabled={busy} onClick={()=>navigate({page:'settings'})}>查看设置</button></div>}
        {message && <span role="status">{message}</span>}
        {loading && <span role="status">读取中…</span>}
        {(error || failure) && <div className="mc-row error" role="alert">{error || failure}<button disabled={loading || busy} onClick={()=>{setFailure('');void reload();}}>重新读取</button></div>}
        {data?.ruleError && <div role="alert" className="error">{data.ruleError}<button disabled={busy || loading} onClick={()=>void reload()}>重试核实</button></div>}
        <SettingsFeedback model={prefs}/>
      </div>
      <div className="mc-content" ref={scroll} inert={blocked}>
        {data && <>
          {page==='keys' && !view.client && <KeyList data={data} create={create} open={open} manage={manage} failure={setFailure}/>}
          {page==='keys' && view.client && !current && !loading && !error && <div className="mc-empty">密钥已失效<button onClick={()=>navigate({page:'keys'})}>返回密钥列表</button></div>}
          {page==='keys' && current && (picking ? <ConnectionPicker data={data} item={current} edit={edit} back={()=>setPicking(false)} newConnection={newConnection}/> : <div key={current.id}>
            <div className="mc-row mc-heading"><button onClick={()=>navigate({page:'keys'})}><ArrowLeft size={15}/>密钥</button><span>/</span><h2>{current.name}</h2></div>
            <div className="mc-row mc-meta"><span>{keyState(current)}</span><code>{current.id.slice(0,8)}</code><span>{expiryText(current)}</span>
              {current.recentFailures >= 3 && <button className="mcp-risk" onClick={()=>navigate({page:'keys',client:current.id,tab:'activity',failures:true})}>近 10 分钟失败 {current.recentFailures} 次</button>}
              {current.lastUsed && <span>最近调用 {new Date(current.lastUsed*1000).toLocaleString()}</span>}<span className="spacer"/>
              {tab!=='configuration' && <Secret key={current.generation} item={current} failure={setFailure}/>}
            </div>
            <div className="mc-tabs">{(Object.keys(tabs) as KeyTab[]).map(key=><button key={key} aria-pressed={key===tab} onClick={()=>open(current,key)}>{tabs[key]}</button>)}</div>
            {tab==='permissions' && <>
              <RuleSummary data={data} target={{kind:'key',client:current.id,id:''}} edit={setRule}/>
              <Decisions data={data} client={current} edit={setRule}>
                <h3>高级精确授权</h3>
                <div className="mc-row mc-meta">
                  <span role="status">已保存 {summary?.saved.length} 个连接的精确清单</span>
                  <span className="mcp-policy-sources">全局 {current.globalDefaults} · 分组 {current.groupDefaults} · 连接独立设置 {current.connectionDefaults}</span>
                </div>
                <Grants {...permissions} item={current}/>
              </Decisions>
            </>}
            {tab==='configuration' && <Configuration key={current.generation} item={current} data={data} http={http} update={updateHttp} reload={reload} settings={()=>navigate({page:'settings'})} authorize={()=>pick(current)}/>}
            {tab==='activity' && <McpActivity data={data} client={current.id} failures={view.failures}/>}
            {tab==='settings' && <><dl><dt>名称</dt><dd>{current.name}</dd><dt>有效期</dt><dd>{expiryText(current)}</dd><dt>备注</dt><dd>{current.note || '—'}</dd></dl>
              <div className="mc-row"><KeyActions item={current} manage={manage}/></div></>}
          </div>)}
          {page==='connections' && <>
            <div className="mc-row mc-heading"><h2>数据库权限</h2><span className="spacer"/>
              <div className="access-choices"><button disabled={busy} aria-pressed={!view.groups} onClick={()=>navigate({...view,groups:false})}>连接</button>
                <button disabled={busy} aria-pressed={!!view.groups} onClick={()=>navigate({...view,groups:true})}>分组权限</button></div></div>
            {view.groups ? <AgentSettings key="groups" {...settingsProps} groupsOnly/> : !data.profiles.length ? <div className="mc-empty">暂无连接<button onClick={newConnection}><Plus size={15}/>新建连接</button></div> :
              <div className="mc-split"><ConnectionList data={data} current={profile?.id} choose={connection=>navigate({...view,connection})}/>
                <div key={profile?.id} className="mc-connection">{profile ? <>
                  <div className="mc-row"><h3>{profile.name}</h3><span>{profile.adapter.label || profile.adapter.id} · {prefs.value.labels[profile.id]?.environment || '未设置环境'}</span></div>
                  <div className="mc-tabs"><button aria-pressed={!connectionHistory} onClick={()=>setConnectionHistory(false)}>密钥权限</button><button aria-pressed={connectionHistory} onClick={()=>setConnectionHistory(true)}>调用记录</button></div>
                  {connectionHistory ? <McpActivity data={data} connection={profile.id}/> : <>
                    <RuleSummary data={data} target={{kind:'connection',client:null,id:profile.id}} edit={setRule}/>
                    <Decisions data={data} profile={profile} edit={setRule}/>
                    <h3>高级精确授权</h3><Grants {...permissions} profile={profile}/></>}
                </> : <p role="alert">原连接已删除</p>}</div>
              </div>}
          </>}
          {page==='activity' && <><h2>调用记录</h2><McpActivity data={data}/></>}
          {page==='approvals' && <><h2>审批</h2><McpApprovals data={data}/></>}
          {page==='settings' && <><h2>设置</h2><AgentSettings key="settings" {...settingsProps} groupsOnly={false}/>
            <details className="mc-templates"><summary>授权模板 · {prefs.value.grantTemplates.length}</summary>
              {prefs.value.grantTemplates.map(t=><div key={t.name} className="mc-row"><strong>{t.name}</strong>{t.pageLimit} 行 · {t.pageKib} KiB · {t.timeoutSeconds} 秒<span className="spacer"/>
                <button className="danger" disabled={prefs.saving || !prefs.ready} onClick={async()=>{if(await confirmAction('删除模板',t.name,'删除模板')) prefs.update(v=>({grantTemplates:v.grantTemplates.filter(a=>a!==t)}));}}>删除</button></div>)}
            </details></>}
        </>}
      </div>
    </div>
    <footer className="mc-bar"><Plug size={14}/><button disabled={busy} onClick={()=>navigate({page:'settings'})}>{!http?'HTTP 状态未知':http.error?'HTTP 异常':http.running?'HTTP 运行中':'HTTP 已关闭'}</button>
      {http?.running && <code>{http.endpoint}</code>}<span className="spacer"/>{unsaved && <span>设置未保存</span>}{data && <span>{data.clients.length} 把密钥</span>}
      <button className="icon" aria-label="刷新 MCP" disabled={busy || loading} onClick={()=>{void refreshHttp();void reload();}}><RefreshCw size={13}/></button></footer>
    {rule && data && <RuleEditor data={data} target={rule} close={()=>setRule(undefined)} reload={readSnapshot}
      saved={()=>{setRule(undefined);setMessage('动态权限已保存');void reload();}}/>}
    {keyForm && data && <KeyForm item={keyForm.item} names={data.clients} saved={saved} close={()=>setKeyForm(undefined)}/>}
    {editor && <AgentDialog target={editor.target} connections={editor.connections} initialClient={editor.client} preferences={prefs}
      environment={prefs.value.labels[editor.target.id]?.environment} onConnection={id=>{
        const target=editor.connections.find(p=>p.id===id);
        if (target) setEditor({...editor,target});
      }} onApplied={notice=>{setMessage(notice);setPicking(false);void reload();}}
      close={async()=>{setEditor(undefined);await reload();}} goToKeys={()=>{setEditor(undefined);navigate({page:'keys'});void reload();}}/>}
  </section>;
}
