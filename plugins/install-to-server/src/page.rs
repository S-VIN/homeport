use crate::{
    ACTIVITY, Activity, Check, Clean, Connect, FORWARDS, HEALTH, HOST_KEYS, Health, Install, LOADS,
    LOG, Load, Logs, RELEASES, ROUTES, Restart, Route, SERVERS, SUDO, Server, Status, TrustKey,
    Update,
    deploy::{Access, Settings},
};
use homeport_kernel::{prelude::*, ui::Page};
use std::collections::HashSet;

const FIELD: f32 = 190.;

#[derive(Default)]
pub struct ServersPage {
    /// The connect form; the address may end with `:port`.
    address: String,
    login: String,
    password: String,
    /// Connect was pressed with something missing: the form says what.
    tried: bool,
    /// Why the last Connect failed, under the form.
    error: Option<String>,
    /// The action form open on one server.
    open: Option<(Id, Form)>,
    /// Its button was pressed while something was missing or wrong.
    open_tried: bool,
    /// Servers checked since the page opened.
    checked: HashSet<Id>,
    /// The connect form is open while there are servers already.
    adding: bool,
    /// The server whose name is being typed in its title, and the draft.
    renaming: Option<(Id, String)>,
}

enum Form {
    Install { settings: Settings, sudo: String },
    Update { sudo: String },
    Restart { sudo: String },
    Logs { sudo: String },
    Clean { sudo: String },
}
impl Form {
    fn sudo(&mut self) -> &mut String {
        match self {
            Self::Install { sudo, .. }
            | Self::Update { sudo }
            | Self::Restart { sudo }
            | Self::Logs { sudo }
            | Self::Clean { sudo } => sudo,
        }
    }
}

/// The job key of a running Connect (`Connect`'s `JobSpec`).
const CONNECT: &str = "connect";

impl Page for ServersPage {
    fn ui(&mut self, ui: &mut egui::Ui, cx: &mut UiCx) {
        let servers = cx.get(&SERVERS);
        let counter = kit::count(servers.len(), "VPS", "VPS");
        let activity = cx.live(&ACTIVITY);
        let busy = matches!(activity.status, Status::Working(_));
        // Every server once per visit; then every few minutes.
        for s in servers.iter() {
            if self.checked.insert(s.id) {
                cx.run(Check(s.id));
            }
        }
        if let Some((id, _)) = &self.open
            && !servers.iter().any(|s| s.id == *id)
        {
            self.open = None;
        }
        // The password leaves memory as soon as the server is connected.
        match cx.outcome(CONNECT) {
            Some(Ok(())) => {
                self.address.clear();
                self.password.clear();
                self.adding = false;
            }
            Some(Err(why)) => self.error = Some(why),
            None => {}
        }
        let connecting = cx.pending(CONNECT) || cx.job(CONNECT).is_some();
        let form = servers.is_empty() || self.adding || connecting;
        let mut add = false;
        cx.page_header(ui, &counter, |ui, _| {
            add = !form && kit::tool_button(ui, Icon::Add, "Add VPS", 0).clicked();
        });
        if add {
            // A new server: an empty form, not the last one connected.
            self.address.clear();
            self.password.clear();
            self.tried = false;
            self.error = None;
            self.adding = true;
        }
        kit::page_scroll(ui, "install-to-server", |ui| {
            if form || add {
                let cancel = !servers.is_empty();
                self.connect_form(ui, cx, busy, connecting, &activity, cancel);
            }
            for server in servers.iter() {
                self.server_card(ui, cx, server, busy, &activity);
                ui.add_space(kit::theme::SPACE_M);
            }
        });
    }
}

impl ServersPage {
    /// The form as an SSH access: `host`, `host:port`, `[IPv6]:port` or a
    /// bare IPv6 address.
    fn access(&self) -> Access {
        let address = self.address.trim();
        let (host, port) = match address.strip_prefix('[') {
            Some(rest) => match rest.split_once("]:") {
                Some((host, port)) => (host, port.parse().unwrap_or(0)),
                None => (rest.trim_end_matches(']'), 22),
            },
            None => match address.rsplit_once(':') {
                Some((host, port)) if !host.contains(':') => (host, port.parse().unwrap_or(0)),
                _ => (address, 22),
            },
        };
        Access {
            host: host.to_owned(),
            ssh_port: port,
            login: self.login.trim().to_owned(),
            password: self.password.clone(),
        }
    }

