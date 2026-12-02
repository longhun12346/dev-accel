use crate::core::scheduler::Scheduler;
use crate::env::manager::EnvManager;
use std::sync::Arc;

#[cfg(windows)]
pub fn spawn_tray_thread(
    ui_url: String,
    port: u16,
    scheduler: Arc<Scheduler>,
    env_mgr: Arc<EnvManager>,
    rt_handle: tokio::runtime::Handle,
) {
    use crate::env::runtime::{default_runtime_path, open_in_browser};
    use tracing::{info, warn};
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
    use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, TranslateMessage, MSG,
    };

    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        }

        // 直接从 build.rs 嵌入 exe 的 .ico 资源加载托盘图标（单一数据源，零手绘代码）
        let icon = match Icon::from_resource(1, Some((32, 32))) {
            Ok(i) => i,
            Err(e) => {
                warn!(error = %e, "failed to load tray icon from exe resource");
                return;
            }
        };

        let menu = Menu::new();
        let item_status =
            MenuItem::new(format!("dev-accel 运行中 (127.0.0.1:{port})"), false, None);
        let item_open = MenuItem::new("打开 Web 控制台", true, None);
        let item_probe = MenuItem::new("立即重新测速", true, None);
        let item_restore = MenuItem::new("还原系统接管配置", true, None);
        let item_quit = MenuItem::new("安全退出（并还原配置）", true, None);

        let open_id = item_open.id().clone();
        let probe_id = item_probe.id().clone();
        let restore_id = item_restore.id().clone();
        let quit_id = item_quit.id().clone();

        let _ = menu.append(&item_status);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&item_open);
        let _ = menu.append(&item_probe);
        let _ = menu.append(&item_restore);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&item_quit);

        let _tray = match TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip("dev-accel 本地智能加速网关（左键打开控制台）")
            .with_icon(icon)
            .build()
        {
            Ok(t) => {
                info!("Windows system tray icon created");
                t
            }
            Err(e) => {
                warn!(error = %e, "failed to create Windows system tray icon");
                return;
            }
        };

        let ui_for_click = ui_url.clone();
        let tray_rx = TrayIconEvent::receiver();
        std::thread::spawn(move || {
            while let Ok(ev) = tray_rx.recv() {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = ev
                {
                    open_in_browser(&ui_for_click);
                }
            }
        });

        let menu_rx = MenuEvent::receiver();
        std::thread::spawn(move || {
            while let Ok(ev) = menu_rx.recv() {
                if ev.id == open_id {
                    open_in_browser(&ui_url);
                } else if ev.id == probe_id {
                    let s = Arc::clone(&scheduler);
                    rt_handle.spawn(async move {
                        s.probe_all(8).await;
                    });
                } else if ev.id == restore_id {
                    let e = Arc::clone(&env_mgr);
                    rt_handle.spawn(async move {
                        if let Err(err) = e.restore_all().await {
                            warn!(%err, "restore failed");
                        }
                    });
                } else if ev.id == quit_id {
                    if let Err(err) = rt_handle.block_on(env_mgr.restore_on_exit()) {
                        warn!(%err, "restore on exit failed");
                    }
                    let _ = std::fs::remove_file(default_runtime_path());
                    std::process::exit(0);
                }
            }
        });

        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    });
}

#[cfg(target_os = "linux")]
pub fn spawn_tray_thread(
    ui_url: String,
    port: u16,
    scheduler: Arc<Scheduler>,
    env_mgr: Arc<EnvManager>,
    rt_handle: tokio::runtime::Handle,
) {
    super::linux::spawn(ui_url, port, scheduler, env_mgr, rt_handle);
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub fn spawn_tray_thread(
    _ui_url: String,
    _port: u16,
    _scheduler: Arc<Scheduler>,
    _env_mgr: Arc<EnvManager>,
    _rt_handle: tokio::runtime::Handle,
) {
}

#[cfg(target_os = "macos")]
pub fn spawn_tray_thread(
    ui_url: String,
    _port: u16,
    scheduler: Arc<Scheduler>,
    env_mgr: Arc<EnvManager>,
    rt_handle: tokio::runtime::Handle,
) {
    super::macos::ready(ui_url, scheduler, env_mgr, rt_handle);
}
