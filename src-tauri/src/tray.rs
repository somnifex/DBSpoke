//! 仅 Windows 桌面使用。托盘生命周期与窗口可见性在主线程修改。
use crate::{AppState, HttpStatus, wake::Wake};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tauri::{
    AppHandle, Emitter, Manager, WebviewWindow, Wry,
    image::Image,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent},
};

#[derive(Default)]
struct Visibility {
    always: AtomicBool,
    hidden: AtomicBool,
}

struct Items {
    icon: TrayIcon,
    service: MenuItem<Wry>,
    approvals: MenuItem<Wry>,
}

fn create(app: &AppHandle, image: Image<'_>) -> tauri::Result<()> {
    let item = |id, text| MenuItem::with_id(app, id, text, true, None::<&str>);
    let open = item("open", "打开主窗口")?;
    let settings = item("settings", "设置")?;
    let service = item("http", "MCP HTTP · 正在检查")?;
    let approvals = item("approvals", "待确认写入 · 正在检查")?;
    let exit = item("exit", "退出 DBSpoke")?;
    let menu = Menu::with_items(
        app,
        &[
            &open,
            &settings,
            &PredefinedMenuItem::separator(app)?,
            &service,
            &approvals,
            &PredefinedMenuItem::separator(app)?,
            &exit,
        ],
    )?;
    let icon = TrayIconBuilder::with_id("desktop")
        .icon(image)
        .tooltip("DBSpoke")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| {
            let action = event.id().as_ref();
            if matches!(action, "open" | "settings" | "http" | "approvals" | "exit") {
                show(app);
                if action != "open" {
                    let _ = app.emit_to("main", "desktop-action", action);
                }
            }
        })
        .on_tray_icon_event(|icon, event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } | TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                }
            ) {
                show(icon.app_handle());
            }
        })
        .build(app)?;
    app.manage(Items {
        icon,
        service,
        approvals,
    });
    tauri::async_runtime::spawn(monitor(app.clone()));
    Ok(())
}

fn ensure_icon(app: &AppHandle) -> Result<(), String> {
    const FAILURE: &str = "无法显示系统托盘图标，已保留主窗口。请检查 Windows 任务栏后重试。";
    if app.try_state::<Items>().is_none() {
        let image = app.default_window_icon().ok_or(FAILURE)?;
        create(app, image.clone()).map_err(|_| FAILURE)?;
    }
    // Explorer 尚未就绪时，底层构造仍可成功。更新提示会实际检查系统返回值。
    let items = app.state::<Items>();
    items.icon.set_visible(true).map_err(|_| FAILURE)?;
    items
        .icon
        .set_tooltip(Some("DBSpoke"))
        .map_err(|_| FAILURE.into())
}

fn set_hidden(app: &AppHandle, hidden: bool) {
    app.state::<Visibility>()
        .hidden
        .store(hidden, Ordering::Relaxed);
    if let Some(wake) = app.try_state::<Wake>() {
        wake.set_hidden(hidden);
    }
}

fn show(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if window.show().is_err() {
        return;
    }
    if window.is_minimized().unwrap_or(false) {
        let _ = window.unminimize();
    }
    let _ = window.set_focus();
    set_hidden(app, false);
    if !app.state::<Visibility>().always.load(Ordering::Relaxed)
        && let Some(items) = app.try_state::<Items>()
    {
        let _ = items.icon.set_visible(false);
    }
}

pub fn restore(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || show(&handle));
}

#[tauri::command]
pub fn configure_tray(app: AppHandle, always: bool) -> Result<(), String> {
    let state = app.state::<Visibility>();
    state.always.store(always, Ordering::Relaxed);
    if always {
        ensure_icon(&app)?;
    } else if !state.hidden.load(Ordering::Relaxed)
        && let Some(items) = app.try_state::<Items>()
    {
        items
            .icon
            .set_visible(false)
            .map_err(|_| "无法隐藏托盘图标")?;
    }
    Ok(())
}

#[tauri::command]
pub fn background_window(window: WebviewWindow, minimized: bool) -> Result<(), String> {
    let app = window.app_handle();
    if minimized && !window.is_minimized().unwrap_or(false) {
        return Ok(());
    }
    if let Err(error) =
        ensure_icon(app).and_then(|()| window.hide().map_err(|_| "无法隐藏主窗口".into()))
    {
        show(app);
        return Err(error);
    }
    set_hidden(app, true);
    Ok(())
}

