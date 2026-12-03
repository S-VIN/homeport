//! Layout containers. A container sizes its cells from its own width, like a
//! CSS flex row: callers declare what a cell is (fixed, shrinking, filling,
//! as wide as its content) and never compute a width for a child.
//!
//! ```ignore
//! kit::Line::new([Track::Fill(0.), Track::Fixed(64.)]).show(ui, |cells| {
//!     cells.cell(|ui| kit::input(ui, "link", &mut link, "Link"));
//!     cells.cell(|ui| Button::primary("Add").fill().show(ui));
//! });
//! ```
use super::*;
use egui_extras::{Size, StripBuilder};

/// How a cell of a [`Line`] is sized.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Track {
    /// Exactly this wide.
    Fixed(f32),
    /// This wide while there is room; gives up to half of it before a
    /// [`Track::Fill`] gets narrower than its minimum (truncated text).
    Shrink(f32),
    /// Shares what the other cells leave, at least this wide while the
    /// [`Track::Shrink`] cells can give way.
    Fill(f32),
    /// As wide as its content (measured on the previous frame).
    Auto,
}

/// A cell for a row's trailing action button(s) `width` wide; on phones it is
/// one icon button wide (buttons with an icon show only the icon there).
pub fn action_track(ui: &Ui, width: f32) -> Track {
    Track::Fixed(if phone(ui) { CONTROL } else { width })
}

/// A box of its own `width` for controls that fill their container (an
/// [`input`]): a short port, a long link. Under the label of a narrow
/// settings row it widens with the line.
pub fn sized<R>(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    cell(ui, width * super::settings::stretch(ui), add)
}

/// Widths of `tracks` in `width` (`autos`: measured widths of the
/// [`Track::Auto`] cells, in order) and whether every fill keeps its minimum.
fn flex(tracks: &[Track], autos: &[f32], width: f32, gap: f32) -> (Vec<f32>, bool) {
    let mut auto = autos.iter().copied();
    let base: Vec<f32> = tracks
        .iter()
        .map(|t| match *t {
            Track::Fixed(w) | Track::Shrink(w) => w,
            Track::Fill(_) => 0.,
            Track::Auto => auto.next().unwrap_or(0.),
        })
        .collect();
    let gaps = gap * tracks.len().saturating_sub(1) as f32;
    let free = width - gaps - base.iter().sum::<f32>();
    let mins: f32 = tracks
        .iter()
        .map(|t| if let Track::Fill(m) = t { *m } else { 0. })
        .sum();
    let shrinkable: f32 = tracks
        .iter()
        .map(|t| if let Track::Shrink(w) = t { *w } else { 0. })
        .sum();
    let has_fill = tracks.iter().any(|t| matches!(t, Track::Fill(_)));
    // Shrink cells give way to the fills' minimums, or to the row when there is none.
    let short = if has_fill { mins - free } else { -free };
    let give = short.clamp(0., shrinkable / 2.);
    let fits = short <= shrinkable / 2. + 0.5;
    let keep = if shrinkable > 0. {
        1. - give / shrinkable
    } else {
        1.
    };
    let room = (free + give).max(0.);
    let fills = fill_widths(tracks, room, mins);
    let mut fill = fills.into_iter();
    let widths = tracks
        .iter()
        .zip(base)
        .map(|(t, w)| match t {
            Track::Shrink(_) => w * keep,
            Track::Fill(_) => fill.next().unwrap_or(0.),
            _ => w,
        })
        .collect();
    (widths, fits)
}
/// `room` shared by the fills: equal shares, a minimum above its share is
/// kept (the rest share what is left); short of the minimums, in proportion.
fn fill_widths(tracks: &[Track], room: f32, mins: f32) -> Vec<f32> {
    let mins_of: Vec<f32> = tracks
        .iter()
        .filter_map(|t| {
            if let Track::Fill(m) = t {
                Some(*m)
            } else {
                None
            }
        })
        .collect();
    if room < mins {
        return mins_of.iter().map(|m| m * room / mins).collect();
    }
    let mut fixed = vec![false; mins_of.len()];
    loop {
        let (left, n) =
            mins_of.iter().zip(&fixed).fold(
                (room, 0.),
                |(r, n), (m, f)| {
                    if *f { (r - m, n) } else { (r, n + 1.) }
                },
            );
        let share = if n > 0. { left / n } else { 0. };
        let mut changed = false;
        for (m, f) in mins_of.iter().zip(fixed.iter_mut()) {
            if !*f && *m > share {
                *f = true;
                changed = true;
            }
        }
        if !changed {
            return (mins_of.iter().zip(&fixed))
                .map(|(m, f)| if *f { *m } else { share })
                .collect();
        }
    }
}

/// Whether `tracks` fit the width `ui` has left with every fill at its
/// minimum: a container that can wrap (put cells on a line below) asks first.
pub fn fits(ui: &Ui, tracks: &[Track]) -> bool {
    flex(tracks, &[], ui.available_width(), theme::HORIZONTAL_GAP).1
}

