// 由 verify-windows-workbench.mjs 在全新调试工作区中调用。密钥只存在于内存中。
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';

export function httpClient(endpoint, key) {
  assert(/^http:\/\/127\.0\.0\.1:\d+\/mcp$/.test(endpoint) && /^[a-f0-9]{64}$/.test(key));
  let id = 0;
  return async (name, args = {}, expected = 'ok') => {
    const response = await fetch(endpoint, {
      method: 'POST', redirect: 'error', signal: AbortSignal.timeout(6500),
      headers: {
        'Content-Type': 'application/json', 'MCP-Protocol-Version': '2025-11-25',
        Accept: 'application/json, text/event-stream', Authorization: `Bearer ${key}`,
      },
      body: JSON.stringify({ jsonrpc: '2.0', id: ++id, method: 'tools/call', params: { name, arguments: args } }),
    });
    const text = await response.text();
    assert(!text.includes(key), '响应中不能包含密钥');
    if (expected === 'inactive') {
      assert.equal(response.status, 401);
      return;
    }
    assert.equal(response.status, 200);
    const data = JSON.parse(text);
    assert.equal(data.id, id);
    const denied = Boolean(data.error || data.result?.isError);
    assert.equal(denied, expected === 'denied', `${name} 响应状态异常`);
    if (denied) {
      assert(text.includes('授权范围') && !/订单甲|订单乙|模拟号码|Meili-[AB]|书目甲|书目乙/.test(text), '应返回不含数据的授权错误');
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

// 只扩充本次生成的订单甲，保留 orders、customers 在对象列表开头。
function extendCatalog(path, count) {
  const db = new DatabaseSync(path);
  try {
    const columns = ['id INTEGER PRIMARY KEY', ...Array.from({ length: 199 }, (_, i) => `x${i} INTEGER`)];
    db.exec('BEGIN');
    for (let i = 2; i < count; i++) db.exec(`CREATE TABLE ux_${i}(${columns.join(',')})`);
    db.exec('COMMIT');
    assert.equal(db.prepare('SELECT count(*) AS n FROM sqlite_schema WHERE type=\'table\'').get().n, count);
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
    const progress = node.parentElement.textContent.match(/正在核对字段 (\d+) \//);
    node.click();
    return Number(progress[1]);
  });
  await access.getByText(/已停止，授权草稿保持不变/).waitFor();
  const remaining = Number((await resume.innerText()).match(/继续检索 (\d+) 个对象/)[1]);
  const retained = count - 1 - remaining;
  assert(remaining > 0 && retained >= completed && completed > 0 && retained % 20 === 0,
    `停止前已读 ${completed} 个对象，停止后保留 ${retained} 个，剩余 ${remaining} 个`);
  assert.equal(await search.inputValue(), 'id');
  const matches = n => access.getByText(`匹配 ${n}`, { exact: true }).waitFor();
  await matches(retained + 1);
  const id = access.getByLabel('id', { exact: true });
  assert(await id.isChecked());
  await resume.click();
  await access.getByText(/已检索全部候选对象的字段/).waitFor();
  await matches(count);
  assert(await id.isChecked());
  assert.equal(await resume.count(), 0);
  await search.fill('');
  console.log(`PASS ${count} 表，已读 ${completed}，保留 ${retained}，剩余 ${remaining}，续查匹配数和原勾选正确`);
}

export async function verifyFirstUse({ runDesktop, prepare, read, button, catalogTables }) {
  const samples = execFileSync('python', ['-X', 'utf8', 'scripts/prepare-first-use.py'], {
    encoding: 'utf8', windowsHide: true,
  }).trim();
  console.log('首次使用样例', samples);
  const orders = join(samples, '订单甲.sqlite');
  if (catalogTables) extendCatalog(orders, catalogTables);
  const original = [orders, join(samples, '订单乙.sqlite'), join(samples, '观察记录.csv')].map(path => [path, readFileSync(path)]);
  const state = () => read(`SELECT enabled, (SELECT count(*) FROM agent_clients),
    (SELECT count(*) FROM agent_credentials), (SELECT count(*) FROM agent_grants) FROM agent_http`);
  const click = (scope, name) => button(scope, name).click();
  const openSettings = async page => {
    await click(page.locator('.titlebar'), 'MCP 与 AI');
    const settings = page.locator('.settings');
    await settings.locator('.service-line').waitFor();
    return settings;
  };
  const service = (settings, checked) => settings.getByRole('switch', { name: '本机 HTTP 服务', checked });
  async function manage(page, settings, action) {
    await click(settings, action);
    await click(page.locator('.confirm-action'), '确认' + action);
    await settings.getByText('已完成' + action, { exact: true }).waitFor();
  }
  async function disable(page, settings) {
    await service(settings, true).click();
    await click(page.locator('.confirm-action'), '关闭接口');
    await service(settings, false).waitFor();
    await click(settings, '完成');
    assert.deepEqual(state(), [[0, 0, 0, 0]]);
  }

  async function exercise(page) {
    await prepare(page, samples);
    const settings = await openSettings(page);
    const confirm = page.locator('.confirm-action');
    const form = page.locator('.profile-dialog');
    const access = page.locator('.agent-dialog');
    const edit = async () => {
      await click(page, '编辑连接 订单甲');
      await click(form, 'MCP 权限');
      await access.locator('form').waitFor();
    };
    const save = async () => {
      await click(access, '预览并应用');
      await click(confirm, '确认应用');
      await access.locator('.connection-feedback .success').waitFor();
      await access.locator('fieldset:enabled').waitFor();
    };
    const setDefault = async rule => {
      await click(settings, rule);
      await click(confirm, '确认应用');
      await settings.getByText('全局设置已保存', { exact: true }).waitFor();
    };
    await service(settings, false).click();
    await click(settings, '生成密钥');
    const issued = settings.locator('.mcp-issued');
    const endpoint = await issued.getByLabel('接入接口', { exact: true }).inputValue();
    const [[port]] = read('SELECT port FROM agent_http WHERE enabled=1');
    assert.equal(endpoint, `http://127.0.0.1:${port}/mcp`);
    // 只在本次隔离 WebView 内模拟拒绝，不读取或改写系统剪贴板。
    await page.evaluate(() => {
      if (Object.hasOwn(navigator, 'clipboard')) throw Error('测试页已有剪贴板替身');
      Object.defineProperty(navigator, 'clipboard', {
        configurable: true,
        value: { writeText: async () => { throw Error('拒绝复制'); } },
      });
    });
    try {
      await click(issued, '复制密钥');
      await issued.getByText('复制失败。请重试，或点击「显示密钥」后手动复制。', { exact: true }).waitFor();
      assert(await issued.getByLabel('密钥', { exact: true }).evaluate(input => input.type === 'password'));
      assert(await button(issued, '复制密钥').evaluate(node => document.activeElement === node));
      console.log('PASS 模拟剪贴板拒绝，密钥仍遮挡且焦点保留在复制按钮');
    } finally {
      await page.evaluate(() => { delete navigator.clipboard; });
    }
    const call = httpClient(endpoint, await issued.getByLabel('密钥', { exact: true }).inputValue());
    await click(issued, '已保存密钥');
    await issued.waitFor({ state: 'detached' });
    await click(settings, '检测接入');
    await settings.getByText(/暂无有效授权，请在编辑连接时设置 MCP 权限/).waitFor();
    assert.deepEqual(state(), [[1, 1, 1, 0]]);
    await call('list_connections', {}, 'denied');
    await click(settings, '完成');
    console.log('PASS 首屏签发，接口自检正常，未授权时客户端收到授权错误');

    await edit();
    await button(access, '查看 orders').waitFor();
    // 只锁本次生成的样例。读取失败时应能在同一页重试，不重新签发密钥。
    const blocker = new DatabaseSync(orders);
    try {
      blocker.exec('BEGIN EXCLUSIVE');
      await click(access, '查看 orders');
      await button(access, '重试读取字段').waitFor();
    } finally { blocker.close(); }
    await click(access, '重试读取字段');
    await access.getByLabel('id', { exact: true }).check();
    await click(access, '允许只读');
    if (catalogTables) {
      await checkCatalog(access, catalogTables);
      assert.deepEqual(state(), [[1, 1, 1, 0]]);
    }
    await access.locator('.confirm-name').check();
    await save();
    const target = await checkScope(call);
    console.log('PASS 本地字段读取失败后重试，原密钥仅能读取订单甲 orders.id 101 和 102');

    await call('read_records', { ...target, fields: ['note'], limit: 1 }, 'denied');
    await click(access, '调用记录');
    const audit = page.locator('.audit-dialog');
    await audit.getByLabel('按时间筛选').selectOption('600');
    await audit.getByLabel('按状态筛选').selectOption('false');
    const failure = audit.locator('tbody tr').filter({ hasText: '失败' });
    await failure.waitFor();
    assert.match(await failure.innerText(), /订单甲.*read_records.*失败/);
    await click(audit, '权限变更');
    await audit.locator('tbody tr').filter({hasText:'授予范围'}).first().waitFor();
    assert.equal(await audit.getByLabel('按时间筛选').inputValue(),'600');
    assert.match(await audit.locator('tbody').innerText(), /1 个对象 · 1 个字段/);
    assert.doesNotMatch(await audit.locator('tbody').innerText(), /orders|customers/);
    await click(audit, '关闭');
    console.log('PASS 未授权字段拒绝读取，调用记录可按失败状态定位连接和工具');

    for (const name of ['orders', 'customers']) await access.getByLabel('勾选 ' + name, { exact: true }).check();
    await click(access, '所选对象只读');
    await access.getByText(/排除 1 个高风险字段/).waitFor();
    await click(access, '查看 customers');
    const phone = access.getByRole('checkbox', { name: 'phone', exact: true });
    assert(!await phone.isChecked());
    assert.equal(await phone.evaluate(node => document.getElementById(node.getAttribute('aria-describedby'))?.textContent), 'TEXT · 高风险');
    await access.locator('.confirm-name').check();
    await click(access, '预览并应用');
    await click(confirm, '取消');
    assert(await access.getByLabel('id', { exact: true }).isChecked());
    await checkScope(call);
    await click(access, '返回');
    await click(confirm, '放弃草稿');
    await click(form, '关闭');
    console.log('PASS 双表批量只读默认排除手机号，取消后保留草稿且实际权限未变');

    await openSettings(page);
    await settings.locator('.mcp-more > summary').click();
    await manage(page, settings, '暂停密钥');
    await call('list_connections', {}, 'inactive');
    await manage(page, settings, '恢复密钥');
    await checkScope(call);
    await setDefault('禁止访问');
    await checkScope(call);
    await click(settings, '完成');
    await edit();
    await click(access, '跟随全局');
    await save();
    await click(access, '返回');
    await click(form, '关闭');
    await call('list_connections', {}, 'denied');
    await openSettings(page);
    await setDefault('仅结构');
    await call('list_connections', {}, 'denied');
    console.log('PASS 暂停与恢复，独立规则保留范围，跟随禁止后放宽默认值未恢复权限');
    await settings.locator('.mcp-more > summary').click();
    await manage(page, settings, '撤销密钥');
    await call('list_connections', {}, 'inactive');
    await disable(page, settings);
  }

  try {
    await runDesktop('webview', exercise);
  } catch (error) {
    // 即使断言中断，也只重开本次独立工作区，通过正常界面撤销本次密钥。
    try {
      if (state()[0]?.[0]) {
        await runDesktop('cleanup', async page => {
          const settings = await openSettings(page);
          if (state()[0][1] === 1) {
            await settings.locator('.mcp-more > summary').click();
            await manage(page, settings, '撤销密钥');
          }
          await disable(page, settings);
        });
      }
    } catch (cleanup) { throw new AggregateError([error, cleanup], '首次使用检查及清理未完成'); }
    throw error;
  }
  for (const [path, bytes] of original) assert(bytes.equals(readFileSync(path)), '首次使用样例发生变化');
  assert.deepEqual(read(`SELECT succeeded, count(*), coalesce(sum(returned_rows),0) FROM agent_audit
    GROUP BY succeeded ORDER BY succeeded`), [[0, 1, 0], [1, 16, 8]]);
  console.log('PASS 撤销后返回 401，关闭接口后无密钥和授权，样例与空白记录未变');
}
