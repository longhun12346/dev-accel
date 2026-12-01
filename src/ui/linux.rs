use crate::{
    core::scheduler::Scheduler,
    env::{manager::EnvManager, runtime::open_in_browser},
};
use std::sync::Arc;
use tracing::{info, warn};
use tray_icon::{
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
    Icon, TrayIconBuilder,
};

pub fn spawn(
    ui_url: String,
    port: u16,
    scheduler: Arc<Scheduler>,
    env_mgr: Arc<EnvManager>,
    rt_handle: tokio::runtime::Handle,
) {
    std::thread::spawn(move || {
        if let Err(error) = gtk::init() {
            warn!(%error, "GTK unavailable; Linux tray is disabled");
            return;
        }

        let icon = match image::load_from_memory_with_format(
            include_bytes!("../../assets/icon.ico"),
            image::ImageFormat::Ico,
        ) {
            Ok(image) => {
                let image = image.into_rgba8();
                let (width, height) = image.dimensions();
                match Icon::from_rgba(image.into_raw(), width, height) {
                    Ok(icon) => icon,
                    Err(error) => {
                        warn!(%error, "failed to decode tray icon");
                        return;
                    }
                }
            }
            Err(error) => {
                warn!(%error, "failed to load tray icon");
                return;
            }
        };

        let menu = Menu::new();
        let status = MenuItem::new(format!("dev-accel 运行中 (127.0.0.1:{port})"), false, None);
        let open = MenuItem::new("打开 Web 控制台", true, None);
        let probe = MenuItem::new("立即重新测速", true, None);
        let restore = MenuItem::new("还原系统接管配置", true, None);
        let quit = MenuItem::new("安全退出（并还原配置）", true, None);
        let ids = [
            open.id().clone(),
            probe.id().clone(),
            restore.id().clone(),
            quit.id().clone(),
        ];
        let _ = menu.append(&status);
        let separator = PredefinedMenuItem::separator();
        let _ = menu.append(&separator);
        let _ = menu.append(&open);
        let _ = menu.append(&probe);
        let _ = menu.append(&restore);
        let _ = menu.append(&quit);
        let tray = match TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_icon(icon)
            .with_tooltip("dev-accel")
            .build()
        {
            Ok(tray) => tray,
            Err(error) => {
                warn!(%error, "failed to create Linux tray icon");
                return;
            }
        };
        info!("Linux system tray icon created");
        let menu_rx = MenuEvent::receiver();
        let ui_url_for_events = ui_url.clone();
        let scheduler_for_events = Arc::clone(&scheduler);
        let env_mgr_for_events = Arc::clone(&env_mgr);
        std::thread::spawn(move || {
            while let Ok(event) = menu_rx.recv() {
                if event.id == ids[0] {
                    open_in_browser(&ui_url_for_events);
                } else if event.id == ids[1] {
                    let scheduler = Arc::clone(&scheduler_for_events);
                    rt_handle.spawn(async move { scheduler.probe_all(8).await });
                } else if event.id == ids[2] {
                    let manager = Arc::clone(&env_mgr_for_events);
                    rt_handle.spawn(async move {
                        if let Err(error) = manager.restore_all().await {
                            warn!(%error, "restore failed");
                        }
                    });
                } else if event.id == ids[3] {
                    if let Err(error) = rt_handle.block_on(env_mgr_for_events.restore_on_exit()) {
                        warn!(%error, "restore on exit failed");
                    }
                    std::process::exit(0);
                }
            }
        });
        let _tray = tray;
        gtk::main();
    });
}
