import type { AgentObjectGrant, ObjectColumn, SchemaObject } from './api';

type Named = Pick<AgentObjectGrant, 'schema' | 'name'>;
export const objectKey = ({ schema, name }: Named) => JSON.stringify([schema ?? null, name]);
export const objectLabel = ({ schema, name }: Named) => (schema == null ? name : `${schema} / ${name}`);
export type DirectoryItem = { object: SchemaObject; key: string; label: string };

// 仅索引当前目录。保留原始对象和源顺序，批量读取仍使用驱动返回的对象。
export function indexDirectory(objects: SchemaObject[]) {
  const byKey = new Map<string, SchemaObject>();
  const items: DirectoryItem[] = objects.map((object) => {
    const key = objectKey(object);
    if (!byKey.has(key)) byKey.set(key, object);
    return { object, key, label: objectLabel(object) };
  });
  return { items, byKey };
}

export const structureOnlyField = (field: string) => !field || /[.*\p{Cc}]/u.test(field);
export const canRead = (object: SchemaObject) => ['table', 'index', 'key', 'node', 'collection'].includes(object.kind);
export const fieldCount = (scope: AgentObjectGrant[]) => scope.reduce((n, o) => n + o.fields.length, 0);
export const limitMessage = '最多选择 100 个对象，每个对象最多选择 100 个字段。请缩小范围。';

// 仅查看名称及驱动提供的备注。用完整单词匹配，避免把 compass 一类普通字段误判为密码。
export function risk(name: string, comment = '', terms: string[] = []) {
  if (terms.some((term) => term && `${name} ${comment}`.toLowerCase().includes(term.toLowerCase()))) return '高风险';
  const text = `${name} ${comment}`
    .replace(/([a-z0-9])([A-Z])/g, '$1_$2')
    .toLowerCase()
    .replace(/[^a-z0-9\u4e00-\u9fff]+/g, '_');
  if (
    /(?:^|_)(?:password|passwd|pwd|secret|token|api_?key|private_?key|id_?card|passport|bank_?card|card_?number|credit_?card|mobile|phone|telephone|ssn)(?:_|$)|密码|口令|密钥|令牌|身份证|护照|银行卡|手机号|电话号码/.test(
      text
    )
  )
    return '高风险';
  if (/(?:^|_)(?:e_?mail|address|real_?name|full_?name)(?:_|$)|邮件|邮箱|地址|住址|姓名/.test(text)) return '请留意';
  return '';
}
export type Columns = Map<string, ObjectColumn[]>;
export type Batch = 'query' | 'structure' | 'remove' | 'exclude' | 'sensitive' | 'select' | 'selectQuery';
export type CheckState = 'none' | 'partial' | 'all';

// 未加载的已授权对象只能证明部分字段有权限。目录变化也不可据字段数判为全选。
export function objectCheck(grant: AgentObjectGrant | undefined, columns: ObjectColumn[] | undefined, meili: boolean): CheckState {
  if (!grant?.fields.length) return 'none';
  if (!columns?.length) return 'partial';
  const available = grant.query && meili ? columns.filter(c => !structureOnlyField(c.name)) : columns;
  const fields = new Set(grant.fields);
  return available.length === fields.size && available.every(c => fields.has(c.name)) ? 'all' : 'partial';
}

