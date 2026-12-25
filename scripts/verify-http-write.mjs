// 仅供隔离工作区使用。两个数据库均由 verify-windows-workbench 在本轮创建。
import assert from 'node:assert/strict';
import { mcpUi } from './verify-first-use.mjs';
import { randomUUID } from 'node:crypto';
import { join, toNamespacedPath } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { createInterface } from 'node:readline';
import { setTimeout as delay } from 'node:timers/promises';

// 用明确的测试工作区运行短生命周期客户端，密钥仅传入子进程环境。
async function withStdio(program, workspace, client, token, verify) {
  const child = spawn(program,[workspace,client],{windowsHide:true,stdio:['pipe','pipe','ignore'],
    env:{...process.env, DBSPOKE_AGENT_TOKEN:token}});
  await once(child,'spawn');
  const closed = once(child,'close');
  const lines = createInterface({input:child.stdout})[Symbol.asyncIterator]();
  const timer = setTimeout(()=>child.kill(),30000);
  let seq = 0, interrupted = false;
  function send(data) { child.stdin.write(JSON.stringify({jsonrpc:'2.0', ...data})+'\n'); }
  async function exchange(method, params) {
    const id = ++seq;
    send({id,method,params});
    while (true) {
      const line = await lines.next();
      assert(!line.done,'stdio 在响应前关闭');
      const reply = JSON.parse(line.value);
      if (reply.id == null) continue;
      assert.equal(reply.id,id);
      return reply;
    }
  }
  async function rpc(method, params) {
    const reply = await exchange(method, params);
    assert(!reply.error && reply.result && !reply.result.isError,method+' 返回错误');
    return reply.result;
  }
  try {
    await rpc('initialize',{protocolVersion:'2025-11-25',capabilities:{},clientInfo:{name:'dbspoke-test',version:'1'}});
    send({method:'notifications/initialized'});
    await verify(async (name, request, state)=>{
      const args = name==='write_records' ? request : {requestId:request.requestId};
      if (state==='foreign') {const reply=await exchange('tools/call',{name,arguments:args}); assert.equal(reply.result?.isError,true);return;}
      checkReceipt(await rpc('tools/call',{name,arguments:args}),request,state);
    }, async (request, committedNote) => {
      const id = ++seq;
      const execute = () => send({id,method:'tools/call',params:{name:'write_records',arguments:request}});
      async function interrupt() {
        assert(child.kill(), '中断测试进程失败');
        await closed;
        interrupted = true;
        for await (const line of lines) {
          assert.notEqual(JSON.parse(line).id,id,'中断前已收到写入回执');
        }
      }
      if (committedNote !== undefined) {
        // 独立观察连接读到新值才中断，避免把等待提交误计为已提交。
        const observer = new DatabaseSync(join(workspace,'..','..','DemoA.db'), {readOnly:true,timeout:1000});
        try {
          const query = observer.prepare('SELECT note FROM orders WHERE id=1');
          assert.equal(query.get().note,request.expected[0].value.value);
          assert.notEqual(query.get().note,committedNote);
          execute();
          const deadline = Date.now()+3000;
          while (Date.now()<deadline) {
            if (query.get().note === committedNote) {
              await interrupt();
              return;
            }
            await delay(2);
          }
          assert.fail('未观测到 SQLite 已提交的新值');
        } finally { observer.close(); }
      }
      // 保持读事务，等 SQLite 提交进入 PENDING 锁后才中断当前测试子进程。
      const path = join(workspace, '..', '..', 'DemoA.db');
      const reader = new DatabaseSync(path, {readOnly:true});
      const probe = new DatabaseSync(path, {readOnly:true, timeout:0});
      try {
        assert.equal(reader.prepare('PRAGMA journal_mode').get().journal_mode,'delete');
        reader.exec('BEGIN');
        reader.prepare('SELECT id FROM orders LIMIT 1').get();
        const query = probe.prepare('SELECT id FROM orders LIMIT 1');
        query.get();
        execute();
        const deadline = Date.now() + 2000;
        while (Date.now() < deadline) {
          try { query.get(); } catch (error) {
            if (error.errcode !== 5) throw error;
            await interrupt();
            return;
          }
          await delay(2);
        }
        assert.fail('未观测到 SQLite 提交等待锁');
      } finally { probe.close(); reader.close(); }
    }, args => exchange('tools/call', {name:'read_records',arguments:args}));
  } finally {
    child.stdin.end();
    try { await closed; } finally { clearTimeout(timer); }
  }
  if (!interrupted) assert.equal(child.exitCode,0,'stdio 服务未正常退出');
}

function checkReceipt(result,request,state) {
  const data = result.structuredContent ?? JSON.parse(result.content[0].text);
  assert.equal(data.requestId,request.requestId);
  assert.equal(data.state,state);
  if (state === 'succeeded') assert.equal(data.affected,1);
  else assert(data.affected == null);
}

function rows(root, name) {
  const db = new DatabaseSync(join(root, name + '.db'), {readOnly:true, timeout:3000});
  try { return db.prepare('SELECT id,note,status FROM orders ORDER BY id').all(); }
  finally { db.close(); }
}

