import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { Check, Copy, Database, Ellipsis, Eye, EyeOff, History, Pause, Pencil, Play, Plug, Plus, RefreshCw, Trash2, X } from 'lucide-react';
import { api, type ClientInfo, type HttpStatus } from './api';
import { type AgentData, localDateTime, useExpiry } from './AgentPolicy';
import { CopyField } from './AgentSettings';
import { confirmAction } from './confirmAction';
import { useDraftDialog } from './useDraftDialog';
import { SearchInput } from './SearchInput';
import { isImeKey } from './ime';

export type KeyTab = 'permissions' | 'configuration' | 'activity' | 'settings';
export type KeyAction = 'pause' | 'resume' | 'rotate' | 'revoke' | 'edit';
export type OpenKey = (key: ClientInfo, tab: KeyTab) => void;
export type ManageKey = (key: ClientInfo, action: KeyAction) => void;
export const keyTitle = (item: ClientInfo) => `${item.name} · ${item.id.slice(0, 8)}`;
export const expiryText = (item: ClientInfo) => item.expiresAt ? new Date(item.expiresAt * 1000).toLocaleString() : '长期有效';
export const keyState = (item: ClientInfo) => item.expiresAt != null && item.expiresAt <= Date.now() / 1000 ? '已过期' : item.paused ? '已暂停' : '有效';
export function keyGrants(data: AgentData, item: ClientInfo) {
  const saved = data.grants.filter(g => g.client === item.id);
  const active = keyState(item) === '有效' && !data.policy.settings.paused
    ? saved.filter(g => g.effective !== 'deny' && (g.expiresAt == null || g.expiresAt * 1000 > Date.now())).length : 0;
  return { saved, active, label: !saved.length ? '未授权' : active === saved.length ? String(active) : `${active} / ${saved.length}` };
}

export function Modal({title, close, children, panel = false}: {title: string; close: () => void; children: ReactNode; panel?: boolean}) {
  const { dialog, headingId } = useDraftDialog(true);
  return <dialog className={'mcp-modal' + (panel ? ' mcp-drawer' : '')} ref={dialog} aria-labelledby={headingId}
    onCancel={e => { e.preventDefault(); e.stopPropagation(); close(); }}>
    <header className="dialog-header"><h2 id={headingId}>{title}</h2><button className="icon" aria-label={'关闭' + title} onClick={close}><X size={16}/></button></header>
    {children}
  </dialog>;
}

export function KeyForm({item, names, close, saved}: {item?: ClientInfo; names: ClientInfo[]; close: () => void; saved: (id: string) => void}) {
  const [name,setName] = useState(item?.name ?? '');
  const [note,setNote] = useState(item?.note ?? '');
  const [expiry,setExpiry] = useState(localDateTime(item?.expiresAt));
  const [days,setDays] = useState<number | undefined>(expiry ? undefined : 0);
  const [error,setError] = useState('');
  const [busy,setBusy] = useState(false);
  const running = useRef(false);
  const [intent] = useState(() => crypto.randomUUID());
  const until = expiry ? Math.floor(Date.parse(expiry)/1000) : undefined;
  const expired = useExpiry(undefined,undefined,until);
  const invalid = until !== undefined && (!Number.isFinite(until) || expired({expiresAt:until}));
  async function dismiss() {
    if (running.current) return;
    const dirty = name !== (item?.name ?? '') || note !== (item?.note ?? '') || expiry !== localDateTime(item?.expiresAt);
    if (!dirty || await confirmAction('放弃更改','未保存的密钥信息将丢失。','放弃更改')) close();
  }
  async function submit() {
    if (running.current || !name.trim() || invalid) return;
    running.current = true; setBusy(true); setError('');
    try {
      if (item) {
        if (item.expiresAt !== null && (until == null || until > item.expiresAt) &&
          !await confirmAction('延长密钥有效期', `${keyTitle(item)}\n仍有效的授权将继续生效。`, '确认延长')) return;
        await api.updateAgentKey(item,name.trim(),note.trim(),until);
        saved(item.id);
      } else {
        const result = await api.issueAgentKey(name.trim(),intent,until,note.trim());
        saved(result.id);
      }
    } catch (reason) { setError(String(reason)); }
    finally { running.current = false; setBusy(false); }
  }
  return <Modal title={item ? '编辑密钥' : '创建密钥'} close={() => void dismiss()}>
    <form onSubmit={e => { e.preventDefault(); void submit(); }} onKeyDown={e => {if (e.key === 'Enter' && isImeKey(e.nativeEvent)) e.stopPropagation();}}>
      <fieldset disabled={busy} className="dialog-fields">
        <label>名称<input autoFocus required aria-label="密钥名称" maxLength={100} value={name} onChange={e => setName(e.target.value)}/></label>
        {names.some(c => c.id !== item?.id && c.name === name.trim()) && <span role="status">已有同名密钥</span>}
        <div className="mc-row">有效期{[1,7,30,0].map(n => <button key={n} type="button" aria-pressed={days===n} onClick={() => {
          setDays(n); setExpiry(n ? localDateTime(Math.floor(Date.now()/1000) + n*86400) : '');
        }}>{n ? n+' 天' : '长期'}</button>)}</div>
        <input aria-label="密钥到期时间" type="datetime-local" step={1} value={expiry} onChange={e => {setExpiry(e.target.value);setDays(e.target.value ? undefined : 0);}}/>
        {invalid && <p role="alert" className="error">有效期须晚于当前时间。</p>}
        <label>备注<textarea rows={2} maxLength={500} value={note} onChange={e => setNote(e.target.value)}/></label>
        {error && <p role="alert" className="error">{error}</p>}
      </fieldset>
      <footer className="dialog-footer"><span className="spacer"/><button disabled={busy} type="button" onClick={() => void dismiss()}>取消</button>
        <button className="primary" disabled={busy || !name.trim() || invalid}>{busy ? '保存中…' : item ? '保存' : '创建密钥'}</button></footer>
    </form>
  </Modal>;
}

