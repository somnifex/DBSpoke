import { useEffect, useId, useRef, useState, type InputHTMLAttributes } from 'react';
import { Bot, ChevronRight, Eye, EyeOff, FolderOpen, Search, X } from 'lucide-react';
import { open } from '@tauri-apps/plugin-dialog';
import { confirmAction } from './confirmAction';
import { SearchInput } from './SearchInput';
import { isImeKey } from './ime';
import { connectionHint, errorMessage } from './errorMessage';
import type { AgentGroup, ConnectionLabel } from './api';
import { api, isFileDriver, isNetworkDriver, isSearchEngine, profileAdapter, usesOracle, type Adapter, type AdapterId, type NetworkTarget, type Profile, type ProfileInput, type RedisTarget, type SshTarget } from './api';

function SecretInput({ label, inline, ...props }: InputHTMLAttributes<HTMLInputElement> & { label: string; inline?: boolean }) {
  const id = useId();
  const [visible, setVisible] = useState(false);
  const toggle = (visible ? '隐藏' : '显示') + label.replace('（可选）', '');
  useEffect(() => { if (!props.value) setVisible(false); }, [props.value]);
  return <div className="secret-field">
    {!inline && <label htmlFor={id}>{label}</label>}
    <div className="secret-input">
      <input {...props} id={id} aria-label={inline ? label : undefined} type={visible ? 'text' : 'password'} autoComplete="off" spellCheck={false} />
      <button type="button" className="icon" aria-label={toggle} title={toggle} aria-controls={id}
        disabled={!props.value} onMouseDown={event => event.preventDefault()} onClick={() => setVisible(value => !value)}>
        {visible ? <EyeOff size={16}/> : <Eye size={16}/>}
      </button>
    </div>
  </div>;
}

function category(id: AdapterId) {
  if (isFileDriver(id)) return '本地文件';
  if (['rabbitmq','mqtt','kafka','pulsar','rocketmq'].includes(id)) return '消息队列';
  if (['etcd','zookeeper','nacos','xxljob'].includes(id)) return '协调、配置与调度';
  if (['mongodb','redis'].includes(id)) return '文档与键值';
  if (isSearchEngine(id)) return '搜索与向量';
  if (['timescaledb','questdb','iotdb','influxdb','tdengine','greptimedb'].includes(id)) return '时序数据库';
  return '关系型与分析';
}

