// 仅使用桌面测试创建的 SQLite 库和密钥，验证暂停后恢复也不能交付旧请求的结果。
import assert from 'node:assert/strict';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { setTimeout as delay } from 'node:timers/promises';

// DELETE 日志模式下，只要还有读事务，就不能取得排他锁。探测成功时立即回滚。
function hasReader(db) {
  try { db.exec('BEGIN EXCLUSIVE'); }
  catch (error) {
    if (error.errcode === 5) return true;
    throw error;
  }
  db.exec('ROLLBACK');
  return false;
}

export async function verifyInflight({ page, click, read, root, connection, client, http, stdio }) {
  const settings = page.locator('.settings');
  const dialog = page.locator('.confirm-action');
  const state = () => read('SELECT id,paused,generation FROM agent_clients');
  const audit = () => read("SELECT grant_id,connection,succeeded,returned_rows FROM agent_audit WHERE operation='read_records' ORDER BY id");
  const query = { connection, object:'orders', fields:['id','note'], sort:[{field:'note',descending:true}], limit:1 };
  const expected = [[{type:'integer',value:'1600000'},{type:'text',value:'zz-test-1600000'}]];
  const fixture = new DatabaseSync(join(root,'DemoA.db'), {timeout:0});
  try {
    assert.equal(fixture.prepare('PRAGMA journal_mode').get().journal_mode,'delete');
    assert.equal(fixture.prepare('SELECT count(*) AS n FROM orders WHERE id>=1000001').get().n,0);
    // 让无索引排序持续到 UI 保存暂停。通过实际锁和审计检查时序，不依靠固定延时。
    fixture.exec(`WITH RECURSIVE seq(i) AS (SELECT 1000001 UNION ALL SELECT i+1 FROM seq WHERE i<1600000)
      INSERT INTO orders SELECT i,'zz-test-' || i,'test' FROM seq`);
    await click(page.locator('.titlebar'), 'MCP 与 AI');
    await settings.locator('.mcp-more > summary').click();
    const grants = read('SELECT id,client,connection,scope FROM agent_grants');
    assert.equal(grants.length,1);
    for (const [label,send] of [['HTTP',http],['stdio',stdio]]) {
      async function validRead() {
        const reply = await send(query);
        assert(!reply.error && !reply.result?.isError, label + ' 对照读取失败');
        const data = reply.result.structuredContent ?? JSON.parse(reply.result.content[0].text);
        assert.deepEqual(data.rows,expected);
      }
      await validRead();
      const before = audit();
      assert.deepEqual(before.at(-1),[client,connection,1,1]);
      const [[key,paused,generation]] = state();
      assert.equal(key,client);
      assert.equal(paused,0);
      await click(settings,'暂停密钥');
      const approve = dialog.getByRole('button',{name:'确认暂停密钥',exact:true});
      await approve.waitFor();
      assert(!hasReader(fixture));
      let complete = false;
      const inflight = send(query).finally(()=>{ complete = true; });
      const start = performance.now();
      try {
        while (!hasReader(fixture)) {
          assert(!complete && performance.now()-start < 2500, label + ' 未观测到读取锁');
          await delay(3);
        }
        await approve.evaluate(node=>node.click());
        while (state()[0][1] === 0) {
          assert(!complete && performance.now()-start < 2500, label + ' 暂停未及时生效');
          await delay(2);
        }
        assert.deepEqual(state(),[[client,1,generation+1]]);
        assert(hasReader(fixture),label + ' 暂停成功时读取已结束，本次不能证明并发');
        assert.deepEqual(audit(),before);
        const reply = await inflight;
        assert.equal(reply.result,undefined);
        assert.equal(reply.error?.code,-32602);
        assert.equal(reply.error.message,'此请求超出 Agent 授权范围或授权已撤销');
        assert(!JSON.stringify(reply).includes('zz-test-'));
        assert.deepEqual(audit().slice(before.length),[[client,connection,0,null]]);
      } finally { await inflight.catch(()=>{}); }
      await click(settings,'恢复密钥');
      await click(dialog,'确认恢复密钥');
      await settings.getByText('已完成恢复密钥',{exact:true}).waitFor();
      assert.deepEqual(state(),[[client,0,generation+2]]);
      assert.deepEqual(read('SELECT id,client,connection,scope FROM agent_grants'),grants);
      await validRead();
      assert.deepEqual(audit().slice(before.length),[[client,connection,0,null],[client,connection,1,1]]);
      console.log('PASS',label,'持有读锁期间暂停密钥，结果拒绝交付，审计无行数，恢复后新请求成功');
    }
    // 两个客户端同时请求，恢复时旧请求仍未结算。此时只检查当前暂停标志不足以拒绝旧请求。
    const before = audit();
    const [[, ,generation]] = state();
    await click(settings,'暂停密钥');
    const pause = dialog.getByRole('button',{name:'确认暂停密钥',exact:true});
    await pause.waitFor();
    assert(!hasReader(fixture));
    const pending = Promise.allSettled([http(query),stdio(query)]);
    const started = performance.now();
    try {
      while (!hasReader(fixture)) {
        assert(performance.now()-started < 2500,'未观测到并发查询的读锁');
        await delay(3);
      }
      await pause.evaluate(node=>node.click());
      const resume = settings.locator('.pause-key:enabled').filter({hasText:'恢复密钥'});
      await resume.waitFor();
      assert.deepEqual(state(),[[client,1,generation+1]]);
      await resume.evaluate(node=>node.click());
      await dialog.getByRole('button',{name:'确认恢复密钥',exact:true}).evaluate(node=>node.click());
      while (state()[0][1] === 1) {
        assert(performance.now()-started < 2500,'恢复超时');
        await delay(2);
      }
      assert.deepEqual(state(),[[client,0,generation+2]]);
      assert(hasReader(fixture),'恢复时并发查询已结束，未覆盖预期时序');
      assert.deepEqual(audit(),before);
      for (const result of await pending) {
        if (result.status === 'rejected') throw result.reason;
        const reply = result.value;
        assert.equal(reply.result,undefined);
        assert.equal(reply.error?.code,-32602);
        assert.equal(reply.error.message,'此请求超出 Agent 授权范围或授权已撤销');
        assert(!JSON.stringify(reply).includes('zz-test-'));
      }
      assert.deepEqual(audit().slice(before.length),[[client,connection,0,null],[client,connection,0,null]]);
      for (const reply of await Promise.all([http(query),stdio(query)])) {
        const data = reply.result.structuredContent ?? JSON.parse(reply.result.content[0].text);
        assert.deepEqual(data.rows,expected);
      }
      assert.deepEqual(audit().slice(before.length+2),[[client,connection,1,1],[client,connection,1,1]]);
      console.log('PASS HTTP 与 stdio 同时读取，暂停后立即恢复，两个旧请求均被拒绝，两个新请求均成功');
    } finally { await pending; }
    await click(settings,'完成');
    fixture.exec('DELETE FROM orders WHERE id BETWEEN 1000001 AND 1600000');
  } finally { fixture.close(); }
}
