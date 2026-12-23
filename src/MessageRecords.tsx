import { useId, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Check, ChevronDown, ChevronUp, Copy, Inbox, X } from 'lucide-react';
import { formatRecord, recordFields } from './recordFields';

export function CopyValue({ value, label }: { value: string; label: string }) {
  const [state, setState] = useState('');
  useEffect(() => {
    if (!state) return;
    const timer = setTimeout(() => setState(''), 2500);
    return () => clearTimeout(timer);
  }, [state]);
  return <button type="button" title={label} aria-label={label} onClick={async () => {
    try { await navigator.clipboard.writeText(value); setState('已复制'); }
    catch { setState('请手动复制'); }
  }}>{state === '已复制' ? <Check size={14}/> : <Copy size={14}/>}<span role="status">{state}</span></button>;
}

export function ReadTimer() {
  const [start] = useState(Date.now);
  const [now, setNow] = useState(start);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 500);
    return () => clearInterval(timer);
  }, []);
  return <span className="read-timer">{Math.max(0, (now - start) / 1000).toFixed(1)} s</span>;
}

function parseRow(raw: string) {
  try {
    const parsed = JSON.parse(raw);
    if (parsed && typeof parsed === 'object') {
      const needsRaw = (value: unknown) => typeof value === 'number' && !Number.isSafeInteger(value);
      if (Object.values(parsed).some(needsRaw)) {
        for (const {name, raw:token} of recordFields(raw).reverse()) {
          if (needsRaw(parsed[name])) parsed[name] = token;
        }
      }
      return parsed as Record<string, unknown>;
    }
  } catch { /* 非结构化响应按原文显示。 */ }
  return {};
}

function text(value: unknown) {
  if (typeof value === 'boolean') return value ? '是' : '否';
  if (typeof value === 'string' || typeof value === 'number') return String(value);
  if (value && typeof value === 'object' && 'value' in value && typeof value.value === 'string') return value.value;
  return '';
}

const time = new Intl.DateTimeFormat('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit' });
const messageFields = { queue:'队列', partition:'分区', messageId:'消息 ID', offset:'偏移', timestampMs:'时间戳 (ms)', key:'Key', tag:'Tag',
  qos:'QoS', retain:'保留消息', duplicate:'重复投递', exchange:'交换机', routing_key:'路由键', redelivered:'重新投递', payload_bytes:'载荷字节数' };
const hexBytes = Array.from({ length: 256 }, (_, n) => n.toString(16).padStart(2, '0'));
function hex(value: string) {
  const bytes = new TextEncoder().encode(value);
  let out = '';
  for (let i = 0; i < bytes.length; i += 4096) out += Array.from(bytes.subarray(i, i + 4096), byte => hexBytes[byte]).join('');
  return out;
}

const detailTabs = ['概览', '原文', '元数据', '状态', '错误'] as const;
type DetailTab = typeof detailTabs[number];

