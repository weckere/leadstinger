//! The inspector's and the waveform editor's icon buttons (D-276, and the
//! inspector's of 2026-12-12): small glyphs drawn with egui shapes, as the pad options' are,
//! so they follow the theme's button colours, its high-contrast inks and the zoom, and need
//! no font. Our own drawings. Each button keeps the name it had as text, for screen
//! readers and the tests, and says what it does in its hover text.

use super::*;
use std::f32::consts::TAU;

/// What a button's glyph shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    /// A marker's flag with a plus: add a marker at the cursor.
    MarkerAdd,
    /// The cursor's dashed line with the trim's opening bracket on it: start here.
    StartHere,
    /// The same with the closing bracket: end here.
    EndHere,
    /// Brackets around a shaded stretch: trim to the selection.
    TrimSelection,
    /// A loop over a shaded stretch: vamp the selection.
    VampSelection,
    /// A play triangle between brackets: play the selection.
    PlaySelection,
    /// A square: stop.
    Stop,
    /// A shaded stretch crossed out: clear the selection.
    ClearSelection,
    /// A playhead with a word block starting on it: start the word at the playhead.
    StartAtPlayhead,
    /// Two blocks pressed together: join the word and the next.
    JoinNext,
    /// A turning arrow: put the line back.
    Reset,
    /// Three even dashed blocks: split the line evenly again.
    SplitAgain,
    /// A word block with its start, its end or the whole of it marked: what the arrows move.
    GripStart,
    GripEnd,
    GripWord,
    /// A little waveform turning into two lines of text: transcribe the sound.
    Transcribe,
    /// Two word blocks whose starts sit on the sound-start ticks below: time the words.
    AlignWords,
    /// A subtitle line's bar over its words, with a plus: add a line.
    AddLine,
    /// The same with a minus: delete the line.
    DeleteLine,
    /// A cross: close, hide, clear or remove one thing.
    Close,
    /// A framed landscape with a sun: the tile's picture.
    Picture,
    /// A bar with a triangle pointing at it: back to the start.
    ToStart,
    /// A triangle: play.
    Play,
    /// A wedge under a falling curve: fade out (the pad's fade badge).
    FadeOut,
    /// A filled circle: record.
    Record,
    /// A bin with its lid: remove the tile.
    Trash,
    /// A marker's flag with a play triangle: play from the marker.
    Jump,
    /// A magnifier with a plus or a minus: zoom in or out.
    ZoomIn,
    ZoomOut,
    /// Arrows out to two bars: zoom out to the whole file.
    ZoomFit,
    /// A magnifier between trim brackets: zoom to the trim.
    ZoomTrim,
    /// A magnifier over a shaded stretch: zoom to the selection.
    ZoomSelection,
    /// A wave crossing the centre line with a dot where it crosses: snap to zero crossings.
    Snap,
}

/// An icon button: `glyph` on a small button, named `name` for screen readers; `selected`
/// draws it pressed (a toggle).
pub fn button(ui: &mut Ui, glyph: Glyph, name: &str, enabled: bool, selected: bool) -> egui::Response {
    sized(ui, glyph, name, enabled, selected, vec2(32.0, theme::TARGET), 16.0, None)
}

/// [`button`] on a TARGET square (24×24): where a row of many must stay on one line (the
/// subtitle lane's tools).
pub fn square(ui: &mut Ui, glyph: Glyph, name: &str, enabled: bool, selected: bool) -> egui::Response {
    sized(ui, glyph, name, enabled, selected, vec2(theme::TARGET, theme::TARGET), 16.0, None)
}

/// [`button`] at `size`, its glyph `glyph_size` across, in `ink` (the theme's button ink
/// when `None`): the hero's transport and the footer's Record and Remove.
#[allow(clippy::too_many_arguments)]
pub fn sized(ui: &mut Ui, glyph: Glyph, name: &str, enabled: bool, selected: bool, size: Vec2, glyph_size: f32, ink: Option<Color32>) -> egui::Response {
    // `theme::small` sets a TARGET square as the minimum; `size` goes after it, or it's lost.
    let resp = ui.add_enabled(enabled, egui::Button::new("").small().min_size(size.max(vec2(theme::TARGET, theme::TARGET))).selected(selected));
    // Disabled is the same drawing in the same ink at lower contrast, never another
    // colour, so the glyph keeps its shape in both themes.
    let full = match ink {
        Some(ink) => ink,
        None if enabled => ui.style().interact_selectable(&resp, selected).fg_stroke.color,
        None => ui.visuals().widgets.inactive.fg_stroke.color,
    };
    let color = if enabled { full } else { theme::with_alpha(full, 0.4) };
    paint(ui.painter(), resp.rect.center(), glyph_size, glyph, color);
    if selected {
        pressed_bar(ui.painter(), resp.rect, color);
    }
    theme::name(resp, name)
}

