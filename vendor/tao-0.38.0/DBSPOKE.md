# Tao 0.38.0 本地修正

来源为 [crates.io 的 tao 0.38.0](https://static.crates.io/crates/tao/tao-0.38.0.crate)，SHA-256 为 018765afffb658648fbdfa825af8f117ceee0499296811802d8359663932e7b7。保留 Apache-2.0 许可、SPDX 声明、原始清单、README 和跨平台库源码。用于构建的 Cargo.toml 去掉示例目标。没有引入新版本或新依赖。

修改 src/platform_impl/linux/device.rs。按 [Xlib 事件数据契约](https://www.x.org/releases/current/doc/man/man3/XGetEventData.3.xhtml)，只在 XNextEvent 写入后读取事件。XGetEventData 成功后先复制按键值，再调用 XFreeEventData，最后分发按键。未处理的事件和发送失败也不会遗漏释放。适用于使用该线程的 X11 后端。

另修改 src/platform_impl/linux/event_loop.rs。遵循 src/event.rs 的 RedrawRequested 约定，按入队顺序合并同一轮内同一窗口的重复重绘。进入等待前同时检查重绘队列。仅取本轮已有的请求，避免重绘回调产生新请求时在同一轮无限分发。

升级 Tao 时分别核对上游的事件释放与重绘合并，逐项移除已解决的本地补丁。复验 Linux 安装包的输入法、快捷键、键盘操作和十六标签逐键输入，按空闲阶段核对 libXi 经 XNextEvent 的未释放计数。
