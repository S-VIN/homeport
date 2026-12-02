//! The one page of the plugin (the proxy, its servers and its routing
//! rules), its status chip and panel.
use crate::*;
use homeport_kernel::{
    kit::{self, theme},
    ui::{Field, ListEditor},
};
use routing::Route;

/// Phosphor "path": traffic on a route of its own.
const ICON: Icon = Icon::Glyph('\u{E39C}');
const DELAY: f32 = 64.;
const ACTION: f32 = 112.;

pub(crate) fn register(p: &mut Setup) {
    p.page_fn(
        PageSpec {
            title: "Second proxy",
            icon: ICON,
            order: 36,
        },
        page,
    );
    p.fill(&STATUS, "second-proxy", 25, status_chip);
    p.fill(&PANELS, "second-proxy", 25, panel);
}

fn address(s: &Settings) -> String {
    format!("127.0.0.1:{}", s.port)
}

/// Where the second proxy sends traffic; red while its port is down.
fn status_chip(ui: &mut egui::Ui, cx: &mut UiCx, _: &()) {
    let s = cx.get(&SETTINGS);
    if !s.enabled {
        return;
    }
    let pal = kit::colors(ui);
    let selected = (*cx.get(&SELECTED)).clone();
    let (color, text) = if listener_error(&cx.core_status()).is_some() {
        (pal.danger, "Second proxy: port failed".to_owned())
    } else {
        match selected {
            Some(name) => (pal.success, format!("Second proxy · {name}")),
            None => (pal.warning, "Second proxy · no server".to_owned()),
        }
    };
    cx.status_chip(
        ui,
        kit::Lead::Icon(ICON, color),
        &text,
        &format!("Second proxy on {}", address(&s)),
    );
}

/// The address with a copy button, the server and a failed port.
fn panel(ui: &mut egui::Ui, cx: &mut UiCx, _: &()) {
    let s = (*cx.get(&SETTINGS)).clone();
    // The page shows the same.
    if !s.enabled || cx.on_page(&PLUGIN) {
        return;
    }
    let pal = kit::colors(ui);
    homeport_kernel::shell::panel_title_page(ui, cx, "Second proxy", &PLUGIN);
    let failed = listener_error(&cx.core_status());
    kit::row_line(ui, theme::CONTROL, |ui| {
        ui.spacing_mut().item_spacing.x = 6.;
        kit::dot(
            ui,
            if failed.is_some() {
                pal.danger
            } else {
                pal.success
            },
        );
        ui.label(address(&s));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            copy_button(ui, cx, &s);
        });
    });
    match (*cx.get(&SELECTED)).clone() {
        Some(name) => kit::property(ui, "Server", &name),
        None => kit::property_status(
            ui,
            "Server",
            Icon::Warning,
            pal.warning,
            "None: traffic is blocked",
        ),
    }
    if let Some(e) = failed {
        kit::tone_text(ui, e, kit::Tone::Danger);
    }
}

fn copy_button(ui: &mut egui::Ui, cx: &mut UiCx, s: &Settings) {
    if kit::icon_button(ui, Icon::Copy, "Copy address", s.enabled).clicked() {
        ui.ctx().copy_text(address(s));
        cx.notify("Address copied");
    }
}

fn page(ui: &mut egui::Ui, cx: &mut UiCx) {
    let settings = (*cx.get(&SETTINGS)).clone();
    let loaded = cx.get(&LOADED);
    let selected = (*cx.get(&SELECTED)).clone();
    let core_ok = cx.core_status().running();
    let counter = match (&selected, settings.enabled) {
        (_, false) => "Off".to_owned(),
        (Some(name), true) => format!("{} · {name}", address(&settings)),
        (None, true) => format!("{} · no server", address(&settings)),
    };
    cx.page_header(ui, &counter, |ui, cx| {
        if !loaded.servers.is_empty() {
            cx.job_button(ui, Icon::Gauge, "Test", core_ok && settings.enabled, || {
                TestAll
            });
        }
        if !settings.subscription.trim().is_empty() {
            cx.job_button(ui, Icon::Refresh, "Refresh", true, || Refresh);
        }
    });
    if let Some(e) = &loaded.error {
        kit::banner(
            ui,
            kit::Tone::Warning,
            &format!("Refresh failed: {e}"),
            None,
        );
    }
    kit::page_scroll(ui, "second-proxy", |ui| {
        proxy_settings(ui, cx, &settings);
        let note = (loaded.updated)
            .map(|t| format!("Updated {}", kit::age(t)))
            .unwrap_or_default();
        kit::section_note(ui, "Servers", &note, None);
        servers_list(ui, cx, &loaded.servers, selected.as_deref(), core_ok);
        kit::section(
            ui,
            "Routing",
            Some("Rules of this proxy only; the first match wins. The rest goes to its server."),
        );
        rules(ui, cx);
    });
}