/// The captions' size: small words under an icon (the editor's toolbar, the pad options;
/// all drawn here, so there is one place to change).
pub const CAPTION: f32 = 10.5;

/// How wide `caption` is drawn.
pub fn caption_width(ui: &Ui, caption: &str) -> f32 {
    ui.painter().layout_no_wrap(caption.to_owned(), FontId::proportional(CAPTION), Color32::WHITE).size().x
}

/// `control` with `caption` under it, centred in a column `width` across; no caption when
/// `caption` is `None` (where it wouldn't fit). The caption is painted, not laid out, so
/// one a little wider than the column runs into the gap beside it instead of moving the
/// next control; it's dim, dimmer when the control is disabled, and the control keeps
/// its own name for screen readers.
pub fn with_caption(ui: &mut Ui, caption: Option<&str>, width: f32, control: impl FnOnce(&mut Ui) -> egui::Response) -> egui::Response {
    let Some(caption) = caption else { return control(ui) };
    let dim = Tokens::get(ui.ctx()).text_dim;
    ui.allocate_ui_with_layout(vec2(width, theme::TARGET + CAPTION + 6.0), egui::Layout::top_down(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.y = 1.0;
        let resp = control(ui);
        let ink = if resp.enabled() { dim } else { theme::with_alpha(dim, 0.5) };
        let (rect, _) = ui.allocate_exact_size(vec2(width, CAPTION + 3.0), Sense::hover());
        ui.painter().text(rect.center_top(), egui::Align2::CENTER_TOP, caption, FontId::proportional(CAPTION), ink);
        resp
    })
    .inner
}

/// A short bar under a pressed icon, so being on doesn't show by colour alone.
fn pressed_bar(p: &egui::Painter, rect: Rect, color: Color32) {
    let y = rect.bottom() - 3.5;
    p.line_segment([pos2(rect.center().x - 7.0, y), pos2(rect.center().x + 7.0, y)], Stroke::new(2.0, color));
}

/// An icon toggle key, drawn as the pad options' keys are: the key colour, lit in the
/// accent when `on`, with a bar under the glyph too; `on` is `None` for a mixed selection
/// (an accent edge and a dash at the corner). `paint` draws the glyph in a square around
/// a point, `size` across, in a colour. Named `name` with its state for screen readers.
pub fn toggle_key(ui: &mut Ui, size: Vec2, on: Option<bool>, name: &str, glyph: f32, paint: impl FnOnce(&egui::Painter, Pos2, f32, Color32)) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let lit = on == Some(true);
    let fill = if lit {
        t.accent
    } else if resp.hovered() {
        t.key_hover
    } else {
        t.key
    };
    let enabled = ui.is_enabled();
    let ink = theme::ink_on(fill);
    let ink = if enabled { ink } else { theme::with_alpha(ink, 0.45) };
    let p = ui.painter();
    p.rect_filled(rect, 6.0, if enabled { fill } else { theme::with_alpha(fill, 0.6) });
    if theme::is_high_contrast(ui.ctx()) && on.is_some() {
        // High contrast outlines every key, as it does egui's buttons.
        p.rect_stroke(rect, 6.0, Stroke::new(1.0, t.key_border), StrokeKind::Inside);
    }
    if on.is_none() {
        p.rect_stroke(rect, 6.0, Stroke::new(1.5, t.accent), StrokeKind::Inside);
        let y = rect.top() + 5.0;
        p.line_segment([pos2(rect.right() - 10.0, y), pos2(rect.right() - 5.0, y)], Stroke::new(1.5, t.accent));
    }
    let centre = if lit { rect.center() - vec2(0.0, 2.0) } else { rect.center() };
    paint(p, centre, glyph, ink);
    if lit {
        pressed_bar(p, rect, ink);
    }
    let resp = theme::role(resp, egui::accesskit::Role::Button, name, on);
    if on.is_none() {
        resp.ctx.accesskit_node_builder(resp.id, |n| n.set_toggled(egui::accesskit::Toggled::Mixed));
    }
    resp
}

