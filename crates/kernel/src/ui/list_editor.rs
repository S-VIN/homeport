//! One editor for every ordered list a plugin registers with `Setup::list`:
//! add bar, a list card with column captions, inline edit (Enter/blur saves,
//! Esc discards), reorder, delete, drafts that survive errors and
//! "Saving…/Saved" feedback. Row actions stay faint until the row is hovered.
use super::{Local, UiCx};
use crate::{
    Id, Record, State,
    columns::Columns,
    kit::{self, Emphasis, Icon, Line, Tone, Track, theme},
    list::{Add, Edit, Move, Remove, Save},
};
use egui::{Color32, Ui};

type Lens<T> = fn(&mut T) -> &mut String;

/// A column of a [`ListEditor`] row: one field of the item.
pub struct Field<'s, T> {
    title: &'s str,
    /// `None` shares the room the other columns leave.
    width: Option<f32>,
    /// Right-align the caption and content (numbers).
    right: bool,
    kind: Kind<'s, T>,
}
enum Kind<'s, T> {
    Text {
        text: Box<dyn Fn(&T) -> String + 's>,
        color: Option<Box<dyn Fn(&Ui, &T) -> Color32 + 's>>,
    },
    Edit {
        lens: Lens<T>,
        placeholder: &'s str,
        display: Option<Box<dyn Fn(&T) -> String + 's>>,
        color: Option<Box<dyn Fn(&Ui, &T) -> Color32 + 's>>,
    },
    Widget(Box<dyn Fn(&mut Ui, &mut T) -> bool + 's>),
    Custom(Box<dyn Fn(&mut Ui, &mut UiCx, &T) + 's>),
}
impl<'s, T: 's> Field<'s, T> {
    /// Read-only text.
    pub fn text(title: &'s str, text: impl Fn(&T) -> String + 's) -> Self {
        Self {
            title,
            width: None,
            right: false,
            kind: Kind::Text {
                text: Box::new(text),
                color: None,
            },
        }
    }
    /// Text shown normally and edited inline after the pencil.
    pub fn edit(title: &'s str, placeholder: &'s str, lens: Lens<T>) -> Self {
        Self {
            title,
            width: None,
            right: false,
            kind: Kind::Edit {
                lens,
                placeholder,
                display: None,
                color: None,
            },
        }
    }
    /// A control that saves immediately when it changes (choice, toggle…).
    pub fn widget(title: &'s str, width: f32, f: impl Fn(&mut Ui, &mut T) -> bool + 's) -> Self {
        Self {
            title,
            width: Some(width),
            right: false,
            kind: Kind::Widget(Box::new(f)),
        }
    }
    /// A combo box over a closed set; saves on change.
    pub fn choice<C: Copy + PartialEq + std::fmt::Display + 'static>(
        title: &'s str,
        width: f32,
        lens: fn(&mut T) -> &mut C,
        options: &'static [C],
    ) -> Self {
        Self::widget(title, width, move |ui, item| {
            kit::choice(
                ui,
                "choice",
                lens(item),
                options,
                ui.available_width().min(width),
                "",
            )
        })
    }
    /// Anything else (read-only).
    pub fn custom(title: &'s str, width: f32, f: impl Fn(&mut Ui, &mut UiCx, &T) + 's) -> Self {
        Self {
            title,
            width: Some(width),
            right: false,
            kind: Kind::Custom(Box::new(f)),
        }
    }
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }
    /// Right-aligned column (numbers).
    pub fn right(mut self) -> Self {
        self.right = true;
        self
    }
    /// What the cell shows when not editing (default: the edited text).
    pub fn display(mut self, f: impl Fn(&T) -> String + 's) -> Self {
        match &mut self.kind {
            Kind::Edit { display, .. } => *display = Some(Box::new(f)),
            Kind::Text { text, .. } => *text = Box::new(f),
            _ => {}
        }
        self
    }
    pub fn color(mut self, f: impl Fn(&Ui, &T) -> Color32 + 's) -> Self {
        match &mut self.kind {
            Kind::Edit { color, .. } | Kind::Text { color, .. } => *color = Some(Box::new(f)),
            _ => {}
        }
        self
    }
}

