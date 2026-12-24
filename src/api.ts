import { Channel, invoke, isTauri } from '@tauri-apps/api/core';

export interface ConnectionLabel { group: string; environment: string; favorite: boolean }
export interface GrantTemplate { name: string; durationSeconds: number | null; pageLimit: number; pageKib: number; timeoutSeconds: number }
export interface HistoryPage<T> { entries: T[]; hasMore: boolean }
export interface StartupStatus { enabled: boolean; registered: boolean; notice: string | null }
export interface Preferences {
  silentAutoStart: boolean; closeBehavior: 'exit' | 'tray' | 'ask';
  minimizeToTray: boolean; alwaysShowTrayIcon: boolean; backgroundReminder: boolean;
  theme: 'system' | 'light' | 'dark';
  density: 'compact' | 'comfortable';
  fontSize: number; uiFontSize: number; tabSize: number; wrapLines: boolean; reduceMotion: boolean;
  readOnlyDefault: boolean; rememberRecent: boolean; recent: string[];
  sidebarWidth: number; sidebarOpen: boolean; resultsSize: number;
  labels: Record<string, ConnectionLabel>;
  grantTemplates: GrantTemplate[];
}

export interface ProfileInput {
  name: string;
  path: string;
  readOnly: boolean;
  fileDriver: FileDriver;
}

