import assert from 'node:assert/strict';
import test from 'node:test';
import { acceptTask, isPolling, updateTask } from '../src/searchTasks.ts';

const original = { revision: 'a', endpoint: 'https://one.example', name: '原连接', index: 'books', uid: '42' };
const current = { ...original, revision: 'b', endpoint: 'https://two.example', name: '新连接' };
const result = { status: 'succeeded', affected: 1, error: null };

test('新目标收到相同任务编号，旧目标的迟到回执只更新原记录', () => {
  const tasks = acceptTask([original], current);
  const updated = updateTask(tasks, original, { result });
  assert.deepEqual(updated, [current, { ...original, result }]);
  assert.ok(isPolling(updated[0]));
  assert.ok(!isPolling(updated[1]));
  assert.deepEqual(updateTask([current], original, { result }), [current]);
});

test('更换凭据后同地址同号任务相互独立，旧索引和已替换的任务响应丢弃', () => {
  const changed = { ...original, revision: 'new-key' };
  const tasks = acceptTask([original], changed);
  assert.deepEqual(updateTask(tasks, { ...changed, index: 'other' }, { result }), tasks);
  const next = { ...changed, uid: '43' };
  const replaced = acceptTask(tasks, next);
  assert.deepEqual(updateTask(replaced, changed, { result }), [next, original]);
});

test('状态读取失败后手动复查原任务，所有终态停止轮询', () => {
  const processing = { ...original, result: { status: 'processing', affected: null, error: null } };
  const failed = updateTask([processing], original, { error: '读取失败' });
  assert.ok(!isPolling(failed[0]));
  const retry = updateTask(failed, original, { error: undefined });
  assert.ok(isPolling(retry[0]));
  assert.equal(retry[0].result.status, 'processing');
  for (const status of ['succeeded', 'failed', 'canceled']) {
    const [done] = updateTask(retry, original, { result: { ...result, status } });
    assert.ok(!isPolling(done));
  }
});
