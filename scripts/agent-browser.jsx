import { useState } from 'react';
import { createRoot } from 'react-dom/client';
import { mockIPC } from '@tauri-apps/api/mocks';
import '../src/style.css';
import { AgentDialog } from '../src/AgentDialog';

const params = new URLSearchParams(location.search);
const total = Number(params.get('count'));
const profile = { id: 'db', name: '订单库', sqlRevision: 'saved' };
const adapter = { id: 'sqlite', agentStructure: true, agentQuery: true, agentQueryByName: true };
const preferences = { value: { grantTemplates: [] }, ready: true, saving: false, update: () => {} };
const goToKeys = () => {};
const sleep = (ms = 25) => new Promise((resolve) => setTimeout(resolve, ms));
const find = (selector) => document.querySelector(selector);
const count = (selector) => document.querySelectorAll(selector).length;
const assert = (value, message) => {
  if (!value) throw Error(message);
};
const until = async (predicate, message) => {
  for (let i = 0; i < 120; ++i) {
    if (predicate()) return;
    await sleep(15);
  }
  throw Error(message);
};
async function click(selector) {
  const el = find(selector);
  assert(el && !el.matches(':disabled'), `无法操作 ${selector}`);
  el.focus();
  el.click();
  await sleep();
}
async function input(selector, value) {
  const element = find(selector);
  Object.getOwnPropertyDescriptor(Object.getPrototypeOf(element), 'value').set.call(element, value);
  element.dispatchEvent(new Event('input', { bubbles: true }));
  await sleep();
}
const connections = [
  { id: 'db', name: '订单库', adapter, revision: 'saved' },
  { id: 'other', name: '分析库', adapter, revision: 'other-revision' },
];
let multi = false, multiGrant, multiApplied = 0;
const multiWrites = [];
function MultipleConnections() {
  const [id, setId] = useState('db');
  return <AgentDialog target={connections.find(item => item.id === id)} connections={connections} onConnection={setId}
    initialClient="locked" onApplied={() => multiApplied++} preferences={preferences} goToKeys={goToKeys} close={async () => {}} />;
}
let policyAttempts = 0;
let catalogAttempts = 0;
let fault = 'catalog',
  benchmark = false,
  release,
  batches = 0,
  read = 0,
  writes = 0;
