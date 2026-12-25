import { mockIPC, mockWindows } from '@tauri-apps/api/mocks';

window.isTauri = true;
mockWindows('main');

const params = new URLSearchParams(location.search);
const width = Number(params.get('w'));
const height = Number(params.get('h'));
const theme = params.get('theme');
const stage = params.get('stage');
const result = document.getElementById('result');
const page = results => ({ results, total: results.length, offset: 0, limit: 50 });
const run = Ok => ({ result: { Ok }, history: 'disabled', elapsedMs: 24, cancelled: false });

const vector = stage === 'vector';
const search = vector || stage === 'search-error';
const queries = [];
let documents = 0;
const profile = search ? {
  id: 'search-docs', name: '文档检索 · 华东', readOnly: true, searchRevision: 'rev',
  meilisearch: { engine: vector ? 'qdrant' : 'elasticsearch', endpoint: 'https://search.example' },
} : { id: 'redis', name: '缓存巡检', readOnly: true, redisRevision: 'rev', redis: { host: 'localhost', port: 6379, database: 2 } };

mockIPC(async (command, args) => {
  if (command === 'configure_tray') return;
  if (command === 'list_agent_groups') return [];
  if (command === 'list_profiles') return [profile];
  if (command === 'list_adapters') return vector ? [{id:'qdrant',label:'Qdrant'}] : search ? [{ id:'elasticsearch', label:'Elasticsearch' }] : [{ id:'redis', label:'Redis' }];
  if (command === 'load_preferences') return {revision:0, preferences:{...(await import('../src/preferences')).defaults, theme}};
  if (command === 'save_preferences') return args.revision + 1;
  if (command === 'search_indexes') {
    return page([
      { uid: 'orders_archive_2026_with_a_long_index_name', primaryKey: 'id' },
      { uid: 'support_tickets', primaryKey: 'ticket_id' },
    ]);
  }
  if (vector && command === 'search_records') {
    queries.push(args);
    return run({hits: [JSON.stringify({ id: 7, score: 0.97, payload: { label: '订单' } })], estimatedTotalHits: 1, offset: 0, limit: 50});
  }
  if (vector && command === 'search_fields') return [{ name: 'id', declaredType: 'ID' }, { name: 'vector', declaredType: 'float32[]' }];
  if (command === 'search_documents') {
    if (vector) { documents++; return run(page([JSON.stringify({id: 1})])); }
    return { result: { Err: '查询服务暂不可用。' }, history: 'disabled', elapsedMs: 18, cancelled: false };
  }
  if (command === 'search_fields') throw new Error('字段元数据暂不可用。');
  if (command === 'redis_keys') {
    if (stage === 'redis-error') throw new Error('扫描服务暂不可用。');
    if (stage === 'redis-read' || stage === 'redis-list') return run({keys:[{encoding:'utf8',value:'orders:2026:archive'}], nextCursor:null});
    return run({ keys: [], nextCursor: '17' });
  }
  if (command === 'redis_read') {
    if (args.options.cursor === '100') {
      if (stage === 'redis-read') throw new Error('连接中断，无法读取下一批值。');
      const rows = [101,102,103].map(position => [{ encoding:'utf8', value:`order-no-${position}` }]);
      return run({ kind:'list', ttlMs:null, rows, nextCursor:null, stringEditable:false });
    }
    return run({ kind: 'list', ttlMs: null, rows: [[{ encoding:'utf8', value:'模拟数据' }]], nextCursor:'100', stringEditable: false });
  }
  throw new Error('意外调用 ' + command + ' ' + String(args?.id ?? ''));
}, {shouldMockEvents:true});

