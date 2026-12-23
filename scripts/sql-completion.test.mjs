import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import test from 'node:test';
import { build } from 'esbuild';

// 使用实际私有补全函数和同一组 CodeMirror 实例，避免为测试增加产品接口。
const result = await build({
  stdin: { contents: [
    "export { catalogCompletion, dialectFor, scheduleSqliteCatalog, editorHighlighter } from './src/Editor';",
    "export { EditorState } from '@codemirror/state';",
    "export { CompletionContext } from '@codemirror/autocomplete';",
    "export { ensureSyntaxTree } from '@codemirror/language';",
    "export { classHighlighter, highlightTree, tags } from '@lezer/highlight';",
    "export { sql } from '@codemirror/lang-sql';",
  ].join('\n'), resolveDir: fileURLToPath(new URL('../', import.meta.url)), loader: 'ts' },
  bundle: true, platform: 'node', format: 'esm', write: false, jsx: 'automatic',
  define: {'process.env.NODE_ENV': '"production"'},
  plugins: [{name: 'actual-completion', setup(plugin) {
    plugin.onLoad({filter: /[/\\]Editor\.tsx$/}, ({path}) => ({loader: 'tsx',
      contents: readFileSync(path, 'utf8') + '\nexport { catalogCompletion, dialectFor, scheduleSqliteCatalog, editorHighlighter };'}));
  }}],
});
const {catalogCompletion, dialectFor, scheduleSqliteCatalog, EditorState, CompletionContext, ensureSyntaxTree, sql,
  classHighlighter, highlightTree, tags, editorHighlighter} =
  await import('data:text/javascript;base64,' + Buffer.from(result.outputFiles[0].text).toString('base64'));

test('SQL 高亮保留主题用色且不装饰无样式的标识符和标点', () => {
  const css = readFileSync(new URL('../src/style.css', import.meta.url), 'utf8');
  const styled = new Set(css.match(/tok-[\w-]+/g));
  const visible = classes => (classes ?? '').split(' ').filter(name => styled.has(name)).join(' ');
  for (const tag of [...Object.values(tags).filter(tag => typeof tag !== 'function'), tags.special(tags.string)]) {
    assert.equal(editorHighlighter.style([tag]) ?? '', visible(classHighlighter.style([tag])));
  }
  const doc = "SELECT [id], col, 42, '中文', true, NULL, a + b FROM orders WHERE a = 3; -- 备注\n" +
    'CREATE TABLE t (id INTEGER, name VARCHAR(10)); /* end */';
  for (const driver of ['sqlite', 'mysql', 'postgres', 'sqlserver', 'oracle', 'hive', 'firebird']) {
    const state = EditorState.create({doc, extensions: sql({dialect: dialectFor(driver)})});
    const tree = ensureSyntaxTree(state, doc.length, 1000);
    const paint = (highlighter, color) => {
      const styles = Array(doc.length).fill('');
      let spans = 0;
      highlightTree(tree, highlighter, (from, to, classes) => {
        styles.fill(color(classes), from, to);
        spans++;
      });
      return {styles, spans};
    };
    const before = paint(classHighlighter, visible);
    const after = paint(editorHighlighter, name => name);
    assert.deepEqual(after.styles, before.styles, driver);
    assert.ok(after.spans < before.spans, driver);
  }
});

const backtick = String.fromCharCode(96);
const names = ['id', '中文列', 'with space', 'a.b', 'a"b', 'a' + backtick + 'b', 'a]b', '__proto__'];
const catalog = {defaultSchema:'main', tables:['main', 'aux'].flatMap(schema => ['orders', 'items'].map(table =>
  [schema, table, names.concat(schema + '_' + table)]))};
function quoted(name, open, driver) {
  if (driver === 'sqlite' && open === '[' && name.includes(']')) return quoted(name, '"');
  const close = open === '[' ? ']' : open;
  return open + name.replaceAll(close, close + close) + close;
}
async function complete(driver, data, schema, template, extension) {
  const pos = template.indexOf('▮');
  assert.ok(pos >= 0);
  const state = EditorState.create({doc:template.replace('▮', ''), selection:{anchor:pos},
    extensions:[sql({dialect:dialectFor(driver)}), extension ?? catalogCompletion(driver, data, schema)]});
  assert.ok(ensureSyntaxTree(state, state.doc.length, 1000));
  const sources = state.languageDataAt('autocomplete', pos);
  const result = await sources.at(-1)(new CompletionContext(state, pos, true));
  return {state, result};
}