// 每次显式操作重新取得原文。切换密钥、重置、失焦或超时后不保留明文。
export function Secret({item, reveal=false, failure}: {item:ClientInfo; reveal?:boolean; failure?:(message:string)=>void}) {
  const [raw,setRaw] = useState('');
  const [status,setStatus] = useState<'idle'|'pending'|'copied'|'failed'>('idle');
  const [error,setError] = useState('');
  const seq = useRef(0);
  const field = useRef<HTMLInputElement>(null);
  useLayoutEffect(() => {
    const clear = () => { seq.current++; setRaw(''); setStatus('idle'); };
    window.addEventListener('blur',clear);
    return () => { seq.current++; window.removeEventListener('blur',clear); };
  },[]);
  useEffect(() => {
    if (!raw) return;
    field.current?.select();
    const timer = setTimeout(() => setRaw(''),15000);
    return () => clearTimeout(timer);
  },[raw]);
  useEffect(() => {
    if (status !== 'copied') return;
    const timer = setTimeout(() => setStatus('idle'),2000);
    return () => clearTimeout(timer);
  },[status]);
  async function read(copy:boolean) {
    if (status === 'pending') return;
    const request = ++seq.current;
    setStatus('pending'); setError(''); failure?.('');
    try {
      const value = await api.revealAgentKey(item);
      if (seq.current !== request) return;
      if (!value) throw Error('无法读取密钥');
      if (!copy) { setRaw(value); setStatus('idle'); return; }
      try { await navigator.clipboard.writeText(value); }
      catch { throw Error('复制失败，请重试或在接入配置中显示密钥。'); }
      if (seq.current === request) setStatus('copied');
    } catch (reason) {
      if (seq.current !== request) return;
      if (raw && field.current?.type === 'text') field.current.select();
      setStatus('failed'); setError(String(reason)); failure?.(String(reason));
    }
  }
  return <>
    {reveal && <><input ref={field} readOnly autoComplete="off" spellCheck={false} aria-label="密钥" type={raw?'text':'password'} value={raw || '••••••••••••••••'}/>
      <button className="icon" disabled={status==='pending'} aria-label={raw?'隐藏密钥':'显示密钥'} title={raw?'隐藏密钥':'显示密钥'} onClick={() => raw ? setRaw('') : void read(false)}>{raw ? <EyeOff size={16}/> : <Eye size={16}/>}</button></>}
    <button className="mc-copy" title={error || '复制密钥'} aria-label={'复制密钥 '+keyTitle(item)} aria-disabled={status==='pending'} onClick={() => void read(true)}>
      {status==='copied' ? <Check size={15}/> : <Copy size={15}/>}<span aria-live="polite">{status==='pending'?'读取中…':status==='copied'?'已复制':status==='failed'?'重试':'复制'}</span>
    </button>
    {error && !failure && <span role="alert" className="error">{error}</span>}
  </>;
}