    fn connect_form(
        &mut self,
        ui: &mut egui::Ui,
        cx: &mut UiCx,
        busy: bool,
        connecting: bool,
        activity: &Activity,
        cancel: bool,
    ) {
        if self.login.is_empty() && self.address.is_empty() {
            self.login = "root".into();
        }
        let access = self.access();
        let problem = access.problem();
        if problem.is_none() {
            self.tried = false;
        }
        // A missing field is outlined once Connect was pressed.
        let missing = |v: &str, why| (self.tried && v.trim().is_empty()).then_some(why);
        let host = missing(&self.address, "Enter the server address.");
        let login = missing(&self.login, "Enter the SSH login.");
        let password = (self.tried && self.password.contains(['\n', '\r']))
            .then_some("The SSH password cannot contain line breaks.");
        kit::section(ui, "Add VPS", None);
        kit::settings_card(ui, |ui| {
            ui.add_enabled_ui(!connecting, |ui| {
                kit::invalid_scope(ui, host, |ui| {
                    text(
                        ui,
                        "Address",
                        "IP address or host name of the VPS; add :port for another SSH port",
                        &mut self.address,
                        "203.0.113.10",
                    )
                });
                kit::invalid_scope(ui, login, |ui| {
                    text(
                        ui,
                        "SSH login",
                        "root, or a user who may use sudo",
                        &mut self.login,
                        "root",
                    )
                });
                kit::invalid_scope(ui, password, |ui| {
                    secret(
                        ui,
                        "SSH password",
                        "Used once to let Homeport's own SSH key in; never saved. Leave it empty to sign in with your SSH key from ~/.ssh.",
                        &mut self.password,
                        "",
                    )
                });
            });
            // The form's own buttons under its fields, what it does beside them.
            ui.add_space(kit::theme::SPACE_S);
            action_row(ui, |ui| {
                if connecting {
                    cx.job_button(ui, Icon::Plug, "Connect", true, || Connect(access.clone()));
                    if let Status::Working(step) = &activity.status {
                        kit::tone_text(ui, step, kit::Tone::Neutral);
                    }
                    return;
                }
                let r = kit::Button::primary("Connect")
                    .icon(Icon::Plug)
                    .enabled(!busy)
                    .show(ui);
                if r.clicked() {
                    match problem {
                        None => {
                            self.error = None;
                            cx.submit(CONNECT, Connect(access.clone()));
                        }
                        Some(_) => self.tried = true,
                    }
                }
                if cancel && kit::Button::ghost("Cancel").show(ui).clicked() {
                    self.adding = false;
                    self.tried = false;
                    self.error = None;
                }
                // Why it did not connect, beside the button, until the next try.
                if let Some(why) = &self.error {
                    let address = (access.host.clone(), access.ssh_port);
                    if cx.live(&HOST_KEYS).get(&address).is_some_and(|k| k.changed)
                        && kit::Button::secondary("Trust new key").show(ui).clicked()
                    {
                        cx.run(TrustKey(address));
                    }
                    kit::form_error(ui, why);
                }
            });
            ui.add_space(kit::theme::SPACE_S);
        });
    }

