import { createRoot } from 'react-dom/client';
import { flushSync } from 'react-dom';
import { mockIPC } from '@tauri-apps/api/mocks';
import { RedisWorkbench } from '../src/RedisWorkbench';
import { SearchWorkbench } from '../src/SearchWorkbench';
import { checkGrids } from './grid-browser';
import { ObjectTree } from '../src/ObjectTree';
import { ProfileDialog } from '../src/ProfileDialog';
import { AgentDialog } from '../src/AgentDialog';

const root = createRoot(document.getElementById('root'));
const output = document.getElementById('result');
const key = { encoding: 'utf8', value: 'draft-key' };
const firstDocument = '{"id":9007199254740993,"name":"清单","extra":{"price":123.4500}}';
const job = { id: 12, jobGroup: 3, jobDesc: '报表', triggerStatus: 0 };
const commands = [];
const pending = {};
let catalogFailure = false;
let recordFailure = false;
let emptyCatalog = false;
let emptyRecords = false;
let fieldFailure = false;
let emptyFields = false;
let lookupFailure = false;
let redisScanFailure = false;
let redisBatch;
let redisReadMode;
let searchPage;
const partitions = [
  ['kafka', '0', '', '末尾最多 50 个偏移'],
  ['pulsar', 'persistent://public/default/orders-partition-0', 'latest', 'latest'],
  ['rocketmq', 'broker-a/2', '0', '偏移 0'],
];
const run = (Ok) => ({ result: { Ok }, elapsedMs: 1, history: 'disabled', cancelled: false });
const page = (results) => ({ results, offset: 0, limit: 50, total: results.length });
const calls = (name) => commands.filter(([cmd]) => cmd === name).map(([, args]) => args);

mockIPC(async (cmd, args) => {
  commands.push([cmd, args]);
  switch (cmd) {
    case 'export_csv': return new Promise((resolve, reject) => { pending.csv = { resolve, reject }; });
    case 'redis_keys':
      if (redisScanFailure) throw new Error('扫描暂不可用');
      return run(redisBatch ?? { keys: [key], nextCursor: null });
    case 'redis_read':
      if (redisReadMode === 'error') return { ...run(null), result: { Err: '本批读取失败' } };
      if (redisReadMode === 'pending') {
        args.registered.onmessage();
        return new Promise(resolve => { pending.readKey = resolve; });
      }
      if (redisReadMode === 'list') return run({kind:'list', ttlMs:null, rows:[[key],[key],[key]], nextCursor: args.options.cursor === '0' ? '100' : null});
      if (redisReadMode === 'zset') return run({kind:'zset', ttlMs:null, rows:[[key, {encoding:'utf8',value:'3'}]], nextCursor: args.options.cursor === '0' ? '100' : null});
      if (redisReadMode === 'set') return run({kind:'set', ttlMs:null, rows:[[key]], nextCursor: args.options.cursor === '0' ? '9007199254740993' : null});
      if (redisReadMode === 'stream') return run({kind:'stream', ttlMs:null, rows:[[{encoding:'utf8',value:'1723000000000-1'},key,key]], nextCursor: args.options.cursor === '0' ? '1723000000000-0' : null});
      return run({ kind: 'string', ttlMs: null, rows: [[key]], stringEditable: true });
    case 'prepare_redis_delete': return { token: 'preview-' + calls(cmd).length, keyType: 'string' };
    case 'cancel_redis_delete': return;
    case 'search_indexes': {
      if (args.id === 'search' && catalogFailure) throw new Error('目录暂不可用');
      if (args.id === 'search' && emptyCatalog) return page([]);
      const sections = { jobs: ['任务', '执行日志'], rabbit: ['队列', '交换机'], search: ['books'], mqtt: ['订阅主题'] };
      return page((sections[args.id] ?? ['orders']).map((uid) => ({ uid, primaryKey: 'id' })));
    }
    case 'search_documents': {
      if (args.id === 'search') return run(page(emptyRecords ? [] : [firstDocument]));
      const rows = {
        jobs: [job], rabbit: [{ name: ' reports ' }], kafka: [{ partition: 0 }],
        pulsar: [{ partition: 'persistent://public/default/orders-partition-0' }], rocketmq: [{ queue: 'broker-a/2' }],
      };
      return run(page((rows[args.id] ?? []).map(row => JSON.stringify(row))));
    }
    case 'search_records':
      if (args.id === 'search' && recordFailure) return { result: { Err: '查询暂不可用' }, elapsedMs: 1, history: 'disabled', cancelled: false };
      if (args.id === 'search' && searchPage) return run(searchPage);
      if (args.id === 'search' && emptyRecords) return run({ hits: [], estimatedTotalHits: 0 });
      if (args.id !== 'jobs') {
        args.registered.onmessage();
        return new Promise((resolve) => { pending.sample = resolve; });
      }
      return run({ hits: [JSON.stringify({ id: 7, jobId: 12, jobGroup: 3, triggerCode: 200, handleCode: 0 })], estimatedTotalHits: 1 });
    case 'search_fields':
      if (fieldFailure) throw new Error('字段暂不可用');
      return emptyFields ? [] : [{ name: 'id', declaredType: '文本' }];
    case 'search_document':
      if (lookupFailure) return { result: { Err: '记录暂不可用' }, elapsedMs: 1, history: 'disabled', cancelled: false };
      return run(JSON.stringify(job));
    case 'cancel_query': return;
    case 'refresh_job_logs': {
      args.registered.onmessage();
      if (calls(cmd).length === 1) throw new Error('日志服务繁忙');
      if (calls(cmd).length > 2) return new Promise(resolve => { pending.logs = resolve; });
      const hits = [200, 500].map((handleCode, i) => JSON.stringify({ id: 7 + i, jobId: 12, jobGroup: 3, triggerCode: 200, handleCode }));
      return { hits, offset: 0, limit: 50, estimatedTotalHits: 2 };
    }
    case 'search_write':
      if (args.id === 'rocketmq') {
        const sent = calls(cmd).filter(write => write.id === 'rocketmq').length;
        if (sent === 2) return { status:'applied', receipt:{messageId:'server-id-only'} };
        if (sent === 3) return { status:'applied', receipt:{messageId:'sample-id',queue:'broker-a/2',offset:'9007199254740993'} };
      }
      if (args.id === 'rabbit' && calls(cmd).filter(write => write.id === 'rabbit').length === 2) return { status: 'unknown' };
      if (args.id !== 'search') return { status: 'applied' };
      if (calls(cmd).length > 1) return { status: 'accepted', uid: '42' };
      return new Promise((resolve) => { pending.search = resolve; });
    case 'search_task':
      if (args.revision === 'one') return new Promise((resolve) => { pending.oldTask = resolve; });
      if (calls(cmd).length === 2) throw new Error('临时读取失败');
      return { status: 'succeeded', affected: 1, error: null };
    case 'redis_write': return new Promise((resolve) => { pending.redis = resolve; });
    default: throw new Error('意外调用 ' + cmd);
  }
});

