# 数据源兼容性

[当前能力状态](#当前能力状态) · [MCP 权限矩阵](mcp-capabilities.md) · [待接入清单](pending-data-sources.md) · [复验步骤](verification.md#数据源验证)

## 兼容性清单

连接目录以 GoNavi v1.2.5 为基准，共 57 个具名来源和一个 Custom/DSN 入口。其中 52 个来源有部分真实实例记录。其余 5 个来源、OceanBase Oracle 租户和部分 DSN 格式暂缓接入。选择器中的条目仅代表连接入口。

| 类型 ID | 数据源或系统 | 类别 | 连接方式与限制 |
| --- | --- | --- | --- |
| mysql | MySQL | SQL | SQLx 0.9.1。桌面可省略默认库，按账号可见范围选库。省略默认库时不提供在线证明，不影响独立的 MCP 授权判断。MySQL 8.4.13 连接与网格复验通过。另在 Windows x64 用 [8.4.11 独立实例](verification.md#mysql-默认数据库)完成调试版与实装预演，复验两条连接路径、查询、网格更新、CSV 和重开。 |
| mariadb | MariaDB | SQL | SQLx MySQL 0.9.1，使用独立 MariaDB 实例验证 |
| diros | Apache Doris | SQL | MySQL 协议与原生表模型。3.0.8 Windows 核心、窗口唯一键网格和独立 stdio 已通过。TLS、取消、事务、多节点并发和安装包继续验收。 |
| starrocks | StarRocks | SQL | MySQL 协议与原生表模型。3.5.21 Windows 核心、窗口主键和唯一键网格、独立 stdio 已通过。TLS、取消、事务、多节点并发和安装包继续验收。 |
| sphinx | Sphinx | 搜索 | SQLx MySQL 0.9.1 连接 SphinxQL。2.2.11 实时索引已通过 Windows 核心和桌面操作，普通索引已验证属性读写和服务端拒绝增删。 |
| clickhouse | ClickHouse | SQL | Rust HTTP 客户端，25.8.33.6 已通过 Windows 核心与原生窗口的 MergeTree 索引和 EmbeddedRocksDB 网格，Debian 安装版通过双窗口冲突复验。 |
| trino | Trino | SQL | HTTP Statement API |
| postgres | PostgreSQL | SQL | SQLx PostgreSQL 0.9.1。Windows 17.11 另验跨 Schema 列权限与受限角色查询。 |
| sqlserver | SQL Server | SQL | Tiberius 0.13.0，SQL Server 2022 CU27 通过 Windows 核心工作流，私有 CA 与其他认证待验证。 |
| iris | InterSystems IRIS | SQL | 共用 Go 进程与 MIT go-irisnative。Community 2026.1 已通过 Windows 核心的 SSH 重连、目录、主键分页与原子网格写入。 |
| cache | InterSystems Caché | SQL | 共用 Go 进程，独立验收旧版登录和 SQL |
| sqlite | SQLite | SQL | rusqlite 0.43.0。Windows 合成库已验动态普通表字段基线、敏感字段排除、格式 3 下断开不撤销授权。旧版的仅在线可读和断开回滚仅作历史记录。两把测试密钥各实读 110 个独立 SQLite 库，撤权 7 个后另一把仍可读 110 个。 |
| duckdb | DuckDB | SQL | duckdb-rs 1.20001.0 bundled。Windows 核心已验动态普通表、跨 Schema 同名字段隔离与文件替换拒绝；不签发桌面在线证明。 |
| oracle | Oracle Database | SQL | python-oracledb 26.2.0 Thin 驱动进程，Rust 管理连接、目录、事务及本机 MCP 权限 |
| oceanbase | OceanBase | SQL | CE 4.3.5.6 MySQL 租户已通过 SQLx 的 Windows 核心流程。Oracle 租户 TNS 复用 Oracle Thin，真实租户和专用 MySQL 握手待补。 |
| dameng | 达梦 DM8 | SQL | MIT tin-sqlx-dameng 0.1.1，DM8 构建 270902 已通过 Windows 核心联调和按名称确认的 MCP 结构化查询测试。 |
| kingbase | 人大金仓 | SQL | PostgreSQL 兼容协议与认证验证。Agent 结构化查询默认关闭，待真实实例验证只读、普通表身份和主键分页。 |
| highgo | 瀚高 | SQL | SQLx PostgreSQL 0.9.1 源码补丁加入 HighGo SM3 方法 13，默认 PostgreSQL 连接保持关闭。6.0.1 的 MD5 与 SM3 已过 Windows 核心实测，Windows 原生窗口通过 SM3 与 TLS 1.2。 [补丁说明](../../vendor/README.md) |
| vastbase | 海量 Vastbase | SQL | Gauss 启动协议，复用 gaussdb-go，独立验证认证与强制 TLS |
| opengauss | openGauss | SQL | 共用 Go 进程与 gaussdb-go 1.0.0-rc1，5.0.0 的 SHA-256 登录、网格、事务和取消通过 Windows 验证。 |
| gaussdb | GaussDB | SQL | 共用 Go 进程，gaussdb-go 1.0.0-rc1，待验证认证变体 |
| goldendb | GoldenDB | SQL | MySQL 系协议，验证认证及分布式部署 |
| mongodb | MongoDB | 文档 | 已接入官方 Rust 驱动 |
| redis | Redis | 键值 | 已接入 redis-rs 1.2.2，Redis 7.4.11 有 Windows 实测。 |
| chroma | Chroma | 向量 | 版本化 HTTP API |
| qdrant | Qdrant | 向量 | Rust 客户端或 HTTP API |
| milvus | Milvus | 向量 | 开源 Rust SDK 或受支持的 API，复核 crate 归档许可 |
| tdengine | TDengine | 时序 | taosAdapter REST 3.3.6.13 已通过 Windows 毫秒精度范围预览、复合键覆盖写入、范围删除和结构授权核心验证。 |
| iotdb | Apache IoTDB | 时序 | 1.3.4 REST v2 树模型已通过 Windows 空目录、毫秒精度范围预览、测点覆盖写入、范围删除和设备结构授权核心验证。原生 Thrift 继续追踪。 |
| rocketmq | RocketMQ | 消息 | Apache Go SDK 2.1.2 的 NameServer 直连路线，另支持 5.3.4 集群 Remoting Proxy |
| mqtt | MQTT | 消息 | rumqttc，按明确主题订阅 |
| kafka | Kafka | 消息 | rdkafka，验证 librdkafka 构建与鉴权 |
| rabbitmq | RabbitMQ | 消息 | Management API 与 AMQP 客户端 |
| pulsar | Apache Pulsar | 消息 | Apache Go SDK 0.21.0 与管理 REST |
| nacos | Nacos | 配置 | 版本化 OpenAPI。1.4.7 兼容成功封装和空类型。2.5.1 与 3.3.1 在 Debian 13.7 WSL2 通过受限账号和包内 MCP 验证。3.3.1 的目录读取需单独授权。[权限要求](verification.md#配置与调度) |
| cockroachdb | CockroachDB | SQL | PostgreSQL 兼容协议。25.4.0 不支持列级 GRANT，字段授权由 DBSpoke MCP 执行。Windows 经 WSL 转发曾连接失败，WSL 内同一夹具通过。 |
| etcd | etcd | 键值 | 已接入 v3 JSON Gateway |
| firebird | Firebird | SQL | rsfbclient 0.30.0，服务端 5.0.3.1683。目录可见性由服务端决定。[网格权限](verification.md#firebird-网格权限) |
| gbase8a | GBase 8a | SQL | MySQL 系协议候选，验证版本差异 |
| gbase8c | GBase 8c | SQL | 与 GaussDB 共用驱动，独立验证认证和目录 |
| gbase8s | GBase 8s | SQL | Apache-2.0 SQLI 实现，已在 9.56.FC4G1 验证核心流程 |
| greptimedb | GreptimeDB | 时序 | SQLx MySQL 协议。1.3.2 已通过 Windows 连接、目录、微秒时间索引范围预览、默认时间与标签排序、覆盖写入及范围删除的核心联调。独立 stdio 已验证显式按名称授予结构访问及撤销。MCP 结构化查询待验证读取过程与 table_id 身份绑定。 |
| hive | Hive / HiveServer2 | SQL | 共用 Go 进程，Binary NOSASL、Binary SASL PLAIN 与 HTTP 均已在 4.0.1 实测连接与 SQL。 |
| influxdb | InfluxDB | 时序 | 已接入 1.x InfluxQL、2.x Flux 和 3.x SQL 的 HTTP。1.12.3、2.7.12 和 3.12.3 Core 已通过 Windows 写入、按时间范围预览与结构授权核心验证。1.12.3 和 2.7.12 另通过按度量与时间范围删除的核心联调。Agent 结构化查询目前只对 3.12.3 Core 开放，并通过 Windows 独立 stdio 验证字段范围、绑定筛选、续页、越权拒绝与撤销。同名重建仅继承原字段与动作权限。1.x InfluxQL 与 2.x Flux 的参数化读取未启用，仍需验证类型化筛选和稳定分页。 |
| kwdb | KWDB | SQL / 时序 | PostgreSQL 系协议。3.1.0 已通过 Windows 核心的毫秒、微秒和纳秒范围预览。关系库普通表可按对象身份授予 MCP 查询权限，时序库可按名称授予结构权限。单表 `SELECT` 账号通过关系库目录回归，以及 Windows 实际安装版的时序表对象树、私有 CA、默认预览翻页和结构授权验收。 |
| meilisearch | Meilisearch | 搜索 | 公开 HTTP API。 |
| opensearch | OpenSearch | 搜索 | 公开 HTTP API，独立验证版本和映射 |
| presto | Presto | SQL | HTTP Statement API，独立验证响应与取消 |
| questdb | QuestDB | 时序 | SQLx PostgreSQL 协议。10.2.0 已通过 Windows 核心的微秒与纳秒时间范围预览、时间降序分页、原生条件更新及分区删除。独立 stdio 已验证按名称授予结构访问。Agent 记录读取保持关闭，当前读取请求不能将配对的表 ID 与查询原子绑定，且表没有可验证的唯一键供结构化查询稳定续页。 |
| tidb | TiDB | SQL | SQLx 0.9.1，TiDB 8.5.8 通过 Windows 核心工作流、网格更新和只读快照。MCP 通过仅授予 SELECT 的账号进行按名称配对与结构化查询。 |
| timescaledb | TimescaleDB | 时序 | 已接入 SQLx PostgreSQL，使用扩展和超表元数据。沿用已有随包驱动。普通表与 2.23.1 本地超表的结构化 MCP 读取已通过 Windows 核心和独立 stdio 验收。 |
| typesense | Typesense | 搜索 | 公开 HTTP API |
| weaviate | Weaviate | 向量 | 公开 HTTP 或 gRPC API |
| xxljob | XXL-JOB | 调度 | 2.4.2 管理 API 已验证 Windows 核心、受限执行器组账号和真实任务回调。 |
| yashandb | 崖山 YashanDB | SQL | MySQL 模式 1690 复用 SQLx。23.4.7.100 已通过 Windows 核心连接、目录、精确值、标签事务、原子网格和 stdio 结构授权。SELECT 账号无法取得读取所需的表锁。当前夹具未声明 CLIENT_SSL。结构化读取、TLS 和安装包待验收。 |
| zookeeper | ZooKeeper | 协调 | 已接入 zookeeper-client |
| elasticsearch | Elasticsearch | 搜索 | 公开 HTTP API，验证版本和映射 |
| custom | Custom/DSN | 自定义 | 自动识别专用 URI，通用 HTTP 先选产品，继续补齐专用 DSN |

目录依据见[连接目录](https://github.com/Syngnat/GoNavi/blob/v1.2.5/frontend/src/utils/connectionTypeCatalog.ts) · [目录合并](https://github.com/Syngnat/GoNavi/blob/v1.2.5/frontend/src/utils/connectionTypeCatalogRegistry.ts) · [数据源声明](https://github.com/Syngnat/GoNavi/tree/v1.2.5/internal/datasource/specs)

## 能力与限制

### 当前能力状态

按平台、服务端、驱动版本和操作分别认定。表中包含开发构建的实测结果，正式支持范围须按 [Windows 发布检查](../release.md)复验。桌面写入和 Agent 写入分别授权，未通过验证的 Agent 动作保持关闭。

| 类型 ID | 桌面读取 | 桌面写入 | MCP 结构 | MCP 查询 |
| --- | --- | --- | --- | --- |
| diros | Doris 3.0.8 Windows 目录、索引、查询及按键翻页通过 | UNIQUE 逐行增改删、草稿恢复、LOAD 权限变更和回执丢失通过。 | 按名称结构授权通过 | 独立 stdio 已复验按字段筛选、分页、同名重建和撤销。 |
| starrocks | StarRocks 3.5.21 Windows 目录、索引、查询及按键翻页通过 | PRIMARY 与 UNIQUE 逐行增改删、草稿恢复、分动作授权和回执丢失通过。UNIQUE 删除有并发窗口。 | 按名称结构授权通过 | 独立 stdio 已复验按字段筛选、分页、同名重建和撤销。 |
| trino | 477 Windows 核心目录、脚本分批和标量排序跨页通过，窗口验证当前语句、整份脚本、历史和分集导出 | 建表、写入回读和只读拒绝通过，窗口验证写入回执丢失后停止且无重试。memory 连接器允许重复行，网格仅预览。其他连接器的行标识和网格提交待核实。 | 核心字段授权及撤销通过 | 待验证，已验证拒绝查询。 |
| presto | 0.295 Windows 核心目录、脚本分批和标量排序跨页通过，窗口验证当前语句、整份脚本、历史和分集导出 | 建表、写入回读和只读拒绝通过，窗口验证写入回执丢失后停止且无重试。memory 连接器允许重复行，网格仅预览。其他连接器的行标识和网格提交待核实。 | 核心字段授权及撤销通过 | 待验证，已验证拒绝查询。 |
| clickhouse | 25.8.33.6 Windows 核心目录、脚本分批、全列排序跨页通过，窗口验证当前语句、整份脚本、历史和分集导出 | 建表、写入回读和只读拒绝通过，窗口验证写入回执丢失后停止且无重试。EmbeddedRocksDB 单列主键表通过逐行增改删、草稿恢复、权限、断线、新增同键同值冲突和异常回执停止。Debian 调试包双窗口同键更新仅一次写入。MergeTree 的键允许重复，网格仅预览。 | 核心字段授权及撤销通过 | 待验证，已验证拒绝查询。 |
| typesense | 29.0 Windows 核心和原生窗口通过目录、字段与主键回读，窗口验证ID 精确筛选及空结果 | 核心通过旧稿拒绝，原生窗口通过增改删及删除后查找 | 独立 stdio 字段授权通过 | 待验证。 |
| chroma | 1.1.1 Windows 核心和原生窗口通过目录、字段与主键回读，窗口验证向量距离和维数错误拒绝 | 核心通过旧稿拒绝，原生窗口通过增改删及删除后查找 | 独立 stdio 字段授权通过 | 独立 stdio 通过字符串 ID 筛选和续页。 |
| qdrant | 1.15.4 Windows 核心和原生窗口通过目录、字段与主键回读，窗口验证向量分数和维数错误拒绝 | 核心通过旧稿拒绝，原生窗口通过增改删及删除后查找 | 独立 stdio 字段授权通过 | 待验证。 |
| milvus | 2.6.5 Windows 核心和原生窗口通过目录、字段与主键回读，窗口验证向量距离和维数错误拒绝 | 核心通过旧稿拒绝，原生窗口通过增改删及删除后查找 | 独立 stdio 字段授权通过 | 待验证。 |
| weaviate | 1.32.5 Windows 核心和原生窗口通过目录、字段与主键回读，窗口验证向量距离和维数错误拒绝 | 核心通过旧稿拒绝，原生窗口通过增改删及删除后查找 | 独立 stdio 字段授权通过 | 待验证。 |
| etcd | 3.6.8 Windows 核心与窗口二进制及中文回读通过 | 窗口增删改、核心只读拒绝、旧修订号与同名重建冲突通过 | 3.6.8 精确对象与字段隔离通过 | 二进制读取及同名重建失效通过。 |
| zookeeper | 3.9.4 Windows 核心与窗口二进制及中文回读通过，Windows 和 Debian 核心通过多地址重连。Debian 另验集群切换及 TLS digest | 窗口节点增删改、核心只读拒绝、旧版本与同名重建冲突通过。丢失回执返回未知，回读版本 1 | 3.9.4 精确对象与字段隔离通过 | 二进制读取及同名重建失效通过，高负载超时待复验。 |
| mongodb | 8.0.12 Windows 核心受限账号按 ID 回读通过，窗口通过嵌套长整数精确回读。Debian 核心通过 TLS 三成员副本集和 SRV | 窗口增删改、核心重复新增拒绝、旧稿删除拒绝及集合替换后旧稿失效通过 | 8.0.12 集合与字段隔离通过 | 筛选、排序、续页与集合替换后旧授权失效通过。 |
| nacos | 2.5.1 Windows 核心和窗口按组查找和完整详情通过，Debian WSL2 另验 1.4.7/2.5.1/3.3.1 受限账号 | 窗口增改删及描述保留，Windows 与 Debian 核心通过同工作区跨进程并发新增、更新期间拒绝删除、旧稿拒绝及独立配置写入。1.4.7 修复版受限 writer 增删改通过。 | 命名空间与字段授权、撤销通过 | 待验证，目前只开放结构。 |
| xxljob | 2.4.2 Windows 核心及 WebView2 受限组通过任务与执行日志、按任务复查和详情 | 核心与桌面通过任务增改删、启停、触发、分别显示调度及执行结果。核心另验执行器组增删和旧稿拒绝 | 真实服务核心通过任务字段授权及撤销。换组重配已通过回环 HTTP | 仅开放结构，查询配对被拒。其他版本、平台、安装包与独立 stdio 待验。 |
| tdengine | 3.3.6.13 REST Windows 核心默认时间降序、复合键和时间范围通过，窗口验证脚本、历史和分集导出 | 同脚本写入回读、覆盖写入和范围删除通过，窗口验证写入回执丢失后停止且无重试。 | 结构授权通过 | 待验证 |
| iotdb | 1.3.4 REST v2 Windows 核心时间范围通过，Debian 安装版通过 URI、重连、完整设备路径、范围、CSV 和生成查询。 | 覆盖写入和范围删除通过，Debian 另验同点覆盖及单时间删除 | 结构授权通过 | 待验证 |
| greptimedb | 1.3.2 MySQL Windows 核心时间范围通过，Debian 安装版通过 URI、重连、时间及标签排序、CSV 和生成查询。 | Windows 核心及 Debian 安装版通过覆盖写入和范围删除 | 结构授权通过 | 待验证 |
| influxdb | 1.12.3、2.7.12、3.12.3 Core Windows 桌面认证、范围预览、同一时刻 103 个标签跨页、刷新、恢复默认和当前页 CSV 通过。2.7.12 Debian 安装版另验含美元符号和花括号的度量名。 | 三版桌面写入、同点更新、混合批次、删除确认、应答丢失及提交后取消通过。1、2 删除包含两端的时间范围，3 Core 删除整个度量。 | 三版本核心通过，1 和 3 通过原生窗口按字段配对与撤销 | 仅 3 Core 开放，桌面配对和 stdio 同名重建后字段隔离通过。 |
| yashandb | 23.4.7.100 MySQL 模式核心查询通过 | 标签事务和原子网格通过 | 独立 stdio 结构授权通过 | 待验证 |
| oceanbase | CE 4.3.5.6 MySQL 租户通过 Windows 核心和原生窗口，含只读账号和视图。Oracle 租户待验 | MySQL 租户 SQL、标签事务、主键表原子网格通过，NSIS 解包复验通过，并发改表时整批回滚。Oracle 租户待验 | MySQL 租户核心字段隔离及撤销通过 | 查询关闭，核心拒绝配对。代理、TLS 和独立 stdio 待验。 |
| kingbase | PostgreSQL 协议待实测 | 待验证 | 待验证 | 默认关闭，待验证 OID、受限角色与分页。 |
| highgo | Windows 核心通过 6.0.1 MD5、SM3 认证、目录、查询及重连。调试包通过 SM3、私有 CA、TLS 1.2 及重开 | 主键网格增改删、NULL、冲突回滚、关闭事务回滚和只读拒绝通过。原生窗口另验回滚、提交、预览和撤销 | SM3 账号验证结构范围、字段裁剪及撤销 | 关闭，验证配对和查询拒绝。其他平台及正式候选包待验。 |
| vastbase | G100 V3.0 Build 9 在 Windows、Debian 核心通过强制 TLS、登录、目录、脚本分批和取消。Windows 调试包通过 URI、私有 CA、重开和目录 | 主键网格增删改、超长值及原行冲突回滚、标签事务通过。原生窗口另验事务可见性及网格单行修改 | 独立 stdio 通过结构配对、字段隔离及撤销 | 关闭，已验证查询拒绝。其他平台窗口及正式候选包待验。 |
| opengauss | Windows 核心与原生窗口通过 5.0.0 登录、Schema、目录、多结果、分批及取消，核心另验 SSH 和原生 TLS，含私有 CA 及主机名校验 | 通过主键网格增改删、NULL、二进制、原行冲突回滚和标签事务 | 核心和独立 stdio 通过字段过滤、越权拒绝和撤销 | 查询关闭，验证拒绝。Windows 调试包的解包窗口通过 CA 和过期提示。正式安装包及其他平台待验。 |
| gaussdb | Go 驱动待实测 | 主键网格待验证 | 待验证 | 待验证 |
| gbase8c | V5 S5.0.0B28 在 Windows、Debian 核心通过强制 TLS、登录、目录、脚本分批和取消。Windows 调试包通过 URI、私有 CA、重开和目录 | 主键网格增删改、超长值及原行冲突回滚、标签事务通过。原生窗口另验事务可见性及网格单行修改 | 关闭 | 关闭。其他平台窗口及正式候选包待验。 |
| cache | 待验证旧版登录与 SQL | SQL、原子网格和事务待验证 | 待验证 | 待验证 |
| sphinx | 2.2.11 实时索引在 Windows 核心和桌面通过目录、MATCH 和属性预览，核心验证两页。普通索引通过桌面 100+3 翻页和 MATCH | 实时索引桌面 SphinxQL 通过 REPLACE、UPDATE、DELETE 与读回，普通索引通过数值属性更新，服务端拒绝增删，网格只读。 | 独立 stdio 验证普通索引与实时索引的按名称确认、互相隔离、字段限制和撤销 | 查询关闭，配对和调用均拒绝。普通索引窗口配对、其他平台和安装包待验。 |
| goldendb | 待验证分布式部署与目录 | SQL、InnoDB 网格和事务待验证 | 待验证 | 待验证 |
| gbase8a | 8.6.2.43-R7-free 试用容器未完成测试库创建，待有授权的独立实例验证 | SQL 待验证，网格待补 | 待验证 | 待验证 |
| sqlite | 部分通过，Windows WebView2 已验证表和视图浏览、查询、导出、完整触发器语句执行与独占锁下分支恢复。调试版双连接 16 标签验证执行目标、末行选区、关闭恢复及历史计数。Windows 与 Debian 调试安装版通过重连、查询、历史和连接 JSON、CSV 导出。 | 部分通过，Windows 已验证网格增改删和冲突回滚，Debian 已验证网格写入及 F2 多行编辑。两端安装版均通过预览、撤销、提交、当前页 CSV 与退出回滚。 | 部分通过，stdio 已验证对象和字段授权。Windows 调试版补验预览后独占锁下提交失败及同版策略重读。调试版补验单栏查看与字段搜索不产生授权。 | 部分通过，Windows NSIS 与 Debian DEB 的实际安装目录均经 Codex App Server 与 MCP Inspector 验证续页、越权拒绝、追加连接、暂停、恢复、旧游标拒绝及撤销。Windows 调试版及[实装预演](verification.md#windows-工作树预演包实装)双密钥 HTTP 逐库实读核对 110 库的订单编号。限制后 Alpha 可读 103 库，7 个例外不可见且原 ID 访问被拒，Bravo 仍可读 110 库。 |
| postgres | Windows、Debian 核心通过 9.6.24、10.23、11.22、17.11 的登录、对象浏览和查询，17.11 两端通过双栈私有 CA，Debian 安装版通过重启重连。Windows 另验 SSH 导出及跨版重连。 | 四版通过主键网格、事务、原值冲突及超长文本回滚，按版本复验 INCLUDE、标识列与生成列。Windows 另验二进制编辑 | 双端独立 stdio 通过对象和字段授权 | 四版受限角色、只读事务、行级策略、复合主键分页及同名换表拒绝通过。 Windows 实装预演另验 [17.11 复合主键授权与在线限定读取](verification.md#网络库受限角色与复合主键)。 |
| mysql | 8.4.11 两端通过双栈私有 CA、目录和 SQL，Debian 安装版通过重启重连。Windows 另验 SSH 导出和同版覆盖重连。 | 两端核心通过 InnoDB 网格增改删及事务，Windows 另验二进制编辑 | Windows stdio 已通过对象和字段授权 | Windows 和 Debian stdio 已通过 InnoDB 受限列查询、续页及表替换识别。 Windows 实装预演另验 [8.4.11 复合主键授权与在线限定读取](verification.md#网络库受限角色与复合主键)。 |
| mariadb | 11.4.14 两端通过双栈私有 CA、目录和 SQL，Debian 安装版通过重启重连。Windows 另验 SSH 导出和同版覆盖重连。 | 两端核心通过 InnoDB 网格增改删及事务，Windows 另验二进制编辑 | Windows stdio 已通过对象和字段授权 | Windows 和 Debian stdio 已通过 InnoDB 受限列查询、续页及表替换识别。 Windows 实装预演另验 [11.4.9 复合主键授权与在线限定读取](verification.md#网络库受限角色与复合主键)。 |
| duckdb | 部分通过，Windows 原生窗口通过新建文件、现有文件连接、对象浏览和编辑器查询，含长脚本及相邻语句的当前语句执行。Debian DEB 已验证新建文件、编辑器建表与查询。核心通过取消及结果上限。 | 部分通过，Windows 原生窗口通过网格预览、提交及中止事务回滚，核心通过网格增改删、冲突回滚及只读保护 | 部分通过，Windows 原生窗口与 stdio 已通过结构授权、字段隔离及撤销。Windows 和 Debian stdio 已复验文件替换后拒绝原配对的结构发现 | 部分通过，Windows 和 Debian stdio 已验证按名称授权、等值筛选、主键续页、文件内同名表重建、写锁释放后恢复读取、文件替换后重新配对以及撤销。Debian 安装版亦拒绝内容一致的替换文件。macOS 继续验收。 |
| meilisearch | Windows 1.59.0 通过 HTTP 与私有 CA HTTPS、保存与重载、索引元数据、精确主键查找、搜索过滤和取消 | 原生窗口通过增改删、受理与终态、应答丢失、同址更换密钥及 CA 后三个同号任务、状态复查和只读，单索引受限密钥拒绝写入。 | 显式按索引名授权，旧配对须重新确认。Windows 和 Debian 核心已验证交换与同名重建后只继承原字段及动作，Debian 调试版窗口另验失效提示和重新配对。 | Windows 核心和包内 stdio 已验证顶层对象和数组、仅结构字段及嵌套路径拒绝，核心另验筛选、排序、配额。两端调试安装版双客户端实测交换后旧游标拒绝、同名重建后从首页读取、字段限制及撤销。Windows 使用测试库合成授权，Debian 使用原生窗口配置。 |
| oracle | 部分通过，Windows 核心实测账号认证、服务名、URI、目录、脚本、流式结果及长查询取消 | 部分通过，Windows 核心实测网格增改删和冲突、跨次提交及回滚 | 部分通过，Rust 已接入对象和字段授权 | 部分通过，Windows 核心实测字段投影、筛选和排序越权拒绝及撤销。 |
| redis | 部分通过，Windows 核心已通过 ACL 登录、键列表 ACL 过滤、私有 CA、TTL、二进制值和六种键类型读值。NSIS 解包程序通过原生分页、键过期、逻辑数据库切换、空批次续扫、取消与跨页位置恢复 | 部分通过，Windows 窗口验证六种类型的原生写入、整键删除和 TTL 编辑。Redis 7.4.11 明文夹具验证整键删除冲突和应答丢失。跨平台及安装流程待验收 | 部分通过，Windows 原生窗口与 stdio 验证 String 和 List 的精确键名授权，核心测试另覆盖 Hash、Set、有序集合和 Stream 的授权与发现 | 部分通过，Windows 真实 Redis 7.4.11 验证六种类型读取、同类型替换、跨类型拒绝、ACL 和撤销。List 从桌面配对后通过 stdio 续页。其他平台继续验收。 |
| timescaledb | 部分通过，Windows 核心验证超表目录、只读预览和微秒时间戳 | 部分通过，TimescaleDB 2.23.1 验证复合主键和跨分块原子增删改。Windows 原生窗口验证整数分块、网格冲突恢复、CSV、事务和服务端取消。 | 部分通过，Windows 核心和独立 stdio 验证普通表及超表结构授权、撤销 | 部分通过，Windows 核心和独立 stdio 验证普通表及 2.23.1 本地超表的主键分页、字段隔离、行级策略和对象身份校验。安装包内超表查询待验收。 |
| cockroachdb | Windows x64 核心验证 25.4.0 重连、目录和 SQL，Debian WSL2 另验私有 CA 和连接表单 | 标签事务、精确小数、网格冲突、CSV、取消、显式重试与保存点。验证 40001 整批回滚、40003 结果未知与禁止重放。自然故障和其他部署组合待验 | 核心和独立 stdio 通过按连接授权与撤销 | 受限角色通过行级策略、投影、绑定筛选、排序分页、同名替换和越权拒绝。并发改权仅返回原快照或拒绝 |
| kwdb | 部分通过，Windows 核心验证 3.1.0 的时序表、标签、索引、SQL 补全目录和只读预览，VARBYTES 以十六进制显示。Windows 安装版验证单表 SELECT 账号在 `keep` 模式下对 105 条同键记录双向翻页 | 关系库普通表已通过原子网格增改删、过长输入回滚、复合主键、生成列及并发冲突复核。Windows 原生窗口通过粘贴撤销、超长值失败后修正提交及单表 SELECT 账号的预览限制。 网格 时序表验证原生插入、默认去重规则下覆盖写入、按标签和时间删除。时序写入可在回滚后保留，适配器关闭标签事务按钮 | Windows 核心、独立 stdio 和安装版通过按名称确认、对象及字段隔离和撤销，安装版另通过私有 CA 校验 | 关系库用单表 SELECT 账号通过独立 stdio 和 Windows 实际安装版验证投影、绑定筛选、排序续页、权限撤销与恢复，以及同名重建后旧配对拒绝。独立 stdio 并行提交新增列与已授权读取，原查询成功，新增列访问被拒绝。查询执行中的表替换及 MCP 时序记录读取继续追踪。 |
| questdb | 部分通过，Windows 核心验证 10.2.0 的原生目录、字段和分页，Debian 安装版通过 URI、重连、跨页后时间范围筛选、CSV 和生成查询。 | 普通表和分区 WAL 表的插入及只读拒绝已验证，WAL 表验证条件更新与按日删除分区，服务端拒绝逐行 DELETE。Debian 另验 WAL 插入和条件更新 | Windows 核心和独立 stdio 通过按名称确认、对象及字段隔离和撤销 | 记录读取保持关闭。需先取得读取时表身份绑定路径及可验证的稳定唯一排序键。 |
| tidb | TiDB 8.5.8 已验证连接、重连、目录、SQL 和只读快照。Windows 原生窗口通过 CSV、停止读取和原标签重查。 | 启用元数据锁时通过网格增删改、同批增删的原子提交、旧记录冲突时整批回滚及标签事务。原生窗口通过事务及冲突恢复。关闭元数据锁后网格仅预览，已有草稿拒绝提交，重新启用后可手动重提 | Windows 核心通过显式名称确认和撤销 | Windows 核心通过 SELECT 专用账号及同名替换。独立 stdio 通过名称确认、绑定筛选、降序续页、精确小数、字段隔离、账号权限变化和配对撤销。安装版真实客户端待验收。 |
| gbase8s | 部分通过，Windows 核心验证 URI、目录、索引、分页、空结果及 275 行分批，窗口通过逐句执行、失败定位与分集导出。 CSV Debian 安装版在 V8.8（DBINFO 12.10.FC4G1）实测导入、重连、目录筛选和 CSV。 | 部分通过，通过第五句失败后回滚、带行锁的网格提交和长 VARCHAR 回读。Debian 安装版通过事务回滚、提交、网格更新及重启读回 | GBase 8s 8.8 的 Rust 会话通过对象及字段授权、读取拒绝和撤销 | 9.56.FC4G1 的 Windows 核心联调通过按名称配对、排序、绑定筛选、分页、越权字段拒绝和撤销。独立 stdio 另通过两页读取、未授权投影、筛选和排序拒绝及撤销。 |
| sqlserver | 部分通过，Windows 核心验证目录、分页和 TDS 多结果。Debian 安装版在 SQL Server 2022 CU27 实测导入、重连、目录筛选和 CSV。 | 部分通过，Windows 核心验证网格事务与冲突回滚。Debian 安装版通过事务回滚、提交、网格更新及重启读回 | Windows 核心和独立 stdio 验证对象及字段授权和撤销，配对要求显式按名称确认 | Windows 核心与独立 stdio 通过绑定筛选、投影、主键排序、越权字段拒绝和撤销。核心另验证无主键配对拒绝。 |
| firebird | 部分通过，5.0.3.1683 的 Windows 与 Debian WSL2 已有目录、脚本、实装与受限账号证据，目录可见性由服务端决定 | 部分通过，事务、精确小数、网格增改删、CSV、动作和列级权限预判、撤权及并发删除回滚通过 | 按名称确认、字段、分页、绑定筛选、越权、服务端撤权和 Key 撤销通过，Agent 写入关闭 | 双端预览实装及 Debian 权限页面通过，远程宽表、其他认证、版本、实体平台与正式候选待验。 |
| dameng | 部分通过，Windows 核心验证 JDBC 导入、目录、空结果列、分页、多帧读取、脚本失败定位和回滚，原生窗口通过当前语句、整份脚本、历史与分集导出。 CSV 脚本 Debian 安装版在 DM8 build 270902 实测导入、重连、目录筛选和 CSV。 | 部分通过，验证复合主键、生成列保护、定点小数更新、旧草稿拒绝及标签事务。Debian 安装版通过事务回滚、提交、网格更新及重启读回 | Windows 核心与独立 stdio 已验证对象及字段授权和撤销，结构配对要求显式按名称确认 | Windows 核心通过投影、绑定筛选、主键排序、无主键配对拒绝、越权字段拒绝和撤销。Windows 独立 stdio 已通过绑定筛选、主键续页、越权字段拒绝及撤销。 |
| iris | 部分通过，Windows 核心验证 SSH 连接、目录和主键分页，直连通过五句脚本回滚，原生窗口通过当前语句、整份脚本、历史与分集导出。 CSV 脚本 Debian 安装版在 IRIS Community 2026.1 Build 234U 实测导入、重连、目录筛选和 CSV。另验权限、主键、缺字段、缺表和重名诊断。 | 部分通过，原子网格核心已验证复合主键、批量增删改、精确小数、冲突回滚及并发提交。Debian 安装版通过事务回滚、提交、网格更新及重启读回 | 部分通过，Windows 核心经 SSH 验证对象及字段授权和撤销；配对须显式确认按名称授权 | Windows 核心经 SSH 通过按名称确认、主键验证、绑定筛选、字段投影、越权字段拒绝和撤销。Windows 独立 stdio 另通过绑定筛选、两页读取、未授权投影、筛选及排序拒绝和撤销。独立 stdio 另验证计算字段配对拒绝、同名替换为计算列后的投影与筛选拒绝。原生只读事务及并发 DDL 继续验证。 |
| hive | 部分通过，Windows 核心经 NOSASL、SASL PLAIN 与 HTTP 验证 Schema、表与视图、多列排序与偏移读取、查询、空结果列、私有 CA TLS、主机名、多结果分批和服务端取消。Debian 安装版三种传输均验证 JDBC 重连、视图、只读预览、CSV 和脚本中途取消。三者另验证丢失取消应答后显示未知。语句先完成时保留结果并在后续插入前停止。 | 部分通过，三种传输均已实测建表、插入和清理。无唯一行标识的 ORC 表仅预览，继续核实其他可编辑表模型。 | 按名称确认的结构配对 | HiveServer2 4.0.1 的 Thrift 执行请求缺少参数字段。结构化查询配对暂时关闭，绑定参数或类型化筛选继续按 MCP-02 跟踪。 |
| kafka | 4.1.1 Windows 验证主题、分区与二进制回读。Windows 和 Debian 核心通过多地址重连，Debian 另验 TLS 下的 SCRAM-SHA-256、SCRAM-SHA-512、PLAIN 和主副本切换 | Windows 窗口验证指定分区发布、回执、空分区取消、应答丢失后原文核对及偏移回读。Debian 复核分区偏移和消费组 | Windows 独立 stdio 验证主题、字段隔离和撤销 | 只开放结构。 |
| mqtt | 部分通过，Windows 验证 Mosquitto 2.0.22 连接、临时订阅和保留标记。通用文档浏览阻止隐式订阅已通过 Rust 回环测试 | 部分通过，Windows 窗口及 NSIS 解包程序验证 QoS 1 发布、回执及清除保留消息 | Windows 独立 stdio 验证固定字段及撤销 | 只开放结构。 |
| rabbitmq | 部分通过，Windows 在 4.2.5 验证管理登录、虚拟主机、队列浏览和二次投递。窗口实测取样取消及迟到响应 | 部分通过，已验收发布回执、无效路由拒绝、显式重新入队和只读保护 | Windows 独立 stdio 验证队列和交换机目录间隔离、字段与撤销 | 只开放结构。 |
| pulsar | 4.0.6 Windows 核心和桌面通过主题、双分区与 Reader 取样，窗口验证取消 | 核心与桌面通过二进制发布、目标回执、目标切换与读回，取样后无遗留订阅 | Windows 独立 stdio 通过 4.0.6 管理目录主题与字段授权 | 只开放结构。 |
| rocketmq | Windows 核心验证 4.9.7、5.3.4 直连及 5.3.4 集群 Remoting Proxy 的主题、队列和指定偏移取样。5.3.4 直连通过桌面取样、取消、发布回执及目标切换，Proxy 通过八字段与取样详情验证 | 首版三组核心复验通过双队列、只读拒绝、缺主题拒绝、二进制、键、标签及回执读回。直连省略歧义零值，Proxy 按真实队列和偏移回填，分别展示回执与取样 ID。桌面取样后组偏移为 0，Broker 计入处理中 | Windows 独立 stdio 验证主题、字段隔离和撤销 | 只开放结构。 |
| elasticsearch | Windows 核心验证 Elasticsearch 8.19.0 的索引目录与映射及文档搜索，原生窗口通过目录、字段、ID 筛选、主键回读、独立重试和草稿保留 | 核心通过文档增改删、读回与旧版本拒绝，原生窗口通过增改删及删除后查找。 | Windows Rust 会话验证对象、字段、别名拒绝、同名重建失效和撤销 | 记录查询关闭。待验证获授权索引身份与实际读取的原子绑定。 |
| opensearch | Windows 核心与原生窗口已验目录、映射、ID 筛选和主键回读。当前 WSL2 受限目录须开启服务端过滤未授权索引，默认配置为 403 | 核心与窗口已验文档增改删、读回及旧版本拒绝。当前受限角色拒绝增改删且原文档不变。 | Windows 历史已验对象、字段、别名拒绝、同名重建失效和撤销。reqwest 0.13.5 核心与 DEB 调试包 已验单字段、跨索引拒绝及撤销。 | 记录查询关闭。Debian WSL2 桌面通过 HTTPS 私有 CA、主机名和安装版保存重开验证。待验证获授权索引身份与实际读取的原子绑定、其他 TLS 组合、默认目录体验、原生平台及正式候选。 |
| custom | 部分通过，Windows 已验证 PostgreSQL、MySQL、MariaDB 的 URI 与 DSN，以及 SQLite、DuckDB 的本地路径、文件 URI 或 JDBC 文件地址导入和 SQL Server 查询参数 URL 的保存与重连。另通过 TiDB、CockroachDB、TimescaleDB URI 和 Firebird JDBC 导入与重连。Windows、Debian 核心均通过四版 PostgreSQL、Vastbase 和 GBase 8c 的键值 DSN。Debian 安装版通过 PostgreSQL、MySQL、MariaDB 的 localhost 私有 CA URI 导入和重启重连。 | SQL Server 查询参数 URL 与六个实例的键值 DSN 已复验网格 | Vastbase 键值 DSN 已过独立 stdio。 | 按目标适配器继续验收。 |

## 分类验收

| 类别 | V1.0 浏览与查询 | 桌面写入及关键验证 |
| --- | --- | --- |
| SQL | 浏览原生库、Schema、表或视图及字段，运行查询并查看结果。 | 可编辑对象验证 SQL 和网格增改删、批量预览与冲突反馈。按实际能力验证主键定位、权限和事务。 |
| 文档 | 浏览数据库和集合，按原生字段过滤并查看文档。 | 验证单条文档新增、修改和删除，保留嵌套结构与原生类型，核对实际文档 ID。 |
| 键值与协调 | 分页浏览键或节点，查看类型、值和可用的 TTL、版本或 ACL 等元数据。 | 在具备相应写入能力时验证键或节点新增、修改和删除，检查版本或条件写入的冲突行为。 |
| 搜索 | 浏览索引或集合，执行原生搜索或过滤，展示匹配记录及可用元数据。 | 对支持写入的索引验证新增、修改、删除及写入后可见性。 |
| 向量 | 浏览集合和字段，按原生能力执行向量检索或结构化过滤，显示距离或相似度。 | 验证向量记录增改删，并验证维数错误、载荷类型和结果可见性。 |
| 时序 | 浏览库、度量或设备，按时间范围查询并展示样本和可用元数据。 | 按服务原生能力验证写入、修改与删除，记录时间精度、时区及范围删除语义。 |
| 消息 | 浏览有权限的主题、队列或显式订阅目标，读取或采样消息。 | 对采样验证消息确认、偏移提交和持久订阅副作用，并在操作前展示实际行为。核对发布结果。 |
| 配置与调度 | 浏览有权限的命名空间、配置或任务，查看内容、状态和可用记录。 | 以测试命名空间或任务夹具核对适用的核心编辑操作、所需权限和实际状态变化。 |
| Custom/DSN | 选择已登记的适配器，解析 DSN 并遮盖敏感参数，测试连接及对应的核心操作。 | 复用所选适配器的写入契约，验证未知协议、无效参数及凭据脱敏。 |

用独立会话或官方接口核对写入结果。分别记录原生只读、账号无权限和驱动未实现的情况。配置核对新增、更新和删除，调度任务还需核对运行状态与执行日志。MCP 查询只允许已验证的无写入副作用路径。