type Fields<'s, T> = Box<dyn FnMut(&mut Ui, &mut T) -> bool + 's>;
type Subtitle<'s, T> = Box<dyn Fn(&[T], usize) -> Option<(String, Tone)> + 's>;
type Leading<'s, T> = (&'s str, f32, Box<dyn Fn(&mut Ui, &mut UiCx, &T) + 's>);

pub struct ListEditor<'s, T: Record> {
    state: &'static State<Vec<T>>,
    columns: Vec<Field<'s, T>>,
    add: Option<(&'s str, Box<dyn Fn() -> T + 's>, Fields<'s, T>)>,
    add_action: Option<(kit::IconButton<'s>, Box<dyn FnOnce(&mut UiCx) + 's>)>,
    ordered: bool,
    empty: Option<(Icon, &'s str, &'s str)>,
    subtitle: Option<Subtitle<'s, T>>,
    leading: Option<Leading<'s, T>>,
    headers: bool,
    added: Option<&'static Columns<T>>,
}

/// The main column keeps at least this much before the fixed-width columns
/// move to a line below.
const MIN_FILL: f32 = 160.;

impl<'s, T: Record> ListEditor<'s, T> {
    pub fn new(state: &'static State<Vec<T>>) -> Self {
        Self {
            state,
            columns: Vec::new(),
            add: None,
            add_action: None,
            ordered: true,
            empty: None,
            subtitle: None,
            leading: None,
            headers: true,
            added: None,
        }
    }
    pub fn column(mut self, c: Field<'s, T>) -> Self {
        self.columns.push(c);
        self
    }
    /// Let other plugins add columns ([`Setup::column`](crate::Setup::column)):
    /// they follow the list's own ones.
    pub fn columns_from(mut self, list: &'static Columns<T>) -> Self {
        self.added = Some(list);
        self
    }
    /// Add bar above the list. `fields` draws inputs for the draft (they fill
    /// the room the Add button leaves, e.g. with `kit::Fields`) and returns
    /// true on Enter.
    pub fn add_form(
        mut self,
        label: &'s str,
        new: impl Fn() -> T + 's,
        fields: impl FnMut(&mut Ui, &mut T) -> bool + 's,
    ) -> Self {
        self.add = Some((label, Box::new(new), Box::new(fields)));
        self
    }
    /// Place one compact action beside Add, including on phone layouts.
    pub fn add_action(
        mut self,
        button: kit::IconButton<'s>,
        run: impl FnOnce(&mut UiCx) + 's,
    ) -> Self {
        self.add_action = Some((button, Box::new(run)));
        self
    }
    /// Hide the reorder arrows (order still persists).
    pub fn unordered(mut self) -> Self {
        self.ordered = false;
        self
    }
    pub fn no_headers(mut self) -> Self {
        self.headers = false;
        self
    }
    /// Compact empty state: icon and title.
    pub fn empty(mut self, icon: Icon, title: &'s str, next: &'s str) -> Self {
        self.empty = Some((icon, title, next));
        self
    }
    /// A second line under the first column: status, errors, warnings.
    pub fn subtitle(mut self, f: impl Fn(&[T], usize) -> Option<(String, Tone)> + 's) -> Self {
        self.subtitle = Some(Box::new(f));
        self
    }
    /// A fixed-width marker before the first column (a color dot, a type
    /// badge); `title` heads it like a column's ("" for none).
    pub fn leading(
        mut self,
        title: &'s str,
        width: f32,
        f: impl Fn(&mut Ui, &mut UiCx, &T) + 's,
    ) -> Self {
        self.leading = Some((title, width, Box::new(f)));
        self
    }

