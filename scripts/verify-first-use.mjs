// 由 verify-windows-workbench.mjs 在全新隔离工作区中调用。仅使用合成夹具和一次性 MCP 密钥。
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { DatabaseSync } from 'node:sqlite';

export function httpClient(endpoint, key) {
  assert(/^http:\/\/127\.0\.0\.1:\d+\/mcp$/.test(endpoint) && /^[a-f0-9]{64}$/.test(key));
  let id = 0;
  return async (name, args = {}, expected = 'ok') => {
    const response = await fetch(endpoint, {
      method: 'POST', redirect: 'error', signal: AbortSignal.timeout(6500),
      headers: { 'Content-Type': 'application/json', 'MCP-Protocol-Version': '2025-11-25',
        Accept: 'application/json, text/event-stream', Authorization: `Bearer ${key}` },
      body: JSON.stringify({ jsonrpc: '2.0', id: ++id, method: 'tools/call', params: { name, arguments: args } }),
    });
    const text = await response.text();
    assert(!text.includes(key), '响应中不能包含密钥');
    if (expected === 'inactive') { assert.equal(response.status, 401); return; }
    assert.equal(response.status, 200);
    const data = JSON.parse(text);
    assert.equal(data.id, id);
    const denied = Boolean(data.error || data.result?.isError);
    assert.equal(denied, expected === 'denied', `${name} 响应状态异常`);
    if (denied) {
      assert(text.includes('授权范围') && !/订单甲|订单乙|模拟号码|模拟工号|Meili-[AB]|书目甲|书目乙/.test(text), '应返回不含数据的授权错误');
      return;
    }
    return data.result.structuredContent ?? JSON.parse(data.result.content[0].text);
  };
}

async function checkScope(call) {
  const { connections } = await call('list_connections');
  assert.deepEqual(connections.map(c => c.name), ['订单甲']);
  const connection = connections[0].id;
  const { objects } = await call('list_objects', { connection });
  assert.deepEqual(objects.map(o => o.name), ['orders']);
  const target = { connection, object: 'orders' };
  const { fields } = await call('describe_object', target);
  assert.deepEqual(fields.map(f => f.name), ['id']);
  const { rows } = await call('read_records', { ...target, fields: ['id'], limit: 2, sort: [{ field: 'id' }] });
  assert.deepEqual(rows.map(row => row.map(cell => String(cell.value))), [['101'], ['102']]);
  return target;
}

function extendCatalog(path, count) {
  const db = new DatabaseSync(path);
  try {
    const columns = ['id INTEGER PRIMARY KEY', ...Array.from({ length: 199 }, (_, i) => `x${i} INTEGER`)];
    db.exec('BEGIN');
    for (let i = 2; i < count; i++) db.exec(`CREATE TABLE ux_${i}(${columns.join(',')})`);
    db.exec('COMMIT');
    assert.equal(db.prepare("SELECT count(*) AS n FROM sqlite_schema WHERE type='table'").get().n, count);
  } finally { db.close(); }
}

