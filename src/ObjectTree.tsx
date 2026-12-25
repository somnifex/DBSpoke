import { useEffect, useId, useRef, useState, type KeyboardEvent } from 'react';
import { SearchInput } from './SearchInput';
import { isImeKey } from './ime';
import { ChevronDown, ChevronRight, Columns3, Database, Eye, Folder, KeyRound, RefreshCw, Search, Table2 } from 'lucide-react';
import { api, usesHttpSql, usesNativeSql, usesPostgres, type Profile, type SchemaObject } from './api';
import { errorMessage } from './errorMessage';

type Node = {
  key: string;
  label: string;
  kind: 'database' | 'schema' | 'column' | SchemaObject['kind'];
  detail?: string;
  relation?: SchemaObject;
  load?: () => Promise<Node[]>;
};
type Row = { node: Node; parent?: string; level: number };
type Branch = { revision: number; children?: Node[]; error?: string };

function readError(error: unknown) {
  const message = errorMessage(error);
  const denied = /错误码 (42501|1044|1142|1143|1227)）$|SQLSTATE 42501$/.test(message)
    || /^InterSystems .*（SQLCODE -?99）$/.test(message)
    || /^HTTP SQL .*（状态 403）$/.test(message)
    || message === 'Oracle 返回 ORA-01031'
    || message === 'SQL Server 返回错误 229';
  return (denied ? '没有读取权限。' : '读取失败。') + message;
}

const staleTarget = '连接已更改，请重新加载';

function databaseNode(profile: Profile): Node {
  const revision = profile.sqlRevision!;
  const network = profile.network;
  const mysqlServer = network?.driver === 'mysql' && !network.database;
  const database = mysqlServer ? network.host : network?.database ?? (profile.fileDriver === 'duckdb' ? profile.path.split(/[/\\]/).pop() || profile.name : 'main');
  const key = JSON.stringify([database]);
  const relations = async (schema: string | null) => {
    const objects = await api.schemaObjects(profile.id, revision, schema);
    return objects.map((relation): Node => ({
      key: JSON.stringify([database, relation.schema, relation.kind, relation.name]),
      label: relation.name,
      kind: relation.kind,
      relation,
      load: async () => {
        const [columns, indexes] = await Promise.allSettled([
          api.describeSql(profile.id, revision, relation),
          relation.kind === 'table' ? api.indexes(profile.id, revision, relation) : Promise.resolve([]),
        ]);
        if (indexes.status === 'rejected' && errorMessage(indexes.reason) === staleTarget) throw indexes.reason;
        if (columns.status === 'rejected') throw columns.reason;
        const fields: Node[] = columns.value.map((column) => ({
          key: JSON.stringify([database, relation.schema, relation.name, 'column', column.name]),
          label: column.name, kind: 'column', detail: column.declaredType,
        }));
        if (indexes.status === 'rejected') {
          fields.push({
            key: JSON.stringify([database, relation.schema, relation.name, 'index-error']),
            label: '无法读取索引', kind: 'index', detail: readError(indexes.reason),
          });
        } else {
          for (const index of indexes.value) fields.push({
            key: JSON.stringify([database, relation.schema, relation.name, 'index', index.name]),
            label: index.name, kind: 'index', detail: index.primaryKey ? '主键' : index.unique ? '唯一索引' : '索引',
          });
        }
        return fields;
      },
    }));
  };
  return {
    key, label: database, kind: 'database',
    load: mysqlServer || usesPostgres(network?.driver) || usesHttpSql(network?.driver) || usesNativeSql(network?.driver) || profile.fileDriver === 'duckdb' ? async () => (await api.schemas(profile.id, revision)).map((schema): Node => ({
      key: JSON.stringify([database, schema]), label: schema, kind: mysqlServer ? 'database' : 'schema', load: () => relations(schema),
    })) : () => relations(network ? database : null),
  };
}

const icons = { database: Database, schema: Folder, table: Table2, view: Eye, column: Columns3, index: KeyRound, key: KeyRound, node: Folder, collection: Folder, topic: Folder, subscription: Folder };