test('千表目录按表展开字段，重复请求复用候选，切换目录重新生成', async () => {
  const reads = new Set();
  const tables = Array.from({length:1000}, (_, i) => {
    const columns = [...names, 'column'+i];
    Object.defineProperty(columns, 0, {get: () => { reads.add(i); return 'id'; }});
    return ['main', 'table'+i, Object.freeze(columns)];
  });
  const large = {defaultSchema:'main', tables};
  const extension = catalogCompletion('sqlite', large, null);
  const options = async template => (await complete('sqlite', large, null, template, extension)).result.options;
  const list = await options('SELECT * FROM main.▮');
  assert.equal(list.length, 1000);
  assert.equal(reads.size, 0);
  const first = await options('SELECT t.▮ FROM table999 t');
  assert.deepEqual([...reads], [999]);
  assert.deepEqual(first.map(option => option.identifier), [...names, 'column999']);
  reads.clear();
  assert.equal(await options('SELECT main.table999.▮'), first);
  assert.equal(reads.size, 0);
  const second = await options('SELECT table0.▮');
  assert.deepEqual([...reads], [0]);
  assert.equal(second[0], first[0]);
  assert.equal(second.at(-1).identifier, 'column0');
  const unique = new Set();
  for (let i=0; i<1000; i++) {
    const columns = await options('SELECT table' + i + '.▮');
    assert.equal(columns.length, names.length+1);
    assert.equal(columns.at(-1).identifier, 'column'+i);
    names.forEach((_, index) => assert.equal(columns[index], first[index]));
    unique.add(columns.at(-1));
  }
  assert.equal(unique.size, 1000);
  const fresh = await complete('sqlite', large, null, 'SELECT table0.▮');
  assert.notEqual(fresh.result.options[0], first[0]);
  const mysql = await complete('mysql', large, null, 'SELECT table0.▮');
  assert.equal(mysql.result.options[0].apply, backtick + 'id' + backtick);
});

test('空表不展示占位项，同表重复字段按首次出现顺序去重', async () => {
  const data = {defaultSchema:'main', tables:[['main','empty_table',[]], ['main','items',['z','a','z']],
    ['main','items',['a','b']]]};
  for (const template of ['SELECT empty_table.▮', 'SELECT empty_table.[▮]']) {
    const {result} = await complete('sqlite', data, null, template);
    assert.deepEqual(result.options, []);
  }
  const {result} = await complete('sqlite', data, null, 'SELECT items.[▮]');
  assert.deepEqual(result.options.map(option => option.label), ['[z]', '[a]', '[b]']);
  assert.ok(result.options.every(option => !('fields' in option)));
});

test('交错目录合并同表字段，保留顺序且不改写原目录或混入其他库', async () => {
  const data = {defaultSchema:'main', tables:[
    ['main','orders',Object.freeze(['b','a'])], ['aux','orders',['other']],
    ['main','items',['id']], ['main','orders',['c']],
  ]};
  for (const [schema, expected] of [[null,['b','a','c']],['aux',['other']]]) {
    const {result} = await complete('sqlite', data, schema, 'SELECT orders.▮');
    assert.deepEqual(result.options.map(option => option.identifier), expected);
  }
});

test('默认 Schema、指定 Schema 和别名补全保留字段顺序及引用', async () => {
  for (const driver of ['sqlite', 'postgres', 'mysql', 'sqlserver', 'oracle', 'firebird']) {
    const quote = driver === 'mysql' ? backtick : '"';
    for (const schema of [null, 'aux']) {
      const {result} = await complete(driver, catalog, schema, 'SELECT o.▮ FROM orders AS o');
      assert.deepEqual(result.options.map(option => option.identifier), names.concat((schema ?? 'main') + '_orders'));
      assert.deepEqual(result.options.map(option => option.apply), result.options.map(option => quoted(option.identifier, quote)));
    }
    const {result} = await complete(driver, catalog, null, 'SELECT i.▮ FROM aux.items i');
    assert.equal(result.options.at(-1).identifier, 'aux_items');
  }
});

