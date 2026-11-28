use super::*;

/// Single-line text input.
pub fn input(
    ui: &mut Ui,
    id: impl egui::AsIdSalt,
    value: &mut String,
    placeholder: &str,
    width: f32,
) -> Response {
    text_input(ui, id, value, placeholder, width, false)
}
/// [`input`] that hides what is typed.
pub fn password(
    ui: &mut Ui,
    id: impl egui::AsIdSalt,
    value: &mut String,
    placeholder: &str,
    width: f32,
) -> Response {
    text_input(ui, id, value, placeholder, width, true)
}
fn text_input(
    ui: &mut Ui,
    id: impl egui::AsIdSalt,
    value: &mut String,
    placeholder: &str,
    width: f32,
    secret: bool,
) -> Response {
    // The frame's stroke lies outside the asked width: take it off, so the
    // field ends where the layout planned (aligned with the cards below).
    let stroke = ui.visuals().widgets.inactive.bg_stroke.width;
    let width = (width * super::settings::stretch(ui) - 2. * stroke).max(24.);
    let r = ui
        .push_id(id, |ui| {
            ui.add(
                egui::TextEdit::singleline(value)
                    .desired_width(width)
                    // Keep the asked width when the row is short of room: a layout
                    // that measures its controls must see their real size.
                    .min_size(vec2(width, CONTROL))
                    .hint_text(placeholder)
                    .password(secret)
                    .margin(egui::Margin::symmetric(8, 5)),
            )
        })
        .inner;
    // Inside an [`invalid_scope`]: the first field says why.
    let unsaid = ui.data_mut(
        |d| match d.get_temp_mut_or_default::<Option<Wrong>>(wrong_id()) {
            Some(w) if !w.said => {
                w.said = true;
                Some(w.text.clone())
            }
            _ => None,
        },
    );
    if let Some(text) = unsaid {
        say(ui, &r, &text);
    }
    r
}

/// The error of the [`invalid_scope`] being drawn.
#[derive(Clone, Default)]
struct Wrong {
    text: String,
    said: bool,
}
fn wrong_id() -> egui::Id {
    egui::Id::unique("kit-wrong")
}

/// Say why `field` is wrong without moving anything: beside the field in a
/// settings row, else floating right under it.
fn say(ui: &mut Ui, field: &Response, text: &str) {
    if let Some(slot) = ui.data(|d| d.get_temp::<egui::Id>(super::settings::wrong_slot())) {
        ui.data_mut(|d| d.insert_temp(slot, text.to_owned()));
        return;
    }
    // Scrolled out of view: no message over the page header.
    if !ui.clip_rect().intersects(field.rect) {
        return;
    }
    let p = theme::palette(ui);
    let width = field.rect.width().max(220.);
    egui::Area::new(field.id.with("kit-wrong"))
        .order(egui::Order::Foreground)
        .fixed_pos(field.rect.left_bottom() + vec2(0., 3.))
        .interactable(false)
        .show(ui.ctx(), |ui| {
            egui::Frame::NONE
                .fill(p.background)
                .stroke(Stroke::new(1., p.tint(p.danger, 0.4)))
                .corner_radius(RADIUS_CONTROL)
                .inner_margin(egui::Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.set_max_width(width);
                    let text = RichText::new(text).size(theme::SMALL).color(p.danger);
                    ui.add(egui::Label::new(text).wrap());
                });
        });
}

/// Combo box over a closed set of values. Returns true when changed.
pub fn choice<T: Copy + Display + PartialEq>(
    ui: &mut Ui,
    id: impl egui::AsIdSalt,
    value: &mut T,
    options: &[T],
    width: f32,
    help: &str,
) -> bool {
    let before = *value;
    let response = select(ui, id, &value.to_string(), width, |ui| {
        for &option in options {
            ui.selectable_value(value, option, option.to_string());
        }
    });
    if !help.is_empty() {
        response.on_hover_text(help);
    }
    *value != before
}
/// Combo box with a fixed width; `menu` adds the options.
pub fn select(
    ui: &mut Ui,
    id: impl egui::AsIdSalt,
    selected: &str,
    width: f32,
    menu: impl FnOnce(&mut Ui),
) -> Response {
    ui.allocate_ui_with_layout(
        vec2(width, CONTROL),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().button_padding = vec2(8., 4.);
            egui::ComboBox::from_id_salt(id)
                .width(width)
                .height(320.)
                .truncate()
                .icon(|ui, rect, _, open| {
                    let ink = theme::palette(ui).muted;
                    crate::icons::paint_sized(
                        ui.painter(),
                        rect.center(),
                        if open {
                            Icon::ChevronUp
                        } else {
                            Icon::ChevronDown
                        },
                        12.,
                        ink,
                    );
                })
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    ui.set_min_width(width - 8.);
                    menu(ui)
                })
                .response
        },
    )
    .inner
}