export function KeyActions({item,manage,open}: {item:ClientInfo;manage:ManageKey;open?:OpenKey}) {
  const expired = keyState(item)==='已过期';
  return <>{open && <>
    <button onClick={() => open(item,'configuration')}><Plug size={15}/>接入配置</button>
    <button onClick={() => open(item,'permissions')}><Database size={15}/>数据库权限</button>
    <button onClick={() => open(item,'activity')}><History size={15}/>调用记录</button>
  </>}
    <button className="edit-key" onClick={() => manage(item,'edit')}><Pencil size={15}/>编辑密钥</button>
    <button className="pause-key" disabled={expired} onClick={() => manage(item,item.paused?'resume':'pause')}>{item.paused ? <Play size={15}/> : <Pause size={15}/>}{item.paused?'恢复密钥':'暂停密钥'}</button>
    <button className="danger reset-key" disabled={expired} onClick={() => manage(item,'rotate')}><RefreshCw size={15}/>重置密钥</button>
    <button className="danger" onClick={() => manage(item,'revoke')}><Trash2 size={15}/>撤销密钥</button>
  </>;
}

function More({item,open,manage}:{item:ClientInfo;open:OpenKey;manage:ManageKey}) {
  const ref = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  return <><button ref={trigger} className="icon" aria-label={'更多操作 '+keyTitle(item)} onClick={e => {
    const node=ref.current!;
    if (node.matches(':popover-open')) {node.hidePopover();return;}
    const rect=e.currentTarget.getBoundingClientRect();
    node.showPopover();
    node.style.left=Math.max(8,rect.right-node.offsetWidth)+'px';
    node.style.top=Math.max(8,Math.min(rect.bottom,innerHeight-node.offsetHeight-8))+'px';
    node.querySelector('button')?.focus();
  }}><Ellipsis size={16}/></button>
    <div className="mc-actions" popover="auto" ref={ref} onKeyDown={e=>{
      if (e.key==='Escape') {
        e.preventDefault();
        ref.current?.hidePopover();
        trigger.current?.focus();
      }
    }} onClick={()=>ref.current?.hidePopover()}>
      <KeyActions item={item} open={open} manage={manage}/>
    </div></>;
}

export function KeyList({data,create,open,manage,failure}:{data:AgentData;create:()=>void;open:OpenKey;manage:ManageKey;failure:(message:string)=>void}) {
  const [query,setQuery]=useState('');
  const [filter,setFilter]=useState('');
  const [sort,setSort]=useState('name');
  const [reverse,setReverse]=useState(false);
  const rows=data.clients.filter(c => (!filter || (filter==='未授权' ? !data.grants.some(g => g.client===c.id) : keyState(c)===filter)) &&
    query.trim().toLowerCase().split(/\s+/).every(t => `${c.name} ${c.id} ${c.note ?? ''}`.toLowerCase().includes(t)))
    .sort((a,b) => (reverse?-1:1)*(sort==='name'?a.name.localeCompare(b.name):sort==='last'?(b.lastUsed??0)-(a.lastUsed??0):(a.expiresAt??Infinity)-(b.expiresAt??Infinity)));
  const heading=(id:string,text:string) => <button onClick={() => {setSort(id);setReverse(sort===id && !reverse);}}>{text}{sort===id && ((id==='last')!==reverse?' ↓':' ↑')}</button>;
  const add=<button className="primary issue-key" onClick={create}><Plus size={16}/>创建密钥</button>;
  return <><div className="mc-row mc-heading"><h2>密钥</h2><span className="spacer"/>{!!data.clients.length && add}</div>
    {!data.clients.length ? <div className="mc-empty">暂无密钥{add}</div> : <>
      <div className="mc-row mc-filters"><SearchInput aria-label="搜索密钥" placeholder="搜索密钥" value={query} onValueChange={setQuery}/>
        <select aria-label="密钥状态" value={filter} onChange={e=>setFilter(e.target.value)}><option value="">全部状态</option>{['有效','已暂停','已过期','未授权'].map(s=><option key={s}>{s}</option>)}</select></div>
      <table className="mc-table mc-keys"><thead><tr><th>{heading('name','名称')}</th><th>状态</th><th>授权连接</th><th>{heading('expiry','有效期')}</th><th className="mc-wide">{heading('last','最近调用')}</th><th>操作</th></tr></thead>
        <tbody>{rows.map(item=><tr key={item.id}>
          <td><button className="mc-name" title={keyTitle(item)} onClick={()=>open(item,'permissions')}><bdi>{item.name}</bdi><code>{item.id.slice(0,8)}</code></button></td>
          <td>{keyState(item)}</td><td><button onClick={()=>open(item,'permissions')}>{keyGrants(data,item).label}</button></td>
          <td title={expiryText(item)}>{item.expiresAt ? new Date(item.expiresAt*1000).toLocaleDateString():'长期'}</td>
          <td className="mc-wide">{item.lastUsed ? new Date(item.lastUsed*1000).toLocaleString():'—'}</td>
          <td><Secret key={item.generation} item={item} failure={failure}/><More item={item} open={open} manage={manage}/></td>
        </tr>)}</tbody></table>
      {!rows.length && <div className="mc-empty">没有匹配的密钥<button onClick={()=>{setQuery('');setFilter('');}}>清除筛选</button></div>}
    </>}
  </>;
}

