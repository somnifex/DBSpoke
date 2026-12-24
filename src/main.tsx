import { useEffect, useEffectEvent, useLayoutEffect, useRef, useState, type CSSProperties } from 'react';
import { createRoot } from 'react-dom/client';
import { SearchInput } from './SearchInput';
import { isImeKey } from './ime';
import { useQueryTasks } from './useQueryTasks';
import { Bot, Database, FileCode, History, PanelLeft, Play, Plus, RefreshCw, Search, Settings, Settings2, Square, Star, Table2, X } from 'lucide-react';
import type { EditorView } from '@codemirror/view';
import type { McpLocation } from './McpWorkspace';
import { Settings as SettingsPanel, SettingsFeedback, type SettingsPage } from './Settings';
import { PreferencesContext, usePreferences } from './preferences';
import { api, desktop, profileAdapter, supportsQuerySchema, usesOracle, usesPostgres, type Adapter, type Profile, type QueryOutput, type ResultSet, type SchemaObject } from './api';
import type { EditorSession } from './Editor';
import { objectPreviewSql } from './objectPreview';
import { ProfileDialog } from './ProfileDialog';
import { TableView } from './TableView';
import { Results, type ResultSession, type ExportStatus, RESULTS_MIN, RESULTS_MAX, RESULTS_STEP } from './Results';
import { ObjectTree } from './ObjectTree';
import { confirmAction } from './confirmAction';
import { PaneContext, useWindowClose, type PaneStatus } from './workspaceTabs';
import { ChevronDown, ChevronRight, Circle, ListFilter, Pin, ListX, House, FolderOpen, Save, PencilLine, AlertTriangle } from 'lucide-react';
import { QuickFind, RenameTab, Welcome, type QuickAction } from './WorkspaceActions';
import { errorMessage } from './errorMessage';
import { isProduction } from './AgentPolicy';
import { AgentWriteQueue } from './AgentWriteApproval';
import './style.css';
import './data-ui.css';
import './preferences-ui.css';

const SIDEBAR_MIN = 172;
const SIDEBAR_MAX = 420;
const systemTheme = window.matchMedia('(prefers-color-scheme: dark)');
const sidebarLimit = () => Math.max(SIDEBAR_MIN, Math.min(SIDEBAR_MAX, window.innerWidth - 506));

function profileRevision(profile: Profile) {
  return profile.sqlRevision ?? profile.searchRevision ?? profile.redisRevision;
}

function sameProfile(a: Profile, b: Profile) {
  return a.id === b.id && a.name === b.name && a.groupId === b.groupId && profileRevision(a) === profileRevision(b);
}

export interface Tab {
  id: string;
  profile: Profile & { sqlRevision: string };
  title: string;
  renamed?: boolean;
  fileName?: string;
  savedText?: string;
  saving?: boolean;
  fileStatus?: { saved: true } | { error: string };
  hasSelection?: boolean;
  maximized?: boolean;
  session: EditorSession;
  started?: number;
  text: string;
  schema?: string;
  output?: QueryOutput;
  resultSession?: ResultSession;
  exportStatus?: ExportStatus;
  preview?: Partial<Record<number, ResultSet>>;
  executing?: boolean;
  runId?: string;
  pending?: string;
  stopping?: boolean;
  cancelError?: string;
  error?: string;
  historyFailed?: boolean;
  inTransaction?: boolean;
  transactionAborted?: boolean;
  closing?: boolean;
}

function queryBusy(tab: Tab) {
  return !!(tab.pending || tab.closing || tab.exportStatus?.busy || tab.saving);
}

function modified(tab: Tab) {
  return tab.savedText === undefined ? !!tab.text.trim() : tab.savedText !== tab.text;
}

function fileTabTitle(tabs: Tab[], profile: Profile, name: string, currentId?: string) {
  const used = new Set(tabs.filter(t => t.profile.id === profile.id && t.id !== currentId).map(t => t.title));
  let title = name;
  for (let n = 2; used.has(title); n++) title = `${name} (${n})`;
  return title;
}

function influxDeletePrompt(profile: Profile, sql: string) {
  const target = profile.network;
  if (!target?.influx || profile.readOnly) return;
  const statement = sql.trimStart();
  const lineEnd = statement.indexOf('\n');
  if (lineEnd === -1) return;
  const command = statement.slice(0, lineEnd).trimEnd();
  const entireMeasurement = target.influx.version === '3';
  if (command !== (entireMeasurement ? ':delete-measurement' : ':delete-range')) return;

  // Rust reports malformed commands before sending a request.
  let scope: { measurement?: unknown; start?: unknown; stop?: unknown } | null;
  try {
    scope = JSON.parse(statement.slice(lineEnd + 1));
  } catch {
    return;
  }
  if (typeof scope?.measurement !== 'string' || !scope.measurement.trim()) return;
  const databaseLabel = target.influx.version === '2' ? 'Bucket' : '数据库';
  const source = '「' + profile.name + '」连接中' + databaseLabel + '「' + target.database + '」的度量「' + scope.measurement + '」';
  if (entireMeasurement) {
    return '删除' + source + '及其全部数据点？服务将安排永久清理。';
  }
  if (typeof scope.start !== 'string' || typeof scope.stop !== 'string' || !scope.start.trim() || !scope.stop.trim()) return;
  return '删除' + source + '在以下时间范围内的所有数据点？\n'
    + '起始时间（含） ' + scope.start.trim() + '\n结束时间（含） ' + scope.stop.trim();
}

type QueryActions = {
  patch: (id: string, change: Partial<Tab>) => void;
  run: (id: string) => void;
  resize: (size: number) => void;
};

// 编辑器状态和虚拟网格会保留回调。只绑定标签标识和当前操作，避免旧闭包保留整批查询结果。
function bindQueryActions(id: string, maximized: boolean, actions: React.RefObject<QueryActions>) {
  return {
    onEdit: (text: string) => actions.current.patch(id, { text, fileStatus: undefined }),
    onSelection: (hasSelection: boolean) => actions.current.patch(id, { hasSelection }),
    onRunCurrent: () => actions.current.run(id),
    setExportStatus: (exportStatus: ExportStatus | undefined) => actions.current.patch(id, { exportStatus }),
    resize: (size: number) => actions.current.resize(size),
    toggleMaximized: () => actions.current.patch(id, { maximized: !maximized }),
  };
}

