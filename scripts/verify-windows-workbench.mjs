// 本脚本的长会话仅支持调试包。Release 专项由 PowerShell 建立空白工作区映射，并在结束时移除映射。
import { createHash } from 'node:crypto';
import { lstatSync, readdirSync, realpathSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';
import { mcpUi, verifyFirstUse } from './verify-first-use.mjs';
import { execFileSync, spawn } from 'node:child_process';
import { once } from 'node:events';
import { createReadStream } from 'node:fs';
import { appendFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { createServer } from 'node:net';
import { basename, dirname, join, resolve } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { setTimeout as sleep } from 'node:timers/promises';

const program = resolve(process.argv[2] ?? 'target/debug/dbspoke.exe');
const rounds = Number(process.argv[3] ?? 3);
const catalogTables = process.env.DBSPOKE_TEST_CATALOG_TABLES;
const releaseGroup = ['--release-group-policy','--release-group-reads'].includes(process.argv[4]);
const groupReads = process.argv[4] === '--release-group-reads' ? '1' : process.env.DBSPOKE_TEST_GROUP_READS;
assert(groupReads === undefined || ['0', '1'].includes(groupReads), 'DBSPOKE_TEST_GROUP_READS 仅接受 0 或 1');
const groupScale = releaseGroup || groupReads === '1' || process.env.DBSPOKE_TEST_GROUP_SCALE === '1';
assert(catalogTables === undefined || (process.env.DBSPOKE_TEST_FIRST_USE === '1' && ['500', '1000'].includes(catalogTables)),
  '大目录只用于首次使用检查，表数请选择 500 或 1000');
assert(process.platform === 'win32' && basename(program) === 'dbspoke.exe' && existsSync(program),
  '请指定带内嵌前端的 Windows 调试版 dbspoke.exe');
assert(Number.isSafeInteger(rounds) && rounds > 0, '轮数须为正整数');
// Release 程序忽略测试工作区参数。要在启动前确认程序能使用隔离目录。
const marker = Buffer.from('DBSPOKE_TEST_WORKSPACE_DIR');
let previous = Buffer.alloc(0), isolated = false;
for await (const chunk of createReadStream(program)) {
  if (chunk.includes(marker) || Buffer.concat([previous, chunk.subarray(0, marker.length)]).includes(marker)) {
    isolated = true;
    break;
  }
  previous = chunk.subarray(1 - marker.length);
}
const releaseRecovery = process.argv[4] === '--release-recovery';
const releaseConcurrency = process.argv[4] === '--release-concurrency';
const releaseRetry = process.argv[4] === '--release-retry';
const releaseApproval = releaseRetry || releaseRecovery || releaseConcurrency || process.argv[4] === '--release-approval';
const releaseInspector = process.argv[4] === '--release-inspector';
const releaseFiles = process.argv[4] === '--release-files';
const releaseFirstUse = process.argv[4] === '--release-first-use';
const releaseTest = releaseApproval || releaseGroup || releaseInspector || releaseFiles || releaseFirstUse;
if (releaseTest) {
  assert(!isolated && process.argv.length === 9 && rounds === 1, '请通过 Release 隔离验收入口运行');
  const allowed = new Set(['DBSPOKE_TEST_PLAYWRIGHT']);
  if (releaseInspector) {
    assert(lstatSync(process.env.DBSPOKE_TEST_INSPECTOR_WEB).isFile(), '缺少 Inspector Web 入口');
    allowed.add('DBSPOKE_TEST_INSPECTOR_WEB');
  }
  assert(!Object.keys(process.env).some(key => /^DBSPOKE_(TEST_|MEMORY_|HEAP_)/i.test(key) && !allowed.has(key)),
    '请使用未开启其他测试模式的会话');
} else assert(isolated, '程序不支持隔离工作区，已停止测试');
const { chromium } = createRequire(import.meta.url)(process.env.DBSPOKE_TEST_PLAYWRIGHT || 'playwright');
if (!releaseTest) mkdirSync('target', { recursive: true });
const root = releaseTest ? resolve(process.argv[5]) : mkdtempSync(resolve('target/windows-stress-'));
const workspace = join(root, 'work', 'workspace.sqlite3');
function checkMapping() {
  const v1 = join(process.env.LOCALAPPDATA, 'com.dbspoke.desktop', 'v1');
  const work = join(root, 'work');
  assert.equal(dirname(root), fileURLToPath(new URL('../target', import.meta.url)));
  assert(/^windows-stress-[a-f0-9]{12}$/.test(basename(root)));
  assert.equal(resolve(process.argv[6]), v1);
  assert(lstatSync(v1).isSymbolicLink() && !lstatSync(work).isSymbolicLink());
  assert.equal(realpathSync.native(work), work);
  assert.equal(realpathSync.native(v1), work);
}
function checkTestProfiles() {
  checkMapping();
  const profiles = read('SELECT name,path,read_only FROM profiles ORDER BY name');
  assert.deepEqual(profiles.map(([name,path,ro]) => [name,realpathSync.native(path),ro]),
    names.map((name,index) => [name,join(root,name+'.db'),releaseInspector ? 1 : index]));
}
async function verifyReleasePair(firstLaunch, samples) {
  for (const [file, expected] of [[program, process.argv[7]], [join(dirname(program),'dbspoke-mcp.exe'), process.argv[8]]]) {
    assert(lstatSync(file).isFile() && /^[a-f0-9]{64}$/i.test(expected));
    const hash = createHash('sha256');
    for await (const chunk of createReadStream(file)) hash.update(chunk);
    assert.equal(hash.digest('hex'), expected.toLowerCase(), 'Release 文件摘要不符');
  }
  checkMapping();
  if (!firstLaunch) {
    assert(lstatSync(workspace).isFile() && realpathSync.native(workspace) === workspace);
    if (releaseConcurrency || releaseInspector) return checkTestProfiles();
    if (releaseFirstUse) {
      const profiles = read('SELECT name,path,read_only FROM profiles ORDER BY name');
      assert.equal(profiles.length,2);
      assert.equal(realpathSync.native(samples),samples);
      assert.equal(dirname(samples),dirname(root));
      assert(/^first-use-[a-z0-9_]+$/.test(basename(samples)));
      assert.deepEqual(profiles.map(([name,path,ro])=>[name,realpathSync.native(path),ro]),
        ['订单乙','订单甲'].map(name=>[name,join(samples,name+'.sqlite'),1]));
      return;
    }
    const profiles = read('SELECT name,path,read_only FROM profiles');
    assert.equal(profiles.length,111);
    for (const [name,path,readonly] of profiles) {
      assert.equal(readonly,1);
      assert.equal(basename(name),name);
      assert.equal(realpathSync.native(path),join(root,name+'.sqlite'));
    }
    return;
  }
  assert.deepEqual(readdirSync(root), ['work']);
  assert.deepEqual(readdirSync(join(root, 'work')), []);
}
const names = ['DemoA', 'DemoB'];
const tabCount = 16;
const rowCount = Number(process.env.DBSPOKE_TEST_ROWS ?? 5000);
assert([50, 5000].includes(rowCount), '结果量对照请选择每次 50 或 5000 行');
const checkMarkers = process.env.DBSPOKE_HEAP_MARKERS === '1';
const largeSqlCatalog = process.env.DBSPOKE_TEST_SQL_CATALOG === '1';
// 开发版只允许项目配置的本机地址。默认继续验证随包前端。
const expectedPage = process.env.DBSPOKE_TEST_LOCAL_UI === '1'
  ? 'http://127.0.0.1:1420/**' : 'http://tauri.localhost/**';
const control = process.env.DBSPOKE_MEMORY_CONTROL || '';
assert(['', 'attached', 'detached'].includes(control), '内存对照模式可选择 attached 或 detached');
const checkMemory = !!control || process.env.DBSPOKE_PROCESS_MEMORY === '1';
const checkUia = process.env.DBSPOKE_TEST_UIA === '1';
const uia = resolve('target/verify-windows-uia.exe');
const timings = { settings: [], sidebar: [], switchTab: [], feedback: [], firstRows: [], query: [] };
console.log('测试目录', root);

function verifyDescription(app, mode) {
  if (!checkUia) return;
  execFileSync(uia, [String(app.pid), String(mode)], { windowsHide: true, timeout: 10000 });
  console.log('PASS Windows UI Automation FullDescription', mode);
}

function read(sql) {
  // UI 保存时短暂占用工作区，只读核对允许等本次事务结束。
  const db = new DatabaseSync(workspace, { readOnly: true, timeout: 3000 });
  try { return db.prepare(sql).all().map(row => Object.values(row)); }
  finally { db.close(); }
}

function fixture(name) {
  const path = join(root, name + '.db');
  const db = new DatabaseSync(path);
  try {
    db.exec('CREATE TABLE orders(id INTEGER PRIMARY KEY, note TEXT, status TEXT)');
    if (largeSqlCatalog) {
      db.exec('BEGIN');
      for (let n = 0; n < 100; n++) {
        const fields = Array.from({length:200}, (_, i) => name + '_field_' + n + '_' + i + ' TEXT');
        db.exec('CREATE TABLE extra' + n + '(' + fields.join(',') + ')');
      }
      db.exec('COMMIT');
    }
    if (mcp) {
      db.exec('CREATE TABLE customers(id INTEGER PRIMARY KEY, phone TEXT, staff_no TEXT, note TEXT)');
    }
    db.prepare(`WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < ?)
      INSERT INTO orders SELECT i, ? || i || ?, CASE WHEN i % 3 = 0 THEN '已确认' ELSE '待处理' END FROM s`)
      .run(rowCount, name + '/', '/' + '测试文本'.repeat(16));
    return path;
  } finally { db.close(); }
}

async function connect(app, webview) {
  // WebView2 自行分配调试端口，仅读取新用户目录内的端点。
  const portFile = join(webview, 'EBWebView', 'DevToolsActivePort');
  for (let i = 0; i < 200; i++) {
    assert.equal(app.exitCode, null, '桌面程序提前退出');
    if (existsSync(workspace) && existsSync(portFile)) {
      const [port, endpoint] = readFileSync(portFile, 'utf8').trim().split(/\r?\n/);
      if (/^\d+$/.test(port) && /^\/devtools\/browser\/[\da-f-]+$/i.test(endpoint)) {
        return chromium.connectOverCDP(`ws://127.0.0.1:${port}${endpoint}`, { timeout: 8000 });
      }
    }
    await sleep(100);
  }
  throw Error('未检测到隔离工作区或 WebView2，请检查调试版本和运行环境');
}

const button = (scope, name) => scope.getByRole('button', { name, exact: true });
async function verifyFiles(page, app) {
  const click = name => button(page,name).click();
  const shot = name => page.screenshot({path:join(root,name+'.png')});
  const choose = operation => {
    console.log('系统文件窗口', operation);
    execFileSync('python', ['-X','utf8',fileURLToPath(new URL('./verify-windows-files.py', import.meta.url)),String(app.pid),operation],
      {cwd:root,windowsHide:true,timeout:21000,encoding:'utf8'});
  };
  const sample = join(root,'sample.sqlite');
  function query(sql) {
    const db = new DatabaseSync(sample,{readOnly:true});
    try {return db.prepare(sql).all().map(row => Object.values(row));} finally {db.close();}
  }
  assert.deepEqual(read('SELECT count(*) FROM profiles'),[[0]]);
  await page.locator('.welcome-learn button:enabled').first().waitFor();
  await shot('welcome');
  await page.locator('.welcome-learn button').first().click(); choose('create');
  const profile = page.locator('.profile-dialog[open]');
  assert.equal(await profile.locator('#database-path').inputValue(),sample);
  assert.deepEqual(query('SELECT COUNT(*) FROM order_details'),[[120]]);
  await click('测试连接'); await profile.getByText('连接成功').waitFor(); await click('保存');
  const editor = page.locator('.cm-content');
  const sql = 'SELECT * FROM order_details ORDER BY id LIMIT 20;';
  assert.equal(await editor.textContent(),sql);
  await page.keyboard.press('Control+s'); choose('cancel');
  await page.locator('.file-state').filter({hasText:'未保存'}).waitFor();
  await page.keyboard.press('Control+s'); choose('save');
  await page.locator('.file-state').filter({hasText:'已保存'}).waitFor();
  assert.equal(readFileSync(join(root,'订单.sql'),'utf8'),sql);
  await page.keyboard.press('Control+o'); choose('open');
  await page.locator('.tab:nth-child(2).selected').waitFor();
  assert.match(await page.locator('.tab.selected').innerText(), /订单\.sql \(2\)/);
  assert.equal(await page.locator('.file-state').innerText(),'订单.sql');
  assert.equal(await editor.textContent(),sql);
  assert.deepEqual(read('SELECT count(*) FROM query_history'),[[0]]);
  await click('运行当前语句'); await page.locator('.data-row').first().waitFor();
  const grid = page.getByRole('grid', { name: '查询结果表格' });
  await page.getByText('已加载 20 行，显示 7 列', {exact:true}).waitFor({state:'attached'});
  assert.equal(await grid.evaluate(node => document.getElementById(node.getAttribute('aria-describedby')).textContent), '已加载 20 行，显示 7 列');
  await click('最大化结果区'); await click('本地筛选和显示列');
  await page.getByLabel('筛选已加载的可见列').fill('已支付');
  await page.locator('.column-checks input').nth(1).uncheck();
  const sort = page.locator('.sort-header').first(); await sort.click(); await sort.click();
  assert.equal(await grid.evaluate(node => document.getElementById(node.getAttribute('aria-describedby')).textContent),
    '已加载 20 行，筛选后 7 行，显示 6 列，隐藏 1 列，本地排序');
  await click('导出当前结果为 CSV');
  const dialog = page.locator('.export-dialog[open]');
  assert.match(await dialog.innerText(), /7 行 × 6 列/);
  assert(await dialog.getByRole('radio').first().isChecked()); await shot('export');
  await click('选择保存位置'); choose('csv'); await page.getByText('已导出可见结果',{exact:false}).waitFor();
  const csv = readFileSync(join(root,'visible.csv'),'utf8').trimEnd().split(/\r?\n/);
  assert.equal(csv[0],'id,product,quantity,amount,status,note');
  assert.deepEqual(csv.slice(1).map(line=>Number(line.split(',')[0])),[19,16,13,10,7,4,1]);
  await click('还原结果区'); await shot('sql');
  const tree = page.getByRole('tree'); await tree.press('ArrowRight');
  await tree.getByText('orders',{exact:true}).click();
  const field = page.getByLabel('status，第 2 行',{exact:true}); await field.waitFor();
  const original = await field.inputValue();
  const filter = page.getByLabel('筛选本页原始值');
  await filter.fill(original);
  const byId = page.locator('.table-view .sort-header').first(); await byId.click(); await byId.click();
  await field.fill('测试变更'); await filter.fill('不匹配的筛选条件');
  await page.locator('.table-footer').filter({hasText:'1 行已被筛选隐藏'}).waitFor();
  await click('预览变更');
  assert.match(await page.locator('.change-dialog').innerText(),/筛选隐藏的 1 行/);
  await shot('changes');
  assert.deepEqual(query('SELECT status FROM orders WHERE id=2'),[[original]]);
  await click('撤销 status 的变更'); await filter.fill(original); assert.equal(await field.inputValue(),original);
  await field.fill('已核实'); await click('预览变更'); await click('提交变更');
  await page.locator('.change-dialog').waitFor({state:'detached'});
  assert.deepEqual(query("SELECT id FROM orders WHERE status='已核实'"),[[2]]);
  assert.deepEqual(read('SELECT status,returned_rows FROM query_history'),[['completed',20]]);
  await click('设置'); await click('外观'); await page.locator('#pref-uiFontSize').selectOption('16'); await click('完成');
  await sleep(300);
  assert.equal(JSON.parse(read('SELECT preferences FROM workspace_settings')[0][0]).uiFontSize,16);
  await shot('table');
  await click('查询历史');
  const history = page.locator('.workbench > .history-dialog[open]');
  for (const close of ['Escape', '关闭']) {
    await click('管理历史');
    const row = history.locator('tbody tr');
    await row.waitFor();
    assert.equal(await row.locator('td').last().textContent(), '20');
    assert.equal(await history.evaluate(node => getComputedStyle(node).getPropertyValue('--ui-font').trim()), '16px');
    assert(!(await history.innerText()).includes(sql));
    if (close === 'Escape') await page.keyboard.press('Escape');
    else await button(history, close).click();
    await history.waitFor({state:'detached'});
    await page.locator('[data-settings-entry="history"]:focus').waitFor();
  }
  await click('完成');
  assert.deepEqual(read('SELECT status,returned_rows FROM query_history'),[['completed',20]]);
  console.log('PASS 查询历史按需打开和重开、摘要、字号、Esc 与关闭按钮返回焦点');
}
async function prepare(page, samples) {
  assert.deepEqual(read('SELECT count(*) FROM profiles'), [[0]]);
  assert.equal(await page.locator('.connection-row').count(), 0);
  await button(page, '关于 DBSpoke').click();
  const info = page.locator('.runtime-info');
  await info.filter({ hasText: /DBSpoke \d+\./ }).waitFor();
  console.log(await info.innerText());
  if (!samples) {
    await button(page, '外观').click();
    await page.locator('#pref-theme').selectOption('dark');
    await page.locator('#pref-density').selectOption('comfortable');
  }
  await button(page, '完成').click();
  for (const name of samples ? ['订单甲', '订单乙'] : names) {
    await button(page.locator('.titlebar'), '新建连接').click();
    const form = page.locator('.profile-dialog[open]');
    await button(form, 'SQLite').click();
    await form.getByLabel('连接名称').fill(name);
    await form.getByLabel('数据库文件').fill(samples ? join(samples, name + '.sqlite') : fixture(name));
    if (writeCheck && name === 'DemoA') await form.getByLabel('环境',{exact:true}).fill('PROD');
    await form.getByLabel('只读连接').setChecked(!writeCheck || name !== 'DemoA');
    await button(form, '测试连接').click();
    await form.getByText('连接成功').waitFor();
    await button(form, '保存').click();
    await form.waitFor({ state: 'detached' });
  }
  assert.deepEqual(read('SELECT count(*), sum(read_only) FROM profiles'), [[2, writeCheck ? 1 : 2]]);
}

// 在本次临时工作区内通过界面操作两个密钥。可选的图形客户端只在内存中使用合成密钥，不截取签发窗口。
async function verifyMcp(page, app) {
  const ui = mcpUi(page, button);
  const { settings, config } = ui;
  const editor = page.locator('.profile-dialog');
  const access = page.locator('.agent-dialog');
  const confirm = page.locator('.confirm-action');
  const click = (scope, name) => button(scope, name).click();
  const policy = () => JSON.parse(read('SELECT settings FROM agent_policy')[0][0]);
  function connectionRule(key, connection) {
    const rows = read(`SELECT c.name, p.scope_id, p.follows_parent, p.settings FROM agent_scope_policies p
      JOIN agent_clients c ON c.id=p.client WHERE p.scope_type='connection'`);
    const row = rows.find(([name,id]) => name === key && id === connection);
    assert(row, '应已保存当前密钥的连接策略');
    return row[2] ? 'follow' : JSON.parse(row[3]).defaultAccess;
  }
  const grants = () => read(`SELECT name,connection,scope FROM agent_grants g
    JOIN agent_clients c ON c.id=g.client ORDER BY c.name, connection`)
    .map(([name,id,scope]) => ({name,id,...JSON.parse(scope)}));
  const { DemoA, DemoB } = Object.fromEntries(read('SELECT name,id FROM profiles'));
  let guiFixture;
  const focused = locator => page.waitForFunction(node => node === document.activeElement, locator);
  async function issue(name) {
    await ui.create(name);
    const token = await ui.reveal();
    if (name === 'Alpha') {
      const address = await config.getByLabel('接入接口', {exact:true}).inputValue();
      assert.match(address, /^http:\/\/127\.0\.0\.1:\d+\/mcp$/);
      if (process.env.DBSPOKE_TEST_INSPECTOR_WEB) guiFixture = {address, token};
    } else {
      await click(config, 'stdio');
      assert.equal(await config.getByLabel('stdio 命令', {exact:true}).inputValue(), join(dirname(program),'dbspoke-mcp.exe'));
      assert.equal(await config.getByLabel('环境变量', {exact:true}).inputValue(), 'DBSPOKE_AGENT_TOKEN');
    }
    assert(await ui.reveal() === token, '切换接入方式或再次显示时密钥改变');
    assert.equal(grants().length, 0);
  }
  async function advanced() {
    const panel = access.locator('.grant-limits');
    if (!await panel.evaluate(node => node.open)) await panel.locator('summary').click();
  }
  async function selectKey(name) {
    const id = Object.fromEntries(read('SELECT name,id FROM agent_clients'))[name];
    assert(id);
    const selector = access.getByLabel('授权密钥');
    if (await selector.inputValue() !== id) await selector.selectOption(id);
    await access.locator('fieldset:enabled').first().waitFor();
    assert.equal(await selector.inputValue(),id);
  }
  async function open(name) {
    await click(page,'编辑连接 '+name);
    await editor.locator('#connection-name').fill('changed');
    assert(await button(editor,'MCP 权限').isDisabled());
    await editor.locator('#connection-name').fill(name);
    await click(editor,'MCP 权限');
    await access.getByRole('heading',{name:name+' · 精确授权',exact:true}).waitFor();
    await access.locator('form').waitFor();
    await selectKey('Alpha');
  }
  async function back() {
    await click(access,'返回');
    await access.waitFor({state:'detached'});
    await focused(await button(editor,'MCP 权限').elementHandle());
    await click(editor,'关闭');
  }
  async function choose() {
    await click(access,'查看 orders');
    await access.locator('.agent-columns input').first().waitFor();
  }
  async function apply(message) {
    await click(access,'预览并应用');
    await confirm.getByText(message,{exact:false}).filter({visible:true}).first().waitFor();
    await focused(await button(confirm,'取消').elementHandle());
    await click(confirm,'确认应用');
    await access.locator('.connection-feedback .success').waitFor();
    await access.locator('fieldset:enabled').waitFor();
  }
  await ui.openSettings();
  await settings.getByRole('switch',{name:'本机 HTTP 服务',checked:false}).click();
  await click(settings,'检测服务');
  await settings.getByText('接口检测通过',{exact:true}).waitFor();
  await page.screenshot({path:join(root,'mcp-settings.png')});
  const port = settings.getByLabel('本机端口', {exact:true});
  const terms = settings.getByLabel('附加高风险词');
  const actual = await port.inputValue();
  const occupied = createServer(socket => socket.destroy());
  occupied.listen(0,'127.0.0.1');
  await once(occupied,'listening');
  try {
    const conflict = String(occupied.address().port);
    await port.fill(conflict);
    await settings.getByText('批量恢复与敏感字段',{exact:true}).click();
    await terms.fill('draft_field');
    await ui.go('密钥');
    await click(ui.area, '创建密钥');
    const draft = page.getByRole('dialog', { name: '创建密钥', exact: true });
    await draft.getByLabel('密钥名称').fill('Draft');
    await click(draft,'1 天');
    const expiry = await draft.getByLabel('密钥到期时间').inputValue();
    assert(Date.parse(expiry) > Date.now());
    await click(draft,'取消');
    await focused(await button(confirm,'取消').elementHandle());
    await click(confirm,'取消');
    assert.equal(await draft.getByLabel('密钥名称').inputValue(),'Draft');
    assert.equal(await draft.getByLabel('密钥到期时间').inputValue(),expiry);
    await click(draft,'取消');
    await click(confirm,'放弃更改');
    await ui.go('返回工作台');
    await focused(await button(confirm,'取消').elementHandle());
    assert.match(await confirm.innerText(), /端口、敏感词/);
    await click(confirm,'取消');
    await ui.go('设置');
    await terms.waitFor();
    assert.equal(await terms.inputValue(),'draft_field');
    assert.equal(await port.inputValue(),conflict);
    await click(settings,'应用端口'); await click(confirm,'更换端口');
    await settings.locator('.service-line [role=alert]').filter({hasText:/端口/}).waitFor();
    assert.equal(await port.inputValue(),conflict);
    assert.deepEqual(read('SELECT enabled, port FROM agent_http'),[[1,Number(actual)]]);
    await click(settings,'检测服务');
    await settings.getByText('接口检测通过',{exact:true}).waitFor();
    assert.equal(await port.inputValue(),conflict);
    await click(settings,'还原端口');
    assert.equal(await port.inputValue(),actual);
    await ui.go('返回工作台'); await click(confirm,'放弃草稿');
    await ui.area.waitFor({state:'detached'});
    assert.deepEqual(read('SELECT count(*) FROM agent_clients'), [[0]]);
    assert.deepEqual(policy().sensitiveTerms ?? [],[]);
    await ui.openSettings();
    await settings.getByText('批量恢复与敏感字段',{exact:true}).click();
    assert.equal(await terms.inputValue(),'');
    assert.equal(await port.inputValue(),actual);
    console.log('PASS 创建取消、设置草稿跨页、取消退出、端口冲突后自检、还原和放弃均未误写');
  } finally { occupied.close(); }
  await issue('Alpha');
  await issue('Bravo');
  await ui.go('密钥');
  assert.deepEqual(await ui.area.locator('.mc-name bdi').allTextContents(), ['Alpha','Bravo']);
  assert.equal(await ui.area.locator('input[type=password]').count(),0);
  assert.deepEqual(read('SELECT count(*) FROM agent_credentials WHERE length(token_hash)=32'),[[2]]);
  await ui.close();
  console.log('PASS 接口和两个空授权密钥');

  await open('DemoA');
  // 仅锁住本次临时订单夹具，模拟预览后数据源暂不可读。策略版本保持不变。
  const originalPolicy = read('SELECT revision,settings FROM agent_policy');
  // 保持实际窗口大小，临时切换 WebView 内容区，验证单栏焦点和键盘操作。
  const viewport = await page.evaluate(() => ({ width: innerWidth, height: innerHeight }));
  await page.setViewportSize({width:740, height:480});
  try {
    const orders = button(access,'查看 orders');
    await orders.focus();
    await page.keyboard.press('Enter');
    const search = access.getByLabel('搜索字段',{exact:true});
    await search.waitFor();
    await focused(await access.locator('.field-heading strong').elementHandle());
    await page.keyboard.press('Tab');
    await focused(await search.elementHandle());
    await page.keyboard.insertText('note');
    await page.keyboard.press('Enter');
    await access.locator('.agent-columns input[aria-label=note]').waitFor();
    assert.equal(await access.locator('.agent-columns input').count(),1);
    assert.equal(await confirm.count(),0);
    await search.fill('');
    await button(access,'对象').press('Enter');
    await orders.press('Enter');
    await focused(await access.locator('.field-heading strong').elementHandle());
  } finally { await page.setViewportSize(viewport); }
  await choose();
  await focused(await button(access,'查看 orders').elementHandle());
  assert.equal(await access.locator('.agent-columns input:checked').count(),0);
  assert.equal(grants().length,0);
  console.log('PASS 740×480 单栏键盘进入、字段搜索和对象往返，恢复宽窗后焦点留在对象上');
  await access.getByLabel('id',{exact:true}).check();
  await click(access,'查询数据');
  await access.locator('.confirm-name').check();
  await click(access,'预览并应用');
  await confirm.getByText('orders · id · 只读查询',{exact:false}).first().waitFor();
  const blocked = new DatabaseSync(join(root,'DemoA.db'),{timeout:3000});
  const retry = button(access,'重新读取');
  try {
    blocked.exec('BEGIN EXCLUSIVE');
    await click(confirm,'确认应用');
    await retry.waitFor();
  } finally { blocked.close(); }
  assert.deepEqual(read('SELECT revision,settings FROM agent_policy'),originalPolicy);
  assert.equal(grants().length,0);
  await retry.click(); await click(confirm,'取消');
  assert(await retry.isEnabled());
  assert(await access.getByLabel('id',{exact:true}).isChecked());
  await retry.click(); await click(confirm,'放弃草稿');
  await advanced();
  await access.locator('[data-rule=follow][aria-pressed=true]').waitFor();
  await access.getByText('授权草稿 · 0 个对象 · 0 个字段',{exact:true}).waitFor();
  assert.equal(await access.locator('.confirm-name').count(),0);
  assert.deepEqual(read('SELECT revision,settings FROM agent_policy'),originalPolicy);
  assert.equal(grants().length,0);
  console.log('PASS SQLite 暂时不可读时提交失败，取消重读可继续编辑，确认重读后清空同版本草稿');
  await choose();
  await access.getByLabel('id',{exact:true}).check();
  await click(access,'查询数据');
  assert(await access.locator('.scope-query').isChecked());
  assert(!await access.getByLabel('note',{exact:true}).isChecked());
  assert(await button(access,'预览并应用').isDisabled());
  await click(access,'前往确认按名称授权');
  await focused(await access.locator('.confirm-name').elementHandle());
  assert(!await access.locator('.confirm-name').isChecked());
  assert.equal(grants().length,0);
  await access.locator('.confirm-name').check();
  await access.locator('.tree-summary').getByText('已选 1 个对象',{exact:true}).waitFor();
  assert.equal(await access.locator('.tree-group small').innerText(),'已保存 0 / 2');
  assert.equal(await access.locator('.tree-object small').innerText(),'草稿 · 查询 · 1 个字段');
  assert.equal(await access.locator('.draft-count').innerText(),'授权草稿 · 1 个对象 · 1 个字段');
  await page.screenshot({path:join(root,'mcp-access.png')});
  await apply('orders · id · 只读查询');
  await access.getByText('已保存 · 查询 · 1 个字段',{exact:true}).waitFor();
  assert.equal(await access.locator('.tree-group small').innerText(),'已保存 1 / 2');
  assert.equal(connectionRule('Alpha',DemoA),'query');
  assert.equal(grants()[0].id,DemoA);
  assert.deepEqual(grants()[0].objects[0].fields,['id']);
  let checkRevoked;
  if(guiFixture){
    const {verifyInspectorWeb}=await import('./verify-inspector-web.mjs');
    await verifyInspectorWeb(chromium,process.env.DBSPOKE_TEST_INSPECTOR_WEB,guiFixture.address,guiFixture.token);
    assert.deepEqual(read('SELECT operation,succeeded,connection FROM agent_audit'), [['list_connections',1,null]]);
    // 同一把测试密钥继续用 HTTP 核验范围。图形客户端只执行上面的一次连接枚举。
    const {httpClient}=await import('./verify-first-use.mjs');
    const call = httpClient(guiFixture.address, guiFixture.token);
    guiFixture=undefined;
    const target = { connection: DemoA, object: 'orders' };
    const request = { ...target, fields: ['id'], limit: 1, sort: [{field:'id'}] };
    const {fields} = await call('describe_object', target);
    assert.deepEqual(fields.map(field => field.name), ['id']);
    const {rows} = await call('read_records', request);
    assert.deepEqual(rows.map(row => row.map(cell => String(cell.value))), [['1']]);
    await call('read_records', {...request,fields:['note']}, 'denied');
    await call('read_records', {...request,connection:DemoB}, 'denied');
    checkRevoked = async () => {
      assert.deepEqual((await call('list_connections')).connections, []);
      await call('read_records', request, 'denied');
      console.log('PASS 同一密钥 HTTP 仅可读 DemoA 的 orders.id，撤销后连接列表为空且原读取请求被拒绝');
    };
  }
  await selectKey('Bravo');
  await click(access,'查询数据');
  await choose();
  assert.equal(await access.locator('.agent-columns input:checked').count(),0);
  await click(access,'全选并查询');
  await access.locator('.confirm-name').check();
  await apply('id、note、status');
  assert.equal(grants().length,2);
  assert.equal(grants()[1].name,'Bravo');
  assert.equal(grants()[1].objects[0].fields.length,3);
  const beforeRestriction = grants();
  await click(access,'查看结构');
  await click(access,'预览并应用');
  const affected = confirm.locator('details').filter({hasText:'受影响的密钥与连接'});
  await affected.waitFor();
  assert.match(await affected.innerText(),/密钥「Bravo」在连接「DemoA」将失去记录读取权限/);
  assert.doesNotMatch(await affected.innerText(),/Alpha/);
  await click(confirm,'取消');
  assert(grants().every(g=>g.objects[0].query));
  await apply('将失去记录读取权限');
  assert.deepEqual(grants(),beforeRestriction);
  assert.equal(connectionRule('Bravo',DemoA),'structure');
  await click(access,'查询数据');
  await apply('不新增对象或字段授权');
  assert.deepEqual(grants(),beforeRestriction);
  assert.equal(connectionRule('Bravo',DemoA),'query');
  await back();
  console.log('PASS 只读范围、按名确认、切换密钥、取消、临时收紧与放宽保留两把密钥的精确清单');

  // 从设置返回同一工作区，双向核对已保存的字段，而不是只检查策略上限。
  await click(page.locator('.titlebar'), '设置');
  await click(page.locator('.settings nav'), 'MCP 管理');
  await ui.go('数据库权限');
  const tree = ui.area.locator('.mc-tree');
  await tree.getByText('DemoB', { exact:true }).click();
  await ui.area.getByText('暂无密钥配置精确清单', { exact:false }).waitFor();
  await tree.getByText('DemoA', { exact:true }).click();
  const rows = ui.area.locator('.mc-grant-row');
  await rows.nth(1).waitFor();
  assert.equal(await rows.count(),2);
  for (const [key, count, level] of [['Alpha',1,'查询数据'],['Bravo',3,'查询数据']]) {
    const row = rows.filter({hasText:key});
    await row.getByText(`1 个对象 · ${count} 个字段`, { exact:true }).waitFor();
    await row.locator('bdi').click();
    const detail = page.getByRole('dialog', {name:'权限详情'});
    await detail.getByText(`orders · ${level}`, {exact:true}).click();
    await detail.getByText(count === 1 ? 'id' : 'id、note、status', {exact:true}).waitFor();
    await click(detail, '关闭权限详情');
  }
  await ui.select('Alpha');
  assert.equal(await rows.count(),1);
  await rows.getByText('DemoA',{exact:true}).waitFor();
  await rows.getByText('1 个对象 · 1 个字段',{exact:true}).waitFor();
  await ui.close();
  console.log('PASS 设置入口、按连接反查两把密钥、按密钥反查连接和已保存的字段范围');

  await open('DemoB');
  await click(access,'查询数据');
  await choose();
  await access.getByLabel('id',{exact:true}).check();
  assert(await access.locator('.scope-query').isChecked());
  await access.locator('.confirm-name').check();
  await apply('只读查询');
  assert.equal(grants().length,3);
  await advanced();
  await click(access,'代入精确配置');
  await apply('将失去记录读取权限');
  assert.equal(connectionRule('Alpha',DemoB),'structure');
  await back();
  await open('DemoB');
  await advanced();
  await click(access,'跟随上级');
  const beforeFollow = grants();
  await apply('跟随上级');
  assert.deepEqual(grants(),beforeFollow);
  assert.equal(connectionRule('Alpha',DemoB),'follow');
  await click(access,'禁止访问');
  await apply('对象授权将被撤销');
  assert.equal(grants().length,2);
  assert(grants().every(g=>g.id===DemoA));
  assert.equal(connectionRule('Alpha',DemoB),'deny');
  await back();
  await open('DemoA');
  const bravoGrant = grants().find(g => g.name === 'Bravo');
  assert(bravoGrant);
  await click(access,'禁止访问');
  await apply('密钥「Alpha」在连接「DemoA」的对象授权将被撤销');
  assert.deepEqual(grants(),[bravoGrant]);
  await checkRevoked?.();
  await selectKey('Bravo');
  await click(access,'禁止访问');
  await apply('密钥「Bravo」在连接「DemoA」的对象授权将被撤销');
  assert.equal(grants().length,0);
  await back();
  console.log('PASS 代入与跟随、连接隔离、分别撤销两个密钥的授权');

  // 在真实 SQLite 元数据上验证附加词和跨表排除，模板不应自动选中任何字段。
  await ui.openSettings();
  await settings.getByText('批量恢复与敏感字段',{exact:true}).click();
  await settings.getByLabel('附加高风险词').fill('staff_no，staff_no');
  await click(settings,'保存敏感词');
  await click(confirm,'确认应用');
  await settings.getByText('全局设置已保存').waitFor();
  assert.deepEqual(policy().sensitiveTerms,['staff_no']);
  await ui.close();
  await open('DemoA');
  await click(access,'查询数据');
  await advanced();
  const start = Math.floor(Date.now()/1000);
  await click(access,'临时排查 · 1 小时 / 10 行');
  await access.getByLabel('每页数据量（KiB）').fill('8');
  await access.getByLabel('读取超时（秒）').fill('4');
  await access.getByLabel('保存为模板').fill('对账');
  await click(access,'保存模板');
  await access.getByText(/已添加模板/).waitFor();
  const template = () => JSON.parse(read('SELECT preferences FROM workspace_settings')[0][0]).grantTemplates;
  assert.equal(template().length,1);
  assert.deepEqual(Object.keys(template()[0]).sort(),['durationSeconds','name','pageKib','pageLimit','timeoutSeconds']);
  await access.getByLabel('每页数据量（KiB）').fill('80');
  await click(access,'填入草稿');
  assert.equal(await access.getByLabel('每页数据量（KiB）').inputValue(),'8');
  assert.equal(grants().length,0);
  assert.equal(await access.locator('.draft-count').innerText(),'授权草稿 · 0 个对象 · 0 个字段');
  for (const name of ['orders','customers']) await access.getByLabel('勾选 '+name,{exact:true}).click();
  await access.getByText(/已跳过 2 个敏感字段/).waitFor();
  await access.locator('.tree-summary').getByText('已选 2 个对象',{exact:true}).waitFor();
  assert.equal(await access.locator('.draft-count').innerText(),'授权草稿 · 2 个对象 · 5 个字段');
  assert.equal(grants().length,0);
  await click(access,'查看 customers');
  for (const field of ['phone','staff_no']) {
    const checkbox = access.getByRole('checkbox',{name:field,exact:true});
    assert.equal(await checkbox.evaluate(node => document.getElementById(node.getAttribute('aria-describedby'))?.textContent), 'TEXT · 高风险');
    assert.equal(await checkbox.isChecked(),false);
  }
  verifyDescription(app, 'fields');
  await access.locator('.agent-exclude summary').click();
  await access.getByLabel('跨表排除字段名').fill('note');
  await click(access,'跨表排除');
  await access.locator('.confirm-name').check();
  await click(access,'预览并应用');
  await confirm.getByText(/每页最多 10 行/).first().waitFor();
  await click(confirm,'取消');
  assert.equal(grants().length,0);
  await apply('每页最多 10 行');
  const [temporary] = grants();
  assert.equal(temporary.page_limit,10);
  assert.equal(temporary.page_kib,8);
  assert.equal(temporary.timeout_seconds,4);
  assert(temporary.expires_at >= start+template()[0].durationSeconds && temporary.expires_at <= Math.floor(Date.now()/1000)+3600);
  assert.deepEqual(Object.fromEntries(temporary.objects.map(o=>[o.name,o.fields])),{customers:['id'],orders:['id','status']});
  assert(temporary.objects.every(o=>o.query));
  await advanced();
  await click(access,'一周报表 · 7 天 / 100 行');
  assert.equal(await access.getByLabel('每页最多返回行数').inputValue(),'10');
  assert.equal(await access.getByLabel('每页数据量（KiB）').inputValue(),'8');
  assert.equal(await access.getByLabel('读取超时（秒）').inputValue(),'4');
  await click(access,'删除模板');await click(confirm,'删除模板');
  await access.getByText(/模板已删除/).waitFor();
  assert.equal(template().length,0);
  assert.equal(Date.parse(await access.getByLabel('本连接到期时间').inputValue())/1000,temporary.expires_at);
  await back();
  await open('DemoA');
  await advanced();
  await click(access,'跟随上级');
  await click(access,'预览并应用');
  await confirm.getByText(/DemoA.*跟随上级/).first().waitFor();
  await click(confirm,'取消');
  assert.deepEqual(grants(),[temporary]);
  assert.equal(connectionRule('Alpha',DemoA),'query');
  await apply('将失去记录读取权限');
  assert.equal(connectionRule('Alpha',DemoA),'follow');
  assert.equal(connectionRule('Bravo',DemoA),'deny');
  assert.deepEqual(grants(),[temporary]);
  await click(access,'禁止访问');
  await apply('对象授权将被撤销');
  assert.equal(grants().length,0);
  await back();
  console.log('PASS 双表只读、内置和附加敏感词、跨表排除、模板保留严格限制、取消与恢复跟随全局');
  console.log('PASS 自定义模板保存、套用和删除，8 KiB、4 秒与选择性恢复');
}

// 计时在页面内完成，避免把自动化工具往返计入页面响应。
async function measureQuery({ name, delta, rowCount }) {
  const find = selector => document.querySelector(selector);
  const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
  await frame();
  const start = performance.now();
  find('.query-toolbar button.primary').click();
  let feedback, firstRows;
  while (performance.now() - start < 15000) {
    await frame();
    const status = find('.result-header [role=status]')?.textContent;
    if (status && status !== '未执行') feedback ??= performance.now() - start;
    if (find('[role=gridcell]')) firstRows ??= performance.now() - start;
    if (status?.includes('失败')) throw Error('查询执行失败');
    if (!status?.includes('执行完成') || firstRows === undefined) continue;
    await frame();
    const cells = document.querySelectorAll('.data-row[aria-rowindex="2"] [role=gridcell]');
    if (Number(find('[role=grid]').ariaRowCount) !== rowCount + 1 || !cells[1]?.textContent.startsWith(name + '/1/')
      || Number(cells[3]?.textContent) !== delta + 1) throw Error('结果行数、首行或目标不符');
    const summary = document.getElementById(find('[role=grid]').getAttribute('aria-describedby'));
    if (summary?.textContent !== `已加载 ${rowCount} 行，显示 4 列`) throw Error('完成后的网格范围不符');
    return { feedback, firstRows, query: performance.now() - start };
  }
  throw Error('未收到完整查询结果');
}

async function measureNavigation({ commands, names, base, rowCount }) {
  const find = selector => document.querySelector(selector);
  const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
  async function measure(element, ready, label) {
    await frame();
    const start = performance.now();
    element.click();
    while (!ready()) {
      if (performance.now() - start > 5000) throw Error(label);
      await frame();
    }
    await frame();
    return performance.now() - start;
  }
  const settings = [], sidebar = [], switchTab = [];
  for (let i = 0; i < 5; i++) {
    settings.push(await measure(find('[aria-label="设置"]'), () => find('.settings[open] #pref-sidebarWidth'), '打开设置'));
    await measure(find('.settings .dialog-footer .primary'), () => !find('.settings[open]'), '关闭设置');
    const toggle = find('[aria-label="连接与对象侧栏"]');
    sidebar.push(await measure(toggle, () => find('.sidebar').hidden, '收起侧栏'));
    await measure(toggle, () => !find('.sidebar').hidden, '展开侧栏');
  }
  const tabs = document.querySelectorAll('.tab');
  if (tabs.length !== commands.length) throw Error('标签数与查询数不符');
  let maxRows = 0;
  for (let i = 0; i < tabs.length * 3; i++) {
    const n = tabs.length - 1 - (i + 1) % tabs.length;
    const name = names[n % names.length];
    switchTab.push(await measure(tabs[n].querySelector('button'), () => {
      const cell = find('.result-grid [data-active=true]');
      if (cell?.textContent !== String(rowCount + base + n) || Number(cell.parentElement.ariaRowIndex) !== rowCount + 1) return false;
      const rect = cell.getBoundingClientRect(), box = find('.result-grid').getBoundingClientRect();
      return rect.top >= box.top && rect.bottom <= box.bottom + 1;
    }, `第 ${n + 1} 个标签未恢复末行`));
    if (find('.cm-content')?.textContent !== commands[n] || !find('.status-target').textContent.includes(name)
      || !find('.query-toolbar .target').textContent.includes(name)
      || !find('.result-grid [data-active=true]').parentElement.textContent.includes(`${name}/${rowCount}/`)) {
      throw Error('SQL、目标连接或结果错位');
    }
    if (document.querySelectorAll('.cm-editor').length !== 1) throw Error('活动编辑器数量异常');
    maxRows = Math.max(maxRows, document.querySelectorAll('tr.data-row').length);
  }
  return { settings, sidebar, switchTab, maxRows };
}

async function heap(client, label) {
  await sleep(400);
  await client.send('HeapProfiler.collectGarbage');
  await sleep(150);
  await client.send('HeapProfiler.collectGarbage');
  const { usedSize } = await client.send('Runtime.getHeapUsage');
  const { nodes, jsEventListeners } = await client.send('Memory.getDOMCounters');
  console.log(label, 'JS 堆 MiB', (usedSize / 1048576).toFixed(2), '节点', nodes, '监听', jsEventListeners);
  return usedSize;
}

// 快照只在本次测试进程内解析。日志只保留计数，不输出快照或原始字符串。
async function checkHeapMarkers(client, remaining) {
  const chunks = [];
  const collect = event => chunks.push(event.chunk);
  client.on('HeapProfiler.addHeapSnapshotChunk', collect);
  try { await client.send('HeapProfiler.takeHeapSnapshot', { reportProgress: false }); }
  finally { client.off('HeapProfiler.addHeapSnapshotChunk', collect); }
  const { nodes, strings, snapshot } = JSON.parse(chunks.join(''));
  chunks.length = 0;
  const { node_fields: fields, node_types: types } = snapshot.meta;
  const type = fields.indexOf('type'), name = fields.indexOf('name');
  const stringType = types[type].indexOf('string');
  let rows = 0, queries = 0, lastRows = 0;
  const lastRow = new RegExp(`^Demo[AB]/${rowCount}/`);
  for (let i = 0; i < nodes.length; i += fields.length) {
    if (nodes[i + type] !== stringType) continue;
    const value = strings[nodes[i + name]];
    if (/^Demo[AB]\/\d+\/测试文本/.test(value)) rows++;
    if (lastRow.test(value)) lastRows++;
    if (/^SELECT id, note, status, id \+ \d+ AS total FROM orders ORDER BY id;/.test(value)) queries++;
  }
  console.log(`保留 ${remaining} 个查询`, '堆中合成行、SQL、末行标记', rows, queries, lastRows);
  assert.deepEqual([rows, queries, lastRows], [remaining * rowCount, remaining, remaining], '快照标记与保留查询数不一致');
}

function report(label, times) {
  const sorted = times.slice().sort((a, b) => a - b);
  const n = sorted.length;
  const median = (sorted[Math.floor((n - 1) / 2)] + sorted[Math.floor(n / 2)]) / 2;
  console.log(label, n, '次，中位 / P95 / 最大 ms', [median, sorted[Math.ceil(n * 0.95) - 1], sorted.at(-1)]
    .map(value => value.toFixed(1)).join(' / '));
}

// 按父子关系筛出本轮程序启动的 WebView2，其他应用的进程不进入样本。
// PrivatePageCount 是进程专用字节，工作集可能包含共享页，单独列出。
function sampleMemory(pid, start, round, phase, heap) {
  if (!checkMemory) return;
  // 只取本次应用及后代的计数。命令行只在本机提取进程类型，不返回或记录原文。
  const command = `
    $tree = @(${pid})
    $rows = while ($tree.Count) {
      $filter = ($tree | ForEach-Object { "ProcessId=$_" }) -join ' OR '
      Get-CimInstance -ClassName Win32_Process -Filter $filter -Property ProcessId,ParentProcessId,PrivatePageCount,WorkingSetSize,CommandLine |
        Select-Object ProcessId,ParentProcessId,PrivatePageCount,WorkingSetSize,@{Name='Role';Expression={
          if ($_.ProcessId -eq ${pid}) { 'app' }
          elseif ($_.CommandLine -match '--type=(renderer|gpu-process|utility|crashpad-handler)\\b') { $Matches[1] }
          elseif ($_.ParentProcessId -eq ${pid}) { 'browser' } else { 'other' }
        }}
      $children = ($tree | ForEach-Object { "ParentProcessId=$_" }) -join ' OR '
      $tree = @(Get-CimInstance -ClassName Win32_Process -Filter "Name='msedgewebview2.exe' AND ($children)" -Property ProcessId |
        Select-Object -ExpandProperty ProcessId)
    }
    $rows | ConvertTo-Json -AsArray -Compress`;
  const all = JSON.parse(execFileSync('pwsh.exe', ['-NoProfile', '-NonInteractive', '-Command', command],
    { encoding: 'utf8', windowsHide: true, timeout: 12000 }));
  const app = all.find(p => p.ProcessId === pid);
  assert(app?.PrivatePageCount > 0, '未读取本次桌面进程的专用内存');
  const views = all.filter(p => p.ProcessId !== pid);
  assert(views.length && views.every(p => p.PrivatePageCount > 0), '未读取本次 WebView2 内存');
  const sample = {
    seconds: Math.round((performance.now() - start) / 1000), round, phase, heap, rowCount, control,
    appPrivate: app.PrivatePageCount, appWorkingSet: app.WorkingSetSize, webviewCount: views.length,
    webviewPrivate: views.reduce((sum, p) => sum + p.PrivatePageCount, 0),
    webviewWorkingSet: views.reduce((sum, p) => sum + p.WorkingSetSize, 0),
    webviews: views.map(p => ({
      pid: p.ProcessId, parent: p.ParentProcessId, role: p.Role, private: p.PrivatePageCount, workingSet: p.WorkingSetSize,
    })),
  };
  appendFileSync(join(root, 'memory.jsonl'), JSON.stringify(sample) + '\n');
  if (control) {
    const renderers = sample.webviews.filter(view => view.role === 'renderer');
    assert.equal(renderers.length, 1, '内存对照需要唯一的渲染进程');
    controlRenderer ??= renderers[0].pid;
    assert.equal(renderers[0].pid, controlRenderer, '渲染进程已更换，本次内存对照无效');
  }
  const mib = bytes => (bytes / 1048576).toFixed(2);
  console.log('内存采样',round,phase,sample.seconds,'秒，WebView2',views.length,'个，专用 MiB 主进程 / WebView2 / 合计',
    [sample.appPrivate, sample.webviewPrivate, sample.appPrivate + sample.webviewPrivate].map(mib).join(' / '));
}

function checkHistory(total) {
  const perConnection = total / names.length;
  assert.deepEqual(read(`SELECT target, status, count(*), sum(returned_rows) FROM query_history
    GROUP BY target, status ORDER BY target`), names.map(name => [name, 'completed', perConnection, perConnection * rowCount]));
}

// 对照组在页面内按正常入口运行，唯一的实验变量为查询期间是否保持调试连接。
// 不通过调试协议逐步操作，也不在采样期间强制回收。仅使用上述隔离目录内的合成数据。
async function controlWorkload({ names, rounds, tabCount, rowCount, checkMarkers }) {
  const find = selector => document.querySelector(selector);
  const frame = () => new Promise(resolve => requestAnimationFrame(resolve));
  const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
  async function until(ready, message) {
    const start = performance.now();
    while (!ready()) {
      if (performance.now() - start > 9000) throw Error(message);
      await frame();
    }
  }
  async function open() {
    const old = find('.cm-content');
    find('.titlebar .title-actions button:last-child').click();
    await until(() => find('.cm-content') && find('.cm-content') !== old, '编辑器未打开');
    await frame();
  }
  async function close(remaining, dirty) {
    find('.tab.selected button[title="关闭标签"]').click();
    if (dirty) {
      await until(() => find('.confirm-action[open]'), '确认框未出现');
      const box = find('.confirm-action[open]');
      if (box.querySelector('h2')?.textContent !== '关闭标签' || box.querySelector('.danger')?.textContent !== '确认关闭') {
        throw Error('意外确认框，未执行确认');
      }
      box.querySelector('.danger').click();
    }
    await until(() => !find('.confirm-action') && document.querySelectorAll('.tab').length === remaining, '标签未关闭');
  }
  const state = window.__stressReport = { iterations: [], error: '', done: false };
  const start = performance.now();
  try {
    await delay(2700);
    for (let round = 0; round < rounds; round++) {
      const commands = [], base = round * tabCount;
      const before = checkMarkers && window.__queryMounts();
      for (let n = 0; n < tabCount; n++) {
        const name = names[n % names.length], delta = base + n;
        const pick = [...document.querySelectorAll('.connection-row button:first-child')]
          .find(button => button.querySelector('span').textContent === name);
        pick.click();
        await until(() => pick.getAttribute('aria-pressed') === 'true', '连接未切换');
        await open();
        const sql = `SELECT id, note, status, id + ${delta} AS total FROM orders ORDER BY id;`;
        commands.push(sql);
        const editor = find('.cm-content');
        editor.focus();
        if (!document.execCommand('insertText', false, sql)) throw Error('无法输入 SQL');
        await until(() => editor.textContent === sql, 'SQL 未输入');
        await frame();
        await measureQuery({ name, delta, rowCount });
        const grid = find('.result-grid');
        grid.focus();
        await frame();
        grid.dispatchEvent(new KeyboardEvent('keydown', { key: 'End', code: 'End', ctrlKey: true, bubbles: true, cancelable: true }));
        await until(() => find(`.data-row[aria-rowindex="${rowCount + 1}"] [data-active=true]`), '末行未选中');
      }
      const queried = checkMarkers && window.__queryMounts();
      const { maxRows } = await measureNavigation({ commands, names, base, rowCount });
      const after = checkMarkers && window.__queryMounts();
      if (maxRows >= 80) throw Error('后台标签保留了过多网格行');
      const loaded = performance.now() - start;
      await delay(700);
      for (let n = tabCount - 1; n >= 0; n--) await close(n, true);
      await open();
      if (find('.cm-content').textContent !== '' || find('.result-grid')) throw Error('新标签残留内容');
      const step = { round: round + 1, loaded, closed: performance.now() - start, maxRows };
      if (checkMarkers) step.mounts = { before, queried, after };
      state.iterations.push(step);
      await delay(2100);
      await close(0, false);
    }
    state.done = true;
  } catch (error) { state.error = String(error); }
}

let controlRenderer;
async function memoryControl(page, app, browser, webview) {
  const start = performance.now();
  // 复用原生压力测试的查询和导航断言。传给页面的参数只有本地夹具名和数字。
  if (checkMarkers) await page.evaluate(observeQueryViews);
  const args = JSON.stringify({ names, rounds, tabCount, rowCount, checkMarkers });
  await page.evaluate(`(() => { ${measureQuery}\n${measureNavigation}\n(${controlWorkload})(${args}); })()`);
  if (control === 'detached') await browser.close();
  assert.equal(browser.isConnected(), control === 'attached');
  console.log('内存对照', control, '每次行数', rowCount);
  let count = 0, lastChange = performance.now();
  const total = rounds * tabCount;
  while (count < total && performance.now() - lastChange < 20000) {
    await sleep(1400);
    assert.equal(app.exitCode, null, '测试程序提前退出');
    const next = read('SELECT count(*) FROM query_history')[0][0];
    if (next !== count) { count = next; lastChange = performance.now(); }
    sampleMemory(app.pid, start, Math.ceil(count / tabCount), `queries-${count}`, null);
  }
  if (count === total) {
    await sleep(6600);
    sampleMemory(app.pid, start, rounds, 'afterQueries', null);
    await sleep(30000);
    sampleMemory(app.pid, start, rounds, 'idle', null);
  }
  const resultBrowser = browser.isConnected() ? browser : await connect(app, webview);
  try {
    const resultPage = resultBrowser.contexts()[0].pages()[0];
    const report = await resultPage.evaluate(() => window.__stressReport);
    assert(!report.error, report.error);
    assert(report.done && report.iterations.length === rounds, '页面压力测试未完成');
    for (const [index, step] of report.iterations.entries()) {
      assert.equal(step.round, index + 1);
      if (checkMarkers) checkQueryMounts(step.mounts);
      assert(step.loaded > (report.iterations[index - 1]?.closed ?? 0) && step.closed > step.loaded,
        '加载和关闭时间顺序异常');
    }
    assert.equal(await resultPage.locator('.tab, .cm-content, .result-grid').count(), 0, '对照结束后仍有标签内容');
    assert.equal(count, total, '历史记录数量异常');
    checkHistory(total);
    appendFileSync(join(root, 'iterations.json'), JSON.stringify(report.iterations));
    const client = await resultPage.context().newCDPSession(resultPage);
    sampleMemory(app.pid, start, rounds, 'afterGC', await heap(client, '对照结束后'));
    if (checkMarkers) await checkQueryLifetime(resultPage, '对照结束后', 0);
    // 同一进程前后对照。最后才取快照，避免采样时把快照开销算入页面占用。
    await resultBrowser.close();
    await sleep(3000);
    sampleMemory(app.pid, start, rounds, 'disconnected', null);
    await sleep(27000);
    sampleMemory(app.pid, start, rounds, 'disconnectedIdle', null);
    if (checkMarkers) {
      const inspection = await connect(app, webview);
      try {
        const context = inspection.contexts()[0];
        const original = context.pages()[0];
        assert.deepEqual(await original.evaluate(() => window.__stressReport), report, '重连后压力测试页面已变化');
        await checkHeapMarkers(await context.newCDPSession(original), 0);
      } finally {
        await inspection.close();
      }
    }
    console.log('PASS 内存对照完成', rounds, '轮，查询', total, '次，标签切换', total * 3, '次');
  } finally {
    if (resultBrowser !== browser && resultBrowser.isConnected()) await resultBrowser.close();
  }
}

// 仅在合成工作区观测。弱引用不会把已卸载的视图保留到下一次采样。
function observeQueryViews() {
  const editors = [];
  const grids = [];
  const seen = new WeakSet();
  const observer = new MutationObserver(() => {
    // 首批数据可能晚于编辑器挂载，两个节点分别去重。
    for (const grid of document.querySelectorAll('.result-grid')) {
      if (seen.has(grid)) continue;
      seen.add(grid);
      grids.push(new WeakRef(grid));
    }
    const content = document.querySelector('.cm-content');
    if (!content || seen.has(content)) return;
    // 对应当前锁定版本 CodeMirror 的 EditorView.findFromDOM。
    const view = content.cmTile?.root?.view;
    if (!view || view.contentDOM !== content) return;
    seen.add(content);
    editors.push({ node: new WeakRef(content), view: new WeakRef(view) });
  });
  observer.observe(document.body, { childList: true, subtree: true });
  // 挂载计数不解引用节点，避免影响随后的垃圾回收。
  window.__queryMounts = () => ({ editors: editors.length, grids: grids.length });
  window.__queryViewCounts = () => {
    let attached = 0, detached = 0, views = 0;
    for (const ref of editors) {
      const node = ref.node.deref();
      if (node?.isConnected) attached++;
      else if (node) detached++;
      if (ref.view.deref()) views++;
    }
    let gridAttached = 0, gridDetached = 0;
    for (const ref of grids) {
      const grid = ref.deref();
      if (grid?.isConnected) gridAttached++;
      else if (grid) gridDetached++;
    }
    return { seen: editors.length, attached, detached, views, gridSeen: grids.length, gridAttached, gridDetached };
  };
}

// 按阶段计算增量，逐个关闭标签时重新挂载的视图不计入下一轮。
function checkQueryMounts({ before, queried, after }) {
  for (const kind of ['editors', 'grids']) {
    assert.equal(queried[kind] - before[kind], tabCount, kind + ' 本轮查询挂载数不符');
    assert.equal(after[kind] - queried[kind], tabCount * 3, kind + ' 本轮切换挂载数不符');
  }
}

async function checkQueryLifetime(page, label, active) {
  const counts = await page.evaluate(() => window.__queryViewCounts());
  console.log(label, '编辑器累计、挂载、脱离、存活视图', counts.seen, counts.attached, counts.detached, counts.views);
  console.log(label, '结果网格累计、挂载、脱离', counts.gridSeen, counts.gridAttached, counts.gridDetached);
  assert.equal(counts.gridAttached, active, label + '活动网格数量不符');
  assert.equal(counts.gridDetached, 0, label + '回收后仍有脱离页面的网格存活');
  assert.equal(counts.attached, active, '活动编辑器观测不完整');
  assert.equal(counts.views, active, label + '回收后仍有旧编辑器视图存活');
  assert.equal(counts.detached, 0, label + '回收后仍有脱离页面的编辑器节点存活');
}

async function checkQueryStart(page, label) {
  // 虚拟列表会在可见区域之外预渲染行，存在首行不能证明滚动位置正确。
  const startRow = await page.locator('.result-grid').evaluate(grid => ({
    top: grid.scrollTop,
    first: grid.querySelector('.data-row')?.getAttribute('aria-rowindex'),
  }));
  assert.deepEqual(startRow, { top: 0, first: '2' },
    label + '未从首行开始，实际位置 ' + JSON.stringify(startRow));
}

async function stress(page, app) {
  const start = performance.now();
  const client = await page.context().newCDPSession(page);
  if (checkMarkers) await page.evaluate(observeQueryViews);
  // 仅记录合成查询测试中意外出现的对话框标题。保留窗口退出保护，绝不替用户确认退出。
  page.on('console', message => {
    if (message.text().startsWith('压力测试意外确认框')) console.log(message.text());
  });
  await page.evaluate(() => {
    new MutationObserver(records => {
      for (const record of records) for (const node of record.addedNodes) {
        if (node instanceof HTMLDialogElement && node.matches('.confirm-action')) {
          const title = node.querySelector('h2')?.textContent;
          if (title !== '关闭标签') console.warn('压力测试意外确认框', title);
        }
      }
    }).observe(document.body, { childList: true });
  });
  const select = name => button(page.locator('.sidebar'), name).click();
  const close = () => page.locator('.tab.selected button[title="关闭标签"]').click();
  const editor = page.locator('.cm-content');
  async function open() {
    // 新标签应直接接收键盘输入。额外点击编辑器会掩盖切换连接时的焦点错误。
    const previous = await editor.count() ? await editor.elementHandle() : null;
    try {
      await button(page.locator('.titlebar'), '新建查询').click();
      await page.waitForFunction(old => {
        const current = document.querySelector('.cm-content');
        return current && current !== old && current === document.activeElement && current.textContent === '';
      }, previous);
    } finally {
      await previous?.dispose();
    }
  }
  await select(names[0]);
  await open();
  sampleMemory(app.pid, start, 0, 'empty', await heap(client, '空白'));
  await close();
  await page.locator('.tab').waitFor({state:'detached'});
  if (largeSqlCatalog) {
    // 两库同名表、列名前缀不同。每个标签都通过界面请求补全，避免只测了空目录。
    const sql = 'SELECT extra99.';
    async function complete(name) {
      assert.equal(await editor.textContent(), sql);
      // 目录异步加载。给大目录一次准备时间，再像用户一样显式请求补全。
      await sleep(500);
      await editor.press('Control+End');
      await editor.press('Control+Space');
      const options = page.locator('.cm-tooltip-autocomplete .cm-completionLabel');
      await options.first().waitFor({timeout:3000});
      const labels = await options.allTextContents();
      assert(labels.length > 0 && labels.every(value => value.startsWith(name + '_field_99_')), '补全目标或列名错误');
      console.log('补全目标',name,'标签数',await page.locator('.tab').count(),'候选数',labels.length);
      await editor.press('Escape');
      await options.first().waitFor({state:'detached'});
    }
    for (let i = 0; i < tabCount; i++) {
      const name = names[i % names.length];
      await select(name);
      await open();
      await page.keyboard.insertText(sql);
      await complete(name);
    }
    await heap(client, '16 个 SQL 标签各 2 万附加字段');
    await page.locator('.tab').first().locator('button').first().click();
    await complete(names[0]);
    const longSql=Array.from({length:200},(_,i)=>'SELECT '+i+';').join('\n');
    await editor.press('Control+a');
    await page.keyboard.insertText(longSql);
    await editor.press('Control+End');
    await editor.press('Shift+ArrowLeft');
    await editor.press('Shift+ArrowLeft');
    await page.waitForFunction(()=>document.querySelector('.cm-scroller').scrollTop>0);
    const saved=await editor.evaluate(content=>{
      const view=content.cmTile.root.view;
      return {top:view.scrollDOM.scrollTop,lineHeight:view.defaultLineHeight,anchor:view.state.selection.main.anchor,head:view.state.selection.main.head};
    });
    await page.locator('.tab').nth(1).locator('button').first().click();
    await page.locator('.tab').first().locator('button').first().click();
    await page.waitForFunction(({top,lineHeight,anchor,head})=>{
      const view=document.querySelector('.cm-content')?.cmTile?.root?.view;
      if (!view || Math.abs(view.scrollDOM.scrollTop-top)>lineHeight || view.state.selection.main.anchor!==anchor || view.state.selection.main.head!==head) return false;
      const cursor=view.coordsAtPos(head),box=view.scrollDOM.getBoundingClientRect();
      return cursor && cursor.top>=box.top && cursor.bottom<=box.bottom+1;
    },saved).catch(async error=>{
      console.error('编辑器恢复前后',saved,await editor.evaluate(content=>{
        const view=content.cmTile.root.view;
        return {top:view.scrollDOM.scrollTop,anchor:view.state.selection.main.anchor,head:view.state.selection.main.head};
      }));
      throw error;
    });
    assert.equal(await editor.evaluate(content=>content.cmTile.root.view.state.doc.toString()),longSql);
    console.log('PASS 长 SQL 的非空选区与编辑器滚动位置恢复');
    for (let i = tabCount; i > 0; i--) {
      await close();
      await button(page.locator('.confirm-action[open]'), '确认关闭').click();
      await page.waitForFunction(n => document.querySelectorAll('.tab').length === n, i - 1);
    }
    await heap(client, '关闭全部补全标签');
    assert.deepEqual(read('SELECT count(*) FROM query_history'), [[0]]);
    console.log('PASS 两库同名表补全、切回原目标、全部关闭且未执行 SQL');
  }
  for (let round = 0; round < rounds; round++) {
    const base = round * tabCount, commands = [];
    // 逐个关闭活动查询会另行挂载后台标签，不能用其抵消后续轮次的漏测。
    const before = checkMarkers && await page.evaluate(() => window.__queryMounts());
    for (let n = 0; n < tabCount; n++) {
      const name = names[n % names.length], delta = base + n;
      await select(name);
      await open();
      const sql = `SELECT id, note, status, id + ${delta} AS total FROM orders ORDER BY id;`;
      commands.push(sql);
      await page.keyboard.insertText(sql);
      assert.equal(await editor.textContent(), sql, '新标签未完整接收本次输入，停止执行');
      const result = await page.evaluate(measureQuery, { name, delta, rowCount });
      await checkQueryStart(page, '新查询 ' + (delta + 1));
      verifyDescription(app, rowCount);
      for (const [key, ms] of Object.entries(result)) timings[key].push(ms);
      await page.locator('.result-grid').press('Control+End');
      await page.locator(`.data-row[aria-rowindex="${rowCount + 1}"] [data-active=true]`).waitFor();
    }
    if (rerunQuery) {
      // 每个连接选最后一个标签，先从末行改写重跑，再恢复原查询供后续切换核对。
      for (let n = tabCount - names.length; n < tabCount; n++) {
        const name = names[n % names.length], delta = base + n;
        const tab = page.locator('.tab').nth(n);
        await tab.locator('button').first().click();
        const grid = page.locator('.result-grid');
        const last = grid.locator(`.data-row[aria-rowindex="${rowCount + 1}"] [data-active=true]`);
        await last.waitFor();
        assert.equal(await last.textContent(), String(rowCount + delta));
        assert.equal(await editor.textContent(), commands[n]);
        for (const offset of [delta + rounds * tabCount, delta]) {
          assert(await grid.evaluate(el => el.scrollTop > 0), '重跑前结果未滚离首行');
          const sql = commands[n].replace('id + ' + delta, 'id + ' + offset);
          await editor.press('Control+a');
          await page.keyboard.insertText(sql);
          assert.equal(await editor.textContent(), sql, '同标签未完整接收修改后的查询');
          await page.evaluate(measureQuery, { name, delta: offset, rowCount });
          await checkQueryStart(page, name + ' 同标签重跑 ' + offset);
          assert.equal(await page.locator('.tab').count(), tabCount);
          await grid.press('Control+End');
          await last.waitFor();
          assert.equal(await last.textContent(), String(rowCount + offset));
        }
      }
      console.log('PASS 两个连接各改写、恢复并重跑，检查首行偏移与末行数值');
    }
    const queried = checkMarkers && await page.evaluate(() => window.__queryMounts());
    const result = await page.evaluate(measureNavigation, { commands, names, base, rowCount });
    if (checkMarkers) {
      const after = await page.evaluate(() => window.__queryMounts());
      checkQueryMounts({ before, queried, after });
    }
    for (const key of ['settings', 'sidebar', 'switchTab']) timings[key].push(...result[key]);
    console.log('第', round + 1, '轮，最多渲染行数', result.maxRows);
    assert(result.maxRows < 80, '后台标签保留了过多网格行');
    if (process.env.DBSPOKE_LAYOUT_SCREENSHOTS === '1') await page.screenshot({ path: join(root, `round-${round + 1}.png`) });
    const loaded = await heap(client, '满载');
    if (checkMarkers) await checkQueryLifetime(page, '满载', 1);
    sampleMemory(app.pid, start, round + 1, 'loaded', loaded);
    // 首轮保留活动查询，逐个关闭后台标签。只测全部关闭会漏掉活动编辑器持有的旧结果。
    const pinLast = checkMarkers && round === 0;
    if (pinLast) {
      await checkHeapMarkers(client, tabCount);
      await page.locator('.tab.selected .pin-tab').click();
      await page.locator('.tab:first-child.selected .pin-tab[aria-pressed=true]').waitFor();
    }
    for (let remaining = tabCount - 1; remaining >= 0; remaining--) {
      if (pinLast && remaining > 0) await page.locator('.tab:last-child:not(.selected) button[title="关闭标签"]').click();
      else await close();
      const confirm = page.locator('.confirm-action[open]').filter({has:page.getByRole('heading',{name:'关闭标签',exact:true})});
      await button(confirm, '确认关闭').click();
      await confirm.waitFor({state:'detached'});
      assert.equal(await page.locator('.tab').count(), remaining);
      if (pinLast && remaining === 1) {
        assert.equal(await editor.textContent(), commands.at(-1));
        assert.equal(await page.locator('.result-grid [data-active=true]').textContent(), String(rowCount + base + tabCount - 1));
        const pinned = await heap(client, '保留固定查询');
        await checkQueryLifetime(page, '保留固定查询', 1);
        sampleMemory(app.pid, start, round + 1, 'pinned', pinned);
        await checkHeapMarkers(client, 1);
        // 这段输入发生在第一次挂载时。切换和固定后仍应能撤销、重做，且不触发新查询。
        await editor.press('Control+z');
        assert.equal(await editor.textContent(), '', '切换后原查询无法撤销');
        await editor.press('Control+y');
        assert.equal(await editor.textContent(), commands.at(-1), '切换后原查询无法重做');
        console.log('PASS 固定查询撤销与重做');
      }
    }
    assert.equal(await page.locator('.cm-editor,.result-grid').count(), 0);
    // 直接采样首页，避免新建空白标签掩盖关闭后仍被引用的结果。
    const closed = await heap(client, '关闭后停留首页');
    if (checkMarkers) await checkQueryLifetime(page, '关闭后停留首页', 0);
    assert(closed < loaded, '关闭后堆内存未下降');
    sampleMemory(app.pid, start, round + 1, 'closed', closed);
    if (checkMarkers && [1, Math.ceil(rounds / 2), rounds].includes(round + 1)) await checkHeapMarkers(client, 0);
    if (checkMemory && round === rounds - 1) {
      await sleep(30000);
      sampleMemory(app.pid, start, round + 1, 'idle', await heap(client, '空闲 30 秒后'));
    }
    await open();
    assert.equal(await editor.textContent(), '');
    assert.equal(await page.locator('.result-grid').count(), 0);
    await close();
    await page.locator('.tab').waitFor({state:'detached'});
    checkHistory((round + 1) * (tabCount + (rerunQuery ? 2 * names.length : 0)));
  }
  for (const [key, values] of Object.entries(timings)) report(key, values);
  report('查询历史耗时', read('SELECT elapsed_ms FROM query_history').flat());
}

async function runDesktop(folder, verify, samples) {
  if (releaseTest) {
    if (releaseGroup) assert(['scale-init','scale','scale-reads','scale-concurrent','scale-reopen','group-edit','group-rename'].includes(folder));
    else if (releaseFiles) assert.equal(folder, 'webview');
    else if (releaseFirstUse) assert(['webview','cleanup'].includes(folder));
    else if (releaseInspector) assert(['webview','reopen','disabled'].includes(folder));
    else if (releaseConcurrency) assert(['http-write','policy-second','cleanup'].includes(folder));
    else assert.equal(folder, 'http-write');
    await verifyReleasePair(folder === 'http-write' || folder === 'scale-init' || folder === 'webview', samples);
  }
  const webview = join(root, folder);
  const app = spawn(program, [], { windowsHide: true, stdio: 'ignore', env: {
    ...process.env, DBSPOKE_TEST_WORKSPACE_DIR: join(root, 'work'), WEBVIEW2_USER_DATA_FOLDER: webview,
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: '--remote-debugging-address=127.0.0.1 --remote-debugging-port=0',
  } });
  await once(app, 'spawn');
  const exited = once(app, 'exit');
  let browser;
  try {
    browser = await connect(app, webview);
    const context = browser.contexts()[0];
    const page = context.pages()[0] ?? await context.waitForEvent('page', { timeout: 12000 });
    await page.waitForURL(expectedPage, { timeout: 12000 });
    console.log('WebView2', browser.version());
    page.setDefaultTimeout(12000);
    await page.locator('.titlebar').waitFor();
    for (const selector of ['.brand img', '.welcome header img']) {
      const logo = page.locator(selector);
      await logo.waitFor();
      assert(await logo.evaluate(async img => {
        await img.decode();
        return img.naturalWidth > 0 && img.naturalHeight > 0;
      }), '无法显示 DBSpoke 标志 '+selector);
    }
    await verify(page, app, browser, webview);
    execFileSync('powershell.exe', ['-NoProfile', '-Command', `if (-not (Get-Process -Id ${app.pid}).CloseMainWindow()) { exit 1 }`],
      { windowsHide: true });
    const result = await Promise.race([exited, sleep(10000, null, { ref: false })]);
    assert(result, `${folder}：测试程序未在 10 秒内正常退出`);
    assert.equal(result[0], 0, `${folder}：测试程序未正常退出`);
  } finally {
    await browser?.close().catch(() => {});
    if (app.exitCode === null && !app.signalCode) { app.kill(); await exited; }
  }
}

// 使用空白测试工作区和两个 WebView 目录验证策略持久性，全程不创建密钥。
async function verifyGlobalWritePolicy() {
  const snapshot = () => read(`SELECT policy_revision, json_extract(settings,'$.write'),
    (SELECT count(*) FROM agent_clients), (SELECT count(*) FROM agent_grants)
    FROM agent_policy WHERE id=1`);
  async function open(page, expected) {
    await mcpUi(page, button).openSettings();
    const selector = page.locator('.mcp-settings select[aria-label="全局 Agent 写入默认行为"]:enabled');
    await selector.waitFor();
    assert.equal(await selector.inputValue(), expected);
    return selector;
  }
  let saved;
  await runDesktop('policy', async page => {
    const control = await open(page, 'disabled');
    const initial = snapshot();
    const [[revision]] = initial;
    assert.deepEqual(initial, [[revision, 'disabled', 0, 0]]);
    const dialog = page.locator('.confirm-action[open]');
    async function preview(title, expected) {
      await dialog.getByRole('heading', {name:title, exact:true}).waitFor();
      await button(dialog, '取消').and(dialog.locator(':focus')).waitFor();
      assert.deepEqual(snapshot(), expected);
    }
    await control.selectOption('confirm');
    await preview('确认权限变化', initial);
    await button(dialog, '确认应用').click();
    await page.locator('.mcp-settings').getByText('全局设置已保存').waitFor();
    saved = [[revision + 1, 'confirm', 0, 0]];
    assert.deepEqual(snapshot(), saved);
    await mcpUi(page, button).close();
    await open(page, 'confirm');
    for (const stage of ['禁写', '风险提醒', '免确认预览']) {
      if (stage === '禁写') {
        await control.selectOption('disabled');
        await preview('确认权限变化', saved);
      } else {
        await control.selectOption('allow');
        await preview('启用全局默认允许', saved);
        if (stage === '免确认预览') {
          await button(dialog, '启用默认允许').click();
          await preview('确认权限变化', saved);
        }
      }
      await button(dialog, '取消').click();
      await dialog.waitFor({state:'detached'});
      await control.waitFor();
      assert.equal(await control.inputValue(), 'confirm', stage);
      assert.deepEqual(snapshot(), saved, stage);
    }
    await mcpUi(page, button).close();
  });
  await runDesktop('policy-reopened', async page => {
    await open(page, 'confirm');
    assert.deepEqual(snapshot(), saved);
    await mcpUi(page, button).close();
  });
  assert.deepEqual(snapshot(), saved);
  console.log('PASS 全局禁写起始、逐次确认保存、三处取消与重启后策略和版本，密钥和授权均为空');
}

// 调试版、空工作区与合成库。只检查工作台会话，不创建密钥或启动 HTTP。
async function verifyDesktopProof() {
  const leases = () => read(`SELECT l.instance,l.session,l.checked FROM desktop_leases l
    JOIN profiles p ON p.id=l.connection WHERE p.name='DemoA' AND NOT l.failed ORDER BY l.issued`);
  async function observed(predicate, description, timeout = 12000) {
    const until = performance.now() + timeout;
    do {
      const rows = leases();
      if (predicate(rows)) return rows;
      await sleep(100);
    } while (performance.now() < until);
    assert.fail(description);
  }
  const action = (page, name) => page.locator('button:visible').filter({hasText:new RegExp('^' + name + '$')});
  async function selectDemo(page) {
    await page.getByText('DemoA', {exact:true}).filter({visible:true}).first().click();
    await action(page,'连接').waitFor();
  }
  async function connectDemo(page) {
    await action(page,'连接').click();
    await action(page,'断开').waitFor();
  }
  await runDesktop('proof-first', async first => {
    await prepare(first);
    assert.deepEqual(read("SELECT count(*) FROM profiles WHERE name='DemoA'"), [[1]]);
    assert.deepEqual(read('SELECT count(*) FROM desktop_leases'), [[0]], '测试和保存不能发布在线证明');
    await selectDemo(first);
    assert.deepEqual(leases(), [], '仅选择连接不能发布在线证明');
    await connectDemo(first);
    const [[instance, session, checked]] = await observed(rows => rows.length===1, '首次连接未发布证明');
    await observed(rows => rows.length===1 && rows[0][0]===instance && rows[0][1]===session && rows[0][2]>checked,
      '原会话未在证明到期前通过健康检查续期', 15000);
    console.log('PASS 测试、保存和选择不发布证明，主动连接后原会话续期');
    await runDesktop('proof-second', async second => {
      await selectDemo(second);
      await connectDemo(second);
      const pair = await observed(rows => rows.length===2, '两个窗口没有各自发布证明');
      const peer = pair.find(row => row[0]!==instance);
      assert(peer && peer[1]!==session, '不同窗口不应共享会话');
      await action(first,'断开').click();
      await observed(rows => rows.length===1 && rows[0][1]===peer[1], '断开本窗口后应仅保留另一会话');
      await connectDemo(first);
      const renewed = await observed(rows => rows.length===2 && rows.some(row => row[0]===instance && row[1]!==session), '重连复用了原会话');
      assert(renewed.some(row => row[1]===peer[1]), '重连不能替换另一窗口的证明');
      console.log('PASS 同库双窗口独立，单窗断开不影响另一窗口，重连签发新会话');
    });
    await observed(rows => rows.length===1 && rows[0][0]===instance && rows[0][1]!==session, '退出第二个窗口后仍有旧证明');
    await action(first,'断开').click();
    await observed(rows => rows.length===0, '最后一个窗口断开后仍有证明');
    assert.deepEqual(read('SELECT count(*) FROM agent_clients'), [[0]]);
  });
  console.log('PASS 窗口退出清理、最后断开和空密钥状态');
}

const files = releaseFiles || process.env.DBSPOKE_TEST_FILES === '1';
const globalWriteCheck = process.env.DBSPOKE_TEST_GLOBAL_WRITE === '1';
const rerunQuery = process.env.DBSPOKE_TEST_RERUN === '1';
const mcp = releaseInspector || process.env.DBSPOKE_TEST_MCP === '1';
const firstUse = releaseFirstUse || process.env.DBSPOKE_TEST_FIRST_USE === '1';
const permissionRetry = releaseRetry || process.env.DBSPOKE_TEST_PERMISSION_RETRY === '1';
assert(!permissionRetry || process.env.DBSPOKE_TEST_INFLIGHT !== '1', '读取重试与并发撤权请分开验证');
const writeCheck = releaseApproval || permissionRetry || process.env.DBSPOKE_TEST_HTTP_WRITE === '1';
assert(process.env.DBSPOKE_TEST_INFLIGHT !== '1' || writeCheck, '并发读取复用写入场景的隔离配对，请同时启用 DBSPOKE_TEST_HTTP_WRITE=1');
const refresh = process.env.DBSPOKE_TEST_REFRESH === '1';
assert(!largeSqlCatalog || !(releaseTest || files || globalWriteCheck || mcp || writeCheck || firstUse || refresh || groupScale || control),
  'SQL 补全大目录检查只支持本地调试版多标签压力模式');
assert(!rerunQuery || !(files || mcp || writeCheck || firstUse || refresh || groupScale || control || checkMarkers || checkMemory),
  '同标签重跑请单独验证，以保持内存对照的查询次数一致');
assert([files, mcp, writeCheck, firstUse, refresh, groupScale, control].filter(Boolean).length <= 1, '文件、MCP、写入、首次使用、连接刷新、分组规模和内存对照请分别运行');
assert(!checkUia || !(files || firstUse || refresh || groupScale || control), '系统辅助说明检查只支持多标签和 MCP 模式');
assert(!checkUia || existsSync(uia), '请先用 Windows SDK 编译 scripts/verify-windows-uia.cpp');
if (process.env.DBSPOKE_TEST_DESKTOP_PROOF === '1') {
  assert(!(releaseTest || globalWriteCheck || files || mcp || writeCheck || firstUse || refresh || groupScale || control || rerunQuery || checkUia || checkMarkers || checkMemory || largeSqlCatalog),
    '桌面在线证明检查只支持独立调试模式');
  await verifyDesktopProof();
} else if (globalWriteCheck) {
  assert(!(files || mcp || writeCheck || firstUse || refresh || groupScale || control || rerunQuery || checkUia || checkMarkers || checkMemory),
    '全局写入策略重启检查需要单独运行');
  await verifyGlobalWritePolicy();
} else if (groupScale) {
  const { verifyGroupScale } = await import('./verify-group-scale.mjs');
  await withKeyCleanup(() => verifyGroupScale({ runDesktop, button, read, workspace, root, finish: finishKeyTest, verifyAll:groupReads === '1' }));
} else if (writeCheck) {
  const { verifyHttpWrite } = await import('./verify-http-write.mjs');
  await withKeyCleanup(() => runDesktop('http-write', async page => {
    await prepare(page);
    if (releaseApproval) checkTestProfiles();
    await verifyHttpWrite({page, button, read, root, workspace, runDesktop, approvalOnly:releaseApproval, releaseRecovery, releaseConcurrency, permissionRetry,
      mcpProgram:join(dirname(program),'dbspoke-mcp.exe')});
    await finishKeyTest(page);
  }));
} else if (refresh) {
  const { verifyConnectionRefresh } = await import('./verify-connection-refresh.mjs');
  await verifyConnectionRefresh({ runDesktop, read, button, root });
} else if (firstUse) {
  await verifyFirstUse({ runDesktop, prepare, read, button, catalogTables: Number(catalogTables ?? 0) });
} else {
  if (mcp) await withKeyCleanup(verifyWorkbench);
  else await verifyWorkbench();
}

// 系统凭据不会随测试工作区自动消失。若验收中断，仅重开本轮夹具，不重放业务动作。
async function withKeyCleanup(verify) {
  let failure;
  try { await verify(); } catch (error) { failure = error; }
  try {
    if (existsSync(workspace) && read('SELECT count(*) FROM agent_clients')[0][0]) {
      // 并发读取专项无写入请求。重开前仍须通过双摘要、映射和两库路径校验。
      if (releaseApproval && !(releaseConcurrency && read('SELECT count(*) FROM agent_write_requests')[0][0] === 0)) {
        throw Error('安装版写入验收中断，请在本轮隔离工作区核对 WriteTest 撤销状态');
      }
      await runDesktop(releaseGroup ? 'scale-reopen' : releaseInspector ? 'disabled' : 'cleanup', finishKeyTest);
    }
  } catch (cleanup) {
    if (failure) throw new AggregateError([failure, cleanup], '专项验收和测试密钥清理均未完成');
    throw cleanup;
  }
  if (failure) throw failure;
}

async function finishKeyTest(page) {
  const ui = mcpUi(page, button);
  await ui.open();
  await revokeTestKeys(ui);
  await ui.openSettings();
  const service = ui.settings.getByRole('switch', {name:'本机 HTTP 服务', checked:true});
  if (await service.count()) {
    await service.click();
    await button(page.locator('.confirm-action'), '关闭接口').click();
    await ui.settings.getByRole('switch', {name:'本机 HTTP 服务', checked:false}).waitFor();
  }
  assert.deepEqual(read('SELECT enabled FROM agent_http'), [[0]]);
  await ui.close();
}

async function revokeTestKeys(ui) {
  const keys = read('SELECT name FROM agent_clients').flat();
  const expected = writeCheck ? ['WriteTest'] : ['Alpha','Bravo'];
  assert(new Set(keys).size === keys.length && keys.every(k => expected.includes(k)));
  for (const name of keys) await ui.manage(name, '撤销密钥');
  assert.deepEqual(read(`SELECT (SELECT count(*) FROM agent_clients), (SELECT count(*) FROM agent_credentials),
    (SELECT count(*) FROM agent_grants), (SELECT count(*) FROM retired_agent_keys)`), [[0,0,0,0]]);
}

async function verifyWorkbench() {
  await runDesktop('webview', async (page, app, browser, webview) => {
    if (files) {
      try { await verifyFiles(page, app); }
      catch (error) {await page.screenshot({path:join(root,'failure.png'),timeout:1500}).catch(()=>{});throw error;}
    } else {
      await prepare(page);
      if (releaseInspector) checkTestProfiles();
      if (mcp) await verifyMcp(page, app);
      else if (control) await memoryControl(page, app, browser, webview);
      else await stress(page, app);
    }
  });
  if (mcp) {
    // 沿用本次合成工作区，用新 WebView 目录排除前端缓存，核对桌面进程的启动和退出。
    const [[enabled, port]] = read('SELECT enabled, port FROM agent_http');
    assert(enabled === 1 && port >= 1024);
    await runDesktop('reopen', async page => {
      const ui = mcpUi(page, button);
      await ui.openSettings();
      const { settings } = ui;
      const service = settings.getByRole('switch', { name: '本机 HTTP 服务' });
      const endpoint = settings.getByLabel('接入接口', { exact: true });
      assert.equal(await endpoint.inputValue(), `http://127.0.0.1:${port}/mcp`);
      await button(settings, '检测服务').click();
      await settings.getByText('接口检测通过', { exact: true }).waitFor();
      await ui.go('密钥');
      assert.deepEqual(await ui.area.locator('.mc-name bdi').allTextContents(), ['Alpha','Bravo']);
      await ui.openSettings();
      assert.equal(await settings.locator('input[type=password]').count(), 0);
      assert.deepEqual(read('SELECT count(*) FROM agent_grants'), [[0]]);
      await service.click();
      await button(page.locator('.confirm-action'), '关闭接口').click();
      await endpoint.waitFor({ state: 'detached' });
      assert.deepEqual(read('SELECT enabled, port FROM agent_http'), [[0, port]]);
      await revokeTestKeys(ui);
      await ui.close();
    });
    await runDesktop('disabled', async page => {
      const ui = mcpUi(page, button);
      await ui.openSettings();
      const { settings } = ui;
      await settings.getByRole('switch', { name: '本机 HTTP 服务', checked: false }).waitFor();
      assert.equal(await settings.getByLabel('接入接口', { exact: true }).count(), 0);
      await ui.close();
    });
    assert.deepEqual(read('SELECT count(*) FROM agent_write_requests'), [[0]]);
    console.log('PASS 同版重开保留端口与授权状态，主动关闭接口后重开保持关闭');
  }
  console.log(mcp ? 'PASS 原生 MCP 授权和正常退出' : files ? 'PASS 示例文件、SQL 打开与另存、取消、筛选导出、原行写入与字号' : 'PASS 多标签压力、连接与选区恢复、历史次数、关闭及正常退出');
}
