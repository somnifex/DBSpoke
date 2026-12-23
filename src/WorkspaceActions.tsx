import { useLayoutEffect, useRef, useState } from 'react';
import { Bot, ChevronRight, Database, DatabaseZap, FileCode, FolderOpen, Plus, Search, Star, X } from 'lucide-react';
import { desktop, profileAdapter, type ConnectionLabel, type Profile } from './api';
import { SearchInput } from './SearchInput';

export interface QuickAction { name: string; group: string; run: () => void; hint?: string }

function useModal() {
  const ref = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const dialog = ref.current!;
    dialog.showModal();
    return () => dialog.close();
  }, []);
  return ref;
}

export function QuickFind({ actions, close, title }: {actions:QuickAction[]; close:()=>void; title:string}) {
  const dialog = useModal();
  const [text,setText] = useState('');
  const [index,setIndex] = useState(0);
  const terms = text.trim().toLowerCase().split(/\s+/);
  const matches = actions.filter(a => {
    const label = [a.name,a.group,a.hint].join(' ').toLowerCase();
    return terms.every(term => label.includes(term));
  });
  const singleGroup = actions.every(action => action.group === actions[0].group);
  const active = Math.min(index, matches.length - 1);
  useLayoutEffect(() => {
    dialog.current?.querySelector('[aria-selected=true]')?.scrollIntoView({block:'nearest'});
  }, [active, text, dialog]);
  function choose(item: QuickAction) {
    dialog.current?.close(); close(); item.run();
  }
  return <dialog className="quick-find" ref={dialog} onCancel={close} aria-label={title}>
    <header className="dialog-header"><Search size={17}/>
      <SearchInput role="combobox" aria-autocomplete="list" aria-label={title} placeholder={title} value={text} aria-expanded="true" aria-controls="quick-options"
        aria-activedescendant={active < 0 ? undefined : 'option-'+active} onValueChange={value => {setText(value); setIndex(0);}}
        onKeyDown={e => {
          if (!matches.length) return;
          if (e.key === 'Enter') choose(matches[active]);
          else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') setIndex((active + (e.key === 'ArrowDown' ? 1 : -1) + matches.length) % matches.length);
          else if (e.key === 'PageDown') setIndex(Math.min(active + 5, matches.length - 1));
          else if (e.key === 'PageUp') setIndex(Math.max(0, active - 5));
          else return;
          e.preventDefault();
        }}/>
      <button className="icon" aria-label="关闭查找" onClick={close}><X size={16}/></button>
    </header>
    <div id="quick-options" role="listbox" aria-label="查找结果">
      {matches.map((a,i) => <button role="option" tabIndex={-1} key={i} id={'option-'+i} aria-selected={active===i} onClick={() => choose(a)}>
        {!singleGroup && <small>{a.group}</small>}<span title={a.name}>{a.name}</span>{a.hint && <small title={a.hint}>{a.hint}</small>}
      </button>)}
    </div>
    <footer className="dialog-footer muted">
      <span role="status">{matches.length ? matches.length + ' 项' : '无匹配项'}</span>
      {!matches.length && text && <button onClick={() => {
        setText(''); setIndex(0); dialog.current?.querySelector('input')?.focus();
      }}>查看全部</button>}
    </footer>
  </dialog>;
}

export function RenameTab({title,save,close}:{title:string;save:(title:string)=>void;close:()=>void}) {
  const dialog = useModal();
  const [text,setText] = useState(title);
  useLayoutEffect(() => {dialog.current?.querySelector('input')?.select();},[dialog]);
  return <dialog className="rename-tab" ref={dialog} onCancel={close} aria-label="重命名查询标签">
    <form onSubmit={e => {e.preventDefault(); if (text.trim()) {save(text.trim()); close();}}}>
      <div className="dialog-fields"><label>查询标签名称<input required maxLength={80} value={text} onChange={e=>setText(e.target.value)}/></label></div>
      <footer className="dialog-footer"><span className="spacer"/><button type="button" onClick={close}>取消</button><button className="primary" disabled={!text.trim()}>确定</button></footer>
    </form>
  </dialog>;
}

export function Welcome({logo, profiles, recent, labels, selected, choose, showConnections, create, sample, query, openFile, agent, ready, busy}: {
  logo:string; profiles:Profile[]; recent:string[]; labels:Record<string,ConnectionLabel>; selected?:Profile;
  choose:(p:Profile)=>void; showConnections:()=>void; create:()=>void; sample:()=>void; query:()=>void; openFile:()=>void; agent:()=>void; ready:boolean; busy:boolean;
}) {
  const favorites = profiles.filter(p=>labels[p.id]?.favorite);
  const recentProfiles = recent.flatMap(id => profiles.filter(p=>p.id===id && !labels[p.id]?.favorite));
  const groups = favorites.length || recentProfiles.length ? [{title:'收藏', items:favorites}, {title:'最近打开',items:recentProfiles}]
    : [{title:'已保存的连接',items:profiles.slice(0,5)}];
  const shown = groups.reduce((total, group) => total + group.items.length, 0);
  return <section className="welcome" aria-label="首页"><div>
    <header><img src={logo} alt=""/><h1>数据库工作台</h1></header>
    {!desktop ? <p role="status">请使用 DBSpoke 桌面应用连接数据库。</p> : <>
      <div className="welcome-actions">
        {selected?.sqlRevision && <button className="primary" onClick={query}><FileCode size={16}/>新建查询</button>}
        <button className={selected?.sqlRevision ? 'bordered' : 'primary'} disabled={!ready} onClick={create}><Plus size={16}/>新建连接</button>
        {profiles.some(p=>p.sqlRevision) && <button className="bordered" disabled={busy} onClick={openFile}><FolderOpen size={16}/>打开 SQL 文件</button>}
      </div>
      {(profiles.length > 5 || shown < profiles.length) && <button className="all-connections" onClick={showConnections}><Database size={15}/>全部连接 <span>{profiles.length}</span><ChevronRight size={14}/></button>}
      {groups.map(({title,items}) => items.length > 0 && <section key={title}><h2>{title}<span>{items.length}</span></h2>
        {items.map(p => <button className="welcome-row" key={p.id} aria-pressed={selected?.id === p.id} title={p.name} onClick={() => choose(p)}>
          {labels[p.id]?.favorite ? <Star size={15} fill="currentColor"/> : <Database size={15}/>}<span>{p.name}</span>
          <small>{[labels[p.id]?.environment,profileAdapter(p),p.readOnly && '只读'].filter(Boolean).join(' · ')}</small><ChevronRight size={14}/>
        </button>)}
      </section>)}
      <section className="welcome-learn">
        <button disabled={!ready || busy} onClick={sample}><DatabaseZap size={16}/>创建示例数据库</button>
        <button disabled={!ready} onClick={agent}><Bot size={16}/>MCP 与 AI</button>
      </section>
    </>}
  </div></section>;
}