fn proxy_settings(ui: &mut egui::Ui, cx: &mut UiCx, s: &Settings) {
    let error = listener_error(&cx.core_status()).filter(|_| s.enabled);
    kit::settings_card(ui, |ui| {
        let mut on = s.enabled;
        kit::settings_row(ui, "Enabled", "", |ui| {
            if kit::toggle_named(ui, &mut on, "", "Second proxy").changed() {
                cx.update("enabled", &SETTINGS, move |s| s.enabled = on);
            }
        });
        kit::settings_row(ui, "Port", "HTTP and SOCKS5 on 127.0.0.1", |ui| {
            if let Some(p) =
                kit::checked_field(ui, "port", &s.port.to_string(), "20809", 70., kit::port)
            {
                cx.update("port", &SETTINGS, move |s| s.port = p);
            }
            copy_button(ui, cx, s);
        });
        kit::settings_row(ui, "Subscription", "", |ui| {
            if s.subscription.contains('\n') {
                // A file's contents do not fit a one-line field.
                kit::hint(ui, "Imported file");
                if kit::icon_button(ui, Icon::Close, "Remove subscription", true).clicked() {
                    cx.update("subscription", &SETTINGS, |s| s.subscription.clear());
                }
            } else if let Some(url) = kit::field(
                ui,
                "subscription",
                &s.subscription,
                "https://… or vless://…",
                260.,
            ) {
                let url = url.trim().to_owned();
                cx.update("subscription", &SETTINGS, move |s| s.subscription = url);
            }
            if kit::icon_button(
                ui,
                Icon::Import,
                "Import subscription file",
                cx.can_choose_file(),
            )
            .clicked()
            {
                subscriptions::choose_source_file(cx, "Import subscription file", |cx, text| {
                    let subscription = text.to_owned();
                    cx.update("subscription", &SETTINGS, move |s| {
                        s.subscription = subscription
                    });
                });
            }
            let saved = !s.subscription.trim().is_empty();
            if kit::icon_button(ui, Icon::Copy, "Copy subscription", saved).clicked() {
                ui.ctx().copy_text(s.subscription.clone());
                cx.notify("Subscription copied");
            }
        });
    });
    if let Some(e) = error {
        kit::banner(ui, kit::Tone::Danger, &e, None);
    }
}

fn servers_list(
    ui: &mut egui::Ui,
    cx: &mut UiCx,
    list: &[servers::Proxy],
    selected: Option<&str>,
    core_ok: bool,
) {
    let delays = cx.live(&DELAYS);
    let mut choice = None;
    kit::list_card(ui, |ui| {
        if list.is_empty() {
            kit::empty_with(
                ui,
                ICON,
                "No servers yet",
                "Paste a subscription link above or import a subscription file.",
            );
            return;
        }
        let mut seen = std::collections::HashSet::new();
        for (i, s) in list.iter().enumerate() {
            // A name is the server's identity here: the first one of a name counts.
            if !seen.insert(s.name.as_str()) {
                continue;
            }
            let on = selected == Some(s.name.as_str());
            kit::row(ui, i, on, |ui, _| {
                kit::row_line(ui, theme::ROW, |ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        kit::action_cell(ui, ACTION, |ui| {
                            let (label, icon) = if on {
                                ("Disconnect", Icon::Disconnect)
                            } else {
                                ("Connect", Icon::Link)
                            };
                            let r = kit::Button::secondary(label)
                                .icon(icon)
                                .width(ACTION)
                                .enabled(on || core_ok)
                                .show(ui)
                                .on_disabled_hover_text("Core offline");
                            if r.clicked() {
                                choice = Some((!on).then(|| s.name.clone()));
                            }
                        });
                        kit::cell_right(ui, DELAY, |ui| delay(ui, delays.get(&s.name)));
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            kit::badge(
                                ui,
                                &s.protocol.to_string().to_uppercase(),
                                kit::Tone::Neutral,
                            );
                            kit::truncated(ui, s.name.as_str(), None);
                        });
                    });
                });
            });
        }
    });
    if let Some(name) = choice {
        cx.submit("select", Select(name));
    }
}