const find = selector => document.querySelector(selector);
const all = selector => [...document.querySelectorAll(selector)];
const tick = () => new Promise(resolve => setTimeout(resolve, 20));
function check(ok, message) { if (!ok) throw new Error(message); }
async function wait(read, message) {
  for (let attempt = 0; attempt < 100; attempt++) {
    const value = read();
    if (value) return value;
    await tick();
  }
  throw new Error(message);
}
function inside(element, container, label) {
  const rect = element.getBoundingClientRect();
  const bounds = container.getBoundingClientRect();
  check(rect.width > 20 && rect.height > 20, label + ' 未形成可操作区域');
  check(rect.left >= bounds.left - 1 && rect.right <= bounds.right + 1, label + ' 横向越界');
  check(rect.top >= bounds.top - 1 && rect.bottom <= bounds.bottom + 1, label + ' 纵向越界');
}
function noHorizontalOverflow(element, label) {
  check(document.documentElement.scrollWidth === innerWidth, label + ' 造成窗口级水平溢出');
  check(element.scrollWidth <= element.clientWidth, label + ' 产生内部水平溢出');
}
function checkRecovery(error, shell, label) {
  const notice = error.closest('.workbench-feedback');
  const button = notice.querySelector('button');
  check(button?.textContent.trim() === label, label + ' 未关联对应错误');
  check(!error.textContent.includes('Error:'), '错误包含技术前缀');
  inside(notice, shell, label + '反馈');
  inside(button, shell, label);
  check(button.getBoundingClientRect().left - error.getBoundingClientRect().right <= 16, label + ' 距离错误过远');
}

async function vectorLayout() {
  const select = await wait(() => find('.native-header select:enabled'), '集合目录未加载');
  const choose = index => {
    select.value = select.options[index].value;
    select.dispatchEvent(new Event('change', { bubbles: true }));
  };
  choose(1);
  await wait(() => find('.search-document'), '集合浏览未就绪');
  const shell = find('.search-workbench');
  const form = find('.record-query');
  check(form.textContent.includes('向量查询') && form.textContent.includes('过滤条件'), '向量工作台缺少查询或筛选');
  const set = (node, text) => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(node, text);
    node.dispatchEvent(new Event('input', { bubbles: true }));
  };
  const text = '{"vector":[0.1,0.2]}', filter = '{"must":[]}';
  const inputs = form.querySelectorAll('input');
  set(inputs[0], text); set(inputs[1], filter); await tick();
  find('.fields-toggle').click();
  const search = await wait(() => find('.field-search input'), '字段检索未展开');
  set(search, 'float32'); await tick();
  check(find('.field-structure tbody')?.rows.length === 1 && !queries.length && documents === 1, '检索字段触发了查询或丢失类型');
  noHorizontalOverflow(shell, '向量集合字段');
  form.querySelector('[type=submit]').click();
  await wait(() => find('.search-document')?.textContent.includes('0.97'), '向量命中未显示');
  check(queries[0].index === select.value && queries[0].query.text === text && queries[0].query.filter === filter, '向量请求范围错误');
  check(!find('.search-records .danger') && !find('.search-records [aria-label^="编辑"]'), '只读向量集合显示了编辑入口');
  choose(2);
  await wait(() => documents === 2 && find('.search-document'), '集合切换后未刷新');
  check(!find('.field-search input') && !inputs[0].value && !inputs[1].value && queries.length === 1 && !shell.textContent.includes('0.97'), '集合切换残留筛选、结果或重放查询');
  noHorizontalOverflow(shell, '向量集合');
  return 'PASS 分类布局 ' + theme + ' ' + width + '×' + height + ' ' + stage;
}

async function searchLayout() {
  const select = await wait(() => find('.search-workbench select:enabled'), '目录未加载');
  select.value = select.options[1].value;
  select.dispatchEvent(new Event('change', { bubbles: true }));
  const recordError = await wait(() => all('.workbench-feedback [role="alert"]').find(node => node.textContent.includes('查询服务暂不可用')), '记录读取失败未显示');
  check(find('.search-workbench').textContent.includes('重新读取文档'), '记录读取失败缺少重试按钮');
  check(all('.fields-disclosure').length === 1, '字段结构与按键查找存在重复活动节点');
  find('.fields-toggle').click();
  const fieldError = await wait(() => all('.workbench-feedback [role="alert"]').find(node => node.textContent.includes('字段元数据暂不可用')), '字段读取失败未显示');
  check(find('.fields-toggle').getAttribute('aria-expanded') === 'true', '字段结构未保持展开状态');
  check(find('.search-workbench').textContent.includes('重试读取字段'), '字段读取失败缺少重试按钮');
  recordError.closest('.workbench-feedback').scrollIntoView({ block: 'nearest' });
  await tick();
  const shell = find('.search-workbench');
  noHorizontalOverflow(shell, '文档检索');
  checkRecovery(fieldError, shell, '重试读取字段');
  checkRecovery(recordError, shell, '重新读取文档');
  check(find('.fields-toggle svg').getBoundingClientRect().left - find('.fields-toggle').getBoundingClientRect().left < 8, '字段展开按钮没有靠左');
  check(find('.native-heading strong').textContent.includes('orders_archive_2026'), '长索引名未完整保留');
  const heading = find('.native-heading strong').getBoundingClientRect();
  const copy = find('.native-heading button').getBoundingClientRect();
  check(copy.top < heading.bottom && copy.bottom > heading.top && copy.left >= heading.right, '复制按钮未紧邻索引名');
  return `PASS 分类布局 ${theme} ${width}×${height} ${stage}`;
}