    fn server_card(
        &mut self,
        ui: &mut egui::Ui,
        cx: &mut UiCx,
        s: &Server,
        busy: bool,
        activity: &Activity,
    ) {
        let mine = activity.server == Some(s.id);
        let health = cx.live(&HEALTH).get(&s.id).cloned();
        let ready = s.installed() && s.ready;
        kit::card(ui, |ui| {
            ui.horizontal(|ui| {
                self.title(ui, cx, s);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    self.actions(ui, cx, s, busy, mine);
                });
            });
            ssh_rows(ui, cx, s);
            if !s.system.is_empty() {
                kit::property(ui, "System", &s.system);
            }
            if let Some(load) = cx.live(&LOADS).get(&s.id) {
                load_row(ui, load);
            }
            // What a finished installation offers; nothing of one that is
            // not there (yet).
            if ready {
                installation_rows(ui, cx, s);
            }
            status(ui, s, mine, &activity.status, health.as_ref());
            if let Some((id, form)) = &mut self.open
                && *id == s.id
                && action_form(ui, cx, s, form, &mut self.open_tried, busy)
            {
                self.open = None;
            }
            if mine {
                output(ui, cx, activity.verbose);
            }
        });
    }

    /// The server's name, or its host; a click on the pencil types a new one
    /// in its place (Enter or leaving the field saves it, Escape cancels).
    fn title(&mut self, ui: &mut egui::Ui, cx: &mut UiCx, s: &Server) {
        match &mut self.renaming {
            Some((id, draft)) if *id == s.id => {
                // Read before the field: it gives up its focus on Escape.
                let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
                let r = kit::input(ui, ("name", s.id), draft, &s.host, 240.);
                if !r.has_focus() && !r.lost_focus() && r.ctx.memory(|m| m.focused().is_none()) {
                    r.request_focus();
                }
                if escape {
                    self.renaming = None;
                } else if kit::committed(ui, &r) {
                    let name = draft.trim().to_owned();
                    if name != s.name {
                        cx.submit(
                            ("rename", s.id),
                            Edit::new(&SERVERS, s.id, move |s| s.name = name),
                        );
                    }
                    self.renaming = None;
                }
            }
            _ => {
                ui.label(kit::bold(s.title(), kit::theme::TITLE));
                if kit::icon_button(ui, Icon::Edit, "Rename", true).clicked() {
                    self.renaming = Some((s.id, s.name.clone()));
                }
            }
        }
    }

    /// The card's actions, right of its name (drawn right to left): the menu,
    /// settings, logs, restart, then the main action (Install, Update or Stop).
    fn actions(&mut self, ui: &mut egui::Ui, cx: &mut UiCx, s: &Server, busy: bool, mine: bool) {
        // A password for sudo that worked before is used again.
        let known = cx.live(&SUDO).get(&s.id).cloned();
        let ask = s.sudo_password && known.is_none();
        let sudo = known.unwrap_or_default();
        let release = cx.live(&RELEASES).get(&s.id).cloned();
        let ready = s.installed() && s.ready;
        let is_open =
            |f: fn(&Form) -> bool| matches!(&self.open, Some((id, form)) if *id == s.id && f(form));
        let (install_open, restart_open, logs_open, clean_open) = (
            is_open(|f| matches!(f, Form::Install { .. })),
            is_open(|f| matches!(f, Form::Restart { .. })),
            is_open(|f| matches!(f, Form::Logs { .. })),
            is_open(|f| matches!(f, Form::Clean { .. })),
        );
        let install_form = |sudo: &str| Form::Install {
            settings: Settings::of(s, release.as_ref()),
            sudo: sudo.to_owned(),
        };
        let mut open = None;
        // Rare and destructive actions out of the way, in the menu.
        let checking = cx.job(&format!("check-{}", s.id)).is_some();
        kit::row_menu(ui, kit::Emphasis::Normal, |ui| {
            if kit::menu_item(ui, Icon::Refresh, "Check again", !checking, false) {
                cx.run(Check(s.id));
            }
            if s.installed() && kit::menu_item(ui, Icon::Broom, "Clean up", !busy, true) {
                open = Some((!clean_open).then(|| Form::Clean { sudo: sudo.clone() }));
            }
            // Forgetting only takes the card away; Clean up changes the server.
            if kit::menu_item(ui, Icon::Delete, "Forget", !busy || !mine, true) {
                cx.submit(("forget", s.id), Remove::new(&SERVERS, s.id));
            }
        });
        // The running action of this server: Stop ends it.
        let running = ["install", "restart", "logs", "clean"]
            .iter()
            .find_map(|what| cx.job(&format!("{what}-{}", s.id)));
        if let Some(run) = running.filter(|_| mine) {
            if kit::Button::secondary("Stop")
                .icon(Icon::Stop)
                .show(ui)
                .clicked()
            {
                cx.cancel(run.id);
            }
            return;
        }
        if ready && kit::icon_button(ui, Icon::Settings, "Installation settings", !busy).clicked() {
            open = Some((!install_open).then(|| install_form(&sudo)));
        }
        if s.installed() {
            for (tip, icon, selected, logs) in [
                ("Logs", Icon::Logs, logs_open, true),
                ("Restart Homeport", Icon::Restart, restart_open, false),
            ] {
                if !kit::icon_button(ui, icon, tip, !busy).clicked() {
                    continue;
                }
                let (id, sudo) = (s.id, sudo.clone());
                match (ask, logs) {
                    (true, false) => open = Some((!selected).then_some(Form::Restart { sudo })),
                    (true, true) => open = Some((!selected).then_some(Form::Logs { sudo })),
                    (false, false) => cx.run(Restart { id, sudo }),
                    (false, true) => cx.run(Logs { id, sudo }),
                }
            }
        }
        if ready && release.as_ref().is_some_and(|r| r.update) {
            // A newer image with the installation's own settings: one press.
            let r = kit::Button::primary("Update")
                .icon(Icon::Terminal)
                .enabled(!busy)
                .show(ui)
                .on_hover_text("A newer Homeport image is published.");
            if r.clicked() {
                match ask {
                    true => {
                        open = Some(Some(Form::Update {
                            sudo: String::new(),
                        }))
                    }
                    false => {
                        open = Some(None);
                        cx.run(Update {
                            id: s.id,
                            sudo: sudo.clone(),
                        });
                    }
                }
            }
        } else if !ready && !install_open {
            // Install, or finish an interrupted installation: the form first.
            let r = kit::Button::primary("Install")
                .icon(Icon::Terminal)
                .enabled(!busy)
                .show(ui);
            if r.clicked() {
                open = Some(Some(install_form(&sudo)));
            }
        }
        if let Some(form) = open {
            self.open = form.map(|form| (s.id, form));
            self.open_tried = false;
        }
    }
}