function App() {
  const prefs = usePreferences();
  const { value, update } = prefs;
  const { theme, recent: recentConnectionIds, sidebarOpen, resultsSize, labels } = value;
  const [limit, setLimit] = useState(sidebarLimit);
  const sidebarWidth = Math.min(limit, value.sidebarWidth);
  const mcpExit = useRef<{ leave: () => void; busy: boolean; reason: string } | null>(null);
  const [mcp, setMcp] = useState(false);
  const [pendingWrites, setPendingWrites] = useState(0);
  const mcpLocation = useRef<McpLocation>({ page: 'keys' });
  const [mcpModule, setMcpModule] = useState<typeof import('./McpWorkspace')>();
  const [mcpFailure, setMcpFailure] = useState(false);
  function openMcp() {
    if (!desktop) { setSettings('agent'); return; }
    setSettings(undefined);
    setMcp(true);
    setMcpFailure(false);
    if (!mcpModule) void import('./McpWorkspace').then(setMcpModule).catch(() => setMcpFailure(true));
  }
  function leaveMcp() {
    setMcp(false);
    void refreshProfiles();
    requestAnimationFrame(() => document.querySelector<HTMLButtonElement>('.global-tools .mcp-trigger')?.focus());
  }
  const [settings, setSettings] = useState<SettingsPage>();
  const [filter, setFilter] = useState('');
  const [favoriteOnly, setFavoriteOnly] = useState(false);
  const [collapsedGroups, setCollapsedGroups] = useState<string[]>([]);
  const connectionSearch = useRef<HTMLInputElement>(null);
  const [directory, setDirectory] = useState<HTMLDivElement | null>(null);
  useEffect(() => {
    function onResize() { setLimit(sidebarLimit()); }
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, []);
  const [systemDark, setSystemDark] = useState(systemTheme.matches);
  const dark = theme === 'system' ? systemDark : theme === 'dark';
  const logo = dark ? './dbspoke-dark.svg' : './dbspoke-full.svg';
  useEffect(() => {
    const sync = () => setSystemDark(systemTheme.matches);
    systemTheme.addEventListener('change', sync);
    sync();
    return () => systemTheme.removeEventListener('change', sync);
  }, []);
  useLayoutEffect(() => {
    document.documentElement.style.setProperty('--ui-font', value.uiFontSize + 'px');
    document.documentElement.dataset.theme = dark ? 'dark' : 'light';
  }, [dark, value.uiFontSize]);
  const [profiles, setProfiles] = useState<Profile[]>([]);
  const [adapters, setAdapters] = useState<Adapter[]>([]);
  const [connection, setConnection] = useState('');
  const [quick, setQuick] = useState<'find' | 'file' | 'tabs' | 'connections'>();
  const [renaming, setRenaming] = useState('');
  const [samplePath, setSamplePath] = useState('');
  const [picking, setPicking] = useState(false);
  const queryNumber = useRef(0);
  const [reconnectState, setReconnectState] = useState<Record<string, { revision: string; pending: boolean; error?: string }>>({});
  const [visited, setVisited] = useState<string[]>([]);
  const [notice, setNotice] = useState('');
  const [dialog, setDialog] = useState<{ profile: Profile | null; refresh?: number }>();
  const [agentDialog, setAgentDialog] = useState<Profile>();
  const [agentModule,setAgentModule] = useState<typeof import('./AgentDialog')>();
  const [agentLoadError,setAgentLoadError] = useState(false);
  const AgentDialog = agentModule?.AgentDialog;
  useEffect(() => {
    if (agentDialog && !AgentDialog && !agentLoadError) void import('./AgentDialog').then(setAgentModule).catch(() => setAgentLoadError(true));
  },[agentDialog, AgentDialog, agentLoadError]);
  const [profileRefreshError, setProfileRefreshError] = useState('');
  const retryProfiles = useRef<HTMLButtonElement>(null);
  const returnToList = useRef(false);
  const profileRead = useRef(0);
  const [refreshing, setRefreshing] = useState(false);
  const [tabs, setTabs] = useState<Tab[]>([]);
  const { execute, cancel, patchTab, refreshCatalog, catalogRevisions, refreshHistory, historyRevision } = useQueryTasks(setTabs);
  // React 还会保留上一次提交的列表。关闭、重新执行或结束预览后替换旧快照。
  // 仅记标识，不持有结果。使用最新列表，避免覆盖其他标签并发收到的结果和编辑状态。
  const previousResults = useRef(new Set<string>());
  useEffect(() => {
    const results = new Set<string>();
    for (const item of tabs) {
      results.add(item.id);
      if (item.output && item.runId) results.add(item.runId);
      if (item.preview) results.add('preview-' + item.runId);
    }
    const removed = [...previousResults.current].some(key => !results.has(key));
    previousResults.current = results;
    if (removed) setTabs(current => current.slice());
  }, [tabs]);
  const [selected, setSelected] = useState('');
  const [tables, setTables] = useState<{ id: string; profile: Profile; object: SchemaObject }[]>([]);
  const tableView = tables.find(t => t.id === selected);
  const [nativeId, setNativeId] = useState('');
  const [pinned, setPinned] = useState<string[]>([]);
  const paneStates = useRef(new Map<string, PaneStatus>());
  const sidebar = useRef<HTMLElement>(null);
  const sidebarToggle = useRef<HTMLButtonElement>(null);
  const tableTrigger = useRef<HTMLElement | null>(null);
  const focusQuery = useRef('');
  const [editorModule, setEditorModule] = useState<typeof import('./Editor')>();
  const [editorError, setEditorError] = useState(false);
  const Editor = editorModule?.Editor;
  const resizeStart = useRef<{ x: number; width: number } | null>(null);
  const resultsDrag = useRef<{ y: number; size: number; height: number } | null>(null);
  const editor = useRef<EditorView | null>(null);
  const tab = tabs.find((item) => item.id === selected);
  function runSelected(id: string) {
    if (tab?.id === id) runCurrent(tab);
  }
  const queryActions = useRef({ patch: patchTab, run: runSelected, resize: resizeResults });
  useLayoutEffect(() => {
    queryActions.current = { patch: patchTab, run: runSelected, resize: resizeResults };
  });
  const handlers = bindQueryActions(selected, !!tab?.maximized, queryActions);
  const needsEditor = !!tab && !Editor && !editorError;
  useEffect(() => {
    if (needsEditor) void import('./Editor').then(setEditorModule).catch(() => setEditorError(true));
  }, [needsEditor]);
  const target = tab?.profile;
  const liveTarget = profiles.find((item) => item.id === target?.id);
  const targetAvailable = !!target && liveTarget?.sqlRevision === target.sqlRevision;
  const matchesTarget = (profile: Profile) => profiles.some(item => item.id === profile.id && item.sqlRevision === profile.sqlRevision);
  const selectedProfile = profiles.find((item) => item.id === connection);
  const selectedRevision = selectedProfile && profileRevision(selectedProfile);
  const reconnect = reconnectState[connection]?.revision === selectedRevision ? reconnectState[connection] : undefined;
  const renameTarget = tabs.find(t => t.id === renaming);
  const fileBusy = picking || tabs.some(t => t.saving);
  const targetAdapter = adapters.find(({ id }) => target && id === profileAdapter(target));
  const nativeProfile = profiles.find(item => item.id === nativeId);
  const nativeWorkbenchActive = !!nativeProfile;
  const nativeTabs = profiles.filter(item => (item.meilisearch || item.redis) && visited.includes(item.id));
  const [nativeModule, setNativeModule] = useState<typeof import('./NativeWorkbench')>();
  const [nativeLoadError, setNativeLoadError] = useState(false);
  const needsNative = nativeTabs.length > 0 && !nativeModule && !nativeLoadError;
  useEffect(() => {
    if (!needsNative) return;
    let current = true;
    void import('./NativeWorkbench').then(module => {
      if (current) setNativeModule(module);
    }).catch(() => { if (current) setNativeLoadError(true); });
    return () => { current = false; };
  }, [needsNative]);
  const activeId = nativeId || selected;
  const openTabs = [
    ...tabs.map(item => {
      const source = (matchesTarget(item.profile) ? '' : '已失效 · ') + item.profile.name;
      const title = [item.title, item.saving && '保存中', item.exportStatus?.busy && '导出中', item.inTransaction && '事务'].filter(Boolean).join(' · ');
      return { id:item.id, source, title, scope:item.schema || item.profile.network?.database, icon:FileCode, dirty:modified(item) };
    }),
    ...tables.map(item => ({
      id:item.id, source:(matchesTarget(item.profile) ? '' : '已失效 · ') + item.profile.name,
      title:item.object.name, scope:item.object.schema || item.profile.network?.database, icon:Table2, dirty:false,
    })),
    ...nativeTabs.map(item => ({
      id:item.id, source:'', title:item.name, scope:item.redis ? 'DB ' + item.redis.database : undefined, icon:Database, dirty:false,
    })),
  ].map(item => ({...item, name:item.source ? item.source + ' · ' + item.title : item.title}))
    .sort((a,b) => Number(pinned.includes(b.id)) - Number(pinned.includes(a.id)));
  useLayoutEffect(() => {
    document.querySelector('.tab.selected')?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  }, [activeId, pinned, sidebarOpen, sidebarWidth, openTabs.length]);

  function paneStatus(id: string): PaneStatus {
    const sql = tabs.find(item => item.id === id);
    if (!sql) return paneStates.current.get(id) ?? {};
    return { busy: queryBusy(sql), reason: [sql.inTransaction && '尚有事务需回滚', modified(sql) && '将丢弃未保存的查询内容', sql.output?.outcomeUnknown && '写入结果待核对'].filter(Boolean).join('，') };
  }
  useWindowClose(() => {
    const statuses = openTabs.map(item => ({...item,...paneStatus(item.id)}));
    const notices = statuses.filter(item => item.reason).map(item => `${item.name} · ${item.reason}`);
    if (prefs.error && prefs.ready) notices.push('偏好设置尚未保存');
    if (mcpExit.current?.reason) notices.push(mcpExit.current.reason);
    return {busy:!!mcpExit.current?.busy || prefs.saving || picking || statuses.some(item => item.busy), reason:notices.join('\n'), rollback:async () => {
      for (const item of tabs.filter(tab => tab.inTransaction)) {
        try { await api.closeQueryTab(item.id); }
        catch (failure) {
          patchTab(item.id,{inTransaction:false, error:String(failure)});
          activate(item.id);
          throw new Error(item.profile.name + ' · ' + String(failure));
        }
        patchTab(item.id,{inTransaction:false, transactionAborted:false});
      }
    }};
  },setNotice);
  const activeProfile = nativeProfile ?? tableView?.profile ?? (targetAvailable ? liveTarget : target) ?? selectedProfile;
  const activeEnvironment = activeProfile && (activeProfile.sqlRevision && !matchesTarget(activeProfile) ? '原目标已失效' : labels[activeProfile.id]?.environment);
  const production = isProduction(activeEnvironment);
  const mismatch = targetAvailable && selectedProfile && selectedProfile.id !== target?.id;
  const transactionState = tab?.inTransaction ? tab.transactionAborted ? '事务已中止' : '事务进行中' : '';
  const wholeScript = target?.network?.driver === 'iotdb' || target?.network?.driver === 'influxdb';
  const runLabel = tab?.hasSelection ? '运行选中内容' : wholeScript ? '运行脚本' : '运行当前语句';
  const activeAdapter = adapters.find(({ id }) => activeProfile && id === profileAdapter(activeProfile));
  const statusText = activeProfile ? [activeEnvironment, activeProfile.name, activeAdapter?.label, activeProfile.network?.database,
    nativeProfile ? null : tableView?.object.name ?? tab?.schema, activeProfile.readOnly && '只读'].filter(Boolean).join(' · ') : '未选择连接';
  const terms = filter.trim().toLowerCase().split(/\s+/);
  const filtering = !!filter.trim() || favoriteOnly;
  const grouped = new Map<string, Profile[]>();
  for (const item of profiles) {
    const label = labels[item.id];
    const group = label?.group || '未分组';
    if (favoriteOnly && !label?.favorite) continue;
    const caption = [item.name,group,label?.environment,profileAdapter(item)].join(' ').toLowerCase();
    if (!terms.every(term => caption.includes(term))) continue;
    if (!grouped.has(group)) grouped.set(group, []);
    grouped.get(group)!.push(item);
  }

  useEffect(() => { if (desktop) void refreshProfiles(true); }, []);

  useEffect(() => {
    if (focusQuery.current && selected === focusQuery.current && editor.current) {
      focusQuery.current = '';
      if (!document.querySelector('dialog[open]')) editor.current.focus();
      return;
    }
    if (tableView || !tableTrigger.current) return;
    const trigger = tableTrigger.current;
    tableTrigger.current = null;
    const next = sidebar.current?.hidden ? sidebarToggle.current
      : trigger.isConnected ? trigger : sidebar.current?.querySelector<HTMLElement>('button[aria-pressed="true"]');
    next?.focus({ preventScroll: true });
  }, [tableView, selected, Editor]);

  function resizeSidebar(width: number) {
    update({ sidebarWidth: Math.round(Math.min(limit, Math.max(SIDEBAR_MIN, width))) });
  }

  function resizeResults(size: number) {
    update({ resultsSize: Math.round(Math.min(RESULTS_MAX, Math.max(RESULTS_MIN, size))) });
  }

  function selectConnection(id: string, profile = profiles.find(item => item.id === id)) {
    setConnection(id);
    const group = labels[id]?.group || '未分组';
    if (collapsedGroups.includes(group)) setCollapsedGroups(groups => groups.filter(g => g !== group));
    if (profile?.meilisearch || profile?.redis) { setNativeId(id); setSelected(''); }
    else if (nativeId) { activate(tabs.filter(item => item.profile.id === id).at(-1)?.id ?? ''); }
    if (!id) return;
    setVisited(items => {
      const ordered = [id,...items.filter(item => item !== id)];
      const directories = ordered.filter(key => profiles.some(p => p.id === key && p.sqlRevision));
      return ordered.filter(key => directories.indexOf(key) < 8);
    });
    update(({recent, rememberRecent}) => !rememberRecent || recent[0] === id ? {} : { recent: [id, ...recent.filter(item => item !== id)].slice(0, 5) });
  }

  function activate(id: string) {
    setNativeId('');
    setSelected(id);
  }

  function browse(profile: Profile) {
    selectConnection(profile.id);
    setFilter(''); setFavoriteOnly(false); update({sidebarOpen:true});
    requestAnimationFrame(() => sidebar.current?.querySelector<HTMLElement>('.connection-row button[aria-pressed=true]')?.focus());
  }

  async function refreshProfiles(initial = false) {
    const read = ++profileRead.current;
    setRefreshing(true);
    try {
      const [saved, drivers] = await Promise.all([api.list(), initial || !adapters.length ? api.adapters() : undefined]);
      if (profileRead.current !== read) return;
      if (drivers) setAdapters(drivers);
      // 复用未变的连接，避免触发已打开工作台的目录加载。
      setProfiles(current => {
        const previous = new Map(current.map(profile => [profile.id,profile]));
        return saved.map(profile => {
          const old = previous.get(profile.id);
          return old && sameProfile(old, profile) ? old : profile;
        });
      });
      const exists = (id: string) => saved.some(profile => profile.id === id);
      setConnection(id => exists(id) ? id : '');
      setNativeId(id => exists(id) ? id : '');
      setProfileRefreshError('');
      return saved;
    } catch (error) {
      if (profileRead.current === read) setProfileRefreshError('刷新连接列表失败，' + String(error));
    } finally {
      if (profileRead.current === read) setRefreshing(false);
    }
  }

  function newConnection() {
    setDialog({ profile: null });
  }

  useEffect(() => {
    if (!returnToList.current || refreshing) return;
    returnToList.current = false;
    if (document.querySelector('dialog[open]')) return;
    const search = sidebar.current?.hidden ? null : sidebar.current?.querySelector('input');
    (retryProfiles.current ?? search ?? sidebarToggle.current)?.focus();
  }, [dialog, refreshing, profileRefreshError]);

  async function closeAgentDialog() {
    const saved = await refreshProfiles();
    setAgentDialog(undefined);
    if (!agentDialog) return;
    const latest = saved?.find(item => item.id === agentDialog.id);
    if (!latest) {
      returnToList.current = true;
      setDialog(undefined);
      if (saved) setNotice(`连接「${agentDialog.name}」已删除。`);
    } else if (!sameProfile(latest, agentDialog)) {
      // 只有未修改的连接表单能进入权限页。返回时用本次侧栏快照重建表单，清除旧目标的输入和确认状态。
      setDialog({ profile: latest, refresh: profileRead.current });
    }
  }

  async function reconnectSelected() {
    if (!selectedProfile || !selectedRevision || reconnect?.pending) return;
    const id = selectedProfile.id;
    const revision = selectedRevision;
    const pending = { revision, pending: true };
    setReconnectState((items) => ({ ...items, [id]: pending }));
    let error: string | undefined;
    try {
      await api.reconnect(id, revision);
      refreshCatalog(id);
    } catch (failure) {
      error = String(failure);
    }
    setReconnectState((items) => items[id] === pending
      ? { ...items, [id]: { revision, pending: false, error } } : items);
  }

  function newTab(profile: Profile, {title, text = '', schema, fileName}: Partial<Pick<Tab, 'title' | 'text' | 'schema' | 'fileName'>> = {}) {
    const { sqlRevision } = profile;
    if (!sqlRevision) return;
    const id = crypto.randomUUID();
    focusQuery.current = id;
    const queryTitle = profile.network?.influx?.version === '2' ? 'Flux 查询'
      : profile.network?.influx?.version === '1' ? 'InfluxQL 查询' : 'SQL 查询';
    const name = fileName ?? title ?? `${queryTitle} ${++queryNumber.current}`;
    setTabs(items => [...items, {
      id, profile: { ...profile, sqlRevision }, title: fileName ? fileTabTitle(items, profile, fileName) : name,
      text, schema, session: {}, fileName, savedText: fileName ? text : undefined,
    }]);
    activate(id);
  }

  async function openScript(profile: Profile) {
    if (fileBusy || !profile.sqlRevision) return;
    setPicking(true);
    try {
      const file = await api.openSqlFile();
      if (file) {
        selectConnection(profile.id,profile);
        newTab(profile, {fileName: file.name, text: file.text});
      }
    } catch (error) { setNotice('打开脚本失败。' + errorMessage(error)); }
    finally { setPicking(false); }
  }

  function chooseScript() {
    if (fileBusy || !desktop) return;
    if (targetAvailable && liveTarget) void openScript(liveTarget);
    else if (!target && selectedProfile?.sqlRevision) void openScript(selectedProfile);
    else if (profiles.some(item => item.sqlRevision)) setQuick('file');
    else setNotice('请先新建一个可运行查询的连接，或在首页创建示例数据库。');
  }

  async function saveScript(item: Tab) {
    if (fileBusy || item.closing || !editor.current || editor.current.compositionStarted) return;
    const text = editor.current.state.doc.toString();
    patchTab(item.id, {saving:true, fileStatus:undefined});
    try {
      const name = await api.saveSqlFile(text,item.fileName);
      if (name) setTabs(items => items.map(t => t.id !== item.id ? t : {
        ...t, savedText:text, fileName:name, fileStatus:{saved:true},
        title:t.renamed ? t.title : fileTabTitle(items, t.profile, name, t.id),
      }));
    } catch (error) { patchTab(item.id, {fileStatus:{error:errorMessage(error)}}); }
    finally {patchTab(item.id,{saving:false});}
  }

  async function sampleDatabase() {
    if (fileBusy || !prefs.ready) return;
    setPicking(true);
    try {
      const path = await api.createSampleFile();
      if (path) {setSamplePath(path); newConnection();}
    } catch (error) { setNotice(errorMessage(error)); }
    finally {setPicking(false);}
  }

  const shortcut = useEffectEvent((e: KeyboardEvent) => {
    if (mcp || isImeKey(e) || editor.current?.compositionStarted || e.altKey || e.shiftKey || e.repeat || document.querySelector('dialog[open]')) return;
    if (e.key === 'Escape' && tab?.maximized) {
      patchTab(tab.id,{maximized:false}); requestAnimationFrame(() => editor.current?.focus()); return;
    }
    if (!e.ctrlKey && !e.metaKey || !desktop && e.key !== ',') return;
    switch (e.key.toLowerCase()) {
      case ',': setSettings('general'); break;
      case 'p': setQuick('find'); break;
      case 'o': chooseScript(); break;
      case 's': if (tab) void saveScript(tab); break;
      default: return;
    }
    e.preventDefault(); e.stopPropagation();
  });
  useEffect(() => {
    window.addEventListener('keydown',shortcut,true);
    return () => window.removeEventListener('keydown',shortcut,true);
  }, []);

  function quickActions(): QuickAction[] {
    const panes = openTabs.map(t => ({group:'标签', name:t.name, hint:[t.scope,t.dirty && '未保存'].filter(Boolean).join(' · '), run:()=>selectPane(t.id)}));
    if (quick === 'tabs') return panes;
    const connections = profiles.filter(p => quick !== 'file' || p.sqlRevision).map(p => ({
      group: '连接', name: p.name, hint: [labels[p.id]?.group,labels[p.id]?.environment,profileAdapter(p)].filter(Boolean).join(' · '),
      run: () => quick === 'file' ? void openScript(p) : browse(p),
    }));
    if (quick === 'file' || quick === 'connections') return connections;
    const actions: QuickAction[] = [
      {group:'操作', name:'首页', run:() => activate('')},
      {group:'操作', name:'打开 SQL 文件', hint:'Ctrl / ⌘ O', run:chooseScript},
      {group:'操作', name:'设置', hint:'Ctrl / ⌘ ,', run:() => setSettings('general')},
      {group:'操作', name:'查询历史', run:() => setSettings('privacy')},
      {group:'操作', name:'MCP 管理', hint:'密钥 数据库权限 审批 调用记录', run:openMcp},
    ];
    if (adapters.length && prefs.ready) actions.push({group:'操作', name:'新建连接', run:newConnection});
    if (selectedProfile?.sqlRevision) actions.push({group:'操作',name:`新建查询 · ${selectedProfile.name}`,run:()=>newTab(selectedProfile)});
    if (tab) actions.push({group:'操作',name:'重命名查询标签',run:()=>setRenaming(tab.id)},
      {group:'操作',name:'另存为 SQL 文件',hint:'Ctrl / ⌘ S',run:()=>void saveScript(tab)});
    return [...panes,...connections,...actions];
  }

  function runCurrent(item: Tab) {
    const view = editor.current;
    if (!editorModule || !view || view.compositionStarted || queryBusy(item) || !targetAvailable) return;
    try {
      const { network, fileDriver } = item.profile;
      const { sql, cursor } = editorModule.currentStatement(view, network?.driver ?? fileDriver);
      void run(item, sql, cursor);
    } catch (error) {
      patchTab(item.id, { error: error instanceof Error ? error.message : String(error), output: undefined, historyFailed: false });
    }
  }

  async function run(item: Tab, sql: string, cursor?: number) {
    if (!sql.trim() || queryBusy(item)) return;
    const { id, sqlRevision } = item.profile;
    if (!profiles.some((profile) => profile.id === id && profile.sqlRevision === sqlRevision)) return;
    const prompt = influxDeletePrompt(item.profile, sql);
    const env = labels[id]?.environment;
    if (prompt && !await confirmAction('确认删除', (env ? `环境 · ${env}\n` : '') + prompt, '确认删除')) return;
    void execute({ tabId: item.id, id, revision: sqlRevision, schema: item.schema ?? null }, sql, cursor);
  }

  function selectPane(id: string) {
    if (nativeTabs.some(item => item.id === id)) selectConnection(id);
    else activate(id);
  }

  function removePanes(ids: string[]) {
    setTabs(list => list.filter(item => !ids.includes(item.id)));
    setTables(list => list.filter(item => !ids.includes(item.id)));
    setVisited(list => list.filter(id => !ids.includes(id)));
    setPinned(list => list.filter(id => !ids.includes(id)));
    setConnection(current => ids.includes(current) ? '' : current);
    if (ids.includes(activeId)) {
      const rest = openTabs.filter(item => !ids.includes(item.id));
      const next = rest[Math.min(rest.length-1,openTabs.findIndex(item => item.id === activeId))];
      selectPane(next?.id ?? '');
      requestAnimationFrame(() => (document.querySelector<HTMLElement>('.tab.selected button') ?? sidebarToggle.current)?.focus());
    }
  }

  // 事务回滚期间仍可切换和新建标签。操作完成后按最新选择决定焦点归属。
  const removeLatest = useRef(removePanes);
  useLayoutEffect(() => { removeLatest.current = removePanes; });

  function closeOthers() {
    const idle = openTabs.filter(({id}) => {
      const status = paneStatus(id);
      return id !== activeId && !pinned.includes(id) && !status.busy && !status.reason;
    });
    removePanes(idle.map(item => item.id));
    if (idle.length < openTabs.length - 1) setNotice('已保留固定标签和有未完成工作的标签。');
  }

  async function closePane(id: string, name: string) {
    const status = paneStatus(id);
    if (status.busy) { setNotice('当前标签仍在操作中，请稍后再关闭。'); return; }
    const item = tabs.find(tab => tab.id === id);
    if (status.reason && !await confirmAction('关闭标签',`${name}\n${status.reason}。`, item?.inTransaction ? '回滚并关闭' : '确认关闭')) return;
    if (item?.inTransaction) {
      patchTab(item.id, { closing: true });
      try {
        await api.closeQueryTab(item.id);
      } catch (error) {
        patchTab(item.id, { inTransaction: false, closing: false, error: String(error) });
        setNotice(`${name} · ${String(error)}`);
        return;
      }
    }
    removeLatest.current([id]);
  }

  return <PreferencesContext.Provider value={value}><div data-motion={value.reduceMotion ? 'reduced' : undefined} className={'workbench' + (sidebarOpen ? '' : ' sidebar-closed')} style={{ '--sidebar-width': sidebarWidth + 'px', '--row-height': value.density === 'compact' ? '28px' : '32px', '--editor-font': value.fontSize + 'px' } as CSSProperties}>
    {mcp && (mcpModule ? <mcpModule.McpWorkspace exit={mcpExit} location={mcpLocation} prefs={prefs} pending={pendingWrites} close={leaveMcp} newConnection={newConnection} creating={!!dialog} /> :
      <div style={{position:"fixed",inset:"49px 0 0",zIndex:30,background:"var(--canvas)"}} role="status">{mcpFailure ? <>MCP 加载失败<button onClick={openMcp}>重试</button></> : '正在加载 MCP…'}<button onClick={leaveMcp}>返回工作台</button></div>)}
    <header className="titlebar">
      <button className="brand" disabled={mcp} type="button" aria-label="关于 DBSpoke" title="关于 DBSpoke" onClick={() => setSettings('about')}><img src="./dbspoke.svg" alt="" /><strong>DBSpoke</strong></button>
      <div className="title-actions" inert={mcp}>
        <button ref={sidebarToggle} className="icon" type="button" aria-label="连接与对象侧栏" title={sidebarOpen ? '收起侧栏' : '展开侧栏'}
          aria-expanded={sidebarOpen} aria-controls="workbench-sidebar" onClick={() => update({sidebarOpen: !sidebarOpen})}><PanelLeft size={16} /></button>
        <button disabled={!adapters.length || !prefs.ready} onClick={newConnection}><Plus size={15}/>新建连接</button>
        <button disabled={!selectedProfile?.sqlRevision} onClick={() => { if (selectedProfile) newTab(selectedProfile); }}><FileCode size={15} />新建查询</button>
      </div>
      <div className="title-actions global-tools">
        <button aria-label="查询历史" disabled={!desktop || mcp} onClick={() => setSettings('privacy')}><History size={15} />查询历史</button>
        <button className="mcp-trigger" aria-label="MCP 管理" disabled={!adapters.length || !prefs.ready} aria-pressed={mcp} onClick={mcp ? () => mcpExit.current ? mcpExit.current.leave() : leaveMcp() : openMcp}><Bot size={16}/>MCP{pendingWrites > 0 && <b>{pendingWrites}</b>}</button>
        <button className="icon" disabled={mcp} aria-label="首页" aria-pressed={!mcp && !activeId} title="返回首页" onClick={() => activate('')}><House size={16}/></button>
        <button className="icon" disabled={mcp} aria-label="快速查找" title="快速查找（Ctrl 或 Command + P）" onClick={() => setQuick('find')}><Search size={16}/></button>
        <button className="icon" title="设置（Ctrl 或 Command + ,）" disabled={mcp} aria-label="设置" onClick={() => setSettings('general')}><Settings size={16}/></button>
      </div>
    </header>
    <aside inert={mcp} ref={sidebar} id="workbench-sidebar" className="sidebar" aria-label="连接与对象" hidden={!sidebarOpen}>
      <div className="section-line"><h2>连接与对象</h2><span className="spacer"/>
        <button className="icon" title="仅看收藏" aria-label="仅看收藏" aria-pressed={favoriteOnly} onClick={() => setFavoriteOnly(!favoriteOnly)}><Star size={15} fill={favoriteOnly ? 'currentColor' : 'none'}/></button>
        <button className="icon" title="新建连接" aria-label="新建连接" disabled={!adapters.length || !prefs.ready} onClick={newConnection}><Plus size={16} /></button></div>
      <label className="filter-box"><Search size={14}/><SearchInput ref={connectionSearch} aria-label="搜索连接" placeholder="搜索连接、分组或环境" value={filter} onValueChange={setFilter}
        onKeyDown={e => {
          if (e.key !== 'ArrowDown') return;
          e.preventDefault();
          const first = sidebar.current?.querySelector<HTMLButtonElement>('.connection-row > button');
          (first ?? sidebar.current?.querySelector<HTMLButtonElement>('.group-toggle'))?.focus();
        }}/></label>
      <div className="connection-list" onKeyDown={e => {
        if (isImeKey(e.nativeEvent) || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
        const buttons = [...e.currentTarget.querySelectorAll<HTMLButtonElement>('.group-toggle, .connection-row > button:first-child')];
        const i = buttons.indexOf(e.target as HTMLButtonElement);
        if (i < 0) return;
        const next = {ArrowDown:i+1, ArrowUp:i-1, Home:0, End:buttons.length-1}[e.key];
        if (next === undefined) return;
        e.preventDefault();
        if (next < 0) connectionSearch.current?.focus();
        else buttons[next]?.focus();
      }}>
        {!grouped.size && <div className="side-note" role="status">{profiles.length ? '没有匹配的连接' : '暂无连接'}
          {filtering && <button onClick={() => {setFilter(''); setFavoriteOnly(false); connectionSearch.current?.focus();}}>清除筛选</button>}
        </div>}
        {[...grouped].map(([group, items]) => {
          const titled = grouped.size > 1 || group !== '未分组';
          const collapsed = titled && !filtering && collapsedGroups.includes(group);
          const Chevron = collapsed ? ChevronRight : ChevronDown;
          return <div className="profile-group" key={group}>
            {titled && <h3>{filtering ? <span>{group}</span> :
              <button className="group-toggle" title={group} aria-expanded={!collapsed} onClick={() =>
                setCollapsedGroups(groups => collapsed ? groups.filter(g => g !== group) : [...groups,group])}>
                <Chevron size={14}/><span>{group}</span><small>{items.length}</small>
              </button>}</h3>}
            {!collapsed && items.map(item => <div className={'connection-row' + (item.id === connection ? ' active' : '')} key={item.id}>
              <button title={item.name + ' · ' + profileAdapter(item)} aria-pressed={item.id === connection} onClick={() => selectConnection(item.id)}>
                {labels[item.id]?.favorite ? <Star size={15} fill="currentColor"/> : <Database size={15} />}<span>{item.name}</span>
                {labels[item.id]?.environment && <small className="env" title={labels[item.id].environment}>{labels[item.id].environment}</small>}</button>
              <button className="icon" title={profileRefreshError ? '请先重新加载连接列表' : tables.some(t => t.profile.id === item.id) ? '请先关闭此连接的表格' : '编辑连接'} aria-label={'编辑连接 ' + item.name} disabled={!prefs.ready || !!profileRefreshError || tables.some(t => t.profile.id === item.id)} onClick={() => setDialog({profile:item})}><Settings2 size={15} /></button>
            </div>)}
          </div>;
        })}
      </div>
      <div ref={setDirectory} className="native-directory"/>
      {selectedProfile && selectedRevision && <div className="connection-tools">
        <button type="button" aria-disabled={reconnect?.pending} onClick={() => void reconnectSelected()}><RefreshCw size={14} />重新连接</button>
        <p role="status" className={reconnect?.error ? 'error' : undefined}>{reconnect?.pending ? '正在连接…' : reconnect?.error ?? (reconnect ? '重连成功' : '')}</p>
      </div>}
      {profiles.filter((item) => !item.meilisearch && !item.redis && visited.includes(item.id)).map((item) => <ObjectTree
        key={item.id + ':' + item.sqlRevision} profile={item} revision={catalogRevisions[item.id] ?? 0} active={item.id === connection}
        canOpen reload={async () => !!(await refreshProfiles())} refresh={() => refreshCatalog(item.id)} open={(object, trigger) => {
          tableTrigger.current = trigger;
          const id = JSON.stringify([item.id, item.sqlRevision, object.schema, object.name]);
          setTables(current => current.some(t => t.id === id) ? current : [...current, { id, profile: item, object }]);
          activate(id);
        }}
      />)}
    </aside>
    <div inert={mcp} className="sidebar-divider" role="separator" tabIndex={0} hidden={!sidebarOpen} aria-orientation="vertical" aria-label="侧栏宽度"
      aria-controls="workbench-sidebar" aria-valuemin={SIDEBAR_MIN} aria-valuemax={limit} aria-valuenow={sidebarWidth}
      aria-valuetext={sidebarWidth + ' 像素'}
      onKeyDown={(event) => {
        if (event.key === 'ArrowLeft') resizeSidebar(sidebarWidth - 12);
        else if (event.key === 'ArrowRight') resizeSidebar(sidebarWidth + 12);
        else if (event.key === 'Home') resizeSidebar(SIDEBAR_MIN);
        else if (event.key === 'End') resizeSidebar(limit);
        else return;
        event.preventDefault();
      }}
      onPointerDown={(event) => {
        if (event.button !== 0 || !event.isPrimary) return;
        event.currentTarget.focus();
        event.currentTarget.setPointerCapture(event.pointerId);
        resizeStart.current = { x: event.clientX, width: sidebarWidth };
      }}
      onPointerMove={(event) => {
        const start = resizeStart.current;
        if (start && event.currentTarget.hasPointerCapture(event.pointerId)) resizeSidebar(start.width + event.clientX - start.x);
      }}
      onLostPointerCapture={() => { resizeStart.current = null; }} />
    <main inert={mcp} className="main">
      {notice && <div className="workspace-notice" role="alert"><span>{notice}</span><button className="icon" aria-label="关闭提示" onClick={() => setNotice('')}><X size={14}/></button></div>}
      {!settings && <SettingsFeedback model={prefs}/>}
      {!!openTabs.length && <div className="tab-strip"><nav className="tabs" aria-label="工作区标签"
        onKeyDown={event => {
          if (isImeKey(event.nativeEvent) || event.altKey || event.metaKey || event.ctrlKey || event.shiftKey) return;
          const buttons = [...event.currentTarget.querySelectorAll<HTMLButtonElement>('.tab > button:first-child')];
          const index = buttons.indexOf(event.target as HTMLButtonElement);
          if (index < 0) return;
          const next = {ArrowLeft:index-1, ArrowRight:index+1, Home:0, End:buttons.length-1}[event.key];
          if (next === undefined) return;
          event.preventDefault();
          buttons[next]?.focus();
        }}>
        {openTabs.map(item => {
          const {id, name, scope, icon: Icon} = item;
          const dirty = item.dirty;
          const label = dirty ? '未保存 · ' + name : name;
          return <div className={'tab' + (id === activeId ? ' selected' : '')} key={id}>
            <button aria-label={dirty ? label : undefined} aria-description={dirty ? scope : undefined} title={scope ? `${label} / ${scope}` : label} aria-current={id === activeId ? 'page' : undefined} onClick={() => selectPane(id)}
              onDoubleClick={() => {if (Icon === FileCode) setRenaming(id);}} onKeyDown={e => {if (Icon === FileCode && e.key === 'F2') {e.preventDefault(); setRenaming(id);}}}>{dirty ? <Circle size={9} fill="currentColor"/> : <Icon size={14}/>}
              <span className="tab-title">{item.source && <><span>{item.source}</span> · </>}<span>{item.title}</span></span>
              {scope && <small>{scope}</small>}</button>
            <button className="icon pin-tab" aria-label={'固定 ' + name} aria-pressed={pinned.includes(id)} title={pinned.includes(id) ? '取消固定' : '固定标签'} onClick={() => setPinned(list => list.includes(id) ? list.filter(key => key !== id) : [...list,id])}><Pin size={13} fill={pinned.includes(id) ? 'currentColor' : 'none'}/></button>
            <button className="icon" disabled={tabs.some(t => t.id === id && queryBusy(t))} onClick={() => void closePane(id,name)} aria-label={'关闭 ' + label} title="关闭标签"><X size={13}/></button>
          </div>;
        })}
      </nav>
      {openTabs.length > 1 && <button className="tab-list-button" aria-label="查找已打开的标签" title="查找已打开的标签" onClick={() => setQuick('tabs')}><ListFilter size={15}/>{openTabs.length}</button>}
      <button className="icon" title="关闭其他空闲标签，保留固定标签和未完成的工作" aria-label="关闭其他空闲标签" disabled={!activeId || openTabs.length < 2} onClick={closeOthers}><ListX size={15}/></button></div>}
      {nativeWorkbenchActive && !nativeModule && (nativeLoadError
        ? <p role="alert" className="result-notice error">工作台加载失败。<button onClick={() => setNativeLoadError(false)}>重新加载</button></p>
        : <p role="status" className="result-notice">正在加载…</p>)}
      {nativeModule && nativeTabs.map(item => {
        const { SearchWorkbench, RedisWorkbench } = nativeModule;
        const props = {profile:item, catalogRevision:catalogRevisions[item.id] ?? 0, active:item.id === nativeId,
          directory:item.id === connection && sidebarOpen ? directory : null, onHistorySaved:refreshHistory};
        return <PaneContext.Provider key={item.id} value={{id:item.id,states:paneStates.current}}>
          {item.meilisearch ? <SearchWorkbench {...props}/> : <RedisWorkbench {...props} revision={item.redisRevision!}/>}
        </PaneContext.Provider>;
      })}
      {tables.map(item => <PaneContext.Provider key={item.id} value={{id:item.id,states:paneStates.current}}><div className="table-pane" hidden={item !== tableView}><TableView
        profile={item.profile} schema={item.object.schema} table={item.object.name}
        close={() => removePanes([item.id])}
        targetAvailable={matchesTarget(item.profile)} openQuery={() => {
          const { profile, object } = item;
          tableTrigger.current = null;
          selectConnection(profile.id);
          const schema = supportsQuerySchema(profile) ? object.schema ?? undefined : undefined;
          newTab(profile, {title: object.name, text: objectPreviewSql(profile, object.schema, object.name), schema});
        }} /></div></PaneContext.Provider>)}
      {tableView || nativeWorkbenchActive ? null : tab && target ? <>
        <div className="query-toolbar">
          <div className="target" data-production={production || undefined} title={statusText + ' · ' + (target.network ? target.network.host + ':' + target.network.port : target.path)}>{production ? <AlertTriangle size={15}/> : <Database size={14} />}
            {activeEnvironment && <small className="env">{activeEnvironment}</small>}<span>{(targetAvailable ? liveTarget : target)?.name}{target.network?.database && ' / ' + target.network.database}</span>
            {target.readOnly && <b>只读</b>}{transactionState && <b className={tab.transactionAborted ? 'error' : undefined}>{transactionState}</b>}</div>
          <div className="toolbar-actions">
            <button className="icon" aria-label="重命名查询标签" title="重命名查询标签（标签上按 F2）" onClick={() => setRenaming(tab.id)}><PencilLine size={15}/></button>
            <button className="icon" aria-label="打开 SQL 文件" title={`打开 SQL 文件到新标签（Ctrl 或 Command + O）${targetAvailable ? ' · ' + liveTarget?.name : ''}`} disabled={fileBusy} onClick={chooseScript}><FolderOpen size={16}/></button>
            <button className="icon" aria-label="另存为 SQL 文件" title="另存为 SQL 文件（Ctrl 或 Command + S）" disabled={fileBusy || !Editor || tab.closing} onClick={() => void saveScript(tab)}><Save size={16}/></button>
            {target.network?.influx?.version !== '2' && <button type="button" aria-label="显示 SQL 补全" title="显示 SQL 补全（Ctrl+Space）"
              disabled={!Editor || !targetAvailable || tab.closing || tab.maximized}
              onMouseDown={event => event.preventDefault()} onClick={() => editorModule?.showCompletion(editor.current)}>补全</button>}
            {supportsQuerySchema(target) && <SchemaSelect key={tab.id} profile={target} available={targetAvailable}
              revision={catalogRevisions[target.id] ?? 0} value={tab.schema} disabled={!targetAvailable || queryBusy(tab) || !!tab.inTransaction}
              onChange={(schema) => patchTab(tab.id, { schema })} />}
            <div className="run-controls">
              <button className="primary" title={`${runLabel}（Ctrl 或 Command + Enter） · ${statusText}`} disabled={!Editor || queryBusy(tab) || !targetAvailable || tab.maximized} onClick={() => runCurrent(tab)}><Play size={14} />{runLabel}</button>
              <button className="icon stop-query" disabled={!tab.pending || tab.stopping} title={targetAdapter?.queryCancellation === 'serverInterrupt' ? '请求服务器取消查询' : targetAdapter?.queryCancellation === 'stopReading' ? '停止等待，服务端可能继续执行' : '取消查询'} aria-label="取消查询" onClick={() => cancel(tab.id, tab.pending)}><Square size={13} /></button>
            </div>
            {(!wholeScript || tab.hasSelection) && <button title={`运行编辑器中的全部内容 · ${statusText}`} disabled={!Editor || queryBusy(tab) || !targetAvailable || tab.maximized} onClick={() => { if (editor.current && !editor.current.compositionStarted) void run(tab, editor.current.state.doc.toString()); }}>运行全部</button>}
            {!target.readOnly && target.network?.driver === 'influxdb' && <button disabled={!targetAvailable} onClick={() => newTab(target, {title:'写入时序点', text:':write\n'})}>写入时序点</button>}
            {!target.readOnly && (target.network?.influx?.version === '1' || target.network?.influx?.version === '2') && <button disabled={!targetAvailable} onClick={() => newTab(target, {title:'按时间删除数据点', text:':delete-range\n{\n  "measurement": "",\n  "start": "",\n  "stop": ""\n}'})}>按时间删除数据点</button>}
            {!target.readOnly && target.network?.influx?.version === '3' && <button disabled={!targetAvailable} onClick={() => newTab(target, {title:'删除度量', text:':delete-measurement\n{\n  "measurement": ""\n}'})}>删除度量</button>}
            {!target.readOnly && target.network?.driver === 'iotdb' && <button disabled={!targetAvailable} onClick={() => newTab(target, {title:'IoTDB 写入', text:':exec\n'})}>写入 SQL</button>}
            {targetAdapter?.tabTransactions && !target.readOnly && (tab.inTransaction ? <>
              <button disabled={queryBusy(tab) || tab.transactionAborted || !targetAvailable} onClick={() => void run(tab, 'COMMIT')}>提交事务</button>
              <button disabled={queryBusy(tab) || !targetAvailable} onClick={() => void run(tab, 'ROLLBACK')}>回滚事务</button>
            </> : <button disabled={queryBusy(tab) || !targetAvailable} onClick={() => void run(tab, usesOracle(targetAdapter?.id) ? 'SET TRANSACTION READ WRITE' : targetAdapter?.id === 'sqlserver' ? 'BEGIN TRANSACTION' : 'BEGIN')}>开始事务</button>)}
          </div>
        </div>
        {!targetAvailable && <p className="result-notice" role="status">{liveTarget ? '连接配置已变更，请确认新目标并新建查询。' : '连接已删除，请选择连接并新建查询。'}</p>}
        {mismatch && <div className="target-warning" role="status"><AlertTriangle size={15}/><span>浏览「{selectedProfile.name}」 · 执行连接 <strong>「{liveTarget?.name}」</strong></span>
          <button onClick={() => browse(liveTarget!)}>定位执行连接</button></div>}
        {tab.fileStatus && 'error' in tab.fileStatus && <p className="result-notice error" role="alert">保存失败。{tab.fileStatus.error}</p>}
        <div className="query-panes" data-maximized={tab.maximized || undefined} style={{ '--results-size': resultsSize + '%' } as CSSProperties}>
          {Editor ? <Editor key={tab.id} session={tab.session} dark={dark} initial={tab.text} profile={target} catalogEnabled={targetAvailable} schema={tab.schema ?? null} catalogRevision={catalogRevisions[target.id] ?? 0} editor={editor}
            onEdit={handlers.onEdit} onSelection={handlers.onSelection} onRunCurrent={handlers.onRunCurrent} />
            : editorError ? <p role="alert" className="result-notice error">编辑器加载失败。<button onClick={() => setEditorError(false)}>重新加载</button></p>
            : <p role="status" className="result-notice">正在加载编辑器…</p>}
          <div className="results-divider" role="separator" tabIndex={0} aria-orientation="horizontal" aria-label="结果区高度" aria-controls="query-results"
            aria-valuemin={RESULTS_MIN} aria-valuemax={RESULTS_MAX} aria-valuenow={resultsSize} aria-valuetext={resultsSize + '%'}
            onKeyDown={(event) => {
              if (event.key === 'ArrowUp') resizeResults(resultsSize + RESULTS_STEP);
              else if (event.key === 'ArrowDown') resizeResults(resultsSize - RESULTS_STEP);
              else if (event.key === 'Home') resizeResults(RESULTS_MIN);
              else if (event.key === 'End') resizeResults(RESULTS_MAX);
              else return;
              event.preventDefault();
            }}
            onPointerDown={(event) => {
              const height = event.currentTarget.parentElement?.clientHeight;
              if (!height || event.button !== 0 || !event.isPrimary) return;
              event.currentTarget.focus();
              event.currentTarget.setPointerCapture(event.pointerId);
              resultsDrag.current = { y: event.clientY, size: resultsSize, height };
            }}
            onPointerMove={(event) => {
              const start = resultsDrag.current;
              if (start && event.currentTarget.hasPointerCapture(event.pointerId)) {
                resizeResults(start.size + 100 * (start.y - event.clientY) / start.height);
              }
            }}
            onLostPointerCapture={() => { resultsDrag.current = null; }} />
          <Results stopReading={targetAdapter?.queryCancellation === 'stopReading'} key={'results-' + (tab.runId ?? tab.id)} tab={tab} supportsSavepoints={usesPostgres(target.network?.driver)}
            toggleMaximized={handlers.toggleMaximized} setExportStatus={handlers.setExportStatus}
            size={resultsSize} resize={handlers.resize} />
        </div>
      </> : <Welcome logo={logo} profiles={profiles} selected={selectedProfile} labels={labels} recent={recentConnectionIds} choose={browse} showConnections={() => setQuick('connections')}
        create={newConnection} query={() => selectedProfile && newTab(selectedProfile)} openFile={chooseScript} sample={sampleDatabase}
        ready={!!adapters.length && prefs.ready} busy={fileBusy} agent={openMcp}/>}
    </main>
    <footer inert={mcp} className="statusbar">
      <Database size={13}/><span title={statusText} className="status-target">{statusText}</span>
      {transactionState && <strong className={tab?.transactionAborted ? 'error' : undefined}>{transactionState}</strong>}
      <span className="spacer"/>
      {tab && <span className="file-state" title={tab.fileName} role="status">{tab.saving ? '保存中…' : modified(tab) ? '未保存' : tab.fileStatus && 'saved' in tab.fileStatus ? `已保存 ${tab.fileName}` : tab.fileName}</span>}
      {tab?.exportStatus?.busy && <strong>正在导出 CSV</strong>}
      {tab?.output && <span>{tab.output.elapsedMs} ms</span>}
      {profileRefreshError && <><span className="error" role="alert" title={profileRefreshError}>刷新连接列表失败</span>
        <button ref={retryProfiles} aria-description={profileRefreshError} disabled={refreshing} onClick={() => {returnToList.current = true; void refreshProfiles();}}>{refreshing ? '刷新中…' : '重新加载'}</button></>}
    </footer>
    {quick && <QuickFind key={quick} title={quick === 'find' ? '查找标签、连接或操作' : quick === 'tabs' ? '查找已打开的标签' : quick === 'connections' ? '全部连接' : '选择打开脚本的目标连接'} actions={quickActions()} close={() => setQuick(undefined)}/>}
    {desktop && <AgentWriteQueue managed={mcp && !!mcpModule} onCount={setPendingWrites} labels={prefs.ready ? labels : undefined}/>}
    {renameTarget && <RenameTab title={renameTarget.title} save={title => patchTab(renameTarget.id,{title,renamed:true})} close={() => setRenaming('')}/>}
    {settings && <SettingsPanel initial={settings} logo={logo} model={prefs} historyRevision={historyRevision} openMcp={openMcp}
      close={() => {setSettings(undefined); if (settings === 'agent') void refreshProfiles();}}/>}
    {dialog && <ProfileDialog key={dialog.refresh} profile={dialog.profile} refreshed={dialog.refresh !== undefined}
      reload={async id => {
        const latest = await refreshProfiles();
        if (!latest) throw Error('刷新连接列表失败');
        const profile = latest.find(item => item.id === id);
        if (profile) setDialog({ profile, refresh: profileRead.current });
        else { setDialog(undefined); setNotice('连接已删除'); }
      }}
      samplePath={samplePath} adapters={adapters} defaultReadOnly={value.readOnlyDefault} label={dialog.profile ? labels[dialog.profile.id] : undefined}
      suspended={!!agentDialog && dialog.profile === agentDialog && !!AgentDialog}
      agentLoad={agentDialog && !AgentDialog ? agentLoadError ? 'failed' : 'loading' : undefined} openAgent={profile => {setAgentLoadError(false); setAgentDialog(profile);}}
      close={() => {setDialog(undefined); setAgentDialog(undefined); setSamplePath('');}} saved={(profile, label, sample) => {
      profileRead.current++; setRefreshing(false);
      if (label) update(({labels}) => ({labels: {...labels, [profile.id]: label}}));
      setProfiles((items) => [...items.filter(({ id }) => id !== profile.id), profile].sort((a, b) => a.name.localeCompare(b.name)));
      selectConnection(profile.id, profile);
      if (!dialog.profile || dialog.profile.id !== profile.id || profileRevision(dialog.profile) !== profileRevision(profile)) {
        refreshCatalog(profile.id);
      }
      if (sample) {
        newTab(profile, {title:'示例订单', text:'SELECT * FROM order_details ORDER BY id LIMIT 20;'});
      }
      setSamplePath('');
      setDialog(undefined);
    }} removed={(id) => {
      profileRead.current++; setRefreshing(false);
      setProfiles((items) => items.filter((item) => item.id !== id));
      setVisited((items) => items.filter((item) => item !== id));
      update(({recent, labels}) => {
        const next = {...labels}; delete next[id];
        return {recent: recent.filter(item => item !== id), labels: next};
      });
      if (nativeId === id) setNativeId('');
      setReconnectState(({ [id]: _removed, ...items }) => items);
      if (connection === id) setConnection('');
      setDialog(undefined);
    }} />}
    {agentDialog && dialog?.profile === agentDialog && AgentDialog && <AgentDialog target={agentDialog} environment={labels[agentDialog.id]?.environment} close={closeAgentDialog}
      preferences={prefs} goToKeys={() => {setAgentDialog(undefined); setDialog(undefined); mcpLocation.current={page:'keys'}; openMcp();}}/>}
  </div></PreferencesContext.Provider>;
}

function SchemaSelect({ profile, available, revision, value, disabled, onChange }: {
  profile: Profile;
  available: boolean;
  revision: number;
  value?: string;
  disabled: boolean;
  onChange: (schema?: string) => void;
}) {
  const mysql = profile.network?.driver === 'mysql';
  const label = mysql ? '查询数据库' : '查询 Schema';
  const [schemas, setSchemas] = useState<string[]>([]);
  const [status, setStatus] = useState('');
  useEffect(() => {
    if (!available || !profile.sqlRevision) return;
    let active = true;
    void api.schemas(profile.id, profile.sqlRevision).then((next) => {
      if (active) { setSchemas(next); setStatus(''); }
    }).catch((error) => {
      if (active) setStatus((mysql ? '无法读取数据库。' : '无法读取 Schema。') + String(error));
    });
    return () => { active = false; };
  }, [available, profile, revision]);
  const missing = value !== undefined && !schemas.includes(value);
  const options = missing ? [value, ...schemas] : schemas;
  return <select className="query-schema" aria-label={label} title={status || label}
    disabled={disabled} value={value ?? ''} onChange={(event) => onChange(event.target.value || undefined)}>
    <option value="">{mysql ? (status ? '数据库加载失败' : '未选择数据库') : (status ? 'Schema 加载失败' : '默认 Schema')}</option>
    {options.map((schema) => <option key={schema} value={schema}>{schema}</option>)}
  </select>;
}

createRoot(document.getElementById('root')!).render(<App />);
