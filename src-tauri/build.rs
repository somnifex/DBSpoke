fn main() {
    // WebView2 调用系统文件对话框时可能耗尽默认 1 MiB 主线程栈。
    // Tokio 线程的栈设置不影响 Windows 入口线程。这里只增加地址空间预留。
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg-bin=dbspoke=/STACK:8388608");
    }
    tauri_build::build();
}
