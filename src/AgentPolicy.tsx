import { useEffect, useRef, useState } from 'react';
import {
  api,
  type AgentPolicy,
  type AgentProfile,
  type AgentGrant,
  type ClientInfo,
  type PolicySnapshot,
  type PolicyImpact,
  type AgentGroup,
} from './api';

export const names = { deny: '禁止访问', structure: '查看结构', query: '查询数据' };
export const levels = ['deny', 'structure', 'query'] as const;
export const isProduction = (environment?: string) => /生产|线上|^prod(?:uction)?$/i.test(environment?.trim() ?? '');
export function effectiveAccess(policy: AgentPolicy, id: string) {
  return levels[Math.min(levels.indexOf(policy.ceiling), levels.indexOf(policy.overrides[id] ?? policy.defaultAccess))];
}

export type AgentData = { snapshot: number; clients: ClientInfo[]; grants: AgentGrant[]; profiles: AgentProfile[]; groups: AgentGroup[]; policy: PolicySnapshot };
export function useAgentData() {
  const [data, setData] = useState<AgentData>();
  const [error, setError] = useState('');
  const [loading, setLoading] = useState(true);
  const read = useRef(0);
  async function reload() {
    const id = ++read.current;
    setLoading(true);
    try {
      const policy = await api.agentPolicy();
      const [clients, grants, profiles, groups] = await Promise.all([api.agentClients(), api.agentGrants(), api.agentProfiles(), api.agentGroups()]);
      const latestPolicy = await api.agentPolicy();
      if (latestPolicy.revision !== policy.revision || latestPolicy.stateRevision !== policy.stateRevision) {
        throw Error('授权在读取期间已改变，请重新读取。');
      }
      if (id !== read.current) return;
      // 主动放弃草稿并重读时，即使策略版本未变也应重建编辑器。
      setData({ snapshot: id, policy, clients, grants, profiles, groups });
      setError('');
    } catch (failure) {
      if (id === read.current) setError('读取 MCP 权限失败。' + String(failure));
    } finally {
      if (id === read.current) setLoading(false);
    }
  }
  useEffect(() => {
    void reload();
    return () => {
      ++read.current;
    };
  }, []);
  return { data, error, loading, reload };
}

type Expirable = { expiresAt: number | null };
export function useExpiry(clients?: Expirable[], grants?: Expirable[], draft?: number) {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const deadlines = [...(clients ?? []), ...(grants ?? []), { expiresAt: draft }];
    const next = Math.min(...deadlines.map((c) => (c.expiresAt ?? Infinity) * 1000).filter((time) => time > now));
    if (!Number.isFinite(next)) return;
    const timer = setTimeout(() => setNow(Date.now()), Math.min(2_147_483_647, Math.max(1, next - Date.now())));
    return () => clearTimeout(timer);
  }, [clients, grants, draft, now]);
  return (item: Expirable) => item.expiresAt != null && item.expiresAt * 1000 <= Math.max(now, Date.now());
}

export function localDateTime(end?: number | null) {
  if (end == null) return '';
  const date = new Date(end * 1000);
  date.setMinutes(date.getMinutes() - date.getTimezoneOffset());
  return date.toISOString().slice(0, 19);
}

export function impactText(data: AgentData, changes: PolicyImpact[]) {
  return changes
    .map((item) => {
      const who = data.clients.find((c) => c.id === item.client)?.name ?? item.client;
      const where = data.profiles.find((p) => p.id === item.connection)?.name ?? item.connection;
      return `${who} / ${where} · ${item.action} · ${item.objects.join('、')}`;
    })
    .join('\n');
}
