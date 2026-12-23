# DBSpoke 文档

[项目首页](../README.md) · [更新日志](../CHANGELOG.md) · [安全问题](../SECURITY.md)

## 使用指南

| 想做什么 | 入口 |
| --- | --- |
| 第一次运行 | [从源码启动](development.md#启动桌面应用) · [用 SQLite 示例库运行查询](workbench.md#示例数据库) |
| 连接与查询 | [新建连接](workbench.md#连接数据库) · [快捷键](workbench.md#快捷键) · [编辑与导出](workbench.md#查询编辑与导出) |
| 选择数据源 | [兼容性清单](v1.0/data-sources.md#兼容性清单) · [待接入清单](v1.0/pending-data-sources.md) |
| 使用外部 AI 客户端 | [HTTP 与 stdio 接入](mcp.md) · [分组和连接权限](mcp.md#调整权限) · [授权写入](mcp.md#写入确认) · [随附 Skill](../skills/dbspoke-read/SKILL.md) |
| 排查问题 | [工作区](workbench.md#工作区问题) · [MCP 常见问题](mcp.md#更多选项与常见问题) · [提交反馈](../CONTRIBUTING.md#报告问题) |

## 开发与发布

- [参与贡献](../CONTRIBUTING.md) · [本地开发与驱动构建](development.md) · [仓库约定](../AGENTS.md)
- [产品需求](v1.0/requirements.md) · [技术架构](v1.0/architecture.md) · [视觉与交互](v1.0/design.md)
- [发布检查](release.md) · [验收与复现](v1.0/verification.md) · [MCP 权限矩阵](v1.0/mcp-capabilities.md)

## 项目结构

| 目录 | 内容 |
| --- | --- |
| [src](../src/) | React 工作台、SQL 编辑器、表格、连接与授权界面 |
| [src-tauri](../src-tauri/) | Tauri 桌面程序、Rust 命令、[stdio MCP 程序](../src-tauri/src/bin/dbspoke-mcp.rs)及打包配置 |
| [crates/core](../crates/core/) | 数据源适配、工作区存储、查询、写入和权限检查 |
| [drivers](../drivers/) | 独立协议驱动及其依赖 |
| [public](../public/) | 品牌资源和随前端分发的许可 |
| [skills](../skills/) | 随应用分发的 Agent Skill |
| [scripts](../scripts/) | 测试、驱动构建、许可生成和安装包检查 |
| [vendor](../vendor/) | 工作区通过 Cargo 引用的第三方源码及补丁 |
| [.github](../.github/) | 工作流、问题与合并请求模板 |
| [docs/v1.0](v1.0/) | 产品规范、能力矩阵与验收指南 |