    /// State of this list's editor in the session.
    fn local<V: Clone + Send + Sync + 'static>(
        &self,
        cx: &UiCx,
        key: impl std::hash::Hash + std::fmt::Debug,
    ) -> Local<V> {
        cx.local(("list-editor", self.state.name, key))
    }

    pub fn show(mut self, ui: &mut Ui, cx: &mut UiCx) {
        for c in self.added.map_or(Vec::new(), |list| cx.added(ui, list)) {
            let cell = c.cell.clone();
            let column = Field::custom(
                c.column.title,
                crate::columns::COLUMN_WIDTH,
                move |ui, cx, item| cx.scoped(Some(c.plugin), |cx| cell(ui, cx, item)),
            );
            self.columns.push(column.right());
        }
        let open = self.local::<Option<Id>>(cx, "editing");
        let mut editing = open.get().flatten();
        if ui.input(|i| i.key_pressed(egui::Key::Escape))
            && let Some(id) = editing.take()
        {
            // A closed editor takes its error with it.
            self.local::<String>(cx, ("error", id)).clear();
        }
        self.add_bar(ui, cx);
        let rows = cx.get(self.state);
        kit::list_card(ui, |ui| {
            if self.headers && !rows.is_empty() && self.columns.iter().any(|c| !c.title.is_empty())
            {
                kit::list_header(ui, |ui| self.header(ui));
            }
            if rows.is_empty() {
                if let Some((icon, title, next)) = self.empty {
                    kit::empty_with(ui, icon, title, next);
                }
                return;
            }
            egui::ScrollArea::vertical()
                .id_salt(("list-rows", self.state.name))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for (index, item) in rows.iter().enumerate() {
                        let row = RowView {
                            item,
                            index,
                            len: rows.len(),
                            id: item.id(),
                            editing: editing == Some(item.id()),
                            phone: kit::phone(ui),
                            subtitle: self.subtitle.as_ref().and_then(|f| f(&rows, index)),
                        };
                        self.row(ui, cx, &row, &mut editing);
                    }
                });
        });
        open.set(editing);
    }

    fn add_bar(&mut self, ui: &mut Ui, cx: &mut UiCx) {
        let draft_state = self.local::<T>(cx, "new");
        let error_state = self.local::<String>(cx, "add-error");
        let Some((label, new, fields)) = &mut self.add else {
            return;
        };
        let mut draft: T = draft_state.get().unwrap_or_else(&**new);
        let key = (self.state.name, "add");
        match cx.outcome(key) {
            Some(Ok(())) => draft = new(),
            Some(Err(e)) => error_state.set(e),
            None => {}
        }
        let error = error_state.get();
        let before = draft.clone();
        let (button, run) = self.add_action.take().unzip();
        let (add, secondary) = kit::add_bar(ui, label, !cx.pending(key), button, |ui| {
            kit::invalid_scope(ui, error.as_deref(), |ui| fields(ui, &mut draft))
        });
        if let Some(run) = run.filter(|_| secondary) {
            run(cx);
        }
        // The error is about what was submitted: editing the draft clears it.
        if add || draft != before {
            error_state.clear();
        }
        if add {
            cx.submit(key, Add::new(self.state, draft.clone()));
        }
        draft_state.set(draft);
    }

    /// Whether the fixed-width columns wrap to a line below: the main column
    /// would get less than [`MIN_FILL`] even with text columns cut to half.
    fn stacked(&self, ui: &Ui) -> bool {
        let tracks = self.tracks(ui, |c| match c.width {
            None => Track::Fill(MIN_FILL),
            Some(w) if c.is_text() => Track::Shrink(w),
            Some(w) => Track::Fixed(w),
        });
        !kit::fits(ui, &tracks)
    }
    /// Tracks of the main line: the marker, the columns `column` sizes and the actions.
    fn tracks(&self, ui: &Ui, column: impl Fn(&Field<'_, T>) -> Track) -> Vec<Track> {
        let leading = self.leading.as_ref().map(|(_, w, _)| Track::Fixed(*w));
        let actions = Track::Fixed(self.actions_width(kit::phone(ui)));
        (leading.into_iter())
            .chain(self.columns.iter().map(column))
            .chain([actions])
            .collect()
    }
    /// The main line: without the columns that `stacked` moves below.
    fn main_tracks(&self, ui: &Ui, stacked: bool) -> Vec<Track> {
        let leading = self.leading.as_ref().map(|(_, w, _)| Track::Fixed(*w));
        let actions = Track::Fixed(self.actions_width(kit::phone(ui)));
        let columns = (self.columns.iter())
            .filter(|c| on(c, Line_::Main, stacked))
            .map(|c| match c.width {
                // On one line, text columns give way before it gets narrower.
                None if !stacked => Track::Fill(MIN_FILL),
                None => Track::Fill(0.),
                Some(w) if c.is_text() => Track::Shrink(w),
                Some(w) => Track::Fixed(w),
            });
        (leading.into_iter())
            .chain(columns)
            .chain([actions])
            .collect()
    }
    /// The line below a stacked row: under the marker, text columns share the
    /// row and controls keep their width at its right edge.
    fn below_tracks(&self) -> Vec<Track> {
        let leading = self.leading.as_ref().map(|(_, w, _)| Track::Fixed(*w));
        let below = self.columns.iter().filter(|c| on(c, Line_::Below, true));
        let text = below.clone().any(|c| c.is_text());
        let columns = below.map(|c| match c.width {
            Some(_) if c.is_text() => Track::Fill(0.),
            Some(w) => Track::Fixed(w),
            None => Track::Fill(0.),
        });
        // Without text to stretch, an empty cell pushes the controls right.
        let spacer = (!text).then_some(Track::Fill(0.));
        (leading.into_iter()).chain(spacer).chain(columns).collect()
    }
    /// Row actions sit edge to edge: order arrows, edit, delete; on a phone
    /// one button opens them as a menu.
    fn actions_width(&self, phone: bool) -> f32 {
        let n = if self.ordered { 2. } else { 0. } + if self.editable() { 1. } else { 0. } + 1.;
        (if phone { 1. } else { n }) * theme::CONTROL
    }

    /// The row's actions: edit clicked, and a move or delete asked.
    fn actions(&self, ui: &mut Ui, row: &RowView<'_, T>, emphasis: Emphasis) -> (bool, Acted) {
        let mut act = Acted::default();
        let mut edit = false;
        let (icon, label) = if row.editing {
            (Icon::Check, "Close editor")
        } else {
            (Icon::Edit, "Edit")
        };
        ui.spacing_mut().item_spacing.x = 0.;
        let phone = kit::phone(ui);
        if phone && row.editing {
            // The fields take full lines below; only closing stays in reach.
            edit = kit::IconButton::new(icon, label).show(ui).clicked();
            return (edit, act);
        }
        if phone && (self.ordered || self.editable()) {
            kit::row_menu(ui, emphasis, |ui| {
                if self.ordered {
                    if kit::menu_item(ui, Icon::Up, "Move up", row.index > 0, false) {
                        act.moved = Some(true);
                    }
                    if kit::menu_item(ui, Icon::Down, "Move down", row.index + 1 < row.len, false) {
                        act.moved = Some(false);
                    }
                }
                edit = self.editable() && kit::menu_item(ui, icon, label, true, false);
                act.removed = kit::menu_item(ui, Icon::Delete, "Delete", true, true);
            });
            return (edit, act);
        }
        if self.ordered {
            act.moved = kit::order(ui, row.index, row.len, emphasis);
        }
        ui.spacing_mut().item_spacing.x = 0.;
        edit = self.editable()
            && kit::IconButton::new(icon, label)
                .emphasis(emphasis)
                .show(ui)
                .clicked();
        act.removed = kit::remove(ui, emphasis);
        (edit, act)
    }
    fn editable(&self) -> bool {
        self.columns
            .iter()
            .any(|c| matches!(c.kind, Kind::Edit { .. }))
    }

    fn header(&self, ui: &mut Ui) {
        let stacked = self.stacked(ui);
        Line::new(self.main_tracks(ui, stacked)).show(ui, |cells| {
            if let Some((title, _, _)) = &self.leading {
                cells.cell(|ui| kit::caption(ui, *title));
            }
            for c in self.columns.iter().filter(|c| on(c, Line_::Main, stacked)) {
                if c.right {
                    cells.right(|ui| kit::caption(ui, c.title));
                } else {
                    cells.cell(|ui| kit::caption(ui, c.title));
                }
            }
            cells.empty();
        });
    }

    fn row(&self, ui: &mut Ui, cx: &mut UiCx, row: &RowView<'_, T>, editing: &mut Option<Id>) {
        let (id, item) = (row.id, row.item);
        let key = (self.state.name, id);
        let draft_state = self.local::<T>(cx, ("draft", id));
        let error = self.local::<String>(cx, ("error", id));
        let close = self.local::<bool>(cx, ("close", id));
        let mut draft: T = if row.editing {
            draft_state.get().unwrap_or_else(|| item.clone())
        } else {
            item.clone()
        };
        match cx.outcome(key) {
            Some(Ok(())) => {
                error.clear();
                if close.take().unwrap_or(false) {
                    *editing = None;
                }
                draft = item.clone();
            }
            Some(Err(e)) => error.set(e),
            None => {}
        }
        let field = EditField {
            error: error.get(),
            focus: self.local::<bool>(cx, ("focus", id)),
        };
        let mut save = false;
        ui.push_id(id, |ui| {
            kit::row(ui, id, false, |ui, hover| {
                let emphasis = if hover.hovered || row.editing {
                    Emphasis::Normal
                } else {
                    Emphasis::Quiet
                };
                let stacked = self.stacked(ui);
                // Lines of the subtitle, as measured on the last frame.
                let lines_state = self.local::<usize>(cx, ("subtitle-lines", id));
                let lines = match &row.subtitle {
                    Some(_) if !row.editing => lines_state.get().unwrap_or(1),
                    _ => 0,
                };
                let height = [theme::ROW, 44., 58.][lines.min(2)];
                ui.add_enabled_ui(!cx.pending(key), |ui| {
                    Line::new(self.main_tracks(ui, stacked))
                        .height(height)
                        .show(ui, |cells| {
                            if let Some((_, _, f)) = &self.leading {
                                if lines > 0 {
                                    // Beside the first line of text.
                                    cells.top(|ui| {
                                        ui.add_space(10.);
                                        f(ui, cx, item)
                                    });
                                } else {
                                    cells.cell(|ui| f(ui, cx, item));
                                }
                            }
                            for (ci, c) in self.columns.iter().enumerate() {
                                if on(c, Line_::Main, stacked) {
                                    let subtitle = (ci == 0 && lines > 0)
                                        .then_some(row.subtitle.as_ref())
                                        .flatten();
                                    let measured = self.cell(
                                        cells, cx, row, c, &mut draft, &mut save, &field, subtitle,
                                    );
                                    if let Some(n) = measured
                                        && n != lines
                                    {
                                        lines_state.set(n);
                                        cx.s.ctx.request_discard("list subtitle lines");
                                    }
                                }
                            }
                            cells.cell(|ui| {
                                let (edit, act) = self.actions(ui, row, emphasis);
                                if let Some(up) = act.moved {
                                    cx.submit(key, Move::new(self.state, id, up));
                                }
                                if edit {
                                    if !row.editing {
                                        *editing = Some(id);
                                        draft = item.clone();
                                        field.focus.set(true);
                                    } else if &draft != item {
                                        save = true;
                                        close.set(true);
                                    } else {
                                        *editing = None;
                                    }
                                }
                                if act.removed {
                                    cx.submit(key, Remove::new(self.state, id));
                                }
                            });
                        });
                    if row.editing && kit::phone(ui) {
                        // A phone row is too narrow for a field: each gets a full line.
                        for c in &self.columns {
                            if let Kind::Edit {
                                lens, placeholder, ..
                            } = &c.kind
                            {
                                let leading =
                                    self.leading.as_ref().map(|(_, w, _)| Track::Fixed(*w));
                                let tracks: Vec<Track> =
                                    leading.into_iter().chain([Track::Fill(0.)]).collect();
                                Line::new(tracks).show(ui, |cells| {
                                    if leading.is_some() {
                                        cells.empty();
                                    }
                                    cells.cell(|ui| {
                                        field.show(
                                            ui,
                                            c.title,
                                            lens(&mut draft),
                                            placeholder,
                                            &mut save,
                                        )
                                    });
                                });
                            }
                        }
                        ui.add_space(4.);
                    }
                    if stacked {
                        // Tucked under the first line; the gap below separates rows.
                        ui.add_space(-4.);
                        Line::new(self.below_tracks()).show(ui, |cells| {
                            if self.leading.is_some() {
                                cells.empty();
                            }
                            if !self
                                .columns
                                .iter()
                                .any(|c| on(c, Line_::Below, true) && c.is_text())
                            {
                                cells.empty();
                            }
                            for c in self.columns.iter().filter(|c| on(c, Line_::Below, true)) {
                                self.cell(cells, cx, row, c, &mut draft, &mut save, &field, None);
                            }
                        });
                        ui.add_space(8.);
                    }
                });
            });
        });
        if save && !self.save_edits(cx, row, &mut draft) {
            // Nothing changed: leave the editor if that was asked.
            if close.take().unwrap_or(false) {
                *editing = None;
            }
        }
        if *editing == Some(id) {
            draft_state.set(draft);
        } else {
            draft_state.clear();
            if row.editing {
                // A closed editor takes its error with it.
                error.clear();
            }
        }
    }

    /// Save the edited text fields only, inside the transaction: fields changed
    /// meanwhile (status, timestamps) keep their new values. False when nothing changed.
    fn save_edits(&self, cx: &mut UiCx, row: &RowView<'_, T>, draft: &mut T) -> bool {
        let edits: Vec<(Lens<T>, String)> = self
            .columns
            .iter()
            .filter_map(|c| match &c.kind {
                Kind::Edit { lens, .. } => Some((*lens, lens(draft).clone())),
                _ => None,
            })
            .collect();
        if !edits
            .iter()
            .any(|(lens, value)| lens(&mut row.item.clone()) != value)
        {
            return false;
        }
        cx.submit(
            (self.state.name, row.id),
            Edit::new(self.state, row.id, move |stored: &mut T| {
                for (lens, value) in edits {
                    *lens(stored) = value;
                }
            }),
        );
        true
    }

    /// One cell of a row. The first column carries the `subtitle` under its
    /// text; returns how many lines the subtitle needs in this cell (a long
    /// one takes two on a phone, which has no hover to read a cut text).
    #[allow(clippy::too_many_arguments)]
    fn cell(
        &self,
        cells: &mut kit::Cells<'_, '_, '_>,
        cx: &mut UiCx,
        row: &RowView<'_, T>,
        c: &Field<'s, T>,
        draft: &mut T,
        save: &mut bool,
        field: &EditField,
        subtitle: Option<&(String, Tone)>,
    ) -> Option<usize> {
        let item = row.item;
        let text_cell =
            |cells: &mut kit::Cells<'_, '_, '_>, draw: &dyn Fn(&mut Ui)| -> Option<usize> {
                let Some((text, tone)) = subtitle else {
                    if c.right {
                        cells.right(draw);
                    } else {
                        cells.cell(draw);
                    }
                    return None;
                };
                Some(cells.top(|ui| {
                    let ink = theme::palette(ui).tone(*tone);
                    ui.spacing_mut().item_spacing.y = 2.;
                    ui.add_space(5.);
                    draw(ui);
                    let font = egui::FontId::proportional(theme::SMALL);
                    let width = ui.available_width();
                    let long = ui
                        .fonts_mut(|f| f.layout_no_wrap(text.clone(), font.clone(), ink))
                        .size()
                        .x
                        > width;
                    if kit::phone(ui) && long {
                        let mut job = egui::text::LayoutJob::single_section(
                            text.clone(),
                            egui::TextFormat::simple(font, ink),
                        );
                        job.wrap.max_width = width;
                        job.wrap.max_rows = 2;
                        ui.label(job);
                        2
                    } else {
                        kit::truncated(
                            ui,
                            egui::RichText::new(text).size(theme::SMALL).color(ink),
                            None,
                        );
                        1
                    }
                }))
            };
        match &c.kind {
            Kind::Text { text, color } => text_cell(cells, &|ui| {
                let mut t = egui::RichText::new(text(item));
                if let Some(color) = color {
                    t = t.color(color(ui, item));
                }
                kit::truncated(ui, t, None);
            }),
            Kind::Edit {
                lens, placeholder, ..
            } if row.editing && !row.phone => {
                cells.cell(|ui| field.show(ui, c.title, lens(draft), placeholder, save));
                None
            }
            Kind::Edit {
                lens,
                display,
                color,
                ..
            } => text_cell(cells, &|ui| {
                let shown = display
                    .as_ref()
                    .map_or_else(|| lens(&mut item.clone()).clone(), |f| f(item));
                let mut t = egui::RichText::new(&shown).color(theme::palette(ui).foreground);
                if let Some(color) = color {
                    t = t.color(color(ui, item));
                }
                kit::truncated(ui, t, None);
            }),
            Kind::Widget(f) => {
                // Applied to the stored item at once, independent of the text draft.
                let mut fresh = item.clone();
                if cells.cell(|ui| f(ui, &mut fresh)) && fresh != *item {
                    cx.submit((self.state.name, row.id), Save::new(self.state, fresh));
                }
                None
            }
            Kind::Custom(f) if c.right => {
                cells.right(|ui| f(ui, cx, item));
                None
            }
            Kind::Custom(f) => {
                cells.cell(|ui| f(ui, cx, item));
                None
            }
        }
    }
}

