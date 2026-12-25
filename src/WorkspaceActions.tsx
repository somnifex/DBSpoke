import { useLayoutEffect, useRef, useState } from 'react';
import { Bot, ChevronRight, Database, DatabaseZap, FileCode, FolderOpen, Plus, Search, Star, X } from 'lucide-react';
import { desktop, profileAdapter, type Adapter, type ConnectionLabel, type Profile } from './api';
import { SearchInput } from './SearchInput';

export const modifierKey = /Macintosh/.test(navigator.userAgent) ? '⌘' : 'Ctrl';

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
  const [scope,setScope] = useState('');
  const groups = [...new Set(actions.map(action => action.group))];
  const current = groups.includes(scope) ? scope : '';
  function filter(group: string, clear = false) {
    setScope(group);
    if (clear) setText('');
    setIndex(0);
    dialog.current?.querySelector('input')?.focus();
  }
  const terms = text.trim().toLowerCase().split(/\s+/);
  const matches = actions.filter(a => {
    if (current && a.group !== current) return false;
    const label = [a.name,a.group,a.hint].join(' ').toLowerCase();
    return terms.every(term => label.includes(term));
  });
  const singleGroup = groups.length < 2 || !!current;
  const active = Math.min(index, matches.length - 1);
  useLayoutEffect(() => {
    dialog.current?.querySelector('[aria-selected=true]')?.scrollIntoView({block:'nearest'});
  }, [active, text, current, dialog]);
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
    {groups.length > 1 && <div role="group" aria-label="查找范围" className="quick-scopes">
      {['', ...groups].map(group => <button key={group} aria-pressed={current === group} onClick={() => filter(group)}>{group || '全部'}</button>)}
    </div>}
    <div id="quick-options" role="listbox" aria-label="查找结果">
      {matches.map((a,i) => <button role="option" tabIndex={-1} key={i} id={'option-'+i} aria-selected={active===i} onClick={() => choose(a)}>
        {!singleGroup && <small>{a.group}</small>}<span title={a.name}>{a.name}</span>{a.hint && <small title={a.hint}>{a.hint}</small>}
      </button>)}
    </div>
    <footer className="dialog-footer muted">
      <span role="status">{matches.length ? matches.length + ' 项' : '无匹配项'}</span>
      {matches.length ? <span className="key-hints" aria-hidden="true"><kbd>↑</kbd><kbd>↓</kbd>选择<kbd>Enter</kbd>打开<kbd>Esc</kbd>关闭</span>
        : (text || current) && <button onClick={() => filter('', true)}>查看全部</button>}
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

export function Welcome({logo, adapters, profiles, recent, labels, selected, choose, showConnections, create, sample, query, openFile, agent, ready, busy}: {
  logo:string; adapters:Adapter[]; profiles:Profile[]; recent:string[]; labels:Record<string,ConnectionLabel>; selected?:Profile;
  choose:(p:Profile)=>void; showConnections:()=>void; create:()=>void; sample:()=>void; query:()=>void; openFile:()=>void; agent:()=>void; ready:boolean; busy:boolean;
}) {
  const favorites = profiles.filter(p=>labels[p.id]?.favorite);
  const recentProfiles = recent.flatMap(id => profiles.filter(p=>p.id===id && !labels[p.id]?.favorite));
  const groups = favorites.length || recentProfiles.length ? [{title:'收藏', items:favorites}, {title:'最近打开',items:recentProfiles}]
    : [{title:'已保存的连接',items:profiles.slice(0,5)}];
  const adapterNames = new Map(adapters.map(a => [a.id,a.label]));
  const describe = (p:Profile) => [labels[p.id]?.environment, adapterNames.get(profileAdapter(p)) ?? profileAdapter(p), p.readOnly && '只读'].filter(Boolean).join(' · ');
  return <section className="welcome" aria-label="首页"><div>
    <header><img src={logo} alt=""/><h1>数据库工作台</h1></header>
    {!desktop ? <p role="status">请使用 DBSpoke 桌面应用连接数据库。</p> : <>
      <div className="welcome-body">
        <div className="welcome-actions">
          {selected?.sqlRevision && <button className="primary" onClick={query} title={'新建查询 · ' + selected.name}><FileCode size={17}/>新建查询<span>{selected.name}</span></button>}
          <button className={selected?.sqlRevision ? 'bordered' : 'primary'} disabled={!ready} onClick={create}><Plus size={16}/>新建连接</button>
          {profiles.some(p=>p.sqlRevision) && <button className="bordered" disabled={busy} onClick={openFile}><FolderOpen size={16}/>打开 SQL 文件</button>}
        </div>
        {!!profiles.length && <div className="welcome-connections">
          {groups.map(({title,items}) => items.length > 0 && <section key={title}><h2>{title}<span>{items.length}</span></h2>
            {items.map(p => <button className="welcome-row" key={p.id} aria-pressed={selected?.id === p.id} title={p.name} onClick={() => choose(p)}>
              {labels[p.id]?.favorite ? <Star size={15} fill="currentColor"/> : <Database size={15}/>}<span>{p.name}</span>
              <small>{describe(p)}</small><ChevronRight size={14}/>
            </button>)}
          </section>)}
          <button className="all-connections" onClick={showConnections}><Search size={15}/>全部连接 <span>{profiles.length}</span><ChevronRight size={14}/></button>
        </div>}
      </div>
      <section className="welcome-learn">
        <button disabled={!ready || busy} onClick={sample}><DatabaseZap size={16}/>创建示例数据库</button>
        <button disabled={!ready} onClick={agent}><Bot size={16}/>MCP 设置</button>
      </section>
    </>}
  </div></section>;
}
