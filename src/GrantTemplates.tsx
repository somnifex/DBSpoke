import { useState } from 'react';
import { isImeKey } from './ime';
import type { GrantTemplate } from './api';
import { confirmAction } from './confirmAction';
import { SettingsFeedback } from './Settings';
import type { usePreferences } from './preferences';

function durationLabel(seconds: number | null) {
  if (seconds == null) return '跟随密钥';
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  const rest = seconds % 60;
  return [hours && `${hours} 小时`, minutes && `${minutes} 分`, rest && `${rest} 秒`].filter(Boolean).join(' ');
}

export function GrantTemplates({ preferences, limits, expiresAt, invalid, apply }: {
  preferences: ReturnType<typeof usePreferences>;
  limits: Pick<GrantTemplate, 'pageLimit' | 'pageKib' | 'timeoutSeconds'>;
  expiresAt?: number;
  invalid: boolean;
  apply: (duration: number | null, rows: number, kib: number, seconds: number) => void;
}) {
  const templates = preferences.value.grantTemplates ?? [];
  const [input, setInput] = useState('');
  const [selected, setSelected] = useState('');
  const [notice, setNotice] = useState('');
  const template = templates.find((item) => item.name === selected) ?? templates[0];
  const name = input.trim();
  const duplicate = templates.some((item) => item.name.toLowerCase() === name.toLowerCase());
  const invalidName = Array.from(name).length > 40 || /\p{Cc}/u.test(name);
  const canSave = !!name && !invalid && !invalidName && !duplicate && !preferences.saving && preferences.ready;
  const disabled = preferences.saving || !preferences.ready;
  function save() {
    const durationSeconds = expiresAt == null ? null : expiresAt - Math.floor(Date.now() / 1000);
    if (durationSeconds != null && (durationSeconds < 1 || durationSeconds > 4294967295)) {
      setNotice('请缩短期限或选择跟随密钥，再保存模板。');
      return;
    }
    preferences.update({ grantTemplates: [...templates, { name, durationSeconds, ...limits }] });
    setSelected(name);
    setInput('');
    setNotice(`已添加模板「${name}」。当前授权未改变。`);
  }
  async function remove() {
    if (!template || !await confirmAction('删除模板', `删除「${template.name}」后，已有授权和当前草稿保持不变。`, '删除模板')) return;
    preferences.update({ grantTemplates: templates.filter((item) => item !== template) });
    setNotice('模板已删除');
  }
  return <div className="grant-templates">
    <div className="grant-controls">
      <label>常用模板名称
        <input value={input} placeholder="模板名称" aria-invalid={duplicate || invalidName}
          onKeyDown={(event) => {
            if (event.key !== 'Enter' || isImeKey(event.nativeEvent)) return;
            event.preventDefault();
            if (canSave) save();
          }}
          onChange={(e) => {setInput(e.target.value); setNotice('');}}/>
      </label>
      <button type="button" className="bordered save-template" disabled={!canSave} onClick={save}>保存当前限制</button>
    </div>
    {duplicate && <small role="alert" className="error">模板名称重复</small>}
    {invalidName && <small role="alert" className="error">名称限 40 个字符，不能包含控制字符</small>}
    {template && <div className="grant-controls">
      <label>我的模板
        <select value={template.name} onChange={(e) => {setSelected(e.target.value); setNotice('');}}>
          {templates.map((item) => <option key={item.name}>{item.name}</option>)}
        </select>
      </label>
      <button className="bordered apply-template" type="button" onClick={() => {
        apply(template.durationSeconds, template.pageLimit, template.pageKib, template.timeoutSeconds);
        setNotice('模板已填入草稿');
      }}>填入草稿</button>
      <button className="danger delete-template" type="button" disabled={disabled} onClick={() => void remove()}>删除模板</button>
      <small>{durationLabel(template.durationSeconds)} · 每页 {template.pageLimit} 行 / {template.pageKib} KiB · {template.timeoutSeconds} 秒</small>
    </div>}
    {preferences.error ? <SettingsFeedback model={preferences} onReload={() => {setNotice(''); setSelected('');}}/>
      : <small role="status">{preferences.saving ? '正在保存设置…' : notice}</small>}
  </div>;
}