fn delay(ui: &mut egui::Ui, result: Option<&std::result::Result<u32, String>>) {
    match result {
        Some(Ok(ms)) => {
            let tone = if *ms < 800 {
                kit::Tone::Success
            } else {
                kit::Tone::Warning
            };
            kit::tone_text(ui, format!("{ms} ms"), tone);
        }
        Some(Err(e)) => {
            kit::tone_text(ui, "Failed", kit::Tone::Danger).on_hover_text(e);
        }
        None => {}
    }
}

choices!(
    /// The type picked in the add bar; it only decides what to type.
    enum Kind {
        Domain => "Domain",
        Ip => "IP",
        Everything => "Everything",
    }
);
fn kind(pattern: &str) -> Kind {
    match routing::rule_pattern(pattern) {
        Ok((p, _)) if p == "*" => Kind::Everything,
        Ok((_, Some(_))) => Kind::Ip,
        _ => Kind::Domain,
    }
}

fn rule_fields(ui: &mut egui::Ui, r: &mut Rule, width: f32) -> bool {
    let key = ui.scope_id().with("rule-kind");
    let kind: Kind = ui.data(|d| d.get_temp(key)).unwrap_or(Kind::Domain);
    let mut picked = kind;
    let mut value = if r.pattern == "*" {
        String::new()
    } else {
        r.pattern.clone()
    };
    let fields = kit::Fields::new(width).choice("kind", &mut picked, Kind::ALL);
    let fields = match kind {
        Kind::Domain => fields
            .input("pattern", &mut value, "example.org or *tube*")
            .help("example.org also covers its subdomains; =example.org only that name; * matches any text."),
        Kind::Ip => fields.input("pattern", &mut value, "10.0.0.0/8, 1.2.3.4 or 192.168.*"),
        Kind::Everything => fields,
    };
    let enter = fields.choice("route", &mut r.action, Route::ALL).show(ui);
    if picked != kind {
        ui.data_mut(|d| d.insert_temp(key, picked));
    }
    r.pattern = match picked {
        Kind::Everything => "*".to_owned(),
        _ => value.trim().to_owned(),
    };
    enter && !r.pattern.is_empty()
}

fn rules(ui: &mut egui::Ui, cx: &mut UiCx) {
    ListEditor::new(&RULES)
        .add_form(
            "Add routing rule",
            || Rule {
                id: Id::random(),
                pattern: String::new(),
                action: Route::Proxy,
            },
            rule_fields,
        )
        .leading("Type", 76., |ui, _, r: &Rule| {
            kit::badge(ui, &kind(&r.pattern).to_string(), kit::Tone::Neutral);
        })
        .column(Field::edit(
            "Pattern",
            "Domain, IP or network",
            |r: &mut Rule| &mut r.pattern,
        ))
        .column(Field::choice(
            "Route",
            120.,
            |r: &mut Rule| &mut r.action,
            Route::ALL,
        ))
        .subtitle(|rows, i| {
            rows[..i].iter().any(|r| r.pattern == "*").then(|| {
                (
                    "Never used: the * rule above matches everything first".into(),
                    kit::Tone::Warning,
                )
            })
        })
        .empty(
            Icon::ArrowsSplit,
            "No routing rules",
            "All traffic of this proxy goes to its server until you add a rule.",
        )
        .show(ui, cx);
}
