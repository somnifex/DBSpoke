import { useId, useRef, useState } from 'react';
import { Ellipsis, Pencil, ShieldCheck } from 'lucide-react';
import { api, type AgentGroup } from './api';
import { Modal } from './McpKeys';
import { isImeKey } from './ime';
import { confirmAction } from './confirmAction';

export function SidebarMenu({label,editLabel,disabled,editingBlocked,edit,permissions}:{
  label:string;editLabel:string;disabled:boolean;editingBlocked?:boolean;edit:()=>void;permissions:()=>void;
}) {
  const menu=useRef<HTMLDivElement>(null);
  const menuId=useId();
  const [expanded,setExpanded]=useState(false);
  const trigger=useRef<HTMLButtonElement>(null);
  function open() {
    const node=menu.current!;
    const origin=trigger.current!.getBoundingClientRect();
    node.showPopover();
    node.style.left=Math.min(origin.left,window.innerWidth-node.offsetWidth-8)+'px';
    node.style.top=Math.min(origin.bottom,window.innerHeight-node.offsetHeight-8)+'px';
    node.querySelector<HTMLButtonElement>('button:enabled')?.focus();
  }
  function choose(action:()=>void) {
    menu.current?.hidePopover();
    trigger.current?.focus();
    action();
  }
  return <>
    <button className="icon" ref={trigger} aria-controls={menuId} aria-expanded={expanded} title={label+' · 更多操作'} aria-label={label+' · 更多操作'}
      disabled={disabled} onClick={open} onKeyDown={e=>{if(e.key==='ArrowDown' && !isImeKey(e.nativeEvent)){e.preventDefault();open();}}}><Ellipsis size={16}/></button>
    <div className="sidebar-menu" ref={menu} id={menuId} popover="auto" role="group" aria-label={label}
      onToggle={event=>setExpanded(event.currentTarget.matches(':popover-open'))}
      onKeyDown={e=>{
        if (isImeKey(e.nativeEvent)) return;
        if (e.key==='Escape') {e.preventDefault();choose(()=>{});return;}
        if (!['ArrowUp','ArrowDown','Home','End'].includes(e.key)) return;
        e.preventDefault();
        const items=[...e.currentTarget.querySelectorAll<HTMLButtonElement>('button:enabled')];
        const i=items.indexOf(e.target as HTMLButtonElement);
        const next=e.key==='Home'?0:e.key==='End'?items.length-1:(i+(e.key==='ArrowDown'?1:-1)+items.length)%items.length;
        items[next]?.focus();
      }}>
      <button disabled={editingBlocked} title={editingBlocked?'请先关闭此连接的表格':undefined} onClick={()=>choose(edit)}><Pencil size={14}/>{editLabel}</button>
      <button onClick={()=>choose(permissions)}><ShieldCheck size={14}/>MCP 权限</button>
    </div>
  </>;
}

export function GroupDialog({group,close,saved}:{group?:AgentGroup;close:()=>void;saved:()=>void}) {
  const [name,setName]=useState(group?.name ?? '');
  const [error,setError]=useState('');
  const [busy,setBusy]=useState(false);
  const title=group?'编辑分组':'新建分组';
  async function change(remove=false) {
    if (busy) return;
    setBusy(true);setError('');
    try {
      if (!group) await api.createAgentGroup(name.trim());
      else if (!remove) await api.renameAgentGroup(group.id,name.trim(),group.revision);
      else {
        if (!await confirmAction('删除分组','「'+group.name+'」中的 '+group.connections+' 个连接将移到未分组，失去本组限制后可能获得更多 MCP 权限。连接和数据会保留。','删除分组')) return;
        await api.deleteAgentGroup(group.id,group.revision);
      }
      saved();
    } catch(e) {setError(String(e));} finally {setBusy(false);}
  }
  return <Modal title={title} busy={busy} close={close}>
    <form onSubmit={e=>{e.preventDefault();if(name.trim() && name.trim()!==group?.name) void change();}}
      onKeyDown={e=>{if(e.key==='Enter' && isImeKey(e.nativeEvent)) e.preventDefault();}}>
      <div className="dialog-fields"><label>分组名称<input autoFocus required maxLength={100} disabled={busy} value={name} onChange={e=>setName(e.target.value)}/></label>
        {error && <p className="error" role="alert">{error}</p>}</div>
      <footer className="dialog-footer">{group && <button type="button" className="danger" disabled={busy} onClick={()=>void change(true)}>删除分组</button>}
        <span className="spacer"/><button type="button" disabled={busy} onClick={close}>取消</button>
        <button className="primary" disabled={busy || !name.trim() || name.trim()===group?.name}>保存</button></footer>
    </form>
  </Modal>;
}