const historySaved = () => {};
const tick = () => new Promise((resolve) => setTimeout(resolve, 10));
const element = (selector) => document.querySelector('section.search-workbench:not([hidden]) ' + selector);
function assert(ok, message) {
  if (!ok) throw new Error(message);
}
async function until(condition, message, attempts = 100) {
  for (let i = 0; i < attempts; i++) {
    const value = condition();
    if (value) return value;
    await tick();
  }
  throw new Error(message);
}
async function show(active, revision = 'one', catalogRevision = 0) {
  const common = { catalogRevision, onHistorySaved: historySaved };
  const profile = (id, engine) => ({ id, name: id, searchRevision: revision, meilisearch: { engine,
    namespace: id === 'mqtt' && revision === 'one' ? 'site/+' : '', endpoint: 'https://' + revision + '.example' } });
  flushSync(() => root.render(<>
    <SearchWorkbench {...common} active={active === 'search'} profile={profile('search', 'meilisearch')} />
    <SearchWorkbench {...common} active={active === 'jobs'} profile={profile('jobs', 'xxljob')} />
    <SearchWorkbench {...common} active={active === 'rabbit'} profile={profile('rabbit', 'rabbitmq')} />
    {['mqtt', ...partitions.map(([id]) => id)].map((id) =>
      <SearchWorkbench key={id} {...common} active={active === id} profile={profile(id, id)} />)}
    <RedisWorkbench {...common} active={active === 'redis'} revision={revision}
      profile={{ id: 'redis', name: 'Redis', redis: { host: 'localhost', port: 6379, database: 2 } }} />
  </>));
  await tick();
  assert(document.querySelectorAll('dialog[open]').length <= 1, '多个工作台同时显示模态弹窗');
}
async function click(text) {
  const button = await until(() => [...document.querySelectorAll('section.search-workbench:not([hidden]) button')]
    .find((item) => item.textContent.trim() === text && !item.disabled && item.getClientRects().length), '缺少按钮 ' + text);
  button.click();
  await tick();
}
async function startExport(button, columns, rows) {
  const count = calls('export_csv').length;
  await click(button);
  const exports = calls('export_csv');
  assert(exports.length === count + 1, button + ' 请求次数不符');
  const data = exports.at(-1);
  assert(JSON.stringify(data.columns) === JSON.stringify(columns) && JSON.stringify(data.rows) === JSON.stringify(rows),
    button + ' 的列、行范围或原始值有误');
  return pending.csv;
}
async function select(value) {
  const list = await until(() => element('select:enabled'), '目录加载失败');
  list.value = value;
  list.dispatchEvent(new Event('change', { bubbles: true }));
  await tick();
}

function enter(index, value) {
  setInput(element('form.search-bar').querySelectorAll('input')[index], value);
}

async function publish() {
  await click('发布消息');
  await click('确认发布');
  await until(() => !element('dialog[open]'), '发布后对话框未关闭');
  await until(() => element('.publish-receipt')?.textContent.includes('服务端已确认发布'), '发布回执缺失');
}

function setInput(input, value) {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(input, value);
  input.dispatchEvent(new Event('input', { bubbles: true }));
}

async function checkProfiles() {
  const adapters = ['sqlite', 'postgres', 'sphinx', 'influxdb', 'mongodb', 'kafka', 'zookeeper', 'mysql', 'redis'].map(id => ({
    id, label: id, sshTunnel: id === 'mysql', defaultPort: { mysql: 3306, postgres: 5432, sphinx: 9306, influxdb: 8086 }[id] ?? null,
  }));
  const tests = [];
  mockIPC((cmd, { input }) => {
    if (cmd === 'list_agent_groups') return [];
    if (cmd !== 'test_network_profile') throw new Error(cmd);
    return new Promise((resolve, reject) => tests.push({ ...input, resolve, reject }));
  });
  root.render(<ProfileDialog adapters={adapters} profile={null} />);
  const dialog = await until(() => document.querySelector('dialog[open]'), '未打开连接设置');
  const control = label => [...dialog.querySelectorAll('label')].find(el => el.textContent.trim().startsWith(label)).control;
  let test;
  const choose = async (label, value) => {
    if (label === '数据源') {
      if (!dialog.querySelector('.source-chooser')) {dialog.querySelector('.change-title button').click(); await tick();}
      const field = dialog.querySelector('[aria-label="查找数据源"]');
      setInput(field,value); await tick();
      dialog.querySelector(`[data-driver="${value}"]`).click(); await tick();
      test = [...dialog.querySelectorAll('button')].find(el => el.textContent === '测试连接');
      assert(document.activeElement === control('连接名称'), '选源后未聚焦名称');
      return;
    }
    const select = control(label);
    select.value = value;
    select.dispatchEvent(new Event('change', { bubbles: true }));
    await tick();
  };
  assert(dialog.querySelector('.source-chooser') && !dialog.querySelector('[type=submit]'),'未选源可以保存');
  const filter = dialog.querySelector('[aria-label="查找数据源"]');
  const choices = () => dialog.querySelectorAll('[data-driver]').length;
  filter.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
  setInput(filter, 'ben'); await tick();
  assert(filter.value === 'ben' && choices() === adapters.length, '未选词时按拼音筛掉了数据源');
  setInput(filter, '本'); await tick();
  filter.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true, data: '本' }));
  await tick();
  assert(choices() === 1 && dialog.querySelector('[data-driver=sqlite]'), '选词后未按中文分类筛选');
  filter.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
  setInput(filter, '本di'); await tick();
  filter.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', isComposing: true, bubbles: true }));
  setInput(filter, '本');
  filter.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true }));
  await tick();
  assert(document.activeElement === filter && filter.value === '本' && choices() === 1, '取消组字后未保留原搜索或误选数据源');
  filter.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', keyCode: 229, bubbles: true }));
  await tick();
  assert(dialog.contains(filter), '输入法结束时的确认键误选了唯一数据源');
  filter.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
  setInput(filter, '本di'); await tick();
  filter.blur(); await tick();
  assert(filter.value === '本' && choices() === 1, '组字被打断后残留拼音');
  filter.focus();
  setInput(filter, '不存在的分类'); await tick();
  dialog.querySelector('.source-groups [role=status] button').click(); await tick();
  assert(document.activeElement === filter && choices() === adapters.length && !filter.value, '查看全部未还原列表及焦点');
  dialog.querySelector('details').open = true;
  const uri = dialog.querySelector('[aria-label="连接 URI 或 DSN"]');
  for (const isComposing of [true, false]) {
    const enter = new KeyboardEvent('keydown', { key: 'Enter', isComposing, bubbles: true, cancelable: true });
    assert(uri.dispatchEvent(enter) === isComposing, '连接地址未区分输入法确认和普通回车');
  }
  const form = dialog.querySelector('form');
  form.style.maxHeight = 'min(420px, 100vh - 30px)';
  await choose('数据源', 'sphinx');
  test.click();
  await tick();
  assert(tests[0]?.target.database === 'default' && !tests[0].target.user, 'Sphinx 无用户名无法测试');
  assert(test.disabled && control('主机').matches(':disabled'), '测试未完成时仍可改写目标');
  tests[0].reject('连接检查超时（30 秒），请核对网络和服务状态');
  await until(() => dialog.querySelector('.error')?.textContent.includes('连接检查超时'), '未反馈测试超时');
  assert(!test.disabled && control('主机').value === 'localhost', '连接超时后无法保留输入重试');
  const fields = dialog.querySelector('fieldset');
  const save = dialog.querySelector('button[type="submit"]');
  assert(fields.scrollHeight > fields.clientHeight, '长表单未进入字段区滚动');
  for (const input of [control('连接名称'), control('只读连接'), test, save]) {
    input.focus();
    assert(document.activeElement === input, '连接表单控件无法聚焦');
    for (const visible of [test, save, dialog.querySelector('.error')]) {
      const bounds = visible.getBoundingClientRect();
      assert(bounds.top >= 0 && bounds.bottom <= Math.min(innerHeight, dialog.getBoundingClientRect().bottom), '连接操作或反馈超出弹窗');
    }
  }
  form.style.removeProperty('max-height');
  await choose('数据源', 'influxdb');
  setInput(control('Bucket'), 'timeseries');
  await tick();
  test.click();
  assert(tests.length === 1 && !dialog.querySelector('.error'), '缺少组织仍可提交或保留旧错误');
  for (const version of ['2', '1', '3']) {
    if (version === '2') {
      setInput(control('组织'), 'team');
      setInput(control('API Token'), 'fixture');
    } else {
      await choose('InfluxDB 版本', version);
    }
    await tick();
    test.click();
    await tick();
    const request = tests.at(-1);
    assert(request.target.influx?.version === version && request.target.user === '', 'InfluxDB 无用户名无法测试 ' + version);
    assert(request.password === (version === '2' ? 'fixture' : undefined), '切换 InfluxDB 版本后仍沿用原凭据');
    request.resolve();
    await until(() => dialog.querySelector('.success'), '未显示连接成功');
  }
  await choose('数据源', 'postgres');
  assert(test.disabled && !dialog.querySelector('.success'), '常规关系库缺用户名时可测试或显示旧结果');
  assert(test.title.includes('用户名'), '未告知尚缺的必填项');
  await choose('数据源', 'mongodb');
  setInput(control('服务地址'), 'mongodb+srv://db.example.test');
  setInput(control('数据库'), 'archive');
  await tick();
  assert(control('CA 证书文件'), 'SRV 连接缺少 CA 设置');
  await choose('数据源', 'kafka');
  assert(control('服务地址').value === '' && control('SASL 认证').value === '' && !dialog.innerText.includes('用户名'), '跨协议沿用了地址或认证设置');
  for (const [engine, address] of [['kafka', 'kafka://a:9092,b:9092'], ['mongodb', 'mongodb://a:27017,b:27017/?replicaSet=rs0'], ['zookeeper', 'zookeeper://a:2181,b:2181']]) {
    await choose('数据源', engine);
    setInput(control('服务地址'), address);
    await tick();
    assert(control('服务地址').checkValidity() && control('服务地址').value === address, `${engine} 表单拒绝多地址`);
  }
  await choose('数据源', 'mysql');
  setInput(control('数据库'), '');
  setInput(control('用户名'), 'root');
  await tick();
  assert(!test.disabled && !control('数据库').required, 'MySQL 未指定数据库时禁止连接');
  const password = control('密码');
  setInput(password,'fixture'); await tick();
  assert(password.type === 'password', '密码默认可见');
  dialog.querySelector('[aria-label="显示密码"]').click(); await tick();
  assert(password.type === 'text' && password.value === 'fixture', '密码显示错误');
  dialog.querySelector('[aria-label="隐藏密码"]').click(); await tick();
  assert(password.type === 'password', '密码未隐藏');
  test.click(); await tick();
  const request = tests.at(-1);
  assert(request.target.driver === 'mysql' && request.target.database === '' && request.target.user === 'root', 'MySQL 登录参数错误');
  request.resolve(); await until(() => dialog.querySelector('.success'), 'MySQL 连接失败');
  await choose('数据源', 'redis');
  setInput(control('密码'), 'new-secret');
  setInput(control('逻辑数据库'), '2'); await tick();
  assert(control('密码').value === 'new-secret', '修改 Redis 逻辑库清空了本次输入的密码');
  setInput(control('主机'), 'new-host'); await tick();
  assert(!control('密码').value, '修改 Redis 主机仍沿用旧凭据');
  root.render(<ProfileDialog key="edit" adapters={adapters} profile={{ id:'mysql', name:'server', network:request.target, path:'', readOnly:false }} />);
  const edit = await until(() => document.querySelector('#connection-name')?.value==='server' && document.querySelector('.profile-dialog'), '编辑页未加载');
  edit.querySelector('form').style.maxHeight = '360px';
  const body = edit.querySelector('.dialog-fields');
  const user = [...edit.querySelectorAll('label')].find(el => el.textContent.startsWith('用户名')).control;
  user.scrollIntoView({block:'center'});
  user.focus({preventScroll:true});
  const top = body.scrollTop;
  setInput(user,'reader'); await tick();
  assert(top > 0 && body.scrollTop === top && document.activeElement === user, '修改用户名后滚动位置或焦点改变');
  assert(edit.querySelector('[aria-label="显示密码"]').disabled, '允许显示凭据库中的密码');
}

