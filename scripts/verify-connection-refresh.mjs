// Windows 调试包专用。两个进程共享本次工作区，各用独立的 WebView2 目录。
import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { existsSync } from 'node:fs';
import { join } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { httpClient } from './verify-first-use.mjs';

const wsl = ['-d', 'Debian', '--exec'];
function docker(...args) {
  return execFileSync('wsl.exe', [...wsl, 'docker', ...args], {
    encoding: 'utf8', timeout: 60000, windowsHide: true,
  }).trim();
}

async function cleanupIndexes(label) {
  // WSL 可能暂时失去响应。仅复查和清理本轮夹具，不重放创建、授权或数据写入。
  const owned = () => docker('ps', '-aq', '--no-trunc', '--filter', 'label=' + label);
  for (let attempt = 1; ; attempt++) {
    try {
      const ids = owned().split(/\s+/).filter(Boolean);
      assert(ids.every(id => /^[0-9a-f]{64}$/.test(id)), '本轮临时容器标识异常');
      if (!ids.length) return;
      docker('stop', '-t', '3', ...ids);
      for (let i = 0; i < 20 && owned(); i++) await sleep(250);
      assert.equal(owned(), '', '本轮临时容器未全部移除');
      return;
    } catch (error) {
      if (attempt >= 3 || error.code === 'ERR_ASSERTION') throw error;
      console.warn(`WSL 清理暂未完成，第 ${attempt} 次重新核对 ${label}`);
      await sleep(1000);
    }
  }
}

async function withIndexes(verify) {
  const label = 'dbspoke.test=' + randomUUID();
  // 避免无人登录时 WSL 在桌面操作中途进入空闲关机。
  const keepAlive = spawn('wsl.exe', [...wsl, 'sleep', '900'], { stdio: 'ignore', windowsHide: true });
  async function start(id, note) {
    const handle = docker('run', '--pull=never', '--rm', '--label', label, '-d', '-p', '127.0.0.1::7700',
      '-e', 'MEILI_NO_ANALYTICS=true', 'getmeili/meilisearch:v1.59.0');
    assert.match(handle, /^[0-9a-f]{64}$/);
    const bound = docker('port', handle, '7700/tcp');
    assert.match(bound, /^127\.0\.0\.1:\d+$/);
    const url = 'http://' + bound;
    async function send(path, data) {
      const response = await fetch(url + path, {
        method: data ? 'POST' : 'GET', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(data), redirect: 'error', signal: AbortSignal.timeout(4000),
      });
      assert(response.ok, `Meilisearch ${path} 返回 ${response.status}`);
      return response.json();
    }
    for (let i = 0; i < 50; i++) {
      if (await send('/health').catch(() => false)) break;
      await sleep(250);
    }
    assert.equal((await send('/version')).pkgVersion, '1.59.0');
    assert.equal((await send('/indexes')).total, 0);
    const docs = [{ id, note }];
    const { taskUid } = await send('/indexes/books/documents?primaryKey=id', docs);
    for (let i = 0; i < 100; i++) {
      const { status } = await send('/tasks/' + taskUid);
      if (status === 'succeeded') break;
      assert(['enqueued', 'processing'].includes(status), '准备索引失败');
      await sleep(100);
    }
    const check = async () => assert.deepEqual((await send('/indexes/books/documents')).results, docs);
    await check();
    return { url, check };
  }
  try {
    const a = await start(101, '书目甲');
    const b = await start(202, '书目乙');
    assert.notEqual(a.url, b.url);
    await verify(a.url, b.url);
    await a.check();
    await b.check();
  } finally {
    try { await cleanupIndexes(label); } finally { keepAlive.kill(); }
  }
}