export function groupCheck(items: DirectoryItem[], states: ReadonlyMap<string, CheckState>): CheckState {
  let selected = 0;
  for (const { key } of items) {
    const state = states.get(key);
    if (state === 'partial') return 'partial';
    if (state === 'all') selected++;
  }
  return !selected ? 'none' : selected === items.length ? 'all' : 'partial';
}
export const isHighRisk = (column: ObjectColumn, terms?: string[]) => risk(column.name, column.comment, terms) === '高风险';
export function changeScope(
  current: AgentObjectGrant[],
  selection: SchemaObject[],
  catalog: Columns,
  action: Batch,
  meili = false,
  exclude = '',
  terms?: string[]
) {
  const draft = new Map(current.map((o) => [objectKey(o), o]));
  let excluded = 0;
  const removeNames = new Set(
    exclude
      .split(/[,，\r\n]/)
      .map((x) => x.trim())
      .filter(Boolean)
  );
  if (action === 'exclude' && !removeNames.size) throw Error('请填写需要排除的字段名。');
  for (const obj of selection) {
    const key = objectKey(obj),
      old = draft.get(key);
    if (action === 'remove') {
      draft.delete(key);
      continue;
    }
    const columns = catalog.get(key);
    if (action === 'query' && !canRead(obj)) throw Error(`${objectLabel(obj)} 只支持查看结构，请取消勾选后再试。`);
    if ((action === 'sensitive' || action === 'exclude') && !old) continue;
    if (!columns && action !== 'exclude') throw Error(`${objectLabel(obj)} 的字段尚未加载完成。`);
    const byName = new Map(columns?.map((c) => [c.name, c]));
    // 勾选补齐可批量选择的字段；已有对象保留各自的操作，禁止顺带把结构升级为查询。
    const selecting = action === 'select' || action === 'selectQuery';
    const previous = new Set(old?.fields);
    if (selecting && old?.fields.some(name => !byName.has(name)))
      throw Error(`${objectLabel(obj)} 的字段已变化，请重新读取。`);
    const names = selecting || !old ? [...byName.keys()] : old.fields;
    const query = selecting ? (old?.query ?? (action === 'selectQuery' && canRead(obj)))
      : action === 'query' || (action !== 'structure' && !!old?.query);
    const fields = names.filter((name) => {
      const column = byName.get(name);
      if (action === 'exclude') return !removeNames.has(name);
      if (!column) throw Error(`${objectLabel(obj)} 的字段已变化，请重新读取。`);
      if (selecting) {
        if (query && meili && structureOnlyField(name)) return false;
        if (previous.has(name) || !risk(name, column.comment, terms)) return true;
        excluded++;
        return false;
      }
      if (action === 'sensitive') return !risk(name, column.comment, terms);
      if (!query) return true;
      if (meili && structureOnlyField(name)) {
        if (old) throw Error(`${objectLabel(obj)} 包含仅结构字段，请先移除。`);
        return false;
      }
      if (isHighRisk(column, terms) && !old?.query) {
        excluded++;
        return false;
      }
      return true;
    });
    if (!fields.length && (selecting || action === 'query' || action === 'structure'))
      throw Error(`${objectLabel(obj)} 没有符合条件的字段，请单独选择。`);
    if (fields.length > 100) throw Error(`${objectLabel(obj)} · ${limitMessage}`);
    if (fields.length) draft.set(key, { name: obj.name, schema: obj.schema, fields, query });
    else draft.delete(key);
  }
  if (draft.size > 100) throw Error(limitMessage);
  return { scope: [...draft.values()], excluded };
}

export function differences(before: AgentObjectGrant[], after: AgentObjectGrant[]) {
  const old = new Map(before.map((o) => [objectKey(o), o]));
  const next = new Map(after.map((o) => [objectKey(o), o]));
  const added: AgentObjectGrant[] = [],
    removed: AgentObjectGrant[] = [],
    same: AgentObjectGrant[] = [];
  for (const [key, item] of next) {
    const previous = old.get(key);
    const unchanged = new Set(previous?.query === item.query ? previous.fields : []);
    const fields = item.fields.filter((x) => !unchanged.has(x));
    if (fields.length) added.push({ ...item, fields });
    const retained = item.fields.filter((x) => unchanged.has(x));
    if (retained.length) same.push({ ...item, fields: retained });
  }
  for (const [key, item] of old) {
    const now = next.get(key);
    const retained = new Set(now?.query === item.query ? now.fields : []);
    const fields = item.fields.filter((x) => !retained.has(x));
    if (fields.length) removed.push({ ...item, fields });
  }
  return { added, removed, same };
}