async function checkAgentProfiles() {
  const profiles = ['redis','etcd','zookeeper','v3','v1','v2','sphinx','duckdb','meilisearch'].map(id => ({id,name:id,sqlRevision:'saved-'+id}));
  const queryable = id => ['v3','meilisearch','duckdb'].includes(id);
  const submitted = [];
  let closed = false, form, object;
  mockIPC((command, args) => {
    switch (command) {
      case 'list_agent_profiles': return profiles.map(({id,name,sqlRevision})=>({id,name,revision:sqlRevision,adapter:{
        id:id.startsWith('v')?'influxdb':id,agentStructure:true,agentStructureByName:true,agentQuery:queryable(id),agentQueryByName:queryable(id),
      }}));
      case 'list_agent_groups': return [];
      case 'list_agent_clients': return [{id:'key',generation:1,name:'分析助手'},{id:'other',generation:1,name:'旧密钥'}];
      case 'agent_policy': return {revision:1,stateRevision:1,settings:{ceiling:'query',defaultAccess:'query',overrides:{},paused:false,write:'confirm'}};
      case 'agent_scope_policy': return {
        settings:{ceiling:'query',defaultAccess:'query',overrides:{},paused:false,sensitiveTerms:[],write:'confirm'},
        parentSettings:{ceiling:'query',defaultAccess:'query',overrides:{},paused:false,sensitiveTerms:[],write:'confirm'},
        revision:0,followsParent:true,parentRevision:1,parentScopeId:'global',
      };
      case 'list_agent_grants': return ['meilisearch','duckdb'].map(connection=>({
        id:connection,client:'other',name:'旧密钥',connection,byName:connection==='duckdb',duckFileBound:false,
        objects:[{name:'items',schema:'db',fields:['value'],query:true}],
      }));
      case 'list_agent_audit': return {entries:[],hasMore:false};
      case 'list_objects':
        assert(args.revision==='saved-'+args.id,'配对目录使用了错误的连接版本');
        return [[{name:'items',schema:'db',kind:'table'}], 'catalog-'+args.id];
      case 'describe_object':
        assert(args.pairingRevision==='catalog-'+args.id,'预览字段丢失目录版本');
        return [{name:'value'},{name:'label'},{name:'info.title'}];
      case 'change_connection_rule': assert(!args.apply,'组合保存前提前落盘规则'); return [];
      case 'pair_agent':
        submitted.push(args);
        throw Error('连接配置或数据库文件已变化，请重新打开 MCP 权限并核对授权范围');
      default: throw Error(command);
    }
  });
  const choose = async (select,value) => {
    select.value=value; select.dispatchEvent(new Event('change',{bubbles:true}));await tick();
  };
  for (const target of profiles) {
    const {id}=target;
    root.render(<AgentDialog key={id} target={target} close={async()=>{closed=true;}}/>);
    const dialog=await until(()=>[...document.querySelectorAll('.agent-dialog')].find(d=>d.querySelector('h2 bdi')?.textContent===id),'缺少连接权限页');
    form=await until(()=>dialog.querySelector('form'),'缺少授权表单');
    if (['redis','etcd','zookeeper'].includes(id)) {
      const name=form.querySelector('.exact-object input');
      setInput(name, id==='zookeeper' ? '/demo/orders' : 'demo:orders');
      await tick();
      const restore=[...form.querySelectorAll('footer button')].find(button=>button.textContent==='还原草稿');
      assert(restore && !form.querySelector('.exact-object button').disabled, '未保护未核对的键名或节点路径 '+id);
      restore.click(); await tick();
      assert(name.value==='' && form.querySelector('.exact-object button').disabled && !restore.isConnected,
        '还原未清空键名或节点路径 '+id);
      assert(!submitted.length && form.querySelector('[type=submit]').disabled, '还原未核对的键名触发授权 '+id);
      continue;
    }
    if (id==='meilisearch' || id==='duckdb') {
      await choose(dialog.querySelector('[aria-label="授权密钥"]'),'other');
      await until(()=>dialog.innerText.includes(id==='meilisearch'?'旧授权缺少按名称确认':'旧授权未绑定数据库文件'),'旧授权缺少失效提示');
      assert(dialog.querySelector('.agent-grants').innerText.includes('需重新配对') && !dialog.querySelector('.agent-grants').innerText.includes('只读查询'),'已失效授权仍显示可读');
      await choose(dialog.querySelector('[aria-label="授权密钥"]'),'key');
      form=await until(()=>dialog.querySelector('[aria-label="授权密钥"]')?.value==='key' && dialog.querySelector('form'),'切换密钥失败');
    }
    object=await until(()=>form.querySelector('[aria-label="查看 db / items"]'),'未加载连接目录 '+id);
    object.click();
    await until(()=>form.querySelector('.agent-columns input'),'未加载授权字段 '+id);
    const [first,second,nested]=form.querySelectorAll('.agent-columns input');
    const query=form.querySelector('.scope-query'), submit=form.querySelector('[type=submit]');
    assert(!first.checked && !query.checked && submit.disabled,'切换连接后沿用授权 '+id);
    first.click();await tick();
    assert(query.disabled===!queryable(id) && form.querySelector('[data-rule=query]').disabled===!queryable(id),'未采用连接级查询能力 '+id);
    const byName=form.querySelector('.confirm-name');
    if (id==='meilisearch') {
      assert(form.innerText.includes('重建同名索引或交换索引') && submit.disabled,'缺少索引交换提示');
      assert(query.checked && nested.disabled,'查询模式未限制仅结构字段');
      query.click();await tick();
      nested.click();await tick();
      assert(query.disabled && form.innerText.includes('info.title（仅结构）'),'嵌套路径仍允许查询');
      byName.click();await tick();assert(!submit.disabled,'按名称确认后无法授予索引结构');
      nested.click();await tick();assert(!query.disabled && !byName.checked,'移除仅结构字段后查询状态错误');
    }
    if(queryable(id) && !query.checked) query.click();await tick();
    assert(nested.disabled===(id==='meilisearch'),'字段限制与数据源不符 '+id);
    assert(byName && !byName.checked && submit.disabled,'缺少名称确认 '+id);
    byName.click();await tick();assert(!submit.disabled,'确认后无法授权 '+id);
    second.click();await tick();assert(!byName.checked && submit.disabled && form.querySelector('.review-name'),'修改字段后仍沿用旧确认或缺少定位提示 '+id);
  }
  const dialog=form.closest('dialog');
  const openAudit=dialog.querySelector('.dialog-header button');
  openAudit.focus();openAudit.click();
  const audit=await until(()=>document.querySelector('dialog[open][aria-labelledby="agent-audit-heading"]'),'未打开调用记录');
  await until(()=>audit.innerText.includes('暂无 Agent 调用记录'),'未加载调用记录');
  audit.dispatchEvent(new Event('cancel',{cancelable:true}));await tick();
  assert(!closed && !audit.isConnected && form.querySelector('.agent-columns input').checked,'关闭调用记录丢失配对窗口或字段');
  assert(document.activeElement===openAudit,'关闭调用记录后焦点未返回');
  await choose(dialog.querySelector('[aria-label="授权密钥"]'),'other');
  const cancel=await until(()=>document.querySelector('.confirm-action button'),'切换密钥没有保护草稿');
  cancel.click();await tick();assert(form.querySelector('.agent-columns input').checked,'取消切换丢失草稿');
  form.querySelector('.confirm-name').click();await tick();
  dialog.style.maxHeight='min(420px, 100vh - 30px)';
  const submit=form.querySelector('[type=submit]');submit.click();
  const approve=await until(()=>document.querySelector('.confirm-action button.danger'),'未预览范围');approve.click();
  await until(()=>form.innerText.includes('重新打开 MCP 权限'),'缺少连接变更提示');
  assert(submitted.length===1 && submitted[0].revision==='catalog-meilisearch' && submitted[0].byName && form.querySelector('.agent-columns input').checked,'提交丢失目录版本或字段');
  const fields=[form.querySelector('.agent-primary'),form.querySelector('.dialog-fields')]
    .find(node=>getComputedStyle(node).overflowY==='auto' && node.scrollHeight>node.clientHeight);
  assert(fields,'长表单缺少内部滚动');
  fields.scrollTop=fields.scrollHeight;
  assert(fields.scrollTop>0,'长表单无法滚动到按名称确认');
  for (const control of [object,submit,form.querySelector('.confirm-name')]) {
    control.focus();const bounds=dialog.getBoundingClientRect();
    for (const visible of [openAudit,form.querySelector('[role="alert"]')]) {
      const rect=visible.getBoundingClientRect();
      assert(rect.top>=Math.max(0,bounds.top) && rect.bottom<=Math.min(innerHeight,bounds.bottom),'配对错误或调用记录超出窗口');
    }
  }
  dialog.dispatchEvent(new Event('cancel',{cancelable:true}));
  const discard=await until(()=>document.querySelector('.confirm-action button.danger'),'Esc 丢失配对草稿');
  assert(!closed && document.activeElement.textContent==='取消','未保护授权草稿');
  discard.click();await until(()=>closed,'确认放弃后未关闭配对页');
}

