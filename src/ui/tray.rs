#[cfg(windows)]
fn build_tray_rgba_icon() -> Vec<u8> {
    // 32x32 抗锯齿渐变圆角徽章（深蓝 -> 亮青）+ 居中锐利闪电加速符号
    const SIZE: usize = 32;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];

    // 闪电多边形顶点（归一化到 32x32 坐标系，居中偏锐利）
    let bolt_poly: &[(f32, f32)] = &[
        (18.5, 5.0),
        (9.5, 17.2),
        (15.5, 17.2),
        (13.2, 27.0),
        (22.5, 14.5),
        (16.5, 14.5),
    ];

    let point_in_poly = |px: f32, py: f32, poly: &[(f32, f32)]| -> bool {
        let mut inside = false;
        let mut j = poly.len() - 1;
        for i in 0..poly.len() {
            let (xi, yi) = poly[i];
            let (xj, yj) = poly[j];
            let intersect = ((yi > py) != (yj > py))
                && (px < (xj - xi) * (py - yi) / (yj - yi + 1e-6) + xi);
            if intersect {
                inside = !inside;
            }
            j = i;
        }
        inside
    };

    // 4x4 超采样抗锯齿
    for y in 0..SIZE {
        for x in 0..SIZE {
            let mut r_acc = 0.0f32;
            let mut g_acc = 0.0f32;
            let mut b_acc = 0.0f32;
            let mut a_acc = 0.0f32;

            for sy in 0..4 {
                for sx in 0..4 {
                    let px = x as f32 + (sx as f32 + 0.5) * 0.25;
                    let py = y as f32 + (sy as f32 + 0.5) * 0.25;

                    // 圆角矩形 SDF（半宽 14.5，圆角半径 7.0）
                    let cx = (px - 16.0).abs() - 7.5;
                    let cy = (py - 16.0).abs() - 7.5;
                    let dist = cx.max(0.0).hypot(cy.max(0.0)) + cx.max(cy).min(0.0) - 7.0;
                    if dist > 0.0 {
                        continue;
                    }

                    // 线性对角渐变：#0f172a (左上) -> #0284c7 (中) -> #38bdf8 (右下)
                    let t = ((px + py) / 64.0).clamp(0.0, 1.0);
                    let mut r = 15.0 + (56.0 - 15.0) * t;
                    let mut g = 35.0 + (189.0 - 35.0) * t;
                    let mut b = 85.0 + (248.0 - 85.0) * t;

                    // 外圈 1px 细腻高光描边
                    if dist > -1.1 {
                        r = (r + 55.0).min(255.0);
                        g = (g + 55.0).min(255.0);
                        b = (b + 40.0).min(255.0);
                    }

                    // 闪电前景（纯白带微暖高光）
                    if point_in_poly(px, py, bolt_poly) {
                        r = 255.0;
                        g = 255.0;
                        b = 255.0;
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
