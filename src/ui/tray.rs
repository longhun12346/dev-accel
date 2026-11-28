#[cfg(windows)]
fn build_tray_rgba_icon() -> Vec<u8> {
    // 16x16 圆角深蓝底 + 亮白色闪电加速符号（零外部图片依赖，辨识度清晰）
    let mut rgba = vec![0u8; 16 * 16 * 4];
    let set_px = |buf: &mut [u8], x: usize, y: usize, color: [u8; 4]| {
        let idx = (y * 16 + x) * 4;
        buf[idx..idx + 4].copy_from_slice(&color);
    };

    let bg = [0x0ea, 0x5e, 0xe9, 0xff]; // #0ea5e9 天蓝底
    let fg = [0xff, 0xff, 0xff, 0xff]; // 白色闪电

    for y in 0..16 {
        for x in 0..16 {
            // 裁去四个 2x2 圆角
            let corner = !(2..=13).contains(&x) && !(2..=13).contains(&y);
            if !corner {
                set_px(&mut rgba, x, y, bg);
            }
        }
    }

    // 绘制居中闪电符号
    let bolt: &[(usize, usize)] = &[
        (9, 2), (8, 3), (9, 3), (7, 4), (8, 4), (6, 5), (7, 5), (5, 6), (6, 6),
        (5, 7), (6, 7), (7, 7), (8, 7), (9, 7), (10, 7),
        (8, 8), (9, 8), (10, 8),
        (8, 9), (9, 9), (7, 10), (8, 10), (7, 11), (8, 11), (6, 12), (7, 12), (6, 13),
    ];
    for &(x, y) in bolt {
        set_px(&mut rgba, x, y, fg);
    }
    rgba
}

#[cfg(windows)]
pub fn spawn_tray_thread(ui_url: String, port: u16, api_token: String) {
    use crate::env::runtime::default_runtime_path;
    use crate::env::state::EnvStateSnapshot;
    use crate::env::watchdog::{default_state_path, restore_snapshot};
    use std::process::Command;
    use tracing::{info, warn};
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, TrayIconBuilder, TrayIconEvent};
    use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, TranslateMessage, MSG,
    };

    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        }
        let icon = match Icon::from_rgba(build_tray_rgba_icon(), 16, 16) {
            Ok(i) => i,
            Err(e) => {
                warn!(error = %e, "failed to create tray icon image");
                return;
            }
        };

        let menu = Menu::new();
        let item_status = MenuItem::new(format!("dev-accel 运行中 (127.0.0.1:{port})"), false, None);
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
                } else if ev.id == probe_id {
                    let _ = Command::new("curl.exe")
                        .args([
                            "-s",
                            "-X",
                            "POST",
                            "-H",
                            &format!("X-Dev-Accel-Token: {api_token}"),
                            &format!("http://127.0.0.1:{port}/api/probe"),
                        ])
                        .spawn();
                } else if ev.id == restore_id {
                    let _ = Command::new("curl.exe")
                        .args([
                            "-s",
                            "-X",
                            "POST",
                            "-H",
                            &format!("X-Dev-Accel-Token: {api_token}"),
                            &format!("http://127.0.0.1:{port}/api/env/restore"),
                        ])
                        .spawn();
                } else if ev.id == quit_id {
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
pub fn spawn_tray_thread(_ui_url: String, _port: u16, _api_token: String) {}
