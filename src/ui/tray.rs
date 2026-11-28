#[cfg(windows)]
pub fn spawn_tray_thread(ui_url: String) {
    use crate::env::runtime::default_runtime_path;
    use crate::env::state::EnvStateSnapshot;
    use crate::env::watchdog::{default_state_path, restore_snapshot};
    use std::process::Command;
    use tracing::{info, warn};
    use tray_icon::menu::{Menu, MenuEvent, MenuItem};
    use tray_icon::{Icon, MouseButton, TrayIconBuilder, TrayIconEvent};
    use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, TranslateMessage, MSG,
    };

    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        }
        // 生成一个 16x16 纯色 RGBA 图标（天蓝色 #38bdf8），零外部图片文件依赖
        let mut rgba = Vec::with_capacity(16 * 16 * 4);
        for _ in 0..(16 * 16) {
            rgba.extend_from_slice(&[0x38, 0xbd, 0xf8, 0xff]);
        }
        let icon = match Icon::from_rgba(rgba, 16, 16) {
            Ok(i) => i,
            Err(e) => {
                warn!(error = %e, "failed to create tray icon image");
                return;
            }
        };

        let menu = Menu::new();
        let item_open = MenuItem::new("打开控制台", true, None);
        let item_quit = MenuItem::new("安全退出（并还原系统配置）", true, None);
        let open_id = item_open.id().clone();
        let quit_id = item_quit.id().clone();
        let _ = menu.append(&item_open);
        let _ = menu.append(&item_quit);

        let _tray = match TrayIconBuilder::new()
            .with_menu(Box::new(menu))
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
                    ..
                } = ev
                {
                    let _ = Command::new("cmd")
                        .args(["/C", "start", "", &ui_for_click])
                        .spawn();
                }
            }
        });

        let menu_rx = MenuEvent::receiver();
        std::thread::spawn(move || {
            while let Ok(ev) = menu_rx.recv() {
                if ev.id == open_id {
                    let _ = Command::new("cmd").args(["/C", "start", "", &ui_url]).spawn();
                } else if ev.id == quit_id {
                    // 安全退出前主动还原所有系统接管配置并清理状态文件
                    let state_path = default_state_path();
                    if let Ok(Some(snap)) = EnvStateSnapshot::load_from(&state_path) {
                        restore_snapshot(&snap);
                        let _ = std::fs::remove_file(&state_path);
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

#[cfg(not(windows))]
pub fn spawn_tray_thread(_ui_url: String) {}
