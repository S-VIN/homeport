//! homeport: one process owns the kernel, plugins and mihomo. The desktop window
//! and every browser tab draw the same egui UI; browsers only paint frames.
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
#[cfg(all(feature = "desktop", target_os = "linux"))]
mod desktop;
#[cfg(feature = "desktop")]
mod icon;
mod instance;
#[cfg(all(feature = "desktop", target_os = "macos"))]
mod macos;
#[cfg(all(feature = "desktop", any(target_os = "windows", target_os = "macos")))]
mod native_tray;

#[cfg(all(feature = "desktop", target_os = "linux"))]
use desktop::{Link, Tray, WindowControl, WindowEvent};

use homeport_kernel::{Host, Session};
use homeport_remote::host::{Asset, Frontend, FrontendSession};
use std::{path::PathBuf, sync::Arc};
use tokio::runtime::Runtime;

#[cfg(all(feature = "desktop", target_os = "linux"))]
use std::{sync::atomic::Ordering, time::Duration};

type LaunchResult = Result<(), Box<dyn std::error::Error>>;

const USAGE: &str = "Usage: homeport [desktop|background|web|--version]";
/// The profile folder instead of the user data directory (Docker, tests).
const DATA_DIR_ENV: &str = "HOMEPORT_DATA_DIR";
/// IP:PORT of the web UI; in desktop mode it serves the browser next to the window.
const LISTEN_ENV: &str = "HOMEPORT_LISTEN";
/// Path of the preset a new installation starts from (overrides the packaged one).
const PRESET_ENV: &str = "HOMEPORT_PRESET";

const ASSETS: &[Asset] = &[
    Asset {
        path: "/",
        mime: "text/html; charset=utf-8",
        bytes: include_bytes!("../web/index.html"),
    },
    Asset {
        path: "/icon.svg",
        mime: "image/svg+xml",
        bytes: include_bytes!("../assets/logos/homeport-blue.svg"),
    },
    Asset {
        path: "/icon.png",
        mime: "image/png",
        bytes: include_bytes!("../assets/logos/blue.png"),
    },
    Asset {
        path: "/homeport_remote.js",
        mime: "text/javascript",
        bytes: include_bytes!("../web/pkg/homeport_remote.js"),
    },
    Asset {
        path: "/homeport_remote_bg.wasm",
        mime: "application/wasm",
        bytes: include_bytes!("../web/pkg/homeport_remote_bg.wasm"),
    },
];

struct Web(Arc<Host>);
struct WebSession(Session);
impl Frontend for Web {
    fn open(&self, ctx: &egui::Context) -> Box<dyn FrontendSession> {
        Box::new(WebSession(self.0.session(ctx)))
    }
}
impl FrontendSession for WebSession {
    fn ui(&mut self, ui: &mut egui::Ui) {
        self.0.ui(ui)
    }
    fn file_dialog(&mut self) -> Option<homeport_remote::FileDialog> {
        use homeport_kernel::configuration::FILE_NAME;
        use homeport_kernel::ui::FileAction;
        match self.0.take_file_action()? {
            FileAction::Open {
                extensions,
                max_bytes,
                ..
            } => Some(homeport_remote::FileDialog::Open {
                accept: extensions
                    .iter()
                    .map(|ext| format!(".{ext}"))
                    .collect::<Vec<_>>()
                    .join(","),
                max_bytes: max_bytes as u32,
            }),
            FileAction::Export => match self.0.host().export_configuration() {
                Ok(bytes) => Some(homeport_remote::FileDialog::Save {
                    name: FILE_NAME.into(),
                    bytes,
                }),
                Err(e) => {
                    self.0.file_finished(Err(e));
                    None
                }
            },
        }
    }
    fn file_reply(&mut self, reply: homeport_remote::FileReply) {
        use homeport_remote::FileReply;
        self.0.file_finished(match reply {
            FileReply::Finished => Ok(None),
            FileReply::Opened { name, bytes } => Ok(Some((name, bytes))),
            FileReply::Failed(e) => Err(homeport_kernel::Error::msg(e)),
        });
    }
}

