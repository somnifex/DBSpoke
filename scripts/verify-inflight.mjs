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

export async function verifyInflight({ page, ui, click, read, root, connection, second, client, http, stdio }) {
  const settings = ui.area;
  const dialog = page.locator('.confirm-action');
  const state = () => read('SELECT id,paused,generation FROM agent_clients');
  const audit = () => read("SELECT grant_id,connection,succeeded,returned_rows FROM agent_audit WHERE operation='read_records' ORDER BY id");
  const query = { connection, object:'orders', fields:['id','note'], sort:[{field:'note',descending:true}], limit:1 };
  const expected = prefix => [[{type:'integer',value:'1600000'},{type:'text',value:prefix+'1600000'}]];
  const otherQuery = {...query,connection:second};
  const other = new DatabaseSync(join(root,'DemoB.db'), {timeout:0});
  const fixture = new DatabaseSync(join(root,'DemoA.db'), {timeout:0});
  try {
    // 不用固定延时。单库的排他锁失败只能证明至少有一个读者，不能证明两种传输均已开始查询。
    for (const [db,prefix] of [[fixture,'zz-test-A-'],[other,'zz-test-B-']]) {
      assert.equal(db.prepare('PRAGMA journal_mode').get().journal_mode,'delete');
      assert.equal(db.prepare('SELECT count(*) AS n FROM orders WHERE id>=1000001').get().n,0);
      db.prepare(`WITH RECURSIVE seq(i) AS (SELECT 1000001 UNION ALL SELECT i+1 FROM seq WHERE i<1600000)
        INSERT INTO orders SELECT i,? || i,'test' FROM seq`).run(prefix);
    }
    await ui.open();
    await ui.select('WriteTest');
    await click(settings, '密钥设置');
    const grants = read('SELECT id,client,connection,scope FROM agent_grants');
    assert.deepEqual(grants.map(row=>row[2]).sort(),[connection,second].sort());
    for (const [label,send] of [['HTTP',http],['stdio',stdio]]) {
      async function validRead() {
        const reply = await send(query);
        assert(!reply.error && !reply.result?.isError, label + ' 对照读取失败');
        const data = reply.result.structuredContent ?? JSON.parse(reply.result.content[0].text);
        assert.deepEqual(data.rows,expected('zz-test-A-'));
      }
      await validRead();
      const before = audit();
      assert.deepEqual(before.at(-1),[client,connection,1,1]);
      const [[key,paused,generation]] = state();
      assert.equal(key,client);
      assert.equal(paused,0);
      await click(settings,'暂停密钥');
      const approve = dialog.getByRole('button',{name:'暂停密钥',exact:true});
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
        assert.equal(reply.error,undefined);
        assert.equal(reply.result.isError,true);
        assert.equal(reply.result.structuredContent.message,'此请求超出 Agent 授权范围或授权已撤销');
        assert(!JSON.stringify(reply).includes('zz-test-'));
        assert.deepEqual(audit().slice(before.length),[[client,connection,0,null]]);
      } finally { await inflight.catch(()=>{}); }
      await click(settings,'恢复密钥');
      await click(dialog,'恢复密钥');
      await settings.getByText('已恢复密钥 · WriteTest',{exact:true}).waitFor();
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
    const pause = dialog.getByRole('button',{name:'暂停密钥',exact:true});
    await pause.waitFor();
    assert(!hasReader(fixture) && !hasReader(other));
    const bothReading = () => hasReader(fixture) && hasReader(other);
    // 审计落库的先后次序由调度决定，逐库核对结果和行数。
    const byTarget = (a,b) => a[1].localeCompare(b[1]);
    function checkAudit(offset, success) {
      const entries = [connection,second].map(id => [client,id,success,success ? 1 : null]);
      assert.deepEqual(audit().slice(offset).sort(byTarget),entries.sort(byTarget));
    }
    const pending = Promise.allSettled([http(query),stdio(otherQuery)]);
    const started = performance.now();
    try {
      while (!bothReading()) {
        assert(performance.now()-started < 2500,'未同时观测到两个库的读锁');
        await delay(3);
      }
      await pause.evaluate(node=>node.click());
      const resume = settings.locator('.pause-key:enabled').filter({hasText:'恢复密钥'});
      await resume.waitFor();
      assert.deepEqual(state(),[[client,1,generation+1]]);
      await resume.evaluate(node=>node.click());
      await dialog.getByRole('button',{name:'恢复密钥',exact:true}).evaluate(node=>node.click());
      while (state()[0][1] === 1) {
        assert(performance.now()-started < 2500,'恢复超时');
        await delay(2);
      }
      assert.deepEqual(state(),[[client,0,generation+2]]);
      assert(bothReading(),'恢复时未同时持有两个库的读锁，未覆盖预期时序');
      assert.deepEqual(audit(),before);
      for (const result of await pending) {
        if (result.status === 'rejected') throw result.reason;
        const reply = result.value;
        assert.equal(reply.error,undefined);
        assert.equal(reply.result.isError,true);
        assert.equal(reply.result.structuredContent.message,'此请求超出 Agent 授权范围或授权已撤销');
        assert(!JSON.stringify(reply).includes('zz-test-'));
      }
      checkAudit(before.length,0);
      const replies = await Promise.all([http(query),stdio(otherQuery)]);
      for (const [i,reply] of replies.entries()) {
        const data = reply.result.structuredContent ?? JSON.parse(reply.result.content[0].text);
        assert.deepEqual(data.rows,expected(i === 0 ? 'zz-test-A-' : 'zz-test-B-'));
      }
      checkAudit(before.length+2,1);
      console.log('PASS HTTP 与 stdio 同时读取，暂停后立即恢复，两个旧请求均被拒绝，两个新请求均成功');
    } finally { await pending; }
    await ui.close();
    for (const db of [fixture,other]) db.exec('DELETE FROM orders WHERE id BETWEEN 1000001 AND 1600000');
  } finally { fixture.close(); other.close(); }
}