export async function verifyHttpWrite({page, button, read, root, workspace, runDesktop, mcpProgram, approvalOnly=false, releaseRecovery=false, releaseConcurrency=false, permissionRetry=false}) {
  const ui = mcpUi(page, button);
  const { settings } = ui;
  const access = page.locator('.agent-dialog');
  const confirm = page.locator('.confirm-action');
  const approval = page.locator('#agent-write-approval[open]');
  const click = (scope, name) => button(scope, name).click();
  const focused = async (scope, name) => {
    await button(scope, name).and(scope.locator(':focus')).waitFor();
  };
  const [[connection]] = read("SELECT id FROM profiles WHERE name='DemoA' AND read_only=0");
  const original = rows(root,'DemoA');
  const other = rows(root,'DemoB');
  assert.equal(original[0].id,1);
  function unchanged() {
    assert.deepEqual(rows(root,'DemoA'),original);
    assert.deepEqual(rows(root,'DemoB'),other);
  }
  if (permissionRetry) {
    // 仅占用隔离工作区的写锁。空队列读取应在释放写锁之前完成。
    assert.equal(workspace,join(root,'work','workspace.sqlite3'));
    const db = new DatabaseSync(workspace);
    try {
      db.exec('BEGIN IMMEDIATE');
      const started = performance.now();
      const poll = page.evaluate(async () => (await window.__TAURI_INTERNALS__.invoke('pending_agent_writes')).length);
      const count = await Promise.race([poll, delay(2500, 'blocked', {ref:false})]);
      console.log('空审批队列与工作区写入并发，等待毫秒', Math.round(performance.now()-started));
      assert.equal(count, 0, '空审批队列不应等待其他工作区写入');
    } finally {
      db.close();
    }
  }
  await ui.openSettings();
  await settings.getByRole('switch',{name:'本机 HTTP 服务',checked:false}).click();
  await settings.getByLabel('全局 Agent 写入默认行为').selectOption('confirm');
  await click(confirm,'确认应用');
  await settings.getByText('全局设置已保存').waitFor();
  await ui.create('WriteTest');
  const address = await ui.config.getByLabel('接入接口',{exact:true}).inputValue();
  const [[port]] = read('SELECT port FROM agent_http WHERE enabled=1');
  assert.equal(address,'http://127.0.0.1:' + port + '/mcp');
  const token = await ui.reveal();
  await ui.close();
  const writeTab = () => access.getByRole('button', { name: /^写入(?: · \d+)?$/ }).click();
  const editor = page.locator('.profile-dialog');
  await ui.sidebar('DemoA');
  await ui.editGrant('DemoA','WriteTest');
  await click(access,'查看 orders');
  for (const name of ['id','note']) await access.getByLabel(name,{exact:true}).check();
  const writeMode = access.getByLabel('本连接写入确认方式');
  const enableWrites = async () => {
    await writeTab();
    await writeMode.selectOption('confirm');
  };
  if (permissionRetry) {
    await writeTab();
    await writeMode.selectOption('disabled');
    await click(access,'读取');
    await click(access,'查询数据');
    const locked = new DatabaseSync(join(root,'DemoA.db'),{timeout:3000});
    try {
      // 先禁写，避免继承的逐次确认策略在锁定前已完成表结构核对。
      locked.exec('BEGIN EXCLUSIVE');
      await enableWrites();
      await access.locator('.write-actions').getByText('正在核对 SQLite 表结构…').waitFor();
      const started = performance.now();
      const adapters = page.evaluate(async () => (await window.__TAURI_INTERNALS__.invoke('list_adapters')).length);
      const count = await Promise.race([adapters, delay(2500, 0, {ref:false})]);
      console.log('写入字段核对等待锁期间，读取数据源列表毫秒',Math.round(performance.now()-started));
      assert(count > 0,'核对写入字段时不应阻塞其他桌面命令');
      await button(access,'重新读取表结构').waitFor({timeout:10000});
      assert(await access.getByLabel('orders 更新',{exact:true}).isDisabled());
    } finally { locked.close(); }
    await click(access,'读取');
    for (const field of ['id','note']) assert(await access.getByLabel(field,{exact:true}).isChecked());
    assert.deepEqual(read('SELECT id FROM agent_grants'),[]);
    unchanged();
    await writeTab();
    await click(access,'重新读取表结构');
  } else {
    await click(access,'查询数据');
    await enableWrites();
  }
  await access.getByLabel('orders 更新',{exact:true}).check();
  await access.getByLabel('orders 可写字段 note',{exact:true}).check();
  await access.locator('.confirm-name').check();
  await click(access,'预览并应用');
  await confirm.getByText('"orders" · 更新 · "note"',{exact:false}).first().waitFor();
  await focused(confirm,'取消');
  await click(confirm,'确认应用');
  await access.locator('.connection-feedback .success').waitFor();
  await click(access,'关闭 MCP 权限');
  await ui.closeResource();

  if (permissionRetry) {
    await verifyPermissionRetry();
    return;
  }

  async function verifyPermissionRetry() {
    // 只触碰本轮创建的隔离夹具。两类失败分别由数据库锁和无效的测试策略内容触发。
    assert.equal(workspace,join(root,'work','workspace.sqlite3'));
    const snapshot = () => ({
      modes:savedModes(), global:read('SELECT revision,settings FROM agent_policy'),
      grants:read('SELECT id,client,connection,scope FROM agent_grants'),
    });
    const before = snapshot();
    assert.equal(before.grants.length,1);
    const [grant,client,target] = before.grants[0];
    assert(grant && client && target === connection);
    const [,revision,settings,follows] = before.modes.find(row=>row[0]===connection);
    assert.equal(follows,0);
    const verifyFields = async () => {
      await click(access,'查看 orders');
      for (const field of ['id','note']) {
        await access.getByLabel(field,{exact:true}).and(access.locator(':checked')).waitFor();
      }
      await writeTab();
      await access.getByLabel('orders 更新',{exact:true}).and(access.locator(':checked')).waitFor();
      const column = access.getByLabel('orders 可写字段 note',{exact:true});
      const retryTable = button(access,'重新读取表结构');
      await column.or(retryTable).first().waitFor();
      assert(!await retryTable.isVisible(),'目录重试后仍需单独重新读取表结构');
      await column.and(access.locator(':checked')).waitFor();
      assert.equal(await access.getByLabel('本连接写入确认方式').inputValue(),'confirm');
      assert.deepEqual(snapshot(),before);
      await click(access,'关闭 MCP 权限');
      await ui.closeResource();
      unchanged();
    };
    await ui.sidebar('DemoA');
    const blocked = new DatabaseSync(join(root,'DemoA.db'),{timeout:3000});
    try {
      blocked.exec('BEGIN EXCLUSIVE');
      await ui.editGrant('DemoA','WriteTest');
      await button(access,'重试读取对象').waitFor({timeout:20000});
      assert.equal(await button(access,'查看 orders').count(),0);
      assert.deepEqual(snapshot(),before);
    } finally { blocked.close(); }
    await click(access,'重试读取对象');
    await verifyFields();
    console.log('PASS 目录不可读时原地重试，恢复字段、写入范围及逐次确认，策略与授权未变');

    await ui.sidebar('DemoA');
    const fixture = new DatabaseSync(workspace,{timeout:3000});
    try {
      const replace = fixture.prepare("UPDATE agent_scope_policies SET settings=? WHERE client=? AND scope_type='connection' AND scope_id=? AND revision=? AND settings=?");
      const invalid = 'false';
      assert.equal(replace.run(invalid,client,connection,revision,settings).changes,1);
      try {
        // 故意破坏快照读取时，精确授权窗口拿不到密钥名称。恢复后再核对。
        await click(ui.resource.locator('.mc-grant-row').filter({hasText:'WriteTest'}),'编辑');
        const scopeRetry = button(access,'重新读取权限');
        const snapshotRetry = button(access,'重新读取');
        await scopeRetry.or(snapshotRetry).first().waitFor();
        if (await scopeRetry.isVisible()) {
          await access.getByRole('alert').filter({hasText:'无法读取密钥「WriteTest」的连接权限'}).waitFor();
          assert(await button(access,'取消').isEnabled());
          assert(await scopeRetry.isEnabled());
          console.log('连接策略单独读取失败');
        } else {
          await access.locator('.connection-feedback [role=alert]').waitFor();
          assert(await button(access,'返回连接').isEnabled());
          assert(await snapshotRetry.isEnabled());
          console.log('工作区授权快照读取失败');
        }
        for (const name of ['查看 orders','预览并应用','查询数据','禁止访问','重试读取对象']) {
          assert.equal(await button(access,name).count(),0);
        }
      } finally {
        assert.equal(replace.run(settings,client,connection,revision,invalid).changes,1);
      }
    } finally { fixture.close(); }
    assert.deepEqual(snapshot(),before);
    await button(access,'重新读取权限').or(button(access,'重新读取')).click();
    await access.locator('.agent-context').getByText('WriteTest',{exact:true}).waitFor();
    await verifyFields();
    console.log('PASS 连接权限读取失败，隐藏授权与提交入口，恢复后重读，策略和实授不变');
  }

  let sequence = 0;
  async function httpTool(name, args) {
    const id = ++sequence;
    const response = await fetch(address, {
      method:'POST', redirect:'error', signal:AbortSignal.timeout(8000),
      headers:{'Content-Type':'application/json',Accept:'application/json, text/event-stream',
        'MCP-Protocol-Version':'2025-11-25',Authorization:'Bearer ' + token},
      body:JSON.stringify({jsonrpc:'2.0',id,method:'tools/call',params:{name,arguments:args}}),
    });
    assert.equal(response.status,200);
    const reply = await response.json();
    assert.equal(reply.id,id);
    return reply;
  }
  async function receipt(name, request, state) {
    const args = name === 'write_records' ? request : {requestId:request.requestId};
    const reply = await httpTool(name, args);
    if (state === 'accessDenied' || state === 'foreign') {
      assert.equal(reply.error,undefined);
      assert.equal(reply.result.isError,true);
      assert.equal(reply.result.structuredContent.message,'此请求超出 Agent 授权范围或授权已撤销');
      return;
    }
    assert(!reply.error && reply.result && !reply.result.isError, name + ' 返回错误');
    checkReceipt(reply.result,request,state);
  }
  function update(note) {
    return {requestId:randomUUID(),connection,object:'orders',action:'update',
      key:[{field:'id',value:{type:'integer',value:'1'}}],
      expected:[{field:'note',value:{type:'text',value:original[0].note}}],
      values:[{field:'note',value:{type:'text',value:note}}]};
  }
  async function pending(note, request = update(note), call = receipt) {
    await call('write_records',request,'pending');
    await approval.getByText(request.requestId,{exact:true}).waitFor();
    await approval.getByText(note,{exact:false}).first().waitFor();
    await focused(approval,'拒绝');
    assert.equal(await button(approval,'允许到本次会话结束').count(),call === receipt ? 0 : 1);
    const environment = approval.locator('#approval-environment');
    assert.equal(await environment.getAttribute('data-production'),'true');
    assert.equal((await environment.innerText()).trim(),'生产环境 · PROD');
    const summary = await approval.locator('.approval-detail').innerText();
    assert(summary.includes(call === receipt ? '本机 HTTP' : '本机 stdio'));
    assert(summary.includes('无法核实应用名称') && summary.includes('重新提交原请求') && summary.includes('无法在工作台撤销'));
    assert.equal(await button(approval,'拒绝').getAttribute('aria-describedby'),'approval-scope');
    const scope = await approval.locator('#approval-scope').innerText();
    assert.equal(scope.includes('会话授权'),call !== receipt);
    unchanged();
    return request;
  }
  // 两种传输同时持有待确认请求，取消首项后必须重新核对下一项的编号和焦点。
  const [[client]] = read("SELECT id FROM agent_clients WHERE name='WriteTest'");
  if (releaseConcurrency || process.env.DBSPOKE_TEST_INFLIGHT === '1') {
    const { verifyInflight } = await import('./verify-inflight.mjs');
    // 分开观测两种传输的读锁，DemoB 只授予本轮排序和投影需要的字段。
    const [[second]] = read("SELECT id FROM profiles WHERE name='DemoB' AND read_only=1");
    await ui.sidebar('DemoB');
    await ui.editGrant('DemoB','WriteTest');
    await click(access,'查看 orders');
    for (const name of ['id','note']) await access.getByLabel(name,{exact:true}).check();
    await click(access,'查询数据');
    await access.locator('.confirm-name').check();
    await click(access,'预览并应用');
    await click(confirm,'确认应用');
    await access.locator('.connection-feedback .success').waitFor();
    await click(access,'关闭 MCP 权限');
    await ui.closeResource();
    await withStdio(mcpProgram,workspace,client,token,async (_call, _interrupt, stdio) => {
      await verifyInflight({ page, ui, click, read, root, connection, second, client, stdio,
        http: args => httpTool('read_records',args) });
    });
    unchanged();
    console.log('PASS 并发读取专项结束，两个样例库逐行复核通过');
    if (releaseConcurrency) await verifyConnectionConflict();
    return;
  }
  await withStdio(mcpProgram,workspace,client,token,async call=>{
    const head = await pending('queue-http');
    const next = update('queue-stdio');
    await call('write_records',next,'pending');
    await approval.getByText(head.requestId,{exact:true}).waitFor();
    await receipt('cancel_write_request',head,'canceled');
    await approval.getByText(next.requestId,{exact:true}).waitFor();
    await approval.getByText('queue-stdio',{exact:false}).first().waitFor();
    await focused(approval,'拒绝');
    assert.equal(await button(approval,'允许到本次会话结束').count(),1);
    await call('write_request_status',next,'pending');
    await click(approval,'拒绝');
    await approval.waitFor({state:'detached'});
    await call('write_request_status',next,'denied');
    await receipt('write_request_status',head,'canceled');
    unchanged();
  });
  console.log('PASS HTTP 与 stdio 待确认队列独立取消和拒绝，焦点与两库记录正确');
  const denied = await pending('denied-note');
  assert.equal(workspace,join(root,'work','workspace.sqlite3'));
  const writer = new DatabaseSync(workspace, {timeout:3000});
  try {
    writer.exec('BEGIN IMMEDIATE');
    await page.keyboard.press('Escape');
    await approval.locator('button:disabled').first().waitFor();
    // 拒绝决定等待工作区写锁时，无关的桌面命令仍须响应。
    const started = performance.now();
    const adapters = page.evaluate(async () => (await window.__TAURI_INTERNALS__.invoke('list_adapters')).length);
    const count = await Promise.race([adapters, delay(2500, 0, {ref:false})]);
    assert(count > 0, '等待审批写锁时桌面命令被阻塞');
    assert(await button(approval,'仅允许本次').isDisabled());
    assert.equal(writer.prepare('SELECT state FROM agent_write_requests WHERE id=?').get(denied.requestId).state,'pending');
    console.log('PASS 拒绝正在等待工作区写锁，其他桌面命令响应毫秒', Math.round(performance.now()-started));
  } finally { writer.close(); }
  await approval.waitFor({state:'detached'});
  await receipt('write_request_status',denied,'denied');
  unchanged();
  const canceled = await pending('canceled-note');
  await click(approval,'此连接默认允许…');
  await focused(approval,'取消');
  await receipt('cancel_write_request',canceled,'canceled');
  await approval.waitFor({state:'detached'});
  await receipt('write_request_status',canceled,'canceled');
  unchanged();
  const approved = await pending('confirmed-note');
  await click(approval,'仅允许本次');
  await executeApproved(approved,()=>{ original[0].note='confirmed-note'; });
  console.log('PASS HTTP 写入拒绝、二次确认中取消、仅本次批准、原请求执行及两个数据库逐行核对');

  await withStdio(mcpProgram,workspace,client,token,async call=>{
    const first = await pending('session-first',update('session-first'),call);
    await click(approval,'允许到本次会话结束');
    await executeApproved(first,()=>{ original[0].note='session-first'; },call);
    await call('write_records',update('session-next'),'succeeded');
    original[0].note='session-next';
    unchanged();
    const viaHttp = await pending('separate-http');
    await click(approval,'拒绝');
    await approval.waitFor({state:'detached'});
    await receipt('write_request_status',viaHttp,'denied');
    unchanged();
  });
  await withStdio(mcpProgram,workspace,client,token,async call=>{
    const next = await pending('new-session',update('new-session'),call);
    await click(approval,'拒绝');
    await approval.waitFor({state:'detached'});
    await call('write_request_status',next,'denied');
    unchanged();
  });
  console.log('PASS stdio 会话内复用，HTTP 和新进程独立确认，拒绝未改动记录');
  // 安装版恢复专项复用新建的两库夹具，独立于限时与跨动作审批。
  if (!approvalOnly || releaseRecovery) await verifyInterruptedWrites();
  if (releaseRecovery) return;

  async function verifyInterruptedWrites() {
    // 仅在临时工作区模拟进程中断留下的执行记录，不改动测试库。
    const interrupted = await pending('interrupted-update');
    await click(approval,'仅允许本次');
    await approval.waitFor({state:'detached'});
    await receipt('write_request_status',interrupted,'approved');
    assert.equal(workspace,join(root,'work','workspace.sqlite3'));
    const fixture = new DatabaseSync(workspace,{timeout:3000});
    try {
      const mark = fixture.prepare("UPDATE agent_write_requests SET state='executing',execution_started_at=unixepoch()-301,payload=NULL WHERE id=? AND state='approved' AND client=? AND connection=?");
      assert.equal(mark.run(interrupted.requestId,client,connection).changes,1);
    } finally { fixture.close(); }
    await receipt('write_request_status',interrupted,'unknown');
    await receipt('write_records',interrupted,'unknown');
    await receipt('write_request_status',interrupted,'unknown');
    unchanged();
    console.log('PASS 模拟中断的执行记录转为 unknown，按原请求复查没有重放');

    const blocked = update('commit-interrupted');
    await withStdio(mcpProgram,workspace,client,token,async (call, interruptCommit)=>{
      await pending('commit-interrupted',blocked,call);
      await click(approval,'仅允许本次');
      await approval.waitFor({state:'detached'});
      await call('write_request_status',blocked,'approved');
      await interruptCommit(blocked);
    });
    await receipt('write_request_status',blocked,'foreign');
    unchanged();
    // 只加速超时，不伪造请求状态。中断后跨传输拒绝，工作区保留回执。
    const clock = new DatabaseSync(workspace,{timeout:3000});
    try {
      const age = clock.prepare("UPDATE agent_write_requests SET execution_started_at=unixepoch()-301 WHERE id=? AND client=? AND connection=? AND state='executing' AND payload IS NULL AND execution_started_at IS NOT NULL");
      assert.equal(age.run(blocked.requestId,client,connection).changes,1);
    } finally { clock.close(); }
    await receipt('write_request_status',blocked,'foreign');
    await receipt('cancel_write_request',blocked,'foreign');
    await receipt('write_request_status',blocked,'foreign');
    assert.deepEqual(read(`SELECT state,payload FROM agent_write_requests WHERE id='${blocked.requestId}'`),[['unknown',null]]);
    unchanged();
    console.log('PASS stdio 中断后 HTTP 拒绝跨传输复查，原请求超时后保留未知状态');

    // 只延长本次成功回执的保存窗口，业务库和实际审批路径不变。
    const committedNote = 'post-commit-interrupted';
    const postCommit = update(committedNote);
    const witness = new DatabaseSync(join(root,'DemoA.db'),{readOnly:true,timeout:3000});
    const ledger = new DatabaseSync(workspace,{timeout:3000});
    try {
      const version = () => witness.prepare('PRAGMA data_version').get().data_version;
      const initialVersion = version();
      await withStdio(mcpProgram,workspace,client,token,async (call,interruptCommit)=>{
        await pending(committedNote,postCommit,call);
        await click(approval,'仅允许本次');
        await approval.waitFor({state:'detached'});
        await call('write_request_status',postCommit,'approved');
        assert.match(postCommit.requestId,/^[a-f0-9-]{36}$/);
        ledger.exec(`CREATE TRIGGER delay_test_receipt BEFORE UPDATE OF state ON agent_write_requests
          WHEN OLD.id='${postCommit.requestId}' AND OLD.state='executing' AND NEW.state='succeeded'
          BEGIN SELECT (WITH RECURSIVE wait(n) AS (VALUES(0) UNION ALL SELECT n+1 FROM wait WHERE n<2000000)
            SELECT max(n) FROM wait); END`);
        try { await interruptCommit(postCommit,committedNote); }
        finally { ledger.exec('DROP TRIGGER delay_test_receipt'); }
      });
      const committedVersion = version();
      assert.notEqual(committedVersion,initialVersion,'独立连接未检测到提交');
      original[0].note=committedNote;
      unchanged();
      const record = ledger.prepare('SELECT state,affected,payload FROM agent_write_requests WHERE id=? AND client=? AND connection=?');
      const stored = () => record.get(postCommit.requestId,client,connection);
      assert.deepEqual({...stored()},{state:'executing',affected:null,payload:null});
      await withStdio(mcpProgram,workspace,client,token,async call=>{
        for (const state of ['executing','unknown']) {
          if (state === 'unknown') {
            const age = ledger.prepare("UPDATE agent_write_requests SET execution_started_at=unixepoch()-301 WHERE id=? AND client=? AND connection=? AND state='executing' AND execution_started_at IS NOT NULL");
            assert.equal(age.run(postCommit.requestId,client,connection).changes,1);
          }
          await call('write_request_status',postCommit,'foreign');
          await receipt('cancel_write_request',postCommit,'foreign');
          const reply = await httpTool('write_records',postCommit);
          assert.equal(reply.result?.isError,true,'其他会话不能重新执行原请求');
          await receipt('write_request_status',postCommit,'foreign');
          assert.deepEqual({...stored()},{state,affected:null,payload:null});
          assert.equal(version(),committedVersion,'中断后复查产生额外提交');
          unchanged();
        }
      });
    } finally { ledger.close(); witness.close(); }
    console.log('PASS SQLite 已提交且回执未保存时中断 stdio，新进程和 HTTP 均不能接管原会话回执，跨会话重送被拒，两库无额外变更');

    // 回执可能写入报错，也可能没有匹配行。两种情况都不能向客户端确认成功。
    async function verifyLostReceipt(call, note, ignore) {
      const lost = await pending(note,update(note),call);
      await click(approval,'仅允许本次');
      await approval.waitFor({state:'detached'});
      await call('write_request_status',lost,'approved');
      const monitor = new DatabaseSync(join(root,'DemoA.db'),{readOnly:true,timeout:3000});
      const fault = new DatabaseSync(workspace,{timeout:3000});
      try {
        assert.match(lost.requestId,/^[a-f0-9-]{36}$/);
        const version = () => monitor.prepare('PRAGMA data_version').get().data_version;
        const before = version();
        const action = ignore ? 'IGNORE' : "ABORT,'test receipt unavailable'";
        fault.exec(`CREATE TRIGGER fail_test_receipt BEFORE UPDATE OF state ON agent_write_requests
          WHEN OLD.id='${lost.requestId}' AND OLD.state='executing' AND NEW.state='succeeded'
          BEGIN SELECT RAISE(${action}); END`);
        try { await call('write_records',lost,'unknown'); }
        finally { fault.exec('DROP TRIGGER fail_test_receipt'); }
        original[0].note=note;
        unchanged();
        const committed = version();
        assert.notEqual(committed,before,'独立连接没有观察到首次提交');
        await call('write_request_status',lost,'executing');
        await call('write_records',lost,'executing');
        const age = fault.prepare("UPDATE agent_write_requests SET execution_started_at=unixepoch()-301 WHERE id=? AND client=? AND connection=? AND state='executing' AND payload IS NULL AND affected IS NULL");
        assert.equal(age.run(lost.requestId,client,connection).changes,1);
        await call('write_request_status',lost,'unknown');
        await call('write_records',lost,'unknown');
        assert.equal(version(),committed,'原请求重复送达后出现了额外提交');
        unchanged();
      } finally { fault.close(); monitor.close(); }
    }
    await verifyLostReceipt(receipt,'missing-receipt',false);
    console.log('PASS 真实更新提交后注入回执保存失败，原请求超时前后重送未产生额外提交');
    await verifyLostReceipt(receipt,'zero-receipt-http',true);
    await withStdio(mcpProgram,workspace,client,token,call=>verifyLostReceipt(call,'zero-receipt-stdio',true));
    console.log('PASS HTTP 和 stdio 回执更新零行时均返回 unknown，原请求超时前后未重放');
  }

  // 单独扩展临时表的授权，验证审批范围不会从更新扩展到其他动作。
  const prior = await pending('before-policy-change');
  await click(approval,'仅允许本次');
  await approval.waitFor({state:'detached'});
  await receipt('write_request_status',prior,'approved');
  unchanged();
  await ui.sidebar('DemoA');
  await ui.editGrant('DemoA','WriteTest');
  await click(access,'查看 orders');
  await writeTab();
  for (const label of ['orders 新增','orders 删除','orders 可写字段 id']) {
    await access.getByLabel(label,{exact:true}).check();
  }
  await access.locator('.confirm-name').check();
  await click(access,'预览并应用');
  const preview = confirm.locator('details').filter({hasText:'保存后的 Agent 写入配置'});
  await preview.waitFor();
  const summary = await preview.innerText();
  for (const label of ['新增','更新','删除整行','"id"','"note"']) assert(summary.includes(label));
  await focused(confirm,'取消');
  await click(confirm,'确认应用');
  await access.locator('.connection-feedback .success').waitFor();
  await click(access,'关闭 MCP 权限');
  await ui.closeResource();

  async function executeApproved(request, applyExpected, call = receipt) {
    await approval.waitFor({state:'detached'});
    await call('write_request_status',request,'approved');
    unchanged();
    await call('write_records',request,'succeeded');
    applyExpected();
    unchanged();
    await call('write_request_status',request,'succeeded');
  }
  // 已批准但尚未执行的请求不能沿用之前的策略版本。
  await receipt('write_request_status',prior,'foreign');
  await receipt('write_records',prior,'foreign');
  unchanged();
  console.log('PASS 修改连接授权后旧批准失效，原请求未写入');
  const timed = await pending('timed-note');
  const minutes = approval.getByLabel('授权分钟数，1 至 1440');
  await minutes.fill('0');
  assert(await button(approval,'限时允许').isDisabled());
  await minutes.fill('1');
  await click(approval,'限时允许');
  await executeApproved(timed,()=>{ original[0].note='timed-note'; });
  await receipt('write_records',update('within-lease'),'succeeded');
  original[0].note='within-lease';
  unchanged();
  const id = original.at(-1).id + 1;
  const key = {field:'id',value:{type:'integer',value:String(id)}};
  const note = {field:'note',value:{type:'text',value:'temporary-row'}};
  const insert = await pending('temporary-row',{requestId:randomUUID(),connection,object:'orders',
    action:'insert',values:[key,note],key:[],expected:[]});
  await click(approval,'仅允许本次');
  await executeApproved(insert,()=>{
    original.push(Object.assign(Object.create(null),{id,note:'temporary-row',status:null}));
  });
  const remove = await pending('temporary-row',{requestId:randomUUID(),connection,object:'orders',
    action:'delete',values:[],key:[key],expected:[key,note]});
  await click(approval,'仅允许本次');
  await executeApproved(remove,()=>{ original.pop(); });
  console.log('PASS 限时更新、同范围新请求、跨动作重新确认、新增和删除临时行');

  // 用本机时间等待真实到期，不直接修改工作区的授权记录。
  const [[remaining]] = read("SELECT expires_at-unixepoch() FROM agent_write_leases WHERE session='http'");
  assert(remaining > 0 && remaining <= 60);
  await page.waitForTimeout((remaining + 1) * 1000);
  const afterExpiry = await pending('after-expiry');
  await click(approval,'仅允许本次');
  await approval.waitFor({state:'detached'});
  await receipt('write_request_status',afterExpiry,'approved');
  unchanged();
  await ui.sidebar('DemoA');
  await ui.editGrant('DemoA','WriteTest');
  await writeTab();
  await writeMode.selectOption('disabled');
  await click(access,'预览并应用');
  await focused(confirm,'取消');
  await click(confirm,'确认应用');
  await access.locator('.connection-feedback .success').waitFor();
  await receipt('write_request_status',afterExpiry,'foreign');
  await receipt('write_records',afterExpiry,'foreign');
  unchanged();
  console.log('PASS 收紧至只读后旧批准失效，两库无变化');
  async function restoreWritePolicy() {
    const before = read('SELECT id,scope FROM agent_grants');
    await click(access,'查看 orders');
    for (const name of ['id','note']) assert(await access.getByLabel(name,{exact:true}).isChecked());
    await click(access,'查询数据');
    await enableWrites();
    assert(await access.getByLabel('orders 更新',{exact:true}).isChecked());
    assert(await access.getByLabel('orders 可写字段 note',{exact:true}).isChecked());
    assert.equal(await access.locator('.confirm-name').count(),0,'仅恢复策略不应要求重新配对');
    await click(access,'预览并应用');
    await focused(confirm,'取消');
    await click(confirm,'确认应用');
    await access.locator('.connection-feedback .success').waitFor();
    await click(access,'关闭 MCP 权限');
    await ui.closeResource();
    assert.deepEqual(read('SELECT id,scope FROM agent_grants'),before);
  }
  await restoreWritePolicy();
  await receipt('write_records',afterExpiry,'foreign');
  unchanged();
  const restored = await pending('after-restore');
  await click(approval,'此连接默认允许…');
  await focused(approval,'取消');
  unchanged();
  const impact = await approval.locator('#approval-scope').innerText();
  assert.equal(await approval.getAttribute('aria-describedby'),'approval-environment approval-impact');
  assert.equal(await button(approval,'取消').getAttribute('aria-describedby'),'approval-scope');
  assert(impact.includes('所有 SQLite 写入都将免确认') && impact.includes('恢复每次确认'));
  await click(approval,'确认默认允许');
  await executeApproved(restored,()=>{ original[0].note='after-restore'; });
  assert.equal(JSON.parse(read('SELECT settings FROM agent_policy')[0][0]).write,'confirm');
  const allow = read("SELECT scope_id FROM agent_scope_policies WHERE scope_type='connection' AND json_extract(settings,'$.write')='allow'");
  assert.deepEqual(allow,[[connection]]);
  await receipt('write_records',update('allowed-note'),'succeeded');
  original[0].note='allowed-note';
  unchanged();
  console.log('PASS 限时授权到期后重新确认，默认允许仅改变本连接策略，全局仍为每次确认');

  // 恢复逐次确认后保留一个已批准、未执行的更新，再在连接编辑器切换数据库文件。
  await ui.sidebar('DemoA');
  await ui.editGrant('DemoA','WriteTest');
  await writeTab();
  await access.locator('fieldset:enabled').waitFor();
  await writeMode.locator('option[value="allow"]:checked').waitFor({state:'attached',timeout:8000});
  assert.equal(await writeMode.inputValue(),'allow');
  function savedModes() {
    return read("SELECT scope_id,revision,settings,follows_parent FROM agent_scope_policies WHERE scope_type='connection' ORDER BY scope_id");
  }
  const beforeCopy = savedModes();
  const beforeGrants = read('SELECT id,scope FROM agent_grants');
  assert.equal(beforeGrants.length,1);
  assert(JSON.parse(beforeGrants[0][1]).write_grants.length > 0);
  await access.locator('.grant-limits summary').click();
  await click(access,'代入精确配置');
  assert.equal(await writeMode.inputValue(),'confirm');
  assert.deepEqual(savedModes(),beforeCopy);
  await click(access,'预览并应用');
  await focused(confirm,'取消');
  await click(confirm,'取消');
  await confirm.waitFor({state:'detached'});
  assert.deepEqual(savedModes(),beforeCopy);
  assert.equal(await writeMode.inputValue(),'confirm');
  const confirmName = access.locator('.confirm-name');
  if (await confirmName.isVisible()) await confirmName.check();
  await click(access,'预览并应用');
  await focused(confirm,'取消');
  await click(confirm,'确认应用');
  await access.locator('.connection-feedback .success').waitFor();
  const current = savedModes().find(row=>row[0]===connection);
  assert.equal(JSON.parse(current[2]).write,'confirm');
  assert.equal(current[3],0);
  assert(current[1]>beforeCopy.find(row=>row[0]===connection)[1]);
  assert.equal(JSON.parse(current[2]).defaultAccess,'structure');
  assert.deepEqual(read('SELECT id,scope FROM agent_grants'),beforeGrants);
  const restricted = update('structure-only');
  await receipt('write_records',restricted,'accessDenied');
  assert(!read('SELECT id FROM agent_write_requests').some(([id])=>id===restricted.requestId));
  unchanged();
  console.log('PASS 代入精确配置仅修改草稿，取消保留原策略，限制为结构后清单不变且拒绝写入');
  await click(access,'关闭 MCP 权限');
  await ui.closeResource();
  await ui.sidebar('DemoA');
  await ui.editGrant('DemoA','WriteTest');
  await restoreWritePolicy();
  const oldTarget = await pending('old-target-only');
  await click(approval,'仅允许本次');
  await approval.waitFor({state:'detached'});
  await receipt('write_request_status',oldTarget,'approved');
  unchanged();
  await click(page,'连接 DemoA · 更多操作');
  await click(page.locator('.sidebar-menu:popover-open'),'编辑连接');
  const newPath = join(root,'DemoB.db');
  await editor.locator('#database-path').fill(newPath);
  await click(editor,'保存');
  await editor.waitFor({state:'detached'});
  const saved = read("SELECT id,path FROM profiles WHERE name='DemoA'");
  assert.equal(saved.length,1);
  assert.equal(saved[0][0],connection);
  assert.equal(toNamespacedPath(saved[0][1]),toNamespacedPath(newPath));
  await receipt('write_request_status',oldTarget,'foreign');
  await receipt('write_records',oldTarget,'foreign');
  unchanged();
  console.log('PASS 切换数据库文件后原请求失效，新旧目标均无变化');

  if (approvalOnly) return;

  await verifyConnectionConflict();

  async function verifyConnectionConflict() {
    // 两个独立的 WebView 共用本轮临时工作区，旧预览不应覆盖另一窗口的新策略。
    const [[demoB]] = read("SELECT id FROM profiles WHERE name='DemoB'");
    await ui.sidebar('DemoB');
    await ui.editGrant('DemoB','WriteTest');
    await click(access,releaseConcurrency ? '查看结构' : '查询数据');
    await click(access,'预览并应用');
    await focused(confirm,'取消');
    await runDesktop('policy-second',async second=>{
      const otherUi=mcpUi(second,button);
      await otherUi.sidebar('DemoB');
      await otherUi.editGrant('DemoB','WriteTest');
      const otherAccess = second.locator('.agent-dialog');
      const otherConfirm = second.locator('.confirm-action');
      await click(otherAccess,'禁止访问');
      await click(otherAccess,'预览并应用');
      await focused(otherConfirm,'取消');
      await click(otherConfirm,'确认应用');
      await otherAccess.locator('.connection-feedback .success').waitFor();
      await click(otherAccess,'关闭 MCP 权限');
      await otherUi.closeResource();
    });
    const committed = savedModes();
    assert.equal(JSON.parse(committed.find(row=>row[0]===demoB)[2]).defaultAccess,'deny');
    await click(confirm,'确认应用');
    await access.locator('.connection-feedback').getByText(/请刷新|重新预览|已变更/).first().waitFor();
    assert.deepEqual(savedModes(),committed);
    await click(access,'重新读取');
    await focused(confirm,'取消');
    await click(confirm,'取消');
    await confirm.waitFor({state:'detached'});
    await click(access,'重新读取');
    await click(confirm,'放弃草稿');
    await access.locator('[data-rule=deny][aria-pressed=true]').waitFor();
    assert.deepEqual(savedModes(),committed);
    unchanged();
    await click(access,'关闭 MCP 权限');
    await ui.closeResource();
    console.log('PASS 两个桌面窗口并发编辑同一连接，旧预览提交受阻，取消重读保留草稿，明确放弃后显示新策略');
  }
}