/// A row of cells sized by [`Track`]s, vertically centered, laid out with
/// egui_extras' strip. Every line with the same tracks in the same width has
/// the same columns (a list header and its rows).
#[must_use]
pub struct Line<T> {
    tracks: T,
    height: f32,
    gap: f32,
}
impl<T: AsRef<[Track]>> Line<T> {
    pub fn new(tracks: T) -> Self {
        Self {
            tracks,
            height: CONTROL,
            gap: theme::HORIZONTAL_GAP,
        }
    }
    /// Height of the line (default: a control's).
    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }
    pub fn gap(mut self, gap: f32) -> Self {
        self.gap = gap;
        self
    }
    /// Draw the line: `add` fills the cells in order with [`Cells::cell`].
    pub fn show<R>(self, ui: &mut Ui, add: impl FnOnce(&mut Cells<'_, '_, '_>) -> R) -> R {
        let tracks = self.tracks.as_ref();
        let id = ui.next_auto_id().with("kit-line");
        let autos: Vec<f32> = ui.data(|d| d.get_temp(id)).unwrap_or_default();
        let width = ui.available_width();
        let (widths, _) = flex(tracks, &autos, width, self.gap);
        // Room the fills could give up: a cell as wide as its content lays
        // it out with that much more, so content that fits itself to the room
        // (a chip that shortens its text) is measured at its natural width.
        let slack: f32 = (tracks.iter().zip(&widths))
            .map(|(t, w)| {
                if let Track::Fill(m) = t {
                    (w - m).max(0.)
                } else {
                    0.
                }
            })
            .sum();
        let mut measured = Vec::new();
        let r = ui
            .allocate_ui_with_layout(
                vec2(width, self.height),
                Layout::left_to_right(Align::Center),
                // Strip cells take their ids from the scope: each line its own.
                |ui| {
                    ui.push_id(id, |ui| {
                        ui.spacing_mut().item_spacing.x = self.gap;
                        let mut out = None;
                        let mut builder =
                            StripBuilder::new(ui).cell_layout(Layout::left_to_right(Align::Center));
                        for w in &widths {
                            builder = builder.size(Size::exact(w.max(0.)));
                        }
                        builder.horizontal(|strip| {
                            let mut cells = Cells {
                                strip,
                                tracks,
                                next: 0,
                                slack,
                                measured: &mut measured,
                            };
                            out = Some(add(&mut cells));
                        });
                        out
                    })
                    .inner
                },
            )
            .inner;
        if (measured.len() != autos.len())
            || measured
                .iter()
                .zip(&autos)
                .any(|(a, b)| (a - b).abs() > 0.5)
        {
            ui.data_mut(|d| d.insert_temp(id, measured));
            ui.ctx().request_discard("kit line resized");
        }
        r.expect("the strip runs its cells")
    }
}

/// The cells of a [`Line`] being drawn.
pub struct Cells<'s, 'a, 'b> {
    strip: egui_extras::Strip<'a, 'b>,
    tracks: &'s [Track],
    next: usize,
    /// Extra room for [`Track::Auto`] content (see [`Line::show`]).
    slack: f32,
    measured: &'s mut Vec<f32>,
}
impl Cells<'_, '_, '_> {
    /// The next cell, content from the left.
    pub fn cell<R>(&mut self, add: impl FnOnce(&mut Ui) -> R) -> R {
        self.add(Layout::left_to_right(Align::Center), add)
    }
    /// The next cell, content against its right edge (numbers, actions).
    pub fn right<R>(&mut self, add: impl FnOnce(&mut Ui) -> R) -> R {
        self.add(Layout::right_to_left(Align::Center), add)
    }
    /// The next cell, content stacked from the top (a text and a line under it).
    pub fn top<R>(&mut self, add: impl FnOnce(&mut Ui) -> R) -> R {
        self.add(Layout::top_down(Align::Min), add)
    }
    /// Leave the next cell empty.
    pub fn empty(&mut self) {
        self.cell(|_| {});
    }
    fn add<R>(&mut self, layout: Layout, add: impl FnOnce(&mut Ui) -> R) -> R {
        let auto = self.tracks.get(self.next) == Some(&Track::Auto);
        self.next += 1;
        let slack = if auto { self.slack } else { 0. };
        let mut out = None;
        let mut used = 0.;
        self.strip.cell(|ui| {
            let mut rect = ui.max_rect();
            if layout.prefer_right_to_left() {
                rect.min.x -= slack;
            } else {
                rect.max.x += slack;
            }
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(layout));
            out = Some(add(&mut child));
            used = child.min_rect().width();
            // The cell takes what was drawn, as tall as it is (not the slack).
            let mut drawn = child.min_rect();
            drawn.min.x = drawn.min.x.max(ui.max_rect().min.x);
            drawn.max.x = drawn.max.x.min(ui.max_rect().max.x).max(drawn.min.x);
            ui.expand_to_include_rect(drawn);
        });
        if auto {
            self.measured.push(used);
        }
        out.expect("the strip runs the cell")
    }
}

#[cfg(test)]
mod tests {
    use super::{Track::*, *};

    #[test]
    fn fills_share_what_is_left() {
        let (w, fits) = flex(&[Fixed(20.), Fill(0.), Fill(0.)], &[], 120., 10.);
        assert_eq!(w, vec![20., 40., 40.]);
        assert!(fits);
    }
    #[test]
    fn shrink_gives_way_down_to_half() {
        let (w, fits) = flex(&[Fill(100.), Shrink(80.)], &[], 150., 10.);
        assert_eq!(w, vec![100., 40.]);
        assert!(fits);
        let (_, fits) = flex(&[Fill(100.), Shrink(80.)], &[], 140., 10.);
        assert!(!fits);
    }
    #[test]
    fn minimum_above_its_share_is_kept() {
        let (w, _) = flex(&[Fill(80.), Fill(0.)], &[], 100., 0.);
        assert_eq!(w, vec![80., 20.]);
    }
    #[test]
    fn auto_takes_its_measured_width() {
        let (w, _) = flex(&[Fill(0.), Auto], &[30.], 100., 0.);
        assert_eq!(w, vec![70., 30.]);
    }
}
