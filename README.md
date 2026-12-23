<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="public/dbspoke-dark.svg">
    <img src="public/dbspoke-full.svg" alt="" width="82" height="82">
  </picture>
</p>

<h1 align="center">DBSpoke</h1>

<p align="center">多数据源桌面数据库客户端，支持 SQL 查询、表格编辑和本机 MCP 接入。</p>

<p align="center">
  <a href="#快速开始">快速开始</a> ·
  <a href="#数据源">数据源</a> ·
  <a href="docs/mcp.md">MCP 接入</a> ·
  <a href="docs/README.md">文档</a> ·
  <a href="CONTRIBUTING.md">参与贡献</a> ·
  <a href="LICENSE">MITNC-1.0</a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/workbench-dark.png">
  <img src="docs/images/workbench-light.png" alt="在 DBSpoke 中按商品和订单状态汇总 SQLite 示例库的订单数量与金额" width="100%">
</picture>

## 主要功能

- **管理连接**　按分组和环境查找数据库，收藏常用连接，浏览表、视图、字段和索引。
- **编写 SQL**　在多个标签间切换，补全表名和字段，执行选区或脚本，取消查询，查看执行历史。
- **编辑数据**　在可编辑表中批量粘贴、增删行，提交前逐项核对原值和新值，撤销未提交的修改。
- **导出结果**　筛选、排序和隐藏列，按当前视图、选区或原始结果导出 CSV。
- **接入 AI 客户端**　通过本机 MCP 指定哪些连接、表和字段可供读取。Agent 写入默认关闭。

## 快速开始

**Windows x64**　从 [GitHub Releases](https://github.com/somnifex/DBSpoke/releases) 下载以 `x64-setup.exe` 结尾的安装包。安装前可用 [SHA-256](docs/release.md#发布文件) 核对文件。

**从源码运行**　安装 Node.js 24、Rust 1.100.1 和 [Tauri 构建依赖](https://v2.tauri.app/start/prerequisites/) 后，在仓库根目录执行以下命令。

```sh
npm ci
npm run tauri -- dev
```

无需准备数据库服务器。点击首页的「创建示例数据库」，选择新文件并保存连接。按 `Ctrl+Enter` 查看前 20 笔订单，或运行[截图中的汇总查询](docs/workbench.md#示例数据库)。

连接自己的数据库时，点击「新建连接」，选择数据源并测试连接。MySQL 可以留空数据库名称，登录后再选库。

[工作台指南](docs/workbench.md) · [快捷键](docs/workbench.md#快捷键) · [开发环境与可选驱动](docs/development.md)

## 数据源

| 类型 | 常用数据源 | 可用操作示例 |
| --- | --- | --- |
| 关系数据库 | MySQL、MariaDB、PostgreSQL、SQL Server、CockroachDB | 浏览结构、执行 SQL、编辑表数据 |
| 本地文件 | SQLite、DuckDB | 打开数据库文件、查询、导出 |
| 分析与时序 | ClickHouse、Trino、InfluxDB、TDengine | 查询分析数据或时间序列 |
| 文档与键值 | MongoDB、Redis、etcd | 查看文档、扫描键、读取值 |
| 搜索与向量 | OpenSearch、Meilisearch、Qdrant、Milvus | 搜索文档或执行向量查询 |
| 消息队列 | Kafka、RabbitMQ、RocketMQ、Pulsar | 浏览主题或队列、查看消息 |

不同驱动的读写、事务和 MCP 权限各有差异。请按服务端版本查阅[数据源兼容性清单](docs/v1.0/data-sources.md#兼容性清单)和[待接入清单](docs/v1.0/pending-data-sources.md)。

## MCP 与 AI

在「设置 → MCP 与 AI」开启服务并生成密钥。在同一台电脑的客户端选择 Streamable HTTP，填写接入接口和 Bearer 密钥。也可使用 [stdio](docs/mcp.md#stdio-接入)。

新密钥使用全局默认权限，访问具体数据前还需授权对象和字段。例如，可以让助手读取订单编号和状态，同时隐藏客户姓名和电话。多台数据库可以按分组配置，再为个别连接设置例外。

Agent 只能通过已授权的结构化操作写入。目前支持符合条件的 SQLite 普通表单行新增、更新和删除。可逐次确认，MCP 不提供任意 SQL 执行接口。

[配置权限](docs/mcp.md#调整权限) · [写入确认](docs/mcp.md#写入确认) · [Agent Skill](skills/dbspoke-read/SKILL.md)

## 参与项目

DBSpoke 使用 Tauri、Rust、React 和 TypeScript 构建。欢迎[提交问题](https://github.com/somnifex/DBSpoke/issues)、改进文档或参与开发。提交反馈前请移除连接地址、凭据和业务数据。

[贡献指南](CONTRIBUTING.md) · [安全问题](SECURITY.md) · [更新日志](CHANGELOG.md) · [项目结构](docs/README.md#项目结构)

## 许可证

DBSpoke 自有代码和文档采用 [MIT + NO CLAUDE License（MITNC-1.0）](LICENSE)。这是一份源码可用许可证，允许符合条件的用户使用、修改、分发和商用。第 2 条明确排除 Anthropic 及该条所列的相关主体，限制同样适用于再分发和衍生作品。

第三方代码和组件保留各自的许可证。标志和应用图标可随项目源码和安装包分发，品牌和商标权归权利人所有。详见 [NOTICE](NOTICE) 和 [MITNC 上游说明](https://github.com/the-shop/mitnc)。
