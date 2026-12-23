import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { useVirtualizer } from '@tanstack/react-virtual';
import { SearchInput } from './SearchInput';
import { isImeKey } from './ime';
import { ChevronDown, ChevronRight, Search, Table2, ShieldAlert } from 'lucide-react';
import { type SchemaObject, type AgentObjectGrant, type ObjectColumn } from './api';
import { objectKey, risk, structureOnlyField, type Columns, type DirectoryItem } from './agentScope';

const types: Record<SchemaObject['kind'], string> = {
  table: '表',
  view: '视图',
  index: '索引',
  key: '键',
  node: '节点',
  collection: '集合',
  topic: '主题',
  subscription: '订阅',
};

function List<T>({
  rows,
  rowKey,
  render,
  label,
  className,
  reset,
}: {
  rows: T[];
  rowKey: (row: T) => string;
  render: (row: T, index: number) => ReactNode;
  label: string;
  className: string;
  reset: string;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const pendingFocus = useRef<{ index: number; key: string; selector: string } | null>(null);
  const getItemKey = useCallback((i: number) => rowKey(rows[i]), [rowKey, rows]);
  const virtual = useVirtualizer({
    count: rows.length,
    getScrollElement: () => ref.current,
    estimateSize: () => 36,
    overscan: 6,
    getItemKey,
    enabled: rows.length > 60,
  });
  useEffect(() => {
    pendingFocus.current = null;
    if (ref.current) ref.current.scrollTop = 0;
  }, [reset]);
  function focusRow() {
    const pending = pendingFocus.current;
    if (!pending) return;
    if (!rows[pending.index] || rowKey(rows[pending.index]) !== pending.key) {
      pendingFocus.current = null;
      return;
    }
    const el = ref.current?.querySelector<HTMLElement>(`[data-row="${pending.index}"] ${pending.selector}`);
    if (el) {
      pendingFocus.current = null;
      el.focus();
    }
  }
  // 虚拟滚动可能跨多帧。仅在目标进入 DOM 后恢复同类控件的焦点。
  useLayoutEffect(focusRow);
  return (
    <div
      className={className}
      role="group"
      ref={ref}
      aria-label={label}
      onKeyDown={(e) => {
        if (isImeKey(e.nativeEvent) || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
        if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) return;
        const root = ref.current,
          element = (e.target as HTMLElement).closest<HTMLElement>('[data-row]');
        if (!root || !element) return;
        e.preventDefault();
        const target =
          e.key === 'Home'
            ? 0
            : e.key === 'End'
              ? rows.length - 1
              : Math.min(rows.length - 1, Math.max(0, Number(element.dataset.row) + (e.key === 'ArrowDown' ? 1 : -1)));
        pendingFocus.current = {
          index: target,
          key: rowKey(rows[target]),
          selector: e.target instanceof HTMLButtonElement ? 'button' : 'input',
        };
        if (rows.length > 60) virtual.scrollToIndex(target, { align: 'auto' });
        focusRow();
      }}
    >
      {rows.length <= 60 ? (
        rows.map(render)
      ) : (
        <div className="access-window" style={{ height: virtual.getTotalSize() }}>
          {virtual.getVirtualItems().map((item) => (
            <div key={item.key} style={{ position: 'absolute', insetInline: 0, top: item.start, height: item.size }}>
              {render(rows[item.index], item.index)}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

function CheckGroup({
  label,
  items,
  marked,
  select,
}: {
  label: string;
  items: DirectoryItem[];
  marked: Set<string>;
  select: (items: DirectoryItem[], mode: 'all' | 'none' | 'invert') => void;
}) {
  const count = marked.size ? items.reduce((n, item) => n + Number(marked.has(item.key)), 0) : 0;
  return (
    <input
      type="checkbox"
      aria-label={label}
      ref={(node) => {
        if (node) node.indeterminate = count > 0 && count < items.length;
      }}
      checked={!!items.length && count === items.length}
      disabled={!items.length}
      onChange={(e) => select(items, e.target.checked ? 'all' : 'none')}
    />
  );
}

type TreeRow =
  | { key: string; label: string; children: DirectoryItem[]; object?: undefined }
  | (DirectoryItem & { children?: undefined });
const treeKey = (row: TreeRow) => row.key;
const fieldKey = (column: ObjectColumn) => column.name;

export function AccessTree({
  items,
  scope,
  original,
  changed,
  current,
  catalog,
  marked,
  setMarked,
  open,
  onSearchAll,
  loading,
}: {
  items: DirectoryItem[];
  scope: AgentObjectGrant[];
  original: AgentObjectGrant[];
  changed: ReadonlySet<string>;
  current: string;
  catalog: Columns;
  marked: Set<string>;
  setMarked: (next: Set<string>) => void;
  open: (key: string) => void;
  onSearchAll: (items: SchemaObject[]) => void;
  loading: boolean;
}) {
  const [text, setText] = useState('');
  const [only, setOnly] = useState(false);
  const [closed, setClosed] = useState(new Set<string>());
  const treeId = useId();
  const search = useRef<HTMLInputElement>(null);
  const saved = useMemo(() => new Set(original.map(objectKey)), [original]);
  const draft = useMemo(() => new Map(scope.map((o) => [objectKey(o), o])), [scope]);
  const term = text.trim().toLocaleLowerCase();
  const candidates = useMemo(
    () => (only ? items.filter((item) => saved.has(item.key)) : items),
    [items, only, saved]
  );
  const missing = useMemo(
    () => candidates.filter((item) => !catalog.has(item.key)).map((item) => item.object),
    [candidates, catalog]
  );
  const matches = useMemo(
    () =>
      !term
        ? candidates
        : candidates.filter(
            (item) =>
              item.label.toLocaleLowerCase().includes(term) ||
              catalog.get(item.key)?.some((c) => c.name.toLocaleLowerCase().includes(term))
          ),
    [candidates, catalog, term]
  );
  const rows = useMemo(() => {
    const groups = new Map<string, { title: string; items: DirectoryItem[] }>();
    for (const item of matches) {
      const o = item.object;
      const key = JSON.stringify([o.schema, o.kind]);
      if (!groups.has(key))
        groups.set(key, { title: [o.schema, types[o.kind] ?? o.kind].filter(Boolean).join(' / '), items: [] });
      groups.get(key)!.items.push(item);
    }
    const items: TreeRow[] = [];
    for (const [key, { title, items: children }] of groups) {
      items.push({ key: 'group' + key, label: title, children });
      if (!closed.has('group' + key))
        for (const child of children) items.push(child);
    }
    return items;
  }, [matches, closed]);
  const hiddenMarked = marked.size ? marked.size - matches.filter((item) => marked.has(item.key)).length : 0;
  function select(items: DirectoryItem[], mode: 'all' | 'none' | 'invert') {
    const next = new Set(marked);
    for (const { key } of items) {
      if (mode === 'none' || (mode === 'invert' && next.has(key))) next.delete(key);
      else next.add(key);
    }
    setMarked(next);
  }
  return (
    <section className="access-objects" aria-label="数据库对象">
      <div className="access-search">
        <Search size={15} />
        <SearchInput
          ref={search}
          aria-label="搜索对象和已加载字段"
          placeholder="搜索对象、已加载字段"
          value={text}
          onValueChange={setText}
        />
      </div>
      <div className="mcp-split tree-actions">
        <label className="check">
          <CheckGroup label="勾选全部匹配对象" items={matches} marked={marked} select={select} />
          匹配 {matches.length}
        </label>
        <button type="button" disabled={!matches.length} onClick={() => select(matches, 'invert')}>
          反选
        </button>
        <label className="check">
          <input type="checkbox" checked={only} onChange={(e) => setOnly(e.target.checked)} />
          仅已保存
        </label>
      </div>
      {term && !!missing.length && (
        <button type="button" className="load-fields" disabled={loading} onClick={() => onSearchAll(missing)}>
          继续检索 {missing.length} 个对象的字段
        </button>
      )}
      {!rows.length && (
        <p className="access-empty">
          {loading
            ? '正在读取目录…'
            : term
              ? '没有匹配项'
              : only
                ? '暂无授权对象'
                : '暂无可用对象'}
        </p>
      )}
      <List
        rows={rows}
        rowKey={treeKey}
        className="access-tree"
        label="对象"
        reset={JSON.stringify([term, only])}
        render={(row, i) => {
          if (row.children) {
            const expanded = !closed.has(row.key);
            return (
              <div className="tree-group" key={row.key} data-row={i}>
                <CheckGroup label={'勾选分组 ' + row.label} items={row.children} marked={marked} select={select} />
                <button
                  type="button"
                  aria-expanded={expanded}
                  onClick={() => {
                    const next = new Set(closed);
                    if (expanded) next.add(row.key);
                    else next.delete(row.key);
                    setClosed(next);
                  }}
                >
                  {expanded ? <ChevronDown size={15} /> : <ChevronRight size={15} />}
                  <span title={row.label}>{row.label}</span>
                  <small>已保存 {row.children.filter((item) => saved.has(item.key)).length} / {row.children.length}</small>
                </button>
              </div>
            );
          }
          const item = draft.get(row.key);
          const status = item
            ? `${changed.has(row.key) ? '草稿' : '已保存'} · ${item.query ? '只读' : '结构'} · ${item.fields.length} 个字段`
            : saved.has(row.key) ? '待移除' : '';
          const statusId = `${treeId}-${i}`;
          return (
            <div className="tree-object" key={row.key} data-row={i} data-current={current === row.key}>
              <input
                type="checkbox"
                aria-label={'勾选 ' + row.label}
                aria-describedby={treeId}
                checked={marked.has(row.key)}
                onChange={(e) => select([row], e.target.checked ? 'all' : 'none')}
              />
              <button
                type="button"
                title={status ? row.label + ' · ' + status : row.label}
                aria-label={'查看 ' + row.label}
                aria-describedby={status ? statusId : undefined}
                aria-current={current === row.key || undefined}
                onClick={() => open(row.key)}
              >
                <Table2 size={14} />
                <span>{row.object.name}</span>
                {status && <small id={statusId}>{status}</small>}
              </button>
            </div>
          );
        }}
      />
      <div className="mcp-split tree-summary">
        <span id={treeId}>
          {marked.size ? `批量选择 · ${marked.size} 个对象` : '未选择对象'}
          {hiddenMarked > 0 && ` · 筛选外 ${hiddenMarked}`}
        </span>
        {!!marked.size && (
          <button type="button" onClick={() => {
            setMarked(new Set());
            search.current?.focus();
          }}>
            取消勾选
          </button>
        )}
      </div>
    </section>
  );
}

export function FieldList({
  columns,
  fields,
  query,
  meili,
  update,
  search,
  terms,
}: {
  columns: ObjectColumn[];
  fields: string[];
  query: boolean;
  meili: boolean;
  update: (fields: string[], read: boolean) => void;
  search: string;
  terms: string[];
}) {
  const selected = new Set(fields);
  const listId = useId();
  return (
    <List
      rows={columns}
      rowKey={fieldKey}
      label="可访问字段"
      className="agent-columns"
      reset={search}
      render={(column, i) => {
        const { name, declaredType, comment } = column;
        const sensitive = risk(name, comment, terms),
          restricted = meili && structureOnlyField(name);
        const description = [declaredType, comment, restricted && '仅结构', sensitive].filter(Boolean).join(' · ');
        const descriptionId = `${listId}-${i}`;
        return (
          <label
            className="check access-field"
            key={name}
            data-row={i}
            title={[name, declaredType, comment].filter(Boolean).join(' · ')}
          >
            <input
              type="checkbox"
              aria-label={name}
              aria-describedby={description ? descriptionId : undefined}
              checked={selected.has(name)}
              disabled={query && restricted}
              onChange={(e) =>
                update(e.target.checked ? [...fields, name] : fields.filter((f) => f !== name), query && !restricted)
              }
            />
            <span>
              {name}
              {restricted && '（仅结构）'}
            </span>
            <code>{declaredType}</code>
            {comment && <span className="muted">{comment}</span>}
            {sensitive && (
              <small className="field-risk">
                <ShieldAlert size={13} />
                {sensitive}
              </small>
            )}
            {description && <span hidden id={descriptionId}>{description}</span>}
          </label>
        );
      }}
    />
  );
}
