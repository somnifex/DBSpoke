import assert from 'node:assert/strict';
import { test } from 'node:test';
import { parseClipboardRows, quoteClipboardField } from '../src/gridClipboard.ts';

test('矩形选区保留字段中的分隔符、双引号和换行', () => {
  const rows = [
    ['甲\t乙', '第一行\r\n第二行', '他说 "好"', ''],
    ['丙', '', '末尾', ''],
  ];
  const copied = rows.map(row => row.map(quoteClipboardField).join('\t')).join('\r\n');
  assert.deepEqual(parseClipboardRows(copied), rows);
});

test('单列选区保留最后一个空单元格', () => {
  const copied = ['中文', '', ''].map(quoteClipboardField).join('\r\n');
  assert.deepEqual(parseClipboardRows(copied), [['中文'], [''], ['']]);
});

test('普通 TSV 保留空列并接受不同的行尾', () => {
  assert.deepEqual(parseClipboardRows('甲\t乙\r\n丙\t\r丁\t戊\n'), [['甲', '乙'], ['丙', ''], ['丁', '戊']]);
  assert.deepEqual(parseClipboardRows('"未配对\t值'), [['"未配对', '值']]);
});
