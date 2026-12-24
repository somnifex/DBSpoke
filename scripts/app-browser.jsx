import { mockIPC, mockWindows } from '@tauri-apps/api/mocks';
import { emit, TauriEvent } from '@tauri-apps/api/event';
import { EditorView } from '@codemirror/view';

// 使用实际入口。仅替换桌面命令，保留原有事件、对话框、CodeMirror 及 CSS。
window.isTauri = true;
mockWindows('main');
const realtime = new URLSearchParams(location.search).has('realtime');
const timings = [];
const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
async function measure(label, selector, ready, repetitions, reset) {
  const samples = [];
  for (let i=0; i<repetitions; ++i) {
    await frame();
    const button = find(selector);
    const start = performance.now();
    button.click();
    for (let n=0; n<100 && !ready(); ++n) await frame();
    assert(ready(), label+'未显示');
    await frame();
    samples.push(performance.now()-start);
    await reset();
  }
  samples.sort((a,b)=>a-b);
  timings.push(`${label} ${samples.length} 次，中位 ${samples[Math.floor(samples.length/2)].toFixed(1)}，最大 ${samples.at(-1).toFixed(1)} ms`);
}
const profiles = ['A', 'B'].map(id => ({ id, groupId:null, name: id + ' · 数据源', sqlRevision: 'rev-' + id, fileDriver: 'sqlite',
  path: id + '.db', readOnly: false, network: id === 'A' ? { driver: 'influxdb', host: 'localhost', port: 8086,
    database: '工作台超长目标名称'.repeat(10), influx: { version: '2' } } : null }));
const grant = { writeGrants:[], source:'connection', configured:'query', ceiling:'query', write:'disabled', id: 'client', client:'client', name: '测试客户端', connection: 'A', objects: [{name: 'orders', fields: ['id'], query: false}] };
const rules = {revision:1,settings:{ceiling:'query',defaultAccess:'structure',overrides:{},paused:false}};
const globalRule = {client:null, kind:'global', id:'', visible:{mode:'all',groups:[],connections:[]}, operate:{mode:'all',groups:[],connections:[]}, read:'off',deny:false,byName:false,futureFields:false};
let dynamicRules = [globalRule], pendingTarget=true, failRules=false;
function dynamicSnapshot(items, pending) {
  const decisions = !issued ? [] : profiles.map(p=>{
    const hidden=items.some(r=>r.kind==='connection' && r.id===p.id && r.deny);
    const isolated=p.id==='B' && pending;
    const accessible=grants.some(g=>g.connection===p.id) && !pausedClient && !rules.settings.paused;
    const visible=!hidden && !isolated && (accessible || items.find(r=>r.kind==='global').read==='list') && !rules.settings.paused && !pausedClient;
    return {client:grant.client,connection:p.id,read:accessible?'query':visible?'list':'off',visible,connected:false,unknown:p.id==='A',
      source:accessible?'精确授权':'全局',reason:isolated?'目标待确认':hidden?'明确隐藏':'',verified:false};
  });
  return structuredClone({revision:rules.revision,rules:items,decisions});
}
const calls = [];
let listFailure = false;
let agentLoadFailure = true;
let issued = false, rotated = false, deferredSecret, holdSecret=false;
let expiredClient = false;
let pausedClient = false;
let changedAgentTarget = false;
let missingObject = false, recentFailures = 0, releaseAudit, finishClear, cleared = false;
let preferencesFailure = false;
let version = 0;
let transaction = false;
let failRollback = true;
let deferRollback = false, finishRollback;
let finishLoad;
let finishSave, failSave;
let finishExport, failExport, profileRefreshFailure = false;
const grants = [];
const scopePolicies = new Map();
const scopeKey = (client, type, id) => `${client}|${type}|${id}`;
const results = [{columns:['示例'], rows:[[{type:'text',value:'第一组'}]]}, {
  columns:['id','名称'], rows:Array.from({length:500},(_,n) => [{type:'integer',value:String(n)}, {type:'text',value:'行号-' + n}]),
}];
const page = (before, audit) => ({hasMore:!before, entries:Array.from({length:200},(_,n) => ({id:(before ?? 401)-1-n,
  ...(audit ? {grantId:'client',connection:null,operation:'list_connections',createdAt:1730010000,succeeded:true,elapsedMs:2}
    : {target:`测试连接 ${ (before ?? 401)-1-n }`,finishedAt:1730010000,status:'completed',elapsedMs:2,returnedRows:3})}))});