let recoveryRun = 0;
const tables = Array.from({ length: total }, (_, i) => ({
  kind: 'table',
  schema: null,
  name: 'table_' + String(i).padStart(4, '0'),
}));
const pgTables = Array.from({ length: 42 }, (_, i) => ({
  kind: 'table', schema: i % 2 ? '乙' : '甲', name: `表${Math.floor(i / 2)}`,
}));
const pgReads = [];
const sqliteReads = [];
const finished = [];
const wide = Array.from({ length: 200 }, (_, i) => ({ name: 'column_' + i, declaredType: 'INTEGER' }));
const fields = ['id', 'phone', 'internal_code', 'email'].map((name) => ({ name, declaredType: 'TEXT' }));
mockIPC(async (cmd, args) => {
  switch (cmd) {
    case 'agent_policy':
      return {
        revision: 5,
        stateRevision: 5,
        settings: {
          defaultAccess: 'structure',
          ceiling: 'query',
          paused: false,
          overrides: {},
          sensitiveTerms: ['internal_'],
          write: 'confirm',
        },
      };
    case 'agent_scope_policy':
      policyAttempts++;
      if (policyAttempts === 1 || policyAttempts === 3) throw Error('策略读取暂时失败');
      if (policyAttempts === 2) {
        const parentSettings = {defaultAccess:'structure',ceiling:'query',paused:false,overrides:{},sensitiveTerms:[],write:'confirm'};
        return {settings:{...parentSettings,defaultAccess:'deny'},parentSettings,revision:1,followsParent:false,parentRevision:5,parentScopeId:'global'};
      }
      return {
        settings:{defaultAccess:'structure',ceiling:'query',paused:false,overrides:{},sensitiveTerms:['internal_'],write:'confirm'},
        parentSettings:{defaultAccess:'structure',ceiling:'query',paused:false,overrides:{},sensitiveTerms:['internal_'],write:'confirm'},
        revision:0,followsParent:true,parentRevision:5,parentScopeId:'global',
      };
    case 'list_agent_profiles':
      return multi ? connections : [{ ...profile, adapter, revision: 'saved' }];
    case 'list_agent_clients':
      return [{ id: 'test', name: '分析', generation: 0 }, ...(multi ? [{ id: 'locked', name: '已锁定', generation: 5 }] : [])];
    case 'list_agent_grants':
      return multiGrant ? [multiGrant] : [];
    case 'sqlite_agent_write_columns':
      return fields.map(column => ({ ...column, primaryKey: column.name === 'id', writable: true }));
    case 'list_agent_groups':
      return [];
    case 'list_objects':
      catalogAttempts++;
      if (fault === 'catalog') throw Error('目录读取失败');
      return [adapter.id === 'postgres' ? pgTables : tables, 'snapshot'];
    case 'describe_postgres_tables': {
      assert(args.id === 'db' && args.pairingRevision === 'snapshot', 'PostgreSQL 目标或版本错误');
      pgReads.push(args.tables);
      if (pgReads.length === 2) throw Error('暂时无法读取第二批');
      return args.tables.map(([schema, name]) => [{ name: `${schema}_${name}_可见`, declaredType: 'integer' }]);
    }
    case 'close_sqlite_scan':
      finished.push(args.scanId);
      return;
    case 'describe_sqlite_tables':
      assert(args.id === 'db' && args.pairingRevision === 'snapshot' && args.tables.length <= 20, '批量读取目标或数量错误');
      batches++;
      if (fault === 'scan') {
        sqliteReads.push(args);
        if (sqliteReads.length === 2) return new Promise(resolve => { release = () => resolve(args.tables.map(() => fields)); });
        if (sqliteReads.length === 4) throw Error('第二次检索中断');
      }
      if (fault === 'stop') return new Promise(resolve => {release = () => resolve(args.tables.map(() => fields));});
      if (fault === 'field') throw Error('暂时不可读');
      return args.tables.map(() => fields);
    case 'describe_object':
      assert(args.pairingRevision === 'snapshot', '目标已变化');
      read++;
      if (fault === 'stop')
        return new Promise((resolve) => {
          release = () => resolve(fields);
        });
      if (fault === 'field') throw Error('暂时不可读');
      return benchmark || args.name === 'table_0000' ? wide : fields;
    case 'change_connection_rule':
      assert(!args.apply, '预览触发保存');
      return [];
    case 'pair_agent':
      if (multi) {
        multiWrites.push(args);
        multiGrant = {id:'grant', client:args.options.client, name:args.name, connection:args.connection,
          objects:args.objects, writeGrants:args.options.writeGrants, byName:args.byName, effective:'query',
          expiresAt:null, pageLimit:100, pageKib:256, timeoutSeconds:30};
        return {grant: multiGrant};
      }
      writes++;
      throw Error('暂时无法保存授权');
    case 'revoke_agent':
      assert(multi && args.id === 'grant' && args.revision === 5, '撤销目标或版本错误');
      multiGrant = undefined;
      return;
    default:
      throw Error(cmd);
  }
});
// 已加载组件、内存中的目录夹具。测到可见状态所在的动画帧，排除网络与浏览器自动化往返。
async function measurePermissions(root) {
  benchmark = true;
  const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
  async function measure(label, run, ready) {
    const values = [];
    for (let i=0;i<20;i++) {
      await frame();
      const start = performance.now();
      run(i);
      do {
        await frame();
        assert(performance.now()-start < 3000, label+'未完成');
      } while (!ready(i));
      values.push(performance.now()-start);
    }
    values.sort((a,b)=>a-b);
    return `${label} ${values[18].toFixed(1)} ms`;
  }
  const search = '[aria-label="搜索对象和已加载字段"]';
  const timings = [];
  const baseline = read;
  let prior;
  timings.push(await measure('打开权限', i=>{
    prior=find('.agent-dialog');
    root.render(<AgentDialog key={i} target={profile} preferences={preferences} goToKeys={goToKeys} close={async()=>{}}/>);
  }, ()=>find('.agent-dialog')!==prior && find('.tree-object button')));
  assert(read===baseline, '打开权限页提前读取字段');
  const setValue=Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
  timings.push(await measure('本地搜索', i=>{
    const input=find(search);
    setValue.call(input,i%2?'':tables.at(-1).name);
    input.dispatchEvent(new Event('input',{bubbles:true}));
  }, i=>find('.tree-actions label').textContent.trim()===`匹配 ${i%2?total:1}`));
  await click('[aria-label="查看 table_0000"]');
  await until(()=>find('.access-field'),'计时前缺少字段');
  await input('[aria-label="搜索字段"]','column_1');
  // 200 个字段中有 11 个包含 column_10，勾选计数只包含筛选结果。
  await input('[aria-label="搜索字段"]','column_10');
  timings.push(await measure('勾选或清空', i=>find(i%2?'[data-fields=clear]':'[data-fields=all]').click(),
    i=>find('.draft-count').textContent.endsWith(`${i%2?0:11} 个字段`)));
  assert(read===baseline+1,'已缓存操作重复读取元数据');
  return '20 次 P95，'+timings.join('、');
}
async function checkSqliteResume(root) {
  fault = 'scan';
  release = undefined;
  root.render(<AgentDialog key="sqlite-resume" target={profile} preferences={preferences} goToKeys={goToKeys} close={async () => {}} />);
  const search = '[aria-label="搜索对象和已加载字段"]';
  await until(() => find('.agent-columns input') === null && find('.tree-object button'), '重开 SQLite 目录失败');
  await input(search, 'phone');
  await until(() => find('.load-fields:not(:disabled)'), '未就绪的 SQLite 检索');
  await click('.load-fields');
  await until(() => release, '没有进入第二批');
  await click('.access-status button');
  assert(find('.load-fields').textContent.includes(String(total - 20)), '停止后没有保留已完成的 20 张表');
  await click('.load-fields');
  await until(() => find('.access-status [role=alert]')?.textContent.includes('第二次检索中断'), '缺少续查失败提示');
  release();
  await sleep();
  assert(find('.load-fields').textContent.includes(String(total - 40)) && find(search).value === 'phone', '迟到批次覆盖了新进度');
  await click('.load-fields');
  await until(() => !find('.load-fields') && find('.tree-actions label').textContent.trim() === `匹配 ${total}`, '续查未完成');
  const first = sqliteReads[0].scanId, second = sqliteReads[2].scanId, third = sqliteReads[4].scanId;
  assert(first && second && third && new Set([first,second,third]).size === 3, '独立检索共用了读取标识');
  assert(sqliteReads[1].scanId === first && sqliteReads[3].scanId === second && sqliteReads.slice(4).every(r => r.scanId === third), '同一轮读取标识变化');
  assert([first,second,third].every(id => finished.filter(value => value === id).length === 1), '停止、出错或成功后没有结束检索');
  assert(sqliteReads[1].tables[0] === tables[20].name && sqliteReads[3].tables[0] === tables[40].name, '检索顺序错误');
  const completed = [sqliteReads[0], sqliteReads[2], ...sqliteReads.slice(4)].flatMap(r => r.tables);
  assert(JSON.stringify(completed) === JSON.stringify(tables.map(t => t.name)), '续查重复或遗漏了已读取的对象');
  assert(find('.draft-count').textContent.endsWith('0 个对象 · 0 个字段') && writes === 1, '停止或重试改变了草稿');
  fault = '';
}
async function checkFieldRecovery(root, mode) {
  const previous = find('.agent-dialog');
  const baseline = read;
  const narrow = matchMedia('(max-width:760px)').matches;
  const search = '[aria-label="搜索对象和已加载字段"]';
  release = undefined;
  fault = mode;
  root.render(<AgentDialog key={`${mode}-${++recoveryRun}`} target={profile} preferences={preferences} goToKeys={goToKeys} close={async () => {}} />);
  await until(() => find('.agent-dialog') !== previous && find('[aria-label="查看 table_0001"]'), '未打开恢复检查目录');
  await click('[aria-label="查看 table_0001"]');
  if (mode === 'stop') {
    await until(() => release && find('.access-status button'), '未开始单表读取');
    await click('.access-status button');
  } else {
    await until(() => find('.agent-fields [role=alert] button'), '缺少单表重试');
  }
  if (narrow) await click('.access-tabs button');
  fault = '';
  await input(search, 'phone');
  await click('.load-fields');
  await until(() => !find('.load-fields') && find('.agent-columns input'), '批量检索未补齐当前对象');
  if (release) { release(); await sleep(); }
  if (narrow) await click('.access-tabs button:last-child');
  assert(!find('.agent-fields [role=alert]') && !find('.dialog-fields [role=status] button'),
    `批量补齐字段后仍有${mode === 'stop' ? '停止' : '失败'}提示`);
  assert(read === baseline + 1 && find(search).value === 'phone' && writes === 1, '补齐字段时额外请求或搜索丢失');
}
async function checkPostgres(root) {
  adapter.id = 'postgres';
  root.render(<AgentDialog key="postgres" target={profile} preferences={preferences} goToKeys={goToKeys} close={async () => {}} />);
  await until(() => find('[aria-label="查看 甲 / 表0"]'), 'PostgreSQL 目录未加载');
  const search = '[aria-label="搜索对象和已加载字段"]';
  await input(search, '可见');
  await click('.load-fields');
  await until(() => find('.access-status [role=alert]')?.textContent.includes('第二批'), '未显示第二批失败');
  assert(find('.load-fields').textContent.includes('22') && find(search).value === '可见', '未保留已加载的 20 个对象或搜索词');
  await click('.load-fields');
  await until(() => find('.tree-actions label').textContent.trim() === '匹配 42', '重试后匹配数错误');
  const pairs = pgTables.map(({ schema, name }) => [schema, name]);
  const expected = [pairs.slice(0, 20), pairs.slice(20, 40), pairs.slice(20, 40), pairs.slice(40)];
  assert(JSON.stringify(pgReads) === JSON.stringify(expected), '重试重复读取已完成批次或错误合并了跨 Schema 同名表');
  await input(search, '乙_表20_可见');
  assert(count('.tree-object') === 1 && find('[aria-label="查看 乙 / 表20"]'), '跨 Schema 同名表字段错位');
  assert(find('.draft-count').textContent.endsWith('0 个对象 · 0 个字段') && writes === 1, '检索意外修改授权');
}
async function checkMultiple(root) {
  multi = true;
  benchmark = false;
  adapter.id = 'sqlite';
  const narrow = matchMedia('(max-width:760px)').matches;
  const select = '[aria-label="勾选 table_0001"]';
  const other = '.agent-connections button:last-child';
  root.render(<MultipleConnections />);
  await until(() => find('.agent-context')?.textContent.includes('已锁定') && find(select), '多选连接未锁定指定密钥');
  assert(!find('[aria-label="授权密钥"]') && find('#agent-heading').textContent.includes('订单库'), '未锁定授权上下文');
  assert(find('.agent-connections').checkVisibility() !== narrow, '多选连接栏断点错误');
  await click(select);
  await until(() => find(select).indeterminate, '勾选后未保留敏感字段半选状态');
  if (narrow) await click('.agent-back');
  await click(other);
  await click('.confirm-action button');
  if (narrow) await click('.agent-connections [aria-current=true]');
  await until(() => find(select)?.indeterminate && find('#agent-heading').textContent.includes('订单库'), '取消切换丢失原连接草稿');
  if (narrow) await click('.agent-back');
  await click(other);
  await click('.confirm-action .danger');
  await until(() => find('#agent-heading').textContent.includes('分析库') && find(select), '未按确认切换目标');
  assert(!find(select).indeterminate && !find(select).checked && !multiApplied, '连接之间串用草稿或触发提交回调');
  await click('[data-rule=query]');
  await click(select);
  await click('[aria-label="查看 table_0001"]');
  await click('.agent-mode button:last-child');
  const remove = '.write-actions [aria-label="table_0001 删除"]';
  await until(() => find(remove) && !find(remove).disabled, '未开放已核对主键的 SQLite 删除动作');
  assert(!find('.agent-columns') && !find(remove).checked, '写入混入读取字段或隐式开启动作');
  await click('.confirm-name');
  await click(remove);
  assert(!find('.confirm-name').checked, '写入范围变化没有重置按名称确认');
  await click('.confirm-name');
  await click('.agent-dialog [type=submit]');
  assert(find('.confirm-action').innerText.includes('分析库') && find('.confirm-action').innerText.includes('已锁定'), '提交预览缺少密钥或连接');
  await click('.confirm-action .danger');
  await until(() => multiApplied === 1 && find('.agent-dialog footer .danger:enabled'), '保存后未回调或未重载');
  const applied = multiWrites[0];
  assert(multiWrites.length === 1 && applied.connection === 'other' && applied.options.scopePolicy.targetRevision === 'other-revision'
    && applied.options.client === 'locked' && applied.options.generation === 5 && applied.byName
    && applied.options.writeGrants.length === 1 && applied.options.writeGrants[0].actions.join() === 'delete'
    && applied.objects.length === 1 && applied.objects[0].fields.join() === 'id', '保存的密钥、连接版本、字段或动作与预览不符');
  await click('.agent-dialog footer .danger');
  await click('.confirm-action .danger');
  await until(() => multiApplied === 2 && !multiGrant, '撤销未刷新调用方');
}
async function check() {
  document.documentElement.dataset.theme = params.get('theme');
  const root=createRoot(find('#root'));
  root.render(<AgentDialog target={profile} environment="生产" preferences={preferences} goToKeys={goToKeys} close={async () => {}} />);
  await until(() => find('.agent-dialog [role=alert]')?.textContent.includes('策略读取暂时失败'), '未报告策略读取失败');
  assert(!catalogAttempts && !read && !writes, '策略失败时仍读取目录、字段或提交权限');
  assert(!find('.rules-row') && !find('.agent-dialog button[type=submit]:enabled'), '策略失败时展示了替代规则或允许提交');
  const cancel = find('.agent-dialog .dialog-footer button:enabled');
  assert(cancel?.textContent.trim() === '取消', '策略读取失败时不能取消');
  await click('.agent-dialog [role=alert] button');
  await until(() => find('[data-rule=deny][aria-pressed=true]'), '重试未采用当前密钥独立禁止策略');
  assert(!catalogAttempts && !read && !writes, '独立禁止仍按全局策略加载目录或修改授权');
  root.render(<AgentDialog key="retry-allowed" target={profile} environment="生产" preferences={preferences} goToKeys={goToKeys} close={async () => {}} />);
  await until(() => find('.agent-dialog [role=alert]')?.textContent.includes('策略读取暂时失败'), '重开未报告策略读取失败');
  await click('.agent-dialog [role=alert] button');
  await until(() => find('.dialog-fields [role=alert] button'), '缺少目录重试');
  assert(policyAttempts === 4 && catalogAttempts === 1 && !writes, '策略重试未准确恢复目录读取');
  fault = '';
  await click('.dialog-fields [role=alert] button');
  await until(() => find('.tree-object button'), '虚拟目录未渲染');
  assert(count('.tree-object') < 40 && read === 0, '首屏过度渲染或提前加载所有字段');
  const all = '[aria-label="勾选全部匹配对象"]',
    search = '[aria-label="搜索对象和已加载字段"]';
  const summary = () => find('.draft-count').textContent,
    batchSummary = () => find('.tree-summary span').textContent;
  const emptyDraft = '授权草稿 · 0 个对象 · 0 个字段';
  async function cancelComposition(selector, stillVisible) {
    const field = find(selector);
    field.focus();
    field.dispatchEvent(new CompositionEvent('compositionstart', {bubbles:true}));
    await input(selector, 'zhong');
    assert(stillVisible() && field.value === 'zhong', '组字中改变授权搜索结果 ' + selector);
    await input(selector, '');
    field.dispatchEvent(new CompositionEvent('compositionend', {bubbles:true}));
    await sleep();
    assert(stillVisible() && summary() === emptyDraft && !writes && document.activeElement === field,
      '取消组字影响授权草稿、焦点或触发了保存');
  }
  await cancelComposition(search, () => find('.tree-actions label').textContent.trim() === `匹配 ${total}` && !read);
  assert(count('.draft-count[role=status][aria-atomic=true]') === 1 && summary() === emptyDraft, '草稿统计缺少完整的播报上下文');
  assert(batchSummary() === '已选 0 个对象', '应从空草稿开始');
  await click(all);
  assert(summary() === emptyDraft && !find('.tree-object small') && !find(all).checked, '超限后改变了草稿');
  assert(read === 0 && batches === 0 && find('.access-status .error').textContent.includes('100'), '超限仍加载字段');
  const jump = async (selector, key) => {
    const first = find(selector);
    first.focus();
    const composing = new KeyboardEvent('keydown', { key, isComposing: true, bubbles: true, cancelable: true });
    assert(first.dispatchEvent(composing) && document.activeElement === first, '组字期间列表接管了导航键');
    first.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true }));
    const root = first.closest('[role=group]');
    root.dispatchEvent(new Event('scroll'));
    await sleep(100);
  };
  await jump('.tree-object button', 'End');
  await until(() => find('.tree-object button[aria-label="查看 ' + tables.at(-1).name + '"]'), 'End 未滚动到最后对象');
  assert(document.activeElement.ariaLabel === '查看 ' + tables.at(-1).name, 'End 未保留对象焦点');
  await jump('.tree-object button', 'Home');
  await until(() => find('[aria-label="查看 table_0000"]'), 'Home 未回到首行');
  await click('[aria-label="查看 table_0000"]');
  await until(() => find('.agent-columns input'), '字段未渲染');
  const narrow = matchMedia('(max-width:760px)').matches;
  const target = find(narrow ? '.field-heading strong' : '[aria-label="查看 table_0000"]');
  assert(document.activeElement === target && target.checkVisibility(), '切换对象后焦点不在可见的对象或字段标题上');
  for (const isComposing of [true, false]) {
    const enter = new KeyboardEvent('keydown', { key: 'Enter', isComposing, bubbles: true, cancelable: true });
    assert(find('[aria-label="搜索字段"]').dispatchEvent(enter) === isComposing, '字段搜索未区分输入法确认和普通回车');
  }
  assert(count('.access-field') < 40 && read === 1, '宽表未虚拟化');
  await cancelComposition('[aria-label="搜索字段"]', () => find('.access-field') && read === 1);
  await click('[data-fields=all]');
  assert(summary().includes('0 个字段') && find('.access-status .error'), '200 字段被静默截断');
  await input('[aria-label="搜索字段"]', 'column_199');
  await click('[data-fields=all]');
  assert(summary() === '授权草稿 · 1 个对象 · 1 个字段' && batchSummary() === '已选 1 个对象',
    '勾选单个字段未反映在对象树');
  if (narrow) await click('.access-tabs button');
  await until(() => find('[aria-label="查看 table_0000"] small'), '切回对象后未渲染草稿标记');
  const object = find('[aria-label="查看 table_0000"]');
  assert(document.getElementById(object.getAttribute('aria-describedby'))?.textContent === '草稿 · 结构 · 1 个字段' &&
    find('.tree-group small').textContent === `已保存 0 / ${total}`, '对象行或分组未区分草稿与已保存权限');
  assert(find('[aria-label="勾选 table_0000"]').indeterminate && find('.tree-group input').indeterminate,
    '选中一个字段未显示对象和分组半选');
  await input(search, 'table_0001');
  assert(batchSummary() === '已选 1 个对象 · 筛选外 1' && find('.tree-group small').textContent === '已保存 0 / 1',
    '筛选后未标出隐藏的草稿或分组统计错误');
  assert(!find(all).checked && !find(all).indeterminate, '匹配对象状态包括筛选外字段');
  await input(search, '');
  if (narrow) await click('.access-tabs button:last-child');
  await click('[data-fields=clear]');
  assert(summary() === emptyDraft, '清空字段后草稿数量未恢复');
  if (narrow) {
    await click('.access-tabs button');
    await until(() => find('[aria-label="查看 table_0000"]'), '返回对象列表后首行未恢复');
    await click('[aria-label="查看 table_0000"]');
    assert(document.activeElement === target && read === 1, '重新查看同一对象时丢失焦点或重复读取');
    await click('.access-tabs button');
  }
  await click('[data-rule=query]');
  await input(search, 'table_000');
  fault = 'stop';
  await click('.load-fields');
  await until(() => release, '大目录未分批读取');
  await click('.access-status button');
  release(); release = undefined; await sleep();
  assert(batches === 1 && find('.load-fields').textContent.includes(String(total-1)), '停止检索后仍派发或缓存迟到结果');
  await input(search, 'table_001');
  const group = '.tree-group input';
  await click(group);
  await until(() => release, '未进入批量读取');
  await click('.access-status button');
  release();
  await sleep();
  assert(summary().includes('0 个对象'), '取消后迟到响应改变草稿');
  fault = 'field';
  await click(group);
  assert(
    find('.access-status [role=alert]').innerText.includes('暂时不可读') && summary().includes('0 个对象') && !find(group).checked,
    '读取失败仍部分应用'
  );
  fault = '';
  await click(group);
  await until(() => summary().endsWith('10 个对象 · 10 个字段'), '分组勾选未跳过敏感字段');
  assert(find(group).indeterminate && find(all).indeterminate && batches === 4, '批量读取未复用 SQLite 或半选状态错误');
  await click(group);
  assert(summary() === emptyDraft && !find(group).indeterminate, '取消勾选未清除分组草稿');
  await input(search, '');
  await click('[aria-label="勾选 table_0001"]');
  await click('[aria-label="勾选 table_0002"]');
  await until(() => summary().endsWith('2 个对象 · 2 个字段'), '勾选对象未直接生成草稿');
  await click('[aria-label="查看 table_0001"]');
  assert(find('.scope-query').checked && !find('.agent-columns [aria-label="email"]').checked,
    '对象未采用读取规则或扩大了敏感字段权限');
  for (const name of ['phone', 'internal_code']) {
    const box = find(`.agent-columns [aria-label="${name}"]`);
    const description = document.getElementById(box?.getAttribute('aria-describedby'))?.textContent;
    assert(box && !box.checked && description === 'TEXT · 高风险', '高风险字段缺少可访问说明或被批量选中');
  }
  await click('.agent-columns [aria-label="email"]');
  if (narrow) await click('.access-tabs button');
  await click('[aria-label="查看 table_0002"]');
  await click('.agent-columns [aria-label="email"]');
  if (narrow) await click('.access-tabs button');
  await click('.agent-exclude summary');
  const exclude = '[aria-label="跨表排除字段名"]';
  await input(exclude, 'unknown_field');
  await click('.batch-tools button:last-of-type');
  assert(!writes && summary().includes('4 个字段') && find('.access-status .error')?.textContent.includes('没有匹配字段'), '空匹配误报排除成功');
  const newline = devicePixelRatio > 1.25 ? String.fromCharCode(13, 10) : String.fromCharCode(10);
  await input(exclude, 'phone,internal_code，unknown' + newline + 'email');
  assert(find(exclude).value.endsWith(String.fromCharCode(10) + 'email'), '跨表排除的字段名被合并');
  await click('.batch-tools button:last-of-type');
  assert(!writes && summary().includes('2 个字段') && find('.access-status').textContent.includes('已从草稿排除 2 个字段'), '跨表排除错误或提前授权');
  await click('.grant-limits summary');
  await click('.agent-limits .access-choices button');
  await click('.review-name');
  const check = find('.confirm-name');
  const area = find('.dialog-fields').getBoundingClientRect();
  const label = check.parentElement.getBoundingClientRect();
  assert(document.activeElement === check && !check.checked && find('.agent-dialog [type=submit]').disabled &&
    label.top >= area.top - 1 && label.bottom <= area.bottom + 1 && !writes, '定位确认框时说明不可见或自动确认权限');
  await click('.confirm-name');
  assert(!find('.review-name'), '确认后仍提示按名称授权');
  await click('.agent-dialog [type=submit]');
  const modal = find('.confirm-action');
  assert(
    modal.innerText.includes('生产环境') &&
      modal.innerText.includes('每页最多 10 行') &&
      modal.innerText.includes('table_0002') &&
      !modal.innerText.includes('phone') && !modal.innerText.includes('email'),
    '预览缺少限制和范围'
  );
  assert(
    document.activeElement.textContent === '取消' &&
      modal.scrollWidth <= modal.clientWidth &&
      modal.querySelector('footer').getBoundingClientRect().bottom <= innerHeight,
    '确认操作超出窗口'
  );
  await click('.confirm-action button');
  assert(!writes && summary().includes('2 个字段'), '取消预览写入或清空草稿');
  assert(find('.dialog-fields').scrollWidth <= find('.dialog-fields').clientWidth, '批量工具横向溢出');
  await click('.agent-dialog [type=submit]');
  await click('.confirm-action .danger');
  const reload = '.connection-feedback [role=alert] button';
  assert(writes === 1 && find(reload) && summary().includes('2 个字段'), '提交失败未保留草稿');
  await click(reload); await click('.confirm-action button');
  assert(find(reload) && summary().includes('2 个字段'), '取消重新读取丢失重试入口或草稿');
  await click(reload); await click('.confirm-action .danger');
  await until(() => find('.tree-object button'), '重新读取后无目录');
  assert(writes === 1 && summary().includes('0 个字段') && !find(all).indeterminate && find('[data-rule=follow]').ariaPressed === 'true',
    '同版本重新读取后仍有旧草稿或重复写入');
  await click('[aria-label="勾选 table_0001"]');
  const restore = '.agent-dialog footer button:not([type=submit])';
  assert(find(restore)?.textContent === '还原草稿', '只选择对象时无法还原草稿');
  await click(restore);
  assert(!find(all).indeterminate && !find('[aria-label="勾选 table_0001"]').checked && !find('.batch-tools') &&
    batchSummary() === '已选 0 个对象' && summary() === emptyDraft, '还原草稿仍保留批量目标');
  await click('[aria-label="勾选 table_0001"]');
  await input('[aria-label="跨表排除字段名"]', 'email');
  await click(restore);
  await click('[aria-label="勾选 table_0002"]');
  assert(find('[aria-label="跨表排除字段名"]').value === '' && find('.batch-tools button:last-of-type').disabled,
    '还原后在其他表上沿用了旧的跨表排除条件');
  assert(writes === 1 && summary().endsWith('1 个字段'), '还原后再次勾选未产生独立草稿');
  const timings=await measurePermissions(root);
  await checkSqliteResume(root);
  for (const mode of ['field', 'stop']) await checkFieldRecovery(root, mode);
  await checkPostgres(root);
  await checkMultiple(root);
  return `PASS MCP ${total} 表，200 字段宽表，连接切换、读写与撤销、三态草稿、筛选、加载、键盘焦点、组字事件、取消、失败重读、模板和敏感排除，像素比 ${devicePixelRatio}，${timings}`;
}
check()
  .catch((error) => 'FAIL ' + error.message)
  .then((text) => {
    find('#result').textContent = text;
    if (params.has('realtime')) void fetch('/result', { method: 'POST', body: text });
  });