async function redisLayout() {
  const shell = await wait(() => find('.search-workbench'), 'Redis 页面未渲染');
  check(shell.querySelector('.redis-scan').textContent.includes('只读连接'), 'Redis 只读目标不明确');
  if (stage === 'redis-empty') {
    const empty = await wait(() => find('.redis-empty'), 'Redis 空批次未显示');
    check(empty.textContent.includes('游标尚未结束') && empty.textContent.includes('空批次不代表数据库为空'), 'Redis 空批次说明不准确');
    inside(empty, shell, 'Redis 空批次');
    inside([...shell.querySelectorAll('button')].find(node => node.textContent.trim() === '继续扫描'), shell, '继续扫描按钮');
  } else if (stage === 'redis-read' || stage === 'redis-list') {
    (await wait(() => find('.directory-items button'), '没有键目录')).click();
    (await wait(() => all('.redis-value button').find(node => node.textContent === '读取下一批值'), '没有下一批值入口')).click();
    if (stage === 'redis-list') {
      await wait(() => find('.redis-value .workbench-feedback')?.textContent.includes('第 101–103 项'), '未显示列表末批范围');
      const rows = find('.redis-rows');
      rows.scrollIntoView({block:'nearest'});
      inside(rows, shell, '列表末批');
      check(all('.redis-position').map(node => node.textContent).join() === '101,102,103', '末批编号错误');
      for (const row of rows.children) {
        const marker = row.querySelector('.redis-position').getBoundingClientRect();
        const cell = row.querySelector('.redis-cell').getBoundingClientRect();
        check(marker.left >= rows.getBoundingClientRect().left && marker.right < cell.left && marker.top < cell.bottom, '列表编号被裁切或与值重叠');
      }
    } else {
      const error = await wait(() => find('.redis-value [role=alert]'), '没有显示读键失败');
      error.closest('.workbench-feedback').scrollIntoView({block:'nearest'});
      checkRecovery(error, shell, '重试读取本批');
    }
    check(shell.textContent.includes('从头读取') && !shell.textContent.includes('删除键'), '只读状态下未区分恢复操作');
  } else {
    const error = await wait(() => all('.search-workbench [role="alert"]').find(node => node.textContent.includes('扫描服务暂不可用')), 'Redis 扫描错误未显示');
    check(error.textContent.includes('扫描服务暂不可用'), 'Redis 扫描错误内容缺失');
    checkRecovery(error, shell, '重试扫描');
    check(shell.textContent.includes('保留当前匹配模式和游标'), '扫描重试缺少范围说明');
  }
  noHorizontalOverflow(shell, 'Redis 工作台');
  return `PASS 分类布局 ${theme} ${width}×${height} ${stage}`;
}

async function test() {
  check(innerWidth === width && innerHeight === height, `实际内容区 ${innerWidth}×${innerHeight}`);
  await import('../src/main');
  (await wait(() => find('.connection-row button'), '尚未加载连接')).click();
  await wait(() => find('.tab.selected') && document.documentElement.dataset.theme === theme, '工作台主题或标签页未就绪');
  const message = vector ? await vectorLayout() : search ? await searchLayout() : await redisLayout();
  result.textContent = message;
  parent.postMessage(message, '*');
}

test().catch(error => {
  const message = 'FAIL ' + error.message;
  result.textContent = message;
  parent.postMessage(message, '*');
});