const adapter = {id:'influxdb', label: 'InfluxDB', agentStructure: true, agentQuery: true, queryCancellation: 'stopReading'};
mockIPC(async (cmd, args) => {
  calls.push([cmd,args]);
  switch (cmd) {
    case 'list_profiles': if (profileRefreshFailure) throw Error('读取连接失败'); return profiles.slice();
    case 'open_sql_file': return {name:'每日统计.sql',text:'SELECT 1; SELECT 2;'};
    case 'save_sql_file': return new Promise((resolve,reject) => { finishSave=resolve; failSave=reject; });
    case 'save_profile': {
      const saved = {...profiles.find(item => item.id === args.save.id), ...args.input, id:args.save.id, groupId:args.save.groupId};
      const index = profiles.findIndex(item => item.id === saved.id);
      if (index < 0) profiles.push(saved);
      else profiles[index] = saved;
      return saved;
    }
    case 'list_agent_groups': return [{id:'team',name:'研发',revision:0,connections:1}];
    case 'list_adapters': return [adapter, { id: 'sqlite', label: 'SQLite', agentStructure: true, agentQuery: true }];
    case 'list_schema_objects': return [];
    case 'load_preferences': {
      const saved = { revision: version, preferences: { ...(await import('../src/preferences')).defaults, sidebarWidth: 420,
        labels:{A:{group:'',environment:'生产',favorite:false}} } };
      return new Promise((resolve,reject) => { finishLoad = () => count('load_preferences') === 1 ? reject(Error('设置暂时不可用')) : resolve(saved); });
    }
    case 'list_agent_audit':
      if (args.filter.search==='延迟') return new Promise(resolve => {releaseAudit=()=>resolve({entries:[],hasMore:false});});
      if (cleared && !args.filter.changes) return {entries:[],hasMore:false};
      return page(args.before, true);
    case 'clear_agent_audit': return new Promise(resolve => {finishClear=()=>{cleared=true;resolve();};});
    case 'list_query_history': return page(args.before, false);
    case 'query_history_enabled': return true;
    case 'save_preferences':
      if (preferencesFailure) throw Error('设置文件暂时不可用');
      if (args.revision !== version) throw Error('版本错误');
      return ++version;
    case 'plugin:app|version': return 'test';
    case 'run_query': return {result:{ Ok: { results, elapsedMs: 14 } }, history: 'disabled', inTransaction: transaction };
    case 'export_csv': return new Promise((resolve,reject) => { finishExport=resolve; failExport=reject; });
    case 'close_query_tab':
      if (deferRollback) return new Promise(resolve => { finishRollback=resolve; });
      if (failRollback) throw Error('回滚结果未知'); return;
    case 'desktop_status': return 'disconnected';
    case 'startup_status': return {registered:false,enabled:false,notice:null};
    case 'configure_tray': case 'background_window': case 'restore_window': return;
    case 'plugin:window|destroy': return;
    case 'agent_endpoint': return 'C:/test/dbspoke-mcp.exe';
    case 'agent_http_status':
      if (agentLoadFailure) throw Error('接口暂不可用');
      return {enabled:true,running:true,port:18765,endpoint:'http://127.0.0.1:18765/mcp',error:null,checked:args.check};
    case 'configure_agent_http': {
      if (args.port === 18888) throw Error('端口已被占用');
      const port = args.port || 18765;
      return {enabled:args.enabled,running:args.enabled,port,endpoint:args.enabled?`http://127.0.0.1:${port}/mcp`:null,error:null,checked:false};
    }
    case 'agent_rules':
      if(failRules) throw Error('判定暂不可用');
      return dynamicSnapshot(dynamicRules,pendingTarget);
    case 'change_agent_rule': {
      const {rule,revision,apply}=args;
      if (revision!==rules.revision) throw Error('权限或目标已变化，请刷新后重新预览');
      const items=dynamicRules.filter(r=>r.client!==rule.client || r.kind!==rule.kind || r.id!==rule.id);
      items.push({...rule,confirmTarget:false});
      const pending=pendingTarget && !rule.confirmTarget;
      if (apply) {dynamicRules=items;pendingTarget=pending;rules.revision++;}
      return dynamicSnapshot(items,pending);
    }
    case 'agent_policy': return structuredClone({...rules,stateRevision:rules.revision});
    case 'agent_scope_policy': {
      const {client,scopeType,scopeId}=args;
      const parentSettings={...rules.settings,write:rules.settings.write??'confirm',overrides:{...rules.settings.overrides}};
      const globalLevel=scopeType==='connection' ? parentSettings.overrides[scopeId] : undefined;
      if(globalLevel) {
        parentSettings.defaultAccess=globalLevel;
        parentSettings.ceiling=['deny','structure','query'][Math.min(['deny','structure','query'].indexOf(parentSettings.ceiling),['deny','structure','query'].indexOf(globalLevel))];
      }
      const saved=scopePolicies.get(scopeKey(client,scopeType,scopeId));
      return {settings:saved?.settings ?? parentSettings,parentSettings,revision:saved?.revision ?? 0,
        followsParent:saved?.followsParent ?? true,parentRevision:rules.revision,parentScopeId:'global'};
    }
    case 'change_agent_scope_policy': {
      const {client,scopeType,scopeId,update}=args;
      if(update.parentRevision!==rules.revision) throw Error('上级策略版本错误');
      const key=scopeKey(client,scopeType,scopeId), previous=scopePolicies.get(key);
      if((previous?.revision ?? 0)!==update.revision) throw Error('策略版本错误');
      scopePolicies.set(key,{settings:update.settings,followsParent:update.followsParent,revision:update.revision+1});
      if(scopeType==='connection' && !update.followsParent && update.settings.defaultAccess==='deny') {
        for(let index=grants.length-1;index>=0;index--) if(grants[index].connection===scopeId) grants.splice(index,1);
      }
      rules.revision++;
      return update.revision+1;
    }
    case 'change_agent_policy':
      if (args.revision!==rules.revision) throw Error('策略已被其他窗口更新');
      if (args.apply) { rules.revision++; rules.settings=args.settings; }
      return grants.map(g=>({client:g.client,connection:g.connection,action:'暂停访问',objects:['orders']}));
    case 'change_connection_rule': {
      const {connection,rule,target}=args;
      if (rule.revision!==rules.revision || target!=='rev-'+connection) throw Error('连接版本错误');
      const impacts=grants.filter(g=>g.connection===connection && rule.access==='deny').map(g=>({client:g.client,connection,action:'撤销授权',objects:['orders']}));
      if (args.apply) {
        rules.revision++;
        if (!rule.access) delete rules.settings.overrides[connection]; else rules.settings.overrides[connection]=rule.access;
        if (impacts.length) grants.splice(grants.findIndex(g=>g.connection===connection),1);
      }
      return impacts;
    }
    case 'issue_agent_key': issued=true;listFailure=true;rules.revision++;return {id:grant.client};
    case 'reveal_agent_key':
    case 'check_agent_key':
      if (!issued || args.id!==grant.client || args.generation!==count('pair_agent')+count('manage_agent_client')) throw Error('密钥已变更');
      if (cmd==='check_agent_key') { if(pausedClient || expiredClient) throw Error('密钥不可用'); return; }
      if (holdSecret) return new Promise(resolve=>{deferredSecret=resolve;});
      return rotated?'test-reset':'test-only';
    case 'list_agent_clients': {
      const connectionDefaults=profiles.filter(p=>scopePolicies.get(scopeKey(grant.client,'connection',p.id))?.followsParent===false).length;
      return issued ? [{id:grant.client,name:grant.name,note:'',lastSuccess:null,generation:count('pair_agent')+count('manage_agent_client'),
        globalDefaults:profiles.length-connectionDefaults,groupDefaults:0,connectionDefaults,
        expiresAt:expiredClient ? 1 : null,lastUsed:null,paused:pausedClient,recentFailures}] : [];
    }
    case 'manage_agent_client':
      if (args.id!==grant.client || !['pause','resume','rotate'].includes(args.action)) throw Error('未预期的密钥操作');
      rules.revision++;
      if (args.action==='rotate') {rotated=true;return;}
      pausedClient=args.action==='pause';return null;
    case 'list_agent_profiles': return profiles.map(item=>({...item,adapter:item.id==='A'?adapter:{id:'sqlite',label:'SQLite',agentStructure:true,agentQuery:true},revision:changedAgentTarget && item.id==='A'?'new-A':item.sqlRevision}));
    case 'sqlite_agent_write_columns': return [{name:'id',type:'INTEGER',nullable:false,primaryKey:true,writable:true},{name:'name',type:'TEXT',nullable:true,primaryKey:false,writable:true}];
    case 'list_agent_grants': if (listFailure) throw Error('列表暂时不可用'); else return grants.slice();
    case 'list_objects': return [missingObject ? [] : [{name:'orders',kind:'table',schema:null}],args.revision];
    case 'describe_sql_object':
    case 'describe_object': return [{name:'id'},{name:'name'}];
    case 'pair_agent': {
      const {connection,options,objects}=args;
      const update=options.scopePolicy;
      const key=scopeKey(options.client,'connection',connection), previous=scopePolicies.get(key);
      if(options.client!==grant.client || (previous?.revision ?? 0)!==update.revision || update.parentRevision!==rules.revision) throw Error('授权密钥或策略版本错误');
      const item={...grant,connection,id:connection==='A'?grant.id:'extra',objects,effective:'query',expiresAt:options.grantExpiresAt,
        pageLimit:options.pageLimit,pageKib:options.pageKib,timeoutSeconds:options.timeoutSeconds};
      if (options.replace) grants.splice(grants.findIndex(g=>g.id===options.replace),1);
      grants.push(item);rules.revision++;
      scopePolicies.set(key,{settings:update.settings,followsParent:update.followsParent,revision:update.revision+1});
      rules.revision++;
      return;
    }
    case 'revoke_agent': grants.splice(grants.findIndex(g=>g.id===args.id),1);rules.revision++;return;
    default: throw Error('未预期的调用 ' + cmd);
  }
}, { shouldMockEvents: true });
const find = s => document.querySelector(s);
const tick = () => new Promise(resolve => setTimeout(resolve, 20));
const assert = (ok, msg) => { if (!ok) throw Error(msg); };
async function wait(fn, msg) {
  for (let i=0; i<80; ++i) { const result = fn(); if (result) return result; await tick(); }
  throw Error(msg);
}
async function click(selector) {
  const element = await wait(() => find(selector), '找不到 ' + selector);
  assert(!element.disabled, '操作不可用 ' + selector);
  element.focus(); element.click(); await tick();
}
async function set(element, value) {
  Object.getOwnPropertyDescriptor(Object.getPrototypeOf(element), 'value').set.call(element, value);
  element.dispatchEvent(new Event(element.tagName === 'SELECT' ? 'change' : 'input', {bubbles:true})); await tick();
}
const escape = async () => {
  [...document.querySelectorAll('dialog[open]')].at(-1).dispatchEvent(new Event('cancel',{cancelable:true})); await tick();
};
const count = cmd => calls.filter(([name]) => name === cmd).length;
const requestExit = async () => { await emit(TauriEvent.WINDOW_CLOSE_REQUESTED); await tick(); };
const runKey = /Mac/.test(navigator.platform) ? {metaKey:true} : {ctrlKey:true};
async function editorEnter(view, options) {
  const event = new KeyboardEvent('keydown', {key:'Enter',code:'Enter',bubbles:true,cancelable:true,...options});
  view.contentDOM.dispatchEvent(event);
  await tick();
  return event.defaultPrevented;
}
async function checkRunShortcut(view) {
  const original = view.state.doc.toString();
  view.focus();
  for (const ime of [{isComposing:true}, {keyCode:229}]) {
    assert(!await editorEnter(view,ime) && view.state.doc.toString() === original, '选词回车插入了换行');
    assert(!await editorEnter(view,{...runKey,...ime}), '编辑器拦截了输入法选词');
    window.dispatchEvent(new KeyboardEvent('keydown',{key:',',ctrlKey:true,...ime,bubbles:true})); await tick();
  }
  assert(!count('run_query') && !find('.settings'), '输入法组字时触发工作台快捷键');
  // 部分按键只有组字周期信号，不能依赖首个字符变化或单次按键的标记。
  const compose = type => view.contentDOM.dispatchEvent(new CompositionEvent(type, {bubbles:true}));
  for (const keys of [runKey, {}, {...runKey,repeat:true}]) {
    compose('compositionstart');
    assert(view.compositionStarted && !view.composing, '未覆盖组字开始且正文未变化的时段');
    const consumed = await editorEnter(view,keys);
    assert(!count('run_query') && !consumed && view.compositionStarted && view.state.doc.toString() === original,
      '选词回车误执行、中断组字或改变正文');
    compose('compositionend');
  }
  compose('compositionstart');
  for (const key of ['s','o','p',',']) {
    view.contentDOM.dispatchEvent(new KeyboardEvent('keydown',{key,...runKey,bubbles:true,cancelable:true}));
    await tick();
    assert(!count('save_sql_file') && !count('open_sql_file') && !find('dialog[open]'), '组字期间触发工作台快捷键 '+key);
    assert(view.compositionStarted, '快捷键中断组字 '+key);
  }
  assert(!find('.query-toolbar .primary').disabled && !find('[aria-label="另存为 SQL 文件"]').disabled, '运行或另存按钮不可用');
  find('.query-toolbar .primary').click();
  find('[aria-label="另存为 SQL 文件"]').click();
  await tick();
  assert(!count('run_query') && !count('save_sql_file'), '组字期间提交了编辑器原文');
  compose('compositionend');
  await editorEnter(view,runKey);
  await wait(() => find('.result-grid') && !find('.query-toolbar .primary').disabled, '首次执行未完成');
  for (let i=0; i<2; i++) {
    const consumed = await editorEnter(view,{...runKey,repeat:true});
    assert(count('run_query') === 1 && consumed && view.state.doc.toString() === original, '按住执行快捷键后重复执行或改动了原文');
  }
  for (const cancel of [escape, () => click('.confirm-action button:first-child')]) {
    await requestExit();
    assert(document.activeElement.textContent === '取消', '退出确认未默认取消');
    await cancel();
    const save = '[aria-label="另存为 SQL 文件"]';
    const rect = find(save).getBoundingClientRect();
    assert(document.elementFromPoint(rect.x + rect.width/2, rect.y + rect.height/2)?.closest('button') === find(save), '另存按钮被遮挡');
    const before = count('save_sql_file');
    await click(save);
    assert(count('save_sql_file') === before+1 && calls.filter(([name]) => name === 'save_sql_file').at(-1)[1].text === original, '另存提交次数或内容有误');
    finishSave(null); await tick();
    assert(!find('.confirm-action') && !count('plugin:window|destroy') && count('run_query') === 1 && find('.result-grid')
      && view.state.doc.toString() === original && find('.file-state').textContent.includes('未保存'), '取消退出或另存导致草稿、结果或执行次数改变');
  }
}
async function checkResults() {
  const pager = '.result-pager select';
  async function chooseResult(value) {
    // 先聚焦选择器，避免切换时移除仍有焦点的筛选框，导致浏览器重置编辑器选区。
    const select = find(pager);
    select.focus();
    assert(document.activeElement === select, '未聚焦结果集选择器');
    await set(select, value);
  }
  const rangeButton = '.export-selection';
  await chooseResult('1');
  await click('[aria-label="本地筛选和显示列"]');
  await set(find('.result-filters input[type=search]'),'行号-');
  await click('.column-checks input');
  const grid = find('.result-grid');
  grid.focus(); await tick();
  grid.dispatchEvent(new KeyboardEvent('keydown',{key:'End',ctrlKey:true,shiftKey:true,bubbles:true}));
  // 无头虚拟时钟可能只推进定时器，滚动事件要等下一帧。核对实际位置后交给网格监听器。
  assert(grid.scrollTop > 1000 && grid.scrollHeight - grid.scrollTop <= grid.clientHeight + 1,'快捷键没有滚到末行');
  if (!realtime) grid.dispatchEvent(new Event('scroll'));
  await wait(() => find('[data-active]')?.textContent === '行号-499','未抵达最后一行');
  const top = grid.scrollTop;
  assert(top > 1000 && grid.ariaColCount === '1', '滚动或列隐藏未生效');
  const filter = find('.result-filters input');
  filter.focus();
  filter.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
  await set(filter, '行号-wu');
  assert(find('[data-active]')?.textContent === '行号-499' && grid.scrollTop === top, '组字时清空了网格选区或滚动位置');
  await set(filter, '行号-');
  filter.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true })); await tick();
  assert(find('[data-active]')?.textContent === '行号-499' && grid.scrollTop === top, '取消组字后选区或滚动位置丢失');
  await chooseResult('0');
  assert(find('.result-grid').ariaColCount === '1' && !find('.result-filters'), '不同结果集共用筛选');
  await chooseResult('1');
  await wait(() => find('[data-active]')?.textContent === '行号-499','切换结果集后选区或滚动丢失');
  await click(rangeButton);
  assert(find('.export').disabled && find('.query-toolbar .primary').disabled, '导出中可重复执行');
  await click('.title-actions button:last-child');
  assert(!find('.result-grid') && find('.tab button:last-child').disabled, '后台导出未保护原标签或泄漏结果');
  await requestExit();
  assert(!find('.confirm-action') && find('.workspace-notice')?.textContent.includes('导出') && !count('plugin:window|destroy'), '导出时允许退出');
  await click('[aria-label="关闭提示"]');
  finishExport(true); await tick();
  assert(count('export_csv') === 1 && !find('.tab button:last-child').disabled && !find('.results').textContent.includes('已导出'), '导出回执串到其他标签');
  await click('.tab button');
  await wait(() => find('[data-active]')?.textContent === '行号-499','切换标签后未恢复选区或滚动位置');
  assert(find(pager).value === '1' && find('.result-filters input').value === '行号-' && !find('.column-checks input').checked, '切换标签后结果设置丢失');
  assert(Math.abs(find('.result-grid').scrollTop-top) < 80 && find('.results').textContent.includes('已导出选区 500 行 × 1 列'), '未还原滚动或选区导出回执');
  await click('.export'); await click('.export-dialog .primary'); await click('.tab:nth-child(2) button');
  failExport(Error('写入失败')); await tick(); await click('.tab button');
  assert(find('.results [role=alert]')?.textContent.includes('写入失败') && !find('.export').disabled, '后台导出错误未送达原标签');
  await click('.export'); await click('.export-dialog .primary'); finishExport(false); await tick();
  assert(!find('.results [role=alert]') && !find('.results').textContent.includes('已导出'), '取消导出报告成功');
  await click('.tab:nth-child(2) button');
  await click('[aria-label="设置"]');
  await set(find('[aria-label="搜索设置"]'),'数据行密度');
  await set(find('#pref-density'),'comfortable'); await escape();
  await click('.tab button');
  await wait(() => find('[data-active]')?.textContent === '行号-499', '后台标签修改行高后未恢复末行');
  const restored = find('.result-grid');
  assert(restored.scrollHeight - restored.scrollTop <= restored.clientHeight + 1 && restored.scrollTop > top + 1000, '密度变化后末行未滚入视野');
  await click('[aria-label="设置"]'); await click('.settings .dialog-header input[type=checkbox]');
  await click('[aria-label="恢复默认值 数据行密度"]');
  assert(!find('#pref-density'), '恢复默认值后仍显示在已修改设置中'); await escape();
  if (realtime) {
    await measure('展开设置','[aria-label="设置"]', () => find('.settings[open] #pref-sidebarWidth'),10,escape);
    await measure('收起侧栏','[aria-label="连接与对象侧栏"]', () => find('aside.sidebar').hidden,10, () => click('[aria-label="连接与对象侧栏"]'));
    await click('.tab:nth-child(2) button');
    await measure('切回第 500 行','.tab button', () => find('[data-active]')?.textContent === '行号-499',10, () => click('.tab:nth-child(2) button'));
    await click('.tab button');
    await measure('导出范围反馈','.export', () => find('.export-dialog[open]'),10, () => click('.export-dialog button[type=button]'));
  }
  const view = EditorView.findFromDOM(find('.cm-content'));
  view.focus();
  await editorEnter(view,runKey);
  assert(count('run_query') === 2, '再次主动按下执行快捷键未执行一次');
  assert(find(pager).value === '0' && !find('.result-filters') && !find('[data-active]'), '重新执行后沿用了旧结果选区或筛选');
  await chooseResult('1');
  assert(find('.result-grid').ariaColCount === '2' && !find('.result-filters'), '第二个新结果集仍沿用隐藏列');
}
async function checkPaging(cmd) {
  const footer = cmd==='list_agent_audit' ? '.mc-audit .dialog-footer' : '.history-dialog .dialog-footer';
  const next = footer+' button:nth-last-child(2)';
  await wait(() => find('.history-table tbody tr'), '未加载记录');
  assert(document.querySelectorAll('.history-table tbody tr').length === 200, '每页条数错误');
  await click(next);
  assert(calls.filter(([name])=>name===cmd).at(-1)[1].before === 201 && find(next).disabled, '整页末尾仍有下一页或分页游标错误');
  if (cmd === 'list_query_history') {
    const filter = find('.history-dialog input[type=search]');
    const reads = count(cmd);
    filter.focus();
    filter.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
    await set(filter, 'ce'); await set(filter, '测试');
    assert(count(cmd) === reads && find(next).disabled, '查询历史按未确认的拼音读取或重置了分页');
    filter.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true, data: '测试' }));
    await wait(() => !find(next).disabled, '历史搜索选词后未回到首页');
    const request = calls.filter(([name]) => name === cmd).at(-1)[1];
    assert(count(cmd) === reads + 1 && request.search === '测试' && !request.before, '历史搜索选词重复请求或关键词错误');
    await click(next);
  }
  await click(footer+' button:nth-last-child(4)');
  assert(!find(next).disabled && find(footer).textContent.includes('第 1 页'), '未返回首页');
  if (cmd === 'list_agent_audit') {
    await click('.mc-audit .dialog-footer .danger'); await click('.confirm-action .danger');
    const switchView = find('.audit-filters .access-choices button:nth-child(2)');
    const reads = count(cmd);
    assert(switchView.matches(':disabled') && find('[aria-label="按时间筛选"]').matches(':disabled'), '清空期间仍允许筛选');
    switchView.click(); await tick();
    assert(count(cmd) === reads && count('clear_agent_audit') === 1, '清空期间发起并发读取');
    finishClear(); await tick();
    assert(!find('.history-table') && !switchView.matches(':disabled') && find(next).disabled, '清空后仍显示旧记录');
    await click('.audit-filters .access-choices button:nth-child(2)');
    assert(find('.history-table'), '清空调用记录影响了权限变更');
    cleared=false;
  } else await escape();
}
async function checkAuditRange() {
  const last=()=>calls.filter(([name])=>name==='list_agent_audit').at(-1)[1].filter;
  const range='[aria-label="按时间筛选"]';
  await wait(()=>find(range),'缺少时间筛选');
  await set(find(range),'custom');
  const [start,end]=document.querySelectorAll('.audit-dates input');
  await set(start,'2026-12-17'); await set(end,'2026-12-16');
  assert(find('.mc-audit [role=alert]') && !find('.history-table'),'错误日期仍展示结果');
  await set(end,'2026-12-17');
  const expected=Date.parse('2026-12-17T00:00:00')/1000;
  assert(last().start===expected && last().end===Date.parse('2026-12-18T00:00:00')/1000,'未按本地日期查询');
  await click('.audit-filters .access-choices button:nth-child(2)');
  assert(last().changes && last().start===expected,'切换权限变更丢失日期');
  await set(find('[aria-label="搜索记录"]'),'延迟'); await click('.audit-filters button[type=submit]');
  await click('.audit-filters > button:last-child'); releaseAudit(); await tick();
  assert(find('.history-table') && !last().search && !last().start && !last().end,'清除筛选被迟到结果覆盖');
  await click('.audit-filters .access-choices button');
}
async function checkTemplates() {
  await click('.grant-limits summary');
  const input = find('.grant-templates input');
  const [rows,kib,seconds]=document.querySelectorAll('.grant-controls input[type=number]');
  await set(input,'长'.repeat(41));
  assert(find('.save-template').disabled && find('.grant-templates [role=alert]').textContent.includes('40'), '超长模板名称没有提示');
  await set(input,'对账');await set(kib,'257');await set(seconds,'31');
  assert(find('.save-template').disabled && find('.agent-dialog [type=submit]').disabled,'限额无效仍允许保存');
  await set(kib,'8');await set(seconds,'5');await set(rows,'12');
  preferencesFailure=true;
  const enter = new KeyboardEvent('keydown',{key:'Enter',bubbles:true,cancelable:true});
  input.dispatchEvent(enter); await tick();
  assert(enter.defaultPrevented && !find('.confirm-action'), '模板名回车提交了授权');
  assert(find('.grant-templates [role=alert]') && !count('pair_agent'),'模板失败未提示或提前授权');
  preferencesFailure=false;await click('.grant-templates [role=alert] button');
  const stored=calls.filter(([name])=>name==='save_preferences').at(-1)[1].preferences.grantTemplates[0];
  assert(Object.keys(stored).sort().join(',')==='durationSeconds,name,pageKib,pageLimit,timeoutSeconds','模板包含多余信息');
  await set(input,'对账');assert(find('.save-template').disabled,'同名模板可重复保存'); await set(input,'');
  await set(rows,'5');await set(kib,'2');await set(seconds,'3');await click('.apply-template');
  assert(rows.value==='5' && kib.value==='2' && seconds.value==='3','套用模板放宽手工草稿');
  await set(rows,'60');await set(kib,'128');await set(seconds,'30');await click('.apply-template');
  assert(rows.value==='12' && kib.value==='8' && seconds.value==='5' && !count('pair_agent'),'模板未正确填入或立即授权');
  await click('.delete-template');await escape();assert(find('.apply-template'),'取消删除模板后模板消失');
  await click('.delete-template');await click('.confirm-action .danger');
  assert(!find('.apply-template') && kib.value==='8','删除模板影响草稿');
  version++; await set(input,'冲突'); await click('.save-template');
  assert(find('.grant-templates .settings-error').textContent.includes('版本错误'),'模板版本冲突未反馈');
  await click('.grant-templates .settings-error button:last-child'); await escape();
  assert(find('.apply-template'),'取消重读丢失模板');
  await click('.grant-templates .settings-error button:last-child'); await click('.confirm-action .danger');
  finishLoad(); await tick();
  assert(!find('.apply-template') && !find('.grant-templates .settings-error') && kib.value==='8' && rows.value==='12' && !count('pair_agent'),'重读覆盖草稿或遗留未保存模板');
  const pane=find('.agent-dialog .dialog-fields');assert(pane.scrollWidth<=pane.clientWidth,'常用模板横向溢出');
}
async function checkMcpCopy(key) {
  const field = label => find(`.mc-config [aria-label="${label}"]`);
  const selected = node => document.activeElement===node && node.selectionStart===0 && node.selectionEnd===node.value.length;
  const status = key.closest('.mc-secret');
  let rejectCopy, attempts=0;
  const clipboard = {writeText: () => new Promise((_,reject) => {attempts++;rejectCopy=reject;})};
  Object.defineProperty(navigator,'clipboard',{configurable:true,value:clipboard});
  try {
    await click('.mc-config .mc-copy');
    await click('.mc-config .mc-copy');
    assert(attempts===1 && key.type==='password','等待剪贴板时重复写入或显示密钥');
    rejectCopy(Error('剪贴板拒绝 test-only'));await tick();
    assert(key.type==='password' && field('显示密钥') && status.textContent.includes('显示密钥') && !status.textContent.includes('test-only'),'复制失败意外显示密钥或缺少恢复提示');
    assert(document.activeElement===find('.mc-config .mc-copy'),'复制失败后焦点丢失');
    await click('.mc-config [aria-label="显示密钥"]');
    await wait(()=>key.type==='text' && selected(key),'用户显示密钥后未选中完整内容');
    clipboard.writeText = async () => {throw Error('拒绝复制');};
    await click('.mc-config .mc-copy');
    await wait(()=>selected(key),'明文复制失败后未恢复选择');
    await click('.mc-config [aria-label="隐藏密钥"]');
    assert(key.type==='password' && !status.textContent.includes('已选中'),'重新隐藏后仍提示复制明文');
    await click('.mc-config [aria-label="复制接入接口"]');
    await wait(()=>selected(field('接入接口')),'接口复制失败未选中地址');
    let copied;
    clipboard.writeText = async text => {copied=text;};
    await click('.mc-config .mc-copy');
    assert(copied==='test-only' && key.type==='password' && status.textContent.includes('已复制'),'重新复制密钥未成功或泄露明文');
    await click('.mc-config .mc-copy');
    assert(copied==='test-only' && count('reveal_agent_key')===5, '再次复制未重新读取');
    holdSecret=true;
    await click('.mc-config [aria-label="显示密钥"]');
    window.dispatchEvent(new Event('blur'));
    deferredSecret('test-only'); holdSecret=false; await tick();
    assert(!key.value.includes('test-only') && key.type==='password','失焦后迟到的原文仍显示');
    await click('.mc-config [aria-label="复制接入接口"]');
    assert(copied===field('接入接口').value && key.type==='password','复制地址与密钥互相影响');
  } finally { delete navigator.clipboard; }
}
const nav = {keys:'.mc-nav button:nth-of-type(1)',connections:'.mc-nav button:nth-of-type(2)',
  activity:'.mc-nav button:nth-of-type(4)',settings:'.mc-nav button:nth-of-type(5)'};
