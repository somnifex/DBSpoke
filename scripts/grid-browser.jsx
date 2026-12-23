import { mockIPC } from '@tauri-apps/api/mocks';
import { api } from '../src/api';
import { useState } from 'react';
import { objectPreviewSql } from '../src/objectPreview';
import { Results } from '../src/Results';
import { TableView } from '../src/TableView';
import '../src/style.css';
import '../src/data-ui.css';
import '../src/preferences-ui.css';

function QueryResults({tab}) {
  const [exportStatus, setExportStatus] = useState();
  return <Results tab={{...tab, exportStatus}} setExportStatus={setExportStatus} size={40} />;
}

const text = (value) => ({ type: 'text', value });
const integer = (value) => ({ type: 'integer', value: String(value) });
const table = {
  columns: ['id', 'name', 'note'].map((name, index) => ({
    name, declaredType: index ? 'TEXT' : 'INTEGER', primaryKey: index === 0, writable: index > 0,
  })),
  rows: [[integer(1), { type: 'null' }, text('')], [integer(2), text('乙'), text('原文')]],
  editable: true, writeMode: 'atomic', hasMore: false, supportsTimeRange: false,
};

export async function checkGrids({ root, tick, until, assert }) {
  const find = (selector) => document.querySelector(selector);
  const field = (label) => find('input[aria-label="' + label + '"]');
  const key = async (key, options = {}) => {
    document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...options }));
    await tick();
  };
  const click = async (label) => {
    const button = await until(() => [...document.querySelectorAll('button:enabled')].find((button) =>
      (button.textContent.trim() === label || button.ariaLabel === label) && button.getClientRects().length), '缺少网格按钮 ' + label);
    button.click();
    await tick();
  };
  const paste = async (input, tsv) => {
    const clipboardData = new DataTransfer();
    clipboardData.setData('text/plain', tsv);
    const event = new ClipboardEvent('paste', { clipboardData, bubbles: true, cancelable: true });
    input.dispatchEvent(event);
    assert(event.defaultPrevented, '多字段粘贴未被网格接管');
    await tick();
  };
  const writes = [];
  const replies = [];
  let finishExport;
  let exported;
  let permissionPage;
  mockIPC(async (cmd, args) => {
    if (cmd === 'browse_table' && args.table === 'permissions') return permissionPage;
    if (cmd === 'browse_table' && args.table === 'bytes') {
      const oracle = args.id === 'oracle';
      return {
        ...table, writeMode: oracle ? 'atomic' : 'perRow',
        columns: [table.columns[0], table.columns[1], { ...table.columns[2], declaredType: oracle ? 'RAW' : 'VARBINARY(64)' }],
        rows: [[integer(1), text('原值'), { type: 'null' }]],
      };
    }
    if (cmd === 'browse_table') return args.table === 'per_row' ? { ...table, writeMode: 'perRow' } : { ...table, tableRevision: 'books-v1' };
    if (cmd === 'apply_changes') {
      writes.push(args.input);
      if (args.input.id === 'oracle') throw { changeIndex: 1, message: '重复主键' };
      if (args.input.id === 'busy' && !replies.length) throw '此表正在另一个网格中提交，本次未写入。请等提交结束后核对变更。';
      if (replies.length) return { mode: 'perRow', rows: replies.shift() };
      throw new Error('并发更新');
    }
    if (cmd === 'export_csv') {
      exported = args;
      return new Promise((resolve) => { finishExport = resolve; });
    }
    throw new Error('意外网格命令 ' + cmd);
  });

  const columns = ['n','n','金额','小数','数据','说明','空'];
  const expected = ['', '9223372036854775807', '100.0000000000000001', '-0.0', '00ff', '汉字,"引号"\r\n下一行', ''];
  const cells = ['null','integer','decimal','real','blob','text','text'].map((type, i) =>
    Object.freeze(type === 'null' ? {type} : {type, value:expected[i]}));
  const pendingExport = api.exportCsv({columns, rows:[Object.freeze(cells)]});
  await until(() => finishExport, '未收到 CSV 请求');
  assert(JSON.stringify(exported) === JSON.stringify({columns, rows:[expected]}), '导出原值、空值或列顺序变化');
  finishExport(false);
  assert(await pendingExport === false, '取消导出后误报成功');
  finishExport = exported = undefined;

  const wideColumns = Array.from({length:18}, (_,i) => ({ ...table.columns[i ? 1 : 0], name:'c'+i }));
  permissionPage = { ...table, columns:wideColumns, rows:Array.from({length:90}, (_,i) => wideColumns.map((_,j) => j ? text(String(i)) : integer(i))) };
  root.render(<div style={{width:740,height:480,display:'flex',flexDirection:'column'}}>
    <TableView profile={{id:'wide',name:'测试库',sqlRevision:'wide'}} table="permissions" schema={null} />
  </div>);
  const scroller = await until(() => find('.table-view .grid-scroll'), '宽表未加载');
  scroller.scrollTo(540,720);
  await tick();
  for (const n of [1,2]) {
    await click('新增行');
    const input = document.activeElement;
    const bounds = scroller.getBoundingClientRect(), cell = input.getBoundingClientRect();
    assert(input.ariaLabel?.endsWith('新增行 '+n) && cell.left >= bounds.left && cell.right <= bounds.right && cell.bottom <= bounds.bottom, '新增行未聚焦可见字段');
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set.call(input, '测试');
    input.dispatchEvent(new Event('input',{bubbles:true})); await tick();
    assert(scroller.scrollLeft === 540 && scroller.scrollTop === 720 && document.activeElement === input, '新增行或输入时滚动位置变化');
  }
  await click('撤销全部');
  assert(!find('tr.changed') && scroller.scrollTop === 720, '撤销新增行后跳转或残留草稿');
  let closed = 0;
  root.render(<TableView profile={{ id: 'db', name: '测试库', sqlRevision: 'one' }} table="books" schema={null} close={() => closed++} />);
  const first = await until(() => field('name，第 1 行'), '表格加载失败');
  assert(first.placeholder === 'NULL' && field('note，第 1 行').placeholder === '空文本', 'NULL 和空文本未区分');
  first.focus();
  await key('Enter');
  assert(document.activeElement === field('name，第 2 行'), 'Enter 未移动到下一行');
  await key('Enter', { shiftKey: true });
  assert(document.activeElement === first, 'Shift+Enter 未回到上一行');
  await key('F2');
  await click('暂存修改');
  await until(() => document.activeElement === first && !find('dialog'), '编辑器关闭未恢复焦点或未卸载');
  assert(first.placeholder === 'NULL' && find('.query-toolbar .primary').disabled, '原样确认改变了 NULL');
  await key('F2');
  await click('设为空文本');
  await until(() => first.placeholder === '空文本' && !find('dialog'), '未从 NULL 暂存空文本');
  await paste(first, '甲\t改动\n乙');
  assert(find('[role="alert"]')?.textContent.includes('第 2 行') && first.placeholder === '空文本', '不规则粘贴覆盖草稿');
  await click('新增行');
  const inserted = field('name，新增行 1');
  assert(document.activeElement === inserted && inserted.placeholder === '默认值', '新增行焦点或默认值错误');
  await paste(inserted, '丙\t说明\n丁');
  assert(!field('name，新增行 2') && !inserted.value, '不规则粘贴新增了部分行');
  await paste(inserted, '丙\t"一行\n二行"\n丁\t');
  assert(field('note，新增行 2').placeholder === '空文本', '粘贴遗漏末尾空字段');
  await click('预览变更');
  await click('提交变更');
  await until(() => find('dialog [role="alert"]')?.textContent.includes('并发更新'), '缺少冲突提示');
  const [update, one, two] = writes[0].changes;
  assert(writes[0].tableRevision === 'books-v1' && writes[0].revision === 'one', '提交遗漏了表结构版本或连接版本');
  assert(update.original[1].type === 'null' && update.values[0].value.type === 'text' && update.values[0].value.value === '', '空文本提交类型错误');
  assert(one.values[1].value.value === '一行\n二行' && two.values[1].value.value === '', '新增行粘贴值丢失');
  await click('返回编辑');
  assert(document.activeElement === first && field('name，新增行 2').value === '丁' && writes.length === 1, '冲突未保留输入或重复提交');
  await click('关闭表数据');
  assert(!closed && document.activeElement?.textContent === '取消', '放弃草稿确认前已关闭或默认焦点错误');
  await click('取消');
  await until(() => !find('.confirm-action'), '取消后确认仍显示');
  assert(!closed && field('name，新增行 2').value === '丁', '取消关闭后草稿丢失');
  await click('关闭表数据');
  await click('撤销并关闭');
  await until(() => closed === 1, '确认后未关闭表数据');
  await click('撤销全部');
  assert(first.placeholder === 'NULL' && !field('name，新增行 1'), '撤销未恢复原始数据');
  await click('id · 主键'); await click('id · 主键');
  assert(find('.grid-scroll tbody tr input') === field('name，第 2 行'),'表格未按本页降序显示');
  await paste(field('name，第 2 行'),'第2行\t新值2\n第1行\t新值1');
  assert(first.value === '第1行' && field('note，第 2 行').value === '新值2','排序后粘贴未按显示顺序映射原行');
  const pageFilter = find('.page-filter input');
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set.call(pageFilter,'乙');
  pageFilter.dispatchEvent(new Event('input',{bubbles:true})); await tick();
  assert(!field('name，第 1 行') && find('.table-footer').textContent.includes('1 行已被筛选隐藏'),'隐藏的草稿没有计入待提交范围');
  await click('预览变更');
  assert(find('.change-dialog [role=status]')?.textContent.includes('筛选隐藏的 1 行') && find('.change-list li .env') && !find('.change-list li:nth-child(2) .env'),'隐藏行标记与待提交原行不符');
  assert(find('.change-fields').textContent.includes('原值新值') && find('.change-list li').textContent.includes('id = 1'),'缺少主键或对照列');
  find('.change-fields button').click(); await tick();
  assert(!find('.change-list li').textContent.includes('第1行') && find('.change-list li').textContent.includes('新值1'),'单字段撤销影响其他字段');
  find('.change-title button').click(); await tick();
  assert(find('.change-list li').textContent.includes('id = 2') && !find('.change-dialog .target-warning'),'撤销整行后显示错误原行或保留过期提示');
  find('.change-title button').click(); await tick();
  assert(!find('.change-dialog') && find('.query-toolbar .primary').disabled && writes.length===1,'撤销结束后仍有变更或触发写入');
  await click('导出本页视图 CSV（1 行）');
  assert(exported.rows.length===1 && exported.rows[0][0]==='2','表数据筛选导出越界');
  finishExport(true); await tick();
  const original = {id:'db', name:'原连接', sqlRevision:'first'};
  const showTable = targetAvailable => root.render(<TableView key="target" profile={original} table="orders" schema={null}
    targetAvailable={targetAvailable} openQuery={()=>{throw new Error('向失效目标打开了新查询');}} />);
  showTable(true);
  await paste(await until(() => field('name，第 1 行') !== first && field('name，第 1 行'), '未打开原表'), '原草稿\t核对');
  await click('新增行');
  await paste(field('name，新增行 1'),'新增草稿\t保留');
  showTable(false); await tick();
  assert(find('.table-view [role=status]')?.textContent.includes('原连接已变更') && field('name，新增行 1').readOnly, '表格失效时未冻结草稿');
  await click('预览变更');
  assert(find('.change-list').textContent.includes('原草稿') && find('.change-list').textContent.includes('新增草稿') && find('.change-dialog .primary').disabled && writes.length === 1, '失效表格丢失草稿或允许提交');
  await click('返回编辑'); await click('撤销全部');
  assert(['刷新','在编辑器中查询','下一页'].every(name => find(`button[aria-label="${name}"]`).disabled), '撤销后重新开放了失效目标');
  await click('导出当前页 CSV');
  assert(find('[aria-label="关闭表数据"]').disabled && !find('.table-footer button:enabled'), '表格导出未阻止本页关闭');
  finishExport(true); await tick();
  assert(!find('[aria-label="关闭表数据"]').disabled && find('.table-view').textContent.includes('已导出当前页'), '表格导出结束后无法关闭');

  const applied = { status: 'applied' };
  const failed = { status: 'failed', message: '重复键' };
  replies.push([applied, failed], [applied], [applied, failed, { status: 'unknown', message: '连接中断' }, { status: 'skipped' }]);
  const submit = async () => {
    await click('预览变更');
    await click('提交变更');
    await until(() => find('.change-dialog h2')?.textContent === '写入结果', '缺少逐行结果');
  };
  root.render(<TableView key="per-row" profile={{ id: 'db', name: '测试库', sqlRevision: 'two' }} table="per_row" schema="main" />);
  await paste(await until(() => field('name，第 1 行') !== first && field('name，第 1 行'), '逐行表加载失败'), '甲\n乙改');
  await submit();
  assert(document.activeElement.textContent.includes('原主键 · id = 2'), '未定位到失败的修改行');
  await click('保留未完成变更');
  assert(!field('name，第 1 行') && document.activeElement === field('name，第 2 行'), '已写入行仍可编辑或未恢复失败草稿焦点');
  await submit();
  assert(writes[2].changes.length === 1 && writes[2].changes[0].original[0].value === '2', '手动重提包含已写入行');
  await click('关闭并刷新');

  const longText = '核对'.repeat(180);
  await paste(await until(() => field('name，第 1 行'), '逐行表未刷新'), '第一行\n第二行');
  await click('新增行');
  await paste(field('name，新增行 1'), longText + '\n待处理');
  await submit();
  const dialog = find('.change-dialog');
  assert(dialog.textContent.includes('已写入 1 行 · 失败 1 行 · 结果未知 1 行 · 未执行 1 行'), '逐行汇总不正确');
  assert(document.activeElement.textContent.includes('结果未知') && !dialog.textContent.includes('保留未完成变更'), '结果未知仍可重提或焦点错误');
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: async () => { throw new Error('拒绝复制'); } } });
  await click('复制核对记录');
  const review = await until(() => find('.change-review-text'), '缺少手动复制核对记录');
  const record = JSON.parse(review.value);
  assert(review.selectionEnd === review.value.length && review.selectionStart === 0 && record.target.revision === 'two', '核对记录未全选或目标错误');
  assert(record.changes[1].primaryKey[0].value.value === '2' && record.changes[2].fields[0].value.value === longText, '原主键或长文本核对记录不完整');
  assert(record.changes.map((change) => change.outcome).join() === 'applied,failed,unknown,skipped', '核对记录的逐行状态错误');
  delete navigator.clipboard;
  await click('关闭并刷新');
  assert(writes.length === 4 && !replies.length, '核对时重复提交');

  const previousRow = field('name，第 1 行');
  root.render(<TableView key="busy" profile={{ id: 'busy', name: '并发库', sqlRevision: 'three' }} table="per_row" schema="main" />);
  const draft = await until(() => field('name，第 1 行') !== previousRow && field('name，第 1 行'), '并发表加载失败');
  await paste(draft, '保留草稿\t原键');
  await click('预览变更');
  await click('提交变更');
  await until(() => find('dialog [role="alert"]')?.textContent.includes('本次未写入'), '同表占用提示缺失');
  await click('返回编辑');
  assert(writes.length === 5 && draft.value === '保留草稿' && document.activeElement === draft, '同表提交被拒绝后草稿或焦点丢失');
  replies.push([applied]);
  await submit();
  assert(writes.length === 6 && JSON.stringify(writes[4]) === JSON.stringify(writes[5]), '手动重提交内容不一致');
  await click('关闭并刷新');

  for (const driver of ['mysql', 'oracle']) {
    const before = writes.length;
    const profile = { id: driver, name: driver, network: { driver }, sqlRevision: 'bytes' };
    const previous = field('name，第 1 行');
    root.render(<TableView key={driver} profile={profile} table="bytes" schema="main" />);
    const start = await until(() => field('name，第 1 行') !== previous && field('name，第 1 行'), '二进制表加载失败');
    await paste(start, '修改\t0xF');
    await click('新增行');
    const added = field('name，新增行 1');
    await paste(added, '新增\t0xG1');
    await click('预览变更');
    assert(find('dialog [role="alert"]')?.textContent.includes('2 个二进制值') && find('dialog .primary').disabled, driver + ' 未拦截无效二进制');
    await click('返回编辑');
    assert(document.activeElement === field('note，第 1 行'), '修改错误定位失败');
    await paste(start, '修改\t0x');
    await click('预览变更');
    assert(find('dialog .primary').disabled && writes.length === before, '仍有无效新增值时允许提交');
    await click('返回编辑');
    assert(document.activeElement === field('note，新增行 1'), '新增错误定位失败');
    await paste(added, '新增\t0x00fF80');
    await click('预览变更');
    await click('提交变更');
    const bytes = writes[before].changes.map(({ values }) => values.find(({ column }) => column === 2).value);
    assert(bytes.every(({ type }) => type === 'blob') && bytes[0].value === '0x' && bytes[1].value === '0x00fF80', driver + ' 字节类型或内容错误');
    if (driver === 'oracle') assert(document.activeElement.matches('.change-list > li') && document.activeElement.querySelector('strong')?.textContent==='新增行 1' && document.activeElement.querySelector('[role=alert]')?.textContent==='重复主键', '未聚焦原子提交中失败的新增行');
    await click('返回编辑');
    if (driver === 'oracle') assert(document.activeElement === added && start.value === '修改', '失败行焦点或原子草稿错误');
  }

  const device = 'root.factory.press';
  const iotdb = { id: 'iotdb', name: '设备库', network: { driver: 'iotdb' }, sqlRevision: 'iotdb' };
  root.render(<TableView key="iotdb" profile={iotdb} table={device} schema="root.factory" />);
  await until(() => find('.table-view')?.ariaLabel === device, '未打开设备预览');
  assert(find('.query-toolbar .target').textContent === '设备库 / ' + device, 'IoTDB 设备路径重复');
  assert(objectPreviewSql(iotdb, 'root.factory', device) === 'SELECT * FROM root.`factory`.`press` ORDER BY TIME DESC LIMIT 100', 'IoTDB 设备查询路径错误');
  const influx = { network: { driver: 'influxdb', database: 'ops${site}', influx: { version: '2' } } };
  const flux = objectPreviewSql(influx, null, 'probe${meter}');
  assert(flux.includes('from(bucket: "ops\\x24{site}")') && flux.includes('r._measurement == "probe\\x24{meter}"'), 'Flux 未按原名引用 Bucket 或度量');

  const actionButton = (label) => [...document.querySelectorAll('button')].find(button => button.textContent.trim() === label);
  for (const [name, insert, update, remove, updateFields] of [
    ['column-update', false, true, false, ['name']],
    ['insert-only', true, false, false, []],
    ['delete-only', false, false, true, []],
    ['read-only', false, false, false, []],
  ]) {
    permissionPage = { ...table, columns: table.columns.map(column => ({...column, writable: insert || updateFields.includes(column.name)})),
      editable: insert || update || remove, gridAccess: {fixedKey: [], insert, update, delete: remove, updateFields},
      readOnlyReason: insert || update || remove ? null : '当前账号没有此表的写入权限' };
    const previousView = find('.table-view');
    root.render(<TableView key={name} profile={{id: 'permissions', name: '受限账号', network: {driver: 'firebird'}}} table="permissions" schema="test.fdb" />);
    await until(() => find('.table-view') !== previousView && find('.table-footer') && !!field('name，第 1 行') === update && !!find('[aria-label="删除第 1 行"]') === remove, '权限表未就绪 ' + name);
    assert(!field('note，第 1 行') && !field('id，第 1 行'), '受限字段仍可修改 ' + name);
    assert(actionButton('新增行').disabled === !insert, '新增权限错误 ' + name);
    if (insert) {
      await click('新增行');
      assert(field('name，新增行 1') && field('id，新增行 1'), '仅新增账号无法填写新行');
    } else if (update) {
      await paste(field('name，第 1 行'), '允许修改\n另一行');
    } else if (remove) {
      await click('删除第 1 行');
    } else {
      assert(find('.table-footer').textContent.includes('当前账号没有此表的写入权限'), '只读原因缺失');
    }
    if (insert || update || remove) {
      await click('预览变更');
      assert(!find('.change-dialog').textContent.includes('按键合并'), '事务表出现按键合并说明');
      await click('返回编辑');
    }
  }

  const rows = Array.from({ length: 500 }, (_, i) => [integer(i), text(i ? '值' + i : '')]);
  const results = [{ columns: ['id', 'value'], rows }, { columns: ['name'], rows: [[text('另一个结果')]] }];
  root.render(<QueryResults tab={{ output: { results, elapsedMs: 5, completedStatements: null, stoppedAtStatement: null } }}/>);
  const grid = await until(() => find('.result-grid'), '缺少查询结果');
  const summary = () => document.getElementById(find('.result-grid').getAttribute('aria-describedby'))?.textContent;
  assert(summary() === '已加载 500 行，显示 2 列', '辅助说明应报告数据行数，不含表头');
  find('.results').style.height = '360px';
  await until(() => find('[role="gridcell"]'), '虚拟网格渲染失败');
  const columnHeaders = () => [...grid.querySelectorAll('[role=columnheader]')];
  assert(columnHeaders().map(node => node.textContent).join() === 'id,value' &&
    columnHeaders().every(node => node.closest('[role=row]')?.getAttribute('aria-rowindex') === '1' && node.closest('[role=rowgroup]')),
    '查询列头缺少名称、行编号或行组语义');
  grid.focus();
  await tick();
  await key('PageDown', { shiftKey: true });
  const selected = document.querySelectorAll('[aria-selected="true"]').length;
  assert(selected === Math.floor(grid.clientHeight / 28), '翻页选区高度错误 ' + selected);
  const gridBounds = grid.getBoundingClientRect();
  assert(grid.scrollTop > 0 && columnHeaders().every(node => {
    const bounds = node.getBoundingClientRect();
    return bounds.top >= gridBounds.top - 1 && bounds.bottom <= gridBounds.bottom &&
      Math.abs(bounds.top - gridBounds.top) <= 2;
  }), '滚动后列头未固定在查询结果顶部');
  await key('PageUp');
  assert(find('[data-active]')?.textContent === '0', '翻页未返回首行');
  await key('a', { ctrlKey: true });
  assert(find('[data-active]')?.textContent === '0' && grid.getAttribute('aria-activedescendant') === find('[data-active]').id, '全选后活动单元格离开视口');
  const clipboardData = new DataTransfer();
  grid.dispatchEvent(new ClipboardEvent('copy', { clipboardData, bubbles: true, cancelable: true }));
  const tsv = clipboardData.getData('text/plain');
  assert(tsv.startsWith('0\t""\r\n') && tsv.endsWith('499\t值499') && tsv.split('\r\n').length === 500, '虚拟选区复制不完整');
  await click('本地筛选和显示列');
  const localFilter = find('.result-filters input[type=search]');
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(localFilter,'值499');
  localFilter.dispatchEvent(new Event('input',{bubbles:true})); await tick();
  find('.column-checks input').click(); await tick();
  assert(grid.ariaRowCount === '2' && grid.ariaColCount === '1', '本地筛选或隐藏列未同步网格');
  assert(summary() === '已加载 500 行，筛选后 1 行，显示 1 列，隐藏 1 列', '未准确说明当前范围，或包含了筛选词');
  grid.focus(); await tick(); await click('查看记录');
  assert(find('.record-detail')?.textContent.includes('499') && find('dialog h2').textContent.includes('第 500 行'), '筛选后详情未定位原始行');
  await click('关闭');
  await click('导出选区 CSV');
  assert(exported.columns.join() === 'value' && exported.rows.length === 1 && exported.rows[0][0] === '值499', '选区导出包含隐藏列或错误行');
  finishExport(true); await tick();
  await click('导出当前结果为 CSV');
  assert(find('.export-dialog input').checked && find('.export-dialog').textContent.includes('包含 1 个隐藏列'),'默认范围或隐藏列提示不正确');
  await click('选择保存位置');
  assert(exported.columns.join()==='value' && exported.rows.length===1 && exported.rows[0][0]==='值499','顶部导出包含隐藏字段或多余行');
  finishExport(true); await tick(); await click('导出当前结果为 CSV');
  [...document.querySelectorAll('.export-dialog input')].at(-1).click(); await tick(); await click('选择保存位置');
  assert(exported.columns.length===2 && exported.rows.length===500,'未导出明确选择的原始数据');
  finishExport(true); await tick();
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set.call(localFilter,'不存在');
  localFilter.dispatchEvent(new Event('input',{bubbles:true})); await tick(); await click('导出当前结果为 CSV');
  assert(find('.export-dialog').textContent.includes('仅列名'),'零匹配缺少仅列名提示');
  assert(summary().includes('筛选后 0 行'), '辅助说明缺少零匹配状态');
  await click('选择保存位置'); assert(exported.rows.length===0 && exported.columns.length===1,'零匹配泄漏原始数据');
  finishExport(true); await tick(); await click('重置'); await click('本地筛选和显示列');
  await click('id'); await click('id');
  assert(find('[role=gridcell]').textContent==='499','降序未更新可见网格');
  assert(summary() === '已加载 500 行，显示 2 列，本地排序', '重置和排序后仍有旧的筛选信息');
  await click('导出当前结果为 CSV'); await click('选择保存位置');
  assert(exported.rows[0][0]==='499' && exported.rows.at(-1)[0]==='0','导出顺序与显示不符');
  finishExport(true); await tick(); await click('id');
  await click('导出当前结果为 CSV');
  const switchResult = async (index) => {
    const select = find('.result-pager select');
    select.value = String(index);
    select.dispatchEvent(new Event('change', { bubbles: true }));
    await tick();
  };
  await switchResult(1);
  assert(summary() === '已加载 1 行，显示 1 列', '辅助说明串到其他结果集');
  finishExport(true);
  await tick();
  assert(exported.rows.length === 500 && !find('.result-notice'), '导出回执显示在其他结果集');
  await switchResult(0);
  assert(find('.result-notice')?.textContent === '已导出当前结果', '原结果集导出回执丢失');
  const labels = () => [...document.querySelectorAll('.result-pager option')].map(option => option.textContent);
  assert(labels().join() === '1,2', '把未确认语句边界的结果集计为多条语句');
  const stopped = async (position, sets, state) => {
    const output = { results: sets, elapsedMs: 9, completedStatements: position - 1, stoppedAtStatement: position, ...state };
    root.render(<QueryResults key={'stop-' + position} tab={{ output }}/>);
    await tick();
  };
  await stopped(2, [results[0]], { error: '字段不存在' });
  assert(labels().join() === '第 1 条 · 已完成,第 2 条 · 执行失败', '无结果的失败语句被遗漏');
  await click('导出当前结果为 CSV');
  await switchResult(1);
  finishExport(true);
  await tick();
  assert(!find('.result-grid') && !find('.export') && !find('.results').textContent.includes('已导出'), '失败项显示了上一条结果或回执');
  await switchResult(0);
  assert(find('.result-grid') && find('.export:enabled') && find('.results').textContent.includes('已导出'), '已完成语句无法重新查看或导出');
  await stopped(2, results, { cancelled: true });
  await switchResult(1);
  assert(labels().length === 2 && labels()[1] === '第 2 条 · 已取消' && find('.result-grid') && find('.results').textContent.includes('部分结果'), '取消时丢失部分结果或重复计数');
  assert(summary().includes('部分结果'), '辅助说明缺少取消后的部分结果状态');
  await click('导出当前结果为 CSV');
  assert(find('.export-dialog').textContent.includes('结果不完整'), '部分结果未提示范围');
  await click('取消');
  await stopped(1, [], { error: '首条错误' });
  assert(!labels().length && !find('.export') && find('.results').textContent.includes('第 1 条语句处停止'), '首条错误时遗留结果');
  await stopped(67, Array(64).fill(results[1]), { resultsTruncated: true, outcomeUnknown: true });
  await switchResult(66);
  assert(labels().length === 65 && labels().at(-1) === '第 67 条 · 写入结果未知' && !find('.result-grid'), '截断后停止序号或写入状态错误');

  const stream = async (count, done = false) => {
    const page = { columns: results[0].columns, rows: rows.slice(0, count) };
    const tab = done ? { output: { results: [page], elapsedMs: 12, completedStatements: null, stoppedAtStatement: null } } : { pending: 'run', preview: { 0: page } };
    root.render(<QueryResults key="stream" tab={tab}/>);
    await tick();
  };
  await stream(4);
  const preview = await until(() => find('.result-grid'), '缺少流式结果');
  preview.focus();
  await tick();
  await key('ArrowDown');
  await key('a', { metaKey: true });
  await stream(8);
  assert(summary() === '正在接收结果，已加载 8 行，显示 2 列', '流式接收的辅助说明未更新');
  assert(find('.result-grid-footer').textContent.includes('4 行 × 2 列') && find('.export').disabled, '全选范围随流式结果变化');
  const receiving = preview.getAttribute('aria-describedby');
  await stream(8, true);
  assert(document.activeElement === preview && preview.getAttribute('aria-describedby') !== receiving &&
    summary() === '已加载 8 行，显示 2 列', '行数相同的末批完成后辅助说明仍在接收中或焦点丢失');
  await stream(8);
  await key('Enter');
  await until(() => find('dialog[open] textarea')?.value === '1', '全选后查看了错误的单元格');
  await stream(1, true);
  assert(!find('dialog') && find('.result-grid-footer')?.textContent.includes('1 行 × 1 列'), '最终结果缩短后选区越界');
  await stream(0, true);
  assert(!find('[aria-selected="true"]') && !find('.result-grid-footer button:enabled') && !find('.export').disabled, '空结果仍可操作旧选区或无法导出列头');

  const duplicates = {columns:['id','id'], rows:[[integer(1),integer(32)], [integer(2),integer(11)]], truncated:true};
  root.render(<QueryResults key="duplicates" tab={{output:{results:[duplicates],elapsedMs:2}}}/>);
  await until(() => find('[role=gridcell]')?.textContent === '1', '重名列未渲染');
  await click('导出当前结果为 CSV');
  assert(find('.export-dialog').textContent.includes('结果不完整'), '截断结果未提示范围');
  assert(summary().includes('结果已截断'), '辅助说明缺少截断状态');
  await click('取消'); await click('本地筛选和显示列');
  assert(find('.column-checks').textContent.includes('id · 第 1 列'), '重名列没有给出原列号');
  find('.column-checks input').click(); await tick(); await click('id · 第 2 列');
  find('.result-grid').focus(); await tick(); await key('a', {ctrlKey:true});
  let copied;
  Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async text => {copied=text;}}});
  try { await click('带列名复制'); } finally { delete navigator.clipboard; }
  assert(copied === 'id\r\n11\r\n32', '带列名复制包含隐藏列、位置标记或错误行序');
  await click('导出当前结果为 CSV');
  find('.export-dialog label:nth-of-type(2) input').click(); await tick();
  await click('选择保存位置');
  assert(exported.columns.join() === 'id' && exported.rows.map(row=>row[0]).join() === '11,32','选区导出使用了同名的其他列');
  finishExport(true); await tick();
}