/// How to sign in by hand: the SSH address with a copy of the command, and
/// a warning when the server's key changed.
fn ssh_rows(ui: &mut egui::Ui, cx: &mut UiCx, s: &Server) {
    let ssh = match s.ssh_port {
        22 => format!("{}@{}", s.ssh_login, s.host),
        port => format!("{}@{}:{port}", s.ssh_login, s.host),
    };
    let address = (s.host.clone(), s.ssh_port);
    let key = cx.live(&HOST_KEYS).get(&address).cloned();
    // Through the proxy, the command goes to the local port that forwards there.
    let forward = (cx.live(&ROUTES).get(&address) == Some(&Route::Proxy))
        .then(|| cx.live(&FORWARDS).get(&s.id).copied())
        .flatten();
    kit::property_with(ui, "SSH", |ui| {
        let r = kit::tone_text(ui, &ssh, kit::Tone::Neutral);
        if let Some(key) = &key {
            r.on_hover_text(format!("Server key {}", key.fingerprint));
        }
        if forward.is_some() {
            kit::tone_text(ui, "Through the proxy", kit::Tone::Neutral);
        }
        let tip = match forward {
            Some(_) => {
                "Copy the command that signs in with Homeport's key. It goes through the proxy while Homeport runs."
            }
            None => "Copy the command that signs in with Homeport's key",
        };
        if kit::icon_button(ui, Icon::Copy, tip, true).clicked() {
            let key = crate::ssh::key_file(&cx.data_dir());
            ui.ctx().copy_text(ssh_command(s, &key, forward));
            cx.notify("SSH command copied");
        }
    });
    if let Some(key) = key.filter(|k| k.changed) {
        let pal = kit::colors(ui);
        let text = format!("Changed, now {}", key.fingerprint);
        kit::property_status(ui, "Server key", Icon::Warning, pal.warning, &text);
        kit::property_action(ui, |ui| {
            let tip = "Only if the VPS was reinstalled: otherwise someone may be in the way";
            let r = kit::Button::secondary("Trust new key")
                .show(ui)
                .on_hover_text(tip);
            if r.clicked() {
                cx.run(TrustKey(address.clone()));
            }
        });
    }
}

