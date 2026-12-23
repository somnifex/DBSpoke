import assert from 'node:assert/strict';
import test from 'node:test';
import { formatRecord, recordFields, recordSummary } from '../src/recordFields.ts';

test('消息 JSON 格式化保留重复键、指数、大整数和字面量中的空格', () => {
  const source = String.raw`{"id":9223372036854775807,"id":1.40e+03,"v":["x, }\"  a",{},[]]}`;
  const pretty = formatRecord(source);
  assert.ok(pretty.includes('\n  "id": 9223372036854775807,\n  "id": 1.40e+03,'));
  assert.ok(pretty.includes(String.raw`"x, }\"  a"`));
  assert.deepEqual(JSON.parse(pretty), JSON.parse(source));
  assert.equal(formatRecord('not JSON'),undefined);
  assert.equal(formatRecord('{"k":1,}'),undefined);
});

test('字段按原文保留大整数、指数、空键、转义、嵌套内容与重复键', () => {
  const nested = String.raw`[ { "a":"x,}\"[]", "b":false }, null ]`;
  const source = String.raw` { "": 9007199254740993, "a\"b":${nested}, "": -1.23400e+103, "path":"a\\b" } `;
  assert.deepEqual(recordFields(source), [
    { name:'', raw:'9007199254740993' }, { name:'a"b', raw:nested },
    { name:'', raw:'-1.23400e+103' }, { name:'path', raw:String.raw`"a\\b"` },
  ]);
});

test('记录优先显示声明的主键，摘要有长度限制，非对象可回看原文', () => {
  const source = `{"id":1,"_id":9007199254740993,"name":"${'甲'.repeat(500)}","info":{"array":[1,2]}}`;
  const summary = recordSummary(source, '_id');
  assert.equal(summary.title, '_id  9007199254740993');
  assert.ok(summary.detail.length < 150 && summary.detail.includes('…'));
  assert.equal(recordFields(source, 2).length, 2);
  for (const raw of ['null', '{}', '[]', '未结构化内容', '{"k":1,}']) {
    assert.deepEqual(recordFields(raw), []);
    assert.equal(recordSummary(raw).title, raw);
  }
});
