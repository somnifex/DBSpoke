import { mockIPC, mockWindows } from '@tauri-apps/api/mocks';
import { EditorView } from '@codemirror/view';
import { CompletionContext, acceptCompletion, currentCompletions, setSelectedCompletion } from '@codemirror/autocomplete';
import { undo, redo } from '@codemirror/commands';
import { foldCode, foldedRanges } from '@codemirror/language';

window.isTauri = true;
mockWindows('main');
const params = new URLSearchParams(location.search);
const theme = params.get('theme') || 'light';
const stage = params.get('stage') || 'sql';
const memberCount = theme === 'light' ? 10 : 100;
const profiles = Array.from({length:stage==='agent-groups' ? memberCount+1 : 12}, (_,n) => ({id:'db-'+n, name:n ? '测试连接 '+n : '本地分析 · 订单',
  path:'fixture-'+n+'.db', fileDriver:'sqlite', sqlRevision:'r'+n, readOnly:false}));
const agentGroup = {id:'group-development',name:'开发环境',revision:0,connections:memberCount};
let rejectMemberSave = true;
let rejectSecondGroupRead = true;
let groupPaused = false;
let releaseSalesMetadata;
let failProductMetadata = true;
const retryDirectory = stage==='agent-directory-retry';
let directoryAttempts = 0;
if(stage==='agent-groups') profiles.slice(0,memberCount).forEach((p,i)=>{
  p.groupId=agentGroup.id;
  if(i) p.name='测试连接 '+String(i+1).padStart(3,'0');
});
const groupPolicyState = {revision:0,settings:null,followsParent:true};
const adapter = {id:'sqlite',label:'SQLite',tabTransactions:true,agentStructure:true,agentQuery:true,agentQueryByName:true};
const columns = ['id','customer','status','amount'];
const fixtureFields = () => [...columns,'email','phone'].map(name => ({name,declaredType:name==='id' ? 'INTEGER' : 'TEXT'}));
const rows = Array.from({length:500}, (_,n) => [
  {type:'integer',value:String(n+1)}, {type:'text',value:'客户 '+(n+1)},
  {type:'text',value:n%3 ? '已确认' : '待处理'}, {type:'real',value:(128+n*.25).toFixed(2)},
]);
const lookups = [], queries = [], resultRefs = [], ipcCalls = [];
const delayedQueries = [], cancellations = [];
let delayQueries = false;
let heapReport = '';
let catalogRead = 0;
let deferCatalog = false;
let releaseCatalog;
let version = 0;
let agentPolicyRevision = 0;
let globalWrite = stage==='agent' ? 'disabled' : 'confirm';
const fixtureClient = {id:'fixture',name:'本地分析助手',note:'',generation:0,paused:false,expiresAt:null,
  lastUsed:null,lastSuccess:null,recentFailures:0,globalDefaults:profiles.length,groupDefaults:0,connectionDefaults:0};
const clients = stage==='agent-groups' ? [{...fixtureClient,id:'second',name:'另一密钥',globalDefaults:memberCount-4,connectionDefaults:5}]
  : retryDirectory || ['agent-access','agent-preview','agent-limits','agent-audit','agent-write-scope'].includes(stage) ? [fixtureClient] : [];
const mockSecret = 'mock-value-for-layout-only';
const writeFixture = n => ({request:{requestId:'write-'+n,connection:n===2?'db-1':'db-0',object:'orders',action:'update',
  key:[{field:'id',value:{type:'integer',value:'12'}}],expected:[{field:'status',value:{type:'null'}}],
  values:[{field:'status',value:{type:'text',value:'NULL'}},{field:'note',value:{type:'text',value:'第一行\n'+'x'.repeat(1300)}}]},
  keyName:'自动化 '+n,connectionName:profiles[0].name,target:'target-'+n,targetLabel:'fixture-'+n+'.db',generation:n,
  policyRevision:7,expiresAt:Math.ceil(Date.now()/1000)+60,sessionAvailable:n!==2});