async function checkCatalog(access, count) {
  const search = access.getByLabel('搜索对象和已加载字段');
  await search.fill('id');
  const resume = access.getByRole('button', { name: /^继续检索 / });
  await access.getByRole('button', { name: `继续检索 ${count - 1} 个对象的字段` }).click();
  const stop = access.getByRole('button', { name: '停止加载' });
  await access.getByText(/正在核对字段 [1-9]\d* \//).waitFor();
  const completed = await stop.evaluate(node => {
    const value = Number(node.parentElement.textContent.match(/正在核对字段 (\d+) \//)[1]);
    node.click();
    return value;
  });
  await access.getByText(/已停止，授权草稿保持不变/).waitFor();
  const remaining = Number((await resume.innerText()).match(/继续检索 (\d+) 个对象/)[1]);
  const retained = count - 1 - remaining;
  assert(remaining > 0 && retained >= completed && completed > 0 && retained % 20 === 0,
    `停止前已读 ${completed} 个对象，停止后保留 ${retained} 个，剩余 ${remaining} 个`);
  assert.equal(await search.inputValue(), 'id');
  await access.getByText(`匹配 ${retained + 1}`, { exact: true }).waitFor();
  assert(await access.getByLabel('id', { exact: true }).isChecked());
  await resume.click();
  await access.getByText(/已检索全部候选对象的字段/).waitFor();
  await access.getByText(`匹配 ${count}`, { exact: true }).waitFor();
  assert(await access.getByLabel('id', { exact: true }).isChecked());
  assert.equal(await resume.count(), 0);
  await search.fill('');
  console.log(`PASS ${count} 表目录停止、续查和草稿保留`);
}

// 工作区页面只通过可见导航切换。密钥只由受控的显示动作读入测试进程。
export function mcpUi(page, button) {
  const area = page.getByRole('region', { name: 'MCP 设置', exact: true });
  const nav = area.locator('.mc-nav');
  const go = name => button(nav, name).click();
  const resource = page.locator('.mcp-modal:has(> .mc-resource)');
  async function closeResource() {
    await resource.locator('.dialog-header button').click();
    await resource.waitFor({state:'detached'});
  }
  async function sidebar(name, kind='连接') {
    if (await area.count()) await close();
    if (await resource.count()) await closeResource();
    await button(page, kind+' '+name+' · 更多操作').click();
    await button(page.locator('.sidebar-menu:popover-open'), 'MCP 权限').click();
    await resource.getByRole('heading',{ name:kind+' · '+name+' · MCP 权限', exact:true }).waitFor();
    await resource.locator('.mc-connection:not([inert])').waitFor();
    return resource;
  }
  async function editGrant(name,key) {
    const row = resource.locator('.mc-grant-row').filter({hasText:key+' · '});
    if (await row.count()) await button(row, '编辑').click();
    else {
      await button(resource,'添加精确授权').click();
      const picker=page.getByRole('dialog',{name:'添加授权 · '+name,exact:true});
      await picker.getByRole('button').filter({hasText:key+' · '}).click();
    }
    const access=page.locator('.agent-dialog');
    await access.getByRole('heading',{name:name+' · 精确授权',exact:true}).waitFor();
    await access.locator('.agent-context').getByText(key,{exact:true}).waitFor();
    return access;
  }
  const settings = area.locator('.mcp-settings');
  const config = area.locator('.mc-config');
  const title = name => area.getByRole('heading', { name, exact: true });
  async function open() {
    if (await resource.count()) await closeResource();
    if (!await page.locator('.settings[open]').count()) await button(page.locator('.titlebar'),'设置').click();
    if (!await area.count()) await button(page.locator('.settings nav'),'MCP').click();
    await nav.waitFor();
  }
  async function openSettings() {
    await open();
    await go('全局权限与接入');
    await settings.getByRole('switch', { name: '本机 HTTP 服务' }).waitFor();
  }
  async function masked() {
    assert(await config.getByLabel('密钥', { exact: true }).evaluate(input =>
      input.type === 'password' && /^•+$/.test(input.value)), '隐藏密钥时不应保留原文');
  }
  async function select(name) {
    await go('密钥');
    await area.locator('.mc-name').getByText(name, { exact: true }).click();
    await title(name).waitFor();
  }
  async function create(name) {
    await go('密钥');
    await button(area, '创建密钥').click();
    const dialog = page.getByRole('dialog', { name: '创建密钥', exact: true });
    await dialog.getByLabel('密钥名称').fill(name);
    await button(dialog, '创建密钥').click();
    await title(name).waitFor();
    await config.getByText(/0 份精确清单/).waitFor();
    await masked();
  }
  async function reveal() {
    await button(config, '显示密钥').click();
    await button(config, '隐藏密钥').waitFor();
    const value = await config.getByLabel('密钥', { exact: true }).inputValue();
    await button(config, '隐藏密钥').click();
    await masked();
    assert(/^[a-f0-9]{64}$/.test(value), '未取得有效的测试密钥');
    return value;
  }
  async function manage(name, action) {
    await select(name);
    await button(area, '密钥设置').click();
    await button(area, action).click();
    const confirm = page.locator('.confirm-action');
    await confirm.getByRole('heading', { name: action, exact: true }).waitFor();
    await button(confirm, action).click();
    await area.getByText(`已${action} · ${name}`, { exact: true }).waitFor();
  }
  async function close() {
    await button(page.locator('.settings'), '关闭设置').click();
    await area.waitFor({ state: 'detached' });
  }
  return { area, nav, settings, config, sidebar, resource, closeResource, editGrant, open, openSettings, masked, go, select, create, reveal, manage, close };
}

export async function verifyFirstUse({ runDesktop, prepare, read, button, catalogTables }) {
  const samples = execFileSync('python', ['-X', 'utf8', fileURLToPath(new URL('./prepare-first-use.py', import.meta.url))], {
    encoding: 'utf8', windowsHide: true,
  }).trim();
  const orders = join(samples, '订单甲.sqlite');
  if (catalogTables) extendCatalog(orders, catalogTables);
  const original = [orders, join(samples, '订单乙.sqlite'), join(samples, '观察记录.csv')]
    .map(path => [path, readFileSync(path)]);
  const state = () => read(`SELECT enabled,(SELECT count(*) FROM agent_clients),
    (SELECT count(*) FROM agent_credentials),(SELECT count(*) FROM agent_grants) FROM agent_http`);
  const click = (scope, name) => button(scope, name).click();
  const keyName = '首次使用';
  const service = (settings, checked) => settings.getByRole('switch', { name: '本机 HTTP 服务', checked });

  async function edit(page, ui) {
    await ui.sidebar('订单甲');
    const access = await ui.editGrant('订单甲', keyName);
    await access.locator('form').waitFor();
    return access;
  }

  async function disable(page, ui) {
    await ui.openSettings();
    if (await service(ui.settings, true).count()) {
      await service(ui.settings, true).click();
      await click(page.locator('.confirm-action'), '关闭接口');
      await service(ui.settings, false).waitFor();
    }
    await ui.close();
    assert.deepEqual(state(), [[0, 0, 0, 0]]);
  }

  try {
    await runDesktop('webview', async page => {
      await prepare(page, samples);
      const ui = mcpUi(page, button);
      await ui.openSettings();
      await service(ui.settings, false).waitFor();
      await service(ui.settings, false).click();
      await click(ui.settings, '检测服务');
      await ui.settings.getByText('接口检测通过', { exact: true }).waitFor();
      await ui.create(keyName);
      const endpoint = await ui.config.getByLabel('接入接口', { exact: true }).inputValue();
      const copy = ui.config.getByRole('button', { name: /^复制密钥 首次使用 · / });
      const key = await ui.reveal();

      // 替换本次隔离页面的剪贴板 API，不读取或改写系统剪贴板。
      await page.evaluate(() => {
        if (Object.hasOwn(navigator, 'clipboard')) throw Error('剪贴板已被替换');
        Object.defineProperty(navigator, 'clipboard', {
          configurable: true, value: { writeText: async () => { throw Error('拒绝复制'); } },
        });
      });
      try {
        await copy.click();
        await ui.config.getByRole('alert').filter({ hasText: '复制失败，请重试或在接入配置中显示密钥。' }).waitFor();
        await ui.masked();
        assert(await copy.evaluate(node => document.activeElement === node));
        await page.evaluate(expected => {
          navigator.clipboard.matches = [];
          navigator.clipboard.writeText = async value => { navigator.clipboard.matches.push(value === expected); };
        }, key);
        for (let n = 1; n <= 2; n++) {
          await copy.click();
          await page.waitForFunction(count => navigator.clipboard.matches.length === count, n);
          await copy.getByText('已复制').waitFor();
          await ui.masked();
        }
        assert.deepEqual(await page.evaluate(() => navigator.clipboard.matches), [true, true]);
      } finally {
        await page.evaluate(() => { delete navigator.clipboard; });
      }

      const call = httpClient(endpoint, key);
      await ui.go('密钥');
      assert.deepEqual((await call('list_connections')).connections, []);
      assert.deepEqual(state(), [[1, 1, 1, 0]]);

      const access = await edit(page, ui);
      const confirm = page.locator('.confirm-action');
      async function apply() {
        await click(access, '预览并应用');
        await click(confirm, '确认应用');
        await access.locator('.connection-feedback .success').waitFor();
        await access.locator('fieldset:enabled').waitFor();
      }
      async function setCeiling(level) {
        await ui.openSettings();
        const ceiling = ui.settings.getByLabel('所有连接的权限上限');
        await ceiling.selectOption(level);
        await click(confirm, '确认应用');
        await ui.settings.getByText('全局设置已保存', { exact: true }).waitFor();
      }
      await button(access, '查看 orders').waitFor();
      // 锁定本轮生成的夹具，验证字段读取失败后仍可在原编辑器重试。
      const blocker = new DatabaseSync(orders);
      try {
        blocker.exec('BEGIN EXCLUSIVE');
        await click(access, '查看 orders');
        await button(access, '重试读取字段').waitFor();
      } finally { blocker.close(); }
      await click(access, '重试读取字段');
      await access.getByLabel('id', { exact: true }).check();
      await click(access, '查询数据');
      if (catalogTables) {
        await checkCatalog(access, catalogTables);
        assert.deepEqual(state(), [[1, 1, 1, 0]]);
      }
      await access.locator('.confirm-name').check();
      await apply();
      const target = await checkScope(call);
      await call('read_records', { ...target, fields: ['note'], limit: 1 }, 'denied');
      await click(access, '调用记录');
      const audit = page.locator('.audit-dialog');
      await audit.getByLabel('按时间筛选').selectOption('600');
      await audit.getByLabel('按状态筛选').selectOption('false');
      const failure = audit.locator('tbody tr').filter({ hasText: '失败' });
      await failure.waitFor();
      assert.match(await failure.innerText(), /订单甲.*read_records.*失败/s);
      await click(audit, '权限变更');
      await audit.locator('tbody tr').filter({hasText:'授予范围'}).first().waitFor();
      assert.equal(await audit.getByLabel('按时间筛选').inputValue(),'600');
      assert.match(await audit.locator('tbody').innerText(), /1 个对象 · 1 个字段/);
      assert.doesNotMatch(await audit.locator('tbody').innerText(), /orders|customers/);
      await click(audit, '关闭');
      console.log('PASS 未授权字段拒绝读取，调用记录可按失败状态定位连接和工具');
      const other = Object.fromEntries(read('SELECT name,id FROM profiles'))['订单乙'];
      assert(other && other !== target.connection);
      await call('list_objects', { connection: other }, 'denied');
      await click(access, '关闭 MCP 权限');
      await access.waitFor({ state: 'detached' });
      const grant = ui.resource.locator('.mc-grant-row').filter({ hasText: keyName });
      await click(grant, '编辑');
      await access.getByLabel('勾选 customers', { exact: true }).click();
      await access.getByText(/已跳过 1 个敏感字段/).waitFor();
      await access.getByText(/授权草稿 · 2 个对象/).waitFor();
      await click(access, '查看 customers');
      const phone = access.getByRole('checkbox', { name: 'phone', exact: true });
      assert(!await phone.isChecked());
      assert.equal(await phone.evaluate(node => document.getElementById(node.getAttribute('aria-describedby'))?.textContent), 'TEXT · 高风险');
      await access.locator('.confirm-name').check();
      await click(access, '预览并应用');
      await click(confirm, '取消');
      assert(await access.getByLabel('id', { exact: true }).isChecked());
      await checkScope(call);
      await click(access, '关闭 MCP 权限');
      await confirm.getByRole('heading', { name: '放弃授权草稿', exact: true }).waitFor();
      await click(confirm, '放弃草稿');
      await access.waitFor({ state: 'detached' });
      await call('list_objects', { connection: other }, 'denied');
      console.log('PASS 双表草稿跳过手机号，取消保留草稿，放弃后原授权保持精准');

      await ui.open();
      await ui.manage(keyName, '暂停密钥');
      await call('list_connections', {}, 'inactive');
      await ui.manage(keyName, '恢复密钥');
      await checkScope(call);
      await ui.manage(keyName, '重置密钥');
      await call('list_connections', {}, 'inactive');
      const rotated = httpClient(endpoint, await ui.reveal());
      const savedScope = () => read('SELECT id,scope FROM agent_grants');
      const originalScope = savedScope();
      assert.equal(originalScope.length, 1);
      await checkScope(rotated);
      await setCeiling('deny');
      assert.deepEqual((await rotated('list_connections')).connections, []);
      const request = { ...target, fields: ['id'], limit: 1 };
      await rotated('read_records', request, 'denied');
      assert.deepEqual(savedScope(), originalScope);
      await setCeiling('query');
      await checkScope(rotated);
      assert.deepEqual(savedScope(), originalScope);
      console.log('PASS 全局上限暂时阻止读取，放宽后原精确清单仍可用');
      await ui.sidebar('订单甲');
      await click(grant, '编辑');
      await click(access, '查看结构');
      await apply();
      assert.deepEqual(savedScope(), originalScope);
      assert.deepEqual((await rotated('describe_object', target)).fields.map(f => f.name), ['id']);
      await rotated('read_records', request, 'denied');
      await click(access, '查询数据');
      await apply();
      assert.deepEqual(savedScope(), originalScope);
      await checkScope(rotated);
      console.log('PASS 连接临时收紧保留精确清单，仅结构时拒绝记录读取，恢复后原字段可读');
      await click(access, '禁止访问');
      await apply();
      await click(access, '关闭 MCP 权限');
      assert.deepEqual(savedScope(), []);
      await setCeiling('structure');
      await setCeiling('query');
      assert.deepEqual((await rotated('list_connections')).connections, []);
      await rotated('read_records', request, 'denied');
      console.log('PASS 明确撤销后放宽上限不恢复连接访问或记录读取');

      // 两个库都符合新预设，但明确撤权的订单甲不应在模拟视角或实际列表中复活。
      await ui.openSettings();
      await click(ui.area, '编辑全局默认权限');
      const rule = page.getByRole('dialog', { name: 'MCP 权限', exact: true });
      assert.equal(await rule.locator('option[value=connected]').count(),0);
      await rule.getByLabel('读取预设').selectOption('query');
      await rule.getByLabel(/确认按名称查询/).check();
      await click(rule, '预览并应用');
      await confirm.getByText(/预览 MCP 权限/).waitFor();
      assert.deepEqual((await rotated('list_connections')).connections, [], '预览不能提前生效');
      await click(confirm, '确认应用');
      await ui.area.getByText('MCP 权限已保存').waitFor();
      await ui.select(keyName);
      await click(ui.area,'有效权限');
      await click(ui.area, '模拟此密钥');
      const decisions = ui.area.locator('.mc-decision');
      await decisions.filter({ hasText: '订单乙' }).getByText(/查询数据/).waitFor();
      assert.equal(await decisions.count(), 1);
      const list = async view => (await rotated('list_connections', { view })).connections.map(c => [c.id, c.read]);
      assert.deepEqual(await list('saved'), [[other, 'query']]);
      assert.deepEqual(await list('connected'), []);
      const second = { ...request, connection: other };
      assert.equal(String((await rotated('read_records', second)).rows[0][0].value),'201');
      await ui.close();
      await page.getByText('订单乙', { exact: true }).filter({visible:true}).first().click();
      const tools = page.locator('.connection-tools');
      await click(tools, '连接');
      await tools.getByText('本窗口已连接').waitFor();
      assert.deepEqual(await list('connected'), [[other, 'query']]);
      const result = await rotated('read_records', { ...second, sort: [{field:'id'}] });
      assert.equal(String(result.rows[0][0].value), '201');
      await click(tools, '断开');
      await tools.getByText('本窗口未连接').waitFor();
      assert.deepEqual(await list('connected'), []);
      assert.equal(String((await rotated('read_records', second)).rows[0][0].value),'201');
      assert.deepEqual(savedScope(), []);
      console.log('PASS 动态预览不提前生效，密钥视角与 HTTP 一致，连接前后及断开后均可按授权读取订单乙，明确撤权的订单甲仍不可见');
      await ui.open();
      await ui.manage(keyName, '撤销密钥');
      await rotated('list_connections', {}, 'inactive');
      await disable(page, ui);
    });
  } catch (error) {
    try {
      if (state()[0]?.some(Boolean)) {
        await runDesktop('cleanup', async page => {
          await page.keyboard.press('Escape').catch(() => {});
          const ui = mcpUi(page, button);
          await ui.open();
          if (state()[0][1]) await ui.manage(keyName, '撤销密钥');
          await disable(page, ui);
        }, samples);
      }
    } catch (cleanup) {
      throw new AggregateError([error, cleanup], '首次使用检查及清理未完成');
    }
    throw error;
  }
  for (const [path, bytes] of original) assert(bytes.equals(readFileSync(path)), '首次使用样例发生变化');
  assert.deepEqual(read(`SELECT operation,succeeded,count(*),coalesce(sum(returned_rows),0) FROM agent_audit
    GROUP BY operation,succeeded ORDER BY operation,succeeded`), [
    ['describe_object', 1, 7, 0], ['list_connections', 1, 14, 0],
    ['list_objects', 0, 2, 0], ['list_objects', 1, 6, 0],
    ['read_records', 0, 4, 0], ['read_records', 1, 9, 15],
  ]);
  assert.deepEqual(read('SELECT count(*) FROM retired_agent_keys'), [[0]]);
  console.log('PASS 签发、重复复制、复制失败遮挡、精准授权、暂停/撤销和草稿保护，测试样例保持不变');
}