/// The text field of a row being edited: Enter or leaving it saves.
struct EditField {
    /// Why the last save failed.
    error: Option<String>,
    /// Focus the field (the editor was just opened).
    focus: Local<bool>,
}
impl EditField {
    fn show(
        &self,
        ui: &mut Ui,
        title: &str,
        text: &mut String,
        placeholder: &str,
        save: &mut bool,
    ) {
        let r = kit::invalid_scope(ui, self.error.as_deref(), |ui| {
            kit::input(ui, title, text, placeholder)
        })
        .on_hover_text("Enter or leave the field to save · Esc discards unsaved text");
        if self.focus.take().unwrap_or(false) {
            r.request_focus();
        }
        *save |= kit::committed(ui, &r);
    }
}

impl<T> Field<'_, T> {
    /// Truncated text reads fine narrower; widgets and buttons do not.
    fn is_text(&self) -> bool {
        matches!(self.kind, Kind::Text { .. } | Kind::Edit { .. })
    }
}

/// What one row shows.
struct RowView<'a, T> {
    item: &'a T,
    index: usize,
    len: usize,
    id: Id,
    editing: bool,
    /// A phone-sized window: an edited row puts each field on a line of its own.
    phone: bool,
    subtitle: Option<(String, Tone)>,
}

#[derive(Clone, Copy, PartialEq)]
enum Line_ {
    Main,
    Below,
}
/// Whether column `c` is on `line`: a stacked row moves the fixed-width columns below.
fn on<T>(c: &Field<'_, T>, line: Line_, stacked: bool) -> bool {
    let below = stacked && c.width.is_some();
    below == (line == Line_::Below)
}

/// A move or delete asked from a row's actions.
#[derive(Default)]
struct Acted {
    /// `Some(true)`: up.
    moved: Option<bool>,
    removed: bool,
}