let writes = stage==='agent-write' ? [1,2,3,4,5,6,7,8].map(writeFixture) : [];
let deferRead = false, releaseRead, failDecision = true, failRead = false;
let releaseDecision;
const decisions = [];
// 用实际读取次数判断空队列是否让连接列表重新计算，避免依赖 React 内部结构。
let nameReads = 0;
if (stage === 'agent-write') {
  const name = profiles[0].name;
  Object.defineProperty(profiles[0], 'name', { get() { nameReads++; return name; } });
}
mockIPC(async (cmd,args) => {
  ipcCalls.push([cmd,args]);
  switch (cmd) {
    case 'pending_agent_writes': {
      if (failRead) throw Error('暂时无法读取');
      writes = writes.filter(item => item.expiresAt * 1000 > Date.now());
      const snapshot = writes.slice();
      if (deferRead) {
        deferRead = false;
        await new Promise(resolve => {releaseRead = resolve;});
      }
      return snapshot;
    }
    case 'decide_agent_write': {
      // Rust 在读取和决定前都会先清理到期请求。
      writes = writes.filter(item => item.expiresAt * 1000 > Date.now());
      const current = writes[0];
      if (!current || args.requestId!==current.request.requestId || args.generation!==current.generation ||
          args.target!==current.target || args.policyRevision!==current.policyRevision) throw Error('请求绑定错误');
      if (failDecision) {failDecision=false;throw Error('提交失败');}
      decisions.push(args.decision);
      writes.shift();
      if (args.requestId==='write-4') await new Promise(resolve => { releaseDecision=resolve; });
      return;
    }
    case 'list_profiles':return profiles;
    case 'list_adapters':return [adapter,...['MySQL','PostgreSQL','Redis','MongoDB','SQLServer','RocketMQ','RabbitMQ','Kafka','Elasticsearch','DuckDB','Milvus','Nacos','ClickHouse'].map(label=>({id:label==='PostgreSQL'?'postgres':label.toLowerCase(),label}))];
    case 'load_preferences':return {revision:version,preferences:{...(await import('../src/preferences')).defaults,theme,
      labels:{'db-0':{group:'开发',environment:stage==='agent-write'?'PROD':'本地',favorite:true}}}};
    case 'configure_tray':return;
    case 'startup_status':return {registered:false,enabled:false,notice:null};
    case 'save_preferences':return ++version;
    case 'save_sql_file':return '查询-'+queries.length+'.sql';
    case 'plugin:app|version':return '0.1.17';
    case 'list_schema_objects':lookups.push(args.id);return [{name:'orders',schema:null,kind:'table'}];
    case 'sql_catalog': {
      if (stage !== 'sql-catalog') return {defaultSchema:null,tables:[['main','orders',columns]]};
      const tag = args.id + '_' + (++catalogRead);
      if (deferCatalog) {
        deferCatalog = false;
        await new Promise((resolve,reject) => {releaseCatalog=fail => fail ? reject(new Error('模拟目录失败')) : resolve();});
      }
      return {defaultSchema:'main',tables:Array.from({length:100}, (_,i) => [
        'main','orders'+i,Array.from({length:200}, (_,j) => tag+'_'+j),
      ])};
    }
    case 'run_query': {
      queries.push({id:args.id,text:args.text});
      if (delayQueries) return slowQuery(args);
      // Rust 查询完成时销毁 Channel。模拟相同的结束消息，避免夹具保留进度回调。
      window.__TAURI_INTERNALS__.runCallback(args.progress.id,{end:true,index:0});
      const data = stage==='stress' ? Array.from({length:5000},(_,n) => [
        {type:'integer',value:String(n+1)},
        {type:'text',value:'查询 '+queries.length+' / '+n+' / '+('测试文本'.repeat(16))},
        {type:'text',value:n%2 ? '已确认' : '待处理'},
        {type:'real',value:(128+n*.25).toFixed(2)},
      ]) : rows;
      if (stage === 'stress') resultRefs.push(new WeakRef(data));
      return {result:{Ok:{results:[{columns,rows:data,affected:null,truncated:false}],elapsedMs:18}},history:'disabled',inTransaction:false};
    }
    case 'cancel_query': return new Promise((resolve,reject) => cancellations.push({id:args.queryId,resolve,reject}));
    case 'agent_endpoint':return 'C:\\Program Files\\DBSpoke\\dbspoke-mcp.exe';
    case 'agent_http_status':return {enabled:true,running:true,port:18765,endpoint:'http://127.0.0.1:18765/mcp',error:null,checked:args.check};
    case 'list_agent_groups':return stage==='agent-groups' && !agentGroup.deleted ? [{...agentGroup}] : [];
    case 'change_group_members': {
      const {selection,apply}=args;
      if(selection.client!=='fixture' || selection.group!==agentGroup.id || selection.groupRevision!==agentGroup.revision || selection.stateRevision!==agentPolicyRevision) throw Error('批量版本错误');
      const changes=Object.entries(selection.targets).map(([connection,revision])=>{
        if(!profiles.some(p=>p.id===connection && p.groupId===agentGroup.id && p.sqlRevision===revision)) throw Error('成员范围错误');
        return {connection,before:'structure',after:selection.action==='deny'?'deny':'query',write:selection.action==='follow'?'allow':'disabled',changed:true};
      });
      if(apply) {
        agentPolicyRevision++;
        if(rejectMemberSave){rejectMemberSave=false;throw Error('分组授权已改变');}
      }
      return changes;
    }
    case 'delete_agent_group':
      if (args.id!==agentGroup.id || args.revision!==agentGroup.revision) throw Error('分组已变更，请刷新后重试');
      agentGroup.deleted=true;return;
    case 'rename_agent_group':
      if(stage!=='agent-groups' || args.id!==agentGroup.id || args.revision!==agentGroup.revision) throw Error('分组版本错误');
      agentGroup.name=args.name;agentGroup.revision++;return;
    case 'change_agent_policy':
      if (stage==='agent' && args.apply) {
        if (args.revision!==agentPolicyRevision) throw Error('全局策略版本错误');
        globalWrite=args.settings.write;
        agentPolicyRevision++;
      }
      return [];
    case 'change_connection_rule':return [];
    case 'issue_agent_key':
      if(!args.intent || clients.some(c=>c.id===fixtureClient.id)) throw Error('签发请求缺少标识或重复提交');
      clients.push({...fixtureClient,name:args.name,note:args.note,expiresAt:args.expiresAt ?? null});
      agentPolicyRevision++;
      return {id:fixtureClient.id};
    case 'reveal_agent_key':
    case 'check_agent_key':
      if(!clients.some(c=>c.id===args.id && c.generation===args.generation)) throw Error('密钥已变更');
      return cmd==='reveal_agent_key' ? mockSecret : undefined;
    case 'desktop_status':return 'disconnected';
    case 'agent_rules':return {revision:agentPolicyRevision,rules:[],decisions:clients.flatMap(c=>profiles.map(p=>({
      client:c.id,connection:p.id,read:'off',visible:false,connected:false,unknown:false,source:'global',reason:'未开放读取',verified:false,
    })))};
    case 'agent_policy':return {revision:agentPolicyRevision,stateRevision:agentPolicyRevision,settings:{ceiling:'query',defaultAccess:'structure',overrides:{},paused:groupPaused,write:globalWrite,sensitiveTerms:[]}};
    case 'list_agent_clients':return clients.map(c=>{
      if(stage!=='agent-groups' || c.id!=='fixture') return {...c};
      const groupDefaults=groupPolicyState.followsParent ? 0 : memberCount;
      return {...c,groupDefaults,globalDefaults:profiles.length-groupDefaults};
    });
    case 'sqlite_agent_write_columns': {
      if(retryDirectory && directoryAttempts<2) throw Error('目录不可用');
      const table = stage==='agent-write-scope' ? args.table : '';
      if(table==='sales') await new Promise(resolve=>{releaseSalesMetadata=resolve;});
      if(table==='products' && failProductMetadata) {
        failProductMetadata=false;
        throw Error('商品表结构暂不可用');
      }
      return fixtureFields().map(field=>({...field,
        primaryKey:(table!=='regions' && field.name==='id') || (table==='customers' && field.name==='customer'),
        writable:table!=='shipments' || field.name!=='amount'}));
    }
    case 'pair_agent':return {};
    case 'agent_scope_policy': {
      if (args.scopeType==='group' && args.client==='second' && rejectSecondGroupRead) {
        rejectSecondGroupRead=false;
        throw Error('临时无法读取');
      }
      const parentSettings={paused:false,ceiling:'query',defaultAccess:'structure',overrides:{},sensitiveTerms:[],write:globalWrite};
      if(retryDirectory) return {settings:{...parentSettings,defaultAccess:'query'},parentSettings,
        revision:1,followsParent:false,parentRevision:agentPolicyRevision,parentScopeId:'global'};
      const saved=args.scopeType==='group' && args.client==='fixture' ? groupPolicyState : null;
      return {settings:saved?.settings ?? parentSettings,parentSettings,revision:saved?.revision ?? 0,
        followsParent:saved?.followsParent ?? true,parentRevision:agentPolicyRevision,parentScopeId:'global'};
    }
    case 'change_agent_scope_policy': {
      const update=args.update;
      if(args.client!=='fixture' || args.scopeType!=='group' || args.scopeId!==agentGroup.id ||
          update.revision!==groupPolicyState.revision || update.parentRevision!==agentPolicyRevision) throw Error('分组策略版本错误');
      groupPolicyState.settings=structuredClone(update.settings);
      groupPolicyState.followsParent=update.followsParent;
      groupPolicyState.revision++;
      agentPolicyRevision++;
      return groupPolicyState.revision;
    }
    case 'list_agent_audit':return {hasMore:false,entries:[{id:1,grantId:'fixture',connection:'db-0',createdAt:1797476400,operation:'read_records',succeeded:true,elapsedMs:18,returnedRows:10}]};
    case 'list_agent_grants':return retryDirectory ? [{
      id:'granted',client:'fixture',name:'本地分析助手',connection:'db-0',byName:true,duckFileBound:false,
      objects:[{name:'orders',schema:null,kind:'table',query:true,fields:['id','customer']}],
      writeGrants:[{object:'orders',actions:['update'],fields:['customer']}],
      effective:'query',restriction:null,revision:1,expiresAt:null,pageLimit:100,pageKib:512,timeoutSeconds:30,
    }] : [];
    case 'list_agent_profiles':return profiles.map(profile => ({...profile,groupId:agentGroup.deleted ? null : profile.groupId ?? null,adapter,revision:profile.sqlRevision}));
    case 'list_objects':
      if(retryDirectory && ++directoryAttempts===1) throw Error('目录不可用');
      return [['orders','customers','products','sales','shipments','regions'].map(name=>({name,schema:null,kind:'table'})),args.revision];
    case 'describe_object':return fixtureFields();
    case 'describe_sqlite_tables':return args.tables.map(fixtureFields);
    default:throw Error('未预期的调用 '+cmd);
  }
}, {shouldMockEvents:true});
// 模拟终态先于最后的通道消息到达，不让测试夹具保留预览行。
function slowQuery({queryId, progress}) {
  return new Promise(resolve => {
    let index = 0;
    const send = message => window.__TAURI_INTERNALS__.runCallback(progress.id, {message, index:index++});
    delayedQueries.push({id:queryId, send,
      preview(value) {
        const cell = {type:'text', value};
        resultRefs.push(new WeakRef(cell));
        send({kind:'rows', index:0, columns:['内容'], rows:[[cell], ...Array.from({length:99}, (_, i) => [{type:'text',value:'预览行 '+(i+2)}])]});
      },
      unknown() {
        resolve({result:{Ok:{results:[], elapsedMs:100, cancelled:false, outcomeUnknown:true,
          error:'未收到写入回执', stoppedAtStatement:1, completedStatements:0, rolledBack:false, resultsTruncated:false}},
          history:'disabled', inTransaction:false, transactionAborted:false});
      },
      finish(cancelled) {
        const results = cancelled ? [] : [{columns:['内容'],rows:Array.from({length:5000}, (_, i) => [{type:'text',value:i ? '结果行 '+(i+1) : '最终结果'}])}];
        resolve({result:{Ok:{results,cancelled,elapsedMs:100}},history:'disabled',inTransaction:false});
      },
      end() { window.__TAURI_INTERNALS__.runCallback(progress.id,{end:true,index}); },
    });
  });
}
const find = selector => document.querySelector(selector);
const all = selector => [...document.querySelectorAll(selector)];
const pause = () => new Promise(resolve => setTimeout(resolve,20));
const assert = (ok,reason) => { if (!ok) throw Error(reason); };
async function wait(check,label) {
  for (let n=0;n<100;++n) { const value=check();if (value) return value;await pause(); }
  throw Error(label);
}
async function click(selector) {
  const element=await wait(() => typeof selector==='string' ? find(selector) : selector(),'缺少控件 '+(typeof selector==='string' ? selector : '动态控件'));
  assert(!element.disabled,'控件不可用');element.focus();element.click();await pause();
}
async function set(element,value) {
  Object.getOwnPropertyDescriptor(Object.getPrototypeOf(element),'value').set.call(element,value);
  element.dispatchEvent(new Event(element.tagName==='SELECT' ? 'change' : 'input',{bubbles:true}));await pause();
}
function checkSelectedRow(selector, unselected) {
  const row = find(selector);
  assert(row, '未找到选中项 ' + selector);
  // 读取选中后的最终底色，避免虚拟时钟停在透明背景的过渡起点。
  for (const animation of row.getAnimations()) {
    if (animation.transitionProperty === 'background-color') animation.finish();
  }
  const style = getComputedStyle(row);
  assert(style.backgroundColor !== 'rgba(0, 0, 0, 0)', '选中项缺少底色 ' + selector);
  const leftShadow = style.boxShadow.split(/,(?![^()]*\))/).some(shadow => {
    const [x, y] = shadow.match(/-?[\d.]+px/g) ?? [];
    return shadow.includes('inset') && parseFloat(x) > 0 && parseFloat(y) === 0;
  });
  // 标签之间有固定右分隔线，左边框应与未选中的标签相同。
  const expectedLeft = unselected ? getComputedStyle(find(unselected)).borderLeft : style.borderRight;
  assert(style.borderLeft === expectedLeft && !leftShadow, '选中项出现左边框或内阴影 ' + selector);
  for (const pseudo of ['::before', '::after']) {
    const marker = getComputedStyle(row, pseudo);
    if (marker.content === 'none' || marker.display === 'none') continue;
    const narrow = parseFloat(marker.width) < parseFloat(marker.height);
    assert(!narrow || parseFloat(marker.left) > 6, '选中项左侧出现竖条 ' + selector + pseudo);
  }
}
async function checkLogo(selector, name) {
  const img = await wait(() => find(selector), '缺少标志 '+selector);
  await wait(() => img.complete, '标志加载超时 '+name);
  assert(img.naturalWidth && img.naturalHeight && img.src.endsWith('/'+name), '标志加载失败或主题错误 '+name);
  assert(img.checkVisibility({opacityProperty:true, visibilityProperty:true}), '标志不可见 '+name);
  visible(selector, name);
}
function visible(selector,label) {
  const node=find(selector);assert(node,label+'缺失');const r=node.getBoundingClientRect();
  assert(r.width>10 && r.height>10 && r.left>=0 && r.top>=0 && r.right<=innerWidth+1 && r.bottom<=innerHeight+1,label+'越界');
}
const tabs = () => all('.tab');
const editor = () => EditorView.findFromDOM(find('.cm-content'));
const selectConnection = n => click(() => all('.connection-row > button:first-child').find(node => node.querySelector('span')?.textContent===profiles[n].name));
async function openQuery() {
  await click('.title-actions button:last-child');await wait(() => find('.cm-content'),'编辑器未加载');
}
async function editorSessions() {
  const sql=Array.from({length:3000},(_,i)=>'SELECT '+i+", '"+'长文本'.repeat(80)+"';").join('\n');
  await openQuery();
  editor().dispatch({changes:{from:0,insert:sql}});
  const line=find('.cm-content .cm-line');
  for (const token of ['keyword','number','string']) {
    const span=line.querySelector('.tok-'+token);
    assert(span && getComputedStyle(span).color!==getComputedStyle(line).color,'主题未着色 '+token);
  }
  assert(!line.querySelector('.tok-punctuation'),'无样式标点不应拆分节点');
  const anchor=editor().state.doc.line(2500).from+140;
  editor().dispatch({selection:{anchor,head:anchor+8},effects:EditorView.scrollIntoView(anchor,{y:'center',x:'center'})});
  await wait(()=>editor().scrollDOM.scrollTop>20000,'未建立 SQL 深滚动');
  editor().scrollDOM.scrollLeft=600;
  await pause();
  const before={top:editor().scrollDOM.scrollTop,left:editor().scrollDOM.scrollLeft};
  assert(before.left>0,'未建立 SQL 横向滚动');
  const check=label=>{
    const view=editor();
    assert(view.state.doc.toString()===sql && view.state.selection.main.anchor===anchor && view.state.selection.main.head===anchor+8,label+'丢失原稿或选区');
    const cursor=view.coordsAtPos(anchor);
    const bounds=view.scrollDOM.getBoundingClientRect();
    assert(cursor && cursor.top>=bounds.top && cursor.bottom<=bounds.bottom,label+'选区未回到原阅读位置');
    assert(Math.abs(view.scrollDOM.scrollTop-before.top)<=1 && Math.abs(view.scrollDOM.scrollLeft-before.left)<=1,label+'深滚动位置改变');
  };
  await selectConnection(1);await openQuery();
  editor().dispatch({changes:{from:0,insert:'SELECT 2;'}});
  for(let i=0;i<8;i++) {
    await click(()=>tabs()[0].querySelector('button'));
    await pause();check('第 '+(i+1)+' 次切回');
    await click(()=>tabs()[1].querySelector('button'));
    assert(editor().state.doc.toString()==='SELECT 2;','切换改变另一连接 SQL');
  }
  await click(()=>tabs()[0].querySelector('button'));
  check('最终切回');
  // 用户可在光标以外阅读，切回时保留实际阅读位置。
  editor().dispatch({selection:{anchor:0}});
  editor().scrollDOM.scrollTop=25000;
  editor().scrollDOM.scrollLeft=400;
  await pause();
  const reading={top:editor().scrollDOM.scrollTop,left:editor().scrollDOM.scrollLeft};
  assert(reading.top>20000 && reading.left>0,'未建立光标外的阅读位置');
  await click(()=>tabs()[1].querySelector('button'));
  await click(()=>tabs()[0].querySelector('button'));
  await pause();
  assert(editor().state.selection.main.anchor===0 && editor().state.selection.main.empty,'切回阅读位置时改变了光标');
  assert(Math.abs(editor().scrollDOM.scrollTop-reading.top)<=1 && Math.abs(editor().scrollDOM.scrollLeft-reading.left)<=1,'切回时未保留光标以外的阅读位置');
  assert(undo(editor()) && !editor().state.doc.length,'长 SQL 切回后无法撤销');
  assert(redo(editor()) && editor().state.doc.toString()===sql,'长 SQL 切回后无法重做');
  assert(queries.length===0,'滚动、切换或撤销重做意外执行了 SQL');
  heapReport+=' · 3000 行 SQL、双连接 10 次切回、纵横滚动、非空选区、光标外阅读与撤销重做通过';
}
async function catalogSessions() {
  const refs = [];
  // 浏览器可能暂时保留已移除的可编辑节点。即使节点仍在，旧目录也应释放。
  const contentNodes = [];
  const sql = 'SELECT orders99.';
  async function checkCompletion(id) {
    const {state} = editor();
    const pos = state.selection.main.head;
    assert(state.doc.toString()===sql && pos===sql.length,'切换后草稿或光标丢失');
    const matches = [];
    for (const source of state.languageDataAt('autocomplete', pos)) {
      const result = await source(new CompletionContext(state,pos,true));
      if (result?.options.some(item => item.identifier)) {
        assert(result.options.length===200 && result.options.at(-1).identifier===id+'_'+catalogRead+'_199','补全目录的连接或版本不符');
        matches.push(source);
      }
    }
    assert(matches.length===1,'当前编辑器缺少唯一的目录补全源');
    refs.push(new WeakRef(matches[0]));
  }
  async function collect() {
    await pause();globalThis.gc();await pause();globalThis.gc();await pause();
    const live=refs.flatMap((ref,i)=>ref.deref() ? [i] : []);
    const mib=(performance.memory.usedJSHeapSize/1048576).toFixed(2);
    assert(live.length===1 && live[0]===refs.length-1,'应仅保留当前目录，存活序号 '+live+'，堆 '+mib+' MiB');
    return mib;
  }
  for (let i=0;i<16;i++) {
    await selectConnection(i%2);await openQuery();
    editor().dispatch({changes:{from:0,insert:sql},selection:{anchor:sql.length}});
    await pause();await checkCompletion(profiles[i%2].id);
    contentNodes.push(editor().contentDOM);
  }
  const loaded=await collect();
  assert(contentNodes.filter(node => node.isConnected).length === 1 && contentNodes.at(-1) === editor().contentDOM,
    '切换后编辑器节点未正确卸载');
  contentNodes.length = 0;
  await click(()=>tabs()[0].querySelector('button'));
  assert(catalogRead===17,'切回后未重新读取补全目录');
  await checkCompletion(profiles[0].id);
  assert(undo(editor()) && !editor().state.doc.length,'切回后无法撤销');
  assert(redo(editor()) && editor().state.doc.toString()===sql,'切回后无法重做');
  heapReport=' · 16 个标签，各 2 万字段，存活目录 1，堆 '+loaded+' MiB，切回后 '+await collect()+' MiB';
  // 在一次目录读取尚未返回时连续切换，迟到的结果不能影响新的编辑器。
  deferCatalog=true;
  await click(()=>tabs()[1].querySelector('button'));
  assert(releaseCatalog,'未进入慢目录读取');
  const pendingView=new WeakRef(editor());
  await click(()=>tabs()[2].querySelector('button'));
  await checkCompletion(profiles[0].id);
  await collect();
  assert(!pendingView.deref(),'慢目录请求保留了已销毁的编辑器');
  releaseCatalog();await pause();
  await checkCompletion(profiles[0].id);
  // 同一个编辑器连续刷新时，先发后到的目录也不能覆盖新目录。
  await selectConnection(0);
  const currentView=editor();
  deferCatalog=true;releaseCatalog=undefined;
  await click('[aria-label="刷新对象"]');
  assert(releaseCatalog,'未进入同一视图的慢目录刷新');
  await click('[aria-label="刷新对象"]');
  assert(editor()===currentView,'刷新目录意外重建了编辑器');
  await checkCompletion(profiles[0].id);
  releaseCatalog();await pause();
  await checkCompletion(profiles[0].id);
  // 同时挂起两次 IPC，快速切换后只应补发最后一份目录。
  const beforeBurst=catalogRead;
  deferCatalog=true;
  await click(()=>tabs()[3].querySelector('button'));
  const first=releaseCatalog;
  deferCatalog=true;
  await click(()=>tabs()[4].querySelector('button'));
  const second=releaseCatalog;
  assert(first!==second && catalogRead===beforeBurst+2,'一次慢读取阻塞了新标签');
  await click(()=>tabs()[5].querySelector('button'));
  const queuedView=new WeakRef(editor());
  for (const i of [6,7,8,9,2]) await click(()=>tabs()[i].querySelector('button'));
  assert(catalogRead===beforeBurst+2,'过期目录仍被派发');
  await pause();globalThis.gc();await pause();globalThis.gc();await pause();
  assert(!queuedView.deref(),'等待队列保留了已销毁的编辑器');
  second(true);await pause();
  assert(catalogRead===beforeBurst+3,'失败后未立即读取当前标签目录');
  await checkCompletion(profiles[0].id);
  first();await pause();
  assert(catalogRead===beforeBurst+3,'晚到的请求重新派发了旧标签');
  await checkCompletion(profiles[0].id);
  heapReport+=' · 两次慢读取、六次切换仅补发当前目录、失败恢复通过';
  // 重建语言扩展仍须保留折叠和非空选区。
  const longSql='/* 多行注释\n保持折叠\n*/\n'+Array.from({length:20},(_,i)=>'SELECT '+i+';').join('\n');
  editor().dispatch({changes:{from:0,to:sql.length,insert:longSql},selection:{anchor:0}});
  await pause();
  assert(foldCode(editor()) && foldedRanges(editor().state).size===1,'未建立 SQL 折叠');
  const selection={anchor:longSql.length-10,head:longSql.length-2};
  editor().dispatch({selection});
  await click(()=>tabs()[3].querySelector('button'));
  await click(()=>tabs()[2].querySelector('button'));
  await pause();
  assert(editor().state.doc.toString()===longSql,'长 SQL 切回后文档改变');
  assert(editor().state.selection.main.anchor===selection.anchor && editor().state.selection.main.head===selection.head,'切回后非空选区丢失');
  assert(foldedRanges(editor().state).size===1,'切回后折叠丢失');
  // 实际编辑器弹出字段候选并应用方括号，支持撤销、重做及跨连接切回。
  const field = profiles[0].id+'_'+catalogRead+'_199';
  const bracketSql = 'SELECT [orders99].['+field.slice(0,-1)+']';
  const completedSql = 'SELECT [orders99].['+field+']';
  editor().dispatch({changes:{from:0,to:editor().state.doc.length,insert:bracketSql},selection:{anchor:bracketSql.length-1}});
  editor().focus();
  const trigger = '.query-toolbar [aria-label="显示 SQL 补全"]';
  visible(trigger,'手动补全');
  assert(find(trigger).title.includes('Ctrl+Space'),'补全快捷键不可发现');
  editor().contentDOM.dispatchEvent(new CompositionEvent('compositionstart',{bubbles:true}));
  assert(editor().compositionStarted,'未进入输入法组字状态');
  const runAll = find('.query-toolbar button[title^="运行编辑器中的全部内容"]');
  assert(runAll && !runAll.disabled,'未找到可用的运行全部按钮');
  runAll.click();
  await pause();
  assert(!queries.length,'开始组字后运行全部提交了 SQL');
  for (const keys of [{key:'Enter',ctrlKey:true},{key:'Enter',metaKey:true},{key:'Enter'},{key:' ',ctrlKey:true}]) {
    const key = new KeyboardEvent('keydown',{...keys,bubbles:true,cancelable:true});
    editor().contentDOM.dispatchEvent(key);
    await pause();
    assert(!key.defaultPrevented && editor().compositionStarted && !queries.length,'组字期间拦截选词或提交了 SQL');
  }
  find(trigger).click();await pause();
  assert(!find('.cm-tooltip-autocomplete') && editor().state.doc.toString()===bracketSql,'组字期间触发了补全');
  editor().contentDOM.dispatchEvent(new CompositionEvent('compositionend',{bubbles:true}));await pause();
  const beforeClick = editor().state.selection;
  await click(trigger);
  assert(editor().hasFocus && editor().state.selection.eq(beforeClick),'手动补全未恢复光标和焦点');
  assert(editor().state.doc.toString()===bracketSql,'打开候选改变了草稿');
  await wait(()=>find('.cm-tooltip-autocomplete')?.textContent.includes(field),'方括号没有显示字段候选');
  const candidate = currentCompletions(editor().state).findIndex(option=>option.identifier===field);
  assert(candidate>=0,'方括号候选中缺少目标字段');
  editor().dispatch({effects:setSelectedCompletion(candidate)});
  // 遵守 CodeMirror 的候选防误触等待时间。
  await new Promise(resolve=>setTimeout(resolve,100));
  const accepted = acceptCompletion(editor());
  assert(accepted && editor().state.doc.toString()===completedSql,'方括号候选未正确应用 '+JSON.stringify({accepted,actual:editor().state.doc.toString(),expected:completedSql}));
  assert(undo(editor()) && editor().state.doc.toString()===bracketSql,'方括号补全无法撤销');
  assert(redo(editor()) && editor().state.doc.toString()===completedSql,'方括号补全无法重做');
  await click(()=>tabs()[3].querySelector('button'));
  await click(()=>tabs()[2].querySelector('button'));
  assert(editor().state.doc.toString()===completedSql,'切回后方括号 SQL 改变');
  assert(queries.length===0,'补全、撤销或切换意外执行查询');
  heapReport+=' · 慢目录切换、连续刷新、迟到响应、折叠与选区恢复通过';
  heapReport+=' · 工具栏补全、焦点、SQLite 方括号弹出、应用、撤销重做与切回通过';
}
async function stress() {
  async function heap() {
    assert(typeof globalThis.gc==='function' && performance.memory,'浏览器未提供堆内存观测');
    globalThis.gc();await pause();globalThis.gc();await pause();return performance.memory.usedJSHeapSize;
  }
  await openQuery();
  const baseline=await heap();
  await click('.tab.selected button:last-child');
  const opened=[];
  for (let n=0;n<16;++n) {
    await selectConnection(n%2);await openQuery();
    const code='SELECT '+n+';';editor().dispatch({changes:{from:0,insert:code},selection:{anchor:7}});await pause();
    await click('.query-toolbar .primary');
    assert(queries.at(-1).id===profiles[n%2].id && queries.at(-1).text.sql===code,'标签执行目标错位');
    opened.push(code);
  }
  for (let cycle=0;cycle<2;++cycle) for (let n=15;n>=0;--n) {
    await click(() => tabs()[n]?.querySelector('button'));
    assert(editor().state.doc.toString()==='SELECT '+n+';' && editor().state.selection.main.anchor===7,'多标签丢失草稿或选区');
    assert(all('.cm-editor').length===1 && all('tr.data-row').length<80,'后台标签保留活动编辑器或完整网格 DOM');
    assert(find('.status-target').textContent.includes(profiles[n%2].name),'状态栏目标错位');
  }
  const loaded=await heap();
  assert(resultRefs.length === 16 && resultRefs.every(ref => ref.deref()),'满载时缺少查询结果');
  find('[role=tree]').dispatchEvent(new KeyboardEvent('keydown',{key:'ArrowRight',bubbles:true}));
  await wait(() => lookups.includes('db-1'),'未加载连接目录');
  for (let n=2;n<12;++n) {
    await selectConnection(n);find('[role=tree]').dispatchEvent(new KeyboardEvent('keydown',{key:'ArrowRight',bubbles:true}));
    await wait(() => lookups.includes(profiles[n].id),'未加载连接目录');
  }
  const before=lookups.filter(id => id==='db-1').length;await selectConnection(1);
  assert(all('[role=treeitem]').length===1,'旧连接的目录缓存未被淘汰');
  find('[role=tree]').dispatchEvent(new KeyboardEvent('keydown',{key:'ArrowRight',bubbles:true}));
  await wait(() => lookups.filter(id => id==='db-1').length===before+1,'淘汰后没有重新读取目录');
  // 固定最后一个查询，分别从结果页和空白页关闭后台标签。测试夹具只持有行数组的弱引用。
  const last = opened.length-1;
  await click(() => tabs()[last].querySelector('button'));
  await click('.tab.selected .pin-tab');
  assert(tabs()[0].classList.contains('selected'),'固定后标签错位');
  if (innerWidth < 1000) await openQuery();
  for (let n=last;n>=1;--n) {
    await click(() => tabs()[n].querySelector('button:last-child'));
    await click('.confirm-action button.danger');
  }
  // 不切换连接或新建标签。虚拟时钟可能先于浏览器的焦点恢复回调推进，保留首次读数并静置复查。
  const deferred=[];
  async function retained(expected) {
    const live = () => resultRefs.flatMap((ref,i) => ref.deref() ? [i] : []);
    const used = await heap();
    const found = live();
    if (String(found)===String(expected)) return used;
    assert(expected.every(i => found.includes(i)),`仍在使用的结果被释放，预期 [${expected}]，实际 [${found}]`);
    let retry, after, deadline=performance.now()+2000;
    do {
      await new Promise(resolve => setTimeout(resolve,100));
      retry=await heap();
      after=live();
    } while (String(after)!==String(expected) && performance.now()<deadline);
    assert(String(after)===String(expected),`应保留 [${expected}]，首次 [${found}]，静置后 [${after}]`);
    deferred.push(`[${found}] → [${after}]`);
    return retry;
  }
  const one = await retained([last]);
  if (innerWidth >= 1000) await openQuery();
  assert(tabs().length===2 && !editor().state.doc.length && !find('.result-grid'),'空白页继承了其他查询');
  await click(() => tabs()[0].querySelector('button'));
  assert(editor().state.doc.toString()===opened[last] && editor().state.selection.main.anchor===7,'固定查询草稿或选区丢失');
  const mac = navigator.platform.startsWith('Mac');
  const shortcut = async (key,shiftKey=false) => {
    find('.cm-content').dispatchEvent(new KeyboardEvent('keydown',{key,ctrlKey:!mac,metaKey:mac,shiftKey,bubbles:true,cancelable:true}));
    await pause();
  };
  await shortcut('z');assert(!editor().state.doc.length,'切回后无法撤销输入');
  await shortcut(mac ? 'z' : 'y',mac);assert(editor().state.doc.toString()===opened[last],'切回后无法重做输入');
  await click(() => tabs()[1].querySelector('button'));
  await click(() => tabs()[0].querySelector('button:last-child'));
  await click('.confirm-action button.danger');
  await retained([]);
  await click('.tab.selected button:last-child');
  assert(!find('.cm-editor') && !find('.result-grid'),'关闭后编辑器或网格未释放');
  // 已保存的脚本可以一次关闭。保留一个固定查询和一个未保存的活动查询。
  for (let n=0;n<16;n++) {
    await selectConnection(n%2);await openQuery();
    editor().dispatch({changes:{from:0,insert:opened[n]},selection:{anchor:7}});await pause();
    if (n!==last) await click('[aria-label="另存为 SQL 文件"]');
    await click('.query-toolbar .primary');
  }
  assert(resultRefs.length===32 && resultRefs.slice(16).every(ref=>ref.deref()),'第二轮满载时缺少查询结果');
  await click('.tab:first-child .pin-tab');
  await click('[aria-label="关闭其他空闲标签"]');
  assert(tabs().length===2 && tabs()[0].querySelector('.pin-tab[aria-pressed=true]'),'批量关闭没有保留固定查询和活动查询');
  const bulk=await retained([16,31]);
  assert(editor().state.doc.toString()===opened[last] && editor().state.selection.main.anchor===7,'批量关闭丢失活动查询的内容或选区');
  await click('.tab:first-child button:last-child');
  await retained([31]);
  await click('.tab.selected button:last-child');
  await click('.confirm-action button.danger');
  assert(!tabs().length && find('.welcome'),'全部关闭后未回到首页');
  const closed=await retained([]);
  await openQuery();
  assert(!editor().state.doc.length && !find('.result-grid'),'新标签继承已关闭标签内容');
  assert(queries.length===32,'切换或关闭重放了查询');
  // 等待慢查询时，既要释放同一标签上次的结果，也要允许其他已关闭标签的结果回收。
  for (let n=0; n<2; n++) {
    if (n) { await selectConnection(1); await openQuery(); }
    editor().dispatch({changes:{from:0,insert:opened[n]}});await pause();
    await click('[aria-label="另存为 SQL 文件"]');
    await click('.query-toolbar .primary');
  }
  await retained([32,33]);
  // 同一标签重新运行前先确认滚动真的生效，避免未滚动的夹具误报通过。
  const gridTop = () => find('.result-grid')?.scrollTop;
  const firstResultRow = () => find('.result-grid .data-row')?.getAttribute('aria-rowindex');
  async function assertFirstResultRow(stage, expected) {
    await wait(() => find('.result-grid .data-row')?.textContent.includes(expected), stage + '未显示预期首行');
    const grid = find('.result-grid');
    assert(grid.clientHeight > 0 && grid.scrollHeight > grid.clientHeight, stage + '缺少可滚动的结果');
    assert(gridTop() === 0 && firstResultRow() === '2', stage + '没有从首行开始，偏移 ' + gridTop());
  }
  await wait(() => find('.result-grid')?.scrollHeight > find('.result-grid')?.clientHeight, '重跑对照缺少可滚动的结果');
  // 虚拟时钟下主动通知虚拟列表。后续切回标签时不再派发事件，也不重新设置位置。
  find('.result-grid').scrollTop = find('.result-grid').scrollHeight;
  find('.result-grid').dispatchEvent(new Event('scroll'));
  const atLastRow = () => {
    const grid = find('.result-grid');
    return grid?.scrollTop > 0 && Math.abs(grid.scrollHeight - grid.clientHeight - grid.scrollTop) <= 1
      && grid.querySelector('.data-row[aria-rowindex="5001"]')?.textContent.includes('查询 34 / 4999 /');
  };
  await wait(atLastRow, '重跑前未到达第 5000 行');
  await click(() => tabs()[0].querySelector('button'));
  await assertFirstResultRow('相邻标签','查询 33 / 0 /');
  await click(() => tabs()[1].querySelector('button'));
  await wait(atLastRow, '切回原查询后未恢复末行');
  assert(queries.length===34, '切换标签重放了查询');
  delayQueries = true;
  await click('.query-toolbar .primary');
  const [slow] = delayedQueries;
  await retained([32]);
  await click('[aria-label="关闭其他空闲标签"]');
  assert(tabs().length===1 && find('.tab button:last-child').disabled && !find('.result-grid'),'慢查询期间旧结果或标签状态错误');
  const waiting=await retained([]);
  const cancel='[aria-label="取消查询"]';
  await click(cancel);
  assert(!cancellations.length,'注册前发出了取消请求');
  slow.send({kind:'registered'});
  await wait(()=>cancellations[0]?.id===slow.id,'慢查询取消请求未送达原目标');
  cancellations[0].reject(Error('临时故障'));
  await wait(()=>!find(cancel).disabled && find('.results').textContent.includes('临时故障'),'取消失败无法重试');
  slow.send({kind:'executing'});slow.preview('原查询');await pause();
  await assertFirstResultRow('同标签重跑预览','原查询');
  await click(cancel);
  assert(cancellations.length===2 && cancellations[1].id===slow.id,'重试取消目标错误');
  await selectConnection(0);await openQuery();
  editor().dispatch({changes:{from:0,insert:'SELECT 2;'}});await pause();
  await click('.query-toolbar .primary');
  const parallel=delayedQueries[1];
  parallel.send({kind:'registered'});parallel.preview('并行任务');await pause();
  await retained([34,35]);
  slow.finish(true);await pause();
  await retained([35]);
  assert(find('.result-grid').textContent.includes('并行任务') && find('.export').disabled,'后台取消覆盖了活动预览');
  await click('.tab:first-child button');
  assert(find('.result-header').textContent.includes('已取消') && !find('.tab button:last-child').disabled,'取消终态错误');
  await click('.query-toolbar .primary');
  const next=delayedQueries[2];
  next.send({kind:'registered'});next.preview('新请求');await pause();
  await assertFirstResultRow('取消后重跑预览','新请求');
  cancellations[1].reject(Error('旧任务取消迟到'));slow.preview('过期数据');slow.end();await pause();
  assert(find('.result-grid').textContent.includes('新请求') && !find('.results').textContent.match(/过期数据|旧任务取消迟到/),'旧任务影响新查询');
  await retained([35,36]);
  next.finish(false);next.end();await pause();
  await retained([35]);
  assert(find('.result-grid').textContent.includes('最终结果') && !find('.export').disabled,'预览未被终态替换');
  await assertFirstResultRow('完整结果','最终结果');
  await click('.tab:nth-child(2) button');
  assert(find('.result-grid').textContent.includes('并行任务') && editor().state.doc.toString()==='SELECT 2;','并行查询内容丢失');
  parallel.finish(false);parallel.end();await pause();
  await retained([]);
  assert(queries.length===37 && queries.slice(-3).map(q=>q.id).join(',')==='db-1,db-0,db-1','并行或取消改变了执行目标或次数');
  heapReport=' · GC 后堆内存 MiB 空白 '+(baseline/1048576).toFixed(2)+' / 16 标签 '+(loaded/1048576).toFixed(2)+' / 固定 1 份 '+(one/1048576).toFixed(2)+' / 批量保留 2 份 '+(bulk/1048576).toFixed(2)+' / 全部关闭 '+(closed/1048576).toFixed(2);
  heapReport+=' / 慢查询等待中 '+(waiting/1048576).toFixed(2)+' · 并行、重试取消与迟到回执'+(deferred.length?' · 静置复核 '+deferred.join('，'):'');
  assert(closed < loaded,'关闭后堆内存未下降'+heapReport);
  // 保存后再执行，排除未保存文本触发的关页保护。写入只由 mockIPC 模拟。
  const sql = 'UPDATE orders SET amount = 60 WHERE id = 10;';
  editor().dispatch({changes:{from:0,to:editor().state.doc.length,insert:sql}});await pause();
  await click('[aria-label="另存为 SQL 文件"]');
  await click('.query-toolbar .primary');
  const write=delayedQueries[3];
  write.send({kind:'registered'});write.send({kind:'executing'});
  await click('.tab:first-child button');
  write.unknown();await pause();
  write.preview('迟到的写入进度');write.end();await pause();
  assert(find('.result-grid')?.textContent.includes('最终结果') && !find('.results').textContent.includes('写入结果未知'), '后台写入覆盖了活动结果');
  await click('[aria-label="关闭其他空闲标签"]');
  assert(tabs().length===2, '批量关闭丢弃了待核对的写入');
  await click('.tab:nth-child(2) button');
  assert(editor().state.doc.toString()===sql && !find('.result-grid') && find('.result-header').textContent.includes('写入结果未知'), '切回后丢失未知状态或显示了迟到结果');
  assert(all('.results [role=alert]').some(node=>node.textContent.includes('核对数据库中的实际变更')), '缺少写入核对提示');
  await click('.tab.selected button:last-child');
  const dialog=find('.confirm-action');
  assert(dialog?.textContent.includes('写入结果待核对') && !dialog.textContent.includes('未保存') && dialog.querySelector('button')===document.activeElement, '待核对写入关闭提示或默认焦点错误');
  await click('.confirm-action button');
  const lastWrite=queries.at(-1);
  assert(tabs().length===2 && queries.length===38 && lastWrite.id==='db-0' && lastWrite.text.revision==='r0' && lastWrite.text.sql===sql, '取消关闭丢失原目标或重复执行写入');
  heapReport+=' · 后台写入结果未知、迟到进度与关闭保护';
}
async function testWriteApproval() {
  const polls = () => ipcCalls.filter(([cmd]) => cmd==='pending_agent_writes').length;
  const button = label => all('.agent-write-approval button').find(node=>node.textContent===label);
  const choose = label => click(()=>button(label));
  const minutes = () => find('.approval-actions input');
  const cancel = async () => {
    find('#agent-write-approval').dispatchEvent(new Event('cancel',{cancelable:true}));
    await pause();
  };
  async function check(n) {
    await wait(()=>find('.approval-detail')?.textContent.includes('write-'+n),'未显示请求 '+n);
    assert(document.activeElement===button('拒绝') && minutes().value==='15','请求继承了焦点或时长 '+n);
    assert(button('拒绝').getAttribute('aria-describedby')==='approval-scope','拒绝按钮未关联当前授权范围');
    const env = find('#approval-environment');
    assert(env?.textContent.trim()===(n===2?'未设置':'生产环境 · PROD') && env.dataset.production===String(n!==2),'环境或生产提示错误');
    const detail = find('.approval-detail').textContent;
    assert(detail.includes(n===2?'本机 HTTP':'本机 stdio') && detail.includes('无法核实应用名称') && detail.includes('自动化 '+n),'接入来源或密钥错误');
    assert(detail.includes('重新提交原请求') && detail.includes('无法在工作台撤销'),'缺少执行或撤销提示');
    visible('.approval-actions','操作区');visible('.approval-detail','详情区');
    for (const element of all('.agent-write-approval, .approval-detail, .approval-actions'))
      assert(element.scrollWidth<=element.clientWidth+1,'写入弹窗横向溢出');
  }
  await check(1);
  const detail=find('.approval-detail').textContent;
  assert(detail.includes('= NULL') && detail.includes('= "NULL"') && detail.includes('第一行\\n'),'写入摘要丢失类型或换行');
  await choose('仅允许本次');
  assert(find('.approval-actions [role=alert]')?.textContent.includes('提交失败'),'失败未提示');
  await check(1);
  for (const value of ['','0','1.5','1441','1','1440']) {
    await set(minutes(),value);
    assert(button('限时允许').disabled===!['1','1440'].includes(value),'限时范围错误 '+value);
  }
  deferRead = true;
  await wait(()=>releaseRead,'未拦截旧轮询');
  const delayed = polls();
  await new Promise(resolve => setTimeout(resolve, 1300));
  assert(polls()===delayed, '慢轮询期间重复申请读取队列');
  await choose('限时允许');await check(2);
  assert(polls()===delayed+1, '完成决定后未立即读取新队列');
  releaseRead();await pause();await check(2);
  assert(decisions[0]?.seconds===86400 && !button('允许到本次会话结束'),'限时或 HTTP 会话选项错误');
  await choose('此连接默认允许…');
  assert(document.activeElement===button('取消'),'默认允许缺少取消焦点');
  const scope = find('#approval-scope');
  assert(scope.getAttribute('aria-live')==='polite' && scope.getAttribute('aria-atomic')==='true','风险说明需完整播报');
  assert(find('#agent-write-approval').getAttribute('aria-describedby')==='approval-environment approval-impact','审批弹窗说明不完整');
  assert(button('取消').getAttribute('aria-describedby')===scope.id,'取消按钮未关联默认允许范围');
  assert(scope.textContent.includes('所有 SQLite 写入都将免确认') && find('#approval-scope').textContent.includes('恢复每次确认'),'缺少影响范围和恢复路径');
  await cancel();await check(2);
  assert(decisions.length===1,'取消二次确认时发出了决定');
  await choose('此连接默认允许…');
  failRead = true;
  await wait(()=>find('.approval-actions [role=alert]')?.textContent.includes('重新连接'),'未提示读取中断');
  assert(button('仅允许本次')?.disabled && button('限时允许')?.disabled && button('此连接默认允许…')?.disabled && !button('拒绝').disabled,'队列读取失败后仍可允许');
  failRead = false;
  await wait(()=>button('仅允许本次') && !button('仅允许本次').disabled,'未恢复请求');
  await check(2);
  await choose('此连接默认允许…');
  writes.shift();await check(3);
  assert(!button('确认默认允许') && decisions.length===1,'已撤销请求的二次确认仍然有效');
  await cancel();await check(4);
  await choose('拒绝并关闭');
  assert(releaseDecision && button('仅允许本次').disabled,'等待决定时未锁定允许按钮');
  await cancel();
  await check(5);
  await choose('此连接默认允许…');
  releaseDecision();await pause();
  assert(document.activeElement===button('取消') && decisions.length===3,'上一条迟到的回执打断当前确认或重复提交');
  await cancel();await check(5);
  await choose('允许到本次会话结束');await check(6);
  writes[1].expiresAt = (Date.now()+850)/1000;
  await choose('仅允许本次');await check(7);
  await choose('此连接默认允许…');
  await check(8);
  await choose('此连接默认允许…');await choose('确认默认允许');
  assert(!find('#agent-write-approval') && decisions.map(d=>d.kind).join(',')==='timed,deny,deny,session,once,default','决定顺序或过期处理错误');
  assert(document.documentElement.dataset.theme===theme,'写入弹窗主题错误');
  await pause();
  const reads = nameReads;
  assert(reads > 0, '未观察到连接名称读取');
  const before = polls();
  await wait(()=>polls()>before, '空闲时未检查审批队列');
  await pause();
  assert(nameReads===reads, '空队列触发连接列表重新计算，额外读取 '+(nameReads-reads)+' 次');
}
const buttonText = (container,label) => () => all(container+' button').find(node=>node.textContent===label);
const mcpNav = label => click(buttonText('.mc-nav',label));
function checkMcpLayout() {
  for (const selector of ['.mc-nav','.mc-content','.mc-bar']) {
    const node=find(selector);
    assert(node.scrollWidth<=node.clientWidth,selector+' 横向溢出');
  }
  visible('.mc-bar [aria-label="刷新 MCP"]','刷新 MCP');
  visible('.mc-nav button:last-child','返回工作台');
}
async function openMcp() {
  await click('.global-tools .mcp-trigger');
  await wait(()=>find('.mc-content:not([inert]) .issue-key'),'未进入 MCP 密钥列表');
  assert(find('.mc-nav [aria-current="page"]')?.textContent==='密钥' && !find('.settings[open]'),'MCP 快捷入口未进入独立工作区');
  checkSelectedRow('.mc-nav [aria-current="page"]');
  visible('.issue-key','创建密钥');
  checkMcpLayout();
}
async function createKey() {
  await click('.issue-key');
  await wait(()=>find('.mcp-modal[open] [aria-label="密钥名称"]'),'创建密钥窗口未打开');
  visible('.mcp-modal .primary','提交创建密钥');
  assert(find('.mcp-modal .primary').disabled,'允许提交空名称');
  await set(find('[aria-label="密钥名称"]'),fixtureClient.name);
  await click('.mcp-modal .primary');
  await wait(()=>find('.mc-content:not([inert]) .mc-heading h2')?.textContent===fixtureClient.name,'签发后未进入新密钥');
  assert(find('.mc-tabs [aria-pressed=true]')?.textContent==='数据库权限' && find('.mc-empty')?.textContent.includes('暂无精确清单'),'新密钥未进入空授权页');
  assert(!ipcCalls.some(([cmd])=>cmd==='reveal_agent_key' || cmd==='pair_agent'),'创建密钥时自动读取了原文或授予了对象权限');
}
async function editKeyGrant() {
  await openMcp();
  await click('.mc-keys .mc-name');
  if (retryDirectory) {
    await click(buttonText('.mc-grant-row','编辑'));
  } else {
    await click('.mc-empty button.primary');
    await click('.mc-pick-row input');
    await click('.mc-bottom .primary');
  }
  await wait(()=>find('.agent-dialog[open] .agent-context bdi')?.textContent===fixtureClient.name,'密钥未带入授权编辑器');
  assert(find('#agent-heading bdi').textContent===profiles[0].name,'编辑器目标连接错误');
}
async function viewTable(name) {
  if (!find('.access-objects').checkVisibility()) await click('.access-tabs button:first-child');
  await click('[aria-label="查看 '+name+'"]');
  await wait(()=>find('.field-heading strong')?.textContent===name,'未切换到 '+name);
}
async function permissionTab(write) {
  const tab=write ? '.agent-mode button:last-child' : '.agent-mode button:first-child';
  if (!find(tab+'[aria-pressed=true]')) await click(tab);
  assert(find(tab+'[aria-pressed=true]') && !find(write ? '.agent-columns' : '.write-actions'),'读取和写入未分栏');
}
async function test() {
  await import('../src/main');
  await wait(() => all('.connection-row').length===profiles.length && !find('.title-actions button:nth-child(2)').disabled,'未加载连接或设置');
  if (params.has('w')) assert(innerWidth===+params.get('w') && innerHeight===+params.get('h'),'内容区尺寸不符');
  if (stage!=='agent-write') await selectConnection(0);
  if (stage==='agent-write') await testWriteApproval();
  else if (stage==='stress') await stress();
  else if (stage==='sql-catalog') await catalogSessions();
  else if (stage==='sql-session') await editorSessions();
  else {
    await openQuery();editor().dispatch({changes:{from:0,insert:'SELECT id, customer, status, amount\nFROM orders\nORDER BY id;'}});await pause();
    await click('.query-toolbar .primary');
    if (stage==='welcome') {
      const search = find('input[aria-label="搜索连接"]');
      await click('.group-toggle');
      assert(!find('.connection-row.active') && find('.group-toggle[aria-expanded=false]'), '折叠连接分组失败');
      await set(search, '本地 开发');
      assert(all('.connection-row').length===1 && find('.connection-row.active'), '组合筛选未在折叠组内查找');
      search.focus();
      search.dispatchEvent(new KeyboardEvent('keydown',{key:'ArrowDown',bubbles:true}));
      assert(document.activeElement === find('.connection-row.active > button'), '连接搜索向下未进入结果');
      await set(search,'无匹配的数据源');
      await click('.connection-list .side-note button');
      assert(document.activeElement===search && !search.value && find('.group-toggle[aria-expanded=false]'), '连接清空后丢失焦点或折叠状态');
      await click('.group-toggle');
      await click('[aria-label="首页"]'); visible('.welcome h1','首页标题'); visible('.welcome-actions .primary','首页查询');
      assert(find('.welcome-row')?.textContent.includes('本地分析') && find('.tab'),'返回首页后丢失收藏或标签');
      checkSelectedRow('.welcome-row[aria-pressed=true]');
      const logo = theme==='dark' ? 'dbspoke-dark.svg' : 'dbspoke-full.svg';
      await checkLogo('.brand img', 'dbspoke.svg');
      await checkLogo('.welcome header img', logo);
      await click('.brand');
      await checkLogo('.settings[open] .preference img', logo);
      await click('.settings > footer .primary');
      await click('.all-connections');
      assert(all('.quick-find [role=option]').length===profiles.length,'首页连接查找漏掉连接');
      await click('.quick-find [aria-label="关闭查找"]');
    } else if (stage==='sources') {
      await click('.title-actions button:nth-child(2)'); visible('.source-chooser input','查找数据源'); visible('[data-driver=sqlite]','常用数据源');
      const field = find('.source-chooser input');
      const before = field.getBoundingClientRect();
      await set(field,'本地 sqlite');
      field.dispatchEvent(new KeyboardEvent('keydown',{key:'ArrowDown',bubbles:true}));
      assert(document.activeElement?.dataset.driver==='sqlite', '组合搜索后未聚焦 SQLite');
      document.activeElement.dispatchEvent(new KeyboardEvent('keydown',{key:'ArrowUp',bubbles:true}));
      assert(document.activeElement===field, '数据源首行向上未回到搜索框');
      for (const value of ['本地','没有此分类','']) {
        await set(field, value);
        const after = field.getBoundingClientRect();
        assert(document.activeElement === field && Math.abs(before.top - after.top) < 1 && Math.abs(before.left - after.left) < 1,
          '搜索结果变化时数据源输入框移动或失焦');
        visible('.profile-dialog .dialog-footer', '选源底栏');
      }
    } else if (stage==='export') {
      await click('[aria-label="本地筛选和显示列"]');await set(find('.result-filters input'),'已确认');await click('.column-checks input');
      await click('.export');visible('.export-dialog .primary','保存位置');
      assert(find('.export-dialog').textContent.includes('333 行 × 3 列'),'导出区域错误');
    } else if (stage==='quick') {
      checkSelectedRow('.connection-row.active');
      await openQuery();
      checkSelectedRow('.tab.selected', '.tab:not(.selected)');
      await click('.tab-list-button');
      const field=find('.quick-find input');
      assert(all('.quick-find [role=option]').length===2, '标签查找混入连接或操作');
      await set(field,'无法命中');
      await click('.quick-find footer button');
      assert(document.activeElement===field && !field.value, '清除查找后未恢复输入焦点');
      await set(field,'本地 查询 1');
      assert(all('.quick-find [role=option]').length===1, '多个关键词未定位到查询');
      field.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',bubbles:true}));await pause();
      assert(tabs()[0].classList.contains('selected') && find('.result-grid'), '查找切换后未恢复结果');
      await click('[aria-label="快速查找"]'); visible('.quick-find input','快速查找');visible('.quick-find [aria-selected=true]','选中项');
      checkSelectedRow('.quick-find [aria-selected=true]');
    } else if (stage==='settings') {
      await click('[aria-label="设置"]');await click('.settings nav button:nth-child(2)');
      checkSelectedRow('.settings nav [aria-current="page"]');
      const settingsSearch=find('[aria-label="搜索设置"]');
      await set(settingsSearch,'外观 字号');
      assert(find('#pref-uiFontSize') && !find('#pref-fontSize'), '组合搜索混入其他分类');
      await set(settingsSearch,'无此设置');
      await click('.settings-empty button');
      assert(document.activeElement===settingsSearch && !settingsSearch.value, '清除设置筛选后未回焦');
      visible('.settings .dialog-footer .primary','设置完成');visible('#pref-theme','主题');visible('#pref-density','密度');
    } else if (stage==='connection') {
      await click('[aria-label="编辑连接 本地分析 · 订单"]');visible('.profile-dialog .dialog-header','连接标题');
      visible('.profile-dialog .dialog-footer [type=submit]','保存连接');visible('#connection-name','连接名称');
    } else if (['agent','agent-key','agent-drafts','agent-groups'].includes(stage)) {
      const sqlBefore=editor().state.doc.toString(), tabCount=tabs().length;
      await openMcp();
      if (stage==='agent') {
        await mcpNav('设置');
        await wait(()=>find('.service-line input')?.value==='http://127.0.0.1:18765/mcp','全局设置接入信息错误');
        visible('.service-line [aria-label="接入接口"]','接口');
        checkMcpLayout();
        const selector = '[aria-label="全局 Agent 写入默认行为"]';
        const requests = () => ipcCalls.filter(([name]) => name==='change_agent_policy').map(([,args]) => args);
        assert(find(selector).value==='disabled','新工作区应禁止 Agent 写入');
        await set(find(selector),'confirm');
        await wait(()=>find('#confirm-message')?.textContent.includes('不会授予写入权限'),'开启逐次确认缺少授权说明');
        assert(document.activeElement?.textContent==='取消' && globalWrite==='disabled','预览应默认取消，保留禁止写入');
        await click('.confirm-action button:last-child');
        await wait(()=>!find(selector).disabled && find(selector).value==='confirm','保存后未重新加载逐次确认');
        assert(requests().length===2 && !requests()[0].apply && requests()[1].apply && globalWrite==='confirm','逐次确认应先预览再保存一次');
        const mode=find(selector);
        assert(mode.clientWidth>=parseFloat(getComputedStyle(mode).fontSize)*9,'默认写入方式文字空间不足');
        await mcpNav('返回工作台');
        await wait(()=>!find('.mc-workspace'),'MCP 工作区未关闭');
        assert(tabs().length===tabCount && editor().state.doc.toString()===sqlBefore,'返回工作台后丢失查询标签或 SQL 草稿');
        await wait(()=>find('.result-grid tr.data-row'),'返回工作台后丢失查询结果');
        await click('.global-tools [aria-label="设置"]');
        await click(buttonText('.settings nav','MCP 管理'));
        const control = await wait(()=>find(selector+':not(:disabled)'),'重新打开后缺少全局策略');
        assert(control.value==='confirm','重新打开后丢失逐次确认');
        await set(control,'disabled');
        await wait(()=>find('#confirm-message'),'全局写入变更缺少预览');
        const message = find('#confirm-message').textContent;
        assert(message.includes('每次确认') && message.includes('禁止') && message.includes('需再次授权'),'全局禁写缺少重新授权提醒');
        await click('.confirm-action button:first-child');
        assert(control.value==='confirm' && requests().filter(args=>args.apply).length===1,'取消后保存了全局写入策略');
        const before = requests().length;
        for (const preview of [false, true]) {
          await set(control,'allow');
          await wait(()=>find('#confirm-message')?.textContent.includes('SQLite'),'免确认写入缺少范围提醒');
          assert(document.activeElement?.textContent==='取消','免确认写入提醒未默认聚焦取消');
          assert(requests().length===before,'确认风险前已提交策略变更或预览');
          if (preview) {
            await click('.confirm-action button:last-child');
            await wait(()=>find('#confirm-message')?.textContent.includes('独立设置'),'写入预览缺少分组和连接的影响说明');
            assert(document.activeElement?.textContent==='取消','全局写入预览未默认聚焦取消');
            const request = requests().at(-1);
            assert(requests().length===before+1 && request.apply===false && request.settings.write==='allow','写入预览不应保存设置');
          }
          await click('.confirm-action button:first-child');
          await wait(()=>!control.disabled && !find('#confirm-message'),'取消后写入策略仍被锁定');
          assert(control.value==='confirm' && requests().filter(args=>args.apply).length===1,'取消默认允许后写入策略发生变化');
        }
      } else if (stage==='agent-key') {
        await createKey();
        visible('.mc-meta .mc-copy','复制密钥');
        await click(buttonText('.mc-tabs','接入配置'));
        const keyInput=find('.mc-secret [aria-label="密钥"]');
        const masked=()=>keyInput.type==='password' && !keyInput.value.includes(mockSecret);
        assert(masked() && !find('.mc-config').textContent.includes(mockSecret),'密钥未遮挡');
        visible('.mc-secret .mc-copy','接入配置复制密钥');
        const copied=[];
        Object.defineProperty(navigator,'clipboard',{value:{writeText:async value=>copied.push(value)},configurable:true});
        for (let n=1;n<=2;n++) {
          await click('.mc-secret .mc-copy');
          assert(copied.length===n && copied.at(-1)===mockSecret && masked() && ipcCalls.filter(([cmd])=>cmd==='reveal_agent_key').length===n,'重复复制未重新读取密钥或暴露原文');
        }
        await click('[aria-label="显示密钥"]');
        assert(keyInput.type==='text' && keyInput.value===mockSecret,'手动显示密钥失败');
        window.dispatchEvent(new Event('blur'));
        await wait(masked,'失焦未清除密钥原文');
        await click(buttonText('.mc-config','重新检测'));
        await wait(()=>find('.mc-config > [role=status]')?.textContent.includes('认证通过'),'本机密钥认证未通过');
        assert(['接口检测通过','0 个可见','暂无成功记录'].every(s=>find('.mc-config').textContent.includes(s)),'服务状态、授权或调用记录混淆');
        checkMcpLayout();
      } else if (stage==='agent-groups') {
        // 在关闭创建窗口的下一帧之前进入连接筛选，迟到的回焦不应抢占输入框。
        const schedule = window.requestAnimationFrame;
        const queued = [];
        window.requestAnimationFrame = callback => queued.push(callback);
        try {
          await createKey();
          await click('.mc-empty button.primary');
          await wait(()=>find('[aria-label="搜索授权连接"]:enabled'),'签发后无法继续筛选连接');
        } finally {
          window.requestAnimationFrame = schedule;
          for (const callback of queued) callback(performance.now());
        }
        const search=find('[aria-label="搜索授权连接"]'),go=find('.mc-bottom button.primary');
        const matches=()=>all('.mc-pick-row');
        assert(go.disabled && matches().length===memberCount+1,'未选连接时允许授权或连接数量不符');
        assert(document.activeElement===search,'关闭密钥弹窗后抢走筛选框焦点：'+document.activeElement?.className);
        search.dispatchEvent(new CompositionEvent('compositionstart',{bubbles:true}));
        await set(search,'kaifa');
        assert(matches().length===memberCount+1 && document.activeElement===search,'组字期间提前筛选或丢失焦点');
        await set(search,'开发环境');
        search.dispatchEvent(new CompositionEvent('compositionend',{bubbles:true}));await pause();
        assert(matches().length===memberCount && go.disabled,'分组筛选混入其他连接');
        await set(search,'不存在的连接');
        assert(!matches().length && go.disabled && find('.mc-scroll [role=status]'),'空结果仍可前往授权或缺少提示');
        await set(search,'本地分析');
        assert(matches().length===1 && find('.mc-section strong').textContent==='开发环境' && ['本地分析 · 订单','本地','SQLite','无精确清单'].every(s=>matches()[0].textContent.includes(s)),'缺少目标分组、环境、类型或授权状态');
        await set(search,'SQLITE');
        assert(matches().length===memberCount+1 && go.disabled,'驱动匹配或选择状态错误');
        await set(search,'测试连接 002');
        assert(matches().length===1 && find('.mc-pick-row bdi').textContent==='测试连接 002' && go.disabled,'唯一匹配目标错误或未经勾选即授权');
        assert(document.activeElement===search,'唯一匹配后丢失筛选焦点');
        await click('.mc-pick-row input');
        await set(search,'订单');
        assert(!go.disabled && find('.mc-bottom [role=status]').textContent.includes('筛选隐藏 1 个') && !find('.mc-pick-row input').checked,'跨搜索选择错误');
        profiles[1].sqlRevision='replaced';
        await click('[aria-label="刷新 MCP"]');
        await wait(()=>go.disabled && find('.mc-bottom [role=status]').textContent.includes('已排除变更目标'),'目标变更后仍可授权');
        checkMcpLayout();
        await mcpNav('数据库权限');
        await click(buttonText('.mc-heading','分组权限'));
        const groupKey=find('[aria-label="分组权限密钥"]');
        assert(!groupKey.value && !find('.mcp-group-policy'),'未选择密钥时带入了其他密钥的策略');
        await set(groupKey,'fixture');
        await wait(()=>find('.mcp-group-row strong'),'未显示分组');
        assert(find('.mcp-group-row strong').textContent==='开发环境' && find('.mcp-group-row').textContent.includes(memberCount+' 个连接'),'分组内容未载入');
        await wait(()=>find('.mcp-group-policy button.bordered')?.textContent==='独立设置','未显示此密钥的分组策略：'+(find('.mcp-group-row')?.innerText ?? '分组行不存在'));
        const groupRow=find('.mcp-group-row');
        assert(groupRow.querySelector('[data-rules=group]') && groupRow.querySelector('[data-rules=resource]'),'缺少密钥分组规则或资源控制');
        await click('.mc-group-advanced > summary');
        const renameButton=groupRow.querySelector(':scope > button.bordered');
        const deleteButton=groupRow.querySelector(':scope > button:last-child');
        assert(renameButton.offsetWidth<groupRow.clientWidth/2 && deleteButton.offsetWidth<groupRow.clientWidth/2,'分组管理操作占满整行');
        assert(renameButton.getBoundingClientRect().bottom<=find('.mcp-group-policy').getBoundingClientRect().top,'重命名与策略重叠');
        const groupSummary=()=>find('.mcp-group-policy > small')?.textContent ?? '';
        assert(groupSummary().includes('Agent 写入策略 每次确认') && !find('.mcp-group-policy .access-choices'),'跟随分组需展示写入确认方式并隐藏无效操作');
        assert(find('.mcp-group-policy').scrollWidth<=find('.mcp-group-policy').clientWidth,'分组摘要横向溢出');
        await click('.mcp-group-policy button.bordered');
        await wait(()=>find('.confirm-action'),'建立分组独立策略时未显示确认');
        assert(document.activeElement?.textContent==='取消','分组策略确认未默认聚焦取消');
        await click('.confirm-action button:first-child');
        assert(find('.mcp-group-policy button.bordered')?.textContent==='独立设置','取消独立设置改变了分组策略');
        await click('.mcp-group-policy button.bordered');
        await wait(()=>find('.confirm-action'),'再次建立分组独立策略时未显示确认');
        await click('.confirm-action button.danger');
        const defaultAccess='[aria-label="开发环境默认权限"]';
        await wait(()=>find(defaultAccess),'分组独立策略未加载');
        assert(find(defaultAccess).value==='structure','独立策略没有代入上级默认权限');
        assert(groupSummary().includes('独立策略') && groupKey.value==='fixture','独立策略未关联当前密钥');
        assert(!groupSummary().includes('Agent 写入策略') && find('.mcp-group-policy .access-choices')?.children.length===2,'独立分组应使用可编辑策略和两项上级操作');
        await set(groupKey,'second');
        await wait(()=>find('.mcp-group-policy [role=alert] button'),'分组读取失败缺少重试');
        assert(!find('.mcp-group-policy').textContent.includes('独立策略') && !find(defaultAccess),'分组读取失败仍显示独立配置');
        assert(!groupSummary(),'读取失败时不应保留上一把密钥的写入提示');
        await click('.mcp-group-policy [role=alert] button');
        await wait(()=>groupKey.value==='second' && groupSummary().includes('跟随全局默认') && !find(defaultAccess),'切换后仍显示前一密钥的配置');
        assert(groupSummary().includes('Agent 写入策略 每次确认'),'重新读取后缺少写入确认方式');
        await set(groupKey,'fixture');
        await wait(()=>groupSummary().includes('独立策略') && find(defaultAccess)?.value==='structure','切回后分组策略错误');
        await set(find(defaultAccess),'deny');
        await wait(()=>find('.confirm-action'),'修改分组默认权限时未显示确认');
        await click('.confirm-action button.danger');
        await wait(()=>find(defaultAccess)?.value==='deny','分组默认权限没有持久化');
        const groupWrite = '[aria-label="开发环境 Agent 写入策略"]';
        await set(find(groupWrite),'allow');
        await wait(()=>find('.confirm-action')?.textContent.includes('每次确认 → 默认允许'),'分组预览缺少写入变化');
        await click('.confirm-action button.danger');
        await wait(()=>find('.confirm-action')?.textContent.includes('启用默认允许'),'分组开启免确认写入缺少二次确认');
        assert(document.activeElement?.textContent==='取消','分组免确认写入未默认取消');
        await click('.confirm-action button:first-child');
        assert(find(groupWrite).value==='confirm','取消二次确认后改变了分组写入策略');
        const groupUpdates=ipcCalls.filter(([name])=>name==='change_agent_scope_policy');
        assert(groupUpdates.length===2 && groupUpdates[0][1].update.settings.defaultAccess==='structure' && groupUpdates[0][1].update.followsParent===false && groupUpdates[1][1].update.settings.defaultAccess==='deny','分组策略代入内容或保存范围错误');
        await click('.mcp-group-row button.bordered');
        await set(find('[aria-label="开发环境分组名称"]'),'   ');
        assert(find('.mcp-group-rename button:first-of-type').disabled,'空白分组名称可提交');
        await set(find('[aria-label="开发环境分组名称"]'),'未保存名称');
        find('[aria-label="开发环境分组名称"]').dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}));await pause();
        assert(find('.mcp-group-row strong')?.textContent==='开发环境' && ipcCalls.filter(([name])=>name==='rename_agent_group').length===0,'取消重命名仍然修改了分组');
        await click('.mcp-group-row button.bordered');
        await set(find('[aria-label="开发环境分组名称"]'),' 只读分析组 ');
        const renameInput=find('[aria-label="开发环境分组名称"]');
        for (const ime of [{isComposing:true},{keyCode:229}]) {
          renameInput.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',...ime,bubbles:true,cancelable:true}));await pause();
          assert(find('.mcp-group-rename') && ipcCalls.filter(([name])=>name==='rename_agent_group').length===0,'输入法组字状态触发了分组保存');
        }
        renameInput.dispatchEvent(new KeyboardEvent('keydown',{key:'Enter',bubbles:true}));
        await wait(()=>find('.mcp-group-row strong')?.textContent==='只读分析组','保存后分组名称未更新');
        await click('.mcp-group-row button.bordered');
        await set(find('[aria-label="只读分析组分组名称"]'),'隔离分析组');
        await click('.mcp-group-rename button:first-of-type');
        await wait(()=>find('.mcp-group-row strong')?.textContent==='隔离分析组','按钮保存后分组名称未更新');
        const rename=ipcCalls.filter(([name])=>name==='rename_agent_group');
        assert(rename.length===2 && rename[0][1].name==='只读分析组' && rename[0][1].revision===0 && rename[1][1].name==='隔离分析组' && rename[1][1].revision===1,'键盘或按钮重命名请求内容、版本或次数错误');
        await click('.mcp-members summary');
        const memberSearch = () => find('.mcp-members .member-tools input');
        const batchCalls = () => ipcCalls.filter(([name])=>name==='change_group_members').map(([,args])=>args);
        assert(all('.mcp-members .restore-list label').length===memberCount,'包含组外连接或缺少成员');
        await click('.mcp-members .member-tools button');
        await click('.mcp-members [data-action="readOnly"]');
        await wait(()=>find('.confirm-action'),'批量只读缺少预览');
        assert(document.activeElement?.textContent==='取消' && Object.keys(batchCalls()[0].selection.targets).length===memberCount,'默认焦点或批量范围错误');
        await click('.confirm-action button:first-child');
        assert(batchCalls().length===1 && !batchCalls()[0].apply,'取消后仍执行了批量更新');
        await click('.mcp-members .member-tools button:last-child');
        await set(memberSearch(),'订单');
        await click('.mcp-members .member-tools button');
        await set(memberSearch(),'无匹配成员');
        assert(find('.mcp-members [role="status"]').textContent.includes('筛选隐藏 1'),'未展示隐藏选择');
        await click('.mcp-members [data-action="deny"]');
        await wait(()=>find('.confirm-action')?.textContent.includes('本地分析 · 订单'),'缺少隐藏连接预览');
        await click('.confirm-action button.danger');
        await wait(()=>find('.mcp-members [role="alert"]')?.textContent.includes('分组授权已改变'),'冲突未提示');
        await wait(()=>!find('.mcp-members [data-action="deny"]').disabled,'冲突后选择丢失');
        await click('.mcp-members [data-action="deny"]');
        await click('.confirm-action button.danger');
        await wait(()=>find('.mcp-members').textContent.includes('已保存 1 个连接'),'重试未保存');
        const batches=batchCalls();
        assert(batches.length===5 && !batches[3].apply && batches[4].apply && batches[3].selection.stateRevision>batches[2].selection.stateRevision && JSON.stringify(batches[4].selection.targets)==='{"db-0":"r0"}','未重新预览或保存范围错误');
        await set(memberSearch(),'订单');
        await click('.mcp-members .member-tools button');
        await click('.mcp-members [data-action="follow"]');
        await wait(()=>find('.confirm-action')?.textContent.includes('跳过确认'),'恢复跟随未提示免确认写入');
        assert(document.activeElement?.textContent==='取消','恢复跟随未默认聚焦取消');
        await click('.confirm-action button.danger');
        await wait(()=>find('.confirm-action')?.textContent.includes('允许免确认写入'),'恢复跟随未对自动写入二次确认');
        assert(document.activeElement?.textContent==='取消' && find('.confirm-action').textContent.includes('本地分析 · 订单') && find('.confirm-action').textContent.includes('本地分析助手'),'免确认写入核对缺少目标、密钥或默认取消焦点');
        await click('.confirm-action button:first-child');
        await click('.mcp-members [data-action="copy"]');
        await wait(()=>find('.confirm-action')?.textContent.includes('保存为独立配置'),'代入未说明独立副本');
        await click('.confirm-action button:first-child');
        assert(batchCalls().length===7 && batchCalls().slice(5).every(item=>!item.apply),'取消跟随或代入仍修改了配置');
        await click('.mcp-members .member-tools button:last-child');
        const numbers=memberCount===10 ? ['003','009'] : ['003','017','042','068','099'];
        const count=numbers.length;
        const start=batchCalls().length;
        const checkbox='.mcp-members .restore-list input';
        const checkCount=(total,hidden)=>{
          const status=find('.mcp-members [role="status"]').textContent;
          assert(status.includes('已选 '+total+' / '+memberCount+(hidden?' · 筛选隐藏 '+hidden:'')+'。'),'跨搜索计数错误：'+status);
        };
        for(const [i,number] of numbers.entries()) {
          await set(memberSearch(),number);
          assert(all(checkbox).length===1 && !find(checkbox).checked && find('.mcp-members .restore-list span').textContent==='测试连接 '+number,'编号搜索结果错误：'+number);
          await click(checkbox);
          checkCount(i+1,i);
        }
        const verifyPreview=async()=>{
          await click('.mcp-members [data-action="deny"]');
          await wait(()=>find('.confirm-action .confirm-sections p'),'缺少分散例外明细');
          assert(document.activeElement?.textContent==='取消' && find('.confirm-action').textContent.includes('包含筛选隐藏的 '+(count-1)+' 个。'),'分散例外缺少取消焦点或隐藏提示');
          const names=find('.confirm-action .confirm-sections p').textContent.split('\n').map(line=>line.split(' · ')[0]).sort();
          assert(JSON.stringify(names)===JSON.stringify(numbers.map(n=>'测试连接 '+n)),'分散例外预览范围不符');
        };
        await verifyPreview();
        await click('.confirm-action button:first-child');
        checkCount(count,count-1);
        assert(batchCalls().length===start+1 && !batchCalls()[start].apply,'取消分散预览仍提交');
        await set(memberSearch(),numbers[0]);
        assert(find(checkbox).checked,'重新搜索丢失选择');
        await click(checkbox);
        checkCount(count-1,count-1);
        await click(checkbox);
        checkCount(count,count-1);
        await verifyPreview();
        await click('.confirm-action button.danger');
        await wait(()=>find('.mcp-members').textContent.includes('已保存 '+count+' 个连接'),'分散例外未保存');
        checkCount(0,0);
        const requests=batchCalls().slice(start);
        assert(requests.length===3 && !requests[1].apply && requests[2].apply,'分散例外预览或提交次数错误');
        const submitted=requests[2].selection;
        assert(submitted.action==='deny' && Object.keys(submitted.targets).length===count && numbers.every(n=>submitted.targets['db-'+(Number(n)-1)]==='r'+(Number(n)-1)),'分散例外提交目标或版本不符');
        assert(JSON.stringify(submitted)===JSON.stringify(requests[1].selection),'提交内容偏离最终预览');
        await set(memberSearch(),'订单');
        await click(checkbox);
        checkCount(1,0);
        await click('.mcp-members summary');
        const remove = '.mcp-group-row > button:last-child';
        const deletes = () => ipcCalls.filter(([name])=>name==='delete_agent_group');
        await click(remove);
        await wait(()=>find('.confirm-action')?.textContent.includes('隔离分析组'),'删除确认缺少分组名');
        assert(document.activeElement?.textContent==='取消','删除分组未默认聚焦取消');
        await click('.confirm-action button:first-child');
        assert(!deletes().length,'取消删除仍然提交了请求');
        await click(remove);
        await wait(()=>find('.confirm-action'),'删除分组缺少确认');
        // 另一窗口同时调整全局写入方式。重读后切换到跟随全局的密钥。
        globalWrite=theme==='light' ? 'disabled' : 'allow';
        groupPaused=true;agentPolicyRevision++;
        agentGroup.name='其他窗口已修改';agentGroup.revision++;
        await click('.confirm-action button.danger');
        await wait(()=>find('.mcp-group-row strong')?.textContent===agentGroup.name,'删除冲突后未显示最新分组');
        assert(!agentGroup.deleted && deletes().length===1 && deletes()[0][1].revision===2,'删除请求未绑定已确认的版本');
        await click('.mcp-members summary');
        await wait(()=>find('.mcp-members')?.textContent.includes('全局访问已暂停'),'未说明暂停状态');
        await click('.mcp-members [data-action="readOnly"]');
        await wait(()=>find('.confirm-action')?.textContent.includes('保存不会恢复访问'),'暂停期间预览未说明恢复后的权限');
        await click('.confirm-action button.danger');
        await wait(()=>find('.mcp-members')?.textContent.includes('已保存 1 个连接'),'暂停时未保存配置');
        assert(find('.mcp-members').textContent.includes('全局访问已暂停') && batchCalls().at(-1).apply,'保存配置不应恢复访问');
        await set(groupKey,'second');
        const inherited=theme==='light' ? '禁止' : '默认允许（仅限已授权动作）';
        await wait(()=>groupSummary().includes('Agent 写入策略 '+inherited),'跟随分组应显示最新的全局写入策略');
        assert(!find('.mcp-group-policy .access-choices') && find('.mcp-group-policy').scrollWidth<=find('.mcp-group-policy').clientWidth,'更新后应隐藏无效操作，写入摘要不应溢出');
        await set(groupKey,'fixture');
        await wait(()=>groupSummary().includes('独立策略'),'切回后仍显示另一把密钥的跟随策略');
        assert(ipcCalls.filter(([cmd])=>cmd==='change_agent_scope_policy').length===2,'查看跟随策略时发生写入');
        await click('.mcp-members summary');
        await click(remove);
        await wait(()=>find('.confirm-action')?.textContent.includes(agentGroup.name),'未按最新分组重新确认');
        await click('.confirm-action button.danger');
        await wait(()=>!find('.mcp-group-row'),'重新确认后分组仍存在');
        assert(deletes().length===2 && deletes()[1][1].revision===3,'重新确认版本错误');
      } else if (stage==='agent-drafts') {
        await click('.issue-key');
        await set(find('[aria-label="密钥名称"]'),'本地分析助手');
        const expiry=find('[aria-label="密钥到期时间"]');
        await set(expiry,'2000-01-01T12:00');
        assert(find('.mcp-modal .primary').disabled && find('.mcp-modal [role=alert]'),'过期时间未阻止创建密钥');
        await click(buttonText('.mcp-modal','1 天'));
        assert(Date.parse(expiry.value)>Date.now() && !find('.mcp-modal .primary').disabled,'密钥有效期快捷选择未生效');
        await click(buttonText('.mcp-modal','取消'));
        await click('.confirm-action button.danger');
        assert(!find('.mcp-modal') && !ipcCalls.some(([cmd])=>cmd==='issue_agent_key'),'放弃草稿后签发了密钥');
        await mcpNav('设置');
        await set(find('[aria-label="本机端口"]'),'65536');
        await click('.mcp-management .mcp-help summary');
        await set(find('[aria-label="附加高风险词"]'),'工号，cust_id');
        checkMcpLayout();
        assert(find('#port-error') && buttonText('.mc-content','应用端口')().disabled,'非法端口缺少反馈或仍可提交');
        assert(find('.mc-bar').innerText.includes('设置未保存'),'缺少草稿说明');
        await mcpNav('密钥');
        await mcpNav('返回工作台');
        assert(find('.confirm-action')?.textContent.includes('放弃 MCP 草稿') && document.activeElement?.textContent==='取消','未确认即退出或未默认取消');
        await click('.confirm-action button:first-child');
        await mcpNav('设置');
        assert(find('[aria-label="本机端口"]').value==='65536' && find('[aria-label="附加高风险词"]').value==='工号，cust_id','切页或取消退出后草稿丢失');
        const article=find('.mc-content');
        article.scrollTop=article.scrollHeight; await pause();
        visible('.save-terms','保存敏感词'); visible('.save-terms + button','还原敏感词');
      }
    } else if (stage==='agent-limits' || stage==='agent-audit') {
      await click('[aria-label="编辑连接 本地分析 · 订单"]');await click('.open-agent');
      await wait(()=>find('.tree-object button'),'未能打开权限目录');
      if (stage==='agent-limits') {
        const editor=find('.agent-dialog .agent-editor > form');
        const main=find('.agent-primary');
        const settings=find('.grant-settings');
        assert(editor && main && settings,'高级设置与授权主区必须同属可滚动表单');
        if (innerWidth > 1000) assert(settings.getBoundingClientRect().left >= main.getBoundingClientRect().right - 2,'宽窗高级设置未位于对象范围右侧');
        else assert(settings.getBoundingClientRect().top >= main.getBoundingClientRect().bottom - 2 && !find('.grant-limits').open,'窄窗高级设置未折叠到主区下方');
        await click('.grant-limits summary');

        await set(find('.grant-controls [max="100"]'),'10');
        await set(find('.grant-controls [max="256"]'),'8');
        await set(find('.grant-controls [max="30"]'),'4');
        await set(find('.grant-templates input'),'月末对账');await click('.save-template');
        await wait(()=>find('.apply-template'),'未显示模板');
        const fields=find('.agent-dialog .dialog-fields');fields.scrollTop=fields.scrollHeight;await pause();
        visible('.apply-template','填入草稿');visible('.delete-template','删除模板');
        visible('.agent-dialog .dialog-footer .primary','预览并应用');
        assert(fields.scrollWidth<=fields.clientWidth,'模板区横向溢出');
      } else {
        await click('.agent-dialog .dialog-header button');
        await set(find('[aria-label="按时间筛选"]'),'custom');
        await set(find('.audit-dates input'),'2026-12-17');
        await set(find('.audit-dates label:last-child input'),'2026-12-17');
        await wait(()=>find('.audit-dialog tbody tr'),'未显示记录');
        visible('.audit-dates label:last-child input','结束日期');
        visible('.audit-dialog .dialog-footer button:last-child','刷新');
        const fields=find('.audit-dialog .dialog-fields');
        assert(fields.scrollWidth<=fields.clientWidth,'记录筛选区横向溢出');
        assert(find('.audit-dates label').offsetHeight < 75, '日期标签意外换行');
        assert(find('.audit-dialog .history-table').clientHeight>=108,'记录区不足以查看表头和两行记录');
      }
    } else if (retryDirectory) {
      await editKeyGrant();
      const metadataCalls = () => ipcCalls.filter(([cmd])=>cmd==='sqlite_agent_write_columns');
      const retry = () => all('.agent-dialog button').find(node=>node.textContent==='重试读取对象');
      await wait(retry,'目录不可用时缺少重试');
      assert(metadataCalls().length===0,'目录不可用时提前读取写入字段');
      await click(retry);
      await viewTable('orders');
      await permissionTab(true);
      await wait(()=>find('[aria-label="orders 可写字段 customer"]')?.checked,'一次目录重试后未显示原写入字段');
      assert(find('[aria-label="orders 更新"]').checked && !find('[aria-label="orders 删除"]').checked && !find('[aria-label="orders 新增"]').checked,'重试改变了写入动作');
      assert(find('[aria-label="本连接写入确认方式"]').value==='confirm','重试改变了确认方式');
      assert(directoryAttempts===2 && metadataCalls().length===1,'重复读取目录或表结构');
      assert(!ipcCalls.some(([cmd])=>['pair_agent','change_agent_scope_policy','revoke_agent'].includes(cmd)),'重试改动了授权');
    } else if (stage==='agent-write-scope') {
      await editKeyGrant();
      const policy = () => find('[aria-label="本连接写入确认方式"]');
      const action = name => '.write-actions [aria-label="orders '+name+'"]';
      const submit = '.agent-dialog [type=submit]';
      const saved = () => ipcCalls.filter(([name])=>name==='pair_agent');
      await wait(()=>policy()?.value==='confirm','未读取上级写入策略');
      await permissionTab(true);
      await set(policy(),'allow');
      await click('.grant-limits summary');
      await click('[data-rule=follow]');
      assert(policy().value==='confirm','跟随上级未重置写入方式');
      await click('.grant-limits summary');
      await viewTable('orders');
      const readColumn = async name => {
        await permissionTab(false);
        await click('.agent-columns [aria-label="'+name+'"]');
        await permissionTab(true);
      };
      await click('.agent-columns [aria-label="id"]');
      await click('.agent-columns [aria-label="customer"]');
      await click('[data-rule=query]');
      checkSelectedRow('[data-rule=query][aria-pressed=true]');
      if (find('.access-objects').checkVisibility()) checkSelectedRow('.tree-object[data-current=true]');
      await permissionTab(true);
      await set(policy(),'allow');
      assert(find('[data-rule=query]').getAttribute('aria-pressed')==='true','切换写入策略重置读取权限');
      await click(action('删除'));
      await readColumn('id');
      assert(['新增','更新','删除'].every(name=>find(action(name)).disabled && !find(action(name)).checked),'撤回主键读取后仍有写入动作');
      assert(find('.write-actions').textContent.includes('还需选择 id'),'未说明缺少的主键');
      await readColumn('id');
      assert(!find(action('删除')).checked,'恢复主键读取时恢复了删除动作');
      await click(action('删除'));
      await click('.agent-dialog .confirm-name');await click(submit);
      await click('.confirm-action button.danger');
      assert(find('#confirm-title')?.textContent==='确认此连接默认允许写入' && document.activeElement?.textContent==='取消','免确认范围缺少二次确认或取消焦点');
      await click('.confirm-action button:first-child');
      assert(!saved().length,'取消免确认仍提交了授权');
      await permissionTab(false);
      await click('[data-rule=query]');
      await permissionTab(true);
      assert(policy().value==='allow' && find(action('删除')).checked,'切换读取面板重置了独立写入草稿');
      await set(policy(),'disabled');
      assert(!find(action('删除')).checked && find(action('删除')).disabled,'禁止写入后仍保留写入授权');
      await set(policy(),'confirm');
      assert(!find(action('删除')).checked,'重新启用写入恢复了已清除的删除动作');
      const view = async table => {
        await permissionTab(false);
        await viewTable(table);
        await permissionTab(true);
      };
      const tableAction = (table,name) => find('.write-actions [aria-label="'+table+' '+name+'"]');
      const locked = table => ['新增','更新','删除'].every(name=>tableAction(table,name)?.disabled && !tableAction(table,name).checked);
      const explain = text => wait(()=>find('.write-actions')?.textContent.includes(text),'缺少写入提示 '+text);
      await click(action('新增'));await click(action('可写字段 id'));await click(action('更新'));
      await view('customers');await readColumn('id');
      await explain('还需选择 customer');
      assert(locked('customers'),'复合主键不完整仍允许写入');
      await click('.agent-dialog .confirm-name');
      assert(find(submit).disabled && find('.agent-dialog .dialog-fields').textContent.includes('非主键'),'切表后仅主键更新仍可保存');
      await readColumn('customer');
      assert(tableAction('customers','更新').disabled,'仅有复合主键时开放了更新');
      await click(()=>tableAction('customers','删除'));await readColumn('customer');
      assert(locked('customers'),'撤回复合主键时保留写入');
      await readColumn('customer');
      assert(!tableAction('customers','删除').checked,'补齐复合主键后恢复了删除');
      await view('orders');await click(action('更新'));await click(action('新增'));
      await view('sales');await readColumn('id');
      await wait(()=>releaseSalesMetadata,'未请求延迟结构');
      assert(locked('sales'),'等待表结构时允许写入');
      await view('products');await readColumn('id');await explain('商品表结构暂不可用');
      releaseSalesMetadata();await pause();
      assert(locked('products'),'迟到的表结构影响其他表的写入');
      await permissionTab(false);
      assert(find('.scope-query').checked,'结构读取失败影响商品表查询权限');
      await permissionTab(true);
      await click('.agent-dialog .confirm-name');
      assert(!find(submit).disabled,'表结构失败阻止了纯读取授权');
      await click(()=>all('.write-actions button').find(node=>node.textContent==='重新读取表结构'));
      await wait(()=>!tableAction('products','删除')?.disabled,'重新读取后无法设置写入');
      assert(!tableAction('products','删除').checked,'重试自动授予了删除');
      for(const [table,reason] of [['shipments','生成列'],['regions','没有主键']]) {
        await view(table);await readColumn('id');await explain(reason);
        assert(locked(table),'不符合条件的表允许写入 '+table);
      }
      await view('orders');
      await click(action('更新'));
      await click('.agent-dialog .confirm-name');
      assert(find(submit).disabled && find('.agent-dialog .dialog-fields').textContent.includes('选择可写字段'),'未选择写入字段仍可提交');
      assert(find(action('可写字段 status')).disabled,'可选择未获读取权限的写入字段');
      await click(action('可写字段 customer'));
      assert(!find('.agent-dialog .confirm-name').checked,'写入范围变更未重置身份确认');
      await click('.agent-dialog .confirm-name');await click(submit);
      const preview = () => all('.confirm-sections details').find(node=>node.querySelector('summary').textContent==='保存后的 Agent 写入配置')?.innerText;
      assert(preview()?.includes('"orders" · 更新 · "customer"'),'更新范围预览不完整');
      await click('.confirm-action button:first-child');
      assert(!saved().length,'取消预览后仍保存了授权');
      await readColumn('customer');
      assert(!find(action('更新')).checked,'移除读取字段仍保留更新');
      await readColumn('customer');
      await click(action('更新'));await click(action('可写字段 customer'));
      await click(action('删除'));await click(action('更新'));
      await click('.agent-dialog .confirm-name');await click(submit);
      assert(preview()?.includes('删除整行') && !preview().includes('customer'),'只保留删除时写入预览仍包含字段');
      await click('.confirm-action button.danger');
      const grants = saved()[0]?.[1].options.writeGrants;
      assert(saved()[0]?.[1].objects.some(item=>item.name==='products' && item.query && item.fields.join()==='id'),'未保留商品表读取权限');
      assert(saved().length===1 && grants?.length===1 && grants[0].object==='orders' && grants[0].actions.join()==='delete' && !grants[0].fields.length,'实际提交与预览不一致');
    } else if (stage==='agent-access' || stage==='agent-preview') {
      await editKeyGrant();
      await wait(()=>find('.tree-object button'),'未加载对象目录');
      if(stage==='agent-preview') {
        await click('[data-rule=query]');
        await click('[aria-label="勾选 orders"]');await click('[aria-label="勾选 customers"]');
        await wait(()=>find('.draft-count').textContent.includes('8 个字段'),'批量选择未跳过敏感字段');
        assert(['orders','customers'].every(name=>find('[aria-label="勾选 '+name+'"]').indeterminate),'部分字段授权未显示半选');
      }
      await viewTable('orders');
      await wait(()=>find('.agent-columns input'),'字段未加载');
      if (stage==='agent-preview') {
        assert(['email','phone'].every(name=>!find('.agent-columns [aria-label="'+name+'"]').checked),'勾选对象时自动包含了敏感字段');
        await click('.agent-columns [aria-label="email"]');
      } else {
        await click('.agent-columns [aria-label="id"]');
        await click('.agent-columns [aria-label="status"]');
        await click('[data-rule=query]');
      }
      visible('.agent-dialog .review-name','按名称授权提示');
      await click('.agent-dialog .review-name');
      visible('.agent-dialog .confirm-name','按名称授权确认框');
      assert(!find('.confirm-name').checked && find('.agent-dialog [type=submit]').disabled,'定位操作自动确认或允许提交');
      await click('.agent-dialog .confirm-name');
      visible('.agent-dialog .dialog-header','授权标题');visible('.agent-dialog [type=submit]','授权提交');
      assert(!find('.agent-dialog [type=submit]').disabled,'授权无法提交');
      if(stage==='agent-access') await click('.agent-dialog .confirm-name');
      const fields=find('.agent-dialog .dialog-fields');fields.scrollTop=0;
      // Chromium 的 fieldset.clientWidth 会包含垂直滚动条宽度。
      assert(fields.scrollWidth<=fields.clientWidth && [...fields.children].every(e=>e.scrollWidth<=e.clientWidth+1),'授权页横向溢出');
      if(stage==='agent-preview') {
        await click('.agent-dialog [type=submit]');
        visible('.confirm-action button.danger','确认应用');
        assert(find('.confirm-sections').innerText.includes('email') && !find('.confirm-sections').innerText.includes('phone'),'敏感字段预览错误');
      }
    } else {
      visible('.query-toolbar .primary','运行');visible('.status-target','目标');visible('.results','结果');
      editor().focus();
      editor().contentDOM.dispatchEvent(new KeyboardEvent('keydown',{key:'f',code:'KeyF',ctrlKey:true,bubbles:true,cancelable:true}));
      await wait(() => find('.cm-search [aria-label="查找"]'),'编辑器查找未显示');
      assert(find('.cm-search [aria-label="替换"]') && find('.cm-search [name=replaceAll]').textContent==='全部替换','替换操作未本地化');
      await click('.cm-search [name=close]');
      const trigger=find('.query-toolbar [aria-label="显示 SQL 补全"]');
      await click('[aria-label="最大化结果区"]');
      assert(trigger.disabled,'最大化结果区时仍能聚焦隐藏的编辑器');
      await click('[aria-label="还原结果区"]');
      assert(!trigger.disabled,'还原编辑器后仍无法手动补全');
      assert(all('tr.data-row').length<80,'结果未虚拟化');
    }
    assert(document.documentElement.scrollWidth===innerWidth,'窗口水平溢出');assert(document.documentElement.dataset.theme===theme,'主题错误');
  }
  find('#result').textContent='PASS 工作台布局 '+stage+' '+theme+' '+innerWidth+'×'+innerHeight+' 像素比 '+devicePixelRatio+heapReport;
}
test().catch(error => {find('#result').textContent='FAIL '+stage+' '+error.message;}).finally(() => {
  if(params.has('realtime')) void fetch('/result',{method:'POST',body:find('#result').textContent});
  else parent.postMessage(find('#result').textContent,'*');
});