export function MessageRecords({ rows, engine, scope, elapsedMs, historyFailed }: {
  rows: string[]; engine: string; scope: string; elapsedMs?: number; historyFailed?: boolean;
}) {
  const tabId = useId();
  const [tab, setTab] = useState<DetailTab>('概览');
  const rabbit = engine === 'rabbitmq';
  const mqtt = engine === 'mqtt';
  const rocket = engine === 'rocketmq';
  const [selected, setSelected] = useState<number>();
  const [mode, setMode] = useState('载荷');
  const opener = useRef<HTMLButtonElement | null>(null);
  const list = useRef<HTMLDivElement>(null);
  const detail = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    const target = selected === undefined ? opener.current : detail.current;
    if (!target?.isConnected) return;
    target.focus({ preventScroll: true });
    target.scrollIntoView({block:'nearest', inline:'nearest'});
    if (selected === undefined) opener.current = null;
    else target.scrollTop = 0;
  }, [selected]);
  const items = useMemo(() => rows.map(raw => {
    const row = parseRow(raw);
    const binary = !!row.payload && typeof row.payload === 'object' && 'encoding' in row.payload && row.payload.encoding === 'hex';
    const timestamp = typeof row.timestampMs === 'number' && Number.isFinite(new Date(row.timestampMs).getTime()) ? time.format(row.timestampMs) : '';
    const body = 'payload' in row ? text(row.payload) : raw;
    const base64 = rabbit && row.payload_encoding === 'base64';
    const location = rabbit ? text(row.routing_key) : mqtt ? text(row.topic) : text(row.offset) || text(row.messageId);
    const attribute = rabbit ? text(row.redelivered) : mqtt ? text(row.qos) : text(row.key);
    return { raw, row, body, binary, base64, timestamp, location, attribute };
  }), [rows, rabbit, mqtt]);
  const current = selected === undefined ? undefined : items[selected];
  const formatted = useMemo(() => current && !current.binary && !current.base64 ? formatRecord(current.body) : undefined, [current]);
  const decoded = useMemo(() => {
    if (!current?.base64) return;
    try { return atob(current.body); }
    catch { return; }
  }, [current]);
  const decodeFailed = current?.base64 && decoded === undefined;
  const content = useMemo(() => {
    if (!current) return '';
    if (tab === '原文') return current.raw;
    if (tab !== '概览') return '';
    if (mode === '格式化' && formatted) return formatted;
    if (mode !== '十六进制' || current.binary) return current.body;
    if (!current.base64) return hex(current.body);
    if (decoded !== undefined) return Array.from(decoded, char => hexBytes[char.charCodeAt(0)]).join('');
  }, [current, mode, formatted, tab, decoded]);
  const errors = Number(!!historyFailed) + Number(!!decodeFailed);
  function showRaw() {
    setTab('原文');
    document.getElementById(tabId + '原文')?.focus();
  }
  function close() { setSelected(undefined); }
  function select(index: number) {
    const button = list.current?.querySelectorAll('button')[index];
    if (!button) return;
    opener.current = button;
    button.scrollIntoView({block:'nearest', inline:'nearest'});
    if (selected === index) detail.current?.focus();
    setSelected(index);
    setMode('载荷');
    setTab('概览');
  }
  if (!rows.length) return <div role="status" className="native-empty"><Inbox size={26}/><strong>本次没有读到消息</strong></div>;
  return <div className={'message-results' + (current ? ' with-detail' : '')}>
    <div className="message-list" ref={list}><table aria-label="取样消息">
      <thead><tr><th>{rabbit || mqtt ? '序号' : '时间'}</th><th>{rabbit ? '路由键' : mqtt ? '主题' : '偏移 / ID'}</th><th>{rabbit ? '重新投递' : mqtt ? 'QoS' : 'Key'}</th>{rocket && <th>Tag</th>}<th>载荷摘要</th></tr></thead>
      <tbody>{items.map(({row, timestamp, body, binary, base64, location, attribute}, i) => <tr className="data-row" key={i} data-current={selected === i || undefined} onClick={() => select(i)}>
        <td>{rabbit || mqtt ? i+1 : timestamp || '—'}</td><td title={location}>{location || '—'}</td>
        <td title={attribute.slice(0, 256)}>{attribute.slice(0, 180) || '—'}{attribute.length > 180 && '…'}</td>{rocket && <td>{text(row.tag).slice(0, 180) || '—'}</td>}
        <td><button className="search-document" aria-label={'查看第 ' + (i+1) + ' 条消息'} aria-pressed={selected === i}>
          {binary ? 'HEX · ' : base64 ? 'Base64 · ' : ''}{body.slice(0, 180) || (row.payload === null ? 'NULL' : '空载荷')}{body.length > 180 && '…'}
        </button></td>
      </tr>)}</tbody>
    </table></div>
    {current && selected !== undefined && <aside ref={detail} tabIndex={-1} className="message-detail" aria-label="消息详情" onKeyDown={e => {
      if (e.key === 'Escape') close();
      if (e.target !== e.currentTarget || (e.key !== 'ArrowDown' && e.key !== 'ArrowUp')) return;
      e.preventDefault();
      select(selected + (e.key === 'ArrowDown' ? 1 : -1));
    }}>
      <header><strong>消息详情</strong><span role="status" className="message-index">{selected + 1} / {items.length}</span><span className="spacer"/>
        <button className="icon" aria-label="上一条消息" title="上一条消息" disabled={!selected} onClick={() => select(selected - 1)}><ChevronUp size={15}/></button>
        <button className="icon" aria-label="下一条消息" title="下一条消息" disabled={selected + 1 === items.length} onClick={() => select(selected + 1)}><ChevronDown size={15}/></button>
        {(tab === '概览' || tab === '原文') && content !== undefined && <CopyValue key={selected + tab + mode} label="复制当前内容" value={content}/>}
        <button className="icon" aria-label="关闭消息详情" onClick={close}><X size={15}/></button>
      </header>
      <div className="message-tabs" role="tablist" aria-label="消息详情" onKeyDown={event => {
        const index = detailTabs.indexOf(tab);
        const next = event.key === 'Home' ? 0 : event.key === 'End' ? detailTabs.length - 1
          : event.key === 'ArrowRight' ? (index + 1) % detailTabs.length
          : event.key === 'ArrowLeft' ? (index + detailTabs.length - 1) % detailTabs.length : undefined;
        if (next === undefined) return;
        event.preventDefault();
        setTab(detailTabs[next]);
        event.currentTarget.querySelectorAll('button')[next].focus();
      }}>
        {detailTabs.map(name => <button type="button" key={name} id={tabId + name} role="tab"
          aria-selected={tab === name} aria-controls={tabId + 'panel'} tabIndex={tab === name ? 0 : -1}
          onClick={() => setTab(name)}>{name}{name === '错误' && errors > 0 && <span className="error">{errors}</span>}</button>)}
      </div>
      <div role="tabpanel" id={tabId + 'panel'} aria-labelledby={tabId + tab} tabIndex={0}>
        {tab === '概览' && <>
          <dl>{mqtt && <div><dt>主题</dt><dd>{current.location}</dd></div>}
            {Object.entries(messageFields).map(([key,label]) => current.row[key] != null && <div key={key}>
              <dt>{rocket && key === 'messageId' ? '取样消息 ID' : label}</dt>
              <dd>{text(current.row[key]) || (key === 'exchange' ? '默认交换机' : '—')}
                {['offset','messageId','key'].includes(key) && !!text(current.row[key]) && <CopyValue key={selected} label={'复制' + label} value={text(current.row[key])}/>}
              </dd>
            </div>)}
          </dl>
          <div className="view-switch">{['载荷',...(formatted ? ['格式化'] : []),'十六进制'].map(kind => <button type="button" key={kind} aria-pressed={mode === kind} onClick={() => setMode(kind)}>{kind}</button>)}</div>
          {mode === '载荷' && (current.binary || current.base64) && <small>{current.binary ? 'HEX' : 'Base64'}</small>}
          {content === undefined ? <p className="error" role="alert">Base64 载荷不完整。<button onClick={showRaw}>查看原文</button></p> : <pre tabIndex={0}>{content}</pre>}
        </>}
        {tab === '原文' && <pre tabIndex={0}>{current.raw}</pre>}
        {tab === '元数据' && <MessageMetadata raw={current.raw} showRaw={showRaw}/>}
        {tab === '状态' && <dl>
          <div><dt>取样</dt><dd>已完成</dd></div>
          <div><dt>范围</dt><dd>{scope}</dd></div>
          <div><dt>消息数</dt><dd>{items.length}</dd></div>
          {elapsedMs != null && <div><dt>耗时</dt><dd>{elapsedMs} ms</dd></div>}
          {historyFailed && <div><dt>历史记录</dt><dd>保存失败</dd></div>}
        </dl>}
        {tab === '错误' && (!errors ? <p className="muted">无错误</p> : <>
          {historyFailed && <p className="error">取样历史记录保存失败</p>}
          {decodeFailed && <p className="error">Base64 载荷不完整</p>}
          <button className="bordered" onClick={showRaw}>查看原文</button>
        </>)}
      </div>
    </aside>}
  </div>;
}

