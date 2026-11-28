#[cfg(windows)]
fn build_tray_rgba_icon() -> Vec<u8> {
    // 32x32 暗夜黑曜石圆角底 + 翡翠绿/亮青双快进箭头 (>>) 极客加速风格（与 exe 图标及 Favicon 统一）
    const SIZE: usize = 32;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];

    let c1: &[(f32, f32)] = &[
        (0.23, 0.25),
        (0.37, 0.25),
        (0.55, 0.50),
        (0.37, 0.75),
        (0.23, 0.75),
        (0.41, 0.50),
    ];
    let c2: &[(f32, f32)] = &[
        (0.49, 0.25),
        (0.63, 0.25),
        (0.81, 0.50),
        (0.63, 0.75),
        (0.49, 0.75),
        (0.67, 0.50),
    ];

    let in_poly = |px: f32, py: f32, poly: &[(f32, f32)]| -> bool {
        let mut inside = false;
        let mut j = poly.len() - 1;
        for i in 0..poly.len() {
            let (xi, yi) = poly[i];
            let (xj, yj) = poly[j];
            if ((yi > py) != (yj > py))
                && (px < (xj - xi) * (py - yi) / (yj - yi + 1e-6) + xi)
            {
                inside = !inside;
            }
            j = i;
        }
        inside
    };

    for y in 0..SIZE {
        for x in 0..SIZE {
            let mut r_acc = 0.0f32;
            let mut g_acc = 0.0f32;
            let mut b_acc = 0.0f32;
            let mut a_acc = 0.0f32;

            for sy in 0..4 {
                for sx in 0..4 {
                    let px = (x as f32 + (sx as f32 + 0.5) * 0.25) / SIZE as f32;
                    let py = (y as f32 + (sy as f32 + 0.5) * 0.25) / SIZE as f32;

                    let cx = (px - 0.5).abs() - 0.24;
                    let cy = (py - 0.5).abs() - 0.24;
                    let dist = cx.max(0.0).hypot(cy.max(0.0)) + cx.max(cy).min(0.0) - 0.22;
                    if dist > 0.0 {
                        continue;
                    }

                    let t = (px * 0.4 + py * 0.6).clamp(0.0, 1.0);
                    let mut r = 11.0 + (30.0 - 11.0) * t;
                    let mut g = 17.0 + (41.0 - 17.0) * t;
                    let mut b = 32.0 + (59.0 - 32.0) * t;

                    if dist > -0.04 {
                        r = 20.0 + 18.0 * px;
                        g = 184.0 + 30.0 * (1.0 - py);
                        b = 166.0 + 50.0 * px;
                    }

                    if in_poly(px, py, c1) {
                        r = 16.0 + 29.0 * py;
                        g = 185.0 + 27.0 * py;
                        b = 129.0 + 62.0 * py;
                    } else if in_poly(px, py, c2) {
                        r = 56.0 + 140.0 * (1.0 - py);
                        g = 220.0 + 28.0 * (1.0 - py);
                        b = 248.0;
                    }

                    r_acc += r;
                    g_acc += g;
                    b_acc += b;
                    a_acc += 255.0;
                }
            }

            let idx = (y * SIZE + x) * 4;
            if a_acc > 0.0 {
                let samples = a_acc / 255.0;
                rgba[idx] = (r_acc / samples).round() as u8;
                rgba[idx + 1] = (g_acc / samples).round() as u8;
                rgba[idx + 2] = (b_acc / samples).round() as u8;
                rgba[idx + 3] = (a_acc / 16.0).round() as u8;
            }
        }
    }
    rgba
}

#[cfg(windows)]
pub fn spawn_tray_thread(ui_url: String, port: u16, api_token: String) {
    use crate::env::runtime::{default_runtime_path, open_in_browser, silent_command};
    use crate::env::state::EnvStateSnapshot;
    use crate::env::watchdog::{default_state_path, restore_snapshot};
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
        let icon = match Icon::from_rgba(build_tray_rgba_icon(), 32, 32) {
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
                    let _ = silent_command("curl.exe")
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
                    let _ = silent_command("curl.exe")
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
