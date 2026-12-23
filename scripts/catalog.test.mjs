import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import test from 'node:test';
import ts from 'typescript';

const matrix = readFileSync(new URL('../docs/v1.0/data-sources.md', import.meta.url), 'utf8');

function tableRows(document, columns) {
  const lines = document.split(/\r?\n/);
  const start = lines.findIndex(line => line.startsWith('|'));
  assert.ok(start >= 0, '缺少能力表');
  assert.match(lines[start + 1], /^\|\s*:?-+/);
  const rows = [];
  for (const line of lines.slice(start + 2)) {
    if (!line.startsWith('|')) break;
    rows.push(line);
  }
  return rows.map((row) => {
    const cells = row.split('|').slice(1, -1).map((cell) => cell.trim());
    assert.equal(cells.length, columns, cells[0]);
    assert.ok(cells.every(Boolean), cells[0]);
    return cells;
  });
}

function tableIds(heading, columns) {
  return tableRows(matrix.split(heading)[1], columns).map(row => row[0]).sort();
}

test('MCP 结构、查询和写入索引逐项覆盖目录，只有 SQLite 开放单行写入', () => {
  const ids = tableIds('## 兼容性清单', 4);
  const report = readFileSync(new URL('../docs/v1.0/mcp-capabilities.md', import.meta.url), 'utf8');
  const access = tableRows(report.split('## 结构与查询')[1], 6);
  const writes = tableRows(report.split('## Agent 写入')[1], 4);
  for (const rows of [access, writes]) assert.deepEqual(rows.map(row => row[0]).sort(), ids);
  assert.deepEqual(writes.filter(row => row[2] !== '关闭').map(row => row[0]), ['sqlite']);
  assert.match(writes.find(row => row[0] === 'sqlite')[1], /单行新增、更新、删除/);
  for (const [id, structure, query, , , evidence] of access) {
    assert.match(evidence, /\(verification\.md#[^)]+\)/, id + ' 缺少验收入口');
    if (structure === '关') assert.equal(query, '关', id);
    if (id === 'custom') assert.deepEqual([structure, query], ['随目标', '随目标']);
    if (id === 'influxdb') assert.equal(query, '仅 3 Core（名称）');
  }
});

test('版本文档的每个验收链接都能定位到唯一章节', () => {
  const verification = readFileSync(new URL('../docs/v1.0/verification.md', import.meta.url), 'utf8');
  const headings = new Map();
  for (const [, title] of verification.matchAll(/^#{2,6} (.+)$/gm)) {
    const slug = title.trim().toLowerCase().replace(/[^\p{L}\p{N}_ -]/gu, '').replaceAll(' ', '-');
    headings.set(slug, (headings.get(slug) ?? 0) + 1);
  }
  const errors = [];
  const directory = new URL('../docs/v1.0/', import.meta.url);
  for (const name of readdirSync(directory).filter(file => file.endsWith('.md'))) {
    const document = readFileSync(new URL(name, directory), 'utf8');
    const links = [...document.matchAll(/\(verification\.md#([^)]*)\)/g)];
    if (['data-sources.md', 'mcp-capabilities.md'].includes(name)) {
      assert.ok(links.length, name + ' 缺少验收链接');
    }
    for (const [, slug] of links) {
      if (headings.get(slug) !== 1) errors.push(name + ' 引用缺失或重名的章节 #' + slug);
    }
  }
  assert.deepEqual(errors, []);
});

test('V1.0 的 57 个具名来源与 Custom/DSN 各有一行能力记录，桌面驱动类型覆盖全部来源', () => {
  const catalog = tableIds('## 兼容性清单', 4);
  assert.equal(catalog.length, 58);
  assert.equal(new Set(catalog).size, 58);
  assert.ok(catalog.includes('custom'));
  assert.deepEqual(tableIds('### 当前能力状态', 5), catalog);

  const program = ts.createProgram(['src/api.ts'], { noEmit: true, lib: ['lib.es5.d.ts'], types: [] });
  const alias = program.getSourceFile('src/api.ts').statements.find((node) =>
    ts.isTypeAliasDeclaration(node) && node.name.text === 'AdapterId');
  const adapterType = program.getTypeChecker().getTypeAtLocation(alias);
  assert.ok(adapterType.isUnion(), 'AdapterId 应为驱动 ID 联合类型');
  const ids = adapterType.types.map((type) => type.value);
  // Custom/DSN 复用目标驱动，OceanBase Oracle 租户使用单独的适配器。
  const expected = catalog.filter((id) => id !== 'custom').concat('oceanbaseoracle').sort();
  assert.deepEqual(ids.sort(), expected);
});
