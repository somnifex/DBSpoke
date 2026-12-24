import assert from 'node:assert/strict';
import test from 'node:test';
import { changeScope, differences, fieldCount, groupCheck, indexDirectory, objectCheck, objectKey, risk } from '../src/agentScope.ts';

const table = (schema, name = 'orders') => ({ schema, name, kind: 'table' });
const left = table('a'),
  right = table('b');
const columns = (names) => names.map((name) => ({ name, declaredType: 'TEXT' }));
const catalog = new Map([left, right].map((item) => [objectKey(item), columns(['id', 'name', 'mobile', 'email'])]));
const grant = (schema, fields, query = false) => ({ schema, name: 'orders', fields, query });

test('目录索引区分同名对象，保持批次顺序，重新读取不沿用旧目标', () => {
  const plain = table(null, 'a / orders');
  const objects = [right, plain, left];
  const { items, byKey } = indexDirectory(objects);
  assert.deepEqual(items.map(item => item.label), ['b / orders', 'a / orders', 'a / orders']);
  assert.equal(byKey.size, objects.length);
  items.forEach(({ key, object }, i) => {
    assert.equal(object, objects[i]);
    assert.equal(byKey.get(key), objects[i]);
    assert.equal(key, objectKey(objects[i]));
  });
  const fresh = table('a');
  const refreshed = indexDirectory([fresh]);
  assert.equal(refreshed.byKey.get(objectKey(left)), fresh);
  assert.equal(refreshed.byKey.has(objectKey(right)), false);
  assert.equal(byKey.get(objectKey(left)), left);
});

test('字段名、备注和附加字面词只在本地匹配', () => {
  for (const name of ['userPassword', 'secret', 'apiKey', 'id_card', 'bankCardNumber', 'phone', '令牌', '客户手机号'])
    assert.equal(risk(name), '高风险');
  assert.equal(risk('note', '身份证号码'), '高风险');
  assert.equal(risk('email'), '请留意');
  assert.equal(risk('compass'), '');
  assert.equal(risk('abc', '', ['.*']), '');
  assert.equal(risk('org_code', '', ['ORG_']), '高风险');
});

test('对象与 Schema 三态反映选中字段，未加载、字段替换与缺项不会误报全选', () => {
  const { items } = indexDirectory([left, right]);
  const selected = grant('a', ['id', 'name']);
  const states = new Map();
  assert.equal(groupCheck(items, states), 'none');
  assert.equal(objectCheck(undefined, columns(['id'])), 'none');
  assert.equal(objectCheck(selected, undefined), 'partial');
  assert.equal(objectCheck(selected, columns(['id', 'new'])), 'partial');
  assert.equal(objectCheck(selected, catalog.get(objectKey(left))), 'partial');
  states.set(objectKey(left), objectCheck(selected, columns(['name', 'id'])));
  assert.equal(groupCheck(items, states), 'partial');
  states.set(objectKey(right), 'partial');
  assert.equal(groupCheck(items, states), 'partial');
  states.set(objectKey(right), 'all');
  assert.equal(groupCheck(items, states), 'all');
  assert.equal(objectCheck(grant('a', ['id'], true), columns(['id', 'a.b']), true), 'all');
});

test('勾选直接补齐非敏感字段，保留已有手选和读写边界，失败整批不变', () => {
  const original = [grant('a', ['mobile'])];
  const result = changeScope(original, [left, right], catalog, 'selectQuery', false, '', ['name']);
  assert.deepEqual(result.scope, [grant('a', ['id', 'mobile']), grant('b', ['id'], true)]);
  assert.equal(result.excluded, 5);
  assert.deepEqual(changeScope([], [left], catalog, 'select').scope, [grant('a', ['id', 'name'])]);
  assert.deepEqual(changeScope([], [{ ...left, kind: 'view' }], catalog, 'selectQuery').scope, [grant('a', ['id', 'name'])]);
  assert.deepEqual(changeScope([], [left], new Map([[objectKey(left), columns(['foo.bar', 'id'])]]), 'selectQuery', true).scope,
    [grant('a', ['id'], true)]);
  const failed = new Map(catalog);
  failed.delete(objectKey(right));
  assert.throws(() => changeScope(original, [left, right], failed, 'select'), /加载完成/);
  failed.set(objectKey(right), columns(['password']));
  assert.throws(() => changeScope(original, [left, right], failed, 'select'), /没有符合条件/);
  failed.set(objectKey(right), Array.from({length:101}, (_,i) => ({name: 'field_' + i})));
  assert.throws(() => changeScope(original, [left, right], failed, 'select'), /100 个字段/);
  assert.deepEqual(original, [grant('a', ['mobile'])]);
  assert.deepEqual(changeScope(result.scope, [right], new Map(), 'remove').scope, [result.scope[0]]);
});

