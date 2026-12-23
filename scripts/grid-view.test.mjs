import assert from 'node:assert/strict';
import test from 'node:test';
import { nextSort, rowIndexes } from '../src/gridView.ts';

test('精确比较数字、指数与负数，同值保持原始次序', () => {
  const rows = ['9007199254740993','9007199254740992','-.1','0.090','-0','0','1.0000000000000000001','1e+0','9e-2','-1.2e+30']
    .map(value=>[{type:'decimal', value}]);
  rows.push([{type:'null'}]);
  const asc = nextSort(undefined,0);
  assert.deepEqual(rowIndexes(rows,[0],'',asc),[10,9,2,4,5,3,8,7,6,1,0]);
  const desc = nextSort(asc,0);
  assert.deepEqual(rowIndexes(rows,[0],'',desc),[0,1,6,7,3,8,4,5,2,9,10]);
  assert.equal(nextSort(desc,0),undefined);
  assert.equal(nextSort(desc,1).direction,'ascending');
});

test('以列序号区分重名列，隐藏列不参与搜索，排序保留原行身份', () => {
  const rows = [['A','x10'],['x','A'],['A','x2']].map(row=>row.map(value=>({type:'text',value})));
  assert.deepEqual(rowIndexes(rows,[1],'X',nextSort(undefined,1)),[2,0]);
  assert.deepEqual(rowIndexes(rows,[0],'X'),[1]);
  assert.deepEqual(rowIndexes(rows,[1],'无匹配'),[]);
  assert.deepEqual(rowIndexes(rows,[0,1],''),[0,1,2]);
});