function MessageMetadata({ raw, showRaw }: { raw: string; showRaw: () => void }) {
  const limit = 100;
  const fields = recordFields(raw, limit + 2).filter(field => field.name !== 'payload');
  if (!fields.length) return <p className="muted">无元数据</p>;
  return <>
    <dl>{fields.slice(0, limit).map(({ name, raw }, i) => <div key={i}><dt>{name}</dt><dd>{raw}</dd></div>)}</dl>
    {fields.length > limit && <p>仅显示前 {limit} 个字段 <button className="bordered" onClick={showRaw}>查看原文</button></p>}
  </>;
}

// 载荷始终作为原始字符串发送。JSON 模式只检查语法，避免舍入大整数。
export function RocketComposer({ value, change, disabled, invalid }: {
  value: string; change: (next: string) => void; disabled: boolean; invalid: (error: string) => void;
}) {
  const [format, setFormat] = useState('文本');
  const [advanced, setAdvanced] = useState(false);
  const [error, setError] = useState('');
  function validate(message: string) { setError(message); invalid(message); }
  if (advanced) return <>
    <label>消息 JSON<textarea autoFocus rows={8} spellCheck={false} readOnly={disabled} value={value} onChange={e => {
      change(e.target.value);
      try { JSON.parse(e.target.value); validate(''); } catch { validate('请输入完整的 JSON 消息'); }
    }}/></label>
    <button type="button" disabled={disabled} onClick={() => {
      try {
        const row = JSON.parse(value);
        if (!Object.keys(row).every(k => ['payload','tag','key'].includes(k)) || ![row.tag, row.key].every(v => v == null || typeof v === 'string')
          || !['hex','utf8'].includes(row.payload.encoding) || typeof row.payload.value !== 'string' || !Object.keys(row.payload).every(k => ['encoding','value'].includes(k))) throw new Error();
        setAdvanced(false); setFormat(row.payload.encoding === 'hex' ? '十六进制' : '文本'); validate('');
      } catch { validate('请检查 Key、Tag 和 payload 的格式后再切换。'); }
    }}>切换到表单</button>{error && <p className="error" role="alert">{error}</p>}
  </>;
  const row = JSON.parse(value);
  function payload(next: string, kind: string) {
    setFormat(kind);
    change(JSON.stringify({...row, payload: {encoding: kind === '十六进制' ? 'hex' : 'utf8', value: next}}, null, 2));
    if (kind === 'JSON') {
      try { JSON.parse(next); } catch { return validate('请输入有效的 JSON 载荷'); }
    }
    validate(kind === '十六进制' && (!/^[\da-fA-F]*$/.test(next) || next.length % 2) ? '请每个字节输入两位十六进制字符' : '');
  }
  return <>
    <div className="message-attributes">{['key','tag'].map(key => <label key={key}>{key === 'tag' ? 'Tag' : 'Key'}（可选）<input readOnly={disabled} autoComplete="off" value={row[key] ?? ''} onChange={e => change(JSON.stringify({...row, [key]: e.target.value || null}, null, 2))}/></label>)}</div>
    <div className="view-switch">{['文本','JSON','十六进制'].map(kind => <button type="button" key={kind} disabled={disabled} aria-pressed={format === kind} onClick={() => payload(row.payload.value,kind)}>{kind}</button>)}
      <span className="spacer"/><button type="button" disabled={disabled} onClick={() => { setAdvanced(true); validate(''); }}>编辑完整 JSON</button></div>
    <label>载荷（上限 1 MiB）<textarea autoFocus rows={6} readOnly={disabled} spellCheck={false} value={row.payload.value} onChange={e => payload(e.target.value,format)}/></label>
    {error && <p className="error" role="alert">{error}</p>}
  </>;
}
