//! winit owns AppKit's main-thread event loop; Tokio only runs the gateway.
use crate::{
    core::scheduler::Scheduler,
    env::{manager::EnvManager, runtime::open_in_browser},
};
use anyhow::Result;
use std::sync::{Arc, Mutex, OnceLock};
use tray_icon::{
    menu::{Menu, MenuEvent, MenuId, MenuItem},
    Icon, TrayIcon, TrayIconBuilder,
};
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    window::WindowId,
};

struct Context {
    url: String,
    scheduler: Arc<Scheduler>,
    manager: Arc<EnvManager>,
    runtime: tokio::runtime::Handle,
}
enum Event {
    Ready(Context),
    Menu(MenuEvent),
    Completed(Result<()>),
}
static PROXY: OnceLock<EventLoopProxy<Event>> = OnceLock::new();
static QUIT: OnceLock<tokio::sync::Notify> = OnceLock::new();
pub async fn shutdown_requested() {
    QUIT.get_or_init(Default::default).notified().await;
}
pub fn ready(
    url: String,
    scheduler: Arc<Scheduler>,
    manager: Arc<EnvManager>,
    runtime: tokio::runtime::Handle,
) {
    if let Some(proxy) = PROXY.get() {
        let _ = proxy.send_event(Event::Ready(Context {
            url,
            scheduler,
            manager,
            runtime,
        }));
    }
}
struct App {
    context: Option<Context>,
    tray: Option<TrayIcon>,
    ids: Option<[MenuId; 4]>,
    result: Arc<Mutex<Option<Result<()>>>>,
    quitting: bool,
}
impl App {
    fn create_tray(&mut self) -> Result<()> {
        let menu = Menu::new();
        let open = MenuItem::new("打开控制台", true, None);
        let probe = MenuItem::new("重新测速", true, None);
        let restore = MenuItem::new("还原配置", true, None);
        let quit = MenuItem::new("安全退出", true, None);
        menu.append_items(&[&open, &probe, &restore, &quit])?;
        self.ids = Some([
            open.id().clone(),
            probe.id().clone(),
            restore.id().clone(),
            quit.id().clone(),
        ]);
        let bitmap = image::load_from_memory_with_format(
            include_bytes!("../../assets/icon.ico"),
            image::ImageFormat::Ico,
        )?
        .into_rgba8();
        let (width, height) = bitmap.dimensions();
        self.tray = Some(
            TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip("dev-accel")
                .with_icon(Icon::from_rgba(bitmap.into_raw(), width, height)?)
                .build()?,
        );
        Ok(())
    }
}
impl ApplicationHandler<Event> for App {
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}
    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _window: WindowId,
        _event: WindowEvent,
    ) {
    }
    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Event) {
        match event {
            Event::Ready(context) => {
                self.context = Some(context);
                if let Err(err) = self.create_tray() {
                    tracing::warn!(%err, "menu bar unavailable; Web console still running");
                } else {
                    tracing::info!("macOS menu bar ready");
                }
            }
            Event::Completed(result) => {
                *self.result.lock().expect("result mutex") = Some(result);
                event_loop.exit();
            }
            Event::Menu(event) => {
                let (Some(context), Some(ids)) = (&self.context, &self.ids) else {
                    return;
                };
                if event.id == ids[0] {
                    open_in_browser(&context.url);
                } else if event.id == ids[1] {
                    let scheduler = context.scheduler.clone();
                    context.runtime.spawn(async move {
                        scheduler.probe_all(8).await;
                    });
                } else if event.id == ids[2] {
                    let manager = context.manager.clone();
                    context.runtime.spawn(async move {
                        if let Err(err) = manager.restore_all().await {
                            tracing::warn!(%err, "restore failed; snapshot retained");
                        }
                    });
                } else if event.id == ids[3] && !self.quitting {
                    self.quitting = true;
                    QUIT.get_or_init(Default::default).notify_one();
                }
            }
        }
    }
}
pub fn run(
    runtime: &tokio::runtime::Runtime,
    gateway: impl std::future::Future<Output = Result<()>> + Send + 'static,
) -> Result<()> {
    use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
    let mut builder = EventLoop::<Event>::with_user_event();
    builder.with_activation_policy(ActivationPolicy::Accessory);
    let event_loop = builder.build()?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    PROXY
        .set(proxy.clone())
        .map_err(|_| anyhow::anyhow!("macOS event loop already started"))?;
    MenuEvent::set_event_handler(Some(Arc::new(move |event| {
        let _ = proxy.send_event(Event::Menu(event));
    })));
    let proxy = event_loop.create_proxy();
    runtime.spawn(async move {
        let result = gateway.await;
        let _ = proxy.send_event(Event::Completed(result));
    });
    let result = Arc::new(Mutex::new(None));
    let mut app = App {
        context: None,
        tray: None,
        ids: None,
        result: result.clone(),
        quitting: false,
    };
    event_loop.run_app(&mut app)?;
    let outcome = result
        .lock()
        .expect("result mutex")
        .take()
        .unwrap_or(Ok(()));
    outcome
}
