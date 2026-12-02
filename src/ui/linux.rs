//! Linux tray through the freedesktop StatusNotifierItem service (no GTK).
use crate::{
    core::scheduler::Scheduler,
    env::{manager::EnvManager, runtime::open_in_browser},
};
use ksni::{menu::StandardItem, TrayMethods};
use std::sync::Arc;
use tokio::sync::Notify;
use tracing::{info, warn};

static SHUTDOWN: Notify = Notify::const_new();

pub async fn shutdown_requested() {
    SHUTDOWN.notified().await;
}

struct LinuxTray {
    ui_url: String,
    port: u16,
    icon: ksni::Icon,
    scheduler: Arc<Scheduler>,
    env_mgr: Arc<EnvManager>,
}

impl ksni::Tray for LinuxTray {
    fn id(&self) -> String {
        "dev-accel".into()
    }
    fn title(&self) -> String {
        format!("dev-accel 运行中 (127.0.0.1:{})", self.port)
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![self.icon.clone()]
    }
    fn activate(&mut self, _: i32, _: i32) {
        open_in_browser(&self.ui_url);
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        vec![
            StandardItem {
                label: self.title(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: "打开 Web 控制台".into(),
                activate: Box::new(|tray: &mut Self| open_in_browser(&tray.ui_url)),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "立即重新测速".into(),
                activate: Box::new(|tray: &mut Self| {
                    let scheduler = Arc::clone(&tray.scheduler);
                    tokio::spawn(async move { scheduler.probe_all(8).await });
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "还原系统接管配置".into(),
                activate: Box::new(|tray: &mut Self| {
                    let manager = Arc::clone(&tray.env_mgr);
                    tokio::spawn(async move {
                        if let Err(error) = manager.restore_all().await {
                            warn!(%error, "restore failed");
                        }
                    });
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "安全退出（并还原配置）".into(),
                // Main owns restoration and runtime cleanup; don't exit here.
                activate: Box::new(|_: &mut Self| SHUTDOWN.notify_one()),
                ..Default::default()
            }
            .into(),
        ]
    }
}

fn load_icon() -> anyhow::Result<ksni::Icon> {
    let image = image::load_from_memory_with_format(
        include_bytes!("../../assets/icon.ico"),
        image::ImageFormat::Ico,
    )?
    .into_rgba8();
    let (width, height) = image.dimensions();
    let mut data = image.into_raw();
    // The SNI protocol requires network-order ARGB, not image's RGBA.
    for pixel in data.as_chunks_mut::<4>().0 {
        pixel.rotate_right(1);
    }
    Ok(ksni::Icon {
        width: width.try_into()?,
        height: height.try_into()?,
        data,
    })
}

pub fn spawn(
    ui_url: String,
    port: u16,
    scheduler: Arc<Scheduler>,
    env_mgr: Arc<EnvManager>,
    rt_handle: tokio::runtime::Handle,
) {
    rt_handle.spawn(async move {
        let icon = match load_icon() {
            Ok(icon) => icon,
            Err(error) => {
                warn!(%error, "failed to decode Linux tray icon");
                return;
            }
        };
        let tray = LinuxTray {
            ui_url,
            port,
            icon,
            scheduler,
            env_mgr,
        };
        match tray.spawn().await {
            Ok(_handle) => {
                info!("Linux StatusNotifierItem tray ready");
                std::future::pending::<()>().await;
            }
            Err(error) => warn!(%error, "Linux tray unavailable; Web console remains available"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_icon_has_valid_argb_size() {
        let icon = load_icon().unwrap();
        assert!(icon.width > 0 && icon.height > 0);
        assert_eq!(icon.data.len(), (icon.width * icon.height * 4) as usize);
    }
}
