import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { httpClient, mcpUi } from './verify-first-use.mjs';
import { fixturesFor, verifyReads } from './verify-group-reads.mjs';

// 只在测试程序已退出的空工作区预置连接目录。所有密钥、策略和实授均经桌面操作。
const sizes = [10, 100];
const group = size => '分组' + size;
const members = size => Array.from({ length: size }, (_, i) =>
  group(size) + (i < 5 ? '-例外-' : '-普通-') + String(i + 1).padStart(3, '0'));

function seed(workspace, root) {
  const db = new DatabaseSync(workspace);
  try {
    db.exec('BEGIN IMMEDIATE');
    for (const table of ['profiles', 'agent_groups', 'agent_clients']) {
      assert.equal(db.prepare('SELECT count(*) AS n FROM ' + table).get().n, 0);
    }
    const insert = db.prepare('INSERT INTO profiles(id,name,path,read_only,group_id) VALUES(?,?,?,1,?)');
    function add(name, id, order) {
      const path = join(root, name + '.sqlite');
      const fixture = new DatabaseSync(path);
      try {
        fixture.exec('CREATE TABLE orders(id INTEGER PRIMARY KEY, status TEXT, note TEXT)');
        fixture.prepare('INSERT INTO orders VALUES (?, ?, ?)').run(order, '待处理', name);
      }
      finally { fixture.close(); }
      insert.run(randomUUID(), name, path, id);
    }
    for (const size of sizes) {
      const id = randomUUID();
      db.prepare('INSERT INTO agent_groups(id,name) VALUES(?,?)').run(id, group(size));
      for (const [index, name] of members(size).entries()) add(name, id, size * 1000 + index + 1);
    }
    add('组外', null, 999999);
    db.exec('COMMIT');
  } finally { db.close(); }
}

