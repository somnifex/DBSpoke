# 本地开发

[文档](README.md) · [贡献指南](../CONTRIBUTING.md) · [发布检查](release.md)

## 启动桌面应用

Windows x64 需要 Visual Studio C++ 桌面开发工具、Windows SDK、WebView2、Rust 1.100.1（MSVC）和 Node.js 24。安装 [Tauri 构建依赖](https://v2.tauri.app/start/prerequisites/) 后，在[仓库](https://github.com/somnifex/DBSpoke)根目录运行：

~~~sh
npm ci
npm run tauri -- dev
~~~

## MCP 与可选驱动

若需在本地调试窗口使用 stdio，从仓库根目录另行构建同一目标目录内的 MCP 程序。本机 HTTP 可在桌面设置中开启。使用 Oracle 还需先构建 Thin 驱动。 [Oracle 构建与复现](v1.0/verification.md#oracle-thin)

~~~sh
cargo build -p dbspoke --bin dbspoke-mcp --locked
~~~

调试 openGauss、GaussDB、GBase 8c、Vastbase、Hive、IRIS、Caché、Pulsar 或 RocketMQ 时，使用 Go 1.27.1 和 PowerShell 7 预先构建共用驱动。

~~~powershell
pwsh -File scripts/build-gaussdb.ps1
~~~

脚本按目标平台收集实际链接模块的许可。交叉构建时请将 `target/<GOOS>-<GOARCH>/<profile>/gaussdb/` 中的驱动、`licenses/` 及 `licenses.json` 一起带到目标构建目录。用 `go version -m -json` 比对实际链接的模块、版本与许可清单。

调试 GBase 8s 时，使用 CMake 3.20 或更新版本、支持 C++23 `std::expected` 的编译器和 PowerShell 7 构建 SQLI 驱动。

~~~powershell
pwsh -File scripts/build-gbase8s.ps1
~~~

## 自动化测试

基础命令见[本地检查](../CONTRIBUTING.md#本地检查)。设置 `DBSPOKE_REALTIME=1` 可增加浏览器帧计时。安装包的双客户端联调见[外部客户端复现](v1.0/verification.md#外部客户端复现)。

## 工作台布局检查

运行 `npm run test:workbench` 前按需设置环境变量。浏览器使用模拟 IPC，不能替代桌面验收。

| 环境变量 | 用途 |
| --- | --- |
| `DBSPOKE_WORKSPACE_LAYOUT=1` | 两档尺寸、双主题和多标签。覆盖首页、选源、连接参数、SQL、导出、快速查找、设置、MCP 接入与授权、目录重试和审批。 |
| `DBSPOKE_WORKSPACE_STAGES` | 从[场景清单](../scripts/run-workbench-browser.mjs)选择，用逗号分隔。 |
| `DBSPOKE_WORKSPACE_LIMITS=1` | 在布局检查中增加授权模板、读取限制和调用记录。 |
| `DBSPOKE_WORKSPACE_LAYOUT_ONLY=1` | 跳过基础场景。 |
| `DBSPOKE_AGENT_LAYOUT=1` | 验证 500 或 1,000 张表、200 个字段和 PostgreSQL 跨 Schema 检索失败恢复。 |
| `DBSPOKE_LAYOUT_SCREENSHOTS=1` | 保存截图；`DBSPOKE_LAYOUT_DIR` 指定输出目录。 |

## Windows 桌面验证

工作台测试需要 Playwright。将 `DBSPOKE_TEST_PLAYWRIGHT` 指向本机 Playwright 或 playwright-core 模块目录。脚本在 `target/` 下创建隔离工作区、WebView2 用户目录和测试库。密钥测试使用系统凭据库，结束时从管理界面撤销；中断后保留工作区核对清理结果，不要直接删除目录。

### 调试版

Windows 调试包可运行 `python -X utf8 scripts/verify-windows-startup.py <调试版程序路径>`，需要 pywin32 和 Windows PowerShell 5.1 或 PowerShell 7。脚本在临时目录验证 20 种工作区错误的系统提示、退出状态和原文件保护。调试入口使用专用的隔离路径，请勿传入正式版。

默认使用内嵌前端。若调试程序使用开发地址，先执行 `npm run build`，再在独立终端运行 `npx --no-install vite preview --host 127.0.0.1 --port 1420 --strictPort`。确认端口由本次预览独占后设置 `DBSPOKE_TEST_LOCAL_UI=1`，结束后关闭本次预览。

运行 `node scripts/verify-windows-workbench.mjs <调试版程序路径> 3` 检查三轮多标签操作。下列专项分别运行，不要混用开关。

| 环境变量 | 场景与依赖 |
| --- | --- |
| `DBSPOKE_TEST_MCP=1` | 两把密钥、两个连接的精确授权、跟随、撤销和重开。`DBSPOKE_TEST_INSPECTOR_WEB` 指向 Inspector 2.18.0 的 `clients/web/build/index.js`，可增加 Chrome 图形接入与工具调用。 |
| `DBSPOKE_TEST_FILES=1` | 新建示例库、打开和保存 SQL、导出筛选结果、网格修改和字号。需要 Python 和 pywin32，仅操作本次测试进程的文件窗口。 |
| `DBSPOKE_TEST_FIRST_USE=1` | 首次签发、重复复制、复制失败遮挡、授权、暂停、重置和撤销。页面模拟复制成功和拒绝，不读写系统剪贴板。需要 Python；另设 `DBSPOKE_TEST_CATALOG_TABLES=500` 或 `1000` 验证大目录停止和续查。 |
| `DBSPOKE_TEST_REFRESH=1` | 双窗口换址及旧草稿保护。需要 Python、WSL Debian、Docker 和本地 `getmeili/meilisearch:v1.59.0` 镜像。 |

Windows 的多标签和 MCP 测试还可设置 `DBSPOKE_TEST_UIA=1`，通过系统辅助功能树核对查询终态和授权字段说明。此选项需要在 Visual Studio x64 开发者 PowerShell 中先编译[测试程序](../scripts/verify-windows-uia.cpp)。

~~~powershell
cl.exe /nologo /std:c++17 /EHsc /utf-8 /Fo:target/verify-windows-uia.obj /Fe:target/verify-windows-uia.exe scripts/verify-windows-uia.cpp ole32.lib oleaut32.lib user32.lib
~~~

采集进程内存可设置 `DBSPOKE_PROCESS_MEMORY=1`。设置 `DBSPOKE_HEAP_MARKERS=1` 可核对关闭标签后的合成数据与网格回收。两项均影响计时，默认关闭。

### 实装版

仅在独立测试账户运行。需要 PowerShell 7、Playwright、Python 和 pywin32。确认没有运行中的 DBSpoke，应用数据目录存在且不含 `v1`。**不要移走真实工作区来满足前置条件。** 桌面与 MCP 的 SHA-256 必须取自已核对的同一安装包。脚本建立临时目录映射，核对程序及映射后启动，结束时移除映射并核对原目录。

~~~powershell
pwsh -File scripts/verify-windows-session.ps1 -Program <实装版路径> -ReleaseSha256 <桌面摘要> -ApprovalMcpSha256 <MCP摘要> -Rounds 0 -CheckSampleFiles
~~~

每次只选一个专项：`-CheckSampleFiles` 验证示例库、系统文件、网格和 CSV；替换为 `-CheckFirstUse` 验证首用签发、撤权和动态规则，或 `-CheckPermissionConcurrency` 验证双库并发读取和两窗口策略冲突。

## Debian 开发验证

使用独立测试账号和调试包运行 `python3 scripts/verify-linux-desktop.py <安装版本>`。可选参数及依赖见[桌面测试脚本](../scripts/verify-linux-desktop.py)。该检查不计入 Windows 发布验收。
