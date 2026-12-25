import { mockIPC, mockWindows } from '@tauri-apps/api/mocks';

window.isTauri = true;
mockWindows('main');
const params = new URLSearchParams(location.search);
const theme = params.get('theme');
const topic = 'dbspoke_ui_orders_5e9dddc23fda444c8b875efb3f4c3d2f';
const queue = 'broker-a/0';
const receiptId = 'C0A8000100002A9F0000000000000031';
const sampleId = 'C61200015204000000004fe3b8a00001';
const page = results => ({ results, total:results.length, offset:0, limit:50 });
const run = Ok => ({result:{Ok},history:'disabled',elapsedMs:35,cancelled:false});
const profile = { id:'mq', name:'订单消息 · 上海', readOnly:false, searchRevision:'rev',
  meilisearch:{ engine:'rocketmq', endpoint:'rocketmq://localhost:9876', namespace:'dbspoke_inspect' } };
let reads = 0, writes = 0, finish;
mockIPC(async (cmd,args) => {
  switch (cmd) {
    case 'list_agent_groups': return [];
    case 'list_profiles': return [profile];
    case 'list_adapters': return [{id:'rocketmq', label:'RocketMQ'}];
    case 'load_preferences': return {revision:0, preferences:{...(await import('../src/preferences')).defaults, theme, labels:{mq:{environment:'生产',favorite:false}}}};
    case 'configure_tray': return;
    case 'save_preferences': return args.revision + 1;
    case 'search_indexes': return page([topic,'orders_confirmed','orders_shipped'].map(uid => ({uid})));
    case 'search_documents': return run(page([0,1,2,3].map(id => JSON.stringify({topic,queue:`broker-a/${id}`}))));
    case 'search_fields': return Object.entries({topic:'文本',queue:'Broker / 队列号',messageId:'文本',offset:'队列偏移（64 位整数文本）',
      timestampMs:'时间戳（毫秒）',key:'文本',tag:'文本',payload:'载荷（UTF-8 或十六进制）'}).map(([name,declaredType]) => ({name,declaredType}));
    case 'search_write':
      writes++;
      return {status:'applied',receipt:{queue,offset:'0',messageId:receiptId}};
    case 'search_records':
      reads++;
      args.registered.onmessage();
      return new Promise(resolve => { finish = resolve; });
    default: throw new Error('意外调用 ' + cmd);
  }
}, {shouldMockEvents:true});
const find = selector => document.querySelector(selector);
const button = label => [...document.querySelectorAll('button')].find(item => item.textContent.trim() === label && !item.disabled && item.getClientRects().length);
const tick = () => new Promise(resolve => setTimeout(resolve, 20));
function check(ok, reason) { if (!ok) throw new Error(reason); }
async function wait(fn,reason) {
  for (let i=0; i<90; i++) { const value=fn(); if (value) return value; await tick(); }
  throw new Error(reason);
}
async function click(label) { (await wait(() => button(label), '找不到' + label)).click(); await tick(); }
function visible(element, label) {
  check(element, '缺少' + label);
  const rect = element.getBoundingClientRect();
  check(rect.left >= 0 && rect.right <= innerWidth && rect.top >= 0 && rect.bottom <= innerHeight - 26 && rect.width > 20, label + ' 越界 ' + JSON.stringify(rect));
}
async function test() {
  await import('../src/main');
  check(innerWidth === +params.get('w') && innerHeight === +params.get('h'),`实际内容区 ${innerWidth}×${innerHeight}`);
  await wait(() => find('.brand img') && [...document.images].every(image => image.complete && image.naturalWidth > 0), '品牌资源加载失败');
  (await wait(() => find('.connection-row button'), '缺少连接')).click(); await tick();
  const select = await wait(() => find('.native-header select:enabled'), '未加载主题');
  select.value = topic; select.dispatchEvent(new Event('change',{bubbles:true})); await tick();
  await wait(() => find('.directory-child'), '侧栏缺少队列');
  const search = find('[aria-label="搜索本页主题"]');
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set.call(search,'dbspoke_ui');
  search.dispatchEvent(new Event('input',{bubbles:true})); await tick();
  await click('刷新');
  await wait(() => find('.directory-child'), '刷新后缺少队列');
  check(find('[aria-label="搜索本页主题"]').value === 'dbspoke_ui' && document.querySelectorAll('.directory-items > div').length === 1, '刷新后丢失筛选');
  check(find('.directory-count').textContent === '1 / 3', '目录筛选后没有显示匹配数量');
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set.call(find('[aria-label="搜索本页主题"]'),'no-such-topic');
  find('[aria-label="搜索本页主题"]').dispatchEvent(new Event('input',{bubbles:true})); await tick();
  check(find('.directory-empty')?.textContent.includes('没有匹配的主题') && find('.directory-empty button'), '空目录缺少清晰反馈和恢复操作');
  await click('清除筛选');
  check(find('.directory-count').textContent === '3', '清除筛选后目录数量未恢复');
  const filter = find('[aria-label="搜索本页主题"]');
  check(document.activeElement === filter, '清空无匹配筛选后焦点丢失');
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set.call(filter,'orders_confirmed');
  filter.dispatchEvent(new Event('input',{bubbles:true})); await tick();
  find('[aria-label="清除主题筛选"]').click(); await tick();
  check(document.activeElement === filter && !filter.value && find('.directory-child'), '图标清除筛选后焦点或队列丢失');
  filter.dispatchEvent(new KeyboardEvent('keydown', { key:'ArrowDown', bubbles:true, isComposing:true }));
  check(document.activeElement === filter, '输入法组字期间离开搜索框');
  filter.dispatchEvent(new KeyboardEvent('keydown', { key:'ArrowDown', bubbles:true }));
  check(document.activeElement === find('.directory-items button'), '方向键未进入首个目录项');
  document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key:'ArrowUp', bubbles:true }));
  check(document.activeElement === filter, '首个目录项未返回搜索框');
  const connection = find('.connection-row.active');
  const parent = find('.directory-items button:first-child[aria-pressed=true]');
  const queues = [...document.querySelectorAll('.directory-child')];
  check(connection && parent && queues.length === 4, '连接、主题或队列丢失');
  for (const current of [queues[3], queues[0]]) {
    current.click(); await tick();
    check(queues.filter(item => item.matches('[aria-pressed=true]')).length === 1 && current.matches('[aria-pressed=true]'), '队列选中状态错误');
    const background = getComputedStyle(current).backgroundColor;
    check(background === getComputedStyle(connection).backgroundColor && background !== getComputedStyle(parent).backgroundColor &&
      queues.every(item => item === current || getComputedStyle(item).backgroundColor !== background), '当前队列缺少独立选中底色');
    for (const row of [connection, parent, current]) {
      const style = getComputedStyle(row);
      check(style.boxShadow === 'none' && style.borderLeftWidth === style.borderRightWidth, '选中行出现单侧指示条');
    }
  }
  check(document.documentElement.dataset.theme === theme, '主题错误');
  check(find('.native-heading strong')?.textContent === topic, '长主题缺失');
  visible(find('.native-heading strong'),'主题名称');
  visible(find('.native-heading button'),'复制主题');
  check(find('.native-heading svg').getBoundingClientRect().width >= 14,'复制图标过小');
  visible(button('发布消息'),'发布按钮');
  await click('发布消息');
  check(find('dialog[open]').textContent.includes('【生产】' + profile.name),'发布窗口缺少原目标环境');
  await click('确认发布');
  await wait(() => button('填入取样条件'), '缺少可信回执');
  check(find('.publish-receipt')?.textContent.includes('回执消息 ID · ' + receiptId), '未标注服务端回执 ID 或修改了原值');
  visible(button('填入取样条件'),'回执'); await click('填入取样条件');
  check(!reads && writes === 1, '回填重放了请求');
  await click('字段结构');
  const initialFields = await wait(() => find('.field-structure'), '未取样时无法查看字段');
  check(initialFields.textContent.includes('未验证') && !initialFields.textContent.includes('已读取') && !reads, '查看结构提前读取或推断了权限');
  await click('读取消息');
  await wait(() => finish,'取样未启动');
  visible(button('停止等待'),'停止等待');
  visible(find('.read-timer'),'取样计时');
  check(!find('.sample-bar button[type=submit]'), '等待时仍显示读取按钮');
  visible(find('.sample-risk'),'取样风险提示');
  check(find('.sample-risk').textContent.includes('取样影响') && find('.sample-risk').textContent.includes('处理中消息'), 'RocketMQ 取样影响说明不完整');
  check(document.documentElement.scrollWidth === innerWidth && find('.message-workbench').scrollWidth <= find('.message-workbench').clientWidth,'消息页水平溢出');
  if (params.get('stage') !== 'pending') {
    const hits = Array.from({length:8}, (_, i) => JSON.stringify({topic,queue,offset:String(i),timestampMs:1797310000000+i*1000,
      key:'A-204' + i,tag:i ? 'order' : 'a'.repeat(33) + '📦order',messageId:i ? 'ID-000' + i : sampleId,payload:{encoding:'utf8',value:JSON.stringify({orderId:`A-204${i}`,status:'confirmed'})}}));
    finish(run({hits,estimatedTotalHits:hits.length,offset:0,limit:50}));
    const trigger = await wait(() => find('.message-list button'), '没有渲染消息');
    check(find('.sample-summary')?.textContent.includes(queue) && !find('.sample-summary small') && !find('.sample-summary').textContent.includes(topic), '取样结果缺少实际位置、误报修改或重复长主题');
    if (params.get('stage') === 'fields') {
      await click('字段结构');
      const structure = await wait(() => find('.field-structure'), '没有展示字段表');
      check(structure.tBodies[0].rows.length === 8 && structure.textContent.includes('64 位整数文本'), '字段说明不完整');
      check(structure.textContent.includes('取样消息 ID 可能与回执不同') && structure.textContent.includes('主题、队列和偏移'), '缺少两种消息 ID 的核对说明');
      check([...structure.querySelectorAll('td,th')].every(cell => cell.scrollWidth <= cell.clientWidth), '字段或说明被裁切');
      check(!find('.message-list') && find('.message-workbench').scrollWidth <= find('.message-workbench').clientWidth, '字段与消息混排或溢出');
      const filter = find('[aria-label="搜索字段或类型"]');
      const setFilter = async value => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set.call(filter,value);
        filter.dispatchEvent(new Event('input',{bubbles:true})); await tick();
      };
      check(structure.rows[0].cells.length === 4 && structure.rows[2].cells[2].textContent.includes(queue) &&
        structure.rows[2].cells[3].textContent === '已读取', '字段示例或权限未反映实际取样');
      check(structure.rows[7].cells[2].textContent.endsWith('📦…'), '字段示例截断了字符');
      filter.focus();filter.dispatchEvent(new CompositionEvent('compositionstart',{bubbles:true}));
      await setFilter('pian');check(structure.tBodies[0].rows.length===8,'按未确认拼音筛选');
      await setFilter('偏移');filter.dispatchEvent(new CompositionEvent('compositionend',{bubbles:true}));await tick();
      check(structure.tBodies[0].rows.length===1 && structure.rows[1].cells[0].textContent==='offset','类型筛选不正确');
      await setFilter('messageID');check(structure.rows[1].cells[2].textContent.includes(sampleId),'字段搜索或取样 ID 不正确');
      await setFilter('not_found');check(!find('.field-structure') && find('.field-browser').textContent.includes('没有匹配'), '无结果反馈缺失');
      find('[aria-label="清除字段筛选"]').click();await tick();
      check(document.activeElement===filter && find('.field-structure tbody').rows.length===8,'清除后焦点或字段丢失');
      await click('取样消息 · 8');
      check(find('.message-list tbody')?.rows.length === 8 && find('.sample-summary')?.textContent.includes(queue), '切换视图后原取样结果丢失');
      await click('字段结构');
      const fields = await wait(() => find('.field-structure'), '切回字段结构失败');
      fields.scrollIntoView({block:'nearest'});
      visible(fields, '字段表');
      check(reads === 1 && writes === 1, '切换字段视图重放请求');
      return `PASS RocketMQ ${theme} ${innerWidth}×${innerHeight} fields`;
    }
    const table = find('.message-list');
    check(table.scrollWidth <= table.clientWidth && trigger.clientWidth > 90,'消息摘要超出列表或宽度不足');
    for (const col of [2,3]) check(table.querySelector(`td:nth-child(${col})`).clientWidth >= 65, '缺少偏移或 Key');
    trigger.click();
    await wait(() => find('.message-detail:focus'),'未聚焦消息详情');
    const tabs = [...document.querySelectorAll('.message-tabs [role=tab]')];
    check(tabs.map(t=>t.textContent).join(',')==='概览,原文,元数据,状态,错误','详情标签缺失');
    const key = async (key,index) => {
      document.activeElement.dispatchEvent(new KeyboardEvent('keydown',{key,bubbles:true,cancelable:true}));await tick();
      const panel=find('.message-detail [role=tabpanel]');
      check(document.activeElement===tabs[index] && tabs[index].ariaSelected==='true' && tabs[index].tabIndex===0 &&
        panel.getAttribute('aria-labelledby')===tabs[index].id && tabs[index].getAttribute('aria-controls')===panel.id,'标签键盘焦点错误 '+key);
      return panel.textContent;
    };
    tabs[0].focus();
    check(await key('ArrowRight',1)===hits[0],'原文发生变化');
    const meta=await key('ArrowRight',2);
    check(meta.includes(sampleId) && !meta.includes('payload'), '元数据范围错误');
    check((await key('End',4)).includes('无错误'),'正常记录显示错误');
    const state=await key('ArrowLeft',3);
    check(state.includes(queue) && state.includes('35 ms') && state.includes('已完成'),'取样状态错误');
    await key('Home',0);
    find('[aria-label="下一条消息"]').click(); await tick();
    check(find('.message-list tr:nth-child(2) button[aria-pressed=true]') && find('.message-detail').textContent.includes('ID-0001'), '下一条消息定位错误');
    find('[aria-label="上一条消息"]').click(); await tick();
    check(trigger.getAttribute('aria-pressed')==='true' && find('[aria-label="上一条消息"]').disabled, '首条消息定位或边界错误');
    document.activeElement.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape', bubbles:true}));
    await wait(() => !find('.message-detail') && document.activeElement === trigger, '关闭后未恢复所选消息焦点');
    trigger.click(); await tick();
    const id = [...document.querySelectorAll('.message-detail dt')].find(node => node.textContent === '取样消息 ID')?.nextElementSibling;
    check(id?.textContent === sampleId && find('.receipt-id')?.textContent === receiptId, '取样和回执的 ID 混淆');
    check(id.scrollWidth <= id.clientWidth && find('.message-detail').scrollWidth <= find('.message-detail').clientWidth, '长消息 ID 横向溢出');
    check(find('.message-detail pre')?.textContent.includes('A-2040'), '详情不对应所选消息');
    visible(find('.message-detail pre'),'消息载荷');
    check(find('.message-detail pre').getBoundingClientRect().bottom <= find('.message-detail').getBoundingClientRect().bottom,'详情内滚动区裁切了载荷');
  }
  check(reads === 1 && writes === 1, '页面重放请求');
  return `PASS RocketMQ ${theme} ${innerWidth}×${innerHeight} ${params.get('stage')}`;
}
test().catch(error => 'FAIL ' + error.message).then(result => { find('#result').textContent = result; parent.postMessage(result,'*'); });
