import type { Cell } from './api';

export type Sort = { column: number; direction: 'ascending' | 'descending' };

export function nextSort(current: Sort | undefined, column: number): Sort | undefined {
  if (current?.column !== column) return {column, direction:'ascending'};
  if (current.direction === 'ascending') return {column, direction:'descending'};
}

export function display(cell: Cell) {
  return cell.type === 'null' ? 'NULL' : cell.value;
}

// 只比较数量级与有效数字，避免经过 JS 浮点数舍入或按指数展开字符串。
function orderKey(cell: Cell) {
  if (cell.type === 'null') return {kind: 0, digits: '', magnitude: 0};
  if (cell.type !== 'text' && cell.type !== 'blob') {
    const match = /^([+-]?)(\d*)(?:\.(\d*))?(?:[Ee]([+-]?\d+))?$/.exec(cell.value);
    if (match && (match[2] || match[3])) {
      const raw = match[2] + (match[3] ?? '');
      const first = raw.search(/[1-9]/);
      if (first < 0) return {kind: 2, digits: '', magnitude: 0};
      const magnitude = match[2].length - first + Number(match[4] ?? 0);
      if (Number.isSafeInteger(magnitude)) {
        let end = raw.length;
        while (raw[end-1] === '0') end--;
        return {kind: match[1] === '-' ? 1 : 3, digits: raw.slice(first,end), magnitude};
      }
    }
  }
  return {kind: 4, digits: cell.value, magnitude: 0};
}

const collator = new Intl.Collator('zh-CN', {numeric:true});
type Key = ReturnType<typeof orderKey>;
function compare(a: Key, b: Key) {
  if (a.kind !== b.kind) return a.kind - b.kind;
  if (a.kind === 4) return collator.compare(a.digits,b.digits);
  const order = a.magnitude - b.magnitude || (a.digits === b.digits ? 0 : a.digits < b.digits ? -1 : 1);
  return a.kind === 1 ? -order : order;
}

// 返回原始行号。筛选、排序和粘贴共用此映射，编辑草稿不参与重排。
export function rowIndexes(rows: Cell[][], columns: number[], filter: string, sort?: Sort) {
  const term = filter.toLowerCase();
  const indexes: number[] = [];
  rows.forEach((row, i) => {
    if (!term || columns.some(col => display(row[col]).toLowerCase().includes(term))) indexes.push(i);
  });
  if (sort) {
    const keys = rows.map(row => orderKey(row[sort.column]));
    const direction = sort.direction === 'ascending' ? 1 : -1;
    indexes.sort((a,b) => direction * compare(keys[a], keys[b]));
  }
  return indexes;
}