const postgresDrivers = ['postgres', 'timescaledb', 'kingbase', 'highgo', 'vastbase', 'opengauss', 'gaussdb', 'gbase8c', 'cockroachdb', 'kwdb', 'questdb'] as const;
const mysqlDrivers = ['mysql', 'mariadb', 'tidb', 'goldendb', 'oceanbase', 'yashandb', 'gbase8a', 'diros', 'starrocks', 'greptimedb', 'sphinx'] as const;
const httpSqlDrivers = ['trino', 'presto', 'clickhouse', 'tdengine', 'influxdb', 'iotdb'] as const;
const nativeSqlDrivers = ['oracle', 'oceanbaseoracle', 'sqlserver', 'firebird', 'gbase8s', 'hive', 'iris', 'cache', 'dameng'] as const;
export type Driver = typeof postgresDrivers[number] | typeof mysqlDrivers[number] | typeof httpSqlDrivers[number] | typeof nativeSqlDrivers[number];
export type FileDriver = 'sqlite' | 'duckdb';
const searchEngines = ['meilisearch', 'elasticsearch', 'opensearch', 'typesense', 'qdrant', 'chroma', 'milvus', 'weaviate', 'etcd', 'mongodb', 'zookeeper', 'nacos', 'xxljob', 'rabbitmq', 'mqtt', 'kafka', 'pulsar', 'rocketmq'] as const;
export type SearchEngine = typeof searchEngines[number];
export type AdapterId = Driver | FileDriver | SearchEngine | 'redis';
export const usesPostgres = (id: AdapterId | undefined) => !!id && postgresDrivers.some((driver) => driver === id);
export const usesMysql = (id: AdapterId) => mysqlDrivers.some((driver) => driver === id);
export const usesHttpSql = (id: AdapterId | undefined) => httpSqlDrivers.some((driver) => driver === id);
export const usesNativeSql = (id: AdapterId | undefined) => nativeSqlDrivers.some((driver) => driver === id);
export const usesOracle = (id: AdapterId | undefined) => id === 'oracle' || id === 'oceanbaseoracle';
export function supportsQuerySchema(profile: Profile) {
  const id = profile.network?.driver;
  return usesPostgres(id) || id === 'trino' || id === 'presto' || profile.fileDriver === 'duckdb'
    || (id === 'mysql' && !profile.network?.database);
}
export const isNetworkDriver = (id: AdapterId): id is Driver => usesMysql(id) || usesPostgres(id) || usesHttpSql(id) || usesNativeSql(id);
export const isFileDriver = (id: AdapterId): id is FileDriver => id === 'sqlite' || id === 'duckdb';
export const isSearchEngine = (id: AdapterId): id is SearchEngine => searchEngines.some((engine) => engine === id);
export interface Adapter {
  id: AdapterId;
  label: string;
  defaultPort: number | null;
  objectLevels: string[];
  verifiedTls: boolean;
  sshTunnel: boolean;
  queryCancellation: 'interrupt' | 'serverInterrupt' | 'stopReading' | 'unavailable';
  tabTransactions: boolean;
  agentStructure: boolean;
  agentStructureByName: boolean;
  agentQuery: boolean;
  agentQueryByName: boolean;
}
export type SshAuth = { method: 'password' } | { method: 'keyFile'; path: string };
export interface SshTarget { host: string; port: number; user: string; hostFingerprint: string; auth: SshAuth }
export interface NetworkTarget { driver: Driver; host: string; port: number; database: string; user: string; tls: 'disabled' | 'verified'; caFile: string | null; ssh?: SshTarget | null; influx?: { version: '1' | '2' | '3'; organization?: string }; serverName?: string; hiveTransport?: 'sasl_plain' | 'http'; hiveHttpPath?: string }
export interface NetworkInput { name: string; readOnly: boolean; target: NetworkTarget; password?: string; sshSecret?: string }
export interface SearchTarget { endpoint: string; caFile?: string | null; engine?: SearchEngine; user?: string; namespace?: string; database?: string }
export interface SearchInput { name: string; readOnly: boolean; target: SearchTarget; apiKey?: string }
export interface RedisTarget { host: string; port: number; database: number; user: string; tls: NetworkTarget['tls']; caFile: string | null }
export interface RedisInput { name: string; readOnly: boolean; target: RedisTarget; password?: string }
export interface ProfileSave {
  id: string;
  groupId: string | null;
  previous: { name: string; groupId: string | null; revision: string } | null;
}
export interface Profile extends ProfileInput { id: string; groupId: string | null; network: NetworkTarget | null; sqlRevision?: string; meilisearch?: SearchTarget | null; searchRevision?: string; redis?: RedisTarget | null; redisRevision?: string }
export const profileAdapter = (profile: Profile): AdapterId => profile.redis ? 'redis' : profile.meilisearch ? profile.meilisearch.engine ?? 'meilisearch' : profile.network?.driver ?? profile.fileDriver;
export interface RedisBytes { encoding: 'utf8' | 'hex'; value: string }
export interface RedisKeyPage { keys: RedisBytes[]; nextCursor: string | null }
export interface RedisValue { kind: string; ttlMs: string | null; expiry: string | null; rows: RedisBytes[][]; nextCursor: string | null; stringEditable: boolean }
export interface RedisDeletePreview { token: string; keyType: string }
export type RedisWriteOutcome = 'applied' | 'unknown';
export type RedisChange = { kind: 'create'; key: RedisBytes; value: RedisBytes; ttlMs?: string }
  | { kind: 'update'; key: RedisBytes; original: RedisBytes; value: RedisBytes }
  | { kind: 'delete'; key: RedisBytes; token: string }
  | { kind: 'hashField'; key: RedisBytes; field: RedisBytes; original?: RedisBytes; value?: RedisBytes; newKey: boolean }
  | { kind: 'setMember'; key: RedisBytes; member: RedisBytes; remove: boolean; newKey: boolean }
  | { kind: 'listAppend'; key: RedisBytes; value: RedisBytes; newKey: boolean }
  | { kind: 'listItem'; key: RedisBytes; index: string; original: RedisBytes; value?: RedisBytes }
  | { kind: 'expiry'; key: RedisBytes; keyType: string; original: string; ttlMs?: string }
  | { kind: 'sortedMember'; key: RedisBytes; member: RedisBytes; original?: string; score?: string; newKey: boolean }
  | { kind: 'streamAppend'; key: RedisBytes; fields: [RedisBytes, RedisBytes][]; newKey: boolean }
  | { kind: 'streamDelete'; key: RedisBytes; original: RedisBytes[] };
export interface SearchPage<T> { results: T[]; offset: number; limit: number; total: number }
export interface SearchIndex { uid: string; primaryKey: string | null; createdAt: string }
export interface SearchQuery { text: string; filter?: string; offset: number; limit: number }
export interface SearchHits { hits: string[]; offset: number; limit: number; estimatedTotalHits: number }
export type JobAction = 'start' | 'stop' | 'trigger';
export type SearchWrite = { kind: 'upsert'; document: string; original?: string; primaryKey?: string }
  | { kind: 'delete'; document: string }
  | { kind: 'jobAction'; action: JobAction; original: string };