fn data_dir() -> std::io::Result<PathBuf> {
    // A portable package opts in by carrying this marker next to the executable.
    let exe = std::env::current_exe()?;
    let parent = exe
        .parent()
        .ok_or_else(|| std::io::Error::other("Missing executable directory"))?;
    if parent.join("portable.txt").is_file() {
        return Ok(parent.join("data"));
    }
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base =
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"));
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    base.map(|p| p.join("homeport"))
        .ok_or_else(|| std::io::Error::other("Missing user data directory"))
}

/// The SQL script a new installation starts with (presets/): `HOMEPORT_PRESET`,
/// or the `preset.sql` a package ships beside the executable (macOS: in
/// Resources). Without one every optional plugin is off and lists are empty.
fn preset() -> std::io::Result<Option<PathBuf>> {
    if let Some(path) = std::env::var_os(PRESET_ENV).filter(|p| !p.is_empty()) {
        return Ok(Some(PathBuf::from(path)));
    }
    let exe = std::env::current_exe()?;
    let dir = exe
        .parent()
        .ok_or_else(|| std::io::Error::other("Missing executable directory"))?;
    Ok(
        [dir.join("preset.sql"), dir.join("../Resources/preset.sql")]
            .into_iter()
            .find(|p| p.is_file()),
    )
}

