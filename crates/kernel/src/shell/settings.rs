//! The Settings page: General, a section per plugin, configuration files and About.
use super::*;

pub(super) fn settings(ui: &mut egui::Ui, cx: &mut UiCx) {
    kit::section(ui, "General", None);
    let mut theme_choice = *cx.get(&THEME);
    kit::settings_card(ui, |ui| {
        kit::settings_row(ui, "Theme", "", |ui| {
            if kit::segmented(
                ui,
                &mut theme_choice,
                &[
                    (Theme::System, "System"),
                    (Theme::Light, "Light"),
                    (Theme::Dark, "Dark"),
                ],
            ) {
                let k = cx.k.clone();
                tokio::spawn(async move {
                    let _ = k
                        .write(None, |w| {
                            w.set(&THEME, theme_choice);
                            Ok(())
                        })
                        .await;
                });
            }
        });
        if cx.s.can_exit {
            kit::settings_row(
                ui,
                "Application",
                "Closing the window keeps Homeport running in the background",
                |ui| {
                    if kit::Button::secondary("Quit Homeport").show(ui).clicked() {
                        cx.s.exit_requested = true;
                    }
                },
            );
        }
    });
    // Each plugin's settings under its own name, in plugin order.
    let list: Vec<_> = cx.k.reg.contributions(&SETTINGS_SECTIONS).to_vec();
    let mut plugins: Vec<usize> = Vec::new();
    for c in &list {
        if !plugins.contains(&c.plugin) {
            plugins.push(c.plugin);
        }
    }
    for plugin in plugins {
        kit::section(ui, cx.k.reg.plugins[plugin].name, None);
        kit::settings_card(ui, |ui| {
            for c in list.iter().filter(|c| c.plugin == plugin) {
                ui.push_id(&c.id, |ui| {
                    cx.scoped(Some(c.plugin), |cx| (c.view)(ui, cx, &()))
                });
            }
        });
    }
    kit::section(ui, "About", None);
    let status = cx.core_status();
    let p = theme::palette(ui);
    // Rows like every other section: the name left, the value and its
    // actions at the right edge.
    kit::settings_card(ui, |ui| {
        kit::settings_row(ui, "Version", "", |ui| {
            ui.label(format!("Homeport {}", crate::updates::VERSION));
            if Kernel::checks_updates() {
                update_check(ui, cx);
            }
        });
        let core = crate::updates::version_of(&status.version.clone().unwrap_or_default())
            .map(|v| v.iter().map(u32::to_string).collect::<Vec<_>>().join("."));
        kit::settings_row(ui, "Core", "", |ui| {
            ui.label(core.map_or_else(|| "Offline".to_owned(), |v| format!("mihomo {v}")));
        });
        let dir = cx.k.data_dir.display().to_string();
        kit::settings_row(ui, "Data folder", "", |ui| {
            kit::sized(ui, 240., |ui| kit::middle(ui, &dir, p.foreground));
            if kit::icon_button(ui, Icon::Copy, "Copy path", true).clicked() {
                ui.ctx().copy_text(dir.clone());
                cx.notify("Path copied");
            }
        });
    });
}

/// Explicit portable configuration import and export; no hidden backup schedule.
pub(super) fn configuration(ui: &mut egui::Ui, cx: &mut UiCx) {
    use crate::ui::FileAction;
    kit::page_header(ui, "Settings", "", |ui| {
        if kit::Button::secondary("Import…")
            .icon(Icon::Import)
            .enabled(!cx.s.file_busy)
            .show(ui)
            .clicked()
        {
            cx.s.file_action = Some(FileAction::Open {
                title: "Import configuration",
                extensions: &["sqlite3"],
                max_bytes: crate::ui::MAX_FILE_BYTES,
            });
            cx.s.file_busy = true;
        }
        if kit::Button::secondary("Export…")
            .icon(Icon::Export)
            .enabled(!cx.s.file_busy)
            .show(ui)
            .on_hover_text("Includes links and credentials.")
            .clicked()
        {
            cx.s.file_action = Some(FileAction::Export);
            cx.s.file_busy = true;
        }
    });

    if cx.s.checking.is_some() {
        kit::hint(ui, "Checking the configuration…");
    } else if cx.s.file_busy {
        kit::hint(ui, "File dialog open");
    }
    if let Some(config) = cx.s.incoming.clone() {
        kit::separator(ui);
        kit::tone_text(
            ui,
            "Replace current settings? Traffic will pause while the configuration is applied.",
            Tone::Warning,
        );
        kit::truncated(
            ui,
            format!("{} · {}", config.name, kit::bytes(config.size as u64)),
            None,
        );
        ui.horizontal_wrapped(|ui| {
            if kit::Button::ghost("Cancel").show(ui).clicked()
                || ui.input(|i| i.key_pressed(egui::Key::Escape))
            {
                cx.s.incoming = None;
            }
            if kit::Button::danger("Replace settings").show(ui).clicked() {
                cx.s.incoming = None;
                (cx.k.restore)(config);
            }
        });
    }
}

/// Beside the version: the last check's result and a button to check now.
fn update_check(ui: &mut egui::Ui, cx: &mut UiCx) {
    use crate::updates::UpdateCheck;
    let p = theme::palette(ui);
    let mut check = false;
    ui.add_space(theme::SPACE_S);
    match cx.k.update_check() {
        UpdateCheck::Unknown => {
            check = kit::Button::secondary("Check for updates")
                .icon(Icon::Refresh)
                .show(ui)
                .clicked();
        }
        UpdateCheck::Checking => {
            kit::spinner(ui);
            kit::hint(ui, "Checking…");
        }
        UpdateCheck::Latest => {
            kit::icon(ui, Icon::Check, 14., p.success);
            note(ui, "Up to date", p.success);
            check = kit::icon_button(ui, Icon::Refresh, "Check again", true).clicked();
        }
        UpdateCheck::Available(u) => {
            if kit::Button::primary(&format!("Download {}", u.version))
                .icon(Icon::Open)
                .show(ui)
                .on_hover_text("Open the release page")
                .clicked()
            {
                ui.ctx().open_url(egui::OpenUrl::new_tab(&u.url));
            }
        }
        UpdateCheck::Failed(why) => {
            note(ui, "Couldn't check", p.danger).on_hover_text(why);
            check = kit::Button::secondary("Try again")
                .icon(Icon::Refresh)
                .show(ui)
                .clicked();
        }
    }
    if check {
        cx.k.check_updates();
    }
}
/// A short note on one line (a wrapping one would grow the row).
fn note(ui: &mut egui::Ui, text: &str, ink: egui::Color32) -> egui::Response {
    ui.add(egui::Label::new(egui::RichText::new(text).size(theme::SMALL).color(ink)).extend())
}