/// A single-line TextEdit surrenders focus on Enter in the same frame.
pub fn submitted(ui: &Ui, response: &Response) -> bool {
    ui.is_enabled()
        && (response.has_focus() || response.lost_focus())
        && ui.input(|i| i.key_pressed(egui::Key::Enter))
}
/// Enter or blur: the moment an inline edit is saved.
/// A text field bound to a saved value: edits stay in a draft (kept across
/// frames) and the new text is returned once, on Enter or when focus leaves.
/// Escape restores the saved value.
pub fn field(
    ui: &mut Ui,
    id: impl egui::AsIdSalt,
    saved: &str,
    placeholder: &str,
    width: f32,
) -> Option<String> {
    checked_field(ui, id, saved, placeholder, width, |s| {
        Ok::<_, String>(s.to_owned())
    })
}
/// [`field`] whose text must pass `check` ([`port`]): the checked value comes
/// back once; a wrong one stays in the field, outlined in red with the reason
/// beside it, until it is fixed or Escape restores the saved value.
pub fn checked_field<T, E: Into<String>>(
    ui: &mut Ui,
    id: impl egui::AsIdSalt,
    saved: &str,
    placeholder: &str,
    width: f32,
    check: impl FnOnce(&str) -> Result<T, E>,
) -> Option<T> {
    let key = egui::Id::unique(("kit-field", &id));
    let wrong = key.with("error");
    let mut draft: String = ui
        .data(|d| d.get_temp(key))
        .unwrap_or_else(|| saved.to_owned());
    let r = input(ui, id, &mut draft, placeholder, width);
    let mut out = None;
    if r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        draft = saved.to_owned();
        ui.data_mut(|d| d.remove::<String>(wrong));
    }
    let done = committed(ui, &r);
    if done && draft != saved {
        match check(&draft) {
            Ok(v) => out = Some(v),
            Err(e) => ui.data_mut(|d| {
                d.insert_temp(wrong, e.into());
            }),
        }
    }
    if done && (out.is_some() || draft == saved) {
        ui.data_mut(|d| d.remove::<String>(wrong));
    }
    // The draft lives while it is edited or differs (a wrong one too).
    if out.is_none() && (r.has_focus() || draft != saved) {
        ui.data_mut(|d| d.insert_temp(key, draft));
    } else {
        ui.data_mut(|d| d.remove::<String>(key));
    }
    if let Some(e) = ui.data(|d| d.get_temp::<String>(wrong)) {
        outline(ui, &r);
        say(ui, &r, &e);
    }
    out
}
/// A port number from 1 to 65535.
pub fn port(text: &str) -> Result<u16, String> {
    match text.trim().parse::<u16>() {
        Ok(p) if p > 0 => Ok(p),
        _ => Err("Enter a port from 1 to 65535.".into()),
    }
}
fn outline(ui: &Ui, field: &Response) {
    ui.painter().rect_stroke(
        field.rect,
        theme::RADIUS_CONTROL,
        egui::Stroke::new(1., theme::palette(ui).danger),
        egui::StrokeKind::Inside,
    );
}
/// The one way to show wrong input (not a toast): with an `error`, every
/// field `add` draws is outlined in red and the first one says why, beside it
/// in a settings row or floating under it, so nothing below moves.
/// `kit::invalid_scope(ui, error.as_deref(), |ui| kit::input(ui, "link", &mut link, "Link", w))`
pub fn invalid_scope<R>(ui: &mut Ui, error: Option<&str>, add: impl FnOnce(&mut Ui) -> R) -> R {
    let wrong = error.map(|text| Wrong {
        text: text.to_owned(),
        said: false,
    });
    let outer = ui.data_mut(|d| {
        let outer = d.get_temp::<Option<Wrong>>(wrong_id()).flatten();
        d.insert_temp(wrong_id(), wrong);
        outer
    });
    // A scope with or without the error: the same spacing either way.
    let inner = ui
        .scope(|ui| {
            if error.is_some() {
                let stroke = egui::Stroke::new(1., theme::palette(ui).danger);
                let v = ui.visuals_mut();
                (v.widgets.inactive.bg_stroke, v.widgets.hovered.bg_stroke) = (stroke, stroke);
                // Also while typing in it.
                v.selection.stroke = stroke;
            }
            add(ui)
        })
        .inner;
    ui.data_mut(|d| d.insert_temp(wrong_id(), outer));
    inner
}
/// Why a form as a whole failed (could not connect, could not save), after
/// its buttons: one line, cut with "…" and whole on hover, so nothing moves.
pub fn form_error(ui: &mut Ui, text: &str) -> Response {
    let ink = theme::palette(ui).danger;
    let (r, cut) = text_label_with_elision(
        ui,
        RichText::new(text).size(theme::SMALL).color(ink),
        false,
        false,
    );
    if cut { r.on_hover_text(text) } else { r }
}
/// A problem that is not a wrong input (a port another app holds), under the
/// row it is about, with an optional action that fixes it ("Retry"); true
/// when the action is clicked. Wrong input goes through [`invalid_scope`].
pub fn field_error(ui: &mut Ui, text: &str, action: Option<&str>) -> bool {
    ui.add_space(-theme::SPACE_S);
    let clicked = ui
        .horizontal_wrapped(|ui| {
            let text = RichText::new(text)
                .size(theme::SMALL)
                .color(theme::palette(ui).danger);
            ui.add(egui::Label::new(text).wrap());
            action.is_some_and(|a| Button::ghost(a).tone(Tone::Accent).show(ui).clicked())
        })
        .inner;
    ui.add_space(theme::SPACE_M);
    clicked
}
pub fn committed(ui: &Ui, response: &Response) -> bool {
    ui.is_enabled() && (response.lost_focus() || submitted(ui, response))
}

