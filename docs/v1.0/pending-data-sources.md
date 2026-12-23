# 待接入数据源

以下五个来源、OceanBase Oracle 租户和部分 Custom/DSN 格式暂缓接入。保留现有驱动、能力开关与测试入口，待单独安排。已验证的组合见[数据源矩阵](data-sources.md#当前能力状态)。

## 待安排的五个来源

表中端口和 MCP 状态取自当前注册表。端口可在连接表单修改。结构入口已开启的来源仍须用实际服务验证。所有五项的 Agent 结构化查询均关闭。 [注册表](../../crates/core/src/adapters.rs) · [协议分派](../../crates/core/src/network.rs)

| 来源与连接入口 | 已有实现 | 恢复接入后的首要工作 | MCP 现状 |
| --- | --- | --- | --- |
| KingbaseES `kingbase://`，54321 | SQLx PostgreSQL，支持 PostgreSQL URI 和键值 DSN，已有目录、查询及主键网格分派 | 确定服务端版本及兼容模式，验证认证、Schema 大小写、目录 OID、复合键和只读角色。单独验证同名表替换和分页 | 结构入口已开。查询保留候选实现。[用例](#已有测试入口) |
| GaussDB `gaussdb://`，5432 | 共用 Go 进程的 gaussdb-go 1.0.0-rc1，复用 Gauss 系目录、事务和网格 | 获取适用授权的独立实例，验证认证变体、TLS 身份、Schema、生成列、行锁、冲突回滚及取消。开发者版有用途限制 | 结构和查询关闭 |
| InterSystems Caché `cache://`，1972 | 共用 Go 进程中 `iris` 与 `cache` 分派，支持 JDBC 命名空间。注册表提供 SSH，原生 TLS 关闭 | 以真实 Caché 版本验证旧协议登录、命名空间和 `SQLUser`，覆盖字符集、视图、无 `%ID` 的对象、稳定行标识与事务 | 结构和查询关闭 |
| GoldenDB `goldendb://`，1523 | SQLx MySQL，支持单主机 TCP DSN，沿用 InnoDB 主键网格 | 在实际分布式入口验证认证、节点路由、表引擎识别、主键定位、整批冲突回滚及提交回执丢失 | 结构入口已开，待实测 |
| GBase 8a `gbase8a://`，5258 | SQLx MySQL 候选路径，已有 SQL 更新测试。当前关闭标签事务，网格待补 | 使用有授权的独立实例。此前 8.6.2.43-R7-free 测试夹具在建库前返回 1045，已移除。先核对登录、分布键与 SQL 更新，再确认稳定行标识、网格和逐项写入语义 | 结构入口已开，待实测 |

介质来源、许可条款和既有失败记录见[接入调研](#协议与许可)和[待接入数据源](verification.md#待接入数据源)。同协议产品的测试结果仅供定位共用代码。每个来源独立记录服务端、驱动和平台版本。

## 另行安排的入口

- [ ] **OceanBase Oracle 租户**。MySQL 租户 CE 4.3.5.6 已有实测。Oracle 租户的 `oceanbase+tns://` 入口默认 1521，复用 Oracle Thin，MCP 两项均关闭。后续先核对租户、代理版本及监听方式，再验证实际 TNS 路径。专用 MySQL 握手仍是候选，需核对代理的服务端绑定、事务启动、取消及提交终态。 [租户路线](#协议与许可) · [Oracle 入口](../../crates/core/src/oracle.rs)
- [ ] **Custom/DSN 剩余格式**。按驱动和格式逐项登记。现有 URI、键值、TCP、JDBC、ODBC、ADO.NET、SQLI、TNS 和本地文件格式以已有记录为准。通用 HTTP 地址先选产品。继续复用 Rust 参数解析、默认端口、TLS 和凭据分离，检查冲突参数、未知协议、脱敏和保存后重连。 [格式与实测](verification.md#自定义连接) · [导入解析](../../crates/core/src/network_uri.rs)

## 恢复接入时的开发清单

- [ ] 用户指定来源和批次后，登记版本、部署方式、独立测试库、认证、证书与许可。随包组件应支持开源商用，优先复用当前驱动。测试介质的许可单独核对。
- [ ] 由「新建连接 → 自定义连接」核对默认值与 URI，沿用 Tauri 命令、Rust 连接目标、系统凭据引用及版本检查。已有入口直接补差异。 [表单](../../src/ProfileDialog.tsx) · [桌面命令](../../src-tauri/src/main.rs) · [存储](../../crates/core/src/store.rs)
- [ ] PostgreSQL 和 MySQL 系复用 SQLx，GaussDB 与 Caché 复用 Go 驱动进程。按适配器检查结构、精度、分页、取消、只读、事务和稳定主键，补齐桌面增删改、预览、提交、撤销及 CSV。 [PostgreSQL 网格](../../crates/core/src/postgres_grid.rs) · [MySQL 网格](../../crates/core/src/mysql_grid.rs) · [原生 SQL](../../crates/core/src/native_sql.rs) · [Go 分派](../../drivers/gaussdb/main.go)
- [ ] 依据现有授权契约分别核对结构和只读查询。开放查询前验证对象身份、字段投影、绑定筛选、排序、稳定分页和撤销。权限契约变更按 AGENTS.md 提请审核。 [Rust 鉴权](../../crates/core/src/agent.rs) · [stdio 用例](../../src-tauri/tests/stdio_workflow.rs)
- [ ] 按协议集中执行有夹具的测试，记录失败、修复及受影响的复验项。更新覆盖矩阵、验收记录和本清单。 [记录格式](verification.md#记录格式)

## 已有测试入口

五项共用 `protocol_batch` 的 `relational_batch`。按下表设置独立测试连接 `DBSPOKE_TEST_<来源>_URI` 与 `DBSPOKE_TEST_<来源>_PASSWORD`。测试账号需具备专用库内创建与清理临时表的权限。GaussDB 与 Caché 需要在测试程序旁的 `gaussdb` 目录放置对应平台的共用驱动进程。 [测试实现](../../crates/core/tests/protocol_batch/relational_batch.rs)

| 来源 | 测试名 | 夹具差异 |
| --- | --- | --- |
| `KINGBASE` | `relational_batch::kingbase` | 结构另用 `native_scope_kingbase_over_stdio`，查询另有受限角色候选用例 |
| `GAUSSDB` | `relational_batch::gaussdb` | GaussDB 自身的认证、证书和普通表 |
| `CACHE` | `relational_batch::cache` | Caché 命名空间与 `SQLUser` |
| `GOLDENDB` | `relational_batch::goldendb` | 真实分布式入口及 InnoDB 表 |
| `GBASE8A` | `relational_batch::gbase8a` | 现有用例覆盖 SQL 更新，网格与事务另行评估 |

按实际准备好的夹具选取完整测试名。

```sh
cargo test -p dbspoke-core --locked --test protocol_batch -- --ignored --exact relational_batch::kingbase relational_batch::gaussdb relational_batch::cache relational_batch::goldendb relational_batch::gbase8a --test-threads=2
```

## 协议与许可

| 来源 | 接入限制 |
| --- | --- |
| GBase 8a | [官方介质](https://www.gbase.cn/download/gbase-8a?category=INSTALL_PACKAGE)须先确认试用条件或取得适用授权。 |
| GaussDB | 官方混合云开发者版 10.0.0，提供 Ubuntu x86 等包。下载即视为接受声明，限个人学习、适配验证或测试，禁止直接和间接商业及营利用途。仅作用户同意后的隔离适配验证候选。项目分发使用 gaussdb-go。 [下载说明](https://www.huaweicloud.com/product/gaussdb/download.html) · [服务声明](https://www.huaweicloud.com/declaration/gaussdb-developer.html) |
| KingbaseES | 从[金仓下载中心](https://www.kingbase.com.cn/download.html)核对安装包、镜像和验证信息。 |
| OceanBase Oracle 租户 | 已接入显式的 TNS 连接方式，复用 python-oracledb Thin 与 Oracle 方言，真实租户及 MCP 待验收。专用 MySQL 握手候选为 Apache-2.0 Go 连接器 v0.4.2。源码的普通 QueryContext 和 ExecContext 使用客户端插值，显式 PrepareContext 走服务端预编译。连接器示例注明部分 OBProxy 版本不支持 COM_STMT_EXECUTE。BeginTx 拒绝只读事务选项，且源码只更新客户端事务状态。接入前须在目标代理和租户测试服务端绑定、事务启动及终态。 [GoNavi 租户路由](https://github.com/Syngnat/GoNavi/blob/v1.2.5/internal/db/oceanbase_impl_connect.go) · [连接器](https://github.com/helingjun/obconnector-go/tree/v0.4.2) |
