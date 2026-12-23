# GBase 8s 驱动

驱动进程复用 Rust 原生 SQL 工作台的本机 JSON 行协议。连接凭据经 stdin 传递。SQLI 部分来自 Apache-2.0 的 informix-odbc，固定到 `d57af87288a74bdd7318149bb54c1778ff3faa50`。保留原许可。改动涉及 GBase 8s 的双字节 VARCHAR 长度、DELIMIDENT 设置和无 TLS 构建。 [informix-odbc 源码](https://github.com/simichanga/informix-odbc/tree/d57af87288a74bdd7318149bb54c1778ff3faa50)

JSON 使用 MIT 的 nlohmann/json v3.12.0 单文件头文件。 [nlohmann/json v3.12.0](https://github.com/nlohmann/json/tree/v3.12.0)

驱动移除了上游逐帧十六进制日志，避免记录登录帧中的凭据。