export interface PublishReceipt { messageId?: string; queue?: string; offset?: string }
export type SearchWriteOutcome = { status: 'accepted'; uid: string } | { status: 'unknown' } | { status: 'applied'; receipt?: PublishReceipt | null };
export interface SearchTask { status: 'enqueued' | 'processing' | 'succeeded' | 'failed' | 'canceled'; error: { code: string } | null; affected: number | null }
export interface SchemaObject { name: string; schema: string | null; kind: 'table' | 'view' | 'index' | 'key' | 'node' | 'collection' | 'topic' | 'subscription' }
export interface ObjectColumn { name: string; declaredType: string; comment?: string }
export interface AgentWriteColumn { name: string; declaredType: string; primaryKey: boolean; writable: boolean }
export interface ObjectIndex { name: string; unique: boolean; primaryKey: boolean }
export interface SqlCatalog {
  defaultSchema: string | null;
  tables: [schema: string, table: string, columns: string[]][];
}
export interface AgentObjectGrant { name: string; schema?: string | null; fields: string[]; query: boolean }
export interface AgentProfile { id: string; name: string; groupId: string | null; adapter: Adapter; revision: string }
export interface AgentGroup { id: string; name: string; revision: number; connections: number }
export type Access = 'deny' | 'structure' | 'query';
export type AgentRead = 'off' | 'list' | 'structure' | 'query';
export interface AgentSelection {
  mode: 'all' | 'connected' | 'selected' | 'none';
  groups: string[]; connections: string[];
}
export interface AgentRule {
  client: string | null; kind: 'global' | 'key' | 'group' | 'connection'; id: string;
  visible: AgentSelection | null; operate: AgentSelection | null; read: AgentRead | null;
  deny: boolean; byName: boolean; futureFields: boolean; confirmTarget?: boolean;
}
export interface AgentDecision {
  client: string; connection: string; read: AgentRead; visible: boolean;
  connected: boolean; unknown: boolean; source: string; reason: string; verified: boolean;
}
export interface AgentRules { revision: number; rules: AgentRule[]; decisions: AgentDecision[] }
export type AgentWritePolicy = 'disabled' | 'confirm' | 'allow';
export type AgentWriteAction = 'insert' | 'update' | 'delete';
export interface AgentWriteGrant { object: string; actions: AgentWriteAction[]; fields: string[] }
export interface AgentWriteField { field: string; value: { type: 'null' } | { type: 'integer' | 'text'; value: string } | { type: 'real'; value: number } }
export interface AgentWriteRequest { requestId: string; connection: string; object: string; action: AgentWriteAction; values: AgentWriteField[]; key: AgentWriteField[]; expected: AgentWriteField[] }
export interface AgentWriteReceipt { requestId: string; state: string; affected: number | null; message: string }
export interface PendingAgentWrite { request: AgentWriteRequest; keyName: string; connectionName: string; target: string; targetLabel: string; generation: number; policyRevision: number; expiresAt: number; sessionAvailable: boolean }
export type AgentWriteDecision = { kind: 'deny' } | { kind: 'once' } | { kind: 'timed'; seconds: number } | { kind: 'session' } | { kind: 'default' };
export interface AgentPolicy { paused: boolean; ceiling: Access; defaultAccess: Access; overrides: Record<string,Access>; sensitiveTerms: string[]; write: AgentWritePolicy }
export interface PolicySnapshot { settings: AgentPolicy; revision: number; stateRevision: number }
export interface GroupSelection {
  client: string; group: string; groupRevision: number; stateRevision: number;
  action: 'deny' | 'readOnly' | 'follow' | 'copy'; targets: Record<string, string>;
}
export interface MemberChange { connection: string; before: Access; after: Access; write: AgentWritePolicy; changed: boolean }
export interface ScopePolicySnapshot { settings: AgentPolicy; parentSettings: AgentPolicy; revision: number; followsParent: boolean; parentRevision: number; parentScopeId: string }
export interface ConnectionRule { revision: number; access: Access | null }
export interface PolicyImpact { client: string; connection: string; action: string; objects: string[] }
export interface ClientInfo {
  id: string; name: string; note: string; paused: boolean; generation: number; expiresAt: number | null;
  lastUsed: number | null; lastSuccess: number | null; recentFailures: number;
  globalDefaults: number; groupDefaults: number; connectionDefaults: number;
}
export interface AgentGrant { source: 'global' | 'group' | 'connection'; ceiling: Access; configured: Access; write: AgentWritePolicy; id: string; client: string; name: string; connection: string; objects: AgentObjectGrant[]; writeGrants: AgentWriteGrant[]; byName: boolean; duckFileBound: boolean; effective: Access; restriction: string | null; revision: number; expiresAt: number | null; pageLimit: number; pageKib: number; timeoutSeconds: number }
export interface HttpStatus { external: boolean; enabled: boolean; running: boolean; port: number; endpoint: string | null; error: string | null; checked: boolean }
export interface AuditFilter { changes: boolean; search: string; client?: string; connection?: string; succeeded?: boolean; start?: number; end?: number }
export interface AgentAuditEntry {
  id: number;
  createdAt: number;
  grantId: string;
  connection: string | null;
  operation: string;
  succeeded: boolean;
  elapsedMs: number | null;
  returnedRows: number | null;
}
export type Cell = { type: 'null' } | { type: 'integer' | 'real' | 'decimal' | 'text' | 'blob'; value: string };
export interface ResultSet { columns: string[]; rows: Cell[][]; affected: number | null; truncated: boolean }
export interface TableColumn { name: string; declaredType: string; primaryKey: boolean; writable: boolean }
export interface GridAccess { fixedKey: string[]; insert: boolean; update: boolean; delete: boolean; updateFields?: string[] }
export interface TableData { columns: TableColumn[]; rows: Cell[][]; editable: boolean; readOnlyReason: string | null; hasMore: boolean; writeMode: GridWriteMode | null; supportsTimeRange: boolean; tableRevision?: string; gridAccess?: GridAccess }
export type GridRowOutcome = { status: 'applied' | 'skipped' } | { status: 'failed' | 'unknown'; message: string };
export type GridWriteMode = 'atomic' | 'perRow';
export type GridCommit = { mode: 'atomic'; applied: number } | { mode: 'perRow'; rows: GridRowOutcome[] } | { mode: 'unknown'; message: string };
export function isGridChangeError(error: unknown): error is { changeIndex: number; message: string } {
  return typeof error === 'object' && error !== null && 'changeIndex' in error && Number.isInteger(error.changeIndex)
    && 'message' in error && typeof error.message === 'string';
}
export interface FieldValue { column: number; value: Cell }
export type Change = { kind: 'insert'; values: FieldValue[] }
  | { kind: 'update'; original: Cell[]; values: FieldValue[] }
  | { kind: 'delete'; original: Cell[] };
