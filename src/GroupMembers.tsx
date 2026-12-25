import { useEffect, useState } from 'react';
import { ChevronRight } from 'lucide-react';
import { api, type AgentGroup, type AgentProfile, type ClientInfo, type GroupSelection } from './api';
import { names } from './AgentPolicy';
import { confirmAction } from './confirmAction';
import { SearchInput } from './SearchInput';

const actions = { readOnly: '允许只读', deny: '禁止访问', copy: '代入分组配置', follow: '恢复跟随分组' };
const writeNames = { disabled: '禁写', confirm: '写入需确认', allow: '写入免确认' };

export function GroupMembers({ edit, group, profiles, client, stateRevision, disabled, paused, run, reload }: {
  edit: (profiles: AgentProfile[]) => void;
  group: AgentGroup;
  profiles: AgentProfile[];
  client: ClientInfo;
  stateRevision: number;
  disabled: boolean;
  paused: boolean;
  run: (action: () => Promise<void>) => Promise<void>;
  reload: () => Promise<void>;
}) {
  const [search, setSearch] = useState('');
  const [selection, setSelection] = useState(new Map<string, string>());
  const [notice, setNotice] = useState('');
  const [failure, setFailure] = useState('');
  const members = profiles.filter(p => p.groupId === group.id);
  const query = search.trim().toLowerCase();
  const visible = members.filter(p => (p.name + ' ' + p.adapter.id).toLowerCase().includes(query));
  const selected = members.filter(p => selection.get(p.id) === p.revision);
  const hidden = selected.length - visible.filter(p => selection.get(p.id) === p.revision).length;
  useEffect(() => {
    if (selected.length !== selection.size) {
      setSelection(new Map(selected.map(p => [p.id, p.revision])));
      setNotice('已取消选择已移出分组或目标变更的连接。');
    }
  }, [profiles, group.id, selection]);

  function choose(items: AgentProfile[], checked: boolean) {
    const next = new Map(selection);
    for (const p of items) {
      if (checked) next.set(p.id, p.revision);
      else next.delete(p.id);
    }
    setSelection(next);
    setNotice('');
    setFailure('');
  }

  async function change(action: GroupSelection['action']) {
    const request = { client: client.id, group: group.id, groupRevision: group.revision, stateRevision, action,
      targets: Object.fromEntries(selected.map(p => [p.id, p.revision])) };
    setFailure('');
    setNotice('');
    try {
      const preview = await api.changeGroupMembers(request, false);
      const byId = new Map(selected.map(p => [p.id, p]));
      if (preview.length !== selected.length || new Set(preview.map(p => p.connection)).size !== selected.length || preview.some(p => !byId.has(p.connection))) {
        throw Error('预览范围与选择不一致，请重新核对。');
      }
      const changed = preview.filter(item => item.changed);
      if (!changed.length) { setNotice('配置未变更'); return; }
      const details = preview.map(item => {
        const p = byId.get(item.connection)!;
        return p.name + ' · ' + p.adapter.id + ' · ' + names[item.before] + ' → ' + names[item.after] + ' · ' + writeNames[item.write] + (item.changed ? '' : '（不变）');
      });
      const summary = [
        '密钥「' + client.name + '」 · 分组「' + group.name + '」',
        '已选 ' + selected.length + ' 个连接，将修改 ' + changed.length + ' 个。' + (hidden ? '包含筛选隐藏的 ' + hidden + ' 个。' : ''),
        action === 'follow' ? '跟随分组权限' : '保存为独立配置，受上级权限上限约束。',
        action === 'deny' ? '禁止访问将撤销所选连接的精确授权。恢复跟随不会重新授权。' : '保留精确清单，放宽后原授权可能恢复。明确撤销的权限不会恢复。',
      ];
      const automatic = changed.filter(item => item.write === 'allow');
      if (automatic.length) summary.push('其中 ' + automatic.length + ' 个连接的已授权写入将跳过确认。');
      if (paused || client.paused) summary.push('访问已暂停。预览显示恢复后的策略，保存不会恢复访问。');
      if (!(await confirmAction(actions[action], summary.join('\n'), '确认保存', [{ title: '逐项核对权限', text: details.join('\n'), expanded: true }]))) return;
      if (automatic.length && !(await confirmAction(
        '确认免确认写入范围',
        '密钥「' + client.name + '」在「' + group.name + '」中有 ' + automatic.length + ' 个连接将使用默认允许。已授权的 SQLite 写入可直接执行。取消将放弃整批修改。',
        '允许免确认写入',
        [{ title: '涉及的连接', text: automatic.map(item => byId.get(item.connection)!.name).join('\n'), expanded: true }],
      ))) return;
      const result = await api.changeGroupMembers(request, true);
      setSelection(new Map());
      await reload();
      setNotice('已保存 ' + result.filter(p => p.changed).length + ' 个连接的配置。');
    } catch (error) {
      setFailure(String(error) + ' 请核对当前权限后重新预览。');
      await reload();
    }
  }

  return <details className="mcp-members mcp-help">
    <summary><ChevronRight size={16} />组内连接与批量设置{selected.length ? ' · 已选 ' + selected.length : ''}</summary>
    {!members.length ? <p>组内暂无连接</p> : <>
      <div className="member-tools">
        <SearchInput aria-label={'搜索' + group.name + '组内连接'} placeholder="搜索连接名或类型" value={search} onValueChange={setSearch} />
        <button type="button" disabled={disabled || !visible.length} onClick={() => choose(visible, true)}>全选结果（{visible.length}）</button>
        <button type="button" disabled={disabled || !selected.length} onClick={() => choose(members, false)}>清空选择</button>
      </div>
      {visible.length ? <div className="restore-list" role="group" aria-label={group.name + '组内连接'}>
        {visible.map(p => <label key={p.id}>
          <input type="checkbox" disabled={disabled} checked={selection.get(p.id) === p.revision} onChange={e => choose([p], e.target.checked)} />
          <span>{p.name}</span><small>{p.adapter.id}</small>
        </label>)}
      </div> : <p>没有匹配的连接。</p>}
      <p role="status">密钥「{client.name}」 · 已选 {selected.length} / {members.length}{hidden > 0 && ' · 筛选隐藏 ' + hidden}。</p>
      <div className="member-tools">
        {paused && <small>全局访问已暂停。可编辑恢复后生效的配置。</small>}
        <button type="button" className="bordered" disabled={disabled || !selected.length || members.length !== group.connections} onClick={()=>edit(selected)}>逐个编辑精确授权</button>
        {(Object.keys(actions) as GroupSelection['action'][]).map(action => <button key={action} type="button" className="bordered" data-action={action}
          disabled={disabled || !selected.length || members.length !== group.connections} onClick={() => void run(() => change(action))}>{actions[action]}</button>)}
      </div>
    </>}
    {members.length !== group.connections && <button type="button" disabled={disabled} onClick={() => void run(reload)}>成员已变化，重新读取</button>}
    {notice && <p role="status">{notice}</p>}
    {failure && <p role="alert" className="error">{failure}</p>}
  </details>;
}