export function Configuration({item,data,http,update,settings,reload,authorize}:{item:ClientInfo;data:AgentData;http?:HttpStatus;update:(s:HttpStatus|undefined)=>void;settings:()=>void;reload:()=>Promise<void>;authorize:()=>void}) {
  const [stdio,setStdio]=useState(false);
  const [command,setCommand]=useState('');
  const [pathError,setPathError]=useState('');
  const [checked,setChecked]=useState('未检测');
  const [busy,setBusy]=useState(false);
  const {active,saved}=keyGrants(data,item);
  const path=()=>api.agentEndpoint().then(v=>{setCommand(v);setPathError('');},e=>setPathError(String(e)));
  useEffect(()=>{void path();},[]);
  async function diagnose() {
    setBusy(true);setChecked('检测中…');
    try {
      await Promise.all([reload(),stdio?path():api.httpStatus(true).then(update,()=>update(undefined)),
        api.checkAgentKey(item).then(()=>setChecked('通过'),e=>setChecked(String(e)))]);
    } finally {setBusy(false);}
  }
  return <div className="mc-config">
    <div className="mc-row"><span>接入方式</span><div className="access-choices">{['Streamable HTTP','stdio'].map((label,i)=><button key={label} disabled={busy} aria-pressed={stdio===!!i} onClick={()=>setStdio(!!i)}>{label}</button>)}</div></div>
    {stdio ? <><div className="mc-row"><span>启动命令</span>{command ? <CopyField value={command} label="stdio 命令"/> : pathError || '读取中…'}</div>
      <div className="mc-row"><span>环境变量</span><CopyField label="环境变量" value="DBSPOKE_AGENT_TOKEN"/></div></> : <>
      <div className="mc-row"><span>接入地址</span>{http?.running && http.endpoint ? <CopyField key={http.endpoint} value={http.endpoint} label="接入接口"/> : <button className="bordered" onClick={settings}>HTTP 服务设置</button>}</div>
      <div className="mc-row"><span>认证方式</span>Bearer</div></>}
    <div className="mc-row mc-secret"><span>密钥</span><Secret key={String(stdio)} item={item} reveal/></div>
    <details><summary>配置示例</summary><pre>{JSON.stringify({mcpServers:{dbspoke:stdio ? {command:command || '<程序路径>',args:[],env:{DBSPOKE_AGENT_TOKEN:'<密钥>'}} : {type:'http',url:http?.endpoint || '<接入地址>',headers:{Authorization:'Bearer <密钥>'}}}},null,2)}</pre></details>
    <div className="mc-row mc-heading"><h3>接入诊断</h3><button className="bordered" disabled={busy} onClick={()=>void diagnose()}><RefreshCw size={14}/>重新检测</button></div>
    <div className="mc-row"><span>{stdio?'stdio 命令':'本机 HTTP'}</span>{stdio ? command?'已就绪':pathError || '读取中…' : http?.error || (!http?'状态未知':http.checked?'接口检测通过':http.running?'运行中':'已关闭')}</div>
    <div className="mc-row" role="status"><span>本机密钥认证</span>{keyState(item)!=='有效'?keyState(item):data.policy.settings.paused?'全局已暂停':checked}</div>
    <div className="mc-row"><span>数据库授权</span>{active} 个可用 / {saved.length} 个已保存{!saved.length && <button className="bordered" onClick={authorize}>添加授权</button>}</div>
    <div className="mc-row"><span>最近成功调用</span>{item.lastSuccess ? new Date(item.lastSuccess*1000).toLocaleString():'暂无成功记录'}</div>
  </div>;
}
