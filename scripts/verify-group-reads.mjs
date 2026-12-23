import assert from 'node:assert/strict';

// 预期值来自独立工作区的连接目录和合成样本编号，不从客户端响应反推。
export function fixturesFor(size, names, ids) {
  const exceptions = {10: [3, 9], 100: [3, 17, 42, 68, 99]}[size];
  assert(exceptions && names.length === size);
  const fixtures = names.map((name, i) => {
    const n = i + 1;
    assert(name.endsWith('-' + String(n).padStart(3, '0')), '连接顺序错误');
    const id = ids.get(name);
    assert(typeof id === 'string' && id.length > 0, '缺少连接 ID ' + name);
    return {name, id, order: size * 1000 + n, exception: exceptions.includes(n)};
  });
  assert.equal(new Set(fixtures.map(f => f.id)).size, size, '重复连接 ID');
  return fixtures;
}

export async function verifyReads(call, fixtures, restricted) {
  const hidden = f => restricted && f.exception;
  const visible = fixtures.filter(f => !hidden(f));
  const {connections} = await call('list_connections');
  const byId = (a, b) => a[0].localeCompare(b[0]);
  assert.deepEqual(connections.map(c => [c.id, c.name, c.query]).sort(byId),
    visible.map(c => [c.id, c.name, true]).sort(byId), '连接 ID、可见名单或查询权限不符');
  // httpClient 对授权错误、网络失败和其他服务错误分别处理。
  const deny = async (tool, args) => assert.equal(await call(tool, args, 'denied'), undefined, '预期授权拒绝');
  for (const f of fixtures) {
    const target = {connection: f.id, object: 'orders'};
    const query = {...target, fields: ['id'], limit: 1};
    try {
      // 始终按原连接 ID 逐字段核对，包括已从目录隐藏的例外。
      for (const field of ['status', 'note']) {
        await deny('read_records', {...query, fields: [field]});
      }
      if (hidden(f)) {
        await deny('list_objects', {connection: f.id});
        await deny('describe_object', target);
        await deny('read_records', query);
        continue;
      }
      const {objects} = await call('list_objects', {connection: f.id});
      assert.deepEqual(objects.map(o => o.name), ['orders']);
      const {fields} = await call('describe_object', target);
      assert.deepEqual(fields.map(field => field.name), ['id']);
      const {rows} = await call('read_records', query);
      assert.deepEqual(rows.map(row => row.map(cell => String(cell.value))), [[String(f.order)]]);
    } catch (cause) {
      throw new Error('连接核对失败 ' + f.name, {cause});
    }
  }
  return {visible: visible.length, denied: fixtures.length - visible.length};
}
