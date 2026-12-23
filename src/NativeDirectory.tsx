import { useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { SearchInput } from './SearchInput';
import { isImeKey } from './ime';
import { ChevronRight, Search, X } from 'lucide-react';

export function NativeDirectory({ host, title, names, selected, select, children }: {
  host?: HTMLElement | null; title: string; names?: string[]; selected?: number; select: (index: number) => void;
  children?: React.ReactNode;
}) {
  const [filter, setFilter] = useState('');
  const filterInput = useRef<HTMLInputElement>(null);
  function clearFilter() {
    setFilter('');
    filterInput.current?.focus();
  }
  if (!host || !names) return null;
  const items = names.map((name, index) => ({name, index})).filter(({name}) => name.toLowerCase().includes(filter.toLowerCase()));
  return createPortal(<section className="object-list native-list" aria-label={title + '目录'}>
    <div className="section-line"><h2>{title}</h2><span className="directory-count" role="status">{filter ? `${items.length} / ${names.length}` : names.length}</span></div>
    <div className="directory-filter filter-box">
      <Search size={14} aria-hidden="true"/>
      <SearchInput ref={filterInput} className="object-search" aria-label={'搜索本页' + title} placeholder={'搜索本页' + title} value={filter} onValueChange={setFilter} onKeyDown={event => {
        if (event.key !== 'ArrowDown' || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
        const first = event.currentTarget.closest('.native-list')?.querySelector<HTMLButtonElement>('.directory-items button');
        if (first) { event.preventDefault(); first.focus(); }
      }}/>
      {!!filter && <button type="button" className="icon" aria-label={'清除' + title + '筛选'} title="清除筛选" onClick={clearFilter}><X size={14} aria-hidden="true"/></button>}
    </div>
    <div className="directory-items" onKeyDown={e => {
      if (isImeKey(e.nativeEvent) || e.altKey || e.ctrlKey || e.metaKey) return;
      const buttons = [...e.currentTarget.querySelectorAll('button')];
      const i = buttons.indexOf(e.target as HTMLButtonElement);
      if (i < 0) return;
      const next = {ArrowDown: i+1, ArrowUp: i-1, Home: 0, End: buttons.length-1}[e.key];
      if (next !== undefined) { e.preventDefault(); if (next < 0) filterInput.current?.focus(); else buttons[next]?.focus(); }
    }}>
      {items.map(({name,index}) => <div key={index}><button title={name} aria-pressed={selected === index} onClick={() => select(index)}><ChevronRight size={13} aria-hidden="true"/><span>{name}</span></button>{selected === index && children}</div>)}
      {!items.length && !!filter && <div className="directory-empty"><p role="status">没有匹配的{title}</p><button type="button" className="bordered" onClick={clearFilter}>清除筛选</button></div>}
    </div>
  </section>, host);
}