test('已输入的引号及中文点号标识符可正确应用，重复请求不改写共享对象', async () => {
  for (const [driver, opens] of [['sqlite', ['"', backtick, '[']], ['postgres', ['"']],
    ['mysql', [backtick]], ['sqlserver', ['[', '"']]]) {
    const extension = catalogCompletion(driver, catalog, null);
    const columns = (await complete(driver, catalog, null, 'SELECT orders.▮', extension)).result.options;
    columns.forEach(Object.freeze);
    const before = columns.map(option => ({...option}));
    for (const open of opens) for (const table of ['orders', 'items']) {
      const template = 'SELECT ' + table + '.' + open + 'a▮' + (open === '[' ? ']' : open);
      const {state, result} = await complete(driver, catalog, null, template, extension);
      for (const name of ['a.b', 'a"b', 'a' + backtick + 'b', 'a]b']) {
        const option = result.options.find(option => option.identifier === name);
        assert.ok(option, JSON.stringify({driver, template, missing:name, options:result.options}));
        assert.equal(option.apply, quoted(name, open, driver));
        const applied = state.update({changes:{from:result.from,to:result.to ?? state.selection.main.head,insert:option.apply}}).state;
        assert.equal(applied.doc.toString(), 'SELECT ' + table + '.' + quoted(name, open, driver));
      }
    }
    assert.deepEqual(columns, before);
  }
  const special = {defaultSchema:'中文.域',tables:[['中文.域','表.格',['中文列']]]};
  const {result} = await complete('postgres', special, null, 'SELECT "中文.域"."表.格".▮');
  assert.deepEqual(result.options.map(option => option.identifier), ['中文列']);
});

test('SQLite 方括号补全识别限定对象和别名，闭合及未闭合输入均可应用', async () => {
  const data = {defaultSchema:'main', tables:['main', '附加.库'].flatMap(schema =>
    ['订单 表', 'a]表'].map(table => [schema, table, names]))};
  for (const template of [
    'SELECT [订单 表].[a▮]',
    'SELECT [订单 表].[a▮',
    'SELECT [o].[a▮] FROM [订单 表] AS [o]',
    'SELECT [main].[订单 表].[a▮]',
    'SELECT [附加.库].[订单 表].[a▮]',
  ]) {
    const {state, result} = await complete('sqlite', data, null, template);
    assert.deepEqual(result.options.map(option => option.identifier), names);
    for (const name of names) {
      const option = result.options.find(option => option.identifier === name);
      const applied = state.update({changes:{from:result.from,to:result.to ?? state.selection.main.head,insert:option.apply}}).state;
      assert.equal(applied.doc.toString(), template.replace(/\[a▮\]?/, quoted(name, '[', 'sqlite')));
    }
  }
  for (const template of ['SELECT * FROM [订▮]', 'SELECT * FROM main.[订▮]', 'SELECT * FROM [▮']) {
    const {state, result} = await complete('sqlite', data, null, template);
    for (const name of ['订单 表', 'a]表']) {
      const option = result.options.find(option => option.identifier === name);
      assert.ok(option, template);
      const applied = state.update({changes:{from:result.from,to:result.to ?? state.selection.main.head,insert:option.apply}}).state;
      assert.equal(applied.doc.toString(), template.replace(/\[[^[]*▮\]?/, quoted(name, '[', 'sqlite')));
    }
  }
  for (const template of ["SELECT 'orders.[a▮]'", 'SELECT 1 -- orders.[a▮]', 'SELECT /* orders.[a▮] */ 1']) {
    const {result} = await complete('sqlite', data, null, template);
    assert.equal(result, null);
  }
});

test('字符串及注释不补全，空目录和不存在的对象没有字段候选', async () => {
  for (const driver of ['sqlite', 'postgres', 'mysql', 'sqlserver', 'oracle', 'firebird']) {
    for (const template of ["SELECT 'orders.▮'", 'SELECT 1 -- orders.▮', 'SELECT /* orders.▮ */ 1']) {
      const {result} = await complete(driver, catalog, null, template);
      assert.equal(result, null);
    }
    for (const [data, template] of [[{defaultSchema:null,tables:[]}, 'SELECT x.▮'], [catalog, 'SELECT missing.▮']]) {
      const {result} = await complete(driver, data, null, template);
      assert.ok(!result || result.options.length === 0);
    }
  }
});

test('SQLite 目录最多两次在途，等待只保留最后一项，取消后不再派发', async () => {
  const started = [];
  const finish = new Map();
  const load = id => scheduleSqliteCatalog(() => new Promise(resolve => {
    started.push(id);
    finish.set(id, resolve);
  }));
  const settle = async id => {
    finish.get(id)();
    await new Promise(resolve => setImmediate(resolve));
  };
  const cancelFirst = load(1);
  cancelFirst();
  load(2);
  const obsolete = load(3);
  for (let i = 4; i <= 100; i++) load(i);
  obsolete();
  assert.deepEqual(started, [1, 2]);
  await settle(2);
  assert.deepEqual(started, [1, 2, 100]);
  const cancelWaiting = load(101);
  cancelWaiting();
  await settle(1);
  await settle(100);
  assert.deepEqual(started, [1, 2, 100]);
  load(102);
  load(103);
  assert.deepEqual(started, [1, 2, 100, 102, 103]);
  await Promise.all([settle(102), settle(103)]);
});