export interface QueryOutput {
  results: ResultSet[];
  resultsTruncated: boolean;
  completedStatements: number | null;
  stoppedAtStatement: number | null;
  elapsedMs: number;
  cancelled: boolean;
  error: string | null;
  rolledBack: boolean;
  outcomeUnknown: boolean;
}
export interface HistoryEntry {
  id: number;
  target: string;
  finishedAt: number;
  status: 'completed' | 'failed' | 'cancelled' | 'unknown';
  elapsedMs: number;
  returnedRows: number;
}

type HistoryStatus = 'saved' | 'disabled' | 'failed';

interface ReadRun<T> {
  result: { Ok: T } | { Err: string };
  history: HistoryStatus;
  elapsedMs: number;
  cancelled: boolean;
}

export function createReadRequest() {
  let completeRegistration: (registered: boolean) => void = () => {};
  let finished = false;
  const registration = new Promise<boolean>((resolve) => { completeRegistration = resolve; });
  const queryId = crypto.randomUUID();
  return {
    queryId,
    registered: new Channel(() => completeRegistration(true)),
    finish() {
      finished = true;
      completeRegistration(false);
    },
    async stop() { if (await registration && !finished) await api.cancel(queryId); },
  };
}

export type ReadRequest = ReturnType<typeof createReadRequest>;

interface QueryRun {
  result: { Ok: QueryOutput } | { Err: string };
  history: HistoryStatus;
  inTransaction: boolean;
  transactionAborted: boolean;
}

type QueryProgress = { kind: 'registered' } | { kind: 'executing' }
  | { kind: 'rows'; index: number; columns: string[]; rows: Cell[][] };