#[tauri::command]
pub fn restore_window(app: AppHandle) {
    show(&app);
}

pub fn initialize(app: &AppHandle, automatic: bool) -> bool {
    app.manage(Visibility::default());
    let Ok(snapshot) = app.state::<AppState>().store.preferences() else {
        return false;
    };
    let prefs = snapshot.preferences;
    let silent = automatic && prefs.silent_auto_start;
    app.state::<Visibility>()
        .always
        .store(prefs.always_show_tray_icon, Ordering::Relaxed);
    (silent || prefs.always_show_tray_icon) && ensure_icon(app).is_ok() && silent
}

pub fn attach(window: &WebviewWindow, hidden: bool) {
    let app = window.app_handle().clone();
    set_hidden(&app, hidden);
    window.on_window_event(move |event| {
        // Tauri 在分发时重新读取客户区尺寸，不保证最小化事件的尺寸为 0×0。
        // 只响应原生窗口确实已最小化的尺寸变化，隐藏前仍需再次核实。
        if matches!(event, tauri::WindowEvent::Resized(_))
            && !app.state::<Visibility>().hidden.load(Ordering::Relaxed)
            && app
                .get_webview_window("main")
                .is_some_and(|main| main.is_minimized().unwrap_or(false))
        {
            let _ = app.emit_to("main", "desktop-action", "minimize");
        }
    });
}

fn service_label(status: &HttpStatus) -> &'static str {
    if status.error.is_some() {
        "异常，请检查设置"
    } else if status.running && status.external {
        "运行中（其他窗口）"
    } else if status.running {
        "运行中"
    } else {
        "已关闭"
    }
}

// 不修改原图。右下角的高对比感叹号提示用户打开审批，不包含业务数据。
fn attention(image: &Image<'_>) -> Image<'static> {
    let mut pixels = image.rgba().to_vec();
    let (width, height) = (image.width(), image.height());
    for (index, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = (index as u32 % width) * 32 / width;
        let y = (index as u32 / width) * 32 / height;
        let radius = x.abs_diff(23).pow(2) + y.abs_diff(23).pow(2);
        if radius <= 81 {
            let ink = radius > 56 || ((22..=24).contains(&x) && matches!(y,17..=23|26..=28));
            pixel.copy_from_slice(if ink {
                &[0, 0, 0, 255]
            } else {
                &[255, 255, 255, 255]
            });
        }
    }
    Image::new_owned(pixels, width, height)
}

async fn monitor(app: AppHandle) {
    let mut last = None;
    let mut failures = 0;
    loop {
        let visibility = app.state::<Visibility>();
        if visibility.hidden.load(Ordering::Relaxed) || visibility.always.load(Ordering::Relaxed) {
            let state = app.state::<AppState>();
            let store = state.store.clone();
            let count =
                tauri::async_runtime::spawn_blocking(move || store.pending_agent_write_count())
                    .await
                    .ok()
                    .and_then(Result::ok);
            let status = state.http.lock().await.status(false).await;
            let label = service_label(&status);
            let items = app.state::<Items>();
            let number = match count {
                Some(n) => n.to_string(),
                None => "暂不可用".into(),
            };
            let tip = format!("DBSpoke · MCP HTTP {label} · 待确认写入 {number}");
            if items.icon.set_tooltip(Some(tip)).is_err() {
                failures += 1;
                if failures == 2 && visibility.hidden.load(Ordering::Relaxed) {
                    restore(&app);
                }
            } else {
                failures = 0;
                if last != Some((label, count)) {
                    let _ = items.service.set_text(format!("MCP HTTP · {label}"));
                    let _ = items.approvals.set_text(format!("待确认写入 · {number}"));
                    if let Some(image) = app.default_window_icon() {
                        let icon = if count != Some(0) || status.error.is_some() {
                            attention(image)
                        } else {
                            image.clone()
                        };
                        let _ = items.icon.set_icon(Some(icon));
                    }
                    last = Some((label, count));
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}
