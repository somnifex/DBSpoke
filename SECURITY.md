# 安全问题反馈

请勿在公开 Issue、讨论区或合并请求中披露未修复的安全问题、真实凭据或业务数据。

如果仓库的 [Security → Advisories](https://github.com/somnifex/DBSpoke/security/advisories) 页面提供 **Report a vulnerability**，请使用该入口私下报告。[GitHub 私密报告说明](https://docs.github.com/en/code-security/security-advisories/guidance-on-reporting-and-writing-information-about-vulnerabilities/privately-reporting-a-security-vulnerability)

若入口尚未启用，请通过项目维护者公开提供的私密联系方式联系。找不到私密渠道时，可在公开 Issue 中只请求开通私密报告，暂不披露细节。

## 报告内容

- 版本或提交号、安装来源、操作系统及受影响的数据源类型。
- 预期权限、实际行为、影响范围，以及使用合成数据复现的最少步骤。
- 涉及 MCP 时注明接入方式、客户端版本、授权级别及是否出现写入确认。请勿附上密钥、完整连接串、工作区文件或数据库备份。

## 密钥或凭据泄露

在「设置 → MCP 与 AI」暂停或撤销受影响的密钥，检查调用记录和权限变更。重置密钥后同步更新客户端。若数据库密码或服务令牌也已泄露，请在对应的数据库或服务端更换凭据。