/// The installation: its services, version and web panel with its sign-in.
fn installation_rows(ui: &mut egui::Ui, cx: &mut UiCx, s: &Server) {
    if let Some(release) = cx.live(&RELEASES).get(&s.id) {
        if let Some((running, all)) = release.services {
            let tone = match running < all {
                true => kit::Tone::Warning,
                false => kit::Tone::Neutral,
            };
            kit::property_with(ui, "Services", |ui| {
                kit::tone_text(ui, format!("{running} of {all} running"), tone);
            });
        }
        kit::property_with(ui, "Version", |ui| {
            kit::tone_text(ui, &release.version, kit::Tone::Neutral);
            if release.update {
                kit::tone_text(ui, "Update available", kit::Tone::Accent);
            }
        });
    }
    kit::property_with(ui, "Panel", |ui| {
        kit::tone_text(ui, &s.panel, kit::Tone::Neutral);
        if kit::icon_button(ui, Icon::Open, "Open panel", true).clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(&s.panel));
        }
    });
    kit::property(ui, "Panel login", &s.login);
    kit::property_with(ui, "Panel password", |ui| {
        kit::tone_text(ui, "••••••••", kit::Tone::Neutral);
        if kit::icon_button(ui, Icon::Copy, "Copy panel password", true).clicked() {
            ui.ctx().copy_text(s.password.clone());
            cx.notify("Password copied");
        }
    });
}

/// What the server does now, or how it is.
fn status(ui: &mut egui::Ui, s: &Server, mine: bool, now: &Status, health: Option<&Health>) {
    let pal = kit::colors(ui);
    let (icon, color, text) = match (now, health) {
        (Status::Working(step), _) if mine => (Icon::Activity, pal.muted, step.clone()),
        (Status::Failed(why), _) if mine => (Icon::Error, pal.danger, why.clone()),
        (_, Some(Health::Offline(why))) => (Icon::Error, pal.danger, why.clone()),
        _ if !s.installed() => (Icon::Circle, pal.muted, "Homeport is not installed".into()),
        _ if !s.ready => (
            Icon::Warning,
            pal.warning,
            "The installation was not finished. Press Install to continue it.".into(),
        ),
        (_, Some(Health::Works)) => (Icon::Check, pal.success, "The panel works".into()),
        (_, Some(Health::Fails(why))) => (Icon::Error, pal.danger, why.clone()),
        _ => (Icon::Activity, pal.muted, "Checking…".into()),
    };
    kit::property_status(ui, "Status", icon, color, &text);
}

