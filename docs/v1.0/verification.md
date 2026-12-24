# V1.0 验收与复现

[按需求验收](#按需求验收) · [数据源验证](#数据源验证) · [外部客户端](#外部客户端复现) · [发布检查](../release.md) · [记录格式](#记录格式)

## MCP 工作区实施与验收

1. MCP-04：先验证凭据库保存、重复复制、重置失败回滚、暂停、撤销和并发变更。使用隔离工作区和测试密钥。
2. UI-03、MCP-01/03/06/07：从标题栏和设置进入，创建两把密钥，按密钥与按连接反查，切换后不得串用；区分服务、认证和授权。核对原查询标签不丢失。
3. MCP-05/08/09：单连接、跨连接选择、对象三态、字段范围、按名称确认、取消和过期预览、审批与脱敏记录。覆盖 1280×820、740×480、深浅主题与键盘；宽窗检查高级设置右栏不挤压对象/字段选择，窄窗检查折叠后模板、限制与撤销草稿均可操作。实装按[外部客户端复现](#外部客户端复现)另验。

## MCP 工作区实际复验记录（2026-12-23）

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

`GROUP_READS=1`（`sOqZsE`）：两把密钥各读取 110 个连接的订单编号；禁止七个例外后 Alpha 可见 103 个，Bravo 仍为 110 个。清理窗口未在 10 秒内正常退出，命令失败；只读复核密钥、凭据、授权和待清理凭据均为零。分组和写入专项现改为在原窗口撤销密钥并关闭 HTTP 服务，不放宽退出时限。自动执行检查服务超时，最后一次清理调整未能运行，需复跑 `GROUP_READS=1`、`GROUP_SCALE=1` 和写入专项；表内通过记录对应调整前的运行。

未以调试结果替代正式 NSIS 安装包、Codex 与 MCP Inspector 外部客户端或商业数据源实例验收。Windows UI Automation 专项及 `verify-connection-refresh.mjs` 的 Meilisearch / WSL Docker 实例本轮未运行。

## 按需求验收

从[本地开发](../development.md)准备环境并按[贡献指南](../../CONTRIBUTING.md#本地检查)执行自动化测试。用隔离的工作区、独立测试凭据和可重建的数据库。记录串行与并行参数、跳过用例与失败现场。重试结果单独登记。

| [需求编号](requirements.md#功能约定与验收) | 操作与通过条件 |
| --- | --- |
| CON-01/02、CAT-01 | 从新建连接开始，分别验证文件、网络、URI 和凭据错误。测试时可留空名称。保存、重启、重连后核对分组、默认库、对象树、字段与索引，检查导出配置脱敏。 |
| QRY-01/02、GRID-01 | 分别执行选区、当前语句和脚本。切换标签、取消并检查部分结果、历史目标和隐私开关。核对 NULL、二进制、大字段、分页和 CSV 范围。 |
| GRID-02/03 | 用独立会话核对新增、编辑、粘贴、撤销、删除、提交和回滚。模拟并发冲突、权限撤销、回执丢失。结果未知时保留原目标并禁止自动重试。 |
| SET-01、UI-01 至 UI-04 | 切换主题、重启、缩窄窗口。检查标题栏、首页和关于页标志，键盘焦点、输入法选词、长表单编辑和新增行的滚动位置。设置搜索与切换保留草稿。 |
| SRC-01 | 按下方分类和实测版本验证真实实例，各项读写、事务和限制分别登记。 |
| MCP-01 至 MCP-09、AI-01 | 从桌面签发密钥，验证 HTTP、stdio、三级授权、确认和撤销。核对安装目录中的 Skill 与实际工具。 |
| REL-01 | 以同一份正式 NSIS 安装包完成安装、主流程、双客户端、许可与卸载检查。 |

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

#### MySQL 默认数据库

MySQL Community Server 8.4.13（Debian WSL2 上的隔离 Docker 容器），Windows 客户端使用 SQLx MySQL 0.9.1。准备独立空库 `dbspoke_ui`，仅映射回环端口，`DBSPOKE_TEST_MYSQL_URI` 使用 `mysql://root@127.0.0.1:<端口>/?ssl-mode=DISABLED`，密码由临时环境变量 `DBSPOKE_TEST_MYSQL_PASSWORD` 传入。执行 `cargo test -p dbspoke-core --test network_workflow --locked --offline -j 1 mysql_server_login_and_database_selection -- --ignored --exact`。该用例会创建表，只用于一次性夹具。手动指定不使用 TLS 仅用于此次本机测试，产品默认 TLS 策略不变。root 无默认库保存和重新读取、`SELECT DATABASE()` 返回 NULL、列库、未选库不枚举表、选库建表、字段与索引、网格新增和回读、固定库拒绝切换均通过。仅获测试库权限的普通账号 appuser 也通过相同流程。未扩大 Agent 对象授权。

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
4. 分别测试新 Key、分组和连接的策略复制、独立修改、跟随与恢复。只读、禁止和批量排除先检查差异再保存。以两把 Key 对同一组配置例外，逐库对比可见范围，确认互不影响。
5. 用可丢弃的 SQLite 副本[逐项验证单行写入](mcp-capabilities.md#sqlite-逐动作核对)，覆盖全局禁写、每次确认、拒绝、过期、会话结束、撤权和免确认。通过独立连接核对真实行数，结果未知时先查原请求。再验证本机 HTTP 和 stdio 的授权范围一致。

## 开发验证及限制

2026-12-23，Windows 11 x64 10.0.26300，WebView2 159.0.4402.72，1.0.0 本地源码。Rust 1.100.1 以 `-j 1` 编译，串行及默认测试线程各 146 通过、131 忽略。MySQL 默认库用例另行通过。前端构建、46 项 Node 测试和 178 项 Python 测试通过。NSIS 调试包完成解包检查与 4 项 stdio 用例。正式安装、卸载及双客户端仍须按[发布检查](../release.md#实装验收)复验。

| 修复 | 已实测 | 仍需区分的情况 |
| --- | --- | --- |
| FIX-01/02 | SQLite 新建选组、重开改名、移动、移出、重启。MySQL 8.4.13 和 Redis、Meilisearch 模拟服务分别在临时工作区用 INSERT 触发器中断保存，核对零残留连接，解除后原表单重试仅一条连接，改名仍保留分组。Rust 另测策略初始化回滚、重复 UUID、过期编辑和分组删除冲突。 | Redis、Meilisearch 仅模拟协议。凭据库写入失败、提交响应丢失和系统凭据残留未逐项注入。 |
| FIX-03 | 两个桌面进程打开同一工作区，使用两个各有 sample 表的 SQLite 文件。在第一窗口展开旧表前由另一个窗口改址，确认旧树失效。重新加载后仅出现新字段和索引。Rust 覆盖请求前及读取中变更。 | 未逐一实测双窗口同时更换 TLS、SSH、密码和删除连接。 |
| FIX-04 | SQLite 3.54.1 / rusqlite 0.43.0，499、500、501、600、1000、2000 列逐档更新和删除，含 NULL、BLOB。末列整数变实数时拒绝提交并回滚前一行，还原后两行成功。 | 宽度边界在驱动接口验证。 |
| FIX-05 | 双进程同时开启、观察者只读、检测、占用和配置保存失败保留原监听、切换后旧端口拒绝连接、关闭、独立工作区、正常退出和强制终止后手动接管。用临时工作区 agent_http 的 UPDATE 触发器模拟落盘失败。 | 未在端口切换瞬间注入在途写入。 |
| FIX-06 | Windows SQLx MySQL 0.9.1 连接 WSL2 Debian 一次性 MySQL 8.4.13，root 无默认库运行 SELECT DATABASE()，临时选库后再次查询及访问不存在的表。核对显示、失败状态、搜索及清空。 | 历史分页、隐私和其他目标格式以自动化为准，未重跑每种远程数据库。 |

标题栏、首页、关于页在浅深主题下的标志与常用 Lucide 图标已通过浏览器和 Windows 调试版检查。浏览器复现可设置 `DBSPOKE_WORKSPACE_LAYOUT=1` 与 `DBSPOKE_WORKSPACE_STAGES=welcome,settings` 后运行 `npm run test:workbench`。

### 回归场景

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