test('同名对象分开选择，批量只读不扩大已选范围或隐式开放高风险字段', () => {
  const old = [grant('a', ['id', 'mobile'])];
  const result = changeScope(old, [left, right], catalog, 'query', false, '', ['name']);
  assert.deepEqual(result, { scope: [grant('a', ['id'], true), grant('b', ['id', 'email'], true)], excluded: 3 });
  assert.deepEqual(old, [grant('a', ['id', 'mobile'])]);
  const explicit = [grant('a', ['mobile'], true)];
  assert.deepEqual(changeScope(explicit, [left], catalog, 'query').scope, explicit);
  assert.deepEqual(changeScope(explicit, [], catalog, 'remove').scope, explicit);
});

test('筛选、排除、移除只修改指定对象，空输入不提交', () => {
  const old = changeScope([], [left, right], catalog, 'structure').scope;
  assert.equal(fieldCount(old), 8);
  const filtered = changeScope(old, [right], catalog, 'sensitive').scope;
  assert.deepEqual(filtered[1].fields, ['id', 'name']);
  const result = changeScope(filtered, [left, right], new Map(), 'exclude', false, ' name，id ').scope;
  assert.deepEqual(result, [grant('a', ['mobile', 'email'])]);
  assert.deepEqual(changeScope(result, [left], catalog, 'remove').scope, []);
  assert.throws(() => changeScope(old, [left], catalog, 'exclude', false, '， '), /填写/);
  assert.throws(() => changeScope(old, [left, right], new Map(), 'query'), /加载完成/);
  assert.throws(() => changeScope([grant('a', ['gone'])], [left], catalog, 'query'), /字段已变化/);
});

test('跨表排除保留未选对象，支持中英文逗号、换行、重复字段和含空格的字段名', () => {
  const old = [grant('a', ['order id', 'id', 'name', 'email'], true), grant('b', ['id', 'email'])];
  for (const separator of [',', '，', '\n', '\r\n', '\r']) {
    const names = [' id', 'name ', '', 'email', 'email'].join(separator);
    const result = changeScope(old, [left], new Map(), 'exclude', false, names);
    assert.deepEqual(result.scope, [grant('a', ['order id'], true), old[1]]);
    assert.equal(fieldCount(old), 6);
  }
});

test('100 个对象与每对象 100 字段为硬上限，错误不改变原范围', () => {
  const items = Array.from({ length: 101 }, (_, i) => table(String(i)));
  const names = Array.from({ length: 100 }, (_, i) => String(i));
  const data = new Map(items.map((item) => [objectKey(item), columns(names)]));
  const result = changeScope([], items.slice(0, 100), data, 'query').scope;
  assert.equal(fieldCount(result), 10000);
  assert.throws(() => changeScope(result, items.slice(100), data, 'query'), /100 个对象/);
  data.get(objectKey(items[0])).push({ name: 'overflow' });
  assert.throws(() => changeScope([], [items[0]], data, 'structure'), /100 个字段/);
  assert.equal(fieldCount(result), 10000);
});

test('按动作预览差异，结构专用对象和索引路径不会被批量升级', () => {
  const before = [grant('a', ['id']), grant('b', ['id', 'name'])];
  const after = [grant('a', ['id'], true), grant('b', ['id', 'email'])];
  assert.deepEqual(differences(before, after), {
    added: [after[0], grant('b', ['email'])],
    removed: [before[0], grant('b', ['name'])],
    same: [grant('b', ['id'])],
  });
  assert.throws(() => changeScope([], [{ ...left, kind: 'view' }], catalog, 'query'), /只支持查看结构/);
  const paths = new Map([[objectKey(left), columns(['foo.bar', 'obj.*', 'id'])]]);
  assert.deepEqual(changeScope([], [left], paths, 'query', true).scope, [grant('a', ['id'], true)]);
  assert.throws(() => changeScope([grant('a', ['foo.bar'])], [left], paths, 'query', true), /仅结构字段/);
});