export function ProfileDialog({ profile, adapters, close, saved, removed, reload, label, defaultReadOnly = false, samplePath = '', openAgent, agentLoad, suspended, refreshed }: {
  suspended?: boolean;
  refreshed?: boolean;
  openAgent?: (profile: Profile) => void;
  agentLoad?: 'failed' | 'loading';
  samplePath?: string;
  label?: ConnectionLabel;
  defaultReadOnly?: boolean;
  profile: Profile | null;
  adapters: Adapter[];
  close: () => void;
  saved: (profile: Profile, label?: ConnectionLabel, sample?: boolean) => void;
  removed: (id: string) => void;
  reload: (id: string) => Promise<void>;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [input, setInput] = useState<ProfileInput>(() => profile ?? { name: samplePath ? '示例订单' : '', path: samplePath, readOnly: defaultReadOnly, fileDriver: 'sqlite' });
  const [choosing, setChoosing] = useState(!profile && !samplePath);
  const [meta, setMeta] = useState<ConnectionLabel>(label ?? { group: '', environment: '', favorite: false });
  const [agentGroups, setAgentGroups] = useState<AgentGroup[]>([]);
  const [agentGroup, setAgentGroup] = useState(profile?.groupId ?? '');
  const [groupsFailed, setGroupsFailed] = useState(false);
  const [creationId] = useState(() => crypto.randomUUID());
  const submitting = useRef(false);
  const [conflict, setConflict] = useState(false);
  const [checkCreation, setCheckCreation] = useState(false);
  const findCreated = async () => {
    try {
      const found = (await api.list()).find(item => item.id === creationId);
      setCheckCreation(false);
      return found;
    } catch {
      setCheckCreation(true);
      throw Error('请核对连接是否已保存');
    }
  };
  async function loadGroups() {
    try {
      setAgentGroups(await api.agentGroups());
      setGroupsFailed(false);
    } catch {
      setGroupsFailed(true);
    }
  }
  useEffect(() => { void loadGroups(); }, []);
  const [adapterFilter, setAdapterFilter] = useState('');
  const terms = adapterFilter.trim().toLowerCase().split(/\s+/);
  const matches = adapters.filter(a => {
    const name = [a.label, a.id, category(a.id)].join(' ').toLowerCase();
    return terms.every(term => name.includes(term));
  });
  const groups = new Map<string,Adapter[]>();
  const common = ['sqlite','mysql','postgres','sqlserver','redis','mongodb'];
  for (const adapter of matches) {
    const group = !adapterFilter.trim() && common.includes(adapter.id) ? '常用数据源' : category(adapter.id);
    if (!groups.has(group)) groups.set(group,[]);
    groups.get(group)!.push(adapter);
  }
  const [driver, setDriver] = useState<AdapterId>(profile ? profileAdapter(profile) : 'sqlite');
  const [networkDraft, setNetworkDraft] = useState<NetworkTarget | null>(profile?.network ?? null);
  const [endpoint, setEndpoint] = useState(profile?.meilisearch?.endpoint ?? '');
  const [searchCaFile, setSearchCaFile] = useState(profile?.meilisearch?.caFile ?? '');
  const [apiKey, setApiKey] = useState<string>();
  const [searchUser, setSearchUser] = useState(profile?.meilisearch?.user ?? '');
  const [searchNamespace, setSearchNamespace] = useState(profile?.meilisearch?.namespace ?? '');
  const [searchDatabase, setSearchDatabase] = useState(profile?.meilisearch?.database ?? '');
  const search = isSearchEngine(driver);
  const searchEngine = search ? driver : 'meilisearch';
  const etcd = searchEngine === 'etcd';
  const mongo = searchEngine === 'mongodb';
  const zookeeper = searchEngine === 'zookeeper';
  const nacos = searchEngine === 'nacos';
  const xxlJob = searchEngine === 'xxljob';
  const rabbitMq = searchEngine === 'rabbitmq';
  const mqtt = searchEngine === 'mqtt';
  const kafka = searchEngine === 'kafka';
  const pulsar = searchEngine === 'pulsar';
  const rocket = searchEngine === 'rocketmq';
  const passwordAuth = etcd || mongo || zookeeper || nacos || xxlJob || rabbitMq || mqtt || kafka || rocket;
  const basicSearchAuth = searchEngine === 'elasticsearch' || searchEngine === 'opensearch' || searchEngine === 'chroma' || passwordAuth;
  const searchLogin = basicSearchAuth && (!kafka || searchDatabase) ? searchUser.trim() : '';
  const namespace = etcd ? searchNamespace : searchEngine === 'chroma' || searchEngine === 'weaviate' || zookeeper || rabbitMq || mqtt || pulsar || rocket || xxlJob ? searchNamespace.trim() : '';
  const database = searchEngine === 'chroma' || searchEngine === 'milvus' || mongo || pulsar || rocket ? searchDatabase.trim() : nacos || xxlJob ? searchDatabase.trim() || '2' : kafka ? searchDatabase : '';
  const seedList = mongo || kafka || zookeeper;
  const searchUsesTls = mongo
    ? /^mongodb\+srv:/i.test(endpoint.trim()) || /[?&]tls=true(?:&|$)/.test(endpoint.trim())
    : endpoint.trim().toLowerCase().startsWith(zookeeper ? 'zookeepers:' : mqtt ? 'mqtts:' : kafka ? 'kafkas:' : pulsar ? 'pulsar+ssl:' : 'https:');
  const searchCa = searchUsesTls ? searchCaFile.trim() || null : null;
  const canReuseSearchKey = profile?.meilisearch?.endpoint === endpoint.trim()
    && (profile?.meilisearch?.caFile ?? null) === searchCa && (profile?.meilisearch?.user ?? '') === searchLogin
    && (profile?.meilisearch?.namespace ?? '') === namespace && (profile?.meilisearch?.database ?? '') === database;
  const searchInput = { name: input.name, readOnly: input.readOnly, target: { endpoint: endpoint.trim(), caFile: searchCa, engine: searchEngine, user: searchLogin, namespace, database }, apiKey };
  const [redisDraft, setRedisDraft] = useState<RedisTarget>(() => profile?.redis ?? {
    host: 'localhost', port: 6379, database: 0, user: '', tls: 'verified', caFile: null,
  });
  const canReuseRedisPassword = profile?.redis && profile.redis.host === redisDraft.host
    && profile.redis.port === redisDraft.port && profile.redis.database === redisDraft.database
    && profile.redis.user === redisDraft.user && profile.redis.tls === redisDraft.tls
    && profile.redis.caFile === redisDraft.caFile;
  const redis = driver === 'redis';
  const target = isNetworkDriver(driver) ? networkDraft : null;
  const databaseOptional = target?.driver === 'mysql';
  const requiresUser = target && target.driver !== 'sphinx' && target.driver !== 'influxdb';
  const databaseLabel = target && (usesOracle(target.driver) ? '服务名' : target.driver === 'iris' || target.driver === 'cache' ? '命名空间'
    : target.driver === 'dameng' ? 'Schema' : target.driver === 'trino' || target.driver === 'presto' ? 'Catalog' : target.influx?.version === '2' ? 'Bucket' : '数据库');
  const searchUserRequired = xxlJob || rabbitMq || (kafka && !!database);
  const searchUserLabel = xxlJob || rabbitMq ? '管理账号' : rocket ? 'Access Key（可选）' : searchUserRequired ? '用户名' : '用户名（可选）';
  const namespaceLabel = rocket ? '独立取样组' : database ? '租户/命名空间' : '完整主题地址';
  const missing = search ? [!endpoint.trim() && '服务地址', (pulsar || rocket) && !namespace && namespaceLabel,
      mongo && !database && '数据库', searchUserRequired && !searchLogin && searchUserLabel]
    : redis ? [!redisDraft.host && '主机', !redisDraft.port && '端口', !Number.isInteger(redisDraft.database) && '逻辑数据库']
    : target ? [!target.host && '主机', !target.port && '端口', !databaseOptional && !target.database.trim() && databaseLabel, requiresUser && !target.user.trim() && '用户名',
      target.influx?.version === '2' && !target.influx.organization?.trim() && '组织', target.driver === 'gbase8s' && !target.serverName?.trim() && '实例名']
    : [!input.path.trim() && '数据库文件'];
  const supportsSsh = adapters.some((adapter) => adapter.id === driver && adapter.sshTunnel);
  const [password, setPassword] = useState<string>();
  const redisInput = { name: input.name, readOnly: input.readOnly, target: redisDraft, password };
  const [sshSecret, setSshSecret] = useState<string>();
  const ssh = target?.ssh;
  const savedSsh = profile?.network?.ssh;
  const canReuseSshSecret = !!ssh && !!savedSsh && ssh.host === savedSsh.host && ssh.port === savedSsh.port
    && ssh.user === savedSsh.user && ssh.hostFingerprint === savedSsh.hostFingerprint
    && ssh.auth.method === savedSsh.auth.method
    && (ssh.auth.method !== 'keyFile' || (savedSsh.auth.method === 'keyFile' && ssh.auth.path === savedSsh.auth.path));
  if (ssh) missing.push(!ssh.host && 'SSH 主机', !ssh.port && 'SSH 端口', !ssh.user.trim() && 'SSH 用户名',
    !ssh.hostFingerprint && 'SSH 主机指纹', ssh.auth.method === 'keyFile' ? !ssh.auth.path.trim() && 'SSH 私钥文件'
      : !canReuseSshSecret && !sshSecret && 'SSH 密码');
  const requiredFields = missing.filter(Boolean);
  const [uri, setUri] = useState('');
  const [dsnDriver, setDsnDriver] = useState<AdapterId | ''>('');
  const id = profile?.id ?? null;
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState('');
  const [failed, setFailed] = useState(false);
  const [confirmRemove, setConfirmRemove] = useState(false);
  const snapshot = JSON.stringify([input, driver, meta, agentGroup, networkDraft, endpoint, searchCaFile, apiKey, searchUser, searchNamespace, searchDatabase, redisDraft, password, sshSecret, uri, dsnDriver]);
  const original = useRef(snapshot);
  const dirty = original.current !== snapshot;
  const showRefresh = refreshed && !dirty && !status && !busy && !confirmRemove;
  const returningFromAgent = useRef(refreshed);
  useEffect(() => {
    if (suspended) {
      setConfirmRemove(false);
      returningFromAgent.current = true;
      return;
    }
    const node = dialog.current!;
    node.showModal();
    if (returningFromAgent.current) {
      node.querySelector<HTMLButtonElement>('.open-agent')?.focus();
      returningFromAgent.current = false;
    }
    return () => node.close();
  }, [suspended]);
  useEffect(() => {
    if (!refreshed) dialog.current?.querySelector<HTMLInputElement>(choosing ? '.source-chooser input' : '#connection-name')?.focus({ preventScroll: true });
    dialog.current?.querySelector('.dialog-fields')?.scrollTo(0,0);
  },[choosing,refreshed]);
  async function mayDiscard() {
    return !dirty || await confirmAction('关闭连接设置', '放弃未保存的修改？', '放弃修改');
  }
  async function dismiss() {
    if (confirmRemove) {
      setConfirmRemove(false);
      dialog.current?.querySelector<HTMLButtonElement>('.connection-actions .danger')?.focus();
      return;
    }
    if (!busy && await mayDiscard()) close();
  }

  function update(change: Partial<ProfileInput>) {
    setInput((previous) => ({ ...previous, ...change }));
  }

  function updateTarget(change: Partial<NetworkTarget>) {
    setNetworkDraft((previous) => previous && { ...previous, ...change });
  }

  function updateRedis(change: Partial<RedisTarget>) {
    setRedisDraft((previous) => ({ ...previous, ...change }));
    if (change.database === undefined) setPassword(undefined);
  }

  function updateSsh(change: Partial<SshTarget>) {
    if (ssh) updateTarget({ ssh: { ...ssh, ...change } });
  }

  function selectAdapter(id: string) {
    const adapter = adapters.find((item) => item.id === id);
    if (!adapter) return;
    setChoosing(false);
    setStatus('');
    setFailed(false);
    setDriver(adapter.id);
    if (adapter.id !== driver) {
      setPassword(undefined);
      setSshSecret(undefined);
      setApiKey(undefined);
      if (isSearchEngine(adapter.id)) {
        setEndpoint('');
        setSearchCaFile('');
        setSearchUser('');
        setSearchNamespace('');
        setSearchDatabase('');
      }
    }
    if (isFileDriver(adapter.id)) {
      update({ fileDriver: adapter.id, path: adapter.id === driver ? input.path : '' });
      return;
    }
    if (!isNetworkDriver(adapter.id) || adapter.defaultPort === null) return;
    const { id: next, defaultPort: port, verifiedTls } = adapter;
    setNetworkDraft((previous) => previous?.driver === next ? previous : ({
      host: previous?.host ?? 'localhost', database: next === 'sphinx' || next === 'hive' ? 'default' : previous?.database ?? '',
      user: next === 'sphinx' || next === 'influxdb' ? '' : previous?.user ?? '',
      driver: next, port, tls: verifiedTls ? 'verified' : 'disabled', caFile: null,
      influx: next === 'influxdb' ? { version: '2', organization: '' } : undefined,
      serverName: next === 'gbase8s' ? '' : undefined,
    }));
  }

  async function action(run: () => Promise<void>) {
    if (submitting.current) return;
    submitting.current = true;
    setBusy(true);
    setConfirmRemove(false);
    setStatus('');
    setFailed(false);
    try {
      await run();
    } catch (error) {
      setFailed(true);
      setStatus(errorMessage(error));
    } finally {
      submitting.current = false;
      setBusy(false);
    }
  }

  return <dialog ref={dialog} className="connection-dialog profile-dialog" data-choosing={choosing} aria-labelledby="connection-heading" onCancel={(event) => {
    event.preventDefault();
    void dismiss();
  }}>
    <form onSubmit={(event) => {
      event.preventDefault();
      if (choosing || conflict) return;
      void action(async () => {
        if (checkCreation) {
          const found = await findCreated();
          if (found) saved(found);
          else setStatus('连接未保存');
          return;
        }
        const revision = profile?.sqlRevision ?? profile?.searchRevision ?? profile?.redisRevision;
        if (profile && !revision) throw Error('连接已更改，请重新加载');
        const save = {
          id: id ?? creationId, groupId: agentGroup || null,
          previous: profile ? { name: profile.name, groupId: profile.groupId, revision: revision! } : null,
        };
        let savedProfile: Profile;
        try {
          savedProfile = search ? await api.saveSearch(save, searchInput) : target
            ? await api.saveNetwork(save, { name: input.name, readOnly: input.readOnly, target, password, sshSecret })
            : redis ? await api.saveRedis(save, redisInput) : await api.save(save, input);
        } catch (error) {
          if (errorMessage(error).includes('分组已删除')) await loadGroups();
          if (profile) {
            if (['连接已更改，请重新加载', '连接不存在或已删除'].includes(errorMessage(error))) setConflict(true);
            throw error;
          }
          // 只查询本次创建的结果，核对失败时下一次操作仍只读取。
          const found = await findCreated();
          if (!found) throw error;
          savedProfile = found;
        }
        saved(savedProfile, { ...meta, group: meta.group.trim(), environment: meta.environment.trim() },
          !!samplePath && driver === 'sqlite' && input.path === samplePath);
      });
    }}>
      <header className="dialog-header">
        <h2 id="connection-heading">{profile ? '编辑连接' : choosing ? '选择数据源' : '新建连接'}</h2>
        {showRefresh && <span className="muted" id="profile-refreshed" role="status">连接已更新</span>}
        {dirty && <span className="muted">未保存</span>}
        <button type="button" className="icon" onClick={() => void dismiss()} disabled={busy} aria-label="关闭" title="关闭"><X size={16} /></button>
      </header>
      <fieldset className="dialog-fields" disabled={busy} onChange={() => {
        setConfirmRemove(false);
        setStatus('');
      }}>
        {choosing && <div className="source-chooser filter-box"><Search size={16}/>
          <SearchInput aria-label="查找数据源" placeholder="查找数据库、服务或分类" value={adapterFilter} onValueChange={setAdapterFilter} onKeyDown={e => {
            if (e.key === 'ArrowDown') {
              e.preventDefault();
              dialog.current?.querySelector<HTMLButtonElement>('[data-driver]')?.focus();
              return;
            }
            if (e.key !== 'Enter') return;
            e.preventDefault(); if (matches.length === 1) selectAdapter(matches[0].id);
          }}/>
        </div>}
        {choosing && adapters.some(({ id }) => isNetworkDriver(id)) && <details>
          <summary>自定义连接（URI / DSN）</summary>
          <label>DSN 驱动 <select value={dsnDriver} disabled={busy} onChange={(event) => setDsnDriver(event.target.value as AdapterId | '')}>
            <option value="">从 URI 识别</option>
            {adapters.map(({ id, label }) => <option key={id} value={id}>{label}</option>)}
          </select></label>
          <div className="field-row">
            <SecretInput inline label="连接 URI 或 DSN" disabled={busy} value={uri} onChange={(event) => setUri(event.target.value)} onKeyDown={(event) => { if (!isImeKey(event.nativeEvent) && event.key === 'Enter') event.preventDefault(); }} />
            <button type="button" disabled={busy || !uri.trim()} onClick={() => void action(async () => {
              const fileDriver = dsnDriver && isFileDriver(dsnDriver) ? dsnDriver : null;
              const imported = !dsnDriver || dsnDriver === 'redis' || fileDriver ? await api.importCustomUri(uri, fileDriver)
                : isSearchEngine(dsnDriver) ? { kind: 'search' as const, ...await api.importSearchUri(uri, dsnDriver) }
                : { kind: 'network' as const, ...await api.importNetworkUri(uri, isNetworkDriver(dsnDriver) ? dsnDriver : null) };
              if (dsnDriver === 'redis' && imported.kind !== 'redis') throw new Error('连接 URI 与 Redis 驱动不匹配');
              setSshSecret(undefined);
              setPassword(undefined);
              setApiKey(undefined);
              if (imported.kind === 'file') {
                selectAdapter(imported.driver);
                update({ fileDriver: imported.driver, path: imported.path });
              } else if (imported.kind === 'search') {
                setDriver(imported.target.engine ?? 'meilisearch');
                setEndpoint(imported.target.endpoint);
                setSearchCaFile(imported.target.caFile ?? '');
                setSearchUser(imported.target.user ?? '');
                setSearchNamespace(imported.target.namespace ?? '');
                setSearchDatabase(imported.target.database ?? '');
                setApiKey(imported.apiKey ?? undefined);
              } else if (imported.kind === 'redis') {
                setDriver('redis');
                setRedisDraft(imported.target);
                setPassword(imported.password ?? undefined);
              } else {
                setDriver(imported.target.driver);
                setNetworkDraft(imported.target);
                setPassword(imported.password ?? undefined);
              }
              setUri('');
              setChoosing(false);
              setFailed(false);
              setStatus('已填入连接参数');
            })}>填入参数</button>
          </div>
        </details>}
        {choosing ? <div className="source-groups" onKeyDown={event => {
          if (isImeKey(event.nativeEvent) || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
          if (!['ArrowDown','ArrowUp','ArrowLeft','ArrowRight'].includes(event.key)) return;
          const buttons = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>('[data-driver]'));
          const index = buttons.findIndex(button => button === event.target);
          if (index < 0) return;
          event.preventDefault();
          if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
            buttons[index + (event.key === 'ArrowRight' ? 1 : -1)]?.focus();
            return;
          }
          const current = buttons[index];
          const order = event.key === 'ArrowDown' ? buttons.slice(index + 1) : buttons.slice(0,index).reverse();
          const next = order.find(button => button.offsetTop !== current.offsetTop);
          if (next) {
            const aligned = order.find(button => button.offsetTop === next.offsetTop && button.offsetLeft === current.offsetLeft);
            (aligned ?? next).focus();
          } else if (event.key === 'ArrowUp') dialog.current?.querySelector<HTMLInputElement>('.source-chooser input')?.focus();
        }}>
          {!matches.length && <p role="status">没有匹配的数据源。<button type="button" onClick={() => {
            setAdapterFilter(''); dialog.current?.querySelector<HTMLInputElement>('.source-chooser input')?.focus();
          }}>查看全部</button></p>}
          {[...groups].sort(([a],[b]) => Number(b === '常用数据源') - Number(a === '常用数据源')).map(([group,items]) => <section key={group}>
            <h3>{group}</h3><div>{items.map(a => <button type="button" key={a.id} data-driver={a.id} onClick={() => selectAdapter(a.id)}>{a.label}<ChevronRight size={14}/></button>)}</div>
          </section>)}
        </div> : <>
        <div className="change-title"><strong>{adapters.find(a=>a.id===driver)?.label ?? driver}</strong>
          {profile && openAgent && <button type="button" className="bordered open-agent" aria-describedby={showRefresh ? 'profile-refreshed' : undefined}
            title={dirty ? '请先保存连接' : undefined} disabled={dirty || busy || agentLoad === 'loading'} onClick={() => openAgent(profile)}><Bot size={15}/>{agentLoad === 'loading' ? '正在打开…' : 'MCP 权限'}</button>}
          {!profile && !samplePath && <button type="button" onClick={() => {setChoosing(true);setStatus('');}}>更换数据源</button>}
        </div>
        {agentLoad === 'failed' && <p className="error" role="alert">MCP 权限加载失败</p>}
        {samplePath && <p className="muted">示例文件已创建</p>}
        <label>连接名称 <input id="connection-name" required maxLength={100} value={input.name} onChange={(event) => update({ name: event.target.value })} /></label>
        {search ? <>
          <label>服务地址 <input required type={seedList ? 'text' : 'url'} spellCheck={false} autoComplete="off" placeholder={mongo ? 'mongodb://db1:27017,db2:27017/?replicaSet=rs0' : zookeeper ? 'zookeeper://zk1:2181,zk2:2181' : nacos ? 'https://localhost:8848/nacos' : xxlJob ? 'https://localhost:8080/xxl-job-admin' : rabbitMq ? 'http://localhost:15672' : mqtt ? 'mqtt://localhost:1883' : kafka ? 'kafka://broker1:9092,broker2:9092' : pulsar ? 'pulsar://localhost:6650' : rocket ? 'rocketmq://localhost:9876' : undefined} value={endpoint} onChange={(event) => { setEndpoint(event.target.value); setApiKey(undefined); }} /></label>
          {(nacos || xxlJob) && <label>API 版本 <select value={database} onChange={(event) => { setSearchDatabase(event.target.value); setApiKey(undefined); }}>
            {nacos && <option value="1">Nacos 1.x</option>}
            <option value="2">{nacos ? 'Nacos 2.x' : 'XXL-JOB 2.x 至 3.1'}</option>
            {nacos ? <option value="3">Nacos 3.x</option> : <>
              <option value="3.2">XXL-JOB 3.2</option><option value="3.3">XXL-JOB 3.3 至 3.4</option><option value="3.5">XXL-JOB 3.5</option>
            </>}
          </select></label>}
          {xxlJob && <label>执行器组 ID（可选）
            <input inputMode="numeric" pattern="[1-9][0-9]*" placeholder="留空使用管理视图" value={searchNamespace}
              onChange={(event) => { setSearchNamespace(event.target.value); setApiKey(undefined); }} />
          </label>}
          {kafka && <label>SASL 认证 <select value={database} onChange={(event) => { setSearchDatabase(event.target.value); setApiKey(undefined); }}>
            <option value="">无 SASL</option><option>SCRAM-SHA-256</option><option>SCRAM-SHA-512</option>
            {searchUsesTls && <option>PLAIN</option>}
          </select></label>}
          {pulsar && <label>管理 HTTP 地址 <input type="url" placeholder="http://localhost:8080" value={searchDatabase} onChange={(event) => { setSearchDatabase(event.target.value); setApiKey(undefined); }} /></label>}
          {rocket && <label>集群 Remoting Proxy（可选） <input type="url" placeholder="rocketmq://localhost:8080" value={searchDatabase} onChange={(event) => { setSearchDatabase(event.target.value); setApiKey(undefined); }} /></label>}
          {(pulsar || rocket) && <label>{namespaceLabel} <input required placeholder={pulsar ? database ? 'public/default' : 'persistent://public/default/events' : 'dbspoke-inspect'} value={searchNamespace} onChange={(event) => setSearchNamespace(event.target.value)} /></label>}
          {mqtt && <label>默认订阅主题 <input value={searchNamespace} onChange={(event) => { setSearchNamespace(event.target.value); setApiKey(undefined); }} /></label>}
          {rabbitMq && <label>虚拟主机 <input placeholder="/" value={searchNamespace} onChange={(event) => { setSearchNamespace(event.target.value); setApiKey(undefined); }} /></label>}
          {zookeeper && <label>根节点 <input placeholder="/" value={searchNamespace} onChange={(event) => { setSearchNamespace(event.target.value); setApiKey(undefined); }} /></label>}
          {etcd && <label>键前缀（可选） <input spellCheck={false} placeholder="UTF-8 文本或 hex: 前缀" value={searchNamespace} onChange={(event) => { setSearchNamespace(event.target.value); setApiKey(undefined); }} /></label>}
          {mongo && <label>数据库 <input required value={searchDatabase} onChange={(event) => { setSearchDatabase(event.target.value); setApiKey(undefined); }} /></label>}
          {searchEngine === 'chroma' && <div className="field-row chroma-target">
            <label>租户 <input placeholder="default_tenant" value={searchNamespace} onChange={(event) => { setSearchNamespace(event.target.value); setApiKey(undefined); }} /></label>
            <label>数据库 <input placeholder="default_database" value={searchDatabase} onChange={(event) => { setSearchDatabase(event.target.value); setApiKey(undefined); }} /></label>
          </div>}
          {searchEngine === 'milvus' && <label>数据库 <input placeholder="default" value={searchDatabase} onChange={(event) => { setSearchDatabase(event.target.value); setApiKey(undefined); }} /></label>}
          {searchEngine === 'weaviate' && <label>租户 <input value={searchNamespace} onChange={(event) => { setSearchNamespace(event.target.value); setApiKey(undefined); }} /></label>}
          {searchUsesTls && <label>CA 证书文件（可选） <input value={searchCaFile} onChange={(event) => { setSearchCaFile(event.target.value); setApiKey(undefined); }} /></label>}
          {basicSearchAuth && (!kafka || database) && <label>{searchUserLabel} <input required={searchUserRequired} value={searchUser} onChange={(event) => { setSearchUser(event.target.value); setApiKey(undefined); }} /></label>}
          {(!passwordAuth || searchLogin) && <SecretInput key={driver} label={rocket ? 'Secret Key' : pulsar ? 'Pulsar Token（TLS）' : searchLogin ? '密码' : 'API 密钥'} value={apiKey ?? ''}
            placeholder={canReuseSearchKey ? '留空保留原凭据' : undefined}
            onChange={(event) => setApiKey(event.target.value || undefined)} />}
          {profile && <label className="check"><input type="checkbox" checked={apiKey === ''} onChange={(event) => setApiKey(event.target.checked ? '' : undefined)} />{searchLogin ? '使用空密码' : passwordAuth ? '清除已保存的凭据' : '使用无密钥连接'}</label>}
        </> : redis ? <>
          <div className="field-row">
            <label>主机 <input required value={redisDraft.host} onChange={(event) => updateRedis({ host: event.target.value.trim() })} /></label>
            <label>端口 <input required type="number" min={1} max={65535} value={redisDraft.port || ''} onChange={(event) => updateRedis({ port: Number(event.target.value) })} /></label>
          </div>
          <label>逻辑数据库 <input required type="number" min={0} max={4294967295} value={Number.isNaN(redisDraft.database) ? '' : redisDraft.database} onChange={(event) => updateRedis({ database: event.target.valueAsNumber })} /></label>
          <label>ACL 用户名（可选） <input value={redisDraft.user} onChange={(event) => updateRedis({ user: event.target.value })} /></label>
          <SecretInput key="redis" label="密码" value={password ?? ''} placeholder={canReuseRedisPassword ? '留空保留原密码' : undefined} onChange={(event) => setPassword(event.target.value || undefined)} />
          {profile && !redisDraft.user && <label className="check"><input type="checkbox" checked={password === ''} onChange={(event) => setPassword(event.target.checked ? '' : undefined)} />使用无密码连接</label>}
          <label>TLS <select value={redisDraft.tls} onChange={(event) => updateRedis({ tls: event.target.value as RedisTarget['tls'], caFile: null })}>
            <option value="verified">验证证书和主机名</option><option value="disabled">不使用 TLS</option>
          </select></label>
          {redisDraft.tls === 'verified' && <label>CA 证书文件（可选） <input value={redisDraft.caFile ?? ''} onChange={(event) => updateRedis({ caFile: event.target.value || null })} /></label>}
        </> : target ? <>
          <div className="field-row">
            <label>主机 <input required value={target.host} onChange={(event) => updateTarget({ host: event.target.value.trim() })} /></label>
            <label>端口 <input required type="number" min={1} max={65535} value={target.port || ''} onChange={(event) => updateTarget({ port: Number(event.target.value) })} /></label>
          </div>
          {target.driver === 'hive' && <label>HiveServer2 传输 <select value={target.hiveTransport ?? ''} onChange={(event) => {
            const hiveTransport = (event.target.value || undefined) as NetworkTarget['hiveTransport'];
            const defaultPort = target.hiveTransport === 'http' ? 10001 : 10000;
            updateTarget({ hiveTransport, hiveHttpPath: undefined, port: target.port === defaultPort ? hiveTransport === 'http' ? 10001 : 10000 : target.port });
          }}><option value="">Binary · NOSASL</option><option value="sasl_plain">Binary · SASL PLAIN</option><option value="http">HTTP</option></select></label>}
          {target.hiveTransport === 'http' && <label>HTTP 路径 <input placeholder="/cliservice" value={target.hiveHttpPath ?? ''} onChange={(event) => updateTarget({ hiveHttpPath: event.target.value || undefined })} /></label>}
          {target.influx && <label>InfluxDB 版本 <select value={target.influx.version} onChange={(event) => {
            const version = event.target.value as '1' | '2' | '3';
            setPassword(undefined);
            updateTarget({ influx: { version }, user: '' });
          }}><option value="1">1.x · InfluxQL</option><option value="2">2.x · Flux</option><option value="3">3.x · SQL</option></select></label>}
          {target.influx?.version === '2' && <label>组织 <input required value={target.influx.organization ?? ''} onChange={(event) => updateTarget({ influx: { version: '2', organization: event.target.value } })} /></label>}
          {target.driver === 'gbase8s' && <label>实例名（DBSERVERNAME） <input required placeholder="gbase01" value={target.serverName ?? ''} onChange={(event) => updateTarget({ serverName: event.target.value })} /></label>}
          {target.driver !== 'sphinx' && <label>{databaseLabel}{databaseOptional && '（可选）'} <input required={!databaseOptional} value={target.database} onChange={(event) => updateTarget({ database: event.target.value })} /></label>}
          <div className="connection-login">
            {(!target.influx || target.influx.version === '1') && <label>用户名 <input required={!!requiresUser} value={target.user} onChange={(event) => updateTarget({ user: event.target.value })} /></label>}
            <SecretInput key={driver + (target.influx?.version ?? '')} label={target.influx && target.influx.version !== '1' ? 'API Token' : '密码'} value={password ?? ''} placeholder={profile ? '留空保留原凭据' : undefined} onChange={(event) => {
              setPassword(event.target.value || undefined);
            }} />
          </div>
          {profile && target.influx?.version !== '2' && <label className="check"><input type="checkbox" checked={password === ''} onChange={(event) => setPassword(event.target.checked ? '' : undefined)} />{target.influx?.version === '3' ? '使用无 Token 连接' : '使用空密码'}</label>}
          {adapters.find((adapter) => adapter.id === target.driver)?.verifiedTls && <label>TLS <select value={target.tls} onChange={(event) => updateTarget({ tls: event.target.value as NetworkTarget['tls'] })}>
            <option value="verified">验证证书和主机名</option>
            <option value="disabled">不使用 TLS</option>
          </select></label>}
          {target.tls === 'verified' && <label>CA 证书文件（可选） <input value={target.caFile ?? ''} onChange={(event) => updateTarget({ caFile: event.target.value || null })} /></label>}
          {supportsSsh && <label className="check"><input type="checkbox" checked={!!ssh} onChange={(event) => {
            updateTarget({ ssh: event.target.checked ? savedSsh ?? {
              host: '', port: 22, user: '', hostFingerprint: '', auth: { method: 'password' },
            } : null });
            setSshSecret(undefined);
          }} />使用 SSH 隧道</label>}
          {ssh && <fieldset className="ssh-fields">
            <legend>SSH 隧道设置</legend>
            <div className="field-row">
              <label>SSH 主机 <input required value={ssh.host} onChange={(event) => updateSsh({ host: event.target.value.trim() })} /></label>
              <label>SSH 端口 <input required type="number" min={1} max={65535} value={ssh.port || ''} onChange={(event) => updateSsh({ port: Number(event.target.value) })} /></label>
            </div>
            <label>SSH 用户名 <input required value={ssh.user} onChange={(event) => updateSsh({ user: event.target.value })} /></label>
            <label>SSH 主机指纹 <input required placeholder="SHA256:…" value={ssh.hostFingerprint} onChange={(event) => updateSsh({ hostFingerprint: event.target.value.trim() })} /></label>
            <label>SSH 认证 <select value={ssh.auth.method} onChange={(event) => {
              updateSsh({ auth: event.target.value === 'keyFile' ? { method: 'keyFile', path: '' } : { method: 'password' } });
              setSshSecret(undefined);
            }}>
              <option value="password">密码</option>
              <option value="keyFile">私钥文件</option>
            </select></label>
            {ssh.auth.method === 'keyFile' && <label>SSH 私钥文件 <input required value={ssh.auth.path} onChange={(event) => updateSsh({ auth: { method: 'keyFile', path: event.target.value } })} /></label>}
            <SecretInput key={ssh.auth.method} label={ssh.auth.method === 'keyFile' ? 'SSH 私钥口令（可选）' : 'SSH 密码'} required={ssh.auth.method === 'password' && !canReuseSshSecret} value={sshSecret ?? ''} placeholder={canReuseSshSecret ? '留空保留原凭据' : undefined} onChange={(event) => {
              setSshSecret(event.target.value || undefined);
            }} />
            {ssh.auth.method === 'keyFile' && canReuseSshSecret && <label className="check"><input type="checkbox" checked={sshSecret === ''} onChange={(event) => setSshSecret(event.target.checked ? '' : undefined)} />使用无口令私钥</label>}
          </fieldset>}
        </> : <>
        <label htmlFor="database-path">数据库文件</label>
        <div className="field-row">
          <input id="database-path" required value={input.path} onChange={(event) => update({ path: event.target.value })} />
          <button type="button" className="icon bordered" title="浏览文件" aria-label="浏览文件" disabled={busy} onClick={() => void action(async () => {
            const path = await open({ directory: false, multiple: false });
            if (path) update({ path, name: input.name || path.split(/[/\\]/).pop() || adapters.find(({ id }) => id === driver)?.label || '' });
          })}><FolderOpen size={17} /></button>
          {driver === 'duckdb' && !profile && <button type="button" disabled={busy || input.readOnly} onClick={() => void action(async () => {
            const path = await api.createDuckdbFile();
            if (path) update({ path, name: input.name || path.split(/[/\\]/).pop() || 'DuckDB' });
          })}>新建文件</button>}
        </div>
        </>}
        {driver === 'tidb' && input.readOnly && <p>只读快照时间约为会话开始前 1 秒</p>}
        <p id="mcp-group-hint">MCP 分组影响密钥权限，保存后按新分组规则生效。侧栏分组仅用于整理连接。</p>
        <label>MCP 分组<select aria-describedby="mcp-group-hint" disabled={groupsFailed} value={agentGroup} onChange={(event) => setAgentGroup(event.target.value)}>
          <option value="">不加入分组</option>
          {agentGroup && !agentGroups.some(group => group.id === agentGroup) && <option value={agentGroup}>原分组（未加载）</option>}
          {agentGroups.map((group) => <option value={group.id} key={group.id}>{group.name}</option>)}
        </select></label>
        {groupsFailed && <div role="alert">分组加载失败 <button type="button" onClick={() => void loadGroups()}>重试</button></div>}
        <div className="connection-meta"><label>侧栏分组<input value={meta.group} placeholder="未分组" maxLength={40} onChange={e => setMeta({...meta,group:e.target.value})}/></label>
          <label>环境<input list="environments" value={meta.environment} maxLength={24} onChange={e => setMeta({...meta,environment:e.target.value})}/></label>
          <datalist id="environments">{['本地','开发','测试','预发布','生产'].map(env => <option key={env}>{env}</option>)}</datalist>
          <label className="check"><input type="checkbox" checked={meta.favorite} onChange={e => setMeta({...meta,favorite:e.target.checked})}/>收藏</label>
        </div>
        </>}
      </fieldset>
      <div className="connection-feedback">
        {busy && <p role="status">正在处理…</p>}
        {status && <p className={failed ? 'error' : 'success'} role="status">{status}</p>}
        {failed && status && connectionHint(status) && <p className="muted">{connectionHint(status)}</p>}
        {confirmRemove && profile && <p role="status" id="profile-delete-message">删除连接“{profile.name}”？{!search && !target && !redis && '数据库文件会保留。'}</p>}
      </div>
      {choosing ? <footer className="dialog-footer"><span className="muted" role="status">{matches.length} 个数据源</span><span className="spacer"/><button type="button" disabled={busy} onClick={() => void dismiss()}>取消</button></footer>
      : <footer className="dialog-footer connection-actions">
        <label className="check"><input type="checkbox" disabled={busy} checked={input.readOnly} onChange={(event) => {setStatus(''); setConfirmRemove(false); update({ readOnly: event.target.checked });}} />只读连接</label>
        {profile && <button type="button" disabled={busy} title="导出已保存的配置，凭据保留在本机" onClick={() => void action(async () => {
          if (await api.exportProfile(profile.id)) {
            setFailed(false);
            setStatus('已导出连接配置');
          }
        })}>导出配置</button>}
        {profile && <button type="button" disabled={busy} title="复制已保存的连接配置" onClick={() => void action(async () => {
          if (await mayDiscard()) saved(await api.duplicate(profile.id), label && {...label, favorite: false});
        })}>复制连接</button>}
        {confirmRemove && <button type="button" autoFocus aria-describedby="profile-delete-message" onClick={() => void dismiss()}>取消</button>}
        {profile && <button type="button" className="danger" disabled={busy} aria-describedby={confirmRemove ? 'profile-delete-message' : undefined} onClick={() => {
          if (!confirmRemove) return setConfirmRemove(true);
          void action(async () => { await api.remove(profile.id); removed(profile.id); });
        }}>{confirmRemove ? '确认删除' : '删除连接'}</button>}
        <span className="spacer" />
        <button type="button" disabled={busy || !!requiredFields.length} title={requiredFields.length ? '缺少' + requiredFields.join('、') : undefined} onClick={(event) => {
          const invalid = event.currentTarget.form?.querySelector<HTMLInputElement>('input:invalid:not(#connection-name)');
          if (invalid) return invalid.reportValidity();
          void action(async () => {
            if (search) await api.testSearch(id, searchInput);
            else if (redis) await api.testRedis(id, redisInput);
            else if (target) await api.testNetwork(id, { name: input.name, readOnly: input.readOnly, target, password, sshSecret });
            else await api.test(input);
            setFailed(false);
            setStatus('连接成功');
          });
        }}>测试连接</button>
        {conflict && profile ? <button type="button" disabled={busy} onClick={() => void action(async () => {
          if (await mayDiscard()) await reload(profile.id);
          else setStatus('连接已更改，请重新加载');
        })}>重新加载</button> : <button className="primary" type="submit" disabled={busy}>{checkCreation ? '核对保存结果' : '保存'}</button>}
      </footer>}
    </form>
  </dialog>;
}
