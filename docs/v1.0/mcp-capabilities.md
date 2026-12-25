# MCP 权限矩阵

[接入与授权](../mcp.md) · [数据源兼容性](data-sources.md#兼容性清单) · [Agent 写入](#agent-写入) · [SQLite 逐动作核对](#sqlite-逐动作核对)

## 动态范围（MCP-03、07、08、10）

本地连接发现不等于驱动实测。命名空间仅随授权结构发现；动态读取只对已实现安全绑定的路径开放。其他路径须精确授权，包括精确键、路径和索引。格式 3 以全局、侧栏分组和连接的共享规则判定。在线证明只服务于连接发现，断开不改变授权。下表历史证据不代表新范围或租约已通过。

Windows 核心夹具已覆盖 SQLite、DuckDB 绑定文件的动态普通表读取、字段基线和敏感字段排除；DuckDB 另验同名跨 Schema 隔离及整库替换。视图不参与动态展开。写入仍只允许已精确授权的 SQLite 单行结构化操作。

以下 Windows 桌面证明记录属于格式 2 的历史证据，仅用于核对驱动差异。SQLite 已验核心与双传输，另在隔离调试版及[实装预演](verification.md#windows-工作树预演包实装)由桌面点击连接和断开，核对 HTTP 的 `saved`、`connected` 视图与记录读取。MySQL 8.4.11 实例验证：连接未配置默认库时，普通重连成功但没有在线证明；固定库主动连接、断开和重连时核对桌面状态与租约。[Windows 实装预演](verification.md#网络库受限角色与复合主键)另用 Rust 桌面会话和安装目录 stdio 核对 PostgreSQL 17.11、MySQL 8.4.11、MariaDB 11.4.9：仅已连接规则下握手未激活时不可见且不可读，激活并续期后可见可读，断开后同一客户端再次不可见且不可读。这三项不是 HTTP 或逐库桌面点击验证。其余明确库名的 PostgreSQL/MySQL 协议路径（不含 QuestDB、Sphinx）及 Redis 的在线证明仍待逐实例验证。DuckDB 等未提供可靠证明的来源返回未知；可见候选无法核实时 `complete=false`，隐藏项不计入。

## 结构与查询

索引覆盖 57 个具名来源和 Custom/DSN。开关列来自 [Rust 注册表](../../crates/core/src/adapters.rs)。“名称”表示该动作需要按名称授权。InfluxDB 由连接版本决定查询能力，OceanBase 的开关列为 MySQL 租户，Oracle 租户单独关闭。连接上的实际权限还取决于 Key、范围、目标和运行时校验。

结构和查询分别验证。拒绝测试仅证明限制生效。表中列出实测环境示例，各版本、平台与动作的组合以[能力记录](data-sources.md#当前能力状态)为准。正式版按同一安装包复验拟声明的能力。

| 来源 ID | 结构开关 | 查询开关 | 结构范围与缺口 | 查询范围与缺口 | 实测环境与复验步骤 |
| --- | --- | --- | --- | --- | --- |
| diros | 开（名称） | 开（名称） | 按名授权 | 字段筛选、分页、重建与撤销 | Windows 3.0.8，SQLx 0.9.1 · [复验](verification.md#分析与时序) |
| starrocks | 开（名称） | 开（名称） | 按名授权 | 字段筛选、分页、重建与撤销 | Windows 3.5.21，SQLx 0.9.1 · [复验](verification.md#分析与时序) |
| trino | 开 | 关 | 核心字段与撤销 | 关闭，已验拒绝 | Windows 477，reqwest 0.13.5 · [复验](verification.md#分析与时序) |
| presto | 开 | 关 | 核心字段与撤销 | 关闭，已验拒绝 | Windows 0.295，reqwest 0.13.5 · [复验](verification.md#分析与时序) |
| clickhouse | 开 | 关 | 核心字段与撤销 | 关闭，已验拒绝 | Windows 25.8.33.6，reqwest 0.13.5 · [复验](verification.md#分析与时序) |
| typesense | 开（名称） | 关 | stdio 字段授权 | 关闭 | Windows 29.0，历史授权驱动版本待核 · [复验](verification.md#搜索与向量) |
| chroma | 开 | 开 | stdio 字段授权 | 字符串 ID 筛选、续页，核心验证同名重建失效 | Windows 1.1.1，历史授权驱动版本待核 · [复验](verification.md#搜索与向量) |
| qdrant | 开（名称） | 关 | stdio 字段授权 | 关闭 | Windows 1.15.4，历史授权驱动版本待核 · [复验](verification.md#搜索与向量) |
| milvus | 开 | 关 | stdio 字段授权、核心同名重建失效 | 关闭 | Windows 2.6.5，历史授权驱动版本待核 · [复验](verification.md#搜索与向量) |
| weaviate | 开（名称） | 关 | stdio 字段授权 | 关闭 | Windows 1.32.5，历史授权驱动版本待核 · [复验](verification.md#搜索与向量) |
| etcd | 开 | 开 | 键与字段隔离 | 二进制读取与重建失效 | Windows 3.6.8，reqwest 0.13.5 · [复验](verification.md#文档与键值) |
| zookeeper | 开 | 开 | 节点与字段隔离 | 二进制读取与重建失效，高负载超时待验 | Windows 3.9.4，zookeeper-client 0.11.3 · [复验](verification.md#文档与键值) |
| mongodb | 开 | 开 | 集合与字段隔离 | 筛选、排序、分页与集合替换失效 | Windows 8.0.12，Rust 驱动 3.10.2 · [复验](verification.md#文档与键值) |
| nacos | 开（名称） | 关 | 命名空间、字段与撤销。Debian WSL2 的 1.4.7/2.5.1/3.3.1 受限账号各有核心和包内 MCP 证据，1.4.7 与 3.3.1 的安装版自动化通过各自记录的流程 | 关闭 | Windows 与 Debian WSL2，1.4.7、2.5.1、3.3.1 分别验证，reqwest 0.13.5，早期授权驱动版本待核 · [复验](verification.md#配置与调度) |
| xxljob | 开（名称） | 关 | 核心任务字段与撤销 | 关闭，已验配对拒绝 | Windows 2.4.2，reqwest 0.13.5 · [复验](verification.md#配置与调度) |
| tdengine | 开（名称） | 关 | 核心结构授权 | 关闭 | Windows 3.3.6.13，reqwest 0.13.5 · [复验](verification.md#分析与时序) |
| iotdb | 开（名称） | 关 | 核心结构授权 | 关闭 | Windows 1.3.4，reqwest 0.13.5 · [复验](verification.md#分析与时序) |
| greptimedb | 开（名称） | 关 | 核心结构授权 | 关闭 | Windows 1.3.2，SQLx 0.9.1 · [复验](verification.md#分析与时序) |
| influxdb | 开（名称） | 仅 3 Core（名称） | 1、2、3 核心结构授权 | 仅 3 Core 按名称，字段隔离与同名重建 | Windows 1.12.3、2.7.12、3.12.3，reqwest 0.13.5 · [复验](verification.md#分析与时序) |
| yashandb | 开（名称） | 关 | stdio 结构授权 | 关闭 | Windows 23.4.7.100，SQLx 0.9.1 · [复验](verification.md#关系库) |
| oceanbase | 开 | 关 | MySQL 租户字段隔离与撤销，Oracle 租户关闭并暂缓 | 关闭，MySQL 租户已验配对拒绝 | Windows CE-4.3.5.6，SQLx 0.9.1 · [复验](verification.md#关系库) |
| kingbase | 开 | 关 | 暂缓，缺实测 | 关闭 | 暂缓，无实测 · [复验](verification.md#待接入数据源) |
| highgo | 开 | 关 | SM3 账号字段裁剪与撤销 | 关闭，已验拒绝 | Windows 6.0.1，SQLx 0.9.1 · [复验](verification.md#关系库) |
| vastbase | 开 | 关 | stdio 字段隔离与撤销 | 关闭，已验拒绝 | Windows G100-V3.0-Build9，gaussdb-go 1.0.0-rc1 · [复验](verification.md#关系库) |
| opengauss | 开 | 关 | 核心与 stdio 字段隔离及撤销 | 关闭，已验拒绝 | Windows 5.0.0，gaussdb-go 1.0.0-rc1 · [复验](verification.md#关系库) |
| gaussdb | 关 | 关 | 关闭，暂缓 | 关闭 | 暂缓，无实测 · [复验](verification.md#待接入数据源) |
| gbase8c | 关 | 关 | 关闭 | 关闭 | Windows V5-S5.0.0B28，gaussdb-go 1.0.0-rc1 · [复验](verification.md#关系库) |
| cache | 关 | 关 | 关闭，暂缓 | 关闭 | 暂缓，无实测 · [复验](verification.md#待接入数据源) |
| sphinx | 开（名称） | 关 | 普通与实时索引隔离 | 关闭，已验配对和调用拒绝 | Windows 2.2.11，SQLx 0.9.1 · [复验](verification.md#搜索与向量) |
| goldendb | 开 | 关 | 暂缓，缺实测 | 关闭 | 暂缓，无实测 · [复验](verification.md#待接入数据源) |
| gbase8a | 开 | 关 | 暂缓，缺实测 | 关闭 | 暂缓，8.6.2.43-R7-free 仅启动容器 · [复验](verification.md#待接入数据源) |
| sqlite | 开 | 开（名称） | 表和字段授权 | HTTP 与 stdio 读取，暂停后拒绝旧请求。Windows 调试版使用两把密钥逐一核对 110 个库的读取范围 | Windows 3.54.1，rusqlite 0.43.0，暂停用例的 Node 夹具为 3.53.4 · [复验](verification.md#本地文件) |
| postgres | 开 | 开 | 两平台 stdio 对象与字段授权 | 四版受限角色、行级策略、分页与替换拒绝 | Windows 9.6.24、10.23、11.22、17.11，SQLx 0.9.1，早期 stdio 另验 17.9 · [复验](verification.md#关系库) |
| mysql | 开 | 开 | stdio 对象与字段授权 | InnoDB 受限角色 | Windows 8.4.11，SQLx 0.9.1 · [复验](verification.md#关系库) |
| mariadb | 开 | 开 | stdio 对象与字段授权 | InnoDB 受限角色 | Windows 11.4.9、11.4.10、11.4.14，SQLx 0.9.1 · [复验](verification.md#关系库) |
| duckdb | 开 | 开（名称） | 窗口与 stdio 字段隔离 | 文件绑定，按名称查询 | Windows 2.0.1，duckdb-rs 1.20001.0 · [复验](verification.md#本地文件) |
| meilisearch | 开（名称） | 开（名称） | 索引名须显式确认 | 顶层对象、数组与字段限制 | Windows 1.59.0，reqwest 0.13.5 · [复验](verification.md#搜索与向量) |
| oracle | 开 | 开 | 对象和字段授权 | 核心投影、筛选和排序越权拒绝 | Windows 23.26.4.0.0，python-oracledb 26.2.0 Thin（历史环境，调试进程构建待核） · [复验](verification.md#关系库) |
| redis | 开（名称） | 开（名称） | 按键名授权 | 六种类型读取 | Windows 7.4.11，redis-rs 1.2.2 · [复验](verification.md#文档与键值) |
| timescaledb | 开 | 开 | 普通表与超表 | 按已验版本区分表类型 | Windows 2.23.1，PostgreSQL 17.6，SQLx 0.9.1 · [复验](verification.md#分析与时序) |
| cockroachdb | 开 | 开 | 按连接授权、字段裁剪与撤销 | 受限角色、RLS、私有 CA 与核心及包内并发通过，Windows 经 WSL 转发曾连接失败，写入关闭 | Windows 与 Debian WSL2 25.4.0，SQLx 0.9.1，其他部署组合待验 · [复验](verification.md#关系库) |
| kwdb | 开（名称） | 开 | 按名称、对象和字段隔离 | 仅关系表和单表 SELECT 账号，时序表拒绝查询 | Windows 3.1.0，SQLx 0.9.1 · [复验](verification.md#分析与时序) |
| questdb | 开（名称） | 关 | 按名称、对象和字段隔离 | 关闭，缺稳定排序与身份绑定 | Windows 10.2.0，SQLx 0.9.1 · [复验](verification.md#分析与时序) |
| tidb | 开（名称） | 开（名称） | 名称确认与撤销 | SELECT 专用账号和同名替换 | Windows 8.5.8，SQLx 0.9.1 · [复验](verification.md#关系库) |
| gbase8s | 开（名称） | 开（名称） | 对象、字段与撤销 | 9.56.FC4G1 核心排序与筛选 | Windows 9.56.FC4G1，仓库 SQLI，构建待核 · [复验](verification.md#关系库) |
| sqlserver | 开（名称） | 开（名称） | 按名称、对象和字段授权 | 绑定筛选和主键排序 | Windows 2022-CU27，Tiberius 0.13.0 · [复验](verification.md#关系库) |
| firebird | 开（名称） | 开（名称） | 按名称、对象及字段授权，服务端与 Key 撤权通过 | 网格动作与列权限、仅删除及并发回滚、包内读取和安装页面通过，Agent 写入关闭 | Firebird 5.0.3.1683，rsfbclient 0.30.0，Debian WSL2，其他组合待验 · [复验](verification.md#关系库) |
| dameng | 开（名称） | 开（名称） | 按名称、对象和字段授权 | 核心验证无主键拒绝，stdio 验证主键排序与筛选 | Windows DM8-270902，tin-sqlx-dameng 0.1.1 补丁版 · [复验](verification.md#关系库) |
| iris | 开（名称） | 开（名称） | SSH 核心对象和字段授权 | 核心绑定筛选与分页 | Windows 2026.1.0.234.1com，仓库 go-irisnative，构建待核 · [复验](verification.md#关系库) |
| hive | 开（名称） | 关 | 按名称确认与撤销 | 关闭，已验拒绝 | Windows 4.0.1，gohive 1.8.1（Debian），历史 Windows 版本待核 · [复验](verification.md#分析与时序) |
| kafka | 开（名称） | 关 | stdio 主题和字段隔离 | 关闭 | Windows 4.1.1，rdkafka 0.39.0 · [复验](verification.md#消息传输) |
| mqtt | 开 | 关 | stdio 固定字段与撤销 | 关闭 | Windows Mosquitto-2.0.22，rumqttc 0.25.1 · [复验](verification.md#消息传输) |
| rabbitmq | 开 | 关 | stdio 队列与交换机隔离 | 关闭 | Windows 4.2.5，reqwest 0.13.5 · [复验](verification.md#消息传输) |
| pulsar | 开（名称） | 关 | 须配置管理地址，stdio 管理目录主题与字段 | 关闭 | Windows 4.0.6，pulsar-client-go 0.21.0 · [复验](verification.md#消息传输) |
| rocketmq | 开（名称） | 关 | stdio 主题和字段隔离，按版本区分 | 关闭 | Windows 4.9.7、5.3.4，5.3.4 直连使用 rocketmq-client-go/v2 2.1.2 · [复验](verification.md#消息传输) |
| elasticsearch | 开 | 关 | 受限索引、别名拒绝与同名重建失效 | 关闭 | Windows 8.19.0，历史授权驱动版本待核 · [复验](verification.md#搜索与向量) |
| opensearch | 开 | 关 | 索引与字段隔离、别名拒绝 | 关闭 | Windows 与 Debian WSL2，2.19.4，reqwest 0.13.5，目录依赖服务端过滤配置，早期授权驱动版本待核 · [复验](verification.md#搜索与向量) |
| custom | 随目标 | 随目标 | Vastbase 键值 DSN 有 stdio 证据，剩余格式暂缓 | 随解析后的适配器逐格式验收 | 按格式，Windows SQLite 3.54.1 与 DuckDB 2.0.1 等，驱动随目标 · [复验](verification.md#自定义连接) |

## Agent 写入

SQLite 普通关系表是当前唯一有独立 Agent 行级结构化写入实现的来源。只允许单行新增、更新和删除。禁止 DDL、多行写入和自由 SQL。写入默认关闭，启用后默认为逐次确认，服务端校验目标身份、策略版本和确认票据。 桌面写入与 Agent 写入分别验收，未逐动作验证的权限保持关闭。

| 数据源 ID | Agent 写入动作 | 实现状态 | 验证状态 |
| --- | --- | --- | --- |
| mysql | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| mariadb | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| diros | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| starrocks | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| sphinx | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| clickhouse | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| trino | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| postgres | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| sqlserver | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| iris | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| cache | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| sqlite | 普通表单行新增、更新、删除。更新须至少授权一个非主键可写字段，所有动作须可读取完整主键 | 默认关闭，启用后逐次确认 | 核心测试及 Windows 调试版 HTTP 三项通过，[安装包复验](verification.md#外部客户端复现)待完成 |
| duckdb | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| oracle | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| oceanbase | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| dameng | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| kingbase | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| highgo | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| vastbase | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| opengauss | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| gaussdb | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| goldendb | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| mongodb | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| redis | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| chroma | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| qdrant | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| milvus | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| tdengine | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| iotdb | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| rocketmq | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| mqtt | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| kafka | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| rabbitmq | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| pulsar | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| nacos | 全部 Agent 写入动作 | 关闭 | 仅验证结构权限，未逐动作验证写入 |
| cockroachdb | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| etcd | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| firebird | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| gbase8a | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| gbase8c | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| gbase8s | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| greptimedb | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| hive | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| influxdb | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| kwdb | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| meilisearch | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| opensearch | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| presto | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| questdb | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| tidb | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| timescaledb | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| typesense | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| weaviate | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| xxljob | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| yashandb | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| zookeeper | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| elasticsearch | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |
| custom | 全部 Agent 写入动作 | 关闭 | 未逐动作验证 |

## 后台状态（MCP-04、MCP-09、UI-05）

Windows 托盘仅显示 HTTP 状态和有效待审批数量，不提供审批动作，不改变本表能力。切回主窗口后按原工作台复核范围和有效期；隐藏、唤醒、再次登录均不是批准。使用 [后台验收入口](verification.md#启动与后台运行实测记录) 核对。

## SQLite 逐动作核对

MCP-08、MCP-09 对应 [Rust 写入实现与专项测试](../../crates/core/src/agent/write.rs)。全局禁写后恢复逐次确认时，须重新授予写入权限。

| 动作 | 已有核对入口 | 安装候选需逐项复验 |
| --- | --- | --- |
| 新增一行 | insert_update_and_delete_each_obey_their_grant_and_original_values 的新增分支 | 仅授予新增动作和明确可写字段，核对值类型、缺失必填字段、唯一键冲突。拒绝或取消后行数不变，同一请求重复送达只产生一行。 |
| 修改一行 | 同一用例的修改分支及 update_grants_require_explicit_writable_fields | 核对原始行标识、变更前的值和可写列。并发修改后旧请求应失败。授权其他动作、越界字段或拒绝确认时原值不变。 |
| 删除一行 | 同一用例的删除分支 | 核对目标行、原始值、删除动作及相邻行。目标已变更、已删除、无授权或取消时不删除其他行。 |

每个动作在独立数据库副本上分别记录平台、SQLite 运行库与驱动版本、桌面和客户端版本。核对文件身份、表与连接版本、Key、动作及策略版本。用只读文件和可写文件分别复核系统访问权限。每次确认、限时、会话及免确认分别验证，拒绝、过期、撤权和更换目标后检查原文件与新文件。核对事务结果和受影响行数，回执丢失时先查原请求及实际行，结果未知时禁止自动重试。

## 验收要求

每个拟开放动作都需要单独记录服务端和驱动版本、平台、目标稳定标识、字段和值类型、授权范围、底层账号要求、并发冲突、事务或逐项回执、取消、未知终态、拒绝无副作用、结果复查和客户端版本。
