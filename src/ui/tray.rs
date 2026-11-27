#[cfg(windows)]
pub fn spawn_tray_thread(ui_url: String) {
    use std::process::Command;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem};
    use tray_icon::{Icon, TrayIconBuilder};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, TranslateMessage, MSG,
    };

    std::thread::spawn(move || {
        // 生成一个 16x16 纯色 RGBA 图标（天蓝色 #38bdf8），零外部图片文件依赖
        let mut rgba = Vec::with_capacity(16 * 16 * 4);
        for _ in 0..(16 * 16) {
            rgba.extend_from_slice(&[0x38, 0xbd, 0xf8, 0xff]);
        }
        let icon = match Icon::from_rgba(rgba, 16, 16) {
            Ok(i) => i,
            Err(_) => return,
        };

        let menu = Menu::new();
        let item_open = MenuItem::new("打开 Web 管理面板", true, None);
        let item_quit = MenuItem::new("安全退出 dev-accel", true, None);
        let open_id = item_open.id().clone();
        let quit_id = item_quit.id().clone();
        let _ = menu.append(&item_open);
        let _ = menu.append(&item_quit);

        let _tray = match TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("dev-accel 本地智能加速网关")
            .with_icon(icon)
            .build()
        {
            Ok(t) => t,
            Err(_) => return,
        };

        let menu_rx = MenuEvent::receiver();
        std::thread::spawn(move || {
            while let Ok(ev) = menu_rx.recv() {
                if ev.id == open_id {
                    let _ = Command::new("cmd").args(["/C", "start", "", &ui_url]).spawn();
                } else if ev.id == quit_id {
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
