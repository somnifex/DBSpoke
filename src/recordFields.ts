export interface RecordField { name: string; raw: string }

// 只重排字符串外的空白。限制缩进和输出，避免深层、密集数组放大内存占用。
export function formatRecord(source: string): string | undefined {
  if (source.length > 1024 * 1024 || !/^[\s]*[\[{]/.test(source)) return;
  try { JSON.parse(source); } catch { return; }
  let depth = 0, quoted = false, start = 0, output = '', previous = '';
  const newline = () => '\n' + '  '.repeat(Math.min(depth,24));
  for (let i = 0; i < source.length; i++) {
    const c = source[i];
    if (quoted) {
      if (c === '\\') i++;
      else if (c === '"') { quoted = false; output += source.slice(start,i+1); previous = c; }
      continue;
    }
    if (/\s/.test(c)) continue;
    if (output.length > 4 * 1024 * 1024) return;
    const closing = c === '}' || c === ']';
    const opening = previous === '{' || previous === '[';
    if (closing) depth--;
    if (closing !== opening || previous === ',') output += newline();
    if (c === '"') { quoted = true; start = i; continue; }
    output += c === ':' ? ': ' : c;
    if (c === '{' || c === '[') depth++;
    previous = c;
  }
  return output;
}

// JSON.parse 仅验证语法和解码键名。字段值取自原文，保留大整数、指数、转义和重复键。
export function recordFields(source: string, limit = 100): RecordField[] {
  const text = source.trim();
  if (!text.startsWith('{')) return [];
  try { JSON.parse(text); } catch { return []; }
  const fields: RecordField[] = [];
  let depth = 0, quoted = false, start = 1, name = '';
  for (let i = 1; i < text.length && fields.length < limit; i++) {
    const c = text[i];
    if (quoted && c === '\\') { i++; continue; }
    if (c === '"') { quoted = !quoted; continue; }
    if (quoted) continue;
    if (c === '{' || c === '[') depth++;
    else if (!depth && c === ':') {
      name = JSON.parse(text.slice(start, i));
      start = i + 1;
    } else if (!depth && (c === ',' || c === '}')) {
      const raw = text.slice(start, i).trim();
      if (raw) fields.push({ name, raw });
      start = i + 1;
    } else if (c === '}' || c === ']') depth--;
  }
  return fields;
}

function compact(text: string) {
  return text.length > 96 ? text.slice(0, 95) + '…' : text;
}

export function recordSummary(source: string, primaryKey?: string | null) {
  const fields = recordFields(source);
  if (!fields.length) return { title: compact(source), detail: '' };
  const keys = [primaryKey, 'dataId', 'path', 'key', '_id', 'id', 'name', 'title'];
  const first = keys.map(key => fields.find(field => field.name === key)).find(Boolean) ?? fields[0];
  const label = ({ name, raw }: RecordField) => `${compact(name || '""')}  ${compact(raw)}`;
  return { title: label(first), detail: fields.filter(field => field !== first).slice(0, 3).map(label).join('  ·  ') };
}
