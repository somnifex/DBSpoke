# 本地开发

[文档](README.md) · [贡献指南](../CONTRIBUTING.md) · [发布检查](release.md)

## 启动桌面应用

Windows x64 需要 Visual Studio C++ 桌面开发工具、Windows SDK、WebView2 和 Rust MSVC 工具链。以下版本与工作区检查保持一致。

安装 Node.js 24、Rust 1.100.1 以及 Tauri 对应平台的构建依赖。已有源码时，在仓库根目录执行以下命令启动桌面窗口。仓库地址为 [somnifex/DBSpoke](https://github.com/somnifex/DBSpoke)。 [Tauri 环境配置](https://v2.tauri.app/start/prerequisites/)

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

设置 `DBSPOKE_WORKSPACE_LAYOUT=1` 可增加两档尺寸、双主题和多标签检查，覆盖首页、选源、连接参数、SQL、导出、快速查找、常规设置，以及 MCP 接入、密钥、分组策略、授权预览、目录重试和写入审批等场景。按[场景清单](../scripts/run-workbench-browser.mjs)设置 `DBSPOKE_WORKSPACE_STAGES`，用逗号分隔场景名。另设 `DBSPOKE_WORKSPACE_LIMITS=1` 检查授权模板、读取限制与调用记录。`DBSPOKE_WORKSPACE_LAYOUT_ONLY=1` 可跳过基础场景。`DBSPOKE_AGENT_LAYOUT=1` 另测 500 或 1,000 张表、200 个字段及 PostgreSQL 跨 Schema 检索失败恢复。开启 `DBSPOKE_LAYOUT_SCREENSHOTS=1` 后，可用 `DBSPOKE_LAYOUT_DIR` 指定截图目录。

## Windows 桌面验证

Windows 调试包可运行 `python -X utf8 scripts/verify-windows-startup.py <调试版程序路径>`，需要 pywin32 和 PowerShell 7。脚本在临时目录验证六种工作区错误的系统提示、退出状态和原文件保护。Windows 原生工作台测试使用调试版专用的隔离路径，请勿传入正式版。

将 `DBSPOKE_TEST_PLAYWRIGHT` 指向本机 Playwright 或 playwright-core 模块目录。默认使用内嵌前端的调试程序。若调试程序使用项目开发地址，先运行 `npm run build`，在独立终端运行 `npx --no-install vite preview --host 127.0.0.1 --port 1420 --strictPort`，确认端口由本次预览独占，再为测试命令设置 `DBSPOKE_TEST_LOCAL_UI=1`，结束后关闭本次预览。脚本在 `target/` 下创建隔离工作区、WebView2 用户目录及测试库。密钥测试使用系统凭据库，完成后从管理界面撤销；若中断，保留本次工作区核对清理结果，不要直接删除目录。

运行 `node scripts/verify-windows-workbench.mjs <调试版程序路径> 3` 默认检查三轮多标签操作。设置 `DBSPOKE_TEST_MCP=1` 可独立检查两个密钥在两个连接上的精准授权、跟随、撤销和重开。将 `DBSPOKE_TEST_INSPECTOR_WEB` 指向 Inspector 2.18.0 的 `clients/web/build/index.js` 可增加 Chrome 图形接入与工具调用。单独设置 `DBSPOKE_TEST_FILES=1` 时，脚本会在新目录内创建示例库，实际打开和保存 SQL、导出筛选结果、核对网格修改及字号。此模式另需 Python 及 pywin32，只操作本次测试进程的系统文件窗口。

单独设置 `DBSPOKE_TEST_FIRST_USE=1` 可验证首次签发、重复复制、复制失败时的密钥遮挡、授权、暂停、重置与撤销。此检查在独立测试窗口内模拟剪贴板成功和拒绝，不读写系统剪贴板。可再设置 `DBSPOKE_TEST_CATALOG_TABLES=500` 或 `1000`，在本次样例上验证大目录停止和续查。设置 `DBSPOKE_TEST_REFRESH=1` 可验证双窗口换址和旧草稿保护。这两种模式都需 Python，后者还需 WSL Debian、Docker 和本地 `getmeili/meilisearch:v1.59.0` 镜像。请分别使用上述 Windows 调试版测试命令。

Windows 的多标签和 MCP 测试还可设置 `DBSPOKE_TEST_UIA=1`，通过系统辅助功能树核对查询终态和授权字段说明。此选项需要在 Visual Studio x64 开发者 PowerShell 中先编译[测试程序](../scripts/verify-windows-uia.cpp)。

~~~powershell
cl.exe /nologo /std:c++17 /EHsc /utf-8 /Fo:target/verify-windows-uia.obj /Fe:target/verify-windows-uia.exe scripts/verify-windows-uia.cpp ole32.lib oleaut32.lib user32.lib
~~~

采集进程内存可设置 `DBSPOKE_PROCESS_MEMORY=1`。设置 `DBSPOKE_HEAP_MARKERS=1` 可核对关闭标签后的合成数据与网格回收。两项均影响计时，默认关闭。

## Debian 开发验证

使用独立测试账号和调试包运行 `python3 scripts/verify-linux-desktop.py <安装版本>`。可选参数及依赖见[桌面测试脚本](../scripts/verify-linux-desktop.py)。该检查不计入 Windows 发布验收。