export function ObjectTree({ profile, revision, active, canOpen, refresh, reload, open }: {
  profile: Profile;
  revision: number;
  active: boolean;
  canOpen: boolean;
  refresh: () => void;
  reload: () => Promise<boolean>;
  open: (relation: SchemaObject, trigger: HTMLElement) => void;
}) {
  const [stale, setStale] = useState(false);
  const [expanded, setExpanded] = useState(new Set<string>());
  const [branches, setBranches] = useState(new Map<string, Branch>());
  const [search, setSearch] = useState('');
  const [current, setCurrent] = useState<string>();
  const [selected, setSelected] = useState<string>();
  const searchInput = useRef<HTMLInputElement>(null);
  const tree = useRef<HTMLDivElement>(null);
  const requests = useRef(new Map<string, number>());
  const id = useId();
  const query = search.trim().toLowerCase();
  const terms = query.split(/\s+/);
  const root = databaseNode(profile);
  const rows: Row[] = [];
  const pending: Node[] = [];
  const status = new Map<string, { message: string; error?: boolean }>();
  const currentBranch = (key: string) => {
    const branch = branches.get(key);
    return branch?.revision === revision ? branch : undefined;
  };

  function visit(node: Node, level: number, parent?: string, path = '') {
    const start = rows.length;
    const fullPath = path ? path + '.' + node.label : node.label;
    rows.push({ node, parent, level });
    const branch = currentBranch(node.key);
    const isExpanded = expanded.has(node.key);
    if (isExpanded || (query && branch?.children)) {
      if (branch?.children) {
        for (const child of branch.children) visit(child, level + 1, node.key, fullPath);
      }
      if (isExpanded && node.load) {
        if (!branch) {
          pending.push(node);
          status.set(node.key, { message: '正在读取…' });
        } else if (branch.error) {
          status.set(node.key, { message: branch.error, error: true });
        } else if (branch.children?.some(child => child.key.endsWith('"index-error"]'))) {
          status.set(node.key, { message: '部分索引未读取，列信息仍可查看。', error: true });
        } else if (!query && branch.children?.length === 0) {
          status.set(node.key, { message: '没有可见对象' });
        }
      }
    }
    if (query && rows.length === start + 1 && !status.has(node.key)) {
      const caption = fullPath.toLowerCase();
      if (!terms.every(term => caption.includes(term))) rows.pop();
    }
  }
  if (active && !stale) visit(root, 1);

  useEffect(() => {
    if (!active) return;
    for (const node of pending) {
      if (!node.load || requests.current.get(node.key) === revision) continue;
      requests.current.set(node.key, revision);
      const save = (result: Branch) => {
        if (requests.current.get(node.key) !== revision) return;
        setBranches((previous) => new Map(previous).set(node.key, result));
      };
      void node.load().then(
        (children) => save({ revision, children }),
        (error) => {
          if (requests.current.get(node.key) !== revision) return;
          if (errorMessage(error) === staleTarget) {
            requests.current.clear();
            setBranches(new Map());
            setStale(true);
          } else save({ revision, error: readError(error) });
        },
      );
    }
  });

  const found = rows.findIndex(({ node }) => node.key === current);
  const position = found === -1 ? 0 : found;
  const focus = (index: number) => {
    const row = rows[index];
    if (!row) return;
    setCurrent(row.node.key);
    document.getElementById(id + index)?.scrollIntoView({ block: 'nearest' });
  };
  const expand = (node: Node, value: boolean) => {
    setExpanded((previous) => {
      const next = new Set(previous);
      if (value) next.add(node.key);
      else next.delete(node.key);
      return next;
    });
  };
  function activate(node: Node) {
    if (node.relation) {
      if (!canOpen || !tree.current) return;
      setSelected(node.key);
      open(node.relation, tree.current);
    } else if (node.load && !query) {
      expand(node, !expanded.has(node.key));
    }
  }

  function retry(node: Node) {
    setCurrent(node.key);
    requests.current.delete(node.key);
    setBranches((previous) => {
      const next = new Map(previous);
      next.delete(node.key);
      return next;
    });
    tree.current?.focus({ preventScroll: true });
  }

  function navigate(event: KeyboardEvent<HTMLDivElement>) {
    if (event.target !== event.currentTarget) return;
    const row = rows[position];
    if (!row || isImeKey(event.nativeEvent) || event.altKey || event.ctrlKey || event.metaKey) return;
    const { node, parent } = row;
    switch (event.key) {
      case 'ArrowDown': focus(position + 1); break;
      case 'ArrowUp': if (position) focus(position - 1); else searchInput.current?.focus(); break;
      case 'Home': focus(0); break;
      case 'End': focus(rows.length - 1); break;
      case 'ArrowRight':
        if (node.load && !query && !expanded.has(node.key)) expand(node, true);
        else if (rows[position + 1]?.parent === node.key) focus(position + 1);
        break;
      case 'ArrowLeft':
        if (node.load && !query && expanded.has(node.key)) expand(node, false);
        else if (parent) focus(rows.findIndex(({ node }) => node.key === parent));
        break;
      case 'Enter':
      case ' ': activate(node); break;
      default: return;
    }
    event.preventDefault();
  }

  if (!active) return null;
  if (stale) return <section className="object-list">
    <div className="section-line"><span role="status">连接已更改</span>
      <button onClick={async () => { if (await reload()) setStale(false); }}>重新加载</button>
    </div>
  </section>;

  return <section className="object-list">
    <div className="section-line"><h2>对象</h2><button className="icon" aria-label="刷新对象" title="刷新对象" onClick={() => { setSearch(''); refresh(); }}><RefreshCw size={14} /></button></div>
    <label className="filter-box"><Search size={14}/><SearchInput ref={searchInput} aria-label="筛选已加载对象" placeholder="筛选已加载对象" value={search} onValueChange={setSearch}
      onKeyDown={event => {
        if (event.key !== 'ArrowDown' || !rows.length) return;
        event.preventDefault();
        tree.current?.focus({ preventScroll: true });
        focus(position);
      }}/></label>
    {!rows.length && <div className="side-note" role="status">已加载的对象中没有匹配项<button onClick={() => {
      setSearch(''); searchInput.current?.focus();
    }}>清除筛选</button></div>}
    {!!rows.length && <div className="object-tree" role="tree" aria-label={profile.name + ' 的对象'} aria-activedescendant={id + position} tabIndex={0}
      ref={tree} onKeyDown={navigate}>
      {rows.map(({ node, level }, index) => {
        const Icon = icons[node.kind];
        const branchStatus = status.get(node.key);
        const openBranch = query ? !!branchStatus || rows[index + 1]?.parent === node.key : expanded.has(node.key);
        const Chevron = openBranch ? ChevronDown : ChevronRight;
        return <div key={node.key} role="none">
          <div id={id + index} className="object-row" role="treeitem" aria-level={level}
            aria-expanded={node.load ? openBranch : undefined} aria-selected={node.relation ? selected === node.key : undefined}
            data-current={index === position} style={{ paddingInlineStart: 6 + (level - 1) * 14 }}
            title={[node.label, node.detail].filter(Boolean).join(' · ')}
            onClick={() => { tree.current?.focus({ preventScroll: true }); setCurrent(node.key); activate(node); }}>
            <span className="object-chevron" aria-hidden="true" onClick={node.load && !query ? (event) => {
              event.stopPropagation();
              tree.current?.focus({ preventScroll: true });
              setCurrent(node.key);
              expand(node, !openBranch);
            } : undefined}>{node.load && <Chevron size={13} />}</span>
            <Icon size={14} aria-hidden="true" />
            <span className="object-label">{node.label}</span>
            {node.detail && <span className="object-detail">{node.detail}</span>}
          </div>
          {branchStatus && <div role="none" style={{ paddingInlineStart: 13 + level * 14 }}>
            <div className="object-branch-status">
              <p className={'object-status' + (branchStatus.error ? ' error' : '')} role={branchStatus.error ? 'alert' : 'status'}>{branchStatus.message}</p>
              {branchStatus.error && <button type="button" className="icon" aria-label={'重试读取' + node.label} title="重试读取此分支"
                onClick={() => retry(node)}><RefreshCw size={13} /></button>}
            </div>
          </div>}
        </div>;
      })}
    </div>}
  </section>;
}