export async function verifyGroupScale({ runDesktop, button, read, workspace, root, finish, verifyAll=false }) {
  const click = (scope, name) => button(scope, name).click();
  const policies = () => read(
    "SELECT c.name AS client_name,p.name AS profile_name,s.follows_parent,s.settings,s.revision FROM agent_scope_policies s " +
    "JOIN agent_clients c ON s.client=c.id JOIN profiles p ON p.id=s.scope_id " +
    "WHERE s.scope_type='connection' ORDER BY c.name,p.name");
  const grants = () => read('SELECT c.name AS client_name,p.name AS profile_name,g.scope FROM agent_grants g JOIN agent_clients c ON c.id=g.client JOIN profiles p ON p.id=g.connection ORDER BY c.name,p.name');
  const snapshot = () => [policies(), grants(), read('SELECT * FROM agent_policy'),
    read('SELECT * FROM agent_clients ORDER BY id'), read('SELECT count(*) FROM agent_changes')];
  const active = 'Alpha';
  const clients = new Map();
  async function checkField(key, name) {
    const call = clients.get(key);
    const { connections } = await call('list_connections');
    assert.deepEqual(connections.map(c => [c.name, c.query]), [[name, true]]);
    const target = { connection: connections[0].id, object: 'orders' };
    const { fields } = await call('describe_object', target);
    assert.deepEqual(fields.map(f => f.name), ['id']);
    const { rows } = await call('read_records', { ...target, fields: ['id'], limit: 1 });
    assert.deepEqual(rows.map(row => row.map(cell => String(cell.value))), [['100001']]);
    for (const field of ['status', 'note']) {
      await call('read_records', { ...target, fields: [field], limit: 1 }, 'denied');
    }
    return target;
  }
  async function settingsFor(page, create = false) {
    const ui = mcpUi(page, button);
    await ui.open();
    if (create) {
      await ui.openSettings();
      await ui.settings.getByRole('switch', { name: '本机 HTTP 服务', checked: false }).click();
      await ui.settings.getByRole('switch', { name: '本机 HTTP 服务', checked: true }).waitFor();
      for (const name of [active, 'Bravo']) {
        await ui.create(name);
        const endpoint = await ui.config.getByLabel('接入接口', { exact: true }).inputValue();
        clients.set(name, httpClient(endpoint, await ui.reveal()));
      }
      assert.deepEqual(grants(), []);
    }
    await ui.close();
    return ui.resource;
  }
  async function checkSources(resource, independent, name=active) {
    const ui=mcpUi(resource.page(),button);
    await ui.open();
    await ui.select(name);
    await click(ui.area,'有效权限');
    assert.equal(await ui.area.locator('.mc-decision').count(),111);
    assert.equal(policies().filter(([key,,follow])=>key===name && !follow).length,independent);
    assert.deepEqual(read("SELECT count(*) FROM agent_scope_policies WHERE scope_type='group'"),[[0]]);
    await ui.close();
  }
  async function openGroup(resource, size) {
    const ui=mcpUi(resource.page(),button);
    await ui.sidebar(group(size),'分组');
    const batch=resource.locator('details.mcp-settings');
    await batch.locator(':scope > summary').click();
    const id=Object.fromEntries(read('SELECT name,id FROM agent_clients'))[active];
    await batch.locator(':scope > label select').selectOption(id);
    const panel = batch.locator('.mcp-members');
    await panel.locator('summary').click();
    await panel.getByRole('status').filter({ hasText: '密钥「Alpha」 · 已选 0 / ' + size + '。' }).waitFor();
    return panel;
  }
  async function changeGroup(page,name,mode) {
    const ui=mcpUi(page,button);
    const resource=await ui.sidebar(name,'分组');
    await click(resource,'编辑分组权限');
    const rule=page.getByRole('dialog',{name:'MCP 权限',exact:true});
    if (mode==='deny') await rule.getByLabel(/禁用此资源/).check();
    else await rule.getByLabel('读取预设').selectOption(mode);
    await click(rule,'预览并应用');
    await click(page.locator('.confirm-action'),'确认应用');
    await resource.getByText('MCP 权限已保存').waitFor();
    const rules=read("SELECT g.name,r.client,r.rule FROM agent_rules r JOIN agent_groups g ON r.resource=g.id WHERE r.kind='group'").filter(([group])=>group===name).map(([,client,rule])=>[client,rule]);
    if (!mode) assert.deepEqual(rules,[]);
    else {
      assert.equal(rules.length,1);
      assert.equal(rules[0][0],'');
      const saved=JSON.parse(rules[0][1]);
      assert.equal(mode==='deny'?saved.deny:saved.read,mode==='deny'?true:mode);
    }
    await ui.closeResource();
  }
  async function select(panel, query, count) {
    await panel.locator('.member-tools input').fill(query);
    await click(panel, '全选结果（' + count + '）');
  }
  async function preview(panel, action, targets, hidden = 0) {
    const before = snapshot();
    await panel.locator('[data-action=' + action + ']').click();
    const dialog = panel.page().locator('.confirm-action');
    await dialog.waitFor();
    const summary = await dialog.locator('#confirm-message').innerText();
    assert(summary.includes('已选 ' + targets.length + ' 个连接，将修改 ' + targets.length + ' 个。'), summary);
    if (hidden) assert(summary.includes('包含筛选隐藏的 ' + hidden + ' 个。'));
    const lines = (await dialog.locator('.confirm-sections p').textContent()).split('\n');
    assert.deepEqual(lines.map(line => line.split(' · ')[0]).sort(), [...targets].sort());
    assert(await button(dialog, '取消').evaluate(node => node === document.activeElement));
    assert.deepEqual(snapshot(), before);
    return dialog;
  }
  async function save(panel, action, targets, hidden = 0) {
    const excluded = () => policies().filter(([key, name]) => key !== active || !targets.includes(name));
    const untouched = excluded();
    const dialog = await preview(panel, action, targets, hidden);
    await click(dialog, '确认保存');
    await panel.getByText('已保存 ' + targets.length + ' 个连接的配置。', { exact: true }).waitFor();
    await panel.page().locator('.mc-resource .mc-connection:not([inert])').waitFor();
    await panel.locator('.member-tools input:enabled').waitFor();
    assert.deepEqual(excluded(), untouched);
    const selected = policies().filter(([key, name]) => key === active && targets.includes(name));
    assert.equal(selected.length, targets.length);
    for (const [, name, follows, json] of selected) {
      const policy = JSON.parse(json);
      assert.equal(follows, Number(action === 'follow'), name);
      if (follows) {
        assert.deepEqual(policy, {}, name + ' 跟随时不保存上级配置副本');
        continue;
      }
      assert.equal(policy.defaultAccess, { deny: 'deny', readOnly: 'query', copy: 'structure' }[action], name);
      assert.equal(policy.write, 'disabled');
    }
    assert(await button(panel, '清空选择').isDisabled());
  }
  async function verifyScattered(panel, size, all) {
    const numbers = size === 10 ? ['003', '009'] : ['003', '017', '042', '068', '099'];
    const targets = numbers.map(number => all[Number(number) - 1]);
    const search = panel.locator('.member-tools input');
    const box = panel.getByRole('checkbox');
    const hidden = targets.length - 1;
    const before = snapshot();
    for (const [index, number] of numbers.entries()) {
      await search.fill(number);
      await box.check();
      assert.equal(await panel.locator('.restore-list span').innerText(), targets[index]);
    }
    await click(await preview(panel, 'deny', targets, hidden), '取消');
    await search.fill(numbers[0]);
    assert(await box.isChecked());
    await box.uncheck();
    await panel.getByRole('status').filter({ hasText: '已选 ' + hidden + ' / ' + size + ' · 筛选隐藏 ' + hidden }).waitFor();
    await box.check();
    assert.deepEqual(snapshot(), before);
    await save(panel, 'deny', targets, hidden);
    const rows = policies().filter(([key, name]) => key === active && all.includes(name));
    assert.equal(rows.length, size);
    for (const [, name, , json] of rows) {
      assert.equal(JSON.parse(json).defaultAccess, targets.includes(name) ? 'deny' : 'query', name);
    }
    assert.deepEqual(grants(), before[1]);
    // 恢复全组只读基线，后续继续核对按名称全选和双窗口冲突。
    for (const number of numbers) {
      await search.fill(number);
      await box.check();
    }
    await save(panel, 'readOnly', targets, hidden);
    assert.deepEqual(grants(), before[1]);
    console.log('PASS', size, '连接逐次搜索、取消、重选、禁止及恢复只读', numbers.join(','));
  }
  async function grantField(page, name, key) {
    const ui=mcpUi(page,button);
    await ui.sidebar(name);
    const access=await ui.editGrant(name,key);
    await access.locator('fieldset:enabled').first().waitFor();
    await click(access, '查看 orders');
    await access.getByLabel('id', { exact: true }).check();
    await click(access, '查询数据');
    await access.locator('.confirm-name').check();
    await click(access, '预览并应用');
    await click(page.locator('.confirm-action'), '确认应用');
    await access.locator('.connection-feedback .success').waitFor();
    await click(access,'关闭 MCP 权限');
    await ui.closeResource();
    const row = grants().find(([client, profile]) => client === key && profile === name);
    assert(row);
    const {objects, write_grants} = JSON.parse(row[2]);
    assert.deepEqual(write_grants, [], '只读授权不应包含写入动作 ' + name);
    assert.equal(objects.length, 1);
    assert.deepEqual(objects[0].fields, ['id']);
    assert.equal(objects[0].query, true);
  }
  async function verifyAllConnections(page) {
    const ids = new Map(read('SELECT name,id FROM profiles'));
    const fixtures = sizes.flatMap(size => fixturesFor(size, members(size), ids));
    assert.equal(new Set(fixtures.map(f => f.id)).size, 110);
    await settingsFor(page, true);
    for (const key of clients.keys()) {
      for (const item of fixtures) await grantField(page, item.name, key);
      assert.deepEqual(await verifyReads(clients.get(key), fixtures, false), {visible:110, denied:0});
      console.log('PASS', key, '逐连接从桌面授权，110 个连接均仅读取到对应订单编号');
    }
    const unchanged = () => grants().filter(([client]) => client === 'Bravo');
    const baseline = unchanged();
    const panelSettings = await settingsFor(page);
    for (const size of sizes) {
      const panel = await openGroup(panelSettings, size);
      const exceptions = fixtures.filter(f => f.exception && members(size).includes(f.name));
      const names = exceptions.map(f => f.name);
      for (const name of names) {
        await panel.locator('.member-tools input').fill(name);
        await panel.getByRole('checkbox').check();
      }
      const before = snapshot();
      await click(await preview(panel, 'deny', names, names.length - 1), '取消');
      await panel.locator('[data-action=deny]:enabled').waitFor();
      assert.deepEqual(snapshot(), before);
      await save(panel, 'deny', names, names.length - 1);
      assert.deepEqual(unchanged(), baseline);
    }
    await mcpUi(panelSettings.page(), button).closeResource();
    assert.deepEqual(await verifyReads(clients.get(active), fixtures, true), {visible:103, denied:7});
    assert.deepEqual(await verifyReads(clients.get('Bravo'), fixtures, false), {visible:110, denied:0});
    assert.deepEqual(unchanged(), baseline);
    clients.clear();
    await finish(page);
    console.log('PASS Alpha 两组各 8、95 个实际可读，7 个例外隐藏并拒绝原目标，Bravo 110 个均可读');
  }
  await runDesktop('scale-init', async page => { await button(page.locator('.titlebar'), '设置').waitFor(); });
  seed(workspace, root);
  if (verifyAll) {
    return runDesktop('scale-reads', verifyAllConnections);
  }
  let saved;
  await runDesktop('scale', async page => {
    const settingsButton = button(page, '设置');
    const connection = button(page, '组外');
    await connection.click();
    const tree = page.getByRole('tree', { name:'组外 的对象' });
    await tree.focus();
    await page.keyboard.press('ArrowRight');
    const orders = tree.getByRole('treeitem').filter({ hasText:'orders' });
    await orders.waitFor();
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Enter');
    await tree.locator('[aria-selected=true]').filter({ hasText:'orders' }).waitFor();
    for (const theme of ['dark', 'light', 'system']) {
      await settingsButton.click();
      const preferences = page.locator('.settings');
      await click(preferences, '外观');
      await preferences.locator('#pref-theme').selectOption(theme);
      await preferences.locator('footer [role=status]').filter({ hasText: /^已保存$/ }).waitFor();
      if (theme !== 'system') {
        await page.waitForFunction(value => document.documentElement.dataset.theme === value, theme);
        for (const row of [preferences.locator('nav [aria-current=page]'), page.locator('.connection-row.active'), orders]) {
          assert(await row.evaluate(async element => {
            await Promise.allSettled(element.getAnimations().map(animation => animation.finished));
            const style = getComputedStyle(element);
            return style.backgroundColor !== 'rgba(0, 0, 0, 0)' && style.boxShadow === 'none' &&
              style.borderLeftWidth === style.borderRightWidth && style.borderLeftColor === style.borderRightColor &&
              ['::before','::after'].every(pseudo => getComputedStyle(element,pseudo).content === 'none');
          }), '选中行缺少底色或存在单侧指示条');
        }
      }
      await page.keyboard.press('Escape');
      await preferences.waitFor({ state:'hidden' });
      await page.locator('button[aria-label="设置"]:focus').waitFor();
    }
    await page.locator('.tab.selected button[aria-label^="关闭 "]').click();
    await page.locator('.tab.selected').waitFor({state:'detached'});
    await click(page.locator('.titlebar'), '新建查询');
    const editor = page.locator('.cm-content');
    await editor.click();
    await page.keyboard.insertText('SELECT 1');
    const close = page.locator('.tab.selected button[aria-label^="关闭 未保存"]');
    await close.click();
    const confirm = page.locator('.confirm-action');
    await confirm.locator('button:focus').filter({ hasText: '取消' }).waitFor();
    await page.keyboard.press('Escape');
    await confirm.waitFor({state:'hidden'});
    assert.equal(await editor.innerText(), 'SELECT 1');
    await close.click();
    await click(confirm, '确认关闭');
    await close.waitFor({state:'detached'});
    console.log('PASS 双主题选中样式、设置回焦、未保存查询与取消关闭');
    const settings = await settingsFor(page, true);
    let independent = 0;
    await checkSources(settings, independent);
    for (const size of sizes) {
      // 同一条共享规则同时限制两把密钥，恢复跟随后再核对精确授权。
      await changeGroup(page,group(size),'list');
      for (const call of clients.values()) {
        const {connections}=await call('list_connections');
        assert.equal(connections.length,size);
        assert(connections.every(p=>p.read==='list' && p.name.startsWith(group(size)+'-')));
      }
      await changeGroup(page,group(size),'');
      await checkSources(settings,independent);
      const panel = await openGroup(settings, size);
      const all = members(size);
      const few = all.slice(0, 5);
      await select(panel, '例外', 5);
      await panel.locator('.member-tools input').fill('普通');
      await panel.getByText(/筛选隐藏 5/).waitFor();
      const before = snapshot();
      await click(await preview(panel, 'deny', few, 5), '取消');
      await click(panel, '清空选择');
      assert.deepEqual(snapshot(), before);
      await select(panel, 'SQLITE', size);
      await save(panel, 'readOnly', all);
      await verifyScattered(panel, size, all);
      for (const call of clients.values()) assert.deepEqual((await call('list_connections')).connections, []);
      console.log('PASS', size, '连接只读策略未产生对象实授，两把密钥均无法列出连接');
      independent += size;
      await checkSources(settings, independent);
      await openGroup(settings, size);
      await select(panel, '例外', 5);
      let prior;
      if (size === 100) {
        const stale = await preview(panel, 'deny', few);
        await runDesktop('scale-concurrent', async other => {
          for (const key of [active, 'Bravo']) await grantField(other, few[0], key);
        });
        const latest = snapshot();
        await click(stale, '确认保存');
        await panel.getByRole('alert').filter({ hasText: '分组或授权已改变' }).waitFor();
        assert.deepEqual(snapshot(), latest);
        prior = await checkField(active, few[0]);
        assert.deepEqual(await checkField('Bravo', few[0]), prior);
        await click(panel, '清空选择');
        await select(panel, '例外', 5);
        console.log('PASS 双窗口授权变化使旧预览失效，整批未写入');
      }
      const retained = grants().filter(([key]) => key !== active);
      await save(panel, 'deny', few);
      assert.deepEqual(grants(), retained);
      if (prior) {
        assert.deepEqual((await clients.get(active)('list_connections')).connections, []);
        await clients.get(active)('read_records', { ...prior, fields: ['id'], limit: 1 }, 'denied');
        assert.deepEqual(await checkField('Bravo', few[0]), prior);
      }
      await select(panel, '例外', 5);
      await save(panel, 'copy', few);
      assert.deepEqual(grants(), retained);
      await select(panel, '例外', 5);
      await save(panel, 'follow', few);
      if (prior) {
        assert.deepEqual((await clients.get(active)('list_connections')).connections, []);
        await clients.get(active)('read_records', { ...prior, fields: ['id'], limit: 1 }, 'denied');
        assert.deepEqual(await checkField('Bravo', few[0]), prior);
        console.log('PASS HTTP 逐字段只读、整批禁止后原目标失效、代入跟随未恢复实授、另一密钥仍可读');
      }
      independent -= few.length;
      await checkSources(settings, independent);
      assert.deepEqual(grants(), retained);
      console.log('PASS', size, '连接全组选只读，筛选隐藏、清空、取消、5 个例外禁止、代入、跟随和双密钥隔离');
    }
    clients.clear();
    saved = snapshot();
  });
  await runDesktop('scale-reopen', async page => {
    const settings = await settingsFor(page);
    await checkSources(settings, 100);
    await checkSources(settings, 1,'Bravo');
    await checkSources(settings, 100);
    console.log('PASS 111 个连接的策略来源，重启后切换密钥分别显示 100 和 1 个独立配置');
    for (const size of sizes) {
      const panel = await openGroup(settings, size);
      await select(panel, '例外', 5);
      await panel.locator('[data-action=follow]').click();
      await panel.getByText('配置未变更').waitFor();
    }
    assert.deepEqual(snapshot(), saved);
    await mcpUi(settings.page(), button).closeResource();
  });
  console.log('PASS 重启重读两组例外，重复跟随未改策略、授权及审计');
  // 规模夹具直接建组。另从页面走一次建组、并发改名、连接归组和删除。
  await runDesktop('group-edit', async page => {
    const initial = grants();
    const groupDialog=page.getByRole('dialog',{name:'编辑分组',exact:true});
    async function editGroup(window,name) {
      await click(window,'分组 '+name+' · 更多操作');
      await click(window.locator('.sidebar-menu:popover-open'),'编辑分组');
      return window.getByRole('dialog',{name:'编辑分组',exact:true});
    }
    await click(page,'新建分组');
    const create=page.getByRole('dialog',{name:'新建分组',exact:true});
    await create.getByLabel('分组名称').fill('  新分析组  ');
    await click(create,'保存');
    await button(page,'分组 新分析组 · 更多操作').waitFor();
    const groups = () => read("SELECT id,name,revision FROM agent_groups WHERE name IN ('新分析组','并发改名','已核对组')");
    const [[id]] = groups();
    const copies = () => read(
      "SELECT c.name,s.follows_parent,s.settings FROM agent_scope_policies s JOIN agent_clients c ON c.id=s.client " +
      "JOIN agent_groups g ON g.id=s.scope_id WHERE s.scope_type='group' AND g.name='新分析组' ORDER BY c.name");
    assert.deepEqual(copies(), [], '新组应跟随上级，不创建各密钥的策略副本');
    assert.deepEqual(grants(), initial);
    await editGroup(page,'新分析组');
    const draft=groupDialog.getByLabel('分组名称');
    await draft.fill('已核对组');
    await runDesktop('group-rename', async other => {
      const second=await editGroup(other,'新分析组');
      await second.getByLabel('分组名称').fill('并发改名');
      await click(second,'保存');
      await second.waitFor({state:'detached'});
    });
    await draft.press('Enter');
    await groupDialog.getByRole('alert').filter({hasText:'分组已变更'}).waitFor();
    assert.deepEqual(groups(), [[id,'并发改名',1]]);
    assert.equal(await draft.inputValue(),'已核对组');
    await click(groupDialog,'取消');
    await editGroup(page,'并发改名');
    await draft.fill('已核对组');
    await click(groupDialog,'保存');
    await changeGroup(page,'已核对组','deny');
    await click(page,'连接 组外 · 更多操作');
    await click(page.locator('.sidebar-menu:popover-open'),'编辑连接');
    const editor=page.locator('.profile-dialog');
    await editor.locator('select[aria-describedby=mcp-group-hint]').selectOption(id);
    await click(editor,'保存');
    await click(page.locator('.confirm-action'),'保存连接');
    await editor.waitFor({state:'detached'});
    const membership = () => read("SELECT group_id FROM profiles WHERE name='组外'");
    assert.deepEqual(membership(), [[id]]);
    const assigned = policies().filter(([, name]) => name === '组外');
    assert.deepEqual(assigned, [], '归组不应创建连接独立策略');
    await editGroup(page,'已核对组');
    const dialog = page.locator('.confirm-action');
    await click(groupDialog,'删除分组');
    assert(await button(dialog, '取消').evaluate(node => node === document.activeElement));
    await click(dialog, '取消');
    assert.deepEqual(membership(), [[id]]);
    await click(groupDialog,'删除分组');
    await click(dialog, '删除分组');
    await groupDialog.waitFor({ state: 'detached' });
    assert.deepEqual(groups(), []);
    assert.deepEqual(membership(), [[null]]);
    assert.deepEqual(policies().filter(([, name]) => name === '组外'), assigned);
    assert.deepEqual(grants(), initial);
    await finish(page);
    console.log('PASS 归组不复制策略，删除默认聚焦取消，确认后移出成员且保留其他实授');
  });
}
