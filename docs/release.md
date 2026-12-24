# Windows x64 发布检查

[验收步骤](v1.0/verification.md#按需求验收) · [打包工作流](../.github/workflows/packages.yml)

## 首发范围

V1.0 仅发布 Windows x64 NSIS 安装包。只声明[已验证的来源、版本与操作](v1.0/data-sources.md#当前能力状态)。[待接入来源](v1.0/pending-data-sources.md)单独跟踪。Agent 写入默认关闭，仅提供 SQLite 普通表的单行新增、更新和删除。

以下专项不计入首发验收，也不列为已通过。保留现有跨平台代码及键盘、输入法和性能回归测试。

- macOS、原生 Linux、物理高 DPI、4K 和多屏。
- 新版微软拼音复验、VoiceOver、真人读屏与完整键盘走查。
- 真实远程大库、自然长会话内存上界及 WebKitGTK 千表 P95。
- 真人体验观察、完成率和耗时统计。

## 选择发布提交

- [ ] 核对 [更新日志](../CHANGELOG.md)、[数据源兼容性](v1.0/data-sources.md#兼容性清单)和 [Agent 写入范围](v1.0/mcp-capabilities.md#agent-写入)。正式发布时把未发布项归入实际版本和日期，更新首页的下载入口。
- [ ] 核对 Git 将包含的文件。排除本地配置、凭据、数据库、日志、工作区、构建缓存和安装包。确认品牌素材、第三方源码、锁文件及许可均已纳入版本管理。
- [ ] 在已提交的干净检出上运行[工作区检查](../.github/workflows/packages.yml)。用 Python 3.13 在仓库根目录进行构建前检查。

```powershell
git status --short
$tag = "v$((Get-Content package.json -Raw | ConvertFrom-Json).version)"
python -X utf8 -B scripts/package_set.py --check-source --tag $tag
```

检查会核对提交、工作区、Tauri、Cargo 和 npm 版本，记录七份构建输入。使用同一提交完成打包和验收。打包、实装与双客户端验收须使用同一份候选文件。

## 构建与核对

1. 在已确认的提交上手动创建并推送新标签，运行 `git tag -a $tag -m "DBSpoke $tag"` 和 `git push origin "refs/tags/$tag"`。仅新建的 `v主版本.次版本.修订号` 标签触发构建，标签须与项目版本一致。普通提交和拉取请求不运行 Actions。
2. 工作区检查和 Windows x64 打包并行运行。将唯一的工作流产物 `dbspoke-windows-x64` 解压到空的 `target/downloads` 目录，保留目录结构。
3. 在同一提交的干净检出运行下列命令。将输出同 `target/downloads/target/packages.json` 比较，核对文件名、架构、版本、提交、构建输入、客户端和摘要。

```powershell
python -X utf8 -B scripts/package_set.py target/downloads
```

## 实装验收

工作区检查、打包、静默安装比对、卸载及校验通过后，工作流创建 GitHub Release 草稿。以下验收使用草稿附件，核对通过后由维护者手动公开发布。工作流不会自动公开发行版。

- [ ] 检查安装和卸载图标、版本、安装目录与可用空间。向导跟随系统语言，支持简体中文和英文，默认回退到英文。在安装目录页返回再前进，检查路径、焦点和控件位置。安装成功后确认运行程序与桌面快捷方式可分别选择。
- [ ] 在 Windows x64 安装、启动、重开、卸载。记录系统、WebView2 版本与安装路径。核对连接、历史、授权和凭据引用，检查未知格式被拒绝且原文件保留，登记卸载后状态。
- [ ] 在独立测试环境中分别使用网络库与本地库验证连接、重连、浏览、查询、编辑和 CSV 导出。覆盖 MySQL 留空数据库与指定数据库两条路径。
- [ ] 从安装目录运行 stdio 程序，验证 [Codex 和另一款客户端](v1.0/verification.md#外部客户端复现)。核对随附 Skill、权限限制、撤销和已开放的 SQLite 写入审批。
- [ ] 核对安装目录 `licenses/LICENSE` 和 `licenses/NOTICE` 与源码根目录文件一致，确认「关于」显示 MITNC-1.0。按锁定版本逐项核对传递依赖、原生库、适配器、安装器、字体和图标的来源、许可、分发位置及声明，核对签名状态。按[记录格式](v1.0/verification.md#记录格式)登记结果和限制。

## 发布文件

按实际版本提供 `DBSpoke_<版本>_x64-setup.exe`、同名追加 `.sha256` 与 `.build.json` 的文件。发布说明写明系统要求、主要变化、版本限制与签名状态。下载后可在文件所在目录核对摘要。

```powershell
Get-FileHash -Algorithm SHA256 -LiteralPath .\DBSpoke_1.0.1_x64-setup.exe
```

摘要不一致时停止安装。若包内容发生变化，重新生成记录并复验最终分发文件。
