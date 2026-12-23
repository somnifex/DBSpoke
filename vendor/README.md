# SQL 驱动源码补丁

Cargo 使用本目录的本地补丁。源码来自以下 crates.io 发布归档，保留了随归档提供的许可证及第三方声明。

| 发布归档 | SHA-256 | 补丁 |
| --- | --- | --- |
| sqlx-postgres 0.9.1 | b0e9e02f764a1fe640eeefc8eb33eeddd274204654ec9f2db8ff851a1dee2364 | 在单个完成事件上保留简单查询的 RowDescription。`PgConnection::connect_on` 在已连接的套接字上执行 TLS 和原有启动过程。 |
| sqlx-mysql 0.9.1 | 19eeb93b96eb10a3a59dfb436f3daf87d2fc41168ed9e9dc153ec8257dd6a761 | 在结果集完成事件上保留列定义。Doris 连接显式启用 10 字节 PREPARE_OK 兼容，缺失的 warning count 视为零，其他连接仍要求标准 12 字节包。`MySqlConnectOptions::connect_on` 通过 `establish_on` 在已连接的套接字上握手，复用原会话初始化。 |
| tiberius 0.13.0 | e07324791de2bdaed058af4aa433a0b5ec5c0beac407a9797419c19805df2415 | 增加 TDS SQL Batch 完成事件，区分有效零计数和无行数。 |
| tin-sqlx-dameng 0.1.1 | f8147bd0c63d3d164da7162ae895053022269d65a175389ecc1de6f39ab74df6 | 按 PREPARE 和 EXECUTE 应答头解码列及行，通过 FETCH 续读至应用行数上限。保留空结果列与 DML 行数。 |
| sqlx-postgres 0.9.1 | b0e9e02f764a1fe640eeefc8eb33eeddd274204654ec9f2db8ff851a1dee2364 | 增加默认关闭的 HighGo SM3 认证方法 13，仅 HighGo 适配器启用。摘要算法参照 GoNavi v1.2.5 的 highgo-pq/sm3.go 和 conn.go，通过 RustCrypto sm3 crate 0.5.0 实现。 |

驱动升级时用同批 SQL 复验零行结果、零影响行数、混合批次顺序，以及后续错误前已完成的结果。 [复现步骤](../docs/v1.0/verification.md#sql-结果列与影响行数)

Doris 3.0.8 的原始 COM_STMT_PREPARE 探针返回 10 字节成功包，包含 statement ID、列数、参数数及 reserved 字节。补丁通过 MySqlConnectOptions::doris_prepare 显式启用，仅由 DBSpoke 的 Doris 适配器设置。COM_STMT_EXECUTE 继续使用二进制参数绑定及结果协议。协议单测覆盖受限兼容和标准 warning count，实际查询通过独立 stdio 用例复验。 [验收记录](../docs/v1.0/verification.md#兼容关系库联调)

HighGo SM3 认证只在 DBSpoke 的 HighGo 驱动选项中开启，不改变标准 PostgreSQL 默认行为。认证挑战必须包含四字节随机盐。密码应答按 sm3 前缀加上 hex(SM3(hex(SM3(password || username)) || salt)) 编码并以 NUL 终止。SQLx 单元测试覆盖上游固定向量、盐长度错误及默认关闭行为。Windows x64 已通过 HighGo 6.0.1 的 MD5 与 SM3 真实实例联调。 [验收记录](../docs/v1.0/verification.md#highgo-sm3-认证)

两处 `connect_on` 保留原主机名供 TLS 验证。DBSpoke 只在选定的 TCP 连接上进行一次协议握手。升级 SQLx 时同时复跑双栈握手拒绝、私有 CA、SSH 转发及会话初始化用例。 [双栈复验](../docs/v1.0/verification.md#双栈连接与调试包-0114)