async function checkTrees() {
  const requests = [];
  const opened = [];
  const indexReads = [];
  mockIPC((command, { id, name, revision }) => {
    assert(revision === 'sql-' + id, '对象树没有绑定当前连接版本');
    if (command === 'describe_sql_object') return [{ name: name + '_id', declaredType: 'integer' }];
    if (command === 'list_object_indexes') {
      indexReads.push(name);
      if (indexReads.length === 1) throw new Error('索引暂不可用');
      return [{ name: name + '_index', unique: true }];
    }
    if (command !== 'list_schema_objects') throw new Error(command);
    return new Promise((resolve, reject) => requests.push({ id, resolve, reject }));
  });
  const showTree = async (active, revision) => {
    root.render(['a', 'b'].map(id => <ObjectTree key={id} profile={{ id, name: id, sqlRevision:'sql-'+id }} active={id === active}
      revision={id === 'a' ? revision : 0} canOpen open={object => opened.push([id, object.name])} />));
    await tick();
  };
  const find = selector => document.querySelector('.object-list ' + selector);
  const status = () => find('.object-status')?.textContent ?? find('[role="status"]')?.textContent;
  await showTree('a', 0);
  assert(!requests.length, '未展开就读取了对象');
  find('.object-row').click();
  await until(() => requests.length === 1, '连接 A 未加载');
  setInput(find('input'), 'target');
  await tick();
  assert(status() === '正在读取…', '筛选掩盖了加载状态');
  await showTree('b', 0);
  find('.object-row').click();
  await until(() => requests.length === 2, '连接 B 未加载');
  assert(requests[1].id === 'b', '连接错误');
  requests[1].resolve([{ kind: 'table', name: 'items', schema: 'main' }]);
  const table = await until(() => find('[aria-level="2"]'), '缺少连接 B 的表');
  table.click();
  await showTree('a', 1);
  await until(() => requests.length === 3, '重新加载连接 A 失败');
  requests[2].reject('数据库拒绝操作（错误码 42501）');
  await until(() => status()?.includes('没有读取权限'), '筛选掩盖了权限错误');
  requests[0].resolve([{ kind: 'table', name: 'target', schema: 'main' }]);
  await tick();
  assert(status()?.includes('42501') && !find('[aria-level="2"]'), '旧目录覆盖了刷新结果');
  await showTree('b', 1);
  assert(find('[aria-selected="true"]')?.title === 'items' && opened.flat().join() === 'b,items', '刷新 A 改变了 B 的选中项');
  await showTree('a', 2);
  requests[3].reject('数据库拒绝操作（错误码 1142）');
  await until(() => status()?.includes('没有读取权限'), '未识别 MySQL 权限错误');
  await showTree('a', 3);
  requests[4].reject('数据库拒绝操作（错误码 11420）');
  await until(() => status()?.includes('读取失败'), '相似错误码被误判');
  await showTree('a', 4);
  requests[5].resolve([]);
  await until(() => status()?.includes('没有匹配项'), '空筛选状态不正确');
  setInput(find('input'), '');
  await until(() => status() === '没有可见对象', '空目录与错误未区分');
  for (const [message, expected] of [
    ['InterSystems 当前账号权限不足，请核对操作权限（SQLCODE 99）', '没有读取权限'],
    ['InterSystems 当前账号权限不足，请核对操作权限（SQLCODE -99）', '没有读取权限'],
    ['InterSystems 找不到指定表或视图（SQLCODE 30）', '读取失败'],
    ['Oracle 返回 ORA-01031', '没有读取权限'],
    ['SQL Server 返回错误 229', '没有读取权限'],
    ['SQL Server 返回错误 2290', '读取失败'],
    ['HTTP SQL 访问被拒绝，请核对账号权限（状态 403）', '没有读取权限'],
    ['HTTP SQL 认证失败，请核对连接凭据（状态 401）', '读取失败'],
  ]) {
    const index = requests.length;
    await showTree('a', index);
    await until(() => requests[index], '刷新后缺少对象请求');
    requests[index].reject(message);
    await until(() => status() === expected + '。' + message, '对象树错误分类或诊断有误 ' + message);
  }
  const beforeRetry = requests.length;
  const retry = find('button[aria-label="重试读取main"]');
  retry.focus();
  for (const key of ['Enter', ' ']) {
    assert(retry.dispatchEvent(new KeyboardEvent('keydown', {key, bubbles:true, cancelable:true})), '对象树拦截了重试按钮按键');
  }
  retry.click();
  await until(() => requests.length === beforeRetry + 1, '分支重试没有重新读取原目标');
  assert(requests[beforeRetry].id === 'a', '分支重试切换了连接');
  requests[beforeRetry].resolve([]);
  await until(() => status() === '没有可见对象', '分支重试成功后的空态不正确');
  assert(document.activeElement === find('[role=tree]'), '重试根节点后焦点没有返回对象树');
  await showTree('a', requests.length);
  await until(() => requests.length === beforeRetry + 2, '缺少树刷新请求');
  requests.at(-1).resolve(['orders', 'items'].map(name => ({kind:'table',schema:'main',name})));
  (await until(() => find('[title="orders"] .object-chevron'), '缺少订单表')).click();
  await until(() => status()?.includes('部分索引未读取') && find('[title^="orders_id"]'), '部分失败时未保留列');
  find('[title="items"] .object-chevron').click();
  const sibling = await until(() => find('[title^="items_index"]'), '兄弟分支未展开');
  find('button[aria-label="重试读取orders"]').click();
  await until(() => find('[title^="orders_index"]'), '重试后未显示索引');
  assert(find('[title^="items_index"]') === sibling && indexReads.join() === 'orders,items,orders' && requests.length === beforeRetry + 2, '分支重试重载了整树或其他表');
  assert(document.activeElement === find('[role=tree]') && find('[data-current=true]').title === 'orders', '重试后活动项不是原分支');
  const loaded = [];
  mockIPC((cmd, args) => {
    assert(args.revision === 'mysql-rev', '数据库列表或对象未绑定连接目标');
    if (cmd === 'describe_sql_object') return [{name:'old_column'}];
    if (cmd === 'list_object_indexes') throw Error('连接已更改，请重新加载');
    if (cmd === 'list_schemas') return ['alpha', 'beta'];
    if (cmd === 'list_schema_objects') {
      loaded.push(args.schema);
      return [{ kind:'table', schema:args.schema, name:'orders' }];
    }
    throw new Error(cmd);
  });
  root.render(<ObjectTree key="server" profile={{ id:'mysql', sqlRevision:'mysql-rev', name:'mysql', network:{ driver:'mysql', host:'localhost', database:'' } }} active revision={0} canOpen open={()=>{}} />);
  await tick();
  find('.object-row').click();
  const beta = await until(() => [...document.querySelectorAll('.object-row')].find(el => el.textContent.includes('beta')), '未列出可用数据库');
  assert(!loaded.length, 'MySQL 无默认库时提前读取了所有对象');
  beta.click();
  await until(() => find('[aria-level="3"]'), '未列出所选库的表');
  assert(loaded.length === 1 && loaded[0] === 'beta', '读取了未选择的库');
  find('[title="orders"] .object-chevron').click();
  await until(() => status() === '连接已更改', '索引目标变化时仍展示旧结构');
  assert(!find('.object-row'), '旧节点未清空');
}

