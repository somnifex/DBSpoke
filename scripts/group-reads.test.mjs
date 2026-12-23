import { test } from 'node:test';
import assert from 'node:assert/strict';
import { fixturesFor, verifyReads } from './verify-group-reads.mjs';

const fixtures = [10, 100].flatMap(size => {
  const names = Array.from({length: size}, (_, i) => '组' + size + '-' + String(i + 1).padStart(3, '0'));
  return fixturesFor(size, names, new Map(names.map(name => [name, 'ref-' + name])));
});
const exceptions = new Set([10003, 10009, 100003, 100017, 100042, 100068, 100099]);
function simulate(restricted, fault = '') {
  const visited = new Set();
  const call = async (op, args, expected = 'ok') => {
    if (op === 'list_connections') {
      const connections = fixtures.filter(f => !restricted || !exceptions.has(f.order))
        .map(f => ({id: f.id, name: f.name, query: true})).reverse();
      if (fault === '交换标识') [connections[0].id, connections[1].id] = [connections[1].id, connections[0].id];
      if (fault === '混入组外连接') connections.push({id:'outside', name:'组外', query:true});
      return {connections};
    }
    const i = fixtures.findIndex(f => f.id === args.connection);
    assert(i >= 0);
    const order = i < 10 ? i + 10001 : i - 10 + 100001;
    const blocked = restricted && exceptions.has(order);
    const field = args.fields?.[0];
    if (op === 'read_records') {
      assert.deepEqual(args.fields, [field]);
      assert(['id', 'status', 'note'].includes(field));
      visited.add(order + '/' + field);
    }
    if (fault === '服务超时' && blocked) throw Error('超时');
    if (fault === '原目标仍能读取' && order === 100099 && op === 'read_records') return {rows:[[{value:order}]]};
    if ((fault === '越权字段' && field === 'note' && !blocked) ||
        (fault === '状态可读' && field === 'status' && order === 100100) ||
        (fault === '例外备注可读' && field === 'note' && order === 100099)) return {rows:[[{value:'模拟值'}]]};
    assert.equal(expected, blocked || field === 'note' || field === 'status' ? 'denied' : 'ok');
    if (expected === 'denied') return;
    if (op === 'list_objects') return {objects:[{name:'orders'}]};
    if (op === 'describe_object') return {fields:[{name:'id'}]};
    assert.equal(op, 'read_records');
    return {rows:[[{value: fault === '串库' && order === 100100 ? 100001 : order}]]};
  };
  return {call, visited};
}

test('逐库核对两把密钥，例外仍须按原 ID 读取', async () => {
  for (const restricted of [true, false]) {
    const {call, visited} = simulate(restricted);
    assert.deepEqual(await verifyReads(call, fixtures, restricted), restricted ? {visible:103, denied:7} : {visible:110, denied:0});
    assert.equal(visited.size, 110 * 3);
  }
});
for (const fault of ['串库','原目标仍能读取','越权字段','状态可读','例外备注可读','交换标识','混入组外连接','服务超时']) {
  test('发现' + fault, async () => {
    await assert.rejects(verifyReads(simulate(true, fault).call, fixtures, true));
  });
}
test('发现另一把密钥被误收紧', async () => {
  await assert.rejects(verifyReads(simulate(true).call, fixtures, false));
});