fn main() -> LaunchResult {
    let mut internal = std::env::args_os().skip(1);
    if internal
        .next()
        .is_some_and(|arg| arg == homeport_kernel::mihomo::supervisor::ARG)
    {
        return homeport_kernel::mihomo::supervisor::run(internal).map_err(Into::into);
    }
    homeport_kernel::mihomo::supervisor::configure(std::env::current_exe()?);
    // One optional word picks the mode; everything else comes from the environment.
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (web, background) = match args.iter().map(|a| a.to_str()).collect::<Vec<_>>()[..] {
        [] => (!cfg!(feature = "desktop"), false),
        [Some("desktop")] => (false, false),
        [Some("background")] => (false, true),
        [Some("web")] => (true, false),
        // Read by install-to-server on the servers it manages.
        [Some("--version")] => {
            attach_console();
            println!("homeport {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        _ => {
            attach_console();
            return Err(USAGE.into());
        }
    };
    if !web && !cfg!(feature = "desktop") {
        return Err("This build supports web mode only.".into());
    }
    if web {
        attach_console();
        homeport_kernel::Platform::set_headless();
    }
    let dir = match std::env::var_os(DATA_DIR_ENV).filter(|p| !p.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => data_dir()?,
    };
    // The web UI: the address from the environment, or the default one in web mode.
    let listen: Option<std::net::SocketAddr> = match std::env::var(LISTEN_ENV) {
        Ok(addr) if !addr.is_empty() => Some(
            addr.parse()
                .map_err(|_| format!("{LISTEN_ENV} must be IP:PORT, got {addr:?}"))?,
        ),
        _ => web.then(|| ([127, 0, 0, 1], 8080).into()),
    };
    let instance_dir = if web {
        dir.clone()
    } else {
        instance::desktop_directory()?
    };
    let Some(_instance) = instance::Instance::acquire(&instance_dir)? else {
        return Ok(());
    };
    // A few workers are plenty (the core does the network work); one per CPU
    // costs memory (a malloc arena each) for nothing.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()?;
    let listener = listen
        .map(|addr| rt.block_on(tokio::net::TcpListener::bind(addr)))
        .transpose()?;
    let host = rt.block_on(Host::start_from(
        homeport::catalog(),
        &dir,
        preset()?.as_deref(),
    ))?;
    let server = listener
        .map(|l| -> std::io::Result<_> {
            let addr = l.local_addr()?;
            homeport_kernel::log::info!("Web interface: http://{addr}");
            let mut app = homeport_remote::host::router(Arc::new(Web(host.clone())), ASSETS);
            let configured_origin = std::env::var("HOMEPORT_PUBLIC_ORIGIN")
                .ok()
                .map(|v| public_origin(&v))
                .transpose()?;
            app = app.layer(axum::middleware::from_fn(
                move |request: axum::extract::Request, next: axum::middleware::Next| {
                    let configured_origin = configured_origin.clone();
                    async move {
                        if request.uri().path() == "/ws"
                            && !allowed_origin(
                                request.headers(),
                                configured_origin.as_deref(),
                                addr,
                            )
                        {
                            return axum::response::IntoResponse::into_response(
                                axum::http::StatusCode::FORBIDDEN,
                            );
                        }
                        next.run(request).await
                    }
                },
            ));
            Ok(rt.spawn(async move { axum::serve(l, app).await }))
        })
        .transpose()?;
    let result = if web {
        rt.block_on(async {
            let mut server = server.unwrap();
            tokio::select! {
                r = &mut server => r?.map_err(Into::into),
                _ = signal() => { server.abort(); Ok(()) },
            }
        })
    } else {
        #[cfg(feature = "desktop")]
        let r = windows(&rt, &host, background, &_instance);
        #[cfg(not(feature = "desktop"))]
        let _ = background;
        #[cfg(not(feature = "desktop"))]
        let r: LaunchResult = Err("Desktop support is not compiled in.".into());
        if let Some(s) = server {
            s.abort();
        }
        r
    };
    _instance.stop_accepting();
    rt.block_on(host.shutdown());
    result
}

/// Windows: the app has no console of its own (GUI subsystem). Started from a
/// terminal, `homeport web` prints there, and Ctrl+C stops it.
fn attach_console() {
    #[cfg(windows)]
    // SAFETY: no arguments to validate; failing (no parent console) is harmless.
    unsafe {
        windows_sys::Win32::System::Console::AttachConsole(
            windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS,
        );
    }
}

/// SIGTERM, SIGHUP (the terminal or session closed) and Ctrl+C end the app gracefully.
async fn signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
        let mut hangup = signal(SignalKind::hangup()).expect("SIGHUP handler");
        tokio::select! { _ = term.recv() => {}, _ = hangup.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(feature = "desktop")]
type FileSelection = homeport_kernel::Result<Option<(String, Vec<u8>)>>;
#[cfg(feature = "desktop")]
type SharedWindowState = std::rc::Rc<std::cell::RefCell<WindowState>>;
#[cfg(feature = "desktop")]
struct WindowState {
    session: Session,
    files: Option<std::sync::mpsc::Receiver<FileSelection>>,
    started: std::time::Instant,
}
#[cfg(feature = "desktop")]
impl WindowState {
    fn new(session: Session) -> SharedWindowState {
        std::rc::Rc::new(std::cell::RefCell::new(Self {
            session,
            files: None,
            started: std::time::Instant::now(),
        }))
    }
}
#[cfg(feature = "desktop")]
struct Window {
    state: SharedWindowState,
    #[cfg(target_os = "linux")]
    system_theme: desktop::SystemTheme,
    #[cfg(target_os = "linux")]
    control: Option<WindowControl>,
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    tray: Option<native_tray::NativeTray>,
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    tray_attempted: bool,
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    background: bool,
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    activation: Option<Arc<std::sync::atomic::AtomicBool>>,
    quitting: bool,
}
#[cfg(feature = "desktop")]
impl Window {
    fn new(state: SharedWindowState, _ctx: &egui::Context, _background: bool) -> Self {
        Self {
            state,
            quitting: false,
            #[cfg(target_os = "linux")]
            system_theme: desktop::SystemTheme::start(_ctx.clone()),
            #[cfg(target_os = "linux")]
            control: None,
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            tray: None,
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            tray_attempted: false,
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            background: _background,
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            activation: None,
        }
    }
    fn file_dialogs(&mut self, ctx: &egui::Context) {
        let mut state = self.state.borrow_mut();
        if state.files.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        if let Some(result) = state.files.as_ref().and_then(|rx| rx.try_recv().ok()) {
            state.files = None;
            state.session.file_finished(result);
        }
        let Some(action) = state.session.take_file_action() else {
            return;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        state.files = Some(rx);
        let host = state.session.host().clone();
        let ctx = ctx.clone();
        tokio::spawn(async move {
            use homeport_kernel::configuration::FILE_NAME;
            use homeport_kernel::ui::FileAction;
            let started = std::time::Instant::now();
            // Without a portal (or zenity) rfd returns at once, as if cancelled.
            let closed = move || -> FileSelection {
                if cfg!(target_os = "linux")
                    && started.elapsed() < std::time::Duration::from_millis(300)
                {
                    return Err(homeport_kernel::Error::msg(
                        "No dialog? Install xdg-desktop-portal-gtk or zenity.",
                    ));
                }
                Ok(None)
            };
            let result = async {
                let dialog = rfd::AsyncFileDialog::new();
                match action {
                    FileAction::Export => {
                        let Some(file) = dialog
                            .add_filter("Homeport configuration", &["sqlite3"])
                            .set_title("Export configuration")
                            .set_file_name(FILE_NAME)
                            .save_file()
                            .await
                        else {
                            return closed();
                        };
                        host.export_configuration_to(file.path())?;
                        if let Some(k) = host.try_kernel() {
                            k.notify(
                                "Configuration exported",
                                "The file was saved to the selected location.",
                            );
                        }
                        Ok(None)
                    }
                    FileAction::Open {
                        title,
                        extensions,
                        max_bytes,
                    } => {
                        let dialog = if extensions.is_empty() {
                            dialog
                        } else {
                            dialog.add_filter(title, extensions)
                        };
                        let Some(file) = dialog.set_title(title).pick_file().await else {
                            return closed();
                        };
                        use tokio::io::AsyncReadExt;
                        let input = tokio::fs::File::open(file.path())
                            .await
                            .map_err(|e| homeport_kernel::Error::msg(e.to_string()))?;
                        let mut bytes = Vec::new();
                        input
                            .take(max_bytes as u64 + 1)
                            .read_to_end(&mut bytes)
                            .await
                            .map_err(|e| homeport_kernel::Error::msg(e.to_string()))?;
                        if bytes.len() > max_bytes {
                            return Err(homeport_kernel::Error::msg(format!(
                                "Choose a file up to {}.",
                                homeport_kernel::kit::bytes(max_bytes as u64)
                            )));
                        }
                        Ok(Some((file.file_name(), bytes)))
                    }
                }
            }
            .await;
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }
}
#[cfg(feature = "desktop")]
impl eframe::App for Window {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        #[cfg(target_os = "linux")]
        if let Some(control) = &self.control {
            control.handle_open(ctx);
        }
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            if !self.tray_attempted {
                self.tray_attempted = true;
                match native_tray::NativeTray::new(ctx) {
                    Ok(tray) => self.tray = Some(tray),
                    Err(_) => {
                        if let Some(k) = self.state.borrow().session.host().try_kernel() {
                            k.notify_error(
                                "Tray unavailable",
                                "Closing the window will minimize it while routing continues.",
                            );
                        }
                    }
                }
            }
            if let Some(tray) = &mut self.tray {
                tray.update(icon::status(self.state.borrow().session.host()));
                if self.background {
                    self.background = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                }
                if ctx.input(|i| i.viewport().close_requested())
                    && !self.quitting
                    && !tray.quitting.load(std::sync::atomic::Ordering::Acquire)
                {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                }
            } else if !self.quitting && ctx.input(|i| i.viewport().close_requested()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
            if self
                .activation
                .as_ref()
                .is_some_and(|flag| flag.swap(false, std::sync::atomic::Ordering::AcqRel))
            {
                native_tray::show(ctx);
            }
            // App::logic is also called on repaint while the window is hidden.
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
        }
    }
    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        // Cmd+Q, Dock Quit and logout end the process inside AppKit: run_native
        // never returns, so restore the system proxy and stop the core here.
        // Host::shutdown is idempotent; main calls it again when run_native returns.
        #[cfg(target_os = "macos")]
        {
            let host = self.state.borrow().session.host().clone();
            tokio::runtime::Handle::current().block_on(host.shutdown());
        }
    }
    fn raw_input_hook(&mut self, _: &egui::Context, input: &mut egui::RawInput) {
        // Recreated windows share the same clock as retained toasts and jobs.
        input.time = Some(self.state.borrow().started.elapsed().as_secs_f64());
        #[cfg(target_os = "linux")]
        if let Some(theme) = self.system_theme.get() {
            input.system_theme = Some(theme);
        }
    }
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        #[cfg(target_os = "linux")]
        let no_tray = self
            .control
            .as_ref()
            .is_some_and(|c| !c.online.load(Ordering::Acquire));
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let no_tray = self.tray_attempted && self.tray.is_none();
        {
            let mut state = self.state.borrow_mut();
            state.session.set_exit_available(no_tray);
            state.session.ui(ui);
            if state.session.take_exit_request() {
                self.quitting = true;
                #[cfg(target_os = "linux")]
                if let Some(control) = &self.control {
                    control.send(WindowEvent::Quit);
                }
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        self.file_dialogs(ui.ctx());
    }
}

#[cfg(all(feature = "desktop", target_os = "linux"))]
fn windows(
    rt: &Runtime,
    host: &Arc<Host>,
    background: bool,
    instance: &instance::Instance,
) -> LaunchResult {
    let _guard = rt.enter();
    let (control, events) = WindowControl::new();
    let activation = control.clone();
    instance.on_open(move || activation.send(WindowEvent::Open));
    let mut tray = rt.block_on(Tray::start(control.clone()));
    // At login the panel's tray host may start after homeport: wait up to 10 s
    // before falling back to showing the window.
    for _ in 0..20 {
        if tray.is_some() || !background {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
        tray = rt.block_on(Tray::start(control.clone()));
    }
    let stop = control.clone();
    let signal_task = rt.spawn(async move {
        signal().await;
        stop.send(WindowEvent::Quit);
    });
    let h = host.clone();
    let t = tray.clone();
    let monitor = rt.spawn(async move {
        let mut last = None;
        let mut poll = tokio::time::interval(Duration::from_secs(1));
        loop {
            poll.tick().await;
            let link = icon::status(&h);
            if last != Some(link) {
                if let Some(handle) = &t {
                    handle.update(|tray| tray.link = link).await;
                }
                last = Some(link);
            }
        }
    });
    let retained = std::rc::Rc::new(std::cell::RefCell::new(None::<SharedWindowState>));
    let mut open = !background || !control.online.load(Ordering::Acquire);
    let result = (|| -> LaunchResult {
        loop {
            if control.quitting.load(Ordering::Acquire) {
                break;
            }
            if !open {
                loop {
                    match events.recv()? {
                        desktop::Wake::Quit => return Ok(()),
                        desktop::Wake::Open(sequence)
                            if sequence > control.handled_open.load(Ordering::Acquire) =>
                        {
                            break;
                        }
                        _ => {}
                    }
                }
            }
            let opts = eframe::NativeOptions {
                viewport: egui::ViewportBuilder::default()
                    .with_app_id("io.github.homeport.Homeport")
                    .with_title("Homeport")
                    .with_decorations(true)
                    .with_inner_size([640., 560.])
                    .with_min_inner_size([375., 360.])
                    .with_icon(desktop::icon(Link::Idle)),
                run_and_return: true,
                ..Default::default()
            };
            let window = control.clone();
            let slot = retained.clone();
            let host = host.clone();
            eframe::run_native(
                "homeport",
                opts,
                Box::new(move |cc| {
                    {
                        use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
                        let mut context = window.context.lock().unwrap();
                        window.wayland.store(
                            cc.display_handle()
                                .is_ok_and(|d| matches!(d.as_raw(), RawDisplayHandle::Wayland(_))),
                            Ordering::Release,
                        );
                        window.handled_open.store(
                            window.open_sequence.load(Ordering::Acquire),
                            Ordering::Release,
                        );
                        *context = Some(cc.egui_ctx.clone());
                    }
                    if window.quitting.load(Ordering::Acquire) {
                        cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    let state = slot
                        .borrow()
                        .clone()
                        .unwrap_or_else(|| WindowState::new(host.session(&cc.egui_ctx)));
                    state.borrow_mut().session.rebind(&cc.egui_ctx);
                    *slot.borrow_mut() = Some(state.clone());
                    let mut app = Window::new(state, &cc.egui_ctx, false);
                    app.control = Some(window.clone());
                    Ok(Box::new(app))
                }),
            )?;
            *control.context.lock().unwrap() = None;
            if let Some(state) = &*retained.borrow() {
                state.borrow_mut().session.detach();
            }
            open = false;
        }
        Ok(())
    })();
    monitor.abort();
    signal_task.abort();
    if let Some(tray) = tray {
        rt.block_on(tray.shutdown());
    }
    result
}

#[cfg(all(feature = "desktop", not(target_os = "linux")))]
fn windows(
    rt: &Runtime,
    host: &Arc<Host>,
    background: bool,
    instance: &instance::Instance,
) -> LaunchResult {
    let _guard = rt.enter();
    let host = host.clone();
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("io.github.homeport.Homeport")
            .with_title("Homeport")
            .with_decorations(true)
            .with_inner_size([640., 560.])
            .with_min_inner_size([375., 360.])
            .with_icon(icon::icon(icon::Link::Idle)),
        ..Default::default()
    };
    eframe::run_native(
        "homeport",
        opts,
        Box::new(move |cc| {
            let context = cc.egui_ctx.clone();
            instance.on_open(move || context.request_repaint());
            let mut window = Window::new(
                WindowState::new(host.session(&cc.egui_ctx)),
                &cc.egui_ctx,
                background,
            );
            window.activation = Some(instance.activation_flag());
            Ok(Box::new(window))
        }),
    )?;
    Ok(())
}

// Local web mode is same-origin too. Hostname/DNS based deployments must set
// their explicit HTTPS origin; arbitrary DNS names cannot rebind to loopback.
fn allowed_origin(
    headers: &axum::http::HeaderMap,
    configured: Option<&str>,
    listen: std::net::SocketAddr,
) -> bool {
    let Some(raw) = headers.get("origin").and_then(|v| v.to_str().ok()) else {
        return false;
    };
    if let Some(expected) = configured {
        return raw == expected;
    }
    let Ok(origin) = url::Url::parse(raw) else {
        return false;
    };
    let Some(host) = headers.get("host").and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Ok(request) = url::Url::parse(&format!("http://{host}")) else {
        return false;
    };
    let address_ok = match origin.host() {
        Some(url::Host::Ipv4(ip)) => {
            listen.ip().is_unspecified() || listen.ip() == std::net::IpAddr::V4(ip)
        }
        Some(url::Host::Ipv6(ip)) => {
            listen.ip().is_unspecified() || listen.ip() == std::net::IpAddr::V6(ip)
        }
        Some(url::Host::Domain("localhost")) => listen.ip().is_loopback(),
        _ => false,
    };
    address_ok
        && origin.scheme() == "http"
        && origin.origin() == request.origin()
        && origin.port_or_known_default() == Some(listen.port())
        && origin.username().is_empty()
        && origin.password().is_none()
        && origin.path() == "/"
        && origin.query().is_none()
        && origin.fragment().is_none()
}

// Browsers omit :443 from Origin even when the configured URL includes it.
fn public_origin(value: &str) -> std::io::Result<String> {
    let invalid = || {
        std::io::Error::other(
            "HOMEPORT_PUBLIC_ORIGIN must be an HTTPS origin without credentials, query or fragment",
        )
    };
    let url = url::Url::parse(value).map_err(|_| invalid())?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(url.origin().ascii_serialization())
}

#[cfg(test)]
mod tests {
    use super::public_origin;

    #[test]
    fn web_rejects_foreign_and_rebinding_origins_without_special_configuration() {
        let listen = "127.0.0.1:8080".parse().unwrap();
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("host", "127.0.0.1:8080".parse().unwrap());
        assert!(!super::allowed_origin(&headers, None, listen));
        for value in [
            "https://evil.example",
            "null",
            "http://127.0.0.1:8081",
            "http://u:p@127.0.0.1:8080",
        ] {
            headers.insert("origin", value.parse().unwrap());
            assert!(!super::allowed_origin(&headers, None, listen));
        }
        headers.insert("origin", "http://127.0.0.1:8080".parse().unwrap());
        assert!(super::allowed_origin(&headers, None, listen));
        headers.insert("host", "localhost:8080".parse().unwrap());
        headers.insert("origin", "http://localhost:8080".parse().unwrap());
        assert!(super::allowed_origin(&headers, None, listen));
        headers.insert("host", "evil.example:8080".parse().unwrap());
        headers.insert("origin", "http://evil.example:8080".parse().unwrap());
        assert!(!super::allowed_origin(&headers, None, listen));
        headers.insert("origin", "https://panel.example".parse().unwrap());
        assert!(super::allowed_origin(
            &headers,
            Some("https://panel.example"),
            listen
        ));
    }

    #[test]
    fn public_origin_matches_browser_default_port() {
        assert_eq!(
            public_origin("https://panel.example.com:443").unwrap(),
            "https://panel.example.com"
        );
        assert_eq!(
            public_origin("https://panel.example.com:9443").unwrap(),
            "https://panel.example.com:9443"
        );
    }

    #[test]
    fn public_origin_rejects_non_origins() {
        for value in [
            "http://panel.example.com",
            "https://u:p@panel.example.com",
            "https://panel.example.com/path",
            "https://panel.example.com/?q=1",
        ] {
            assert!(public_origin(value).is_err(), "{value}");
        }
    }
}