/// The open action's settings and its confirmation; true closes it.
fn action_form(
    ui: &mut egui::Ui,
    cx: &mut UiCx,
    s: &Server,
    form: &mut Form,
    tried: &mut bool,
    busy: bool,
) -> bool {
    let mut close = false;
    let ready = s.installed() && s.ready;
    // Problems show once the action's button was pressed.
    let sudo_missing = (*tried && s.sudo_password && form.sudo().is_empty())
        .then_some("Enter the password for sudo.");
    ui.add_space(kit::theme::SPACE_M);
    ui.add_enabled_ui(!busy, |ui| {
        let problem = match form {
            Form::Install { settings: o, sudo } => {
                kit::settings_card(ui, |ui| {
                    text(ui, "Panel login", "", &mut o.panel_login, "admin");
                    let keep = if ready { "Unchanged if empty" } else { "Generated if empty" };
                    secret(ui, "Panel password", "", &mut o.panel_password, keep);
                    kit::settings_row(
                        ui,
                        "Turn off IPv6",
                        "Traffic leaves the VPS over IPv4 only. Leave IPv6 on if the VPS has no IPv4 address.",
                        |ui| drop(kit::toggle(ui, &mut o.disable_ipv6, "")),
                    );
                    if s.sudo_password {
                        sudo_row(ui, sudo, sudo_missing);
                    }
                });
                kit::disclosure(ui, ("install-to-server-more", s.id), "More settings", |ui| {
                    kit::settings_card(ui, |ui| {
                        text(ui, "Domain", "panel.<domain> and auth.<domain> must point to the VPS. Empty: an sslip.io name of its address, no setup needed.", &mut o.domain, "Automatic");
                        text(ui, "Certificate email", "Let's Encrypt writes here before a certificate expires", &mut o.email, "you@example.com");
                        port(ui, "Panel port", &mut o.https_port);
                        text(ui, "Folder", "On the VPS; ~/ is the home folder of the SSH login. Installing again to it updates the installation and keeps its data.", &mut o.directory, "~/homeport");
                        text(ui, "Container image", "", &mut o.image, "");
                    });
                });
                o.problem(s.ssh_port)
            }
            Form::Clean { .. } => {
                kit::tone_text(
                    ui,
                    "Removes Homeport and its data from the VPS: its containers and images, the installation folder, the panel file and Homeport's SSH key. Docker and system settings such as IPv6 stay. Then the VPS leaves this list.",
                    kit::Tone::Warning,
                );
                if s.sudo_password {
                    ui.add_space(kit::theme::SPACE_S);
                    kit::settings_card(ui, |ui| sudo_row(ui, form.sudo(), sudo_missing));
                }
                None
            }
            Form::Update { .. } | Form::Restart { .. } | Form::Logs { .. } => {
                kit::settings_card(ui, |ui| sudo_row(ui, form.sudo(), sudo_missing));
                None
            }
        };
        let needs_sudo = s.sudo_password && form.sudo().is_empty();
        ui.add_space(kit::theme::SPACE_M);
        action_row(ui, |ui| {
            let button = match form {
                Form::Install { .. } if ready => {
                    kit::Button::primary("Install again").icon(Icon::Terminal)
                }
                Form::Install { .. } => kit::Button::primary("Install").icon(Icon::Terminal),
                Form::Update { .. } => kit::Button::primary("Update").icon(Icon::Terminal),
                Form::Restart { .. } => kit::Button::primary("Restart").icon(Icon::Restart),
                Form::Logs { .. } => kit::Button::primary("Show logs").icon(Icon::Logs),
                Form::Clean { .. } => kit::Button::danger("Clean up").icon(Icon::Broom),
            };
            let ok = problem.is_none() && !needs_sudo;
            if ok {
                *tried = false;
            }
            let clicked = button.enabled(!busy).show(ui).clicked();
            if clicked && !ok {
                *tried = true;
            } else if clicked {
                let (id, sudo) = (s.id, form.sudo().clone());
                match form {
                    Form::Install { settings, .. } => cx.run(Install {
                        id,
                        settings: settings.clone(),
                        sudo,
                    }),
                    Form::Update { .. } => cx.run(Update { id, sudo }),
                    Form::Restart { .. } => cx.run(Restart { id, sudo }),
                    Form::Logs { .. } => cx.run(Logs { id, sudo }),
                    Form::Clean { .. } => cx.run(Clean { id, sudo }),
                }
                close = true;
            }
            if kit::Button::ghost("Cancel").show(ui).clicked() {
                close = true;
            }
            if let Some(why) = problem.or(needs_sudo.then_some("Enter the password for sudo."))
                && *tried
            {
                kit::form_error(ui, why);
            }
        });
    });
    close
}

/// `ssh` with homeport's key, to sign in to the server by hand; with
/// `forward`, through the local port that forwards to the server (the
/// server's key is checked under its own name).
fn ssh_command(s: &Server, key: &std::path::Path, forward: Option<u16>) -> String {
    let key = key.display();
    let port = |port| match port {
        22 => String::new(),
        port => format!(" -p {port}"),
    };
    match forward {
        None => format!(
            "ssh -i \"{key}\"{} {}@{}",
            port(s.ssh_port),
            s.ssh_login,
            s.host
        ),
        Some(local) => {
            let alias = match s.ssh_port {
                22 => s.host.clone(),
                port => format!("[{}]:{port}", s.host),
            };
            format!(
                "ssh -i \"{key}\"{} -o HostKeyAlias=\"{alias}\" {}@127.0.0.1",
                port(local),
                s.ssh_login
            )
        }
    }
}

/// CPU, memory and disk in use, and how long the server has been up.
fn load_row(ui: &mut egui::Ui, load: &Load) {
    let busy = [load.cpu, load.memory, load.disk]
        .into_iter()
        .any(|p| p >= 90);
    let tone = match busy {
        true => kit::Tone::Warning,
        false => kit::Tone::Neutral,
    };
    let text = format!(
        "CPU {}% · Memory {}% · Disk {}% · Up {}",
        load.cpu,
        load.memory,
        load.disk,
        kit::duration(load.uptime)
    );
    kit::property_with(ui, "Load", |ui| drop(kit::tone_text(ui, &text, tone)));
}