/// Draw `glyph` in a `size` square around `c`.
pub fn paint(p: &egui::Painter, c: Pos2, size: f32, glyph: Glyph, color: Color32) {
    let s = size / 2.0;
    let w = (size * 0.1).max(1.6);
    let stroke = Stroke::new(w, color);
    let faint = theme::with_alpha(color, 0.5);
    let pt = |x: f32, y: f32| c + vec2(x * s, y * s);
    // A trim bracket at `x` (in half-sizes), opening right or left.
    let bracket = |x: f32, opens_right: bool| {
        let d = if opens_right { 0.35 } else { -0.35 };
        p.add(egui::Shape::line(vec![pt(x + d, -0.8), pt(x, -0.8), pt(x, 0.8), pt(x + d, 0.8)], stroke));
    };
    let block = |x0: f32, x1: f32, fill: Color32| p.rect_filled(Rect::from_min_max(pt(x0, -0.45), pt(x1, 0.45)), 1.5, fill);
    let dashed = |x: f32| {
        p.extend(egui::Shape::dashed_line(&[pt(x, -0.9), pt(x, 0.9)], Stroke::new(w * 0.8, color), 2.0, 2.0));
    };
    match glyph {
        Glyph::MarkerAdd => {
            p.line_segment([pt(-0.55, -0.85), pt(-0.55, 0.85)], stroke);
            p.add(egui::Shape::convex_polygon(vec![pt(-0.55, -0.85), pt(0.25, -0.5), pt(-0.55, -0.15)], color, Stroke::NONE));
            p.line_segment([pt(0.25, 0.45), pt(0.95, 0.45)], stroke);
            p.line_segment([pt(0.6, 0.1), pt(0.6, 0.8)], stroke);
        }
        Glyph::StartHere => {
            dashed(-0.15);
            bracket(-0.15, true);
            block(0.35, 0.95, faint);
        }
        Glyph::EndHere => {
            dashed(0.15);
            bracket(0.15, false);
            block(-0.95, -0.35, faint);
        }
        Glyph::TrimSelection => {
            block(-0.45, 0.45, faint);
            bracket(-0.75, true);
            bracket(0.75, false);
        }
        Glyph::VampSelection => {
            block(-0.9, 0.9, faint);
            super::pad_options::paint_icon(p, c, size * 0.95, super::pad_options::PadOption::Loop, color);
        }
        Glyph::PlaySelection => {
            bracket(-0.8, true);
            bracket(0.8, false);
            p.add(egui::Shape::convex_polygon(vec![pt(-0.3, -0.5), pt(0.45, 0.0), pt(-0.3, 0.5)], color, Stroke::NONE));
        }
        Glyph::Stop => {
            p.rect_filled(Rect::from_center_size(c, vec2(s * 1.1, s * 1.1)), 1.5, color);
        }
        Glyph::ClearSelection => {
            block(-0.9, 0.9, faint);
            p.line_segment([pt(-0.5, -0.5), pt(0.5, 0.5)], stroke);
            p.line_segment([pt(-0.5, 0.5), pt(0.5, -0.5)], stroke);
        }
        Glyph::StartAtPlayhead => {
            block(-0.25, 0.95, faint);
            p.line_segment([pt(-0.25, -0.45), pt(-0.25, 0.45)], stroke);
            p.line_segment([pt(-0.55, -0.95), pt(-0.55, 0.95)], Stroke::new(w * 1.2, color));
            p.add(egui::Shape::convex_polygon(vec![pt(-0.85, -0.95), pt(-0.25, -0.95), pt(-0.55, -0.6)], color, Stroke::NONE));
        }
        Glyph::JoinNext => {
            block(-0.95, -0.45, faint);
            block(0.45, 0.95, faint);
            p.add(egui::Shape::convex_polygon(vec![pt(-0.4, -0.35), pt(-0.05, 0.0), pt(-0.4, 0.35)], color, Stroke::NONE));
            p.add(egui::Shape::convex_polygon(vec![pt(0.4, -0.35), pt(0.05, 0.0), pt(0.4, 0.35)], color, Stroke::NONE));
        }
        Glyph::Reset => {
            // Most of a circle, anticlockwise, with its arrowhead at the top left.
            let r = s * 0.7;
            let (from, to) = (0.05 * TAU, -0.7 * TAU);
            let at = |a: f32| c + r * vec2(a.cos(), a.sin());
            let points: Vec<Pos2> = (0..=24).map(|i| at(from + (to - from) * i as f32 / 24.0)).collect();
            p.add(egui::Shape::line(points, stroke));
            let tip = at(to);
            let along = -vec2(-to.sin(), to.cos());
            let out = vec2(to.cos(), to.sin());
            let head = s * 0.4;
            p.add(egui::Shape::convex_polygon(vec![tip + along * head * 0.9, tip + out * head * 0.75, tip - out * head * 0.75], color, Stroke::NONE));
        }
        Glyph::SplitAgain => {
            for x in [-0.95, -0.3, 0.35] {
                let r = Rect::from_min_max(pt(x, -0.45), pt(x + 0.55, 0.45));
                let corners = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
                p.extend(egui::Shape::dashed_line(&corners, Stroke::new(w * 0.8, color), 2.0, 1.5));
            }
        }
        Glyph::Transcribe => {
            for (x, h) in [(-0.85, 0.35), (-0.6, 0.75), (-0.35, 0.5)] {
                p.line_segment([pt(x, -h), pt(x, h)], stroke);
            }
            p.add(egui::Shape::convex_polygon(vec![pt(-0.15, -0.3), pt(0.15, 0.0), pt(-0.15, 0.3)], color, Stroke::NONE));
            p.line_segment([pt(0.3, -0.35), pt(0.95, -0.35)], stroke);
            p.line_segment([pt(0.3, 0.35), pt(0.75, 0.35)], stroke);
        }
        Glyph::AlignWords => {
            let top = |x0: f32, x1: f32| p.rect_filled(Rect::from_min_max(pt(x0, -0.75), pt(x1, -0.05)), 1.5, faint);
            top(-0.85, -0.1);
            top(0.15, 0.85);
            for x in [-0.85, 0.15] {
                p.line_segment([pt(x, -0.75), pt(x, 0.9)], stroke);
            }
            p.line_segment([pt(-0.95, 0.9), pt(0.95, 0.9)], Stroke::new(w * 0.7, faint));
        }
        Glyph::AddLine | Glyph::DeleteLine => {
            // The lane's shapes: a line's bar over two of its words, as the lane draws them.
            p.rect_stroke(Rect::from_min_max(pt(-0.95, -0.85), pt(0.35, -0.4)), 1.5, Stroke::new(w * 0.8, color), egui::StrokeKind::Inside);
            p.rect_filled(Rect::from_min_max(pt(-0.95, -0.2), pt(-0.35, 0.35)), 1.5, faint);
            p.rect_filled(Rect::from_min_max(pt(-0.25, -0.2), pt(0.35, 0.35)), 1.5, faint);
            let (cx, cy, r) = (0.6, 0.55, 0.38);
            p.line_segment([pt(cx - r, cy), pt(cx + r, cy)], Stroke::new(w * 1.3, color));
            if glyph == Glyph::AddLine {
                p.line_segment([pt(cx, cy - r), pt(cx, cy + r)], Stroke::new(w * 1.3, color));
            }
        }
        Glyph::Close => {
            p.line_segment([pt(-0.55, -0.55), pt(0.55, 0.55)], Stroke::new(w * 1.2, color));
            p.line_segment([pt(-0.55, 0.55), pt(0.55, -0.55)], Stroke::new(w * 1.2, color));
        }
        Glyph::Picture => {
            p.rect_stroke(Rect::from_min_max(pt(-0.9, -0.72), pt(0.9, 0.72)), 2.0, stroke, egui::StrokeKind::Inside);
            p.add(egui::Shape::convex_polygon(vec![pt(-0.7, 0.55), pt(-0.22, -0.18), pt(0.26, 0.55)], color, Stroke::NONE));
            p.add(egui::Shape::convex_polygon(vec![pt(0.02, 0.55), pt(0.36, 0.08), pt(0.7, 0.55)], color, Stroke::NONE));
            p.circle_filled(pt(0.4, -0.3), s * 0.15, color);
        }
        Glyph::ToStart => {
            p.rect_filled(Rect::from_min_max(pt(-0.75, -0.65), pt(-0.5, 0.65)), 1.0, color);
            p.add(egui::Shape::convex_polygon(vec![pt(0.7, -0.65), pt(0.7, 0.65), pt(-0.4, 0.0)], color, Stroke::NONE));
        }
        Glyph::Play => {
            p.add(egui::Shape::convex_polygon(vec![pt(-0.5, -0.8), pt(0.8, 0.0), pt(-0.5, 0.8)], color, Stroke::NONE));
        }
        Glyph::FadeOut => super::pad_options::paint_fade_out(p, c, size, color),
        Glyph::Record => {
            p.circle_filled(c, s * 0.62, color);
        }
        Glyph::Trash => {
            p.line_segment([pt(-0.85, -0.58), pt(0.85, -0.58)], stroke);
            p.add(egui::Shape::line(vec![pt(-0.28, -0.6), pt(-0.28, -0.88), pt(0.28, -0.88), pt(0.28, -0.6)], Stroke::new(w * 0.9, color)));
            p.add(egui::Shape::closed_line(vec![pt(-0.62, -0.42), pt(0.62, -0.42), pt(0.5, 0.88), pt(-0.5, 0.88)], stroke));
            for x in [-0.2, 0.2] {
                p.line_segment([pt(x, -0.2), pt(x, 0.65)], Stroke::new(w * 0.8, color));
            }
        }
        Glyph::Jump => {
            p.line_segment([pt(-0.7, -0.9), pt(-0.7, 0.9)], stroke);
            p.add(egui::Shape::convex_polygon(vec![pt(-0.7, -0.9), pt(0.0, -0.6), pt(-0.7, -0.3)], color, Stroke::NONE));
            p.add(egui::Shape::convex_polygon(vec![pt(-0.25, -0.05), pt(0.9, 0.42), pt(-0.25, 0.9)], color, Stroke::NONE));
        }
        Glyph::ZoomIn | Glyph::ZoomOut => {
            let (o, r) = (pt(-0.2, -0.2), s * 0.55);
            p.circle_stroke(o, r, stroke);
            p.line_segment([pt(0.22, 0.22), pt(0.85, 0.85)], Stroke::new(w * 1.6, color));
            p.line_segment([o - vec2(r * 0.5, 0.0), o + vec2(r * 0.5, 0.0)], stroke);
            if glyph == Glyph::ZoomIn {
                p.line_segment([o - vec2(0.0, r * 0.5), o + vec2(0.0, r * 0.5)], stroke);
            }
        }
        Glyph::ZoomFit => {
            for x in [-0.92, 0.92] {
                p.line_segment([pt(x, -0.75), pt(x, 0.75)], stroke);
            }
            p.line_segment([pt(-0.55, 0.0), pt(0.55, 0.0)], stroke);
            for d in [-1.0, 1.0] {
                p.add(egui::Shape::convex_polygon(vec![pt(0.72 * d, 0.0), pt(0.38 * d, -0.32), pt(0.38 * d, 0.32)], color, Stroke::NONE));
            }
        }
        Glyph::ZoomTrim | Glyph::ZoomSelection => {
            if glyph == Glyph::ZoomTrim {
                bracket(-0.88, true);
                bracket(0.88, false);
            } else {
                // The stretch outlined as well as shaded, so it still reads when dimmed.
                block(-0.95, 0.95, faint);
                p.rect_stroke(Rect::from_min_max(pt(-0.95, -0.45), pt(0.95, 0.45)), 1.5, Stroke::new(w * 0.7, color), egui::StrokeKind::Inside);
            }
            let (o, r) = (pt(-0.1, -0.12), s * 0.36);
            p.circle_stroke(o, r, stroke);
            p.line_segment([pt(0.17, 0.17), pt(0.5, 0.52)], Stroke::new(w * 1.4, color));
        }
        Glyph::Snap => {
            p.line_segment([pt(-0.95, 0.0), pt(0.95, 0.0)], Stroke::new(w * 0.7, faint));
            let wave: Vec<Pos2> = (0..=16)
                .map(|i| {
                    let x = -0.95 + 1.9 * i as f32 / 16.0;
                    pt(x, -0.7 * (x * std::f32::consts::PI).sin())
                })
                .collect();
            p.add(egui::Shape::line(wave, stroke));
            p.circle_filled(c, w * 1.3, color);
        }
        Glyph::GripStart | Glyph::GripEnd | Glyph::GripWord => {
            let r = Rect::from_min_max(pt(-0.7, -0.5), pt(0.7, 0.5));
            p.rect_stroke(r, 1.5, Stroke::new(w * 0.7, faint), egui::StrokeKind::Inside);
            let bold = Stroke::new(w * 1.8, color);
            match glyph {
                Glyph::GripStart => {
                    p.line_segment([pt(-0.7, -0.95), pt(-0.7, 0.95)], bold);
                }
                Glyph::GripEnd => {
                    p.line_segment([pt(0.7, -0.95), pt(0.7, 0.95)], bold);
                }
                _ => {
                    p.rect_filled(r, 1.5, faint);
                    p.line_segment([pt(-0.4, 0.0), pt(0.4, 0.0)], stroke);
                    for (x, d) in [(-0.4, 1.0), (0.4, -1.0)] {
                        p.add(egui::Shape::convex_polygon(vec![pt(x - 0.2 * d, 0.0), pt(x + 0.1 * d, -0.25), pt(x + 0.1 * d, 0.25)], color, Stroke::NONE));
                    }
                }
            }
        }
    }
}
