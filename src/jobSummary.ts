function id(value: unknown) {
  if (typeof value === 'number' && Number.isSafeInteger(value) && value > 0) return String(value);
  if (typeof value === 'string' && /^[1-9]\d*$/.test(value)) return value;
  return '未知';
}

function code(value: unknown) {
  if (typeof value === 'number' && Number.isSafeInteger(value)) return String(value);
  if (typeof value === 'string' && /^-?\d+$/.test(value)) return value;
  return '';
}

function status(value: unknown, labels: Record<string, string>) {
  const key = code(value);
  return labels[key] ?? (key ? '未知（' + key + '）' : '未知');
}

function label(value: unknown) {
  return typeof value === 'string' ? value.trim() : '';
}

function jobRecord(document: string): Record<string, unknown> | undefined {
  try {
    const row = JSON.parse(document);
    if (row && typeof row === 'object' && !Array.isArray(row)) return row;
  } catch {
    return undefined;
  }
}

export function jobLogPending(document: string) {
  const row = jobRecord(document);
  if (!row || code(row.handleCode) !== '0') return false;
  const trigger = code(row.triggerCode);
  return trigger === '0' || trigger === '200';
}

export function jobSummary(document: string, section: string) {
  const row = jobRecord(document);
  if (!row) return document;
  const group = '执行器组 ' + id(row.jobGroup);
  if (section === '任务') {
    const name = label(row.name) || label(row.jobDesc) || '未命名任务';
    const state = status(row.triggerStatus, { 0: '已暂停', 1: '已启用' });
    return ['任务 ' + id(row.id), group, '调度' + state, name].join(' · ');
  }
  if (section === '执行日志') {
    const trigger = status(row.triggerCode, { 0: '待确认', 200: '成功', 500: '失败' });
    const handle = status(row.handleCode, {
      0: code(row.triggerCode) === '200' ? '待回执' : '无回执', 200: '成功', 500: '失败', 502: '超时',
    });
    const time = label(row.triggerTime) || code(row.triggerTime);
    return ['日志 ' + id(row.id), '任务 ' + id(row.jobId), group, '调度' + trigger, '执行' + handle, time]
      .filter(Boolean).join(' · ');
  }
  return document;
}
