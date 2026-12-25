import { Fragment, useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { ArrowUpRight, Bot, CodeXml, Database, Info, Monitor, PanelsTopLeft, RotateCcw, Search, ShieldCheck, X } from 'lucide-react';
import { getVersion } from '@tauri-apps/api/app';
import { api, desktop, windowsDesktop, type Preferences, type StartupStatus } from './api';
import { defaults, type usePreferences } from './preferences';
import { confirmAction } from './confirmAction';
import { type AgentDraft } from './AgentSettings';
import { McpSettings, type McpControl, type McpProps } from './McpWorkspace';
import { SearchInput } from './SearchInput';
import { isImeKey } from './ime';


const pages = {
  general: ['常规', PanelsTopLeft], appearance: ['外观', Monitor], connections: ['连接', Database],
  editor: ['编辑器与结果', CodeXml], agent: ['MCP', Bot], privacy: ['隐私与存储', ShieldCheck], about: ['关于', Info],
} as const;
export type SettingsPage = keyof typeof pages;
type Key = Exclude<keyof Preferences, 'recent' | 'labels' | 'grantTemplates'> | 'autoStart';
type Setting = { page: SettingsPage; key: Key; title: string; detail: string; options?: [string | number, string][] };
const startupEntries: Setting[] = [
  { page: 'general', key: 'autoStart', title: '开机自启动', detail: '当前用户登录 Windows 时自动启动 DBSpoke。' },
  { page: 'general', key: 'silentAutoStart', title: '静默启动', detail: '仅在登录自启动时隐藏主窗口，手动打开时显示。' },
  { page: 'general', key: 'closeBehavior', title: '关闭窗口时', detail: '关闭行为 关闭到托盘 后台运行', options: [['exit', '退出应用'], ['tray', '隐藏到托盘'], ['ask', '每次询问']] },
  { page: 'general', key: 'minimizeToTray', title: '最小化到托盘', detail: '最小化时隐藏主窗口和任务栏按钮。' },
  { page: 'general', key: 'alwaysShowTrayIcon', title: '始终显示托盘图标', detail: '开启后，主窗口显示时也保留托盘图标。' },
  { page: 'general', key: 'backgroundReminder', title: '后台运行提醒', detail: '每次运行首次手动转入后台时，提示如何恢复窗口和退出应用。' },
];
const entries: Setting[] = [
  ...(windowsDesktop ? startupEntries : []),
  { page: 'general', key: 'rememberRecent', title: '记住最近打开的连接', detail: '在首页显示最近 5 个连接。关闭后清除这份列表。' },
  { page: 'general', key: 'sidebarOpen', title: '显示连接与对象侧栏', detail: '自动记住工作台的布局。' },
  { page: 'general', key: 'sidebarWidth', title: '侧栏宽度', detail: '窄窗口会自动限制宽度。', options: [] },
  { page: 'appearance', key: 'theme', title: '外观主题', detail: '切换主题时保留当前编辑内容与选区。', options: [['system', '跟随系统'], ['light', '浅色'], ['dark', '深色']] },
  { page: 'appearance', key: 'uiFontSize', title: '界面字号', detail: '同时调整工作台与表格文字，编辑器字号单独设置。', options: [13,14,15,16].map(n => [n, `${n} px`]) },
  { page: 'appearance', key: 'density', title: '数据行密度', detail: '调整结果和表格的行高。', options: [['compact', '紧凑 · 28 px'], ['comfortable', '舒适 · 32 px']] },
  { page: 'appearance', key: 'reduceMotion', title: '减少动态效果', detail: '系统已开启减少动态效果时始终生效。' },
  { page: 'connections', key: 'readOnlyDefault', title: '新连接默认只读', detail: '预选只读保护，可在新建连接时调整。已有连接保持原设置。' },
  { page: 'editor', key: 'fontSize', title: '编辑器字号', detail: '使用系统等宽字体。', options: Array.from({ length: 11 }, (_, i) => [12 + i, `${12 + i} px`]) },
  { page: 'editor', key: 'tabSize', title: '制表符宽度', detail: '控制制表符占用的字符数。', options: [2, 4, 8].map(n => [n, `${n} 字符`]) },
  { page: 'editor', key: 'wrapLines', title: '自动换行', detail: '长语句在编辑区域内折行显示。' },
  { page: 'editor', key: 'resultsSize', title: '结果区高度', detail: '也可以拖动编辑器下方的分隔条。', options: [] },
];

function group(entry: Setting) {
  if (!windowsDesktop || entry.page !== 'general') return '';
  return startupEntries.includes(entry) ? '启动与后台运行' : '工作台';
}

// 启动项属于 Windows 当前用户，不随工作区偏好写入或重试。
function useStartupRegistration() {
  const [status, setStatus] = useState<StartupStatus>();
  const [pending, setPending] = useState<'read' | 'write' | null>(windowsDesktop ? 'read' : null);
  const [failure, setFailure] = useState<{ message: string; target?: boolean }>();
  const request = useRef(0);
  const writing = useRef(false);
  const sync = useCallback(async (target?: boolean) => {
    if (!windowsDesktop || writing.current) return;
    const id = ++request.current;
    writing.current = target !== undefined;
    setPending(writing.current ? 'write' : 'read');
    setFailure(undefined);
    try {
      const next = target === undefined ? await api.startupStatus() : await api.setStartup(target);
      if (id === request.current) setStatus(next);
    } catch (error) {
      if (id !== request.current) return;
      if (target === undefined) {
        setStatus(undefined);
        setFailure({ message: '开机自启动状态读取失败。' + String(error) });
      } else {
        // 注册可能已生效，先核对系统状态，不自动重放写入。
        const actual = await api.startupStatus().catch(() => undefined);
        if (id !== request.current) return;
        setStatus(actual);
        setFailure({
          message: '开机自启动更改失败。' + String(error),
          target: actual && actual.registered !== target ? target : undefined,
        });
      }
    } finally {
      if (id === request.current) {
        writing.current = false;
        setPending(null);
      }
    }
  }, []);
  useEffect(() => {
    if (!windowsDesktop) return;
    const refresh = () => void sync();
    refresh();
    window.addEventListener('focus', refresh);
    return () => { window.removeEventListener('focus', refresh); request.current++; };
  }, [sync]);
  return { status, pending, failure, sync };
}

type Model = ReturnType<typeof usePreferences>;
export function SettingsFeedback({ model, onReload }: { model: Model; onReload?: () => void }) {
  if (!model.error) return null;
  return <div role="alert" className="settings-error"><span>{model.error}</span>
    <button type="button" disabled={model.saving} onClick={() => void model.retry()}>{model.ready ? '重试保存' : '重试读取'}</button>
    {model.ready && <button type="button" disabled={model.saving} onClick={async () => {
      if (await confirmAction('重新加载设置', '放弃未保存的偏好和模板，读取本机最新设置？' + (onReload ? '当前授权草稿会保留。' : ''), '重新加载')) {
        onReload?.();
        void model.reload();
      }
    }}>重新加载</button>}
  </div>;
}

function Diagnostics({ version, model }: {version:string; model:Model}) {
  const [feedback, setFeedback] = useState('');
  const report = useRef<HTMLPreElement>(null);
  const ua = navigator.userAgent;
  const platform = /Windows/.test(ua) ? 'Windows' : /Macintosh/.test(ua) ? 'macOS' : /Linux/.test(ua) ? 'Linux' : '未知平台';
  const runtime = /(?:Edg|Chrome|AppleWebKit)\/[\d.]+/g;
  const summary = [`DBSpoke ${version || (desktop ? '读取中' : '预览')}`, `${platform} · ${ua.match(runtime)?.at(-1) ?? '未知内核'}`,
    `内容区 ${innerWidth} × ${innerHeight} · 像素比 ${devicePixelRatio}`, `首版工作区 · 设置${model.error ? '读写异常' : model.saving ? '保存中' : model.ready ? '已就绪' : '读取中'}`].join('\n');
  return <section className="diagnostics">
    <div className="preference"><div>本机诊断</div>
      <button className="bordered" onClick={async () => {
        try { await navigator.clipboard.writeText(summary); setFeedback('已复制'); }
        catch {
          if (report.current) window.getSelection()?.selectAllChildren(report.current);
          setFeedback('请使用系统复制快捷键');
        }
      }}>复制诊断信息</button>
    </div>
    <pre ref={report} className="runtime-info" tabIndex={0}>{summary}</pre><span role="status">{feedback}</span>
  </section>;
}

function HistoryEntry({ revision }: { revision: number }) {
  const trigger = useRef<HTMLButtonElement>(null);
  const [historyModule, setHistoryModule] = useState<typeof import('./HistoryDialog')>();
  const [status, setStatus] = useState<'closed' | 'loading' | 'open' | 'failed'>('closed');
  const HistoryDialog = historyModule?.HistoryDialog;
  useEffect(() => {
    if (HistoryDialog && status === 'closed') trigger.current?.focus();
  }, [HistoryDialog, status]);
  async function open() {
    if (status === 'loading') return;
    if (!HistoryDialog) {
      setStatus('loading');
      try { setHistoryModule(await import('./HistoryDialog')); }
      catch { setStatus('failed'); return; }
    }
    setStatus('open');
  }
  return <div className="preference">
    <div>查询历史
      {status === 'failed' && <small className="error" role="alert">无法加载查询历史，请重试。</small>}
    </div>
    <button ref={trigger} data-settings-entry="history" className="bordered" disabled={!desktop}
      aria-disabled={status === 'loading'} onClick={open}>
      {status === 'loading' ? '正在打开…' : status === 'failed' ? '重试打开' : '管理历史'} <ArrowUpRight size={14}/>
    </button>
    {status === 'open' && HistoryDialog && createPortal(
      <HistoryDialog revision={revision} close={() => setStatus('closed')}/>,
      trigger.current?.closest('.workbench') ?? document.body)}
  </div>;
}

export function Settings({ initial, logo, model, close, historyRevision, mcp }: {
  initial: SettingsPage; logo: string; model: Model; close: () => void; historyRevision: number;
  mcp: McpProps;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [page, setPage] = useState(initial);
  const [text, setText] = useState('');
  const [modified, setModified] = useState(false);
  const [version, setVersion] = useState('');
  const startup = useStartupRegistration();
  const starting = startup.pending === 'write';
  const registered = Boolean(startup.status?.registered);
  const startupDisabled = Boolean(startup.pending || !startup.status);
  const systemDisabled = registered && !startup.status?.enabled;
  const [draft,setDraft] = useState<AgentDraft>({});
  const active = useRef<McpControl|null>(null);
  const changes = [draft.port !== undefined && '端口', draft.terms !== undefined && '敏感词'].filter(Boolean);
  const unsaved = changes.length ? 'MCP 设置未保存：' + changes.join('、') : '';
  // 离开 MCP 时卸载含密钥的界面，只保留设置草稿。
  useLayoutEffect(() => {
    mcp.exit.current = {
      reason: unsaved, get busy() { return starting || !!active.current?.busy; },
      navigate(next) {
        if (active.current) return active.current.navigate(next);
        mcp.location.current = next;
        setPage('agent'); setText(''); setModified(false);
      },
    };
    return () => { mcp.exit.current = null; };
  });
  async function dismiss() {
    if (starting || active.current?.busy) return;
    if (unsaved && !await confirmAction('放弃 MCP 草稿',unsaved,'放弃草稿')) return;
    dialog.current?.close();
    close();
  }
  const { value, update } = model;
  useEffect(() => {
    const node = dialog.current!;
    node.showModal();
    if (desktop) void getVersion().then(setVersion).catch(() => setVersion('版本读取失败'));
    return () => node.close();
  }, []);
  const search = text.trim().toLowerCase();
  const changed = ({ key }: Setting) => key === 'autoStart' ? registered : value[key] !== defaults[key];
  const terms = search.split(/\s+/);
  const matches = (s: string) => terms.every(term => s.toLowerCase().includes(term));
  const changedCount = entries.filter(changed).length;
  const visible = entries.filter(item => (!modified || changed(item)) && (search
    ? matches([pages[item.page][0], group(item), item.title, item.detail, item.options?.flat().join(' ')].join(' ')) : modified || item.page === page));
  const hasStartup = visible.some(item => item.key === 'autoStart');
  function reset(items: Setting[]) {
    const patch: Partial<Preferences> = {};
    for (const { key } of items) {
      if (key === 'autoStart') {
        if (registered) void startup.sync(false);
      } else {
        Object.assign(patch, { [key]: defaults[key] });
      }
    }
    update(patch);
    dialog.current?.querySelector<HTMLElement>(modified ? 'header input[type=checkbox]' : '#pref-' + items[0].key)?.focus();
  }
  const startupHint = startup.pending === 'read' ? '正在读取 Windows 启动项…' : starting ? '正在更新 Windows 启动项…'
    : startup.status?.notice || (systemDisabled ? 'Windows 已禁用此启动项。可在系统设置中重新启用，或恢复默认值移除启动项。' : undefined);
  function row(entry: Setting, index: number) {
    const { key, title, detail, options, page: category } = entry;
    const caption = group(entry);
    const disabled = key === 'autoStart' ? startupDisabled || systemDisabled
      : !model.ready || (key === 'silentAutoStart' && (startupDisabled || !startup.status?.enabled));
    const hint = key === 'autoStart' ? startupHint || detail
      : key === 'silentAutoStart' || key === 'alwaysShowTrayIcon' || key === 'backgroundReminder' ? detail
      : key === 'rememberRecent' && value.rememberRecent ? '关闭后清除最近连接列表' : undefined;
    const id = 'pref-' + key;
    return <Fragment key={key}>
      {!filtered && caption && (!index || group(visible[index-1]) !== caption) && <h3>{caption}</h3>}
      <div className="preference" data-changed={changed(entry) || undefined}>
        <label htmlFor={id}>{filtered && <span className="preference-category">{pages[category][0]}</span>}{title}
          {hint && <small id={id+'-hint'}>{hint}</small>}
        </label>
        {key === 'sidebarWidth' || key === 'resultsSize' ? <div className="range-option">
          <input type="range" aria-label={title} id={id} disabled={disabled} aria-valuetext={value[key] + (key === 'sidebarWidth' ? ' px' : '%')} min={key === 'sidebarWidth' ? 172 : 25} max={key === 'sidebarWidth' ? 420 : 70} value={value[key]} onChange={e => update({[key]: Number(e.target.value)})}/>
          <output>{value[key]}{key === 'sidebarWidth' ? ' px' : '%'}</output></div>
          : key !== 'autoStart' && options ? <select aria-label={title} id={id} disabled={disabled} value={String(value[key])} onChange={e => update({[key]: typeof value[key] === 'number' ? Number(e.target.value) : e.target.value})}>
            {options.map(([option, name]) => <option key={option} value={option}>{name}</option>)}</select>
          : <input id={id} aria-label={title} aria-describedby={hint ? id+'-hint' : undefined} type="checkbox" disabled={disabled}
              checked={key === 'autoStart' ? !!startup.status?.enabled : !!value[key]}
              onChange={e => key === 'autoStart' ? void startup.sync(e.target.checked) : update({[key]: e.target.checked})}/>}
        <button className="icon" title="恢复默认值" aria-label={'恢复默认值 '+title}
          disabled={!changed(entry) || (key === 'autoStart' ? startupDisabled : !model.ready)} onClick={() => reset([entry])}>
          <RotateCcw size={14}/>
        </button>
      </div>
    </Fragment>;
  }
  function show(section: SettingsPage, keywords: string) {
    return !modified && (search ? matches(pages[section][0] + keywords) : page === section);
  }
  const agent = show('agent', '客户端 密钥 接入接口 地址 全局默认权限 授权 分组 写入 确认 禁止 只读 调用记录 端口 检测 服务 权限变更 敏感词 跟随全局 Agent HTTP stdio');
  const privacy = show('privacy', '查询历史 保留 清空 记录');
  const about = show('about', '诊断 版本 许可');
  const filtered = Boolean(search || modified);
  function clearFilters() {
    setText('');
    setModified(false);
    dialog.current?.querySelector<HTMLInputElement>('header input[type=search]')?.focus();
  }
  useEffect(() => { dialog.current?.querySelector('article')?.scrollTo(0,0); }, [search, modified]);
  return <dialog className="settings" aria-labelledby="settings-heading" ref={dialog} onCancel={e => { e.preventDefault(); if (e.target === e.currentTarget) void dismiss(); }}>
    <header className="dialog-header"><h2 id="settings-heading">设置</h2>
      <label className="filter-box"><Search size={15}/><SearchInput autoFocus aria-label="搜索设置" placeholder="搜索设置" value={text}
        onKeyDown={event => {
          if (event.key !== 'ArrowDown') return;
          event.preventDefault();
          const selector = filtered ? 'article :is(input,select,button):enabled' : 'nav [aria-current]';
          dialog.current?.querySelector<HTMLElement>(selector)?.focus();
        }} onValueChange={value=>{if (!active.current?.busy) setText(value);}}/></label>
      <label className="check"><input type="checkbox" checked={modified} onChange={e => {if (!active.current?.busy) setModified(e.target.checked);}}/>仅已修改<span className="changed-count" aria-hidden="true">{changedCount}</span></label>
      <button className="icon" aria-label="关闭设置" disabled={starting} onClick={dismiss}><X size={16}/></button>
    </header>
    <div className="settings-layout">
      <nav aria-label="设置分类" onKeyDown={event => {
        if (isImeKey(event.nativeEvent) || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
        const buttons = [...event.currentTarget.querySelectorAll('button')];
        const index = buttons.indexOf(event.target as HTMLButtonElement);
        const next = {ArrowDown:index+1, ArrowUp:index-1, Home:0, End:buttons.length-1}[event.key];
        if (index < 0 || next === undefined) return;
        event.preventDefault();
        if (next < 0) dialog.current?.querySelector<HTMLInputElement>('header input[type=search]')?.focus();
        else buttons[next]?.focus();
      }}>{(Object.keys(pages) as SettingsPage[]).map(key => {
        const [label, Icon] = pages[key];
        return <button key={key} aria-current={page === key && !search && !modified ? 'page' : undefined} onClick={() => {if(active.current?.busy) return; setPage(key);setText('');setModified(false);}}><Icon size={16}/>{label}{key==='agent' && mcp.pending>0 && <b aria-label="待审批">{mcp.pending}</b>}</button>;
      })}</nav>
      <article key={page}>
        <h2>{search ? '搜索结果' : modified ? '已修改的设置' : pages[page][0]}</h2>
        <fieldset>{visible.map(row)}</fieldset>
        {agent && (desktop ? filtered ? <button className="bordered" onClick={()=>{setPage('agent');clearFilters();}}>MCP 权限与接入 <ArrowUpRight size={14}/></button> : <McpSettings {...mcp} exit={active} draft={draft} unsaved={unsaved} edit={value=>setDraft(old=>({...old,...value}))}/> : <p>请在桌面应用中设置本机 MCP。</p>)}
        {privacy && <HistoryEntry revision={historyRevision}/>}
        {about && <><div className="preference"><img width={62} height={62} src={logo} alt=""/><div>DBSpoke {version}<small>MITNC-1.0 · 保留品牌和商标权</small></div></div><Diagnostics version={version} model={model}/></>}
        {!visible.length && !agent && !privacy && !about && <div className="settings-empty"><span role="status">{modified ? '没有符合条件的已修改设置' : '没有找到相关设置'}</span><button onClick={clearFilters}>清除筛选</button></div>}
        {!filtered && visible.some(changed) && <button className="reset-page" disabled={!model.ready || (hasStartup && startupDisabled)} onClick={() => reset(visible)}><RotateCcw size={14}/>恢复本页默认设置</button>}
      </article>
    </div>
    {startup.failure && <div className="settings-error" role="alert"><span>{startup.failure.message}</span>
      <button onClick={() => void startup.sync(startup.failure?.target)}>{startup.failure.target === undefined ? '重试读取启动项' : '重试更改启动项'}</button>
    </div>}
    {(!agent || filtered) && unsaved && <div className="settings-error" role="status">{unsaved}<button onClick={()=>{setPage('agent');clearFilters();}}>查看草稿</button></div>}
    <SettingsFeedback model={model}/>
    <footer className="dialog-footer"><span role="status">{model.error ? '更改尚未保存' : !desktop ? '预览模式' : !model.ready ? '正在读取…' : model.saving || starting ? '正在保存…' : agent || startup.failure || unsaved ? '' : '已保存'}</span><span className="spacer"/><button className="primary" disabled={starting} onClick={dismiss}>完成</button></footer>
  </dialog>;
}