fn sudo_row(ui: &mut egui::Ui, sudo: &mut String, error: Option<&str>) {
    kit::invalid_scope(ui, error, |ui| {
        secret(
            ui,
            "Password for sudo",
            "Used for this action only; never saved",
            sudo,
            "",
        )
    });
}

/// What the server's last action did, in its card: the steps and the
/// outcome (every line for Logs). Copy takes the whole output.
fn output(ui: &mut egui::Ui, cx: &mut UiCx, verbose: bool) {
    let lines = cx.live(&LOG);
    let step = |l: &String| l.starts_with(['▸', '✔', '✖']);
    if !lines.iter().any(|l| verbose || step(l)) {
        return;
    }
    let pal = kit::colors(ui);
    ui.add_space(kit::theme::SPACE_M);
    ui.horizontal(|ui| {
        kit::caption(ui, "Output");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if kit::icon_button(ui, Icon::Copy, "Copy the whole output", true).clicked() {
                ui.ctx().copy_text(lines.join("\n"));
                cx.notify("Output copied");
            }
        });
    });
    egui::ScrollArea::vertical()
        .id_salt("install-output")
        .max_height(320.)
        .auto_shrink([false, true])
        .stick_to_bottom(true)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.;
            let font = egui::FontId::monospace(kit::theme::SMALL);
            for line in lines.iter().filter(|l| verbose || step(l)) {
                // Steps and the outcome stand out from the server's own lines.
                let color = match line.chars().next() {
                    Some('▸') => pal.foreground,
                    Some('✔') => pal.success,
                    Some('✖') => pal.danger,
                    _ => pal.muted,
                };
                let text = egui::RichText::new(line).font(font.clone()).color(color);
                ui.add(egui::Label::new(text).wrap());
            }
        });
}

/// A form's buttons under its fields, from the left, the main one first; its
/// status or error after them.
fn action_row(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let row = egui::vec2(ui.available_width(), kit::theme::CONTROL);
    ui.allocate_ui_with_layout(row, egui::Layout::left_to_right(egui::Align::Center), add);
}

fn text(ui: &mut egui::Ui, label: &str, help: &str, value: &mut String, placeholder: &str) {
    row(ui, label, help, FIELD, |ui| {
        kit::input(ui, label, value, placeholder, FIELD);
    });
}
fn secret(ui: &mut egui::Ui, label: &str, help: &str, value: &mut String, placeholder: &str) {
    row(ui, label, help, FIELD, |ui| {
        kit::password(ui, label, value, placeholder, FIELD);
    });
}
fn port(ui: &mut egui::Ui, label: &str, value: &mut u16) {
    row(ui, label, "", 70., |ui| {
        if let Some(p) = kit::checked_field(ui, label, &value.to_string(), "", 70., kit::port) {
            *value = p;
        }
    });
}
/// A settings row whose input has its full width from the first frame (a
/// text input alone only grows into the room the row gave it last time).
fn row(ui: &mut egui::Ui, label: &str, help: &str, width: f32, input: impl FnOnce(&mut egui::Ui)) {
    kit::settings_row(ui, label, help, |ui| {
        ui.set_min_width(width);
        input(ui);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_address_may_name_the_ssh_port() {
        let at = |address: &str| {
            let page = ServersPage {
                address: address.into(),
                ..ServersPage::default()
            };
            let a = page.access();
            (a.host, a.ssh_port)
        };
        assert_eq!(at("203.0.113.1"), ("203.0.113.1".into(), 22));
        assert_eq!(at("vps.example.com:2222"), ("vps.example.com".into(), 2222));
        assert_eq!(at("2001:db8::1"), ("2001:db8::1".into(), 22));
        assert_eq!(at("[2001:db8::1]"), ("2001:db8::1".into(), 22));
        assert_eq!(at("[2001:db8::1]:2222"), ("2001:db8::1".into(), 2222));
    }
}