async function checkDynamicRules() {
  const confirm='.confirm-action button.danger', apply='.mc-rule-form + footer .primary';
  const global='[data-rules=global]', visible='[aria-label="可见范围"]', operate='[aria-label="操作范围"]', read='[aria-label="读取预设"]';
  const last=()=>calls.filter(([cmd])=>cmd==='change_agent_rule').at(-1)[1];
  const theme=document.documentElement.dataset.theme;
  document.documentElement.dataset.theme=innerWidth<900?'dark':'light';
  await click(global);
  assert(find(read).value==='off' && find(visible).value==='all' && find(operate).value==='all','全局规则初始状态错误');
  await set(find(operate),'connected');await set(find(read),'list');await click(apply);
  assert(!last().apply && !grants.length && find('.confirm-action').textContent.includes('生产环境') && document.activeElement.textContent==='取消','动态预览缺少生产环境提醒或提前应用');
  rules.revision++;await click(confirm);
  assert(find('.mc-rule-form [role=alert]') && find(read).value==='list' && find(operate).value==='connected','过期提交仍成功或丢失草稿');
  failRules=true;await click('.mc-rule-form [role=alert] button');await click(confirm);
  assert(find(read)?.value==='list','重读失败时丢失动态草稿');failRules=false;
  await click('.mc-rule-form [role=alert] button');await click(confirm);await click(global);
  await set(find(read),'list');await set(find(operate),'connected');await click(apply);await click(confirm);
  assert(last().apply && last().rule.client===null && last().rule.kind==='global' && !grants.length,'动态默认误生成精确授权');
  await click(nav.keys);await click('.mc-name');
  assert(find('.mc-decisions').textContent.includes('桌面状态未知') && find('.mc-decisions').textContent.includes('目标待确认'),'未知桌面状态误报离线或未提示隔离');
  await click('.mc-decisions button[aria-pressed]');
  assert(find('.mc-decisions').textContent.includes('A · 数据源') && !find('.mc-decisions').textContent.includes('B · 数据源'),'模拟密钥显示了隔离目标');
  await click('.mc-decisions button[aria-pressed]');await click('[data-rules=key]');
  await set(find(visible),'selected');assert(find(apply).disabled,'空选择仍允许应用');
  await click('.mc-rule-picks input');await set(find(read),'query');
  const fields=find('.mc-rule-form');
  assert(fields.scrollWidth<=fields.clientWidth && !find('.mc-rule-form > .check input').checked,'规则表单横向溢出或按名称风险被自动确认');
  await click('.mc-rule-form > .check input');await click(apply);
  assert(last().rule.kind==='key' && last().rule.visible.groups[0]==='team' && last().rule.operate===null && last().rule.byName && !last().rule.futureFields,'分组选择或字段确认与草稿不符');
  await escape();await escape();await click(confirm);
  await click('[data-connection-rule=B]');await click('.mc-rule-form > .check input');await click('.mc-rule-form button.bordered');await click(apply);
  assert(last().rule.client===grant.client && last().rule.id==='B' && last().rule.deny && !last().rule.read,'恢复跟随解除了密钥隐藏');
  await escape();await escape();await click(confirm);
  await click(nav.connections);await click('.mc-tree [title="B · 数据源"]');await click('[data-rules=resource]');
  await click('.mc-rule-form .mcp-risk input');await click(apply);
  assert(find('.mc-rule-form').textContent.includes('B.db') && last().rule.confirmTarget && last().rule.client===null && pendingTarget,'目标预览未展示实际地址或已修改隔离状态');await click(confirm);
  assert(!pendingTarget && find('.mc-decisions').textContent.includes(grant.name),'目标确认后资源反查失败');
  await click('[data-rules=resource]');await click('.mc-rule-form .check input');await click(apply);
  assert(last().rule.deny && last().rule.client===null && last().rule.kind==='connection' && !last().rule.read && !last().apply,'资源否决误绑定密钥或提前保存');
  await click(confirm);assert(find('.mc-rule-summary').textContent.includes('已禁用'),'未显示资源禁用');
  await click('[data-rules=resource]');await click('.mc-rule-form .check input');await click(apply);await click(confirm);
  await click('.mc-heading .access-choices button:last-child');await set(find('[aria-label="分组权限密钥"]'),grant.client);
  await click('[data-rules=group]');await set(find(operate),'none');await click(apply);
  assert(last().rule.kind==='group' && last().rule.client===grant.client && last().rule.id==='team' && last().rule.operate.mode==='none','分组与密钥未隔离');
  await escape();await escape();await click(confirm);
  await click(nav.settings);await click(global);await set(find(read),'off');await set(find(operate),'all');await click(apply);await click(confirm);
  document.documentElement.dataset.theme=theme;
}
async function checkMcpDrafts() {
  const port = '[aria-label="本机端口"]', terms = '[aria-label="附加高风险词"]';
  const confirm = '.confirm-action button.danger';
  const apply = '.mcp-settings input[aria-label="本机端口"] + button';
  const previous = count('configure_agent_http');
  await set(find(port), '18888');
  await set(find(terms), '电话，工号');
  const group = '[aria-label=新分组名称]';
  await click(nav.connections);await click('.mc-heading .access-choices button:last-child');
  await set(find(group), '分析组');
  await click(nav.keys);
  await requestExit();
  const message = find('.confirm-action')?.textContent ?? '';
  assert(['端口','敏感词','新分组名称'].every(label => message.includes(label)) && document.activeElement.textContent==='取消', '关闭未保护全部 MCP 草稿：' + message);
  await escape();
  await click(nav.connections);await click('.mc-heading .access-choices button:last-child');
  assert(find(group).value==='分析组','分组草稿丢失');
  await set(find(group),'');await click(nav.settings);
  assert(find(port).checkVisibility() && find(terms).checkVisibility(), '未展开有草稿的高级选项');
  assert(find(port).value==='18888' && find(terms).value==='电话，工号' && count('configure_agent_http')===previous, '切换设置覆盖草稿或提前写入');
  await click(apply); await click(confirm);
  assert(find('.service-line [role=alert]')?.textContent.includes('端口已被占用') && find(port).value==='18888' && find('[aria-label="接入接口"]').value.includes('18765'), '端口冲突丢失草稿或当前接口');
  for (const invalid of ['12','65536','0','2e3','-']) {
    await set(find(port),invalid);
    assert(find(apply).disabled && find('#port-error')?.innerText.includes('65535'), '无效端口可以提交或缺少反馈');
  }
  assert(count('configure_agent_http')===previous+1, '无效端口被提交');
  await set(find(port),'');
  assert(!find(apply).disabled && find(port).value==='', '未保留端口留空自动选择');
  await click(apply+' + button');
  assert(find(port).value==='18765' && find(apply).disabled, '还原端口未恢复实际端口');
  await set(find(port),'18889'); await click(apply); await click(confirm);
  assert(find('[aria-label="接入接口"]').value.includes('18889') && find(terms).value==='电话，工号', '应用端口影响其他草稿');
  await click('.mcp-trigger');
  assert(find('.confirm-action')?.textContent.includes('敏感词') && !find('.confirm-action').textContent.includes('端口'), '关闭未准确列出剩余草稿');
  await escape();
  for (const invalid of ['字'.repeat(65),Array.from({length:51},(_,i)=>'k'+i).join(',')]) {
    await set(find(terms),invalid);
    assert(find('.save-terms').disabled && find(terms).ariaInvalid==='true', '超限敏感词缺少输入反馈');
  }
  await set(find(terms),'');
  await click('.save-terms'); await escape();
  assert(find(terms).value==='' && rules.settings.sensitiveTerms.length===2, '取消清空敏感词后草稿或实际规则错误');
  await click('.save-terms + button');
  assert(find(terms).value==='工号，cust_id', '还原敏感词未恢复本机设置');
  await set(find(terms),'工号，cust_id，工号, ');
  assert(find('.save-terms').disabled,'等价敏感词仍需保存');
}
async function check() {
  await import('../src/main');
  await wait(() => finishLoad && find('.connection-row'), '未发起加载');
  assert(find('.title-actions button:nth-child(2)').disabled && find('.connection-row .icon').disabled, '设置未加载时可以覆盖默认只读或连接标记');
  finishLoad(); await tick();
  assert(find('.settings-error')?.textContent.includes('重试读取') && find('.connection-row .icon').disabled && !count('save_preferences'), '偏好首读失败后允许写入');
  await click('.settings-error button');
  finishLoad(); await tick();
  assert(!find('.settings-error') && !find('.connection-row .icon').disabled, '偏好首读重试未恢复');
  await click('.global-tools button:first-child');
  assert(find('.settings[open] [aria-current="page"]')?.textContent.includes('隐私'), '查询历史快捷入口未进入统一设置页面');
  await click('.settings article button.bordered');
  await wait(() => find('.history-dialog[open]'), '按需打开查询历史失败');
  assert(find('.settings[open]') && find('.history-dialog[open]'), '历史记录未在设置上下文中打开');
  assert(find('.workbench > .history-dialog[open]'), '历史记录未继承工作台字号和行高');
  await checkPaging('list_query_history');
  assert(find('.settings[open]') && find('.settings [aria-current="page"]')?.textContent.includes('隐私'), '关闭查询历史后未返回原设置页面');
  assert(document.activeElement.matches('[data-settings-entry="history"]'), '关闭查询历史后焦点未返回设置入口');
  await click('[data-settings-entry="history"]');
  await wait(() => find('.history-dialog[open] .history-table tbody tr'), '再次打开查询历史失败');
  await click('.history-dialog [aria-label="关闭"]');
  assert(!find('.history-dialog') && document.activeElement.matches('[data-settings-entry="history"]'), '通过关闭按钮退出历史时未恢复焦点');
  await escape();
  await click('.connection-row:first-child button');
  await click('.title-actions button:last-child');
  await wait(() => find('.cm-content'), '按需加载编辑器失败');
  const editor = () => EditorView.findFromDOM(find('.cm-content'));
  editor().dispatch({changes:{from:0,insert:'from(bucket: "A")'}, selection: {anchor: 3}});
  await tick();
  await click('.connection-row:nth-child(2) button');
  assert(find('.target-warning')?.textContent.includes('A · 数据源') && find('.query-toolbar .primary').textContent==='运行脚本','缺少侧栏与执行目标提示或范围错误');
  assert(find('.status-target').textContent.startsWith('生产 · A') && find('.target > span').textContent.startsWith('A')
    && find('.target[data-production] .env')?.textContent === '生产', '01 执行目标或生产环境提示不一致');
  await checkRunShortcut(editor());
  assert(calls.find(([cmd]) => cmd === 'run_query')?.[1].id === 'A', '01 执行目标已变');
  for (const selector of ['.target > span', '.query-toolbar .primary', '[aria-label="取消查询"]']) {
    const rect = find(selector).getBoundingClientRect();
    assert(rect.width >= 24 && rect.right <= innerWidth && rect.bottom <= innerHeight, '02 控件越界 ' + selector);
  }
  assert(document.documentElement.scrollWidth === innerWidth, '02 窗口水平溢出');
  await checkResults();
  assert(editor().state.selection.main.anchor === 3 && editor().state.doc.toString().includes('bucket'), '编辑状态丢失');
  await click('[aria-label="最大化结果区"]');
  assert(!find('.editor').getClientRects().length && find('.result-grid'), '最大化结果区失败');
  await click('[aria-label="还原结果区"]');
  await click('[aria-label="打开 SQL 文件"]');
  assert(editor().state.doc.toString()==='SELECT 1; SELECT 2;' && !find('.file-state').textContent.includes('未保存') && count('run_query')===2,'文件打开自动执行、内容错位或显示未保存');
  editor().dispatch({selection:{anchor:0,head:9}}); await tick();
  assert(find('.query-toolbar .primary').textContent==='运行选中内容','没有正确显示执行选区');
  await click('[aria-label="重命名查询标签"]');
  await set(find('dialog[open] input'),'销售报表'); await click('dialog[open] .primary');
  assert(find('.tab.selected').textContent.includes('销售报表'),'重命名失败');
  const shortcut = async key => {window.dispatchEvent(new KeyboardEvent('keydown',{key,ctrlKey:true,bubbles:true})); await tick();};
  await shortcut('p');
  const quick = find('.quick-find input');
  const top = quick.getBoundingClientRect().top;
  quick.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
  await set(quick, 'xiaoshou');
  quick.dispatchEvent(new KeyboardEvent('keydown', {key:'Enter', keyCode:229, bubbles:true}));
  await tick();
  assert(find('.quick-find [aria-selected=true]') && document.activeElement === quick, '组字中快速查找丢失选项或误打开操作');
  await set(quick, '销售');
  quick.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true, data: '销售' })); await tick();
  assert(find('.quick-find [aria-selected=true]')?.textContent.includes('销售报表'), '快速查找未按选词结果筛选');
  await set(quick, '不存在的条目');
  assert(!find('.quick-find [role=option]') && Math.abs(quick.getBoundingClientRect().top - top) < 1, '空结果导致快速查找输入框移动');
  await escape();
  assert(!find('.quick-find') && find('.tab.selected').textContent.includes('销售报表'),'取消快速查找改变了活动查询');
  editor().dispatch({changes:{from:0,insert:'-- 草稿\n'}}); await tick(); await shortcut('s');
  assert(find('.tab.selected button:last-child').disabled,'保存中允许关闭');
  finishSave(null); await tick();
  assert(find('.file-state').textContent.includes('未保存'),'取消保存清除了未保存状态');
  await shortcut('s'); failSave(Error('目录不可写')); await tick();
  assert(find('.main .result-notice.error')?.textContent.includes('目录不可写') && find('.file-state').textContent.includes('未保存')
    && editor().state.doc.toString().startsWith('-- 草稿'), '保存失败未保留草稿或错误提示');
  await shortcut('s'); editor().dispatch({changes:{from:0,insert:'-- 修改\n'}}); await tick();
  finishSave('订单.sql'); await tick();
  assert(find('.file-state').textContent.includes('未保存') && find('.tab.selected').textContent.includes('销售报表'),'保存中后续编辑被误标已保存或标签名丢失');
  await shortcut('s'); await click('.tab:first-child button'); finishSave('订单.sql'); await tick();
  await shortcut('p'); await set(find('.quick-find input'),'销售报表');
  find('.quick-find input').dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',bubbles:true})); await tick();
  assert(find('.tab.selected').textContent.includes('销售报表') && find('.file-state').textContent.includes('已保存'),'快速查找或跨标签保存失败');
  await click('.tab.selected button:last-child'); await click('.tab:first-child button');
  assert(!find('.confirm-action') && editor().state.selection.main.anchor===3,'关闭已保存的脚本意外确认或影响了原编辑器');
  await click('[aria-label="编辑连接 B · 数据源"]');
  await set(find('#connection-name'),'改名'); await escape();
  assert(document.activeElement.textContent === '取消', '05 未保存修改直接丢失');
  await click('.confirm-action button:first-child');
  assert(find('#connection-name').value === '改名', '05 取消退出后未恢复草稿');
  await escape(); await click('.confirm-action button.danger');
  await click('[aria-label="编辑连接 B · 数据源"]');
  const mcpGroup = () => [...document.querySelectorAll('.profile-dialog label')].find(item => item.textContent.startsWith('MCP 分组')).control;
  await wait(() => mcpGroup().options.length === 2, '分组未加载');
  await set(mcpGroup(), 'team');
  preferencesFailure = true;
  await click('.connection-meta input[type=checkbox]'); await click('.profile-dialog [type=submit]');
  assert(count('save_profile') === 1 && !find('.profile-dialog') && find('.settings-error'), '连接已保存但标记失败时没有分开反馈');
  preferencesFailure = false;
  await click('.settings-error button');
  assert(count('save_profile') === 1 && !find('.settings-error'), '标记重试重复保存了连接');
  await click('[aria-label="编辑连接 B · 数据源"]');
  assert(mcpGroup().value === 'team', '保存后重开丢失 MCP 分组');
  await escape();
  const mcp='.mcp-trigger', approve='.confirm-action button.danger';
  const preview='.agent-dialog [type=submit]', keyField='.mc-config [aria-label="密钥"]';
  const openRules=async(id)=>{
    await click(`[aria-label="编辑连接 ${id} · 数据源"]`);await click('.open-agent');
    await wait(()=>find('.agent-dialog[open]'),'连接授权未打开');
    if (issued) await wait(()=>find('.agent-dialog fieldset:enabled') && find(preview),'连接授权策略未就绪');
    assert(find('#agent-heading').innerText.includes(id+' · 数据源') && !find('.agent-dialog [aria-label="数据库连接"]'),'授权页没有固定连接');
  };
  const chooseObject=async()=>{
    await click('.agent-dialog [aria-label="查看 orders"]');await wait(()=>find('.agent-columns input'),'字段未显示');
  };
  const leave=async()=>{
    await escape();await wait(()=>!find('.agent-dialog') && document.activeElement.matches('.profile-dialog .open-agent'),'关闭后焦点未返回编辑连接');await escape();
  };
  // 记录入口第一次出现在 DOM 时的实际可用性，包含父 fieldset 的禁用状态。
  let firstKeyReady;
  const firstKeyObserver = new MutationObserver(() => {
    const button = find('.agent-dialog .manage-keys');
    if (button) {
      firstKeyReady = button.matches(':enabled');
      firstKeyObserver.disconnect();
    }
  });
  firstKeyObserver.observe(document.body, {childList:true, subtree:true});
  await openRules('A');
  await wait(() => firstKeyReady !== undefined, '未显示生成密钥入口');
  assert(firstKeyReady && !count('agent_scope_policy'), '无密钥时首次接入入口被连接策略阻塞');
  await click('.manage-keys');
  await wait(()=>find('.mc-workspace .issue-key'),'缺少创建密钥入口');
  assert(!find('.agent-dialog,.settings[open]') && !find('.issue-key').disabled && find('.mc-bar').textContent.includes('HTTP 状态未知'),'服务读取失败阻塞密钥管理');
  await click(nav.settings);
  assert(find('.mcp-settings [role=alert]').innerText.includes('接口暂不可用'),'接口失败无重试');
  const profileReads=count('list_agent_profiles'), httpReads=count('agent_http_status');
  agentLoadFailure=false;await click('.mcp-settings [role=alert] button');
  assert(count('agent_http_status')===httpReads+1 && count('list_agent_profiles')===profileReads && find('[aria-label="接入接口"]').value==='http://127.0.0.1:18765/mcp','接口重试影响授权列表');
  await click('.mcp-switch');await click(approve);
  assert(!find('.service-line .mcp-copy'),'关闭接口后仍可使用旧地址');
  await click('.mcp-switch');await click('.mcp-service-status button');
  assert(find('.service-line').innerText.includes('接口检测通过') && !count('issue_agent_key'),'检测未完成或自动签发密钥');
  await click(nav.activity);await checkAuditRange();await checkPaging('list_agent_audit');
  await click(nav.settings);
  await click('.mcp-more fieldset:last-child .mcp-help summary');
  await set(find('[aria-label="附加高风险词"]'),'工号，工号, cust_id');await click('.save-terms');
  assert(find(approve) && !rules.settings.sensitiveTerms,'敏感词未确认已保存');await click(approve);
  assert(rules.settings.sensitiveTerms.join(',')==='工号,cust_id','附加词保存失败');
  await click(nav.keys);await click('.issue-key');
  await set(find('.mcp-modal [aria-label="密钥名称"]'),grant.name);
  await escape();await escape();assert(find('.mcp-modal [aria-label="密钥名称"]').value===grant.name,'取消关闭后丢失名称');
  await click('.mcp-modal .primary');
  assert(!find(keyField) && !grants.length && !count('pair_agent') && !count('reveal_agent_key'),'创建密钥时提前授权或读取密钥');
  assert(find('.mc-notices [role=alert]')?.textContent.includes('列表'),'未提示密钥列表刷新失败');
  listFailure=false;await click('.mc-notices [role=alert] button');
  assert(count('issue_agent_key')===1 && find('.mc-empty .primary') && !document.body.innerHTML.includes('test-only'),'重试重复签发或未进入授权页');
  await click('.mc-tabs button:nth-child(2)');
  await checkMcpCopy(find(keyField));
  await click('.mc-config .mc-heading button');
  assert(find('.mc-config').textContent.includes('本机密钥认证通过') && find('.mc-config').textContent.includes('0 个可见') && find('.mc-config').textContent.includes('暂无成功记录'),'诊断混淆身份、授权与调用');
  await click('.mc-config .access-choices button:last-child');
  assert(find('[aria-label="环境变量"]').value==='DBSPOKE_AGENT_TOKEN' && !find('.mc-config pre').textContent.includes('test-only'),'stdio 模板错误');
  await click(nav.settings);
  await checkDynamicRules();
  await checkMcpDrafts();
  const keySummary=()=>find('.mc-meta [role=status]')?.textContent;
  await click(nav.keys);await click('.mc-name');
  assert(keySummary()==='已保存 0 个连接的精确清单','新密钥的授权数量未提供可读状态');
  const pickConnection=async id=>{
    await click('.mc-content .primary');
    await set(find('[aria-label="搜索授权连接"]'),id+' · 数据源');
    assert(document.querySelectorAll('.mc-pick-row').length===1,'连接筛选错误');
    await click('.mc-pick-row input');await click('.mc-bottom .primary');
  };
  await pickConnection('A');
  await wait(()=>find('#agent-heading')?.textContent.includes('A · 数据源'),'授权入口未锁定目标');
  await chooseObject();await click('.agent-columns input');await click('[data-rule=query]');
  assert(find('.scope-query').checked && !find('.agent-columns label:nth-child(2) input').checked,'一键只读扩大了已选字段');
  assert(find('.tree-object small').textContent==='草稿 · 查询 · 1 个字段' && find('.tree-group small').textContent==='已保存 0 / 1','权限草稿误标为已保存');
  await click('[data-rule=deny]');
  assert(!find('.grant-list') && find('.draft-count').textContent==='授权草稿 · 0 个对象 · 0 个字段','未应用的字段被列为将撤销');
  await click('[data-rule=query]');
  await checkTemplates();
  await click(preview);assert(!count('pair_agent') && find('.confirm-action').textContent.includes('orders'),'授权预览缺失');await click(approve);
  assert(count('pair_agent')===1 && grants[0]?.objects[0].query && scopePolicies.get(scopeKey(grant.client,'connection','A'))?.settings.defaultAccess==='query' && count('issue_agent_key')===1,'首次授权失败或重复生成密钥');
  assert(grants[0].pageKib===8 && grants[0].timeoutSeconds===5,'保存遗漏模板限额');
  await click('.grant-limits summary');await click('.agent-limits .access-choices button:last-child');
  assert(find('.grant-controls input[max="256"]').value==='8' && find('.grant-controls input[max="30"]').value==='5','内置模板放宽已保存限制');
  await click('.agent-dialog footer .spacer + button');
  await click('.agent-dialog .dialog-footer .danger');
  assert(document.activeElement.textContent==='取消' && !count('revoke_agent'),'撤销未确认');await click('.confirm-action button:first-child');
  await chooseObject();
  assert(find('.tree-object small').textContent==='已保存 · 查询 · 1 个字段' && find('.tree-group small').textContent==='已保存 1 / 1','保存后未恢复已保存状态');
  await click('.field-tools .check input');
  assert(document.querySelectorAll('.agent-columns input').length===1 && find('.agent-columns input').ariaLabel==='id','仅已保存字段显示了未授权列');
  await click('.field-tools .check input');
  await click('.agent-columns input');
  assert(find('.tree-object small').textContent==='待移除' && find('.tree-group small').textContent==='已保存 1 / 1','编辑草稿改变了原有保存计数');
  await click('.agent-columns label:nth-child(2) input');
  await click('[data-rule=query]');
  assert(find('.tree-object small').textContent==='草稿 · 查询 · 1 个字段','等量替换字段未标记草稿');
  await click('[data-rule=deny]');
  assert(find('.grant-list summary').textContent.includes('此密钥将撤销的范围') && find('.agent-grants p').textContent==='id · 将撤销',
    '禁止访问时未显示实际将撤销的原字段');
  await click('.agent-dialog footer .spacer + button');
  assert(find('.tree-object small').textContent==='已保存 · 查询 · 1 个字段' && find('.agent-columns input').checked,'还原未恢复原范围');
  await click('.agent-columns label:nth-child(2) input');await click(preview);
  assert(count('pair_agent')===1 && find('.confirm-action').textContent.includes('原范围'),'替换授权未预览');await click(approve);
  const replacement=calls.filter(([name])=>name==='pair_agent').at(-1)[1].options;
  assert(replacement.replace===grant.id && replacement.generation===1 && grants[0].objects[0].fields.length===2,'替换授权丢失版本或字段');
  // 精确清单的写入确认测试独立于动态读取预设。
  rules.settings.defaultAccess='query';rules.settings.write='allow';
  await escape();
  assert(keySummary()==='已保存 1 个连接的精确清单','首库授权后有效计数未更新');
  await click(nav.connections);await click('.mc-tree [title="A · 数据源"]');
  assert(find('.mc-grant-row').textContent.includes(grant.name),'反查密钥错误');
  await click('.mc-grant-row button');
  assert(find('.mcp-drawer').textContent.includes('查询数据') && find('.mcp-drawer').textContent.includes('orders'),'权限详情缺少授权范围');
  await escape();await click(nav.keys);await click('.mc-name');
  await pickConnection('B');
  await wait(()=>find('#agent-heading')?.textContent.includes('B · 数据源') && find('.agent-dialog fieldset:enabled') && find(preview),'未进入第二个连接的权限编辑');
  assert(count('pair_agent')===2 && grants.length===1,'导航改变了已有授权');
  await click('.grant-limits summary');await click('[data-rule=query]');await click('.agent-mode button:last-child');
  assert(find('[data-rule=query][aria-pressed=true]') && !find('[data-rule=follow][aria-pressed=true]') && find('[aria-label="本连接写入确认方式"]').value==='allow','精确读取设置错误或丢失独立写入策略');
  await click('.agent-mode button:first-child');await chooseObject();await click('[data-fields=read]');assert(document.querySelectorAll('.agent-columns input:checked').length===2,'一键只读未选中当前对象可读字段');
  await click(preview);await click(approve);
  const confirmAllow = async () => {
    await wait(()=>find('.confirm-action')?.textContent.includes('确认此连接默认允许写入'),'缺少默认允许的二次确认');
    assert(document.activeElement.textContent==='取消','默认允许未优先聚焦取消');
  };
  await confirmAllow();
  assert(count('pair_agent')===2 && grants.length===1,'二次确认前提前授权');
  await click('.confirm-action button:first-child');
  assert(count('pair_agent')===2 && grants.length===1 && find('[data-rule=query][aria-pressed=true]'),'取消默认允许时丢失草稿或保存了授权');
  await click(preview);await click(approve);await confirmAllow();await click(approve);
  await wait(()=>count('pair_agent')===3 && grants.length===2,'二次确认后未保存授权');
  const addition=calls.filter(([name])=>name==='pair_agent').at(-1)[1];
  assert(addition.options.client===grant.client && addition.connection==='B' && addition.options.generation===2 && !addition.options.replace && addition.options.scopePolicy.settings.write==='allow' && grants.length===2,'追加连接未保存完整上级策略草稿');
  await click('[data-rule=deny]');await click(preview);
  assert(grants.length===2 && find('.confirm-action').textContent.includes('对象授权将被撤销') && find('.confirm-action').textContent.includes('orders'),'禁止未展示完整影响');
  await click(approve);await click('[data-rule=follow]');await click(preview);await click(approve);
  await confirmAllow();await click(approve);
  assert(grants.length===1 && grants[0].connection==='A' && !rules.settings.overrides.B && !find('.agent-grants'),'放宽规则恢复了旧权限或影响其他连接');
  await escape();await click(mcp);missingObject=true;await openRules('A');
  await wait(()=>find('.agent-dialog .grant-list[open] .error'),'目录缺失未提示');
  assert(find(preview).disabled && grants.length===1,'未找到对象时自动修改授权');
  await leave();missingObject=false;await openRules('A');
  // 预览期间另一窗口换了目标。重读失败时仍应保护草稿，成功发现失效后只需返回一次。
  await click('[data-rule=deny]');await click(preview);rules.revision++;changedAgentTarget=true;await click(approve);
  const retryRule='.agent-dialog .connection-feedback [role=alert] button';
  await click(retryRule);await escape();
  assert(find('[data-rule=deny][aria-pressed=true]') && grants.length===1,'取消重读丢失规则草稿或改变授权');
  listFailure=true;await click(retryRule);await click(approve);
  assert(find('[data-rule=deny][aria-pressed=true]') && find(retryRule),'重读失败后丢失规则草稿或重试入口');
  listFailure=false;await click(retryRule);await click(approve);
  assert(!find(preview) && find('.agent-dialog [role=alert]').textContent.includes('原连接已变更'),'目标变更仍允许操作');
  await click('.agent-dialog .dialog-footer button');
  assert(!find('.confirm-action'),'目标失效后重复确认放弃已清除的草稿');
  await wait(()=>!find('.agent-dialog') && document.activeElement.matches('.profile-dialog .open-agent'),'失效后未返回连接编辑入口');
  assert(grants.length===1 && scopePolicies.get(scopeKey(grant.client,'connection','A'))?.settings.defaultAccess==='query','换址后应用旧预览或撤销了已有授权');
  await escape();changedAgentTarget=false;expiredClient=true;await openRules('A');
  assert(find('.agent-dialog').innerText.includes('到期') && !find('.agent-columns') && find(preview).disabled,'过期仍允许提交授权');
  await leave();expiredClient=false;recentFailures=3;rules.settings.overrides.A='query';rules.settings.overrides.B='deny';await click(mcp);
  await click(nav.keys);await click('.mc-name');await click('.mc-meta .mcp-risk');
  const failureFilter=calls.filter(([name])=>name==='list_agent_audit').at(-1)[1].filter;
  assert(failureFilter.client===grant.client && failureFilter.succeeded===false && Math.abs(failureFilter.start-Date.now()/1000+600)<3,'异常提醒未定位对应失败记录');
  recentFailures=0;await click('.mc-tabs button:last-child');await click('.reset-key');await click(approve);
  assert(find(keyField).type==='password' && !find(keyField).value.includes('test-reset'),'重置密钥后意外显示');
  await click('.mc-config [aria-label="显示密钥"]');assert(find(keyField).value==='test-reset','重置后取回旧密钥');
  await click('.mc-tabs button:first-child');
  const policySources=()=>find('.mcp-policy-sources')?.textContent.includes('全局 1 · 分组 0 · 连接独立设置 1');
  const independentBefore=JSON.stringify([...scopePolicies]);
  assert(policySources(),'策略来源误计');
  await click(nav.settings);await click('.mcp-management .mcp-help summary');
  assert(find('.mcp-settings').innerText.includes('权限快照：1 个连接可见 · 全局例外 2 个'),'授权概览误计');
  await click('.restore-list label:last-child input');await click('.restore-selected');
  assert(find('.confirm-action').innerText.includes('B · 数据源') && !find('.confirm-action details:first-child').innerText.includes('A · 数据源'),'所选恢复包含其他连接');
  await click(approve);assert(rules.settings.overrides.A==='query' && !rules.settings.overrides.B,'所选恢复影响其他连接');
  await click('.restore-global');assert(find('.confirm-action').innerText.includes('A · 数据源') && rules.settings.overrides.A==='query','批量恢复未正确预览');
  assert(find('.confirm-action').textContent.includes('保留各密钥的分组和连接配置'),'未明确清除全局例外的边界');
  await click(approve);assert(!Object.keys(rules.settings.overrides).length && grants.length===1 && JSON.stringify([...scopePolicies])===independentBefore,'清除全局例外影响了密钥的独立配置或授权');
  await click('.mcp-more .pause-all');
  assert(find('.confirm-action').textContent.includes('orders') && !rules.settings.paused,'暂停未预览');await click(approve);
  assert(find('.mcp-key-summary').textContent.includes('权限快照：0 个连接可见'),'暂停时仍把已保存授权计为可用');
  await click('.mcp-more .pause-all');assert(find('.confirm-action').innerText.includes('生产环境'),'恢复时未提示生产连接');await escape();await click(mcp);
  await openRules('A');assert(!find('.agent-columns') && find(preview).disabled && find('.agent-dialog').innerText.includes('已暂停'),'暂停时允许添加授权');
  await click('.agent-dialog .dialog-footer .danger');await click(approve);assert(!grants.length && count('revoke_agent')===1,'暂停后无法撤销');
  profileRefreshFailure=true;await escape();
  await wait(()=>document.activeElement.matches('.statusbar button'),'刷新失败后焦点未到重新加载');
  assert(find('.statusbar [role=alert]')?.textContent.includes('刷新连接列表失败') && !find('.profile-dialog')
    && find('[aria-label="编辑连接 A · 数据源"]').disabled,'刷新失败仍可保存旧连接');
  profileRefreshFailure=false;await click('.statusbar button');
  await wait(()=>document.activeElement.matches('[aria-label="搜索连接"]'),'重试后焦点未回到连接列表');
  assert(!find('.statusbar [role=alert]') && count('pair_agent')===3,'重试连接刷新重放授权或未清除错误');
  // 另一个窗口只改路径、只改名称、最后删除。每次都从同一编辑页重新进入权限。
  await openRules('B');
  profiles[1]={...profiles[1],path:'changed.db',sqlRevision:'other-B'};
  await escape();
  assert(find('#database-path').value==='changed.db' && document.activeElement.matches('.open-agent')
    && find('.profile-dialog [role=status]')?.textContent.includes('连接已更新'),'同名连接换地址后仍显示旧参数或焦点丢失');
  await click('.open-agent');
  assert(find(preview),'返回后重新打开权限仍指向旧目标');
  profiles[1]={...profiles[1],name:'另一个名称'};
  await escape();
  assert(find('#connection-name').value==='另一个名称' && find('[aria-label="编辑连接 另一个名称"]')
    && !find('.profile-dialog header').textContent.includes('未保存'),'改名后侧栏与编辑页不同步或误报未保存');
  await click('.open-agent');
  const other=profiles.pop();await escape();
  await wait(()=>document.activeElement.matches('[aria-label="搜索连接"]'),'删除连接后焦点未回到连接列表');
  assert(!find('.profile-dialog,.agent-dialog,[aria-label="编辑连接 另一个名称"]')
    && find('.workspace-notice')?.textContent.includes('已删除'),'连接删除后残留旧表单或缺少提示');
  await click('[aria-label="关闭提示"]');profiles.push(other);
  await openRules('A');await leave();
  assert(count('save_profile')===1 && count('pair_agent')===3 && count('revoke_agent')===1,'刷新连接时重放了保存或授权操作');
  preferencesFailure = true;
  await click('[aria-label="设置"]'); await click('.settings nav button:nth-child(2)');
  await set(find('#pref-theme'), 'dark');
  assert(find('.settings-error') && document.documentElement.dataset.theme === 'dark', '06 未提示临时生效');
  await escape();
  assert(find('main .settings-error') && find('.editor'), '06 查询页看不到设置失败');
  preferencesFailure = false;
  await click('.settings-error button');
  assert(!find('.settings-error'), '06 偏好保存重试无效');
  await click('.brand');
  const report = find('.runtime-info').textContent;
  assert(report.includes('DBSpoke test') && !/数据源|bucket|localhost|test-only|rev-A|A\.db|测试客户端|工作台超长/.test(report), '诊断缺版本或包含业务数据');
  await escape();
  profiles[0] = {...profiles[0], sqlRevision: 'other-target'};
  agentLoadFailure = true; rules.settings = {...rules.settings, paused:false};
  await click(mcp);await click(nav.keys);await click('.mc-name');await click('.mc-tabs button:last-child');
  assert(!find('.reset-key').disabled && !find('.pause-key').disabled,'接口失效阻断密钥管理');
  await click('.pause-key');await click(approve);
  assert(pausedClient && find('.pause-key').textContent.includes('恢复密钥') && count('manage_agent_client')===2,'接口失效时无法暂停密钥');
  await click(mcp);
  assert(find('.query-toolbar .primary').disabled, '07 失效目标仍可执行');
  find('.cm-content').dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',ctrlKey:true,bubbles:true})); await tick();
  assert(count('run_query') === 2, '07 快捷键重新执行');
  await click('.tab:nth-child(2) .pin-tab');
  await click('[aria-label="关闭其他空闲标签"]');
  assert(document.querySelectorAll('.tab').length === 2, '批量关闭误关固定标签');
  await click('.pin-tab[aria-pressed=true]');
  await click('[aria-label="关闭其他空闲标签"]');
  assert(document.querySelectorAll('.tab').length === 1 && editor().state.selection.main.anchor === 3, '批量关闭误关活动标签或未释放空闲标签');
  await click('.connection-row:first-child button'); await click('.title-actions button:last-child');
  assert(!find('.query-toolbar .primary').disabled && !editor().state.doc.length, '07 新目标被原标签锁定或继承了旧内容');
  editor().dispatch({changes:{from:0, insert:'from(bucket: "new")'}}); await tick();
  await click('.query-toolbar .primary');
  assert(calls.filter(([cmd]) => cmd === 'run_query').at(-1)[1].text.revision === 'other-target', '07 新标签未绑定新版本');
  await click('.tab:first-child button');
  assert(find('.query-toolbar .primary').disabled && editor().state.selection.main.anchor === 3 && find('.status-target').textContent.includes('已失效'), '07 切回后原标签失效状态或草稿丢失');
  await requestExit();
  assert(document.activeElement.textContent === '取消' && !count('plugin:window|destroy'), '退出保护未默认取消');
  await escape();
  await click('.connection-row:nth-child(2) button');
  await click('.title-actions button:last-child');
  transaction = true;
  editor().dispatch({changes:{from:0, insert:'BEGIN'}}); await tick();
  await click('.query-toolbar .primary');
  if ((await import('../src/api')).windowsDesktop) {
    await click('[aria-label="设置"]');
    await set(find('#pref-closeBehavior'),'tray');
    await escape();
    await requestExit();
    assert(find('.confirm-action')?.textContent.includes('锁'), '后台隐藏未提示事务锁');
    await escape();
    assert(!count('background_window'), '取消仍然隐藏');
    await requestExit(); await click('.confirm-action button.danger');
    assert(count('background_window')===1 && !count('close_query_tab') && !count('plugin:window|destroy'), '隐藏时丢失事务或窗口');
    await emit('desktop-action','exit'); await tick();
  } else await requestExit();
  assert(find('.confirm-action')?.textContent.includes('需回滚'), '退出遗漏未提交事务');
  await click('.confirm-action button.danger');
  assert(count('close_query_tab') === 1 && !count('plugin:window|destroy') && find('.workspace-notice')?.textContent.includes('回滚结果未知'), '回滚失败后错误退出');
  failRollback = false;
  if ((await import('../src/api')).windowsDesktop) {
    await click('[aria-label="设置"]'); await set(find('#pref-closeBehavior'),'exit'); await escape();
  }
  await click('.query-toolbar .primary'); deferRollback = true;
  await click('.tab.selected button:last-child'); await click('.confirm-action button.danger');
  await wait(() => finishRollback, '未开始异步回滚');
  await click('.title-actions button:last-child');
  const newer = find('.tab.selected');
  deferRollback = false; finishRollback(); await tick();
  assert(newer === find('.tab.selected') && !editor().state.doc.length, '后台回滚结束抢回了活动标签');
  editor().dispatch({changes:{from:0, insert:'BEGIN'}}); await tick();
  await click('.query-toolbar .primary'); await requestExit(); await click('.confirm-action button.danger');
  assert(count('close_query_tab') === 3 && count('plugin:window|destroy') === 1, '退出未等待回滚');
  find('#result').textContent = `PASS 动态规则、模拟、双向管理与过期草稿，工作台入口 01–07、密钥复制失败与重试、多连接与暂停、授权返回时换址改名与删除、输入法、执行键连发、取消退出与另存、分页、脱敏诊断、结果状态恢复、异步导出与回滚 ${innerWidth}×${innerHeight} ${timings.join('，')}`;
}
check().catch(error => {
  const grid = find('.result-grid');
  const info = grid ? ` 选区 ${find('.result-grid-footer')?.textContent} 滚动 ${grid.scrollTop}/${grid.scrollHeight} 视口 ${grid.clientHeight} 可见行 ${find('tr.data-row')?.ariaRowIndex} 焦点 ${document.activeElement.className}` : '';
  find('#result').textContent = 'FAIL ' + error.message + info;
}).finally(() => {
  if (realtime) void fetch('/result',{method:'POST',body:find('#result').textContent});
});