export const desktop = isTauri();
export const windowsDesktop = desktop && /Windows/.test(navigator.userAgent);
export const api = {
  startupStatus: () => invoke<StartupStatus>('startup_status'),
  setStartup: (enabled: boolean) => invoke<StartupStatus>('set_startup', { enabled }),
  preferences: () => invoke<{ preferences: Preferences; revision: number }>('load_preferences'),
  savePreferences: (preferences: Preferences, revision: number) => invoke<number>('save_preferences', { preferences, revision }),
  adapters: () => invoke<Adapter[]>('list_adapters'),
  importCustomUri: (uri: string, fileDriver: FileDriver | null = null) => invoke<
    | { kind: 'network'; target: NetworkTarget; password: string | null }
    | { kind: 'search'; target: SearchTarget; apiKey: string | null }
    | { kind: 'redis'; target: RedisTarget; password: string | null }
    | { kind: 'file'; driver: FileDriver; path: string }
  >('import_custom_uri', { uri, fileDriver }),
  importNetworkUri: (uri: string, driver: Driver | null) => invoke<{ target: NetworkTarget; password: string | null }>('import_network_uri', { uri, driver }),
  importSearchUri: (uri: string, engine: SearchEngine) => invoke<{ target: SearchTarget; apiKey: string | null }>('import_search_uri', { uri, engine }),
  list: () => invoke<Profile[]>('list_profiles'),
  reconnect: (id: string, revision: string) => invoke<void>('reconnect_profile', { id, revision }),
  exportProfile: (id: string) => invoke<boolean>('export_profile', { id }),
  test: (input: ProfileInput) => invoke<void>('test_profile', { input }),
  createDuckdbFile: () => invoke<string | null>('create_duckdb_file'),
  createSampleFile: () => invoke<string | null>('create_sample_file'),
  openSqlFile: () => invoke<{name:string; text:string} | null>('open_sql_file'),
  saveSqlFile: (text:string, name?:string) => invoke<string | null>('save_sql_file', { text, name: name ?? null }),
  save: (save: ProfileSave, input: ProfileInput) => invoke<Profile>('save_profile', { save, input }),
  testNetwork: (id: string | null, input: NetworkInput) => invoke<void>('test_network_profile', { id, input }),
  saveNetwork: (save: ProfileSave, input: NetworkInput) => invoke<Profile>('save_network_profile', { save, input }),
  testSearch: (id: string | null, input: SearchInput) => invoke<void>('test_search_profile', { id, input }),
  saveSearch: (save: ProfileSave, input: SearchInput) => invoke<Profile>('save_search_profile', { save, input }),
  searchIndexes: (id: string, revision: string, offset: number) => invoke<SearchPage<SearchIndex>>('search_indexes', { id, revision, offset }),
  searchFields: (id: string, revision: string, index: string) => invoke<ObjectColumn[]>('search_fields', { id, revision, index }),
  searchDocuments: (id: string, revision: string, index: string, offset: number, { queryId, registered }: ReadRequest) =>
    invoke<ReadRun<SearchPage<string>>>('search_documents', { id, revision, index, offset, queryId, registered }),
  searchDocument: (id: string, revision: string, index: string, documentId: string, { queryId, registered }: ReadRequest) => invoke<ReadRun<string>>('search_document', { id, revision, index, documentId, queryId, registered }),
  searchRecords: (id: string, revision: string, index: string, query: SearchQuery, { queryId, registered }: ReadRequest) => invoke<ReadRun<SearchHits>>('search_records', { id, revision, index, query, queryId, registered }),
  refreshJobLogs: (id: string, revision: string, jobId: string, { queryId, registered }: ReadRequest) =>
    invoke<SearchHits | null>('refresh_job_logs', { id, revision, jobId, queryId, registered }),
  searchWrite: (id: string, revision: string, index: string, change: SearchWrite, collectionRevision?: string) => invoke<SearchWriteOutcome>('search_write', { id, revision, index, change, collectionRevision }),
  searchTask: (id: string, revision: string, index: string, uid: string) => invoke<SearchTask>('search_task', { id, revision, index, uid }),
  testRedis: (id: string | null, input: RedisInput) => invoke<void>('test_redis_profile', { id, input }),
  saveRedis: (save: ProfileSave, input: RedisInput) => invoke<Profile>('save_redis_profile', { save, input }),
  redisKeys: (id: string, revision: string, cursor: string, pattern: RedisBytes | null, recordHistory: boolean, { queryId, registered }: ReadRequest) =>
    invoke<ReadRun<RedisKeyPage>>('redis_keys', { id, revision, pattern, options: { cursor, recordHistory }, queryId, registered }),
  redisRead: (id: string, revision: string, key: RedisBytes, cursor: string, recordHistory: boolean, { queryId, registered }: ReadRequest) =>
    invoke<ReadRun<RedisValue>>('redis_read', { id, revision, key, options: { cursor, recordHistory }, queryId, registered }),
  prepareRedisDelete: (id: string, revision: string, key: RedisBytes, keyType?: string, original?: RedisBytes) => invoke<RedisDeletePreview>('prepare_redis_delete', { id, revision, key, keyType, original }),
  cancelRedisDelete: (token: string) => invoke<void>('cancel_redis_delete', { token }),
  redisWrite: (id: string, revision: string, change: RedisChange) => invoke<RedisWriteOutcome>('redis_write', { id, revision, change }),
  remove: (id: string) => invoke<void>('delete_profile', { id }),
  duplicate: (id: string) => invoke<Profile>('duplicate_profile', { id }),
  objects: (id: string, revision: string) => invoke<[SchemaObject[], string]>('list_objects', { id, revision }),
  schemas: (id: string, revision: string) => invoke<string[]>('list_schemas', { id, revision }),
  schemaObjects: (id: string, revision: string, schema: string | null) => invoke<SchemaObject[]>('list_schema_objects', { id, revision, schema }),
  indexes: (id: string, revision: string, { schema, name }: SchemaObject) => invoke<ObjectIndex[]>('list_object_indexes', { id, revision, schema, name }),
  sqlCatalog: (id: string, revision: string, schema: string | null) => invoke<SqlCatalog>('sql_catalog', { id, revision, schema }),
  describeSql: (id: string, revision: string, { schema, name }: SchemaObject) => invoke<ObjectColumn[]>('describe_sql_object', { id, revision, schema, name }),
  describe: (id: string, { schema, name }: SchemaObject, pairingRevision: string) => invoke<ObjectColumn[]>('describe_object', { id, schema, name, pairingRevision }),
  describeSqliteTables: (id: string, tables: string[], pairingRevision: string, scanId?: string) =>
    invoke<ObjectColumn[][]>('describe_sqlite_tables', { id, tables, pairingRevision, scanId }),
  closeSqliteScan: (scanId: string) => invoke<void>('close_sqlite_scan', { scanId }),
  describePostgresTables: (id: string, tables: [string, string][], pairingRevision: string) =>
    invoke<ObjectColumn[][]>('describe_postgres_tables', { id, tables, pairingRevision }),
  agentProfiles: () => invoke<AgentProfile[]>('list_agent_profiles'),
  agentGrants: () => invoke<AgentGrant[]>('list_agent_grants'),
  agentGroups: () => invoke<AgentGroup[]>('list_agent_groups'),
  createAgentGroup: (name: string) => invoke<AgentGroup>('create_agent_group', { name }),
  renameAgentGroup: (id: string, name: string, revision: number) => invoke<void>('rename_agent_group', { id, name, revision }),
  deleteAgentGroup: (id: string, revision: number) => invoke<void>('delete_agent_group', { id, revision }),
  agentClients: () => invoke<ClientInfo[]>('list_agent_clients'),
  agentPolicy: () => invoke<PolicySnapshot>('agent_policy'),
  agentRules: () => invoke<AgentRules>('agent_rules'),
  changeAgentRule: (rule: AgentRule, revision: number, apply: boolean) => invoke<AgentRules>('change_agent_rule', {rule, revision, apply}),
  changePolicy: (settings: AgentPolicy, revision: number, apply: boolean) => invoke<PolicyImpact[]>('change_agent_policy', { settings, revision, apply }),
  changeRule: (connection: string, target: string, rule: ConnectionRule, apply: boolean) => invoke<PolicyImpact[]>('change_connection_rule', { connection, target, rule, apply }),
  scopePolicy: (client: string, scopeType: 'group' | 'connection', scopeId: string) => invoke<ScopePolicySnapshot>('agent_scope_policy', { client, scopeType, scopeId }),
  changeGroupMembers: (selection: GroupSelection, apply: boolean) => invoke<MemberChange[]>('change_group_members', { selection, apply }),
  changeScopePolicy: (client: string, scopeType: 'group' | 'connection', scopeId: string, update: { settings: AgentPolicy; revision: number; followsParent: boolean; parentRevision: number; parentScopeId: string; targetRevision?: string }) => invoke<number>('change_agent_scope_policy', { client, scopeType, scopeId, update }),
  manageClient: ({id,generation}: ClientInfo, action: 'pause' | 'resume' | 'rotate' | 'revoke', expiresAt?: number) => invoke<void>('manage_agent_client', { id, generation, action, expiresAt }),
  issueAgentKey: (name: string, intent: string, expiresAt?: number, note?: string) => invoke<{id:string}>('issue_agent_key', {name, intent, expiresAt, note}),
  updateAgentKey: ({id,generation}: ClientInfo, name: string, note: string, expiresAt?: number) => invoke<void>('update_agent_key', {id,generation,name,note,expiresAt}),
  revealAgentKey: ({id,generation}: ClientInfo) => invoke<string>('reveal_agent_key', {id,generation}),
  checkAgentKey: ({id,generation}: ClientInfo) => invoke<void>('check_agent_key', {id,generation}),
  pairAgent: (name: string, connection: string, objects: AgentObjectGrant[], byName: boolean, revision: string, options: {client: string; replace?: string; generation: number; intent: string; scopePolicy: {settings: AgentPolicy; revision: number; followsParent: boolean; parentRevision: number; parentScopeId: string; targetRevision?: string}; grantExpiresAt?:number; pageLimit:number; pageKib:number; timeoutSeconds:number; writeGrants?: AgentWriteGrant[]}) => invoke<void>('pair_agent', { name, connection, objects, byName, revision, options }),
  pendingAgentWrites: () => invoke<PendingAgentWrite[]>('pending_agent_writes'),
  sqliteAgentWriteColumns: (id: string, revision: string, table: string) => invoke<AgentWriteColumn[]>('sqlite_agent_write_columns', { id, revision, table }),
  decideAgentWrite: (requestId: string, target: string, generation: number, policyRevision: number, decision: AgentWriteDecision) => invoke<void>('decide_agent_write', { requestId, target, generation, policyRevision, decision }),
  revokeAgent: (id: string, revision: number) => invoke<void>('revoke_agent', { id, revision }),
  agentAudit: (before?: number, filter?: AuditFilter) => invoke<HistoryPage<AgentAuditEntry>>('list_agent_audit', { before, filter }),
  httpStatus: (check=false) => invoke<HttpStatus>('agent_http_status', {check}),
  configureHttp: (enabled:boolean,port:number) => invoke<HttpStatus>('configure_agent_http',{enabled,port}),
  clearAgentAudit: () => invoke<void>('clear_agent_audit'),
  agentEndpoint: () => invoke<string>('agent_endpoint'),
  exportAgentSkill: () => invoke<boolean>('export_agent_skill'),
  run: (id: string, tabId: string, queryId: string, text: { sql: string; revision: string; cursor?: number }, schema: string | null, onProgress: (event: QueryProgress) => void) =>
    invoke<QueryRun>('run_query', { id, tabId, queryId, text, schema, progress: new Channel(onProgress) }),
  closeQueryTab: (tabId: string) => invoke<void>('close_query_tab', { tabId }),
  cancel: (queryId: string) => invoke<void>('cancel_query', { queryId }),
  queryHistory: (search: string, before?: number) => invoke<HistoryPage<HistoryEntry>>('list_query_history', { search, before }),
  clearQueryHistory: () => invoke<void>('clear_query_history'),
  queryHistoryEnabled: () => invoke<boolean>('query_history_enabled'),
  setQueryHistoryEnabled: (enabled: boolean) => invoke<void>('set_query_history_enabled', { enabled }),
  // CSV 只用原值文本。保留精度及二进制编码，避免每格重复传输类型标签。
  exportCsv: ({ columns, rows }: Pick<ResultSet, 'columns' | 'rows'>) => invoke<boolean>('export_csv', {
    columns, rows: rows.map(row => row.map(cell => cell.type === 'null' ? '' : cell.value)),
  }),
  browse: (profile: Profile, schema: string | null, table: string, offset: number, timeRange: { start: string; stop: string } | null) =>
    invoke<TableData>('browse_table', { id: profile.id, revision: profile.sqlRevision, schema, table, offset, timeRange }),
  apply: (profile: Profile, schema: string | null, table: string, columns: string[], changes: Change[], mode: GridWriteMode, tableRevision?: string) => invoke<GridCommit>('apply_changes', {
    input: { id: profile.id, revision: profile.sqlRevision, schema, table, columns, changes, mode, tableRevision },
  }),
};
