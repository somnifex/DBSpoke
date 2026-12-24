import { useContext, useEffect, useState } from 'react';
import { ChevronRight } from 'lucide-react';
import type { AgentData } from './AgentPolicy';
import { AgentAudit } from './AgentAuditDialog';
import { AgentWriteApproval, approvalKey, useAgentWriteQueue } from './AgentWriteApproval';
import { PreferencesContext } from './preferences';
import './mcp-activity.css';

export function McpActivity({ data, client, connection, failures }: {
  data: AgentData; client?: string; connection?: string; failures?: boolean;
}) {
  return <AgentAudit key={JSON.stringify([client, connection, failures])} clients={data.clients} profiles={data.profiles}
    grants={data.grants} client={client} connection={connection} recentFailures={failures ? client : undefined}/>;
}

const actions = { insert: '新增', update: '更新', delete: '删除' };

export function McpApprovals({ data }: { data: AgentData }) {
  const { queue, loading, unavailable } = useAgentWriteQueue();
  const { labels } = useContext(PreferencesContext);
  const [history, setHistory] = useState(false);
  const [selected, setSelected] = useState<string>();
  const current = selected ? queue.find(item => approvalKey(item) === selected) : undefined;
  useEffect(() => {
    if (!current) setSelected(undefined);
  }, [current]);

  return <div className="mc-approvals">
    <div className="access-choices" role="group" aria-label="审批记录类型">
      <button type="button" aria-pressed={!history} onClick={() => setHistory(false)}>待审批{queue.length > 0 && ` ${queue.length}`}</button>
      <button type="button" aria-pressed={history} onClick={() => setHistory(true)}>审批历史</button>
    </div>
    {history ? <AgentAudit clients={data.clients} profiles={data.profiles} grants={data.grants} approvals/> : <>
      {loading && <p role="status">正在读取待审批请求…</p>}
      {unavailable && <p className="error" role="alert">暂时无法核对请求，正在重新连接。</p>}
      {!loading && !unavailable && !queue.length && <p className="access-empty" role="status">暂无待审批请求</p>}
      {queue.length > 0 && <ul className="mc-pending" aria-label="待审批请求">
        {queue.map(item => {
          const { request } = item;
          const key = approvalKey(item);
          return <li key={key}>
            <div><strong>{actions[request.action]} · <bdi>{request.object}</bdi></strong>
              <span><bdi>{item.keyName}</bdi> · <bdi>{item.connectionName}</bdi> · {item.sessionAvailable ? 'stdio' : 'HTTP'}</span>
            </div>
            <span>有效至 {new Date(item.expiresAt * 1000).toLocaleString()}</span>
            <button type="button" className="bordered" onClick={() => setSelected(key)}
              aria-label={`审批 ${item.keyName} · ${item.connectionName} · ${actions[request.action]} ${request.object}`}>
              审批<ChevronRight size={14}/>
            </button>
          </li>;
        })}
      </ul>}
      {current && <AgentWriteApproval key={selected} current={current} labels={labels} count={queue.length} unavailable={unavailable}/>}
    </>}
  </div>;
}