async function check() {
  await show('search');
  await select('books');
  const record = await until(() => element('.record-summary'), '缺少文档摘要');
  assert(record.querySelector('strong').textContent.includes('9007199254740993'), '主键精度丢失');
  record.click(); await tick();
  const fields = () => element('.record-inspector .record-detail');
  assert(fields().textContent.includes('123.4500') && fields().children.length === 3, '未保留字段原文');
  setInput(element('.record-inspector input'), 'EXTRA'); await tick();
  assert(fields().children.length === 1 && fields().querySelector('dt').textContent === 'extra', '字段筛选不正确');
  await click('完整原文');
  assert(element('dialog textarea').value === firstDocument && element('dialog textarea').readOnly, '完整原文被改写或可编辑');
  await click('关闭');
  const documents = calls('search_documents').length;
  const cancelled = await startExport('导出当前页 CSV', ['document'], [[firstDocument]]);
  assert([...document.querySelectorAll('section.search-workbench:not([hidden]) button:disabled')].some(item => item.textContent === '正在导出…'), '导出期间缺少忙碌状态');
  cancelled.resolve(false);
  await tick();
  assert(!document.body.innerText.includes('已导出') && !document.body.innerText.includes('导出失败'), '取消保存后误报导出结果');
  const saved = await startExport('导出当前页 CSV', ['document'], [[firstDocument]]);
  saved.resolve(true);
  await until(() => document.body.innerText.includes('已导出当前文档页'), '缺少文档导出回执');
  assert(calls('search_documents').length === documents, '导出重复请求了文档');
  assert(!calls('search_write').length, '查看文档时意外提交');
  await click('新增文档');
  const input = element('dialog[open] textarea');
  const draft = JSON.stringify({ id: 17, name: '待核对' });
  Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set.call(input, draft);
  input.dispatchEvent(new Event('input', { bubbles: true }));
  await show('redis');
  assert(!document.querySelector('dialog[open]'), '隐藏后仍占用焦点');
  await show('search');
  assert(element('dialog[open] textarea').value === draft, '文档草稿丢失');
  await click('提交写入');
  await show('redis');
  pending.search({ status: 'unknown' });
  await tick();
  await show('search');
  assert(element('dialog[open] textarea').readOnly && document.activeElement.textContent === '关闭', '写入未知后输入或焦点错误');
  assert(calls('search_write').length === 1 && calls('search_write')[0].change.document === draft, '写入重复或内容不匹配');
  await click('关闭');

  await click('新增文档');
  await click('提交写入');
  await until(() => pending.oldTask, '原任务没有开始轮询');
  await show('search', 'two');
  await select('books');
  await click('新增文档');
  await click('提交写入');
  pending.oldTask({ status: 'succeeded', affected: 9, error: null });
  await until(() => document.body.innerText.includes('临时读取失败'), '缺少新任务状态读取失败提示');
  const notices = () => [...document.querySelectorAll('section:not([hidden]) > .search-bar[role="status"]')];
  const old = notices().find((notice) => notice.textContent.includes('one.example'));
  assert(notices().length === 2 && old?.textContent.includes('任务 42'), '新任务覆盖旧目标');
  assert(new Set(notices().map(item => item.querySelector('time').dateTime)).size === 2, '同号回执缺少各自的提交时间');
  assert(new Set(notices().map(item => item.querySelector('button[title="关闭任务提示"]').ariaLabel)).size === 2, '同号任务关闭按钮无法区分');
  assert(!old.textContent.includes('复查任务') && !document.body.innerText.includes('影响 9 条'), '旧目标被轮询或迟到结果覆盖了当前任务');
  old.querySelector('button').click();
  await click('复查任务');
  await until(() => notices().length === 1 && notices()[0].textContent.includes('影响 1 条'), '新任务复查结果不正确');
  assert(calls('search_task').map(({ revision }) => revision).join() === 'one,two,two', '复查目标错误');
  assert(calls('search_write').length === 3, '复查重复写入');

  await show('redis');
  await click(JSON.stringify(key.value));
  await click('删除键');
  await until(() => calls('prepare_redis_delete').length === 1, '未核对目标键');
  await show('jobs');
  await show('redis');
  await click('确认删除');
  await show('jobs');
  await show('redis');
  assert(calls('prepare_redis_delete').length === 2, '提交中重复申请确认');
  assert(calls('cancel_redis_delete').length === 1 && calls('cancel_redis_delete')[0].token === 'preview-1', '取消了错误的删除确认');
  assert(calls('redis_write').length === 1 && calls('redis_write')[0].change.token === 'preview-2', '删除未使用最新确认');
  pending.redis('unknown');
  await tick();
  await show('jobs');
  await show('redis');
  assert(document.activeElement.textContent === '关闭并重新读取', 'Redis 核对按钮未获焦点');
  await click('关闭并重新读取');
  await click('打开指定键');
  assert(element('.redis-review')?.textContent.includes('draft-key') && element('.redis-cell small')?.textContent === '值', '浏览其他键后丢失原目标或值标识');
  await click('重读原键');
  assert(calls('redis_read').at(-1).key.value === key.value && calls('redis_write').length === 1, '核对目标键错误或重复提交');
  await show('redis','two');
  assert(element('.redis-review')?.textContent.includes('连接已变更') && !element('.redis-review .bordered'), '更换连接后还可重读原键');
  await click('已核对，关闭提示');
  assert(!element('.redis-review') && calls('redis_write').length === 1, '关闭提示意外重放写入');

  await show('jobs');
  await select('任务');
  for (let i = 0; i < 2; i++) {
    await click('触发一次');
    await click('确认触发一次');
  }
  assert(document.querySelectorAll('.job-receipts .search-bar').length === 2, '旧回执丢失');
  await click('查看任务历史日志');
  await until(() => element('.job-summary')?.textContent.includes('执行待回执'), '执行状态不正确');
  assert(calls('search_records').at(-1).query.text === '12', '任务历史筛选错误');
  const writes = calls('search_write').length;
  enter(0, '30');
  await until(() => element('[role=alert]')?.textContent.includes('日志服务繁忙'), '复查失败提示缺失', 200);
  assert(element('.job-summary').textContent.includes('执行待回执'), '复查失败丢失此前结果');
  await click('复查执行状态');
  await until(() => element('.job-summary')?.textContent.includes('执行成功'), '回执未更新', 200);
  assert(element('.search-records').textContent.includes('执行失败'), '不同终态未分别展示');
  assert(calls('refresh_job_logs').every(args => args.jobId === '12' && args.revision === 'one'), '复查使用了未提交的筛选或错误连接');
  await click('复查执行状态');
  await until(() => pending.logs, '未开始复查', 200);
  await click('停止自动复查');
  assert(calls('cancel_query').at(-1)?.queryId === calls('refresh_job_logs').at(-1).queryId, '复查未取消原请求');
  pending.logs({ hits: [], offset: 0, limit: 50, estimatedTotalHits: 0 });
  await tick();
  assert(element('.job-summary')?.textContent.includes('执行成功') && calls('search_write').length === writes, '复查迟到结果覆盖或重复触发任务');
  await show('jobs', 'two');
  assert(document.querySelectorAll('.job-receipts .search-bar').length === 2 && !element('.job-receipts')?.textContent.includes('查看任务历史日志'), '改配置后旧回执跳转仍可用');
  await show('rabbit');
  await select('队列');
  await click('填入队列');
  assert(document.activeElement === element('form.search-bar input'), '填入队列后焦点错误');
  await click('取样并重新入队');
  const samples = () => calls('search_records').filter(({ id }) => id === 'rabbit');
  assert(samples()[0].query.text === ' reports ' && samples()[0].query.filter === 'sample', '取样队列名或操作错误');
  await click('取消取样');
  assert(calls('cancel_query').at(-1)?.queryId === samples()[0].queryId, '取消请求目标错误');
  pending.sample({ cancelled: true, history: 'failed', result: { Err: '已取消读取' } });
  await until(() => document.body.innerText.includes('已取消取样') && document.body.innerText.includes('取样的历史记录保存失败'), '取样取消或历史状态缺失');
  assert(element('form.search-bar button.primary').textContent === '搜索队列', '取样后目录搜索目标错误');
  await click('刷新');
  assert(samples().length === 1, '刷新重复取样');
  await click('取样并重新入队');
  pending.sample(run({hits:[JSON.stringify({payload:'/wBh',payload_encoding:'base64',routing_key:'orders',redelivered:false,exchange:''}),JSON.stringify({payload:'***',payload_encoding:'base64',routing_key:'other',
    ...Object.fromEntries(Array.from({length:99},(_,i)=>['attr'+i,i]))})],estimatedTotalHits:2}));
  await click('Base64 · /wBh');
  assert(element('.message-detail')?.textContent.includes('默认交换机') && element('.message-detail')?.textContent.includes('重新投递否'), 'RabbitMQ 路由或投递状态缺失');
  await click('十六进制');
  assert(element('.message-detail pre').textContent === 'ff0061','RabbitMQ 二进制转换错误');
  await click('Base64 · ***');
  await click('十六进制');
  assert(element('.message-detail [role=alert]')?.textContent.includes('Base64'),'无效的 Base64 未反馈');
  element('.message-tabs button:last-child').click();await tick();
  assert(element('.message-detail [role=tabpanel]').textContent.includes('不完整'),'解码错误未保留');
  await click('查看原文');
  assert(element('.message-detail pre').textContent.includes('***') && samples().length===2,'查看原文丢失数据或重复取样');
  assert(document.activeElement === element('.message-tabs [aria-selected=true]'),'原文标签未获焦');
  element('.message-tabs button:nth-child(3)').click();await tick();
  assert(document.querySelectorAll('.message-detail dt').length===100 && !element('.message-detail dl').textContent.includes('attr98'),'元数据上限错误');
  await click('查看原文');
  assert(element('.message-detail pre').textContent.includes('attr98') && samples().length===2,'元数据未保留完整原文');
  await click('刷新');
  await click('取样并重新入队');
  await select('交换机');
  assert(calls('cancel_query').at(-1)?.queryId === samples()[2].queryId, '离开队列后取样请求仍在等待');
  pending.sample(run({ hits: ['late-message'], estimatedTotalHits: 1 }));
  await tick();
  assert(!document.body.innerText.includes('late-message') && samples().length === 3, '迟到的取样结果覆盖了交换机目录');
  await click('发布消息');
  const editor = element('dialog textarea');
  const message = { ...JSON.parse(editor.value), exchange: ' orders ', routingKey: ' queue ' };
  Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value').set.call(editor, JSON.stringify(message));
  editor.dispatchEvent(new Event('input', { bubbles: true }));
  await tick();
  await click('确认发布');
  await until(() => element('.publish-receipt')?.textContent.includes('交换机 " orders " · 路由键 " queue "'), '交换机或路由键显示错误');
  await click('发布消息');
  await click('确认发布');
  await until(() => element('dialog [role=alert]')?.textContent.includes('避免重复发布'), '缺少发布结果未知提示');
  assert(!element('.publish-receipt') && element('dialog textarea').readOnly && !element('dialog button.primary'), '结果未知时残留回执或允许重复提交');
  await click('关闭');
  await show('mqtt');
  await select('订阅主题');
  const mqttReads = () => calls('search_records').filter(({ id }) => id === 'mqtt');
  await click('刷新');
  assert(!mqttReads().length && !calls('search_documents').some(({ id }) => id === 'mqtt'), '默认主题被自动订阅');
  await click('取样 3 秒');
  assert(mqttReads()[0].query.text === 'site/+' && !mqttReads()[0].query.filter, '默认订阅错误');
  await click('取消取样');
  assert(calls('cancel_query').at(-1)?.queryId === mqttReads()[0].queryId, '取消 MQTT 目标错误');
  pending.sample({ cancelled: true, history: 'disabled' });
  await until(() => document.body.innerText.includes('已取消取样'), '未显示 MQTT 取消状态');
  enter(0, ' site/1 ');
  await click('取样 3 秒');
  pending.sample(run({ hits: [JSON.stringify({topic:' site/1 ',qos:0,retain:true,duplicate:false,payload:{encoding:'utf8',value:'mqtt-message'}})], estimatedTotalHits: 1 }));
  await until(() => element('.search-document'), '缺少 MQTT 消息');
  await click('mqtt-message');
  assert(element('.message-detail')?.textContent.includes('QoS0保留消息是重复投递否') && element('.message-detail pre').textContent === 'mqtt-message', 'MQTT 消息详情不完整');
  assert(mqttReads()[1].query.text === ' site/1 ' && !document.body.innerText.includes('下一页'), '订阅名称或分页错误');
  await publish();
  await show('mqtt', 'one', 1);
  await click('刷新');
  assert(mqttReads().length === 2 && !calls('search_documents').some(({ id }) => id === 'mqtt'), '发布或目录更新重复订阅');
  await click('取样 3 秒');
  await show('mqtt', 'two');
  pending.sample(run({ hits: ['late-mqtt'], estimatedTotalHits: 1 }));
  await select('订阅主题');
  assert(!element('.publish-receipt'), '新配置展示了旧配置的发布回执');
  assert(element('form.search-bar button.primary').disabled && !element('.search-document'), '无默认主题允许空订阅或显示旧消息');

  for (const [id, target, start, label] of partitions) {
    await show(id);
    await select('orders');
    const reads = () => calls('search_records').filter((args) => args.id === id);
    assert(element('form.search-bar button.primary').disabled, id + ' 允许空分区读取');
    if (id === 'pulsar') enter(1, start);
    await click(id === 'rocketmq' ? '填入队列' : '填入分区');
    assert(reads().length === 0 && element('form.search-bar input').value === target, id + ' 未正确填入或提前取样');
    assert(document.activeElement === element('form.search-bar').querySelectorAll('input')[1], id + ' 未聚焦起点');
    if (id === 'rocketmq') {enter(1,start); await tick();}
    await click('读取消息');
    const { query } = reads()[0];
    assert(query.text === target && query.filter === (start || undefined) && query.offset === 0 && query.limit === 50, id + ' 取样范围错误');
    enter(0, 'other');
    pending.sample(run({ hits: ['sample-' + id], estimatedTotalHits: 1 }));
    await until(() => element('.search-document'), id + ' 缺少消息');
    assert(document.body.innerText.includes(JSON.stringify(target)) && document.body.innerText.includes(label), id + ' 取样范围随输入改变');
    assert(element('.sample-summary small')?.textContent.includes('上次取样'), id + ' 条件改变后没有区分原结果');
    enter(0, target); await tick();
    if (id === 'rocketmq') {
      assert(!element('form.search-bar').querySelectorAll('input')[1].value && element('form.search-bar button.primary').disabled, '切换队列沿用了错误偏移');
      enter(1,start); await tick();
    }
    assert(!element('.sample-summary small') && reads().length === 1, id + ' 恢复输入后仍显示修改标记或自动取样');
    await publish();
    await show(id, 'one', 1);
    assert(element('.search-document')?.textContent === 'sample-' + id, id + ' 取样结果被目录覆盖');
    if (id === 'rocketmq') {
      assert(element('.publish-receipt').textContent.includes('未取得可信') && !element('.receipt-id') && !element('.publish-receipt button:not(.icon)'), '无可信回执时推断了投递位置');
      await publish();
      assert(element('.publish-receipt').textContent.includes('未取得可信') && element('.receipt-id')?.textContent === 'server-id-only' && !element('.publish-receipt button:not(.icon)'), '仅有服务端 ID 时推断了投递位置或丢失 ID');
      await click('发布消息'); await click('JSON');
      const payload = '{"id":9007199254740993}';
      const area = element('dialog textarea');
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype,'value').set.call(area,payload);
      area.dispatchEvent(new Event('input',{bubbles:true})); await tick(); await click('确认发布');
      assert(JSON.parse(calls('search_write').at(-1).change.document).payload.value === payload, 'JSON 载荷精度丢失');
      await click('填入取样条件');
      const inputs = element('form.search-bar').querySelectorAll('input');
      assert(inputs[0].value === target && inputs[1].value === '9007199254740993' && reads().length === 1,'回填位置不正确或自动读取');
      await click('sample-rocketmq'); await click('十六进制');
      assert(element('.message-detail pre')?.textContent === '73616d706c652d726f636b65746d71','消息详情未正确显示二进制内容');
    }
    await click('刷新');
    await until(() => element('button[aria-label^="填入"]'), id + ' 刷新未返回目录');
    assert(reads().length === 1, id + ' 刷新重放了读取请求');
  }
  await show('search', 'three');
  await select('books');
  const writesBeforeRetry = calls('search_write').length;
  const samplesBeforeRetry = calls('search_records').length;
  catalogFailure = true;
  await click('刷新');
  await until(() => element('[role="alert"]')?.textContent.includes('目录暂不可用'), '未显示目录读取失败');
  catalogFailure = false;
  const documentReads = calls('search_documents').length;
  await click('重试读取索引');
  await until(() => element('select')?.value === 'books', '目录重试丢失选择');
  assert(document.activeElement === element('.native-header'), '重试目录后焦点丢失');
  assert(calls('search_documents').length === documentReads && calls('search_records').length === samplesBeforeRetry, '目录重试重放了记录读取或取样');
  enter(0, '报表'); enter(1, 'id > 5');
  recordFailure = true;
  await click('搜索文档');
  await until(() => element('[role="alert"]')?.textContent.includes('查询暂不可用'), '未显示记录读取失败');
  enter(0, '未提交的内容'); enter(1, 'id > 50');
  await until(() => element('.scope-note')?.textContent.includes('上次提交'), '重试条件没有区分输入草稿');
  recordFailure = false; emptyRecords = true;
  await click('重新读取文档');
  await until(() => element('.native-empty strong')?.textContent === '没有符合条件的文档', '查询空结果缺少指引');
  const retry = calls('search_records').at(-1);
  assert(retry.query.text === '报表' && retry.query.filter === 'id > 5' && retry.query.offset === 0, '重试丢失已提交条件');
  assert(element('form.search-bar input').value === '未提交的内容' && element('.scope-note'), '重试覆盖了查询草稿');
  searchPage = { hits:Array(50).fill(firstDocument), estimatedTotalHits:75, limit:50, offset:0 };
  await click('搜索文档');
  assert(!element('.scope-note'), '提交新条件后仍显示旧条件提示');
  recordFailure = true;
  await click('下一页');
  await until(() => element('.workbench-feedback [role=alert]')?.textContent.includes('第 51 条'), '失败位置不明确');
  const readStatus = element('[aria-label="文档读取状态"]');
  assert(document.activeElement === readStatus, '翻页失败后未聚焦读取状态');
  readStatus.querySelector('button').focus();
  recordFailure = false; searchPage = {hits:[firstDocument],estimatedTotalHits:51,limit:50,offset:50};
  await click('重新读取文档');
  assert(calls('search_records').at(-1).query.offset === 50 && element('.search-document'), '记录重试没有保留失败页');
  assert(document.activeElement === readStatus && readStatus.textContent.includes('第 51 条'), '重试后焦点未保留在结果页');
  searchPage = undefined;
  await click('浏览全部');
  await until(() => element('.native-empty strong')?.textContent === '暂无文档', '浏览空结果与查询无匹配未区分');
  emptyRecords = false; emptyCatalog = true;
  await show('search', 'four');
  await until(() => element('.native-empty strong')?.textContent === '暂无索引', '空目录缺少范围和权限指引');
  emptyCatalog = false;
  assert(calls('search_write').length === writesBeforeRetry, '只读恢复流程重放写入');

  redisBatch = { keys: [], nextCursor: '17' };
  await show('redis', 'five');
  await until(() => element('.redis-empty')?.textContent.includes('游标尚未结束'), '空批次误判为扫描结束');
  redisBatch = { keys: [], nextCursor: null };
  await click('继续扫描');
  await until(() => element('.redis-empty strong')?.textContent.includes('扫描结束'), '未显示扫描结束');
  assert(calls('redis_keys').at(-1).options.cursor === '17', '空批次续扫没有沿用原游标');
  const redisWrites = calls('redis_write').length;
  const binaryKey = { encoding:'hex', value:'ff00' };
  redisBatch = { keys: [], nextCursor:'9007199254740993' };
  enter(0, '账单:*');
  await click('扫描');
  redisScanFailure = true;
  await click('继续扫描');
  await until(() => document.body.innerText.includes('扫描暂不可用'), '未显示 Redis 扫描失败');
  enter(0, '新模式:*');
  await until(() => element('.scope-note')?.textContent.includes('账单:*'), '未提示仍按原模式续扫');
  const scansBeforeRetry = calls('redis_keys').length;
  redisScanFailure = false; redisBatch = { keys:[binaryKey], nextCursor:null };
  await click('重试扫描');
  await until(() => calls('redis_keys').length === scansBeforeRetry + 1 && element('.search-records'), '扫描重试未恢复键列表');
  const scanRetry = calls('redis_keys').at(-1);
  assert(scanRetry.options.cursor === '9007199254740993' && scanRetry.pattern?.encoding === 'utf8' && scanRetry.pattern.value === '账单:*' && scanRetry.options.recordHistory, '扫描重试丢失游标、匹配模式或历史选项');
  assert(element('form.search-bar input').value === '新模式:*' && document.activeElement === element('.workbench-feedback p'), '扫描重试丢失草稿或焦点');
  redisReadMode = 'list';
  await click('0xff00');
  const rawKey = JSON.stringify(binaryKey);
  const keysExport = await startExport('导出本批键 CSV', ['key'], [[rawKey]]);
  keysExport.resolve(true);
  await until(() => document.body.innerText.includes('已导出本批键'), '缺少键导出回执');
  const rows = Array.from({ length: 3 }, () => [rawKey, 'list', JSON.stringify([key])]);
  const reads = calls('redis_read').length;
  const failed = await startExport('导出本批值 CSV', ['key', 'type', 'row'], rows);
  failed.reject(new Error('保存失败'));
  await until(() => element('.redis-value [role=alert]')?.textContent.includes('导出失败'), '缺少值导出失败回执');
  const retried = await startExport('导出本批值 CSV', ['key', 'type', 'row'], rows);
  retried.resolve(true);
  await until(() => document.body.innerText.includes('已导出本批值'), '重试后缺少值导出回执');
  assert(!element('.redis-value [role=alert]') && calls('redis_read').length === reads && calls('redis_keys').length === scansBeforeRetry + 1,
    '重试导出后残留错误或重新读取了 Redis');
  redisReadMode = 'error';
  await click('读取下一批值');
  await until(() => element('.redis-value [role=alert]')?.textContent.includes('本批读取失败'), '翻页错误未显示');
  setInput(element('form + form input'), '另一键');
  redisReadMode = 'pending';
  await click('重试读取本批');
  const readRetry = calls('redis_read').at(-1);
  assert(readRetry.options.cursor === '100' && readRetry.key.encoding === 'hex' && readRetry.key.value === 'ff00' && readRetry.options.recordHistory, '读键重试未保留原键、编码、游标和历史选项');
  await click('取消读键');
  assert(calls('cancel_query').at(-1)?.queryId === readRetry.queryId, '取消没有对应当前读键请求');
  pending.readKey({ ...run(null), cancelled:true });
  await until(() => element('.redis-value [role=status][tabindex]')?.textContent.includes('已取消读键'), '取消后丢失原批次');
  redisReadMode = 'list';
  await click('重试读取本批');
  assert(calls('redis_read').at(-1).options.cursor === '100' && document.activeElement === element('.redis-value .workbench-feedback p') && element('.redis-cell'), '取消后重试丢失位置或焦点');
  const positions = () => [...element('.redis-rows').querySelectorAll('.redis-position')].map(node => node.textContent).join();
  assert(positions() === '101,102,103' && document.activeElement.textContent.includes('第 101–103 项'), '列表末批序号或范围错误');
  for (const [action, position] of [['编辑',102],['删除',103]]) {
    element(`button[aria-label="${action}第 ${position} 个元素"]`).click();
    const dialog = await until(() => element('dialog[open]'), '未打开列表确认');
    assert(dialog.textContent.includes(`列表位置 ${position} · 原值`), '重复值的显示位置与操作目标不一致');
    await click('取消');
  }
  await click('从头读取');
  assert(calls('redis_read').at(-1).options.cursor === '0' && positions() === '1,2,3', '从头读取未回到首批');
  for (const [kind, cursor, expected] of [['zset','100','101'], ['set','9007199254740993','1'], ['stream','1723000000000-0','1']]) {
    redisReadMode = kind;
    await click('0xff00');
    await click('读取下一批值');
    assert(calls('redis_read').at(-1).options.cursor === cursor && positions() === expected, kind + ' 的游标或序号不正确');
  }
  redisReadMode = 'list';
  await click('0xff00');
  redisReadMode = 'pending';
  await click('读取下一批值');
  redisBatch = undefined; redisReadMode = undefined;
  await show('redis','changed');
  pending.readKey({ ...run(null), result:{Err:'旧连接错误'} });
  await tick();
  assert(!element('.redis-value') && !element('.scope-note') && !document.body.innerText.includes('旧连接错误'), '更换连接后仍展示旧读取或重试');
  assert(calls('redis_write').length === redisWrites, '读键或扫描重试触发写入');
  await show('jobs', 'fields');
  await select('任务');
  assert(document.querySelectorAll('section.search-workbench:not([hidden]) .fields-disclosure').length === 1, '字段结构和按键查找出现重复活动节点');
  assert(document.querySelectorAll('section.search-workbench:not([hidden]) .fields-disclosure + form.search-bar').length === 1, '按键查找出现重复活动表单');
  fieldFailure = true;
  element('.fields-toggle').click();
  await until(() => element('.fields-toggle')?.getAttribute('aria-expanded') === 'true', '字段结构按钮未展开');
  await until(() => element('.workbench-feedback [role="alert"]')?.textContent.includes('字段暂不可用'),
    '字段读取失败缺少反馈 ' + element('.fields-disclosure')?.outerHTML + ' ' + JSON.stringify(calls('search_fields')));
  const documentsBeforeFields = calls('search_documents').length;
  fieldFailure = false; emptyFields = true;
  await click('重试读取字段');
  await until(() => document.body.innerText.includes('服务端未返回字段结构'), '字段空态不明确');
  assert(document.activeElement === element('[aria-label="字段信息"]'), '重试后焦点未保留在字段信息区');
  assert(calls('search_documents').length === documentsBeforeFields, '字段重试重放了记录列表');
  const lookupForm = element('.fields-disclosure + form.search-bar');
  setInput(lookupForm.querySelector('input'), '12');
  await tick();
  lookupFailure = true;
  lookupForm.querySelector('button[type="submit"],button:not([type])').click();
  await until(() => lookupForm.textContent.includes('记录暂不可用'), '按键查找失败缺少反馈');
  lookupFailure = false;
  await tick();
  lookupForm.querySelector('button[type="submit"],button:not([type])').click();
  await until(() => lookupForm.textContent.includes('已找到任务'), '按键查找重试没有恢复');
  assert(calls('search_write').length === writesBeforeRetry, '字段或按键查找恢复流程重放写入');
  await checkGrids({ root, tick, until, assert });
  await checkTrees();
  await checkProfiles();
  await checkAgentProfiles();
  output.textContent = 'PASS Meilisearch Redis XXL-JOB RabbitMQ MQTT Kafka Pulsar RocketMQ TableView Results ObjectTree ProfileDialog AgentDialog';
}
check().catch((error) => { output.textContent = 'FAIL ' + error.message + ' ' + error.stack?.split('\n').slice(1,4).join(' '); });
