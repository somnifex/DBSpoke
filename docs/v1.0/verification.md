# V1.0 验收与复现

[按需求验收](#按需求验收) · [数据源验证](#数据源验证) · [外部客户端](#外部客户端复现) · [回归场景](#回归场景) · [记录格式](#记录格式) · [实测记录](#实测记录) · [发布检查](../release.md)

## 按需求验收

从[本地开发](../development.md)准备环境并按[贡献指南](../../CONTRIBUTING.md#本地检查)执行自动化测试。用隔离的工作区、独立测试凭据和可重建的数据库。记录串行与并行参数、跳过用例与失败现场。重试结果单独登记。

| [需求编号](requirements.md#功能约定与验收) | 操作与通过条件 |
| --- | --- |
| CON-01/02、CAT-01 | 从新建连接开始，分别验证文件、网络、URI 和凭据错误。测试时可留空名称。保存、重启、重连后核对分组、默认库、对象树、字段与索引，检查导出配置脱敏。 |
| QRY-01/02、GRID-01 | 分别执行选区、当前语句和脚本。切换标签、取消并检查部分结果、历史目标和隐私开关。核对 NULL、二进制、大字段、分页和 CSV 范围。 |
| GRID-02/03 | 用独立会话核对新增、编辑、粘贴、撤销、删除、提交和回滚。模拟并发冲突、权限撤销、回执丢失。结果未知时保留原目标并禁止自动重试。 |
| SET-01、UI-01 至 UI-04 | 切换主题、重启、缩窄窗口。检查标题栏、首页和关于页标志，键盘焦点、输入法选词、长表单编辑和新增行的滚动位置。设置搜索与切换保留草稿。 |
| SET-02、UI-05 | 按[启动与后台运行专项](#启动与后台运行)检查登录启动、静默去重、关闭行为、托盘恢复、审批和完全退出。另行记录真实系统场景的结果。 |
| SRC-01 | 按[数据源分类](#数据源验证)和实测版本验证真实实例，各项读写、事务和限制分别登记。 |
| MCP-01 至 MCP-10、AI-01 | 从「设置 → MCP」签发密钥，通过 HTTP 和 stdio 验证[共享范围和精确授权](#动态授权验收mcp-0110ai-01)、审批与撤销。分别核对连接可见范围和操作范围，验证在线视图及其失效处理不改变授权。核对安装目录中的 Skill 与实际工具。 |
| REL-01 | 以同一份正式 NSIS 安装包完成安装、主流程、双客户端、许可与卸载检查。 |

## 动态授权验收（MCP-01–10、AI-01）

| 需求 | 验收重点 |
| --- | --- |
| SET-01、MCP-03/07 | 新建格式 3 工作区，拒开格式 1 和 2 且不改原文件。用两把密钥和 110 个 SQLite 连接核对稀疏跟随、增删移动、复制隔离、两类否决、空范围和离线时按原授权读取。 |
| CON-01、MCP-10 | 对照 HTTP 与独立 stdio 的本地发现。验证双窗口、退出、休眠、迟到续租、快速重连和目标 A→B→A 后的会话及目标代次。 |
| MCP-01/02/04/08/09 | 对照八个工具、隐藏与不存在、对象绑定、失效游标和未知状态。验证审批后撤销、提交前复核及过期、回执丢失与交付前复核。 |
| UI-03、MCP-05/06、AI-01 | 浏览器核对设置、侧栏统一分组、密钥视角、模拟、动态预览、旧草稿、键盘与双主题。实装核对随附 Skill。 |
| REL-01 | 在隔离环境检查后，用同一候选包另验 [Codex 和另一款客户端](#外部客户端复现)。没有记录的场景均待验。 |

### MCP 设置和侧栏权限

1. MCP-04：先验证凭据库保存、重复复制、重置失败回滚、暂停、撤销和并发变更。使用隔离工作区和测试密钥。
2. UI-03、MCP-01/03/06/07：从设置创建两把密钥，按密钥查看有效权限，从侧栏分组和连接菜单编辑例外。切换后不得串用。区分服务、认证和授权。核对原查询标签不丢失。
3. MCP-05/08/09：单连接、跨连接选择、对象三态、字段范围、按名称确认、取消和过期预览、审批与脱敏记录。覆盖 1280×820、740×480、深浅主题与键盘；宽窗检查高级设置右栏不挤压对象/字段选择，窄窗检查折叠后模板、限制与撤销草稿均可操作。实装按[外部客户端复现](#外部客户端复现)另验。

## 启动与后台运行

1. SET-02、REL-01：旧配置与新装默认关闭；常规页搜索、已修改、恢复默认；登录、手动打开、Windows 禁用、写入失败、升级、卸载分别核对系统启动项。
2. UI-05、GRID-03：验证隐藏与恢复、重复启动、独立工作区、托盘失效回退、每次询问与取消、事务提醒、未保存编辑、忙时退出保护及回滚失败。覆盖最小化、关闭、Alt+F4、托盘退出和资源管理器重启。
3. MCP-04、MCP-09：以隔离工作区验证静默启动、服务关闭与恢复、待审批提示与过期、前台复核、双进程所有权及完全退出；独立 stdio 不随桌面关闭。

## 数据源验证

对照[分类验收](data-sources.md#分类验收)和[MCP 权限矩阵](mcp-capabilities.md)。逐项记录成功和拒绝路径。无权限操作不得返回数据或产生写入。只有验证过的组合才能列入发布说明。

[核心测试](../../crates/core/tests/)中的真实实例用例默认跳过。先列出用例，确认测试目标与所需环境变量，再指定单个测试名执行。集成测试可能创建或删除表、消息及测试账号，请勿指向生产环境。

~~~sh
cargo test -p dbspoke-core --locked --test protocol_batch -- --ignored --list
cargo test -p dbspoke-core --locked --test network_workflow -- --ignored --list
~~~

### 本地文件

- [SQLite](../../crates/core/tests/sqlite_workflow.rs) 用新文件和已有文件验证只读访问、锁冲突、触发器、超宽表及批量回滚。用两个连接核对同名表隔离。按名称确认与写入逐项核对见[权限矩阵](mcp-capabilities.md#sqlite-逐动作核对)。
- [DuckDB](../../crates/core/tests/duckdb_workflow.rs) 验证事务可见性、回滚和多连接文件锁。替换同路径的整个数据库文件后，旧配对应失效。原文件同一 Schema 内同名表按已确认范围核对。

### 关系库

按实际协议准备只读和可写角色，核对证书、账号权限、Schema、稳定行标识、参数绑定、长查询取消和并发提交。MySQL 兼容模式与 PostgreSQL 兼容模式均须按产品分别验证。CockroachDB 区分序列化失败和提交结果未知。Oracle 与 OceanBase 两种租户分别记录。

#### 网络库受限角色与复合主键

2026-12-24，Windows 11 x64 10.0.26300、SQLx 0.9.1，使用[工作树预演包](#windows-工作树预演包实装)安装目录的 `dbspoke-mcp.exe`。每种服务使用全新数据目录、一次性账号、回环随机端口、独立空库 `dbspoke`，不注册服务。用例包含建删表、角色和授权操作，禁止指向共享实例。设置 `DBSPOKE_TEST_PACKAGED_MCP` 为已核对的实装程序绝对路径，`RUST_MIN_STACK=16777216`，执行 `cargo test --release --locked -p dbspoke --features tauri/custom-protocol -j 2 --test stdio_workflow -- --ignored --exact <用例名> --test-threads=1`。本轮先用 `--no-run` 编译，按上述过滤条件逐项直接运行测试程序。每项确认恰好一项通过并停服，见 `target/rc-check-6Imswi/installed-upgrade.log`。

- PostgreSQL 17.11：`DBSPOKE_TEST_POSTGRES_STDIO_PORT`，使用该测试约定的临时库所有者并允许管理测试角色。`reads_postgres_records_with_scoped_role_over_stdio` 初跑因旧正例只配对部分主键而失败（`pg-live3.log`）。保留完整主键要求并补独立拒绝断言后，含列权限、只读事务、行级策略、INCLUDE 非键列和重建拒绝在内的复验通过。另用[列权限用例](#postgresql-列权限) `postgres_column_batches_match_visible_columns_by_schema` 验证不同 Schema 下按列可见性批量加载。
- MySQL 8.4.11：`reads_mysql_records_over_stdio`，`DBSPOKE_TEST_MYSQL_STDIO_PORT`。MariaDB 11.4.9：`reads_mariadb_records_over_stdio`，`DBSPOKE_TEST_MARIADB_STDIO_PORT`。分别通过对应的 `DBSPOKE_TEST_MYSQL_ADMIN_PASSWORD` 或 `DBSPOKE_TEST_MARIADB_ADMIN_PASSWORD` 提供临时管理员密码。已分开验证缺少 PROCESS、非 InnoDB 拒绝查询、分区变更失效、同名重建后重新配对。
- 三库均验证：缺复合主键 `shard` 不可授权查询；完整主键也不能授予账号无权读取的 `private_note`；主键可参与稳定分页而不必出现在投影中；账号可读但未授给 MCP 的 `internal_rank` 不得用于筛选或排序；授权撤销后旧会话不可继续访问。本记录不扩大写入或 TLS 声明。

MCP-10 增量复验：用 `cargo test --locked -p dbspoke --test stdio_workflow --no-run -j 2` 更新测试驱动，仍由 `DBSPOKE_TEST_PACKAGED_MCP` 指向同一包实装的 Release 程序。格式 3 下三库均用 `check_network_presence` 复核。激活前和断开后，在线列表为空，已授权记录仍可读取。激活后在线列表出现目标连接。以下为格式 2 历史结果。当时将 Key 可见范围限制为已连接，Rust 桌面驱动已握手但尚未激活时，默认、`saved` 和 `connected` 三种列表均为空，读取失败；激活并续期后仅列出目标连接，读取有记录；断开该窗口后同一 stdio 会话重新验证三种空列表与读取拒绝。三库均通过（`installed-presence2.log`），未据此声明其他兼容库、HTTP 或实际系统休眠已验。前次误用已卸载目录导致 PostgreSQL 测试启动子进程失败（`pg-presence.log`），未计入通过。

#### MySQL 默认数据库

MySQL Community Server 8.4.13（Debian WSL2 上的隔离 Docker 容器），Windows 客户端使用 SQLx MySQL 0.9.1。准备独立空库 `dbspoke_ui`，仅映射回环端口，`DBSPOKE_TEST_MYSQL_URI` 使用 `mysql://root@127.0.0.1:<端口>/?ssl-mode=DISABLED`，密码由临时环境变量 `DBSPOKE_TEST_MYSQL_PASSWORD` 传入。执行 `cargo test -p dbspoke-core --test network_workflow --locked --offline -j 1 mysql_server_login_and_database_selection -- --ignored --exact`。该用例会创建表，只用于一次性夹具。手动指定不使用 TLS 仅用于此次本机测试，产品默认 TLS 策略不变。root 无默认库保存和重新读取、`SELECT DATABASE()` 返回 NULL、列库、未选库不枚举表、选库建表、字段与索引、网格新增和回读、固定库拒绝切换均通过。仅获测试库权限的普通账号 appuser 也通过相同流程。未扩大 Agent 对象授权。

2026-12-24，Windows 11 x64 10.0.26300，SQLx MySQL 0.9.1，官方 MySQL Community Server 8.4.11 Windows 便携版。WSL 再次返回 `Wsl/Service/HCS_E_CONNECTION_TIMEOUT`，改用已核对 Oracle 签名的 `mysqld.exe`，新数据目录、随机回环端口、关闭 MySQL X、不注册系统服务。临时账号 `probe` 仅有 `dbspoke_ui` 权限。上方核心用例通过，另用独立连接读回主键 1（`target/rc-check-6Imswi/mysql-native.log`）。

在同一空库夹具另建 `verify_rows(id INT PRIMARY KEY, note VARCHAR(40) NOT NULL)` 并插入 `(1,'initial')`。从桌面分别新建无默认库和固定 `dbspoke_ui` 的连接，测试、保存、重新连接并浏览对象。无默认库应显示「连接检查成功」，租约数为 0，查询标签选择库；固定库主动连接、断开、重连后有 1 条租约。两条路径均运行 `SELECT DATABASE() AS dbname, id, note FROM verify_rows;`。固定库导出完整 CSV，核对表头及唯一数据行；网格预览、提交 `updated`，重开后以保存的凭据连接，核对两条历史及新值。删除两条测试连接，独立客户端回读后关闭实例。调试版通过，见 `mysql-native-ui4.log`；前几轮定位 TLS、无默认库的在线状态、未筛选导出是否有范围弹窗的预期均已修正，保留原日志。仅覆盖本机回环、禁用 TLS 的桌面路径。

#### PostgreSQL 列权限

在本机回环端口准备 PostgreSQL 17.11，使用全新 `postgres` 库与临时只读登录角色 `uxreader`，允许使用 Schema `甲`、`乙`。在 `甲` 建 `同名表(z int, a text)`、`不可见(id int)` 及视图 `带'引号`（一列 `正常`），仅授予同名表和视图的 SELECT。在 `乙` 建 `同名表(隐藏 text, 编号 int, 手机号 text)`，仅授予 `编号` 列的 SELECT。`甲.空缺` 不创建。

向测试进程传入 `DBSPOKE_TEST_PG_COLUMNS_PORT` 和 `DBSPOKE_TEST_PG_COLUMNS_PASSWORD`，执行 `cargo test -p dbspoke-core --locked --test network_workflow -- --ignored --exact postgres_column_batches_match_visible_columns_by_schema --test-threads=1`。对比单表和批量返回的列名、类型及顺序，核对同名、重复、无权与缺失对象。20 项可读取，0 项和 21 项应拒绝。见[网络工作流测试](../../crates/core/tests/network_workflow.rs)。

#### Firebird 网格权限

[权限测试](../../crates/core/tests/firebird_permissions.rs)需要独立数据库和隔离的系统凭据库。通过 DBSPOKE_FIREBIRD_GRID_FIXTURE 指定仓库外临时 JSON 文件，包含回环端口 `port`、数据库路径 `database` 和 `passwords`。按顺序为 DB_READER、DB_EDITOR、DB_INSERTER、DB_DELETER、SYSDBA 提供 reader、editor、inserter、deleter、admin 测试密码。

准备 GR_ROWS 表，列为 ID 主键、LABEL、AMOUNT、PRIVATE_NOTE，首行 ID 为 1，LABEL 为 alpha，预留 ID 99。四个普通账号均能读取，写权限依次为无、仅更新 LABEL、仅新增、仅删除。另备初始为空的 GR_AUDIT 审计表和写入触发器、101 列可写表 GR_WIDE、空表 `GR"ROWS`（ID 默认 41、`A"B`、计算列）。测试会撤销及恢复列授权并清空审计表。

~~~powershell
$env:RUST_MIN_STACK = '16777216'
cargo test -p dbspoke-core --release --locked --test firebird_permissions -- --ignored --exact firebird_grid_permissions_and_revoked_drafts --test-threads=1
~~~

#### Oracle Thin

在 Windows x64 准备 CPython 3.13.15 和 uv。使用独立 Oracle Free 测试库，监听 `127.0.0.1:31521/FREEPDB1`，账号 `dbspoke`，通过 `DBSPOKE_ORACLE_PASSWORD` 传入临时密码。单独执行[连接、编辑及取消测试](../../crates/core/tests/oracle_workflow.rs)。

~~~powershell
uv run --no-project --isolated --python 3.13.15 --with-requirements scripts/oracle-worker-requirements.txt python scripts/build-oracle-worker.py
$env:DBSPOKE_ORACLE_WORKER = (Resolve-Path target/oracle-worker/dbspoke-oracle/dbspoke-oracle.exe).Path
cargo test -p dbspoke-core --locked --test oracle_workflow -- --ignored --exact connects_browses_edits_and_cancels
~~~

### 分析与时序

- Trino、Presto、ClickHouse 与 Hive 验证原生目录、脚本、多结果集和续页，断开连接后核对[未知回执](../../crates/core/tests/ambiguous_outcome.rs)。对 ClickHouse、Doris、StarRocks 分别核对表引擎、唯一键、更新冲突与逐行回执。无稳定标识的表只预览。
- 按时间范围验证时区、精度、边界和标签。对 [TimescaleDB](../../crates/core/tests/timescaledb_workflow.rs) 区分超表与普通表，对 KWDB 区分关系表与时序表。TDengine、IoTDB、GreptimeDB、QuestDB 和 InfluxDB 逐版本核对写入与删除语义。InfluxDB 仅 3 Core 按名称开放 Agent 查询。

### 搜索与向量

区分索引、别名与集合身份。验证 ID 精度、映射、字段投影、维数错误、分数和重建后的授权。对照[搜索权限用例](../../crates/core/tests/elastic_auth.rs)检查受限目录可见性。Sphinx 分别核对实时与磁盘索引。对 [Meilisearch](../../crates/core/tests/meilisearch_workflow.rs) 验证任务受理、状态读取失败、按原任务复查和最终回读，同名索引重建或交换只继承显式确认的权限。

### 文档与键值

MongoDB 用嵌套文档和长整数验证原生类型、集合 UUID 及重建失效。[Redis](../../crates/core/tests/redis_workflow.rs) 核对精确键名、ACL、TTL、二进制、游标空批次与条件写入。etcd 和 ZooKeeper 核对精确路径、修订号、同名重建和并发变更。删除后单独回读确认。

### 配置与调度

[Nacos 受限账号](../../crates/core/tests/nacos_auth.rs)分别验证 1.4.7、2.5.1 和 3.3.1 的命名空间、配置读取与写入权限。3.3.1 单独切换 `/v3/admin/core/namespace` 的读取权限 r，核对连接测试和列表结果。验证配置冲突与旧草稿拒绝。XXL-JOB 用独立执行器组核对任务编辑、触发、受理和执行日志，复查不得重复触发。

### 消息传输

分别准备 Kafka、MQTT、RabbitMQ、Pulsar 和 RocketMQ 的隔离主题或队列。发布含中文和二进制的测试消息，核对目标、分区、偏移、保留标志、确认与再投递。用独立会话比较采样前后消费进度、订阅与队列状态。读取结构不得自动消费消息。

### 待接入数据源

按[待接入清单](pending-data-sources.md#已有测试入口)准备独立实例、介质授权及测试账号。对每项单独记录驱动版本、登录与 TLS、读写、事务和权限限制。暂缓期间保留开关，不从相同协议的其他产品推定支持。

### 自定义连接

按[导入解析](../../crates/core/src/network_uri.rs)逐格式核对产品、端口、身份、证书和凭据分离。覆盖 URI、键值、TCP、JDBC、ODBC、ADO.NET、SQLI、TNS 和文件路径中已有的格式。对冲突参数、未知协议和缺少驱动的地址验证拒绝及脱敏。保存重开后按目标适配器复验，未覆盖的组合保留待验证。

## 外部客户端复现

1. Windows 参考环境为 Codex CLI 0.177.3 和 MCP Inspector 2.18.0。设置 `DBSPOKE_TEST_CODEX` 为 Codex 可执行文件路径，`DBSPOKE_TEST_MCPDO` 为 Inspector 包内 `clients/mcpdo/build/mcp-bin.js` 的完整路径。执行 `python scripts/verify-package.py <本机安装包路径> --profile debug --external-clients`，正式构建省略 `--profile debug`。
2. 解包检查使用包内 MCP、Skill 和隔离的客户端配置。另从实际安装目录运行两款 stdio 客户端，按[接入指南](../mcp.md)在桌面创建 Key 和授权。执行 `python -X utf8 scripts/prepare-first-use.py` 生成示例库，只授权「订单甲」。核对编号 101、102 可读，「订单乙」不可见。
3. 分别验证对象发现、投影、过滤、排序、续页与撤销。按名称授权默认不勾选。未确认时拒绝读取，确认后同一目标同名替换只能沿用获准的字段和动作。预览后修改策略或目标，旧草稿应被拒绝。撤销后拒绝旧游标和在途结果。
4. 分别测试新 Key、分组和连接默认跟随、不产生配置副本、显式代入草稿、独立修改与恢复跟随。只读、禁止和批量排除先检查差异再保存。以两把 Key 对同一组配置例外，逐库对比可见范围，确认互不影响。
5. 用可丢弃的 SQLite 副本[逐项验证单行写入](mcp-capabilities.md#sqlite-逐动作核对)，覆盖全局禁写、每次确认、拒绝、过期、会话结束、撤权和免确认。通过独立连接核对真实行数，结果未知时先查原请求。再验证本机 HTTP 和 stdio 的授权范围一致。

## 回归场景

| 修复 | 正常入口与预期 |
| --- | --- |
| FIX-01/02 | 文件、网络、搜索及 Redis 新建选组、重开、仅改名、移组、移出、重启。核对分组、独立和跟随策略、不同 Key 的权限、撤销及原有确认失效。另窗删组、编辑冲突、策略初始化失败、凭据失败、双击和响应丢失重试。失败不残留连接或新凭据，原配置仍可用，侧栏标记重试不重建连接。 |
| FIX-03 | 两窗口分别在加载前、字段与索引并发期间修改目标、TLS、SSH、凭据或删除连接。旧树不能混显，主动重载，旧 SQL、事务、网格与配对不改绑。索引普通失败仍可读字段，改名和换组不重载。 |
| FIX-05 | 同工作区双进程并发开启、观察、检测、改端口、关闭、退出及异常退出接管。验证只存在一个监听、旧接口停止、在途结果与写入状态、占用与持久化失败恢复、独立工作区、stdio 和密钥不受影响。 |
| FIX-04 | SQLite 499、500、501、600、1000、2000 列更新和删除，含 NULL、BLOB、数值类型变化、末列冲突、整批回滚、只读及主键限制。 |
| FIX-06 | 真实 MySQL 无默认库、临时选库、指定默认库及 PostgreSQL、DuckDB、SQLite、Redis。核对成功、取消、失败记录和隐私开关、搜索、分页、清除。 |

## 记录格式

逐项记录复现条件和结论。能力变化同步更新数据源和 MCP 矩阵。发布证据随对应构建保存，附安装包文件名、校验值、WebView2 与客户端版本。仅保留脱敏输出。

| 需求 / 数据源 | 源码 / 产物 | 系统 / 架构 | 服务端 / 驱动 | 夹具 / 复现步骤 | 预期 | 实际 / 状态 | 证据 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 填写需求编号和类型 ID | 提交或候选包版本及校验值 | 系统版本和架构 | 精确版本 | 脱敏的命令或操作步骤 | 可观察的通过条件 | 通过、部分通过、失败或待验证 | 测试文件、输出或界面记录 |

## 实测记录

### 2026-12-25 工作台前端交互与视觉优化

需求 UI-01 至 UI-04、SET-01。Windows x64 10.0.26300、WebView2 159.0.4402.78、Node 24.21.0、Chrome 159.0.8154.113。浏览器使用本地编译前端和合成数据。桌面流程使用独立格式 3 测试工作区。

| 验收入口 | 结果与本轮证据 |
| --- | --- |
| npm run build、npm test | TypeScript 与 Vite 构建成功，48 项单测通过。主包超过 500 kB 的构建提示仍在。见 target/ui-build3.log、target/ui-test2.log。 |
| npm run test:workbench | 默认浏览器入口 39 项通过。见 target/ui-workbench2.log。 |
| 完整工作台布局 | 86 项通过，覆盖两种窗口尺寸和主题、SQL、首页、设置、选源、快速查找、MCP 各入口与权限流程、目录和会话。RocketMQ 消息、目录和字段 24 组通过。见 target/ui-layout2.log。首次对照发现 740×480 字段表底边越界 1.5 像素，恢复状态栏预留高度后复验通过，未修改几何断言。 |
| 高字号、密度与键盘交互 | 字号 16 px、舒适行高、减少动效下，两个窗口尺寸与主题均通过。覆盖标签滚动、快速查找范围与 MCP 设置。见 target/ui-keyboard.log。 |
| Windows 桌面首次使用及文件流程 | 独立工作区通过首次使用、MCP 权限、示例 SQLite、SQL 打开和另存、结果筛选、CSV、查询历史、字号与弹窗焦点恢复。见 target/ui-first.log、target/ui-files.log。 |

该轮结果适用于所列 Windows 开发环境，不代表正式安装包、其他操作系统或全部数据源实测。


### 2026-12-25 统一 MCP 设置与侧栏分组

CON-01、SET-01、UI-03、MCP-01–10。基线 `05ba3b9` 上的 DBSpoke 1.0.3 开发工作树。Windows x64 10.0.26300、WebView2 159.0.4402.78、Node 24.21.0。所有桌面测试使用独立的格式 3 工作区和合成数据。下列日志位于本机 `target/`。

| 复现入口 | 结果及证据 |
| --- | --- |
| `cargo test --workspace --locked -j 3` | 首轮全工作区 170 通过、133 忽略，见 `shared-workspace-test.log`。限制桌面命令、把租约读取限定到连接发现和补充格式 2 拒开后，按下一行复测。 |
| `cargo test --workspace --locked -j 3 --lib --bins --test dynamic_rules --test http_workflow --test stdio_workflow` | 140 通过、38 忽略，见 `shared-focused.log`。含格式 1、2 字节保留，双密钥共享范围与独立隐藏，SQLite 和 DuckDB 文件身份，断开不撤权，审批与明确撤权。`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings` 通过。第三方依赖与链接器仍有警告。 |
| `npm run build`、`npm test`、`python -X utf8 -m unittest discover -s scripts -p 'test_*.py'` | 构建通过，主包超过 500 kB 有体积提示。前端 48 项和 Python 181 项通过，见 `shared-native-assets2.log`、`shared-ui.log`、`shared-python.log`。 |
| `npm run test:workbench` | 默认入口 39 条通过记录。另设 `DBSPOKE_WORKSPACE_LAYOUT=1`、`DBSPOKE_WORKSPACE_LAYOUT_ONLY=1`、`DBSPOKE_WORKSPACE_LAYOUT_SKIP_STRESS=1`、`DBSPOKE_WORKSPACE_LIMITS=1`、`DBSPOKE_WORKSPACE_STAGES=settings,connection,agent,agent-key,agent-drafts,agent-groups,agent-access,agent-preview,agent-write,agent-write-scope,agent-directory-retry,agent-limits,agent-audit,welcome`。浅深主题、740×480 与 1280×820 共 56 项通过。见 `shared-workbench-final.log`、`shared-layout3.log`。 |

Windows 调试程序使用 `cargo build --locked -p dbspoke -j 2 --features tauri/custom-protocol --bins` 构建。通过 `DBSPOKE_TEST_PLAYWRIGHT` 指定本机 Playwright，分别将下列环境变量之一设为 `1`，运行 `node scripts/verify-windows-workbench.mjs target/debug/dbspoke.exe 1`。SQLite 使用 rusqlite 0.43.0，DuckDB 使用 duckdb-rs 1.20001.0，Meilisearch 使用 DBSpoke HTTP 适配器与 reqwest 0.13.5。

- `DBSPOKE_TEST_FIRST_USE` 通过。设置签发、侧栏精确授权、模拟与 HTTP 一致，连接前、连接中和断开后按授权读取，已撤权的库仍不可见。见 `shared-first2.log`。
- `DBSPOKE_TEST_MCP` 通过。窄窗键盘、跨页草稿、取消与重试、双密钥反查、临时收紧、模板和重启保持。见 `shared-mcp.log`。
- `DBSPOKE_TEST_GROUP_SCALE` 通过。10 与 100 个成员加一个组外连接，核对两把密钥共用一条分组规则、成员例外、跨窗口版本冲突、改名、移动、删除、重启和撤权隔离。见 `shared-scale2.log`。重复运行时发现批量保存后刷新仍在进行，立即点关闭未响应（`shared-scale3.log`）。已在刷新完成后提示保存成功，处理中禁用关闭按钮。重建内嵌前端后再跑分组全流程和 16 项相关布局均通过，见 `shared-scale4.log`、`shared-layout4.log`。
- `DBSPOKE_TEST_REFRESH` 通过。WSL Debian 中两个 Meilisearch 1.59.0 实例，换址后拒绝旧预览，重新配对后只读新目标已授权字段。旧 SQL 保留原结果且不可执行。见 `shared-refresh2.log`。
- `DBSPOKE_TEST_PERMISSION_RETRY` 通过。工作区快照失败时隐藏编辑操作，恢复后核对读取字段、写入动作和逐次确认未改变。见 `shared-retry2.log`。

初次编译发现重复的 serde 属性。浏览器首轮发现旧入口断言与重试焦点时序问题，后续一次 Chrome 退出超时。原生首轮密钥名、分组选项及快照不可用时的定位断言不匹配，换址夹具首轮缺少指定镜像。修正后按上述范围复跑通过。保留 `shared-workbench.log`、`shared-layout2.log`、`shared-first.log`、`shared-scale.log`、`shared-retry.log`、`shared-refresh.log` 等首轮记录。只读核对本轮 10 个原生隔离工作区，均无测试密钥、凭据和精确授权，HTTP 已关闭。忽略项、正式安装包、托盘、完整外部客户端与跨平台验证未计入本轮。此前格式 2 下的按在线状态授权和独立分组记录仅作历史证据。

### 先前版本记录

2026-12-24 确认动态授权 V3 和 Windows 启动与后台运行 P0、P1，开发期间未调整版本号。结果仅适用于各轮所列的工作树、构建和环境；复跑不覆盖原失败。

- 2026-12-24：[动态授权](#2026-12-24-动态授权开发复验) · [提交前检查](#2026-12-24-提交前验收) · [首次实装](#windows-工作树预演包实装) · [补齐安装器许可后复验](#安装器许可与新包复验) · [托盘与启动](#启动与后台运行实测记录)
- 2026-12-23：[MCP 工作区](#mcp-工作区实际复验记录2026-12-23) · [早期回归及限制](#开发验证及限制)

### 2026-12-24 动态授权开发复验

Windows 11 x64 10.0.26300，Rust/Cargo 1.100.1，`15b97c9` 加工作树改动，隔离临时工作区；SQLite（rusqlite 0.43.0）、DuckDB（duckdb-rs 1.20001.0 bundled）为进程内合成文件，无独立服务端。

- `cargo test --workspace --locked -j 2 --no-fail-fast --message-format short` 默认测试线程：169 通过、0 失败、132 忽略。`target/mcp-v3-workspace2.log`，含当时的 `dynamic_rules` 4 项、本机 HTTP 1 项、stdio 4 项（另 36 项忽略）。核心覆盖原桌面会话在 SQLite 行更新回调中断开后回滚，另一窗口不能接管原审批。未执行的实例、系统凭据库及外部客户端不计通过。
- 前次 `target/mcp-v3-core2.log`：112 通过、1 失败、1 忽略。改名后仅更新组版本仍不能提交；调整夹具要求刷新授权版本并重新预览，上述工作区复验通过。`cargo fmt --all -- --check` 及 `cargo clippy --workspace --all-targets --locked -j 2 --message-format short -- -D warnings` 通过。
- Node 24.21.0：`npm run build`、`npm test`（48 项）、`DBSPOKE_WORKBENCH_ENTRY=app-browser npm run test:workbench` 两个尺寸通过。`target/mcp-v3-browser1.log` 为精确授权预览文案调整前的浏览器夹具，六个 MCP 场景 × 两尺寸 × 两主题，24 项通过。均不替代 Windows 原生窗口或发布验收。
- 增量复验（不与上述工作区计数相加）：`cargo test --locked -p dbspoke-core --test dynamic_rules -j 2 --message-format short` 5/5。新增 `deleted_connection_cannot_reuse_a_selected_id`：删除指定范围的连接后，旧表单不能以原 ID 保存另一文件；新 ID 也不在原范围。链接时有 OpenSSL 调试符号缺失警告 LNK4099。预览调整后 `DBSPOKE_WORKSPACE_LAYOUT=1 DBSPOKE_WORKSPACE_LAYOUT_ONLY=1 DBSPOKE_WORKSPACE_LAYOUT_SKIP_STRESS=1 DBSPOKE_WORKSPACE_STAGES=agent-groups,agent-key,agent,agent-access,agent-preview,agent-drafts npm run test:workbench` 再次通过 24/24。
- Windows 调试版 `cargo build --locked -p dbspoke -j 2 --features tauri/custom-protocol --bins`，指定本机 Playwright 模块，`DBSPOKE_TEST_GLOBAL_WRITE=1 node scripts/verify-windows-workbench.mjs`：隔离工作区中全局禁写初始值、改为逐次确认、三处取消和独立 WebView 重启后状态与版本通过。无测试密钥或精确清单。日志 `target/mcp-v3-global-plsKmQ`。此项不验证跨进程授权。
- 同一调试版，`DBSPOKE_TEST_DESKTOP_PROOF=1 node scripts/verify-windows-workbench.mjs`：Windows 两个独立 WebView 目录、同一隔离工作区。SQLite 测试、保存及选择不签发证明，主动连接后原会话续期、双窗口独立、断开、重新连接更换会话、窗口退出清理通过。仅观察桌面和工作区，不创建密钥，不代表外部 MCP 客户端验收。日志 `target/mcp-v3-proof-1AIxIx`。
- 扩展上述 `dynamic_rules` 后同命令 5/5：SQLite 同路径替换后拒绝旧授权，保存后两把密钥均隔离、旧字段基线清除、显式重新确认后可列出对象；新增字段显式放开、敏感字段仍拒绝、关闭后恢复原基线。日志 `target/mcp-v3-dynamic-BB9t06`。

### 2026-12-24 提交前验收

`15b97c9` 加未提交改动；Windows 11 x64 10.0.26300，WebView2 159.0.4402.78，Rust/Cargo 1.100.1、Node 24.21.0、Python 3.13.15、Playwright 1.65.2。安装前独立夹具，证据目录 `target/rc-check-6Imswi/`。

`RUST_MIN_STACK=16777216`，`cargo test --workspace --locked -j 2 --message-format short --no-fail-fast`。串行追加 `-- --test-threads=1`。下表为每次单独执行的结果，不累加，忽略项不计通过。

| 用例版本 | 默认线程日志 | 串行日志 | 每轮通过 / 失败 / 忽略 |
| --- | --- | --- | --- |
| 拆分前 | `parallel.log` | `rust.log` | 170 / 0 / 132 |
| MySQL、MariaDB 分开测试并增加网络会话检查 | `final-parallel.log` | `final-serial.log` | 170 / 0 / 133 |

- 两版 `cargo fmt --all -- --check`、全目标 Clippy `-D warnings` 通过（`clippy-presence.log`）。vendor Tiberius 有未使用代码，OpenSSL 缺调试符号 LNK4099。另测 Windows 临时凭据轮换撤销、回环超时取消，各 1 项通过（`optional.log`）。
- `npm test` 48 项、`npm run build` 通过。`python -X utf8 -B -m unittest discover -s scripts -p 'test_*.py'` 179 项通过。Windows PowerShell 5.1 首次按本地编码解析脚本失败，给临时副本 `test-windows-session-memory.ps1` 和 `windows-session-memory.ps1` 添加 UTF-8 BOM 后 14 项模拟进程树断言通过，不等同真实内存测量。
- SET-01：`python -X utf8 -B scripts/verify-windows-startup.py target/debug/dbspoke.exe` 20 种启动异常通过（`startup.log`），含只改版本号、当前格式缺结构、未来格式、损坏和占用。另用 `git show v1.0.2:crates/core/src/workspace.sql` 生成格式 1 库，插入一条合成连接，用调试版 MCP 显式传入该库和夹具标识，退出 1、标准输出为空、原文件 139264 字节逐字节不变。
- MCP-02/04、AI-01：按[外部客户端复现](#外部客户端复现)中的变量指定本机 Codex CLI 0.177.3 和 MCP Inspector 2.18.0，`cargo test --locked -p dbspoke --test stdio_workflow external_ -- --ignored --test-threads=1` 两项通过（`clients.log`），覆盖 stdio 与 HTTP，不使用默认客户端配置。原生 MCP 专项另用临时 Inspector Web 完成 HTTP 握手、发现八工具、核对仅授权连接及正常退出（`MCP-current.log`）。
- Windows 原生入口：按上文内嵌前端调试构建，指定 `DBSPOKE_TEST_PLAYWRIGHT`，分别设置以下 `DBSPOKE_TEST_` 后缀为 `1`，执行 `node scripts/verify-windows-workbench.mjs target/debug/dbspoke.exe 1`。`FIRST_USE` 核对策略降级和恢复时精确授权 ID 与内容不变、实际读取受限、撤权后不复活、动态预览不提前生效、模拟与 HTTP 一致、主动连接才能读且断开后拒绝（`FIRST_USE-2.log`）。`DESKTOP_PROOF` 验原会话续期、双窗独立及清理（`DESKTOP_PROOF-2.log`）。
- `GROUP_SCALE` 覆盖 111 个连接的来源、分组增删改、批量预览冲突与重启。`GROUP_READS` 对 10 和 100 两组逐库授权，每把密钥实读 110 个 SQLite 夹具；第一把撤回 7 个后仅 103 个可读，第二把仍可读 110 个（`GROUP_SCALE.log`、`group-reads.log`）。
- `HTTP_WRITE` 首轮恢复策略仍等候重新配对，等待 `.confirm-name` 超时；改验无需配对且已存清单不变。复跑含真实单行增改删、过期、回执丢失不重放、跨会话与换目标隔离通过。另跑 `PERMISSION_RETRY` 和 `HTTP_WRITE` 加 `INFLIGHT`，验证目录重试、两种传输暂停后立即恢复仍拒绝旧请求（同名 `-2.log`）。`node scripts/verify-windows-tray.mjs` 的模拟启动项、隐藏、唤醒、后台 HTTP 和完全退出通过（`TRAY-2.log`），未更改真实启动项。
- 浏览器：`npm run test:workbench` 在 `DBSPOKE_AGENT_LAYOUT=1 DBSPOKE_WORKSPACE_LAYOUT=1 DBSPOKE_WORKSPACE_LIMITS=1` 下完成 125 项布局、授权和内存断言，0 项失败（`full-browser-recheck.log`）。期间修复了连接轮询回调长期保留关闭标签结果的问题；首次独立内存回归受 Chrome 启动超时影响，随后以原弱引用断言和期限复跑通过：16 标签 GC 后 33.85 MiB，全部关闭后 10.11 MiB（`stress2.log`）。
- 原生复验：最新内嵌前端调试版中，首用策略降级、撤权及真实读取（`FIRST_USE-current.log`），系统文件对话框和 CSV 导出（`FILES-current.log`），HTTP/stdio、Inspector Web 与退出（`MCP-current.log`），以及双窗口桌面证明生命周期（`DESKTOP_PROOF-current.log`）均通过。早期 Inspector 与整套浏览器启动失败保留在对应旧日志，后续同范围复验通过。网络库：WSL Debian 命令报 `Wsl/Service/0x8007274c`，未操作 Docker 或业务库，未将既有网络记录算作本轮在线证明。

### Windows 工作树预演包实装

2026-12-24，沿用提交前验收环境。日志和安装路径相对 `target/rc-check-6Imswi/`，包在 `target/release/bundle/nsis/`。**不是标签 v1.0.2 的构建或正式候选**，不生成正式 `.build.json` 或 `.sha256`。仅在无现存安装、同名 Run 项、DBSpoke 进程和应用目录 `v1` 时操作。各专项映射到全新工作区；退出时核对目标、仅移除映射并检查原目录与工作区不变。不得移走已有工作区。

REL-01：按发布工作流锁定的 NSIS 命令构建，复用本机驱动资源，Tauri CLI 2.13.0。首包缺最新前端，资源名比对失败后重建。见 `package-fixed.log`、`verify-fixed.log`。

| 未签名预演包（补充安装器许可前） | SHA-256 |
| --- | --- |
| `DBSpoke_1.0.2_x64-setup.exe`（74,718,181 字节） | `f36055c10c51723704fb6299f94e91ab5cb334d4842ea0a1500c69d8d006a4bf` |
| 桌面 | `c7dec0d47eb8adf207105dd00d33b5618c7343fb813c349518a824173300e420` |
| MCP | `9a2ca75811a30602f1c76216fc019e6c7d88ae00d59cc036d70f7b65792a1e71` |

- 验包通过：5 个 x64 程序、12 个前端资源名、桌面 8 MiB 栈、Go 81 份许可、Oracle 150 个运行库文件、106 份驱动文件及资源、Rust 608 个包版本、MCP 拒开 17 类异常工作区且原件不变。Rust 报告含 Tauri、tray-icon、muda、winreg、windows-sys 的 MIT 许可及 5 条对应版本的 MPL 源码链接；前端 24 个模块与 `package-lock.json` 一致（MIT、ISC 或 Apache-2.0/MIT 双许可）。根 NOTICE 含 CLI 模板 MIT 正文。清单有交集，不相加。
- SET-02：旧模板先于卸载钩子按名称删除其他安装的空 REG_SZ（`nsis-conflict-before-2.log`）。固定上游模板并去掉该删除段后，`nsis-9uphff38/DBSpoke` 简体中文向导通过；核对安装位置、空间、返回再前进及完成页两个独立复选框，复看 `directory2.png` 和 `finish.png`。本机执行工作流的卸载片段，保留非本安装的同名值，再清除夹具（`wizard.log`）。英文界面及不支持语言时的英文回退未实测。
- `installed-live.log`，`nsis-4onlhvo8/DBSpoke`：静默新装，`scripts/verify-package.py <包> --installed-dir <目录> --package-sha256 <上述摘要>` 比对 258 个文件，LICENSE、NOTICE 与根文件一致。实装桌面拒开上节格式 1 库、退出 1 且原文件不变。实装审批专项核对 HTTP 与 stdio 队列、取消、拒绝、逐次及限时批准、双库实际增改删、改权限及换目标后旧请求失效。Inspector Web 2.18.0 通过 HTTP 握手、八工具、字段限制、两把密钥撤权、重开及停服。上述两项退出后无活动密钥、凭据引用、待清理密钥或在线租约。实装专项使用双摘要和 `scripts/verify-windows-workbench.mjs` 对应 `--release-*` 入口，本轮用临时映射驱动，不代表已运行 PowerShell 7 包装脚本。
- `installed-upgrade.log`，`nsis-x9swnynt/DBSpoke`：核对已有 1.0.1 包摘要，安装后预置属于本安装的精确命令，再以 `/S /NS /UPDATE /D=<原路径>` 更新至同一预演包。启动命令保留、安装目录比对通过。按[外部客户端复现](#外部客户端复现)指定安装目录 MCP 与 Skill、Codex CLI 0.177.3 和 Inspector 2.18.0。Release 测试驱动串行 `--include-ignored --exact` 运行 `client_policy_over_stdio`、`enforces_scope_and_revocation_over_stdio`、`restricts_duckdb_structure_over_stdio`、`external_sqlite_clients`，4 项通过。另验[三个独立网络实例](#网络库受限角色与复合主键)。新装与升级两轮最终卸载均清除归属本安装的 Run 命令、恢复原安装元数据、StartupApproved 不变。文件升级不等同于工作区迁移。
- `installed-recheck.log`，`nsis-spa0fjo_/DBSpoke`：首轮文件、MySQL 操作完成后，临时清理脚本查询了尚未发生密钥退役时不存在的 `retired_agent_keys`。改为仅在未签发密钥的场景允许该表不存在，其余清理断言不变。复验 `--release-files`（系统新建、取消、另存与打开，SQL、历史、筛选 CSV、网格撤销与提交）、[MySQL 双入口](#mysql-默认数据库)及独立读回通过。「关于」版本与 MITNC-1.0 一致。`--release-retry` 目录和授权读取失败后重试、`--release-recovery` 中断和丢回执不重放、`--release-group-reads` 双密钥各 110 库实读及例外隔离（103/110）通过。该轮并发专项失败，单独记录。
- 托盘：首轮关闭常显后误在可见窗口请求托盘菜单，测试驱动 `StopIteration`。按手动启动、首次后台提示、隐藏后调用菜单的路径复验，真实 HKCU Run 默认无值，设置页启用后命令与安装路径及 `--autostart` 精确匹配。关闭询问、取消、记住、多开、自动去重、手动唤醒、10 轮退出第二窗口后最小化和托盘恢复、审批入口、后台 HTTP 无凭据返回 401、完全退出停服、显式 `--autostart` 隐藏恢复服务、手动启动可见及关闭服务通过。实测使用原生窗口消息与托盘回调，不代替真实 Windows 登录、系统禁用或 Explorer 重启。浅深色截图见 `target/windows-stress-3f063de6f1e6/`；首轮中断夹具的 HTTP 偏好已通过原隔离工作区界面关闭（`tray-off.log`）。
- MCP-02/04：`installed-recheck.log` 同库双传输均拒绝交付，但仅有一条失败审计；原探针只能证明至少有一个读者，无法判定两个请求是否都进入查询。先从原隔离工作区界面撤销 WriteTest、停服并确认清理（`installed-presence2.log`）。改为同一 Key 的 HTTP、stdio 分读 DemoA、DemoB，暂停前和恢复后须同时观测到两库读锁。`installed-dual.log`，`nsis-zlv4l0uu/DBSpoke`：`--release-concurrency` 两个旧请求均拒绝、逐库各一条失败审计且无行数；两个新请求分别读回各库标记，逐库成功审计各一行。复核两库原记录和两窗口策略冲突、取消与重读通过。原失败记录保留，不认定已确定同库时序的根因。
- `installed-final.log`，`nsis-zss6iaef/DBSpoke`：按[实装专项入口](../development.md#windows-桌面验证)分别核对首次使用及并发。`--release-first-use` 使用订单甲、乙只读样例，验证失败审计、取消与放弃草稿、临时降级保留精确清单、明确撤权后不复活、动态预览不提前生效、模拟与 HTTP 一致、桌面主动连接订单乙后可读 201、断开拒绝及样例字节不变。复制测试仅替换隔离页面的剪贴板接口。另一次全新夹具 `--release-concurrency` 再次通过。PowerShell 5.1 解析原脚本时在诊断哈希表报 `The hash literal was incomplete`，改用子表达式后 UTF-8 解析和两个新增参数检查通过，未运行 PowerShell 7 包装器。
- 收尾：只读核对上述各轮共 15 个格式 2 实装工作区，均无数据库凭据引用、待清理凭据、Agent 密钥及授权、在线租约，HTTP 开关为关；另一个格式 1 工作区与原夹具逐字节一致。无 DBSpoke 进程、测试安装、同名 Run 项或临时 `v1` 映射。此核对只覆盖记录中的实装工作区，不代表已检查系统凭据库中的全部条目。

### 安装器许可与新包复验

2026-12-24，REL-01，环境与证据目录同上。上一轮预演包保留在 `before-notices/`，以下为补齐安装器许可后重新构建的工作树包，不是新发行版本。

| 未签名预演包（补充安装器许可后） | SHA-256 |
| --- | --- |
| `DBSpoke_1.0.2_x64-setup.exe`（74,732,797 字节） | `288c3ed62de3f32f5b77eab998d5d02f721bbc4e716ed473f0fb62b5556bdabf` |
| 桌面 | `46c14be6764ac678e23e2bc6bcd2fe14b9383395f72702349706e28f0d8235c1` |
| MCP | `bf7ad548f60229f8dc810ba11e5e10226c8064dfc39e7be3714532cd1ac1cfea` |

- `package-notices.log`、`audit-notices.log`：程序与资源清单增至 107 份。复验构建产物一致性、5 个 x64 程序、12 个前端资源名、8 MiB 栈、Go 81 份许可、Oracle 150 个运行库文件、Rust 608 个包版本和 17 类异常工作区拒开通过。仍有 Tiberius 未用代码和 OpenSSL LNK4099 警告。
- NSIS 3.13：按[声明](../../scripts/nsis-3.13-NOTICES.txt)下载源码归档，本次 SHA-256 `a8ffe024602d46b6d766f9e1ce30c324ad2a24daeacd3efc2642d436a0c157ac`。核对 `COPYING`（含 LZMA 链接例外）、Modern UI 2 和 NSISdl 许可原文以及 nsis_tauri_utils 0.6.1 的 `LICENSE_MIT`。用 7-Zip 26.03 解包，`$PLUGINSDIR` 中 5 个 DLL 与工具链 `Plugins/x86-unicode` 原件及声明摘要一致，两张 BMP 与项目原件一致。`scripts/verify-package.py` 在 Windows 解包时独立检查该目录，不要求临时文件出现在安装目录。`python-notices.log`：同上 Python 全量命令 181 项通过，包括额外、缺失、同名替换、位图改变、声明被换及声明和 DLL 同时缺项。

- 使用 PowerShell 7 运行 `scripts/driver-bundle-config.ps1`，输出与预演构建的驱动映射按 JSON 比对一致。按工作流命令用 cargo-about 0.9.3 离线重生成 Windows 许可报告，与包内对应输入逐字节一致（`reports-YZJSiglW/rust.html`）；24 个前端模块的版本与 npm 锁文件一致。
- `wizard-notices.log`，`nsis-nl9k3olz/DBSpoke`：新包在中文 Windows 自动显示简体中文，安装路径、返回再前进、空间、独立完成选项及卸载保留非本安装 Run 值通过，复看目录和完成页截图。`installed-notices.log`，`nsis-s99bxiq_/DBSpoke`：按新摘要比对 259 个安装文件。上节的旧库拒开、SQLite 示例文件与 CSV、MySQL 双入口及独立读回、首次授权、审批、Inspector Web、托盘 10 轮、失败重试、回执中断不重放、双库并发及双密钥各读 110 库共 11 项通过。
- `installed-notices-upgrade.log`，`nsis-jc9o1hpz/DBSpoke`：从 1.0.1 更新保留精确 Run，259 个文件比对通过。实装 MCP 与 Skill 的 4 个 Release 用例通过，含 Codex 0.177.3 和 MCP Inspector 2.18.0。另由含在线资格断言的调试测试驱动调用实装 Release MCP，[PostgreSQL 17.11、MySQL 8.4.11、MariaDB 11.4.9](#网络库受限角色与复合主键) 的受限角色、复合主键和在线状态复验通过。三个实例均已退出。两次实装卸载均移除本安装的 Run 命令，原安装元数据恢复，StartupApproved 未变。
- 英文与回退采用独立测试构建，**不代替异语言 Windows 自动选语**。NSIS 3.13 `Source/exehead/Ui.c` 在 `.onInit` 后再次选语。复制生成的 `installer.nsi`，另设输出文件、在 `.onInit` 开头读入测试进程的语言编号。首次直接用构建目录的桌面程序，差异仅为 Tauri 的 `UNK`/`NSS` 标记；改为引用上面新包解出的原桌面程序，`makensis /NOCD /INPUTCHARSET UTF8` 在生成脚本目录编译。`lang-equal-1xgvx29f/language.exe` SHA-256 `8594c54cd8ab7a6c5da594c41555eb091189fbec89f4f8c4f804233fc04825f9`，259 个持久文件与预演包逐字节一致。编译警告 6040 涉及上游旧拼写 `choowHowToInstall`，中英文均已定义优先使用的 `chooseHowToInstall`。
- `wizard-1033.log` 首轮英文界面通过，清理断言发现 Modern UI 2 在安装成功后保存了 `Installer Language=1033`，核实本轮卸载后恢复原 REG_SZ `2052`。`wizard-restore-1033.log`、`wizard-restore-1041.log` 分别对应 `nsis-jnjpro9s`、`nsis-ez4f3cp6`：英语与日语编号均显示英文，核对标题、导航、路径、空间、完成选项、卸载与原安装元数据恢复。两轮欢迎、完成页截图相同，目录页差异限于路径框。未更改系统语言。
- `installed-ps7.log`，`nsis-feah9rrv/DBSpoke`：另装同一预演包，259 项比对通过。用 Windows 资源接口只读加载安装器、实装桌面与卸载程序，每份 16、24、32、48、64 和 256 像素的图标数据均与 `src-tauri/icons/icon.ico` 原件一致。核对官方 ZIP 摘要和微软签名后，用便携 PowerShell 7.7.1 按[实装专项入口](../development.md#windows-桌面验证)运行仓库原脚本，`-CheckSampleFiles`、`-CheckFirstUse`、`-CheckPermissionConcurrency` 各自通过，映射均已移除，默认目录清单和原工作区摘要未变。`memory-pwsh7.log`：原脚本 14 项进程树模拟通过。
- 收尾：只读复核各轮实装记录，28 个格式 2 隔离工作区均无数据库凭据引用、待清理凭据、Agent 密钥及授权或在线租约，HTTP 已关闭；2 个格式 1 库原字节不变。16 处临时安装目录均无已安装程序、MCP 和卸载器，无 DBSpoke 进程、安装项、同名 Run 或 `v1` 映射。复核预演包摘要未变。以上不替代独立 Windows 的[系统场景](../release.md#启动与后台运行)或干净提交构建的候选验收。

### 启动与后台运行实测记录

2026-12-24，Windows 11 x64 10.0.26300，Rust/Cargo 1.100.1，Node 24.21.0，Playwright 1.65.2，Tauri 2.13.0。基线 `15b97c9` 加本工作树变更，版本未调整，不是发行包证据。

- `npm test` 48 项、`npm run build`、`DBSPOKE_WORKBENCH_ENTRY=app-browser npm run test:workbench` 通过。工作台覆盖两种窗口宽度、事务转入后台时取消与确认、托盘退出、回滚失败和运行中导出保护。
- `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --locked -j 2 -- -D warnings` 通过。`cargo test --workspace --locked` 默认并行与 `RUST_MIN_STACK=16777216 cargo test --workspace --locked -j 2 -- --test-threads=1` 串行各 158 通过、132 忽略、0 失败。含启动项冲突、系统禁用、重试、旧偏好、并发启动与独立工作区、托盘只读计数排除过期和版本失效。忽略项不作通过。日志 `target/tray-workspace-parallel-final.log`、`target/tray-workspace-serial.log`、`target/tray-clippy-final.log`。首轮并行编译 E0463 未找到 dbspoke_core；开发期间 Clippy 分块提示、计数 usize 不支持 FromSql 已修正。原始失败日志保留在 `target/tray-workspace.log`、`target/tray-clippy.log`、`target/tray-count.log`。
- 托盘调试：Windows 安装 pywin32，确保 Node 可加载 Playwright 或指定 `DBSPOKE_TEST_PLAYWRIGHT`。依次运行 `npm run build`、`cargo build --locked -p dbspoke --bin dbspoke --features tauri/custom-protocol -j 2`、`node scripts/verify-windows-tray.mjs`。勿与工作区测试交错，后者替换 `target/debug/dbspoke.exe` 曾导致主窗口超时，脚本已检查内嵌资源。每轮使用新 `target/tray-*` 工作区，`startup.run` 和 `startup.disabled` 仅模拟系统状态。
- 首轮过早断言异步开关，改为等待系统回读。两轮在同工作区第二窗口退出后立即最小化，未观察到隐藏，其中一轮末态仍可见且无错误提示。诊断版连续三轮通过（`target/tray-pass-1.log` 至 `-3.log`）。确认窗口可见再最小化时，`target/tray-final.log` 通过，`target/tray-final-recheck.log` 再次超时（`visible []`），该轮未执行 HTTP 与退出检查。浅深主题截图见 `target/tray-1cdKyH/`。覆盖真实窗口和托盘回调、询问和记住、前台多开、后台唤醒、自动去重、审批入口、HTTP 后台拒绝无凭据访问、退出停服、`--autostart` 隐藏恢复与手动启动可见。
- 临时事件追踪连续 12 轮和 10 轮均观察到最小化与隐藏（`target/tray-transition-trace.log`、`target/tray-transition-async.log`），未捕获失败，根因未确认。移除追踪后改查 Windows 原生最小化状态，不依赖 Tauri 分发时重读的客户区为 0×0。`DBSPOKE_TEST_TRAY_ROUNDS=10` 下，限时同步发送和原异步投递（`DBSPOKE_TEST_TRAY_ASYNC=1`）各 10 轮通过。每次只发一条命令，同步方式记录窗口过程返回时的状态，独立检查隐藏和恢复。两组均通过审批入口、HTTP 后台鉴权、退出停服及静默恢复（`target/tray-native-state.log`、`target/tray-native-async.log`）。桌面单测 15 项和严格 Clippy 通过（`target/tray-native-state-tests.log`、`target/tray-state-clippy.log`）。安装包仍须复核原偶发问题。
- REL-01：NSIS 3.13 单独编译卸载宏通过，`target/tray-nsis-a_qf2yf0/compile.log`，该轮未安装或卸载，也未更改真实启动项。后续安装、升级、卸载、真实 Run 值与外部客户端见[工作树预演包实装](#windows-工作树预演包实装)，系统场景见[发布检查](../release.md#启动与后台运行)。

### MCP 工作区实际复验记录（2026-12-23）

Windows 11 Pro for Workstations 10.0.26300 x64，DBSpoke 1.0.1 开发工作树（基线 `d9ecb38`）。桌面专项使用调试程序、WebView2 159.0.4402.78、Node 24.21.0、playwright-core 1.66.1、内嵌 SQLite 3.54.1（rusqlite 0.43.0 / libsqlite3-sys 0.40.0），仅操作隔离工作区、合成文件和一次性测试密钥。按[桌面验证](../development.md#windows-桌面验证)准备本机前端，设置 `DBSPOKE_TEST_LOCAL_UI=1` 并运行 `node scripts/verify-windows-workbench.mjs target/debug/dbspoke.exe 1`。下表各行分别运行，开关均加 `DBSPOKE_TEST_` 前缀；目录为本机 `target/windows-stress-` 后缀，不提交工作区及凭据。

- `cargo test --workspace --locked -j 1 -- --test-threads=1`：148 项通过、0 项失败、132 项默认忽略；作业内存峰值约 6807 MiB。另行运行 `windows_vault_reopen_rotate_and_revoke -- --ignored --test-threads=1`：1 项通过，验证 Windows 凭据库重开、重置和撤销清理。
- `cargo fmt --all -- --check`、`cargo clippy -j 1 --workspace --all-targets --locked -- -D warnings`：通过。Clippy 输出仅包含上游 vendor 的既有警告。
- `npm test`：48/48 通过；`npm run build`：通过。`npm run test:workbench` 基础回归 39 个场景；`DBSPOKE_AGENT_LAYOUT=1` 配合 `DBSPOKE_AGENT_LAYOUT_ONLY=1` 的 500/1000 表、200 字段场景 4 个组合通过。`DBSPOKE_WORKSPACE_LAYOUT=1`、`DBSPOKE_WORKSPACE_LAYOUT_ONLY=1`、`DBSPOKE_WORKSPACE_LAYOUT_SKIP_STRESS=1`、`DBSPOKE_WORKSPACE_LIMITS=1`，`DBSPOKE_WORKSPACE_STAGES` 取 `agent,agent-key,agent-drafts,agent-groups,agent-access,agent-preview,agent-write,agent-write-scope,agent-directory-retry,agent-limits,agent-audit`：两档尺寸 × 双主题共 44 项通过；改为核对高级设置实际位置与折叠后，单独复跑其中 `agent-limits` 四项通过。浏览器用模拟 IPC，不充当桌面证据。

| 开关 | 结果与本地目录 |
| --- | --- |
| `FIRST_USE=1`，另加 `CATALOG_TABLES=500` 复跑 | `dhItpS`、`9lDNL1` 通过。重复复制、拒绝复制后遮挡、暂停恢复、重置后旧密钥返回 401、按名确认、草稿取消与放弃、审计脱敏、撤销。四轮各读取两行，两次跨连接和一次越字段访问均拒绝；500 表可停止并续查。 |
| `MCP=1` | `TOocok` 通过。标题栏及设置入口、端口冲突、双密钥双连接、反查字段范围、HTTP/stdio 配置、策略收紧后放宽不恢复范围、敏感字段排除、模板与重开。 |
| `GLOBAL_WRITE=1`、`PERMISSION_RETRY=1`（分开） | `uP8Fvj`、`2Cn6Jm` 通过。确认前取消不落库、重启版本、目录锁冲突与权限读取失败重试。 |
| `GROUP_SCALE=1` | `TLEsui` 通过。111 连接策略来源、批量例外、并发旧预览、改名冲突及删除分组保留独立设置。 |
| `HTTP_WRITE=1`，另加 `INFLIGHT=1` 单独测在途读取 | `nYoHWQ`、`IqeKde` 通过。HTTP/stdio 拒绝、仅本次、限时、会话、默认允许、单行增删改、提交中断与回执缺失不重放、换址旧请求失效；暂停后立即恢复也拒绝旧结果，新请求成功。 |

**失败与复核**：默认并发 `cargo test --workspace --locked` 编译阶段出现 Windows 1455；仅 `-j 1` 的一次编译因内存压力被停止，5 GiB 限额下 `oracle_workflow` 编译报 E0463。上述通过记录使用 9 GiB 作业内存限额、`RAYON_NUM_THREADS=1` 和单测试线程，不代表默认并发复验通过。首次使用的审计行跨行匹配和拒绝分类、分组未变更文案、长表单滚动容器等旧断言均已修正并复验。

`GROUP_READS=1`（`sOqZsE`）：两把密钥各读取 110 个连接的订单编号，排除七个后 Alpha 可见 103 个，Bravo 仍可见 110 个。清理窗口未在 10 秒内退出，命令失败；只读复核密钥、凭据、授权和待清理凭据均为零。分组和写入专项改为在原窗口撤销密钥并关闭 HTTP，不放宽时限。自动执行检查服务超时，本轮未完成调整后的 `GROUP_READS=1`、`GROUP_SCALE=1` 和写入复跑；表内结果仅对应调整前。后续独立运行见[提交前验收](#2026-12-24-提交前验收)。

未以调试结果替代正式 NSIS 安装包、Codex 与 MCP Inspector 外部客户端或商业数据源实例验收。Windows UI Automation 专项及 `verify-connection-refresh.mjs` 的 Meilisearch / WSL Docker 实例本轮未运行。

### 开发验证及限制

2026-12-23，Windows 11 x64 10.0.26300，WebView2 159.0.4402.72，1.0.0 本地源码。Rust 1.100.1 以 `-j 1` 编译，串行及默认测试线程各 146 通过、131 忽略。MySQL 默认库用例另行通过。前端构建、46 项 Node 测试和 178 项 Python 测试通过。NSIS 调试包完成解包检查与 4 项 stdio 用例。正式安装、卸载及双客户端仍须按[发布检查](../release.md#实装验收)复验。

| 修复 | 已实测 | 仍需区分的情况 |
| --- | --- | --- |
| FIX-01/02 | SQLite 新建选组、重开改名、移动、移出、重启。MySQL 8.4.13 和 Redis、Meilisearch 模拟服务分别在临时工作区用 INSERT 触发器中断保存，核对零残留连接，解除后原表单重试仅一条连接，改名仍保留分组。Rust 另测策略初始化回滚、重复 UUID、过期编辑和分组删除冲突。 | Redis、Meilisearch 仅模拟协议。凭据库写入失败、提交响应丢失和系统凭据残留未逐项注入。 |
| FIX-03 | 两个桌面进程打开同一工作区，使用两个各有 sample 表的 SQLite 文件。在第一窗口展开旧表前由另一个窗口改址，确认旧树失效。重新加载后仅出现新字段和索引。Rust 覆盖请求前及读取中变更。 | 未逐一实测双窗口同时更换 TLS、SSH、密码和删除连接。 |
| FIX-04 | SQLite 3.54.1 / rusqlite 0.43.0，499、500、501、600、1000、2000 列逐档更新和删除，含 NULL、BLOB。末列整数变实数时拒绝提交并回滚前一行，还原后两行成功。 | 宽度边界在驱动接口验证。 |
| FIX-05 | 双进程同时开启、观察者只读、检测、占用和配置保存失败保留原监听、切换后旧端口拒绝连接、关闭、独立工作区、正常退出和强制终止后手动接管。用临时工作区 agent_http 的 UPDATE 触发器模拟落盘失败。 | 未在端口切换瞬间注入在途写入。 |
| FIX-06 | Windows SQLx MySQL 0.9.1 连接 WSL2 Debian 一次性 MySQL 8.4.13，root 无默认库运行 SELECT DATABASE()，临时选库后再次查询及访问不存在的表。核对显示、失败状态、搜索及清空。 | 历史分页、隐私和其他目标格式以自动化为准，未重跑每种远程数据库。 |

标题栏、首页、关于页在浅深主题下的标志与常用 Lucide 图标已通过浏览器和 Windows 调试版检查。浏览器复现可设置 `DBSPOKE_WORKSPACE_LAYOUT=1` 与 `DBSPOKE_WORKSPACE_STAGES=welcome,settings` 后运行 `npm run test:workbench`。
