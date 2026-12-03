use super::*;

/// One "label  value" line with the shared label column ([`theme::LABEL_WIDTH`]).
/// Long values are truncated; hovering the line offers a copy button.
pub fn property(ui: &mut Ui, label: &str, value: &str) {
    property_with(ui, label, |ui| {
        let p = theme::palette(ui);
        let long = value.chars().count() > 24;
        let id = ui.scope_id().with(("property", label));
        let hovered = ui
            .data(|d| d.get_temp::<Rect>(id))
            .is_some_and(|r| ui.rect_contains_pointer(r));
        let tracks: &[Track] = if long {
            &[Track::Fill(0.), Track::Fixed(CONTROL)]
        } else {
            &[Track::Fill(0.)]
        };
        Line::new(tracks).height(20.).show(ui, |cells| {
            cells.cell(|ui| {
                truncated(ui, RichText::new(value).color(p.foreground), None);
                let rect = ui.max_rect().expand2(vec2(30., 2.));
                ui.data_mut(|d| d.insert_temp(id, rect));
            });
            if long {
                cells.cell(|ui| {
                    if (hovered || ui.ctx().memory(|m| m.has_focus(id)))
                        && icon_button(ui, Icon::Copy, "Copy", true).clicked()
                    {
                        ui.ctx().copy_text(value.to_owned());
                    }
                });
            }
        });
    });
}
/// A property line with a custom value (a tag, colored text…).
pub fn property_with(ui: &mut Ui, label: &str, value: impl FnOnce(&mut Ui)) {
    let p = theme::palette(ui);
    Line::new([Track::Fixed(theme::LABEL_WIDTH), Track::Fill(0.)])
        .height(22.)
        .show(ui, |cells| {
            cells.cell(|ui| {
                ui.add(
                    egui::Label::new(RichText::new(label).size(theme::SMALL).color(p.muted))
                        .truncate(),
                );
            });
            // Properties are never compact, also in a row's expanded details.
            cells.cell(|ui| outside_row(ui, value));
        });
}
/// A status line: a colored icon before wrapping text ("Listener · Running").
pub fn property_status(ui: &mut Ui, label: &str, icon: Icon, color: Color32, text: &str) {
    let p = theme::palette(ui);
    property_with(ui, label, |ui| {
        ui.spacing_mut().item_spacing.x = STATUS_GAP;
        super::icon(ui, icon, STATUS_ICON, color);
        ui.add(egui::Label::new(RichText::new(text).color(p.foreground)).wrap());
    });
}
/// An action under a [`property_status`], where its text starts.
pub fn property_action<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let mut out = None;
    property_with(ui, "", |ui| {
        ui.add_space(STATUS_ICON + STATUS_GAP);
        out = Some(add(ui));
    });
    out.expect("property_with runs its content")
}
const STATUS_ICON: f32 = 14.;
const STATUS_GAP: f32 = 6.;
/// Label → value lines.
pub fn properties(ui: &mut Ui, id: impl egui::AsIdSalt, rows: &[(String, String)]) {
    ui.push_id(id, |ui| {
        ui.spacing_mut().item_spacing.y = 0.;
        for (k, v) in rows {
            property(ui, k, v);
        }
    });
}
/// A "More details" disclosure; `add` draws the hidden content.
pub fn disclosure(ui: &mut Ui, id: impl egui::AsIdSalt, label: &str, add: impl FnOnce(&mut Ui)) {
    let id = egui::Id::unique(("kit-disclosure", id));
    let mut open: bool = ui.data(|d| d.get_temp(id)).unwrap_or(false);
    let p = theme::palette(ui);
    let r = ui.horizontal(|ui| {
        let (rect, r) =
            ui.allocate_exact_size(vec2(ui.available_width().min(160.), 22.), Sense::click());
        let ink = if r.hovered() { p.foreground } else { p.muted };
        crate::icons::paint_sized(
            ui.painter(),
            pos2(rect.left() + 6., rect.center().y),
            if open {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            },
            12.,
            ink,
        );
        let g =
            ui.painter()
                .layout_no_wrap(label.to_owned(), FontId::proportional(theme::SMALL), ink);
        ui.painter().galley(
            pos2(rect.left() + 16., rect.center().y - g.size().y / 2.),
            g,
            ink,
        );
        focus_ring(ui, &r);
        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, open, label));
        r
    });
    if r.inner.clicked() {
        open = !open;
        ui.data_mut(|d| d.insert_temp(id, open));
    }
    if open {
        add(ui);
    }
}
/// Labelled metrics side by side: caption above a value. Tiles too narrow
/// for their caption wrap into even rows (2 × 2 on a phone, never 2 + 1).
pub fn stats(ui: &mut Ui, items: &[(&str, String, Option<Color32>)]) {
    const MIN_TILE: f32 = 80.;
    let p = theme::palette(ui);
    if items.is_empty() {
        return;
    }
    let gap = theme::SPACE_S;
    let fit = ((ui.available_width() + gap) / (MIN_TILE + gap))
        .floor()
        .max(1.) as usize;
    let per_row = (1..=fit.min(items.len()))
        .rev()
        .find(|n| items.len().is_multiple_of(*n))
        .unwrap_or(1);
    let width = ((ui.available_width() - gap * (per_row as f32 - 1.)) / per_row as f32).floor();
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = gap;
        for line in items.chunks(per_row) {
            stats_row(ui, &p, line, width, gap);
        }
    });
}
fn stats_row(
    ui: &mut Ui,
    p: &crate::Palette,
    items: &[(&str, String, Option<Color32>)],
    width: f32,
    gap: f32,
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for (label, value, color) in items {
            // Plain text: the stats sit in a card already, a tile would nest another.
            let (rect, _) = ui.allocate_exact_size(vec2(width, 40.), Sense::hover());
            let inner = rect.shrink2(vec2(0., 5.));
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(inner)
                    .layout(Layout::top_down(Align::Min)),
            );
            child.spacing_mut().item_spacing.y = 1.;
            child.add(
                egui::Label::new(RichText::new(*label).size(theme::CAPTION).color(p.muted))
                    .truncate(),
            );
            child.add(
                egui::Label::new(
                    bold(value.clone(), theme::BODY).color(color.unwrap_or(p.foreground)),
                )
                .truncate(),
            );
        }
    });
}