export async function verifyConnectionRefresh({ runDesktop, read, button, root }) {
  const samples = execFileSync('python', ['-X', 'utf8', 'scripts/prepare-first-use.py'], {
    encoding: 'utf8', windowsHide: true,
  }).trim();
  console.log('合成样例', samples);
  const click = (scope, name) => button(scope, name).click();
  const form = page => page.locator('.profile-dialog[open]');
  const confirm = page => page.locator('.confirm-action[open]');
  const edit = (page, name) => click(page, '编辑连接 ' + name);
  const state = () => read(`SELECT enabled, (SELECT count(*) FROM agent_clients),
    (SELECT count(*) FROM agent_credentials), (SELECT count(*) FROM agent_grants) FROM agent_http`)[0];
  const connections = () => read('SELECT name,id FROM profiles ORDER BY name');
  async function save(page) {
    const dialog = form(page);
    await click(dialog, '测试连接');
    await dialog.getByText('连接成功', { exact: true }).waitFor();
    await click(dialog, '保存');
    await dialog.waitFor({ state: 'detached' });
  }

  async function cleanup(page) {
    const settings = page.locator('.settings');
    const service = checked => settings.getByRole('switch', { name: '本机 HTTP 服务', checked });
    if (state()[1] || state()[0]) {
      await click(page.locator('.titlebar'), 'MCP 与 AI');
      await settings.locator('.service-line').waitFor();
      if (state()[1]) {
        await settings.locator('.mcp-more > summary').click();
        await click(settings, '撤销密钥');
        await click(confirm(page), '确认撤销密钥');
        await settings.getByText('已完成撤销密钥', { exact: true }).waitFor();
      }
      if (state()[0]) {
        await service(true).click();
        await click(confirm(page), '关闭接口');
        await service(false).waitFor();
      }
      await click(settings, '完成');
    }
    assert.deepEqual(state(), [0, 0, 0, 0]);
    for (const [name] of connections()) {
      assert(['订单甲', '订单乙', 'Meili-A', 'Meili-B'].includes(name));
      await edit(page, name);
      await click(form(page), '删除连接');
      await click(form(page), '确认删除');
      await form(page).waitFor({ state: 'detached' });
    }
    assert.deepEqual(connections(), []);
  }

  async function exercise(page, a, b) {
    assert.deepEqual(connections(), []);
    assert.deepEqual(state(), [0, 0, 0, 0]);
    const settings = page.locator('.settings');
    const side = page.locator('.sidebar');
    const access = page.locator('.agent-dialog');
    const work = page.locator('.search-workbench:not([hidden])');
    const choose = work.locator('.native-header select:enabled');
    const run = page.locator('.query-toolbar button.primary');
    const editor = page.locator('.cm-content');
    const sql = 'SELECT id, note FROM orders ORDER BY id;';
    const cell = id => page.locator('.result-grid').getByText(String(id), { exact: true });
    async function query(name, id) {
      await click(side, name);
      await click(page.locator('.titlebar'), '新建查询');
      await page.locator('.cm-content:focus').waitFor();
      assert.equal(await editor.textContent(), '');
      await page.keyboard.insertText(sql);
      await run.click();
      await cell(id).waitFor();
      await cell(id + 1).waitFor();
    }
    async function preview(name) {
      await click(form(page), 'MCP 权限');
      await click(access, '查看 books');
      const id = access.getByLabel('id', { exact: true });
      assert(!await id.isChecked());
      await id.check();
      await click(access, '允许只读');
      const byName = access.locator('.confirm-name');
      assert(!await byName.isChecked());
      assert(await button(access, '预览并应用').isDisabled());
      await byName.check();
      await click(access, '预览并应用');
      await confirm(page).getByText(/按索引名称授权/).first().waitFor();
      assert((await confirm(page).textContent()).includes(name));
    }
    const targets = [
      ['sqlite', '数据库文件', '订单甲', join(samples, '订单甲.sqlite'), '订单乙', join(samples, '订单乙.sqlite')],
      ['meilisearch', '服务地址', 'Meili-A', a, 'Meili-B', b],
    ];
    for (const [driver, field, name, value] of targets) {
      await click(page.locator('.titlebar'), '新建连接');
      await form(page).locator(`[data-driver=${driver}]`).click();
      await form(page).getByLabel('连接名称').fill(name);
      await form(page).getByLabel(field, { exact: true }).fill(value);
      await form(page).getByLabel('只读连接').check();
      await save(page);
    }
    const ids = Object.fromEntries(connections());
    await choose.selectOption('books');
    await work.getByText(/书目甲/).first().waitFor();
    await query('订单甲', 101);
    await click(side, 'Meili-A');
    await work.getByText(/书目甲/).first().waitFor();
    await click(page.locator('.titlebar'), 'MCP 与 AI');
    await settings.getByRole('switch', { name: '本机 HTTP 服务', checked: false }).click();
    await click(settings, '生成密钥');
    const issued = settings.locator('.mcp-issued');
    const endpoint = await issued.getByLabel('接入接口', { exact: true }).inputValue();
    assert.equal(endpoint, `http://127.0.0.1:${read('select port from agent_http')[0][0]}/mcp`);
    const call = httpClient(endpoint, await issued.getByLabel('密钥', { exact: true }).inputValue());
    await click(issued, '已保存密钥');
    await issued.waitFor({ state: 'detached' });
    await click(settings, '完成');
    await edit(page, 'Meili-A');
    await preview('Meili-A');
    await runDesktop('second', async other => {
      for (const [, field, name, , next, value] of targets) {
        await edit(other, name);
        await form(other).getByLabel('连接名称').fill(next);
        await form(other).getByLabel(field, { exact: true }).fill(value);
        await save(other);
        await button(other.locator('.sidebar'), next).waitFor();
        assert.equal(Object.fromEntries(connections())[next], ids[name]);
      }
    });

    await click(confirm(page), '确认应用');
    await access.locator('.connection-feedback [role=alert]').filter({ hasText: /已变化|已变更|已修改/ }).waitFor();
    assert.deepEqual(state(), [1, 1, 1, 0]);
    await call('list_connections', {}, 'denied');
    await click(access, '重新读取');
    await click(confirm(page), '取消');
    assert(await access.getByLabel('id', { exact: true }).isChecked());
    await click(access, '重新读取');
    await click(confirm(page), '放弃草稿');
    await access.getByText(/原连接已变更/).waitFor();
    assert.equal(await access.locator('form').count(), 0);
    await click(access, '返回连接');
    assert.equal(await confirm(page).count(), 0, '已放弃且目标失效的授权草稿不应再次要求确认');
    await form(page).locator('.open-agent:focus').waitFor();
    await form(page).getByText(/核对最新参数/).waitFor();
    assert.equal(await form(page).getByLabel('连接名称').inputValue(), 'Meili-B');
    assert.equal(await form(page).getByLabel('服务地址', { exact: true }).inputValue(), b);
    assert.equal(await form(page).getByText('未保存', { exact: true }).count(), 0);
    console.log('PASS 旧预览拒绝、取消重读保留选择、返回最新连接并恢复焦点');

    await preview('Meili-B');
    await click(confirm(page), '确认应用');
    await access.locator('.connection-feedback .success').waitFor();
    assert.deepEqual(state(), [1, 1, 1, 1]);
    const { connections: allowed } = await call('list_connections');
    assert.deepEqual(allowed.map(c => c.name), ['Meili-B']);
    const connection = allowed[0].id;
    const { objects } = await call('list_objects', { connection });
    assert.deepEqual(objects.map(o => o.name), ['books']);
    const target = { connection, object: 'books' };
    const { fields } = await call('describe_object', target);
    assert.deepEqual(fields.map(f => f.name), ['id']);
    const { rows } = await call('read_records', { ...target, fields: ['id'], limit: 1 });
    assert.equal(String(rows[0][0].value), '202');
    await call('read_records', { ...target, fields: ['note'], limit: 1 }, 'denied');
    await click(access, '返回');
    await click(form(page), '关闭');
    await button(side, 'Meili-B').waitFor();
    await button(side, '订单乙').waitFor();
    assert.equal(await choose.inputValue(), '');
    assert(!/书目甲/.test(await work.innerText()));
    await choose.selectOption('books');
    await work.getByText(/书目乙/).first().waitFor();
    console.log('PASS 重新按名确认后只可读取乙的 books.id，侧栏与工作台已同步');

    await page.locator('.tab').filter({ hasText: '已失效' }).locator('button').first().click();
    await page.getByText(/连接配置已变更，请确认新目标/).waitFor();
    assert.equal(await editor.textContent(), sql);
    assert(await run.isDisabled());
    await cell(101).waitFor();
    await cell(102).waitFor();
    await query('订单乙', 201);
    assert.equal(await cell(101).count() + await cell(102).count(), 0);
    for (let i = 0; i < 2; i++) {
      await page.locator('.tab').filter({ hasText: /订单/ }).first().locator('[title="关闭标签"]').click();
      await click(confirm(page), '确认关闭');
      await confirm(page).waitFor({ state: 'detached' });
    }
    console.log('PASS 旧 SQL 保留原文和 101、102 且不可运行，新标签读取 201、202');
    if (await page.locator('.settings-error').count()) {
      await click(page.locator('.settings-error'), '重新加载');
      await click(confirm(page), '重新加载');
      await page.locator('.settings-error').waitFor({ state: 'detached' });
    }
  }

  await withIndexes(async (a, b) => {
    try { await runDesktop('main', page => exercise(page, a, b)); }
    finally {
      if (existsSync(join(root, 'work', 'workspace.sqlite3')) && (connections().length || state()[1] || state()[0])) {
        await runDesktop('cleanup', cleanup);
      }
    }
    assert.deepEqual(read('PRAGMA integrity_check'), [['ok']]);
  });
  console.log('PASS 两个索引内容未变，工作区完整，临时授权、连接和容器已清理');
}