/// One row of form fields sharing a width: text inputs split what the fixed
/// controls leave, a choice is as wide as its longest option. No pixel math
/// in plugins:
/// `kit::Fields::new(width).input("pattern", &mut r.pattern, "Domain").choice("route", &mut r.action, Route::ALL).show(ui)`
#[must_use]
pub struct Fields<'a> {
    width: f32,
    items: Vec<Field<'a>>,
}
type Draw<'a> = Box<dyn FnOnce(&mut Ui, f32) + 'a>;
enum Field<'a> {
    Input {
        id: &'static str,
        value: &'a mut String,
        placeholder: &'a str,
        help: &'a str,
    },
    /// Sized to fit `text` (e.g. the longest option).
    Fixed { text: String, draw: Draw<'a> },
}
impl<'a> Fields<'a> {
    pub fn new(width: f32) -> Self {
        Self {
            width,
            items: Vec::new(),
        }
    }
    /// A text input; `help` (if any) is its tooltip.
    pub fn input(mut self, id: &'static str, value: &'a mut String, placeholder: &'a str) -> Self {
        self.items.push(Field::Input {
            id,
            value,
            placeholder,
            help: "",
        });
        self
    }
    /// Tooltip of the last input.
    pub fn help(mut self, text: &'a str) -> Self {
        if let Some(Field::Input { help, .. }) = self.items.last_mut() {
            *help = text;
        }
        self
    }
    /// A combo box over `options`.
    pub fn choice<T: Copy + Display + PartialEq>(
        mut self,
        id: &'static str,
        value: &'a mut T,
        options: &'a [T],
    ) -> Self {
        let text = options
            .iter()
            .map(|o| o.to_string())
            .max_by_key(|t| t.chars().count())
            .unwrap_or_default();
        let draw = move |ui: &mut Ui, width: f32| {
            choice(ui, id, value, options, width, "");
        };
        self.items.push(Field::Fixed {
            text,
            draw: Box::new(draw),
        });
        self
    }
    /// A combo box over `(value, label)` pairs that sets a text value;
    /// `placeholder` shows while the value is none of them.
    pub fn options(
        mut self,
        id: &'static str,
        value: &'a mut String,
        options: Vec<(String, String)>,
        placeholder: &'a str,
    ) -> Self {
        let text = options
            .iter()
            .map(|(_, l)| l.clone())
            .chain([placeholder.to_owned()])
            .max_by_key(|t| t.chars().count())
            .unwrap_or_default();
        let draw = move |ui: &mut Ui, width: f32| {
            let shown = options
                .iter()
                .find(|(v, _)| v == value)
                .map_or(placeholder, |(_, l)| l.as_str());
            select(ui, id, shown, width, |ui| {
                for (v, label) in &options {
                    if ui.selectable_label(value == v, label).clicked() {
                        *value = v.clone();
                    }
                }
            });
        };
        self.items.push(Field::Fixed {
            text,
            draw: Box::new(draw),
        });
        self
    }
    /// Draw the row; true when Enter was pressed in an input.
    pub fn show(self, ui: &mut Ui) -> bool {
        let gap = theme::HORIZONTAL_GAP;
        // A fixed control: its text, the arrow and padding.
        let painter = ui.painter().clone();
        let fit = move |text: &str| {
            let font = FontId::proportional(theme::BODY);
            (painter
                .layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER)
                .size()
                .x
                + 44.)
                .clamp(90., 240.)
        };
        let natural: f32 = self
            .items
            .iter()
            .map(|f| {
                if let Field::Fixed { text, .. } = f {
                    fit(text) + gap
                } else {
                    0.
                }
            })
            .sum();
        let inputs = self
            .items
            .iter()
            .filter(|f| matches!(f, Field::Input { .. }))
            .count() as f32;
        // Too narrow (a phone): one field per line, full width, in the same order.
        let stacked = natural > 0.
            && (phone(ui) || (inputs > 0. && self.width - natural < inputs * (160. + gap)));
        // Choices give up width (down to their share) before inputs get narrower than 80.
        let room = self.width - inputs * (80. + gap);
        let scale = if natural > room && natural > 0. {
            (room / natural).max(0.5)
        } else if inputs == 0. && natural > 0. {
            // Only choices: they share the whole row, the button stays at its end.
            (self.width + gap) / natural
        } else {
            1.
        };
        let fixed = natural * scale;
        // `width` ends where the next control starts after one more gap, so
        // the fields together leave out the last gap only.
        let rest = if stacked {
            self.width
        } else if inputs > 0. {
            ((self.width - fixed + gap) / inputs - gap).max(60.)
        } else {
            0.
        };
        let width = self.width;
        let fit = move |text: &str| (fit(text) + gap) * scale - gap;
        let mut submitted = false;
        // `shared`: the width of a choice on a stacked line.
        let mut draw = |ui: &mut Ui, field: Field<'a>, shared: Option<f32>| match field {
            Field::Input {
                id,
                value,
                placeholder,
                help,
            } => {
                let r = input(ui, id, value, placeholder, rest);
                let r = if help.is_empty() {
                    r
                } else {
                    r.on_hover_text(help)
                };
                submitted |= self::submitted(ui, &r);
            }
            Field::Fixed { text, draw } => draw(ui, shared.unwrap_or_else(|| fit(&text))),
        };
        if stacked {
            // In the same order: an input a line at full width, choices next
            // to each other share a line (a type picked first stays first).
            let mut lines: Vec<Vec<Field<'a>>> = Vec::new();
            for f in self.items {
                let choice = matches!(f, Field::Fixed { .. });
                match lines.last_mut() {
                    Some(line) if choice && matches!(line[0], Field::Fixed { .. }) => line.push(f),
                    _ => lines.push(vec![f]),
                }
            }
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = theme::SPACE_S;
                for line in lines {
                    let n = line.len() as f32;
                    let shared = (width - gap * (n - 1.)) / n;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        line.into_iter().for_each(|f| draw(ui, f, Some(shared)));
                    });
                }
            });
        } else {
            self.items.into_iter().for_each(|f| draw(ui, f, None));
        }
        submitted
    }
}
