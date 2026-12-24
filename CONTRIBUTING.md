# 参与 DBSpoke 开发

[本地开发](docs/development.md) · [项目结构](docs/README.md#项目结构) · [仓库约定](AGENTS.md)

## 报告问题

在 [DBSpoke Issues](https://github.com/somnifex/DBSpoke/issues) 中搜索已有问题。新建问题时填写版本或提交号、操作系统、数据源与服务端版本、复现步骤、预期和实际结果。界面问题请附窗口大小、系统缩放和主题。

尽量使用[示例数据库](docs/workbench.md#示例数据库)或最小合成数据。请勿上传真实库文件、工作区、完整连接串、密钥或含业务数据的截图。涉及越权、凭据泄露等问题，请使用[安全反馈渠道](SECURITY.md)。

## 贡献许可

提交前请确认你有权按 [MITNC-1.0](LICENSE) 提供原创贡献。引入第三方代码或素材时，注明来源、版本及许可，保留上游版权和许可声明。

## 提交修改

1. 先阅读相关模块的[需求和验收记录](docs/README.md#开发与发布)。新数据源、权限行为或发布范围的改动，先说明使用场景、影响和替代方案，待讨论确认后实施。
2. 从目标分支创建工作分支。一次提交围绕一个问题，补充对应测试与文档。保持无关文件和锁文件不变。
3. 按改动范围运行检查。在合并请求中说明复现方法、实际结果和未验证项。界面变更附浅色与深色截图。

## 本地检查

在仓库根目录执行。完整环境和按平台复现方法见[本地开发](docs/development.md)。

```sh
npm ci
npm run build
npm test
npm run test:workbench
```

工作台检查使用 Chrome 或 Chromium。可通过 `DBSPOKE_TEST_BROWSER` 指定浏览器程序路径。

```sh
cargo fmt --all -- --check
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

[发行工作流](.github/workflows/packages.yml)只在新建版本标签时运行。工作区检查在 Windows 上串行执行 Rust 测试。复现时使用 `cargo test --workspace --locked -j 2 -- --test-threads=1`，并在结果中注明串行或并行。

- **驱动和写入**　使用独立测试库与测试账号，记录服务端、驱动、系统版本及失败或取消场景。更新[数据源矩阵](docs/v1.0/data-sources.md)。
- **MCP**　检查允许、拒绝、撤销及结果交付前的权限复核。新增写入动作须按[写入矩阵](docs/v1.0/mcp-capabilities.md#agent-写入)逐项验证，工具变化同步更新 [Skill](skills/dbspoke-read/SKILL.md)。
- **依赖和资源**　列明来源、锁定版本、许可及实际随包分发的文件。安装包变更按[发布检查](docs/release.md)验证。
